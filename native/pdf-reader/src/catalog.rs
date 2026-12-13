use crate::outline::read_pdf_outline;
use crate::types::{domain_error, PageTreeResolver, PdfObjectSource, Result};
use evb_pdf_wasm_support::NativeErrorCode;
use lopdf::{Dictionary, Object, ObjectId};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

pub const CATALOG_WALK_DEPTH_LIMIT: usize = 256;
pub const CATALOG_WALK_NODE_LIMIT: usize = 100_000;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfCombinePageLabelRange {
    pub page_index: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<u32>,
}

#[derive(Default)]
pub struct CatalogWalkState {
    visited: HashSet<ObjectId>,
    nodes: usize,
}

impl CatalogWalkState {
    pub fn new() -> Self {
        Self {
            visited: HashSet::new(),
            nodes: 0,
        }
    }

    pub fn enter(&mut self, object: &Object) -> bool {
        if self.nodes >= CATALOG_WALK_NODE_LIMIT {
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

    pub fn exhausted(&self) -> bool {
        self.nodes >= CATALOG_WALK_NODE_LIMIT
    }
}

pub const MAX_OC_GRAPH_DEPTH: usize = 64;
pub const MAX_OC_GRAPH_NODES: usize = 100_000;
pub const MAX_OC_ORDER_LABEL_BYTES: usize = 4 * 1024 * 1024;

/// The catalog parts a document shows. Each is read on its own and carries
/// either its value or, as `<part>Error`, the reason it could not be read, so a
/// broken outline leaves the page labels readable and the reverse.
pub fn read_pdf_document_catalog(document: &impl PdfObjectSource) -> serde_json::Value {
    let mut catalog = serde_json::Map::new();
    for (part, read) in [
        (
            "bookmarks",
            read_pdf_outline(document, true).map(|value| serde_json::json!(value)),
        ),
        (
            "pageLabels",
            read_pdf_page_labels(document).map(|value| serde_json::json!(value)),
        ),
    ] {
        match read {
            Ok(value) => catalog.insert(part.to_string(), value),
            Err(error) => catalog.insert(format!("{part}Error"), error.to_string().into()),
        };
    }
    catalog.into()
}

fn read_pdf_page_labels(document: &impl PdfObjectSource) -> Result<Vec<PdfCombinePageLabelRange>> {
    match document.dictionary(document.root_id()?)?.get(b"PageLabels") {
        Ok(page_labels_object) => {
            let page_count = PageTreeResolver::new(document)?.page_count();
            read_page_label_ranges(document, page_labels_object, page_count)
        }
        Err(_) => Ok(Vec::new()),
    }
}

pub fn resolve_catalog_dictionary<'a>(
    document: &'a impl PdfObjectSource,
    object: &'a Object,
    label: &str,
) -> Result<&'a Dictionary> {
    document
        .resolved(object)?
        .as_dict()
        .map_err(|error| format!("PDF catalog /{label} must be a dictionary: {error}").into())
}

const PAGE_LABEL_REFERENCE_LIMIT: usize = 128;

fn resolve_page_label_object<'a>(
    document: &'a impl PdfObjectSource,
    mut object: &'a Object,
) -> Option<&'a Object> {
    let mut seen = HashSet::new();
    for _ in 0..PAGE_LABEL_REFERENCE_LIMIT {
        let Ok(object_id) = object.as_reference() else {
            return Some(object);
        };
        if !seen.insert(object_id) {
            return None;
        }
        object = document.stored_object(object_id)?;
    }
    None
}

