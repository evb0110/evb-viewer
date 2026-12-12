//! Bounded sparse extraction of tagged page structure for `IPdfPage.getStructTree()`.
//!
//! Reads only the requested page's page-tree branch, catalog `/StructTreeRoot`,
//! sparse `/ParentTree` lookups for this page and its annotations, and ancestor
//! `/P` chains up to `/StructTreeRoot`. Stream payloads stay unread, unrelated
//! pages are never walked, and work, cycles, depth, and serialized JSON output
//! are bounded to `MAX_OUTPUT_JSON_BYTES` (1 MiB).
use super::*;
use crate::annotation_identity::format_pdfjs_annotation_ref;
use crate::annotations::pdf_string_to_text;
use crate::page_tree_ops::BoundedPdfWriter;
use crate::scan_cleanup_pdf::written_real;
use crate::viewer_text::MAX_OUTPUT_JSON_BYTES;
use serde::Serialize;
#[cfg(test)]
use serde_json::Value;
use std::collections::HashSet;

const ANNOTATION_ID_PREFIX: &str = "pdfjs_internal_id_";
const MAX_NUMBER_TREE_DEPTH: usize = 32;
const MAX_NUMBER_TREE_WORK: usize = 16_384;
const MAX_PARENT_ARRAY_LEN: usize = 32_768;
const MAX_PAGE_ANNOTS: usize = 4_096;
const MAX_STRUCT_DEPTH: usize = 128;
const MAX_STRUCT_NODES: usize = 16_384;
const MAX_KIDS_SCAN: usize = 65_536;
const MAX_UNRESOLVED_K_PROBES_PER_ELEM: usize = 256;
const MAX_MAP_ENTRIES: usize = 16_384;
const MAX_ROLE_HOPS: usize = 32;
const MAX_ATTR_NODES_PER_ELEM: usize = 256;
const MAX_HEADERS_PER_CELL: usize = 256;
const MAX_EMITTED_NODES: usize = 32_768;
const MAX_WORK_STEPS: usize = 131_072;
const MAX_TABLE_SPAN: i64 = 10_000;
const MAX_REF_HOPS: usize = 128;

const PDF17_STANDARD_NAMESPACE: &str = "http://iso.org/pdf/ssn";
const PDF20_STANDARD_NAMESPACE: &str = "http://iso.org/pdf2/ssn";

const UNSUPPORTED_BYTES: &[u8] = br#"{"kind":"unsupported"}"#;

#[derive(Serialize)]
struct StructureResponse {
    kind: &'static str,
    tree: Option<StructureNode>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum StructureChild {
    Leaf {
        #[serde(rename = "type")]
        kind: &'static str,
        id: String,
    },
    Elem(Box<StructureNode>),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StructureNode {
    role: String,
    children: Vec<StructureChild>,
    #[serde(skip_serializing_if = "Option::is_none")]
    alt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lang: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    struct_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    row_span: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    col_span: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    headers: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    short: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bbox: Option<[f64; 4]>,
}

impl StructureNode {
    fn empty_root() -> Self {
        Self {
            role: "Root".to_string(),
            children: Vec::new(),
            alt: None,
            lang: None,
            struct_id: None,
            summary: None,
            row_span: None,
            col_span: None,
            headers: None,
            scope: None,
            short: None,
            bbox: None,
        }
    }
}

fn unsupported_framed(prefix_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(prefix_len + UNSUPPORTED_BYTES.len());
    out.resize(prefix_len, 0);
    out.extend_from_slice(UNSUPPORTED_BYTES);
    out
}

/// Extracts the tagged structure tree for 1-based `page_number` using sparse
/// range reads over `source`, serializing directly into `BoundedPdfWriter`
/// with `prefix_len` leading bytes reserved for framing.
pub(super) fn read_structure_with_prefix<S: crate::ByteSource>(
    source: S,
    len: u64,
    page_number: u32,
    prefix_len: usize,
) -> crate::Result<Vec<u8>> {
    let (reader, index) = viewer_index(&source, len, ObjectHeaders::Viewer)?;
    let mut target = TargetedLoader::new(&reader, &index);
    let (sparse_page_id, _ancestors) = target.load_viewer_page_branch(page_number)?;

    let resolver = PageTreeResolver::new(&target.document)?;
    check_page_count_ceiling(resolver.page_count() as usize)?;
    let verified_page_id = resolver.page_id(&target.document, page_number)?;
    if verified_page_id != sparse_page_id {
        return Err(page_tree_damaged(
            format!(
                "sparse lookup resolved page {page_number} to {}R{}, but PageTreeResolver resolved {}R{}",
                sparse_page_id.0, sparse_page_id.1, verified_page_id.0, verified_page_id.1
            )
            .into(),
        ));
    }
    let resolved_page_id = target.resolve_object_id(verified_page_id)?;
    read_structure_from_target(&mut target, verified_page_id, resolved_page_id, prefix_len)
}

pub(super) fn read_structure_from_target<S: crate::ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    verified_page_id: ObjectId,
    resolved_page_id: ObjectId,
    prefix_len: usize,
) -> crate::Result<Vec<u8>> {
    let tree = match StructureExtractor::new(target, verified_page_id, resolved_page_id).run() {
        Ok(tree) => tree,
        Err(ExtractError::Unsupported) => return Ok(unsupported_framed(prefix_len)),
        Err(ExtractError::Fatal(error)) => return Err(error),
    };

    let response = StructureResponse {
        kind: "structure",
        tree,
    };
    let mut out =
        BoundedPdfWriter::with_prefix_and_capacity(MAX_OUTPUT_JSON_BYTES, prefix_len, 512);
    let result = serde_json::to_writer(&mut out, &response);
    if out.limit_exceeded {
        return Ok(unsupported_framed(prefix_len));
    }
    result?;
    Ok(out.bytes)
}

#[cfg(test)]
pub(super) fn read_structure<S: crate::ByteSource>(
    source: S,
    len: u64,
    page_number: u32,
) -> crate::Result<Value> {
    let bytes = read_structure_with_prefix(source, len, page_number, 0)?;
    Ok(serde_json::from_slice(&bytes)?)
}

enum ExtractError {
    Unsupported,
    Fatal(Box<dyn std::error::Error>),
}

type ExtractResult<T> = std::result::Result<T, ExtractError>;

fn classify_loader_error(error: Box<dyn std::error::Error>) -> ExtractError {
    if error.downcast_ref::<io::Error>().is_some() {
        return ExtractError::Fatal(error);
    }
    if error.downcast_ref::<NativeError>().is_some_and(|native| {
        matches!(
            native.code,
            NativeErrorCode::Io | NativeErrorCode::Encrypted
        )
    }) {
        return ExtractError::Fatal(error);
    }
    ExtractError::Unsupported
}

#[derive(Clone)]
enum NamespaceRoleTarget {
    Standard(Vec<u8>),
    Mapped(Vec<u8>, Option<ObjectId>),
}

struct NamespaceInfo {
    is_standard_pdf17: bool,
    is_standard_pdf20: bool,
    role_map: HashMap<Vec<u8>, NamespaceRoleTarget>,
}

#[derive(Default)]
struct SeedExpectations {
    mcids: HashSet<i64>,
    annots: HashSet<ObjectId>,
}

struct LoadedNode {
    dict: Dictionary,
    seeded: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParentLink {
    Root,
    Elem(ObjectId),
}

enum ResolvedKids {
    None,
    Single(Object),
    Array(Vec<Object>),
}

enum KidItem {
    ChildElem(ObjectId),
    Content(i64),
    Objr(ObjectId),
    InlineElem(Dictionary),
    UnresolvedRef(ObjectId),
}

#[derive(Default)]
struct TableAttributes {
    summary: Option<String>,
    row_span: Option<u32>,
    col_span: Option<u32>,
    headers: Option<Vec<String>>,
    scope: Option<&'static str>,
    short: Option<String>,
}

struct StructureExtractor<'t, 'r, 'a, S: ByteSource + ?Sized> {
    target: &'t mut TargetedLoader<'r, 'a, S>,
    verified_page_id: ObjectId,
    resolved_page_id: ObjectId,
    page_id_prefix: String,
    root_id: Option<ObjectId>,
    root_dict: Dictionary,
    role_map: HashMap<Vec<u8>, Vec<u8>>,
    class_map: Option<Dictionary>,
    class_map_loaded: bool,
    namespaces: HashMap<ObjectId, NamespaceInfo>,
    /// Maps raw and resolved annotation `ObjectId`s on this page to their
    /// canonical PDF.js reference `ObjectId` (the reference stored in `/Annots`).
    page_annot_canonical: HashMap<ObjectId, ObjectId>,
    /// Maps any visited indirect `ObjectId` alias to its canonical resolved `ObjectId`.
    alias_to_canonical: HashMap<ObjectId, ObjectId>,
    nodes: HashMap<ObjectId, LoadedNode>,
    seed_expectations: HashMap<ObjectId, SeedExpectations>,
    top_level_candidates: HashSet<ObjectId>,
    children_by_parent: HashMap<ObjectId, HashSet<ObjectId>>,
    work: usize,
    emitted_nodes: usize,
    estimated_json_bytes: usize,
}

impl<'t, 'r, 'a, S: ByteSource + ?Sized> StructureExtractor<'t, 'r, 'a, S> {
    fn new(
        target: &'t mut TargetedLoader<'r, 'a, S>,
        verified_page_id: ObjectId,
        resolved_page_id: ObjectId,
    ) -> Self {
        let page_id_prefix = format!("p{}", format_pdfjs_annotation_ref(verified_page_id));
        Self {
            target,
            verified_page_id,
            resolved_page_id,
            page_id_prefix,
            root_id: None,
            root_dict: Dictionary::new(),
            role_map: HashMap::new(),
            class_map: None,
            class_map_loaded: false,
            namespaces: HashMap::new(),
            page_annot_canonical: HashMap::new(),
            alias_to_canonical: HashMap::new(),
            nodes: HashMap::new(),
            seed_expectations: HashMap::new(),
            top_level_candidates: HashSet::new(),
            children_by_parent: HashMap::new(),
            work: 0,
            emitted_nodes: 0,
            estimated_json_bytes: 0,
        }
    }

