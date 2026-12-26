//! Vector-only page size equalization (D49).
//!
//! Appends an incremental revision normalizing selected pages to target visible
//! dimensions in standard 1/72-inch PDF user space without re-encoding images,
//! fonts, or existing content streams:
//! - Wraps `/Contents` in deduplicated `q M cm [clip] ... Q` streams (extra
//!   `Q`s for open `q`; `M cm [clip]` without `q`/suffix for underflow `Q`,
//!   keeping tagged MCIDs intact).
//! - Updates `MediaBox`/`CropBox`/`BleedBox`/`TrimBox`/`ArtBox`, preserves
//!   `/Rotate`, and folds + removes `/UserUnit`.
//! - Reuses `split_pages::transform_annotation_geometry` for annotations,
//!   widgets, and `/AP` streams, plus uniform scaling of `/RD`, `/BS`, `/Border`,
//!   and `/DA` font sizes.
//! - Rewrites explicit local destinations pointing to resized pages across
//!   `/Dests`, `/Names /Dests`, `/Outlines`, `/OpenAction`, and all pages'
//!   annotation `/Dest`/`/A` entries.
//! - Clones page-level `/Resources /Pattern` entries with composed `/Matrix`
//!   (leaving a page alone and reporting `skippedPatternPages` when a Form
//!   XObject lacking its own `/Resources` uses a page pattern).
//! - Updates `/StructTreeRoot` `/Layout /BBox` attributes for resized pages.

use super::*;
use crate::catalog::{CATALOG_WALK_DEPTH_LIMIT, CATALOG_WALK_NODE_LIMIT};
use crate::internal_destinations::{deref_local, deref_local_with_id};
use crate::split_pages::{
    annotation_array, is_instruction_number,
    transform_annotation_geometry_preserving_invalid_appearances, PdfMatrix,
};

const MAX_TARGET_POINTS: f64 = 1.0e6;
const NOOP_BOX_TOLERANCE: f64 = 1e-3;
const MAX_STRUCT_WALK_NODES: usize = 65_536;
const MAX_FORM_CHECK_DEPTH: usize = 8;
const MAX_FORM_CHECK_NODES: usize = 256;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct EqualizePageInstruction {
    pub(crate) page_index: u32,
    pub(crate) target_width: f64,
    pub(crate) target_height: f64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct EqualizePageSizesPayload {
    pub(crate) pages: Vec<EqualizePageInstruction>,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EqualizePageSizesReport {
    pub(crate) page_count: u32,
    pub(crate) modified_pages: u32,
    pub(crate) skipped_pages: u32,
    pub(crate) skipped_pattern_pages: u32,
}

#[derive(Clone, Copy)]
struct PageTransformPlan {
    page_number: u32,
    page_id: ObjectId,
    rotation: i64,
    scale: f64,
    tx: f64,
    ty: f64,
    dst_box: PdfRect,
    source_clip: Option<PdfRect>,
    needs_change: bool,
}

impl PageTransformPlan {
    fn matrix(&self) -> [f64; 6] {
        [self.scale, 0.0, 0.0, self.scale, self.tx, self.ty]
    }
}

fn validate_payload(payload: EqualizePageSizesPayload) -> Result<EqualizePageSizesPayload> {
    if payload.pages.len() > MAX_PATH_INPUT_PDF_PAGES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            format!(
                "equalize-page-sizes exceeds the {MAX_PATH_INPUT_PDF_PAGES}-page admission ceiling"
            ),
        ));
    }
    let mut seen = HashSet::with_capacity(payload.pages.len());
    for page in &payload.pages {
        if !seen.insert(page.page_index) {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                format!(
                    "equalize-page-sizes names page index {} more than once",
                    page.page_index
                ),
            ));
        }
        if !is_instruction_number(page.target_width)
            || !is_instruction_number(page.target_height)
            || page.target_width <= 0.0
            || page.target_height <= 0.0
            || page.target_width > MAX_TARGET_POINTS
            || page.target_height > MAX_TARGET_POINTS
        {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "equalize-page-sizes target dimensions must be finite positive numbers",
            ));
        }
    }
    Ok(payload)
}

fn compute_page_transform(
    document: &impl PdfObjectSource,
    page_number: u32,
    page_id: ObjectId,
    instruction: EqualizePageInstruction,
) -> Result<PageTransformPlan> {
    let rotation = resolve_page_rotation(document, page_id)?;
    let user_unit = resolve_page_user_unit(document, page_id)?;
    let media_box = resolve_inherited_box(document, page_id, b"MediaBox")?;
    let src_view = resolve_page_view(document, page_id)?;
    let (src_w, src_h) = (src_view.width(), src_view.height());
    if !src_w.is_finite() || !src_h.is_finite() || src_w <= 0.0 || src_h <= 0.0 {
        return Err(corrupt(format!(
            "Page {page_number} has non-positive dimensions"
        )));
    }
    // Target dimensions are visible (post-/Rotate); express dst MediaBox unrotated.
    let (dst_w, dst_h) = if rotation % 180 != 0 {
        (instruction.target_height, instruction.target_width)
    } else {
        (instruction.target_width, instruction.target_height)
    };
    let dst_box = PdfRect {
        x1: 0.0,
        y1: 0.0,
        x2: dst_w,
        y2: dst_h,
    };
    let scale = (dst_w / src_w).min(dst_h / src_h);
    let tx = ((dst_w - scale * src_w) * 0.5).max(0.0) - scale * src_view.x1;
    let ty = ((dst_h - scale * src_h) * 0.5).max(0.0) - scale * src_view.y1;
    if !scale.is_finite() || scale <= 0.0 || !tx.is_finite() || !ty.is_finite() {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            format!("Computed invalid transform for page {page_number}"),
        ));
    }

    let rect_diff = |a: PdfRect, b: PdfRect| {
        (a.x1 - b.x1).abs() > NOOP_BOX_TOLERANCE
            || (a.y1 - b.y1).abs() > NOOP_BOX_TOLERANCE
            || (a.x2 - b.x2).abs() > NOOP_BOX_TOLERANCE
            || (a.y2 - b.y2).abs() > NOOP_BOX_TOLERANCE
    };
    let inset_crop = rect_diff(src_view, media_box);
    let fills_dst = (scale * src_w - dst_w).abs() <= NOOP_BOX_TOLERANCE
        && (scale * src_h - dst_h).abs() <= NOOP_BOX_TOLERANCE;
    let needs_clip = inset_crop || !fills_dst;
    let has_user_unit = document
        .dictionary(page_id)
        .ok()
        .is_some_and(|dict| dict.has(b"UserUnit"));
    let already_equal = !has_user_unit
        && (user_unit - 1.0).abs() <= 1e-6
        && !inset_crop
        && !rect_diff(media_box, dst_box)
        && (scale - 1.0).abs() <= 1e-6
        && tx.abs() <= NOOP_BOX_TOLERANCE
        && ty.abs() <= NOOP_BOX_TOLERANCE;

    Ok(PageTransformPlan {
        page_number,
        page_id,
        rotation,
        scale,
        tx,
        ty,
        dst_box,
        source_clip: needs_clip.then_some(src_view),
        needs_change: !already_equal,
    })
}

struct EqualizeAppendBase<S: ByteSource> {
    pdf: SourcePdf<S>,
    incremental: IncrementalDocument,
    all_page_ids: Vec<ObjectId>,
    plans: Vec<PageTransformPlan>,
}

