use super::*;
use crate::catalog::{merge_optional_content, OptionalContentMode, OptionalContentSource};
use crate::split_pages::PdfMatrix;
use serde::Serialize;
#[path = "print_plan.rs"]
mod print_plan;
pub(crate) use print_plan::Direction;
use print_plan::{Choice, ExportPlan, Groups};

const MAX_OC_GRAPH_DEPTH: usize = 64;
const MAX_OC_GRAPH_NODES: usize = 100_000;
const RESOURCE_CATEGORY_KEYS: &[&[u8]] = &[
    b"Properties",
    b"XObject",
    b"Pattern",
    b"ExtGState",
    b"Font",
    b"Shading",
    b"ColorSpace",
];

#[path = "print_annotations.rs"]
mod print_annotations;
#[path = "viewer_flatten.rs"]
mod viewer_flatten;
#[cfg(test)]
use evb_native_support::output::AtomicOutput;
use print_annotations::*;
pub(crate) use print_annotations::{
    annotation_normal_appearance, has_valid_normal_appearance, write_print_appearances_to_source,
};
pub(crate) use viewer_flatten::flatten_viewer_appearances;

/// Print layout places each selected page, with its printable annotations
/// flattened at sheet level above the page Form, on a printed sheet: one page per
/// sheet in single view, or a spread of two in the facing modes. Auto single
/// pages from a path keep their own sheets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PrintViewMode {
    Single,
    Facing,
    FacingFirstSingle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PrintOrientation {
    Auto,
    Portrait,
    Landscape,
}

impl PrintViewMode {
    pub(crate) fn parse(value: &str) -> Result<Self> {
        match value {
            "single" => Ok(Self::Single),
            "facing" => Ok(Self::Facing),
            "facing-first-single" => Ok(Self::FacingFirstSingle),
            _ => Err(format!("Invalid print view mode: {value}").into()),
        }
    }
}

impl PrintOrientation {
    pub(crate) fn parse(value: &str) -> Result<Self> {
        match value {
            "auto" => Ok(Self::Auto),
            "portrait" => Ok(Self::Portrait),
            "landscape" => Ok(Self::Landscape),
            _ => Err(format!("Invalid print orientation: {value}").into()),
        }
    }
}

pub(crate) const MAX_PRINT_LAYOUT_WARNING_SAMPLES: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PrintAnnotationOmissionReason {
    UnsupportedWidget,
    AmbiguousWidgetState,
    UnsupportedAnnotation,
    InvalidGeometry,
    InvalidAppearance,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "kebab-case")]
pub(crate) enum PrintLayoutWarning {
    #[serde(rename_all = "camelCase")]
    AnnotationAppearanceOmitted {
        page_number: u32,
        annotation_index: u32,
        reason: PrintAnnotationOmissionReason,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrintLayoutReport {
    pub(crate) omitted_annotation_count: u32,
    pub(crate) warnings: Vec<PrintLayoutWarning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<serde_json::Value>,
}

impl PrintLayoutReport {
    pub(super) fn record_omission(
        &mut self,
        page_number: u32,
        annotation_index: u32,
        reason: PrintAnnotationOmissionReason,
    ) {
        self.omitted_annotation_count = self.omitted_annotation_count.saturating_add(1);
        self.record_warning(page_number, annotation_index, reason);
    }

    pub(super) fn record_warning(
        &mut self,
        page_number: u32,
        annotation_index: u32,
        reason: PrintAnnotationOmissionReason,
    ) {
        if self.warnings.len() < MAX_PRINT_LAYOUT_WARNING_SAMPLES {
            self.warnings
                .push(PrintLayoutWarning::AnnotationAppearanceOmitted {
                    page_number,
                    annotation_index,
                    reason,
                });
        }
    }
}

/// Printing learns the paper only after the sheets are made, and not every system enlarges a
/// sheet. So a printed sheet is a little larger than A3 and Tabloid, for the system to shrink.
const PRINT_SHEET: (f64, f64) = (18. * 72., 12. * 72.);
/// The squarest common paper, Letter: a sheet of this shape is as wide as any upright paper.
const LETTER_RATIO: f64 = 11. / 8.5;

pub(super) struct PlacedPage {
    pub(super) page_id: ObjectId,
    pub(super) page_number: u32,
    pub(super) form_id: ObjectId,
    pub(super) visible_box: PdfRect,
    pub(super) user_unit: f64,
    pub(super) width: f64,
    pub(super) height: f64,
    pub(super) rotation: i64,
}

impl PlacedPage {
    fn display_size(&self) -> (f64, f64) {
        if self.rotation == 90 || self.rotation == 270 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }

    /// `cm` operands that draw the form, turned clockwise by the page's
    /// /Rotate, with its displayed lower-left corner at (x, y).
    fn placement(&self, x: f64, y: f64, scale: f64) -> [f64; 6] {
        let width = self.width * scale;
        let height = self.height * scale;
        match self.rotation {
            90 => [0.0, -scale, scale, 0.0, x, y + width],
            180 => [-scale, 0.0, 0.0, -scale, x + width, y + height],
            270 => [0.0, scale, -scale, 0.0, x + height, y],
            _ => [scale, 0.0, 0.0, scale, x, y],
        }
    }

    /// The page Form's own `/Matrix` `N` mapping raw default page coordinates
    /// into physical Form coordinates.
    pub(super) fn form_matrix(&self) -> [f64; 6] {
        [
            self.user_unit,
            0.0,
            0.0,
            self.user_unit,
            -self.visible_box.x1 * self.user_unit,
            -self.visible_box.y1 * self.user_unit,
        ]
    }
}

/// Optional-content state frozen for one composed print job.
pub(super) struct PrintOcContext {
    oc_properties: Option<Dictionary>,
    off_ocgs: HashSet<ObjectId>,
    gate_ocg: Option<ObjectId>,
}

impl PrintOcContext {
    fn from_source_catalog(document: &Document) -> Result<Self> {
        Self::for_intent(document, OptionalContentMode::Print)
    }

    fn for_intent(document: &Document, mode: OptionalContentMode) -> Result<Self> {
        let source_catalog_id = document
            .trailer
            .get(b"Root")
            .ok()
            .and_then(|value| value.as_reference().ok());
        let oc_properties = match source_catalog_id {
            Some(catalog_id) => merge_optional_content(
                &[OptionalContentSource {
                    index: 0,
                    document,
                    catalog_id,
                }],
                mode,
                |_, id| Ok(id),
            )?,
            None => None,
        };
        let mut off_ocgs = HashSet::new();
        if let Some(props) = &oc_properties {
            if let Ok(Object::Dictionary(d)) = props.get(b"D") {
                if let Ok(Object::Array(items)) = d.get(b"OFF") {
                    for item in items {
                        if let Ok(id) = item.as_reference() {
                            off_ocgs.insert(id);
                        }
                    }
                }
            }
        }
        Ok(Self {
            oc_properties,
            off_ocgs,
            gate_ocg: None,
        })
    }

    /// Evaluates an annotation's optional `/OC` entry (OCG or OCMD with `/VE`
    /// or `/P`) against the frozen print OFF set.
    pub(super) fn is_annotation_visible(
        &self,
        document: &Document,
        annotation: &Dictionary,
    ) -> Result<bool> {
        let Ok(oc) = annotation.get(b"OC") else {
            return Ok(true);
        };
        let mut budget = MAX_OC_GRAPH_NODES;
        self.eval_oc_object(document, oc, 0, &mut budget)
    }

    fn eval_oc_object(
        &self,
        document: &Document,
        object: &Object,
        depth: usize,
        budget: &mut usize,
    ) -> Result<bool> {
        let Some((target_id, resolved)) = resolve_oc_target(document, object, depth, budget)?
        else {
            return Ok(true);
        };
        let Object::Dictionary(dict) = resolved else {
            return Ok(true);
        };
        if is_ocmd_dict(document, dict) {
            return self.eval_ocmd_dict(document, dict, depth + 1, budget);
        }
        if let Some(id) = target_id {
            return Ok(!self.off_ocgs.contains(&id));
        }
        Ok(true)
    }

    fn eval_ocmd_dict(
        &self,
        document: &Document,
        dict: &Dictionary,
        depth: usize,
        budget: &mut usize,
    ) -> Result<bool> {
        if let Ok(ve) = dict.get(b"VE") {
            if let Some(result) = self.eval_ve(document, ve, depth + 1, budget)? {
                return Ok(result);
            }
        }
        let Ok(ocgs_obj) = dict.get(b"OCGs") else {
            return Ok(true);
        };
        let Some((single_id, resolved_ocgs)) =
            resolve_oc_target(document, ocgs_obj, depth + 1, budget)?
        else {
            return Ok(true);
        };
        let mut states = Vec::new();
        match resolved_ocgs {
            Object::Dictionary(ocg_dict) if is_ocg_dict(document, ocg_dict) => {
                if let Some(id) = single_id {
                    states.push(!self.off_ocgs.contains(&id));
                }
            }
            Object::Array(items) => {
                for item in items {
                    if let Some((Some(id), Object::Dictionary(ocg_dict))) =
                        resolve_oc_target(document, item, depth + 1, budget)?
                    {
                        if is_ocg_dict(document, ocg_dict) {
                            states.push(!self.off_ocgs.contains(&id));
                        }
                    }
                }
            }
            _ => {}
        }
        if states.is_empty() {
            return Ok(true);
        }
        let policy = dict
            .get(b"P")
            .ok()
            .and_then(|value| {
                resolve_oc_target(document, value, depth + 1, budget)
                    .ok()
                    .flatten()
            })
            .and_then(|(_, obj)| obj.as_name().ok())
            .unwrap_or(b"AnyOn");
        Ok(match policy {
            b"AllOn" => states.iter().all(|&on| on),
            b"AnyOff" => states.iter().any(|&on| !on),
            b"AllOff" => states.iter().all(|&on| !on),
            _ => states.iter().any(|&on| on),
        })
    }

    fn eval_ve(
        &self,
        document: &Document,
        object: &Object,
        depth: usize,
        budget: &mut usize,
    ) -> Result<Option<bool>> {
        if depth > MAX_OC_GRAPH_DEPTH {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                format!(
                    "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                ),
            ));
        }
        let Some((_, Object::Array(items))) = resolve_oc_target(document, object, depth, budget)?
        else {
            return Ok(None);
        };
        let Some(op_obj) = items.first() else {
            return Ok(None);
        };
        let Some((_, Object::Name(op))) = resolve_oc_target(document, op_obj, depth + 1, budget)?
        else {
            return Ok(None);
        };
        let operands = &items[1..];
        if operands.is_empty() {
            return Ok(None);
        }
        match op.as_slice() {
            b"Not" => {
                if operands.len() != 1 {
                    return Ok(None);
                }
                Ok(self
                    .eval_ve_operand(document, &operands[0], depth + 1, budget)?
                    .map(|value| !value))
            }
            b"And" => {
                let mut result = true;
                for operand in operands {
                    let Some(value) = self.eval_ve_operand(document, operand, depth + 1, budget)?
                    else {
                        return Ok(None);
                    };
                    result &= value;
                }
                Ok(Some(result))
            }
            b"Or" => {
                let mut result = false;
                for operand in operands {
                    let Some(value) = self.eval_ve_operand(document, operand, depth + 1, budget)?
                    else {
                        return Ok(None);
                    };
                    result |= value;
                }
                Ok(Some(result))
            }
            _ => Ok(None),
        }
    }

    fn eval_ve_operand(
        &self,
        document: &Document,
        operand: &Object,
        depth: usize,
        budget: &mut usize,
    ) -> Result<Option<bool>> {
        let Some((id, resolved)) = resolve_oc_target(document, operand, depth, budget)? else {
            return Ok(None);
        };
        match resolved {
            Object::Array(_) => self.eval_ve(document, resolved, depth + 1, budget),
            Object::Dictionary(dict) if is_ocg_dict(document, dict) => {
                Ok(id.map(|ocg_id| !self.off_ocgs.contains(&ocg_id)))
            }
            _ => Ok(None),
        }
    }

    fn ensure_gate_ocg(&mut self, document: &mut Document) -> ObjectId {
        if let Some(gate) = self.gate_ocg {
            return gate;
        }
        let gate = document.add_object(lopdf::dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("EVB Print Visibility Gate"),
        });
        self.gate_ocg = Some(gate);
        self.off_ocgs.insert(gate);
        let props = self.oc_properties.get_or_insert_with(|| {
            lopdf::dictionary! {
                "OCGs" => Object::Array(Vec::new()),
                "D" => lopdf::dictionary! {
                    "BaseState" => "ON",
                    "OFF" => Object::Array(Vec::new()),
                },
            }
        });
        if let Ok(Object::Array(ocgs)) = props.get_mut(b"OCGs") {
            ocgs.push(Object::Reference(gate));
        } else {
            props.set("OCGs", Object::Array(vec![Object::Reference(gate)]));
        }
        if let Ok(Object::Dictionary(d)) = props.get_mut(b"D") {
            if let Ok(Object::Array(off)) = d.get_mut(b"OFF") {
                off.push(Object::Reference(gate));
            } else {
                d.set("OFF", Object::Array(vec![Object::Reference(gate)]));
            }
        }
        gate
    }