    fn charge_work(&mut self, units: usize) -> ExtractResult<()> {
        self.work = self.work.saturating_add(units);
        if self.work > MAX_WORK_STEPS {
            return Err(ExtractError::Unsupported);
        }
        Ok(())
    }

    fn charge_json_bytes(&mut self, bytes: usize) -> ExtractResult<()> {
        self.estimated_json_bytes = self.estimated_json_bytes.saturating_add(bytes);
        if self.estimated_json_bytes > MAX_OUTPUT_JSON_BYTES {
            return Err(ExtractError::Unsupported);
        }
        Ok(())
    }

    fn charge_emitted_node(&mut self) -> ExtractResult<()> {
        self.emitted_nodes = self.emitted_nodes.saturating_add(1);
        if self.emitted_nodes > MAX_EMITTED_NODES {
            return Err(ExtractError::Unsupported);
        }
        Ok(())
    }

    fn ensure_object(&mut self, id: ObjectId) -> ExtractResult<()> {
        self.charge_work(1)?;
        self.target.ensure_object(id).map_err(classify_loader_error)
    }

    /// Follows indirect reference chains while rejecting cycles or depth overflows
    /// and recording every alias hop in `self.alias_to_canonical`.
    fn resolve_ref_checked(&mut self, start_id: ObjectId) -> ExtractResult<(ObjectId, Object)> {
        let mut current = start_id;
        let mut hops = Vec::new();
        let mut seen = HashSet::new();
        for _ in 0..MAX_REF_HOPS {
            if !seen.insert(current) {
                return Err(ExtractError::Unsupported);
            }
            hops.push(current);
            self.ensure_object(current)?;
            let object = self
                .target
                .document
                .objects
                .get(&current)
                .cloned()
                .ok_or(ExtractError::Unsupported)?;
            match object {
                Object::Reference(next) => current = next,
                resolved => {
                    for hop in hops {
                        self.alias_to_canonical.insert(hop, current);
                    }
                    return Ok((current, resolved));
                }
            }
        }
        Err(ExtractError::Unsupported)
    }

    fn resolve_object(&mut self, object: Object) -> ExtractResult<(Option<ObjectId>, Object)> {
        match object {
            Object::Reference(id) => {
                let (resolved_id, resolved) = self.resolve_ref_checked(id)?;
                Ok((Some(resolved_id), resolved))
            }
            other => Ok((None, other)),
        }
    }

    fn matches_this_page_ref(&self, pg_ref: ObjectId) -> bool {
        if pg_ref == self.verified_page_id || pg_ref == self.resolved_page_id {
            return true;
        }
        // Check already-loaded alias chains without fetching unrelated page objects.
        let mut current = pg_ref;
        for _ in 0..MAX_REF_HOPS {
            match self.target.document.objects.get(&current) {
                Some(Object::Reference(next)) => {
                    if *next == self.verified_page_id || *next == self.resolved_page_id {
                        return true;
                    }
                    current = *next;
                }
                _ => break,
            }
        }
        false
    }

    fn extract_page_ref(&self, dict: &Dictionary) -> Option<ObjectId> {
        dict.get(b"Pg")
            .ok()
            .and_then(|value| value.as_reference().ok())
    }