/// Targeted append-base open: loads only page-tree geometry, touched pages'
/// metadata/annotations/patterns, navigation roots, and bounded struct nodes.
/// Untouched pages need content boundary checks but no image, font or page body decoding.
fn open_equalize_sizes_append_base<S: ByteSource>(
    bytes: S,
    len: u64,
    instructions: &[EqualizePageInstruction],
) -> Result<EqualizeAppendBase<S>> {
    let (parts, (all_page_ids, plans)) = {
        let cached = RangeCacheSource::new(&bytes);
        let (reader, index) = open_append_base_index(&cached, len)?;
        let mut target = TargetedLoader::new(&reader, &index);
        target.load_trailer_id();
        target.load_page_tree_all(true)?;
        let resolver = target.validate_full_page_tree()?;
        let all_page_ids = resolver
            .validated_pages()
            .ok_or_else(|| page_tree_damaged("Failed to resolve full page tree".into()))?
            .to_vec();

        let mut plans = Vec::with_capacity(instructions.len());
        let mut touched_ids = HashSet::with_capacity(instructions.len());
        for &instruction in instructions {
            let page_number = instruction.page_index.checked_add(1).ok_or_else(|| {
                domain_error(
                    NativeErrorCode::InvalidRequest,
                    "equalize-page-sizes pageIndex is out of range",
                )
            })?;
            let page_id = resolver.page_id(&target.document, page_number)?;
            let plan = compute_page_transform(&target.document, page_number, page_id, instruction)?;
            if plan.needs_change {
                touched_ids.insert(page_id);
            }
            plans.push(plan);
        }

        if !touched_ids.is_empty() {
            for &page_id in &touched_ids {
                load_touched_page_objects(&mut target, page_id)?;
            }
            load_catalog_navigation(&mut target)?;
            for &page_id in &all_page_ids {
                if !touched_ids.contains(&page_id) {
                    load_untouched_page_link_actions(&mut target, page_id)?;
                }
            }
            load_struct_tree_bounded(&mut target)?;
        }

        (target.into_parts(), (all_page_ids, plans))
    };
    let mut pdf = SourcePdf::from_targeted_parts_pub(parts, bytes, len);
    let incremental = pdf.take_append_base()?;
    Ok(EqualizeAppendBase {
        pdf,
        incremental,
        all_page_ids,
        plans,
    })
}

