//! EVB-specific append-base and mutation loading extensions on top of
//! `evb_pdf_reader::pdf_source`.
use crate::annotations::{get_page_annots, mutation_page_number};
use crate::incremental_document::IncrementalDocument;
#[cfg(test)]
use crate::load_policy::classify_pdf_load_error;
use crate::page_locator::LocatedPages;
use crate::placed_images::{
    placed_image_annotation_name, placed_image_chunk_index, placed_image_geometry_probe,
    resolve_placed_image_target,
};
pub(crate) use crate::types::io_domain_error;
use crate::types::{
    annotation_subtype, page_tree_damaged, parse_pdf_object_ref, MutationBookmarkEntry,
    NativeMutationContinuationFamily, NativeMutationsFile, PageTreeResolver, PdfObjectSource,
    Result, PDF_REFERENCE_LIMIT,
};
use evb_native_support::{NativeError, NativeErrorCode};
pub(crate) use evb_pdf_reader::pdf_source::{
    check_indexed_page_count, check_page_count_ceiling, collect_document_pages,
    collect_document_pages_bounded, collect_object_references, collect_references, corrupt,
    index_has_object, load_page_geometry_source, object_value_count, open_append_base_index,
    path_first_key, path_index, path_key, sha256_source_hex, verify_written, written_real,
    ByteSource, IndexedXrefBudget, ObjectHeaders, RangeCacheSource, Reader, RealSpellings,
    ScanCleanupSourceSession, SourcePdf, TargetedLoader, XrefIndex, MAX_OBJECT_ELEMENTS,
};
#[cfg(test)]
pub(crate) use evb_pdf_reader::pdf_source::{
    open_source_file, range_cache, repository_fixture_pdfs, reset_source_pdf_loaded_object_count,
    reset_source_pdf_open_count, source_pdf_loaded_object_count, source_pdf_open_count,
    validate_page_tree_source, IndirectStreamEnds, FIRST_WINDOW_BYTES,
};
use lopdf::{Document, Object, ObjectId};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
#[cfg(test)]
use std::fs::File;
#[cfg(test)]
use std::path::Path;

pub(crate) mod viewer;
#[cfg(test)]
pub(crate) use viewer::load_viewer_page_source;
pub(crate) use viewer::{viewer_page_needs_appearance, ViewerSourceSession};

/// Extension methods attaching `IncrementalDocument` and `NativeMutationsFile`
/// loading to `evb_pdf_reader::pdf_source::SourcePdf`.
pub(crate) trait SourcePdfPageOpsExt<S: ByteSource>: Sized {
    fn open_catalog_projection(bytes: S, len: u64, include_bookmarks: bool) -> Result<Self>;

    fn open_for_annotations_tolerant(
        bytes: S,
        len: u64,
        page_indexes: Option<&BTreeSet<u32>>,
    ) -> Result<(Self, BTreeSet<u64>)>;

    fn open_page_geometry_append_base(
        bytes: S,
        len: u64,
    ) -> Result<(Self, IncrementalDocument, PageTreeResolver)>;

    fn open_page_content_append_base(
        bytes: S,
        len: u64,
        page_numbers: &[u32],
    ) -> Result<(Self, IncrementalDocument)>;

    fn open_mutation_append_base(
        bytes: S,
        len: u64,
        mutations: &NativeMutationsFile,
    ) -> Result<(Self, IncrementalDocument)>;

    fn take_append_base_unchecked(&mut self) -> Result<IncrementalDocument>;

    fn take_append_base(&mut self) -> Result<IncrementalDocument>;
}

#[cfg(test)]
pub(crate) trait SourcePdfFileOpsExt: Sized {
    fn open_append_base_path(path: &Path) -> Result<(Self, IncrementalDocument)>;
}

#[cfg(test)]
impl SourcePdfFileOpsExt for SourcePdf<File> {
    fn open_append_base_path(path: &Path) -> Result<(Self, IncrementalDocument)> {
        let (file, len) = open_source_file(path)?;
        let mut source = Self::open_append_base(file, len)
            .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
        let base = source
            .take_append_base()
            .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
        Ok((source, base))
    }
}

/// Loads the objects behind `conformance::catalog_xfa_form`: the `/AcroForm`
/// dictionary and, only when it has `/XFA`, the entries that tell pure from
/// hybrid. A form without XFA costs this one dictionary.
fn load_xfa_form_hints<S: ByteSource>(target: &mut TargetedLoader<'_, '_, S>) -> Result<()> {
    let catalog = target.document.catalog()?.clone();
    let Ok(form) = catalog.get(b"AcroForm") else {
        return Ok(());
    };
    let Object::Dictionary(form) = target.ensure_resolved_object(form.clone())? else {
        return Ok(());
    };
    let Ok(xfa) = form.get(b"XFA") else {
        return Ok(());
    };
    target.ensure_resolved_object(xfa.clone())?;
    if let Ok(value) = catalog.get(b"NeedsRendering") {
        target.ensure_resolved_object(value.clone())?;
    }
    let flags = match form.get(b"SigFlags") {
        Ok(value) => target.ensure_resolved_object(value.clone())?,
        Err(_) => Object::Null,
    };
    if let Ok(fields) = form.get(b"Fields") {
        let fields = target.ensure_resolved_object(fields.clone())?;
        // Signature-only forms are judged by their leaves.
        if matches!(flags, Object::Integer(flags) if flags & 1 != 0) {
            let mut seeds = Vec::new();
            collect_object_references(&fields, &mut seeds);
            target.load_subgraph_stopping_at_pages(seeds)?;
        }
    }
    Ok(())
}

