//! One catalog/navigation map for source splits and final compact assembly.
//! Retained links carry source indexes until all output pages have identities.

use super::*;
use crate::catalog::{
    add_implicit_default_page_label_range, page_label_dictionary, read_page_label_ranges,
};
use crate::internal_destinations::{
    collect_remapped_name_tree_dests, collect_remapped_outline, deref_local,
    emit_remapped_outlines, remap_action_root, remap_open_action, remap_resolved_destination,
    split_destination_in_view, NamedDestinations, ResolvedDestinationMode,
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
    named_destinations: &NamedDestinations<'_>,
) -> Result<()> {
    prepare_retained(source, annotation, page_index, named_destinations)?;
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
    named_destinations: &NamedDestinations<'_>,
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
    let Some((page_id, explicit)) =
        explicit_retained_destination(source, annotation, named_destinations)
    else {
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
/// and resolved values, when it names a local page of the source document.
fn explicit_retained_destination(
    source: &Document,
    annotation: &Dictionary,
    named_destinations: &NamedDestinations<'_>,
) -> Option<(ObjectId, Vec<Object>)> {
    let destination = annotation_destination(source, annotation)?;
    let resolved = named_destinations.resolve_local(&destination)?;
    Some((resolved.page_id, resolved.to_pdf_array(resolved.page_id)))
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
#[cfg(test)]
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
    pub(crate) omitted_attachments: Option<Vec<String>>,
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
    let previous_info = incremental
        .get_prev_documents()
        .trailer
        .get(b"Info")
        .ok()
        .and_then(|info| incremental.get_prev_documents().dereference(info).ok())
        .and_then(|(_, info)| info.as_dict().ok());
    let missing_info: Vec<(&'static [u8], Object)> = descriptive_source_info(&source.document)
        .into_iter()
        .filter(|(key, _)| previous_info.is_none_or(|info| !info.has(key)))
        .collect();
    let (restored, omitted_attachments) =
        restore_source_catalog(incremental, source, instructions)?;
    let stamp = instructions.provenance_stamp_hex.as_deref();
    if rebound.is_empty() && !restored && stamp.is_none() && missing_info.is_empty() {
        return Ok(RetainedDestinationRebind {
            appends_revision: false,
            accessibility_tags_removed,
            omitted_attachments,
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
    if stamp.is_some() || !missing_info.is_empty() {
        update_document_info(incremental, &missing_info, stamp);
    }
    incremental.new_document.version = incremental.get_prev_documents().version.clone();
    Ok(RetainedDestinationRebind {
        appends_revision: true,
        accessibility_tags_removed,
        omitted_attachments,
    })
}

const DESCRIPTIVE_INFO_KEYS: [&[u8]; 2] = [b"Title", b"Author"];

fn descriptive_source_info(source: &Document) -> Vec<(&'static [u8], Object)> {
    let Some(info) = source
        .trailer
        .get(b"Info")
        .ok()
        .and_then(|info| deref_local(source, info))
        .and_then(|info| info.as_dict().ok())
    else {
        return Vec::new();
    };
    DESCRIPTIVE_INFO_KEYS
        .into_iter()
        .filter_map(|key| {
            let value = info.get(key).ok().and_then(|v| deref_local(source, v))?;
            matches!(value, Object::String(_, _)).then(|| (key, value.clone()))
        })
        .collect()
}

/// Copies missing descriptive source Info strings and records the run's stamp
/// in this revision's Info, keeping existing Info entries intact.
fn update_document_info(
    incremental: &mut IncrementalDocument,
    missing_info: &[(&'static [u8], Object)],
    stamp: Option<&str>,
) {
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
    for (key, value) in missing_info {
        if !info.has(key) {
            info.set(*key, value.clone());
        }
    }
    if let Some(stamp) = stamp {
        info.set(
            "EVBScanCleanup",
            Object::string_literal(stamp.as_bytes().to_vec()),
        );
    }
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
) -> Result<(bool, Option<Vec<String>>)> {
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
    navigation.trailer = source.trailer;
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
    let mut root = Object::Dictionary(catalog);
    source_pdf.read_streams_into(
        &mut navigation,
        &root,
        |id| identities.contains_key(&id),
        MAX_ENCODED_PDF_BYTES,
    )?;
    let mut seen = HashSet::new();
    let owners = pages
        .iter()
        .filter(|p| seen.insert(p.0))
        .map(|p| (p.0, identities[&p.1]))
        .collect::<Vec<_>>();
    let mut page_files = BTreeMap::new();
    let lost = crate::page_structure_edit::restore_attachments(
        &navigation,
        &source_pdf,
        root.as_dict_mut()?,
        &owners,
        &mut page_files,
    )?;
    if root.as_dict()?.is_empty() && page_files.is_empty() {
        return Ok((!annotations.is_empty(), lost));
    }
    // Import the catalog and the first leaf's associations with shared identities.
    let mut roots = vec![root];
    roots.extend(
        page_files
            .values_mut()
            .map(|files| Object::Array(std::mem::take(files))),
    );
    let catalog = Object::Array(roots);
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
    let (catalog, associated) = catalog.as_array()?.split_first().ok_or("Missing catalog")?;
    for (id, files) in page_files.keys().zip(associated) {
        let page = output
            .new_document
            .objects
            .entry(*id)
            .or_insert(previous.get_object(*id)?.clone());
        page.as_dict_mut()?.set("AF", files.clone());
    }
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
    Ok((true, lost))
}

/// Remap navigation and labels from the same final source-to-output geometry.
pub(crate) fn remap_split_catalog(
    source: &Document,
    target: &mut Document,
    catalog: &mut Dictionary,
    kind: SplitCatalog,
    pages: &[OverlayPage<'_>],
) -> Result<()> {
    remap_split_catalog_mode(source, target, catalog, kind, pages, false)
}

// Split Pages in Two keeps the original labels of whole pages and gives the
// two results of a cut distinct literal labels. Scan Cleanup keeps its labels.
fn suffix_split_label(range: &mut PageLabelRange, suffix: char, budget: &mut usize) -> Result<()> {
    let number = range.start_number;
    let style = range.style.as_deref();
    let cost = match style {
        Some("A" | "a") => ((number.saturating_sub(1) / 26) + 1) as usize,
        Some("R" | "r") => (number / 1000) as usize + 16,
        Some(_) => 10,
        None => 0,
    };
    *budget = budget.checked_sub(range.prefix.len().saturating_add(cost).saturating_add(1))
        .ok_or_else(|| domain_error(NativeErrorCode::TooLarge, "Split page labels exceed byte ceiling"))?;
    match style {
        Some("A" | "a") => {
            let base = if style == Some("A") { b'A' } else { b'a' };
            let index = number.saturating_sub(1);
            range.prefix.extend(std::iter::repeat_n((base + (index % 26) as u8) as char, cost));
        }
        Some("R" | "r") => {
            let mut n = number;
            let mut roman = String::new();
            for (value, digits) in [(1000, "m"), (900, "cm"), (500, "d"), (400, "cd"),
                (100, "c"), (90, "xc"), (50, "l"), (40, "xl"), (10, "x"),
                (9, "ix"), (5, "v"), (4, "iv"), (1, "i")] {
                while n >= value {
                    n -= value;
                    roman.push_str(digits);
                }
            }
            if style == Some("R") {
                roman.make_ascii_uppercase();
            }
            range.prefix.push_str(&roman);
        }
        Some(_) => range.prefix.push_str(&number.to_string()),
        None => {}
    }
    range.prefix.push(suffix);
    range.style = None;
    range.start_number = 1;
    Ok(())
}

pub(crate) fn remap_split_catalog_mode(
    source: &Document,
    target: &mut Document,
    catalog: &mut Dictionary,
    kind: SplitCatalog,
    pages: &[OverlayPage<'_>],
    page_operation: bool,
) -> Result<()> {
    let source_catalog = source.catalog()?;
    catalog.remove(b"PageLabels");
    let labels = source_catalog.get(b"PageLabels").ok();
    if labels.is_some() || page_operation {
        let source_pages = source.get_pages();
        let source_count = u32::try_from(source_pages.len())?;
        let mut ranges = match labels {
            Some(labels) => read_page_label_ranges(source, labels, source_count)?,
            None => Vec::new(),
        };
        add_implicit_default_page_label_range(&mut ranges, source_count);
        let source_indices = page_index_by_id(&source_pages);
        let mut nums = Vec::with_capacity(pages.len() * 2);
        let mut label_budget = MAX_ENCODED_PDF_BYTES;
        for (index, page) in pages.iter().enumerate() {
            let source_index = u32::try_from(source_indices[&page.0])?;
            let range = &ranges[ranges.partition_point(|r| r.page_index <= source_index) - 1];
            let start_number = if range.style.is_some() {
                range
                    .start
                    .unwrap_or(1)
                    .checked_add(source_index - range.page_index)
                    .ok_or("Page label number overflow")?
            } else {
                1
            };
            let mut output_range = PageLabelRange {
                start_page: u32::try_from(page.2.output_page_index)? + 1,
                style: range.style.clone(),
                prefix: range.prefix.clone().unwrap_or_default(),
                start_number,
            };
            if page_operation {
                if index > 0 && pages[index - 1].0 == page.0 {
                    suffix_split_label(&mut output_range, 'b', &mut label_budget)?;
                } else if pages.get(index + 1).is_some_and(|next| next.0 == page.0) {
                    suffix_split_label(&mut output_range, 'a', &mut label_budget)?;
                }
            }
            nums.extend([
                Object::Integer(i64::try_from(page.2.output_page_index)?),
                page_label_dictionary(&output_range),
            ]);
        }
        catalog.set("PageLabels", dictionary! {"Nums" => nums});
    }
    let remap = split_destination_mapper_mode(source, pages, page_operation);
    catalog.remove(b"Dests");
    if let Some(dests) = source_catalog
        .get(b"Dests")
        .ok()
        .and_then(|d| deref_local(source, d))
        .and_then(|d| d.as_dict().ok())
    {
        let mut mapped = Dictionary::new();
        for (key, destination) in dests.iter() {
            if let Some(destination) = remap(destination)? {
                mapped.set(key.clone(), destination);
            }
        }
        catalog.set("Dests", mapped);
    }
    catalog.remove(b"Names");
    if let Some(source_names) = source_catalog
        .get(b"Names")
        .ok()
        .and_then(|n| deref_local(source, n))
        .and_then(|n| n.as_dict().ok())
    {
        let mut names = match kind {
            SplitCatalog::Source => source_names.clone(),
            SplitCatalog::Assembly => {
                let mut dests = Dictionary::new();
                if let Ok(tree) = source_names.get(b"Dests") {
                    dests.set("Dests", tree.clone());
                }
                dests
            }
        };
        if let Ok(tree) = names.get(b"Dests").cloned() {
            let pairs = collect_remapped_name_tree_dests(source, &tree, &mut |dest| remap(dest))?;
            if pairs.is_empty() {
                names.remove(b"Dests");
            } else {
                names.set("Dests", dictionary! {"Names" => pairs});
            }
        }
        catalog.set("Names", names);
    }
    catalog.remove(b"Outlines");
    if let Ok(outlines) = source_catalog.get(b"Outlines") {
        if let Some(tree) = collect_remapped_outline(
            source,
            outlines,
            &mut |dest| remap(dest),
            &mut |value| Ok(value.clone()),
            |_| false,
        )? {
            if let Some(root_id) = emit_remapped_outlines(target, vec![tree], true, None) {
                catalog.set("Outlines", Object::Reference(root_id));
            }
        }
    }
    match kind {
        SplitCatalog::Source => {
            if let Some(action) = catalog.remove(b"OpenAction") {
                if let Some(remapped) =
                    remap_open_action(source, &action, &mut |dest| remap(dest), &mut |value| {
                        Ok(value.clone())
                    })?
                {
                    catalog.set("OpenAction", remapped);
                }
            }
        }
        SplitCatalog::Assembly => {
            if let Ok(action) = source_catalog.get(b"OpenAction") {
                if let Some(remapped) = remap_assembly_open_action(source, action, &remap)? {
                    catalog.set("OpenAction", remapped);
                }
            }
        }
    }
    Ok(())
}

/// Keeps only a local destination (or local `/GoTo` destination) for an
/// assembled catalog's `/OpenAction`, never copying arbitrary catalog actions.
fn remap_assembly_open_action(
    source: &Document,
    action: &Object,
    remap: &impl Fn(&Object) -> Result<Option<Object>>,
) -> Result<Option<Object>> {
    let Some(resolved) = deref_local(source, action) else {
        return Ok(None);
    };
    if resolved.is_null() {
        return Ok(None);
    }
    match resolved {
        Object::Dictionary(dict) => {
            let Some(destination) = goto_destination(source, dict) else {
                return Ok(None);
            };
            remap(destination)
        }
        _ => remap(action),
    }
}

/// A split chooses the first surviving output containing a destination, so
/// duplicates and removed pages follow one policy in both catalog modes.
pub(crate) fn split_destination_mapper<'a>(
    source: &'a Document,
    pages: &[OverlayPage<'a>],
) -> impl Fn(&Object) -> Result<Option<Object>> + 'a {
    split_destination_mapper_mode(source, pages, false)
}

pub(crate) fn split_destination_mapper_mode<'a>(
    source: &'a Document,
    pages: &[OverlayPage<'a>],
    page_operation: bool,
) -> impl Fn(&Object) -> Result<Option<Object>> + 'a {
    let mut by_source: HashMap<ObjectId, Vec<OverlayPage<'a>>> = HashMap::new();
    for page in pages {
        by_source.entry(page.0).or_default().push(*page);
    }
    let names = NamedDestinations::new(source);
    move |destination| {
        let Some(resolved) = names.resolve_local(destination) else {
            return Ok(None);
        };
        let Some(outputs) = by_source.get(&resolved.page_id) else {
            return Ok(None);
        };
        if page_operation {
            let (x, y) = match resolved.mode {
                ResolvedDestinationMode::Xyz { left, top, .. } => (left, top),
                ResolvedDestinationMode::FitH(top) | ResolvedDestinationMode::FitBH(top) => (None, top),
                ResolvedDestinationMode::FitV(left) | ResolvedDestinationMode::FitBV(left) => (left, None),
                ResolvedDestinationMode::FitR { left, bottom, right, top } =>
                    (Some((left + right) / 2.0), Some((bottom + top) / 2.0)),
                ResolvedDestinationMode::Fit | ResolvedDestinationMode::FitB => (None, None),
            };
            let distance = |page: &&OverlayPage<'_>| {
                let rect = page.3;
                let dx = x.map_or(0.0, |x| (rect.x1 - x).max(x - rect.x2).max(0.0));
                let dy = y.map_or(0.0, |y| (rect.y1 - y).max(y - rect.y2).max(0.0));
                dx.hypot(dy)
            };
            return Ok(outputs.iter().min_by(|a, b| distance(a).total_cmp(&distance(b)))
                .map(|page| Object::Array(resolved.to_pdf_array(page.1))));
        }
        Ok(outputs
            .iter()
            .find(|page| split_destination_in_view(&resolved, page))
            .and_then(|page| remap_resolved_destination(&resolved, page)))
    }
}

pub(crate) fn remap_split_navigation(
    source: &Document,
    node: &mut Dictionary,
    key: &[u8],
    remap: &impl Fn(&Object) -> Result<Option<Object>>,
) -> Result<()> {
    remap_split_navigation_mode(source, node, key, remap, false)
}

pub(crate) fn remap_split_navigation_mode(
    source: &Document,
    node: &mut Dictionary,
    key: &[u8],
    remap: &impl Fn(&Object) -> Result<Option<Object>>,
    page_operation: bool,
) -> Result<()> {
    let remap = |dest: &Object| -> Result<Option<Object>> {
        let mapped = remap(dest)?;
        if page_operation && mapped.is_some() {
            let original = deref_local(source, dest);
            if matches!(original, Some(Object::Name(_) | Object::String(_, _)))
                || original.and_then(|value| value.as_array().ok())
                    .and_then(|array| array.first()).is_some_and(|first|
                        first.as_reference().is_ok() && mapped.as_ref().and_then(|value|
                            value.as_array().ok()).and_then(|array| array.first()) == Some(first))
            {
                return Ok(Some(dest.clone()));
            }
        }
        Ok(mapped)
    };
    if let Some(destination) = node.remove(key) {
        if let Some(destination) = remap(&destination)? {
            node.set(key, destination);
        }
    }
    if let Ok(action) = node.get(b"A").cloned() {
        match remap_action_root(source, &action, &mut |dest| remap(dest), &mut |value| {
            Ok(value.clone())
        })? {
            Some(remapped) => node.set("A", if page_operation && deref_local(source, &action) == Some(&remapped) {
                action
            } else { remapped }),
            None => {
                node.remove(b"A");
            }
        }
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
        let entries = source_annotation_entries(source, source_page)?;
        for entry in page_annotation_array(output, output.get_dictionary(page.1)?)? {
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

pub(crate) fn source_annotation_entries(source: &Document, page: ObjectId) -> Result<Vec<Object>> {
    let mut entries = page_annotation_array(source, source.get_dictionary(page)?)?.to_vec();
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
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_operation_keeps_labels_and_maps_destinations_to_the_nearest_half() {
        let mut source = Document::with_version("1.5");
        let pages_id = source.new_object_id();
        let ids = (0..2).map(|_| source.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()]
        })).collect::<Vec<_>>();
        source.set_object(pages_id, dictionary! {
            "Type" => "Pages", "Count" => 2,
            "Kids" => ids.iter().copied().map(Object::Reference).collect::<Vec<_>>()
        });
        let catalog_id = source.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages_id
        });
        source.trailer.set("Root", catalog_id);
        let outline = source.new_object_id();
        let left_bookmark = source.new_object_id();
        let right_bookmark = source.new_object_id();
        source.set_object(outline, dictionary! {
            "Type" => "Outlines", "First" => left_bookmark, "Last" => right_bookmark, "Count" => 2
        });
        source.set_object(left_bookmark, dictionary! {
            "Title" => Object::string_literal("Left"), "Parent" => outline, "Next" => right_bookmark,
            "Dest" => vec![Object::Reference(ids[0]), "XYZ".into(), 30.into(), 40.into(), Object::Null]
        });
        source.set_object(right_bookmark, dictionary! {
            "Title" => Object::string_literal("Right"), "Parent" => outline, "Prev" => left_bookmark,
            "Dest" => vec![Object::Reference(ids[0]), "XYZ".into(), 250.into(), 40.into(), Object::Null]
        });
        source.get_dictionary_mut(catalog_id).unwrap().set("Outlines", outline);
        let mut target = Document::with_version("1.5");
        let first = (10, 0);
        let second = (11, 0);
        let kept = ids[1];
        let instructions = (0..3).map(|index| TextLayerInstruction {
            source_page_index: if index == 2 { 1 } else { 0 },
            output_page_index: index,
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            source_region: None,
            filter_to_output_page: false,
            normalize_greek_micro_sign: false,
            link_only: true,
            unmapped_geometry: false,
        }).collect::<Vec<_>>();
        let left = parse_rect(&Object::Array(vec![0.into(), 0.into(), 100.into(), 200.into()])).unwrap();
        let right = parse_rect(&Object::Array(vec![100.into(), 0.into(), 200.into(), 200.into()])).unwrap();
        let whole = parse_rect(&Object::Array(vec![0.into(), 0.into(), 200.into(), 200.into()])).unwrap();
        let pages = [(ids[0], first, &instructions[0], left),
                     (ids[0], second, &instructions[1], right),
                     (ids[1], kept, &instructions[2], whole)];
        let mut catalog = Dictionary::new();
        remap_split_catalog_mode(&source, &mut target, &mut catalog, SplitCatalog::Source, &pages, true).unwrap();
        for (bookmark, expected) in [(left_bookmark, first), (right_bookmark, second)] {
            let dest = target.get_dictionary(bookmark).unwrap().get(b"Dest").unwrap().as_array().unwrap();
            assert_eq!(dest[0], Object::Reference(expected));
        }
        let labels = catalog.get(b"PageLabels").unwrap().as_dict().unwrap().get(b"Nums").unwrap().as_array().unwrap();
        for (index, text) in [(1, "1a"), (3, "1b")] {
            let label = labels[index].as_dict().unwrap();
            assert!(label.get(b"S").is_err());
            assert_eq!(lopdf::decode_text_string(label.get(b"P").unwrap()).unwrap(), text);
        }
        assert_eq!(labels[5].as_dict().unwrap().get(b"St").unwrap().as_i64().unwrap(), 2);
        source.get_dictionary_mut(catalog_id).unwrap().set("PageLabels", dictionary! {
            "Nums" => vec![0.into(), dictionary! {"S" => "R", "P" => Object::string_literal("App-"), "St" => 12}.into()]
        });
        remap_split_catalog_mode(&source, &mut target, &mut catalog, SplitCatalog::Source, &pages, true).unwrap();
        let labels = catalog.get(b"PageLabels").unwrap().as_dict().unwrap().get(b"Nums").unwrap().as_array().unwrap();
        assert_eq!(lopdf::decode_text_string(labels[1].as_dict().unwrap().get(b"P").unwrap()).unwrap(), "App-XIIa");
        assert_eq!(labels[5].as_dict().unwrap().get(b"St").unwrap().as_i64().unwrap(), 13);
        let map = split_destination_mapper_mode(&source, &pages, true);
        for (x, expected) in [(-20, first), (50, first), (150, second), (250, second), (100, first)] {
            let dest = Object::Array(vec![Object::Reference(ids[0]), "XYZ".into(), x.into(), 250.into(), Object::Null]);
            let mapped = map(&dest).unwrap().unwrap();
            assert_eq!(mapped.as_array().unwrap()[0], Object::Reference(expected));
            let mut link = dictionary! {"Subtype" => "Link", "Dest" => dest};
            remap_split_navigation_mode(&source, &mut link, b"Dest", &map, true).unwrap();
            assert_eq!(link.get(b"Dest").unwrap(), &mapped);
        }
        let dest = Object::Array(vec![Object::Reference(ids[0]), "Fit".into()]);
        assert_eq!(map(&dest).unwrap().unwrap().as_array().unwrap()[0], Object::Reference(first));
        let dest = Object::Array(vec![Object::Reference(ids[1]), "XYZ".into(), 10.into(), 10.into(), Object::Null]);
        let mut link = dictionary! {"Subtype" => "Link", "Dest" => dest.clone()};
        remap_split_navigation_mode(&source, &mut link, b"Dest", &map, true).unwrap();
        assert_eq!(link.get(b"Dest").unwrap(), &dest);
    }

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

        // Index 0 & 1: implicit default "D" with St = 1 (omitted per spec) and St = 2.
        let label0 = out_nums[1].as_dict().unwrap();
        assert_eq!(label0.get(b"S").unwrap().as_name().unwrap(), b"D");
        assert!(label0.get(b"St").is_err());
        let label1 = out_nums[3].as_dict().unwrap();
        assert_eq!(label1.get(b"S").unwrap().as_name().unwrap(), b"D");
        assert_eq!(label1.get(b"St").unwrap().as_i64().unwrap(), 2);

        // Index 2: duplicate start index -> last matching range ("R", St = 10).
        let label2 = out_nums[5].as_dict().unwrap();
        assert_eq!(label2.get(b"S").unwrap().as_name().unwrap(), b"R");
        assert_eq!(label2.get(b"St").unwrap().as_i64().unwrap(), 10);

        // Last page: exact prefix & default start 1 (omitted per spec).
        let last_label = out_nums[(page_count - 1) * 2 + 1].as_dict().unwrap();
        assert_eq!(
            lopdf::decode_text_string(last_label.get(b"P").unwrap()).unwrap(),
            format!("P{}-", page_count - 1)
        );
        assert!(last_label.get(b"St").is_err());
    }

    #[test]
    fn prepare_retained_reuses_named_destinations_with_identical_output() {
        let mut source = Document::with_version("1.5");
        let pages_id = source.new_object_id();
        let page_count = 32usize;
        let mut page_ids = Vec::with_capacity(page_count);
        for _ in 0..page_count {
            let page_id = source.new_object_id();
            source.objects.insert(
                page_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
                }),
            );
            page_ids.push(page_id);
        }
        source.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Count" => page_count as i64,
                "Kids" => page_ids.iter().map(|&id| Object::Reference(id)).collect::<Vec<_>>(),
            }),
        );

        let dest_count = 256usize;
        let mut names_array = Vec::with_capacity(dest_count * 2);
        for idx in 0..dest_count {
            let target_page = page_ids[idx % page_count];
            let dest_name = format!("dest-{idx:04}");
            names_array.push(Object::string_literal(dest_name));
            names_array.push(Object::Array(vec![
                Object::Reference(target_page),
                Object::Name(b"XYZ".to_vec()),
                Object::Integer(10 + (idx as i64 % 50)),
                Object::Integer(150),
                Object::Null,
            ]));
        }
        let dests_tree = source.add_object(dictionary! {
            "Names" => names_array,
        });
        let names_dict = source.add_object(dictionary! {
            "Dests" => dests_tree,
        });
        let catalog_id = source.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "Names" => names_dict,
        });
        source.trailer.set("Root", catalog_id);

        let page_index = page_index_by_id(&source.get_pages());
        let shared = NamedDestinations::new(&source);

        for idx in 0..dest_count {
            let dest_name = format!("dest-{idx:04}");
            let template = if idx % 2 == 0 {
                dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Link",
                    "Rect" => vec![0.into(), 0.into(), 20.into(), 20.into()],
                    "Dest" => Object::string_literal(dest_name),
                }
            } else {
                dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Link",
                    "Rect" => vec![0.into(), 0.into(), 20.into(), 20.into()],
                    "A" => dictionary! {
                        "S" => "GoTo",
                        "D" => Object::string_literal(dest_name),
                    },
                }
            };

            let mut with_shared = template.clone();
            let mut with_fresh = template;
            prepare_retained(&source, &mut with_shared, &page_index, &shared).unwrap();
            let fresh = NamedDestinations::new(&source);
            prepare_retained(&source, &mut with_fresh, &page_index, &fresh).unwrap();

            assert_eq!(with_shared, with_fresh);
            assert_eq!(
                with_shared
                    .get(RETAINED_DESTINATION_PAGE_KEY)
                    .unwrap()
                    .as_i64()
                    .unwrap(),
                (idx % page_count) as i64
            );
            assert!(with_shared.get(b"A").is_err());
        }
    }
}