fn parse_file_origin_page_label_pair(
    document: &impl PdfObjectSource,
    key_object: &Object,
    value_object: &Object,
    source_page_count: u32,
) -> Option<(u32, PdfCombinePageLabelRange)> {
    let raw_key = resolve_page_label_object(document, key_object)?
        .as_i64()
        .ok()?;
    if raw_key < 0 {
        return None;
    }
    let page_index = u32::try_from(raw_key).ok()?;
    if page_index >= source_page_count {
        return None;
    }
    let dictionary = resolve_page_label_object(document, value_object)?
        .as_dict()
        .ok()?;
    if let Ok(kind) = dictionary.get(b"Type") {
        let resolved_kind = resolve_page_label_object(document, kind)?;
        if !resolved_kind.is_null() && resolved_kind.as_name().ok() != Some(b"PageLabel") {
            return None;
        }
    }
    let style = match dictionary.get(b"S") {
        Ok(value) => {
            let resolved = resolve_page_label_object(document, value)?;
            if resolved.is_null() {
                None
            } else {
                let name = resolved.as_name().ok()?;
                if !matches!(name, b"D" | b"R" | b"r" | b"A" | b"a") {
                    return None;
                }
                Some(String::from_utf8_lossy(name).into_owned())
            }
        }
        Err(_) => None,
    };
    let prefix = match dictionary.get(b"P") {
        Ok(value) => {
            let resolved = resolve_page_label_object(document, value)?;
            if resolved.is_null() {
                None
            } else {
                Some(lopdf::decode_text_string(resolved).ok()?)
            }
        }
        Err(_) => None,
    };
    let start = match dictionary.get(b"St") {
        Ok(value) => {
            let resolved = resolve_page_label_object(document, value)?;
            if resolved.is_null() {
                None
            } else {
                let raw_start = resolved.as_i64().ok()?;
                if raw_start < 1 {
                    return None;
                }
                Some(u32::try_from(raw_start).ok()?)
            }
        }
        Err(_) => None,
    };
    Some((
        page_index,
        PdfCombinePageLabelRange {
            page_index,
            style,
            prefix,
            start,
        },
    ))
}

/// Reads file-origin `/PageLabels` ranges tolerantly: malformed branch containers
/// and invalid leaf pairs (negative/past-end/oversized keys, invalid `/St`, `/S`,
/// `/P`, or `/Type`) are skipped so valid siblings survive. Repeated node IDs are
/// skipped independently of depth and node/pair traversal budgets, which still fail.
pub fn read_page_label_ranges(
    document: &impl PdfObjectSource,
    page_labels_object: &Object,
    source_page_count: u32,
) -> Result<Vec<PdfCombinePageLabelRange>> {
    let mut visited = HashSet::new();
    let mut visited_nodes = 0usize;
    let mut attempted_pairs = 0usize;
    let mut entries: BTreeMap<u32, PdfCombinePageLabelRange> = BTreeMap::new();

    // PDF.js visits siblings before descendants and reads /Nums only on leaves.
    let mut queue = std::collections::VecDeque::from([(page_labels_object, 0usize)]);
    while let Some((node_object, depth)) = queue.pop_front() {
        if depth >= CATALOG_WALK_DEPTH_LIMIT {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "PageLabels number tree exceeds the traversal depth limit",
            ));
        }
        if visited_nodes >= CATALOG_WALK_NODE_LIMIT {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "PageLabels number tree exceeds the node limit",
            ));
        }
        visited_nodes += 1;
        if let Ok(object_id) = node_object.as_reference() {
            if !visited.insert(object_id) {
                continue;
            }
        }
        let Some(node) = resolve_page_label_object(document, node_object)
            .and_then(|object| object.as_dict().ok())
        else {
            continue;
        };
        if let Ok(kids_object) = node.get(b"Kids") {
            let Some(kids) = resolve_page_label_object(document, kids_object)
                .and_then(|object| object.as_array().ok())
            else {
                continue;
            };
            let remaining_nodes =
                CATALOG_WALK_NODE_LIMIT.saturating_sub(visited_nodes + queue.len());
            if kids.len() > remaining_nodes {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "PageLabels number tree exceeds the node limit",
                ));
            }
            queue.extend(kids.iter().map(|kid| (kid, depth + 1)));
        } else if let Ok(nums_object) = node.get(b"Nums") {
            let Some(nums) = resolve_page_label_object(document, nums_object)
                .and_then(|object| object.as_array().ok())
            else {
                continue;
            };
            let pair_count = nums.len() / 2;
            attempted_pairs = attempted_pairs.saturating_add(pair_count);
            if attempted_pairs > CATALOG_WALK_NODE_LIMIT {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "PageLabels number tree exceeds the node limit",
                ));
            }
            for pair in nums.chunks_exact(2) {
                if let Some((page_index, range)) = parse_file_origin_page_label_pair(
                    document,
                    &pair[0],
                    &pair[1],
                    source_page_count,
                ) {
                    entries.insert(page_index, range);
                }
            }
        }
    }
    Ok(entries.into_values().collect())
}

/// Starts the labels at the first page with decimal numbers, as a reader
/// labels the pages before a tree's first range.
pub fn add_implicit_default_page_label_range(
    ranges: &mut Vec<PdfCombinePageLabelRange>,
    page_count: u32,
) {
    if page_count > 0 && ranges.first().is_none_or(|range| range.page_index > 0) {
        ranges.insert(
            0,
            PdfCombinePageLabelRange {
                page_index: 0,
                style: Some("D".to_string()),
                prefix: None,
                start: None,
            },
        );
    }
}