    /// Strips event-specific `/Usage` from registered OCG copies and freezes
    /// any reachable `/VE` OCMDs into portable `/AllOff` or `/AnyOn` policies
    /// over a single OFF gate OCG so Poppler and Ghostscript agree.
    fn finalize_composed_document(
        &mut self,
        document: &mut Document,
        sheet_ids: &[ObjectId],
    ) -> Result<()> {
        let registered_ocgs: Vec<ObjectId> = self
            .oc_properties
            .as_ref()
            .and_then(|props| props.get(b"OCGs").ok())
            .and_then(|value| value.as_array().ok())
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_reference().ok())
            .collect();
        for ocg_id in registered_ocgs {
            if let Ok(dict) = document.get_dictionary_mut(ocg_id) {
                dict.remove(b"Usage");
            }
        }

        // Walk reachable Resources/Properties and nested XObject/AP /OC graphs
        // from the composed sheets, collecting indirect OCMDs with /VE and any
        // extra reachable OCGs (plus freezing inline /VE OCMDs on containers).
        let mut visited_ids: HashSet<(ObjectId, bool)> = HashSet::new();
        let mut stack: Vec<(ObjectId, usize, bool)> =
            sheet_ids.iter().map(|&id| (id, 0, false)).collect();
        let mut indirect_ve_ocmds: Vec<(ObjectId, Option<bool>)> = Vec::new();
        let mut extra_ocg_ids: Vec<ObjectId> = Vec::new();
        let mut container_ids: Vec<ObjectId> = Vec::new();
        let mut seen_containers: HashSet<ObjectId> = HashSet::new();
        let mut visited_nodes = 0usize;

        while let Some((object_id, depth, is_resource_category)) = stack.pop() {
            if !visited_ids.insert((object_id, is_resource_category)) {
                continue;
            }
            visited_nodes += 1;
            if visited_nodes > MAX_OC_GRAPH_NODES {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    format!(
                        "PDF optional-content graph exceeds the {MAX_OC_GRAPH_NODES}-node traversal ceiling"
                    ),
                ));
            }
            if depth > MAX_OC_GRAPH_DEPTH {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    format!(
                        "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                    ),
                ));
            }
            let Some(object) = document.objects.get(&object_id) else {
                continue;
            };
            match object {
                Object::Dictionary(dict) => {
                    if is_resource_category {
                        if dict.iter().any(|(_, value)| object_has_inline_ve(value, 0))
                            && seen_containers.insert(object_id)
                        {
                            container_ids.push(object_id);
                        }
                        collect_oc_graph_refs(dict, depth + 1, &mut stack, true, 0);
                        continue;
                    }
                    if is_ocg_dict(document, dict) {
                        extra_ocg_ids.push(object_id);
                        continue;
                    }
                    if dict.has(b"VE") && is_ocmd_dict(document, dict) {
                        let mut budget = MAX_OC_GRAPH_NODES;
                        let evaluated =
                            self.eval_ve(document, dict.get(b"VE").unwrap(), 0, &mut budget)?;
                        indirect_ve_ocmds.push((object_id, evaluated));
                        continue;
                    }
                    if dict_has_inline_ve_ocmd(dict) && seen_containers.insert(object_id) {
                        container_ids.push(object_id);
                    }
                    collect_oc_graph_refs(dict, depth + 1, &mut stack, false, 0);
                }
                Object::Stream(stream) => {
                    if dict_has_inline_ve_ocmd(&stream.dict) && seen_containers.insert(object_id) {
                        container_ids.push(object_id);
                    }
                    collect_oc_graph_refs(&stream.dict, depth + 1, &mut stack, false, 0);
                }
                Object::Reference(next_id) => {
                    stack.push((*next_id, depth + 1, is_resource_category));
                }
                Object::Array(_) => {
                    collect_object_refs(object, depth + 1, &mut stack, 0);
                }
                _ => {}
            }
        }

        for ocg_id in extra_ocg_ids {
            if let Ok(dict) = document.get_dictionary_mut(ocg_id) {
                dict.remove(b"Usage");
            }
        }
        for (ocmd_id, evaluated) in indirect_ve_ocmds {
            let gate = evaluated.map(|_| self.ensure_gate_ocg(document));
            if let Ok(dict) = document.get_dictionary_mut(ocmd_id) {
                rewrite_ve_ocmd_dict(dict, evaluated, gate);
            }
        }
        // Rewrite inline /VE OCMD dictionaries in-place inside visited containers.
        for container_id in container_ids {
            let mut inline_evals = Vec::new();
            if let Some(obj) = document.objects.get(&container_id) {
                let dict = match obj {
                    Object::Dictionary(d) => Some(d),
                    Object::Stream(s) => Some(&s.dict),
                    _ => None,
                };
                if let Some(dict) = dict {
                    collect_inline_ve_evals(document, self, dict, &mut inline_evals, 0)?;
                }
            }
            let gate = inline_evals
                .iter()
                .any(|v| v.is_some())
                .then(|| self.ensure_gate_ocg(document));
            if let Some(obj) = document.objects.get_mut(&container_id) {
                let dict = match obj {
                    Object::Dictionary(d) => Some(d),
                    Object::Stream(s) => Some(&mut s.dict),
                    _ => None,
                };
                if let Some(dict) = dict {
                    let mut idx = 0;
                    apply_inline_ve_rewrites(dict, &inline_evals, &mut idx, gate, 0);
                }
            }
        }
        Ok(())
    }

    fn into_oc_properties(self) -> Option<Dictionary> {
        self.oc_properties
    }
}

fn resolve_oc_target<'a>(
    document: &'a Document,
    mut object: &'a Object,
    depth: usize,
    budget: &mut usize,
) -> Result<Option<(Option<ObjectId>, &'a Object)>> {
    if depth > MAX_OC_GRAPH_DEPTH {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!(
                "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
            ),
        ));
    }
    let mut last_id = None;
    let mut seen = HashSet::new();
    for _ in 0..=MAX_OC_GRAPH_DEPTH {
        if *budget == 0 {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                format!(
                    "PDF optional-content graph exceeds the {MAX_OC_GRAPH_NODES}-node traversal ceiling"
                ),
            ));
        }
        *budget -= 1;
        match object {
            Object::Reference(id) => {
                if !seen.insert(*id) {
                    return Err(domain_error(
                        NativeErrorCode::InvalidRequest,
                        "PDF optional-content reference contains a cycle",
                    ));
                }
                let Some(next) = document.objects.get(id) else {
                    return Ok(None);
                };
                last_id = Some(*id);
                object = next;
            }
            Object::Null => return Ok(None),
            _ => return Ok(Some((last_id, object))),
        }
    }
    Err(domain_error(
        NativeErrorCode::TooLarge,
        format!(
            "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
        ),
    ))
}

fn is_ocg_dict(document: &Document, dict: &Dictionary) -> bool {
    dict.get(b"Type")
        .ok()
        .and_then(|value| document.dereference(value).ok())
        .and_then(|(_, obj)| obj.as_name().ok())
        == Some(b"OCG")
}

fn is_ocmd_dict(document: &Document, dict: &Dictionary) -> bool {
    dict.get(b"Type")
        .ok()
        .and_then(|value| document.dereference(value).ok())
        .and_then(|(_, obj)| obj.as_name().ok())
        == Some(b"OCMD")
        || dict.has(b"VE")
        || dict.has(b"OCGs")
        || dict.has(b"P")
}

fn rewrite_ve_ocmd_dict(dict: &mut Dictionary, evaluated: Option<bool>, gate: Option<ObjectId>) {
    dict.remove(b"VE");
    if let (Some(visible), Some(gate_id)) = (evaluated, gate) {
        dict.set("Type", Object::Name(b"OCMD".to_vec()));
        dict.set("OCGs", Object::Array(vec![Object::Reference(gate_id)]));
        dict.set(
            "P",
            Object::Name(if visible {
                b"AllOff".to_vec()
            } else {
                b"AnyOn".to_vec()
            }),
        );
    }
}

fn collect_oc_graph_refs(
    dict: &Dictionary,
    next_depth: usize,
    stack: &mut Vec<(ObjectId, usize, bool)>,
    is_resource_category: bool,
    inline_depth: usize,
) {
    if inline_depth > MAX_OC_GRAPH_DEPTH {
        return;
    }
    if is_resource_category {
        for (_, value) in dict.iter() {
            collect_object_refs(value, next_depth, stack, inline_depth + 1);
        }
        return;
    }
    for (key, value) in dict.iter() {
        if key.as_slice() == b"Resources" {
            match value {
                Object::Dictionary(resources) => {
                    collect_oc_graph_refs(resources, next_depth, stack, false, inline_depth + 1);
                }
                _ => collect_object_refs(value, next_depth, stack, inline_depth + 1),
            }
        } else if RESOURCE_CATEGORY_KEYS.contains(&key.as_slice()) {
            match value {
                Object::Reference(id) => stack.push((*id, next_depth, true)),
                _ => collect_object_refs(value, next_depth, stack, inline_depth + 1),
            }
        } else if matches!(
            key.as_slice(),
            b"OC" | b"OCGs" | b"VE" | b"SMask" | b"G" | b"CharProcs"
        ) {
            collect_object_refs(value, next_depth, stack, inline_depth + 1);
        }
    }
}

fn collect_object_refs(
    object: &Object,
    next_depth: usize,
    stack: &mut Vec<(ObjectId, usize, bool)>,
    inline_depth: usize,
) {
    if inline_depth > MAX_OC_GRAPH_DEPTH {
        return;
    }
    match object {
        Object::Reference(id) => stack.push((*id, next_depth, false)),
        Object::Dictionary(dict) => {
            for (_, value) in dict.iter() {
                collect_object_refs(value, next_depth, stack, inline_depth + 1);
            }
        }
        Object::Array(items) => {
            for item in items {
                collect_object_refs(item, next_depth, stack, inline_depth + 1);
            }
        }
        _ => {}
    }
}

