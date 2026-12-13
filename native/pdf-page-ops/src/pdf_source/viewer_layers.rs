//! Bounded Optional Content (layer) resolution and freezing for single-page
//! sanitized viewer slices rendered by `evb-pdf-tile` (`hayro 0.10`).
//!
//! Matches PDF.js `OptionalContentConfig` group state semantics for both
//! `intent-usage` (display/print `/Usage` suppression on top of intrinsic
//! defaults) and `pdf-default` (intrinsic `/BaseState` -> `/ON` -> `/OFF`
//! only, matching `app/platform/pdf-raster/layerPolicy.ts`), evaluates
//! annotation `/OC` before flattening, and rewrites reachable `/OCMD`
//! dictionaries (including `/VE` visibility expressions, untyped OCMDs, and
//! direct OCMDs in `/Resources /Properties`) into canonical forms that
//! `hayro 0.10` evaluates identically.

use crate::types::{domain_error, Result};
use evb_native_support::NativeErrorCode;
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::error::Error;

#[cfg(test)]
#[path = "viewer_layers_tests.rs"]
mod tests;

const MAX_OC_GRAPH_DEPTH: usize = 64;
const MAX_OC_GRAPH_NODES: usize = 100_000;

/// Layer visibility policy matching EVB's `TPdfRasterLayerPolicy`.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(super) enum LayerPolicy {
    /// Apply PDF.js intent-usage visibility: intrinsic `/BaseState` -> `/ON`
    /// -> `/OFF`, then suppress groups whose `/Usage` `ViewState` (display) or
    /// `PrintState` (print) is `/OFF`.
    #[default]
    IntentUsage,
    /// Pin every OCG to its intrinsic PDF default visibility (`/BaseState` ->
    /// `/ON` -> `/OFF`), ignoring `/Usage` overrides and `/RBGroups` side
    /// effects (matches `app/platform/pdf-raster/layerPolicy.ts`).
    PdfDefault,
}

/// Effective rendering intent used for `LayerPolicy::IntentUsage` evaluation.
///
/// When annotations are disabled (`Intent::None` in `viewer_appearances.rs`),
/// layer intent defaults to `Display`, never `Print`.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(super) enum LayerIntent {
    #[default]
    Display,
    Print,
}

/// Resolved layer policy and intent pair passed to slice layer freezing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LayerConfig {
    pub(super) policy: LayerPolicy,
    pub(super) intent: LayerIntent,
}

impl LayerConfig {
    pub(super) const fn new(policy: LayerPolicy, intent: LayerIntent) -> Self {
        Self { policy, intent }
    }
}

/// Summary of optional-content normalization applied to one page slice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SliceLayerSummary {
    pub(super) has_oc_properties: bool,
    pub(super) total_ocgs: usize,
    pub(super) inactive_ocgs: usize,
    pub(super) hidden_annotations: usize,
    pub(super) rewritten_ocmds: usize,
    pub(super) promoted_direct_ocmds: usize,
}

