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

use super::*;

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

#[path = "viewer_annotations.rs"]
mod annotations;
#[path = "viewer_data.rs"]
mod data;
#[path = "viewer_structure.rs"]
mod structure;
pub(crate) use data::read_viewer_data;

pub(crate) fn has_annotations(doc: &Document, page: &Dictionary) -> bool {
    page.get(b"Annots")
        .is_ok_and(|value| match doc.resolved(value) {
            Ok(Object::Null) => false,
            Ok(Object::Array(items)) => !items.is_empty(),
            _ => true,
        })
}

/// The display list must include every visible appearance or decline the page.
pub(crate) fn viewer_page_needs_appearance(doc: &Document, page: &Dictionary) -> bool {
    page.has(b"Group") || has_annotations(doc, page)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageRead {
    Geometry,
    Text,
    Paint,
}

fn viewer_index<S: ByteSource + ?Sized>(bytes: &S, len: u64) -> Result<(Reader<'_, S>, XrefIndex)> {
    let mut reader = Reader::new(bytes, len)?;
    reader.track_reals = false;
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
pub(crate) fn load_viewer_page_source<S: ByteSource>(
    bytes: S,
    len: u64,
    page_number: u32,
) -> Result<(SourcePdf<S>, ObjectId)> {
    read_page(bytes, len, page_number, PageRead::Paint)
}

fn read_page<S: ByteSource>(
    bytes: S,
    len: u64,
    page_number: u32,
    purpose: PageRead,
) -> Result<(SourcePdf<S>, ObjectId)> {
    #[cfg(test)]
    SOURCE_PDF_OPEN_COUNT.with(|count| count.set(count.get().saturating_add(1)));

    let (parts, verified_page_id) = {
        let (reader, index) = viewer_index(&bytes, len)?;
        let mut target = TargetedLoader::new(&reader, &index);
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
        if let Ok(Object::Reference(id)) = target
            .document
            .get_dictionary(resolved_page_id)?
            .get(b"Annots")
        {
            target.resolve_object_id(*id)?;
        }

        let declined = purpose == PageRead::Paint
            && viewer_page_needs_appearance(
                &target.document,
                target.document.get_dictionary(resolved_page_id)?,
            );
        if !declined {
            for branch_id in ancestors
                .iter()
                .copied()
                .chain(std::iter::once(resolved_page_id))
            {
                let resolved_branch_id = target.resolve_object_id(branch_id)?;
                target.load_direct_keys(resolved_branch_id, PAGE_GEOMETRY_INHERITED_KEYS)?;
            }
            match purpose {
                PageRead::Geometry => {}
                PageRead::Text => {
                    let catalog = target.document.trailer.get(b"Root")?.as_reference()?;
                    let catalog = target.resolve_object_id(catalog)?;
                    target.load_direct_keys(catalog, &[b"Lang"])?;
                    target.load_page_contents_and_resources(verified_page_id)?;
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
            }
        }

        (target.into_parts(), verified_page_id)
    };

    Ok((
        SourcePdf::from_targeted_parts(parts, bytes, len),
        verified_page_id,
    ))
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
            match self.document.objects.get(&current_id) {
                Some(Object::Reference(next_id)) => current_id = *next_id,
                Some(Object::Dictionary(dict)) => return Ok((current_id, dict.clone())),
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

    fn viewer_root(&mut self) -> Result<(ObjectId, u32)> {
        let root_id = self
            .document
            .trailer
            .get(b"Root")?
            .as_reference()
            .map_err(|_| corrupt("PDF trailer /Root must be an indirect reference"))?;
        let (_, catalog) = self.load_page_tree_node(root_id)?;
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

    fn load_viewer_page_branch(&mut self, page_number: u32) -> Result<(ObjectId, Vec<ObjectId>)> {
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

        if let Ok(cid_to_gid_obj) = font_dict.get(b"CIDToGIDMap").cloned() {
            if let Some(Object::Stream(map_stream)) = self.try_resolve_object(cid_to_gid_obj)? {
                self.load_stream_filters_for_scan_cleanup(&map_stream.dict)?;
            }
        }

        if let Ok(descriptor_obj) = font_dict.get(b"FontDescriptor").cloned() {
            let desc_id = self.try_resolve_ref_id(&descriptor_obj)?;
            let should_load_desc = match desc_id {
                Some(id) => visited_descriptors.insert(id),
                None => true,
            };
            if should_load_desc {
                if let Some(Object::Dictionary(descriptor)) =
                    self.try_resolve_object(descriptor_obj)?
                {
                    self.load_dict_keys_shallow(&descriptor, FONT_DESCRIPTOR_KEYS)?;
                    for &font_file_key in FONT_FILE_KEYS {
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

        if let Ok(descendants_obj) = font_dict.get(b"DescendantFonts").cloned() {
            if let Some(Object::Array(descendants)) = self.try_resolve_object(descendants_obj)? {
                for descendant in descendants {
                    self.load_font_dict_for_viewer(
                        descendant,
                        visited_fonts,
                        visited_descriptors,
                        depth + 1,
                    )?;
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod viewer_source {
    use super::*;
    use lopdf::{dictionary, Stream};
    use std::cell::RefCell;

    /// Recording byte source that logs every range read without copying the
    /// underlying PDF buffer.
    struct RecordingSource<'a> {
        bytes: &'a [u8],
        reads: RefCell<Vec<(u64, u64)>>,
    }

    impl<'a> RecordingSource<'a> {
        fn new(bytes: &'a [u8]) -> Self {
            Self {
                bytes,
                reads: RefCell::new(Vec::new()),
            }
        }

        fn total_bytes_read(&self) -> u64 {
            self.reads.borrow().iter().map(|(_, len)| *len).sum()
        }

        fn read_count(&self) -> usize {
            self.reads.borrow().len()
        }

        fn overlaps(&self, start: u64, end: u64) -> bool {
            assert!(start < end);
            self.reads.borrow().iter().any(|&(r_start, r_len)| {
                let r_end = r_start.saturating_add(r_len);
                r_start < end && start < r_end
            })
        }
    }

    impl ByteSource for RecordingSource<'_> {
        fn read_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
            self.reads.borrow_mut().push((offset, buffer.len() as u64));
            self.bytes.read_at(offset, buffer)
        }

        fn copy_range(&self, offset: u64, len: u64, output: &mut impl Write) -> io::Result<()> {
            self.reads.borrow_mut().push((offset, len));
            self.bytes.copy_range(offset, len, output)
        }
    }

    fn save_pdf(doc: &mut Document) -> Vec<u8> {
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    fn build_flat_pdf_with_padding(
        page_count: usize,
        content_padding_bytes: usize,
    ) -> (Vec<u8>, Vec<ObjectId>, Vec<ObjectId>) {
        let mut doc = Document::with_version("1.7");
        let root_pages_id = doc.new_object_id();
        let mut kids = Vec::with_capacity(page_count);
        let mut page_ids = Vec::with_capacity(page_count);
        let mut content_ids = Vec::with_capacity(page_count);

        for index in 0..page_count {
            let mut payload =
                format!("q 0 0 100 100 re f Q % PAGE_MARKER_{index:04}_").into_bytes();
            if payload.len() < content_padding_bytes {
                payload.resize(content_padding_bytes, b' ');
            }
            let content_id = doc.add_object(Stream::new(Dictionary::new(), payload));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => root_pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Contents" => content_id,
                "Resources" => dictionary! {},
            });
            kids.push(Object::Reference(page_id));
            page_ids.push(page_id);
            content_ids.push(content_id);
        }

        doc.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => page_count as i64,
            },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        (save_pdf(&mut doc), page_ids, content_ids)
    }

    fn build_nested_pdf(
        branches: usize,
        pages_per_branch: usize,
        indirect_branch_kids: bool,
    ) -> (Vec<u8>, Vec<ObjectId>, Vec<ObjectId>, Vec<ObjectId>) {
        let mut doc = Document::with_version("1.7");
        let root_pages_id = doc.new_object_id();
        let mut root_kids = Vec::with_capacity(branches + 1);
        let mut branch_ids = Vec::with_capacity(branches);
        let mut branch_kids_ids = Vec::new();
        let mut page_ids = Vec::with_capacity(branches * pages_per_branch);

        // Insert one legitimate empty `/Pages` node (`/Count 0`) in the middle
        // to verify empty subtrees do not confuse prefix counting.
        let empty_branch_id = doc.add_object(dictionary! {
            "Type" => "Pages",
            "Parent" => root_pages_id,
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });

        for branch in 0..branches {
            if branch == branches / 2 {
                root_kids.push(Object::Reference(empty_branch_id));
            }
            let branch_id = doc.new_object_id();
            let mut kids = Vec::with_capacity(pages_per_branch);
            for slot in 0..pages_per_branch {
                let page_num = branch * pages_per_branch + slot + 1;
                let content_id = doc.add_object(Stream::new(
                    Dictionary::new(),
                    format!("q 10 10 50 50 re f Q % p{page_num}").into_bytes(),
                ));
                let page_id = doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => branch_id,
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Contents" => content_id,
                    "Resources" => dictionary! {},
                });
                kids.push(Object::Reference(page_id));
                page_ids.push(page_id);
            }
            let kids_entry: Object = if indirect_branch_kids {
                let kids_id = doc.add_object(Object::Array(kids));
                branch_kids_ids.push(kids_id);
                Object::Reference(kids_id)
            } else {
                Object::Array(kids)
            };
            doc.set_object(
                branch_id,
                dictionary! {
                    "Type" => "Pages",
                    "Parent" => root_pages_id,
                    "Kids" => kids_entry,
                    "Count" => pages_per_branch as i64,
                },
            );
            branch_ids.push(branch_id);
            root_kids.push(Object::Reference(branch_id));
        }

        doc.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => root_kids,
                "Count" => (branches * pages_per_branch) as i64,
            },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        (save_pdf(&mut doc), branch_ids, branch_kids_ids, page_ids)
    }

    #[test]
    fn sparse_flat_tree_visits_only_requested_page_and_matches_resolver() {
        let (bytes, page_ids, content_ids) = build_flat_pdf_with_padding(300, 8 * 1024);
        let len = bytes.len() as u64;

        let eager = SourcePdf::open(&bytes[..], len).unwrap();
        let eager_resolver = PageTreeResolver::new(&eager.document).unwrap();
        let expected_id = eager_resolver.page_id(&eager.document, 150).unwrap();
        assert_eq!(expected_id, page_ids[149]);

        let mut session = ScanCleanupSourceSession::open(&bytes[..], len).unwrap();
        let session_pages = session.ensure_pages_loaded(&[150]).unwrap();
        assert_eq!(session_pages[0].1, expected_id);

        let recording = RecordingSource::new(&bytes);
        let (sparse, page_id) = load_viewer_page_source(&recording, len, 150).unwrap();
        assert_eq!(page_id, expected_id);

        // Only catalog, root /Pages, target page, and target content skeleton
        // should be present in the sparse document.
        assert!(sparse.document.objects.contains_key(&page_ids[149]));
        assert!(sparse.document.objects.contains_key(&content_ids[149]));
        assert!(!sparse.document.objects.contains_key(&page_ids[0]));
        assert!(!sparse.document.objects.contains_key(&page_ids[148]));
        assert!(!sparse.document.objects.contains_key(&page_ids[150]));
        assert!(!sparse.document.objects.contains_key(&page_ids[299]));
        assert!(
            sparse.document.objects.len() <= 8,
            "expected <= 8 loaded objects on flat tree, got {}",
            sparse.document.objects.len()
        );

        // Distant pages' content bodies and object headers were never touched.
        let distant_early = find_subslice(&bytes, b"PAGE_MARKER_0010_").unwrap() as u64;
        let distant_late = find_subslice(&bytes, b"PAGE_MARKER_0280_").unwrap() as u64;
        assert!(!recording.overlaps(distant_early, distant_early + 4096));
        assert!(!recording.overlaps(distant_late, distant_late + 4096));

        // Target /Contents is a stream skeleton whose body stays empty until
        // read on demand via `raw_stream`.
        let content_stream = sparse
            .document
            .get_object(content_ids[149])
            .unwrap()
            .as_stream()
            .unwrap();
        assert!(content_stream.content.is_empty());
        let raw = sparse.raw_stream(content_ids[149], 64 * 1024).unwrap();
        assert!(raw.starts_with(b"q 0 0 100 100 re f Q % PAGE_MARKER_0149_"));
    }

    #[test]
    fn sparse_nested_tree_count_aware_prefix_skips_unvisited_subtrees() {
        let (bytes, branch_ids, branch_kids_ids, page_ids) = build_nested_pdf(20, 50, true);
        let len = bytes.len() as u64;

        let eager = SourcePdf::open(&bytes[..], len).unwrap();
        let eager_resolver = PageTreeResolver::new(&eager.document).unwrap();

        for page_number in [1_u32, 50, 51, 500, 501, 523, 1000] {
            let expected_id = eager_resolver
                .page_id(&eager.document, page_number)
                .unwrap();
            let (_sparse, actual_id) =
                load_viewer_page_source(&bytes[..], len, page_number).unwrap();
            assert_eq!(actual_id, expected_id, "mismatch on page {page_number}");
            assert_eq!(actual_id, page_ids[(page_number - 1) as usize]);
        }

        // Inspect exact sparsity for page 523 (branch index 10, leaf index 22).
        let (sparse, page_id) = load_viewer_page_source(&bytes[..], len, 523).unwrap();
        assert_eq!(page_id, page_ids[522]);

        // Preceding branches (0..10) loaded only their `/Pages` dicts to read
        // `/Count`; their indirect `/Kids` arrays and leaf pages stayed unread.
        for prior_branch in 0..10 {
            assert!(sparse
                .document
                .objects
                .contains_key(&branch_ids[prior_branch]));
            assert!(
                !sparse
                    .document
                    .objects
                    .contains_key(&branch_kids_ids[prior_branch]),
                "prior branch {prior_branch} /Kids array should not be loaded"
            );
            assert!(!sparse
                .document
                .objects
                .contains_key(&page_ids[prior_branch * 50]));
        }

        // Following branches (11..20) were not visited at all.
        for later_branch in 11..20 {
            assert!(
                !sparse
                    .document
                    .objects
                    .contains_key(&branch_ids[later_branch]),
                "later branch {later_branch} should not be loaded"
            );
            assert!(!sparse
                .document
                .objects
                .contains_key(&branch_kids_ids[later_branch]));
            assert!(!sparse
                .document
                .objects
                .contains_key(&page_ids[later_branch * 50]));
        }

        // Inside the selected flat branch (branch 10), direct indexing loaded
        // only leaf 22 (page 523) and skipped its 49 sibling leaves.
        assert!(sparse.document.objects.contains_key(&page_ids[522]));
        assert!(!sparse.document.objects.contains_key(&page_ids[500]));
        assert!(!sparse.document.objects.contains_key(&page_ids[521]));
        assert!(!sparse.document.objects.contains_key(&page_ids[523]));
        assert!(!sparse.document.objects.contains_key(&page_ids[549]));
        assert!(
            sparse.document.objects.len() <= 20,
            "expected <= 20 objects for nested page 523, got {}",
            sparse.document.objects.len()
        );
    }

    #[test]
    fn indirect_kids_indirect_count_and_node_aliases_match_resolver() {
        let mut doc = Document::with_version("1.7");
        let root_pages_id = doc.new_object_id();

        // Branch 1: single-page `/Pages` wrapper behind an alias, tested under
        // parent where `declared_count == kids.len()`.
        let single_wrap_id = doc.new_object_id();
        let p1_real = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => single_wrap_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
            "Resources" => dictionary! {},
        });
        let p1_alias = doc.add_object(Object::Reference(p1_real));
        let single_kids_arr = doc.add_object(Object::Array(vec![Object::Reference(p1_alias)]));
        let single_kids_alias = doc.add_object(Object::Reference(single_kids_arr));
        let single_count_val = doc.add_object(Object::Integer(1));
        let single_count_alias = doc.add_object(Object::Reference(single_count_val));
        doc.set_object(
            single_wrap_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => root_pages_id,
                "Kids" => single_kids_alias,
                "Count" => single_count_alias,
            },
        );
        let single_wrap_alias = doc.add_object(Object::Reference(single_wrap_id));

        // Branch 2: 2 pages inside a sub-branch whose parent node has
        // `declared_count == kids.len() == 2` via `[sub_2_pages, empty_0_pages]`
        // forcing the direct-index -> prefix-walk fallback.
        let sub_two_parent_id = doc.new_object_id();
        let sub_two_id = doc.new_object_id();
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_two_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
            "Resources" => dictionary! {},
        });
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => sub_two_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
            "Resources" => dictionary! {},
        });
        doc.set_object(
            sub_two_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => sub_two_parent_id,
                "Kids" => vec![Object::Reference(p2), Object::Reference(p3)],
                "Count" => 2,
            },
        );
        let empty_zero_id = doc.add_object(dictionary! {
            "Type" => "Pages",
            "Parent" => sub_two_parent_id,
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });
        let sub_two_parent_kids = doc.add_object(Object::Array(vec![
            Object::Reference(sub_two_id),
            Object::Reference(empty_zero_id),
        ]));
        let sub_two_parent_count = doc.add_object(Object::Integer(2));
        doc.set_object(
            sub_two_parent_id,
            dictionary! {
                "Type" => "Pages",
                "Parent" => root_pages_id,
                "Kids" => sub_two_parent_kids,
                "Count" => sub_two_parent_count,
            },
        );

        let root_kids = doc.add_object(Object::Array(vec![
            Object::Reference(single_wrap_alias),
            Object::Reference(sub_two_parent_id),
        ]));
        let root_count = doc.add_object(Object::Integer(3));
        doc.set_object(
            root_pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => root_kids,
                "Count" => root_count,
            },
        );
        let root_pages_alias = doc.add_object(Object::Reference(root_pages_id));
        let catalog_real = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages_alias,
        });
        let catalog_alias = doc.add_object(Object::Reference(catalog_real));
        doc.trailer.set("Root", catalog_alias);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;
        let eager = SourcePdf::open(&bytes[..], len).unwrap();
        let eager_resolver = PageTreeResolver::new(&eager.document).unwrap();

        for page_number in 1..=3 {
            let expected = eager_resolver
                .page_id(&eager.document, page_number)
                .unwrap();
            let (sparse, actual) = load_viewer_page_source(&bytes[..], len, page_number).unwrap();
            assert_eq!(actual, expected, "page {page_number} id mismatch");
            // Aliased leaf dictionary must resolve through `Document::get_dictionary`.
            let dict = sparse.document.get_dictionary(actual).unwrap();
            assert_eq!(dict.get(b"Type").unwrap().as_name().unwrap(), b"Page");
        }
        assert_eq!(
            load_viewer_page_source(&bytes[..], len, 1).unwrap().1,
            p1_alias
        );
    }

    #[test]
    fn wrong_counts_cycles_depth_and_bounds_fail_closed() {
        // 1. Out-of-bounds page numbers (0 and N+1) and empty tree.
        let (flat_bytes, _, _) = build_flat_pdf_with_padding(3, 64);
        assert!(load_viewer_page_source(&flat_bytes[..], flat_bytes.len() as u64, 0).is_err());
        assert!(load_viewer_page_source(&flat_bytes[..], flat_bytes.len() as u64, 4).is_err());

        {
            let mut doc = Document::with_version("1.7");
            let root = doc.add_object(dictionary! {
                "Type" => "Pages",
                "Kids" => Vec::<Object>::new(),
                "Count" => 0,
            });
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).is_err());
        }

        // 2. Wrong count: child `/Count` exceeds parent `/Count` (root=2, A=5, B=1).
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let p1 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => root });
            let p2 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => root });
            let a = doc.add_object(dictionary! {
                "Type" => "Pages",
                "Parent" => root,
                "Kids" => vec![Object::Reference(p1)],
                "Count" => 5,
            });
            let b = doc.add_object(dictionary! {
                "Type" => "Pages",
                "Parent" => root,
                "Kids" => vec![Object::Reference(p2)],
                "Count" => 1,
            });
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(a), Object::Reference(b)],
                    "Count" => 2,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).is_err());
        }

        // 3. Wrong count: sum of all kids is less than declared `/Count` (root=5, A=2, B=2).
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let make_branch = |doc: &mut Document| {
                let b = doc.new_object_id();
                let p1 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => b });
                let p2 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => b });
                doc.set_object(
                    b,
                    dictionary! {
                        "Type" => "Pages",
                        "Parent" => root,
                        "Kids" => vec![Object::Reference(p1), Object::Reference(p2)],
                        "Count" => 2,
                    },
                );
                b
            };
            let a = make_branch(&mut doc);
            let b = make_branch(&mut doc);
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(a), Object::Reference(b)],
                    "Count" => 5,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 4).is_err());
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 5).is_err());
        }

        // 4. Wrong count: sum of children exceeds parent `/Count` (root=5, A=3, B=3).
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let make_branch = |doc: &mut Document| {
                let b = doc.new_object_id();
                let kids: Vec<Object> = (0..3)
                    .map(|_| {
                        Object::Reference(
                            doc.add_object(dictionary! { "Type" => "Page", "Parent" => b }),
                        )
                    })
                    .collect();
                doc.set_object(
                    b,
                    dictionary! {
                        "Type" => "Pages",
                        "Parent" => root,
                        "Kids" => kids,
                        "Count" => 3,
                    },
                );
                b
            };
            let a = make_branch(&mut doc);
            let b = make_branch(&mut doc);
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(a), Object::Reference(b)],
                    "Count" => 5,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 4).is_err());
        }

        // 5. Direct cycle (`root -> root` under count == 1) and alias cycle (`root -> alias -> root`).
        for via_alias in [false, true] {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let kid = if via_alias {
                doc.add_object(Object::Reference(root))
            } else {
                root
            };
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(kid)],
                    "Count" => 1,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            let err = load_viewer_page_source(&bytes[..], bytes.len() as u64, 1)
                .err()
                .expect("cycle must fail closed");
            assert!(
                err.to_string().contains("cycle"),
                "expected cycle error, got: {err}"
            );
        }

        // 6. Prefix-walk sibling cycle (`root -> [root, p1]` with `/Count 2`).
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.new_object_id();
            let p1 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => root });
            doc.set_object(
                root,
                dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(root), Object::Reference(p1)],
                    "Count" => 2,
                },
            );
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).is_err());
        }

        // 7. Structural depth exceeding `PAGE_TREE_DEPTH_LIMIT` (256).
        {
            let mut doc = Document::with_version("1.7");
            let mut child_id = doc.add_object(dictionary! { "Type" => "Page" });
            for _ in 0..(PAGE_TREE_DEPTH_LIMIT + 4) {
                child_id = doc.add_object(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![Object::Reference(child_id)],
                    "Count" => 1,
                });
            }
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => child_id });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            let err = load_viewer_page_source(&bytes[..], bytes.len() as u64, 1)
                .err()
                .expect("excessive depth must fail closed");
            assert!(
                err.to_string().contains("depth"),
                "expected depth error, got: {err}"
            );
        }

        // 8. Non-reference direct dict inside `/Kids` fails closed.
        {
            let mut doc = Document::with_version("1.7");
            let root = doc.add_object(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Dictionary(dictionary! { "Type" => "Page" })],
                "Count" => 1,
            });
            let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
            doc.trailer.set("Root", cat);
            let bytes = save_pdf(&mut doc);
            assert!(load_viewer_page_source(&bytes[..], bytes.len() as u64, 1).is_err());
        }
    }

    #[test]
    fn encrypted_pdf_is_refused_with_encrypted_error() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        });
        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page)],
                "Count" => 1,
            },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        let encrypt = doc.add_object(dictionary! {
            "Filter" => "Standard",
            "V" => 1,
            "R" => 2,
            "P" => -4,
            "O" => Object::string_literal("01234567890123456789012345678901"),
            "U" => Object::string_literal("01234567890123456789012345678901"),
        });
        doc.trailer.set("Root", cat);
        doc.trailer.set("Encrypt", encrypt);
        let bytes = save_pdf(&mut doc);

        let err = load_viewer_page_source(&bytes[..], bytes.len() as u64, 1)
            .err()
            .expect("encrypted PDF must be refused");
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::Encrypted)
        );

        // `/Encrypt null` is not encrypted and must succeed.
        doc.trailer.set("Encrypt", Object::Null);
        let plain_bytes = save_pdf(&mut doc);
        let (_, loaded_page) =
            load_viewer_page_source(&plain_bytes[..], plain_bytes.len() as u64, 1).unwrap();
        assert_eq!(loaded_page, page);
    }

    #[test]
    fn declined_pages_with_annots_or_group_preserve_keys_and_skip_heavy_loads() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();

        let annot_ap = doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()] },
            b"q 0 0 10 10 re f Q".to_vec(),
        ));
        let annot_dict = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
            "AP" => dictionary! { "N" => annot_ap },
        });
        let annots_array = doc.add_object(Object::Array(vec![Object::Reference(annot_dict)]));
        let p1_content = doc.add_object(Stream::new(Dictionary::new(), b"q Q".to_vec()));
        let p1_font = doc.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
        );
        let p1_resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => p1_font },
        });
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Annots" => annots_array,
            "Contents" => p1_content,
            "Resources" => p1_resources,
        });

        let p2_content = doc.add_object(Stream::new(Dictionary::new(), b"q Q".to_vec()));
        let p2_font = doc.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Times-Roman" },
        );
        let p2_resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F2" => p2_font },
        });
        let p2_group = doc.add_object(dictionary! {
            "Type" => "Group",
            "S" => "Transparency",
            "CS" => "DeviceRGB",
        });
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Group" => p2_group,
            "Contents" => p2_content,
            "Resources" => p2_resources,
        });

        let p3_content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 0 0 10 10 re f Q".to_vec(),
        ));
        let p3_font = doc.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier" },
        );
        let p3_resources = doc.add_object(dictionary! {
            "Font" => dictionary! { "F3" => p3_font },
        });
        let p3 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Contents" => p3_content,
            "Resources" => p3_resources,
        });

        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(p1), Object::Reference(p2), Object::Reference(p3)],
                "Count" => 3,
            },
        );
        let icc_profile = doc.add_object(Stream::new(dictionary! { "N" => 3 }, vec![0u8; 64]));
        let output_intent = doc.add_object(dictionary! {
            "Type" => "OutputIntent",
            "S" => "GTS_PDFA1",
            "DestOutputProfile" => icc_profile,
        });
        let ocg = doc.add_object(dictionary! { "Type" => "OCG", "Name" => "Layer1" });
        let oc_props = doc.add_object(dictionary! {
            "OCGs" => vec![Object::Reference(ocg)],
            "D" => dictionary! { "BaseState" => "ON", "OFF" => vec![Object::Reference(ocg)] },
        });
        let cat = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => root_pages,
            "OutputIntents" => vec![Object::Reference(output_intent)],
            "OCProperties" => oc_props,
        });
        doc.trailer.set("Root", cat);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;

        // Page 1 (/Annots): key preserved, heavy page & catalog aux objects skipped.
        let (s1, id1) = load_viewer_page_source(&bytes[..], len, 1).unwrap();
        assert_eq!(id1, p1);
        assert!(s1.document.get_dictionary(id1).unwrap().has(b"Annots"));
        assert!(s1.document.objects.contains_key(&annots_array));
        assert!(!s1.document.objects.contains_key(&annot_dict));
        assert!(!s1.document.objects.contains_key(&annot_ap));
        assert!(!s1.document.objects.contains_key(&p1_content));
        assert!(!s1.document.objects.contains_key(&p1_resources));
        assert!(!s1.document.objects.contains_key(&p1_font));
        assert!(!s1.document.objects.contains_key(&output_intent));
        assert!(!s1.document.objects.contains_key(&oc_props));

        // Page 2 (/Group): key preserved, heavy objects skipped.
        let (s2, id2) = load_viewer_page_source(&bytes[..], len, 2).unwrap();
        assert_eq!(id2, p2);
        assert!(s2.document.get_dictionary(id2).unwrap().has(b"Group"));
        assert!(!s2.document.objects.contains_key(&p2_group));
        assert!(!s2.document.objects.contains_key(&p2_content));
        assert!(!s2.document.objects.contains_key(&p2_resources));
        assert!(!s2.document.objects.contains_key(&p2_font));

        // Page 3 (clean): Contents, Resources, Font, OutputIntents, OCProperties loaded.
        let (s3, id3) = load_viewer_page_source(&bytes[..], len, 3).unwrap();
        assert_eq!(id3, p3);
        assert!(s3.document.objects.contains_key(&p3_content));
        assert!(s3.document.objects.contains_key(&p3_resources));
        assert!(s3.document.objects.contains_key(&p3_font));
        assert!(s3.document.objects.contains_key(&output_intent));
        assert!(s3.document.objects.contains_key(&icc_profile));
        assert!(s3.document.objects.contains_key(&oc_props));
        assert!(s3.document.objects.contains_key(&ocg));
        // ICC profile stream stays an unread skeleton.
        assert!(s3
            .document
            .get_object(icc_profile)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .is_empty());
    }

    #[test]
    fn loads_font_dictionaries_and_descendant_skeletons_without_reading_binary_streams() {
        let mut doc = Document::with_version("1.7");
        let root_pages = doc.new_object_id();

        // Inherited simple font on root `/Pages` with large FontFile2 + ToUnicode + Encoding + Widths.
        let font_file2_payload: Vec<u8> = (0..(128 * 1024))
            .map(|i| ((i * 31 + 7) & 0xff) as u8)
            .collect();
        let font_file2_filter = doc.add_object(Object::Name(b"ASCIIHexDecode".to_vec()));
        let font_file2_len1 = doc.add_object(Object::Integer(font_file2_payload.len() as i64));
        let font_file2_id = doc.add_object(Stream::new(
            dictionary! {
                "Filter" => font_file2_filter,
                "Length1" => font_file2_len1,
            },
            font_file2_payload.clone(),
        ));
        let simple_bbox = doc.add_object(Object::Array(vec![
            0.into(),
            (-200).into(),
            1000.into(),
            800.into(),
        ]));
        let simple_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "InheritedSans",
            "Flags" => 32,
            "FontBBox" => simple_bbox,
            "FontFile2" => font_file2_id,
        });
        let indirect_width_elem = doc.add_object(Object::Integer(556));
        let simple_widths = doc.add_object(Object::Array(vec![
            Object::Integer(278),
            Object::Reference(indirect_width_elem),
        ]));
        let enc_diffs = doc.add_object(Object::Array(vec![
            Object::Integer(65),
            Object::Name(b"A".to_vec()),
        ]));
        let simple_encoding = doc.add_object(dictionary! {
            "Type" => "Encoding",
            "BaseEncoding" => "WinAnsiEncoding",
            "Differences" => enc_diffs,
        });
        let simple_tounicode_payload = vec![b'U'; 32 * 1024];
        let simple_tounicode = doc.add_object(Stream::new(
            Dictionary::new(),
            simple_tounicode_payload.clone(),
        ));
        let inherited_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "InheritedSans",
            "FirstChar" => 65,
            "LastChar" => 66,
            "Widths" => simple_widths,
            "Encoding" => simple_encoding,
            "FontDescriptor" => simple_desc,
            "ToUnicode" => simple_tounicode,
        });
        let inherited_font_dict = doc.add_object(dictionary! { "FInherited" => inherited_font });
        let inherited_resources = doc.add_object(dictionary! { "Font" => inherited_font_dict });

        // Direct Type0 composite font on Page 1 with CIDFontType2, indirect W,
        // CIDToGIDMap stream, FontFile3 stream, ToUnicode stream, custom Encoding CMap stream.
        let font_file3_payload: Vec<u8> = (0..(128 * 1024))
            .map(|i| ((i * 17 + 3) & 0xff) as u8)
            .collect();
        let font_file3_id = doc.add_object(Stream::new(
            dictionary! { "Subtype" => "CIDFontType0C" },
            font_file3_payload.clone(),
        ));
        let cid_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "CompositeSerif",
            "FontFile3" => font_file3_id,
        });
        let cid_sys_info = doc.add_object(dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        });
        let w_sub_array = doc.add_object(Object::Array(vec![500.into(), 600.into()]));
        let cid_w = doc.add_object(Object::Array(vec![
            Object::Integer(1),
            Object::Reference(w_sub_array),
        ]));
        let cid_to_gid_payload: Vec<u8> = (0..(64 * 1024)).map(|i| (i & 0xff) as u8).collect();
        let cid_to_gid_id =
            doc.add_object(Stream::new(Dictionary::new(), cid_to_gid_payload.clone()));
        let cid_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "CIDFontType2",
            "BaseFont" => "CompositeSerif",
            "CIDSystemInfo" => cid_sys_info,
            "FontDescriptor" => cid_desc,
            "DW" => 1000,
            "W" => cid_w,
            "CIDToGIDMap" => cid_to_gid_id,
        });
        let descendants_arr = doc.add_object(Object::Array(vec![Object::Reference(cid_font)]));
        let type0_encoding_cmap = doc.add_object(Stream::new(
            dictionary! { "WMode" => 0 },
            vec![b'C'; 16 * 1024],
        ));
        let type0_tounicode = doc.add_object(Stream::new(Dictionary::new(), vec![b'T'; 16 * 1024]));
        let type0_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => "CompositeSerif",
            "Encoding" => type0_encoding_cmap,
            "DescendantFonts" => descendants_arr,
            "ToUnicode" => type0_tounicode,
        });

        // Self-cyclic font to verify font loader terminates cleanly.
        let cyclic_font = doc.new_object_id();
        doc.set_object(
            cyclic_font,
            dictionary! {
                "Type" => "Font",
                "Subtype" => "Type0",
                "DescendantFonts" => vec![Object::Reference(cyclic_font)],
            },
        );

        // Form XObject on Page 1 with its own `/Font` + `/FontFile` skeleton.
        let form_font_file = doc.add_object(Stream::new(
            dictionary! { "Length1" => 64, "Length2" => 64, "Length3" => 0 },
            vec![b'P'; 32 * 1024],
        ));
        let form_font_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "FormType1",
            "FontFile" => form_font_file,
        });
        let form_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "FormType1",
            "FontDescriptor" => form_font_desc,
        });
        let form_xobj = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "FForm" => form_font } },
            },
            b"BT /FForm 12 Tf (hi) Tj ET".to_vec(),
        ));

        let p1_content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"BT /FInherited 12 Tf (A) Tj /FCid 12 Tf <0001> Tj ET /Fm0 Do".to_vec(),
        ));
        let p1 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => p1_content,
            "Resources" => dictionary! {
                "Font" => dictionary! { "FCid" => type0_font, "FCyc" => cyclic_font },
                "XObject" => dictionary! { "Fm0" => form_xobj },
            },
        });

        // Distant Page 2 with its own font + 128 KB FontFile2 that must remain untouched.
        let other_font_file =
            doc.add_object(Stream::new(Dictionary::new(), vec![b'Z'; 128 * 1024]));
        let other_font_desc = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => "Page2Only",
            "FontFile2" => other_font_file,
        });
        let other_font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "TrueType",
            "BaseFont" => "Page2Only",
            "FontDescriptor" => other_font_desc,
        });
        let p2 = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => root_pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "FOther" => other_font } },
        });

        doc.set_object(
            root_pages,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(p1), Object::Reference(p2)],
                "Count" => 2,
                "Resources" => inherited_resources,
            },
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root_pages });
        doc.trailer.set("Root", cat);

        let bytes = save_pdf(&mut doc);
        let len = bytes.len() as u64;
        let recording = RecordingSource::new(&bytes);

        let (sparse, page_id) = load_viewer_page_source(&recording, len, 1).unwrap();
        assert_eq!(page_id, p1);

        // Every font dictionary and metadata/skeleton target on Page 1 (direct,
        // inherited, descendant CIDFont, and Form XObject) must be loaded.
        for expected_id in [
            inherited_resources,
            inherited_font_dict,
            inherited_font,
            simple_widths,
            indirect_width_elem,
            simple_encoding,
            enc_diffs,
            simple_desc,
            simple_bbox,
            font_file2_id,
            font_file2_filter,
            font_file2_len1,
            simple_tounicode,
            type0_font,
            type0_encoding_cmap,
            type0_tounicode,
            descendants_arr,
            cid_font,
            cid_sys_info,
            cid_w,
            w_sub_array,
            cid_to_gid_id,
            cid_desc,
            font_file3_id,
            cyclic_font,
            form_xobj,
            form_font,
            form_font_desc,
            form_font_file,
        ] {
            assert!(
                sparse.document.objects.contains_key(&expected_id),
                "expected font/metadata object {expected_id:?} to be loaded"
            );
        }

        // Page 2's font graph must stay completely unloaded.
        assert!(!sparse.document.objects.contains_key(&p2));
        assert!(!sparse.document.objects.contains_key(&other_font));
        assert!(!sparse.document.objects.contains_key(&other_font_desc));
        assert!(!sparse.document.objects.contains_key(&other_font_file));

        // All binary streams must remain unread skeletons with empty `content`,
        // their interior bytes never fetched during dictionary loading, yet
        // readable on demand via `raw_stream`.
        for (stream_id, expected_bytes) in [
            (font_file2_id, font_file2_payload.as_slice()),
            (font_file3_id, font_file3_payload.as_slice()),
            (cid_to_gid_id, cid_to_gid_payload.as_slice()),
            (simple_tounicode, simple_tounicode_payload.as_slice()),
        ] {
            let stream = sparse
                .document
                .get_object(stream_id)
                .unwrap()
                .as_stream()
                .unwrap();
            assert!(
                stream.content.is_empty(),
                "stream {stream_id:?} must stay a skeleton during load"
            );
            let (_, start, stream_len) = sparse.stream_range(stream_id).unwrap();
            assert_eq!(stream_len, expected_bytes.len() as u64);
            // Interior past the initial 4 KB object-header parse window and
            // before the 64-byte `endstream` check must never have been read.
            let interior_start = start + (FIRST_WINDOW_BYTES as u64) + 1024;
            let interior_end = start + stream_len - 256;
            assert!(
                !recording.overlaps(interior_start, interior_end),
                "stream {stream_id:?} binary interior [{interior_start}..{interior_end}] was read eagerly"
            );
            // Demand range read returns exact payload.
            let loaded = sparse.raw_stream(stream_id, 256 * 1024).unwrap();
            assert_eq!(loaded, expected_bytes);
        }
    }

    #[test]
    fn sparse_viewer_load_outperforms_eager_session_on_large_nested_pdf() {
        let (bytes, _, _, page_ids) = build_nested_pdf(20, 50, true);
        let len = bytes.len() as u64;
        let target_page = 523_u32;

        let eager_rec = RecordingSource::new(&bytes);
        let eager_start = std::time::Instant::now();
        let mut session = ScanCleanupSourceSession::open(&eager_rec, len).unwrap();
        let eager_resolved = session.ensure_pages_loaded(&[target_page]).unwrap();
        let eager_elapsed = eager_start.elapsed();
        let eager_objects = session.source().document.objects.len();
        let eager_bytes = eager_rec.total_bytes_read();
        let eager_reads = eager_rec.read_count();

        let sparse_rec = RecordingSource::new(&bytes);
        let sparse_start = std::time::Instant::now();
        let (sparse, sparse_page_id) =
            load_viewer_page_source(&sparse_rec, len, target_page).unwrap();
        let sparse_elapsed = sparse_start.elapsed();
        let sparse_objects = sparse.document.objects.len();
        let sparse_bytes = sparse_rec.total_bytes_read();
        let sparse_reads = sparse_rec.read_count();

        assert_eq!(sparse_page_id, eager_resolved[0].1);
        assert_eq!(sparse_page_id, page_ids[(target_page - 1) as usize]);

        // Prove massive sparsity reduction in objects parsed and range I/O.
        assert!(
            sparse_objects * 25 < eager_objects,
            "expected >25x fewer objects: sparse={sparse_objects}, eager={eager_objects}"
        );
        assert!(
            sparse_bytes * 10 < eager_bytes,
            "expected >10x fewer bytes read: sparse={sparse_bytes}, eager={eager_bytes}"
        );
        assert!(
            sparse_reads * 10 < eager_reads,
            "expected >10x fewer range reads: sparse={sparse_reads}, eager={eager_reads}"
        );

        eprintln!(
            "viewer_source perf (1000-page nested, page {target_page}): \
             eager={{objs:{eager_objects}, reads:{eager_reads}, bytes:{eager_bytes}, time:{eager_elapsed:?}}} \
             sparse={{objs:{sparse_objects}, reads:{sparse_reads}, bytes:{sparse_bytes}, time:{sparse_elapsed:?}}}"
        );
    }

    #[test]
    fn compressed_object_streams_skip_unrelated_page_containers() {
        // Put pages 1..=20 in ObjStm 10 (with 32 KB padding) and pages 21..=40
        // in ObjStm 11 behind a PDF 1.5 cross-reference stream. Loading page 30
        // must never read ObjStm 10's byte range.
        let encode_objstm = |entries: &[(u32, String)]| -> (usize, Vec<u8>) {
            let mut header = String::new();
            let mut body = String::new();
            for (number, text) in entries {
                header.push_str(&format!("{number} {} ", body.len()));
                body.push_str(text);
                body.push('\n');
            }
            let first = header.len();
            let mut full = header.into_bytes();
            full.extend_from_slice(body.as_bytes());
            (first, full)
        };

        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets: BTreeMap<u32, (u8, u64, u64)> = BTreeMap::new();

        // Direct objects: 1 = Catalog, 2 = Root /Pages, 3 = padding blob between ObjStms.
        let kids: String = (100..140u32)
            .map(|n| format!("{n} 0 R"))
            .collect::<Vec<_>>()
            .join(" ");
        for (num, body) in [
            (1u32, "<< /Type /Catalog /Pages 2 0 R >>".to_string()),
            (2u32, format!("<< /Type /Pages /Kids [{kids}] /Count 40 >>")),
        ] {
            offsets.insert(num, (1, pdf.len() as u64, 0));
            pdf.extend_from_slice(format!("{num} 0 obj\n{body}\nendobj\n").as_bytes());
        }

        // Leading spacer past `FIRST_WINDOW_BYTES` (4 KiB) so parsing catalog /
        // root `/Pages` never overlaps ObjStm A.
        offsets.insert(3, (1, pdf.len() as u64, 0));
        let lead_spacer = vec![b' '; 16 * 1024];
        pdf.extend_from_slice(
            format!("3 0 obj\n<< /Length {} >>\nstream\n", lead_spacer.len()).as_bytes(),
        );
        pdf.extend_from_slice(&lead_spacer);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        let group_a: Vec<(u32, String)> = (100..120u32)
            .map(|n| {
                (
                    n,
                    format!(
                        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Marker (OBJSTM_A_{n}) >>"
                    ),
                )
            })
            .collect();
        let (first_a, mut data_a) = encode_objstm(&group_a);
        data_a.extend_from_slice(&vec![b' '; 32 * 1024]);
        let objstm_a_start = pdf.len() as u64;
        offsets.insert(10, (1, objstm_a_start, 0));
        pdf.extend_from_slice(
            format!(
                "10 0 obj\n<< /Type /ObjStm /N {} /First {first_a} /Length {} >>\nstream\n",
                group_a.len(),
                data_a.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&data_a);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");
        let objstm_a_end = pdf.len() as u64;

        // Trailing spacer past `TAIL_BYTES` (64 KiB) so the terminal `startxref`
        // tail read never reaches ObjStm A.
        offsets.insert(4, (1, pdf.len() as u64, 0));
        let trail_spacer = vec![b' '; 96 * 1024];
        pdf.extend_from_slice(
            format!("4 0 obj\n<< /Length {} >>\nstream\n", trail_spacer.len()).as_bytes(),
        );
        pdf.extend_from_slice(&trail_spacer);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        let group_b: Vec<(u32, String)> = (120..140u32)
            .map(|n| {
                (
                    n,
                    format!(
                        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Marker (OBJSTM_B_{n}) >>"
                    ),
                )
            })
            .collect();
        let (first_b, data_b) = encode_objstm(&group_b);
        offsets.insert(11, (1, pdf.len() as u64, 0));
        pdf.extend_from_slice(
            format!(
                "11 0 obj\n<< /Type /ObjStm /N {} /First {first_b} /Length {} >>\nstream\n",
                group_b.len(),
                data_b.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&data_b);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");

        for (slot, (num, _)) in group_a.iter().enumerate() {
            offsets.insert(*num, (2, 10, slot as u64));
        }
        for (slot, (num, _)) in group_b.iter().enumerate() {
            offsets.insert(*num, (2, 11, slot as u64));
        }

        // Write cross-reference stream object 140.
        let xref_offset = pdf.len() as u64;
        offsets.insert(140, (1, xref_offset, 0));
        let size = 141u32;
        let mut xref_data = Vec::with_capacity((size as usize) * 7);
        for num in 0..size {
            let (kind, f2, f3) = offsets.get(&num).copied().unwrap_or((0, 0, 65535));
            xref_data.push(kind);
            xref_data.extend_from_slice(&(f2 as u32).to_be_bytes());
            xref_data.extend_from_slice(&(f3 as u16).to_be_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "140 0 obj\n<< /Type /XRef /Size {size} /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
                xref_data.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&xref_data);
        pdf.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
        );

        let len = pdf.len() as u64;
        let eager = SourcePdf::open(&pdf[..], len).unwrap();
        let expected_id = PageTreeResolver::new(&eager.document)
            .unwrap()
            .page_id(&eager.document, 30)
            .unwrap();
        assert_eq!(expected_id, (129, 0));

        let recording = RecordingSource::new(&pdf);
        let (sparse, page_id) = load_viewer_page_source(&recording, len, 30).unwrap();
        assert_eq!(page_id, expected_id);
        assert!(sparse.document.objects.contains_key(&(129, 0)));
        assert!(!sparse.document.objects.contains_key(&(100, 0)));
        assert!(!sparse.document.objects.contains_key(&(120, 0)));
        assert!(
            !recording.overlaps(objstm_a_start, objstm_a_end),
            "ObjStm A [{objstm_a_start}..{objstm_a_end}] for distant pages must never be read"
        );
    }
}