fn dict_has_inline_ve_ocmd(dict: &Dictionary) -> bool {
    dict.iter().any(|(key, value)| {
        (RESOURCE_CATEGORY_KEYS.contains(&key.as_slice())
            || matches!(
                key.as_slice(),
                b"Resources" | b"OC" | b"SMask" | b"G" | b"CharProcs"
            ))
            && object_has_inline_ve(value, 0)
    })
}

fn object_has_inline_ve(object: &Object, depth: usize) -> bool {
    if depth > MAX_OC_GRAPH_DEPTH {
        return false;
    }
    match object {
        Object::Dictionary(dict) => {
            dict.has(b"VE") || dict.iter().any(|(_, v)| object_has_inline_ve(v, depth + 1))
        }
        Object::Array(items) => items
            .iter()
            .any(|item| object_has_inline_ve(item, depth + 1)),
        _ => false,
    }
}

fn collect_inline_ve_evals(
    document: &Document,
    oc: &PrintOcContext,
    dict: &Dictionary,
    out: &mut Vec<Option<bool>>,
    depth: usize,
) -> Result<()> {
    if depth > MAX_OC_GRAPH_DEPTH {
        return Ok(());
    }
    for (_, value) in dict.iter() {
        if let Object::Dictionary(sub) = value {
            if sub.has(b"VE") && is_ocmd_dict(document, sub) {
                let mut budget = MAX_OC_GRAPH_NODES;
                out.push(oc.eval_ve(document, sub.get(b"VE").unwrap(), 0, &mut budget)?);
            } else {
                collect_inline_ve_evals(document, oc, sub, out, depth + 1)?;
            }
        }
    }
    Ok(())
}

fn apply_inline_ve_rewrites(
    dict: &mut Dictionary,
    evals: &[Option<bool>],
    index: &mut usize,
    gate: Option<ObjectId>,
    depth: usize,
) {
    if depth > MAX_OC_GRAPH_DEPTH {
        return;
    }
    let keys: Vec<Vec<u8>> = dict.iter().map(|(k, _)| k.clone()).collect();
    for key in keys {
        if let Ok(Object::Dictionary(sub)) = dict.get_mut(&key) {
            if sub.has(b"VE") && *index < evals.len() {
                let evaluated = evals[*index];
                *index += 1;
                rewrite_ve_ocmd_dict(sub, evaluated, gate);
            } else {
                apply_inline_ve_rewrites(sub, evals, index, gate, depth + 1);
            }
        }
    }
}

fn is_valid_pdf_version_tuple((major, minor): (u32, u32)) -> bool {
    matches!((major, minor), (1, 0..=7) | (2, 0..=9))
}

fn effective_composed_pdf_version(document: &Document) -> Option<(u32, u32)> {
    let header = parse_pdf_version_tuple(&document.version);
    let catalog = document
        .root_id()
        .ok()
        .and_then(|catalog_id| document.dictionary(catalog_id).ok())
        .and_then(|dict| dict.get(b"Version").ok())
        .and_then(|object| document.resolved(object).ok())
        .and_then(|object| object.as_name().ok())
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(parse_pdf_version_tuple)
        .filter(|&version| is_valid_pdf_version_tuple(version));
    match (header, catalog) {
        (Some(header), Some(catalog)) => Some(header.max(catalog)),
        (Some(header), None) => Some(header),
        (None, Some(catalog)) => Some(catalog),
        (None, None) => None,
    }
}

fn exact_array_and_spellings(
    key: &[u8],
    values: &[f64],
) -> Result<(Object, Vec<RealSpellingEntry>)> {
    let mut items = Vec::with_capacity(values.len());
    let mut spellings = Vec::new();
    let mut base_path = Vec::new();
    path_key(&mut base_path, key);
    for (index, &value) in values.iter().enumerate() {
        let (object, spelling) = exact_box_number(value)?;
        if let (Object::Real(placeholder), Some(text)) = (&object, spelling) {
            let mut entry_path = base_path.clone();
            path_index(&mut entry_path, index);
            spellings.push((entry_path.into_boxed_slice(), placeholder.to_bits(), text));
        }
        items.push(object);
    }
    Ok((Object::Array(items), spellings))
}

fn write_composed_print_document<W: Write>(
    document: &Document,
    source_reals: Option<&HashMap<ObjectId, RealSpellings>>,
    output_reals: &HashMap<ObjectId, RealSpellings>,
    writer: W,
) -> Result<W> {
    write_document(
        document,
        |_| None::<(&&[u8], u64, u64)>,
        |id, path, value| {
            lookup_real_spelling(output_reals, id, path, value).or_else(|| {
                source_reals.and_then(|reals| lookup_real_spelling(reals, id, path, value))
            })
        },
        writer,
    )
}

#[cfg(test)]
pub(crate) fn write_print_layout_path(
    input_path: &Path,
    output_path: &Path,
    view_mode: PrintViewMode,
    orientation: PrintOrientation,
) -> Result<PrintLayoutReport> {
    if (view_mode, orientation) == (PrintViewMode::Single, PrintOrientation::Auto) {
        write_print_appearances_path(input_path, output_path)?;
        return Ok(PrintLayoutReport::default());
    }
    let mut document = load_print_layout_pdf_path(input_path)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let source = SourcePdf::open_plaintext_path(input_path).ok();
    let source_reals = source.as_ref().map(SourcePdf::reals);
    let mut output_reals = HashMap::new();
    let report = build_print_layout_with_spellings(
        &mut document,
        (&std::fs::read(input_path)?, source_reals),
        &mut output_reals,
        None,
        view_mode,
        orientation,
        None,
    )?;
    let mut output = AtomicOutput::create(output_path)?;
    let mut writer = write_composed_print_document(
        &document,
        source_reals,
        &output_reals,
        std::io::BufWriter::with_capacity(1 << 20, output.file_mut()?),
    )?;
    writer.flush().map_err(io_domain_error)?;
    drop(writer);
    output.publish_if_unchanged()?;
    Ok(report)
}

fn compose_load_policy(memory_mb: Option<usize>) -> PdfLoadPolicy {
    let mut policy = PRINT_LAYOUT_LOAD_POLICY;
    let effective = memory_mb.or_else(evb_native_support::batch::host_available_memory_mb);
    policy.max_encoded_bytes =
        usize::try_from(evb_native_support::batch::operation_bytes(effective))
            .unwrap_or(usize::MAX);
    policy
}

#[allow(clippy::too_many_arguments)]
fn compose<S: ByteSource, W: Write>(
    source: S,
    len: u64,
    pages: &[u32],
    parsed_view: PrintViewMode,
    parsed_orientation: PrintOrientation,
    export: Option<&ExportPlan>,
    memory_mb: Option<usize>,
    sink: W,
) -> Result<(u32, Vec<u8>)> {
    let policy = compose_load_policy(memory_mb);
    if len > policy.max_encoded_bytes() as u64 {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "PDF input exceeds available memory",
        ));
    }
    let len_usize = usize::try_from(len)?;
    let mut data = Vec::new();
    data.try_reserve_exact(len_usize).map_err(|_| {
        domain_error(
            NativeErrorCode::TooLarge,
            "PDF input exceeds available memory",
        )
    })?;
    data.resize(len_usize, 0);
    source.read_at(0, &mut data).map_err(io_domain_error)?;
    let mut document = load_pdf_bytes_with_policy(&data, policy)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let source_pdf = SourcePdf::open_plaintext(data.as_slice(), len).ok();
    let source_reals = source_pdf.as_ref().map(SourcePdf::reals);
    if let Some((plan, number)) = export
        .filter(|p| !p.render_preview)
        .and_then(|p| p.preview_page.map(|n| (p, n)))
    {
        assert_plaintext_base(&document, "Encrypted PDFs cannot be laid out for printing")?;
        let total = document.page_iter().count();
        plan.validate(total)?;

        let view = DocumentWithSpellings::new(&document, source_reals);
        return plan.preview(total, number, |page| {
            let id = document
                .page_iter()
                .nth(page as usize - 1)
                .ok_or("Missing preview page")?;
            page_geometry(&view, id, page)
        });
    }
    let selected = if pages.is_empty() { None } else { Some(pages) };
    let mut output_reals = HashMap::new();
    let report = build_print_layout_with_spellings(
        &mut document,
        (&data, source_reals),
        &mut output_reals,
        selected,
        parsed_view,
        parsed_orientation,
        export,
    )?;
    let pages_out = page_count(&document);
    let writer = write_composed_print_document(
        &document,
        source_reals,
        &output_reals,
        std::io::BufWriter::with_capacity(1 << 20, sink),
    )
    .map_err(|error| match error.downcast::<std::io::Error>() {
        Ok(io_error) => io_domain_error(*io_error),
        Err(other) => other,
    })?;
    writer
        .into_inner()
        .map_err(|error| io_domain_error(error.into_error()))?;
    Ok((pages_out, serde_json::to_vec(&report)?))
}

pub(crate) fn print_layout_to_source<S: ByteSource, W: Write>(
    source: S,
    len: u64,
    pages: &[u32],
    tail: &[u8],
    memory_mb: Option<usize>,
    append_revision: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    sink: W,
) -> Result<(u32, bool, Vec<u8>)> {
    let options =
        std::str::from_utf8(tail).map_err(|_| "Print layout options must be UTF-8 text")?;
    if options.trim_start().starts_with('{') {
        if !pages.is_empty() {
            return Err("Export choice cannot be combined with legacy pages".into());
        }
        let plan: ExportPlan = serde_json::from_str(options)?;
        let (count, data) = compose(
            source,
            len,
            pages,
            plan.view_mode,
            plan.orientation,
            Some(&plan),
            memory_mb,
            sink,
        )?;
        return Ok((
            count,
            plan.render_preview || plan.preview_page.is_none(),
            data,
        ));
    }
    let (view_mode, orientation) = options
        .split_once(' ')
        .ok_or("Print layout options need a view mode and an orientation")?;
    let parsed_view = PrintViewMode::parse(view_mode)?;
    let parsed_orientation = PrintOrientation::parse(orientation)?;
    if pages.is_empty()
        && (parsed_view, parsed_orientation) == (PrintViewMode::Single, PrintOrientation::Auto)
    {
        let (pages_out, changed) = write_print_appearances_to_source(source, len, append_revision)?;
        return Ok((
            pages_out,
            changed,
            serde_json::to_vec(&PrintLayoutReport::default())?,
        ));
    }
    let (pages_out, report) = compose(
        source,
        len,
        pages,
        parsed_view,
        parsed_orientation,
        None,
        memory_mb,
        sink,
    )?;
    Ok((pages_out, true, report))
}

#[cfg(test)]
pub(crate) fn print_layout_bytes(
    data: &[u8],
    pages: Option<&[u32]>,
    view_mode: PrintViewMode,
    orientation: PrintOrientation,
) -> Result<ReportedBytes> {
    let mut document = load_browser_pdf(data)?;
    let source = SourcePdf::open_plaintext(data, u64::try_from(data.len())?).ok();
    let source_reals = source.as_ref().map(SourcePdf::reals);
    let mut output_reals = HashMap::new();
    let report = build_print_layout_with_spellings(
        &mut document,
        (data, source_reals),
        &mut output_reals,
        pages,
        view_mode,
        orientation,
        None,
    )?;
    let page_count = page_count(&document);
    let ((), bytes) = write_bounded_pdf_bytes(|writer| {
        let mut writer =
            write_composed_print_document(&document, source_reals, &output_reals, writer)?;
        writer.flush().map_err(io_domain_error)?;
        Ok(((), writer))
    })?;
    Ok(ReportedBytes {
        page_count,
        data: bytes,
        report: serde_json::to_vec(&report)?,
    })
}