/// Shallowly loads the catalog and trailer objects checked for document-wide
/// attachments (`/Names /EmbeddedFiles`, `/AF`, `/Collection`) and metadata
/// (trailer `/Info`, catalog `/Metadata`) without loading attachment streams.
fn load_catalog_extras_shallow<S: ByteSource>(target: &mut TargetedLoader<'_, '_, S>) {
    if let Ok(Object::Reference(info_id)) = target.document.trailer.get(b"Info") {
        let info_id = *info_id;
        let _ = target.ensure_object(info_id);
    }
    let (meta_ref, af_ref, collection_ref, names_obj) = match target.document.catalog() {
        Ok(catalog) => (
            catalog
                .get(b"Metadata")
                .ok()
                .and_then(|v| v.as_reference().ok()),
            catalog.get(b"AF").ok().and_then(|v| v.as_reference().ok()),
            catalog
                .get(b"Collection")
                .ok()
                .and_then(|v| v.as_reference().ok()),
            catalog.get(b"Names").ok().cloned(),
        ),
        Err(_) => return,
    };
    for id in [meta_ref, af_ref, collection_ref].into_iter().flatten() {
        let _ = target.ensure_object(id);
    }
    if let Some(names_obj) = names_obj {
        if let Ok(Object::Dictionary(names)) = target.ensure_resolved_object(names_obj) {
            if let Ok(embedded_obj) = names.get(b"EmbeddedFiles").cloned() {
                if let Ok(Object::Dictionary(embedded)) =
                    target.ensure_resolved_object(embedded_obj)
                {
                    for key in [b"Names".as_slice(), b"Kids".as_slice()] {
                        if let Ok(Object::Reference(arr_id)) = embedded.get(key) {
                            let arr_id = *arr_id;
                            let _ = target.ensure_object(arr_id);
                        }
                    }
                }
            }
        }
    }
}

fn open_targeted_append_base<S: ByteSource, T>(
    bytes: S,
    len: u64,
    load: impl FnOnce(&mut TargetedLoader<'_, '_, S>) -> Result<T>,
) -> Result<(SourcePdf<S>, IncrementalDocument, T)> {
    let (parts, extra) = {
        let (reader, index) = open_append_base_index(&bytes, len)?;
        let mut target = TargetedLoader::new(&reader, &index);
        target.load_trailer_id();
        let extra = load(&mut target)?;
        (target.into_parts(), extra)
    };
    let mut pdf = SourcePdf::from_targeted_parts_pub(parts, bytes, len);
    let base = pdf.take_append_base()?;
    Ok((pdf, base, extra))
}

fn take_append_base_with_reals<S: ByteSource>(
    pdf: &mut SourcePdf<S>,
    reals: HashMap<ObjectId, RealSpellings>,
) -> Result<IncrementalDocument> {
    let len = pdf.len_bytes();
    let mut last = [0];
    if len > 0 {
        pdf.bytes_ref()
            .read_at(len - 1, &mut last)
            .map_err(io_domain_error)?;
    }
    let stream_ids: Vec<ObjectId> = pdf.stream_keys().collect();
    let xref_start = pdf.xref_start_offset();
    IncrementalDocument::from_indexed_document(
        std::mem::take(&mut pdf.document),
        len,
        (len > 0).then_some(last[0]),
        xref_start,
        stream_ids,
        reals,
    )
}

pub(crate) fn validate_append_tree(document: &Document) -> Result<()> {
    PageTreeResolver::with_both_ends(document).map_err(page_tree_damaged)?;
    Ok(())
}

/// A damaged object can leave a page unreadable. Resource ceilings apply to
/// the entire read, even when the caller can display a partial annotation list.
fn load_annotation_object<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    id: ObjectId,
) -> Result<bool> {
    match target.ensure_object(id) {
        Ok(()) => Ok(true),
        Err(error)
            if error
                .downcast_ref::<NativeError>()
                .is_some_and(|native| native.code == NativeErrorCode::TooLarge) =>
        {
            Err(error)
        }
        Err(_) => Ok(false),
    }
}

/// Walk shared objects once. A failed child taints *all* paths to that
/// child, including cycles and objects reached through the form first.
fn failed_annotation_objects<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    mut pending: Vec<ObjectId>,
) -> Result<HashSet<ObjectId>> {
    let mut parents: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    let mut loaded = HashSet::new();
    let mut failures = Vec::new();
    while let Some(id) = pending.pop() {
        if !loaded.insert(id) {
            continue;
        }
        // Load first so dangling optional fields become null in the note's
        // undo snapshot too. Still flag every owner of a missing xref entry.
        if !load_annotation_object(target, id)? || !index_has_object(target.index, id) {
            failures.push(id);
            continue;
        }
        if let Some(object) = target.document.objects.get(&id) {
            if let Object::Dictionary(dict) = object {
                if matches!(
                    dict.get(b"Type").and_then(Object::as_name),
                    Ok(b"Page" | b"Pages" | b"Catalog")
                ) {
                    continue;
                }
            }
            let start = pending.len();
            collect_object_references(object, &mut pending);
            for &child in &pending[start..] {
                parents.entry(child).or_default().push(id);
            }
        }
    }
    let mut failed = HashSet::new();
    while let Some(id) = failures.pop() {
        if failed.insert(id) {
            failures.extend(parents.remove(&id).unwrap_or_default());
        }
    }
    Ok(failed)
}