    fn run(mut self) -> ExtractResult<Option<StructureNode>> {
        let raw_root = match self
            .target
            .document
            .catalog()
            .map_err(|_| ExtractError::Unsupported)?
            .get(b"StructTreeRoot")
            .cloned()
        {
            Ok(raw) if !matches!(raw, Object::Null) => raw,
            _ => return Ok(None),
        };

        let (root_id, resolved_root) = self.resolve_object(raw_root)?;
        match resolved_root {
            Object::Null => return Ok(None),
            Object::Dictionary(dict) => {
                self.root_id = root_id;
                self.root_dict = dict;
            }
            _ => return Err(ExtractError::Unsupported),
        }

        let Some(raw_parent_tree) = self.root_dict.get(b"ParentTree").ok().cloned() else {
            return Ok(Some(StructureNode::empty_root()));
        };
        if matches!(raw_parent_tree, Object::Null) {
            return Ok(Some(StructureNode::empty_root()));
        }

        // Validate ParentTree root is a dictionary (or null).
        let (pt_root_id, pt_root_obj) = self.resolve_object(raw_parent_tree)?;
        let parent_tree_root = match pt_root_obj {
            Object::Null => return Ok(Some(StructureNode::empty_root())),
            Object::Dictionary(dict) => (pt_root_id, dict),
            _ => return Err(ExtractError::Unsupported),
        };

        let page_dict = self
            .target
            .document
            .get_dictionary(self.resolved_page_id)
            .map_err(|_| ExtractError::Unsupported)?
            .clone();

        // 1. Read page /StructParents (optional integer).
        let page_struct_parents = match page_dict.get(b"StructParents").ok().cloned() {
            None => None,
            Some(raw) => match self.resolve_object(raw)?.1 {
                Object::Null => None,
                Object::Integer(n) if n >= 0 => Some(n),
                _ => return Err(ExtractError::Unsupported),
            },
        };

        // 2. Read page /Annots and collect annotations carrying /StructParent.
        let annot_struct_parents = self.collect_page_annotations(&page_dict)?;

        if page_struct_parents.is_none() && annot_struct_parents.is_empty() {
            return Ok(Some(StructureNode::empty_root()));
        }

        // 3. Sparsely query ParentTree for this page and its annotations.
        let mut seed_ids: Vec<ObjectId> = Vec::new();
        let mut seen_seeds: HashSet<ObjectId> = HashSet::new();
        let mut nt_work = 0usize;

        if let Some(sp_key) = page_struct_parents {
            if let Some(raw_entry) = self.lookup_number_tree(
                parent_tree_root.0,
                &parent_tree_root.1,
                sp_key,
                &mut nt_work,
            )? {
                let (_, resolved_entry) = self.resolve_object(raw_entry)?;
                match resolved_entry {
                    Object::Null => {}
                    Object::Array(slots) => {
                        if slots.len() > MAX_PARENT_ARRAY_LEN {
                            return Err(ExtractError::Unsupported);
                        }
                        for (mcid_idx, slot) in slots.into_iter().enumerate() {
                            self.charge_work(1)?;
                            match slot {
                                Object::Null => {}
                                Object::Reference(elem_ref) => {
                                    let (canonical_id, elem_obj) =
                                        self.resolve_ref_checked(elem_ref)?;
                                    match elem_obj {
                                        Object::Null => {}
                                        Object::Dictionary(_) => {
                                            if seen_seeds.insert(canonical_id) {
                                                seed_ids.push(canonical_id);
                                            }
                                            self.seed_expectations
                                                .entry(canonical_id)
                                                .or_default()
                                                .mcids
                                                .insert(mcid_idx as i64);
                                        }
                                        _ => return Err(ExtractError::Unsupported),
                                    }
                                }
                                _ => return Err(ExtractError::Unsupported),
                            }
                        }
                    }
                    _ => return Err(ExtractError::Unsupported),
                }
            }
        }

        for (sp_key, canonical_annot_id) in annot_struct_parents {
            if let Some(raw_entry) = self.lookup_number_tree(
                parent_tree_root.0,
                &parent_tree_root.1,
                sp_key,
                &mut nt_work,
            )? {
                let (elem_id, resolved_entry) = self.resolve_object(raw_entry)?;
                match (elem_id, resolved_entry) {
                    (_, Object::Null) => {}
                    (Some(canonical_id), Object::Dictionary(_)) => {
                        if seen_seeds.insert(canonical_id) {
                            seed_ids.push(canonical_id);
                        }
                        self.seed_expectations
                            .entry(canonical_id)
                            .or_default()
                            .annots
                            .insert(canonical_annot_id);
                    }
                    _ => return Err(ExtractError::Unsupported),
                }
            }
        }

        if seed_ids.is_empty() {
            return Ok(Some(StructureNode::empty_root()));
        }

        // 4. Load RoleMap (ClassMap is loaded lazily only if a node uses /C).
        self.load_role_map()?;

        // 5. Walk upward via /P from each page-owned StructElem to StructTreeRoot.
        for seed_id in seed_ids {
            self.walk_up_from_seed(seed_id)?;
        }

        // 6. Serialize top-down starting from StructTreeRoot /K in exact PDF order.
        let root_children = self.serialize_root_children()?;
        let mut root = StructureNode::empty_root();
        root.children = root_children;
        Ok(Some(root))
    }

    fn collect_page_annotations(
        &mut self,
        page_dict: &Dictionary,
    ) -> ExtractResult<Vec<(i64, ObjectId)>> {
        let Ok(raw_annots) = page_dict.get(b"Annots").cloned() else {
            return Ok(Vec::new());
        };
        let (_, resolved_annots) = self.resolve_object(raw_annots)?;
        let annots = match resolved_annots {
            Object::Null => return Ok(Vec::new()),
            Object::Array(items) => items,
            _ => return Err(ExtractError::Unsupported),
        };
        if annots.len() > MAX_PAGE_ANNOTS {
            return Err(ExtractError::Unsupported);
        }

        let mut struct_parents = Vec::new();
        for annot in annots {
            self.charge_work(1)?;
            let Object::Reference(raw_annot_id) = annot else {
                continue;
            };
            let (resolved_annot_id, resolved_obj) = self.resolve_ref_checked(raw_annot_id)?;
            let Object::Dictionary(annot_dict) = resolved_obj else {
                continue;
            };
            self.page_annot_canonical.insert(raw_annot_id, raw_annot_id);
            self.page_annot_canonical
                .insert(resolved_annot_id, raw_annot_id);
            if let Ok(raw_sp) = annot_dict.get(b"StructParent").cloned() {
                let (_, resolved_sp) = self.resolve_object(raw_sp)?;
                if let Object::Integer(sp) = resolved_sp {
                    if sp >= 0 {
                        struct_parents.push((sp, raw_annot_id));
                    }
                }
            }
        }
        Ok(struct_parents)
    }

    fn lookup_number_tree(
        &mut self,
        root_id: Option<ObjectId>,
        root_dict: &Dictionary,
        target_key: i64,
        nt_work: &mut usize,
    ) -> ExtractResult<Option<Object>> {
        let mut current_dict = root_dict.clone();
        let mut visited = HashSet::new();
        if let Some(id) = root_id {
            visited.insert(id);
        }

        for _depth in 0..MAX_NUMBER_TREE_DEPTH {
            *nt_work = nt_work.saturating_add(1);
            if *nt_work > MAX_NUMBER_TREE_WORK {
                return Err(ExtractError::Unsupported);
            }
            self.charge_work(1)?;

            if let Ok(raw_nums) = current_dict.get(b"Nums").cloned() {
                if let Some(found) = self.search_nums_array(raw_nums, target_key, nt_work)? {
                    return Ok(Some(found));
                }
            }

            let Ok(raw_kids) = current_dict.get(b"Kids").cloned() else {
                return Ok(None);
            };
            let (_, resolved_kids) = self.resolve_object(raw_kids)?;
            let kids = match resolved_kids {
                Object::Null => return Ok(None),
                Object::Array(items) => items,
                _ => return Err(ExtractError::Unsupported),
            };
            if kids.is_empty() {
                return Ok(None);
            }

            let mut lo = 0usize;
            let mut hi = kids.len() - 1;
            let mut next_node: Option<(Option<ObjectId>, Dictionary)> = None;
            while lo <= hi {
                *nt_work = nt_work.saturating_add(1);
                if *nt_work > MAX_NUMBER_TREE_WORK {
                    return Err(ExtractError::Unsupported);
                }
                let mid = lo + (hi - lo) / 2;
                let (kid_id, kid_obj) = self.resolve_object(kids[mid].clone())?;
                let Object::Dictionary(kid_dict) = kid_obj else {
                    return Err(ExtractError::Unsupported);
                };
                let (limit_lo, limit_hi) = self.read_number_tree_limits(&kid_dict)?;
                if target_key < limit_lo {
                    if mid == 0 {
                        break;
                    }
                    hi = mid - 1;
                } else if target_key > limit_hi {
                    lo = mid + 1;
                } else {
                    next_node = Some((kid_id, kid_dict));
                    break;
                }
            }

            let Some((next_id, next_dict)) = next_node else {
                return Ok(None);
            };
            if let Some(id) = next_id {
                if !visited.insert(id) {
                    return Err(ExtractError::Unsupported);
                }
            }
            current_dict = next_dict;
        }

        Err(ExtractError::Unsupported)
    }