#[cfg(test)]
pub(crate) fn build_print_layout(
    document: &mut Document,
    pages: Option<&[u32]>,
    view_mode: PrintViewMode,
    orientation: PrintOrientation,
) -> Result<PrintLayoutReport> {
    let mut output_reals = HashMap::new();
    let mut bytes = Vec::new();
    document.clone().save_to(&mut bytes)?;
    build_print_layout_with_spellings(
        document,
        (&bytes, None),
        &mut output_reals,
        pages,
        view_mode,
        orientation,
        None,
    )
}

fn build_print_layout_with_spellings(
    document: &mut Document,
    (data, source_reals): (&[u8], Option<&HashMap<ObjectId, RealSpellings>>),
    output_reals: &mut HashMap<ObjectId, RealSpellings>,
    pages: Option<&[u32]>,
    view_mode: PrintViewMode,
    orientation: PrintOrientation,
    export: Option<&ExportPlan>,
) -> Result<PrintLayoutReport> {
    assert_plaintext_base(document, "Encrypted PDFs cannot be laid out for printing")?;
    let effective_version = effective_composed_pdf_version(document);
    let mut oc_context = PrintOcContext::from_source_catalog(document)?;
    let page_ids = document.get_pages();
    let legacy;
    let (choice, groups) = match export {
        Some(plan) => {
            plan.validate(page_ids.len())?;
            (&plan.choice, plan.groups(page_ids.len()))
        }
        None => {
            legacy = Choice::Pages(normalize_print_page_numbers(pages, page_ids.len()));
            (
                &legacy,
                Groups::new(legacy.count(page_ids.len()), view_mode, false),
            )
        }
    };
    if groups.len == 0 {
        return Err("PDF print layout produced no pages".into());
    }
    let preview = match export.and_then(|p| p.preview_page.map(|n| (p, n))) {
        Some((plan, n)) => {
            let (group, count) = if let Some((slots, count)) = plan.sheet {
                (
                    print_plan::Resolved {
                        pages: (1..=page_ids.len() as u32).collect(),
                        slots,
                    },
                    count as usize,
                )
            } else {
                (groups.resolve(n, choice)?, groups.len)
            };
            Some((n, group, count))
        }
        None => None,
    };
    let mut placed = Vec::with_capacity(preview.as_ref().map_or_else(
        || choice.count(page_ids.len()),
        |(_, group, _)| group.pages.len(),
    ));
    let mut fonts = PrintFonts::default();
    let mut report = PrintLayoutReport::default();
    let mut omitted_in_pass1 = HashSet::new();
    let mut no_rotate_anchor_rects = HashMap::new();
    use crate::pdf_source::{ReadPolicy, TargetedLoader};
    use evb_pdf_reader::pdf_source::viewer::appearances::{
        build_untouched_appearance, WidgetPaint,
    };
    use evb_pdf_reader::pdf_source::viewer::viewer_index;
    let source = std::cell::OnceCell::new();
    let mut loader = None;
    let embed = |page_number| -> Result<()> {
        let mut widgets = WidgetPaint::new();
        let page_id = resolve_page_id(&page_ids, page_number)?;
        materialize_print_appearances_for_layout(
            document,
            page_id,
            page_number,
            &oc_context,
            &mut fonts,
            &mut report,
            &mut omitted_in_pass1,
            &mut no_rotate_anchor_rects,
            Some(&mut |widget| {
                let Some((reader, index)) = source.get_or_init(|| {
                    viewer_index(data, data.len() as u64, ReadPolicy::Display).ok()
                }) else {
                    return Ok(None);
                };
                let target = loader.get_or_insert_with(|| TargetedLoader::new(reader, index));
                let root = target.document.trailer.get(b"Root")?.as_reference()?;
                target.ensure_object(root)?;
                build_untouched_appearance(target, widget, &mut widgets, true)
            }),
        )?;
        placed.push(embed_page_as_form(
            document,
            source_reals,
            output_reals,
            page_id,
            page_number,
        )?);
        Ok(())
    };
    if let Some((_, group, _)) = &preview {
        group.pages.iter().copied().try_for_each(embed)?;
    } else {
        choice.pages(page_ids.len()).try_for_each(embed)?;
    }
    fonts.embed(document)?;

    let pages_id = document.new_object_id();
    let mut sheet_ids = Vec::new();
    let range = if preview.is_some() {
        0..1
    } else {
        0..groups.len
    };
    for index in range {
        let spread = match &preview {
            Some((_, group, _)) => group.slots,
            None => groups.at(index).unwrap(),
        };
        let sheet = if export.is_none() && view_mode == PrintViewMode::Single {
            single_page_sheet(&placed, spread[0].unwrap(), orientation)
        } else {
            spread_sheet(&placed, spread, orientation, export)?
        };
        if let Some((number, _, count)) = &preview {
            report.preview = Some(sheet.preview_data(&placed, *number, *count));
        }
        sheet_ids.push(add_sheet(
            document,
            pages_id,
            sheet,
            export.map(|_| &mut *output_reals),
            &placed,
            &oc_context,
            &mut report,
            &omitted_in_pass1,
            &no_rotate_anchor_rects,
        )?);
    }
    oc_context.finalize_composed_document(document, &sheet_ids)?;
    document.objects.insert(
        pages_id,
        Object::Dictionary(Dictionary::from_iter([
            ("Type", Object::Name(b"Pages".to_vec())),
            (
                "Kids",
                Object::Array(sheet_ids.iter().copied().map(Object::Reference).collect()),
            ),
            ("Count", Object::Integer(sheet_ids.len() as i64)),
        ])),
    );
    let mut catalog = Dictionary::from_iter([
        ("Type", Object::Name(b"Catalog".to_vec())),
        ("Pages", Object::Reference(pages_id)),
    ]);
    if let Ok(intents) = document.catalog()?.get(b"OutputIntents") {
        catalog.set("OutputIntents", intents.clone());
    }
    if let Some(oc_properties) = oc_context.into_oc_properties() {
        catalog.set("OCProperties", Object::Dictionary(oc_properties));
    }
    if let Some((major, minor)) = effective_version {
        let header = parse_pdf_version_tuple(&document.version);
        if header.is_none_or(|current| (major, minor) > current) {
            document.version = format!("{major}.{minor}");
        }
    }
    let catalog_id = document.add_object(catalog);
    document.trailer = Dictionary::from_iter([("Root", Object::Reference(catalog_id))]);
    document.prune_objects();
    Ok(report)
}

fn normalize_print_page_numbers(pages: Option<&[u32]>, total_pages: usize) -> Vec<u32> {
    let total_pages = u32::try_from(total_pages).unwrap_or(u32::MAX);
    let mut numbers = match pages {
        Some(pages) if !pages.is_empty() => pages
            .iter()
            .copied()
            .filter(|page| (1..=total_pages).contains(page))
            .collect::<Vec<_>>(),
        _ => (1..=total_pages).collect(),
    };
    numbers.sort_unstable();
    numbers.dedup();
    numbers
}

struct Sheet {
    width: f64,
    height: f64,
    draws: Vec<(usize, [f64; 6])>,
}

/// The sheet for printing `width` by `height` of pages, and the scale of those pages on it.
/// It adds no margins but the ones a chosen orientation needs. A damaged page can be next to nothing.
fn printed_sheet(width: f64, height: f64, orientation: PrintOrientation) -> (f64, f64, f64) {
    let (width, height) = (width.max(1.), height.max(1.));
    let (width, height) = match orientation {
        PrintOrientation::Auto => (width, height),
        PrintOrientation::Portrait => (width, height.max(width * LETTER_RATIO)),
        PrintOrientation::Landscape => (width.max(height * LETTER_RATIO), height),
    };
    let scale = (PRINT_SHEET.0 / width.max(height)).min(PRINT_SHEET.1 / width.min(height));
    (width * scale, height * scale, scale)
}

fn single_page_sheet(
    placed: &[PlacedPage],
    page_index: usize,
    orientation: PrintOrientation,
) -> Sheet {
    let page = &placed[page_index];
    let (display_width, display_height) = page.display_size();
    let (width, height, scale) = printed_sheet(display_width, display_height, orientation);
    let x = (width - display_width * scale) / 2.0;
    let y = (height - display_height * scale) / 2.0;
    Sheet {
        width,
        height,
        draws: vec![(page_index, page.placement(x, y, scale))],
    }
}

fn spread_sheet(
    placed: &[PlacedPage],
    spread: [Option<usize>; 2],
    orientation: PrintOrientation,
    export: Option<&ExportPlan>,
) -> Result<Sheet> {
    let stacked = export.is_some_and(|plan| matches!(plan.direction, Direction::Ttb));
    let turned = |(x, y): (f64, f64)| if stacked { (y, x) } else { (x, y) };
    let pages = spread.map(|slot| slot.map(|index| (index, &placed[index])));
    let visible = pages.iter().flatten().collect::<Vec<_>>();
    // Lengths run along the row or column of the two pages.
    let blank_length = if export.is_some() {
        0.
    } else {
        turned(visible[0].1.display_size()).0
    };
    let slot_lengths =
        pages.map(|slot| slot.map_or(blank_length, |(_, page)| turned(page.display_size()).0));
    let (natural_width, natural_height) = turned((
        slot_lengths[0] + slot_lengths[1],
        visible
            .iter()
            .map(|(_, page)| turned(page.display_size()).1)
            .fold(f64::MIN, f64::max),
    ));
    let (width, height, scale) = if let Some(plan) = export {
        plan.target
            .fit(natural_width, natural_height, orientation)?
    } else {
        printed_sheet(natural_width, natural_height, orientation)
    };
    let top_inset = (height - natural_height * scale) / 2.0;
    let mut cursor = turned(((width - natural_width * scale) / 2.0, top_inset)).0;
    let mut draws = Vec::new();
    for (slot, slot_length) in pages.into_iter().zip(slot_lengths) {
        if let Some((page_index, page)) = slot {
            let (page_width, page_height) = page.display_size();
            let (x, top) = if stacked {
                ((width - page_width * scale) / 2.0, cursor)
            } else {
                (cursor, top_inset)
            };
            draws.push((
                page_index,
                page.placement(x, height - top - page_height * scale, scale),
            ));
        }
        cursor += slot_length * scale;
    }
    Ok(Sheet {
        width,
        height,
        draws,
    })
}