impl<S: ByteSource> SourcePdfPageOpsExt<S> for SourcePdf<S> {
    fn open_for_annotations_tolerant(
        bytes: S,
        len: u64,
        page_indexes: Option<&BTreeSet<u32>>,
    ) -> Result<(Self, BTreeSet<u64>)> {
        let (parts, unreadable_pages) = {
            let cached = RangeCacheSource::new(&bytes);
            let reader = Reader::new(&cached, len)?;
            let index = reader.index()?;
            let mut target = TargetedLoader::new(&reader, &index);
            if target
                .document
                .trailer
                .get(b"Encrypt")
                .is_ok_and(|value| !matches!(value, Object::Null))
            {
                drop(target);
                drop(index);
                drop(reader);
                drop(cached);
                return Ok((SourcePdf::open(bytes, len)?, BTreeSet::new()));
            }
            target.load_trailer_id();
            let root_id = target
                .document
                .trailer
                .get(b"Root")
                .and_then(Object::as_reference)
                .map_err(|_| corrupt("PDF trailer /Root must be an indirect reference"))?;
            target.ensure_object(root_id)?;
            let root_pages_id = target
                .document
                .catalog()
                .and_then(|catalog| catalog.get(b"Pages"))
                .and_then(Object::as_reference)
                .map_err(|_| corrupt("PDF catalog /Pages must be an indirect reference"))?;
            target.ensure_object(root_pages_id)?;

            // Load the page tree and its inherited geometry keys tolerantly: an
            // unreadable leaf page object stays absent so the annotation parser
            // skips only that page instead of failing the whole document.
            const PAGE_GEOMETRY_KEYS: &[&[u8]] = &[
                b"Pages",
                b"Kids",
                b"Count",
                b"Type",
                b"Parent",
                b"MediaBox",
                b"CropBox",
                b"Rotate",
                b"UserUnit",
            ];
            let mut pending = Vec::new();
            if let Some(Object::Dictionary(root_pages)) =
                target.document.objects.get(&root_pages_id)
            {
                for &key in PAGE_GEOMETRY_KEYS {
                    if let Ok(value) = root_pages.get(key) {
                        collect_object_references(value, &mut pending);
                    }
                }
            }
            let mut visited = HashSet::from([root_id, root_pages_id]);
            while let Some(id) = pending.pop() {
                if !visited.insert(id) {
                    continue;
                }
                if !load_annotation_object(&mut target, id)? {
                    continue;
                }
                if let Some(object) = target.document.objects.get(&id) {
                    match object {
                        Object::Dictionary(node) => {
                            for &key in PAGE_GEOMETRY_KEYS {
                                if let Ok(value) = node.get(key) {
                                    collect_object_references(value, &mut pending);
                                }
                            }
                        }
                        Object::Array(_) | Object::Reference(_) => {
                            collect_object_references(object, &mut pending);
                        }
                        _ => {}
                    }
                }
            }
            check_indexed_page_count(&target.document)?;

            let mut seeds = Vec::new();
            if let Ok(form) = target.document.catalog().and_then(|c| c.get(b"AcroForm")) {
                collect_object_references(form, &mut seeds);
            }
            let mut owners = Vec::new();
            let mut readable_pages = Vec::new();
            let mut unreadable_pages = BTreeSet::new();
            crate::annotation_parse::for_each_tolerant_page(
                &target.document,
                |page_index, slot| {
                    if let Some(indexes) = page_indexes {
                        if u32::try_from(page_index)
                            .ok()
                            .is_none_or(|index| !indexes.contains(&index))
                        {
                            return Ok(());
                        }
                    }
                    match slot {
                        crate::annotation_parse::TolerantPageSlot::Readable(page_id) => {
                            readable_pages.push((page_index, page_id));
                        }
                        crate::annotation_parse::TolerantPageSlot::Unreadable => {
                            unreadable_pages.insert(page_index);
                        }
                    }
                    Ok(())
                },
            )?;
            for (page_index, page_id) in readable_pages {
                if let Ok(annots) = target
                    .document
                    .get_dictionary(page_id)
                    .and_then(|p| p.get(b"Annots"))
                {
                    let start = seeds.len();
                    collect_object_references(annots, &mut seeds);
                    owners.extend(seeds[start..].iter().map(|&id| (page_index, id)));
                }
            }
            let failed = failed_annotation_objects(&mut target, seeds)?;
            for (page_index, id) in owners {
                if failed.contains(&id) {
                    unreadable_pages.insert(page_index);
                }
            }
            (target.into_parts(), unreadable_pages)
        };
        Ok((
            SourcePdf::from_targeted_parts_pub(parts, bytes, len),
            unreadable_pages,
        ))
    }

    fn open_catalog_projection(bytes: S, len: u64, include_bookmarks: bool) -> Result<Self> {
        let parts = {
            let (reader, index) = open_append_base_index(&bytes, len)?;
            let mut target = TargetedLoader::new(&reader, &index);
            target.load_page_tree_all(true)?;
            check_indexed_page_count(&target.document)?;
            let mut seeds = Vec::new();
            let mut names = None;
            let mut load_named_dests = include_bookmarks;
            if let Ok(catalog) = target.document.catalog_mut() {
                // This is the private in-memory projection, not the source PDF.
                // Drop the edge before seeding the loader or reading the report.
                if !include_bookmarks {
                    catalog.remove(b"Outlines");
                    // Neither the default first page nor an explicit destination
                    // array consults the document's named link destinations.
                    if matches!(catalog.get(b"OpenAction"), Err(_) | Ok(Object::Array(_))) {
                        catalog.remove(b"Dests");
                        load_named_dests = false;
                    } else {
                        load_named_dests = true;
                    }
                }
                for key in [
                    b"Outlines".as_slice(),
                    b"PageLabels",
                    b"Dests",
                    b"OpenAction",
                ] {
                    if let Ok(value) = catalog.get(key) {
                        collect_object_references(value, &mut seeds);
                    }
                }
                if load_named_dests {
                    names = catalog.get(b"Names").ok().cloned();
                }
            }
            // Only what the XFA notice and Extract options read; damaged extras stay quiet.
            let _ = load_xfa_form_hints(&mut target);
            load_catalog_extras_shallow(&mut target);
            if let Some(names) = names {
                if let Object::Dictionary(names) = target.ensure_resolved_object(names)? {
                    if let Ok(dests) = names.get(b"Dests") {
                        collect_object_references(dests, &mut seeds);
                    }
                }
            }
            target.load_subgraph_stopping_at_pages(seeds)?;
            target.into_parts()
        };
        Ok(SourcePdf::from_targeted_parts_pub(parts, bytes, len))
    }

    fn open_page_geometry_append_base(
        bytes: S,
        len: u64,
    ) -> Result<(Self, IncrementalDocument, PageTreeResolver)> {
        open_targeted_append_base(bytes, len, |target| {
            target.load_page_tree_all(true)?;
            target.validate_full_page_tree()
        })
    }

