//! One catalog/navigation map for source splits and final compact assembly.
//! Retained links carry source indexes until all output pages have identities.

use super::*;
use crate::catalog::{read_number_tree, CatalogWalkState};
use crate::internal_destinations::{
    remap_internal_destination, resolve_destination, NamedDestinations,
};
use crate::split_catalog::SplitCatalog;
use lopdf::dictionary;

/// The `/D` of a GoTo action, the only action whose destination names a page of
/// this document. A remote or launch action's `/D` names something else.
pub(crate) fn goto_destination<'a>(
    document: &Document,
    action: &'a Dictionary,
) -> Option<&'a Object> {
    let (_, kind) = document.dereference(action.get(b"S").ok()?).ok()?;
    if kind.as_name().ok()? != b"GoTo" {
        return None;
    }
    action.get(b"D").ok()
}

/// The page-index key that a retained annotation carries until the overlay
/// rebinds its destination. It is removed when the destination is rebound.
pub(crate) const RETAINED_DESTINATION_PAGE_KEY: &[u8] = b"EVBDestinationPage";

/// The source page index of each page object, read from the page tree once per
/// run. A page object listed twice keeps its first index, as a tree walk would.
pub(crate) fn page_index_by_id(pages: &BTreeMap<u32, ObjectId>) -> HashMap<ObjectId, usize> {
    let mut index = HashMap::with_capacity(pages.len());
    for (number, id) in pages {
        index.entry(*id).or_insert(*number as usize - 1);
    }
    index
}

/// Readies a split copy of a source annotation: its retained destination, then
/// its note placement on the output page.
pub(crate) fn place_split_copy(
    target: &mut Document,
    annotation: &mut Dictionary,
    source: &Document,
    note_copy: &crate::note_placement::NoteCopy,
    page_index: &HashMap<ObjectId, usize>,
) -> Result<()> {
    prepare_retained(source, annotation, page_index)?;
    crate::note_placement::place_note_copy(target, annotation, Some(source), note_copy)
}

/// Readies an annotation that a preserved page retains. Its destination names a
/// source page object, which the split output holds but qpdf renumbers when it
/// interleaves the page. The destination becomes explicit, and the source page
/// index travels with the annotation until the overlay rebinds it. A destination
/// that does not read as a page of the source is left as it is.
pub(crate) fn prepare_retained(
    source: &Document,
    annotation: &mut Dictionary,
    page_index: &HashMap<ObjectId, usize>,
) -> Result<()> {
    annotation.remove(RETAINED_DESTINATION_PAGE_KEY);
    // Only a link is retained. A note's navigation stays as it is: a page
    // reference there makes its note recovery read the note as foreign.
    let subtype = annotation
        .get(b"Subtype")
        .ok()
        .and_then(|subtype| source.dereference(subtype).ok())
        .and_then(|(_, subtype)| subtype.as_name().ok());
    if subtype != Some(b"Link") {
        return Ok(());
    }
    let Some((page_id, explicit)) = explicit_retained_destination(source, annotation) else {
        return Ok(());
    };
    let Some(&index) = page_index.get(&page_id) else {
        return Ok(());
    };
    if annotation.get(b"Dest").is_err() {
        annotation.remove(b"A");
    }
    annotation.set("Dest", Object::Array(explicit));
    annotation.set(RETAINED_DESTINATION_PAGE_KEY, index as i64);
    Ok(())
}

/// The annotation's destination as an explicit array, with its page reference
/// and resolved values, when it names a page object.
fn explicit_retained_destination(
    source: &Document,
    annotation: &Dictionary,
) -> Option<(ObjectId, Vec<Object>)> {
    let destination = annotation_destination(source, annotation)?;
    let array = resolve_destination(source, &destination).ok()??;
    let page_id = array.first()?.as_reference().ok()?;
    let mut explicit = vec![Object::Reference(page_id)];
    for value in &array[1..] {
        explicit.push(source.dereference(value).ok()?.1.clone());
    }
    Some((page_id, explicit))
}

/// The output plan over the output document. A retained destination names its
/// source page by a stand-in id per source index, which the remapper compares
/// but never reads.
fn output_plan_pages<'a>(
    output: &Document,
    instructions: &'a TextLayerFile,
) -> Result<Vec<OverlayPage<'a>>> {
    let resolver = PageTreeResolver::new(output)?;
    instructions
        .pages
        .iter()
        .map(|instruction| {
            let target_number =
                overlay_page_number(instruction.output_page_index, "outputPageIndex")?;
            let target = resolver.page_id(output, target_number)?;
            Ok((
                source_key(instruction.source_page_index)?,
                target,
                instruction,
                resolve_page_view(output, target)?,
            ))
        })
        .collect()
}