#[allow(clippy::too_many_arguments)]
fn add_sheet(
    document: &mut Document,
    pages_id: ObjectId,
    sheet: Sheet,
    exact: Option<&mut HashMap<ObjectId, RealSpellings>>,
    placed: &[PlacedPage],
    oc_context: &PrintOcContext,
    report: &mut PrintLayoutReport,
    omitted_in_pass1: &HashSet<(u32, u32)>,
    no_rotate_anchor_rects: &HashMap<(u32, u32), PdfRect>,
) -> Result<ObjectId> {
    let mut content = Vec::new();
    let mut xobjects = Dictionary::new();
    let mut graphics_states = Dictionary::new();
    for (index, (page_index, placement)) in sheet.draws.into_iter().enumerate() {
        let placed_page = &placed[page_index];
        let name = format!("P{index}");
        let operands = if exact.is_some() {
            placement
                .map(|v| {
                    if v == 0. {
                        String::from("0")
                    } else {
                        v.to_string()
                    }
                })
                .join(" ")
        } else {
            format_operands(&placement)
        };
        content.extend(format!("q {operands} cm /{name} Do Q\n").into_bytes());
        xobjects.set(name, Object::Reference(placed_page.form_id));
        let page_to_sheet = PdfMatrix::from_values(placement)
            .concat(PdfMatrix::from_values(placed_page.form_matrix()));
        flatten_printable_annotations_on_sheet(
            document,
            &AppearancePage {
                page_id: placed_page.page_id,
                page_number: placed_page.page_number,
                visible_box: placed_page.visible_box,
                rotation: placed_page.rotation,
                source_streams: None,
            },
            page_to_sheet,
            oc_context,
            &mut xobjects,
            &mut graphics_states,
            &mut content,
            report,
            omitted_in_pass1,
            no_rotate_anchor_rects,
        )?;
    }
    let mut resources = Dictionary::from_iter([("XObject", Object::Dictionary(xobjects))]);
    if !graphics_states.is_empty() {
        resources.set("ExtGState", Object::Dictionary(graphics_states));
    }
    let mut contents = Stream::new(Dictionary::new(), content);
    let _ = contents.compress();
    let contents_id = document.add_object(contents);
    let dimensions = [0., 0., sheet.width, sheet.height];
    let (media, spellings) = if exact.is_some() {
        exact_array_and_spellings(b"MediaBox", &dimensions)?
    } else {
        (
            Object::Array(vec![
                Object::Integer(0),
                Object::Integer(0),
                number_object(sheet.width),
                number_object(sheet.height),
            ]),
            Vec::new(),
        )
    };
    let id = document.add_object(Dictionary::from_iter([
        ("Type", Object::Name(b"Page".to_vec())),
        ("Parent", Object::Reference(pages_id)),
        ("MediaBox", media),
        ("Resources", Object::Dictionary(resources)),
        ("Contents", Object::Reference(contents_id)),
    ]));
    if let Some(reals) = exact {
        for (path, bits, text) in spellings {
            reals.entry(id).or_default().insert(path, (bits, text));
        }
    }
    Ok(id)
}

