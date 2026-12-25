//! Source-side structure tree and ParentTree subsetting/merging across split, extract, merge, and insert.
use super::*;
use crate::catalog::CATALOG_WALK_DEPTH_LIMIT;
use std::collections::{BTreeSet, VecDeque};

const MAX_STRUCTURE_STREAM_DECODE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SPARSE_CORROBORATED_MCID: usize = 10_000;
/// A tagged book has one structure element per paragraph, cell or span, so its tree is far larger
/// than the other catalog trees. Its objects are already in memory and each is visited once. This
/// ceiling only stops hostile files.
const STRUCTURE_WALK_NODE_LIMIT: usize = 2_000_000;

struct StructureWalkState {
    visited: HashSet<ObjectId>,
    nodes: usize,
    limit: usize,
}

impl StructureWalkState {
    fn new(limit: usize) -> Self {
        Self {
            visited: HashSet::new(),
            nodes: 0,
            limit,
        }
    }

    fn enter(&mut self, object: &Object) -> bool {
        if self.exhausted() {
            return false;
        }
        if let Ok(object_id) = object.as_reference() {
            if !self.visited.insert(object_id) {
                return false;
            }
        }
        self.nodes += 1;
        true
    }

    fn exhausted(&self) -> bool {
        self.nodes >= self.limit
    }
}

pub(crate) struct StructureSource<'a> {
    pub(crate) source_index: usize,
    pub(crate) document: &'a Document,
    pub(crate) all_source_pages: &'a [ObjectId],
    pub(crate) retained_pages: HashMap<ObjectId, ObjectId>,
    pub(crate) retained_objects: HashMap<ObjectId, ObjectId>,
}

pub(crate) trait StructureTarget {
    fn new_object_id(&mut self) -> ObjectId;
    fn set_object(&mut self, id: ObjectId, object: Object);
    fn set_owner_struct_parents(&mut self, id: ObjectId, key: Option<i64>);
    fn set_owner_struct_parent(&mut self, id: ObjectId, key: Option<i64>);
    fn clone_metadata(&mut self, source_index: usize, object: Object) -> Result<Object>;
}

pub(crate) struct RebuiltStructure {
    pub(crate) struct_tree_root: Option<ObjectId>,
    pub(crate) mark_info: Option<Dictionary>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Owner {
    Page(ObjectId),
    Stream(ObjectId),
    Object(ObjectId),
}

struct OwnerEntry {
    pages: BTreeSet<ObjectId>,
    source_key: i64,
}

enum ParentEntry {
    Slots(Vec<Option<ObjectId>>),
    ObjectParent(ObjectId),
}

struct Ownership {
    owners: BTreeMap<Owner, OwnerEntry>,
    parent: BTreeMap<i64, ParentEntry>,
    marks: HashMap<(ObjectId, usize), Vec<Owner>>,
    form_pages: HashMap<ObjectId, BTreeSet<ObjectId>>,
    page_content_streams: HashMap<ObjectId, BTreeSet<ObjectId>>,
    annot_pages: HashMap<ObjectId, BTreeSet<ObjectId>>,
    retained_with_struct_parents: BTreeSet<ObjectId>,
    retained_with_struct_parent: BTreeSet<ObjectId>,
    exhausted: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExplicitPg {
    Absent,
    Retained(ObjectId),
    Removed,
}

enum PlannedKid {
    Elem(ObjectId),
    BareMcid {
        mcid: usize,
        page: ObjectId,
    },
    Mcr {
        mcid: usize,
        page: Option<ObjectId>,
        stm: Option<ObjectId>,
        stm_own: Option<ObjectId>,
    },
    Objr {
        obj: ObjectId,
        page: Option<ObjectId>,
    },
}

struct PlannedElem {
    dict: Dictionary,
    explicit_retained_pg: Option<ObjectId>,
    kids: Vec<PlannedKid>,
    original_k_was_array: bool,
}

struct SourcePlan<'a> {
    source_index: usize,
    root_k_was_array: bool,
    top_level_kids: Vec<ObjectId>,
    elems: HashMap<ObjectId, PlannedElem>,
    elem_order: Vec<ObjectId>,
    surviving_slots: BTreeMap<Owner, (i64, usize, BTreeMap<usize, ObjectId>)>,
    surviving_objects: BTreeMap<Owner, (i64, ObjectId)>,
    id_tree_entries: Vec<(Vec<u8>, ObjectId)>,
    role_map: Dictionary,
    class_map: Dictionary,
    namespaces: Vec<Object>,
    mark_info: Option<Dictionary>,
    had_parent_tree: bool,
    retained_pages: &'a HashMap<ObjectId, ObjectId>,
    retained_objects: &'a HashMap<ObjectId, ObjectId>,
}

fn resolve_chain<'a>(
    document: &'a Document,
    mut object: &'a Object,
) -> Option<(Option<ObjectId>, &'a Object)> {
    let Object::Reference(first_id) = object else {
        return Some((None, object));
    };
    let next = document.objects.get(first_id)?;
    if !matches!(next, Object::Reference(_)) {
        return Some((Some(*first_id), next));
    }
    let mut current_id = Some(*first_id);
    let mut seen = HashSet::new();
    seen.insert(*first_id);
    object = next;
    let mut depth = 1usize;
    while let Object::Reference(id) = object {
        if depth >= CATALOG_WALK_DEPTH_LIMIT || !seen.insert(*id) {
            return None;
        }
        let next = document.objects.get(id)?;
        current_id = Some(*id);
        object = next;
        depth += 1;
    }
    Some((current_id, object))
}

fn resolve_i64(document: &Document, object: &Object) -> Option<i64> {
    resolve_chain(document, object).and_then(|(_, obj)| obj.as_i64().ok())
}

fn resolve_name<'a>(document: &'a Document, object: &'a Object) -> Option<&'a [u8]> {
    resolve_chain(document, object).and_then(|(_, obj)| obj.as_name().ok())
}

fn dict_of(object: &Object) -> Option<&Dictionary> {
    match object {
        Object::Dictionary(dict) => Some(dict),
        Object::Stream(stream) => Some(&stream.dict),
        _ => None,
    }
}

fn read_parent_tree(
    document: &Document,
    root_obj: &Object,
    limit: usize,
) -> (BTreeMap<i64, ParentEntry>, bool) {
    let mut entries = BTreeMap::new();
    let mut state = StructureWalkState::new(limit);
    let mut queue = VecDeque::from([(root_obj, 0usize)]);
    let mut total_slots = 0usize;
    while let Some((node_obj, depth)) = queue.pop_front() {
        if depth > CATALOG_WALK_DEPTH_LIMIT || !state.enter(node_obj) {
            return (entries, true);
        }
        let Some((_, Object::Dictionary(node))) = resolve_chain(document, node_obj) else {
            continue;
        };
        if let Ok(kids_obj) = node.get(b"Kids") {
            if let Some((_, Object::Array(kids))) = resolve_chain(document, kids_obj) {
                for kid in kids {
                    queue.push_back((kid, depth + 1));
                }
            }
        }
        if let Ok(nums_obj) = node.get(b"Nums") {
            let Some((_, Object::Array(nums))) = resolve_chain(document, nums_obj) else {
                continue;
            };
            for pair in nums.chunks_exact(2) {
                let Some(key) = resolve_i64(document, &pair[0]) else {
                    continue;
                };
                if key < 0 {
                    continue;
                }
                if !state.enter(&pair[1]) {
                    return (entries, true);
                }
                let Some((val_id, val_obj)) = resolve_chain(document, &pair[1]) else {
                    continue;
                };
                match val_obj {
                    Object::Array(slots) => {
                        total_slots = total_slots.saturating_add(slots.len());
                        if total_slots > limit {
                            return (entries, true);
                        }
                        let resolved = slots
                            .iter()
                            .map(|slot| {
                                if slot.is_null() {
                                    return None;
                                }
                                resolve_chain(document, slot).and_then(|(id, _)| id)
                            })
                            .collect::<Vec<_>>();
                        entries.insert(key, ParentEntry::Slots(resolved));
                    }
                    _ => {
                        if let Some(elem_id) = val_id {
                            entries.insert(key, ParentEntry::ObjectParent(elem_id));
                        }
                    }
                }
            }
        }
    }
    (entries, state.exhausted())
}

fn read_id_tree(
    document: &Document,
    id_tree_obj: &Object,
    limit: usize,
) -> (Vec<(Vec<u8>, ObjectId)>, bool) {
    let mut out = Vec::new();
    let mut state = StructureWalkState::new(limit);
    let mut queue = VecDeque::from([(id_tree_obj, 0usize)]);
    while let Some((node_obj, depth)) = queue.pop_front() {
        if depth > CATALOG_WALK_DEPTH_LIMIT || !state.enter(node_obj) {
            return (out, true);
        }
        let Some((_, Object::Dictionary(node))) = resolve_chain(document, node_obj) else {
            continue;
        };
        if let Ok(names_obj) = node.get(b"Names") {
            if let Some((_, Object::Array(items))) = resolve_chain(document, names_obj) {
                for pair in items.chunks_exact(2) {
                    let Some((_, Object::String(key_bytes, _))) = resolve_chain(document, &pair[0])
                    else {
                        continue;
                    };
                    let Some((Some(elem_id), _)) = resolve_chain(document, &pair[1]) else {
                        continue;
                    };
                    out.push((key_bytes.clone(), elem_id));
                    if out.len() > limit {
                        return (out, true);
                    }
                }
            }
        }
        if let Ok(kids_obj) = node.get(b"Kids") {
            if let Some((_, Object::Array(kids))) = resolve_chain(document, kids_obj) {
                for kid in kids {
                    queue.push_back((kid, depth + 1));
                }
            }
        }
    }
    (out, state.exhausted())
}

fn record_owner(
    owners: &mut BTreeMap<Owner, OwnerEntry>,
    owner: Owner,
    source_page_id: ObjectId,
    source_key: i64,
) {
    let entry = owners.entry(owner).or_insert_with(|| OwnerEntry {
        pages: BTreeSet::new(),
        source_key,
    });
    entry.pages.insert(source_page_id);
}

/// What a walk has already seen. A dictionary may be written directly in its
/// owner, so it is known by its place in the document and not by an object id.
#[derive(Default)]
struct VisitedResources {
    objects: HashSet<ObjectId>,
    dictionaries: HashSet<*const Dictionary>,
}

