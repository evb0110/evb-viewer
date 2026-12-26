//! Bounded identity, affected-page and confirmed deletion effects after saves.
use super::*;
pub(crate) const MAX_ANNOTATION_IDENTITY_BINDINGS: usize = 4_096;
pub(crate) const MAX_ANNOTATION_IDENTITY_REPORT_BYTES: usize = 256 * 1024;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AnnotationDeleteEffects {
    pub(crate) affected_page_indices: Vec<u32>,
    pub(crate) deleted_reply_refs: Vec<String>,
}

/// What a save changed for a parse of the saved file to re-read, or None, as
/// for a page it cannot read, when only a parse of every page is complete.
pub(crate) fn annotation_delete_effects(
    base: &IncrementalDocument,
) -> Result<Option<AnnotationDeleteEffects>> {
    let Ok(located) = &changed_annotation_pages(base) else {
        return Ok(None);
    };
    // Empty or oversized read-back scopes retain the existing whole-parse
    // fallback (the host contract requires at least one affected page index).
    if located.ids.is_empty() || located.ids.len() > MAX_ANNOTATION_IDENTITY_BINDINGS {
        return Ok(None);
    }
    let mut remaining = HashSet::new();
    for page in located.ids.values() {
        let Ok(annotations) = get_page_annots(base, *page) else {
            return Ok(None);
        };
        remaining.extend(
            annotations
                .iter()
                .filter_map(|object| object.as_reference().ok()),
        );
    }
    let prev = base.get_prev_documents();
    let mut removed_any = false;
    for page in located.ids.values() {
        let Ok(prev_annotations) = get_page_annots(prev, *page) else {
            removed_any = true;
            break;
        };
        if prev_annotations
            .iter()
            .filter_map(|object| object.as_reference().ok())
            .any(|id| !remaining.contains(&id))
        {
            removed_any = true;
            break;
        }
    }
    let mut replies = if removed_any {
        AnnotationListing::new_for_pages(prev, Some(located))
            .replies
            .into_values()
            .flatten()
            .filter(|id| !remaining.contains(id))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    replies.sort_unstable();
    replies.dedup();
    if replies.len() > MAX_ANNOTATION_IDENTITY_BINDINGS {
        return Ok(None);
    }
    Ok(Some(AnnotationDeleteEffects {
        affected_page_indices: located.ids.keys().copied().collect(),
        deleted_reply_refs: replies
            .into_iter()
            .map(|id| format!("{} {} R", id.0, id.1))
            .collect(),
    }))
}

/// The pages a parse of the saved file can read differently from the base:
/// each page whose dictionary or annotation list the appended revision
/// rewrites, and each page listing an annotation threaded, through /IRT,
/// /Popup or /Parent, to one the revision writes, rewrites or drops from a
/// list or to one listed on a page already in scope. A parse lists replies
/// under their parent, so a reply reads on its parent's page and a scope must
/// hold the parent of every reply it holds.
fn changed_annotation_pages(base: &IncrementalDocument) -> Result<LocatedPages> {
    let document = base.get_prev_documents();
    let rewritten = |id: ObjectId| base.new_document.objects.contains_key(&id);
    let listing = AnnotationListing::new_for_pages(document, base.located_pages());
    let mut links: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    for id in listing.pages.keys() {
        let Ok(dict) = document.dictionary(*id) else {
            continue;
        };
        for key in [b"IRT".as_slice(), b"Popup", b"Parent"] {
            if let Some(other) =
                annotation_related_ref(dict, key).filter(|other| listing.pages.contains_key(other))
            {
                links.entry(*id).or_default().push(other);
                links.entry(other).or_default().push(*id);
            }
        }
    }
    let mut pages = HashSet::new();
    let mut touched = listing
        .pages
        .keys()
        .copied()
        .filter(|id| rewritten(*id))
        .collect::<Vec<_>>();
    // A written annotation, such as a new reply, threads to the base ones it names.
    for object in base.new_document.objects.values() {
        if let Ok(dict) = object.as_dict() {
            touched.extend(
                [b"IRT".as_slice(), b"Popup", b"Parent"]
                    .into_iter()
                    .filter_map(|key| annotation_related_ref(dict, key))
                    .filter(|id| listing.pages.contains_key(id)),
            );
        }
    }
    let page_numbers = base.page_ids();
    // Each list is compared as it resolves, through every reference to it.
    for page_id in page_numbers.values() {
        let listed = get_page_annots(document, *page_id)?;
        let kept = get_page_annots(base, *page_id)?;
        let annots_changed = listed != kept;
        if rewritten(*page_id) || annots_changed {
            pages.insert(*page_id);
            if annots_changed {
                let kept_refs: HashSet<ObjectId> = kept
                    .iter()
                    .filter_map(|annotation| annotation.as_reference().ok())
                    .collect();
                touched.extend(
                    listed
                        .iter()
                        .filter_map(|annotation| annotation.as_reference().ok())
                        .filter(|id| !kept_refs.contains(id)),
                );
            }
        }
    }
    // A parse of a page lists each of its annotations under its thread's
    // root, so every page a scope holds brings the pages of its annotations'
    // threads, until no page is added.
    let mut thread = HashSet::new();
    let mut scanned = HashSet::new();
    loop {
        while let Some(id) = touched.pop() {
            if thread.insert(id) {
                touched.extend(links.get(&id).into_iter().flatten().copied());
            }
        }
        pages.extend(listing.pages_of(&thread));
        for page_id in pages.iter().filter(|page| !scanned.contains(*page)) {
            touched.extend(
                get_page_annots(document, *page_id)?
                    .iter()
                    .filter_map(|annotation| annotation.as_reference().ok())
                    .filter(|id| !thread.contains(id)),
            );
        }
        scanned.extend(pages.iter().copied());
        if pages.len() > MAX_ANNOTATION_IDENTITY_BINDINGS {
            return Err("The changed pages exceed the report's page limit".into());
        }
        if touched.is_empty() {
            break;
        }
    }
    if let Some(located) = base.located_pages() {
        return Ok(LocatedPages {
            count: located.count,
            ids: located
                .ids
                .iter()
                .filter(|(_, page_id)| pages.contains(*page_id))
                .map(|(index, page_id)| (*index, *page_id))
                .collect(),
        });
    }
    let indexes = page_numbers
        .into_iter()
        .filter(|(_, page_id)| pages.contains(page_id))
        .map(|(number, _)| number.saturating_sub(1))
        .collect();
    LocatedPages::resolve(document, &indexes)
}

pub(crate) fn serialize_native_save_report(
    bindings: &[AnnotationIdentityBinding],
    effects: Option<&AnnotationDeleteEffects>,
) -> Result<Vec<u8>> {
    let Some(effects) = effects else {
        return serialize_annotation_identity_bindings_report(bindings);
    };
    validate_annotation_identity_bindings(bindings)?;
    let bytes = serde_json::to_vec(
        &serde_json::json!({"identityBindings":bindings,"annotationDeleteEffects":effects}),
    )?;
    if bytes.len() > MAX_ANNOTATION_IDENTITY_REPORT_BYTES {
        return serialize_annotation_identity_bindings_report(bindings);
    }
    Ok(bytes)
}

#[cfg(test)]
pub(crate) fn write_annotation_identity_bindings_report(
    path: &Path,
    bindings: &[AnnotationIdentityBinding],
) -> Result<()> {
    let bytes = serialize_annotation_identity_bindings_report(bindings)?;
    fs::write(path, bytes)?;
    Ok(())
}

pub(crate) fn serialize_annotation_identity_bindings_report(
    bindings: &[AnnotationIdentityBinding],
) -> Result<Vec<u8>> {
    validate_annotation_identity_bindings(bindings)?;
    let bytes = serde_json::to_vec(bindings)?;
    if bytes.len() > MAX_ANNOTATION_IDENTITY_REPORT_BYTES {
        return Err("Native annotation identity binding report is too large".into());
    }
    Ok(bytes)
}

pub(crate) fn validate_annotation_identity_bindings(
    bindings: &[AnnotationIdentityBinding],
) -> Result<()> {
    if bindings.len() > MAX_ANNOTATION_IDENTITY_BINDINGS {
        return Err("Native annotation identity binding report exceeds its item limit".into());
    }
    let mut annotation_ids = HashSet::new();
    let mut pdf_refs = HashSet::new();
    for binding in bindings {
        if binding.annotation_id.trim().is_empty()
            || binding.annotation_id.len() > 2_048
            || !annotation_ids.insert(binding.annotation_id.as_str())
            || !pdf_refs.insert(binding.pdf_ref.as_str())
        {
            return Err(
                "Native annotation identity binding report contains a duplicate or invalid binding"
                    .into(),
            );
        }
        let mut ref_parts = binding.pdf_ref.split(' ');
        let object_number = ref_parts.next().and_then(|value| value.parse::<u64>().ok());
        let generation_number = ref_parts.next().and_then(|value| value.parse::<u64>().ok());
        if object_number.is_none()
            || object_number == Some(0)
            || generation_number.is_none()
            || ref_parts.next() != Some("R")
            || ref_parts.next().is_some()
        {
            return Err(
                "Native annotation identity binding report contains an invalid PDF reference"
                    .into(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pdf_with_annotated_page(annot_count: usize, with_ap: bool) -> (Vec<u8>, Option<ObjectId>) {
        let mut doc = Document::with_version("1.7");
        let (pages_id, page_id) = (doc.new_object_id(), doc.new_object_id());
        let ap_id = with_ap.then(|| {
            doc.add_object(Object::Stream(Stream::new(
                dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 20.into(), 20.into()] },
                b"0 0 20 20 re f".to_vec(),
            )))
        });
        let annots = (0..annot_count)
            .map(|i| {
                let mut a = dictionary! {
                    "Type" => "Annot", "Subtype" => "Text", "P" => page_id,
                    "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
                    "Contents" => Object::string_literal(format!("note-{i}")),
                    "NM" => Object::string_literal(format!("nm-{i}")),
                };
                if let Some(ap) = ap_id {
                    a.set("AP", dictionary! { "N" => ap });
                }
                Object::Reference(doc.add_object(a))
            })
            .collect::<Vec<_>>();
        doc.objects.insert(
            page_id,
            dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Annots" => annots }.into(),
        );
        doc.objects.insert(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 }.into(),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        (bytes, ap_id)
    }

    #[test]
    fn geometry_mutation_skips_deep_annotation_ap_subgraphs() {
        let (bytes, ap_id) = pdf_with_annotated_page(400, true);
        let mutations = NativeMutationsFile {
            page_rotations: vec![PageRotationMutation {
                page_index: 0,
                angle: 90,
            }],
            ..NativeMutationsFile::default()
        };
        let (_, mut inc) =
            SourcePdf::open_mutation_append_base(bytes.as_slice(), bytes.len() as u64, &mutations)
                .unwrap();
        assert!(!inc.previous_document.objects.contains_key(&ap_id.unwrap()));
        let mut bindings = Vec::new();
        apply_native_mutations_with_bindings(
            &mut inc,
            &mutations,
            "D:20261226000000Z",
            &mut bindings,
        )
        .unwrap();
        let effects = annotation_delete_effects(&inc).unwrap().unwrap();
        assert_eq!(effects.affected_page_indices, vec![0]);
        assert!(effects.deleted_reply_refs.is_empty());
    }

    #[test]
    fn annotation_delete_effects_reports_deleted_reply() {
        let mut doc = Document::with_version("1.7");
        let (pages_id, page_id) = (doc.new_object_id(), doc.new_object_id());
        let root_id = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "P" => page_id,
            "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
            "Contents" => Object::string_literal("root"), "NM" => Object::string_literal("root-nm"),
        });
        let reply_id = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "P" => page_id, "IRT" => root_id, "RT" => "R",
            "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
            "Contents" => Object::string_literal("reply"), "NM" => Object::string_literal("reply-nm"),
        });
        doc.objects.insert(
            page_id,
            dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Annots" => vec![root_id.into(), reply_id.into()] }.into(),
        );
        doc.objects.insert(
            pages_id,
            dictionary! { "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1 }.into(),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let delete_mut = NativeMutationsFile {
            deletes: vec![AnnotationDelete {
                page_index: 0,
                object_number: Some(root_id.0),
                generation_number: Some(root_id.1),
                stable_key: None,
                created_at: None,
            }],
            ..NativeMutationsFile::default()
        };
        let (_, mut inc) =
            SourcePdf::open_mutation_append_base(bytes.as_slice(), bytes.len() as u64, &delete_mut)
                .unwrap();
        let mut bindings = Vec::new();
        apply_native_mutations_with_bindings(
            &mut inc,
            &delete_mut,
            "D:20261226000000Z",
            &mut bindings,
        )
        .unwrap();
        let effects = annotation_delete_effects(&inc).unwrap().unwrap();
        assert_eq!(effects.affected_page_indices, vec![0]);
        assert_eq!(
            effects.deleted_reply_refs,
            vec![format!("{} {} R", reply_id.0, reply_id.1)]
        );
    }

    #[test]
    fn mixed_rotation_and_bookmarks_preserves_modern_string_named_dest() {
        let mut doc = Document::with_version("1.7");
        let (pages_id, p1, p2) = (
            doc.new_object_id(),
            doc.new_object_id(),
            doc.new_object_id(),
        );
        let dest_str_id = doc.add_object(Object::string_literal("chapter"));
        let link_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "P" => p1,
            "Rect" => vec![10.into(), 10.into(), 80.into(), 30.into()],
            "Dest" => dest_str_id,
        });
        doc.objects.insert(
            p1,
            dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Annots" => vec![link_id.into()],
            }
            .into(),
        );
        doc.objects.insert(
            p2,
            dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            }
            .into(),
        );
        doc.objects.insert(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1.into(), p2.into()],
                "Count" => 2,
            }
            .into(),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "Dests" => dictionary! {
                "chapter" => vec![p1.into(), Object::Name(b"Fit".to_vec())],
            },
            "Names" => dictionary! {
                "Dests" => dictionary! {
                    "Names" => vec![
                        dest_str_id.into(),
                        vec![p2.into(), Object::Name(b"Fit".to_vec())].into(),
                    ],
                },
            },
        });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let mutations = NativeMutationsFile {
            page_rotations: vec![PageRotationMutation {
                page_index: 0,
                angle: 90,
            }],
            bookmarks: Some(BookmarksMutation {
                total_pages: 2,
                untitled_label: "Untitled".to_string(),
                items: vec![BookmarkEntry {
                    title: "Chapter".to_string(),
                    page_index: None,
                    page_y_ratio: None,
                    named_dest: Some("chapter".to_string()),
                    original_destination: None,
                    original_action: None,
                    original_named_dest: None,
                    bold: false,
                    italic: false,
                    color: None,
                    items: Vec::new(),
                }
                .into()],
            }),
            ..NativeMutationsFile::default()
        };

        let mut full_source =
            SourcePdf::open_append_base(bytes.as_slice(), bytes.len() as u64).unwrap();
        let mut full_inc = full_source.take_append_base().unwrap();
        let mut full_bindings = Vec::new();
        apply_native_mutations_with_bindings(
            &mut full_inc,
            &mutations,
            "D:20261226000000Z",
            &mut full_bindings,
        )
        .unwrap();
        let full_revision = appended_revision_bytes(&mut full_inc).unwrap();

        let (_, mut inc) =
            SourcePdf::open_mutation_append_base(bytes.as_slice(), bytes.len() as u64, &mutations)
                .unwrap();
        let mut bindings = Vec::new();
        apply_native_mutations_with_bindings(
            &mut inc,
            &mutations,
            "D:20261226000000Z",
            &mut bindings,
        )
        .unwrap();
        let revision = appended_revision_bytes(&mut inc).unwrap();
        let mut full_saved = bytes.clone();
        full_saved.extend_from_slice(&full_revision);
        let mut saved = bytes;
        saved.extend_from_slice(&revision);
        crate::pdf_writer::assert_pdf_eq(&saved, &full_saved);

        let reopened = Document::load_mem(&saved).unwrap();
        let outlines_id = reopened
            .catalog()
            .unwrap()
            .get(b"Outlines")
            .unwrap()
            .as_reference()
            .unwrap();
        let first_id = reopened
            .get_dictionary(outlines_id)
            .unwrap()
            .get(b"First")
            .unwrap()
            .as_reference()
            .unwrap();
        let raw_dest = reopened
            .get_dictionary(first_id)
            .unwrap()
            .get(b"Dest")
            .unwrap();
        assert!(
            matches!(raw_dest, Object::String(bytes, _) if bytes == b"chapter"),
            "expected string /Dest (chapter), got {raw_dest:?}"
        );
        let modern_dest =
            crate::catalog::find_name_tree_dest(&reopened, reopened.catalog().unwrap(), b"chapter")
                .unwrap()
                .as_array()
                .unwrap();
        assert_eq!(modern_dest[0].as_reference().unwrap(), p2);
        assert_eq!(resolve_page_rotation(&reopened, p1).unwrap(), 90);
    }
}
