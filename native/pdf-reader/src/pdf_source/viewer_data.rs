//! Reader-facing metadata, outline, and text queries. Each operation borrows
//! one range source for its entire lifetime. Nothing outside the selected
//! branch or catalog entry needs to be materialized to answer a page request.
use super::{annotations, has_annotations, structure, PageRead, Reference, ViewerSourceSession};
use crate::catalog::{
    read_page_label_ranges, PdfCombinePageLabelRange, CATALOG_WALK_DEPTH_LIMIT,
    CATALOG_WALK_NODE_LIMIT,
};
use crate::outline::read_pdf_outline;
use crate::page_geometry::{resolve_page_rotation, resolve_page_user_unit, resolve_page_view};
use crate::pdf_source::{
    check_indexed_page_count, collect_object_references, index_has_object, written_real,
    ByteSource, ObjectHeaders, TargetedLoader,
};
use crate::pdf_writer::BoundedPdfWriter;
use crate::types::{
    domain_error, page_tree_node_kind, parse_json_sidecar_bytes, pdf_string_to_text,
    PageTreeNodeKind, PdfObjectSource, Result, PAGE_TREE_DEPTH_LIMIT,
};
use crate::viewer_text::{read_page_text, TextOptions, MAX_OUTPUT_JSON_BYTES};
use evb_pdf_wasm_support::NativeErrorCode;
use lopdf::{Object, ObjectId};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

/// Standard read-only viewer data queries handled by `evb-pdf-reader`.
#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ReaderQuery {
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
    Structure {
        page_number: u32,
    },
    Labels,
    Outline,
    Metadata,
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

/// Streaming envelope that extracts an optional top-level `"password"` field
/// from any viewer data query JSON object without buffering into `serde::Content`
/// and while keeping strict unknown-field rejection on the inner query.
pub struct ReaderQueryEnvelope<Q> {
    pub query: Q,
    pub password: Option<String>,
}

impl<'de, Q: Deserialize<'de>> Deserialize<'de> for ReaderQueryEnvelope<Q> {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        use serde::de::{Error, MapAccess, Visitor};

        struct EnvelopeVisitor<Q>(std::marker::PhantomData<Q>);

        struct StrippedMap<A> {
            map: A,
            password: Option<String>,
        }

        impl<'de, A: MapAccess<'de>> MapAccess<'de> for &mut StrippedMap<A> {
            type Error = A::Error;

            fn next_key_seed<K: serde::de::DeserializeSeed<'de>>(
                &mut self,
                seed: K,
            ) -> std::result::Result<Option<K::Value>, Self::Error> {
                while let Some(key) = self.map.next_key::<String>()? {
                    if key == "password" {
                        if self.password.is_some() {
                            return Err(A::Error::custom(
                                "Duplicate password field in viewer query",
                            ));
                        }
                        self.password = self.map.next_value::<Option<String>>()?;
                        continue;
                    }
                    return seed
                        .deserialize(serde::de::value::StringDeserializer::<A::Error>::new(key))
                        .map(Some);
                }
                Ok(None)
            }

            fn next_value_seed<V: serde::de::DeserializeSeed<'de>>(
                &mut self,
                seed: V,
            ) -> std::result::Result<V::Value, Self::Error> {
                self.map.next_value_seed(seed)
            }
        }

        impl<'de, Q: Deserialize<'de>> Visitor<'de> for EnvelopeVisitor<Q> {
            type Value = ReaderQueryEnvelope<Q>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a viewer query JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut stripped = StrippedMap {
                    map,
                    password: None,
                };
                let query =
                    Q::deserialize(serde::de::value::MapAccessDeserializer::new(&mut stripped))?;
                Ok(ReaderQueryEnvelope {
                    query,
                    password: stripped.password,
                })
            }
        }

        deserializer.deserialize_map(EnvelopeVisitor(std::marker::PhantomData))
    }
}

const UNSUPPORTED: &[u8] = br#"{"kind":"unsupported"}"#;

pub fn read_viewer_data<S: ByteSource>(source: S, len: u64, tail: &[u8]) -> Result<Vec<u8>> {
    ViewerSourceSession::request(source, len)?.read_viewer_data(tail)
}

pub fn read_viewer_data_decrypting<S: ByteSource>(
    source: S,
    len: u64,
    tail: &[u8],
) -> Result<Vec<u8>> {
    ViewerSourceSession::request_decrypting(source, len)?.read_viewer_data(tail)
}

pub fn serialize_viewer_data_response(response: &Value) -> Result<Vec<u8>> {
    let mut out = BoundedPdfWriter::new(MAX_OUTPUT_JSON_BYTES);
    let result = serde_json::to_writer(&mut out, response);
    if out.limit_exceeded {
        return Ok(UNSUPPORTED.to_vec());
    }
    result?;
    Ok(out.bytes)
}

impl<S: ByteSource> ViewerSourceSession<S> {
    /// Answers one standard read-only viewer data query (`OP_READ_VIEWER_DATA`).
    pub fn read_viewer_data(&mut self, tail: &[u8]) -> Result<Vec<u8>> {
        let envelope: ReaderQueryEnvelope<ReaderQuery> =
            parse_json_sidecar_bytes(tail, "viewer query")?;
        self.execute_reader_query(envelope.query, envelope.password.as_deref())
    }