fn source_key(source_page_index: usize) -> Result<ObjectId> {
    Ok((
        overlay_page_number(source_page_index, "sourcePageIndex")?,
        0,
    ))
}

/// Rebinds the destinations that preserved pages retain against the final
/// output plan. A destination on a page the output does not show loses only
/// its destination; the annotation and its appearance stay.
pub(crate) fn rebind_retained_destinations(
    output_path: &Path,
    source_path: &Path,
    instructions: &TextLayerFile,
) -> Result<bool> {
    let (_, mut incremental) = SourcePdf::open_append_base_path(output_path)?;
    let (file, len) = open_source_file(source_path)?;
    let source = navigation_source(file, len)?;
    let rebind = rebind_retained_destinations_in(&mut incremental, source, instructions)?;
    if !rebind.appends_revision {
        return Ok(rebind.accessibility_tags_removed);
    }
    let revision_bytes = build_incremental_revision(&mut incremental)?;
    let expected_object_ids = collect_incremental_append_object_ids(&incremental);
    write_incremental_revision(
        output_path,
        &incremental,
        &revision_bytes,
        &expected_object_ids,
    )?;
    Ok(rebind.accessibility_tags_removed)
}

/// The overlay source whose catalog the final pass restores, read through its
/// index. The pass reads by range the streams of the graph it copies.
pub(crate) fn navigation_source<S: ByteSource>(bytes: S, len: u64) -> Result<SourcePdf<S>> {
    SourcePdf::open(bytes, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))
}

/// What the final overlay pass changed on top of the copied text layers.
pub(crate) struct RetainedDestinationRebind {
    /// Whether the revision holds anything; an empty one is not appended.
    pub(crate) appends_revision: bool,
    /// The source's structure tree does not survive assembly.
    pub(crate) accessibility_tags_removed: bool,
}

/// Prepares the revision that rebinds retained destinations, restores the
/// source catalog and stamps provenance over the staged output.
pub(crate) fn rebind_retained_destinations_in<S: ByteSource>(
    incremental: &mut IncrementalDocument,
    source: SourcePdf<S>,
    instructions: &TextLayerFile,
) -> Result<RetainedDestinationRebind> {
    let output = incremental.get_prev_documents();
    let pages = output_plan_pages(output, instructions)?;
    let remap = split_destination_mapper(output, &pages);
    let mut rebound = Vec::new();
    for page in pages.iter().filter(|page| page.2.link_only) {
        let Ok(annots) = output.get_dictionary(page.1)?.get(b"Annots") else {
            continue;
        };
        for entry in output.dereference(annots)?.1.as_array()? {
            let Ok(annotation_id) = entry.as_reference() else {
                continue;
            };
            let mut annotation = output.get_dictionary(annotation_id)?.clone();
            let Some(index) = annotation.remove(RETAINED_DESTINATION_PAGE_KEY) else {
                continue;
            };
            let index = usize::try_from(index.as_i64()?)
                .map_err(|_| "overlay-text retained destination page is invalid")?;
            if let Some(mut array) = annotation
                .get(b"Dest")
                .ok()
                .and_then(|dest| dest.as_array().ok())
                .cloned()
            {
                if let Some(first) = array.first_mut() {
                    *first = Object::Reference(source_key(index)?);
                }
                annotation.set("Dest", array);
                remap_split_navigation(output, &mut annotation, b"Dest", &remap)?;
            }
            rebound.push((annotation_id, annotation));
        }
    }
    drop(remap);
    let accessibility_tags_removed = source.document.catalog()?.has(b"StructTreeRoot");
    let restored = restore_source_catalog(incremental, source, instructions)?;
    let stamp = instructions.provenance_stamp_hex.as_deref();
    if rebound.is_empty() && !restored && stamp.is_none() {
        return Ok(RetainedDestinationRebind {
            appends_revision: false,
            accessibility_tags_removed,
        });
    }
    for (annotation_id, annotation) in rebound {
        if let Ok(current) = incremental.new_document.get_dictionary_mut(annotation_id) {
            current.remove(RETAINED_DESTINATION_PAGE_KEY);
            current.remove(b"Dest");
            if let Ok(destination) = annotation.get(b"Dest") {
                current.set("Dest", destination.clone());
            }
        } else {
            incremental
                .new_document
                .set_object(annotation_id, annotation);
        }
    }
    if let Some(stamp) = stamp {
        stamp_document_provenance(incremental, stamp);
    }
    incremental.new_document.version = incremental.get_prev_documents().version.clone();
    Ok(RetainedDestinationRebind {
        appends_revision: true,
        accessibility_tags_removed,
    })
}