fn load_touched_page_objects<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    page_id: ObjectId,
) -> Result<()> {
    let page_id = target.resolve_object_id(page_id)?;
    let Some(Object::Dictionary(page)) = target.document.objects.get(&page_id).cloned() else {
        return Ok(());
    };
    for key in [b"BleedBox".as_slice(), b"TrimBox", b"ArtBox"] {
        if let Ok(opt) = page.get(key) {
            let _ = target.ensure_resolved_object(opt.clone());
        }
    }
    if let Ok(contents) = page.get(b"Contents") {
        let content_ids: Vec<ObjectId> = match target.ensure_resolved_object(contents.clone())? {
            Object::Array(items) => items.iter().filter_map(|i| i.as_reference().ok()).collect(),
            Object::Reference(id) => vec![id],
            _ => Vec::new(),
        };
        for id in content_ids {
            target.ensure_object(id)?;
            if let Some(Object::Stream(stream)) = target.document.objects.get(&id).cloned() {
                target.load_dict_keys_shallow(
                    &stream.dict,
                    &[b"Filter", b"DecodeParms", b"Length"],
                )?;
            }
        }
    }
    load_page_pattern_resources(target, page_id)?;
    if let Ok(annots) = page.get(b"Annots") {
        let mut seeds = Vec::new();
        collect_object_references(annots, &mut seeds);
        target.load_subgraph_stopping_at_pages(seeds)?;
    }
    if let Ok(beads_raw) = page.get(b"B") {
        if let Ok(Object::Array(beads)) = target.ensure_resolved_object(beads_raw.clone()) {
            for item in beads {
                if let Ok(bead_id) = item.as_reference() {
                    if target.ensure_object(bead_id).is_ok() {
                        if let Some(Object::Dictionary(bead_dict)) =
                            target.document.objects.get(&bead_id).cloned()
                        {
                            if let Ok(r_raw) = bead_dict.get(b"R") {
                                let _ = target.ensure_resolved_object(r_raw.clone());
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn load_page_pattern_resources<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    page_id: ObjectId,
) -> Result<()> {
    let mut current = Some(page_id);
    let mut seen = HashSet::new();
    while let Some(id) = current.filter(|id| seen.insert(*id)) {
        let id = target.resolve_object_id(id)?;
        let Some(Object::Dictionary(dict)) = target.document.objects.get(&id).cloned() else {
            break;
        };
        if let Ok(res_obj) = dict.get(b"Resources") {
            if let Ok(Object::Dictionary(res_dict)) = target.ensure_resolved_object(res_obj.clone())
            {
                let mut has_patterns = false;
                if let Ok(pat_obj) = res_dict.get(b"Pattern") {
                    if let Ok(Object::Dictionary(pat_dict)) =
                        target.ensure_resolved_object(pat_obj.clone())
                    {
                        has_patterns = !pat_dict.is_empty();
                        for (_, pat_val) in pat_dict.iter() {
                            if let Ok(pat_id) = pat_val.as_reference() {
                                target.ensure_object(pat_id)?;
                                let matrix = match target.document.objects.get(&pat_id) {
                                    Some(Object::Dictionary(d)) => d.get(b"Matrix").ok().cloned(),
                                    Some(Object::Stream(s)) => s.dict.get(b"Matrix").ok().cloned(),
                                    _ => None,
                                };
                                if let Some(m) = matrix {
                                    let _ = target.ensure_resolved_object(m);
                                }
                            }
                        }
                    }
                }
                if has_patterns {
                    load_form_xobjects_for_pattern_check(target, &res_dict)?;
                }
            }
            break;
        }
        current = dict.get(b"Parent").ok().and_then(|v| v.as_reference().ok());
    }
    Ok(())
}

fn load_form_xobjects_for_pattern_check<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    root_resources: &Dictionary,
) -> Result<()> {
    let mut stack = vec![(root_resources.clone(), 0usize)];
    let mut visited = HashSet::new();
    let mut nodes = 0usize;
    while let Some((res_dict, depth)) = stack.pop() {
        if depth >= MAX_FORM_CHECK_DEPTH || nodes >= MAX_FORM_CHECK_NODES {
            break;
        }
        let Ok(xobj_raw) = res_dict.get(b"XObject") else {
            continue;
        };
        let Ok(Object::Dictionary(xobjs)) = target.ensure_resolved_object(xobj_raw.clone()) else {
            continue;
        };
        for (_, val) in xobjs.iter() {
            if nodes >= MAX_FORM_CHECK_NODES {
                break;
            }
            let Ok(xobj_id) = val.as_reference() else {
                continue;
            };
            if !visited.insert(xobj_id) {
                continue;
            }
            nodes += 1;
            if target.ensure_object(xobj_id).is_err() {
                continue;
            }
            let Some(Object::Stream(stream)) = target.document.objects.get(&xobj_id).cloned()
            else {
                continue;
            };
            if stream.dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Form") {
                continue;
            }
            let _ = target.load_dict_keys_shallow(
                &stream.dict,
                &[b"Filter", b"DecodeParms", b"Length", b"Resources"],
            );
            if let Ok(child_res_raw) = stream.dict.get(b"Resources") {
                if let Ok(Object::Dictionary(child_res)) =
                    target.ensure_resolved_object(child_res_raw.clone())
                {
                    stack.push((child_res, depth + 1));
                }
            }
        }
    }
    Ok(())
}

fn load_catalog_navigation<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
) -> Result<()> {
    let mut seeds = Vec::new();
    let names = if let Ok(catalog) = target.document.catalog() {
        for key in [b"Outlines".as_slice(), b"Dests", b"OpenAction"] {
            if let Ok(value) = catalog.get(key) {
                collect_object_references(value, &mut seeds);
            }
        }
        catalog.get(b"Names").ok().cloned()
    } else {
        None
    };
    if let Some(names) = names {
        if let Ok(Object::Dictionary(names_dict)) = target.ensure_resolved_object(names) {
            if let Ok(dests) = names_dict.get(b"Dests") {
                collect_object_references(dests, &mut seeds);
            }
        }
    }
    if !seeds.is_empty() {
        target.load_subgraph_stopping_at_pages(seeds)?;
    }
    Ok(())
}

fn load_untouched_page_link_actions<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    page_id: ObjectId,
) -> Result<()> {
    let Some(Object::Dictionary(page)) = target.document.objects.get(&page_id) else {
        return Ok(());
    };
    let Ok(annots_obj) = page.get(b"Annots").cloned() else {
        return Ok(());
    };
    let Ok(Object::Array(annots)) = target.ensure_resolved_object(annots_obj) else {
        return Ok(());
    };
    let mut seeds = Vec::new();
    for item in annots {
        let dict = match item {
            Object::Reference(id) if target.ensure_object(id).is_ok() => {
                match target.document.objects.get(&id) {
                    Some(Object::Dictionary(d)) => d.clone(),
                    _ => continue,
                }
            }
            Object::Dictionary(d) => d,
            _ => continue,
        };
        for key in [b"Dest".as_slice(), b"A"] {
            if let Ok(value) = dict.get(key) {
                collect_object_references(value, &mut seeds);
            }
        }
    }
    if !seeds.is_empty() {
        target.load_subgraph_stopping_at_pages(seeds)?;
    }
    Ok(())
}

fn load_struct_tree_bounded<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
) -> Result<()> {
    let Some(root_obj) = target
        .document
        .catalog()
        .ok()
        .and_then(|c| c.get(b"StructTreeRoot").ok().cloned())
    else {
        return Ok(());
    };
    let mut pending = Vec::new();
    collect_object_references(&root_obj, &mut pending);
    let mut visited = HashSet::new();
    while let Some(id) = pending.pop() {
        if visited.len() >= MAX_STRUCT_WALK_NODES || !visited.insert(id) {
            continue;
        }
        if target.ensure_object(id).is_err() {
            continue;
        }
        match target.document.objects.get(&id) {
            Some(Object::Dictionary(dict))
                if !matches!(
                    dict.get(b"Type").and_then(Object::as_name),
                    Ok(b"Page" | b"Pages" | b"Catalog")
                ) =>
            {
                for key in [b"K".as_slice(), b"A"] {
                    if let Ok(val) = dict.get(key) {
                        collect_object_references(val, &mut pending);
                    }
                }
            }
            Some(obj @ (Object::Array(_) | Object::Reference(_))) => {
                collect_object_references(obj, &mut pending);
            }
            _ => {}
        }
    }
    Ok(())
}

/// Entry point wired from `FileRequestRunner::equalize_page_sizes_file`.
pub(crate) fn equalize_page_sizes_to_source<S: ByteSource>(
    source: S,
    len: u64,
    payload: &[u8],
    mut on_progress: impl FnMut(u32, u32) -> Result<()>,
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<(u32, Vec<u8>)> {
    let instructions = validate_payload(parse_json_sidecar_bytes(
        payload,
        "equalize-page-sizes instructions",
    )?)?;
    let EqualizeAppendBase {
        pdf,
        mut incremental,
        all_page_ids,
        plans,
    } = open_equalize_sizes_append_base(source, len, &instructions.pages)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let page_count = u32::try_from(all_page_ids.len())?;

    let mut active_plans = Vec::with_capacity(plans.len());
    let mut skipped_pattern_pages = 0u32;
    for plan in plans {
        if !plan.needs_change {
            continue;
        }
        if page_has_form_inheriting_page_pattern(
            &pdf,
            &incremental.previous_document,
            &incremental.unavailable_base_streams,
            plan.page_id,
        )? {
            skipped_pattern_pages = skipped_pattern_pages.saturating_add(1);
            continue;
        }
        active_plans.push(plan);
    }

    let modified_pages = u32::try_from(active_plans.len())?;
    let skipped_pages = page_count.saturating_sub(modified_pages);
    if active_plans.is_empty() {
        on_progress(1, 1)?;
        return Ok((
            page_count,
            serde_json::to_vec(&EqualizePageSizesReport {
                page_count,
                modified_pages: 0,
                skipped_pages,
                skipped_pattern_pages,
            })?,
        ));
    }

    on_progress(0, modified_pages)?;
    let page_matrices: HashMap<ObjectId, [f64; 6]> = active_plans
        .iter()
        .map(|p| (p.page_id, p.matrix()))
        .collect();

    let mut prefix_cache = HashMap::new();
    let mut suffix_cache = HashMap::new();
    let mut scanned_balance = HashMap::new();
    let mut pattern_cache = HashMap::new();
    let mut resources_cache = HashMap::new();
    let mut transformed_annots = HashSet::new();
    let mut transformed_beads = HashSet::new();
    let progress_stride = if modified_pages > 200 { 16 } else { 1 };

    for (idx, &plan) in active_plans.iter().enumerate() {
        apply_single_page_equalize(
            &pdf,
            &mut incremental,
            plan,
            &mut prefix_cache,
            &mut suffix_cache,
            &mut scanned_balance,
            &mut pattern_cache,
            &mut resources_cache,
            &mut transformed_annots,
            &mut transformed_beads,
        )?;
        let done = (idx as u32) + 1;
        if done == modified_pages || done.is_multiple_of(progress_stride) {
            on_progress(done, modified_pages)?;
        }
    }

    DestRewriter::new(&mut incremental, &page_matrices).rewrite_all(&all_page_ids)?;
    transform_struct_tree_bboxes(&mut incremental, &page_matrices);
    on_progress(modified_pages, modified_pages)?;

    incremental.new_document.version = incremental.get_prev_documents().version.clone();
    let revision = appended_revision_bytes(&mut incremental)?;
    let expected_object_ids = collect_incremental_append_object_ids(&incremental);
    let written = write(&revision)?;
    validate_incremental_append_bytes(
        &written,
        len,
        incremental.previous_xref_start(),
        &expected_object_ids,
    )?;
    validate_equalize_revision_postconditions(&incremental, page_count, &active_plans)?;

    Ok((
        page_count,
        serde_json::to_vec(&EqualizePageSizesReport {
            page_count,
            modified_pages,
            skipped_pages,
            skipped_pattern_pages,
        })?,
    ))
}

#[allow(clippy::too_many_arguments)]
fn apply_single_page_equalize<S: ByteSource>(
    pdf: &SourcePdf<S>,
    incremental: &mut IncrementalDocument,
    plan: PageTransformPlan,
    prefix_cache: &mut HashMap<Vec<u8>, ObjectId>,
    suffix_cache: &mut HashMap<Vec<u8>, ObjectId>,
    scanned_balance: &mut HashMap<Vec<ObjectId>, (usize, usize)>,
    pattern_cache: &mut HashMap<(ObjectId, [u64; 6]), ObjectId>,
    resources_cache: &mut HashMap<(ObjectId, [u64; 6]), ObjectId>,
    transformed_annots: &mut HashSet<ObjectId>,
    transformed_beads: &mut HashSet<ObjectId>,
) -> Result<()> {
    let base_page = incremental
        .previous_document
        .get_dictionary(plan.page_id)?
        .clone();
    let mut page = base_page.clone();

    wrap_page_contents(
        pdf,
        &incremental.previous_document,
        &incremental.unavailable_base_streams,
        &mut incremental.new_document,
        &mut page,
        plan,
        prefix_cache,
        suffix_cache,
        scanned_balance,
    )?;
    transform_page_patterns(
        pdf,
        &incremental.previous_document,
        &incremental.unavailable_base_streams,
        &mut incremental.new_document,
        plan.page_id,
        &mut page,
        plan.matrix(),
        pattern_cache,
        resources_cache,
    )?;
    transform_page_annotations(
        &incremental.previous_document,
        &mut incremental.new_document,
        &mut page,
        plan,
        transformed_annots,
    )?;
    transform_page_article_beads(
        &incremental.previous_document,
        &mut incremental.new_document,
        &base_page,
        plan.matrix(),
        transformed_beads,
    );

    let (media_obj, mut box_spellings) = exact_box_object_and_spellings(b"MediaBox", plan.dst_box)?;
    let (crop_obj, crop_spellings) = exact_box_object_and_spellings(b"CropBox", plan.dst_box)?;
    box_spellings.extend(crop_spellings);
    page.set("MediaBox", media_obj);
    page.set("CropBox", crop_obj);
    page.remove(b"UserUnit");
    page.remove(b"Thumb");

    let matrix = PdfMatrix::from_values(plan.matrix());
    for key in [b"BleedBox".as_slice(), b"TrimBox", b"ArtBox"] {
        if let Some(src_rect) = base_page
            .get(key)
            .ok()
            .and_then(|raw| deref_local(&incremental.previous_document, raw))
            .and_then(|obj| parse_rect(obj).ok())
        {
            let clamped =
                intersect_rect(matrix.bounds(src_rect), plan.dst_box).unwrap_or(plan.dst_box);
            let (obj, spellings) = exact_box_object_and_spellings(key, clamped)?;
            page.set(key.to_vec(), obj);
            box_spellings.extend(spellings);
        }
    }

    for key in [
        b"MediaBox".as_slice(),
        b"CropBox",
        b"BleedBox",
        b"TrimBox",
        b"ArtBox",
        b"UserUnit",
    ] {
        let mut prefix = Vec::new();
        path_key(&mut prefix, key);
        incremental.set_real_spellings(plan.page_id, &prefix, Vec::new());
    }
    let entry = incremental.pending_reals.entry(plan.page_id).or_default();
    for (path, bits, text) in box_spellings {
        entry.insert(path, (bits, text));
    }

    incremental.new_document.set_object(plan.page_id, page);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn wrap_page_contents<S: ByteSource>(
    pdf: &SourcePdf<S>,
    base: &Document,
    unavailable_base_streams: &HashSet<ObjectId>,
    target: &mut Document,
    page: &mut Dictionary,
    plan: PageTransformPlan,
    prefix_cache: &mut HashMap<Vec<u8>, ObjectId>,
    suffix_cache: &mut HashMap<Vec<u8>, ObjectId>,
    scanned_balance: &mut HashMap<Vec<ObjectId>, (usize, usize)>,
) -> Result<()> {
    let content_ids = content_stream_ids_from_base(base, target, page)?;
    if content_ids.is_empty() {
        return Ok(());
    }

    let (underflow, open_depth) = match scanned_balance.get(&content_ids) {
        Some(&balance) => balance,
        None => {
            let balance = scan_page_graphics_state(
                base,
                page,
                Some(pdf as StructuralSource),
                Some(unavailable_base_streams),
            )?;
            scanned_balance.insert(content_ids.clone(), balance);
            balance
        }
    };

    let mut ops = vec![placement_cm(plan.matrix())?];
    if let Some(clip) = plan.source_clip {
        let rect = [clip.x1, clip.y1, clip.width(), clip.height()].map(number_object);
        ops.extend([
            lopdf::content::Operation::new("re", rect.to_vec()),
            lopdf::content::Operation::new("W", Vec::new()),
            lopdf::content::Operation::new("n", Vec::new()),
        ]);
    }
    let encoded = lopdf::content::Content { operations: ops }.encode()?;
    let limit_err = || {
        domain_error(
            NativeErrorCode::TooLarge,
            "equalize-page-sizes graphics-state wrapper exceeds byte ceiling",
        )
    };

    // Underflow `Q`: install `M cm [clip]` directly on the empty stack with no
    // `q` and no suffix so stray `Q` stays a no-op and MCIDs stay intact.
    // Balanced / open `q`: wrap in `q M cm [clip] ... Q*(open_depth + 1)`.
    let mut prefix_bytes = Vec::with_capacity(encoded.len() + 3);
    if underflow == 0 {
        prefix_bytes.extend_from_slice(b"q ");
    }
    prefix_bytes.extend_from_slice(&encoded);
    prefix_bytes.push(b'\n');
    if prefix_bytes.len() > MAX_DECOMPRESSED_PDF_STREAM_BYTES {
        return Err(limit_err());
    }
    let prefix_id = *prefix_cache.entry(prefix_bytes.clone()).or_insert_with(|| {
        target.add_object(Object::Stream(Stream::new(Dictionary::new(), prefix_bytes)))
    });

    let mut wrapped = Vec::with_capacity(content_ids.len() + 2);
    wrapped.push(Object::Reference(prefix_id));
    wrapped.extend(content_ids.into_iter().map(Object::Reference));
    if underflow == 0 {
        let restores = open_depth.checked_add(1).ok_or_else(limit_err)?;
        let suffix_len = restores
            .checked_mul(2)
            .and_then(|n| n.checked_add(1))
            .filter(|&n| n <= MAX_DECOMPRESSED_PDF_STREAM_BYTES)
            .ok_or_else(limit_err)?;
        let mut suffix_bytes = Vec::with_capacity(suffix_len);
        suffix_bytes.push(b'\n');
        for _ in 0..restores {
            suffix_bytes.extend_from_slice(b"Q\n");
        }
        let suffix_id = *suffix_cache.entry(suffix_bytes.clone()).or_insert_with(|| {
            target.add_object(Object::Stream(Stream::new(Dictionary::new(), suffix_bytes)))
        });
        wrapped.push(Object::Reference(suffix_id));
    }
    page.set("Contents", Object::Array(wrapped));
    Ok(())
}

fn hydrate_base_stream<S: ByteSource>(
    pdf: &SourcePdf<S>,
    unavailable_base_streams: &HashSet<ObjectId>,
    stream_id: Option<ObjectId>,
    stream: &Stream,
) -> Result<Option<Stream>> {
    let mut cloned = stream.clone();
    if let Some(id) = stream_id.filter(|id| unavailable_base_streams.contains(id)) {
        let Some((offset, byte_len)) = pdf.raw_stream_range(id) else {
            return Ok(None);
        };
        if byte_len > MAX_ENCODED_PDF_BYTES as u64 {
            return Ok(None);
        }
        let mut raw = vec![0u8; byte_len as usize];
        pdf.bytes_ref()
            .read_at(offset, &mut raw)
            .map_err(io_domain_error)?;
        cloned.content = raw;
    }
    cloned.start_position = None;
    Ok(Some(cloned))
}

fn resolve_inherited_resources(
    base: &Document,
    page_id: ObjectId,
) -> Option<(Option<ObjectId>, &Dictionary)> {
    let mut current = Some(page_id);
    let mut seen = HashSet::new();
    while let Some(id) = current.filter(|id| seen.insert(*id)) {
        let dict = base.get_dictionary(id).ok()?;
        if let Ok(res_obj) = dict.get(b"Resources") {
            let (res_id, resolved) = deref_local_with_id(base, res_obj)?;
            return Some((res_id, resolved.as_dict().ok()?));
        }
        current = dict.get(b"Parent").ok().and_then(|v| v.as_reference().ok());
    }
    None
}

fn matrix_cache_key(matrix: [f64; 6]) -> [u64; 6] {
    matrix.map(|v| {
        if v == 0.0 {
            0.0f64.to_bits()
        } else {
            v.to_bits()
        }
    })
}

/// Leaves a page alone when a reachable Form XObject lacks its own `/Resources`
/// and uses a page-level `/Pattern`, or when traversal hits the depth/node
/// ceiling before finishing verification (D49 Req 6).
fn page_has_form_inheriting_page_pattern<S: ByteSource>(
    pdf: &SourcePdf<S>,
    base: &Document,
    unavailable_base_streams: &HashSet<ObjectId>,
    page_id: ObjectId,
) -> Result<bool> {
    let Some((_, res_dict)) = resolve_inherited_resources(base, page_id) else {
        return Ok(false);
    };
    let Some(pat_dict) = res_dict
        .get(b"Pattern")
        .ok()
        .and_then(|o| deref_local(base, o))
        .and_then(|o| o.as_dict().ok())
        .filter(|d| !d.is_empty())
    else {
        return Ok(false);
    };
    let pattern_names: HashSet<&[u8]> = pat_dict.iter().map(|(k, _)| k.as_slice()).collect();

    let mut stack = vec![(res_dict, 0usize)];
    let mut visited = HashSet::new();
    let mut nodes = 0usize;
    while let Some((cur_res, depth)) = stack.pop() {
        if depth >= MAX_FORM_CHECK_DEPTH || nodes >= MAX_FORM_CHECK_NODES {
            return Ok(true);
        }
        let Some(xobjs) = cur_res
            .get(b"XObject")
            .ok()
            .and_then(|o| deref_local(base, o))
            .and_then(|o| o.as_dict().ok())
        else {
            continue;
        };
        for (_, val) in xobjs.iter() {
            if nodes >= MAX_FORM_CHECK_NODES {
                return Ok(true);
            }
            let Some((xobj_id, resolved)) = deref_local_with_id(base, val) else {
                if val.as_reference().is_ok() {
                    return Ok(true);
                }
                continue;
            };
            let Object::Stream(stream) = resolved else {
                continue;
            };
            if xobj_id.is_some_and(|id| !visited.insert(id)) {
                continue;
            }
            nodes += 1;
            if stream.dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Form") {
                continue;
            }
            if let Some(child_res) = stream
                .dict
                .get(b"Resources")
                .ok()
                .and_then(|o| deref_local(base, o))
                .and_then(|o| o.as_dict().ok())
            {
                stack.push((child_res, depth + 1));
                continue;
            }
            let Some(hydrated) =
                hydrate_base_stream(pdf, unavailable_base_streams, xobj_id, stream)?
            else {
                return Ok(true);
            };
            let Ok(decoded) = hydrated.decompressed_content() else {
                return Ok(true);
            };
            if decoded.len() > MAX_DECOMPRESSED_PDF_STREAM_BYTES {
                return Ok(true);
            }
            let Ok(Ok(content)) = content_parse::parse_content(&decoded) else {
                return Ok(true);
            };
            if content.operations.iter().any(|op| {
                (matches!(op.operator.as_str(), "scn" | "SCN")
                    && op
                        .operands
                        .iter()
                        .any(|o| o.as_name().ok().is_some_and(|n| pattern_names.contains(n))))
                    || (matches!(op.operator.as_str(), "cs" | "CS")
                        && op.operands.first().and_then(|o| o.as_name().ok()) == Some(b"Pattern"))
            }) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn transform_page_patterns<S: ByteSource>(
    pdf: &SourcePdf<S>,
    base: &Document,
    unavailable_base_streams: &HashSet<ObjectId>,
    target: &mut Document,
    page_id: ObjectId,
    page: &mut Dictionary,
    matrix: [f64; 6],
    pattern_cache: &mut HashMap<(ObjectId, [u64; 6]), ObjectId>,
    resources_cache: &mut HashMap<(ObjectId, [u64; 6]), ObjectId>,
) -> Result<()> {
    let Some((res_id, res_dict)) = resolve_inherited_resources(base, page_id) else {
        return Ok(());
    };
    let Some(pat_dict) = res_dict
        .get(b"Pattern")
        .ok()
        .and_then(|o| deref_local(base, o))
        .and_then(|o| o.as_dict().ok())
        .filter(|d| !d.is_empty())
    else {
        return Ok(());
    };

    let key = matrix_cache_key(matrix);
    if let Some(shared_res_id) = res_id {
        if let Some(&cached_res) = resources_cache.get(&(shared_res_id, key)) {
            page.set("Resources", Object::Reference(cached_res));
            return Ok(());
        }
    }

    let m = PdfMatrix::from_values(matrix);
    let mut new_patterns = Dictionary::new();
    let mut changed = false;
    for (name, val) in pat_dict.iter() {
        match deref_local_with_id(base, val) {
            Some((pat_id, Object::Dictionary(dict))) => {
                if let Some(id) = pat_id {
                    if let Some(&cached) = pattern_cache.get(&(id, key)) {
                        new_patterns.set(name.clone(), Object::Reference(cached));
                        changed = true;
                        continue;
                    }
                }
                let mut cloned = dict.clone();
                cloned.set("Matrix", compose_pattern_matrix(base, &cloned, m)?);
                let new_id = target.add_object(Object::Dictionary(cloned));
                if let Some(id) = pat_id {
                    pattern_cache.insert((id, key), new_id);
                }
                new_patterns.set(name.clone(), Object::Reference(new_id));
                changed = true;
            }
            Some((pat_id, Object::Stream(stream))) => {
                if let Some(id) = pat_id {
                    if let Some(&cached) = pattern_cache.get(&(id, key)) {
                        new_patterns.set(name.clone(), Object::Reference(cached));
                        changed = true;
                        continue;
                    }
                }
                let mut cloned =
                    hydrate_base_stream(pdf, unavailable_base_streams, pat_id, stream)?
                        .ok_or_else(|| {
                            domain_error(
                                NativeErrorCode::TooLarge,
                                "Tiling pattern stream unavailable or exceeds ceiling",
                            )
                        })?;
                cloned
                    .dict
                    .set("Matrix", compose_pattern_matrix(base, &cloned.dict, m)?);
                let new_id = target.add_object(Object::Stream(cloned));
                if let Some(id) = pat_id {
                    pattern_cache.insert((id, key), new_id);
                }
                new_patterns.set(name.clone(), Object::Reference(new_id));
                changed = true;
            }
            _ => new_patterns.set(name.clone(), val.clone()),
        }
    }
    if changed {
        let mut new_res = res_dict.clone();
        new_res.set("Pattern", Object::Dictionary(new_patterns));
        if let Some(shared_res_id) = res_id {
            let new_res_id = target.add_object(Object::Dictionary(new_res));
            resources_cache.insert((shared_res_id, key), new_res_id);
            page.set("Resources", Object::Reference(new_res_id));
        } else {
            page.set("Resources", Object::Dictionary(new_res));
        }
    }
    Ok(())
}

/// Transforms each article bead `/R` rectangle referenced by the page's `/B`
/// array (ISO 32000-1 §12.4.3).
fn transform_page_article_beads(
    base: &Document,
    target: &mut Document,
    page: &Dictionary,
    matrix: [f64; 6],
    transformed_beads: &mut HashSet<ObjectId>,
) {
    let Some(beads) = page
        .get(b"B")
        .ok()
        .and_then(|raw| deref_local(base, raw))
        .and_then(|obj| obj.as_array().ok())
    else {
        return;
    };
    let m = PdfMatrix::from_values(matrix);
    for entry in beads {
        let Ok(bead_id) = entry.as_reference() else {
            continue;
        };
        if !transformed_beads.insert(bead_id) {
            continue;
        }
        let Ok(mut dict) = base.get_dictionary(bead_id).cloned() else {
            continue;
        };
        if let Some(rect) = dict
            .get(b"R")
            .ok()
            .and_then(|raw| deref_local(base, raw))
            .and_then(|obj| parse_rect(obj).ok())
        {
            dict.set("R", rect_object(m.bounds(rect)));
            target.set_object(bead_id, Object::Dictionary(dict));
        }
    }
}

fn compose_pattern_matrix(base: &Document, dict: &Dictionary, m: PdfMatrix) -> Result<Object> {
    let existing = dict
        .get(b"Matrix")
        .ok()
        .and_then(|obj| deref_local(base, obj))
        .and_then(|obj| obj.as_array().ok())
        .filter(|arr| arr.len() == 6)
        .and_then(|arr| {
            let vals: Option<Vec<f64>> = arr
                .iter()
                .map(|item| object_to_f64(deref_local(base, item)?).ok())
                .collect();
            vals.map(|v| PdfMatrix::from_values([v[0], v[1], v[2], v[3], v[4], v[5]]))
        })
        .unwrap_or(PdfMatrix::IDENTITY);
    Ok(Object::Array(m.concat(existing).operands()))
}

fn transform_page_annotations(
    base: &Document,
    target: &mut Document,
    page: &mut Dictionary,
    plan: PageTransformPlan,
    transformed_annots: &mut HashSet<ObjectId>,
) -> Result<()> {
    let Some(annots) = page
        .get(b"Annots")
        .ok()
        .and_then(|raw| deref_local(base, raw))
        .and_then(|obj| obj.as_array().ok())
        .filter(|a| !a.is_empty())
        .cloned()
    else {
        return Ok(());
    };

    let matrix = plan.matrix();
    let mut new_annots = Vec::with_capacity(annots.len());
    let mut array_changed = false;
    let mut popups = Vec::new();

    for entry in annots {
        match entry {
            Object::Reference(annot_id) => {
                let Ok(mut dict) = base.get_dictionary(annot_id).cloned() else {
                    new_annots.push(Object::Reference(annot_id));
                    continue;
                };
                if let Ok(popup_ref) = dict.get(b"Popup").and_then(Object::as_reference) {
                    popups.push(popup_ref);
                }
                transform_single_annotation(base, target, &mut dict, matrix, plan)?;
                if transformed_annots.insert(annot_id) {
                    target.set_object(annot_id, Object::Dictionary(dict));
                    new_annots.push(Object::Reference(annot_id));
                } else {
                    let cloned_id = target.add_object(Object::Dictionary(dict));
                    new_annots.push(Object::Reference(cloned_id));
                    array_changed = true;
                }
            }
            Object::Dictionary(mut dict) => {
                if let Ok(popup_ref) = dict.get(b"Popup").and_then(Object::as_reference) {
                    popups.push(popup_ref);
                }
                transform_single_annotation(base, target, &mut dict, matrix, plan)?;
                new_annots.push(Object::Dictionary(dict));
                array_changed = true;
            }
            other => new_annots.push(other),
        }
    }

    for popup_id in popups {
        if transformed_annots.insert(popup_id) {
            if let Ok(mut dict) = base.get_dictionary(popup_id).cloned() {
                transform_single_annotation(base, target, &mut dict, matrix, plan)?;
                target.set_object(popup_id, Object::Dictionary(dict));
            }
        }
    }
    if array_changed {
        page.set("Annots", Object::Array(new_annots));
    }
    Ok(())
}

/// Reuses `split_pages::transform_annotation_geometry` for Rect, QuadPoints, L,
/// CL, Vertices, InkList, editor metadata, and `/AP`, then uniformly scales
/// `/RD`, `/BS`, `/Border`, and non-EVB `/DA` font sizes.
fn transform_single_annotation(
    base: &Document,
    target: &mut Document,
    annotation: &mut Dictionary,
    matrix: [f64; 6],
    plan: PageTransformPlan,
) -> Result<()> {
    let has_evb_editor = crate::text_box_font::editor_geometry(annotation).is_some();
    transform_annotation_geometry_preserving_invalid_appearances(
        target,
        annotation,
        matrix,
        Some(base),
        plan.rotation,
    )?;
    if (plan.scale - 1.0).abs() <= 1e-6 {
        return Ok(());
    }

    let source = AppendedRevision::from_documents(base, target);
    let scale = plan.scale;
    if let Some(rd) = annotation_array(&source, annotation, b"RD").filter(|a| a.len() == 4) {
        if let Some(scaled) = scale_numbers(&source, &rd, scale) {
            annotation.set("RD", Object::Array(scaled));
        }
    }
    if let Some(bs_dict) = annotation
        .get(b"BS")
        .ok()
        .and_then(|o| deref_local(base, o))
        .and_then(|o| o.as_dict().ok())
    {
        let mut cloned = bs_dict.clone();
        let mut changed = false;
        if let Some(w) = cloned
            .get(b"W")
            .ok()
            .and_then(|o| source.resolved(o).and_then(object_to_f64).ok())
            .filter(|w| w.is_finite() && *w > 0.0)
        {
            cloned.set("W", number_object(w * scale));
            changed = true;
        }
        if let Some(scaled) = cloned
            .get(b"D")
            .ok()
            .and_then(|o| deref_local(base, o))
            .and_then(|o| o.as_array().ok())
            .and_then(|dash| scale_numbers(&source, dash, scale))
        {
            cloned.set("D", Object::Array(scaled));
            changed = true;
        }
        if changed {
            annotation.set("BS", Object::Dictionary(cloned));
        }
    }
    if let Some(border) =
        annotation_array(&source, annotation, b"Border").filter(|b| b.len() == 3 || b.len() == 4)
    {
        if let Some(mut scaled) = scale_numbers(&source, &border[..3], scale) {
            let dash_ok = if border.len() == 4 {
                source
                    .resolved(&border[3])
                    .ok()
                    .and_then(|o| o.as_array().ok())
                    .and_then(|dash| scale_numbers(&source, dash, scale))
                    .map(|d| scaled.push(Object::Array(d)))
                    .is_some()
            } else {
                true
            };
            if dash_ok {
                annotation.set("Border", Object::Array(scaled));
            }
        }
    }
    if !has_evb_editor {
        scale_default_appearance_font_size(&source, annotation, scale);
    }
    Ok(())
}

fn scale_numbers(
    source: &impl PdfObjectSource,
    values: &[Object],
    scale: f64,
) -> Option<Vec<Object>> {
    values
        .iter()
        .map(|item| {
            let v = object_to_f64(source.resolved(item).ok()?).ok()? * scale;
            v.is_finite().then(|| number_object(v))
        })
        .collect()
}

fn scale_default_appearance_font_size(
    source: &impl PdfObjectSource,
    annotation: &mut Dictionary,
    scale: f64,
) {
    let Some(bytes) = annotation
        .get(b"DA")
        .ok()
        .and_then(|o| source.resolved(o).ok())
        .and_then(|o| o.as_str().ok())
    else {
        return;
    };
    let Some(parsed) = crate::text_box_appearance::parse_default_appearance_bytes(bytes) else {
        return;
    };
    if parsed.has_malformed_tf || parsed.tf_size_spans.is_empty() {
        return;
    }
    let mut updated = bytes.to_vec();
    let mut changed = false;
    for tf in parsed.tf_size_spans.iter().rev() {
        if let Some(next) = tf
            .numeric
            .filter(|&n| n > 0.0)
            .map(|n| n * scale)
            .filter(|&n| n.is_finite() && n > 0.0 && n <= 4096.0)
        {
            updated.splice(tf.span.start..tf.span.end, number_to_content(next).bytes());
            changed = true;
        }
    }
    if changed {
        annotation.set("DA", Object::string_literal(updated));
    }
}

/// Rewrites explicit local destinations pointing to resized pages across the
/// catalog (`/Dests`, `/Names /Dests`, `/Outlines`, `/OpenAction`) and all
/// pages' `/Annots` (`/Dest`, `/A`).
struct DestRewriter<'a> {
    base: &'a Document,
    target: &'a mut Document,
    page_matrices: &'a HashMap<ObjectId, [f64; 6]>,
    visited_actions: HashSet<ObjectId>,
    visited_dests: HashSet<ObjectId>,
}

impl<'a> DestRewriter<'a> {
    fn new(
        incremental: &'a mut IncrementalDocument,
        page_matrices: &'a HashMap<ObjectId, [f64; 6]>,
    ) -> Self {
        Self {
            base: &incremental.previous_document,
            target: &mut incremental.new_document,
            page_matrices,
            visited_actions: HashSet::new(),
            visited_dests: HashSet::new(),
        }
    }

    fn commit(&mut self, id: Option<ObjectId>, obj: Object) -> Option<Object> {
        match id {
            Some(id) => {
                self.target.set_object(id, obj);
                None
            }
            None => Some(obj),
        }
    }

    fn rewrite_all(&mut self, all_page_ids: &[ObjectId]) -> Result<()> {
        if let Ok(catalog_id) = self
            .base
            .trailer
            .get(b"Root")
            .and_then(Object::as_reference)
        {
            if let Ok(catalog) = self.base.get_dictionary(catalog_id).cloned() {
                let mut updated = catalog.clone();
                let mut changed = false;

                if let Ok(dests) = catalog.get(b"Dests") {
                    if let Some(next) = self.rewrite_dests_dict(dests) {
                        updated.set("Dests", next);
                        changed = true;
                    }
                }
                if let Some((names_id, Object::Dictionary(names_dict))) = catalog
                    .get(b"Names")
                    .ok()
                    .and_then(|o| deref_local_with_id(self.base, o))
                {
                    if let Ok(tree) = names_dict.get(b"Dests").cloned() {
                        let mut visited_nodes = HashSet::new();
                        let mut count = 0usize;
                        if let Some(next) =
                            self.rewrite_name_tree(&tree, &mut visited_nodes, &mut count, 0)
                        {
                            let mut cloned = names_dict.clone();
                            cloned.set("Dests", next);
                            if let Some(next_names) =
                                self.commit(names_id, Object::Dictionary(cloned))
                            {
                                updated.set("Names", next_names);
                                changed = true;
                            }
                        }
                    }
                }
                if let Ok(outlines) = catalog.get(b"Outlines") {
                    self.rewrite_outlines(outlines);
                }
                if let Ok(open_action) = catalog.get(b"OpenAction") {
                    let next = match deref_local(self.base, open_action) {
                        Some(Object::Dictionary(_)) => self.rewrite_action(open_action, 0),
                        Some(_) => self.rewrite_dest(open_action),
                        None => None,
                    };
                    if let Some(next) = next {
                        updated.set("OpenAction", next);
                        changed = true;
                    }
                }
                if changed {
                    self.target
                        .set_object(catalog_id, Object::Dictionary(updated));
                }
            }
        }

        for &page_id in all_page_ids {
            let annots_obj = self
                .target
                .get_dictionary(page_id)
                .or_else(|_| self.base.get_dictionary(page_id))
                .ok()
                .and_then(|p| p.get(b"Annots").ok().cloned());
            let Some(annots) = annots_obj.and_then(|obj| {
                let source = AppendedRevision::from_documents(self.base, self.target);
                source.resolved(&obj).ok()?.as_array().ok().cloned()
            }) else {
                continue;
            };
            let mut array_changed = false;
            let mut new_annots = Vec::with_capacity(annots.len());
            for item in annots {
                match item {
                    Object::Reference(annot_id) => {
                        let dict = self
                            .target
                            .get_dictionary(annot_id)
                            .or_else(|_| self.base.get_dictionary(annot_id))
                            .ok()
                            .cloned();
                        if let Some(mut dict) = dict {
                            if self.rewrite_nav_entries(&mut dict) {
                                self.target.set_object(annot_id, Object::Dictionary(dict));
                            }
                        }
                        new_annots.push(Object::Reference(annot_id));
                    }
                    Object::Dictionary(mut dict) => {
                        array_changed |= self.rewrite_nav_entries(&mut dict);
                        new_annots.push(Object::Dictionary(dict));
                    }
                    other => new_annots.push(other),
                }
            }
            if array_changed {
                let mut page_dict = self
                    .target
                    .get_dictionary(page_id)
                    .or_else(|_| self.base.get_dictionary(page_id))?
                    .clone();
                page_dict.set("Annots", Object::Array(new_annots));
                self.target
                    .set_object(page_id, Object::Dictionary(page_dict));
            }
        }
        Ok(())
    }

    fn rewrite_nav_entries(&mut self, dict: &mut Dictionary) -> bool {
        let mut changed = false;
        if let Ok(dest) = dict.get(b"Dest").cloned() {
            if let Some(next) = self.rewrite_dest(&dest) {
                dict.set("Dest", next);
                changed = true;
            }
        }
        if let Ok(action) = dict.get(b"A").cloned() {
            if let Some(next) = self.rewrite_action(&action, 0) {
                dict.set("A", next);
                changed = true;
            }
        }
        changed
    }

    fn rewrite_dests_dict(&mut self, dests_obj: &Object) -> Option<Object> {
        let (id, Object::Dictionary(dict)) = deref_local_with_id(self.base, dests_obj)? else {
            return None;
        };
        let mut cloned = dict.clone();
        let mut changed = false;
        for (name, val) in dict.iter() {
            if let Some(next) = self.rewrite_dest(val) {
                cloned.set(name.clone(), next);
                changed = true;
            }
        }
        changed
            .then(|| self.commit(id, Object::Dictionary(cloned)))
            .flatten()
    }

    fn rewrite_name_tree(
        &mut self,
        node_obj: &Object,
        visited: &mut HashSet<ObjectId>,
        count: &mut usize,
        depth: usize,
    ) -> Option<Object> {
        if depth >= CATALOG_WALK_DEPTH_LIMIT || *count >= CATALOG_WALK_NODE_LIMIT {
            return None;
        }
        *count += 1;
        let (node_id, Object::Dictionary(dict)) = deref_local_with_id(self.base, node_obj)? else {
            return None;
        };
        if node_id.is_some_and(|id| !visited.insert(id)) {
            return None;
        }
        let mut cloned = dict.clone();
        let mut changed = false;
        if let Some((arr_id, Object::Array(pairs))) = dict
            .get(b"Names")
            .ok()
            .and_then(|o| deref_local_with_id(self.base, o))
        {
            let mut next_pairs = pairs.clone();
            let mut arr_changed = false;
            for i in (0..pairs.len() / 2).map(|k| k * 2) {
                if let Some(next) = self.rewrite_dest(&pairs[i + 1]) {
                    next_pairs[i + 1] = next;
                    arr_changed = true;
                }
            }
            if arr_changed {
                if let Some(obj) = self.commit(arr_id, Object::Array(next_pairs)) {
                    cloned.set("Names", obj);
                    changed = true;
                }
            }
        }
        if let Some((arr_id, Object::Array(kids))) = dict
            .get(b"Kids")
            .ok()
            .and_then(|o| deref_local_with_id(self.base, o))
        {
            let mut next_kids = kids.clone();
            let mut arr_changed = false;
            for (i, kid) in kids.iter().enumerate() {
                if let Some(next) = self.rewrite_name_tree(kid, visited, count, depth + 1) {
                    next_kids[i] = next;
                    arr_changed = true;
                }
            }
            if arr_changed {
                if let Some(obj) = self.commit(arr_id, Object::Array(next_kids)) {
                    cloned.set("Kids", obj);
                    changed = true;
                }
            }
        }
        changed
            .then(|| self.commit(node_id, Object::Dictionary(cloned)))
            .flatten()
    }

    fn rewrite_outlines(&mut self, outlines_obj: &Object) {
        let Ok(root_id) = outlines_obj.as_reference() else {
            return;
        };
        let mut visited = HashSet::new();
        let mut stack = vec![(root_id, 0usize)];
        while let Some((id, depth)) = stack.pop() {
            if depth >= CATALOG_WALK_DEPTH_LIMIT
                || visited.len() >= CATALOG_WALK_NODE_LIMIT
                || !visited.insert(id)
            {
                continue;
            }
            let Ok(dict) = self.base.get_dictionary(id) else {
                continue;
            };
            let mut cloned = dict.clone();
            if self.rewrite_nav_entries(&mut cloned) {
                self.target.set_object(id, Object::Dictionary(cloned));
            }
            if let Ok(next_id) = dict.get(b"Next").and_then(Object::as_reference) {
                stack.push((next_id, depth));
            }
            if let Ok(first_id) = dict.get(b"First").and_then(Object::as_reference) {
                stack.push((first_id, depth + 1));
            }
        }
    }

    fn rewrite_action(&mut self, action_obj: &Object, depth: usize) -> Option<Object> {
        if depth >= CATALOG_WALK_DEPTH_LIMIT {
            return None;
        }
        let (action_id, Object::Dictionary(dict)) = deref_local_with_id(self.base, action_obj)?
        else {
            return None;
        };
        if action_id.is_some_and(|id| !self.visited_actions.insert(id)) {
            return None;
        }
        let mut cloned = dict.clone();
        let mut changed = false;
        let is_goto = dict
            .get(b"S")
            .ok()
            .and_then(|s| deref_local(self.base, s))
            .and_then(|s| s.as_name().ok())
            == Some(b"GoTo");
        if is_goto {
            if let Some(next) = dict.get(b"D").ok().and_then(|d| self.rewrite_dest(d)) {
                cloned.set("D", next);
                changed = true;
            }
        }
        if let Ok(next_obj) = dict.get(b"Next") {
            match deref_local(self.base, next_obj) {
                Some(Object::Array(items)) => {
                    let mut next_items = items.clone();
                    let mut arr_changed = false;
                    for (i, item) in items.iter().enumerate() {
                        if let Some(next) = self.rewrite_action(item, depth + 1) {
                            next_items[i] = next;
                            arr_changed = true;
                        }
                    }
                    if arr_changed {
                        cloned.set("Next", Object::Array(next_items));
                        changed = true;
                    }
                }
                Some(Object::Dictionary(_)) => {
                    if let Some(next) = self.rewrite_action(next_obj, depth + 1) {
                        cloned.set("Next", next);
                        changed = true;
                    }
                }
                _ => {}
            }
        }
        changed
            .then(|| self.commit(action_id, Object::Dictionary(cloned)))
            .flatten()
    }

    fn rewrite_dest(&mut self, entry: &Object) -> Option<Object> {
        let (entry_id, resolved) = deref_local_with_id(self.base, entry)?;
        if entry_id.is_some_and(|id| !self.visited_dests.insert(id)) {
            return None;
        }
        match resolved {
            Object::Array(arr) => {
                let next = transform_dest_array(self.base, arr, self.page_matrices)?;
                self.commit(entry_id, Object::Array(next))
            }
            Object::Dictionary(dict) => {
                let next_d = self.rewrite_dest(dict.get(b"D").ok()?)?;
                let mut cloned = dict.clone();
                cloned.set("D", next_d);
                self.commit(entry_id, Object::Dictionary(cloned))
            }
            _ => None,
        }
    }
}

fn transform_dest_array(
    base: &Document,
    array: &[Object],
    page_matrices: &HashMap<ObjectId, [f64; 6]>,
) -> Option<Vec<Object>> {
    let page_id = array.first()?.as_reference().ok()?;
    let &[s, _, _, _, tx, ty] = page_matrices.get(&page_id)?;
    let mode = deref_local(base, array.get(1)?)?.as_name().ok()?;
    let num_opt = |obj: &Object| -> Option<Option<f64>> {
        let r = deref_local(base, obj)?;
        if r.is_null() {
            return Some(None);
        }
        let v = object_to_f64(r).ok()?;
        v.is_finite().then_some(Some(v))
    };

    let mut out = vec![Object::Reference(page_id), Object::Name(mode.to_vec())];
    match mode {
        b"XYZ" if array.len() == 4 || array.len() == 5 => {
            let (left, top) = (num_opt(&array[2])?, num_opt(&array[3])?);
            if left.is_none() && top.is_none() {
                return None;
            }
            out.push(left.map_or(Object::Null, |x| number_object(s * x + tx)));
            out.push(top.map_or(Object::Null, |y| number_object(s * y + ty)));
            if array.len() == 5 {
                out.push(deref_local(base, &array[4])?.clone());
            }
            Some(out)
        }
        b"FitH" | b"FitBH" if array.len() == 3 => {
            out.push(number_object(s * num_opt(&array[2])?? + ty));
            Some(out)
        }
        b"FitV" | b"FitBV" if array.len() == 3 => {
            out.push(number_object(s * num_opt(&array[2])?? + tx));
            Some(out)
        }
        b"FitR" if array.len() == 6 => {
            let rect = PdfRect {
                x1: num_opt(&array[2])??,
                y1: num_opt(&array[3])??,
                x2: num_opt(&array[4])??,
                y2: num_opt(&array[5])??,
            };
            let b = PdfMatrix::from_values([s, 0.0, 0.0, s, tx, ty]).bounds(rect);
            out.extend([b.x1, b.y1, b.x2, b.y2].map(number_object));
            Some(out)
        }
        _ => None,
    }
}

fn transform_struct_tree_bboxes(
    incremental: &mut IncrementalDocument,
    page_matrices: &HashMap<ObjectId, [f64; 6]>,
) {
    let base = &incremental.previous_document;
    let target = &mut incremental.new_document;
    let Some(root_k) = base
        .catalog()
        .ok()
        .and_then(|c| c.get(b"StructTreeRoot").ok())
        .and_then(|o| deref_local(base, o))
        .and_then(|o| o.as_dict().ok())
        .and_then(|d| d.get(b"K").ok())
    else {
        return;
    };

    let update_layout = |dict: &Dictionary, m: PdfMatrix| -> Option<Dictionary> {
        let owner = deref_local(base, dict.get(b"O").ok()?)?.as_name().ok()?;
        if owner != b"Layout" {
            return None;
        }
        let bbox = parse_rect(deref_local(base, dict.get(b"BBox").ok()?)?).ok()?;
        let mut cloned = dict.clone();
        cloned.set("BBox", rect_object(m.bounds(bbox)));
        Some(cloned)
    };

    let mut stack = vec![(root_k, None::<ObjectId>, 0usize)];
    let mut visited = HashSet::new();
    let mut nodes = 0usize;
    while let Some((obj, inherited_pg, depth)) = stack.pop() {
        if depth >= CATALOG_WALK_DEPTH_LIMIT || nodes >= MAX_STRUCT_WALK_NODES {
            continue;
        }
        let Some((obj_id, resolved)) = deref_local_with_id(base, obj) else {
            continue;
        };
        if obj_id.is_some_and(|id| !visited.insert(id)) {
            continue;
        }
        nodes += 1;
        match resolved {
            Object::Array(items) => {
                for item in items.iter().rev() {
                    stack.push((item, inherited_pg, depth + 1));
                }
            }
            Object::Dictionary(dict)
                if !matches!(
                    dict.get(b"Type").and_then(Object::as_name),
                    Ok(b"Page" | b"Pages" | b"Catalog")
                ) =>
            {
                let pg = dict
                    .get(b"Pg")
                    .ok()
                    .and_then(|v| v.as_reference().ok())
                    .or(inherited_pg);
                if let (Some(elem_id), Some(&matrix), Ok(attr_obj)) = (
                    obj_id,
                    pg.and_then(|id| page_matrices.get(&id)),
                    dict.get(b"A"),
                ) {
                    let m = PdfMatrix::from_values(matrix);
                    let updated_a = match deref_local(base, attr_obj) {
                        Some(Object::Dictionary(d)) => update_layout(d, m).map(Object::Dictionary),
                        Some(Object::Array(items)) => {
                            let mut changed = false;
                            let next: Vec<Object> = items
                                .iter()
                                .map(|item| {
                                    if let Some(Object::Dictionary(d)) = deref_local(base, item) {
                                        if let Some(u) = update_layout(d, m) {
                                            changed = true;
                                            return Object::Dictionary(u);
                                        }
                                    }
                                    item.clone()
                                })
                                .collect();
                            changed.then_some(Object::Array(next))
                        }
                        _ => None,
                    };
                    if let Some(next_a) = updated_a {
                        let mut cloned = dict.clone();
                        cloned.set("A", next_a);
                        target.set_object(elem_id, Object::Dictionary(cloned));
                    }
                }
                if let Ok(kids) = dict.get(b"K") {
                    stack.push((kids, pg, depth + 1));
                }
            }
            _ => {}
        }
    }
}

fn validate_equalize_revision_postconditions(
    incremental: &IncrementalDocument,
    expected_page_count: u32,
    plans: &[PageTransformPlan],
) -> Result<()> {
    let resolver = PageTreeResolver::new(incremental)?;
    if resolver.page_count() != expected_page_count {
        return Err("Equalize page sizes postcondition failed: page count changed".into());
    }
    for plan in plans {
        let page_id = resolver.page_id(incremental, plan.page_number)?;
        let actual = resolve_page_view(incremental, page_id)?;
        let unit = resolve_page_user_unit(incremental, page_id)?;
        let rot = resolve_page_rotation(incremental, page_id)?;
        if (unit - 1.0).abs() > 1e-6
            || rot != plan.rotation
            || (actual.x1 - plan.dst_box.x1).abs() > 1e-2
            || (actual.y1 - plan.dst_box.y1).abs() > 1e-2
            || (actual.x2 - plan.dst_box.x2).abs() > 1e-2
            || (actual.y2 - plan.dst_box.y2).abs() > 1e-2
        {
            return Err(format!(
                "Equalize page sizes postcondition failed for page {}",
                plan.page_number
            )
            .into());
        }
    }
    Ok(())
}