/// Resolved per-OCG visibility table for one catalog under a `LayerConfig`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ResolvedLayers {
    ocgs: Vec<ObjectId>,
    visibility: HashMap<ObjectId, bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OcBaseState {
    On,
    Off,
    Unchanged,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OcmdPolicy {
    AllOn,
    AnyOn,
    AnyOff,
    AllOff,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ContainerRole {
    PageOrStream,
    Resources,
    Properties,
    XObjectMap,
    PatternMap,
    ExtGStateMap,
    FontMap,
    AppearanceMap,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DirectRewriteKind {
    PropertyOcmd,
    DirectOc,
}

struct DirectRewriteEntry {
    container_id: ObjectId,
    dict_path: Vec<Vec<u8>>,
    entry_key: Vec<u8>,
    kind: DirectRewriteKind,
    visible: bool,
}

struct TraversalPlan {
    indirect_ocmds: HashMap<ObjectId, bool>,
    extra_ocg_ids: HashSet<ObjectId>,
    direct_rewrites: Vec<DirectRewriteEntry>,
    needs_gate_off: bool,
    needs_gate_on_ocmd: bool,
}

fn layer_invalid(message: impl Into<String>) -> Box<dyn Error> {
    domain_error(NativeErrorCode::InvalidRequest, message)
}

fn layer_too_large(message: impl Into<String>) -> Box<dyn Error> {
    domain_error(NativeErrorCode::TooLarge, message)
}

fn charge_node(budget: &mut usize) -> Result<()> {
    if *budget == 0 {
        return Err(layer_too_large(format!(
            "PDF optional-content graph exceeds the {MAX_OC_GRAPH_NODES}-node traversal ceiling"
        )));
    }
    *budget -= 1;
    Ok(())
}

fn check_depth(depth: usize) -> Result<()> {
    if depth > MAX_OC_GRAPH_DEPTH {
        return Err(layer_too_large(format!(
            "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
        )));
    }
    Ok(())
}

/// Resolves an indirect reference chain to its terminal `(Option<ObjectId>, &Object)`
/// while rejecting cycles and bounding traversal depth and node count.
fn resolve_oc_target<'a>(
    document: &'a Document,
    mut object: &'a Object,
    depth: usize,
    budget: &mut usize,
) -> Result<Option<(Option<ObjectId>, &'a Object)>> {
    check_depth(depth)?;
    let mut last_id = None;
    let mut seen = HashSet::new();
    for _ in 0..=MAX_OC_GRAPH_DEPTH {
        charge_node(budget)?;
        match object {
            Object::Reference(id) => {
                if !seen.insert(*id) {
                    return Err(layer_invalid(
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
    Err(layer_too_large(format!(
        "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
    )))
}

fn resolve_dict_type<'a>(
    document: &'a Document,
    dict: &'a Dictionary,
    depth: usize,
    budget: &mut usize,
) -> Result<Option<&'a [u8]>> {
    let Ok(raw_type) = dict.get(b"Type") else {
        return Ok(None);
    };
    let Some((_, Object::Name(name))) = resolve_oc_target(document, raw_type, depth + 1, budget)?
    else {
        return Ok(None);
    };
    Ok(Some(name.as_slice()))
}

fn is_ocg_dict(
    document: &Document,
    dict: &Dictionary,
    depth: usize,
    budget: &mut usize,
) -> Result<bool> {
    Ok(resolve_dict_type(document, dict, depth, budget)? == Some(b"OCG"))
}

/// Recognizes an OCMD dictionary inside `/Resources /Properties`.
///
/// Only explicit `/Type /OCMD` or untyped dictionaries carrying `/VE` or
/// `/OCGs` qualify, avoiding false positives on tagged-PDF or artifact
/// property lists (e.g. `<< /MCID 0 >>` or `<< /Type /Pagination >>`).
fn is_property_ocmd_dict(
    document: &Document,
    dict: &Dictionary,
    depth: usize,
    budget: &mut usize,
) -> Result<bool> {
    match resolve_dict_type(document, dict, depth, budget)? {
        Some(b"OCMD") => Ok(true),
        Some(_) => Ok(false),
        None => Ok(dict.has(b"VE") || dict.has(b"OCGs")),
    }
}

/// Recognizes an OCMD dictionary in an explicit `/OC` slot (XObject or
/// annotation).
fn is_oc_slot_ocmd_dict(
    document: &Document,
    dict: &Dictionary,
    depth: usize,
    budget: &mut usize,
) -> Result<bool> {
    match resolve_dict_type(document, dict, depth, budget)? {
        Some(b"OCMD") => Ok(true),
        Some(b"OCG") => Ok(false),
        Some(_) => Ok(false),
        None => Ok(dict.has(b"VE") || dict.has(b"OCGs") || dict.has(b"P")),
    }
}

fn parse_base_state(
    document: &Document,
    config: &Dictionary,
    budget: &mut usize,
) -> Result<OcBaseState> {
    let Ok(raw) = config.get(b"BaseState") else {
        return Ok(OcBaseState::On);
    };
    if raw.is_null() {
        return Ok(OcBaseState::On);
    }
    match resolve_oc_target(document, raw, 0, budget)? {
        None => Ok(OcBaseState::On),
        Some((_, Object::Name(name))) => match name.as_slice() {
            b"ON" => Ok(OcBaseState::On),
            b"OFF" => Ok(OcBaseState::Off),
            b"Unchanged" => Ok(OcBaseState::Unchanged),
            _ => Err(layer_invalid(
                "Unsupported PDF /OCProperties /D /BaseState value",
            )),
        },
        Some(_) => Err(layer_invalid(
            "PDF /OCProperties /D /BaseState must be a name",
        )),
    }
}

fn parse_ocg_ref_array(
    document: &Document,
    parent: &Dictionary,
    key: &[u8],
    key_label: &str,
    budget: &mut usize,
) -> Result<Vec<ObjectId>> {
    let Ok(raw) = parent.get(key) else {
        return Ok(Vec::new());
    };
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let Some((_, resolved)) = resolve_oc_target(document, raw, 0, budget)? else {
        return Ok(Vec::new());
    };
    let Object::Array(items) = resolved else {
        return Err(layer_invalid(format!("PDF {key_label} must be an array")));
    };
    let mut ids = Vec::with_capacity(items.len());
    let mut seen = HashSet::new();
    for item in items {
        charge_node(budget)?;
        let Some((Some(target_id), Object::Dictionary(_))) =
            resolve_oc_target(document, item, 1, budget)?
        else {
            continue;
        };
        if seen.insert(target_id) {
            ids.push(target_id);
        }
    }
    Ok(ids)
}

/// Reads `/Usage /<category> /<state_key>` from an OCG dictionary.
/// Returns `Some(true)` for `/ON`, `Some(false)` for `/OFF`, and `None` when
/// absent or unrecognized (matching PDF.js `#readOptionalContentGroup`).
fn read_ocg_usage_state(
    document: &Document,
    ocg_id: ObjectId,
    category: &[u8],
    state_key: &[u8],
    budget: &mut usize,
) -> Result<Option<bool>> {
    let Some(Object::Dictionary(ocg_dict)) = document.objects.get(&ocg_id) else {
        return Ok(None);
    };
    let Ok(raw_usage) = ocg_dict.get(b"Usage") else {
        return Ok(None);
    };
    let Some((_, Object::Dictionary(usage_dict))) =
        resolve_oc_target(document, raw_usage, 1, budget)?
    else {
        return Ok(None);
    };
    let Ok(raw_category) = usage_dict.get(category) else {
        return Ok(None);
    };
    let Some((_, Object::Dictionary(category_dict))) =
        resolve_oc_target(document, raw_category, 2, budget)?
    else {
        return Ok(None);
    };
    let Ok(raw_state) = category_dict.get(state_key) else {
        return Ok(None);
    };
    match resolve_oc_target(document, raw_state, 3, budget)? {
        Some((_, Object::Name(name))) if name == b"ON" => Ok(Some(true)),
        Some((_, Object::Name(name))) if name == b"OFF" => Ok(Some(false)),
        _ => Ok(None),
    }
}

fn parse_ocmd_policy(
    document: &Document,
    ocmd: &Dictionary,
    depth: usize,
    budget: &mut usize,
) -> Result<OcmdPolicy> {
    let Ok(raw_policy) = ocmd.get(b"P") else {
        return Ok(OcmdPolicy::AnyOn);
    };
    if raw_policy.is_null() {
        return Ok(OcmdPolicy::AnyOn);
    }
    match resolve_oc_target(document, raw_policy, depth + 1, budget)? {
        None => Ok(OcmdPolicy::AnyOn),
        Some((_, Object::Name(name))) => match name.as_slice() {
            b"AllOn" => Ok(OcmdPolicy::AllOn),
            b"AnyOn" => Ok(OcmdPolicy::AnyOn),
            b"AnyOff" => Ok(OcmdPolicy::AnyOff),
            b"AllOff" => Ok(OcmdPolicy::AllOff),
            _ => Err(layer_invalid(
                "Unsupported PDF /OCMD visibility policy (/P)",
            )),
        },
        Some(_) => Err(layer_invalid("PDF /OCMD /P entry must be a name")),
    }
}

impl ResolvedLayers {
    /// Resolves catalog `/OCProperties` under `config`.
    ///
    /// Returns `Ok(None)` when the catalog has no `/OCProperties` (or it is
    /// `null`), in which case all optional content is visible.
    pub(super) fn from_document(
        document: &Document,
        catalog_id: ObjectId,
        config: LayerConfig,
    ) -> Result<Option<Self>> {
        let catalog = document
            .get_dictionary(catalog_id)
            .map_err(|_| layer_invalid("PDF catalog could not be read for layer resolution"))?;
        let Ok(raw_oc_props) = catalog.get(b"OCProperties") else {
            return Ok(None);
        };
        if raw_oc_props.is_null() {
            return Ok(None);
        }

        let mut budget = MAX_OC_GRAPH_NODES;
        let oc_props = match resolve_oc_target(document, raw_oc_props, 0, &mut budget)? {
            None => return Ok(None),
            Some((_, Object::Dictionary(dict))) => dict,
            Some(_) => {
                return Err(layer_invalid(
                    "PDF catalog /OCProperties must be a dictionary",
                ));
            }
        };

        let raw_d = oc_props
            .get(b"D")
            .map_err(|_| layer_invalid("PDF /OCProperties is missing required /D configuration"))?;
        if raw_d.is_null() {
            return Err(layer_invalid("PDF /OCProperties /D must be a dictionary"));
        }
        let d_dict = match resolve_oc_target(document, raw_d, 0, &mut budget)? {
            Some((_, Object::Dictionary(dict))) => dict,
            _ => {
                return Err(layer_invalid("PDF /OCProperties /D must be a dictionary"));
            }
        };

        let has_ocgs_key = oc_props
            .get(b"OCGs")
            .ok()
            .is_some_and(|value| !value.is_null());
        let mut ocgs = parse_ocg_ref_array(
            document,
            oc_props,
            b"OCGs",
            "/OCProperties /OCGs",
            &mut budget,
        )?;
        let mut ocg_set: HashSet<ObjectId> = ocgs.iter().copied().collect();

        let base_state = parse_base_state(document, d_dict, &mut budget)?;
        let d_on =
            parse_ocg_ref_array(document, d_dict, b"ON", "/OCProperties /D /ON", &mut budget)?;
        let d_off = parse_ocg_ref_array(
            document,
            d_dict,
            b"OFF",
            "/OCProperties /D /OFF",
            &mut budget,
        )?;

        // Register valid OCGs named in /D /ON or /D /OFF even if omitted from /OCGs
        // so hidden layers are never accidentally revealed.
        for &id in d_on.iter().chain(d_off.iter()) {
            if ocg_set.insert(id) {
                ocgs.push(id);
            }
        }

        if !has_ocgs_key && ocgs.is_empty() && base_state == OcBaseState::Off {
            return Err(layer_invalid(
                "PDF /OCProperties /OCGs is missing while /D /BaseState is /OFF",
            ));
        }

        let default_on = base_state != OcBaseState::Off;
        let mut intrinsic: HashMap<ObjectId, bool> =
            ocgs.iter().map(|&id| (id, default_on)).collect();
        for id in d_on {
            intrinsic.insert(id, true);
        }
        // /OFF wins conflicts with /ON, matching PDF.js and hayro.
        for id in d_off {
            intrinsic.insert(id, false);
        }

        let mut visibility = HashMap::with_capacity(ocgs.len());
        for &id in &ocgs {
            let intrinsic_visible = intrinsic.get(&id).copied().unwrap_or(true);
            let effective_visible = match config.policy {
                LayerPolicy::PdfDefault => intrinsic_visible,
                LayerPolicy::IntentUsage => {
                    if !intrinsic_visible {
                        false
                    } else {
                        match config.intent {
                            LayerIntent::Display => {
                                read_ocg_usage_state(
                                    document,
                                    id,
                                    b"View",
                                    b"ViewState",
                                    &mut budget,
                                )? != Some(false)
                            }
                            LayerIntent::Print => {
                                read_ocg_usage_state(
                                    document,
                                    id,
                                    b"Print",
                                    b"PrintState",
                                    &mut budget,
                                )? != Some(false)
                            }
                        }
                    }
                }
            };
            visibility.insert(id, effective_visible);
        }

        Ok(Some(Self { ocgs, visibility }))
    }

    /// Returns all registered OCG object IDs in deterministic catalog order.
    #[cfg(test)]
    pub(super) fn ocgs(&self) -> &[ObjectId] {
        &self.ocgs
    }

    /// Returns whether `ocg_id` is visible. Unregistered OCGs default to `true`.
    pub(super) fn is_ocg_visible(&self, ocg_id: ObjectId) -> bool {
        self.visibility.get(&ocg_id).copied().unwrap_or(true)
    }

    /// Returns whether `annotation` is visible with respect to its optional `/OC` entry.
    pub(super) fn is_annotation_visible(
        &self,
        document: &Document,
        annotation: &Dictionary,
    ) -> Result<bool> {
        let Ok(oc) = annotation.get(b"OC") else {
            return Ok(true);
        };
        self.is_oc_visible(document, oc)
    }

    /// Evaluates an optional-content object (OCG or OCMD, direct or indirect).
    pub(super) fn is_oc_visible(&self, document: &Document, oc_object: &Object) -> Result<bool> {
        let mut budget = MAX_OC_GRAPH_NODES;
        self.eval_oc_object(document, oc_object, 0, &mut budget)
    }

    fn eval_oc_object(
        &self,
        document: &Document,
        oc_object: &Object,
        depth: usize,
        budget: &mut usize,
    ) -> Result<bool> {
        let Some((target_id, resolved)) = resolve_oc_target(document, oc_object, depth, budget)?
        else {
            return Ok(true);
        };
        let Object::Dictionary(dict) = resolved else {
            return Ok(true);
        };
        if is_oc_slot_ocmd_dict(document, dict, depth, budget)? {
            return self.eval_ocmd_dict(document, dict, depth + 1, budget);
        }
        if let Some(id) = target_id {
            return Ok(self.is_ocg_visible(id));
        }
        Ok(true)
    }

    fn eval_ocmd_dict(
        &self,
        document: &Document,
        ocmd: &Dictionary,
        depth: usize,
        budget: &mut usize,
    ) -> Result<bool> {
        check_depth(depth)?;
        if let Ok(raw_ve) = ocmd.get(b"VE") {
            if !raw_ve.is_null() {
                return self.eval_ve(document, raw_ve, depth + 1, budget);
            }
        }

        let policy = parse_ocmd_policy(document, ocmd, depth, budget)?;
        let Ok(raw_ocgs) = ocmd.get(b"OCGs") else {
            return Ok(true);
        };
        if raw_ocgs.is_null() {
            return Ok(true);
        }
        let Some((single_id, resolved_ocgs)) =
            resolve_oc_target(document, raw_ocgs, depth + 1, budget)?
        else {
            return Ok(true);
        };

        let mut states = Vec::new();
        match resolved_ocgs {
            Object::Dictionary(dict) => {
                if let Some(id) = single_id {
                    if self.visibility.contains_key(&id)
                        && (is_ocg_dict(document, dict, depth + 1, budget)? || !dict.has(b"Type"))
                    {
                        states.push(self.is_ocg_visible(id));
                    } else if is_ocg_dict(document, dict, depth + 1, budget)? {
                        return Ok(true);
                    }
                }
            }
            Object::Array(items) => {
                for item in items {
                    charge_node(budget)?;
                    let Some((Some(id), Object::Dictionary(dict))) =
                        resolve_oc_target(document, item, depth + 1, budget)?
                    else {
                        continue;
                    };
                    if self.visibility.contains_key(&id) {
                        states.push(self.is_ocg_visible(id));
                    } else if is_ocg_dict(document, dict, depth + 1, budget)? {
                        // Ignore unregistered OCG entries per ISO 32000-1 Table 97.
                        continue;
                    }
                }
            }
            _ => {
                return Err(layer_invalid(
                    "PDF /OCMD /OCGs entry must be an OCG reference or array",
                ));
            }
        }

        if states.is_empty() {
            return Ok(true);
        }

        Ok(match policy {
            OcmdPolicy::AllOn => states.iter().all(|&on| on),
            OcmdPolicy::AnyOn => states.iter().any(|&on| on),
            OcmdPolicy::AnyOff => states.iter().any(|&on| !on),
            OcmdPolicy::AllOff => states.iter().all(|&on| !on),
        })
    }

    fn eval_ve(
        &self,
        document: &Document,
        raw_ve: &Object,
        depth: usize,
        budget: &mut usize,
    ) -> Result<bool> {
        check_depth(depth)?;
        let Some((_, Object::Array(items))) = resolve_oc_target(document, raw_ve, depth, budget)?
        else {
            return Err(layer_invalid(
                "PDF /OCMD /VE visibility expression must be an array",
            ));
        };
        if items.len() < 2 {
            return Err(layer_invalid(
                "PDF /OCMD /VE visibility expression must contain an operator and operand",
            ));
        }
        let Some((_, Object::Name(op))) =
            resolve_oc_target(document, &items[0], depth + 1, budget)?
        else {
            return Err(layer_invalid(
                "PDF /OCMD /VE visibility expression operator must be a name",
            ));
        };
        let operands = &items[1..];
        match op.as_slice() {
            b"Not" => {
                if operands.len() != 1 {
                    return Err(layer_invalid(
                        "PDF /OCMD /VE /Not operator requires exactly one operand",
                    ));
                }
                Ok(!self.eval_ve_operand(document, &operands[0], depth + 1, budget)?)
            }
            b"And" => {
                let mut acc = true;
                for operand in operands {
                    let val = self.eval_ve_operand(document, operand, depth + 1, budget)?;
                    acc &= val;
                }
                Ok(acc)
            }
            b"Or" => {
                let mut acc = false;
                for operand in operands {
                    let val = self.eval_ve_operand(document, operand, depth + 1, budget)?;
                    acc |= val;
                }
                Ok(acc)
            }
            _ => Err(layer_invalid(
                "Unsupported PDF /OCMD /VE visibility expression operator",
            )),
        }
    }

    fn eval_ve_operand(
        &self,
        document: &Document,
        operand: &Object,
        depth: usize,
        budget: &mut usize,
    ) -> Result<bool> {
        check_depth(depth)?;
        let Some((id, resolved)) = resolve_oc_target(document, operand, depth, budget)? else {
            return Err(layer_invalid("PDF /OCMD /VE operand is missing or null"));
        };
        match resolved {
            Object::Array(_) => self.eval_ve(document, resolved, depth + 1, budget),
            Object::Dictionary(dict) => {
                let Some(ocg_id) = id else {
                    return Err(layer_invalid(
                        "PDF /OCMD /VE group operand must be an indirect OCG reference",
                    ));
                };
                if self.visibility.contains_key(&ocg_id)
                    || is_ocg_dict(document, dict, depth + 1, budget)?
                {
                    Ok(self.is_ocg_visible(ocg_id))
                } else {
                    Err(layer_invalid(
                        "PDF /OCMD /VE operand is not an OCG dictionary or sub-expression",
                    ))
                }
            }
            _ => Err(layer_invalid(
                "PDF /OCMD /VE operand must be an OCG reference or nested array",
            )),
        }
    }
}

/// Resolves and freezes optional-content layers for a single-page sanitized
/// slice in-place.
///
/// Must run after `options.apply_edits(...)` and before
/// `flatten_viewer_appearances(...)` so:
/// 1. Annotation `/OC` is evaluated under `config` (`pdf-default` vs
///    `intent-usage` x `display`/`print`) and hidden annotations are dropped
///    before appearance synthesis/flattening.
/// 2. Reachable `/OCMD` dictionaries across the page, nested Form XObjects,
///    Image XObjects, Tiling Patterns, SoftMasks, Type 3 Fonts, and surviving
///    annotation `/AP` streams are evaluated and rewritten into canonical
///    hayro-compatible indirect objects.
/// 3. Catalog `/OCProperties` is frozen to canonical `/BaseState /ON` +
///    `/OFF [...]` and `/Usage` is stripped from all OCGs.
pub(super) fn apply_slice_layers(
    document: &mut Document,
    catalog_id: ObjectId,
    page_id: ObjectId,
    config: LayerConfig,
) -> Result<SliceLayerSummary> {
    let resolved = ResolvedLayers::from_document(document, catalog_id, config)?;

    let mut budget = MAX_OC_GRAPH_NODES;

    // Phase 1a: Evaluate page annotations (read-only) before mutating.
    let annot_filter = plan_annotation_filter(document, page_id, resolved.as_ref(), &mut budget)?;

    // Phase 1b: Walk all paint-reachable containers (Page, surviving Annots /AP,
    // Resources, nested Forms, Patterns, SoftMasks, Type 3 Fonts) to validate
    // and evaluate every OCMD and collect extra OCGs.
    let plan = plan_reachable_oc_rewrites(
        document,
        page_id,
        &annot_filter.surviving_ap_objects,
        resolved.as_ref(),
        &mut budget,
    )?;

    // Phase 2: Mutate `document` deterministically (all validation succeeded in Phase 1).
    let mut summary = SliceLayerSummary {
        has_oc_properties: resolved.is_some(),
        total_ocgs: resolved.as_ref().map_or(0, |r| r.ocgs.len()),
        hidden_annotations: annot_filter.hidden_count,
        rewritten_ocmds: plan.indirect_ocmds.len(),
        promoted_direct_ocmds: plan
            .direct_rewrites
            .iter()
            .filter(|entry| entry.kind == DirectRewriteKind::PropertyOcmd)
            .count(),
        inactive_ocgs: 0,
    };

    apply_annotation_filter(document, page_id, &annot_filter)?;

    let gate_off = if plan.needs_gate_off {
        Some(document.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("EVB Layer Visibility Gate"),
        }))
    } else {
        None
    };
    let gate_on_ocmd = if plan.needs_gate_on_ocmd {
        Some(document.add_object(dictionary! {
            "Type" => "OCMD",
            "OCGs" => Vec::<Object>::new(),
        }))
    } else {
        None
    };

    // Strip /Usage from all registered and extra reachable OCG dictionaries.
    if let Some(ref layers) = resolved {
        for &ocg_id in &layers.ocgs {
            if let Ok(dict) = document.get_dictionary_mut(ocg_id) {
                dict.remove(b"Usage");
            }
        }
    }
    for &ocg_id in &plan.extra_ocg_ids {
        if let Ok(dict) = document.get_dictionary_mut(ocg_id) {
            dict.remove(b"Usage");
        }
    }

    // Rewrite indirect OCMDs in-place into canonical hayro-compatible OCMDs.
    for (&ocmd_id, &visible) in &plan.indirect_ocmds {
        if let Ok(dict) = document.get_dictionary_mut(ocmd_id) {
            rewrite_indirect_ocmd_dict(dict, visible, gate_off);
        }
    }

    // Rewrite direct OCMDs in /Properties (promoted to indirect refs for hayro)
    // and direct OCMDs on XObject /OC by exact recorded path.
    for entry in &plan.direct_rewrites {
        apply_direct_rewrite_entry(document, entry, gate_off, gate_on_ocmd);
    }

    // Freeze catalog /OCProperties to canonical /BaseState /ON + /OFF [...].
    if let Some(layers) = resolved {
        let mut all_ocg_refs: Vec<Object> =
            layers.ocgs.iter().copied().map(Object::Reference).collect();
        let mut off_ocg_refs: Vec<Object> = layers
            .ocgs
            .iter()
            .copied()
            .filter(|id| !layers.is_ocg_visible(*id))
            .map(Object::Reference)
            .collect();

        if let Some(gate_id) = gate_off {
            all_ocg_refs.push(Object::Reference(gate_id));
            off_ocg_refs.push(Object::Reference(gate_id));
        }

        summary.inactive_ocgs = off_ocg_refs.len();

        let mut d_dict = Dictionary::new();
        d_dict.set("BaseState", Object::Name(b"ON".to_vec()));
        if !off_ocg_refs.is_empty() {
            d_dict.set("OFF", Object::Array(off_ocg_refs));
        }
        let mut oc_props = Dictionary::new();
        oc_props.set("OCGs", Object::Array(all_ocg_refs));
        oc_props.set("D", Object::Dictionary(d_dict));

        document
            .get_dictionary_mut(catalog_id)?
            .set("OCProperties", Object::Dictionary(oc_props));
    }

    Ok(summary)
}

struct AnnotationFilterPlan {
    has_annots: bool,
    kept_indices: Vec<usize>,
    hidden_count: usize,
    surviving_ap_objects: Vec<Object>,
}

fn plan_annotation_filter(
    document: &Document,
    page_id: ObjectId,
    resolved: Option<&ResolvedLayers>,
    budget: &mut usize,
) -> Result<AnnotationFilterPlan> {
    let page = document.get_dictionary(page_id)?;
    let Ok(raw_annots) = page.get(b"Annots") else {
        return Ok(AnnotationFilterPlan {
            has_annots: false,
            kept_indices: Vec::new(),
            hidden_count: 0,
            surviving_ap_objects: Vec::new(),
        });
    };
    let Some((_, Object::Array(entries))) = resolve_oc_target(document, raw_annots, 0, budget)?
    else {
        return Ok(AnnotationFilterPlan {
            has_annots: false,
            kept_indices: Vec::new(),
            hidden_count: 0,
            surviving_ap_objects: Vec::new(),
        });
    };

    let mut kept_indices = Vec::with_capacity(entries.len());
    let mut hidden_count = 0usize;
    let mut surviving_ap_objects = Vec::new();

    for (idx, entry) in entries.iter().enumerate() {
        charge_node(budget)?;
        let Some((_, Object::Dictionary(annot_dict))) =
            resolve_oc_target(document, entry, 1, budget)?
        else {
            continue;
        };
        let visible = match resolved {
            Some(layers) => layers.is_annotation_visible(document, annot_dict)?,
            None => true,
        };
        if !visible {
            hidden_count += 1;
            continue;
        }
        kept_indices.push(idx);
        if let Ok(ap) = annot_dict.get(b"AP") {
            surviving_ap_objects.push(ap.clone());
        }
    }

    Ok(AnnotationFilterPlan {
        has_annots: true,
        kept_indices,
        hidden_count,
        surviving_ap_objects,
    })
}

fn apply_annotation_filter(
    document: &mut Document,
    page_id: ObjectId,
    plan: &AnnotationFilterPlan,
) -> Result<()> {
    if !plan.has_annots {
        return Ok(());
    }
    let Some(raw_annots) = document
        .get_dictionary(page_id)?
        .get(b"Annots")
        .ok()
        .cloned()
    else {
        return Ok(());
    };
    let entries = match &raw_annots {
        Object::Array(items) => items.clone(),
        Object::Reference(id) => match document.objects.get(id) {
            Some(Object::Array(items)) => items.clone(),
            _ => return Ok(()),
        },
        _ => return Ok(()),
    };

    if plan.kept_indices.is_empty() {
        document.get_dictionary_mut(page_id)?.remove(b"Annots");
        return Ok(());
    }

    let mut surviving = Vec::with_capacity(plan.kept_indices.len());
    for &idx in &plan.kept_indices {
        let Some(entry) = entries.get(idx).cloned() else {
            continue;
        };
        // Strip /OC from surviving annotations so flatten_viewer_appearances
        // never re-evaluates them with divergent semantics.
        match entry {
            Object::Dictionary(mut dict) => {
                dict.remove(b"OC");
                surviving.push(Object::Dictionary(dict));
            }
            Object::Reference(id) => {
                if let Ok(dict) = document.get_dictionary_mut(id) {
                    dict.remove(b"OC");
                }
                surviving.push(Object::Reference(id));
            }
            other => surviving.push(other),
        }
    }

    document
        .get_dictionary_mut(page_id)?
        .set("Annots", Object::Array(surviving));
    Ok(())
}

fn plan_reachable_oc_rewrites(
    document: &Document,
    page_id: ObjectId,
    surviving_ap_objects: &[Object],
    resolved: Option<&ResolvedLayers>,
    budget: &mut usize,
) -> Result<TraversalPlan> {
    let mut visited: HashSet<(ObjectId, ContainerRole)> = HashSet::new();
    let mut stack: Vec<(ObjectId, ContainerRole, usize)> =
        vec![(page_id, ContainerRole::PageOrStream, 0)];
    let mut indirect_ocmds: HashMap<ObjectId, bool> = HashMap::new();
    let mut extra_ocg_ids: HashSet<ObjectId> = HashSet::new();
    let mut direct_rewrites: Vec<DirectRewriteEntry> = Vec::new();
    let mut needs_gate_off = false;
    let mut needs_gate_on_ocmd = false;

    for ap_obj in surviving_ap_objects {
        enqueue_ap_object(document, ap_obj, 1, &mut stack, budget)?;
    }

    while let Some((object_id, role, depth)) = stack.pop() {
        check_depth(depth)?;
        if !visited.insert((object_id, role)) {
            continue;
        }
        charge_node(budget)?;
        let Some(object) = document.objects.get(&object_id) else {
            continue;
        };

        let mut path = Vec::new();
        match object {
            Object::Dictionary(dict) => {
                inspect_container_dict(
                    document,
                    object_id,
                    &mut path,
                    dict,
                    role,
                    depth,
                    resolved,
                    &mut stack,
                    &mut indirect_ocmds,
                    &mut extra_ocg_ids,
                    &mut direct_rewrites,
                    budget,
                )?;
            }
            Object::Stream(stream) => {
                inspect_container_dict(
                    document,
                    object_id,
                    &mut path,
                    &stream.dict,
                    ContainerRole::PageOrStream,
                    depth,
                    resolved,
                    &mut stack,
                    &mut indirect_ocmds,
                    &mut extra_ocg_ids,
                    &mut direct_rewrites,
                    budget,
                )?;
            }
            Object::Reference(next_id) => {
                stack.push((*next_id, role, depth + 1));
            }
            _ => {}
        }
    }

    for entry in &direct_rewrites {
        if !entry.visible {
            needs_gate_off = true;
        } else if entry.kind == DirectRewriteKind::PropertyOcmd {
            needs_gate_on_ocmd = true;
        }
    }
    for &visible in indirect_ocmds.values() {
        if !visible {
            needs_gate_off = true;
        }
    }

    Ok(TraversalPlan {
        indirect_ocmds,
        extra_ocg_ids,
        direct_rewrites,
        needs_gate_off,
        needs_gate_on_ocmd,
    })
}

fn enqueue_ap_object(
    document: &Document,
    ap_obj: &Object,
    depth: usize,
    stack: &mut Vec<(ObjectId, ContainerRole, usize)>,
    budget: &mut usize,
) -> Result<()> {
    check_depth(depth)?;
    match ap_obj {
        Object::Reference(id) => {
            stack.push((*id, ContainerRole::AppearanceMap, depth + 1));
        }
        Object::Dictionary(ap_dict) => {
            for (_, val) in ap_dict.iter() {
                charge_node(budget)?;
                match val {
                    Object::Reference(id) => match document.objects.get(id) {
                        Some(Object::Stream(_)) => {
                            stack.push((*id, ContainerRole::PageOrStream, depth + 1));
                        }
                        _ => {
                            stack.push((*id, ContainerRole::AppearanceMap, depth + 1));
                        }
                    },
                    Object::Dictionary(states) => {
                        for (_, state_val) in states.iter() {
                            charge_node(budget)?;
                            if let Object::Reference(stream_id) = state_val {
                                stack.push((*stream_id, ContainerRole::PageOrStream, depth + 1));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn inspect_container_dict(
    document: &Document,
    container_id: ObjectId,
    path: &mut Vec<Vec<u8>>,
    dict: &Dictionary,
    role: ContainerRole,
    depth: usize,
    resolved: Option<&ResolvedLayers>,
    stack: &mut Vec<(ObjectId, ContainerRole, usize)>,
    indirect_ocmds: &mut HashMap<ObjectId, bool>,
    extra_ocg_ids: &mut HashSet<ObjectId>,
    direct_rewrites: &mut Vec<DirectRewriteEntry>,
    budget: &mut usize,
) -> Result<()> {
    check_depth(depth)?;
    match role {
        ContainerRole::Properties => {
            for (key, value) in dict.iter() {
                charge_node(budget)?;
                inspect_property_entry(
                    document,
                    container_id,
                    path,
                    key,
                    value,
                    depth + 1,
                    resolved,
                    indirect_ocmds,
                    extra_ocg_ids,
                    direct_rewrites,
                    budget,
                )?;
            }
        }
        ContainerRole::Resources => {
            for (key, value) in dict.iter() {
                charge_node(budget)?;
                let child_role = match key.as_slice() {
                    b"Properties" => Some(ContainerRole::Properties),
                    b"XObject" => Some(ContainerRole::XObjectMap),
                    b"Pattern" => Some(ContainerRole::PatternMap),
                    b"ExtGState" => Some(ContainerRole::ExtGStateMap),
                    b"Font" => Some(ContainerRole::FontMap),
                    _ => None,
                };
                if let Some(child_role) = child_role {
                    match value {
                        Object::Reference(id) => stack.push((*id, child_role, depth + 1)),
                        Object::Dictionary(child_dict) => {
                            path.push(key.clone());
                            inspect_container_dict(
                                document,
                                container_id,
                                path,
                                child_dict,
                                child_role,
                                depth + 1,
                                resolved,
                                stack,
                                indirect_ocmds,
                                extra_ocg_ids,
                                direct_rewrites,
                                budget,
                            )?;
                            path.pop();
                        }
                        _ => {}
                    }
                }
            }
        }
        ContainerRole::XObjectMap
        | ContainerRole::PatternMap
        | ContainerRole::FontMap
        | ContainerRole::ExtGStateMap => {
            for (key, value) in dict.iter() {
                charge_node(budget)?;
                match value {
                    Object::Reference(id) => {
                        stack.push((*id, ContainerRole::PageOrStream, depth + 1));
                    }
                    Object::Dictionary(sub) => {
                        path.push(key.clone());
                        inspect_container_dict(
                            document,
                            container_id,
                            path,
                            sub,
                            ContainerRole::PageOrStream,
                            depth + 1,
                            resolved,
                            stack,
                            indirect_ocmds,
                            extra_ocg_ids,
                            direct_rewrites,
                            budget,
                        )?;
                        path.pop();
                    }
                    _ => {}
                }
            }
        }
        ContainerRole::AppearanceMap => {
            for (key, value) in dict.iter() {
                charge_node(budget)?;
                match value {
                    Object::Reference(id) => match document.objects.get(id) {
                        Some(Object::Stream(_)) => {
                            stack.push((*id, ContainerRole::PageOrStream, depth + 1));
                        }
                        _ => {
                            stack.push((*id, ContainerRole::AppearanceMap, depth + 1));
                        }
                    },
                    Object::Dictionary(sub) => {
                        path.push(key.clone());
                        inspect_container_dict(
                            document,
                            container_id,
                            path,
                            sub,
                            ContainerRole::AppearanceMap,
                            depth + 1,
                            resolved,
                            stack,
                            indirect_ocmds,
                            extra_ocg_ids,
                            direct_rewrites,
                            budget,
                        )?;
                        path.pop();
                    }
                    _ => {}
                }
            }
        }
        ContainerRole::PageOrStream => {
            for (key, value) in dict.iter() {
                charge_node(budget)?;
                match key.as_slice() {
                    b"OC" => {
                        inspect_oc_slot(
                            document,
                            container_id,
                            path,
                            key,
                            value,
                            depth + 1,
                            resolved,
                            indirect_ocmds,
                            extra_ocg_ids,
                            direct_rewrites,
                            budget,
                        )?;
                    }
                    b"Resources" => match value {
                        Object::Reference(id) => {
                            stack.push((*id, ContainerRole::Resources, depth + 1));
                        }
                        Object::Dictionary(res_dict) => {
                            path.push(key.clone());
                            inspect_container_dict(
                                document,
                                container_id,
                                path,
                                res_dict,
                                ContainerRole::Resources,
                                depth + 1,
                                resolved,
                                stack,
                                indirect_ocmds,
                                extra_ocg_ids,
                                direct_rewrites,
                                budget,
                            )?;
                            path.pop();
                        }
                        _ => {}
                    },
                    b"SMask" | b"Mask" | b"G" | b"ExtGState" => match value {
                        Object::Reference(id) => {
                            stack.push((*id, ContainerRole::PageOrStream, depth + 1));
                        }
                        Object::Dictionary(sub) => {
                            path.push(key.clone());
                            inspect_container_dict(
                                document,
                                container_id,
                                path,
                                sub,
                                ContainerRole::PageOrStream,
                                depth + 1,
                                resolved,
                                stack,
                                indirect_ocmds,
                                extra_ocg_ids,
                                direct_rewrites,
                                budget,
                            )?;
                            path.pop();
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn inspect_property_entry(
    document: &Document,
    container_id: ObjectId,
    path: &[Vec<u8>],
    prop_key: &[u8],
    value: &Object,
    depth: usize,
    resolved: Option<&ResolvedLayers>,
    indirect_ocmds: &mut HashMap<ObjectId, bool>,
    extra_ocg_ids: &mut HashSet<ObjectId>,
    direct_rewrites: &mut Vec<DirectRewriteEntry>,
    budget: &mut usize,
) -> Result<()> {
    match value {
        Object::Reference(_) => {
            let Some((Some(target_id), Object::Dictionary(dict))) =
                resolve_oc_target(document, value, depth, budget)?
            else {
                return Ok(());
            };
            if is_property_ocmd_dict(document, dict, depth, budget)? {
                if let std::collections::hash_map::Entry::Vacant(slot) =
                    indirect_ocmds.entry(target_id)
                {
                    let visible = match resolved {
                        Some(layers) => layers.eval_ocmd_dict(document, dict, depth + 1, budget)?,
                        None => true,
                    };
                    slot.insert(visible);
                }
            } else if is_ocg_dict(document, dict, depth, budget)? {
                extra_ocg_ids.insert(target_id);
            }
        }
        Object::Dictionary(dict) => {
            if is_property_ocmd_dict(document, dict, depth, budget)? {
                let visible = match resolved {
                    Some(layers) => layers.eval_ocmd_dict(document, dict, depth + 1, budget)?,
                    None => true,
                };
                direct_rewrites.push(DirectRewriteEntry {
                    container_id,
                    dict_path: path.to_vec(),
                    entry_key: prop_key.to_vec(),
                    kind: DirectRewriteKind::PropertyOcmd,
                    visible,
                });
            }
        }
        _ => {}
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn inspect_oc_slot(
    document: &Document,
    container_id: ObjectId,
    path: &[Vec<u8>],
    oc_key: &[u8],
    value: &Object,
    depth: usize,
    resolved: Option<&ResolvedLayers>,
    indirect_ocmds: &mut HashMap<ObjectId, bool>,
    extra_ocg_ids: &mut HashSet<ObjectId>,
    direct_rewrites: &mut Vec<DirectRewriteEntry>,
    budget: &mut usize,
) -> Result<()> {
    match value {
        Object::Reference(_) => {
            let Some((Some(target_id), Object::Dictionary(dict))) =
                resolve_oc_target(document, value, depth, budget)?
            else {
                return Ok(());
            };
            if is_oc_slot_ocmd_dict(document, dict, depth, budget)? {
                if let std::collections::hash_map::Entry::Vacant(slot) =
                    indirect_ocmds.entry(target_id)
                {
                    let visible = match resolved {
                        Some(layers) => layers.eval_ocmd_dict(document, dict, depth + 1, budget)?,
                        None => true,
                    };
                    slot.insert(visible);
                }
            } else if is_ocg_dict(document, dict, depth, budget)? {
                extra_ocg_ids.insert(target_id);
            }
        }
        Object::Dictionary(dict) => {
            if is_oc_slot_ocmd_dict(document, dict, depth, budget)? {
                let visible = match resolved {
                    Some(layers) => layers.eval_ocmd_dict(document, dict, depth + 1, budget)?,
                    None => true,
                };
                direct_rewrites.push(DirectRewriteEntry {
                    container_id,
                    dict_path: path.to_vec(),
                    entry_key: oc_key.to_vec(),
                    kind: DirectRewriteKind::DirectOc,
                    visible,
                });
            }
        }
        _ => {}
    }
    Ok(())
}

fn rewrite_indirect_ocmd_dict(dict: &mut Dictionary, visible: bool, gate_off: Option<ObjectId>) {
    dict.remove(b"VE");
    dict.remove(b"P");
    dict.set("Type", Object::Name(b"OCMD".to_vec()));
    if visible {
        dict.set("OCGs", Object::Array(Vec::new()));
    } else if let Some(gate_id) = gate_off {
        dict.set("OCGs", Object::Array(vec![Object::Reference(gate_id)]));
        dict.set("P", Object::Name(b"AllOn".to_vec()));
    }
}

fn apply_direct_rewrite_entry(
    document: &mut Document,
    entry: &DirectRewriteEntry,
    gate_off: Option<ObjectId>,
    gate_on_ocmd: Option<ObjectId>,
) {
    let Some(root_obj) = document.objects.get_mut(&entry.container_id) else {
        return;
    };
    let mut current_dict = match root_obj {
        Object::Dictionary(d) => d,
        Object::Stream(s) => &mut s.dict,
        _ => return,
    };
    for step in &entry.dict_path {
        match current_dict.get_mut(step.as_slice()) {
            Ok(Object::Dictionary(next)) => current_dict = next,
            _ => return,
        }
    }
    match entry.kind {
        DirectRewriteKind::PropertyOcmd => {
            if entry.visible {
                if let Some(on_id) = gate_on_ocmd {
                    current_dict.set(entry.entry_key.clone(), Object::Reference(on_id));
                }
            } else if let Some(off_id) = gate_off {
                current_dict.set(entry.entry_key.clone(), Object::Reference(off_id));
            }
        }
        DirectRewriteKind::DirectOc => {
            if entry.visible {
                current_dict.remove(&entry.entry_key);
            } else if let Some(off_id) = gate_off {
                current_dict.set(entry.entry_key.clone(), Object::Reference(off_id));
            }
        }
    }
}