    fn open_page_content_append_base(
        bytes: S,
        len: u64,
        page_numbers: &[u32],
    ) -> Result<(Self, IncrementalDocument)> {
        let (pdf, base, ()) = open_targeted_append_base(bytes, len, |target| {
            target.load_page_tree_all(true)?;
            let (resolver, _) = target.validate_page_tree_ends()?;
            let mut seen_pages = HashSet::new();
            for &page_number in page_numbers {
                let Ok(page_id) = resolver.page_id(&target.document, page_number) else {
                    continue;
                };
                if seen_pages.insert(page_id) {
                    target.load_page_contents_and_resources(page_id)?;
                }
            }
            Ok(())
        })?;
        Ok((pdf, base))
    }

    fn open_mutation_append_base(
        bytes: S,
        len: u64,
        mutations: &NativeMutationsFile,
    ) -> Result<(Self, IncrementalDocument)> {
        let (pdf, mut base, loaded) =
            open_targeted_append_base(bytes, len, |target| load_for_mutations(target, mutations))?;
        let mut proven_outline_items = loaded.proven_outline_items;
        if !loaded.unresolved_source_actions.is_empty() {
            prove_source_actions_in_prior_revisions(
                pdf.bytes_ref(),
                pdf.len_bytes(),
                &base.previous_document,
                loaded.unresolved_source_actions,
                &mut proven_outline_items,
            );
        }
        base.located_pages = loaded.located_pages;
        base.proven_outline_items = Some(proven_outline_items);
        Ok((pdf, base))
    }

    fn take_append_base_unchecked(&mut self) -> Result<IncrementalDocument> {
        let reals = self.reals_ref().clone();
        take_append_base_with_reals(self, reals)
    }

    fn take_append_base(&mut self) -> Result<IncrementalDocument> {
        validate_append_tree(&self.document)?;
        let reals = self.take_reals();
        take_append_base_with_reals(self, reals)
    }
}

struct MutationLoadOutcome {
    located_pages: Option<LocatedPages>,
    proven_outline_items: HashSet<ObjectId>,
    unresolved_source_actions: HashSet<ObjectId>,
}

fn load_for_mutations<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    mutations: &NativeMutationsFile,
) -> Result<MutationLoadOutcome> {
    // 1. Load catalog, full page tree, and inherited geometry keys without
    //    touching page /Contents, /Resources, /Annots, /StructTreeRoot, or
    //    /Outlines. Loading every page-tree node also ensures corrupt leaf
    //    page objects are refused before writing and gives exact leaf counts.
    target.load_page_tree_all(true)?;

    let plan = MutationLoadPlan::from_mutations(mutations);
    let (resolver, actual_pages) = if plan.validate_page_tree {
        (target.validate_full_page_tree()?, None)
    } else {
        let (resolver, pages) = target.validate_page_tree_ends()?;
        (resolver, Some(pages))
    };

    if let Some(edit) = &mutations.ocr_correction {
        let page_id = resolver.page_id(
            &target.document,
            edit.page_index.checked_add(1).ok_or("Invalid OCR page")?,
        )?;
        target.load_page_contents_and_resources(page_id)?;
    }
    if plan.needs_page_labels_continuation {
        target.load_page_labels_continuation()?;
    }
    if let Some(path) = plan.bookmarks_continuation_path {
        target.load_outlines_continuation_path(path)?;
    }
    let mut loaded_source_actions = HashSet::new();
    let proven_outline_items = if plan.source_action_items.is_empty() {
        HashSet::new()
    } else {
        load_current_outline_item_ids(target, &mut loaded_source_actions)?
    };
    let unresolved_source_actions: HashSet<ObjectId> = plan
        .source_action_items
        .iter()
        .copied()
        .filter(|id| !proven_outline_items.contains(id))
        .collect();
    for &id in &plan.source_action_items {
        load_bookmark_source_action_item(target, id, &mut loaded_source_actions)?;
    }

    let mut touched_located_ids = BTreeMap::new();
    let mut touched_page_ids = HashSet::new();
    for &page_index in &plan.touched_pages {
        if let Some(page_number) = page_index.checked_add(1) {
            if let Ok(page_id) = resolver.page_id(&target.document, page_number) {
                let resolved_page_id = target.resolve_object_id(page_id)?;
                touched_located_ids.insert(page_index, page_id);
                touched_page_ids.insert(page_id);
                touched_page_ids.insert(resolved_page_id);
            }
        }
    }

    // 2. Clean-page fast path: catalog-only saves, geometry-only saves on
    //    unannotated pages, and clean-page additive annotation saves never
    //    need to parse `/Annots` on untouched pages.
    if plan.can_skip_untouched_annots
        && !plan.has_bookmark_raw_refs
        && touched_located_ids.len() == plan.touched_pages.len()
    {
        let all_clean = if plan.catalog_only {
            true
        } else {
            let mut clean = true;
            for &page_id in &touched_page_ids {
                if target.page_has_non_empty_annots(page_id)? {
                    clean = false;
                    break;
                }
            }
            clean
        };
        if all_clean {
            return Ok(MutationLoadOutcome {
                located_pages: Some(LocatedPages {
                    count: resolver.page_count(),
                    ids: touched_located_ids,
                }),
                proven_outline_items,
                unresolved_source_actions,
            });
        }
    }

    // 3. Targeted annotation graph: shallow annotation ownership across all
    //    unique leaf pages (for cross-page /IRT /Popup /Parent threads and
    //    stable-key resolution) plus full subgraphs of touched/reachable
    //    addressed annotations and named recovery images (skipping page
    //    /Contents, /Resources, /StructTreeRoot, and untouched appearance
    //    streams).
    let mut seen_pages = HashSet::new();
    let mut all_page_ids = Vec::new();
    if let Some(validated) = resolver.validated_pages() {
        for &page_id in validated {
            if seen_pages.insert(page_id) {
                all_page_ids.push(page_id);
            }
        }
    } else if let Some(pages) = actual_pages {
        for page_id in pages.into_values() {
            if seen_pages.insert(page_id) {
                all_page_ids.push(page_id);
            }
        }
    }

    let mut shallow_seen = HashSet::new();
    let mut deep_seeds = Vec::new();
    for page_id in all_page_ids {
        let listed = target.load_shallow_page_annotations(page_id, &mut shallow_seen)?;
        if !plan.skip_touched_page_deep_seeds && touched_page_ids.contains(&page_id) {
            deep_seeds.extend(listed);
        }
    }
    // Only deep-load addressed annotations that are actually reachable from
    // the document's page /Annots graph (never revive unlinked orphans).
    for &id in &plan.addressed_annotations {
        if shallow_seen.contains(&id) {
            deep_seeds.push(id);
        }
    }
    for &id in &plan.restored_images {
        if index_has_object(target.index, id) {
            deep_seeds.push(id);
        }
    }
    target.load_subgraph_stopping_at_pages(deep_seeds)?;

    // 4. Placed-image exclusivity escalation: if an existing placed-image
    //    stamp is being edited in place, `private_placed_image_refs` proves
    //    exclusivity across the whole catalog graph; finish loading
    //    remaining reachable objects using the same already-opened reader
    //    and loader.
    if has_existing_placed_image_target(&target.document, &resolver, mutations) {
        target.load_remaining_reachable(&plan.restored_images)?;
    }

    Ok(MutationLoadOutcome {
        located_pages: None,
        proven_outline_items,
        unresolved_source_actions,
    })
}

