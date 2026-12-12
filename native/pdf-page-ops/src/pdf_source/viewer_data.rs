//! Reader-facing metadata and text queries. Each operation borrows one range
//! source for its entire lifetime. Nothing outside the selected branch or
//! catalog entry needs to be materialized to answer a page request.
use super::*;
use crate::page_tree_ops::BoundedPdfWriter;
use crate::viewer_text::{read_page_text_framed, TextOptions, MAX_OUTPUT_JSON_BYTES};
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Query {
    Document,
    Page {
        page_number: u32,
    },
    Annotations {
        page_number: u32,
        intent: String,
        #[serde(default)]
        include_link_text: bool,
        start_index: Option<usize>,
    },
    StampSize {
        page_number: u32,
        r#ref: Reference,
    },
    SourceDpi {
        page_number: u32,
    },
    Structure {
        page_number: u32,
    },
    Labels,
    Destination {
        name: String,
    },
    PageIndex {
        r#ref: Reference,
    },
    Text {
        page_number: u32,
        options: TextOptions,
    },
}

const UNSUPPORTED: &[u8] = br#"{"kind":"unsupported"}"#;

fn framed_static(prefix_len: usize, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(prefix_len + payload.len());
    out.resize(prefix_len, 0);
    out.extend_from_slice(payload);
    out
}

fn serialize_framed<T: Serialize>(value: &T, prefix_len: usize) -> Result<Vec<u8>> {
    let mut out =
        BoundedPdfWriter::with_prefix_and_capacity(MAX_OUTPUT_JSON_BYTES, prefix_len, 256);
    let result = serde_json::to_writer(&mut out, value);
    if out.limit_exceeded {
        return Ok(framed_static(prefix_len, UNSUPPORTED));
    }
    result?;
    Ok(out.bytes)
}

