//! Sparse single-page range loader for the native PDF viewer (op 52).
//!
//! Unlike `ScanCleanupSourceSession::open`, which eagerly loads every node in
//! the document page tree, `load_viewer_page_source` walks only the requested
//! page's branch through `TargetedLoader`, verifies the resolved `ObjectId`
//! against `PageTreeResolver` over the sparse tree, skips heavy page loading
//! when the page is immediately declined due to `/Annots` or `/Group`, and
//! otherwise loads `/Contents`, `/Resources`, optional content / output
//! intents, and `/Font` dictionary subgraphs (keeping all binary streams as
//! unread byte-range skeletons).

use super::{
    check_page_count_ceiling, corrupt, propagate_native_error, ByteSource, ObjectHeaders, Reader,
    SourcePdf, TargetedLoader, TargetedParts, XrefIndex,
};
use crate::types::{
    domain_error, page_tree_child_id, page_tree_damaged, page_tree_node_kind, PageTreeNodeKind,
    PageTreeResolver, PdfObjectSource, Result, PAGE_TREE_DEPTH_LIMIT, PDF_REFERENCE_LIMIT,
};
use evb_pdf_wasm_support::NativeErrorCode;
use lopdf::{Dictionary, Document, Object, ObjectId};
use serde::Deserialize;
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub num: u32,
    pub gen: u16,
}

const PAGE_GEOMETRY_INHERITED_KEYS: &[&[u8]] = &[b"MediaBox", b"CropBox", b"Rotate", b"UserUnit"];

const FONT_SHALLOW_KEYS: &[&[u8]] = &[
    b"Type",
    b"Subtype",
    b"BaseFont",
    b"Name",
    b"FirstChar",
    b"LastChar",
    b"Widths",
    b"DW",
    b"W",
    b"DW2",
    b"W2",
    b"FontBBox",
    b"FontMatrix",
    b"MissingWidth",
];

const FONT_DESCRIPTOR_KEYS: &[&[u8]] = &[
    b"Type",
    b"FontName",
    b"FontFamily",
    b"FontStretch",
    b"FontWeight",
    b"Flags",
    b"FontBBox",
    b"ItalicAngle",
    b"Ascent",
    b"Descent",
    b"Leading",
    b"CapHeight",
    b"XHeight",
    b"StemV",
    b"StemH",
    b"AvgWidth",
    b"MaxWidth",
    b"MissingWidth",
    b"CharSet",
];

const FONT_FILE_KEYS: &[&[u8]] = &[b"FontFile", b"FontFile2", b"FontFile3"];
const FONT_FILE_META_KEYS: &[&[u8]] = &[b"Subtype", b"Length1", b"Length2", b"Length3"];
const MAX_VIEWER_RESOURCE_FORM_DEPTH: usize = 16;
const MAX_VIEWER_FONT_DEPTH: usize = 8;
const MAX_VIEWER_CMAP_DEPTH: usize = 4;
use crate::viewer_text::MAX_RESOURCE_ENTRIES as MAX_VIEWER_TEXT_RESOURCE_ENTRIES;

#[path = "viewer_annotations.rs"]
pub mod annotations;
#[path = "viewer_appearances.rs"]
pub mod appearances;
#[path = "viewer_data.rs"]
pub mod data;
#[path = "viewer_flatten_readonly.rs"]
pub mod flatten_readonly;
#[path = "viewer_layers.rs"]
pub mod layers;
#[path = "viewer_session.rs"]
pub mod session;
#[path = "viewer_slice.rs"]
pub mod slice;
#[path = "viewer_structure.rs"]
pub mod structure;
pub use appearances::{read_viewer_slice, SliceHooks};
pub use data::{read_viewer_data, read_viewer_data_decrypting, ReaderQuery, ReaderQueryEnvelope};
pub use flatten_readonly::flatten_readonly_viewer_appearances;
pub use session::{
    SessionBytes, SessionOwnedBytes, ViewerEncryptionPolicy, ViewerIndexes, ViewerSourceSession,
};

const MAX_WIDGET_PARENT_DEPTH: usize = 32;

/// A field is inherited from the widget outwards. Parent links are the only
/// edges needed by both metadata queries and page appearance synthesis.
pub fn collect_widget_chain<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    widget_dict: &Dictionary,
    remaining: &mut usize,
) -> Result<Option<Vec<Dictionary>>> {
    let mut chain = vec![widget_dict.clone()];
    let mut seen = HashSet::new();
    let mut next_parent = widget_dict
        .get(b"Parent")
        .ok()
        .and_then(|v| v.as_reference().ok());

    for _ in 0..MAX_WIDGET_PARENT_DEPTH {
        let Some(parent_id) = next_parent else {
            return Ok(Some(chain));
        };
        if *remaining == 0 {
            return Ok(None);
        }
        *remaining -= 1;
        let resolved_id = target.resolve_object_id(parent_id)?;
        if !seen.insert(resolved_id) {
            return Ok(None);
        }
        let Some(Object::Dictionary(parent_dict)) =
            target.document.objects.get(&resolved_id).cloned()
        else {
            return Ok(Some(chain));
        };
        if matches!(
            parent_dict.get(b"Type").and_then(Object::as_name),
            Ok(b"Page" | b"Pages" | b"Catalog")
        ) {
            return Ok(Some(chain));
        }
        next_parent = parent_dict
            .get(b"Parent")
            .ok()
            .and_then(|v| v.as_reference().ok());
        chain.push(parent_dict);
    }

    Ok(next_parent.is_none().then_some(chain))
}

/// PDF null entries act like missing keys, including indirect nulls.
pub fn inherited_value<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    chain: &[Dictionary],
    key: &[u8],
) -> Result<Option<Object>> {
    for dict in chain {
        if let Ok(raw) = dict.get(key) {
            let value = target.ensure_resolved_object(raw.clone())?;
            if !value.is_null() {
                return Ok(Some(value));
            }
        }
    }
    Ok(None)
}

pub fn has_annotations(doc: &Document, page: &Dictionary) -> bool {
    page.get(b"Annots")
        .is_ok_and(|value| match doc.resolved(value) {
            Ok(Object::Null) => false,
            Ok(Object::Array(items)) => !items.is_empty(),
            _ => true,
        })
}