struct MutationLoadPlan<'a> {
    validate_page_tree: bool,
    skip_touched_page_deep_seeds: bool,
    catalog_only: bool,
    can_skip_untouched_annots: bool,
    has_bookmark_raw_refs: bool,
    needs_page_labels_continuation: bool,
    bookmarks_continuation_path: Option<&'a [u32]>,
    touched_pages: std::collections::BTreeSet<u32>,
    addressed_annotations: Vec<ObjectId>,
    restored_images: Vec<ObjectId>,
    source_action_items: BTreeSet<ObjectId>,
}

impl<'a> MutationLoadPlan<'a> {
    fn from_mutations(mutations: &'a NativeMutationsFile) -> Self {
        let validate_page_tree = !mutations.page_rotations.is_empty()
            || !mutations.page_crops.is_empty()
            || !mutations.page_crop_removals.is_empty();
        let has_annotation_mutations = !mutations.updates.is_empty()
            || !mutations.geometry_updates.is_empty()
            || !mutations.notes.is_empty()
            || !mutations.free_text_notes.is_empty()
            || !mutations.text_boxes.is_empty()
            || !mutations.deletes.is_empty()
            || mutations.shapes.is_some()
            || mutations.markup.is_some()
            || !mutations.placed_images.is_empty()
            || !mutations.placed_image_geometry_updates.is_empty();
        let geometry_or_catalog_only = !has_annotation_mutations;
        let skip_touched_page_deep_seeds =
            geometry_or_catalog_only && mutations.bookmarks.is_none();
        let catalog_only = geometry_or_catalog_only && !validate_page_tree;

        let mut touched_pages = std::collections::BTreeSet::new();
        let mut addressed_annotations = Vec::new();
        let mut restored_images = Vec::new();

        for update in &mutations.updates {
            addressed_annotations.push((update.object_number, update.generation_number));
        }
        for update in &mutations.geometry_updates {
            touched_pages.insert(update.page_index);
            addressed_annotations.push((update.object_number, update.generation_number));
        }
        let mut has_note_recovery = false;
        for note in mutations
            .notes
            .iter()
            .chain(mutations.free_text_notes.iter())
        {
            touched_pages.insert(note.page_index);
            if note.recovery_data.is_some() {
                has_note_recovery = true;
            }
        }
        for editor in &mutations.text_boxes {
            touched_pages.insert(editor.page_index);
            if let Some(id) = editor
                .annotation_id
                .as_deref()
                .and_then(parse_pdf_object_ref)
            {
                addressed_annotations.push(id);
            }
        }
        for delete in &mutations.deletes {
            touched_pages.insert(delete.page_index);
            if let (Some(num), Some(gen)) = (delete.object_number, delete.generation_number) {
                addressed_annotations.push((num, gen));
            }
        }
        for rotation in &mutations.page_rotations {
            touched_pages.insert(rotation.page_index);
        }
        if let Some(edit) = &mutations.ocr_correction {
            touched_pages.insert(edit.page_index);
        }
        for crop in &mutations.page_crops {
            touched_pages.insert(crop.page_index);
        }
        for &page_index in &mutations.page_crop_removals {
            touched_pages.insert(page_index);
        }
        let mut has_bookmark_raw_refs = false;
        let mut source_action_items = BTreeSet::new();
        if let Some(bookmarks) = &mutations.bookmarks {
            collect_bookmark_load_targets(
                &bookmarks.items,
                &mut touched_pages,
                &mut has_bookmark_raw_refs,
                &mut source_action_items,
            );
        }
        if let Some(opening_page) = &mutations.opening_page {
            if let Some(page_index) = opening_page.page_index {
                touched_pages.insert(page_index);
            }
        }
        let mut has_shape_deletes = false;
        if let Some(shapes) = &mutations.shapes {
            if !shapes.deleted_annotation_ids.is_empty() || !shapes.deleted_stable_keys.is_empty() {
                has_shape_deletes = true;
            }
            for shape in &shapes.shapes {
                touched_pages.insert(shape.page_index);
                if let Some(id) = shape
                    .annotation_id
                    .as_deref()
                    .and_then(parse_pdf_object_ref)
                {
                    addressed_annotations.push(id);
                }
            }
            for id_str in &shapes.deleted_annotation_ids {
                if let Some(id) = parse_pdf_object_ref(id_str) {
                    addressed_annotations.push(id);
                }
            }
        }
        if let Some(markup) = &mutations.markup {
            for hint in &markup.hints {
                touched_pages.insert(hint.page_index);
                if hint.recovery_data.is_some() {
                    has_note_recovery = true;
                }
                if let Some(id) = hint.annotation_id.as_deref().and_then(parse_pdf_object_ref) {
                    addressed_annotations.push(id);
                }
            }
        }
        for image in &mutations.placed_images {
            touched_pages.insert(image.page_index);
            if let Some(id) = image
                .annotation_id
                .as_deref()
                .and_then(parse_pdf_object_ref)
            {
                addressed_annotations.push(id);
            }
        }
        for update in &mutations.placed_image_geometry_updates {
            touched_pages.insert(update.page_index);
            if let Some(id) = update
                .annotation_id
                .as_deref()
                .and_then(parse_pdf_object_ref)
            {
                addressed_annotations.push(id);
            }
            if let Some(source) = &update.source_image {
                if let (Ok(num), Ok(gen)) = (
                    u32::try_from(source.object_number),
                    u16::try_from(source.generation_number),
                ) {
                    restored_images.push((num, gen));
                }
            }
        }

        let needs_page_labels_continuation = mutations.page_labels.is_some()
            && mutations.continuation.as_ref().is_some_and(|continuation| {
                continuation.family == NativeMutationContinuationFamily::PageLabels
            });
        let bookmarks_continuation_path = mutations
            .bookmarks
            .as_ref()
            .and(mutations.continuation.as_ref())
            .filter(|continuation| {
                continuation.family == NativeMutationContinuationFamily::Bookmarks
            })
            .map(|continuation| continuation.bookmark_path.as_slice());

        let can_skip_untouched_annots = geometry_or_catalog_only
            || (mutations.updates.is_empty()
                && mutations.geometry_updates.is_empty()
                && mutations.deletes.is_empty()
                && addressed_annotations.is_empty()
                && mutations.placed_image_geometry_updates.is_empty()
                && !has_note_recovery
                && !has_shape_deletes);

        Self {
            validate_page_tree,
            skip_touched_page_deep_seeds,
            catalog_only,
            can_skip_untouched_annots,
            has_bookmark_raw_refs,
            needs_page_labels_continuation,
            bookmarks_continuation_path,
            touched_pages,
            addressed_annotations,
            restored_images,
            source_action_items,
        }
    }
}