#[derive(Serialize)]
struct RefOut {
    num: u32,
    gen: u16,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PageOut {
    kind: &'static str,
    page_number: u32,
    r#ref: RefOut,
    view: [f64; 4],
    rotation: i64,
    user_unit: f64,
    has_annotations: bool,
    has_structure: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DocumentOut {
    kind: &'static str,
    page_count: u32,
    has_labels: bool,
    has_destinations: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PageIndexOut {
    kind: &'static str,
    page_index: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LabelsOut {
    kind: &'static str,
    labels: Option<Vec<String>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DestinationOut {
    kind: &'static str,
    destination: Option<Value>,
}

#[cfg(test)]
pub(crate) fn read_viewer_data<S: ByteSource>(source: S, len: u64, tail: &[u8]) -> Result<Vec<u8>> {
    read_viewer_data_with_prefix(source, len, tail, 0)
}

pub(crate) fn read_viewer_data_with_prefix<S: ByteSource>(
    source: S,
    len: u64,
    tail: &[u8],
    prefix_len: usize,
) -> Result<Vec<u8>> {
    let query: Query = crate::parse_json_sidecar_bytes(tail, "viewer query")?;
    let source = RangeCacheSource::new(source);
    match query {
        Query::Annotations {
            page_number,
            intent,
            include_link_text,
            start_index,
        } => annotations::read_annotations_with_prefix(
            source,
            len,
            page_number,
            &intent,
            include_link_text,
            start_index,
            prefix_len,
            None,
        ),
        Query::StampSize {
            page_number,
            r#ref: reference,
        } => {
            let response =
                stamp::read_stamp_size(source, len, page_number, (reference.num, reference.gen))?;
            serialize_framed(&response, prefix_len)
        }
        Query::SourceDpi { page_number } => {
            let response = dpi::read_source_dpi(source, len, page_number)?;
            serialize_framed(&response, prefix_len)
        }
        Query::Structure { page_number } => {
            structure::read_structure_with_prefix(source, len, page_number, prefix_len)
        }
        Query::Text {
            page_number,
            options,
        } => {
            let (pdf, id) = load_viewer_page_text_source(
                source,
                len,
                page_number,
                options.include_annotation_text,
            )?;
            read_page_text_framed(&pdf, id, &options, prefix_len, None)
        }
        Query::Page { page_number } => {
            let (pdf, id) = read_page(source, len, page_number, PageRead::Geometry)?;
            let rect = resolve_page_view(&pdf, id)?;
            let doc = &pdf.document;
            let page = doc.get_dictionary(id)?;
            serialize_framed(
                &PageOut {
                    kind: "page",
                    page_number,
                    r#ref: RefOut {
                        num: id.0,
                        gen: id.1,
                    },
                    view: [rect.x1, rect.y1, rect.x2, rect.y2],
                    rotation: resolve_page_rotation(&pdf, id)?,
                    user_unit: resolve_page_user_unit(&pdf, id)?,
                    has_annotations: has_annotations(doc, page),
                    has_structure: doc.catalog()?.has(b"StructTreeRoot"),
                },
                prefix_len,
            )
        }
        operation => {
            let (reader, index) = viewer_index(&source, len, ObjectHeaders::Viewer)?;
            let mut target = TargetedLoader::new(&reader, &index);
            dispatch_document_query(&mut target, operation, prefix_len)
        }
    }
}

pub(super) fn read_viewer_data_session<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    tail: &[u8],
    prefix_len: usize,
) -> Result<Vec<u8>> {
    let query: Query = crate::parse_json_sidecar_bytes(tail, "viewer query")?;
    match query {
        Query::Annotations {
            page_number,
            intent,
            include_link_text,
            start_index,
        } => {
            session.ensure_index(ObjectHeaders::Viewer)?;
            let index = session
                .viewer_index
                .as_ref()
                .ok_or("Viewer session index missing")?;
            annotations::read_annotations_with_session(
                &session.source,
                session.len,
                page_number,
                &intent,
                include_link_text,
                start_index,
                prefix_len,
                session.base,
                &session.version,
                index,
                &mut session.object_streams,
                &mut session.font_cache,
            )
        }
        Query::StampSize {
            page_number,
            r#ref: reference,
        } => {
            let response = stamp::read_stamp_size(
                &session.source,
                session.len,
                page_number,
                (reference.num, reference.gen),
            )?;
            serialize_framed(&response, prefix_len)
        }
        Query::SourceDpi { page_number } => {
            let (parts, id) = match session.load_page_parts(page_number, PageRead::SourceDpi) {
                Ok(loaded) => loaded,
                Err(error)
                    if error
                        .downcast_ref::<NativeError>()
                        .is_some_and(|native| native.code == NativeErrorCode::TooLarge) =>
                {
                    return Ok(framed_static(prefix_len, UNSUPPORTED));
                }
                Err(error) => return Err(error),
            };
            let pdf = SourcePdf::from_targeted_parts(parts, &session.source, session.len);
            let response = dpi::read_source_dpi_from_loaded(&pdf, id)?;
            serialize_framed(&response, prefix_len)
        }
        Query::Structure { page_number } => session.with_page_target(
            page_number,
            ObjectHeaders::Viewer,
            |target, verified, resolved| {
                structure::read_structure_from_target(target, verified, resolved, prefix_len)
            },
        ),
        Query::Text {
            page_number,
            options,
        } => {
            let (parts, id) = session.load_page_parts(
                page_number,
                PageRead::Text {
                    annotations: options.include_annotation_text,
                },
            )?;
            let pdf = SourcePdf::from_targeted_parts(parts, &session.source, session.len);
            read_page_text_framed(
                &pdf,
                id,
                &options,
                prefix_len,
                Some(&mut session.font_cache),
            )
        }
        Query::Page { page_number } => {
            let (parts, id) = session.load_page_parts(page_number, PageRead::Geometry)?;
            let pdf = SourcePdf::from_targeted_parts(parts, &session.source, session.len);
            let rect = resolve_page_view(&pdf, id)?;
            let doc = &pdf.document;
            let page = doc.get_dictionary(id)?;
            serialize_framed(
                &PageOut {
                    kind: "page",
                    page_number,
                    r#ref: RefOut {
                        num: id.0,
                        gen: id.1,
                    },
                    view: [rect.x1, rect.y1, rect.x2, rect.y2],
                    rotation: resolve_page_rotation(&pdf, id)?,
                    user_unit: resolve_page_user_unit(&pdf, id)?,
                    has_annotations: has_annotations(doc, page),
                    has_structure: doc.catalog()?.has(b"StructTreeRoot"),
                },
                prefix_len,
            )
        }
        operation => session.with_document_target(ObjectHeaders::Viewer, |target| {
            dispatch_document_query(target, operation, prefix_len)
        }),
    }
}

fn dispatch_document_query<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    operation: Query,
    prefix_len: usize,
) -> Result<Vec<u8>> {
    let (root, count) = target.viewer_root()?;
    match operation {
        Query::Document => {
            let catalog = target.document.catalog()?;
            serialize_framed(
                &DocumentOut {
                    kind: "document",
                    page_count: count,
                    has_labels: catalog.has(b"PageLabels"),
                    has_destinations: catalog.has(b"Names") || catalog.has(b"Dests"),
                },
                prefix_len,
            )
        }
        Query::PageIndex { r#ref: reference } => {
            let page = (reference.num, reference.gen);
            let index = target.viewer_page_index(root, count, page)?;
            serialize_framed(
                &PageIndexOut {
                    kind: "pageIndex",
                    page_index: index,
                },
                prefix_len,
            )
        }
        Query::Labels => {
            let labels = target.viewer_labels(count)?;
            serialize_framed(
                &LabelsOut {
                    kind: "labels",
                    labels,
                },
                prefix_len,
            )
        }
        Query::Destination { name } => {
            let destination = target.viewer_destination(&name)?;
            serialize_framed(
                &DestinationOut {
                    kind: "destination",
                    destination,
                },
                prefix_len,
            )
        }
        _ => unreachable!(),
    }
}

impl<S: ByteSource + ?Sized> TargetedLoader<'_, '_, S> {
    // Add only the immediate siblings preceding each /Parent edge, without
    // visiting their descendants. Prove that the chain ends at catalog /Pages.
    fn viewer_page_index(
        &mut self,
        root: ObjectId,
        count: u32,
        page: ObjectId,
    ) -> Result<Option<u32>> {
        if !index_has_object(self.index, page) {
            return Ok(None);
        }
        let mut id = self.load_page_tree_node_id(page)?;
        if page_tree_node_kind(self.page_tree_dict(id)?)? != PageTreeNodeKind::Page {
            return Ok(None);
        }
        let root = self.resolve_object_id(root)?;
        let mut index = 0_u64;
        let mut seen = HashSet::from([id]);
        for _ in 0..PAGE_TREE_DEPTH_LIMIT {
            let Ok(parent_ref) = self
                .page_tree_dict(id)?
                .get(b"Parent")
                .and_then(Object::as_reference)
            else {
                return Ok(None);
            };
            let parent = self.load_page_tree_node_id(parent_ref)?;
            if !seen.insert(parent)
                || page_tree_node_kind(self.page_tree_dict(parent)?)? != PageTreeNodeKind::Pages
            {
                return Ok(None);
            }
            let kids_loc = self.ensure_page_tree_kids_location(parent)?;
            let kids_len = self.page_tree_kids_slice(parent, kids_loc)?.len();
            let declared_count = self.load_page_tree_count_at(parent).ok();

            // Fast path: when `/Count == /Kids.len()` (flat page tree node) and
            // `id` matches a direct child reference, compute its offset in O(kids_len)
            // without loading every preceding sibling `/Page` object from disk.
            let mut found = false;
            if declared_count == u64::try_from(kids_len).ok() {
                if let Some(pos) = self
                    .page_tree_kids_slice(parent, kids_loc)?
                    .iter()
                    .position(|kid| kid.as_reference().ok() == Some(id))
                {
                    index = index.saturating_add(pos as u64);
                    if index >= u64::from(count) {
                        return Ok(None);
                    }
                    found = true;
                }
            }

            if !found {
                for kid_idx in 0..kids_len {
                    let child_ref =
                        self.page_tree_kids_slice(parent, kids_loc)?[kid_idx].as_reference()?;
                    if child_ref == id {
                        found = true;
                        break;
                    }
                    let resolved_child = self.load_page_tree_node_id(child_ref)?;
                    if resolved_child == id {
                        found = true;
                        break;
                    }
                    let preceding = match page_tree_node_kind(self.page_tree_dict(resolved_child)?)?
                    {
                        PageTreeNodeKind::Page => 1,
                        PageTreeNodeKind::Pages => self.load_page_tree_count_at(resolved_child)?,
                    };
                    index = index.saturating_add(preceding);
                    if index >= u64::from(count) {
                        return Ok(None);
                    }
                }
            }
            if !found {
                return Ok(None);
            }
            if parent == root {
                return Ok(Some(u32::try_from(index)?));
            }
            id = parent;
        }
        Ok(None)
    }