    /// Executes a pre-parsed `ReaderQuery` with an optional decryption password.
    pub fn execute_reader_query(
        &mut self,
        query: ReaderQuery,
        password: Option<&str>,
    ) -> Result<Vec<u8>> {
        let response = match query {
            ReaderQuery::Annotations {
                page_number,
                intent,
                include_link_text,
                start_index,
            } => {
                self.prepare_backing(ObjectHeaders::Viewer, password)?;
                let (source, len, indexes) = self.active_backing();
                annotations::read_annotations(
                    &source,
                    len,
                    indexes,
                    page_number,
                    &intent,
                    include_link_text,
                    start_index,
                )?
            }
            ReaderQuery::Structure { page_number } => {
                self.prepare_backing(ObjectHeaders::Viewer, password)?;
                let (source, len, indexes) = self.active_backing();
                structure::read_structure(&source, len, indexes, page_number)?
            }
            ReaderQuery::Text {
                page_number,
                options,
            } => {
                self.prepare_backing(ObjectHeaders::Viewer, password)?;
                let (pdf, id) = self.page(
                    page_number,
                    PageRead::Text {
                        annotations: options.include_annotation_text,
                    },
                )?;
                let content = read_page_text(&pdf, id, &options)?;
                const HEAD: &[u8] = br#"{"kind":"text","content":"#;
                return Ok(
                    if content == b"null" || HEAD.len() + content.len() + 1 > MAX_OUTPUT_JSON_BYTES
                    {
                        UNSUPPORTED.to_vec()
                    } else {
                        [HEAD, &content, b"}"].concat()
                    },
                );
            }
            ReaderQuery::Page { page_number } => {
                self.prepare_backing(ObjectHeaders::Viewer, password)?;
                let (pdf, id) = self.page(page_number, PageRead::Geometry)?;
                let rect = resolve_page_view(&pdf, id)?;
                let doc = &pdf.document;
                let page = doc.get_dictionary(id)?;
                json!({
                    "kind":"page", "pageNumber":page_number,
                    "ref":{"num":id.0,"gen":id.1},
                    "view":[rect.x1,rect.y1,rect.x2,rect.y2],
                    "rotation":resolve_page_rotation(&pdf,id)?,
                    "userUnit":resolve_page_user_unit(&pdf,id)?,
                    "hasAnnotations":has_annotations(doc,page),
                    "hasStructure":doc.catalog()?.has(b"StructTreeRoot")
                })
            }
            operation => {
                self.prepare_backing(ObjectHeaders::Viewer, password)?;
                let is_encrypted = self.was_encrypted();
                let (source, len, indexes) = self.active_backing();
                let (reader, index, object_streams) =
                    indexes.reader(&source, len, ObjectHeaders::Viewer)?;
                let mut target =
                    TargetedLoader::sharing_object_streams(&reader, index, object_streams);
                match operation {
                    ReaderQuery::Metadata => target.viewer_metadata(is_encrypted)?,
                    ReaderQuery::Outline => {
                        let items = target.viewer_outline()?;
                        json!({"kind": "outline", "items": items})
                    }
                    other => {
                        let (root, count) = target.viewer_root()?;
                        let catalog = target.document.catalog()?;
                        match other {
                            ReaderQuery::Document => json!({
                                "kind":"document","pageCount":count,
                                "hasLabels":catalog.has(b"PageLabels"),
                                "hasDestinations":catalog.has(b"Names") || catalog.has(b"Dests")
                            }),
                            ReaderQuery::PageIndex { r#ref: reference } => {
                                let page = (reference.num, reference.gen);
                                let index = target.viewer_page_index(root, count, page)?;
                                json!({"kind":"pageIndex","pageIndex":index})
                            }
                            ReaderQuery::Labels => {
                                let labels = target.viewer_labels(count)?;
                                json!({"kind":"labels","labels":labels})
                            }
                            ReaderQuery::Destination { name } => {
                                let destination = target.viewer_destination(&name)?;
                                json!({"kind":"destination","destination":destination})
                            }
                            _ => unreachable!(),
                        }
                    }
                }
            }
        };
        serialize_viewer_data_response(&response)
    }
}