#[allow(clippy::too_many_arguments)]
fn walk_resources_for_owners(
    document: &Document,
    resources_obj: &Object,
    source_page_id: ObjectId,
    retained_objects: &HashMap<ObjectId, ObjectId>,
    owners: &mut BTreeMap<Owner, OwnerEntry>,
    form_pages: &mut HashMap<ObjectId, BTreeSet<ObjectId>>,
    retained_with_struct_parents: &mut BTreeSet<ObjectId>,
    retained_with_struct_parent: &mut BTreeSet<ObjectId>,
    visited: &mut VisitedResources,
    budget: &mut usize,
    depth: usize,
) {
    if depth > CATALOG_WALK_DEPTH_LIMIT || *budget == 0 {
        return;
    }
    *budget -= 1;
    let Some((_, Object::Dictionary(resources))) = resolve_chain(document, resources_obj) else {
        return;
    };
    if !visited.dictionaries.insert(resources) {
        return;
    }
    for resource_key in [b"XObject".as_slice(), b"Pattern".as_slice()] {
        let Ok(sub_obj) = resources.get(resource_key) else {
            continue;
        };
        let Some((_, Object::Dictionary(sub_dict))) = resolve_chain(document, sub_obj) else {
            continue;
        };
        if !visited.dictionaries.insert(sub_dict) {
            continue;
        }
        for (_, item_ref) in sub_dict.iter() {
            if *budget == 0 {
                return;
            }
            let Some((Some(item_id), item_obj)) = resolve_chain(document, item_ref) else {
                continue;
            };
            if !visited.objects.insert(item_id) {
                continue;
            }
            let Some(dict) = dict_of(item_obj) else {
                continue;
            };
            form_pages
                .entry(item_id)
                .or_default()
                .insert(source_page_id);
            if let Ok(sp) = dict.get(b"StructParents") {
                if let Some(key) = resolve_i64(document, sp) {
                    record_owner(owners, Owner::Stream(item_id), source_page_id, key);
                }
                if let Some(&target_id) = retained_objects.get(&item_id) {
                    retained_with_struct_parents.insert(target_id);
                }
            }
            if let Ok(sp) = dict.get(b"StructParent") {
                if let Some(key) = resolve_i64(document, sp) {
                    record_owner(owners, Owner::Object(item_id), source_page_id, key);
                }
                if let Some(&target_id) = retained_objects.get(&item_id) {
                    retained_with_struct_parent.insert(target_id);
                }
            }
            if let Ok(nested_resources) = dict.get(b"Resources") {
                walk_resources_for_owners(
                    document,
                    nested_resources,
                    source_page_id,
                    retained_objects,
                    owners,
                    form_pages,
                    retained_with_struct_parents,
                    retained_with_struct_parent,
                    visited,
                    budget,
                    depth + 1,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_ap_streams_for_owners(
    document: &Document,
    ap_entry: &Object,
    source_page_id: ObjectId,
    retained_objects: &HashMap<ObjectId, ObjectId>,
    owners: &mut BTreeMap<Owner, OwnerEntry>,
    form_pages: &mut HashMap<ObjectId, BTreeSet<ObjectId>>,
    retained_with_struct_parents: &mut BTreeSet<ObjectId>,
    retained_with_struct_parent: &mut BTreeSet<ObjectId>,
    visited: &mut VisitedResources,
    budget: &mut usize,
    depth: usize,
) {
    if depth > CATALOG_WALK_DEPTH_LIMIT || *budget == 0 {
        return;
    }
    *budget -= 1;
    let Some((id, obj)) = resolve_chain(document, ap_entry) else {
        return;
    };
    match obj {
        Object::Stream(stream) => {
            if let Some(stream_id) = id {
                if !visited.objects.insert(stream_id) {
                    return;
                }
                form_pages
                    .entry(stream_id)
                    .or_default()
                    .insert(source_page_id);
                if let Ok(sp) = stream.dict.get(b"StructParents") {
                    if let Some(key) = resolve_i64(document, sp) {
                        record_owner(owners, Owner::Stream(stream_id), source_page_id, key);
                    }
                    if let Some(&target_id) = retained_objects.get(&stream_id) {
                        retained_with_struct_parents.insert(target_id);
                    }
                }
                if let Ok(sp) = stream.dict.get(b"StructParent") {
                    if let Some(key) = resolve_i64(document, sp) {
                        record_owner(owners, Owner::Object(stream_id), source_page_id, key);
                    }
                    if let Some(&target_id) = retained_objects.get(&stream_id) {
                        retained_with_struct_parent.insert(target_id);
                    }
                }
                if let Ok(nested_resources) = stream.dict.get(b"Resources") {
                    walk_resources_for_owners(
                        document,
                        nested_resources,
                        source_page_id,
                        retained_objects,
                        owners,
                        form_pages,
                        retained_with_struct_parents,
                        retained_with_struct_parent,
                        visited,
                        budget,
                        depth + 1,
                    );
                }
            }
        }
        Object::Dictionary(states) => {
            for (_, value) in states.iter() {
                walk_ap_streams_for_owners(
                    document,
                    value,
                    source_page_id,
                    retained_objects,
                    owners,
                    form_pages,
                    retained_with_struct_parents,
                    retained_with_struct_parent,
                    visited,
                    budget,
                    depth + 1,
                );
            }
        }
        _ => {}
    }
}

fn build_ownership(
    src: &StructureSource<'_>,
    parent: BTreeMap<i64, ParentEntry>,
    limit: usize,
    tagged: bool,
) -> Ownership {
    let mut owners = BTreeMap::new();
    let mut form_pages: HashMap<ObjectId, BTreeSet<ObjectId>> = HashMap::new();
    let mut page_content_streams: HashMap<ObjectId, BTreeSet<ObjectId>> = HashMap::new();
    let mut annot_pages: HashMap<ObjectId, BTreeSet<ObjectId>> = HashMap::new();
    let mut retained_with_struct_parents = BTreeSet::new();
    let mut retained_with_struct_parent = BTreeSet::new();
    let mut budget = limit;
    let mut visited = VisitedResources::default();

    for &page_id in src.all_source_pages {
        for content_id in src.document.get_page_contents(page_id) {
            page_content_streams
                .entry(content_id)
                .or_default()
                .insert(page_id);
        }
        if let Ok(page_dict) = src.document.get_dictionary(page_id) {
            if let Ok(sp) = page_dict.get(b"StructParents") {
                if let Some(key) = resolve_i64(src.document, sp) {
                    record_owner(&mut owners, Owner::Page(page_id), page_id, key);
                }
                if let Some(&target_page_id) = src.retained_pages.get(&page_id) {
                    retained_with_struct_parents.insert(target_page_id);
                }
            }
        }
        // Only the tags need to know every page that shows a shared object.
        if tagged {
            visited = VisitedResources::default();
        }
        if let Ok(Some(resources)) =
            crate::page_geometry::resolve_inherited_object(src.document, page_id, b"Resources")
        {
            walk_resources_for_owners(
                src.document,
                resources,
                page_id,
                &src.retained_objects,
                &mut owners,
                &mut form_pages,
                &mut retained_with_struct_parents,
                &mut retained_with_struct_parent,
                &mut visited,
                &mut budget,
                0,
            );
        }
        for entry in crate::split_navigation::source_annotation_entries(src.document, page_id) {
            let Some((Some(annot_id), Object::Dictionary(annot_dict))) =
                resolve_chain(src.document, &entry)
            else {
                continue;
            };
            annot_pages.entry(annot_id).or_default().insert(page_id);
            if let Ok(sp) = annot_dict.get(b"StructParent") {
                if let Some(key) = resolve_i64(src.document, sp) {
                    record_owner(&mut owners, Owner::Object(annot_id), page_id, key);
                }
                if let Some(&target_annot_id) = src.retained_objects.get(&annot_id) {
                    retained_with_struct_parent.insert(target_annot_id);
                }
            }
            if let Ok(ap_obj) = annot_dict.get(b"AP") {
                if let Some((_, Object::Dictionary(ap_dict))) = resolve_chain(src.document, ap_obj)
                {
                    for ap_key in [b"N".as_slice(), b"R".as_slice(), b"D".as_slice()] {
                        if let Ok(ap_entry) = ap_dict.get(ap_key) {
                            walk_ap_streams_for_owners(
                                src.document,
                                ap_entry,
                                page_id,
                                &src.retained_objects,
                                &mut owners,
                                &mut form_pages,
                                &mut retained_with_struct_parents,
                                &mut retained_with_struct_parent,
                                &mut visited,
                                &mut budget,
                                0,
                            );
                        }
                    }
                }
            }
        }
    }

    let mut exhausted = budget == 0;
    let mut total_marks = 0usize;
    let mut marks: HashMap<(ObjectId, usize), Vec<Owner>> = HashMap::new();
    for (&owner, entry) in &owners {
        if let (Owner::Page(_) | Owner::Stream(_), Some(ParentEntry::Slots(slots))) =
            (owner, parent.get(&entry.source_key))
        {
            // Owners may share one key, so this work is not bounded by the ParentTree itself.
            total_marks = total_marks.saturating_add(slots.len());
            if total_marks > limit {
                exhausted = true;
                break;
            }
            for (mcid, slot) in slots.iter().enumerate() {
                if let Some(elem_id) = slot {
                    marks.entry((*elem_id, mcid)).or_default().push(owner);
                }
            }
        }
    }

    Ownership {
        owners,
        parent,
        marks,
        form_pages,
        page_content_streams,
        annot_pages,
        retained_with_struct_parents,
        retained_with_struct_parent,
        exhausted,
    }
}

struct StreamEvidenceCache {
    page_mcids: HashMap<ObjectId, HashSet<usize>>,
    stream_mcids: HashMap<ObjectId, HashSet<usize>>,
    page_invoked_forms: HashMap<ObjectId, HashSet<ObjectId>>,
}

impl StreamEvidenceCache {
    fn new() -> Self {
        Self {
            page_mcids: HashMap::new(),
            stream_mcids: HashMap::new(),
            page_invoked_forms: HashMap::new(),
        }
    }

    fn collect_mcids_from_content(
        document: &Document,
        bytes: &[u8],
        resources: Option<&Dictionary>,
        out: &mut HashSet<usize>,
    ) {
        let Ok(Ok(content)) = crate::content_parse::parse_content(bytes) else {
            return;
        };
        let props_dict = resources
            .and_then(|res| res.get(b"Properties").ok())
            .and_then(|obj| resolve_chain(document, obj))
            .and_then(|(_, obj)| obj.as_dict().ok());
        for op in &content.operations {
            if op.operator != "BDC" {
                continue;
            }
            let Some(prop_operand) = op.operands.get(1) else {
                continue;
            };
            let dict = match prop_operand {
                Object::Dictionary(d) => Some(d),
                Object::Name(name) => props_dict
                    .and_then(|p| p.get(name).ok())
                    .and_then(|obj| resolve_chain(document, obj))
                    .and_then(|(_, obj)| obj.as_dict().ok()),
                _ => None,
            };
            if let Some(mcid) = dict
                .and_then(|d| d.get(b"MCID").ok())
                .and_then(|v| resolve_i64(document, v))
                .and_then(|v| usize::try_from(v).ok())
            {
                out.insert(mcid);
            }
        }
    }

    fn page_has_mcid(
        &mut self,
        source_index: usize,
        document: &Document,
        page_id: ObjectId,
        mcid: usize,
        decode_stream: &mut dyn FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
    ) -> bool {
        if let Some(mcids) = self.page_mcids.get(&page_id) {
            return mcids.contains(&mcid);
        }
        let resources =
            crate::page_geometry::resolve_inherited_object(document, page_id, b"Resources")
                .ok()
                .flatten()
                .and_then(|obj| resolve_chain(document, obj))
                .and_then(|(_, obj)| obj.as_dict().ok());
        let mut combined = Vec::new();
        for stream_id in document.get_page_contents(page_id) {
            let remaining = MAX_STRUCTURE_STREAM_DECODE_BYTES.saturating_sub(combined.len());
            if remaining == 0 {
                break;
            }
            if let Ok(bytes) = decode_stream(source_index, stream_id, remaining) {
                combined.extend_from_slice(&bytes);
                combined.push(b'\n');
            }
        }
        let mut mcids = HashSet::new();
        Self::collect_mcids_from_content(document, &combined, resources, &mut mcids);
        let found = mcids.contains(&mcid);
        self.page_mcids.insert(page_id, mcids);
        found
    }

    fn stream_has_mcid(
        &mut self,
        source_index: usize,
        document: &Document,
        stream_id: ObjectId,
        mcid: usize,
        decode_stream: &mut dyn FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
    ) -> bool {
        if let Some(mcids) = self.stream_mcids.get(&stream_id) {
            return mcids.contains(&mcid);
        }
        let resources = document
            .objects
            .get(&stream_id)
            .and_then(dict_of)
            .and_then(|d| d.get(b"Resources").ok())
            .and_then(|obj| resolve_chain(document, obj))
            .and_then(|(_, obj)| obj.as_dict().ok());
        let mut mcids = HashSet::new();
        if let Ok(bytes) = decode_stream(source_index, stream_id, MAX_STRUCTURE_STREAM_DECODE_BYTES)
        {
            Self::collect_mcids_from_content(document, &bytes, resources, &mut mcids);
        }
        let found = mcids.contains(&mcid);
        self.stream_mcids.insert(stream_id, mcids);
        found
    }

    fn collect_do_forms(
        source_index: usize,
        document: &Document,
        bytes: &[u8],
        active_resources: Option<&Dictionary>,
        decode_stream: &mut dyn FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
        visited: &mut HashSet<ObjectId>,
        out: &mut HashSet<ObjectId>,
        depth: usize,
    ) {
        if depth > CATALOG_WALK_DEPTH_LIMIT {
            return;
        }
        let Some(resources) = active_resources else {
            return;
        };
        let Some(xobjects) = resources
            .get(b"XObject")
            .ok()
            .and_then(|obj| resolve_chain(document, obj))
            .and_then(|(_, obj)| obj.as_dict().ok())
        else {
            return;
        };
        let Ok(Ok(content)) = crate::content_parse::parse_content(bytes) else {
            return;
        };
        for op in &content.operations {
            if op.operator != "Do" {
                continue;
            }
            let Some(Object::Name(name)) = op.operands.first() else {
                continue;
            };
            let Some((Some(xobj_id), xobj)) = xobjects
                .get(name)
                .ok()
                .and_then(|obj| resolve_chain(document, obj))
            else {
                continue;
            };
            out.insert(xobj_id);
            if !visited.insert(xobj_id) {
                continue;
            }
            let Some(dict) = dict_of(xobj) else {
                continue;
            };
            if resolve_name(document, dict.get(b"Subtype").unwrap_or(&Object::Null))
                != Some(b"Form")
            {
                continue;
            }
            let child_resources = dict
                .get(b"Resources")
                .ok()
                .and_then(|obj| resolve_chain(document, obj))
                .and_then(|(_, obj)| obj.as_dict().ok())
                .or(Some(resources));
            if let Ok(child_bytes) =
                decode_stream(source_index, xobj_id, MAX_STRUCTURE_STREAM_DECODE_BYTES)
            {
                Self::collect_do_forms(
                    source_index,
                    document,
                    &child_bytes,
                    child_resources,
                    decode_stream,
                    visited,
                    out,
                    depth + 1,
                );
            }
        }
    }

    fn page_invokes_form(
        &mut self,
        source_index: usize,
        document: &Document,
        page_id: ObjectId,
        form_id: ObjectId,
        decode_stream: &mut dyn FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
    ) -> bool {
        if let Some(forms) = self.page_invoked_forms.get(&page_id) {
            return forms.contains(&form_id);
        }
        let resources =
            crate::page_geometry::resolve_inherited_object(document, page_id, b"Resources")
                .ok()
                .flatten()
                .and_then(|obj| resolve_chain(document, obj))
                .and_then(|(_, obj)| obj.as_dict().ok());
        let mut combined = Vec::new();
        for stream_id in document.get_page_contents(page_id) {
            let remaining = MAX_STRUCTURE_STREAM_DECODE_BYTES.saturating_sub(combined.len());
            if remaining == 0 {
                break;
            }
            if let Ok(bytes) = decode_stream(source_index, stream_id, remaining) {
                combined.extend_from_slice(&bytes);
                combined.push(b'\n');
            }
        }
        let mut visited = HashSet::new();
        let mut forms = HashSet::new();
        Self::collect_do_forms(
            source_index,
            document,
            &combined,
            resources,
            decode_stream,
            &mut visited,
            &mut forms,
            0,
        );
        let invoked = forms.contains(&form_id);
        self.page_invoked_forms.insert(page_id, forms);
        invoked
    }
}

struct SourceWalker<'a> {
    src: &'a StructureSource<'a>,
    ownership: &'a Ownership,
    evidence: StreamEvidenceCache,
    walk_state: StructureWalkState,
    elems: HashMap<ObjectId, PlannedElem>,
    elem_order: Vec<ObjectId>,
    exact_slots: BTreeMap<(Owner, usize), ObjectId>,
    corroborated_slots: BTreeMap<(Owner, usize), ObjectId>,
    surviving_objects: BTreeMap<Owner, ObjectId>,
}

impl<'a> SourceWalker<'a> {
    fn resolve_form_retained_pages(
        &mut self,
        stm_id: ObjectId,
        decode_stream: &mut dyn FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
    ) -> Vec<ObjectId> {
        let mut candidates: Vec<ObjectId> = self
            .ownership
            .form_pages
            .get(&stm_id)
            .into_iter()
            .flat_map(|pages| pages.iter().copied())
            .filter(|pg| self.src.retained_pages.contains_key(pg))
            .collect();
        if candidates.len() <= 1 {
            return candidates;
        }
        let invoked: Vec<ObjectId> = candidates
            .iter()
            .copied()
            .filter(|&pg| {
                self.evidence.page_invokes_form(
                    self.src.source_index,
                    self.src.document,
                    pg,
                    stm_id,
                    decode_stream,
                )
            })
            .collect();
        if !invoked.is_empty() {
            candidates = invoked;
        }
        candidates
    }

    fn record_slot(&mut self, owner: Owner, mcid: usize, elem_id: ObjectId) {
        let Some(entry) = self.ownership.owners.get(&owner) else {
            return;
        };
        if let Some(ParentEntry::Slots(slots)) = self.ownership.parent.get(&entry.source_key) {
            if slots.get(mcid).copied().flatten() == Some(elem_id) {
                self.exact_slots.insert((owner, mcid), elem_id);
                return;
            }
        }
        if mcid <= MAX_SPARSE_CORROBORATED_MCID {
            self.corroborated_slots
                .entry((owner, mcid))
                .or_insert(elem_id);
        }
    }

    fn resolve_pageless_mcid(
        &mut self,
        elem_id: ObjectId,
        mcid: usize,
        force_mcr: bool,
        ancestor_retained_pg: Option<ObjectId>,
        decode_stream: &mut dyn FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
    ) -> Vec<PlannedKid> {
        let Some(candidates) = self.ownership.marks.get(&(elem_id, mcid)) else {
            if let Some(pg) = ancestor_retained_pg {
                let conflicting = self
                    .ownership
                    .owners
                    .get(&Owner::Page(pg))
                    .and_then(|e| self.ownership.parent.get(&e.source_key))
                    .is_some_and(|p| match p {
                        ParentEntry::Slots(slots) => slots
                            .get(mcid)
                            .copied()
                            .flatten()
                            .is_some_and(|other| other != elem_id),
                        ParentEntry::ObjectParent(_) => true,
                    });
                if !conflicting {
                    self.record_slot(Owner::Page(pg), mcid, elem_id);
                    return vec![if force_mcr {
                        PlannedKid::Mcr {
                            mcid,
                            page: Some(pg),
                            stm: None,
                            stm_own: None,
                        }
                    } else {
                        PlannedKid::BareMcid { mcid, page: pg }
                    }];
                }
            }
            return Vec::new();
        };
        if candidates.len() == 1 {
            match candidates[0] {
                Owner::Page(pg) => {
                    if !self.src.retained_pages.contains_key(&pg) {
                        return Vec::new();
                    }
                    self.record_slot(Owner::Page(pg), mcid, elem_id);
                    return vec![if force_mcr {
                        PlannedKid::Mcr {
                            mcid,
                            page: Some(pg),
                            stm: None,
                            stm_own: None,
                        }
                    } else {
                        PlannedKid::BareMcid { mcid, page: pg }
                    }];
                }
                Owner::Stream(stm) => {
                    if !self.src.retained_objects.contains_key(&stm) {
                        return Vec::new();
                    }
                    let pages = self.resolve_form_retained_pages(stm, decode_stream);
                    if pages.is_empty() {
                        return Vec::new();
                    }
                    self.record_slot(Owner::Stream(stm), mcid, elem_id);
                    let page = (pages.len() == 1).then(|| pages[0]);
                    return vec![PlannedKid::Mcr {
                        mcid,
                        page,
                        stm: Some(stm),
                        stm_own: None,
                    }];
                }
                Owner::Object(_) => return Vec::new(),
            }
        }

        // Multiple candidate owners for identical (elem_id, mcid): require actual
        // marked-content evidence in each retained candidate before emitting MCRs.
        let mut out = Vec::new();
        for &owner in candidates {
            match owner {
                Owner::Page(pg) => {
                    if !self.src.retained_pages.contains_key(&pg) {
                        continue;
                    }
                    if self.evidence.page_has_mcid(
                        self.src.source_index,
                        self.src.document,
                        pg,
                        mcid,
                        decode_stream,
                    ) {
                        self.record_slot(Owner::Page(pg), mcid, elem_id);
                        out.push(PlannedKid::Mcr {
                            mcid,
                            page: Some(pg),
                            stm: None,
                            stm_own: None,
                        });
                    }
                }
                Owner::Stream(stm) => {
                    if !self.src.retained_objects.contains_key(&stm) {
                        continue;
                    }
                    let pages = self.resolve_form_retained_pages(stm, decode_stream);
                    if pages.is_empty() {
                        continue;
                    }
                    if self.evidence.stream_has_mcid(
                        self.src.source_index,
                        self.src.document,
                        stm,
                        mcid,
                        decode_stream,
                    ) {
                        self.record_slot(Owner::Stream(stm), mcid, elem_id);
                        let page = (pages.len() == 1).then(|| pages[0]);
                        out.push(PlannedKid::Mcr {
                            mcid,
                            page,
                            stm: Some(stm),
                            stm_own: None,
                        });
                    }
                }
                Owner::Object(_) => {}
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_k_item(
        &mut self,
        object: &Object,
        containing_elem: Option<ObjectId>,
        elem_explicit_pg: ExplicitPg,
        ancestor_retained_pg: Option<ObjectId>,
        depth: usize,
        decode_stream: &mut dyn FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
    ) -> Vec<PlannedKid> {
        if depth > CATALOG_WALK_DEPTH_LIMIT || self.walk_state.exhausted() {
            return Vec::new();
        }
        // Direct MCID integer does not need cycle tracking.
        if let Object::Integer(mcid_i64) = object {
            let Some(elem_id) = containing_elem else {
                return Vec::new();
            };
            let Ok(mcid) = usize::try_from(*mcid_i64) else {
                return Vec::new();
            };
            return match elem_explicit_pg {
                ExplicitPg::Removed => Vec::new(),
                ExplicitPg::Retained(pg) => {
                    self.record_slot(Owner::Page(pg), mcid, elem_id);
                    vec![PlannedKid::BareMcid { mcid, page: pg }]
                }
                ExplicitPg::Absent => self.resolve_pageless_mcid(
                    elem_id,
                    mcid,
                    false,
                    ancestor_retained_pg,
                    decode_stream,
                ),
            };
        }

        if !self.walk_state.enter(object) {
            return Vec::new();
        }
        let Some((resolved_id, resolved_obj)) = resolve_chain(self.src.document, object) else {
            return Vec::new();
        };

        match resolved_obj {
            Object::Integer(mcid_i64) => {
                let Some(elem_id) = containing_elem else {
                    return Vec::new();
                };
                let Ok(mcid) = usize::try_from(*mcid_i64) else {
                    return Vec::new();
                };
                match elem_explicit_pg {
                    ExplicitPg::Removed => Vec::new(),
                    ExplicitPg::Retained(pg) => {
                        self.record_slot(Owner::Page(pg), mcid, elem_id);
                        vec![PlannedKid::BareMcid { mcid, page: pg }]
                    }
                    ExplicitPg::Absent => self.resolve_pageless_mcid(
                        elem_id,
                        mcid,
                        false,
                        ancestor_retained_pg,
                        decode_stream,
                    ),
                }
            }
            Object::Array(items) => {
                let mut out = Vec::new();
                for item in items {
                    out.extend(self.walk_k_item(
                        item,
                        containing_elem,
                        elem_explicit_pg,
                        ancestor_retained_pg,
                        depth + 1,
                        decode_stream,
                    ));
                    if self.walk_state.exhausted() {
                        return Vec::new();
                    }
                }
                out
            }
            Object::Dictionary(dict) => {
                let kind = dict
                    .get(b"Type")
                    .ok()
                    .and_then(|v| resolve_name(self.src.document, v));
                if kind == Some(b"OBJR") {
                    let Some(elem_id) = containing_elem else {
                        return Vec::new();
                    };
                    let Some((Some(obj_id), _)) = dict
                        .get(b"Obj")
                        .ok()
                        .and_then(|v| resolve_chain(self.src.document, v))
                    else {
                        return Vec::new();
                    };
                    if !self.src.retained_objects.contains_key(&obj_id) {
                        return Vec::new();
                    }
                    let objr_pg = match dict.get(b"Pg") {
                        Ok(val) if !val.is_null() => {
                            let Some((Some(pg_id), _)) = resolve_chain(self.src.document, val)
                            else {
                                return Vec::new();
                            };
                            if !self.src.retained_pages.contains_key(&pg_id) {
                                return Vec::new();
                            }
                            Some(pg_id)
                        }
                        _ => match elem_explicit_pg {
                            ExplicitPg::Retained(pg) => Some(pg),
                            ExplicitPg::Removed => return Vec::new(),
                            ExplicitPg::Absent => {
                                if let Some(stream_pages) =
                                    self.ownership.page_content_streams.get(&obj_id)
                                {
                                    let pages: Vec<ObjectId> = stream_pages
                                        .iter()
                                        .copied()
                                        .filter(|p| self.src.retained_pages.contains_key(p))
                                        .collect();
                                    if pages.is_empty() {
                                        return Vec::new();
                                    }
                                    (pages.len() == 1).then(|| pages[0])
                                } else {
                                    let pages: Vec<ObjectId> = self
                                        .ownership
                                        .annot_pages
                                        .get(&obj_id)
                                        .or_else(|| self.ownership.form_pages.get(&obj_id))
                                        .into_iter()
                                        .flat_map(|ps| ps.iter().copied())
                                        .filter(|p| self.src.retained_pages.contains_key(p))
                                        .collect();
                                    if pages.is_empty() {
                                        return Vec::new();
                                    }
                                    (pages.len() == 1).then(|| pages[0])
                                }
                            }
                        },
                    };
                    if let Some(entry) = self.ownership.owners.get(&Owner::Object(obj_id)) {
                        match self.ownership.parent.get(&entry.source_key) {
                            Some(ParentEntry::ObjectParent(slot_elem)) if *slot_elem == elem_id => {
                                self.surviving_objects
                                    .insert(Owner::Object(obj_id), elem_id);
                            }
                            None => {
                                self.surviving_objects
                                    .entry(Owner::Object(obj_id))
                                    .or_insert(elem_id);
                            }
                            _ => {}
                        }
                    }
                    return vec![PlannedKid::Objr {
                        obj: obj_id,
                        page: objr_pg,
                    }];
                }

                let is_mcr = kind == Some(b"MCR") || (!dict.has(b"S") && dict.has(b"MCID"));
                if is_mcr {
                    let Some(elem_id) = containing_elem else {
                        return Vec::new();
                    };
                    let Some(mcid) = dict
                        .get(b"MCID")
                        .ok()
                        .and_then(|v| resolve_i64(self.src.document, v))
                        .and_then(|v| usize::try_from(v).ok())
                    else {
                        return Vec::new();
                    };
                    let effective_pg = match dict.get(b"Pg") {
                        Ok(val) if !val.is_null() => {
                            let Some((Some(pg_id), _)) = resolve_chain(self.src.document, val)
                            else {
                                return Vec::new();
                            };
                            if !self.src.retained_pages.contains_key(&pg_id) {
                                return Vec::new();
                            }
                            ExplicitPg::Retained(pg_id)
                        }
                        _ => elem_explicit_pg,
                    };
                    let stm = match dict.get(b"Stm") {
                        Ok(val) if !val.is_null() => {
                            let Some((Some(stm_id), _)) = resolve_chain(self.src.document, val)
                            else {
                                return Vec::new();
                            };
                            if !self.src.retained_objects.contains_key(&stm_id) {
                                return Vec::new();
                            }
                            Some(stm_id)
                        }
                        _ => None,
                    };
                    let stm_own = match dict.get(b"StmOwn") {
                        Ok(val) if !val.is_null() => {
                            let Some((Some(own_id), _)) = resolve_chain(self.src.document, val)
                            else {
                                return Vec::new();
                            };
                            if !self.src.retained_objects.contains_key(&own_id) {
                                return Vec::new();
                            }
                            Some(own_id)
                        }
                        _ => None,
                    };

                    if let Some(stm_id) = stm {
                        if effective_pg == ExplicitPg::Removed {
                            return Vec::new();
                        }
                        let page = match effective_pg {
                            ExplicitPg::Retained(pg) => Some(pg),
                            ExplicitPg::Absent => {
                                if let Some(stream_pages) =
                                    self.ownership.page_content_streams.get(&stm_id)
                                {
                                    let mark_pages: Option<Vec<ObjectId>> = self
                                        .ownership
                                        .marks
                                        .get(&(elem_id, mcid))
                                        .filter(|owners| {
                                            !owners.contains(&Owner::Stream(stm_id))
                                                && owners
                                                    .iter()
                                                    .any(|owner| matches!(owner, Owner::Page(_)))
                                        })
                                        .map(|owners| {
                                            owners
                                                .iter()
                                                .filter_map(|owner| match *owner {
                                                    Owner::Page(pg)
                                                        if stream_pages.contains(&pg) =>
                                                    {
                                                        Some(pg)
                                                    }
                                                    _ => None,
                                                })
                                                .collect()
                                        });
                                    let candidate_pages: Vec<ObjectId> = match mark_pages {
                                        Some(marked) => marked,
                                        None => stream_pages.iter().copied().collect(),
                                    };
                                    let pages: Vec<ObjectId> = candidate_pages
                                        .into_iter()
                                        .filter(|p| self.src.retained_pages.contains_key(p))
                                        .collect();
                                    if pages.is_empty() {
                                        return Vec::new();
                                    }
                                    (pages.len() == 1).then(|| pages[0])
                                } else {
                                    let pages =
                                        self.resolve_form_retained_pages(stm_id, decode_stream);
                                    if pages.is_empty() {
                                        return Vec::new();
                                    }
                                    (pages.len() == 1).then(|| pages[0])
                                }
                            }
                            ExplicitPg::Removed => unreachable!(),
                        };
                        if self.ownership.owners.contains_key(&Owner::Stream(stm_id)) {
                            self.record_slot(Owner::Stream(stm_id), mcid, elem_id);
                        } else if let Some(pg) = page {
                            self.record_slot(Owner::Page(pg), mcid, elem_id);
                        }
                        return vec![PlannedKid::Mcr {
                            mcid,
                            page,
                            stm: Some(stm_id),
                            stm_own,
                        }];
                    }

                    return match effective_pg {
                        ExplicitPg::Removed => Vec::new(),
                        ExplicitPg::Retained(pg) => {
                            self.record_slot(Owner::Page(pg), mcid, elem_id);
                            vec![PlannedKid::Mcr {
                                mcid,
                                page: Some(pg),
                                stm: None,
                                stm_own,
                            }]
                        }
                        ExplicitPg::Absent => self.resolve_pageless_mcid(
                            elem_id,
                            mcid,
                            true,
                            ancestor_retained_pg,
                            decode_stream,
                        ),
                    };
                }

                // Regular StructElem dictionary.
                let Some(elem_id) = resolved_id else {
                    return Vec::new();
                };
                let own_pg = match dict.get(b"Pg") {
                    Ok(val) if !val.is_null() => match resolve_chain(self.src.document, val) {
                        Some((Some(pg_id), _)) if self.src.retained_pages.contains_key(&pg_id) => {
                            ExplicitPg::Retained(pg_id)
                        }
                        _ => ExplicitPg::Removed,
                    },
                    _ => ExplicitPg::Absent,
                };
                let next_ancestor_pg = match own_pg {
                    ExplicitPg::Retained(pg) => Some(pg),
                    _ => ancestor_retained_pg,
                };
                let (has_k, original_k_was_array, kids) = match dict.get(b"K") {
                    Ok(k_obj) if !k_obj.is_null() => {
                        let is_array = matches!(
                            resolve_chain(self.src.document, k_obj),
                            Some((_, Object::Array(_)))
                        );
                        let walked = self.walk_k_item(
                            k_obj,
                            Some(elem_id),
                            own_pg,
                            next_ancestor_pg,
                            depth + 1,
                            decode_stream,
                        );
                        (true, is_array, walked)
                    }
                    _ => (false, false, Vec::new()),
                };
                if self.walk_state.exhausted() {
                    return Vec::new();
                }
                let explicit_retained_pg = match own_pg {
                    ExplicitPg::Retained(pg) => Some(pg),
                    _ => None,
                };
                if kids.is_empty() && (has_k || explicit_retained_pg.is_none()) {
                    return Vec::new();
                }
                self.elems.insert(
                    elem_id,
                    PlannedElem {
                        dict: dict.clone(),
                        explicit_retained_pg,
                        kids,
                        original_k_was_array,
                    },
                );
                self.elem_order.push(elem_id);
                vec![PlannedKid::Elem(elem_id)]
            }
            _ => Vec::new(),
        }
    }
}

fn plan_source_structure<'a>(
    src: &'a StructureSource<'_>,
    limit: usize,
    decode_stream: &mut dyn FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
) -> (
    Option<SourcePlan<'a>>,
    BTreeSet<ObjectId>,
    BTreeSet<ObjectId>,
) {
    let Ok(catalog) = src.document.catalog() else {
        return (None, BTreeSet::new(), BTreeSet::new());
    };
    let (parent_map, parent_exhausted, root_dict, had_parent_tree) = match catalog
        .get(b"StructTreeRoot")
        .ok()
        .filter(|v| !v.is_null())
        .and_then(|v| resolve_chain(src.document, v))
    {
        Some((_, Object::Dictionary(root))) => {
            if let Ok(pt_obj) = root.get(b"ParentTree") {
                if !pt_obj.is_null() {
                    let (map, exhausted) = read_parent_tree(src.document, pt_obj, limit);
                    (map, exhausted, Some(root), true)
                } else {
                    (BTreeMap::new(), false, Some(root), false)
                }
            } else {
                (BTreeMap::new(), false, Some(root), false)
            }
        }
        _ => (BTreeMap::new(), false, None, false),
    };

    let ownership = build_ownership(src, parent_map, limit, root_dict.is_some());
    let all_retained_sp = ownership.retained_with_struct_parents.clone();
    let all_retained_s = ownership.retained_with_struct_parent.clone();

    let Some(root_dict) = root_dict else {
        return (None, all_retained_sp, all_retained_s);
    };
    if parent_exhausted || ownership.exhausted {
        return (None, all_retained_sp, all_retained_s);
    }

    let Ok(root_k) = root_dict.get(b"K") else {
        return (None, all_retained_sp, all_retained_s);
    };
    let root_k_was_array = matches!(
        resolve_chain(src.document, root_k),
        Some((_, Object::Array(_)))
    );

    let mut walker = SourceWalker {
        src,
        ownership: &ownership,
        evidence: StreamEvidenceCache::new(),
        walk_state: StructureWalkState::new(limit),
        elems: HashMap::new(),
        elem_order: Vec::new(),
        exact_slots: BTreeMap::new(),
        corroborated_slots: BTreeMap::new(),
        surviving_objects: BTreeMap::new(),
    };
    let top_kids = walker.walk_k_item(root_k, None, ExplicitPg::Absent, None, 0, decode_stream);
    if walker.walk_state.exhausted() {
        return (None, all_retained_sp, all_retained_s);
    }
    let top_level_kids: Vec<ObjectId> = top_kids
        .into_iter()
        .filter_map(|kid| match kid {
            PlannedKid::Elem(id) => Some(id),
            _ => None,
        })
        .collect();
    if top_level_kids.is_empty() {
        return (None, all_retained_sp, all_retained_s);
    }

    // Reconcile surviving slots against surviving elements only.
    let mut surviving_slots: BTreeMap<Owner, (i64, usize, BTreeMap<usize, ObjectId>)> =
        BTreeMap::new();
    let mut apply_slot = |owner: Owner, mcid: usize, elem_id: ObjectId, overwrite: bool| {
        if !walker.elems.contains_key(&elem_id) {
            return;
        }
        let Some(owner_entry) = ownership.owners.get(&owner) else {
            return;
        };
        let orig_len = match ownership.parent.get(&owner_entry.source_key) {
            Some(ParentEntry::Slots(slots)) => slots.len(),
            _ => 0,
        };
        let (_, len, map) = surviving_slots
            .entry(owner)
            .or_insert_with(|| (owner_entry.source_key, orig_len, BTreeMap::new()));
        if mcid >= *len {
            *len = mcid + 1;
        }
        if overwrite {
            map.insert(mcid, elem_id);
        } else {
            map.entry(mcid).or_insert(elem_id);
        }
    };
    for ((owner, mcid), elem_id) in walker.exact_slots {
        apply_slot(owner, mcid, elem_id, true);
    }
    for ((owner, mcid), elem_id) in walker.corroborated_slots {
        apply_slot(owner, mcid, elem_id, false);
    }

    let mut surviving_objects: BTreeMap<Owner, (i64, ObjectId)> = BTreeMap::new();
    for (owner, elem_id) in walker.surviving_objects {
        if !walker.elems.contains_key(&elem_id) {
            continue;
        }
        if let Some(owner_entry) = ownership.owners.get(&owner) {
            surviving_objects.insert(owner, (owner_entry.source_key, elem_id));
        }
    }

    // Read IDTree if present, checking traversal ceiling.
    let mut id_tree_entries = Vec::new();
    if let Ok(id_tree_obj) = root_dict.get(b"IDTree") {
        if !id_tree_obj.is_null() {
            let (entries, exhausted) = read_id_tree(src.document, id_tree_obj, limit);
            if exhausted {
                return (None, all_retained_sp, all_retained_s);
            }
            for (id_bytes, elem_id) in entries {
                if walker.elems.contains_key(&elem_id) {
                    id_tree_entries.push((id_bytes, elem_id));
                }
            }
        }
    }
    // Also ensure any /ID directly on a surviving element is represented.
    let mut seen_id_elems: HashSet<ObjectId> = id_tree_entries.iter().map(|(_, id)| *id).collect();
    for &elem_id in &walker.elem_order {
        if seen_id_elems.contains(&elem_id) {
            continue;
        }
        if let Some(elem) = walker.elems.get(&elem_id) {
            if let Ok(id_obj) = elem.dict.get(b"ID") {
                if let Some((_, Object::String(bytes, _))) = resolve_chain(src.document, id_obj) {
                    seen_id_elems.insert(elem_id);
                    id_tree_entries.push((bytes.clone(), elem_id));
                }
            }
        }
    }

    let role_map = root_dict
        .get(b"RoleMap")
        .ok()
        .and_then(|v| resolve_chain(src.document, v))
        .and_then(|(_, o)| o.as_dict().ok())
        .cloned()
        .unwrap_or_default();
    let class_map = root_dict
        .get(b"ClassMap")
        .ok()
        .and_then(|v| resolve_chain(src.document, v))
        .and_then(|(_, o)| o.as_dict().ok())
        .cloned()
        .unwrap_or_default();
    let namespaces = root_dict
        .get(b"Namespaces")
        .ok()
        .and_then(|v| resolve_chain(src.document, v))
        .and_then(|(_, o)| o.as_array().ok())
        .into_iter()
        .flatten()
        // A broken entry must not refuse the whole edit.
        .filter(|v| resolve_chain(src.document, v).is_some_and(|(_, o)| o.as_dict().is_ok()))
        .cloned()
        .collect();
    let mark_info = catalog
        .get(b"MarkInfo")
        .ok()
        .and_then(|v| resolve_chain(src.document, v))
        .and_then(|(_, o)| o.as_dict().ok())
        .cloned();

    (
        Some(SourcePlan {
            source_index: src.source_index,
            root_k_was_array,
            top_level_kids,
            elems: walker.elems,
            elem_order: walker.elem_order,
            surviving_slots,
            surviving_objects,
            id_tree_entries,
            role_map,
            class_map,
            namespaces,
            mark_info,
            had_parent_tree,
            retained_pages: &src.retained_pages,
            retained_objects: &src.retained_objects,
        }),
        all_retained_sp,
        all_retained_s,
    )
}

fn unique_name(base: &[u8], source_index: usize, taken: &HashSet<Vec<u8>>) -> Vec<u8> {
    let mut n = 1usize;
    loop {
        let mut candidate = base.to_vec();
        candidate.extend_from_slice(format!("_s{source_index}_{n}").as_bytes());
        if !taken.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn allocate_free_key(used: &mut BTreeSet<i64>, next_free: &mut i64) -> Result<i64> {
    while used.contains(next_free) {
        *next_free = next_free
            .checked_add(1)
            .ok_or("ParentTree key space exhausted")?;
    }
    let key = *next_free;
    used.insert(key);
    if let Some(next) = next_free.checked_add(1) {
        *next_free = next;
    }
    Ok(key)
}

fn rewrite_class_entry(
    document: &Document,
    object: &Object,
    renames: &HashMap<Vec<u8>, Vec<u8>>,
) -> Option<Object> {
    let (_, resolved) = resolve_chain(document, object)?;
    match resolved {
        Object::Name(name) => Some(Object::Name(
            renames.get(name).cloned().unwrap_or_else(|| name.clone()),
        )),
        Object::Array(items) => {
            let rewritten = items
                .iter()
                .filter_map(|item| {
                    let (_, val) = resolve_chain(document, item)?;
                    match val {
                        Object::Name(name) => Some(Object::Name(
                            renames.get(name).cloned().unwrap_or_else(|| name.clone()),
                        )),
                        Object::Integer(rev) => Some(Object::Integer(*rev)),
                        _ => None,
                    }
                })
                .collect::<Vec<_>>();
            Some(Object::Array(rewritten))
        }
        _ => None,
    }
}

pub(crate) fn rebuild_structure_tree(
    sources: &[StructureSource<'_>],
    target: &mut impl StructureTarget,
    decode_stream: &mut dyn FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
) -> Result<RebuiltStructure> {
    rebuild_structure_tree_within(sources, target, STRUCTURE_WALK_NODE_LIMIT, decode_stream)
}

fn rebuild_structure_tree_within(
    sources: &[StructureSource<'_>],
    target: &mut impl StructureTarget,
    limit: usize,
    decode_stream: &mut dyn FnMut(usize, ObjectId, usize) -> Result<Vec<u8>>,
) -> Result<RebuiltStructure> {
    let mut plans: Vec<SourcePlan<'_>> = Vec::new();
    let mut all_retained_sp = BTreeSet::new();
    let mut all_retained_s = BTreeSet::new();

    for src in sources {
        let (plan, sp, s) = plan_source_structure(src, limit, decode_stream);
        all_retained_sp.extend(sp);
        all_retained_s.extend(s);
        if let Some(plan) = plan {
            plans.push(plan);
        }
    }

    if plans.is_empty() {
        for id in all_retained_sp {
            target.set_owner_struct_parents(id, None);
        }
        for id in all_retained_s {
            target.set_owner_struct_parent(id, None);
        }
        return Ok(RebuiltStructure {
            struct_tree_root: None,
            mark_info: None,
        });
    }

    // Allocate the single output StructTreeRoot and all surviving StructElem IDs first.
    let output_root_id = target.new_object_id();
    let mut elem_id_maps: Vec<HashMap<ObjectId, ObjectId>> = Vec::with_capacity(plans.len());
    for plan in &plans {
        let mut map = HashMap::with_capacity(plan.elem_order.len());
        for &src_id in &plan.elem_order {
            map.insert(src_id, target.new_object_id());
        }
        elem_id_maps.push(map);
    }

    // Merge RoleMap across surviving sources (renaming conflicting imported definitions).
    let mut merged_role_map = Dictionary::new();
    let mut used_role_names: HashSet<Vec<u8>> = HashSet::new();
    let mut role_renames: Vec<HashMap<Vec<u8>, Vec<u8>>> = vec![HashMap::new(); plans.len()];
    for (plan_idx, plan) in plans.iter().enumerate() {
        let doc = sources
            .iter()
            .find(|s| s.source_index == plan.source_index)
            .expect("plan matches source")
            .document;
        // Collect all /S roles used by surviving elements, plus transitive role targets.
        let mut applicable_roles: BTreeSet<Vec<u8>> = BTreeSet::new();
        for elem in plan.elems.values() {
            if let Ok(s_obj) = elem.dict.get(b"S") {
                if let Some(name) = resolve_name(doc, s_obj) {
                    let mut current = name.to_vec();
                    let mut chain = HashSet::new();
                    while chain.insert(current.clone()) {
                        if let Ok(mapped) = plan.role_map.get(&current) {
                            if let Some(next_name) = resolve_name(doc, mapped) {
                                applicable_roles.insert(current.clone());
                                current = next_name.to_vec();
                                continue;
                            }
                        }
                        break;
                    }
                }
            }
        }
        for role in applicable_roles {
            let Ok(target_val) = plan.role_map.get(&role) else {
                continue;
            };
            let Some(target_name) = resolve_name(doc, target_val) else {
                continue;
            };
            let target_obj = Object::Name(target_name.to_vec());
            match merged_role_map.get(&role) {
                Err(_) => {
                    merged_role_map.set(role.clone(), target_obj);
                    used_role_names.insert(role);
                }
                Ok(existing) if existing == &target_obj => {}
                Ok(_) => {
                    let renamed = unique_name(&role, plan.source_index, &used_role_names);
                    used_role_names.insert(renamed.clone());
                    merged_role_map.set(renamed.clone(), target_obj);
                    role_renames[plan_idx].insert(role, renamed);
                }
            }
        }
    }

    // Merge ClassMap across surviving sources (renaming conflicting imported definitions).
    let mut merged_class_map = Dictionary::new();
    let mut used_class_names: HashSet<Vec<u8>> = HashSet::new();
    let mut class_renames: Vec<HashMap<Vec<u8>, Vec<u8>>> = vec![HashMap::new(); plans.len()];
    for (plan_idx, plan) in plans.iter().enumerate() {
        let doc = sources
            .iter()
            .find(|s| s.source_index == plan.source_index)
            .expect("plan matches source")
            .document;
        let mut applicable_classes: BTreeSet<Vec<u8>> = BTreeSet::new();
        for elem in plan.elems.values() {
            if let Ok(c_obj) = elem.dict.get(b"C") {
                if let Some((_, resolved)) = resolve_chain(doc, c_obj) {
                    match resolved {
                        Object::Name(name) => {
                            if plan.class_map.has(name) {
                                applicable_classes.insert(name.clone());
                            }
                        }
                        Object::Array(items) => {
                            for item in items {
                                if let Some(name) = resolve_name(doc, item) {
                                    if plan.class_map.has(name) {
                                        applicable_classes.insert(name.to_vec());
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        for class_name in applicable_classes {
            let Ok(def_obj) = plan.class_map.get(&class_name) else {
                continue;
            };
            let cloned_def = target.clone_metadata(plan.source_index, def_obj.clone())?;
            match merged_class_map.get(&class_name) {
                Err(_) => {
                    merged_class_map.set(class_name.clone(), cloned_def);
                    used_class_names.insert(class_name);
                }
                Ok(existing) if existing == &cloned_def => {}
                Ok(_) => {
                    let renamed = unique_name(&class_name, plan.source_index, &used_class_names);
                    used_class_names.insert(renamed.clone());
                    merged_class_map.set(renamed.clone(), cloned_def);
                    class_renames[plan_idx].insert(class_name, renamed);
                }
            }
        }
    }

    // Merge IDTree deterministically, renaming duplicate IDs across sources.
    let mut merged_ids: BTreeMap<Vec<u8>, ObjectId> = BTreeMap::new();
    let mut used_id_keys: HashSet<Vec<u8>> = HashSet::new();
    let mut id_rewrites: Vec<HashMap<ObjectId, Vec<u8>>> = vec![HashMap::new(); plans.len()];
    for (plan_idx, plan) in plans.iter().enumerate() {
        for (id_bytes, src_elem_id) in &plan.id_tree_entries {
            let Some(&target_elem_id) = elem_id_maps[plan_idx].get(src_elem_id) else {
                continue;
            };
            if used_id_keys.insert(id_bytes.clone()) {
                merged_ids.insert(id_bytes.clone(), target_elem_id);
            } else {
                let renamed = unique_name(id_bytes, plan.source_index, &used_id_keys);
                used_id_keys.insert(renamed.clone());
                merged_ids.insert(renamed.clone(), target_elem_id);
                id_rewrites[plan_idx].insert(*src_elem_id, renamed);
            }
        }
    }

    // Allocate ParentTree keys deterministically: reserve primary (source 0) keys first.
    #[derive(Clone, Copy)]
    enum PendingParentTreeEntry {
        Slot {
            plan_idx: usize,
            source_index: usize,
            owner: Owner,
            old_key: i64,
        },
        Object {
            plan_idx: usize,
            source_index: usize,
            owner: Owner,
            old_key: i64,
        },
    }
    impl PendingParentTreeEntry {
        fn sort_key(&self) -> (usize, i64, Owner) {
            match *self {
                Self::Slot {
                    source_index,
                    old_key,
                    owner,
                    ..
                }
                | Self::Object {
                    source_index,
                    old_key,
                    owner,
                    ..
                } => (source_index, old_key, owner),
            }
        }
    }

    let mut all_pending: Vec<PendingParentTreeEntry> = Vec::new();
    for (plan_idx, plan) in plans.iter().enumerate() {
        for (&owner, &(old_key, _, _)) in &plan.surviving_slots {
            all_pending.push(PendingParentTreeEntry::Slot {
                plan_idx,
                source_index: plan.source_index,
                owner,
                old_key,
            });
        }
        for (&owner, &(old_key, _)) in &plan.surviving_objects {
            all_pending.push(PendingParentTreeEntry::Object {
                plan_idx,
                source_index: plan.source_index,
                owner,
                old_key,
            });
        }
    }
    all_pending.sort_by_key(PendingParentTreeEntry::sort_key);

    let mut used_keys: BTreeSet<i64> = BTreeSet::new();
    let mut next_free_key: i64 = 0;
    let mut assigned: Vec<(PendingParentTreeEntry, Option<i64>)> =
        Vec::with_capacity(all_pending.len());
    // Pass 1: reserve primary (source_index == 0) non-colliding keys first.
    for entry in all_pending {
        let (src_idx, old_key, _) = entry.sort_key();
        let reserved = if src_idx == 0 && old_key >= 0 && used_keys.insert(old_key) {
            Some(old_key)
        } else {
            None
        };
        assigned.push((entry, reserved));
    }
    // Pass 2: assign secondary and colliding keys deterministically.
    for (entry, assigned_key) in &mut assigned {
        if assigned_key.is_some() {
            continue;
        }
        let (_, old_key, _) = entry.sort_key();
        let key = if old_key >= 0 && used_keys.insert(old_key) {
            old_key
        } else {
            allocate_free_key(&mut used_keys, &mut next_free_key)?
        };
        *assigned_key = Some(key);
    }

    // Build ParentTree /Nums and record which target owners keep keys.
    let mut parent_tree_nums: BTreeMap<i64, Object> = BTreeMap::new();
    let mut kept_sp_owners: HashMap<ObjectId, i64> = HashMap::new();
    let mut kept_s_owners: HashMap<ObjectId, i64> = HashMap::new();
    let mut total_emitted_slots = 0usize;

    for (entry, assigned_key) in assigned {
        let new_key = assigned_key.expect("every entry got a key");
        match entry {
            PendingParentTreeEntry::Slot {
                plan_idx, owner, ..
            } => {
                let plan = &plans[plan_idx];
                let (_, orig_len, slot_map) = &plan.surviving_slots[&owner];
                total_emitted_slots = total_emitted_slots.saturating_add(*orig_len);
                if total_emitted_slots > limit {
                    // Exceeds ceiling: drop whole tree cleanly.
                    for id in all_retained_sp {
                        target.set_owner_struct_parents(id, None);
                    }
                    for id in all_retained_s {
                        target.set_owner_struct_parent(id, None);
                    }
                    return Ok(RebuiltStructure {
                        struct_tree_root: None,
                        mark_info: None,
                    });
                }
                let mut slots = vec![Object::Null; *orig_len];
                for (&mcid, &src_elem_id) in slot_map {
                    if let Some(&target_elem_id) = elem_id_maps[plan_idx].get(&src_elem_id) {
                        slots[mcid] = Object::Reference(target_elem_id);
                    }
                }
                parent_tree_nums.insert(new_key, Object::Array(slots));
                let target_owner_id = match owner {
                    Owner::Page(pg) => plan.retained_pages.get(&pg).copied(),
                    Owner::Stream(stm) => plan.retained_objects.get(&stm).copied(),
                    Owner::Object(_) => None,
                };
                if let Some(target_owner_id) = target_owner_id {
                    kept_sp_owners.insert(target_owner_id, new_key);
                }
            }
            PendingParentTreeEntry::Object {
                plan_idx, owner, ..
            } => {
                let plan = &plans[plan_idx];
                let (_, src_elem_id) = plan.surviving_objects[&owner];
                if let Some(&target_elem_id) = elem_id_maps[plan_idx].get(&src_elem_id) {
                    parent_tree_nums.insert(new_key, Object::Reference(target_elem_id));
                    if let Owner::Object(obj) = owner {
                        if let Some(&target_owner_id) = plan.retained_objects.get(&obj) {
                            kept_s_owners.insert(target_owner_id, new_key);
                        }
                    }
                }
            }
        }
    }

    // Build parent-pointer map for every surviving element.
    let mut parent_target_of: Vec<HashMap<ObjectId, ObjectId>> = vec![HashMap::new(); plans.len()];
    for (plan_idx, plan) in plans.iter().enumerate() {
        for &top_id in &plan.top_level_kids {
            parent_target_of[plan_idx].insert(top_id, output_root_id);
        }
        for (&src_elem_id, elem) in &plan.elems {
            let parent_target_id = elem_id_maps[plan_idx][&src_elem_id];
            for kid in &elem.kids {
                if let PlannedKid::Elem(child_id) = kid {
                    parent_target_of[plan_idx].insert(*child_id, parent_target_id);
                }
            }
        }
    }

    // Emit every surviving StructElem dictionary.
    for (plan_idx, plan) in plans.iter().enumerate() {
        let doc = sources
            .iter()
            .find(|s| s.source_index == plan.source_index)
            .expect("plan matches source")
            .document;
        for &src_elem_id in &plan.elem_order {
            let elem = &plan.elems[&src_elem_id];
            let target_elem_id = elem_id_maps[plan_idx][&src_elem_id];
            let mut out_dict = Dictionary::new();

            // Clone independent metadata keys (skipping structural reference keys we rebuild).
            for (key, value) in elem.dict.iter() {
                if matches!(
                    key.as_slice(),
                    b"P" | b"Pg" | b"K" | b"Ref" | b"S" | b"C" | b"ID"
                ) {
                    continue;
                }
                let cloned = target.clone_metadata(plan.source_index, value.clone())?;
                out_dict.set(key.clone(), cloned);
            }

            if !out_dict.has(b"Type") {
                out_dict.set("Type", Object::Name(b"StructElem".to_vec()));
            }
            if let Ok(s_obj) = elem.dict.get(b"S") {
                if let Some(name) = resolve_name(doc, s_obj) {
                    let final_role = role_renames[plan_idx]
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| name.to_vec());
                    out_dict.set("S", Object::Name(final_role));
                }
            }
            if let Ok(c_obj) = elem.dict.get(b"C") {
                if let Some(rewritten) = rewrite_class_entry(doc, c_obj, &class_renames[plan_idx]) {
                    out_dict.set("C", rewritten);
                }
            }
            if let Some(renamed_id) = id_rewrites[plan_idx].get(&src_elem_id) {
                out_dict.set(
                    "ID",
                    Object::String(renamed_id.clone(), StringFormat::Literal),
                );
            } else if let Ok(id_obj) = elem.dict.get(b"ID") {
                if let Some((_, Object::String(bytes, fmt))) = resolve_chain(doc, id_obj) {
                    out_dict.set("ID", Object::String(bytes.clone(), *fmt));
                }
            }
            if let Some(&parent_id) = parent_target_of[plan_idx].get(&src_elem_id) {
                out_dict.set("P", Object::Reference(parent_id));
            }
            if let Ok(ref_obj) = elem.dict.get(b"Ref") {
                if let Some((_, Object::Array(refs))) = resolve_chain(doc, ref_obj) {
                    let kept_refs: Vec<Object> = refs
                        .iter()
                        .filter_map(|item| {
                            let (Some(ref_id), _) = resolve_chain(doc, item)? else {
                                return None;
                            };
                            elem_id_maps[plan_idx]
                                .get(&ref_id)
                                .copied()
                                .map(Object::Reference)
                        })
                        .collect();
                    if !kept_refs.is_empty() {
                        out_dict.set("Ref", Object::Array(kept_refs));
                    }
                }
            }

            // Decide output /Pg and materialize /K kids.
            let mut bare_pages = BTreeSet::new();
            for kid in &elem.kids {
                if let PlannedKid::BareMcid { page, .. } = kid {
                    bare_pages.insert(*page);
                }
            }
            let effective_out_pg: Option<ObjectId> = if let Some(pg) = elem.explicit_retained_pg {
                Some(pg)
            } else if bare_pages.len() == 1 {
                bare_pages.iter().next().copied()
            } else {
                None
            };
            if let Some(pg) = effective_out_pg {
                if let Some(&target_pg) = plan.retained_pages.get(&pg) {
                    out_dict.set("Pg", Object::Reference(target_pg));
                }
            }

            let mut out_kids = Vec::with_capacity(elem.kids.len());
            for kid in &elem.kids {
                match kid {
                    PlannedKid::Elem(child_src_id) => {
                        if let Some(&child_target_id) = elem_id_maps[plan_idx].get(child_src_id) {
                            out_kids.push(Object::Reference(child_target_id));
                        }
                    }
                    PlannedKid::BareMcid { mcid, page } => {
                        if effective_out_pg == Some(*page) {
                            out_kids.push(Object::Integer(*mcid as i64));
                        } else if let Some(&target_pg) = plan.retained_pages.get(page) {
                            out_kids.push(Object::Dictionary(dictionary! {
                                "Type" => "MCR",
                                "Pg" => Object::Reference(target_pg),
                                "MCID" => *mcid as i64,
                            }));
                        }
                    }
                    PlannedKid::Mcr {
                        mcid,
                        page,
                        stm,
                        stm_own,
                    } => {
                        let mut mcr = dictionary! {
                            "Type" => "MCR",
                            "MCID" => *mcid as i64,
                        };
                        if let Some(pg) = page {
                            if let Some(&target_pg) = plan.retained_pages.get(pg) {
                                mcr.set("Pg", Object::Reference(target_pg));
                            }
                        }
                        if let Some(stm_id) = stm {
                            if let Some(&target_stm) = plan.retained_objects.get(stm_id) {
                                mcr.set("Stm", Object::Reference(target_stm));
                            }
                        }
                        if let Some(own_id) = stm_own {
                            if let Some(&target_own) = plan.retained_objects.get(own_id) {
                                mcr.set("StmOwn", Object::Reference(target_own));
                            }
                        }
                        out_kids.push(Object::Dictionary(mcr));
                    }
                    PlannedKid::Objr { obj, page } => {
                        if let Some(&target_obj) = plan.retained_objects.get(obj) {
                            let mut objr = dictionary! {
                                "Type" => "OBJR",
                                "Obj" => Object::Reference(target_obj),
                            };
                            if let Some(pg) = page {
                                if let Some(&target_pg) = plan.retained_pages.get(pg) {
                                    objr.set("Pg", Object::Reference(target_pg));
                                }
                            }
                            out_kids.push(Object::Dictionary(objr));
                        }
                    }
                }
            }
            if !out_kids.is_empty() {
                if out_kids.len() == 1 && !elem.original_k_was_array {
                    out_dict.set("K", out_kids.pop().unwrap());
                } else {
                    out_dict.set("K", Object::Array(out_kids));
                }
            }

            target.set_object(target_elem_id, Object::Dictionary(out_dict));
        }
    }

    // Emit StructTreeRoot.
    let mut root_top_kids = Vec::new();
    for (plan_idx, plan) in plans.iter().enumerate() {
        for &src_id in &plan.top_level_kids {
            if let Some(&target_id) = elem_id_maps[plan_idx].get(&src_id) {
                root_top_kids.push(Object::Reference(target_id));
            }
        }
    }
    let mut root_dict = dictionary! {
        "Type" => "StructTreeRoot",
    };
    if plans.len() == 1 && !plans[0].root_k_was_array && root_top_kids.len() == 1 {
        root_dict.set("K", root_top_kids.pop().unwrap());
    } else {
        root_dict.set("K", Object::Array(root_top_kids));
    }

    if !parent_tree_nums.is_empty() || plans.iter().any(|p| p.had_parent_tree) {
        let nums_array = parent_tree_nums
            .into_iter()
            .flat_map(|(k, v)| [Object::Integer(k), v])
            .collect::<Vec<_>>();
        let parent_tree_id = target.new_object_id();
        target.set_object(
            parent_tree_id,
            Object::Dictionary(dictionary! { "Nums" => Object::Array(nums_array) }),
        );
        root_dict.set("ParentTree", Object::Reference(parent_tree_id));
        if let Some(next_key) = used_keys
            .last()
            .copied()
            .map_or(Some(0), |max_k| max_k.checked_add(1))
        {
            root_dict.set("ParentTreeNextKey", Object::Integer(next_key));
        }
    }
    if !merged_ids.is_empty() {
        let names_array = merged_ids
            .into_iter()
            .flat_map(|(k, v)| {
                [
                    Object::String(k, StringFormat::Literal),
                    Object::Reference(v),
                ]
            })
            .collect::<Vec<_>>();
        let id_tree_id = target.new_object_id();
        target.set_object(
            id_tree_id,
            Object::Dictionary(dictionary! { "Names" => Object::Array(names_array) }),
        );
        root_dict.set("IDTree", Object::Reference(id_tree_id));
    }
    if !merged_role_map.is_empty() {
        root_dict.set("RoleMap", Object::Dictionary(merged_role_map));
    }
    if !merged_class_map.is_empty() {
        root_dict.set("ClassMap", Object::Dictionary(merged_class_map));
    }
    let mut namespaces = Vec::new();
    for plan in &plans {
        for namespace in &plan.namespaces {
            namespaces.push(target.clone_metadata(plan.source_index, namespace.clone())?);
        }
    }
    if !namespaces.is_empty() {
        root_dict.set("Namespaces", namespaces);
    }

    target.set_object(output_root_id, Object::Dictionary(root_dict));

    // Update kept owners and clear stale keys on retained owners without surviving entries.
    for id in all_retained_sp {
        if let Some(&new_key) = kept_sp_owners.get(&id) {
            target.set_owner_struct_parents(id, Some(new_key));
        } else {
            target.set_owner_struct_parents(id, None);
        }
    }
    for (&id, &new_key) in &kept_sp_owners {
        target.set_owner_struct_parents(id, Some(new_key));
    }
    for id in all_retained_s {
        if let Some(&new_key) = kept_s_owners.get(&id) {
            target.set_owner_struct_parent(id, Some(new_key));
        } else {
            target.set_owner_struct_parent(id, None);
        }
    }
    for (&id, &new_key) in &kept_s_owners {
        target.set_owner_struct_parent(id, Some(new_key));
    }

    // Rebuild MarkInfo from surviving sources.
    let mut mark_info: Option<Dictionary> = None;
    for plan in &plans {
        let Some(src_mark) = &plan.mark_info else {
            continue;
        };
        let target_mark = mark_info.get_or_insert_with(Dictionary::new);
        for key in [
            b"Marked".as_slice(),
            b"UserProperties".as_slice(),
            b"Suspects".as_slice(),
        ] {
            if let Ok(Object::Boolean(val)) = src_mark.get(key) {
                let prev = target_mark
                    .get(key)
                    .and_then(Object::as_bool)
                    .unwrap_or(false);
                target_mark.set(key.to_vec(), Object::Boolean(prev || *val));
            }
        }
    }

    Ok(RebuiltStructure {
        struct_tree_root: Some(output_root_id),
        mark_info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    struct InMemoryTarget<'a> {
        source: &'a Document,
        target: Document,
    }

    impl StructureTarget for InMemoryTarget<'_> {
        fn new_object_id(&mut self) -> ObjectId {
            self.target.new_object_id()
        }
        fn set_object(&mut self, id: ObjectId, object: Object) {
            self.target.set_object(id, object);
        }
        fn set_owner_struct_parents(&mut self, id: ObjectId, key: Option<i64>) {
            if let Some(obj) = self.target.objects.get_mut(&id) {
                let dict = match obj {
                    Object::Dictionary(d) => d,
                    Object::Stream(s) => &mut s.dict,
                    _ => return,
                };
                match key {
                    Some(k) => dict.set("StructParents", k),
                    None => {
                        dict.remove(b"StructParents");
                    }
                }
            }
        }
        fn set_owner_struct_parent(&mut self, id: ObjectId, key: Option<i64>) {
            if let Some(obj) = self.target.objects.get_mut(&id) {
                let dict = match obj {
                    Object::Dictionary(d) => d,
                    Object::Stream(s) => &mut s.dict,
                    _ => return,
                };
                match key {
                    Some(k) => dict.set("StructParent", k),
                    None => {
                        dict.remove(b"StructParent");
                    }
                }
            }
        }
        fn clone_metadata(&mut self, _source_index: usize, object: Object) -> Result<Object> {
            let mut identities = HashMap::new();
            crate::text_layer::clone_object_graph(
                self.source,
                &mut self.target,
                &object,
                &mut identities,
                (&[], &|_| Ok(None)),
                &|_, _| Ok(()),
            )
        }
    }

    fn tagged_page(elements: usize) -> (Document, ObjectId) {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let page = document.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "StructParents" => 0,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        });
        document.objects.insert(
            pages,
            Object::Dictionary(
                dictionary! {"Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1},
            ),
        );
        let kids = (0..elements)
            .map(|mcid| {
                Object::Reference(document.add_object(dictionary! {
                    "S" => "P", "Pg" => page, "K" => mcid as i64,
                }))
            })
            .collect::<Vec<_>>();
        let marks = kids.clone();
        let root = document.add_object(dictionary! {
            "Type" => "StructTreeRoot", "K" => kids,
            "ParentTree" => dictionary! {"Nums" => vec![0.into(), Object::Array(marks)]},
        });
        let catalog = document.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages, "StructTreeRoot" => root,
        });
        document.trailer.set("Root", catalog);
        (document, page)
    }

    fn rebuild_identity(document: &Document, page: ObjectId) -> (RebuiltStructure, Document) {
        rebuild_identity_within(document, page, STRUCTURE_WALK_NODE_LIMIT)
    }

    fn rebuild_identity_within(
        document: &Document,
        page: ObjectId,
        limit: usize,
    ) -> (RebuiltStructure, Document) {
        let all_pages = vec![page];
        let mut retained_pages = HashMap::new();
        retained_pages.insert(page, page);
        let retained_objects = document
            .objects
            .keys()
            .copied()
            .map(|id| (id, id))
            .collect::<HashMap<_, _>>();
        let src = StructureSource {
            source_index: 0,
            document,
            all_source_pages: &all_pages,
            retained_pages,
            retained_objects,
        };
        let mut target = InMemoryTarget {
            source: document,
            target: document.clone(),
        };
        let mut decode = |_idx: usize, id: ObjectId, limit: usize| -> Result<Vec<u8>> {
            let stream = document.get_object(id)?.as_stream()?;
            Ok(crate::load_policy::decompressed_stream_with_limit(
                stream, limit,
            )?)
        };
        let rebuilt =
            rebuild_structure_tree_within(&[src], &mut target, limit, &mut decode).unwrap();
        (rebuilt, target.target)
    }

    #[test]
    fn a_tree_beyond_the_walk_limit_is_dropped_whole_not_saved_in_part() {
        let (document, page) = tagged_page(500);
        let (rebuilt, _) = rebuild_identity_within(&document, page, 1_000);
        assert!(rebuilt.struct_tree_root.is_some());

        let (rebuilt, target) = rebuild_identity_within(&document, page, 400);
        assert!(rebuilt.struct_tree_root.is_none());
        assert!(!target.get_dictionary(page).unwrap().has(b"StructParents"));
    }

    #[test]
    fn a_large_tagged_document_keeps_every_tag() {
        let elements = crate::catalog::CATALOG_WALK_NODE_LIMIT + 1;
        let (document, page) = tagged_page(elements);
        let (rebuilt, target) = rebuild_identity(&document, page);
        let root = target
            .get_dictionary(rebuilt.struct_tree_root.expect("tags are kept"))
            .unwrap();
        assert_eq!(root.get(b"K").unwrap().as_array().unwrap().len(), elements);
        assert!(target.get_dictionary(page).unwrap().has(b"StructParents"));
    }

    #[test]
    fn an_untagged_document_walks_resources_its_pages_share_once() {
        for (inherited, tagged) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut document = Document::with_version("1.7");
            let pages_id = document.new_object_id();
            let forms = (0..3)
                .map(|_| {
                    document.add_object(Stream::new(
                        dictionary! {
                            "Type" => "XObject", "Subtype" => "Form",
                            "StructParents" => 7, "StructParent" => 8,
                        },
                        Vec::new(),
                    ))
                })
                .collect::<Vec<_>>();
            let mut xobjects = Dictionary::new();
            for (index, form) in forms.iter().enumerate() {
                xobjects.set(format!("Fm{index}"), *form);
            }
            let resources = dictionary! {"XObject" => xobjects};
            let shared = document.add_object(resources.clone());
            let pages = (0..4)
                .map(|_| {
                    let mut page = dictionary! {
                        "Type" => "Page", "Parent" => pages_id,
                        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    };
                    if !inherited {
                        page.set("Resources", shared);
                    }
                    document.add_object(page)
                })
                .collect::<Vec<_>>();
            let kids = pages
                .iter()
                .copied()
                .map(Object::Reference)
                .collect::<Vec<_>>();
            let mut tree = dictionary! {"Type" => "Pages", "Kids" => kids, "Count" => 4};
            if inherited {
                tree.set("Resources", resources);
            }
            document.set_object(pages_id, tree);
            let catalog = document.add_object(dictionary! {
                "Type" => "Catalog", "Pages" => pages_id,
            });
            document.trailer.set("Root", catalog);

            let source = StructureSource {
                source_index: 0,
                document: &document,
                all_source_pages: &pages,
                retained_pages: pages.iter().map(|id| (*id, *id)).collect(),
                retained_objects: forms.iter().map(|id| (*id, *id)).collect(),
            };
            let ownership =
                build_ownership(&source, BTreeMap::new(), STRUCTURE_WALK_NODE_LIMIT, tagged);
            let seen_on = if tagged { 4 } else { 1 };
            for form in &forms {
                assert_eq!(
                    ownership.form_pages[form].len(),
                    seen_on,
                    "inherited {inherited}, tagged {tagged}"
                );
            }
            // Every shared form still loses the keys of the missing tags.
            let all = forms.iter().copied().collect::<BTreeSet<_>>();
            assert_eq!(ownership.retained_with_struct_parents, all);
            assert_eq!(ownership.retained_with_struct_parent, all);
        }
    }

    #[test]
    fn form_xobject_parent_tree_keys_survive_reconciliation() {
        let (mut document, page) = tagged_page(1);
        let root_id = document
            .catalog()
            .unwrap()
            .get(b"StructTreeRoot")
            .unwrap()
            .as_reference()
            .unwrap();
        let form_id = document.add_object(Stream::new(
            dictionary! {"Type" => "XObject", "Subtype" => "Form", "StructParents" => 7},
            Vec::new(),
        ));
        document.get_dictionary_mut(page).unwrap().set(
            "Resources",
            dictionary! {"XObject" => dictionary! {"Fm" => form_id}},
        );
        let form_elem = document.add_object(dictionary! {
            "Type" => "StructElem", "S" => "P", "P" => root_id,
            "K" => dictionary! {"Type" => "MCR", "Pg" => page, "Stm" => form_id, "MCID" => 0},
        });
        let first = document
            .get_dictionary(root_id)
            .unwrap()
            .get(b"K")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .clone();
        let root = document.get_dictionary_mut(root_id).unwrap();
        root.set("K", vec![first.clone(), form_elem.into()]);
        root.set(
            "ParentTree",
            dictionary! {"Nums" => vec![
                0.into(), Object::Array(vec![first]),
                7.into(), Object::Array(vec![form_elem.into()]),
            ]},
        );
        let (rebuilt, target) = rebuild_identity(&document, page);
        let new_root = target
            .get_dictionary(rebuilt.struct_tree_root.unwrap())
            .unwrap();
        let pt = target
            .dereference(new_root.get(b"ParentTree").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let nums = pt.get(b"Nums").unwrap().as_array().unwrap();
        assert!(
            nums.iter().any(|key| key.as_i64().ok() == Some(7)),
            "{nums:?}"
        );
        assert_eq!(
            target
                .get_object(form_id)
                .unwrap()
                .as_stream()
                .unwrap()
                .dict
                .get(b"StructParents")
                .unwrap()
                .as_i64()
                .unwrap(),
            7
        );
    }

    #[test]
    fn an_annotation_keeps_struct_parent_only_when_its_element_marks_it() {
        let (mut document, page) = tagged_page(1);
        let annotation = document
            .add_object(dictionary! {"Type" => "Annot", "Subtype" => "Link", "StructParent" => 1});
        let other = document.add_object(dictionary! {"Type" => "Annot", "Subtype" => "Link"});
        let element = document.add_object(dictionary! {
            "S" => "Link", "Pg" => page,
            "K" => dictionary! {"Type" => "OBJR", "Obj" => other, "Pg" => page},
        });
        document
            .get_dictionary_mut(page)
            .unwrap()
            .set("Annots", vec![annotation.into(), other.into()]);
        let root_id = document
            .catalog()
            .unwrap()
            .get(b"StructTreeRoot")
            .unwrap()
            .as_reference()
            .unwrap();
        let tree = document.get_dictionary_mut(root_id).unwrap();
        tree.get_mut(b"K")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(element.into());
        let nums = tree
            .get_mut(b"ParentTree")
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .get_mut(b"Nums")
            .unwrap()
            .as_array_mut()
            .unwrap();
        nums.extend([1.into(), element.into()]);
        let (_, target) = rebuild_identity(&document, page);
        assert!(!target
            .get_dictionary(annotation)
            .unwrap()
            .has(b"StructParent"));
    }

    #[test]
    fn objr_without_pg_maps_content_stream_and_omits_unowned_object_without_panic() {
        let (mut document, page) = tagged_page(1);
        let content_stream = document.add_object(Stream::new(dictionary! {}, b"BT ET".to_vec()));
        document
            .get_dictionary_mut(page)
            .unwrap()
            .set("Contents", content_stream);
        // Retained object with no page owner (neither annot, form, nor content stream).
        let unowned_object = document.add_object(dictionary! {
            "Type" => "ExtGState",
            "CA" => 1.0,
        });
        let content_elem = document.add_object(dictionary! {
            "Type" => "StructElem",
            "S" => "P",
            "K" => dictionary! { "Type" => "OBJR", "Obj" => content_stream },
        });
        let unowned_elem = document.add_object(dictionary! {
            "Type" => "StructElem",
            "S" => "P",
            "K" => dictionary! { "Type" => "OBJR", "Obj" => unowned_object },
        });
        let root_id = document
            .catalog()
            .unwrap()
            .get(b"StructTreeRoot")
            .unwrap()
            .as_reference()
            .unwrap();
        let kids = document
            .get_dictionary_mut(root_id)
            .unwrap()
            .get_mut(b"K")
            .unwrap()
            .as_array_mut()
            .unwrap();
        kids.push(content_elem.into());
        kids.push(unowned_elem.into());

        let (rebuilt, target) = rebuild_identity(&document, page);
        let new_root = target
            .get_dictionary(rebuilt.struct_tree_root.unwrap())
            .unwrap();
        let out_kids = new_root.get(b"K").unwrap().as_array().unwrap();
        // Original MCID element + content-stream OBJR survive; unowned OBJR is omitted cleanly.
        assert_eq!(out_kids.len(), 2, "unowned OBJR element must be omitted");
        let kept_objr_elem = target
            .get_dictionary(out_kids[1].as_reference().unwrap())
            .unwrap();
        let kept_objr = kept_objr_elem.get(b"K").unwrap().as_dict().unwrap();
        assert_eq!(kept_objr.get(b"Type").unwrap().as_name().unwrap(), b"OBJR");
        assert_eq!(
            kept_objr.get(b"Obj").unwrap().as_reference().unwrap(),
            content_stream
        );
        assert_eq!(kept_objr.get(b"Pg").unwrap().as_reference().unwrap(), page);
    }

    #[test]
    fn objr_without_pg_retains_shared_content_stream_when_later_page_removed() {
        let (mut document, page1) = tagged_page(1);
        let pages_id = document
            .catalog()
            .unwrap()
            .get(b"Pages")
            .unwrap()
            .as_reference()
            .unwrap();
        let shared_stream = document.add_object(Stream::new(dictionary! {}, b"BT ET".to_vec()));
        document
            .get_dictionary_mut(page1)
            .unwrap()
            .set("Contents", shared_stream);
        let page2 = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Contents" => shared_stream,
        });
        let pages_dict = document.get_dictionary_mut(pages_id).unwrap();
        pages_dict.set("Kids", vec![page1.into(), page2.into()]);
        pages_dict.set("Count", 2);

        let content_elem = document.add_object(dictionary! {
            "Type" => "StructElem",
            "S" => "P",
            "K" => dictionary! { "Type" => "OBJR", "Obj" => shared_stream },
        });
        let root_id = document
            .catalog()
            .unwrap()
            .get(b"StructTreeRoot")
            .unwrap()
            .as_reference()
            .unwrap();
        document
            .get_dictionary_mut(root_id)
            .unwrap()
            .get_mut(b"K")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(content_elem.into());

        // Extract only page1 (removing page2, which also referenced shared_stream).
        let all_pages = vec![page1, page2];
        let retained_pages = HashMap::from([(page1, page1)]);
        let retained_objects = document
            .objects
            .keys()
            .copied()
            .filter(|&id| id != page2)
            .map(|id| (id, id))
            .collect::<HashMap<_, _>>();
        let src = StructureSource {
            source_index: 0,
            document: &document,
            all_source_pages: &all_pages,
            retained_pages,
            retained_objects,
        };
        let mut target = InMemoryTarget {
            source: &document,
            target: document.clone(),
        };
        let mut decode = |_idx: usize, id: ObjectId, limit: usize| -> Result<Vec<u8>> {
            let stream = document.get_object(id)?.as_stream()?;
            Ok(crate::load_policy::decompressed_stream_with_limit(
                stream, limit,
            )?)
        };
        let rebuilt = rebuild_structure_tree(&[src], &mut target, &mut decode).unwrap();
        let new_root = target
            .target
            .get_dictionary(rebuilt.struct_tree_root.unwrap())
            .unwrap();
        let out_kids = new_root.get(b"K").unwrap().as_array().unwrap();
        assert_eq!(
            out_kids.len(),
            2,
            "shared content stream OBJR must survive when page1 is retained and page2 removed"
        );
        let kept_objr_elem = target
            .target
            .get_dictionary(out_kids[1].as_reference().unwrap())
            .unwrap();
        let kept_objr = kept_objr_elem.get(b"K").unwrap().as_dict().unwrap();
        assert_eq!(kept_objr.get(b"Type").unwrap().as_name().unwrap(), b"OBJR");
        assert_eq!(
            kept_objr.get(b"Obj").unwrap().as_reference().unwrap(),
            shared_stream
        );
        assert_eq!(kept_objr.get(b"Pg").unwrap().as_reference().unwrap(), page1);
    }
}