    fn viewer_labels(&mut self, count: u32) -> Result<Option<Vec<String>>> {
        let Ok(labels) = self.document.catalog()?.get(b"PageLabels").cloned() else {
            return Ok(None);
        };
        let mut references = Vec::new();
        collect_object_references(&labels, &mut references);
        self.load_subgraph_stopping_at_pages(references)?;
        if matches!(self.document.resolved(&labels), Ok(Object::Null)) {
            return Ok(None);
        }
        let ranges = crate::catalog::read_page_label_ranges(&self.document, &labels, count)?;
        Ok(Some(materialize_page_labels(&ranges, count)?))
    }

    fn viewer_destination(&mut self, name: &str) -> Result<Option<Value>> {
        let catalog = self.document.catalog()?;
        let legacy = catalog.get(b"Dests").ok().cloned();
        let names = catalog.get(b"Names").ok().cloned();
        if let Some(names) = names {
            if let Object::Dictionary(names) = self.ensure_resolved_object(names)? {
                if let Ok(root) = names.get(b"Dests") {
                    if let Some(raw) = self.viewer_name_tree_entry(root, name)? {
                        return self.explicit_destination(raw);
                    }
                }
            }
        }
        if let Some(legacy) = legacy {
            if let Object::Dictionary(dict) = self.ensure_resolved_object(legacy)? {
                for (key, value) in dict.iter() {
                    if key == name.as_bytes()
                        || crate::annotations::pdf_string_to_text(&Object::string_literal(
                            key.clone(),
                        ))
                        .as_deref()
                            == Some(name)
                    {
                        return self.explicit_destination(value.clone());
                    }
                }
            }
        }
        Ok(None)
    }