pub(crate) fn format_operands(values: &[f64]) -> String {
    values
        .iter()
        .map(|value| {
            let rounded = format!("{value:.4}");
            let trimmed = rounded.trim_end_matches('0').trim_end_matches('.');
            if trimmed == "-0" {
                "0".to_string()
            } else {
                trimmed.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn read_box(document: &Document, page: &Dictionary, key: &[u8]) -> Result<Option<PdfRect>> {
    let Ok(object) = page.get(key) else {
        return Ok(None);
    };
    read_normalized_rect(document, object)
}

/// The visible box is the CropBox clipped to the MediaBox, resolved through a
/// spelling-aware source so high-magnitude fractional coordinates keep `f64`
/// precision.
fn visible_box(document: &impl PdfObjectSource, page_id: ObjectId) -> Result<PdfRect> {
    let media = resolve_inherited_box(document, page_id, b"MediaBox")?;
    let Ok(crop) = resolve_inherited_box(document, page_id, b"CropBox") else {
        return Ok(media);
    };
    let clipped = PdfRect {
        x1: crop.x1.max(media.x1),
        y1: crop.y1.max(media.y1),
        x2: crop.x2.min(media.x2),
        y2: crop.y2.min(media.y2),
    };
    Ok(if clipped.width() > 0.0 && clipped.height() > 0.0 {
        clipped
    } else {
        media
    })
}

fn resolved_dictionary(document: &Document, object: Option<&Object>) -> Result<Dictionary> {
    match object {
        Some(object) => Ok(document.dereference(object)?.1.as_dict()?.clone()),
        None => Ok(Dictionary::new()),
    }
}

fn resolved_optional_group(document: &Document, page: &Dictionary) -> Result<Option<Dictionary>> {
    let Ok(group) = page.get(b"Group") else {
        return Ok(None);
    };
    if group.is_null() {
        return Ok(None);
    }
    let (_, resolved) = document.dereference(group)?;
    if resolved.is_null() {
        return Ok(None);
    }
    Ok(Some(resolved.as_dict()?.clone()))
}

fn embed_page_as_form(
    document: &mut Document,
    source_reals: Option<&HashMap<ObjectId, RealSpellings>>,
    output_reals: &mut HashMap<ObjectId, RealSpellings>,
    page_id: ObjectId,
    page_number: u32,
) -> Result<PlacedPage> {
    let view = DocumentWithSpellings::new(document, source_reals);
    let page = materialized_page_dictionary(&view, page_id)?;
    let mut placed = page_geometry(&view, page_id, page_number)?;
    let bounds = placed.visible_box;
    let unit = placed.user_unit;
    let resources = resolved_dictionary(document, page.get(b"Resources").ok())?;
    let group = resolved_optional_group(document, &page)?;
    let mut content = b"q\n".to_vec();
    append_isolated_page_content_for_print(document, &page, page_number, &mut content)?;
    content.extend_from_slice(b"Q\n");
    let (bbox_object, bbox_spellings) = exact_box_object_and_spellings(b"BBox", bounds)?;
    let (matrix_object, matrix_spellings) = exact_array_and_spellings(
        b"Matrix",
        &[unit, 0.0, 0.0, unit, -bounds.x1 * unit, -bounds.y1 * unit],
    )?;
    let mut form_dict = Dictionary::from_iter([
        ("Type", Object::Name(b"XObject".to_vec())),
        ("Subtype", Object::Name(b"Form".to_vec())),
        ("FormType", Object::Integer(1)),
        // The form maps raw page space to points, so the placed size is physical.
        ("BBox", bbox_object),
        ("Matrix", matrix_object),
        ("Resources", Object::Dictionary(resources)),
    ]);
    if let Some(group) = group {
        form_dict.set("Group", Object::Dictionary(group));
    }
    let mut form = Stream::new(form_dict, content);
    let _ = form.compress();
    let form_id = document.add_object(form);
    if !bbox_spellings.is_empty() || !matrix_spellings.is_empty() {
        let entry = output_reals.entry(form_id).or_default();
        for (path, bits, text) in bbox_spellings.into_iter().chain(matrix_spellings) {
            entry.insert(path, (bits, text));
        }
    }
    placed.form_id = form_id;
    Ok(placed)
}

fn page_geometry(
    view: &impl PdfObjectSource,
    page_id: ObjectId,
    page_number: u32,
) -> Result<PlacedPage> {
    let bounds = visible_box(view, page_id)?;
    let unit = resolve_page_user_unit(view, page_id)?;
    let rotation = resolve_page_rotation(view, page_id)?;
    Ok(PlacedPage {
        page_id,
        page_number,
        form_id: ObjectId::default(),
        visible_box: bounds,
        user_unit: unit,
        width: bounds.width() * unit,
        height: bounds.height() * unit,
        rotation,
    })
}

fn unused_resource_name(category: &Dictionary, prefix: &str) -> String {
    (0..)
        .map(|index| format!("{prefix}{index}"))
        .find(|name| !category.has(name.as_bytes()))
        .expect("an unused resource name exists")
}

pub(crate) fn numbers(
    document: &impl PdfObjectSource,
    object: &Object,
    count: usize,
) -> Option<Vec<f64>> {
    let values = document.resolved(object).ok()?.as_array().ok()?;
    (values.len() == count).then_some(())?;
    values
        .iter()
        .map(|value| object_to_f64(document.resolved(value).ok()?).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    fn write_composed_print_layout_to_source<S: ByteSource, W: Write>(
        source: S,
        len: u64,
        pages: &[u32],
        parsed_view: PrintViewMode,
        parsed_orientation: PrintOrientation,
        sink: W,
    ) -> Result<(u32, Vec<u8>)> {
        compose(
            source,
            len,
            pages,
            parsed_view,
            parsed_orientation,
            None,
            None,
            sink,
        )
    }

    #[cfg(test)]
    fn print_spreads(count: usize, mode: PrintViewMode) -> Vec<[Option<usize>; 2]> {
        let groups = Groups::new(count, mode, false);
        (0..groups.len).filter_map(|i| groups.at(i)).collect()
    }

    mod planner {
        include!("print_plan_tests.rs");
    }
    use super::*;
    use lopdf::dictionary;

    fn page_document(pages: &[(PdfRect, i64)]) -> Document {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let mut kids = Vec::new();
        for (media_box, rotation) in pages {
            let content = document.add_object(Stream::new(
                Dictionary::new(),
                b"0 0 1 rg 0 0 10 10 re f".to_vec(),
            ));
            kids.push(Object::Reference(
                document.add_object(Dictionary::from_iter([
                    ("Type", Object::Name(b"Page".to_vec())),
                    ("Parent", Object::Reference(pages_id)),
                    (
                        "MediaBox",
                        Object::Array(
                            [media_box.x1, media_box.y1, media_box.x2, media_box.y2]
                                .map(number_object)
                                .to_vec(),
                        ),
                    ),
                    ("Rotate", Object::Integer(*rotation)),
                    ("Contents", Object::Reference(content)),
                ])),
            ));
        }
        let count = kids.len() as i64;
        document.objects.insert(
            pages_id,
            Object::Dictionary(Dictionary::from_iter([
                ("Type", Object::Name(b"Pages".to_vec())),
                ("Kids", Object::Array(kids)),
                ("Count", Object::Integer(count)),
            ])),
        );
        let catalog = document.add_object(Dictionary::from_iter([
            ("Type", Object::Name(b"Catalog".to_vec())),
            ("Pages", Object::Reference(pages_id)),
        ]));
        document.trailer.set("Root", catalog);
        document
    }

    fn letter() -> PdfRect {
        PdfRect {
            x1: 0.0,
            y1: 0.0,
            x2: 612.0,
            y2: 792.0,
        }
    }

    // Letter pages, alone and in pairs, as large as a printed sheet may be.
    const PAGE_SHEET: (i64, i64) = (864, 1118);
    const PAIR_SHEET: (i64, i64) = (1296, 839);

    fn sheet_sizes(document: &Document) -> Vec<(i64, i64)> {
        document
            .get_pages()
            .values()
            .map(|page_id| {
                let page = document.get_dictionary(*page_id).unwrap();
                let media = read_box(document, page, b"MediaBox").unwrap().unwrap();
                (media.width().round() as i64, media.height().round() as i64)
            })
            .collect()
    }

    #[test]
    fn single_view_puts_each_selected_page_on_its_own_sheet_in_page_order() {
        let mut document = page_document(&[(letter(), 0), (letter(), 90), (letter(), 0)]);
        build_print_layout(
            &mut document,
            Some(&[3, 2, 3, 9]),
            PrintViewMode::Single,
            PrintOrientation::Auto,
        )
        .unwrap();

        // Page 2 is turned a quarter, so it displays landscape.
        assert_eq!(sheet_sizes(&document), vec![(1118, 864), PAGE_SHEET]);
    }

    #[test]
    fn facing_first_single_leaves_the_cover_alone_on_a_landscape_sheet() {
        let mut document = page_document(&[(letter(), 0), (letter(), 0), (letter(), 0)]);
        build_print_layout(
            &mut document,
            None,
            PrintViewMode::FacingFirstSingle,
            PrintOrientation::Auto,
        )
        .unwrap();

        assert_eq!(sheet_sizes(&document), vec![PAIR_SHEET, PAIR_SHEET]);
        assert_eq!(
            print_spreads(3, PrintViewMode::FacingFirstSingle),
            vec![[None, Some(0)], [Some(1), Some(2)],]
        );
        assert_eq!(
            print_spreads(3, PrintViewMode::Facing),
            vec![[Some(0), Some(1)], [Some(2), None],]
        );
    }

    #[test]
    fn a_printed_pair_fills_every_common_paper_without_being_enlarged() {
        for (page_width, page_height) in [(595.28, 841.89), (612., 792.), (432., 648.)] {
            for (paper_width, paper_height) in [
                (595.28, 841.89),
                (612., 792.),
                (841.89, 1190.55),
                (792., 1224.),
            ] {
                let fit = |w: f64, h: f64| {
                    f64::min(paper_width / w, paper_height / h)
                        .max(f64::min(paper_height / w, paper_width / h))
                };
                let pair = (2. * page_width, page_height);
                let (width, height, scale) = printed_sheet(pair.0, pair.1, PrintOrientation::Auto);
                assert!(fit(width, height) < 1.);
                assert!((fit(width, height) * scale - fit(pair.0, pair.1)).abs() < 1e-9);
                let (width, height, scale) =
                    printed_sheet(pair.0, pair.1, PrintOrientation::Portrait);
                assert!(width < height);
                // As wide as the paper.
                assert!((fit(width, height) * scale * pair.0 - paper_width).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn composed_sheets_keep_the_output_profile() {
        let mut doc = page_document(&[(letter(), 0)]);
        let profile = doc.add_object(Stream::new(dictionary! { "N" => 3 }, vec![1, 2, 3]));
        let intent = doc.add_object(dictionary! { "DestOutputProfile" => profile });
        doc.catalog_mut()
            .unwrap()
            .set("OutputIntents", vec![Object::Reference(intent)]);
        build_print_layout(
            &mut doc,
            None,
            PrintViewMode::Facing,
            PrintOrientation::Auto,
        )
        .unwrap();
        let intents = doc
            .catalog()
            .unwrap()
            .get(b"OutputIntents")
            .unwrap()
            .as_array()
            .unwrap();
        let dict = doc.dereference(&intents[0]).unwrap().1.as_dict().unwrap();
        let stream = dict
            .get_deref(b"DestOutputProfile", &doc)
            .unwrap()
            .as_stream()
            .unwrap();
        assert_eq!(stream.content, [1, 2, 3]);
    }

    #[test]
    fn composed_sheets_match_display_for_choices_and_cleared_text() {
        use crate::pdf_source::viewer::read_viewer_slice;
        for (index, expected) in [
            (Some(1), (true, false)),
            (Some(9), (false, true)),
            (None, (false, false)),
        ] {
            let mut doc = page_document(&[(letter(), 0)]);
            let page = doc.get_pages()[&1];
            let font = doc.add_object(
                dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
            );
            let stored = doc.add_object(Stream::new(
                dictionary! {
                    "Subtype" => "Form", "BBox" => vec![0.into(),0.into(),200.into(),40.into()],
                    "Resources" => dictionary! { "Font" => dictionary! { "Helv" => font } },
                },
                b"BT /Helv 12 Tf 3 10 Td (B) Tj ET".to_vec(),
            ));
            let mut field = dictionary! {
                "FT" => "Tx", "V" => Object::string_literal(""), "Subtype" => "Widget", "F" => 4,
                "Rect" => vec![10.into(),10.into(),210.into(),50.into()],
                "AP" => dictionary! { "N" => stored },
            };
            if let Some(i) = index {
                field.set("FT", "Ch");
                field.set("Ff", 1 << 17);
                field.set(
                    "Opt",
                    vec![Object::string_literal("A"), Object::string_literal("B")],
                );
                field.set("I", vec![Object::Integer(i)]);
                field.set("V", Object::string_literal("B"));
            }
            let id = doc.add_object(field);
            doc.get_dictionary_mut(page)
                .unwrap()
                .set("Annots", vec![Object::Reference(id)]);
            doc.catalog_mut().unwrap().set(
                "AcroForm",
                dictionary! {
                    "NeedAppearances" => true, "Fields" => vec![Object::Reference(id)],
                    "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
                    "DR" => dictionary! { "Font" => dictionary! { "Helv" => font } },
                },
            );
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            let screen = read_viewer_slice(
                bytes.as_slice(),
                bytes.len() as u64,
                1,
                br#"{"intent":"display"}"#,
            )
            .unwrap();
            let sheet =
                print_layout_bytes(&bytes, None, PrintViewMode::Facing, PrintOrientation::Auto)
                    .unwrap();
            let paint = |bytes: &[u8]| {
                let mut pdf = Document::load_mem(bytes).unwrap();
                pdf.decompress();
                let contains = |op: &str| {
                    pdf.objects
                        .values()
                        .filter_map(|obj| obj.as_stream().ok())
                        .any(|s| String::from_utf8_lossy(&s.content).contains(op))
                };
                (contains("<42> Tj"), contains("(B) Tj"))
            };
            assert_eq!(paint(&screen), expected, "display {index:?}");
            assert_eq!(paint(&sheet.data), expected, "sheet {index:?}");
            assert_eq!(
                serde_json::from_slice::<PrintLayoutReport>(&sheet.report)
                    .unwrap()
                    .omitted_annotation_count,
                0
            );
        }
    }

    fn widget_paint(
        mut field: Dictionary,
        value: Option<Stream>,
        refresh: Option<bool>,
    ) -> (Vec<u8>, Vec<u8>) {
        let mut doc = page_document(&[(letter(), 0)]);
        let page = doc.get_pages()[&1];
        let empty = doc.add_object(Stream::new(
            dictionary! {
                "Subtype" => "Form", "BBox" => vec![0.into(),0.into(),200.into(),60.into()],
            },
            Vec::new(),
        ));

        if let Some(stream) = value {
            field.set("V", doc.add_object(stream));
        } else {
            field.set("AP", dictionary! { "N" => empty });
        }
        field.set("Subtype", "Widget");
        field.set("F", 4);
        field.set("Rect", vec![10.into(), 10.into(), 210.into(), 70.into()]);
        let id = doc.add_object(field);
        doc.get_dictionary_mut(page)
            .unwrap()
            .set("Annots", vec![Object::Reference(id)]);
        let mut form = dictionary! {
            "Fields" => vec![Object::Reference(id)],
            "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
            "DR" => dictionary! { "Font" => dictionary! {
                "Helv" => dictionary! { "Subtype" => "Type1", "BaseFont" => "Helvetica" },
            } },
        };
        if let Some(refresh) = refresh {
            form.set("NeedAppearances", refresh);
        }
        doc.catalog_mut().unwrap().set("AcroForm", form);
        let mut bytes = Vec::new();
        doc.clone().save_to(&mut bytes).unwrap();
        let screen = crate::pdf_source::viewer::read_viewer_slice(
            bytes.as_slice(),
            bytes.len() as u64,
            1,
            br#"{"intent":"display"}"#,
        )
        .unwrap();
        let mut screen = Document::load_mem(&screen).unwrap();
        screen.decompress();
        let report = build_print_layout(
            &mut doc,
            None,
            PrintViewMode::Facing,
            PrintOrientation::Auto,
        )
        .unwrap();
        assert_eq!(report.omitted_annotation_count, 0);
        let paint = |doc: &Document| {
            doc.objects
                .values()
                .filter_map(|v| v.as_stream().ok())
                .flat_map(|s| s.content.iter().copied())
                .collect()
        };
        (paint(&screen), paint(&doc))
    }

    #[test]
    fn composed_sheets_choice_without_v_uses_index_or_default() {
        for (key, value) in [
            ("I", Object::Array(vec![1.into()])),
            ("DV", Object::string_literal("B")),
        ] {
            let mut field = dictionary! {
                "FT" => "Ch", "Ff" => 1 << 17,
                "Opt" => vec![Object::string_literal("A"), Object::string_literal("B")],
            };
            field.set(key, value);
            for refresh in [None, Some(false), Some(true)] {
                let (screen, sheet) = widget_paint(field.clone(), None, refresh);
                for paint in [screen, sheet] {
                    assert_eq!(
                        String::from_utf8_lossy(&paint).contains("<42> Tj"),
                        refresh == Some(true),
                        "{key} {refresh:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn composed_sheets_preserve_multiline_stream_answers() {
        let (screen, sheet) = widget_paint(
            dictionary! { "FT" => "Tx", "Ff" => 1 << 12 },
            Some(Stream::new(Dictionary::new(), b"First\nSecond".to_vec())),
            Some(true),
        );
        for paint in [screen, sheet] {
            let text = String::from_utf8_lossy(&paint);
            assert!(text.contains("<4669727374> Tj") && text.contains("<5365636F6E64> Tj"));
        }
    }

    #[test]
    fn composed_sheets_use_current_inherited_answers() {
        for (value, old, refresh, omitted) in [
            (Some("current"), "old", true, 0),
            (Some("current"), "", true, 0),
            (Some("current"), "", false, 0),
            (None, "", true, 0),
            (Some("current"), "old", false, 0),
            (Some("invalid"), "old", true, 1),
        ] {
            let mut doc = page_document(&[(letter(), 0)]);
            let page = doc.get_pages()[&1];
            let mut field =
                dictionary! { "FT" => "Tx", "DA" => Object::string_literal("/Helv 12 Tf 0 g") };
            if let Some(v) = value {
                field.set(
                    "V",
                    if v == "invalid" {
                        Object::Integer(42)
                    } else {
                        Object::string_literal(v)
                    },
                );
            }
            let parent = doc.add_object(field);
            let ap = doc.add_object(Stream::new(
                dictionary! { "BBox" => vec![0.into(), 0.into(), 200.into(), 40.into()] },
                old.as_bytes().to_vec(),
            ));
            let widget = doc.add_object(dictionary! {
                "Subtype" => "Widget", "Parent" => parent, "F" => 4,
                "Rect" => vec![10.into(), 10.into(), 210.into(), 50.into()],
                "AP" => dictionary! { "N" => ap },
            });
            doc.get_dictionary_mut(page)
                .unwrap()
                .set("Annots", vec![Object::Reference(widget)]);
            doc.catalog_mut().unwrap().set(
                "AcroForm",
                dictionary! {
                    "NeedAppearances" => refresh, "Fields" => vec![Object::Reference(parent)],
                    "DR" => dictionary! { "Font" => dictionary! {
                        "Helv" => dictionary! { "Subtype" => "Type1", "BaseFont" => "Helvetica" },
                    } },
                },
            );
            let report = build_print_layout(
                &mut doc,
                None,
                PrintViewMode::Facing,
                PrintOrientation::Auto,
            )
            .unwrap();
            assert_eq!(report.omitted_annotation_count, omitted);
            assert_eq!(
                doc.objects
                    .values()
                    .filter_map(|v| v.as_stream().ok())
                    .any(|s| s.content == b"old"),
                !refresh && !old.is_empty()
            );
            let text = doc
                .objects
                .values()
                .filter_map(|v| v.as_stream().ok())
                .any(|s| String::from_utf8_lossy(&s.content).contains("<63757272656E74> Tj"));
            assert_eq!(text, value == Some("current") && refresh);
        }
    }

    #[test]
    fn flattens_printable_appearances_at_their_rect_in_page_space() {
        let mut document = page_document(&[(letter(), 0)]);
        let page_id = *document.get_pages().get(&1).unwrap();
        let mut annotations = Vec::new();
        for (flags, rect) in [(4, [100, 400, 300, 500]), (6, [10, 10, 20, 20])] {
            let appearance = document.add_object(Stream::new(
                Dictionary::from_iter([(
                    "BBox",
                    Object::Array([0, 0, 100, 50].map(Object::Integer).to_vec()),
                )]),
                b"1 0 0 rg 0 0 100 50 re f".to_vec(),
            ));
            annotations.push(Object::Reference(document.add_object(
                Dictionary::from_iter([
                    ("Subtype", Object::Name(b"FreeText".to_vec())),
                    ("F", Object::Integer(flags)),
                    ("Rect", Object::Array(rect.map(Object::Integer).to_vec())),
                    ("CA", Object::Real(0.5)),
                    (
                        "AP",
                        Object::Dictionary(Dictionary::from_iter([(
                            "N",
                            Object::Reference(appearance),
                        )])),
                    ),
                ]),
            )));
        }
        annotations.push(Object::Reference(document.add_object(lopdf::dictionary! {
            "Subtype" => "Text",
            "Name" => "Note",
            "F" => 4,
            "Rect" => vec![400.into(), 500.into(), 420.into(), 520.into()],
            "C" => vec![1.into(), 1.into(), 0.into()],
        })));
        annotations.push(Object::Reference(document.add_object(lopdf::dictionary! {
            "Subtype" => "FreeText",
            "F" => 4,
            "Rect" => vec![100.into(), 200.into(), 300.into(), 280.into()],
            "Contents" => Object::string_literal(encode_pdf_text_string("Foreign FreeText\nПривет мир")),
            "DA" => Object::string_literal("/Helvetica 18 Tf 1 0 0 rg"),
        })));
        let blank = document.add_object(Stream::new(
            dictionary! { "BBox" => vec![0.into(), 0.into(), 1.into(), 1.into()] },
            Vec::new(),
        ));
        let popup = document.add_object(dictionary! { "Subtype" => "Popup" });
        annotations.push(Object::Reference(document.add_object(dictionary! {
            "Subtype" => "FreeText",
            "F" => 4,
            "Rect" => vec![100.into(), 100.into(), 100.01.into(), 100.01.into()],
            "Contents" => Object::string_literal("Legacy popup note must stay invisible"),
            "Popup" => popup,
            "AP" => dictionary! { "N" => blank },
        })));
        let page = document.get_dictionary_mut(page_id).unwrap();
        page.set("Annots", Object::Array(annotations));
        page.set(
            "CropBox",
            Object::Array([50, 60, 500, 700].map(Object::Integer).to_vec()),
        );

        let report = build_print_layout(
            &mut document,
            None,
            PrintViewMode::Single,
            PrintOrientation::Auto,
        )
        .unwrap();
        assert_eq!(report, PrintLayoutReport::default());

        let sheet_id = *document.get_pages().get(&1).unwrap();
        let sheet = document.get_dictionary(sheet_id).unwrap();
        let form_id = sheet
            .get(b"Resources")
            .and_then(Object::as_dict)
            .and_then(|resources| resources.get(b"XObject"))
            .and_then(Object::as_dict)
            .and_then(|xobjects| xobjects.get(b"P0"))
            .and_then(Object::as_reference)
            .unwrap();
        let form = document.get_object(form_id).unwrap().as_stream().unwrap();
        let form_content = String::from_utf8(form.decompressed_content().unwrap()).unwrap();
        // Annotations stay outside the page Form so they do not inherit page /Group.
        assert!(!form_content.contains("PrintAnnot"));
        let sheet_contents_id = sheet.get(b"Contents").unwrap().as_reference().unwrap();
        let sheet_stream = document
            .get_object(sheet_contents_id)
            .unwrap()
            .as_stream()
            .unwrap();
        let content = String::from_utf8(sheet_stream.decompressed_content().unwrap()).unwrap();
        // Annotations paint at sheet level above /P0 Do, clipped to the page CropBox.
        let page_do_pos = content.find("/P0 Do Q").unwrap();
        let annot0_pos = content
            .find("q /PrintAnnot0 gs 100 400 200 100 re W n 2 0 0 2 100 400 cm /PrintAnnot0 Do Q")
            .unwrap();
        assert!(annot0_pos > page_do_pos);
        assert!(content.contains("50 60 450 640 re W n"));
        assert!(content.contains("400 500 20 20 re W n 1 0 0 1 400 500 cm /PrintAnnot1 Do Q"));
        assert!(content.contains("100 200 200 80 re W n 1 0 0 1 0 0 cm /PrintAnnot2 Do Q"));
        assert_eq!(content.matches(" Do Q").count(), 4);
        let resources = resolved_dictionary(&document, sheet.get(b"Resources").ok()).unwrap();
        let xobjects = resolved_dictionary(&document, resources.get(b"XObject").ok()).unwrap();
        let appearance = |name| {
            let id = xobjects.get(name).unwrap().as_reference().unwrap();
            document.get_object(id).unwrap().as_stream().unwrap()
        };
        assert_eq!(
            appearance(b"PrintAnnot0").content,
            b"1 0 0 rg 0 0 100 50 re f"
        );
        let text = appearance(b"PrintAnnot2");
        let text_content = String::from_utf8(text.content.clone()).unwrap();
        assert!(text_content.contains("1 0 0 rg"));
        assert!(text_content.contains(
            "/ActualText <FEFF0046006F0072006500690067006E002000460072006500650054006500780074>"
        ));
        assert!(text_content.contains("/ActualText <FEFF041F044004380432043504420020043C04380440>"));
        assert!(sheet.get(b"Annots").is_err());
    }

    #[test]
    fn a_page_split_across_streams_keeps_its_order_within_one_stream_ceiling() {
        let split_page = |parts: Vec<Vec<u8>>| {
            let mut document = page_document(&[(letter(), 0)]);
            let page_id = *document.get_pages().get(&1).unwrap();
            let contents = parts
                .into_iter()
                .map(|part| {
                    Object::Reference(document.add_object(Stream::new(Dictionary::new(), part)))
                })
                .collect();
            document
                .get_dictionary_mut(page_id)
                .unwrap()
                .set("Contents", Object::Array(contents));
            document
        };

        let mut document = split_page(vec![b"0 0 1 rg".to_vec(), b"0 0 10 10 re f".to_vec()]);
        build_print_layout(
            &mut document,
            None,
            PrintViewMode::Single,
            PrintOrientation::Auto,
        )
        .unwrap();
        let sheet_id = *document.get_pages().get(&1).unwrap();
        let form_id = document
            .get_dictionary(sheet_id)
            .and_then(|sheet| sheet.get(b"Resources"))
            .and_then(Object::as_dict)
            .and_then(|resources| resources.get(b"XObject"))
            .and_then(Object::as_dict)
            .and_then(|xobjects| xobjects.get(b"P0"))
            .and_then(Object::as_reference)
            .unwrap();
        let form = document.get_object(form_id).unwrap().as_stream().unwrap();
        assert_eq!(
            form.decompressed_content().unwrap(),
            b"q\n0 0 1 rg\n0 0 10 10 re f\nQ\n"
        );

        // Each stream is within the per-stream ceiling; together they are not.
        let half = vec![b' '; MAX_DECOMPRESSED_PDF_STREAM_BYTES / 2 + 1];
        let mut oversized = split_page(vec![half.clone(), half]);
        let error = build_print_layout(
            &mut oversized,
            None,
            PrintViewMode::Single,
            PrintOrientation::Auto,
        )
        .unwrap_err();
        let error = error.downcast_ref::<NativeError>().unwrap();
        assert_eq!(error.code, NativeErrorCode::TooLarge);
        assert!(error.message.contains("PDF page 1 content exceeds"));
    }

    #[test]
    fn placement_turns_the_form_clockwise_into_the_displayed_box() {
        let page = PlacedPage {
            page_id: (2, 0),
            page_number: 1,
            form_id: (1, 0),
            visible_box: PdfRect {
                x1: 0.0,
                y1: 0.0,
                x2: 100.0,
                y2: 50.0,
            },
            user_unit: 1.0,
            width: 100.0,
            height: 50.0,
            rotation: 90,
        };
        let [a, b, c, d, e, f] = page.placement(10.0, 20.0, 1.0);
        let map = |x: f64, y: f64| (a * x + c * y + e, b * x + d * y + f);
        // The form's top-left corner lands on the displayed top-right corner.
        assert_eq!(map(0.0, 50.0), (60.0, 120.0));
        assert_eq!(map(100.0, 0.0), (10.0, 20.0));
    }

    #[test]
    fn optional_page_annots_reader_handles_missing_null_dangling_and_propagates_errors() {
        let missing = Dictionary::new();
        assert!(read_optional_page_annots_with(&missing, |_| unreachable!())
            .unwrap()
            .is_none());

        let direct_null = dictionary! { "Annots" => Object::Null };
        assert!(
            read_optional_page_annots_with(&direct_null, |_| unreachable!())
                .unwrap()
                .is_none()
        );

        let dangling = dictionary! { "Annots" => Object::Reference((99, 0)) };
        assert!(
            read_optional_page_annots_with(&dangling, |id| Err(
                lopdf::Error::ObjectNotFound(id).into()
            ))
            .unwrap()
            .is_none()
        );
        let strict_doc = Document::with_version("1.4");
        assert!(crate::page_annotation_array(&strict_doc, &dangling).is_err());

        let wrong_type = dictionary! { "Annots" => Object::Integer(42) };
        assert!(read_optional_page_annots_with(&wrong_type, |_| unreachable!()).is_err());

        let cyclic_ref = Object::Reference((7, 0));
        let cyclic_page = dictionary! { "Annots" => cyclic_ref.clone() };
        assert!(read_optional_page_annots_with(&cyclic_page, |_| Ok(&cyclic_ref)).is_err());

        let io_page = dictionary! { "Annots" => Object::Reference((8, 0)) };
        let err = read_optional_page_annots_with(&io_page, |_| {
            Err(lopdf::Error::IO(std::io::Error::other("injected read failure")).into())
        })
        .unwrap_err();
        assert!(matches!(
            err.downcast_ref::<lopdf::Error>(),
            Some(lopdf::Error::IO(_))
        ));
    }

    #[test]
    fn composed_print_freezes_ve_ocmd_in_indirect_properties_and_xobject_dicts() {
        let mut document = page_document(&[(letter(), 0)]);
        let page_id = *document.get_pages().get(&1).unwrap();
        let on_ocg = document.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("AlwaysOn"),
        });
        let hidden_indirect_ocmd = document.add_object(dictionary! {
            "Type" => "OCMD",
            "OCGs" => vec![on_ocg.into()],
            "P" => "AnyOn",
            "VE" => vec![Object::Name(b"Not".to_vec()), on_ocg.into()],
        });
        let nested_hidden_ocmd = document.add_object(dictionary! {
            "Type" => "OCMD",
            "OCGs" => vec![on_ocg.into()],
            "P" => "AnyOn",
            "VE" => vec![Object::Name(b"Not".to_vec()), on_ocg.into()],
        });
        let nested_form = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                "OC" => nested_hidden_ocmd,
            },
            b"1 0 0 rg 0 0 10 10 re f".to_vec(),
        ));
        let indirect_properties = document.add_object(dictionary! {
            "Layer1" => hidden_indirect_ocmd,
            "Layer2" => dictionary! {
                "Type" => "OCMD",
                "OCGs" => vec![on_ocg.into()],
                "P" => "AnyOn",
                "VE" => vec![Object::Name(b"Not".to_vec()), on_ocg.into()],
            },
        });
        let indirect_xobjects = document.add_object(dictionary! {
            "Fm1" => nested_form,
        });
        document.get_dictionary_mut(page_id).unwrap().set(
            "Resources",
            dictionary! {
                "Properties" => indirect_properties,
                "XObject" => indirect_xobjects,
            },
        );
        let catalog_id = document
            .trailer
            .get(b"Root")
            .unwrap()
            .as_reference()
            .unwrap();
        document.get_dictionary_mut(catalog_id).unwrap().set(
            "OCProperties",
            dictionary! {
                "OCGs" => vec![on_ocg.into()],
                "D" => dictionary! {
                    "BaseState" => "ON",
                    "OFF" => Vec::<Object>::new(),
                },
            },
        );

        build_print_layout(
            &mut document,
            None,
            PrintViewMode::Single,
            PrintOrientation::Portrait,
        )
        .unwrap();

        let assert_frozen_hidden = |dict: &Dictionary, label: &str| {
            assert!(
                !dict.has(b"VE"),
                "{label}: /VE must be removed after freezing"
            );
            assert_eq!(
                dict.get(b"P").unwrap().as_name().unwrap(),
                b"AnyOn",
                "{label}: hidden OCMD must freeze to /P /AnyOn over the OFF gate OCG"
            );
            let ocgs = dict.get(b"OCGs").unwrap().as_array().unwrap();
            assert_eq!(ocgs.len(), 1, "{label}: expected single gate OCG");
            assert_ne!(
                ocgs[0].as_reference().unwrap(),
                on_ocg,
                "{label}: must point to the OFF gate OCG, not the ON source OCG"
            );
        };

        assert_frozen_hidden(
            document.get_dictionary(hidden_indirect_ocmd).unwrap(),
            "indirect /Properties /Layer1 OCMD",
        );
        assert_frozen_hidden(
            document.get_dictionary(nested_hidden_ocmd).unwrap(),
            "indirect /XObject /Fm1 /OC OCMD",
        );
        let props_dict = document.get_dictionary(indirect_properties).unwrap();
        let inline_ocmd = props_dict.get(b"Layer2").unwrap().as_dict().unwrap();
        assert_frozen_hidden(inline_ocmd, "indirect /Properties inline /Layer2 OCMD");
    }

    #[test]
    fn composed_print_keeps_no_rotate_pivot_when_callout_expands_rect() {
        let build_sheet_content = |with_callout: bool| {
            let mut document = page_document(&[(letter(), 90)]);
            let page_id = *document.get_pages().get(&1).unwrap();
            let mut annot = dictionary! {
                "Type" => "Annot",
                "Subtype" => "FreeText",
                "F" => ANNOTATION_FLAG_PRINT | ANNOTATION_FLAG_NO_ROTATE,
                "Rect" => vec![40.into(), 100.into(), 140.into(), 150.into()],
                "Contents" => Object::string_literal("Callout note"),
                "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
            };
            if with_callout {
                annot.set("IT", Object::Name(b"FreeTextCallout".to_vec()));
                annot.set(
                    "CL",
                    vec![
                        27.into(),
                        125.into(),
                        34.into(),
                        125.into(),
                        40.into(),
                        125.into(),
                    ],
                );
            }
            let annot_id = document.add_object(annot);
            document
                .get_dictionary_mut(page_id)
                .unwrap()
                .set("Annots", vec![annot_id.into()]);
            build_print_layout(
                &mut document,
                None,
                PrintViewMode::Single,
                PrintOrientation::Portrait,
            )
            .unwrap();
            let sheet_id = *document.get_pages().get(&1).unwrap();
            let sheet = document.get_dictionary(sheet_id).unwrap();
            let contents_id = sheet.get(b"Contents").unwrap().as_reference().unwrap();
            let stream = document
                .get_object(contents_id)
                .unwrap()
                .as_stream()
                .unwrap();
            String::from_utf8(stream.decompressed_content().unwrap()).unwrap()
        };

        let without_callout = build_sheet_content(false);
        let with_callout = build_sheet_content(true);

        // Original Rect is [40 100 140 150] -> pivot (40, 150) on 90° page -> [0 1 -1 0 190 110].
        assert!(
            without_callout.contains("0 1 -1 0 190 110 cm 40 100 100 50 re W n"),
            "unexpected baseline sheet content: {without_callout}"
        );
        assert!(
            with_callout.contains("0 1 -1 0 190 110 cm "),
            "callout expansion moved the NoRotate pivot: {with_callout}"
        );
        assert!(
            !with_callout.contains("0 1 -1 0 177 123 cm"),
            "NoRotate pivot must not shift to expanded rect corner: {with_callout}"
        );
        // Clip rect expands left past x=40 to cover the callout endpoint at x=27.
        assert!(
            !with_callout.contains("0 1 -1 0 190 110 cm 40 100 100 50 re W n"),
            "expanded callout clip rect should cover the callout unclipped: {with_callout}"
        );
    }

    #[test]
    fn composed_print_preserves_exact_f64_page_boxes_via_source_pdf() {
        let mut raw = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let objects: &[(u32, &str)] = &[
            (1, "<< /Type /Catalog /Pages 2 0 R >>"),
            (2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>"),
            (
                3,
                "<< /Type /Page /Parent 2 0 R /MediaBox [12345678.01 12345678.01 12345678.26 12345678.26] /Resources << /Font << /F1 7 0 R >> >> /Contents 5 0 R >>",
            ),
            (
                4,
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 120] /Resources << /Font << /F1 7 0 R >> >> /Contents 6 0 R >>",
            ),
            (
                5,
                "<< /Length 24 >>\nstream\n0 0 1 rg 0 0 10 10 re f\n\nendstream",
            ),
            (
                6,
                "<< /Length 24 >>\nstream\n1 0 0 rg 0 0 10 10 re f\n\nendstream",
            ),
            (7, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
        ];
        let mut offsets = [0usize; 8];
        for &(id, body) in objects {
            offsets[id as usize] = raw.len();
            raw.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
        }
        let xref_offset = raw.len();
        raw.extend_from_slice(b"xref\n0 8\n0000000000 65535 f \n");
        for offset in offsets.iter().skip(1) {
            raw.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        raw.extend_from_slice(
            format!("trailer\n<< /Size 8 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n")
                .as_bytes(),
        );

        let dir = std::env::temp_dir().join(format!(
            "evb-print-s3-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let in_path = dir.join("in.pdf");
        let out_path = dir.join("out.pdf");
        std::fs::write(&in_path, &raw).unwrap();

        let report = write_print_layout_path(
            &in_path,
            &out_path,
            PrintViewMode::Facing,
            PrintOrientation::Auto,
        )
        .unwrap();
        assert_eq!(report, PrintLayoutReport::default());

        let assert_exact_f64_output = |out_bytes: &[u8], label: &str| {
            let out_text = String::from_utf8_lossy(out_bytes);
            assert!(
                out_text.contains("12345678.01") && out_text.contains("12345678.26"),
                "{label}: composed output lost exact f64 /BBox spellings"
            );
            assert!(
                out_text.contains("-12345678.01"),
                "{label}: composed output lost exact f64 /Matrix translation spellings"
            );

            let source =
                SourcePdf::open_plaintext(out_bytes, u64::try_from(out_bytes.len()).unwrap())
                    .unwrap();
            let sheet_id = *source.page_ids().get(&1).unwrap();
            let sheet = source.dictionary(sheet_id).unwrap();
            let p0_id = source
                .resolved(sheet.get(b"Resources").unwrap())
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"XObject")
                .and_then(|v| {
                    source
                        .resolved(v)
                        .map_err(|_| lopdf::Error::DictKey("XObject".into()))
                })
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"P0")
                .unwrap()
                .as_reference()
                .unwrap();
            let p0 = source.object(p0_id).unwrap().as_stream().unwrap();
            let bbox = p0.dict.get(b"BBox").unwrap().as_array().unwrap();
            let read_spelling_f64 = |key: &[u8], idx: usize, obj: &Object| -> f64 {
                let mut path = Vec::new();
                path_key(&mut path, key);
                path_index(&mut path, idx);
                match obj {
                    Object::Real(v) => source
                        .spelling(p0_id, &path, *v)
                        .unwrap()
                        .parse::<f64>()
                        .unwrap(),
                    Object::Integer(i) => *i as f64,
                    other => panic!("{label}: unexpected number {other:?}"),
                }
            };
            let x1 = read_spelling_f64(b"BBox", 0, &bbox[0]);
            let y1 = read_spelling_f64(b"BBox", 1, &bbox[1]);
            let x2 = read_spelling_f64(b"BBox", 2, &bbox[2]);
            let y2 = read_spelling_f64(b"BBox", 3, &bbox[3]);
            assert!((x1 - 12345678.01).abs() < 1e-6, "{label}: x1={x1}");
            assert!((y1 - 12345678.01).abs() < 1e-6, "{label}: y1={y1}");
            assert!((x2 - 12345678.26).abs() < 1e-6, "{label}: x2={x2}");
            assert!((y2 - 12345678.26).abs() < 1e-6, "{label}: y2={y2}");
            assert!((x2 - x1) > 0.24 && (y2 - y1) > 0.24, "{label}");
            let matrix = p0.dict.get(b"Matrix").unwrap().as_array().unwrap();
            let tx = read_spelling_f64(b"Matrix", 4, &matrix[4]);
            let ty = read_spelling_f64(b"Matrix", 5, &matrix[5]);
            assert!((tx - (-12345678.01)).abs() < 1e-6, "{label}: tx={tx}");
            assert!((ty - (-12345678.01)).abs() < 1e-6, "{label}: ty={ty}");
        };

        let out_bytes = std::fs::read(&out_path).unwrap();
        assert_exact_f64_output(&out_bytes, "desktop-path");

        let browser = print_layout_bytes(
            &raw,
            Some(&[]),
            PrintViewMode::Facing,
            PrintOrientation::Auto,
        )
        .unwrap();
        assert_eq!(browser.page_count, 1);
        assert_exact_f64_output(&browser.data, "browser-wasm");

        let mut host_sink = Vec::new();
        let (host_pages, _) = write_composed_print_layout_to_source(
            raw.as_slice(),
            u64::try_from(raw.len()).unwrap(),
            &[],
            PrintViewMode::Facing,
            PrintOrientation::Auto,
            &mut host_sink,
        )
        .unwrap();
        assert_eq!(host_pages, 1);
        assert_exact_f64_output(&host_sink, "host-file-wasm");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn composed_print_preserves_effective_pdf_version_for_catalog_version_and_jpx() {
        let mut document = page_document(&[(letter(), 0)]);
        document.version = "1.4".to_string();
        let catalog_id = document
            .trailer
            .get(b"Root")
            .unwrap()
            .as_reference()
            .unwrap();
        document
            .get_dictionary_mut(catalog_id)
            .unwrap()
            .set("Version", Object::Name(b"1.5".to_vec()));
        let page_id = *document.get_pages().get(&1).unwrap();
        let jpx_image = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "JPXDecode",
            },
            vec![0x00, 0x00, 0x00, 0x0C],
        ));
        document.get_dictionary_mut(page_id).unwrap().set(
            "Resources",
            dictionary! { "XObject" => dictionary! { "Im0" => jpx_image } },
        );

        build_print_layout(
            &mut document,
            None,
            PrintViewMode::Single,
            PrintOrientation::Portrait,
        )
        .unwrap();
        assert_eq!(document.effective_pdf_version(), Some((1, 5)));
        assert_eq!(document.version, "1.5");

        // Higher PDF versions (such as 2.0) must never be downgraded.
        let mut pdf20 = page_document(&[(letter(), 0)]);
        pdf20.version = "2.0".to_string();
        let pdf20_root = pdf20.trailer.get(b"Root").unwrap().as_reference().unwrap();
        pdf20
            .get_dictionary_mut(pdf20_root)
            .unwrap()
            .set("Version", Object::Name(b"1.5".to_vec()));
        build_print_layout(
            &mut pdf20,
            None,
            PrintViewMode::Single,
            PrintOrientation::Portrait,
        )
        .unwrap();
        assert_eq!(pdf20.effective_pdf_version(), Some((2, 0)));
        assert_eq!(pdf20.version, "2.0");
    }
}
