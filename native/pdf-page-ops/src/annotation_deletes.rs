//! Annotation ownership and the shared deletion writer.
use super::*;
use crate::annotation_parse::protect_inline_ancestors;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PopupOwner {
    Indirect {
        listed_id: ObjectId,
        canonical_id: ObjectId,
        page_id: ObjectId,
    },
    Inline {
        page_id: ObjectId,
        slot_index: usize,
    },
}

/// Resolves an annotation's `/Popup` indirect reference to its canonical target
/// object ID while tolerating an unloaded popup object (for inline owners) and
/// treating `null` as absent.
fn resolve_popup_ref_canonical(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> Option<ObjectId> {
    let raw_id = annotation_related_ref(dict, b"Popup")?;
    if raw_id.0 == 0 {
        return None;
    }
    let mut current = raw_id;
    for _ in 0..128 {
        match document.stored_object(current) {
            Some(Object::Null) => return None,
            Some(Object::Reference(next_id)) => {
                if next_id.0 == 0 {
                    return None;
                }
                current = *next_id;
            }
            Some(_) | None => return Some(current),
        }
    }
    None
}

/// The annotations the pages list, as the parse and Undo admit them: the pages
/// listing each, the ordinary `/RT /R` replies answering each one, group and
/// relationship metadata, and document-wide inbound `/Popup` owners. Only pages
/// of the catalog page tree, or of `located` within it, own annotations: a
/// /Page dictionary reachable some other way is outside the document.
#[derive(Default)]
pub(crate) struct AnnotationListing {
    incomplete_threads: bool,
    inline_ancestors: HashSet<ObjectId>,
    pub(crate) pages: HashMap<ObjectId, Vec<ObjectId>>,
    pub(crate) listed_by_canonical: HashMap<ObjectId, Vec<ObjectId>>,
    pub(crate) canonical_listed: HashSet<ObjectId>,
    pub(crate) replies: HashMap<ObjectId, Vec<ObjectId>>,
    pub(crate) group_primaries: HashSet<ObjectId>,
    pub(crate) relationships: HashMap<ObjectId, crate::annotation_parse::AnnotationRelationship>,
    pub(crate) popup_owners: HashMap<ObjectId, Vec<PopupOwner>>,
}

impl AnnotationListing {
    pub(crate) fn new(document: &impl PdfObjectSource) -> Self {
        Self::new_for_pages(document, document.located_pages())
    }

    pub(crate) fn new_for_pages(
        document: &impl PdfObjectSource,
        located: Option<&LocatedPages>,
    ) -> Self {
        let owner_pages: Vec<ObjectId> = match located {
            Some(pages) => pages.ids.values().copied().collect(),
            None => document.page_ids().into_values().collect(),
        };
        let mut listing = Self::default();
        let mut seen_pages = HashSet::new();
        let mut listed_order = Vec::new();
        for page in owner_pages {
            if !seen_pages.insert(page) {
                continue;
            }
            let Ok(dict) = document.dictionary(page) else {
                listing.incomplete_threads = true;
                continue;
            };
            let is_page = dict
                .get(b"Type")
                .ok()
                .and_then(|value| document.resolved(value).ok())
                .and_then(|value| value.as_name().ok())
                == Some(b"Page");
            if !is_page {
                continue;
            }
            let Ok(annots) = page_annotation_array(document, dict) else {
                listing.incomplete_threads = true;
                continue;
            };
            listing.incomplete_threads |=
                annots.len() > crate::annotation_parse::MAX_PAGE_ANNOTATIONS;
            for (slot_index, item) in annots.iter().enumerate() {
                match item {
                    Object::Reference(listed_id) if listed_id.0 > 0 => {
                        let page_list = listing.pages.entry(*listed_id).or_default();
                        if page_list.is_empty() {
                            listed_order.push(*listed_id);
                        }
                        if !page_list.contains(&page) {
                            page_list.push(page);
                        }
                        let canonical_id =
                            crate::annotation_parse::canonical_indirect_id(document, *listed_id)
                                .unwrap_or(*listed_id);
                        listing.canonical_listed.insert(canonical_id);
                        let aliases = listing.listed_by_canonical.entry(canonical_id).or_default();
                        if !aliases.contains(listed_id) {
                            aliases.push(*listed_id);
                        }
                        if let Ok(annot_dict) = document.dictionary(*listed_id) {
                            if let Some(popup_id) =
                                resolve_popup_ref_canonical(document, annot_dict)
                            {
                                let owners = listing.popup_owners.entry(popup_id).or_default();
                                let owner = PopupOwner::Indirect {
                                    listed_id: *listed_id,
                                    canonical_id,
                                    page_id: page,
                                };
                                if !owners.contains(&owner) {
                                    owners.push(owner);
                                }
                            }
                        }
                    }
                    Object::Dictionary(inline_dict) => {
                        let ancestors = &mut listing.inline_ancestors;
                        listing.incomplete_threads |=
                            !protect_inline_ancestors(document, inline_dict, ancestors);
                        if let Some(popup_id) = resolve_popup_ref_canonical(document, inline_dict) {
                            let owners = listing.popup_owners.entry(popup_id).or_default();
                            let owner = PopupOwner::Inline {
                                page_id: page,
                                slot_index,
                            };
                            if !owners.contains(&owner) {
                                owners.push(owner);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        listing.incomplete_threads |= !listing
            .inline_ancestors
            .is_subset(&listing.canonical_listed);
        let mut seen_rel = HashSet::new();
        for listed_id in listed_order {
            let canonical_id = crate::annotation_parse::canonical_indirect_id(document, listed_id)
                .unwrap_or(listed_id);
            if !seen_rel.insert(canonical_id) {
                continue;
            }
            let Ok(dict) = document.dictionary(listed_id) else {
                listing.incomplete_threads = true;
                continue;
            };
            if annotation_subtype_name(document, dict).eq_ignore_ascii_case("Popup") {
                continue;
            }
            let relationship =
                match crate::annotation_parse::classify_annotation_relationship(document, dict) {
                    Ok(Some(relationship)) => relationship,
                    Ok(None) => continue,
                    Err(_) => {
                        listing.incomplete_threads = true;
                        continue;
                    }
                };
            match &relationship {
                crate::annotation_parse::AnnotationRelationship::Reply(parent_id) => {
                    let children = listing.replies.entry(*parent_id).or_default();
                    if !children.contains(&listed_id) {
                        children.push(listed_id);
                    }
                }
                crate::annotation_parse::AnnotationRelationship::Group(primary_id) => {
                    listing.group_primaries.insert(*primary_id);
                }
                crate::annotation_parse::AnnotationRelationship::Unsupported { .. } => {}
            }
            listing.relationships.insert(canonical_id, relationship);
        }
        listing
    }

    /// Every page whose /Annots lists one of `refs`.
    pub(crate) fn pages_of(&self, refs: &HashSet<ObjectId>) -> HashSet<ObjectId> {
        refs.iter()
            .filter_map(|id| self.pages.get(id))
            .flatten()
            .copied()
            .collect()
    }

    /// Rejects annotations restricted by PDF flags or by `/RT /Group`,
    /// `/IRT` cycles, unsupported relationships, or unreachable `/IRT` parents.
    pub(crate) fn ensure_annotation_editable(
        &self,
        document: &impl PdfObjectSource,
        object_id: ObjectId,
    ) -> Result<()> {
        ensure_nonzero_annotation_object_id(object_id, "Annotation target")?;
        ensure_annotation_editable_flags(document, object_id)?;
        self.ensure_annotation_relationship_editable(document, object_id)
    }

    /// Rejects annotations participating in `/RT /Group`, `/IRT` cycles,
    /// unsupported relationships, or unreachable `/IRT` parents.
    pub(crate) fn ensure_annotation_relationship_editable(
        &self,
        document: &impl PdfObjectSource,
        object_id: ObjectId,
    ) -> Result<()> {
        ensure_nonzero_annotation_object_id(object_id, "Annotation target")?;
        let canonical_id = crate::annotation_parse::canonical_indirect_id(document, object_id)
            .unwrap_or(object_id);
        if self.group_primaries.contains(&canonical_id) {
            return Err(format!(
                "Annotation {}R{} is the primary of an annotation group",
                object_id.0, object_id.1
            )
            .into());
        }
        let relationship = self.relationships.get(&canonical_id).cloned().or_else(|| {
            document.dictionary(object_id).ok().and_then(|dict| {
                crate::annotation_parse::classify_annotation_relationship(document, dict)
                    .ok()
                    .flatten()
            })
        });
        let Some(relationship) = relationship else {
            return Ok(());
        };
        let mut parent_id = match relationship {
            crate::annotation_parse::AnnotationRelationship::Reply(parent_id) => parent_id,
            crate::annotation_parse::AnnotationRelationship::Group(_) => {
                return Err(format!(
                    "Annotation {}R{} belongs to an annotation group",
                    object_id.0, object_id.1
                )
                .into());
            }
            crate::annotation_parse::AnnotationRelationship::Unsupported { reason, .. } => {
                return Err(format!(
                    "Annotation {}R{} has an unsupported relationship: {reason}",
                    object_id.0, object_id.1
                )
                .into());
            }
        };
        let mut visited = HashSet::from([canonical_id]);
        loop {
            if !visited.insert(parent_id) {
                return Err(format!(
                    "Annotation {}R{} is part of an /IRT cycle",
                    object_id.0, object_id.1
                )
                .into());
            }
            if self.group_primaries.contains(&parent_id) {
                return Err(format!(
                    "Annotation {}R{} replies to an annotation group",
                    object_id.0, object_id.1
                )
                .into());
            }
            if !self.canonical_listed.contains(&parent_id) {
                return Err(format!(
                    "Annotation {}R{} has an unreachable /IRT parent",
                    object_id.0, object_id.1
                )
                .into());
            }
            match self.relationships.get(&parent_id) {
                None => return Ok(()),
                Some(crate::annotation_parse::AnnotationRelationship::Reply(next_parent)) => {
                    parent_id = *next_parent;
                }
                Some(crate::annotation_parse::AnnotationRelationship::Group(_)) => {
                    return Err(format!(
                        "Annotation {}R{} replies to an annotation group",
                        object_id.0, object_id.1
                    )
                    .into());
                }
                Some(crate::annotation_parse::AnnotationRelationship::Unsupported {
                    reason,
                    ..
                }) => {
                    return Err(format!(
                        "Annotation {}R{} replies to an unsupported relationship: {reason}",
                        object_id.0, object_id.1
                    )
                    .into());
                }
            }
        }
    }
}

/// Accumulated non-popup annotations to delete and candidate popups to resolve
/// against document-wide inbound ownership once the full delete batch is known.
#[derive(Default)]
pub(crate) struct DeleteBatch {
    pub(crate) annotation_refs: HashSet<ObjectId>,
    pub(crate) deleted_canonical_ids: HashSet<ObjectId>,
    pub(crate) popup_candidates: HashSet<ObjectId>,
    pub(crate) popup_alias_refs: HashMap<ObjectId, Vec<ObjectId>>,
}

pub(crate) struct FinalizedDeleteBatch {
    pub(crate) refs_to_delete: HashSet<ObjectId>,
    pub(crate) popup_parent_updates: Vec<(ObjectId, Option<ObjectId>)>,
}

impl FinalizedDeleteBatch {
    pub(crate) fn apply_popup_updates(&self, document: &mut impl PdfObjectStore) -> Result<bool> {
        let mut modified = false;
        for &(popup_id, new_parent) in &self.popup_parent_updates {
            if let Ok(popup_dict) = document.dictionary_mut(popup_id) {
                match new_parent {
                    Some(parent_id) => popup_dict.set("Parent", Object::Reference(parent_id)),
                    None => {
                        popup_dict.remove(b"Parent");
                    }
                }
                modified = true;
            }
        }
        Ok(modified)
    }
}

pub(crate) fn collect_annotation_delete_batch(
    document: &impl PdfObjectSource,
    listing: &AnnotationListing,
    target_id: ObjectId,
    batch: &mut DeleteBatch,
) -> Result<()> {
    ensure_nonzero_annotation_object_id(target_id, "Annotation delete target")?;
    let Ok(target_dict) = document.dictionary(target_id) else {
        return Err(format!(
            "Annotation delete target {}R{} was not found",
            target_id.0, target_id.1
        )
        .into());
    };
    let target_subtype = annotation_subtype(target_dict);
    let logical_root_id = if target_subtype == "popup" {
        let parent_id = annotation_related_ref(target_dict, b"Parent").ok_or_else(|| {
            format!(
                "Popup delete target {}R{} is missing its Parent reference",
                target_id.0, target_id.1
            )
        })?;
        ensure_nonzero_annotation_object_id(parent_id, "Popup delete target parent")?;
        let parent_dict = document.dictionary(parent_id)?;
        let parent_subtype = annotation_subtype_name(document, parent_dict);
        if crate::annotation_parse::parsed_annotation_subtype(&parent_subtype).is_empty() {
            return Err(format!(
                "Annotation delete target {}R{} references unsupported subtype /{parent_subtype}",
                target_id.0, target_id.1
            )
            .into());
        }
        listing.ensure_annotation_editable(document, parent_id)?;
        let popup_canonical = crate::annotation_parse::canonical_indirect_id(document, target_id)
            .unwrap_or(target_id);
        batch.popup_candidates.insert(popup_canonical);
        if target_id != popup_canonical {
            let aliases = batch.popup_alias_refs.entry(popup_canonical).or_default();
            if !aliases.contains(&target_id) {
                aliases.push(target_id);
            }
        }
        parent_id
    } else {
        let subtype = annotation_subtype_name(document, target_dict);
        if crate::annotation_parse::parsed_annotation_subtype(&subtype).is_empty() {
            return Err(format!(
                "Annotation delete target {}R{} has unsupported subtype /{subtype}",
                target_id.0, target_id.1
            )
            .into());
        }
        listing.ensure_annotation_editable(document, target_id)?;
        target_id
    };

    let mut seen_canonical = HashSet::new();
    // A reply may target any supported annotation, including a highlight.
    let mut pending = vec![logical_root_id];
    while let Some(object_id) = pending.pop() {
        let canonical_id = crate::annotation_parse::canonical_indirect_id(document, object_id)
            .unwrap_or(object_id);
        if listing.incomplete_threads || listing.inline_ancestors.contains(&canonical_id) {
            return Err("Cannot delete this comment because some replies could not be read".into());
        }
        if !seen_canonical.insert(canonical_id) {
            continue;
        }
        if object_id != logical_root_id {
            if matches!(
                listing.relationships.get(&canonical_id),
                Some(crate::annotation_parse::AnnotationRelationship::Reply(_))
            ) {
                // Hidden review-status replies go with their parent, but a locked
                // reply blocks deleting the whole batch instead of discarding it.
                listing.ensure_annotation_relationship_editable(document, object_id)?;
                let dict = document.dictionary(object_id).map_err(|_| {
                    format!(
                        "Annotation reply {}R{} could not be read for edit checks",
                        object_id.0, object_id.1
                    )
                })?;
                if crate::annotation_parse::annotation_is_locked(document, dict)? {
                    return Err(format!(
                        "Annotation reply {}R{} has edit restrictions",
                        object_id.0, object_id.1
                    )
                    .into());
                }
            } else if let Ok(dict) = document.dictionary(object_id) {
                if annotation_subtype(dict) != "popup" {
                    listing.ensure_annotation_editable(document, object_id)?;
                }
            }
        }
        batch.annotation_refs.insert(object_id);
        batch.annotation_refs.insert(canonical_id);
        if let Some(aliases) = listing.listed_by_canonical.get(&canonical_id) {
            batch.annotation_refs.extend(aliases.iter().copied());
        }
        batch.deleted_canonical_ids.insert(canonical_id);

        let Ok(dict) = document.dictionary(object_id) else {
            continue;
        };
        // Record popup dependencies without traversing their /Parent back into
        // another surviving owner; shared popup ownership is resolved once the
        // complete delete batch has been collected.
        if let Some(raw_popup_id) = annotation_related_ref(dict, b"Popup") {
            if let Some(canonical_popup_id) = resolve_popup_ref_canonical(document, dict) {
                batch.popup_candidates.insert(canonical_popup_id);
                if raw_popup_id != canonical_popup_id {
                    let aliases = batch
                        .popup_alias_refs
                        .entry(canonical_popup_id)
                        .or_default();
                    if !aliases.contains(&raw_popup_id) {
                        aliases.push(raw_popup_id);
                    }
                }
            }
        }
        if let Some(parent_id) = annotation_related_ref(dict, b"Parent") {
            if let Ok(parent_dict) = document.dictionary(parent_id) {
                let parent_subtype = annotation_subtype(parent_dict);
                if parent_subtype == "popup" {
                    let canonical_popup_id =
                        crate::annotation_parse::canonical_indirect_id(document, parent_id)
                            .unwrap_or(parent_id);
                    batch.popup_candidates.insert(canonical_popup_id);
                } else if parent_subtype == "text" || parent_subtype == "freetext" {
                    pending.push(parent_id);
                }
            }
        }
        if let Some(reply_ids) = listing.replies.get(&canonical_id) {
            pending.extend(reply_ids.iter().copied());
        }
    }

    Ok(())
}

/// Evaluates inbound `/Popup` owners across the whole document against the
/// complete delete batch. Unowned popups are removed and freed; shared popups
/// remain listed with a valid surviving `/Parent` (smallest surviving indirect
/// ID when repointing, or `/Parent` removed when only inline owners survive).
pub(crate) fn finalize_delete_batch(
    document: &impl PdfObjectSource,
    listing: &AnnotationListing,
    batch: DeleteBatch,
) -> FinalizedDeleteBatch {
    let mut refs_to_delete = batch.annotation_refs;
    let mut popup_parent_updates = Vec::new();
    let mut popup_candidates = batch.popup_candidates.into_iter().collect::<Vec<_>>();
    popup_candidates.sort_unstable();

    for popup_canonical_id in popup_candidates {
        let mut surviving_indirect: Vec<ObjectId> = Vec::new();
        let mut has_surviving_inline = false;
        if let Some(owners) = listing.popup_owners.get(&popup_canonical_id) {
            for owner in owners {
                match *owner {
                    PopupOwner::Indirect {
                        listed_id,
                        canonical_id,
                        ..
                    } => {
                        if !batch.deleted_canonical_ids.contains(&canonical_id)
                            && !refs_to_delete.contains(&listed_id)
                            && !surviving_indirect.contains(&canonical_id)
                        {
                            surviving_indirect.push(canonical_id);
                        }
                    }
                    PopupOwner::Inline { .. } => {
                        has_surviving_inline = true;
                    }
                }
            }
        }

        if surviving_indirect.is_empty() && !has_surviving_inline {
            refs_to_delete.insert(popup_canonical_id);
            if let Some(listed) = listing.listed_by_canonical.get(&popup_canonical_id) {
                refs_to_delete.extend(listed.iter().copied());
            }
            if let Some(aliases) = batch.popup_alias_refs.get(&popup_canonical_id) {
                refs_to_delete.extend(aliases.iter().copied());
            }
            continue;
        }

        // At least one surviving owner still references this popup: preserve it
        // and keep or repair its /Parent link.
        let current_parent_raw = document
            .dictionary(popup_canonical_id)
            .ok()
            .and_then(|dict| annotation_related_ref(dict, b"Parent"));
        let current_parent_canonical = current_parent_raw.map(|parent_id| {
            crate::annotation_parse::canonical_indirect_id(document, parent_id).unwrap_or(parent_id)
        });
        if let Some(existing_parent) = current_parent_canonical {
            if surviving_indirect.contains(&existing_parent) {
                continue;
            }
        }
        if let Some(next_parent) = surviving_indirect.into_iter().min() {
            popup_parent_updates.push((popup_canonical_id, Some(next_parent)));
        } else if current_parent_raw.is_some() {
            // All surviving owners are inline dictionaries with no indirect ID.
            popup_parent_updates.push((popup_canonical_id, None));
        }
    }

    FinalizedDeleteBatch {
        refs_to_delete,
        popup_parent_updates,
    }
}

/// The page an annotation's optional `/P` names, when the file holds it.
pub(crate) fn annotation_page_id(
    document: &impl PdfObjectSource,
    annotation_id: ObjectId,
) -> Option<ObjectId> {
    let page = document
        .dictionary(annotation_id)
        .ok()?
        .get(b"P")
        .ok()?
        .as_reference()
        .ok()?;
    document.dictionary(page).is_ok().then_some(page)
}

#[cfg(test)]
pub(crate) fn annotation_matches_stable_delete_name(
    document: &impl PdfObjectSource,
    object_id: ObjectId,
    delete: &AnnotationDelete,
) -> Result<bool> {
    Ok(StableDeleteName::new(delete).is_some_and(|requested| {
        stable_delete_note_name(document, object_id).is_some_and(|name| requested.matches(&name))
    }))
}

/// The name a stable-key delete asks for, prepared once for many annotations.
struct StableDeleteName {
    requested: String,
    created_at: Option<u64>,
}

impl StableDeleteName {
    fn new(delete: &AnnotationDelete) -> Option<Self> {
        let stable_key = delete
            .stable_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())?;
        Some(Self {
            requested: replayable_free_text_note_name_from_parts(stable_key, delete.created_at),
            created_at: delete.created_at,
        })
    }

    fn matches(&self, note_name: &str) -> bool {
        text_note_delete_name_matches(note_name, &self.requested, self.created_at)
            || annotation_names_match(note_name, &self.requested, &["evb-freetext:"])
    }
}

/// The name of the text or FreeText note an annotation is, or whose popup it is.
fn stable_delete_note_name(document: &impl PdfObjectSource, object_id: ObjectId) -> Option<String> {
    let dict = document.dictionary(object_id).ok()?;
    let target_dict = if annotation_subtype(dict) == "popup" {
        document
            .dictionary(annotation_related_ref(dict, b"Parent")?)
            .ok()?
    } else {
        dict
    };
    let target_subtype = annotation_subtype(target_dict);
    if target_subtype != "text" && target_subtype != "freetext" {
        return None;
    }
    read_annotation_name(target_dict)
}

fn resolve_annotation_delete_target_refs_from_index(
    index: &PageAnnotationIndex,
    delete: &AnnotationDelete,
) -> Result<Vec<ObjectId>> {
    let matching_refs = index.matching_stable_delete_refs(delete);

    match matching_refs.len() {
        1 => Ok(matching_refs),
        0 => Err("No annotation matched requested stable-key delete target".into()),
        _ => Err("Stable-key delete target matched multiple annotations".into()),
    }
}

pub(crate) fn collect_delete_batch(
    document: &impl PdfObjectSource,
    deletes: &[AnnotationDelete],
    listing: &AnnotationListing,
    located: Option<&LocatedPages>,
) -> Result<DeleteBatch> {
    let page_resolver = PageLookup::new(document, located)?;
    let mut batch = DeleteBatch::default();
    let mut annotation_indexes = HashMap::new();
    for delete in deletes {
        let page_number = mutation_page_number(delete.page_index)?;
        let page_id = page_resolver.page_id(document, page_number)?;
        if let Entry::Vacant(entry) = annotation_indexes.entry(page_id) {
            entry.insert(build_page_annotation_index(document, page_id)?.0);
        }
        let index = annotation_indexes
            .get(&page_id)
            .expect("Annotation-delete pages are indexed before lookup");
        let target_refs = annotation_delete_targets(index, delete)?;
        for target_id in target_refs {
            collect_annotation_delete_batch(document, listing, target_id, &mut batch)?;
        }
    }
    Ok(batch)
}

pub(crate) fn filter_annots_without_refs(
    annots: Vec<Object>,
    refs_to_delete: &HashSet<ObjectId>,
) -> (Vec<Object>, bool) {
    let mut removed = false;
    let filtered = annots
        .into_iter()
        .filter(|object| {
            let should_remove = object
                .as_reference()
                .ok()
                .is_some_and(|object_id| refs_to_delete.contains(&object_id));
            if should_remove {
                removed = true;
            }
            !should_remove
        })
        .collect();
    (filtered, removed)
}

/// Removes the listed annotations, with their ordinary replies and unowned
/// popups, from every page that lists them, repairs shared popups, then drops
/// the unowned objects.
pub(crate) fn delete_annotations(
    document: &mut impl PdfObjectStore,
    deletes: &[AnnotationDelete],
) -> Result<()> {
    if deletes.is_empty() {
        return Ok(());
    }

    let listing = AnnotationListing::new(document);
    let batch = collect_delete_batch(document, deletes, &listing, document.located_pages())?;
    let finalized = finalize_delete_batch(document, &listing, batch);
    let mut removed_any = false;
    for page_id in listing.pages_of(&finalized.refs_to_delete) {
        let annots = get_page_annots(document, page_id)?;
        let (filtered_annots, removed) =
            filter_annots_without_refs(annots, &finalized.refs_to_delete);
        if !removed {
            continue;
        }
        document
            .dictionary_mut(page_id)?
            .set("Annots", Object::Array(filtered_annots));
        removed_any = true;
    }

    if !removed_any {
        return Err("No requested annotation delete target was referenced from page Annots".into());
    }
    finalized.apply_popup_updates(document)?;
    for object_id in finalized.refs_to_delete {
        document.delete_object(object_id);
    }
    Ok(())
}

pub(crate) fn annotation_delete_targets(
    index: &PageAnnotationIndex,
    delete: &AnnotationDelete,
) -> Result<Vec<ObjectId>> {
    match (delete.object_number, delete.generation_number) {
        (Some(number), Some(generation)) => {
            ensure_nonzero_annotation_object_id((number, generation), "Annotation delete target")?;
            Ok(vec![(number, generation)])
        }
        (Some(0), None) => {
            Err("Annotation delete target must have a positive PDF object number".into())
        }
        (Some(_), None) | (None, Some(_)) => Err(
            "Annotation delete target must provide both objectNumber and generationNumber".into(),
        ),
        (None, None) => resolve_annotation_delete_target_refs_from_index(index, delete),
    }
}

pub(crate) fn validate_annotation_delete_document_postconditions(
    document: &impl PdfObjectSource,
    deletes: &[AnnotationDelete],
) -> Result<()> {
    if deletes.is_empty() {
        return Ok(());
    }

    let pages = PageLookup::new(document, document.located_pages())?;
    let mut refs_to_delete = HashSet::new();
    let mut touched_page_ids = HashSet::new();
    for delete in deletes {
        let page_number = delete
            .page_index
            .checked_add(1)
            .ok_or("Invalid annotation delete page index")?;
        let page_id = pages.page_id(document, page_number)?;
        touched_page_ids.insert(page_id);
        if let (Some(object_number), Some(generation_number)) =
            (delete.object_number, delete.generation_number)
        {
            refs_to_delete.insert((object_number, generation_number));
        }
    }
    for object_id in &refs_to_delete {
        if let Some(page_id) = annotation_page_id(document, *object_id) {
            touched_page_ids.insert(page_id);
        }
    }

    // Each survivor's note name is read once and each delete's requested
    // name prepared once; resolving both for every pair made a 256-delete
    // batch over 10,000 surviving annotations take 0.7-1.5 s.
    let stable_names = deletes
        .iter()
        .filter_map(StableDeleteName::new)
        .collect::<Vec<_>>();
    let post_listing = std::cell::OnceCell::new();
    let is_retained_shared_popup = |object_id: ObjectId| -> bool {
        let Ok(dict) = document.dictionary(object_id) else {
            return false;
        };
        if annotation_subtype(dict) != "popup" {
            return false;
        }
        if let Some(parent_id) = annotation_related_ref(dict, b"Parent") {
            if document.dictionary(parent_id).is_err() {
                return false;
            }
        }
        let canonical_popup = crate::annotation_parse::canonical_indirect_id(document, object_id)
            .unwrap_or(object_id);
        let listing = post_listing.get_or_init(|| AnnotationListing::new(document));
        listing
            .popup_owners
            .get(&canonical_popup)
            .is_some_and(|owners| !owners.is_empty())
    };
    let mut validate_page = |page_id| {
        for object in get_page_annots(document, page_id)? {
            if let Ok(object_id) = object.as_reference() {
                if refs_to_delete.contains(&object_id) && !is_retained_shared_popup(object_id) {
                    return Err("Deleted annotation is still referenced from page Annots".into());
                }
                let matches_stable_delete = !stable_names.is_empty()
                    && stable_delete_note_name(document, object_id).is_some_and(|name| {
                        stable_names.iter().any(|delete| delete.matches(&name))
                    });
                if matches_stable_delete {
                    return Err(
                        "Stable-key deleted annotation is still referenced from page Annots".into(),
                    );
                }
            }
        }
        Ok(())
    };

    if let Some(located) = document.located_pages() {
        for page_id in located.ids.values() {
            validate_page(*page_id)?;
        }
    } else if crate::postconditions::FULL_POSTCONDITION_AUDIT {
        PageTreeResolver::new(document)?.for_each_page_id(document, &mut validate_page)?;
    } else {
        for page_id in touched_page_ids {
            validate_page(page_id)?;
        }
    }
    Ok(())
}