    fn viewer_name_tree_entry(&mut self, root: &Object, name: &str) -> Result<Option<Object>> {
        // Fast O(log N) binary-search descent using `/Limits` and sorted `/Names`
        // when keys are standard single-byte/ASCII PDF strings, with automatic
        // linear fallback when `/Limits` is absent or encoding/ordering differs.
        if name.is_ascii() {
            if let Some(found) = self.viewer_name_tree_binary_search(root, name)? {
                return Ok(found);
            }
        }
        let mut pending = std::collections::VecDeque::from([(root.clone(), 0usize)]);
        let mut visited = HashSet::new();
        let mut work = 0;
        while let Some((node, depth)) = pending.pop_front() {
            if depth >= CATALOG_WALK_DEPTH_LIMIT || work >= CATALOG_WALK_NODE_LIMIT {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Destination name tree exceeds traversal limit",
                ));
            }
            work += 1;
            if let Object::Reference(id) = node {
                if !visited.insert(id) {
                    return Err("Cyclic destination name tree".into());
                }
            }
            let node = self.ensure_resolved_object(node)?;
            let dict = node.as_dict()?;
            if let Ok(kids) = dict.get(b"Kids") {
                let kids = self.ensure_resolved_object(kids.clone())?;
                let kids = kids.as_array()?;
                if kids.len() + pending.len() + work > CATALOG_WALK_NODE_LIMIT {
                    return Err(domain_error(
                        NativeErrorCode::TooLarge,
                        "Destination name tree exceeds node limit",
                    ));
                }
                pending.extend(kids.iter().cloned().map(|kid| (kid, depth + 1)));
            } else if let Ok(raw) = dict.get(b"Names") {
                let pairs = self.ensure_resolved_object(raw.clone())?;
                for pair in pairs.as_array()?.chunks_exact(2) {
                    work += 1;
                    if work > CATALOG_WALK_NODE_LIMIT {
                        return Err(domain_error(
                            NativeErrorCode::TooLarge,
                            "Destination name tree exceeds entry limit",
                        ));
                    }
                    let key = self.ensure_resolved_object(pair[0].clone())?;
                    if crate::annotations::pdf_string_to_text(&key).as_deref() == Some(name) {
                        return Ok(Some(pair[1].clone()));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Returns `Ok(Some(Some(val)))` on hit, `Ok(Some(None))` when binary search
    /// definitively proved absence under valid sorted `/Limits`, or `Ok(None)` to
    /// signal falling back to the linear walk (missing/invalid `/Limits`, UTF-16
    /// encoding, or non-monotonic keys).
    fn viewer_name_tree_binary_search(
        &mut self,
        root: &Object,
        name: &str,
    ) -> Result<Option<Option<Object>>> {
        let target_bytes = name.as_bytes();
        let mut current = root.clone();
        let mut visited = HashSet::new();
        for _ in 0..CATALOG_WALK_DEPTH_LIMIT {
            if let Object::Reference(id) = current {
                if !visited.insert(id) {
                    return Err("Cyclic destination name tree".into());
                }
            }
            let node = self.ensure_resolved_object(current)?;
            let dict = node.as_dict()?;
            if let Ok(raw_kids) = dict.get(b"Kids") {
                let kids = self.ensure_resolved_object(raw_kids.clone())?;
                let kids = kids.as_array()?;
                if kids.is_empty() {
                    return Ok(Some(None));
                }
                let mut lo = 0usize;
                let mut hi = kids.len();
                let mut matched_kid: Option<Object> = None;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let kid_obj = self.ensure_resolved_object(kids[mid].clone())?;
                    let Ok(kid_dict) = kid_obj.as_dict() else {
                        return Ok(None);
                    };
                    let Some((lim_lo, lim_hi)) = self.read_ascii_limits(kid_dict)? else {
                        return Ok(None);
                    };
                    if lim_lo > lim_hi {
                        return Ok(None);
                    }
                    if target_bytes < lim_lo.as_slice() {
                        hi = mid;
                    } else if target_bytes > lim_hi.as_slice() {
                        lo = mid + 1;
                    } else {
                        matched_kid = Some(kids[mid].clone());
                        break;
                    }
                }
                match matched_kid {
                    Some(kid) => current = kid,
                    None => return Ok(None),
                }
            } else if let Ok(raw_names) = dict.get(b"Names") {
                let pairs_obj = self.ensure_resolved_object(raw_names.clone())?;
                let pairs = pairs_obj.as_array()?;
                let n = pairs.len() / 2;
                if n == 0 {
                    return Ok(Some(None));
                }
                let mut lo = 0usize;
                let mut hi = n;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let key_obj = self.ensure_resolved_object(pairs[mid * 2].clone())?;
                    let Some(key_bytes) = ascii_pdf_string_bytes(&key_obj) else {
                        return Ok(None);
                    };
                    match target_bytes.cmp(key_bytes) {
                        std::cmp::Ordering::Less => hi = mid,
                        std::cmp::Ordering::Greater => lo = mid + 1,
                        std::cmp::Ordering::Equal => {
                            return Ok(Some(Some(pairs[mid * 2 + 1].clone())));
                        }
                    }
                }
                return Ok(None);
            } else {
                return Ok(Some(None));
            }
        }
        Ok(None)
    }

    fn read_ascii_limits(&mut self, dict: &Dictionary) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        let Ok(raw_limits) = dict.get(b"Limits") else {
            return Ok(None);
        };
        let limits = self.ensure_resolved_object(raw_limits.clone())?;
        let Ok(items) = limits.as_array() else {
            return Ok(None);
        };
        if items.len() != 2 {
            return Ok(None);
        }
        let first = self.ensure_resolved_object(items[0].clone())?;
        let second = self.ensure_resolved_object(items[1].clone())?;
        let (Some(lo), Some(hi)) = (
            ascii_pdf_string_bytes(&first),
            ascii_pdf_string_bytes(&second),
        ) else {
            return Ok(None);
        };
        Ok(Some((lo.to_vec(), hi.to_vec())))
    }