fn load_current_outline_item_ids<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    loaded: &mut HashSet<ObjectId>,
) -> Result<HashSet<ObjectId>> {
    use evb_pdf_reader::catalog::{CatalogWalkState, CATALOG_WALK_DEPTH_LIMIT};
    let mut proven = HashSet::new();
    let Ok(outlines_value) = target
        .document
        .catalog()
        .and_then(|catalog| catalog.get(b"Outlines").cloned())
    else {
        return Ok(proven);
    };
    let outlines = match resolve_loaded_dict(target, outlines_value, loaded, None)? {
        Some(dict) => dict,
        None => return Ok(proven),
    };
    let Some(first) = outlines.get(b"First").ok().cloned() else {
        return Ok(proven);
    };
    let mut state = CatalogWalkState::default();
    let mut stack = vec![(first, 0usize)];
    while let Some((current, depth)) = stack.pop() {
        if depth >= CATALOG_WALK_DEPTH_LIMIT || !state.enter(&current) {
            continue;
        }
        let Some(dict) = resolve_loaded_dict(target, current, loaded, Some(&mut proven))? else {
            continue;
        };
        if let Ok(next) = dict.get(b"Next") {
            stack.push((next.clone(), depth));
        }
        if let Ok(child) = dict.get(b"First") {
            stack.push((child.clone(), depth + 1));
        }
    }
    Ok(proven)
}

fn resolve_loaded_dict<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    mut value: Object,
    loaded: &mut HashSet<ObjectId>,
    mut record_ids: Option<&mut HashSet<ObjectId>>,
) -> Result<Option<lopdf::Dictionary>> {
    let mut seen = HashSet::new();
    for _ in 0..=PDF_REFERENCE_LIMIT {
        match value {
            Object::Dictionary(dict) => return Ok(Some(dict)),
            Object::Reference(id) => {
                if !seen.insert(id) || !index_has_object(target.index, id) {
                    return Ok(None);
                }
                if loaded.insert(id) {
                    target.ensure_object(id)?;
                }
                let Some(next) = target.document.objects.get(&id).cloned() else {
                    return Ok(None);
                };
                if let Some(ids) = record_ids.as_deref_mut() {
                    if matches!(next, Object::Dictionary(_) | Object::Reference(_)) {
                        ids.insert(id);
                    }
                }
                value = next;
            }
            _ => return Ok(None),
        }
    }
    Ok(None)
}

fn is_pdf_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | 0x0c | 0x00)
}

fn is_pdf_delim(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn skip_pdf_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if is_pdf_ws(bytes[i]) {
            i += 1;
        } else if bytes[i] == b'%' {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
        } else {
            break;
        }
    }
    i
}

fn parse_pdf_u64_token(bytes: &[u8], start: usize) -> Option<(u64, usize)> {
    let i = skip_pdf_ws_and_comments(bytes, start);
    let mut end = i;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == i {
        return None;
    }
    if end < bytes.len() && !is_pdf_ws(bytes[end]) && !is_pdf_delim(bytes[end]) {
        return None;
    }
    let text = std::str::from_utf8(&bytes[i..end]).ok()?;
    Some((text.parse::<u64>().ok()?, end))
}

fn parse_trailer_prev_from_dict(bytes: &[u8]) -> Option<u64> {
    let start = bytes.windows(2).position(|w| w == b"<<")?;
    let mut i = start + 2;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'%' => {
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                i += 1;
                let mut parens = 1usize;
                while i < bytes.len() && parens > 0 {
                    match bytes[i] {
                        b'\\' => i = (i + 2).min(bytes.len()),
                        b'(' => {
                            parens += 1;
                            i += 1;
                        }
                        b')' => {
                            parens -= 1;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
            }
            b'<' if bytes.get(i + 1) == Some(&b'<') => {
                depth += 1;
                i += 2;
            }
            b'>' if bytes.get(i + 1) == Some(&b'>') => {
                depth -= 1;
                i += 2;
            }
            b'<' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'>' {
                    i += 1;
                }
                i = (i + 1).min(bytes.len());
            }
            b'/' if depth == 1 && bytes[i..].starts_with(b"/Prev") => {
                let after = i + 5;
                if bytes.get(after).is_some_and(|&b| is_pdf_ws(b) || b == b'%') {
                    if let Some((value, _)) = parse_pdf_u64_token(bytes, after) {
                        return Some(value);
                    }
                }
                i = after;
            }
            _ => i += 1,
        }
    }
    None
}

