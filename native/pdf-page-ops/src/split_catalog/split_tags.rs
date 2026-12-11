//! Keeps unchanged structure graphs or reports their removal at publication.
use super::*;

struct SplitStructureTarget<'a> {
    source: &'a Document,
    target: &'a mut Document,
    pages: &'a mut [SplitOutputPage],
    page_index: HashMap<ObjectId, usize>,
    retained_objects: &'a HashMap<ObjectId, ObjectId>,
    identities: Option<HashMap<ObjectId, ObjectId>>,
}

impl SplitStructureTarget<'_> {
    fn update_object_key(&mut self, id: ObjectId, dict_key: &[u8], value: Option<i64>) {
        if dict_key == b"StructParents" {
            if let Some(&idx) = self.page_index.get(&id) {
                let page = &mut self.pages[idx];
                match value {
                    Some(k) => page.page.set(dict_key.to_vec(), k),
                    None => {
                        page.page.remove(dict_key);
                    }
                }
                return;
            }
        }
        if !self.target.objects.contains_key(&id) {
            let Some(existing) = self.source.objects.get(&id) else {
                return;
            };
            let existing_val = match existing {
                Object::Dictionary(d) => d.get(dict_key).ok().and_then(|v| v.as_i64().ok()),
                Object::Stream(s) => s.dict.get(dict_key).ok().and_then(|v| v.as_i64().ok()),
                _ => return,
            };
            if existing_val == value {
                return;
            }
            self.target.objects.insert(id, existing.clone());
        }
        if let Some(obj) = self.target.objects.get_mut(&id) {
            let dict = match obj {
                Object::Dictionary(d) => d,
                Object::Stream(s) => &mut s.dict,
                _ => return,
            };
            match value {
                Some(k) => dict.set(dict_key.to_vec(), k),
                None => {
                    dict.remove(dict_key);
                }
            }
        }
    }
}

impl StructureTarget for SplitStructureTarget<'_> {
    fn new_object_id(&mut self) -> ObjectId {
        self.target.new_object_id()
    }

    fn set_object(&mut self, id: ObjectId, object: Object) {
        self.target.set_object(id, object);
    }

    fn set_owner_struct_parents(&mut self, id: ObjectId, key: Option<i64>) {
        self.update_object_key(id, b"StructParents", key);
    }

    fn set_owner_struct_parent(&mut self, id: ObjectId, key: Option<i64>) {
        self.update_object_key(id, b"StructParent", key);
    }

    fn clone_metadata(&mut self, _source_index: usize, object: Object) -> Result<Object> {
        let identities = self
            .identities
            .get_or_insert_with(|| self.retained_objects.clone());
        crate::text_layer::clone_object_graph(
            self.source,
            self.target,
            &object,
            identities,
            (&[], &|_| Ok(None)),
            &|_, _| Ok(()),
        )
    }
}

pub(super) fn split_tags(
    source: &Document,
    target: &mut Document,
    catalog: &mut Dictionary,
    kind: SplitCatalog,
    pages: &mut [SplitOutputPage],
    annotations: &SplitAnnotationMap,
) -> Result<()> {
    let source_catalog = source.catalog()?;
    let source_pages = source.get_pages();
    let safe_tags = matches!(kind, SplitCatalog::Source)
        && pages.len() == source_pages.len()
        && pages
            .iter()
            .zip(source_pages.values())
            .all(|(page, source_id)| {
                let Ok(view) = resolve_page_view(source, *source_id) else {
                    return false;
                };
                page.source_id == *source_id
                    && crate::split_navigation::source_annotation_entries(source, *source_id)
                        .iter()
                        .all(|entry| {
                            source
                                .dereference(entry)
                                .ok()
                                .and_then(|(id, _)| id)
                                .and_then(|id| annotations.get(&id))
                                .is_some_and(|copies| {
                                    copies.iter().any(|(owner, _)| *owner == page.id)
                                })
                        })
                    && [page.crop.x1, page.crop.y1, page.crop.x2, page.crop.y2]
                        == [view.x1, view.y1, view.x2, view.y2]
                    && split_annotation_matrix(page.transform) == [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
            });
    if safe_tags {
        if source_catalog.has(b"StructTreeRoot") {
            let all_source_pages: Vec<ObjectId> = source_pages.values().copied().collect();
            let retained_pages: HashMap<ObjectId, ObjectId> =
                pages.iter().map(|page| (page.source_id, page.id)).collect();
            // Painted streams keep their source identities in both PDF writers.
            let mut retained_objects: HashMap<ObjectId, ObjectId> = source
                .objects
                .iter()
                .filter_map(|(id, object)| {
                    matches!(object, Object::Stream(_)).then_some((*id, *id))
                })
                .collect();
            retained_objects.extend(retained_pages.iter().map(|(&s, &t)| (s, t)));
            retained_objects.extend(
                annotations.iter().filter_map(|(src_id, copies)| {
                    copies.first().map(|(_, copy)| (*src_id, *copy))
                }),
            );
            let struct_sources = [StructureSource {
                source_index: 0,
                document: source,
                all_source_pages: &all_source_pages,
                retained_pages,
                retained_objects,
            }];
            let page_index: HashMap<ObjectId, usize> = pages
                .iter()
                .enumerate()
                .map(|(index, page)| (page.id, index))
                .collect();
            let mut split_target = SplitStructureTarget {
                source,
                target,
                pages,
                page_index,
                retained_objects: &struct_sources[0].retained_objects,
                identities: None,
            };
            let mut decode_stream =
                |_source_index: usize, stream_id: ObjectId, max_bytes: usize| -> Result<Vec<u8>> {
                    let stream = source.get_object(stream_id)?.as_stream()?;
                    Ok(crate::load_policy::decompressed_stream_with_limit(
                        stream, max_bytes,
                    )?)
                };
            let rebuilt =
                rebuild_structure_tree(&struct_sources, &mut split_target, &mut decode_stream)?;
            if let Some(root_id) = rebuilt.struct_tree_root {
                catalog.set("StructTreeRoot", root_id);
                if let Some(mark_info) = rebuilt.mark_info {
                    catalog.set("MarkInfo", mark_info);
                } else {
                    catalog.remove(b"MarkInfo");
                }
            } else {
                catalog.remove(b"StructTreeRoot");
                catalog.remove(b"MarkInfo");
                println!("{}", serde_json::json!({"accessibilityTagsRemoved": true}));
            }
        }
    } else {
        catalog.remove(b"StructTreeRoot");
        catalog.remove(b"MarkInfo");
        for page in pages.iter_mut() {
            page.page.remove(b"StructParents");
        }
        for copies in annotations.values() {
            for (_, id) in copies {
                target.get_dictionary_mut(*id)?.remove(b"StructParent");
            }
        }
        if matches!(kind, SplitCatalog::Source) && source_catalog.has(b"StructTreeRoot") {
            println!("{}", serde_json::json!({"accessibilityTagsRemoved": true}));
        }
    }
    Ok(())
}