/// Records the run's stamp in this revision's Info, keeping the other Info
/// entries the document already had: an Info object is revised in place, as
/// every other object this revision changes.
fn stamp_document_provenance(incremental: &mut IncrementalDocument, stamp: &str) {
    let previous = incremental.get_prev_documents();
    let info_reference = previous
        .trailer
        .get(b"Info")
        .ok()
        .and_then(|info| info.as_reference().ok());
    let mut info = previous
        .trailer
        .get(b"Info")
        .ok()
        .and_then(|info| previous.dereference(info).ok())
        .and_then(|(_, info)| info.as_dict().ok().cloned())
        .unwrap_or_default();
    info.set(
        "EVBScanCleanup",
        Object::string_literal(stamp.as_bytes().to_vec()),
    );
    match info_reference {
        Some(info_id) => incremental.new_document.set_object(info_id, info),
        None => {
            let info_id = incremental.new_document.add_object(info);
            incremental.new_document.trailer.set("Info", info_id);
        }
    }
}

/// Rebuild navigation once against the final page tree, after qpdf interleaves
/// preserved pages and raster replacements. The caller supplies the loaded
/// source and output documents.
fn restore_source_catalog<S: ByteSource>(
    output: &mut IncrementalDocument,
    mut source_pdf: SourcePdf<S>,
    instructions: &TextLayerFile,
) -> Result<bool> {
    let mut source = std::mem::take(&mut source_pdf.document);
    let previous = &output.previous_document;
    let output_pages = output_plan_pages(previous, instructions)?;
    let annotations =
        rebind_output_threads(&source, previous, &mut output.new_document, &output_pages)?;
    let resolver = PageTreeResolver::new(&source)?;
    let mut navigation = Document::with_version(source.version.clone());
    navigation.max_id = source.max_id;
    let mut identities = HashMap::new();
    let pages = output_pages
        .iter()
        .map(|page| {
            let source_id = resolver.page_id(&source, page.0 .0)?;
            let id = navigation.new_object_id();
            identities.insert(id, page.1);
            Ok((source_id, id, page.2, page.3))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut catalog = Dictionary::new();
    remap_split_catalog(
        &source,
        &mut navigation,
        &mut catalog,
        SplitCatalog::Assembly,
        &pages,
    )?;
    // The same final annotation identities rebuild form membership and exports.
    // Import-only ids keep source field references apart from qpdf output ids.
    let mut mapped_annotations: crate::split_output::SplitAnnotationMap = HashMap::new();
    for (source_id, copies) in &annotations {
        for (page, id) in copies {
            let mapped = navigation.new_object_id();
            identities.insert(mapped, *id);
            navigation.set_object(mapped, output.new_document.get_dictionary(*id)?.clone());
            mapped_annotations
                .entry(*source_id)
                .or_default()
                .push((*page, mapped));
        }
    }
    if let Some(form) = crate::split_catalog::split_forms::split_form(
        &source,
        &mut navigation,
        &mapped_annotations,
    )? {
        catalog.set("AcroForm", form);
    }
    if catalog.is_empty() {
        return Ok(!annotations.is_empty());
    }
    // The mapped nodes replace their source identities before graph import.
    for (id, object) in std::mem::take(&mut source.objects) {
        navigation.objects.entry(id).or_insert(object);
    }
    let identity = TextLayerInstruction {
        source_page_index: 0,
        output_page_index: 0,
        matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        source_region: None,
        filter_to_output_page: false,
        normalize_greek_micro_sign: false,
        link_only: true,
        unmapped_geometry: false,
    };
    let identity_pages = pages
        .iter()
        .zip(&output_pages)
        .map(|(mapped, output)| (mapped.1, output.1, &identity, output.3))
        .collect::<Vec<_>>();
    // Only the graph the assembled catalog keeps is copied, with its streams;
    // what assembly drops, such as attachments, is never read.
    let catalog = Object::Dictionary(catalog);
    source_pdf.read_streams_into(
        &mut navigation,
        &catalog,
        |id| identities.contains_key(&id),
        MAX_ENCODED_PDF_BYTES,
    )?;
    let remap = split_destination_mapper(&navigation, &identity_pages);
    let catalog = crate::text_layer::clone_object_graph(
        &navigation,
        &mut output.new_document,
        &catalog,
        &mut identities,
        (&identity_pages, &remap),
        &|_, _| Ok(()),
    )?;
    for (_, mapped) in mapped_annotations.values().flatten() {
        let mut annotation = navigation.get_dictionary(*mapped)?.clone();
        let subtype = annotation
            .get(b"Subtype")
            .ok()
            .and_then(|value| previous.resolved(value).ok());
        if subtype.and_then(|value| value.as_name().ok()) != Some(b"Widget") {
            continue;
        }
        if let Ok(parent) = annotation.get(b"Parent").and_then(Object::as_reference) {
            annotation.set(
                "Parent",
                *identities
                    .get(&parent)
                    .ok_or("overlay-text form parent was not imported")?,
            );
        }
        output
            .new_document
            .set_object(identities[mapped], annotation);
    }
    let root = previous.trailer.get(b"Root")?.as_reference()?;
    let mut final_catalog = previous.get_dictionary(root)?.clone();
    for (key, value) in catalog.as_dict()?.iter() {
        final_catalog.set(key.clone(), value.clone());
    }
    output.new_document.set_object(root, final_catalog);
    Ok(true)
}

/// Remap navigation and labels from the same final source-to-output geometry.
pub(crate) fn remap_split_catalog(
    source: &Document,
    target: &mut Document,
    catalog: &mut Dictionary,
    kind: SplitCatalog,
    pages: &[OverlayPage<'_>],
) -> Result<()> {
    let source_catalog = source.catalog()?;
    if let Ok(labels) = source_catalog.get(b"PageLabels") {
        let mut ranges = Vec::new();
        read_number_tree(source, labels, 0, &mut CatalogWalkState::new(), &mut ranges)?;
        ranges.sort_by_key(|(index, _)| *index);
        let source_indices = page_index_by_id(&source.get_pages());
        let mut nums = Vec::with_capacity(pages.len() * 2);
        for page in pages {
            let source_index = i64::try_from(source_indices[&page.0])?;
            let matched = ranges
                .partition_point(|(start, _)| *start <= source_index)
                .checked_sub(1)
                .map(|index| &ranges[index]);
            let mut label = match matched {
                Some((start, value)) => {
                    let mut label = source.resolved(value)?.as_dict()?.clone();
                    if label.has(b"S") {
                        let number = label
                            .get(b"St")
                            .ok()
                            .map(|value| -> Result<i64> { Ok(source.resolved(value)?.as_i64()?) })
                            .transpose()?
                            .unwrap_or(1);
                        label.set(
                            "St",
                            number
                                .checked_add(source_index - start)
                                .ok_or("Page label number overflow")?,
                        );
                    }
                    label
                }
                None => dictionary! {"S" => "D", "St" => source_index + 1},
            };
            // Materialize scalar label entries, not source number-tree identities.
            for key in [b"S".as_slice(), b"P", b"St"] {
                if let Ok(value) = label.get(key) {
                    label.set(key, source.resolved(value)?.clone());
                }
            }
            nums.extend([
                Object::Integer(i64::try_from(page.2.output_page_index)?),
                label.into(),
            ]);
        }
        catalog.set("PageLabels", dictionary! {"Nums" => nums});
    }
    let remap = split_destination_mapper(source, pages);
    if let Ok(dests) = source_catalog.get(b"Dests") {
        let mut mapped = Dictionary::new();
        for (key, destination) in source.resolved(dests)?.as_dict()?.iter() {
            if let Some(destination) = remap(destination)? {
                mapped.set(key.clone(), destination);
            }
        }
        catalog.set("Dests", mapped);
    }
    if let Ok(names) = source_catalog.get(b"Names") {
        let mut names = match kind {
            SplitCatalog::Source => source.resolved(names)?.as_dict()?.clone(),
            SplitCatalog::Assembly => {
                let mut dests = Dictionary::new();
                if let Ok(tree) = source.resolved(names)?.as_dict()?.get(b"Dests") {
                    dests.set("Dests", tree.clone());
                }
                dests
            }
        };
        if let Ok(tree) = names.get(b"Dests") {
            let mut pairs = Vec::new();
            split_destination_names(
                source,
                tree,
                &remap,
                &mut pairs,
                &mut CatalogWalkState::new(),
                0,
            )?;
            if pairs.is_empty() {
                names.remove(b"Dests");
            } else {
                names.set("Dests", dictionary! {"Names" => pairs});
            }
        }
        catalog.set("Names", names);
    }
    if let Ok(outlines) = source_catalog.get(b"Outlines") {
        split_outlines(source, target, outlines, &remap)?;
        catalog.set("Outlines", outlines.clone());
    }
    if let Some(action) = catalog.remove(b"OpenAction") {
        let action = source.resolved(&action)?.clone();
        if let Object::Dictionary(mut action) = action {
            if goto_destination(source, &action).is_some() {
                remap_split_navigation(source, &mut action, b"D", &remap)?;
            }
            if !action
                .get(b"S")
                .and_then(Object::as_name)
                .is_ok_and(|kind| kind == b"GoTo")
                || action.has(b"D")
            {
                catalog.set("OpenAction", action);
            }
        } else if let Some(destination) = remap(&action)? {
            catalog.set("OpenAction", destination);
        }
    }
    Ok(())
}

/// A split chooses the first surviving output containing a destination, so
/// duplicates and removed pages follow one policy in both catalog modes.
pub(crate) fn split_destination_mapper<'a>(
    source: &'a Document,
    pages: &[OverlayPage<'a>],
) -> impl Fn(&Object) -> Result<Option<Object>> + 'a {
    let mut by_source: HashMap<ObjectId, Vec<OverlayPage<'a>>> = HashMap::new();
    for page in pages {
        by_source.entry(page.0).or_default().push(*page);
    }
    let names = NamedDestinations::new(source);
    move |destination| {
        let Some(array) = names.resolve(destination)? else {
            return Ok(None);
        };
        let target = array.first().ok_or("Missing destination page")?;
        if matches!(target, Object::Null) {
            return Ok(None);
        }
        let id = target.as_reference()?;
        let Some(outputs) = by_source.get(&id) else {
            return Ok(None);
        };
        match outputs
            .iter()
            .find(|page| split_destination_in_view(source, &array, page))
        {
            Some(page) => remap_internal_destination(source, array, page),
            None => Ok(None),
        }
    }
}

/// Whole-page targets choose the first surviving output. Coordinates select
/// the first output containing the point, including repeated source pages.
fn split_destination_in_view(source: &Document, array: &[Object], page: &OverlayPage<'_>) -> bool {
    let number = |index: usize| {
        array
            .get(index)
            .and_then(|value| source.resolved(value).ok())
            .and_then(|value| value.as_float().ok())
            .map(f64::from)
    };
    let mode = array
        .get(1)
        .and_then(|value| source.resolved(value).ok())
        .and_then(|value| value.as_name().ok());
    let (x, y) = match mode {
        Some(b"XYZ") => (number(2), number(3)),
        Some(b"FitH" | b"FitBH") => (None, number(2)),
        Some(b"FitV" | b"FitBV") => (number(2), None),
        Some(b"FitR") => (
            number(2).zip(number(4)).map(|(a, b)| (a + b) / 2.0),
            number(3).zip(number(5)).map(|(a, b)| (a + b) / 2.0),
        ),
        _ => (None, None),
    };
    if page.2.unmapped_geometry {
        return x.is_none() && y.is_none();
    }
    let (matrix, view) = match page.2.source_region {
        Some(region) => match validate_crop_rect(region.rect) {
            Ok(view) => (region.matrix, view),
            Err(_) => return false,
        },
        None => (page.2.matrix, page.3),
    };
    let term = |factor: f64, coordinate: Option<f64>| {
        if factor == 0.0 {
            Some(0.0)
        } else {
            coordinate.map(|value| factor * value)
        }
    };
    let tx = term(matrix[0], x)
        .zip(term(matrix[2], y))
        .map(|(a, b)| a + b + matrix[4]);
    let ty = term(matrix[1], x)
        .zip(term(matrix[3], y))
        .map(|(a, b)| a + b + matrix[5]);
    tx.is_none_or(|x| x >= view.x1 && x <= view.x2)
        && ty.is_none_or(|y| y >= view.y1 && y <= view.y2)
}

fn split_destination_names(
    source: &Document,
    node: &Object,
    remap: &impl Fn(&Object) -> Result<Option<Object>>,
    pairs: &mut Vec<Object>,
    state: &mut CatalogWalkState,
    depth: usize,
) -> Result<()> {
    if depth >= 256 || !state.enter(node) {
        return Err("Split destination name tree exceeds catalog traversal limits".into());
    }
    let node = source.resolved(node)?.as_dict()?;
    if let Ok(names) = node.get(b"Names") {
        for pair in source.resolved(names)?.as_array()?.chunks_exact(2) {
            if pairs.len() >= MAX_COLLECTION_ITEMS * 2 {
                return Err("Split destination name tree exceeds catalog entry limit".into());
            }
            if let Some(destination) = remap(&pair[1])? {
                pairs.extend([source.resolved(&pair[0])?.clone(), destination]);
            }
        }
    }
    if let Ok(kids) = node.get(b"Kids") {
        for kid in source.resolved(kids)?.as_array()? {
            split_destination_names(source, kid, remap, pairs, state, depth + 1)?;
        }
    }
    Ok(())
}

fn remap_navigation_action(
    source: &Document,
    object: &Object,
    remap: &impl Fn(&Object) -> Result<Option<Object>>,
    active: &mut HashSet<ObjectId>,
    visited: &mut usize,
    depth: usize,
) -> Result<Option<Object>> {
    if depth >= 256 || *visited >= crate::catalog::CATALOG_WALK_NODE_LIMIT {
        return Err(
            "Split action chain contains a cycle or exceeds catalog traversal limits".into(),
        );
    }
    *visited += 1;
    let reference = object.as_reference().ok();
    if let Some(id) = reference {
        if !active.insert(id) {
            return Err(
                "Split action chain contains a cycle or exceeds catalog traversal limits".into(),
            );
        }
    }
    let result = (|| {
        let resolved = source.resolved(object)?;
        if matches!(resolved, Object::Null) {
            return Ok(None);
        }
        let mut action = resolved.as_dict()?.clone();
        let mut next_actions = Vec::new();
        if let Some(next) = action.remove(b"Next") {
            match source.resolved(&next)? {
                Object::Array(items) => {
                    for item in items {
                        if let Some(remapped) = remap_navigation_action(
                            source,
                            item,
                            remap,
                            active,
                            visited,
                            depth + 1,
                        )? {
                            next_actions.push(remapped);
                        }
                    }
                }
                _ => {
                    if let Some(remapped) =
                        remap_navigation_action(source, &next, remap, active, visited, depth + 1)?
                    {
                        next_actions.push(remapped);
                    }
                }
            }
        }
        let keep = if goto_destination(source, &action).is_some() {
            // A structure destination names an element whose /Pg reaches a
            // source page the output may not hold; /D alone keeps the target.
            action.remove(b"SD");
            match remap(action.get(b"D")?)? {
                Some(destination) => {
                    action.set("D", destination);
                    true
                }
                None => false,
            }
        } else {
            true
        };
        if !keep {
            let mut iter = next_actions.into_iter();
            let Some(first) = iter.next() else {
                return Ok(None);
            };
            let rest: Vec<Object> = iter.collect();
            if rest.is_empty() {
                return Ok(Some(first));
            }
            let mut promoted = first.as_dict()?.clone();
            let mut merged = match promoted.remove(b"Next") {
                Some(Object::Array(existing)) => existing,
                Some(existing) => vec![existing],
                None => Vec::new(),
            };
            merged.extend(rest);
            promoted.set("Next", Object::Array(merged));
            return Ok(Some(Object::Dictionary(promoted)));
        }
        match next_actions.len() {
            0 => {}
            1 => action.set("Next", next_actions.pop().unwrap()),
            _ => action.set("Next", Object::Array(next_actions)),
        }
        Ok(Some(Object::Dictionary(action)))
    })();
    if let Some(id) = reference {
        active.remove(&id);
    }
    result
}

pub(crate) fn remap_split_navigation(
    source: &Document,
    node: &mut Dictionary,
    key: &[u8],
    remap: &impl Fn(&Object) -> Result<Option<Object>>,
) -> Result<()> {
    if let Some(destination) = node.remove(key) {
        if let Some(destination) = remap(&destination)? {
            node.set(key, destination);
        }
    }
    if let Ok(action) = node.get(b"A").cloned() {
        let mut active = HashSet::new();
        let mut visited = 0;
        match remap_navigation_action(source, &action, remap, &mut active, &mut visited, 0)? {
            Some(remapped) => node.set("A", remapped),
            None => {
                node.remove(b"A");
            }
        }
    }
    Ok(())
}

// An outline node keeps the keys the spec defines, except /SE: it names a
// structure element whose /Pg reaches source pages the output does not hold.
const OUTLINE_VALUES: [&[u8]; 7] = [b"Type", b"Title", b"Count", b"C", b"F", b"Dest", b"A"];
const OUTLINE_LINKS: [&[u8]; 5] = [b"Parent", b"Prev", b"Next", b"First", b"Last"];

/// Rebuilds the outline the root reaches through /First and /Next. Nothing
/// outside that walk reaches the output through the outline: a link to an
/// unwalked node is dropped, and unknown keys are not copied.
fn split_outlines(
    source: &Document,
    target: &mut Document,
    root: &Object,
    remap: &impl Fn(&Object) -> Result<Option<Object>>,
) -> Result<()> {
    let mut stack = vec![root.clone()];
    let mut state = CatalogWalkState::new();
    let mut nodes = Vec::new();
    while let Some(object) = stack.pop() {
        if !state.enter(&object) {
            return Err("Split outlines contain a cycle or exceed catalog traversal limits".into());
        }
        let id = object.as_reference()?;
        let node = source.get_dictionary(id)?;
        for key in [b"First".as_slice(), b"Next"] {
            if let Ok(child) = node.get(key) {
                stack.push(child.clone());
            }
        }
        nodes.push((id, node));
    }
    let reached = nodes.iter().map(|(id, _)| *id).collect::<HashSet<_>>();
    for (id, node) in nodes {
        let mut rebuilt = Dictionary::new();
        for key in OUTLINE_VALUES {
            if let Ok(value) = node.get(key) {
                rebuilt.set(key, value.clone());
            }
        }
        for key in OUTLINE_LINKS {
            if let Ok(Object::Reference(link)) = node.get(key) {
                if reached.contains(link) {
                    rebuilt.set(key, Object::Reference(*link));
                }
            }
        }
        remap_split_navigation(source, &mut rebuilt, b"Dest", remap)?;
        target.set_object(id, rebuilt);
    }
    Ok(())
}

/// Thread links derive only from annotations listed in the complete final
/// output. A rasterized-away or removed root leaves standalone reply text.
pub(crate) fn rebind_output_threads(
    source: &Document,
    output: &Document,
    target: &mut Document,
    pages: &[OverlayPage<'_>],
) -> Result<crate::split_output::SplitAnnotationMap> {
    let resolver = PageTreeResolver::new(source)?;
    let mut copies: crate::split_output::SplitAnnotationMap = HashMap::new();
    let mut pending = Vec::new();
    for page in pages {
        let source_page = resolver.page_id(source, page.0 .0)?;
        let entries = source_annotation_entries(source, source_page);
        for entry in
            page_annotation_array(output, output.get_dictionary(page.1)?).unwrap_or_default()
        {
            let Ok(id) = entry.as_reference() else {
                continue;
            };
            let mut annotation = output.get_dictionary(id)?.clone();
            let Some(slot) = annotation.remove(SOURCE_ANNOTATION_SLOT) else {
                continue;
            };
            let slot = usize::try_from(slot.as_i64()?)?;
            let original = entries
                .get(slot)
                .ok_or("overlay-text source annotation slot is invalid")?;
            let (source_id, original) = source.dereference(original)?;
            if let Some(source_id) = source_id {
                copies.entry(source_id).or_default().push((page.1, id));
            }
            pending.push((page.1, id, annotation, original.as_dict()?.clone()));
        }
    }
    for (page, id, mut annotation, original) in pending {
        for key in [b"IRT".as_slice(), b"Parent".as_slice(), b"Popup".as_slice()] {
            let Some(related) = annotation_related_ref(&original, key) else {
                continue;
            };
            if !source
                .get_dictionary(related)
                .is_ok_and(|member| member.has(b"Subtype"))
            {
                continue;
            }
            match copies.get(&related).and_then(|copies| {
                copies
                    .iter()
                    .find(|(owner, _)| *owner == page)
                    .or_else(|| copies.first())
            }) {
                Some((_, related)) => annotation.set(key, *related),
                None => {
                    annotation.remove(key);
                    if key == b"IRT" {
                        annotation.remove(b"RT");
                    }
                }
            }
        }
        target.set_object(id, annotation);
    }
    Ok(copies)
}

/// A source slot survives qpdf renumbering and subset extraction. The final
/// output plan supplies its source page; popup-only companions follow the list.
pub(crate) const SOURCE_ANNOTATION_SLOT: &[u8] = b"EVBSourceAnnotation";

pub(crate) fn source_annotation_entries(source: &Document, page: ObjectId) -> Vec<Object> {
    let mut entries = source
        .get_dictionary(page)
        .ok()
        .and_then(|page| page_annotation_array(source, page))
        .unwrap_or_default();
    let mut seen_refs = entries
        .iter()
        .filter_map(|entry| entry.as_reference().ok())
        .collect::<HashSet<_>>();
    let mut cursor = 0;
    while cursor < entries.len() {
        if let Ok((_, object)) = source.dereference(&entries[cursor]) {
            if let Ok(annotation) = object.as_dict() {
                if let Some(popup) = annotation_related_ref(annotation, b"Popup") {
                    if seen_refs.insert(popup) {
                        entries.push(popup.into());
                    }
                }
            }
        }
        cursor += 1;
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remap_split_catalog_page_labels_handles_defaults_duplicates_and_large_trees() {
        let page_count = 1_500_usize;
        let mut source = Document::with_version("1.5");
        let pages_id = source.new_object_id();
        let mut page_ids = Vec::with_capacity(page_count);
        for _ in 0..page_count {
            let page_id = source.new_object_id();
            page_ids.push(page_id);
            source.objects.insert(
                page_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
                }),
            );
        }
        source.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
                "Count" => i64::try_from(page_count).unwrap(),
            }),
        );
        // Start at page index 2 (so indices 0..2 use implicit default "D", St = index + 1),
        // include duplicate start index 2 (last entry must win: "R", St = 10),
        // and add a distinct label range for every page 3..page_count.
        let mut nums: Vec<Object> = vec![
            Object::Integer(2),
            Object::Dictionary(dictionary! { "S" => "a", "St" => 1 }),
            Object::Integer(2),
            Object::Dictionary(dictionary! { "S" => "R", "St" => 10 }),
        ];
        for index in 3..page_count {
            nums.push(Object::Integer(index as i64));
            nums.push(Object::Dictionary(dictionary! {
                "S" => "D",
                "P" => Object::string_literal(format!("P{index}-")),
                "St" => 1,
            }));
        }
        let catalog_id = source.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "PageLabels" => dictionary! { "Nums" => nums },
        });
        source.trailer.set("Root", catalog_id);

        let instructions: Vec<TextLayerInstruction> = (0..page_count)
            .map(|index| TextLayerInstruction {
                source_page_index: index,
                output_page_index: index,
                matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                source_region: None,
                filter_to_output_page: false,
                normalize_greek_micro_sign: false,
                link_only: false,
                unmapped_geometry: false,
            })
            .collect();
        let view = PdfRect {
            x1: 0.0,
            y1: 0.0,
            x2: 200.0,
            y2: 200.0,
        };
        let overlay_pages: Vec<OverlayPage<'_>> = page_ids
            .iter()
            .zip(&instructions)
            .map(|(&id, instruction)| (id, id, instruction, view))
            .collect();
        let mut target = Document::with_version("1.5");
        let mut out_catalog = Dictionary::new();
        remap_split_catalog(
            &source,
            &mut target,
            &mut out_catalog,
            SplitCatalog::Source,
            &overlay_pages,
        )
        .unwrap();

        let out_nums = out_catalog
            .get(b"PageLabels")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Nums")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(out_nums.len(), page_count * 2);

        // Index 0 & 1: implicit default "D" with St = 1 and St = 2.
        let label0 = out_nums[1].as_dict().unwrap();
        assert_eq!(label0.get(b"S").unwrap().as_name().unwrap(), b"D");
        assert_eq!(label0.get(b"St").unwrap().as_i64().unwrap(), 1);
        let label1 = out_nums[3].as_dict().unwrap();
        assert_eq!(label1.get(b"S").unwrap().as_name().unwrap(), b"D");
        assert_eq!(label1.get(b"St").unwrap().as_i64().unwrap(), 2);

        // Index 2: duplicate start index -> last matching range ("R", St = 10).
        let label2 = out_nums[5].as_dict().unwrap();
        assert_eq!(label2.get(b"S").unwrap().as_name().unwrap(), b"R");
        assert_eq!(label2.get(b"St").unwrap().as_i64().unwrap(), 10);

        // Last page: exact prefix & start.
        let last_label = out_nums[(page_count - 1) * 2 + 1].as_dict().unwrap();
        assert_eq!(
            last_label.get(b"P").unwrap().as_str().unwrap(),
            format!("P{}-", page_count - 1).as_bytes()
        );
        assert_eq!(last_label.get(b"St").unwrap().as_i64().unwrap(), 1);
    }
}