/// Reads `(current_xref_start, prev_xref_offset)` from the revision ending at `rev_end`.
fn read_revision_prev_offset<S: ByteSource>(bytes: &S, rev_end: u64) -> Option<(u64, u64)> {
    const TAIL_SCAN: u64 = 2048;
    const TRAILER_SCAN: u64 = 8192;
    const XREF_STREAM_SCAN: u64 = 4096;
    let tail_start = rev_end.saturating_sub(TAIL_SCAN);
    let tail_len = usize::try_from(rev_end - tail_start).ok()?;
    let mut tail = vec![0u8; tail_len];
    bytes.read_at(tail_start, &mut tail).ok()?;

    let marker = b"startxref";
    let rel_startxref = tail.windows(marker.len()).rposition(|w| w == marker)?;
    let (xref_start, _) = parse_pdf_u64_token(&tail, rel_startxref + marker.len())?;
    let startxref_pos = tail_start.checked_add(rel_startxref as u64)?;
    if xref_start >= startxref_pos {
        return None;
    }

    // Classic xref table: `trailer << ... /Prev N ... >>` immediately precedes `startxref`.
    let trailer_win_start = startxref_pos.saturating_sub(TRAILER_SCAN).max(xref_start);
    let trailer_win_len = usize::try_from(startxref_pos - trailer_win_start).ok()?;
    let mut trailer_win = vec![0u8; trailer_win_len];
    bytes.read_at(trailer_win_start, &mut trailer_win).ok()?;
    if let Some(rel_trailer) = trailer_win
        .windows(7)
        .rposition(|w| w == b"trailer")
        .filter(|&pos| {
            (pos == 0 || is_pdf_ws(trailer_win[pos - 1]))
                && trailer_win
                    .get(pos + 7)
                    .is_some_and(|&b| is_pdf_ws(b) || b == b'<')
        })
    {
        let prev = parse_trailer_prev_from_dict(&trailer_win[rel_trailer + 7..])?;
        return Some((xref_start, prev));
    }

    // Xref stream: `N 0 obj << /Type /XRef ... /Prev N ... >> stream` starts at `xref_start`.
    let stream_win_len =
        usize::try_from((startxref_pos - xref_start).min(XREF_STREAM_SCAN)).ok()?;
    let mut stream_win = vec![0u8; stream_win_len];
    bytes.read_at(xref_start, &mut stream_win).ok()?;
    let header_end = stream_win
        .windows(6)
        .position(|w| w == b"stream")
        .unwrap_or(stream_win.len());
    let prev = parse_trailer_prev_from_dict(&stream_win[..header_end])?;
    Some((xref_start, prev))
}

fn find_revision_eof_candidates<S: ByteSource>(bytes: &S, start: u64, limit: u64) -> Vec<u64> {
    const CHUNK: usize = 64 * 1024;
    const MAX_SCAN: u64 = 4 * 1024 * 1024;
    const MARKER: &[u8] = b"%%EOF";
    let end = limit.min(start.saturating_add(MAX_SCAN));
    let mut out = Vec::new();
    let mut offset = start;
    let mut carry = Vec::new();
    while offset < end {
        let to_read = usize::try_from((end - offset).min(CHUNK as u64)).unwrap_or(CHUNK);
        let mut buf = vec![0u8; to_read];
        if bytes.read_at(offset, &mut buf).is_err() {
            break;
        }
        let carry_len = carry.len();
        let mut window = Vec::with_capacity(carry_len + buf.len());
        window.extend_from_slice(&carry);
        window.extend_from_slice(&buf);
        let mut pos = 0;
        while let Some(found) = window[pos..]
            .windows(MARKER.len())
            .position(|w| w == MARKER)
        {
            let eof_end = offset
                .saturating_sub(carry_len as u64)
                .saturating_add((pos + found + MARKER.len()) as u64);
            out.push(eof_end);
            pos += found + MARKER.len();
        }
        carry = window[window.len().saturating_sub(MARKER.len() - 1)..].to_vec();
        offset = offset.saturating_add(to_read as u64);
    }
    out
}

fn prove_source_actions_in_prior_revisions<S: ByteSource>(
    bytes: &S,
    len: u64,
    current_doc: &Document,
    mut unresolved: HashSet<ObjectId>,
    proven: &mut HashSet<ObjectId>,
) {
    const MAX_PRIOR_REVISIONS: usize = 64;
    let mut current_rev_end = len;
    let mut visited_offsets = HashSet::new();
    for _ in 0..MAX_PRIOR_REVISIONS {
        if unresolved.is_empty() {
            break;
        }
        let Some((current_xref_start, prev_offset)) =
            read_revision_prev_offset(bytes, current_rev_end)
        else {
            break;
        };
        if prev_offset >= current_xref_start || !visited_offsets.insert(prev_offset) {
            break;
        }
        let mut opened = None;
        for eof_end in find_revision_eof_candidates(bytes, prev_offset, current_xref_start) {
            if let Ok((reader, index)) = open_append_base_index(bytes, eof_end) {
                opened = Some((eof_end, reader, index));
                break;
            }
        }
        let Some((prev_rev_end, reader, index)) = opened else {
            break;
        };
        let mut prev_target = TargetedLoader::new(&reader, &index);
        let Ok(root_id) = prev_target
            .document
            .trailer
            .get(b"Root")
            .and_then(Object::as_reference)
        else {
            break;
        };
        if prev_target.ensure_object(root_id).is_err() {
            break;
        }
        let mut prev_loaded = HashSet::new();
        if let Ok(prev_proven) = load_current_outline_item_ids(&mut prev_target, &mut prev_loaded) {
            let matched: Vec<ObjectId> = unresolved
                .iter()
                .copied()
                .filter(|id| {
                    prev_proven.contains(id)
                        && prev_target.document.dictionary(*id).ok()
                            == current_doc.dictionary(*id).ok()
                })
                .collect();
            for id in matched {
                let mut action_matches = true;
                if let Ok(Ok(Object::Reference(action_id))) =
                    prev_target.document.dictionary(id).map(|d| d.get(b"A"))
                {
                    let action_id = *action_id;
                    if index_has_object(prev_target.index, action_id)
                        && prev_target.ensure_object(action_id).is_ok()
                    {
                        action_matches = prev_target.document.objects.get(&action_id)
                            == current_doc.objects.get(&action_id);
                    }
                }
                if action_matches {
                    unresolved.remove(&id);
                    proven.insert(id);
                }
            }
        }
        current_rev_end = prev_rev_end;
    }
}