    pub(super) fn explicit_destination(&mut self, raw: Object) -> Result<Option<Value>> {
        let mut value = self.ensure_resolved_object(raw)?;
        if let Object::Dictionary(dict) = &value {
            value = self.ensure_resolved_object(dict.get(b"D")?.clone())?;
        }
        let Ok(items) = value.as_array() else {
            return Ok(None);
        };
        let [page, mode, params @ ..] = items.as_slice() else {
            return Ok(None);
        };
        let target = match page {
            Object::Reference((num, gen)) => json!({"num":num,"gen":gen}),
            Object::Integer(index) if *index >= 0 => json!(index),
            _ => return Ok(None),
        };
        let Object::Name(mode) = self.ensure_resolved_object(mode.clone())? else {
            return Ok(None);
        };
        let valid = match mode.as_slice() {
            b"XYZ" => (2..=3).contains(&params.len()),
            b"Fit" | b"FitB" => params.is_empty(),
            b"FitV" | b"FitBV" | b"FitH" | b"FitBH" => params.len() <= 1,
            b"FitR" => params.len() == 4,
            _ => false,
        };
        if !valid {
            return Ok(None);
        }
        let mut dest = vec![target, json!({"name":std::str::from_utf8(&mode)?})];
        for param in params {
            let param = self.ensure_resolved_object(param.clone())?;
            dest.push(match param {
                Object::Null if mode != b"FitR" => Value::Null,
                Object::Real(n) if n.is_finite() => {
                    json!(crate::scan_cleanup_pdf::written_real(f64::from(n)))
                }
                Object::Integer(n) => json!(n),
                _ => return Ok(None),
            });
        }
        Ok(Some(Value::Array(dest)))
    }
}

fn materialize_page_labels(
    ranges: &[PdfCombinePageLabelRange],
    page_count: u32,
) -> Result<Vec<String>> {
    let budget = MAX_OUTPUT_JSON_BYTES;
    let mut labels = Vec::new();
    labels.try_reserve_exact(page_count as usize).map_err(|_| {
        domain_error(
            NativeErrorCode::TooLarge,
            "Page labels exceed available memory",
        )
    })?;

    let mut starts = ranges.iter().peekable();
    let mut style: Option<&str> = None;
    let mut prefix: &str = "";
    let mut current_index: u64 = 1;
    let mut total_bytes: usize = 0;

    for page_index in 0..page_count {
        if let Some(range) = starts.next_if(|range| range.page_index == page_index) {
            style = range.style.as_deref();
            prefix = range.prefix.as_deref().unwrap_or("");
            current_index = u64::from(range.start.unwrap_or(1));
        }

        let suffix =
            format_page_label_number(style, current_index, budget.saturating_sub(total_bytes))?;
        let label_len = prefix.len().saturating_add(suffix.len());
        total_bytes = total_bytes.saturating_add(label_len);
        if total_bytes > budget {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                format!("Materialized page labels exceed the {budget}-byte ceiling"),
            ));
        }
        let mut label = String::with_capacity(label_len);
        label.push_str(prefix);
        label.push_str(&suffix);
        labels.push(label);
        current_index = current_index.saturating_add(1);
    }

    Ok(labels)
}