    fn read_number_tree_limits(&mut self, node: &Dictionary) -> ExtractResult<(i64, i64)> {
        let raw_limits = node
            .get(b"Limits")
            .cloned()
            .map_err(|_| ExtractError::Unsupported)?;
        let (_, resolved) = self.resolve_object(raw_limits)?;
        let Object::Array(items) = resolved else {
            return Err(ExtractError::Unsupported);
        };
        if items.len() != 2 {
            return Err(ExtractError::Unsupported);
        }
        let (_, first) = self.resolve_object(items[0].clone())?;
        let (_, second) = self.resolve_object(items[1].clone())?;
        let (Object::Integer(lo), Object::Integer(hi)) = (first, second) else {
            return Err(ExtractError::Unsupported);
        };
        if lo > hi {
            return Err(ExtractError::Unsupported);
        }
        Ok((lo, hi))
    }

    fn search_nums_array(
        &mut self,
        raw_nums: Object,
        target_key: i64,
        nt_work: &mut usize,
    ) -> ExtractResult<Option<Object>> {
        let (_, resolved_nums) = self.resolve_object(raw_nums)?;
        let nums = match resolved_nums {
            Object::Null => return Ok(None),
            Object::Array(items) => items,
            _ => return Err(ExtractError::Unsupported),
        };
        if nums.len() % 2 != 0 {
            return Err(ExtractError::Unsupported);
        }
        let pair_count = nums.len() / 2;
        if pair_count == 0 {
            return Ok(None);
        }

        // Binary search over sorted /Nums pairs (O(log N) indirect key loads).
        let mut lo = 0usize;
        let mut hi = pair_count - 1;
        while lo <= hi {
            *nt_work = nt_work.saturating_add(1);
            if *nt_work > MAX_NUMBER_TREE_WORK {
                return Err(ExtractError::Unsupported);
            }
            let mid = lo + (hi - lo) / 2;
            let key_obj = self.resolve_object(nums[mid * 2].clone())?.1;
            let Object::Integer(current_key) = key_obj else {
                return Err(ExtractError::Unsupported);
            };
            if target_key < current_key {
                if mid == 0 {
                    break;
                }
                hi = mid - 1;
            } else if target_key > current_key {
                lo = mid + 1;
            } else {
                return Ok(Some(nums[mid * 2 + 1].clone()));
            }
        }

        // Zero-I/O fallback for direct integer keys in non-conforming unsorted /Nums.
        if pair_count <= MAX_NUMBER_TREE_WORK {
            for pair in nums.chunks_exact(2) {
                if matches!(pair[0], Object::Integer(k) if k == target_key) {
                    return Ok(Some(pair[1].clone()));
                }
            }
        }
        Ok(None)
    }

    fn load_role_map(&mut self) -> ExtractResult<()> {
        let Ok(raw_map) = self.root_dict.get(b"RoleMap").cloned() else {
            return Ok(());
        };
        let (_, resolved) = self.resolve_object(raw_map)?;
        let Object::Dictionary(dict) = resolved else {
            return Ok(());
        };
        if dict.len() > MAX_MAP_ENTRIES {
            return Err(ExtractError::Unsupported);
        }
        for (key, value) in dict.iter() {
            self.charge_work(1)?;
            let (_, resolved_val) = self.resolve_object(value.clone())?;
            if let Object::Name(mapped) = resolved_val {
                self.role_map.insert(key.clone(), mapped);
            }
        }
        Ok(())
    }

    fn ensure_class_map_loaded(&mut self) -> ExtractResult<()> {
        if self.class_map_loaded {
            return Ok(());
        }
        self.class_map_loaded = true;
        let Ok(raw_map) = self.root_dict.get(b"ClassMap").cloned() else {
            return Ok(());
        };
        let (_, resolved) = self.resolve_object(raw_map)?;
        if let Object::Dictionary(dict) = resolved {
            if dict.len() > MAX_MAP_ENTRIES {
                return Err(ExtractError::Unsupported);
            }
            self.class_map = Some(dict);
        }
        Ok(())
    }