fn load_bookmark_source_action_item<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    id: ObjectId,
    loaded: &mut HashSet<ObjectId>,
) -> Result<()> {
    if !index_has_object(target.index, id) {
        return Ok(());
    }
    if loaded.insert(id) {
        target.ensure_object(id)?;
    }
    let mut action_ref = target
        .document
        .dictionary(id)
        .ok()
        .and_then(|dict| dict.get(b"A").ok())
        .and_then(|v| v.as_reference().ok());
    let mut seen = HashSet::new();
    let mut resolved_action_id = None;
    for _ in 0..=PDF_REFERENCE_LIMIT {
        let Some(ref_id) = action_ref else {
            break;
        };
        if !seen.insert(ref_id) || !index_has_object(target.index, ref_id) {
            break;
        }
        if loaded.insert(ref_id) {
            target.ensure_object(ref_id)?;
        }
        match target.document.objects.get(&ref_id) {
            Some(Object::Reference(next)) => action_ref = Some(*next),
            Some(Object::Dictionary(_)) => {
                resolved_action_id = Some(ref_id);
                break;
            }
            _ => break,
        }
    }
    // For GoTo actions with /Next, also load any indirect /S or /D needed to
    // verify whether the bookmark's target was left unchanged.
    let action_dict = resolved_action_id
        .and_then(|action_id| target.document.dictionary(action_id).ok())
        .or_else(|| {
            target
                .document
                .dictionary(id)
                .ok()
                .and_then(|dict| dict.get(b"A").ok())
                .and_then(|value| value.as_dict().ok())
        });
    let (s_ref, d_ref) = match action_dict {
        Some(dict) => (
            dict.get(b"S").ok().and_then(|v| v.as_reference().ok()),
            dict.get(b"D").ok().and_then(|v| v.as_reference().ok()),
        ),
        None => (None, None),
    };
    for extra in [s_ref, d_ref].into_iter().flatten() {
        if loaded.insert(extra) && index_has_object(target.index, extra) {
            target.ensure_object(extra)?;
        }
    }
    Ok(())
}

fn collect_bookmark_load_targets(
    items: &[MutationBookmarkEntry],
    touched_pages: &mut std::collections::BTreeSet<u32>,
    has_raw_refs: &mut bool,
    source_action_items: &mut BTreeSet<ObjectId>,
) {
    use evb_native_support::pdf_catalog::BookmarkSourceTarget;
    for item in items {
        if let Some(index) = item.page_index {
            touched_pages.insert(index);
        }
        if let Some(source_item) = item.source_action_item {
            if source_item.num > 0 {
                source_action_items.insert((source_item.num, source_item.gen));
            }
        }
        if let Some(original) = &item.original_destination {
            match original.source_target {
                BookmarkSourceTarget::PageIndex(index) => {
                    touched_pages.insert(index);
                }
                BookmarkSourceTarget::Reference { .. }
                    if item.page_index.is_none()
                        && item
                            .named_dest
                            .as_deref()
                            .is_none_or(|name| name.trim().is_empty()) =>
                {
                    *has_raw_refs = true;
                }
                BookmarkSourceTarget::Reference { .. } => {}
            }
        }
        collect_bookmark_load_targets(
            &item.items,
            touched_pages,
            has_raw_refs,
            source_action_items,
        );
    }
}

fn has_existing_placed_image_target(
    document: &Document,
    resolver: &PageTreeResolver,
    mutations: &NativeMutationsFile,
) -> bool {
    if mutations.placed_images.is_empty() && mutations.placed_image_geometry_updates.is_empty() {
        return false;
    }
    let chunk_index = placed_image_chunk_index(mutations);
    for (index, image) in mutations.placed_images.iter().enumerate() {
        let Ok(page_number) = mutation_page_number(image.page_index) else {
            continue;
        };
        let Ok(page_id) = resolver.page_id(document, page_number) else {
            continue;
        };
        if image.stable_key.is_none() && image.annotation_id.is_none() {
            if get_page_annots(document, page_id)
                .ok()
                .is_some_and(|annots| {
                    annots.iter().any(|item| {
                        item.as_reference()
                            .ok()
                            .and_then(|id| document.dictionary(id).ok())
                            .is_some_and(|dict| annotation_subtype(dict) == "stamp")
                    })
                })
            {
                return true;
            }
            continue;
        }
        let expected_name = placed_image_annotation_name(image, index, chunk_index, "");
        if matches!(
            resolve_placed_image_target(document, page_id, image, &expected_name),
            Ok(Some(_))
        ) {
            return true;
        }
    }
    for update in &mutations.placed_image_geometry_updates {
        let Ok(page_number) = mutation_page_number(update.page_index) else {
            continue;
        };
        let Ok(page_id) = resolver.page_id(document, page_number) else {
            continue;
        };
        let probe = placed_image_geometry_probe(update);
        let expected_name = update.stable_key.as_deref().unwrap_or_default();
        if matches!(
            resolve_placed_image_target(document, page_id, &probe, expected_name),
            Ok(Some(_))
        ) {
            return true;
        }
    }
    false
}