/// The display list must include every visible appearance or decline the page.
pub fn viewer_page_needs_appearance(doc: &Document, page: &Dictionary) -> bool {
    page_group_is_unsupported(doc, page) || has_annotations(doc, page)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PageRead<'a> {
    Geometry,
    SourceDpi,
    Text { annotations: bool },
    Paint,
    Image(&'a [u8]),
}

/// A reader and index over an in-memory document the viewer builds itself,
/// such as an edit's appearance; source documents read through a session.
pub fn viewer_index<S: ByteSource + ?Sized>(
    bytes: &S,
    len: u64,
    headers: ObjectHeaders,
) -> Result<(Reader<'_, S>, XrefIndex)> {
    let mut reader = Reader::new(bytes, len)?;
    reader.track_reals = false;
    reader.object_headers = headers;
    let index = reader.index()?;
    if index
        .trailer
        .get(b"Encrypt")
        .is_ok_and(|value| !matches!(value, Object::Null))
    {
        return Err(domain_error(
            NativeErrorCode::Encrypted,
            "Range-backed viewer reads require decrypted input",
        ));
    }
    Ok((reader, index))
}

/// Loads only the requested 1-based `page_number`'s page-tree branch,
/// `/Contents`, `/Resources` (including inherited `/Font` and descendant font
/// metadata/stream skeletons), and required catalog metadata (`OutputIntents`,
/// `OCProperties`) via `TargetedLoader`.
///
/// Encrypted PDFs are refused from the cross-reference index. Pages carrying
/// `/Annots` or `/Group` preserve those keys on the loaded page dictionary and
/// skip `/Contents`, `/Resources`, font, and catalog auxiliary loading so the
/// viewer can decline them without extra range reads.
pub fn load_viewer_page_source<S: ByteSource>(
    bytes: S,
    len: u64,
    page_number: u32,
) -> Result<(SourcePdf<SessionOwnedBytes<S>>, ObjectId)> {
    ViewerSourceSession::request(bytes, len)?.into_page(page_number, PageRead::Paint)
}

pub fn load_viewer_image_source<S: ByteSource>(
    bytes: S,
    len: u64,
    page_number: u32,
    resource_path: &[u8],
) -> Result<(SourcePdf<SessionOwnedBytes<S>>, ObjectId)> {
    ViewerSourceSession::request(bytes, len)?.into_page(page_number, PageRead::Image(resource_path))
}

pub fn load_viewer_page_text_source<S: ByteSource>(
    bytes: S,
    len: u64,
    page_number: u32,
    annotations: bool,
) -> Result<(SourcePdf<SessionOwnedBytes<S>>, ObjectId)> {
    ViewerSourceSession::request(bytes, len)?.into_page(page_number, PageRead::Text { annotations })
}

impl<S: ByteSource> ViewerSourceSession<S> {
    /// Sparsely loads `page_number` for `purpose` from the session's active
    /// backing (range-cached host source or decrypted plaintext buffer).
    pub fn page(
        &mut self,
        page_number: u32,
        purpose: PageRead<'_>,
    ) -> Result<(SourcePdf<SessionBytes<'_, S>>, ObjectId)> {
        let (source, len, indexes) = self.active_backing();
        let (parts, id) = read_page(&source, len, indexes, page_number, purpose)?;
        Ok((SourcePdf::from_targeted_parts(parts, source, len), id))
    }

    /// Like `page`, for a one-request session whose source the page keeps.
    pub fn into_page(
        self,
        page_number: u32,
        purpose: PageRead<'_>,
    ) -> Result<(SourcePdf<SessionOwnedBytes<S>>, ObjectId)> {
        let (source, len, mut indexes) = self.into_active_parts();
        let (parts, id) = read_page(&source, len, &mut indexes, page_number, purpose)?;
        Ok((SourcePdf::from_targeted_parts(parts, source, len), id))
    }
}

fn read_page<B: ByteSource + ?Sized>(
    bytes: &B,
    len: u64,
    indexes: &mut ViewerIndexes,
    page_number: u32,
    purpose: PageRead<'_>,
) -> Result<(TargetedParts, ObjectId)> {
    let (parts, verified_page_id) = {
        let headers = match purpose {
            PageRead::Geometry | PageRead::SourceDpi | PageRead::Text { .. } => {
                ObjectHeaders::Viewer
            }
            PageRead::Paint | PageRead::Image(_) => ObjectHeaders::Standard,
        };
        let (reader, index, object_streams) = indexes.reader(bytes, len, headers)?;
        let mut target = TargetedLoader::sharing_object_streams(&reader, index, object_streams);
        let (sparse_page_id, ancestors) = target.load_viewer_page_branch(page_number)?;

        // Final check: reuse the production `PageTreeResolver` over the sparse
        // tree to confirm exact routing, bounds, depth, and cycle checks.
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
        // Read just the array, never the referenced annotation dictionaries.
        if !matches!(
            purpose,
            PageRead::SourceDpi | PageRead::Text { annotations: false }
        ) {
            if let Ok(Object::Reference(id)) = target
                .document
                .get_dictionary(resolved_page_id)?
                .get(b"Annots")
            {
                target.resolve_object_id(*id)?;
            }
        }
        let checks_appearance = matches!(purpose, PageRead::Paint | PageRead::Image(_));
        if checks_appearance
            && !has_annotations(
                &target.document,
                target.document.get_dictionary(resolved_page_id)?,
            )
        {
            if let Ok(group_obj) = target
                .document
                .get_dictionary(resolved_page_id)?
                .get(b"Group")
                .cloned()
            {
                if let Some(Object::Dictionary(group)) = target.try_resolve_object(group_obj)? {
                    target.load_dict_keys_shallow(&group, &[b"Type", b"S", b"CS", b"I", b"K"])?;
                }
            }
        }

        let declined = checks_appearance
            && viewer_page_needs_appearance(
                &target.document,
                target.document.get_dictionary(resolved_page_id)?,
            );
        if !declined {
            if !matches!(purpose, PageRead::Image(_)) {
                for branch_id in ancestors
                    .iter()
                    .copied()
                    .chain(std::iter::once(resolved_page_id))
                {
                    let resolved_branch_id = target.resolve_object_id(branch_id)?;
                    target.load_direct_keys(resolved_branch_id, PAGE_GEOMETRY_INHERITED_KEYS)?;
                }
            }
            match purpose {
                PageRead::Geometry => {}
                PageRead::SourceDpi => {
                    target.load_oc_properties()?;
                    target.load_output_intents()?;
                    target.load_page_for_scan_cleanup(verified_page_id)?;
                }
                PageRead::Text { annotations } => {
                    let catalog = target.document.trailer.get(b"Root")?.as_reference()?;
                    let catalog = target.resolve_object_id(catalog)?;
                    target.load_direct_keys(catalog, &[b"Lang"])?;
                    target.load_viewer_page_text_objects(
                        resolved_page_id,
                        &ancestors,
                        annotations,
                    )?;
                }
                PageRead::Paint => {
                    target.load_output_intents()?;
                    target.load_oc_properties()?;
                    if let Ok(groups) = target
                        .document
                        .catalog()
                        .and_then(|catalog| catalog.get_deref(b"OCProperties", &target.document))
                        .and_then(Object::as_dict)
                        .and_then(|props| props.get(b"OCGs"))
                        .cloned()
                    {
                        target.load_value_shallow_refs(&groups)?;
                    }
                    target.load_page_for_scan_cleanup(verified_page_id)?;
                    target.load_viewer_page_fonts(resolved_page_id, &ancestors)?;
                }
                PageRead::Image(resource_path) => {
                    target.load_output_intents()?;
                    target.load_viewer_image_resource_path(
                        resolved_page_id,
                        &ancestors,
                        resource_path,
                    )?;
                }
            }
        }

        (target.into_parts(), verified_page_id)
    };

    Ok((parts, verified_page_id))
}

impl<'r, 'a, S: ByteSource + ?Sized> TargetedLoader<'r, 'a, S> {
    fn load_page_tree_node(&mut self, node_id: ObjectId) -> Result<(ObjectId, Dictionary)> {
        let mut current_id = node_id;
        let mut alias_hops = HashSet::new();
        for _ in 0..PDF_REFERENCE_LIMIT {
            if !alias_hops.insert(current_id) {
                return Err("PDF page tree contains a reference cycle".into());
            }
            self.ensure_object(current_id)?;
            match self.document.objects.get_mut(&current_id) {
                Some(Object::Reference(next_id)) => current_id = *next_id,
                Some(Object::Dictionary(dict)) => {
                    // Some producers omit /Type. Recover only unambiguous nodes
                    // in this disposable viewer tree, before both the sparse
                    // walk and PageTreeResolver inspect it. Never override a
                    // declared type or relax the writer's page-tree checks.
                    if matches!(dict.get(b"Type"), Err(_) | Ok(Object::Null)) {
                        match (dict.has(b"Kids"), dict.has(b"Count")) {
                            (true, true) => dict.set("Type", "Pages"),
                            (false, false)
                                if dict.has(b"Parent")
                                    && (dict.has(b"Contents")
                                        || dict.has(b"MediaBox")
                                        || dict.has(b"Resources")
                                        || dict.has(b"Annots")) =>
                            {
                                dict.set("Type", "Page");
                            }
                            _ => {}
                        }
                    }
                    return Ok((current_id, dict.clone()));
                }
                Some(_) => {
                    return Err(format!(
                        "PDF object {}R{} is not a dictionary",
                        current_id.0, current_id.1
                    )
                    .into())
                }
                None => {
                    return Err(
                        format!("Object {}R{} was not found", current_id.0, current_id.1).into(),
                    )
                }
            }
        }
        Err("PDF reference chain exceeded the dereference limit".into())
    }

    fn load_page_tree_count(&mut self, dict: &Dictionary) -> Result<u64> {
        let raw = dict.get(b"Count")?.clone();
        let resolved = self.ensure_resolved_object(raw)?;
        let count = resolved.as_i64()?;
        if count < 0 {
            return Err("PDF page tree /Count must not be negative".into());
        }
        u64::try_from(count).map_err(|_| "PDF page tree /Count is invalid".into())
    }

    pub fn viewer_root(&mut self) -> Result<(ObjectId, u32)> {
        let root_id = self
            .document
            .trailer
            .get(b"Root")?
            .as_reference()
            .map_err(|_| corrupt("PDF trailer /Root must be an indirect reference"))?;
        let catalog = self.resolve_dict_at(root_id)?;
        let root_pages_id = catalog
            .get(b"Pages")?
            .as_reference()
            .map_err(|_| "PDF catalog /Pages must be an indirect reference")?;
        let (_, root_pages) = self.load_page_tree_node(root_pages_id)?;
        if page_tree_node_kind(&root_pages)? != PageTreeNodeKind::Pages {
            return Err("PDF catalog /Pages must reference a /Pages node".into());
        }
        let root_count = self.load_page_tree_count(&root_pages)?;
        let page_count = u32::try_from(root_count)
            .map_err(|_| "PDF page count exceeds the supported integer range")?;
        check_page_count_ceiling(page_count as usize)?;
        Ok((root_pages_id, page_count))
    }

    pub fn load_viewer_page_branch(
        &mut self,
        page_number: u32,
    ) -> Result<(ObjectId, Vec<ObjectId>)> {
        let (root_pages_id, page_count) = self.viewer_root()?;
        if page_number == 0 || page_number > page_count {
            return Err(format!(
                "Page {page_number} is outside the document page range 1-{page_count}"
            )
            .into());
        }

        let mut seen_raw = HashSet::new();
        let mut seen_resolved = HashSet::new();
        let mut ancestors = Vec::new();
        let page_id = self.load_page_tree_node_for_index(
            root_pages_id,
            u64::from(page_number - 1),
            &mut seen_raw,
            &mut seen_resolved,
            0,
            &mut ancestors,
        )?;
        Ok((page_id, ancestors))
    }

    fn load_page_tree_node_for_index(
        &mut self,
        node_id: ObjectId,
        target_page_index: u64,
        seen_raw: &mut HashSet<ObjectId>,
        seen_resolved: &mut HashSet<ObjectId>,
        depth: usize,
        ancestors: &mut Vec<ObjectId>,
    ) -> Result<ObjectId> {
        if depth >= PAGE_TREE_DEPTH_LIMIT {
            return Err("PDF page tree exceeded the structural depth limit".into());
        }
        if !seen_raw.insert(node_id) {
            return Err("PDF page tree contains a reference cycle".into());
        }
        let (resolved_id, dictionary) = match self.load_page_tree_node(node_id) {
            Ok(node) => node,
            Err(error) => {
                seen_raw.remove(&node_id);
                return Err(error);
            }
        };
        if !seen_resolved.insert(resolved_id) {
            seen_raw.remove(&node_id);
            return Err("PDF page tree contains a reference cycle".into());
        }

        let result = self.load_page_tree_node_for_index_inner(
            node_id,
            &dictionary,
            target_page_index,
            seen_raw,
            seen_resolved,
            depth,
            ancestors,
        );

        seen_resolved.remove(&resolved_id);
        seen_raw.remove(&node_id);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn load_page_tree_node_for_index_inner(
        &mut self,
        node_id: ObjectId,
        dictionary: &Dictionary,
        target_page_index: u64,
        seen_raw: &mut HashSet<ObjectId>,
        seen_resolved: &mut HashSet<ObjectId>,
        depth: usize,
        ancestors: &mut Vec<ObjectId>,
    ) -> Result<ObjectId> {
        match page_tree_node_kind(dictionary)? {
            PageTreeNodeKind::Page => {
                if target_page_index == 0 {
                    Ok(node_id)
                } else {
                    Err("PDF page tree did not contain the requested page".into())
                }
            }
            PageTreeNodeKind::Pages => {
                let kids_raw = dictionary.get(b"Kids")?.clone();
                let kids = match self.ensure_resolved_object(kids_raw)? {
                    Object::Array(items) => items,
                    _ => return Err("PDF page tree /Kids must be an array".into()),
                };
                let declared_count = self.load_page_tree_count(dictionary)?;
                if target_page_index >= declared_count {
                    return Err("PDF page tree did not contain the requested page".into());
                }
                let count_matches_kids =
                    declared_count == u64::try_from(kids.len()).unwrap_or(u64::MAX);

                // Match `PageTreeResolver::page_id` flat direct indexing when
                // `/Count == /Kids.len()`, loading only the indexed child.
                if count_matches_kids {
                    if let Ok(kid_index) = usize::try_from(target_page_index) {
                        if let Some(kid) = kids.get(kid_index) {
                            let kid_id = page_tree_child_id(kid)?;
                            if seen_raw.contains(&kid_id) {
                                return Err("PDF page tree contains a reference cycle".into());
                            }
                            let (resolved_kid_id, kid_dict) = self.load_page_tree_node(kid_id)?;
                            if seen_resolved.contains(&resolved_kid_id) {
                                return Err("PDF page tree contains a reference cycle".into());
                            }
                            match page_tree_node_kind(&kid_dict)? {
                                PageTreeNodeKind::Page => {
                                    ancestors.push(node_id);
                                    return Ok(kid_id);
                                }
                                PageTreeNodeKind::Pages => {
                                    let kid_count = self.load_page_tree_count(&kid_dict)?;
                                    if kid_count == 1 {
                                        ancestors.push(node_id);
                                        return self.load_page_tree_node_for_index(
                                            kid_id,
                                            0,
                                            seen_raw,
                                            seen_resolved,
                                            depth + 1,
                                            ancestors,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }

                // Count-aware prefix walk for nested `/Pages` nodes or
                // non-unit children, failing closed on inconsistent counts.
                let mut skipped_pages = 0u64;
                let mut found = None;
                for (kid_index, kid) in kids.iter().enumerate() {
                    let kid_id = page_tree_child_id(kid)?;
                    let (resolved_kid_id, kid_dict) = self.load_page_tree_node(kid_id)?;
                    let kid_count = match page_tree_node_kind(&kid_dict)? {
                        PageTreeNodeKind::Page => 1,
                        PageTreeNodeKind::Pages => {
                            if seen_raw.contains(&kid_id)
                                || seen_resolved.contains(&resolved_kid_id)
                            {
                                return Err("PDF page tree contains a reference cycle".into());
                            }
                            self.load_page_tree_count(&kid_dict)?
                        }
                    };
                    let end = skipped_pages
                        .checked_add(kid_count)
                        .ok_or("PDF page tree page count overflow")?;
                    if end > declared_count {
                        return Err(format!(
                            "PDF page tree node {}R{} declared /Count {declared_count} but children exceed it ({end})",
                            node_id.0, node_id.1
                        )
                        .into());
                    }
                    if kid_index + 1 == kids.len() && end != declared_count {
                        return Err(format!(
                            "PDF page tree node {}R{} declared /Count {declared_count} but children total {end}",
                            node_id.0, node_id.1
                        )
                        .into());
                    }
                    if target_page_index < end {
                        found = Some((kid_id, target_page_index - skipped_pages));
                        break;
                    }
                    skipped_pages = end;
                }

                match found {
                    Some((kid_id, sub_index)) => {
                        ancestors.push(node_id);
                        self.load_page_tree_node_for_index(
                            kid_id,
                            sub_index,
                            seen_raw,
                            seen_resolved,
                            depth + 1,
                            ancestors,
                        )
                    }
                    None => Err("PDF page tree did not contain the requested page".into()),
                }
            }
        }
    }

    fn load_viewer_image_resource_path(
        &mut self,
        resolved_page_id: ObjectId,
        ancestors: &[ObjectId],
        resource_path: &[u8],
    ) -> Result<()> {
        // Resolve the nearest non-null inherited `/Resources` along the
        // page-to-root path, matching `resolve_inherited_object`.
        let mut current_resources: Option<Dictionary> = None;
        for node_id in std::iter::once(resolved_page_id).chain(ancestors.iter().copied().rev()) {
            let resolved_node_id = self.resolve_object_id(node_id)?;
            let raw_res = match self.document.objects.get(&resolved_node_id) {
                Some(Object::Dictionary(dict)) => dict.get(b"Resources").ok().cloned(),
                _ => None,
            };
            if let Some(raw_res) = raw_res {
                match self.try_resolve_object(raw_res)? {
                    Some(Object::Null) => continue,
                    Some(Object::Dictionary(dict)) => {
                        current_resources = Some(dict);
                        break;
                    }
                    _ => return Ok(()),
                }
            }
        }
        let Some(mut resources) = current_resources else {
            return Ok(());
        };

        let mut components = resource_path.split(|&c| c == b'/').peekable();
        for _ in 0..=MAX_FORM_DEPTH {
            let scope_cs = match resources.get(b"ColorSpace").cloned() {
                Ok(raw_cs) => match self.try_resolve_object(raw_cs)? {
                    Some(Object::Dictionary(cs_dict)) => {
                        self.load_dict_keys_shallow(
                            &cs_dict,
                            &[b"DefaultGray", b"DefaultRGB", b"DefaultCMYK"],
                        )?;
                        Some(cs_dict)
                    }
                    _ => None,
                },
                Err(_) => None,
            };

            let Some(name) = components.next() else {
                return Ok(());
            };
            if name.is_empty() {
                return Ok(());
            }
            let Ok(xobjects_raw) = resources.get(b"XObject").cloned() else {
                return Ok(());
            };
            let Some(Object::Dictionary(xobjects)) = self.try_resolve_object(xobjects_raw)? else {
                return Ok(());
            };
            let Ok(entry) = xobjects.get(name).cloned() else {
                return Ok(());
            };
            let Some(Object::Stream(stream)) = self.try_resolve_object(entry)? else {
                return Ok(());
            };
            let subtype = match stream.dict.get(b"Subtype").cloned() {
                Ok(raw) => match self.try_resolve_object(raw)? {
                    Some(Object::Name(n)) => Some(n),
                    _ => None,
                },
                Err(_) => None,
            };

            if components.peek().is_some() {
                if subtype.as_deref() != Some(b"Form") {
                    return Ok(());
                }
                let Ok(child_res) = stream.dict.get(b"Resources").cloned() else {
                    return Ok(());
                };
                match self.try_resolve_object(child_res)? {
                    Some(Object::Dictionary(dict)) => resources = dict,
                    _ => return Ok(()),
                }
            } else {
                self.load_viewer_target_image_dict(&stream.dict, scope_cs.as_ref(), true)?;
                return Ok(());
            }
        }
        Ok(())
    }

    fn load_viewer_color_space_for_image(
        &mut self,
        raw: &Object,
        scope_cs: Option<&Dictionary>,
        depth: u8,
        allow_indexed: bool,
    ) -> Result<()> {
        if depth > 2 {
            return Ok(());
        }
        self.load_value_shallow_refs(raw)?;
        let Some(resolved) = self.try_resolve_object(raw.clone())? else {
            return Ok(());
        };
        match resolved {
            Object::Name(name) if depth < 2 => {
                if !matches!(
                    name.as_slice(),
                    b"DeviceGray" | b"DeviceRGB" | b"DeviceCMYK"
                ) {
                    if let Some(named_cs) = scope_cs.and_then(|cs| cs.get(&name).ok()).cloned() {
                        self.load_viewer_color_space_for_image(
                            &named_cs,
                            scope_cs,
                            depth + 1,
                            allow_indexed,
                        )?;
                    }
                }
            }
            Object::Array(values) if allow_indexed && values.len() == 4 => {
                let is_indexed = self
                    .try_resolve_object(values[0].clone())?
                    .is_some_and(|o| matches!(o, Object::Name(n) if n == b"Indexed" || n == b"I"));
                if is_indexed {
                    self.load_viewer_color_space_for_image(&values[1], scope_cs, 1, false)?;
                    if let Some(Object::Stream(lookup_stream)) =
                        self.try_resolve_object(values[3].clone())?
                    {
                        self.load_stream_filters_for_scan_cleanup(&lookup_stream.dict)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn load_viewer_target_image_dict(
        &mut self,
        dict: &Dictionary,
        scope_cs: Option<&Dictionary>,
        follow_smask: bool,
    ) -> Result<()> {
        self.load_image_dict_for_scan_cleanup(dict, false)?;
        self.load_dict_keys_shallow(dict, &[b"Mask", b"Alternates", b"OPI", b"SMask"])?;
        if let Some(raw_cs) = dict
            .get(b"ColorSpace")
            .ok()
            .or_else(|| dict.get(b"CS").ok())
            .cloned()
        {
            self.load_viewer_color_space_for_image(&raw_cs, scope_cs, 0, true)?;
        }
        if follow_smask {
            if let Ok(raw_smask) = dict.get(b"SMask").cloned() {
                if let Some(Object::Stream(mask_stream)) = self.try_resolve_object(raw_smask)? {
                    self.load_viewer_target_image_dict(&mask_stream.dict, None, false)?;
                }
            }
        }
        Ok(())
    }

    fn load_viewer_page_fonts(
        &mut self,
        resolved_page_id: ObjectId,
        ancestors: &[ObjectId],
    ) -> Result<()> {
        let mut resource_objs = Vec::new();
        let mut seen_nodes = HashSet::new();
        let mut current = Some(resolved_page_id);
        while let Some(id) = current {
            if !seen_nodes.insert(id) {
                break;
            }
            let resolved_id = self.resolve_object_id(id)?;
            if resolved_id != id && !seen_nodes.insert(resolved_id) {
                break;
            }
            if let Some(Object::Dictionary(dict)) = self.document.objects.get(&resolved_id) {
                if let Ok(resources) = dict.get(b"Resources").cloned() {
                    resource_objs.push(resources);
                }
                current = dict
                    .get(b"Parent")
                    .ok()
                    .and_then(|value| value.as_reference().ok());
            } else {
                break;
            }
        }

        // If any top-down ancestor was not reached via `/Parent` (for example a
        // page omitting `/Parent`), load both its scan-cleanup resources and
        // fonts too.
        let mut extra_ancestor_resources = Vec::new();
        for &ancestor_id in ancestors.iter().rev() {
            let resolved_ancestor_id = self.resolve_object_id(ancestor_id)?;
            if !seen_nodes.insert(resolved_ancestor_id) {
                continue;
            }
            if let Some(Object::Dictionary(dict)) = self.document.objects.get(&resolved_ancestor_id)
            {
                if let Ok(resources) = dict.get(b"Resources").cloned() {
                    extra_ancestor_resources.push(resources.clone());
                    resource_objs.push(resources);
                }
            }
        }
        if !extra_ancestor_resources.is_empty() {
            let mut visited_scan_forms = HashSet::new();
            for resources in extra_ancestor_resources {
                self.load_resources_for_scan_cleanup(resources, &mut visited_scan_forms, 0)?;
            }
        }

        let mut visited_resources = HashSet::new();
        let mut visited_forms = HashSet::new();
        let mut visited_fonts = HashSet::new();
        let mut visited_descriptors = HashSet::new();
        for resources in resource_objs {
            self.load_resources_fonts_for_viewer(
                resources,
                &mut visited_resources,
                &mut visited_forms,
                &mut visited_fonts,
                &mut visited_descriptors,
                0,
            )?;
        }
        Ok(())
    }

    fn load_resources_fonts_for_viewer(
        &mut self,
        resources_obj: Object,
        visited_resources: &mut HashSet<ObjectId>,
        visited_forms: &mut HashSet<ObjectId>,
        visited_fonts: &mut HashSet<ObjectId>,
        visited_descriptors: &mut HashSet<ObjectId>,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_VIEWER_RESOURCE_FORM_DEPTH {
            return Ok(());
        }
        if let Some(res_id) = self.try_resolve_ref_id(&resources_obj)? {
            if !visited_resources.insert(res_id) {
                return Ok(());
            }
        }
        let Some(Object::Dictionary(resources)) = self.try_resolve_object(resources_obj)? else {
            return Ok(());
        };
        if let Ok(fonts_obj) = resources.get(b"Font").cloned() {
            if let Some(Object::Dictionary(fonts)) = self.try_resolve_object(fonts_obj)? {
                for (_, font_entry) in fonts {
                    self.load_font_dict_for_viewer(
                        font_entry,
                        visited_fonts,
                        visited_descriptors,
                        true,
                        0,
                    )?;
                }
            }
        }
        if let Ok(ext_g_state_obj) = resources.get(b"ExtGState").cloned() {
            if let Some(Object::Dictionary(states)) = self.try_resolve_object(ext_g_state_obj)? {
                for (_, entry) in states {
                    let Some(Object::Dictionary(state_dict)) = self.try_resolve_object(entry)?
                    else {
                        continue;
                    };
                    if let Ok(smask) = state_dict.get(b"SMask").cloned() {
                        if let Some(Object::Dictionary(smask_dict)) =
                            self.try_resolve_object(smask)?
                        {
                            if let Ok(g_obj) = smask_dict.get(b"G").cloned() {
                                let form_id = self.try_resolve_ref_id(&g_obj)?;
                                if let Some(Object::Stream(stream)) =
                                    self.try_resolve_object(g_obj)?
                                {
                                    let should_recurse = match form_id {
                                        Some(id) => visited_forms.insert(id),
                                        None => true,
                                    };
                                    if should_recurse {
                                        if let Ok(child_res) =
                                            stream.dict.get(b"Resources").cloned()
                                        {
                                            self.load_resources_fonts_for_viewer(
                                                child_res,
                                                visited_resources,
                                                visited_forms,
                                                visited_fonts,
                                                visited_descriptors,
                                                depth + 1,
                                            )?;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Ok(xobjects_obj) = resources.get(b"XObject").cloned() {
            if let Some(Object::Dictionary(xobjects)) = self.try_resolve_object(xobjects_obj)? {
                for (_, entry) in xobjects {
                    let form_id = self.try_resolve_ref_id(&entry)?;
                    let Some(Object::Stream(stream)) = self.try_resolve_object(entry)? else {
                        continue;
                    };
                    let is_form = match stream.dict.get(b"Subtype").cloned() {
                        Ok(raw) => matches!(
                            self.try_resolve_object(raw)?,
                            Some(Object::Name(name)) if name == b"Form"
                        ),
                        Err(_) => false,
                    };
                    if !is_form {
                        continue;
                    }
                    if let Some(id) = form_id {
                        if !visited_forms.insert(id) {
                            continue;
                        }
                    }
                    if let Ok(child_res) = stream.dict.get(b"Resources").cloned() {
                        self.load_resources_fonts_for_viewer(
                            child_res,
                            visited_resources,
                            visited_forms,
                            visited_fonts,
                            visited_descriptors,
                            depth + 1,
                        )?;
                    }
                }
            }
        }
        Ok(())
    }

    fn load_cmap_stream_skeleton(
        &mut self,
        dict: &Dictionary,
        visited_cmaps: &mut HashSet<ObjectId>,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_VIEWER_CMAP_DEPTH {
            return Ok(());
        }
        self.load_dict_keys_shallow(dict, &[b"Type", b"CMapName", b"WMode"])?;
        self.load_stream_filters_for_scan_cleanup(dict)?;
        if let Ok(cid_info_obj) = dict.get(b"CIDSystemInfo").cloned() {
            if let Some(Object::Dictionary(info)) = self.try_resolve_object(cid_info_obj)? {
                self.load_dict_keys_shallow(&info, &[b"Registry", b"Ordering", b"Supplement"])?;
            }
        }
        if let Ok(use_cmap_obj) = dict.get(b"UseCMap").cloned() {
            let cmap_id = self.try_resolve_ref_id(&use_cmap_obj)?;
            let should_recurse = match cmap_id {
                Some(id) => visited_cmaps.insert(id),
                None => true,
            };
            if should_recurse {
                if let Some(Object::Stream(parent_cmap)) = self.try_resolve_object(use_cmap_obj)? {
                    self.load_cmap_stream_skeleton(&parent_cmap.dict, visited_cmaps, depth + 1)?;
                }
            }
        }
        Ok(())
    }

    fn load_font_dict_for_viewer(
        &mut self,
        font_obj: Object,
        visited_fonts: &mut HashSet<ObjectId>,
        visited_descriptors: &mut HashSet<ObjectId>,
        load_font_programs: bool,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_VIEWER_FONT_DEPTH {
            return Ok(());
        }
        if let Some(font_id) = self.try_resolve_ref_id(&font_obj)? {
            if !visited_fonts.insert(font_id) {
                return Ok(());
            }
        }
        let Some(Object::Dictionary(font_dict)) = self.try_resolve_object(font_obj)? else {
            return Ok(());
        };
        self.load_dict_keys_shallow(&font_dict, FONT_SHALLOW_KEYS)?;

        if let Ok(cid_info_obj) = font_dict.get(b"CIDSystemInfo").cloned() {
            if let Some(Object::Dictionary(info)) = self.try_resolve_object(cid_info_obj)? {
                self.load_dict_keys_shallow(&info, &[b"Registry", b"Ordering", b"Supplement"])?;
            }
        }

        if let Ok(encoding_obj) = font_dict.get(b"Encoding").cloned() {
            match self.try_resolve_object(encoding_obj)? {
                Some(Object::Dictionary(enc)) => {
                    self.load_dict_keys_shallow(&enc, &[b"Type", b"BaseEncoding", b"Differences"])?;
                }
                Some(Object::Stream(cmap_stream)) => {
                    self.load_cmap_stream_skeleton(&cmap_stream.dict, &mut HashSet::new(), 0)?;
                }
                _ => {}
            }
        }

        if let Ok(to_unicode_obj) = font_dict.get(b"ToUnicode").cloned() {
            if let Some(Object::Stream(cmap_stream)) = self.try_resolve_object(to_unicode_obj)? {
                self.load_cmap_stream_skeleton(&cmap_stream.dict, &mut HashSet::new(), 0)?;
            }
        }

        if load_font_programs {
            if let Ok(cid_to_gid_obj) = font_dict.get(b"CIDToGIDMap").cloned() {
                if let Some(Object::Stream(map_stream)) = self.try_resolve_object(cid_to_gid_obj)? {
                    self.load_stream_filters_for_scan_cleanup(&map_stream.dict)?;
                }
            }
        }

        let needs_type1_builtin_encoding = !load_font_programs
            && crate::viewer_text::font_needs_builtin_ps_encoding_skeleton(
                &self.document,
                &font_dict,
            );
        if let Ok(descriptor_obj) = font_dict.get(b"FontDescriptor").cloned() {
            let desc_id = self.try_resolve_ref_id(&descriptor_obj)?;
            let should_load_desc = match desc_id {
                Some(id) => visited_descriptors.insert(id),
                None => true,
            };
            if should_load_desc || load_font_programs || needs_type1_builtin_encoding {
                if let Some(Object::Dictionary(descriptor)) =
                    self.try_resolve_object(descriptor_obj)?
                {
                    if should_load_desc {
                        self.load_dict_keys_shallow(&descriptor, FONT_DESCRIPTOR_KEYS)?;
                    }
                    if load_font_programs || needs_type1_builtin_encoding {
                        let keys: &[&[u8]] = if load_font_programs {
                            FONT_FILE_KEYS
                        } else {
                            &[b"FontFile", b"FontFile3"]
                        };
                        for &font_file_key in keys {
                            if let Ok(file_obj) = descriptor.get(font_file_key).cloned() {
                                if let Some(Object::Stream(stream)) =
                                    self.try_resolve_object(file_obj)?
                                {
                                    self.load_dict_keys_shallow(&stream.dict, FONT_FILE_META_KEYS)?;
                                    self.load_stream_filters_for_scan_cleanup(&stream.dict)?;
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Ok(descendants_obj) = font_dict.get(b"DescendantFonts").cloned() {
            if let Some(Object::Array(descendants)) = self.try_resolve_object(descendants_obj)? {
                for descendant in descendants {
                    self.load_font_dict_for_viewer(
                        descendant,
                        visited_fonts,
                        visited_descriptors,
                        load_font_programs,
                        depth + 1,
                    )?;
                }
            }
        }

        Ok(())
    }

    /// Sparsely loads page `/Contents`, the winning inherited `/Resources`
    /// text subgraph (skipping embedded font programs, Image `/SMask`/`/Mask`/
    /// `/ColorSpace`/`/ICCBased`, `/Pattern`, `/Shading`, and shadowed ancestor
    /// `/Resources`), and optionally visible annotation appearance metadata.
    fn load_viewer_page_text_objects(
        &mut self,
        resolved_page_id: ObjectId,
        ancestors: &[ObjectId],
        include_annotation_text: bool,
    ) -> Result<()> {
        if let Some(raw_contents) = self
            .document
            .objects
            .get(&resolved_page_id)
            .and_then(|obj| obj.as_dict().ok())
            .and_then(|dict| dict.get(b"Contents").ok())
            .cloned()
        {
            let mut visited_nodes = 0usize;
            let mut stream_count = 0usize;
            let mut active = HashSet::new();
            self.load_contents_stream_skeletons(
                raw_contents,
                &mut active,
                &mut visited_nodes,
                &mut stream_count,
                0,
            )?;
        }

        let mut visited_resources = HashSet::new();
        let mut visited_forms = HashSet::new();
        let mut visited_fonts = HashSet::new();
        let mut visited_descriptors = HashSet::new();

        for node_id in std::iter::once(resolved_page_id).chain(ancestors.iter().copied().rev()) {
            let resolved_node_id = self.resolve_object_id(node_id)?;
            let raw_res = match self.document.objects.get(&resolved_node_id) {
                Some(Object::Dictionary(dict)) => dict.get(b"Resources").ok().cloned(),
                _ => None,
            };
            let Some(raw_res) = raw_res else {
                continue;
            };
            match self.try_resolve_object(raw_res.clone())? {
                Some(Object::Null) => continue,
                Some(Object::Dictionary(_)) => {
                    self.load_resources_for_text(
                        raw_res,
                        &mut visited_resources,
                        &mut visited_forms,
                        &mut visited_fonts,
                        &mut visited_descriptors,
                        0,
                    )?;
                    break;
                }
                _ => break,
            }
        }

        if include_annotation_text {
            self.load_viewer_annotation_text_metadata(
                resolved_page_id,
                ancestors,
                &mut visited_resources,
                &mut visited_forms,
                &mut visited_fonts,
                &mut visited_descriptors,
            )?;
        }
        Ok(())
    }

    /// Sparsely loads visible annotation normal appearance metadata (`/F`, `/Rect`,
    /// `/AS`, active `/AP /N` stream header/bbox/matrix/filters, and its
    /// `/Resources` text subgraph) without reading stream body bytes,
    /// `Hidden`/`NoView` appearances, unselected `/AP /N` states, `/R`/`/D`
    /// appearances, or unrelated pages.
    fn load_viewer_annotation_text_metadata(
        &mut self,
        resolved_page_id: ObjectId,
        ancestors: &[ObjectId],
        visited_resources: &mut HashSet<ObjectId>,
        visited_forms: &mut HashSet<ObjectId>,
        visited_fonts: &mut HashSet<ObjectId>,
        visited_descriptors: &mut HashSet<ObjectId>,
    ) -> Result<()> {
        let mut annots_obj = None;
        for node_id in std::iter::once(resolved_page_id).chain(ancestors.iter().rev().copied()) {
            let resolved_node = self.resolve_object_id(node_id)?;
            if let Some(Object::Dictionary(dict)) = self.document.objects.get(&resolved_node) {
                if let Ok(raw) = dict.get(b"Annots").cloned() {
                    annots_obj = Some(raw);
                    break;
                }
            }
        }
        let Some(annots_obj) = annots_obj else {
            return Ok(());
        };
        let Some(Object::Array(annots)) = self.try_resolve_object(annots_obj)? else {
            return Ok(());
        };
        if annots.len() > crate::viewer_text::MAX_PAGE_ANNOTATIONS {
            return Ok(());
        }

        let mut loaded_appearances = 0usize;

        for annot_ref in annots {
            let Some(Object::Dictionary(annot_dict)) = self.try_resolve_object(annot_ref)? else {
                continue;
            };
            propagate_native_error(
                self.load_dict_keys_shallow(&annot_dict, &[b"F", b"Rect", b"AS"]),
            )?;

            if !crate::viewer_text::has_visible_rect(&self.document, &annot_dict) {
                continue;
            }

            let Ok(raw_ap) = annot_dict.get(b"AP").cloned() else {
                continue;
            };
            let Some(Object::Dictionary(ap_dict)) = self.try_resolve_object(raw_ap)? else {
                continue;
            };
            let Ok(raw_n) = ap_dict.get(b"N").cloned() else {
                continue;
            };
            let (appearance_stream_id, appearance_stream) = match self
                .try_resolve_object(raw_n.clone())?
            {
                Some(Object::Stream(stream)) => (self.try_resolve_ref_id(&raw_n)?, stream),
                Some(Object::Dictionary(state_dict)) => {
                    let Ok(raw_as) = annot_dict.get(b"AS").cloned() else {
                        continue;
                    };
                    let Some(Object::Name(state_name)) = self.try_resolve_object(raw_as)? else {
                        continue;
                    };
                    let Ok(raw_state) = state_dict.get(&state_name).cloned() else {
                        continue;
                    };
                    let state_id = self.try_resolve_ref_id(&raw_state)?;
                    let Some(Object::Stream(stream)) = self.try_resolve_object(raw_state)? else {
                        continue;
                    };
                    (state_id, stream)
                }
                _ => continue,
            };

            loaded_appearances += 1;
            if loaded_appearances > crate::viewer_text::MAX_ANNOTATION_APPEARANCES {
                break;
            }
            if let Some(id) = appearance_stream_id {
                visited_forms.insert(id);
            }

            propagate_native_error(self.load_dict_keys_shallow(
                &appearance_stream.dict,
                &[b"BBox", b"Matrix", b"Length"],
            ))?;
            propagate_native_error(
                self.load_stream_filters_for_scan_cleanup(&appearance_stream.dict),
            )?;
            if let Ok(res_obj) = appearance_stream.dict.get(b"Resources").cloned() {
                self.load_resources_for_text(
                    res_obj,
                    visited_resources,
                    visited_forms,
                    visited_fonts,
                    visited_descriptors,
                    0,
                )?;
            }
        }
        Ok(())
    }

    fn load_resources_for_text(
        &mut self,
        resources_obj: Object,
        visited_resources: &mut HashSet<ObjectId>,
        visited_forms: &mut HashSet<ObjectId>,
        visited_fonts: &mut HashSet<ObjectId>,
        visited_descriptors: &mut HashSet<ObjectId>,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_VIEWER_RESOURCE_FORM_DEPTH {
            return Ok(());
        }
        if let Some(res_id) = self.try_resolve_ref_id(&resources_obj)? {
            if !visited_resources.insert(res_id) {
                return Ok(());
            }
        }
        let Some(Object::Dictionary(resources)) = self.try_resolve_object(resources_obj)? else {
            return Ok(());
        };
        if let Ok(fonts_obj) = resources.get(b"Font").cloned() {
            if let Some(Object::Dictionary(fonts)) = self.try_resolve_object(fonts_obj)? {
                if fonts.len() <= MAX_VIEWER_TEXT_RESOURCE_ENTRIES {
                    for (_, font_entry) in fonts {
                        self.load_font_dict_for_viewer(
                            font_entry,
                            visited_fonts,
                            visited_descriptors,
                            false,
                            0,
                        )?;
                    }
                }
            }
        }
        if let Ok(ext_g_state_obj) = resources.get(b"ExtGState").cloned() {
            if let Some(Object::Dictionary(states)) = self.try_resolve_object(ext_g_state_obj)? {
                if states.len() <= MAX_VIEWER_TEXT_RESOURCE_ENTRIES {
                    for (_, entry) in states {
                        let Some(Object::Dictionary(state_dict)) =
                            self.try_resolve_object(entry)?
                        else {
                            continue;
                        };
                        if let Ok(font_obj) = state_dict.get(b"Font").cloned() {
                            propagate_native_error(
                                self.load_dict_keys_shallow(&state_dict, &[b"Font"]),
                            )?;
                            if let Some(Object::Array(items)) = self.try_resolve_object(font_obj)? {
                                if let Some(font_entry) = items.into_iter().next() {
                                    self.load_font_dict_for_viewer(
                                        font_entry,
                                        visited_fonts,
                                        visited_descriptors,
                                        false,
                                        0,
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Ok(props_obj) = resources.get(b"Properties").cloned() {
            if let Some(Object::Dictionary(props)) = self.try_resolve_object(props_obj)? {
                if props.len() <= MAX_VIEWER_TEXT_RESOURCE_ENTRIES {
                    for (_, entry) in props {
                        if let Some(Object::Dictionary(prop_dict)) =
                            self.try_resolve_object(entry)?
                        {
                            propagate_native_error(
                                self.load_dict_keys_shallow(&prop_dict, &[b"MCID", b"ActualText"]),
                            )?;
                        }
                    }
                }
            }
        }
        if let Ok(xobjects_obj) = resources.get(b"XObject").cloned() {
            if let Some(Object::Dictionary(xobjects)) = self.try_resolve_object(xobjects_obj)? {
                if xobjects.len() <= MAX_VIEWER_TEXT_RESOURCE_ENTRIES {
                    for (_, entry) in xobjects {
                        let form_id = self.try_resolve_ref_id(&entry)?;
                        let Some(Object::Stream(stream)) = self.try_resolve_object(entry)? else {
                            continue;
                        };
                        let is_form = match stream.dict.get(b"Subtype").cloned() {
                            Ok(raw) => matches!(
                                self.try_resolve_object(raw)?,
                                Some(Object::Name(name)) if name == b"Form"
                            ),
                            Err(_) => false,
                        };
                        if !is_form {
                            continue;
                        }
                        if let Some(id) = form_id {
                            if !visited_forms.insert(id) {
                                continue;
                            }
                        }
                        propagate_native_error(self.load_dict_keys_shallow(
                            &stream.dict,
                            &[b"BBox", b"Matrix", b"Length"],
                        ))?;
                        propagate_native_error(
                            self.load_stream_filters_for_scan_cleanup(&stream.dict),
                        )?;
                        if let Ok(child_res) = stream.dict.get(b"Resources").cloned() {
                            self.load_resources_for_text(
                                child_res,
                                visited_resources,
                                visited_forms,
                                visited_fonts,
                                visited_descriptors,
                                depth + 1,
                            )?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Sparsely loads only the metadata needed to run bounded link-caption text
    /// intersection on `resolved_page_id`: inherited page geometry boxes,
    /// `/Contents` stream skeletons (filters + `/Length`, never stream bytes),
    /// and the effective `/Resources` text subgraph (fonts, Form XObjects,
    /// `ExtGState /Font`, `Properties`). Never loads `/AP`, `/EF`, unrelated
    /// image stream payloads, or other pages.
    fn load_viewer_page_link_text_metadata(
        &mut self,
        resolved_page_id: ObjectId,
        ancestors: &[ObjectId],
    ) -> Result<()> {
        for branch_id in ancestors
            .iter()
            .copied()
            .chain(std::iter::once(resolved_page_id))
        {
            let resolved_branch_id = self.resolve_object_id(branch_id)?;
            self.load_direct_keys(resolved_branch_id, PAGE_GEOMETRY_INHERITED_KEYS)?;
        }

        self.load_viewer_page_text_objects(resolved_page_id, ancestors, false)
    }

    fn load_contents_stream_skeletons(
        &mut self,
        raw: Object,
        active: &mut HashSet<ObjectId>,
        visited_nodes: &mut usize,
        stream_count: &mut usize,
        depth: usize,
    ) -> Result<()> {
        const MAX_CONTENTS_NESTING: usize = 4;
        const MAX_CONTENTS_STREAMS: usize = 1_024;
        const MAX_CONTENTS_NODES: usize = 4_096;

        if depth > MAX_CONTENTS_NESTING {
            return Ok(());
        }
        *visited_nodes = visited_nodes.saturating_add(1);
        if *visited_nodes > MAX_CONTENTS_NODES {
            return Ok(());
        }
        let ref_id = self.try_resolve_ref_id(&raw)?;
        if let Some(id) = ref_id {
            if !active.insert(id) {
                return Ok(());
            }
        }
        let result = match self.try_resolve_object(raw)? {
            Some(Object::Stream(stream)) => {
                *stream_count = stream_count.saturating_add(1);
                if *stream_count <= MAX_CONTENTS_STREAMS {
                    propagate_native_error(
                        self.load_dict_keys_shallow(&stream.dict, &[b"Length"]),
                    )?;
                    propagate_native_error(
                        self.load_stream_filters_for_scan_cleanup(&stream.dict),
                    )?;
                }
                Ok(())
            }
            Some(Object::Array(children)) => {
                for child in children {
                    if *stream_count >= MAX_CONTENTS_STREAMS || *visited_nodes >= MAX_CONTENTS_NODES
                    {
                        break;
                    }
                    self.load_contents_stream_skeletons(
                        child,
                        active,
                        visited_nodes,
                        stream_count,
                        depth + 1,
                    )?;
                }
                Ok(())
            }
            _ => Ok(()),
        };
        if let Some(id) = ref_id {
            active.remove(&id);
        }
        result
    }
}

pub const MAX_FORM_DEPTH: usize = 12;
pub const MAX_CONTENT_BYTES: usize = 512 * 1024;

/// Returns `true` when the page carries a `/Group` entry that cannot be painted
/// faithfully by the flat Canvas2D display list.
///
/// Admits absent `/Group`, `/Group null`, and ordinary non-knockout page
/// transparency groups (`/S /Transparency`, optional `/Type /Group`, optional
/// `/CS` absent/`null`/`/DeviceRGB`/`[/DeviceRGB]`, optional boolean `/I`,
/// optional `/K` absent/`null`/`false`, and no unknown keys). Unsupported groups
/// stay on the Rust tile fallback.
pub fn page_group_is_unsupported(doc: &Document, page: &Dictionary) -> bool {
    let Ok(raw_group) = page.get(b"Group") else {
        return false;
    };
    let Ok(resolved_group) = doc.resolved(raw_group) else {
        return true;
    };
    let group = match resolved_group {
        Object::Null => return false,
        Object::Dictionary(dict) => dict,
        _ => return true,
    };
    let mut has_transparency_subtype = false;
    for (key, raw_val) in group {
        let Ok(val) = doc.resolved(raw_val) else {
            return true;
        };
        let ok = match key.as_slice() {
            b"Type" => {
                matches!(val, Object::Null) || val.as_name().ok() == Some(b"Group".as_slice())
            }
            b"S" => {
                let is_trans = val.as_name().ok() == Some(b"Transparency".as_slice());
                if is_trans {
                    has_transparency_subtype = true;
                }
                is_trans
            }
            b"CS" => match val {
                Object::Null => true,
                Object::Name(name) => name.as_slice() == b"DeviceRGB",
                Object::Array(items) if items.len() == 1 => {
                    doc.resolved(&items[0]).ok().and_then(|o| o.as_name().ok())
                        == Some(b"DeviceRGB".as_slice())
                }
                _ => false,
            },
            b"I" => matches!(val, Object::Null | Object::Boolean(_)),
            b"K" => matches!(val, Object::Null | Object::Boolean(false)),
            _ => false,
        };
        if !ok {
            return true;
        }
    }
    !has_transparency_subtype
}