    fn load_namespace(&mut self, ns_id: ObjectId) -> ExtractResult<Option<ObjectId>> {
        let (canonical_id, obj) = self.resolve_ref_checked(ns_id)?;
        if self.namespaces.contains_key(&canonical_id) {
            return Ok(Some(canonical_id));
        }
        if self.namespaces.len() >= MAX_MAP_ENTRIES {
            return Err(ExtractError::Unsupported);
        }
        let Object::Dictionary(dict) = obj else {
            return Ok(None);
        };
        let ns_uri = match dict.get(b"NS").ok().cloned() {
            Some(raw) => {
                let (_, resolved) = self.resolve_object(raw)?;
                pdf_string_to_text(&resolved)
            }
            None => None,
        };
        let is_standard_pdf17 = ns_uri.as_deref() == Some(PDF17_STANDARD_NAMESPACE);
        let is_standard_pdf20 = ns_uri.as_deref() == Some(PDF20_STANDARD_NAMESPACE);
        let mut role_map = HashMap::new();
        if let Ok(raw_rm) = dict.get(b"RoleMapNS").cloned() {
            let (_, resolved_rm) = self.resolve_object(raw_rm)?;
            if let Object::Dictionary(rm_dict) = resolved_rm {
                if rm_dict.len() > MAX_MAP_ENTRIES {
                    return Err(ExtractError::Unsupported);
                }
                for (key, value) in rm_dict.iter() {
                    self.charge_work(1)?;
                    let (_, resolved_val) = self.resolve_object(value.clone())?;
                    match resolved_val {
                        Object::Name(mapped) => {
                            role_map.insert(key.clone(), NamespaceRoleTarget::Standard(mapped));
                        }
                        Object::Array(items) if !items.is_empty() => {
                            let (_, name_obj) = self.resolve_object(items[0].clone())?;
                            if let Object::Name(mapped) = name_obj {
                                let target_ns =
                                    items.get(1).and_then(|item| item.as_reference().ok());
                                role_map.insert(
                                    key.clone(),
                                    NamespaceRoleTarget::Mapped(mapped, target_ns),
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        self.namespaces.insert(
            canonical_id,
            NamespaceInfo {
                is_standard_pdf17,
                is_standard_pdf20,
                role_map,
            },
        );
        Ok(Some(canonical_id))
    }

    fn walk_up_from_seed(&mut self, seed_id: ObjectId) -> ExtractResult<()> {
        let mut current_id = seed_id;
        let mut chain_seen = HashSet::new();
        let mut is_seed = true;

        for _depth in 0..=MAX_STRUCT_DEPTH {
            if !chain_seen.insert(current_id) {
                return Err(ExtractError::Unsupported);
            }
            if let Some(existing) = self.nodes.get_mut(&current_id) {
                if is_seed {
                    existing.seeded = true;
                }
                return Ok(());
            }
            if self.nodes.len() >= MAX_STRUCT_NODES {
                return Err(ExtractError::Unsupported);
            }

            let (canonical_id, obj) = self.resolve_ref_checked(current_id)?;
            if canonical_id != current_id {
                if !chain_seen.insert(canonical_id) {
                    return Err(ExtractError::Unsupported);
                }
                if let Some(existing) = self.nodes.get_mut(&canonical_id) {
                    if is_seed {
                        existing.seeded = true;
                    }
                    return Ok(());
                }
                current_id = canonical_id;
            }
            let Object::Dictionary(dict) = obj else {
                return Err(ExtractError::Unsupported);
            };

            let parent_link = self.classify_parent_link(&dict)?;
            self.nodes.insert(
                current_id,
                LoadedNode {
                    dict,
                    seeded: is_seed,
                },
            );

            match parent_link {
                ParentLink::Root => {
                    self.top_level_candidates.insert(current_id);
                    return Ok(());
                }
                ParentLink::Elem(parent_id) => {
                    self.children_by_parent
                        .entry(parent_id)
                        .or_default()
                        .insert(current_id);
                    current_id = parent_id;
                    is_seed = false;
                }
            }
        }

        // Depth limit exceeded.
        Err(ExtractError::Unsupported)
    }

    fn classify_parent_link(&mut self, elem_dict: &Dictionary) -> ExtractResult<ParentLink> {
        let Ok(raw_parent) = elem_dict.get(b"P").cloned() else {
            return Ok(ParentLink::Root);
        };
        match raw_parent {
            Object::Null => Ok(ParentLink::Root),
            Object::Reference(parent_ref) => {
                let (parent_id, parent_obj) = self.resolve_ref_checked(parent_ref)?;
                if Some(parent_id) == self.root_id {
                    return Ok(ParentLink::Root);
                }
                match parent_obj {
                    Object::Null => Ok(ParentLink::Root),
                    Object::Dictionary(parent_dict) => {
                        if matches!(
                            parent_dict.get(b"Type").and_then(Object::as_name),
                            Ok(b"StructTreeRoot")
                        ) {
                            Ok(ParentLink::Root)
                        } else {
                            Ok(ParentLink::Elem(parent_id))
                        }
                    }
                    _ => Err(ExtractError::Unsupported),
                }
            }
            Object::Dictionary(parent_dict) => {
                if matches!(
                    parent_dict.get(b"Type").and_then(Object::as_name),
                    Ok(b"StructTreeRoot")
                ) {
                    Ok(ParentLink::Root)
                } else {
                    Err(ExtractError::Unsupported)
                }
            }
            _ => Err(ExtractError::Unsupported),
        }
    }

    fn resolve_kids_container(&mut self, dict: &Dictionary) -> ExtractResult<ResolvedKids> {
        let Ok(raw_k) = dict.get(b"K").cloned() else {
            return Ok(ResolvedKids::None);
        };
        match raw_k {
            Object::Null => Ok(ResolvedKids::None),
            Object::Array(items) => {
                if items.len() > MAX_KIDS_SCAN {
                    return Err(ExtractError::Unsupported);
                }
                Ok(ResolvedKids::Array(items))
            }
            Object::Reference(k_ref) => {
                // If k_ref is already known to be one of our active StructElem nodes,
                // keep it as a single child reference without re-fetching.
                if self.alias_to_canonical.contains_key(&k_ref) {
                    return Ok(ResolvedKids::Single(Object::Reference(k_ref)));
                }
                let (_, resolved) = self.resolve_ref_checked(k_ref)?;
                match resolved {
                    Object::Null => Ok(ResolvedKids::None),
                    Object::Array(items) => {
                        if items.len() > MAX_KIDS_SCAN {
                            return Err(ExtractError::Unsupported);
                        }
                        Ok(ResolvedKids::Array(items))
                    }
                    _ => Ok(ResolvedKids::Single(Object::Reference(k_ref))),
                }
            }
            other => Ok(ResolvedKids::Single(other)),
        }
    }

    fn serialize_root_children(&mut self) -> ExtractResult<Vec<StructureChild>> {
        let root_dict = std::mem::take(&mut self.root_dict);
        let resolved_k = self.resolve_kids_container(&root_dict);
        self.root_dict = root_dict;
        let resolved_k = resolved_k?;
        let items = match resolved_k {
            ResolvedKids::None => return Ok(Vec::new()),
            ResolvedKids::Single(item) => vec![item],
            ResolvedKids::Array(items) => items,
        };

        let mut emitted_top = HashSet::new();
        let mut active_stack = HashSet::new();
        let mut children = Vec::new();
        self.charge_emitted_node()?; // Root node
        self.charge_json_bytes(48)?; // {"kind":"structure","tree":{"role":"Root","children":[]}}

        for item in items {
            self.charge_work(1)?;
            let Object::Reference(kid_ref) = item else {
                if matches!(item, Object::Dictionary(_)) {
                    return Err(ExtractError::Unsupported);
                }
                continue;
            };
            let Some(&canonical_id) = self.alias_to_canonical.get(&kid_ref) else {
                continue;
            };
            if !self.top_level_candidates.contains(&canonical_id) {
                continue;
            }
            if !emitted_top.insert(canonical_id) {
                continue;
            }
            let child_val = self.serialize_elem(canonical_id, 1, &mut active_stack)?;
            children.push(StructureChild::Elem(Box::new(child_val)));
        }
        Ok(children)
    }

    fn serialize_elem(
        &mut self,
        elem_id: ObjectId,
        depth: usize,
        active_stack: &mut HashSet<ObjectId>,
    ) -> ExtractResult<StructureNode> {
        if depth > MAX_STRUCT_DEPTH {
            return Err(ExtractError::Unsupported);
        }
        if !active_stack.insert(elem_id) {
            return Err(ExtractError::Unsupported);
        }
        self.charge_emitted_node()?;
        self.charge_work(1)?;

        // Temporarily take ownership of the node and its child/seed sets to avoid
        // cloning `Dictionary` and `HashSet` per element; restore them on exit.
        let loaded = self
            .nodes
            .remove(&elem_id)
            .ok_or(ExtractError::Unsupported)?;
        let expected_children = self.children_by_parent.remove(&elem_id);

        let result = (|| -> ExtractResult<StructureNode> {
            let elem_pg = self.extract_page_ref(&loaded.dict);
            let elem_pg_matches = elem_pg.is_some_and(|pg| self.matches_this_page_ref(pg));

            let kids = self.collect_elem_kids(
                elem_id,
                &loaded.dict,
                elem_pg,
                elem_pg_matches,
                loaded.seeded,
                expected_children.as_ref(),
            )?;
            let mut serialized_children = Vec::new();
            let mut emitted_child_elems = HashSet::new();

            for kid in kids {
                match kid {
                    KidItem::ChildElem(child_id) => {
                        if !emitted_child_elems.insert(child_id) {
                            continue;
                        }
                        let child_val = self.serialize_elem(child_id, depth + 1, active_stack)?;
                        serialized_children.push(StructureChild::Elem(Box::new(child_val)));
                    }
                    KidItem::Content(mcid) => {
                        self.charge_emitted_node()?;
                        let id = format!("{}_mc{}", self.page_id_prefix, mcid);
                        self.charge_json_bytes(32 + id.len())?;
                        serialized_children.push(StructureChild::Leaf {
                            kind: "content",
                            id,
                        });
                    }
                    KidItem::Objr(obj_ref) => {
                        self.charge_emitted_node()?;
                        if let Some(&canonical_annot_id) = self.page_annot_canonical.get(&obj_ref) {
                            let id = format!(
                                "{ANNOTATION_ID_PREFIX}{}",
                                format_pdfjs_annotation_ref(canonical_annot_id)
                            );
                            self.charge_json_bytes(36 + id.len())?;
                            serialized_children.push(StructureChild::Leaf {
                                kind: "annotation",
                                id,
                            });
                        } else {
                            let id = format_pdfjs_annotation_ref(obj_ref);
                            self.charge_json_bytes(32 + id.len())?;
                            serialized_children.push(StructureChild::Leaf { kind: "object", id });
                        }
                    }
                    KidItem::InlineElem(inline_dict) => {
                        let child_val = self.serialize_inline_elem(&inline_dict, depth + 1)?;
                        serialized_children.push(StructureChild::Elem(Box::new(child_val)));
                    }
                    KidItem::UnresolvedRef(_) => {}
                }
            }

            self.build_node(&loaded.dict, serialized_children)
        })();

        self.nodes.insert(elem_id, loaded);
        if let Some(children_set) = expected_children {
            self.children_by_parent.insert(elem_id, children_set);
        }
        active_stack.remove(&elem_id);
        result
    }

    fn serialize_inline_elem(
        &mut self,
        dict: &Dictionary,
        depth: usize,
    ) -> ExtractResult<StructureNode> {
        if depth > MAX_STRUCT_DEPTH {
            return Err(ExtractError::Unsupported);
        }
        self.charge_emitted_node()?;
        self.charge_work(1)?;

        let elem_pg = self.extract_page_ref(dict);
        let elem_pg_matches = elem_pg.is_some_and(|pg| self.matches_this_page_ref(pg));
        let resolved_k = self.resolve_kids_container(dict)?;
        let raw_items = match resolved_k {
            ResolvedKids::None => Vec::new(),
            ResolvedKids::Single(item) => vec![item],
            ResolvedKids::Array(items) => items,
        };
        let mut serialized_children = Vec::new();
        for item in raw_items {
            self.charge_work(1)?;
            match item {
                Object::Integer(mcid) if elem_pg_matches && mcid >= 0 => {
                    self.charge_emitted_node()?;
                    let id = format!("{}_mc{}", self.page_id_prefix, mcid);
                    self.charge_json_bytes(32 + id.len())?;
                    serialized_children.push(StructureChild::Leaf {
                        kind: "content",
                        id,
                    });
                }
                Object::Dictionary(d) => {
                    if let Some(kid_item) = self.classify_kid_dict(d, elem_pg)? {
                        match kid_item {
                            KidItem::Content(mcid) => {
                                self.charge_emitted_node()?;
                                let id = format!("{}_mc{}", self.page_id_prefix, mcid);
                                self.charge_json_bytes(32 + id.len())?;
                                serialized_children.push(StructureChild::Leaf {
                                    kind: "content",
                                    id,
                                });
                            }
                            KidItem::Objr(obj_ref) => {
                                self.charge_emitted_node()?;
                                if let Some(&canonical_annot_id) =
                                    self.page_annot_canonical.get(&obj_ref)
                                {
                                    let id = format!(
                                        "{ANNOTATION_ID_PREFIX}{}",
                                        format_pdfjs_annotation_ref(canonical_annot_id)
                                    );
                                    self.charge_json_bytes(36 + id.len())?;
                                    serialized_children.push(StructureChild::Leaf {
                                        kind: "annotation",
                                        id,
                                    });
                                } else {
                                    let id = format_pdfjs_annotation_ref(obj_ref);
                                    self.charge_json_bytes(32 + id.len())?;
                                    serialized_children
                                        .push(StructureChild::Leaf { kind: "object", id });
                                }
                            }
                            KidItem::InlineElem(sub_dict) => {
                                serialized_children.push(StructureChild::Elem(Box::new(
                                    self.serialize_inline_elem(&sub_dict, depth + 1)?,
                                )));
                            }
                            KidItem::ChildElem(_) | KidItem::UnresolvedRef(_) => {}
                        }
                    }
                }
                _ => {}
            }
        }
        self.build_node(dict, serialized_children)
    }

    fn collect_elem_kids(
        &mut self,
        elem_id: ObjectId,
        dict: &Dictionary,
        elem_pg: Option<ObjectId>,
        elem_pg_matches: bool,
        seeded: bool,
        expected_children: Option<&HashSet<ObjectId>>,
    ) -> ExtractResult<Vec<KidItem>> {
        let resolved_k = self.resolve_kids_container(dict)?;
        let raw_items = match resolved_k {
            ResolvedKids::None => return Ok(Vec::new()),
            ResolvedKids::Single(item) => vec![item],
            ResolvedKids::Array(items) => items,
        };

        let mut expectations = self.seed_expectations.remove(&elem_id).unwrap_or_default();
        let remaining_mcids = &mut expectations.mcids;
        let remaining_annots = &mut expectations.annots;

        let mut items = Vec::with_capacity(raw_items.len().min(64));
        for raw in raw_items {
            self.charge_work(1)?;
            match raw {
                Object::Null => {}
                Object::Integer(mcid) => {
                    if elem_pg_matches && mcid >= 0 {
                        remaining_mcids.remove(&mcid);
                        items.push(KidItem::Content(mcid));
                    }
                }
                Object::Dictionary(kid_dict) => {
                    if let Some(classified) = self.classify_kid_dict(kid_dict, elem_pg)? {
                        match &classified {
                            KidItem::Content(mcid) => {
                                remaining_mcids.remove(mcid);
                            }
                            KidItem::Objr(obj_ref) => {
                                if let Some(canonical) = self.page_annot_canonical.get(obj_ref) {
                                    remaining_annots.remove(canonical);
                                }
                                remaining_annots.remove(obj_ref);
                            }
                            _ => {}
                        }
                        items.push(classified);
                    }
                }
                Object::Reference(kid_ref) => {
                    if let Some(&canonical_id) = self.alias_to_canonical.get(&kid_ref) {
                        if expected_children.is_some_and(|set| set.contains(&canonical_id)) {
                            items.push(KidItem::ChildElem(canonical_id));
                            continue;
                        }
                    }
                    if seeded {
                        items.push(KidItem::UnresolvedRef(kid_ref));
                    }
                }
                _ => {}
            }
        }

        // Only if this ParentTree-seeded element still has unmatched expected
        // MCIDs or annotation OBJRs, lazily probe unresolved indirect /K entries
        // (for indirect MCR / OBJR / integer MCID objects) without walking other pages.
        if seeded && (!remaining_mcids.is_empty() || !remaining_annots.is_empty()) {
            let mut probes = 0usize;
            for slot in &mut items {
                if remaining_mcids.is_empty() && remaining_annots.is_empty() {
                    break;
                }
                let KidItem::UnresolvedRef(kid_ref) = *slot else {
                    continue;
                };
                probes += 1;
                if probes > MAX_UNRESOLVED_K_PROBES_PER_ELEM {
                    return Err(ExtractError::Unsupported);
                }
                let (_, resolved) = self.resolve_ref_checked(kid_ref)?;
                match resolved {
                    Object::Integer(mcid) if elem_pg_matches && mcid >= 0 => {
                        remaining_mcids.remove(&mcid);
                        *slot = KidItem::Content(mcid);
                    }
                    Object::Dictionary(kid_dict) => {
                        let is_mcr_or_objr = matches!(
                            kid_dict.get(b"Type").and_then(Object::as_name),
                            Ok(b"MCR" | b"OBJR")
                        );
                        if is_mcr_or_objr {
                            if let Some(classified) = self.classify_kid_dict(kid_dict, elem_pg)? {
                                match &classified {
                                    KidItem::Content(mcid) => {
                                        remaining_mcids.remove(mcid);
                                    }
                                    KidItem::Objr(obj_ref) => {
                                        if let Some(canonical) =
                                            self.page_annot_canonical.get(obj_ref)
                                        {
                                            remaining_annots.remove(canonical);
                                        }
                                        remaining_annots.remove(obj_ref);
                                    }
                                    _ => {}
                                }
                                *slot = classified;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        Ok(items)
    }

    fn classify_kid_dict(
        &mut self,
        kid_dict: Dictionary,
        parent_pg: Option<ObjectId>,
    ) -> ExtractResult<Option<KidItem>> {
        let effective_pg = self.extract_page_ref(&kid_dict).or(parent_pg);
        let type_name = match kid_dict.get(b"Type").ok().cloned() {
            Some(raw) => match self.resolve_object(raw)?.1 {
                Object::Name(name) => Some(name),
                _ => None,
            },
            None => None,
        };
        match type_name.as_deref() {
            Some(b"MCR") => {
                if !effective_pg.is_some_and(|pg| self.matches_this_page_ref(pg)) {
                    return Ok(None);
                }
                let Ok(raw_mcid) = kid_dict.get(b"MCID").cloned() else {
                    return Ok(None);
                };
                match self.resolve_object(raw_mcid)?.1 {
                    Object::Integer(mcid) if mcid >= 0 => Ok(Some(KidItem::Content(mcid))),
                    _ => Ok(None),
                }
            }
            Some(b"OBJR") => {
                if !effective_pg.is_some_and(|pg| self.matches_this_page_ref(pg)) {
                    return Ok(None);
                }
                let Ok(Object::Reference(obj_ref)) = kid_dict.get(b"Obj") else {
                    return Ok(None);
                };
                Ok(Some(KidItem::Objr(*obj_ref)))
            }
            _ => Ok(Some(KidItem::InlineElem(kid_dict))),
        }
    }

    fn resolve_role(&mut self, dict: &Dictionary) -> ExtractResult<String> {
        let raw_name = match dict.get(b"S").ok().cloned() {
            Some(raw) => match self.resolve_object(raw)?.1 {
                Object::Name(name) => name,
                _ => return Ok(String::new()),
            },
            None => return Ok(String::new()),
        };

        // Check PDF 2.0 /NS namespace role mapping if present.
        if let Ok(&Object::Reference(ns_ref)) = dict.get(b"NS") {
            if let Some(mut ns_id) = self.load_namespace(ns_ref)? {
                let mut current_role = raw_name.clone();
                let mut visited = HashSet::new();
                for _ in 0..MAX_ROLE_HOPS {
                    if !visited.insert((ns_id, current_role.clone())) {
                        return Err(ExtractError::Unsupported);
                    }
                    let Some(info) = self.namespaces.get(&ns_id) else {
                        break;
                    };
                    if info.is_standard_pdf20 {
                        return Ok(String::from_utf8_lossy(&current_role).into_owned());
                    }
                    if info.is_standard_pdf17 {
                        return self.resolve_role_map_chain(current_role);
                    }
                    match info.role_map.get(&current_role).cloned() {
                        Some(NamespaceRoleTarget::Standard(mapped)) => {
                            return self.resolve_role_map_chain(mapped);
                        }
                        Some(NamespaceRoleTarget::Mapped(mapped, Some(next_ns_ref))) => {
                            current_role = mapped;
                            match self.load_namespace(next_ns_ref)? {
                                Some(next_ns_id) => ns_id = next_ns_id,
                                None => {
                                    return Ok(String::from_utf8_lossy(&current_role).into_owned());
                                }
                            }
                        }
                        Some(NamespaceRoleTarget::Mapped(mapped, None)) => {
                            return self.resolve_role_map_chain(mapped);
                        }
                        None => {
                            return Ok(String::from_utf8_lossy(&current_role).into_owned());
                        }
                    }
                }
                return Err(ExtractError::Unsupported);
            }
        }

        self.resolve_role_map_chain(raw_name)
    }

    fn resolve_role_map_chain(&self, initial: Vec<u8>) -> ExtractResult<String> {
        let mut current = initial;
        if is_standard_role(&current) {
            return Ok(String::from_utf8_lossy(&current).into_owned());
        }
        let mut seen = HashSet::new();
        for _ in 0..MAX_ROLE_HOPS {
            if !seen.insert(current.clone()) {
                return Err(ExtractError::Unsupported);
            }
            match self.role_map.get(&current) {
                Some(next) => {
                    current = next.clone();
                    if is_standard_role(&current) {
                        return Ok(String::from_utf8_lossy(&current).into_owned());
                    }
                }
                None => return Ok(String::from_utf8_lossy(&current).into_owned()),
            }
        }
        Err(ExtractError::Unsupported)
    }

    fn collect_attribute_dicts(
        &mut self,
        elem_dict: &Dictionary,
    ) -> ExtractResult<Vec<Dictionary>> {
        let mut out = Vec::new();
        let mut visited_refs = HashSet::new();

        // 1. Class attributes from /C via /ClassMap (lowest precedence).
        if let Ok(raw_c) = elem_dict.get(b"C").cloned() {
            self.ensure_class_map_loaded()?;
            if self.class_map.is_some() {
                let (_, resolved_c) = self.resolve_object(raw_c)?;
                let class_entries = match resolved_c {
                    Object::Name(name) => vec![Object::Name(name)],
                    Object::Array(items) => items,
                    _ => Vec::new(),
                };
                for entry in class_entries {
                    self.charge_work(1)?;
                    let (_, resolved_entry) = self.resolve_object(entry)?;
                    if let Object::Name(class_name) = resolved_entry {
                        let mapped = self
                            .class_map
                            .as_ref()
                            .and_then(|class_map| class_map.get(&class_name).ok().cloned());
                        if let Some(mapped) = mapped {
                            self.push_attribute_objects(mapped, &mut visited_refs, &mut out)?;
                        }
                    }
                }
            }
        }

        // 2. Direct attributes from /A (override /C in order).
        if let Ok(raw_a) = elem_dict.get(b"A").cloned() {
            self.push_attribute_objects(raw_a, &mut visited_refs, &mut out)?;
        }

        Ok(out)
    }

    fn push_attribute_objects(
        &mut self,
        root: Object,
        visited_refs: &mut HashSet<ObjectId>,
        out: &mut Vec<Dictionary>,
    ) -> ExtractResult<()> {
        let mut pending = vec![root];
        while let Some(item) = pending.pop() {
            self.charge_work(1)?;
            if out.len() >= MAX_ATTR_NODES_PER_ELEM || pending.len() > MAX_ATTR_NODES_PER_ELEM {
                return Err(ExtractError::Unsupported);
            }
            let value = match item {
                Object::Reference(id) => {
                    let (canonical_id, resolved) = self.resolve_ref_checked(id)?;
                    if !visited_refs.insert(canonical_id) {
                        continue;
                    }
                    resolved
                }
                other => other,
            };
            match value {
                Object::Dictionary(dict) => out.push(dict),
                Object::Stream(stream) => out.push(stream.dict),
                Object::Array(items) => {
                    for entry in items.into_iter().rev() {
                        if !matches!(entry, Object::Integer(_)) {
                            pending.push(entry);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn extract_table_and_bbox_attributes(
        &mut self,
        role: &str,
        attr_dicts: &[Dictionary],
    ) -> ExtractResult<(TableAttributes, Option<[f64; 4]>)> {
        let mut table = TableAttributes::default();
        let is_table_role = matches!(role, "Table" | "TH" | "TD");
        let mut bbox: Option<[f64; 4]> = None;
        let mut size_box: Option<[f64; 4]> = None;

        for attr in attr_dicts {
            self.charge_work(1)?;

            if let Ok(raw_bbox) = attr.get(b"BBox").cloned() {
                if let Some(rect) = self.read_normal_rect(raw_bbox)? {
                    bbox = Some(rect);
                }
            }
            if let (Ok(raw_w), Ok(raw_h)) =
                (attr.get(b"Width").cloned(), attr.get(b"Height").cloned())
            {
                if let (Some(w), Some(h)) = (
                    self.read_finite_number(raw_w)?,
                    self.read_finite_number(raw_h)?,
                ) {
                    if w > 0.0 && h > 0.0 {
                        size_box = Some([0.0, 0.0, written_real(w), written_real(h)]);
                    }
                }
            }

            if !is_table_role {
                continue;
            }
            let owner_is_table = match attr.get(b"O").ok().cloned() {
                Some(raw_o) => matches!(
                    self.resolve_object(raw_o)?.1,
                    Object::Name(ref name) if name == b"Table"
                ),
                None => false,
            };
            if !owner_is_table {
                continue;
            }

            if role == "Table" {
                if let Ok(raw_summary) = attr.get(b"Summary").cloned() {
                    let text = self.read_non_empty_string(raw_summary)?;
                    table.summary = text;
                }
                continue;
            }

            if let Ok(raw_row_span) = attr.get(b"RowSpan").cloned() {
                table.row_span = self.read_table_span(raw_row_span)?;
            }
            if let Ok(raw_col_span) = attr.get(b"ColSpan").cloned() {
                table.col_span = self.read_table_span(raw_col_span)?;
            }
            if let Ok(raw_headers) = attr.get(b"Headers").cloned() {
                table.headers = None;
                let (_, resolved) = self.resolve_object(raw_headers)?;
                if let Object::Array(items) = resolved {
                    if items.len() > MAX_HEADERS_PER_CELL {
                        return Err(ExtractError::Unsupported);
                    }
                    let mut ids = Vec::new();
                    for item in items {
                        self.charge_work(1)?;
                        if let Some(text) = self.read_string(item)? {
                            if !text.trim().is_empty() {
                                ids.push(text);
                            }
                        }
                    }
                    if !ids.is_empty() {
                        table.headers = Some(ids);
                    }
                }
            }
            if role == "TH" {
                if let Ok(raw_scope) = attr.get(b"Scope").cloned() {
                    table.scope = match self.resolve_object(raw_scope)?.1 {
                        Object::Name(ref name) if name == b"Row" => Some("Row"),
                        Object::Name(ref name) if name == b"Column" => Some("Column"),
                        Object::Name(ref name) if name == b"Both" => Some("Both"),
                        _ => None,
                    };
                }
                if let Ok(raw_short) = attr.get(b"Short").cloned() {
                    table.short = self.read_non_empty_string(raw_short)?;
                }
            }
        }

        Ok((table, bbox.or(size_box)))
    }

    fn read_table_span(&mut self, raw: Object) -> ExtractResult<Option<u32>> {
        match self.resolve_object(raw)?.1 {
            Object::Integer(n) if (2..=MAX_TABLE_SPAN).contains(&n) => Ok(Some(n as u32)),
            _ => Ok(None),
        }
    }

    fn read_finite_number(&mut self, raw: Object) -> ExtractResult<Option<f64>> {
        match self.resolve_object(raw)?.1 {
            Object::Integer(n) => Ok(Some(n as f64)),
            Object::Real(n) if n.is_finite() => Ok(Some(f64::from(n))),
            _ => Ok(None),
        }
    }

    fn read_normal_rect(&mut self, raw: Object) -> ExtractResult<Option<[f64; 4]>> {
        let (_, resolved) = self.resolve_object(raw)?;
        let Object::Array(items) = resolved else {
            return Ok(None);
        };
        if items.len() != 4 {
            return Ok(None);
        }
        let mut nums = [0.0_f64; 4];
        for (dst, item) in nums.iter_mut().zip(items) {
            let Some(val) = self.read_finite_number(item)? else {
                return Ok(None);
            };
            *dst = val;
        }
        let norm = |v: f64| {
            let r = written_real(v);
            if r == 0.0 {
                0.0
            } else {
                r
            }
        };
        let x1 = norm(nums[0].min(nums[2]));
        let y1 = norm(nums[1].min(nums[3]));
        let x2 = norm(nums[0].max(nums[2]));
        let y2 = norm(nums[1].max(nums[3]));
        Ok(Some([x1, y1, x2, y2]))
    }

    fn read_string(&mut self, raw: Object) -> ExtractResult<Option<String>> {
        let (_, resolved) = self.resolve_object(raw)?;
        Ok(pdf_string_to_text(&resolved))
    }

    fn read_non_empty_string(&mut self, raw: Object) -> ExtractResult<Option<String>> {
        Ok(self.read_string(raw)?.filter(|s| !s.is_empty()))
    }

    fn build_node(
        &mut self,
        dict: &Dictionary,
        children: Vec<StructureChild>,
    ) -> ExtractResult<StructureNode> {
        let role = self.resolve_role(dict)?;
        let attr_dicts = self.collect_attribute_dicts(dict)?;
        let (table, bbox) = self.extract_table_and_bbox_attributes(&role, &attr_dicts)?;

        self.charge_json_bytes(28 + role.len())?;

        let raw_alt = match dict.get(b"Alt").ok().cloned() {
            Some(raw) => self.read_string(raw)?,
            None => None,
        };
        let raw_actual = match dict.get(b"ActualText").ok().cloned() {
            Some(raw) => self.read_string(raw)?,
            None => None,
        };
        let alt = match (raw_alt, raw_actual) {
            (Some(alt), _) if !alt.trim().is_empty() => Some(alt),
            (_, Some(actual)) if !actual.trim().is_empty() => Some(actual),
            (Some(alt), _) if !alt.is_empty() => Some(alt),
            (_, Some(actual)) if !actual.is_empty() => Some(actual),
            _ => None,
        };
        if let Some(ref alt) = alt {
            self.charge_json_bytes(10 + alt.len())?;
        }

        let mut lang = None;
        if let Ok(raw_lang) = dict.get(b"Lang").cloned() {
            if let Some(value) = self.read_string(raw_lang)? {
                if !value.trim().is_empty() {
                    self.charge_json_bytes(11 + value.len())?;
                    lang = Some(value);
                }
            }
        }

        let mut struct_id = None;
        if role == "TH" {
            if let Ok(raw_id) = dict.get(b"ID").cloned() {
                if let Some(value) = self.read_non_empty_string(raw_id)? {
                    self.charge_json_bytes(15 + value.len())?;
                    struct_id = Some(value);
                }
            }
        }

        if let Some(ref summary) = table.summary {
            self.charge_json_bytes(14 + summary.len())?;
        }
        if table.row_span.is_some() {
            self.charge_json_bytes(16)?;
        }
        if table.col_span.is_some() {
            self.charge_json_bytes(16)?;
        }
        if let Some(ref headers) = table.headers {
            let extra: usize = headers.iter().map(|h| h.len() + 3).sum();
            self.charge_json_bytes(14 + extra)?;
        }
        if let Some(scope) = table.scope {
            self.charge_json_bytes(12 + scope.len())?;
        }
        if let Some(ref short) = table.short {
            self.charge_json_bytes(12 + short.len())?;
        }
        if bbox.is_some() {
            self.charge_json_bytes(48)?;
        }

        Ok(StructureNode {
            role,
            children,
            alt,
            lang,
            struct_id,
            summary: table.summary,
            row_span: table.row_span,
            col_span: table.col_span,
            headers: table.headers,
            scope: table.scope,
            short: table.short,
            bbox,
        })
    }
}

fn is_standard_role(name: &[u8]) -> bool {
    if matches!(
        name,
        b"Document"
            | b"DocumentFragment"
            | b"Part"
            | b"Art"
            | b"Sect"
            | b"Div"
            | b"Aside"
            | b"BlockQuote"
            | b"Caption"
            | b"TOC"
            | b"TOCI"
            | b"Index"
            | b"NonStruct"
            | b"Private"
            | b"P"
            | b"H"
            | b"Title"
            | b"L"
            | b"LI"
            | b"Lbl"
            | b"LBody"
            | b"Table"
            | b"TR"
            | b"TH"
            | b"TD"
            | b"THead"
            | b"TBody"
            | b"TFoot"
            | b"Span"
            | b"Quote"
            | b"Note"
            | b"FENote"
            | b"Reference"
            | b"BibEntry"
            | b"Code"
            | b"Em"
            | b"Strong"
            | b"Sub"
            | b"Link"
            | b"Annot"
            | b"Ruby"
            | b"RB"
            | b"RT"
            | b"RP"
            | b"Warichu"
            | b"WT"
            | b"WP"
            | b"Figure"
            | b"Formula"
            | b"Form"
            | b"Artifact"
    ) {
        return true;
    }
    // PDF 1.7 H1..H6 and PDF 2.0 H<n> (positive integer without leading zero).
    if let Some(rest) = name.strip_prefix(b"H") {
        return !rest.is_empty()
            && rest[0] != b'0'
            && rest.iter().all(|byte| byte.is_ascii_digit());
    }
    false
}

#[cfg(test)]
#[path = "viewer_structure_tests.rs"]
mod tests;
