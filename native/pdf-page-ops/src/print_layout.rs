use super::*;
use crate::catalog::{merge_optional_content, OptionalContentMode, OptionalContentSource};
use crate::split_pages::PdfMatrix;
use serde::Serialize;

// Composed sheets retain each generated page form until the final write.
// Bound that RAM separately from the temporary decode buffer for one page.
const MAX_PRINT_FORM_BYTES: usize = 128 * 1024 * 1024;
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
pub(crate) use print_annotations::write_print_appearances_to_source;
use print_annotations::*;
pub(crate) use viewer_flatten::flatten_viewer_appearances;

pub(crate) use crate::print_sheet::{
    multiply_affine, plan_sheets, PrintDirection, PrintOrientation, PrintPaper, PrintScaling,
    PrintViewMode, SheetRect, SlotPlacement, TargetPaper,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PrintLayoutOptions {
    pub(crate) view_mode: PrintViewMode,
    pub(crate) orientation: PrintOrientation,
    pub(crate) scaling: PrintScaling,
    pub(crate) direction: PrintDirection,
    pub(crate) target: TargetPaper,
}

impl PrintLayoutOptions {
    fn legacy(view_mode: PrintViewMode, orientation: PrintOrientation) -> Self {
        Self {
            view_mode,
            orientation,
            scaling: PrintScaling::Fit,
            direction: PrintDirection::Ltr,
            target: TargetPaper::LegacyA4,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WirePrintPaper {
    width: f64,
    height: f64,
    #[serde(default)]
    margin_left: f64,
    #[serde(default)]
    margin_right: f64,
    #[serde(default)]
    margin_top: f64,
    #[serde(default)]
    margin_bottom: f64,
}

impl WirePrintPaper {
    fn into_print_paper(self) -> Result<PrintPaper> {
        if !self.width.is_finite()
            || self.width <= 0.0
            || !self.height.is_finite()
            || self.height <= 0.0
        {
            return Err("Print paper width and height must be positive finite numbers".into());
        }
        for margin in [
            self.margin_left,
            self.margin_right,
            self.margin_top,
            self.margin_bottom,
        ] {
            if !margin.is_finite() || margin < 0.0 {
                return Err("Print paper margins must be non-negative finite numbers".into());
            }
        }
        if self.margin_left + self.margin_right >= self.width
            || self.margin_top + self.margin_bottom >= self.height
        {
            return Err("Print margins leave no printable area".into());
        }
        Ok(PrintPaper {
            width: self.width,
            height: self.height,
            margin_left: self.margin_left,
            margin_right: self.margin_right,
            margin_top: self.margin_top,
            margin_bottom: self.margin_bottom,
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum WireTargetPaper {
    Natural,
    FixedSheet { paper: WirePrintPaper },
    FixedFeed { paper: WirePrintPaper },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WirePrintLayoutOptions {
    view_mode: String,
    orientation: String,
    scaling: Option<String>,
    direction: Option<String>,
    target: Option<WireTargetPaper>,
}

fn parse_print_layout_options(tail: &[u8]) -> Result<(PrintLayoutOptions, bool)> {
    let text = std::str::from_utf8(tail).map_err(|_| "Print layout options must be UTF-8 text")?;
    let trimmed = text.trim();
    if trimmed.starts_with('{') {
        let wire: WirePrintLayoutOptions = serde_json::from_str(trimmed)
            .map_err(|error| format!("Invalid print layout JSON options: {error}"))?;
        let view_mode = PrintViewMode::parse(&wire.view_mode)?;
        let orientation = PrintOrientation::parse(&wire.orientation)?;
        let scaling = match wire.scaling.as_deref() {
            Some(value) => PrintScaling::parse(value)?,
            None => PrintScaling::ShrinkToFit,
        };
        let direction = match wire.direction.as_deref() {
            Some(value) => PrintDirection::parse(value)?,
            None => PrintDirection::Ltr,
        };
        let target = match wire.target {
            None | Some(WireTargetPaper::Natural) => TargetPaper::Natural,
            Some(WireTargetPaper::FixedSheet { paper }) => {
                TargetPaper::FixedSheet(paper.into_print_paper()?)
            }
            Some(WireTargetPaper::FixedFeed { paper }) => {
                TargetPaper::FixedFeed(paper.into_print_paper()?)
            }
        };
        return Ok((
            PrintLayoutOptions {
                view_mode,
                orientation,
                scaling,
                direction,
                target,
            },
            false,
        ));
    }
    let (view_mode, orientation) = text
        .split_once(' ')
        .ok_or("Print layout options need a view mode and an orientation")?;
    Ok((
        PrintLayoutOptions::legacy(
            PrintViewMode::parse(view_mode)?,
            PrintOrientation::parse(orientation)?,
        ),
        true,
    ))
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
}

impl PrintLayoutReport {
    pub(super) fn record_omission(
        &mut self,
        page_number: u32,
        annotation_index: u32,
        reason: PrintAnnotationOmissionReason,
    ) {
        self.omitted_annotation_count = self.omitted_annotation_count.saturating_add(1);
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

    fn place_in_slot(&self, slot: &SlotPlacement) -> [f64; 6] {
        multiply_affine(slot.matrix(), self.placement(0.0, 0.0, 1.0))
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

type PrintStreamSource<'a, S> = (&'a S, &'a HashMap<ObjectId, (u64, u64)>);

fn write_composed_print_document<S: ByteSource, W: Write>(
    document: &Document,
    source_reals: Option<&HashMap<ObjectId, RealSpellings>>,
    output_reals: &HashMap<ObjectId, RealSpellings>,
    source_streams: Option<PrintStreamSource<'_, S>>,
    writer: W,
) -> Result<W> {
    write_document(
        document,
        |id| {
            source_streams.and_then(|(source, streams)| {
                streams.get(&id).map(|&(offset, len)| (source, offset, len))
            })
        },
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
        source_reals,
        &mut output_reals,
        None::<PrintStreamSource<'_, &[u8]>>,
        None,
        PrintLayoutOptions::legacy(view_mode, orientation),
    )?;
    let mut output = AtomicOutput::create(output_path)?;
    let mut writer = write_composed_print_document(
        &document,
        source_reals,
        &output_reals,
        None::<PrintStreamSource<'_, &[u8]>>,
        std::io::BufWriter::with_capacity(1 << 20, output.file_mut()?),
    )?;
    writer.flush().map_err(io_domain_error)?;
    drop(writer);
    output.publish_if_unchanged()?;
    Ok(report)
}

fn write_composed_print_layout_to_source<S: ByteSource, W: Write>(
    source: S,
    len: u64,
    pages: &[u32],
    options: PrintLayoutOptions,
    sink: W,
) -> Result<(u32, Vec<u8>)> {
    use evb_pdf_reader::pdf_source::RangeCacheSource;

    let selected = if pages.is_empty() { None } else { Some(pages) };
    match SourcePdf::open_plaintext(RangeCacheSource::new(&source), len) {
        Ok(source_pdf) => {
            assert_plaintext_base(
                &source_pdf.document,
                "Encrypted PDFs cannot be laid out for printing",
            )?;
            let stream_ranges: HashMap<ObjectId, (u64, u64)> = source_pdf
                .stream_ids()
                .into_iter()
                .filter_map(|id| {
                    source_pdf
                        .stream_range(id)
                        .map(|(_, offset, stream_len)| (id, (offset, stream_len)))
                })
                .collect();
            let page_ids = source_pdf.document.get_pages();
            let page_numbers = normalize_print_page_numbers(selected, page_ids.len());
            let selected_page_ids: Vec<ObjectId> = page_numbers
                .iter()
                .filter_map(|number| page_ids.get(number).copied())
                .collect();
            let source_reals = source_pdf.reals().clone();
            let mut document = source_pdf.document;
            hydrate_composed_print_streams(
                &mut document,
                &source,
                &stream_ranges,
                &selected_page_ids,
            );
            let mut output_reals = HashMap::new();
            let report = build_print_layout_with_spellings(
                &mut document,
                Some(&source_reals),
                &mut output_reals,
                Some((&source, &stream_ranges)),
                selected,
                options,
            )?;
            let pages_out = page_count(&document);
            let writer = write_composed_print_document(
                &document,
                Some(&source_reals),
                &output_reals,
                Some((&source, &stream_ranges)),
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
        Err(error) => {
            if error.downcast_ref::<NativeError>().is_some_and(|e| {
                matches!(
                    e.code,
                    NativeErrorCode::Encrypted | NativeErrorCode::NeedsPassword
                )
            }) || SourcePdf::trailer_encrypt_entry(&RangeCacheSource::new(&source), len)
                .ok()
                .flatten()
                .is_some()
            {
                return Err(domain_error(
                    NativeErrorCode::Encrypted,
                    "Encrypted PDFs cannot be laid out for printing",
                ));
            }
            if error
                .downcast_ref::<NativeError>()
                .is_some_and(|e| e.code == NativeErrorCode::TooLarge)
                || len > PRINT_LAYOUT_LOAD_POLICY.max_encoded_bytes() as u64
            {
                return Err(classify_pdf_load_error(
                    error,
                    "Failed to parse PDF structure",
                ));
            }
            // Damaged-xref fallback for files within the eager recovery budget.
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
            let mut document = load_pdf_bytes_with_policy(&data, PRINT_LAYOUT_LOAD_POLICY)
                .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
            let source_pdf = SourcePdf::open_plaintext(data.as_slice(), len).ok();
            let source_reals = source_pdf.as_ref().map(SourcePdf::reals);
            let mut output_reals = HashMap::new();
            let report = build_print_layout_with_spellings(
                &mut document,
                source_reals,
                &mut output_reals,
                None::<PrintStreamSource<'_, &[u8]>>,
                selected,
                options,
            )?;
            let pages_out = page_count(&document);
            let writer = write_composed_print_document(
                &document,
                source_reals,
                &output_reals,
                None::<PrintStreamSource<'_, &[u8]>>,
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
    }
}

pub(crate) fn print_layout_to_source<S: ByteSource, W: Write>(
    source: S,
    len: u64,
    pages: &[u32],
    tail: &[u8],
    append_revision: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
    sink: W,
) -> Result<(u32, bool, Vec<u8>)> {
    let (options, is_legacy) = parse_print_layout_options(tail)?;
    let appearance_only = pages.is_empty()
        && options.view_mode == PrintViewMode::Single
        && if is_legacy {
            options.orientation == PrintOrientation::Auto
        } else {
            options.target == TargetPaper::Natural
        };
    if appearance_only {
        let (pages_out, changed) = write_print_appearances_to_source(source, len, append_revision)?;
        return Ok((
            pages_out,
            changed,
            serde_json::to_vec(&PrintLayoutReport::default())?,
        ));
    }
    let (pages_out, report) =
        write_composed_print_layout_to_source(source, len, pages, options, sink)?;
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
        source_reals,
        &mut output_reals,
        None::<PrintStreamSource<'_, &[u8]>>,
        pages,
        PrintLayoutOptions::legacy(view_mode, orientation),
    )?;
    let page_count = page_count(&document);
    let ((), bytes) = write_bounded_pdf_bytes(|writer| {
        let mut writer = write_composed_print_document(
            &document,
            source_reals,
            &output_reals,
            None::<PrintStreamSource<'_, &[u8]>>,
            writer,
        )?;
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
    build_print_layout_with_spellings(
        document,
        None,
        &mut output_reals,
        None::<PrintStreamSource<'_, &[u8]>>,
        pages,
        PrintLayoutOptions::legacy(view_mode, orientation),
    )
}

fn build_print_layout_with_spellings<S: ByteSource>(
    document: &mut Document,
    source_reals: Option<&HashMap<ObjectId, RealSpellings>>,
    output_reals: &mut HashMap<ObjectId, RealSpellings>,
    source_streams: Option<PrintStreamSource<'_, S>>,
    pages: Option<&[u32]>,
    options: PrintLayoutOptions,
) -> Result<PrintLayoutReport> {
    assert_plaintext_base(document, "Encrypted PDFs cannot be laid out for printing")?;
    let effective_version = effective_composed_pdf_version(document);
    let mut oc_context = PrintOcContext::from_source_catalog(document)?;
    let page_ids = document.get_pages();
    let page_numbers = normalize_print_page_numbers(pages, page_ids.len());
    if page_numbers.is_empty() {
        return Err("PDF print layout produced no pages".into());
    }
    let stream_map = source_streams.map(|(_, map)| map);
    let mut placed = Vec::with_capacity(page_numbers.len());
    let mut form_bytes_left = MAX_PRINT_FORM_BYTES;
    let mut fonts = PrintFonts::default();
    let mut report = PrintLayoutReport::default();
    let mut omitted_in_pass1 = HashSet::new();
    let mut no_rotate_anchor_rects = HashMap::new();
    for &page_number in &page_numbers {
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
            WidgetMode::Source,
            stream_map,
        )?;
        placed.push(embed_page_as_form(
            document,
            source_reals,
            output_reals,
            source_streams,
            page_id,
            page_number,
            &mut form_bytes_left,
        )?);
    }
    fonts.embed(document)?;

    let pages_id = document.new_object_id();
    let mut sheet_ids = Vec::new();
    let page_sizes: Vec<(f64, f64)> = placed.iter().map(PlacedPage::display_size).collect();
    let clip_mode = match options.target {
        TargetPaper::LegacyA4 | TargetPaper::Natural => SheetClipMode::None,
        TargetPaper::FixedSheet(_) => SheetClipMode::ContentStream,
        TargetPaper::FixedFeed(_) => SheetClipMode::CropBox,
    };
    for plan in plan_sheets(
        &page_sizes,
        options.view_mode,
        options.direction,
        options.orientation,
        options.scaling,
        options.target,
    ) {
        if options.scaling == PrintScaling::ActualSize
            && (plan.content.width > plan.printable.width
                || plan.content.height > plan.printable.height)
        {
            return Err("Actual size exceeds the printable area".into());
        }
        let sheet = Sheet {
            width: plan.width,
            height: plan.height,
            printable: plan.printable,
            clip_mode,
            draws: plan
                .slots
                .iter()
                .map(|slot| (slot.page_index, placed[slot.page_index].place_in_slot(slot)))
                .collect(),
        };
        sheet_ids.push(add_sheet(
            document,
            pages_id,
            sheet,
            &placed,
            &oc_context,
            &mut report,
            &omitted_in_pass1,
            &no_rotate_anchor_rects,
            stream_map,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SheetClipMode {
    None,
    /// Clip drawing inside the content stream while keeping `/MediaBox` full size.
    ContentStream,
    /// Emit `/CropBox` for the printable rect so downstream rasterization renders
    /// exactly the printable area without shifting physical sheet coordinates.
    CropBox,
}

struct Sheet {
    width: f64,
    height: f64,
    printable: SheetRect,
    clip_mode: SheetClipMode,
    draws: Vec<(usize, [f64; 6])>,
}

fn is_inset_printable(width: f64, height: f64, printable: SheetRect) -> bool {
    const EPS: f64 = 1e-3;
    printable.x > EPS
        || printable.y > EPS
        || (width - (printable.x + printable.width)).abs() > EPS
        || (height - (printable.y + printable.height)).abs() > EPS
}

#[allow(clippy::too_many_arguments)]
fn add_sheet(
    document: &mut Document,
    pages_id: ObjectId,
    sheet: Sheet,
    placed: &[PlacedPage],
    oc_context: &PrintOcContext,
    report: &mut PrintLayoutReport,
    omitted_in_pass1: &HashSet<(u32, u32)>,
    no_rotate_anchor_rects: &HashMap<(u32, u32), PdfRect>,
    source_streams: Option<&HashMap<ObjectId, (u64, u64)>>,
) -> Result<ObjectId> {
    let inset = is_inset_printable(sheet.width, sheet.height, sheet.printable);
    let mut content = Vec::new();
    if inset && sheet.clip_mode == SheetClipMode::ContentStream {
        content.extend(
            format!(
                "q {} re W n\n",
                format_operands(&[
                    sheet.printable.x,
                    sheet.printable.y,
                    sheet.printable.width,
                    sheet.printable.height,
                ])
            )
            .into_bytes(),
        );
    }
    let mut xobjects = Dictionary::new();
    let mut graphics_states = Dictionary::new();
    for (index, (page_index, placement)) in sheet.draws.into_iter().enumerate() {
        let placed_page = &placed[page_index];
        let name = format!("P{index}");
        content.extend(format!("q {} cm /{name} Do Q\n", format_operands(&placement)).into_bytes());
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
                source_streams,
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
    if inset && sheet.clip_mode == SheetClipMode::ContentStream {
        content.extend_from_slice(b"Q\n");
    }
    let mut resources = Dictionary::from_iter([("XObject", Object::Dictionary(xobjects))]);
    if !graphics_states.is_empty() {
        resources.set("ExtGState", Object::Dictionary(graphics_states));
    }
    let mut contents = Stream::new(Dictionary::new(), content);
    let _ = contents.compress();
    let contents_id = document.add_object(contents);
    let mut page = Dictionary::from_iter([
        ("Type", Object::Name(b"Page".to_vec())),
        ("Parent", Object::Reference(pages_id)),
        (
            "MediaBox",
            Object::Array(vec![
                Object::Integer(0),
                Object::Integer(0),
                number_object(sheet.width),
                number_object(sheet.height),
            ]),
        ),
        ("Resources", Object::Dictionary(resources)),
        ("Contents", Object::Reference(contents_id)),
    ]);
    if inset && sheet.clip_mode == SheetClipMode::CropBox {
        page.set(
            "CropBox",
            Object::Array(vec![
                number_object(sheet.printable.x),
                number_object(sheet.printable.y),
                number_object(sheet.printable.x + sheet.printable.width),
                number_object(sheet.printable.y + sheet.printable.height),
            ]),
        );
    }
    Ok(document.add_object(page))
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

fn collect_page_content_stream_ids(document: &Document, page: &Dictionary) -> Vec<ObjectId> {
    let Ok(contents_obj) = page.get(b"Contents") else {
        return Vec::new();
    };
    let mut stream_ids = Vec::new();
    let mut queue = vec![contents_obj];
    let mut seen = HashSet::new();
    while let Some(obj) = queue.pop() {
        match obj {
            Object::Reference(id) => {
                if !seen.insert(*id) {
                    continue;
                }
                if let Some(resolved) = document.objects.get(id) {
                    match resolved {
                        Object::Stream(_) => stream_ids.push(*id),
                        Object::Array(_) | Object::Reference(_) => queue.push(resolved),
                        _ => {}
                    }
                }
            }
            Object::Array(items) => queue.extend(items),
            _ => {}
        }
    }
    stream_ids
}

fn append_page_content_with_sparse_hydration<S: ByteSource>(
    document: &mut Document,
    page: &Dictionary,
    page_number: u32,
    source_streams: Option<PrintStreamSource<'_, S>>,
    content: &mut Vec<u8>,
) -> Result<()> {
    let Some((source, stream_ranges)) = source_streams else {
        return append_isolated_page_content_for_print(document, page, page_number, content);
    };
    let stream_ids = collect_page_content_stream_ids(document, page);
    let mut hydrated = Vec::new();
    let mut total_bytes = 0u64;
    let hydrate_result: Result<()> = (|| {
        for id in stream_ids {
            let Some(&(offset, byte_len)) = stream_ranges.get(&id) else {
                continue;
            };
            let is_unread = document
                .objects
                .get(&id)
                .and_then(|obj| obj.as_stream().ok())
                .is_some_and(|stream| stream.content.is_empty());
            if !is_unread || byte_len == 0 {
                continue;
            }
            total_bytes = total_bytes.saturating_add(byte_len);
            if total_bytes > MAX_DECOMPRESSED_PDF_STREAM_BYTES as u64 {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    format!(
                        "PDF page {page_number} content exceeds the {MAX_DECOMPRESSED_PDF_STREAM_BYTES}-byte print layout ceiling"
                    ),
                ));
            }
            let len_usize = usize::try_from(byte_len)?;
            let mut raw = Vec::new();
            raw.try_reserve_exact(len_usize).map_err(|_| {
                domain_error(
                    NativeErrorCode::TooLarge,
                    "PDF page content exceeds available memory",
                )
            })?;
            raw.resize(len_usize, 0);
            source.read_at(offset, &mut raw).map_err(io_domain_error)?;
            if let Some(Object::Stream(stream)) = document.objects.get_mut(&id) {
                stream.content = raw;
                stream.start_position = None;
                hydrated.push(id);
            }
        }
        append_isolated_page_content_for_print(document, page, page_number, content)
    })();
    for id in hydrated {
        if let Some(Object::Stream(stream)) = document.objects.get_mut(&id) {
            stream.content = Vec::new();
        }
    }
    hydrate_result
}

fn embed_page_as_form<S: ByteSource>(
    document: &mut Document,
    source_reals: Option<&HashMap<ObjectId, RealSpellings>>,
    output_reals: &mut HashMap<ObjectId, RealSpellings>,
    source_streams: Option<PrintStreamSource<'_, S>>,
    page_id: ObjectId,
    page_number: u32,
    form_bytes_left: &mut usize,
) -> Result<PlacedPage> {
    let (page, bounds, unit, rotation) = {
        let source_view = DocumentWithSpellings::new(document, source_reals);
        let page = materialized_page_dictionary(&source_view, page_id)?;
        let bounds = visible_box(&source_view, page_id)?;
        let unit = resolve_page_user_unit(&source_view, page_id)?;
        let rotation = resolve_page_rotation(&source_view, page_id)?;
        (page, bounds, unit, rotation)
    };
    let resources = resolved_dictionary(document, page.get(b"Resources").ok())?;
    let group = resolved_optional_group(document, &page)?;
    let mut content = b"q\n".to_vec();
    append_page_content_with_sparse_hydration(
        document,
        &page,
        page_number,
        source_streams,
        &mut content,
    )?;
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
    *form_bytes_left = form_bytes_left
        .checked_sub(form.content.capacity())
        .ok_or_else(|| {
            domain_error(
                NativeErrorCode::TooLarge,
                "This print layout would use too much memory. Print fewer pages at a time.",
            )
        })?;
    let form_id = document.add_object(form);
    if !bbox_spellings.is_empty() || !matrix_spellings.is_empty() {
        let entry = output_reals.entry(form_id).or_default();
        for (path, bits, text) in bbox_spellings.into_iter().chain(matrix_spellings) {
            entry.insert(path, (bits, text));
        }
    }
    Ok(PlacedPage {
        page_id,
        page_number,
        form_id,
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
    use super::*;
    use crate::print_sheet::print_spreads;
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

    const A4: (i64, i64) = (595, 842);
    const A4_LANDSCAPE: (i64, i64) = (842, 595);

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
        assert_eq!(sheet_sizes(&document), vec![A4_LANDSCAPE, A4]);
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

        assert_eq!(sheet_sizes(&document), vec![A4_LANDSCAPE, A4_LANDSCAPE]);
        assert_eq!(
            print_spreads(3, PrintViewMode::FacingFirstSingle, PrintDirection::Ltr),
            vec![[None, Some(0)], [Some(1), Some(2)],]
        );
        assert_eq!(
            print_spreads(3, PrintViewMode::Facing, PrintDirection::Ltr),
            vec![[Some(0), Some(1)], [Some(2), None],]
        );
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
            .is_err()
        );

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
            PrintLayoutOptions::legacy(PrintViewMode::Facing, PrintOrientation::Auto),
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

    #[test]
    fn composed_print_layout_streams_pdfs_larger_than_768_mib_without_full_read() {
        let mut document = page_document(&[(letter(), 0), (letter(), 0)]);
        let page1_id = *document.get_pages().get(&1).unwrap();
        let img_payload = vec![0xA5u8; 4096];
        let mut img_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 64,
                "Height" => 64,
                "BitsPerComponent" => 8,
                "ColorSpace" => "DeviceGray",
            },
            img_payload.clone(),
        );
        img_stream.allows_compression = false;
        let img_id = document.add_object(img_stream);
        // Include a printable FreeText whose unread /AP /N stream lacks /BBox so
        // sparse validation must still reject it and synthesize a fallback.
        let bad_ap = document.add_object(Stream::new(
            dictionary! {},
            b"1 0 0 rg 0 0 10 10 re f".to_vec(),
        ));
        let annot_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "F" => 4,
            "Rect" => vec![50.into(), 50.into(), 220.into(), 110.into()],
            "Contents" => Object::string_literal("Fallback synthesized on sparse load"),
            "DA" => Object::string_literal("/Helvetica 12 Tf 0 0 0 rg"),
            "AP" => dictionary! { "N" => bad_ap },
        });
        let page1 = document.get_dictionary_mut(page1_id).unwrap();
        page1.set(
            "Resources",
            dictionary! { "XObject" => dictionary! { "Im0" => img_id } },
        );
        page1.set("Annots", vec![Object::Reference(annot_id)]);

        let mut raw = Vec::new();
        document.save_to(&mut raw).unwrap();
        let virtual_pdf = crate::padded_pdf::PaddedPdf::new(
            &raw,
            PRINT_LAYOUT_LOAD_POLICY.max_encoded_bytes() as u64 + 1024 * 1024,
        );
        let total_len = virtual_pdf.total_len();
        assert!(total_len > PRINT_LAYOUT_LOAD_POLICY.max_encoded_bytes() as u64);

        let mut sink = Vec::new();
        let (pages_out, report_bytes) = write_composed_print_layout_to_source(
            &virtual_pdf,
            total_len,
            &[],
            PrintLayoutOptions::legacy(PrintViewMode::Facing, PrintOrientation::Landscape),
            &mut sink,
        )
        .unwrap();
        let report: PrintLayoutReport = serde_json::from_slice(&report_bytes).unwrap();
        assert_eq!(pages_out, 1);
        assert_eq!(
            report,
            PrintLayoutReport::default(),
            "sparse invalid /AP /N should synthesize instead of omitting"
        );
        assert!(
            virtual_pdf.bytes_read.get() < 4 * 1024 * 1024,
            "composed print layout should stream without reading >768 MiB input (read {} bytes)",
            virtual_pdf.bytes_read.get()
        );

        let out_doc = Document::load_mem(&sink).unwrap();
        assert_eq!(sheet_sizes(&out_doc), vec![A4_LANDSCAPE]);
        let sheet_id = *out_doc.get_pages().get(&1).unwrap();
        let sheet_xobjs = out_doc
            .get_dictionary(sheet_id)
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"XObject")
            .unwrap()
            .as_dict()
            .unwrap();
        assert!(sheet_xobjs.has(b"P0"));
        assert!(sheet_xobjs.has(b"P1"));
        assert!(
            sheet_xobjs.has(b"PrintAnnot0"),
            "synthesized fallback appearance must be flattened onto sheet"
        );
        // Verify the untouched image stream bytes were streamed cleanly from source.
        let p0_id = sheet_xobjs.get(b"P0").unwrap().as_reference().unwrap();
        let p0 = out_doc.get_object(p0_id).unwrap().as_stream().unwrap();
        let im0_id = p0
            .dict
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"XObject")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Im0")
            .unwrap()
            .as_reference()
            .unwrap();
        let im0 = out_doc.get_object(im0_id).unwrap().as_stream().unwrap();
        assert_eq!(im0.content, img_payload);
    }

    #[test]
    fn composed_print_layout_streams_over_768_mib_image_payload_with_bounded_memory() {
        enum Seg {
            Bytes(Vec<u8>),
            Fill { byte: u8, len: u64 },
        }

        struct SegmentedPdf {
            segs: Vec<Seg>,
            total_len: u64,
        }

        impl SegmentedPdf {
            fn new() -> Self {
                Self {
                    segs: Vec::new(),
                    total_len: 0,
                }
            }

            fn push_bytes(&mut self, data: &[u8]) {
                self.total_len += data.len() as u64;
                self.segs.push(Seg::Bytes(data.to_vec()));
            }

            fn push_fill(&mut self, byte: u8, len: u64) {
                self.total_len += len;
                self.segs.push(Seg::Fill { byte, len });
            }
        }

        impl ByteSource for SegmentedPdf {
            fn read_at(&self, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
                if offset
                    .checked_add(buffer.len() as u64)
                    .is_none_or(|end| end > self.total_len)
                {
                    return Err(std::io::ErrorKind::UnexpectedEof.into());
                }
                let mut pos = offset;
                let mut out = buffer;
                let mut cursor = 0u64;
                for seg in &self.segs {
                    if out.is_empty() {
                        break;
                    }
                    let seg_len = match seg {
                        Seg::Bytes(b) => b.len() as u64,
                        Seg::Fill { len, .. } => *len,
                    };
                    let seg_end = cursor + seg_len;
                    if pos < seg_end {
                        let take = (seg_end - pos).min(out.len() as u64) as usize;
                        match seg {
                            Seg::Bytes(b) => {
                                let start = (pos - cursor) as usize;
                                out[..take].copy_from_slice(&b[start..start + take]);
                            }
                            Seg::Fill { byte, .. } => out[..take].fill(*byte),
                        }
                        pos += take as u64;
                        out = &mut out[take..];
                    }
                    cursor = seg_end;
                }
                Ok(())
            }

            fn copy_range(
                &self,
                mut offset: u64,
                mut len: u64,
                output: &mut impl Write,
            ) -> std::io::Result<()> {
                let mut buf = vec![0u8; 64 * 1024];
                while len > 0 {
                    let take = len.min(buf.len() as u64) as usize;
                    self.read_at(offset, &mut buf[..take])?;
                    output.write_all(&buf[..take])?;
                    offset += take as u64;
                    len -= take as u64;
                }
                Ok(())
            }
        }

        struct CountingSink {
            written: u64,
            head: Vec<u8>,
            tail: Vec<u8>,
        }

        impl Write for CountingSink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if self.head.len() < 16 {
                    let need = (16 - self.head.len()).min(buf.len());
                    self.head.extend_from_slice(&buf[..need]);
                }
                if buf.len() >= 64 {
                    self.tail.clear();
                    self.tail.extend_from_slice(&buf[buf.len() - 64..]);
                } else {
                    self.tail.extend_from_slice(buf);
                    if self.tail.len() > 64 {
                        let drop_n = self.tail.len() - 64;
                        self.tail.drain(..drop_n);
                    }
                }
                self.written += buf.len() as u64;
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let stream_bytes: u64 = 400 * 1024 * 1024;
        let mut pdf = SegmentedPdf::new();
        pdf.push_bytes(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = Vec::new();
        let push_obj = |pdf: &mut SegmentedPdf, offsets: &mut Vec<u64>, body: &[u8]| {
            offsets.push(pdf.total_len);
            pdf.push_bytes(body);
        };
        push_obj(
            &mut pdf,
            &mut offsets,
            b"1 0 obj\n<</Type/Catalog/Pages 2 0 R>>\nendobj\n",
        );
        push_obj(
            &mut pdf,
            &mut offsets,
            b"2 0 obj\n<</Type/Pages/Kids[3 0 R 4 0 R]/Count 2>>\nendobj\n",
        );
        push_obj(
            &mut pdf,
            &mut offsets,
            b"3 0 obj\n<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Resources<</XObject<</Im0 7 0 R>>>>/Contents 5 0 R>>\nendobj\n",
        );
        push_obj(
            &mut pdf,
            &mut offsets,
            b"4 0 obj\n<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Resources<</XObject<</Im1 8 0 R>>>>/Contents 6 0 R>>\nendobj\n",
        );
        let p1_content = b"q 612 0 0 792 0 0 cm /Im0 Do Q\n";
        let p2_content = b"q 612 0 0 792 0 0 cm /Im1 Do Q\n";
        push_obj(
            &mut pdf,
            &mut offsets,
            format!(
                "5 0 obj\n<</Length {}>>\nstream\n{}endstream\nendobj\n",
                p1_content.len(),
                std::str::from_utf8(p1_content).unwrap()
            )
            .as_bytes(),
        );
        push_obj(
            &mut pdf,
            &mut offsets,
            format!(
                "6 0 obj\n<</Length {}>>\nstream\n{}endstream\nendobj\n",
                p2_content.len(),
                std::str::from_utf8(p2_content).unwrap()
            )
            .as_bytes(),
        );
        for (obj_num, fill_byte) in [(7u32, 0xA5u8), (8u32, 0x5Au8)] {
            offsets.push(pdf.total_len);
            pdf.push_bytes(
                format!(
                    "{obj_num} 0 obj\n<</Type/XObject/Subtype/Image/Width 64/Height 64/BitsPerComponent 8/ColorSpace/DeviceRGB/Filter/JPXDecode/Length {stream_bytes}>>\nstream\n"
                )
                .as_bytes(),
            );
            pdf.push_fill(fill_byte, stream_bytes);
            pdf.push_bytes(b"\nendstream\nendobj\n");
        }
        let xref_offset = pdf.total_len;
        let mut trailer = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1);
        for off in &offsets {
            trailer.push_str(&format!("{off:010} 00000 n \n"));
        }
        trailer.push_str(&format!(
            "trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{xref_offset}\n%%EOF\n",
            offsets.len() + 1
        ));
        pdf.push_bytes(trailer.as_bytes());
        assert!(pdf.total_len > 800 * 1024 * 1024);

        let mut sink = CountingSink {
            written: 0,
            head: Vec::new(),
            tail: Vec::new(),
        };
        let (pages_out, report_bytes) = write_composed_print_layout_to_source(
            &pdf,
            pdf.total_len,
            &[],
            PrintLayoutOptions::legacy(PrintViewMode::Facing, PrintOrientation::Landscape),
            &mut sink,
        )
        .unwrap();
        let report: PrintLayoutReport = serde_json::from_slice(&report_bytes).unwrap();
        assert_eq!(pages_out, 1);
        assert_eq!(report, PrintLayoutReport::default());
        assert!(
            sink.written > 800 * 1024 * 1024,
            "composed print layout must stream both 400 MiB image payloads to output (wrote {} bytes)",
            sink.written
        );
        assert!(sink.head.starts_with(b"%PDF-"));
        assert!(sink.tail.windows(5).any(|w| w == b"%%EOF"));
    }

    #[test]
    fn composed_print_limits_generated_forms_before_writing_any_sheet() {
        // Each placement creates a distinct form from the same source stream.
        // High-entropy PDF comments keep compression from hiding the cost.
        let mut document = page_document(&[(letter(), 0); 100]);
        let mut data = vec![b'%'; 2 * 1024 * 1024];
        let mut state = 123456789_u32;
        for byte in &mut data[1..] {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            *byte = 32 + (state % 95) as u8;
        }
        data.extend_from_slice(b"\n0 0 10 10 re f\n");
        let content = document.add_object(Stream::new(Dictionary::new(), data));
        for id in document.get_pages().into_values() {
            document
                .get_dictionary_mut(id)
                .unwrap()
                .set("Contents", content);
        }
        let mut raw = Vec::new();
        document.save_to(&mut raw).unwrap();
        let input = crate::padded_pdf::PaddedPdf::new(&raw, 769 * 1024 * 1024);
        let mut sink = Vec::new();
        let error = write_composed_print_layout_to_source(
            &input,
            input.total_len(),
            &[],
            PrintLayoutOptions::legacy(PrintViewMode::Facing, PrintOrientation::Landscape),
            &mut sink,
        )
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<NativeError>().unwrap().code,
            NativeErrorCode::TooLarge,
            "{error}"
        );
        assert!(error.to_string().contains("Print fewer pages"), "{error}");
        assert!(sink.is_empty());
    }

    #[test]
    fn fitted_bottom_rule_survives_asymmetric_letter_crop() {
        let mut raw = Vec::new();
        page_document(&[(
            PdfRect {
                x2: 700.,
                y2: 1070.,
                ..letter()
            },
            0,
        )])
        .save_to(&mut raw)
        .unwrap();
        for scaling in ["fit", "shrink-to-fit"] {
            let options = serde_json::to_vec(&serde_json::json!({
                "viewMode":"single","orientation":"auto","scaling":scaling,
                "target":{"kind":"fixed-feed","paper":{"width":612,"height":792,"marginLeft":18,"marginRight":18,"marginTop":18,"marginBottom":36}}
            })).unwrap();
            let mut result = Vec::new();
            print_layout_to_source(
                raw.as_slice(),
                raw.len() as u64,
                &[],
                &options,
                |_| Ok(Vec::new()),
                &mut result,
            )
            .unwrap();
            let doc = Document::load_mem(&result).unwrap();
            let id = doc.get_pages()[&1];
            let crop = read_box(&doc, doc.get_dictionary(id).unwrap(), b"CropBox")
                .unwrap()
                .unwrap();
            let stream = String::from_utf8(doc.get_page_content(id)).unwrap();
            assert_eq!(crop.y1, 36.);
            assert!(stream.contains(" 36 cm /P0 Do"), "{stream}");
            // Render the printable rectangle at 72 dpi. The blue ten-point mark
            // at the source origin completely disappears with the old 9 pt shift.
            let slice = crate::pdf_source::viewer::read_viewer_slice(
                result.as_slice(),
                result.len() as u64,
                1,
                br#"{"intent":"display"}"#,
            )
            .unwrap();
            let rgba = evb_pdf_tile::SinglePageSlice::open(slice)
                .unwrap()
                .render_tile(
                    576,
                    738,
                    evb_pdf_tile::TileBackground::OpaqueWhite,
                    [1., 0., 0., -1., -18., 774.],
                )
                .and_then(evb_pdf_tile::Rendered::complete)
                .unwrap();
            assert!(rgba[735 * 576 * 4..]
                .chunks_exact(4)
                .any(|pixel| pixel[0] < 50 && pixel[2] > 200));
        }
    }

    #[test]
    fn json_payload_supports_natural_fixed_sheet_and_fixed_feed_targets() {
        let mut two_letter = page_document(&[(letter(), 0), (letter(), 0)]);
        let mut raw = Vec::new();
        two_letter.save_to(&mut raw).unwrap();

        // Natural 2-up spread of two US Letter pages produces one Tabloid landscape sheet (1224 x 792).
        let mut natural_sink = Vec::new();
        let natural_payload = serde_json::to_vec(&serde_json::json!({
            "viewMode": "facing",
            "orientation": "auto",
            "scaling": "shrink-to-fit",
            "target": { "kind": "natural" }
        }))
        .unwrap();
        let (pages_out, wrote, _) = print_layout_to_source(
            raw.as_slice(),
            u64::try_from(raw.len()).unwrap(),
            &[],
            &natural_payload,
            |_| Ok(Vec::new()),
            &mut natural_sink,
        )
        .unwrap();
        assert_eq!(pages_out, 1);
        assert!(wrote);
        let natural_doc = Document::load_mem(&natural_sink).unwrap();
        let sheet_id = *natural_doc.get_pages().get(&1).unwrap();
        let sheet = natural_doc.get_dictionary(sheet_id).unwrap();
        let read_box = |dict: &Dictionary, key: &[u8]| -> Vec<f64> {
            dict.get(key)
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(|o| {
                    o.as_float()
                        .map(f64::from)
                        .or_else(|_| o.as_i64().map(|v| v as f64))
                        .unwrap()
                })
                .collect()
        };
        let media = read_box(sheet, b"MediaBox");
        assert_eq!(media[2].round(), 1224.0);
        assert_eq!(media[3].round(), 792.0);
        assert!(sheet.get(b"CropBox").is_err());

        // FixedFeed with asymmetric hardware margins emits MediaBox = paper and CropBox = printable.
        let mut feed_sink = Vec::new();
        let feed_payload = serde_json::to_vec(&serde_json::json!({
            "viewMode": "single",
            "orientation": "landscape",
            "scaling": "actual-size",
            "target": {
                "kind": "fixed-feed",
                "paper": {
                    "width": 595.2,
                    "height": 841.92,
                    "marginLeft": 12.0,
                    "marginRight": 12.0,
                    "marginTop": 12.0,
                    "marginBottom": 36.0
                }
            }
        }))
        .unwrap();
        assert!(print_layout_to_source(
            raw.as_slice(),
            raw.len() as u64,
            &[1],
            &feed_payload,
            |_| Ok(Vec::new()),
            &mut feed_sink
        )
        .unwrap_err()
        .contains("printable area"));
        assert!(feed_sink.is_empty());
        let mut small = Vec::new();
        page_document(&[(
            PdfRect {
                x2: 500.,
                y2: 550.,
                ..letter()
            },
            0,
        )])
        .save_to(&mut small)
        .unwrap();
        let (feed_pages, wrote_feed, _) = print_layout_to_source(
            small.as_slice(),
            small.len() as u64,
            &[1],
            &feed_payload,
            |_| Ok(Vec::new()),
            &mut feed_sink,
        )
        .unwrap();
        assert_eq!(feed_pages, 1);
        assert!(wrote_feed);
        let feed_doc = Document::load_mem(&feed_sink).unwrap();
        let feed_id = *feed_doc.get_pages().get(&1).unwrap();
        let feed_dict = feed_doc.get_dictionary(feed_id).unwrap();
        let feed_media = read_box(feed_dict, b"MediaBox");
        let feed_crop = read_box(feed_dict, b"CropBox");
        assert!((feed_media[2] - 595.2).abs() < 0.05);
        assert!((feed_media[3] - 841.92).abs() < 0.05);
        assert!((feed_crop[0] - 12.0).abs() < 0.05);
        assert!((feed_crop[1] - 36.0).abs() < 0.05);
        assert!((feed_crop[2] - 583.2).abs() < 0.05);
        assert!((feed_crop[3] - 829.92).abs() < 0.05);
        let feed_stream = String::from_utf8_lossy(&feed_doc.get_page_content(feed_id)).into_owned();
        // Explicit landscape on portrait-fed paper rotates 90 degrees CCW (0 1 -1 0 ... cm).
        assert!(
            feed_stream.contains("0 1 -1 0 572.6 182.96 cm"),
            "{feed_stream}"
        );

        // FixedSheet with margins keeps full MediaBox without CropBox and clips the content stream.
        let mut sheet_sink = Vec::new();
        let fixed_sheet_payload = serde_json::to_vec(&serde_json::json!({
            "viewMode": "facing",
            "orientation": "auto",
            "scaling": "shrink-to-fit",
            "target": {
                "kind": "fixed-sheet",
                "paper": {
                    "width": 841.89,
                    "height": 1190.55,
                    "marginLeft": 10.0,
                    "marginRight": 10.0,
                    "marginTop": 10.0,
                    "marginBottom": 20.0
                }
            }
        }))
        .unwrap();
        let (sheet_pages, _, _) = print_layout_to_source(
            raw.as_slice(),
            u64::try_from(raw.len()).unwrap(),
            &[],
            &fixed_sheet_payload,
            |_| Ok(Vec::new()),
            &mut sheet_sink,
        )
        .unwrap();
        assert_eq!(sheet_pages, 1);
        let fixed_doc = Document::load_mem(&sheet_sink).unwrap();
        let fixed_id = *fixed_doc.get_pages().get(&1).unwrap();
        let fixed_dict = fixed_doc.get_dictionary(fixed_id).unwrap();
        assert!(fixed_dict.get(b"CropBox").is_err());
        let fixed_stream =
            String::from_utf8_lossy(&fixed_doc.get_page_content(fixed_id)).into_owned();
        assert!(fixed_stream.contains(" re W n\n"), "{fixed_stream}");
    }

    #[test]
    fn print_layout_options_parser_validates_legacy_and_json_payloads() {
        let (legacy, is_legacy) = parse_print_layout_options(b"facing auto").unwrap();
        assert!(is_legacy);
        assert_eq!(legacy.view_mode, PrintViewMode::Facing);
        assert_eq!(legacy.orientation, PrintOrientation::Auto);
        assert_eq!(legacy.scaling, PrintScaling::Fit);
        assert_eq!(legacy.target, TargetPaper::LegacyA4);

        let (defaults, is_legacy) =
            parse_print_layout_options(br#"{"viewMode":"single","orientation":"portrait"}"#)
                .unwrap();
        assert!(!is_legacy);
        assert_eq!(defaults.scaling, PrintScaling::ShrinkToFit);
        assert_eq!(defaults.direction, PrintDirection::Ltr);
        assert_eq!(defaults.target, TargetPaper::Natural);

        for invalid in [
            br#"{"viewMode":"single","orientation":"auto","target":{"kind":"fixed-feed","paper":{"width":612,"height":792,"marginLeft":600,"marginRight":12}}}"#.as_slice(),
            br#"{"viewMode":"single","orientation":"auto","unknown":true}"#.as_slice(),
            br#"{"viewMode":"single","orientation":"auto","scaling":"bogus"}"#.as_slice(),
            br#"{"viewMode":"single","orientation":"auto","target":{"kind":"fixed-feed","paper":{"width":0,"height":792}}}"#.as_slice(),
            br#"{"viewMode":"single","orientation":"auto","target":{"kind":"fixed-feed","paper":{"width":612,"height":792,"marginLeft":-1}}}"#.as_slice(),
        ] {
            assert!(
                parse_print_layout_options(invalid).is_err(),
                "expected invalid payload: {}",
                String::from_utf8_lossy(invalid)
            );
        }
    }
}