impl<S: ByteSource + ?Sized> TargetedLoader<'_, '_, S> {
    /// Reads PDF `/Info` dictionary metadata fields, header version, and
    /// encryption status sparsely without touching page content or streams.
    fn viewer_metadata(&mut self, is_encrypted: bool) -> Result<Value> {
        let pdf_version = self.document.version.clone();
        let mut title = None;
        let mut author = None;
        let mut subject = None;
        let mut keywords = None;
        let mut creator = None;
        let mut producer = None;
        let mut creation_date = None;
        let mut mod_date = None;

        if let Ok(raw_info) = self.document.trailer.get(b"Info").cloned() {
            if let Ok(Object::Dictionary(info)) = self.ensure_resolved_object(raw_info) {
                let mut read_field = |key: &[u8]| -> Option<String> {
                    let raw = info.get(key).ok()?.clone();
                    let resolved = self.ensure_resolved_object(raw).ok()?;
                    pdf_string_to_text(&resolved)
                };
                title = read_field(b"Title");
                author = read_field(b"Author");
                subject = read_field(b"Subject");
                keywords = read_field(b"Keywords");
                creator = read_field(b"Creator");
                producer = read_field(b"Producer");
                creation_date = read_field(b"CreationDate");
                mod_date = read_field(b"ModDate");
            }
        }

        Ok(json!({
            "kind": "metadata",
            "title": title,
            "author": author,
            "subject": subject,
            "keywords": keywords,
            "creator": creator,
            "producer": producer,
            "creationDate": creation_date,
            "modDate": mod_date,
            "pdfVersion": pdf_version,
            "isEncrypted": is_encrypted,
        }))
    }

    /// Reads the document's outline tree sparsely via `outline::read_pdf_outline`.
    fn viewer_outline(&mut self) -> Result<Vec<evb_pdf_wasm_support::pdf_catalog::BookmarkEntry>> {
        let _ = self.viewer_root()?;
        let outlines_obj = self.document.catalog()?.get(b"Outlines").ok().cloned();
        let Some(outlines_obj) = outlines_obj else {
            return Ok(Vec::new());
        };
        if matches!(
            self.ensure_resolved_object(outlines_obj.clone()),
            Ok(Object::Null)
        ) {
            return Ok(Vec::new());
        }
        self.load_page_tree_all(true)?;
        check_indexed_page_count(&self.document)?;
        let mut seeds = Vec::new();
        let mut names = None;
        if let Ok(catalog) = self.document.catalog() {
            for key in [b"Outlines".as_slice(), b"Dests"] {
                if let Ok(value) = catalog.get(key) {
                    collect_object_references(value, &mut seeds);
                }
            }
            names = catalog.get(b"Names").ok().cloned();
        }
        if let Some(names) = names {
            if let Object::Dictionary(names) = self.ensure_resolved_object(names)? {
                if let Ok(dests) = names.get(b"Dests") {
                    collect_object_references(dests, &mut seeds);
                }
            }
        }
        self.load_subgraph_stopping_at_pages(seeds)?;
        read_pdf_outline(&self.document, true)
    }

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
        let (mut id, mut node) = self.load_page_tree_node(page)?;
        if page_tree_node_kind(&node)? != PageTreeNodeKind::Page {
            return Ok(None);
        }
        let root = self.resolve_object_id(root)?;
        let mut index = 0_u64;
        let mut seen = HashSet::from([id]);
        let mut leaf = true;
        for _ in 0..PAGE_TREE_DEPTH_LIMIT {
            let Ok(parent) = node.get(b"Parent").and_then(Object::as_reference) else {
                return Ok(None);
            };
            let (parent, dict) = self.load_page_tree_node(parent)?;
            if !seen.insert(parent) || page_tree_node_kind(&dict)? != PageTreeNodeKind::Pages {
                return Ok(None);
            }
            let children = self.ensure_resolved_object(dict.get(b"Kids")?.clone())?;
            let kids = children.as_array()?;
            let mut found = false;
            // A node whose /Count equals its /Kids length holds its n-th page
            // as its n-th child when that child is a page, as PageTreeResolver
            // resolves page numbers through it, so the page's position among
            // its siblings is its offset without loading them.
            if leaf && dict.has(b"Count") && self.load_page_tree_count(&dict)? == kids.len() as u64
            {
                if let Some(position) = kids
                    .iter()
                    .position(|kid| kid.as_reference().is_ok_and(|kid| kid == id))
                {
                    index = index.saturating_add(position as u64);
                    if index >= u64::from(count) {
                        return Ok(None);
                    }
                    found = true;
                }
            }
            for kid in if found { &[][..] } else { &kids[..] } {
                let child = kid.as_reference()?;
                if child == id {
                    found = true;
                    break;
                }
                let (resolved, child) = self.load_page_tree_node(child)?;
                if resolved == id {
                    found = true;
                    break;
                }
                let preceding = match page_tree_node_kind(&child)? {
                    PageTreeNodeKind::Page => 1,
                    PageTreeNodeKind::Pages => self.load_page_tree_count(&child)?,
                };
                index = index.saturating_add(preceding);
                if index >= u64::from(count) {
                    return Ok(None);
                }
            }
            if !found {
                return Ok(None);
            }
            if parent == root {
                return Ok(Some(u32::try_from(index)?));
            }
            (id, node) = (parent, dict);
            leaf = false;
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
        let ranges = read_page_label_ranges(&self.document, &labels, count)?;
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
                        || pdf_string_to_text(&Object::string_literal(key.clone())).as_deref()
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
                    if pdf_string_to_text(&key).as_deref() == Some(name) {
                        return Ok(Some(pair[1].clone()));
                    }
                }
            }
        }
        Ok(None)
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
                    json!(written_real(f64::from(n)))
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