fn format_page_label_number(
    style: Option<&str>,
    number: u64,
    remaining_bytes: usize,
) -> Result<String> {
    match style {
        None => Ok(String::new()),
        Some("D") => Ok(number.to_string()),
        Some("A") | Some("a") => {
            let letter_index = number.saturating_sub(1);
            let repeat = usize::try_from(letter_index / 26 + 1).map_err(|_| {
                domain_error(
                    NativeErrorCode::TooLarge,
                    "Alphabetic page label repetition exceeds ceiling",
                )
            })?;
            if repeat > remaining_bytes {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Alphabetic page label expansion exceeds byte ceiling",
                ));
            }
            let base = if style == Some("A") { b'A' } else { b'a' };
            let ch = (base + (letter_index % 26) as u8) as char;
            Ok(std::iter::repeat_n(ch, repeat).collect())
        }
        Some("R") | Some("r") => {
            let lowercase = style == Some("r");
            let thousands = usize::try_from(number / 1000).map_err(|_| {
                domain_error(
                    NativeErrorCode::TooLarge,
                    "Roman page label repetition exceeds ceiling",
                )
            })?;
            if thousands.saturating_add(16) > remaining_bytes {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Roman page label expansion exceeds byte ceiling",
                ));
            }
            let mut out = String::with_capacity(thousands + 12);
            let m = if lowercase { 'm' } else { 'M' };
            for _ in 0..thousands {
                out.push(m);
            }
            let mut rem = (number % 1000) as u32;
            const TABLE: &[(u32, &str, &str)] = &[
                (900, "CM", "cm"),
                (500, "D", "d"),
                (400, "CD", "cd"),
                (100, "C", "c"),
                (90, "XC", "xc"),
                (50, "L", "l"),
                (40, "XL", "xl"),
                (10, "X", "x"),
                (9, "IX", "ix"),
                (5, "V", "v"),
                (4, "IV", "iv"),
                (1, "I", "i"),
            ];
            for &(value, upper, lower) in TABLE {
                while rem >= value {
                    out.push_str(if lowercase { lower } else { upper });
                    rem -= value;
                }
            }
            Ok(out)
        }
        Some(other) => Err(domain_error(
            NativeErrorCode::InvalidRequest,
            format!("Unsupported page label style '{other}'"),
        )),
    }
}

fn ascii_pdf_string_bytes(obj: &Object) -> Option<&[u8]> {
    let Object::String(bytes, _) = obj else {
        return None;
    };
    bytes.is_ascii().then_some(bytes.as_slice())
}
