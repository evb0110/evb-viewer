//! Catalog and trailer policy of a split output, distinct from combine edits.
use super::*;
pub(crate) mod split_forms;
mod split_tags;
use crate::catalog::{merge_optional_content, OptionalContentMode, OptionalContentSource};
use crate::split_navigation::{
    remap_split_catalog_mode, remap_split_navigation_mode, split_destination_mapper_mode,
};
use crate::split_output::{split_annotation_matrix, SplitAnnotationMap, SplitOutputPage};
use lopdf::dictionary;
mod page_structure;
pub(crate) use page_structure::{rebuild_structure_tree, StructureSource, StructureTarget};

/// Source publishes the split; assembly carries navigation, labels and page
/// dependencies into qpdf. Final raster replacements use the same catalog map.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SplitCatalog {
    #[default]
    Source,
    Assembly,
}

/// The catalog a split page tree writes, with its page tree set to `pages_id`.
/// The source catalog keeps outlines, names, viewer preferences, metadata and
/// optional content. Dangling optional-content entries are pruned while valid
/// groups and default visibility survive; an unreadable /D or a graph beyond
/// the traversal ceilings fails the split.
#[allow(clippy::too_many_arguments)]
pub(crate) fn split_catalog(
    source: &Document,
    target: &mut Document,
    catalog_id: ObjectId,
    pages_id: ObjectId,
    kind: SplitCatalog,
    pages: &mut [SplitOutputPage],
    annotations: &SplitAnnotationMap,
    page_operation: bool,
) -> Result<(Dictionary, split_forms::FieldWalk, usize)> {
    let source_catalog = source.get_dictionary(catalog_id)?;
    let mut catalog = match kind {
        SplitCatalog::Source => source_catalog.clone(),
        SplitCatalog::Assembly => dictionary! {"Type" => "Catalog"},
    };
    catalog.remove(b"OCProperties");
    let oc_sources = [OptionalContentSource {
        index: 0,
        document: source,
        catalog_id,
    }];
    if let Some(properties) =
        merge_optional_content(&oc_sources, OptionalContentMode::Preserve, |_, id| Ok(id))?
    {
        catalog.set("OCProperties", Object::Dictionary(properties));
    }
    let geometry = pages
        .iter()
        .enumerate()
        .map(|(index, page)| TextLayerInstruction {
            source_page_index: 0,
            output_page_index: index,
            matrix: split_annotation_matrix(page.transform),
            source_region: None,
            filter_to_output_page: false,
            normalize_greek_micro_sign: false,
            link_only: true,
            unmapped_geometry: false,
        })
        .collect::<Vec<_>>();
    let navigation = pages
        .iter()
        .zip(&geometry)
        .map(|(page, instruction)| (page.source_id, page.id, instruction, page.crop))
        .collect::<Vec<_>>();
    remap_split_catalog_mode(source, target, &mut catalog, kind, &navigation, page_operation)?;
    let mut dropped_links = 0;
    if matches!(kind, SplitCatalog::Source) {
        let remap = split_destination_mapper_mode(source, &navigation, page_operation);
        let mut remap_link = |annotation: &mut Dictionary| -> Result<()> {
            let subtype = annotation.get(b"Subtype").ok();
            let is_link = if page_operation {
                subtype.and_then(|value| crate::internal_destinations::deref_local(source, value))
                    .and_then(|value| value.as_name().ok()) == Some(b"Link")
            } else {
                subtype.and_then(|value| value.as_name().ok()) == Some(b"Link")
            };
            if is_link {
                let had_target = annotation.has(b"Dest") || annotation.has(b"A");
                remap_split_navigation_mode(source, annotation, b"Dest", &remap, page_operation)?;
                if had_target && !annotation.has(b"Dest") && !annotation.has(b"A") {
                    dropped_links += 1;
                }
                annotation.remove(RETAINED_DESTINATION_PAGE_KEY);
            }
            Ok(())
        };
        for page in pages.iter_mut() {
            if !page_operation {
                if let Ok(annots) = page.page.get(b"Annots").and_then(Object::as_array) {
                    for annotation in annots {
                        if let Ok(id) = annotation.as_reference() {
                            if let Ok(annotation) = target.get_dictionary_mut(id) {
                                remap_link(annotation)?;
                            }
                        }
                    }
                }
                continue;
            }
            let Some((array_id, annots)) = read_optional_page_annots(source, &page.page)? else {
                continue;
            };
            let mut annots = annots.to_vec();
            let mut changed = false;
            for annotation in &mut annots {
                if let Ok(id) = annotation.as_reference() {
                    let id = source.dereference(annotation).ok().and_then(|(id,_)| id).unwrap_or(id);
                    if let Ok(dict) = target.get_dictionary_mut(id) {
                        remap_link(dict)?;
                    }
                } else if let Ok(dict) = annotation.as_dict_mut() {
                    let before = dict.clone();
                    remap_link(dict)?;
                    dict.remove(b"StructParent");
                    changed |= *dict != before;
                }
            }
            if changed {
                let value = Object::Array(annots);
                if let Some(id) = array_id {
                    target.set_object(id, value);
                } else {
                    page.page.set("Annots", value);
                }
            }
        }
    }
    let mut fields = split_forms::FieldWalk::default();
    fields.preserve_combined = page_operation;
    if let Some(form) =
        split_forms::split_form_with_copy(source, target, annotations, &mut fields, &mut Ok)?
    {
        catalog.set("AcroForm", form);
    }
    split_tags::split_tags(source, target, &mut catalog, kind, pages, annotations, page_operation)?;
    catalog.set("Pages", pages_id);
    Ok((catalog, fields, dropped_links))
}

/// Provenance augments retained source Info; an assembly has stamp-only Info.
pub(crate) fn stamp_split_info(
    source: &Document,
    target: &mut Document,
    instructions: &SplitPagesFile,
) -> Result<()> {
    if let Some(stamp) = instructions.provenance_stamp_hex.as_deref() {
        let mut info = match instructions.catalog {
            SplitCatalog::Source => source
                .trailer
                .get(b"Info")
                .ok()
                .filter(|info| !info.is_null())
                .map(|info| -> Result<Dictionary> { Ok(source.resolved(info)?.as_dict()?.clone()) })
                .transpose()?
                .unwrap_or_default(),
            SplitCatalog::Assembly => Dictionary::new(),
        };
        info.set(
            "EVBScanCleanup",
            Object::string_literal(stamp.as_bytes().to_vec()),
        );
        let id = target.add_object(info);
        target.trailer.set("Info", id);
    }
    Ok(())
}
