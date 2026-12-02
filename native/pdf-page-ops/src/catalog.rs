use super::*;
pub(crate) use evb_native_support::pdf_catalog::{
    is_implicit_default_page_labels, normalize_page_label_range, normalize_page_label_ranges,
};
use lopdf::dictionary;
use serde::Serialize;

pub(super) const CATALOG_WALK_DEPTH_LIMIT: usize = 256;
pub(crate) const CATALOG_WALK_NODE_LIMIT: usize = 100_000;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PdfCombinePageLabelRange {
    pub(crate) page_index: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) style: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) start: Option<u32>,
}

pub(crate) struct CatalogWalkState {
    visited: HashSet<ObjectId>,
    nodes: usize,
}

impl CatalogWalkState {
    pub(crate) fn new() -> Self {
        Self {
            visited: HashSet::new(),
            nodes: 0,
        }
    }

    pub(crate) fn enter(&mut self, object: &Object) -> bool {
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

    pub(crate) fn exhausted(&self) -> bool {
        self.nodes >= CATALOG_WALK_NODE_LIMIT
    }
}

const MAX_OC_GRAPH_DEPTH: usize = 64;
const MAX_OC_GRAPH_NODES: usize = 100_000;
const MAX_OC_ORDER_LABEL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(crate) struct OptionalContentSource<'a> {
    pub index: usize,
    pub document: &'a Document,
    pub catalog_id: ObjectId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OptionalContentMode {
    Preserve,
    /// Consumed by WS-07b composed print layout (L-08).
    #[allow(dead_code)]
    Print,
}

fn optional_content_limit(message: impl Into<String>) -> Box<dyn Error> {
    domain_error(NativeErrorCode::TooLarge, message)
}

fn optional_content_invalid(message: impl Into<String>) -> Box<dyn Error> {
    domain_error(NativeErrorCode::InvalidRequest, message)
}

fn push_object_graph_children<'a>(
    stack: &mut Vec<(&'a Object, usize)>,
    children: impl IntoIterator<Item = &'a Object>,
    child_depth: usize,
    visited_nodes: usize,
    max_depth: usize,
    max_nodes: usize,
) -> Result<()> {
    if child_depth > max_depth {
        return Err(optional_content_limit(format!(
            "PDF optional-content graph exceeds the {max_depth}-level traversal ceiling"
        )));
    }
    for child in children {
        if visited_nodes.saturating_add(stack.len()) >= max_nodes {
            return Err(optional_content_limit(format!(
                "PDF optional-content graph exceeds the {max_nodes}-node traversal ceiling"
            )));
        }
        stack.push((child, child_depth));
    }
    Ok(())
}

fn check_oc_graph_limits_with(
    document: &Document,
    root: &Object,
    max_depth: usize,
    max_nodes: usize,
) -> Result<()> {
    let mut seen = HashSet::new();
    let mut stack = vec![(root, 0usize)];
    let mut visited_nodes = 0usize;
    while let Some((object, depth)) = stack.pop() {
        if visited_nodes >= max_nodes {
            return Err(optional_content_limit(format!(
                "PDF optional-content graph exceeds the {max_nodes}-node traversal ceiling"
            )));
        }
        visited_nodes += 1;
        let child_depth = depth.saturating_add(1);
        match object {
            Object::Reference(object_id) => {
                if !seen.insert(*object_id) {
                    continue;
                }
                let Some(referenced) = document.objects.get(object_id) else {
                    continue;
                };
                push_object_graph_children(
                    &mut stack,
                    std::iter::once(referenced),
                    child_depth,
                    visited_nodes,
                    max_depth,
                    max_nodes,
                )?;
            }
            Object::Array(items) => push_object_graph_children(
                &mut stack,
                items,
                child_depth,
                visited_nodes,
                max_depth,
                max_nodes,
            )?,
            Object::Dictionary(dictionary) => push_object_graph_children(
                &mut stack,
                dictionary.iter().map(|(_, value)| value),
                child_depth,
                visited_nodes,
                max_depth,
                max_nodes,
            )?,
            Object::Stream(stream) => push_object_graph_children(
                &mut stack,
                stream.dict.iter().map(|(_, value)| value),
                child_depth,
                visited_nodes,
                max_depth,
                max_nodes,
            )?,
            _ => {}
        }
    }
    Ok(())
}

enum ResolvedOc<'a> {
    Value(Option<ObjectId>, &'a Object),
    Dangling,
    Cyclic,
    TooDeep,
}

fn resolve_oc<'a>(document: &'a Document, mut object: &'a Object) -> ResolvedOc<'a> {
    let mut current_id = None;
    let mut seen = HashSet::new();
    let mut depth = 0usize;
    while let Object::Reference(id) = object {
        if depth >= MAX_OC_GRAPH_DEPTH {
            return ResolvedOc::TooDeep;
        }
        if !seen.insert(*id) {
            return ResolvedOc::Cyclic;
        }
        let Some(next) = document.objects.get(id) else {
            return ResolvedOc::Dangling;
        };
        current_id = Some(*id);
        object = next;
        depth += 1;
    }
    ResolvedOc::Value(current_id, object)
}

fn is_ocg_dictionary(document: &Document, dictionary: &Dictionary) -> Result<bool> {
    let Ok(kind) = dictionary.get(b"Type") else {
        return Ok(false);
    };
    match resolve_oc(document, kind) {
        ResolvedOc::Value(_, Object::Name(name)) => Ok(name == b"OCG"),
        ResolvedOc::TooDeep => Err(optional_content_limit(format!(
            "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
        ))),
        _ => Ok(false),
    }
}

fn resolve_ocg_id(document: &Document, object: &Object) -> Result<Option<ObjectId>> {
    match resolve_oc(document, object) {
        ResolvedOc::Value(Some(id), Object::Dictionary(dictionary)) => {
            Ok(is_ocg_dictionary(document, dictionary)?.then_some(id))
        }
        ResolvedOc::TooDeep => Err(optional_content_limit(format!(
            "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
        ))),
        _ => Ok(None),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OcBaseState {
    On,
    Off,
    Unchanged,
}

fn parse_oc_base_state(
    document: &Document,
    config: &Dictionary,
    is_default: bool,
) -> Result<OcBaseState> {
    let Ok(base) = config.get(b"BaseState") else {
        return Ok(OcBaseState::On);
    };
    if base.is_null() {
        return Ok(OcBaseState::On);
    }
    match resolve_oc(document, base) {
        ResolvedOc::Value(_, Object::Null) => Ok(OcBaseState::On),
        ResolvedOc::Value(_, Object::Name(name)) => match name.as_slice() {
            b"ON" => Ok(OcBaseState::On),
            b"OFF" => Ok(OcBaseState::Off),
            b"Unchanged" => Ok(if is_default {
                OcBaseState::On
            } else {
                OcBaseState::Unchanged
            }),
            _ => Err(optional_content_invalid(
                "PDF optional-content /BaseState has an unsupported value",
            )),
        },
        ResolvedOc::TooDeep => Err(optional_content_limit(format!(
            "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
        ))),
        _ => Err(optional_content_invalid(
            "PDF optional-content /BaseState is unreadable",
        )),
    }
}

fn parse_oc_group_array(
    document: &Document,
    dictionary: &Dictionary,
    key: &[u8],
    required_readable: bool,
) -> Result<Vec<ObjectId>> {
    let Ok(entry) = dictionary.get(key) else {
        return Ok(Vec::new());
    };
    if entry.is_null() {
        return Ok(Vec::new());
    }
    let items = match resolve_oc(document, entry) {
        ResolvedOc::Value(_, Object::Null) => return Ok(Vec::new()),
        ResolvedOc::Value(_, Object::Array(items)) => items,
        ResolvedOc::TooDeep => {
            return Err(optional_content_limit(format!(
                "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
            )));
        }
        _ if required_readable => {
            return Err(optional_content_invalid(format!(
                "PDF optional-content /{} array is unreadable",
                String::from_utf8_lossy(key)
            )));
        }
        _ => return Ok(Vec::new()),
    };
    let mut seen = HashSet::new();
    let mut groups = Vec::new();
    for item in items {
        if let Some(id) = resolve_ocg_id(document, item)? {
            if seen.insert(id) {
                groups.push(id);
            }
        }
    }
    Ok(groups)
}

#[derive(Clone)]
enum OcOrderNode {
    Group(ObjectId),
    Label(Object),
    SubArray(Vec<OcOrderNode>),
}

#[derive(Clone)]
enum OcOrderSpec {
    Absent,
    ExplicitEmpty,
    Items(Vec<OcOrderNode>),
}

#[derive(Default)]
struct OcOrderBudget {
    nodes: usize,
    label_bytes: usize,
}

impl OcOrderBudget {
    fn charge_node(&mut self) -> Result<()> {
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_OC_GRAPH_NODES {
            return Err(optional_content_limit(format!(
                "PDF optional-content graph exceeds the {MAX_OC_GRAPH_NODES}-node traversal ceiling"
            )));
        }
        Ok(())
    }

    fn charge_label_bytes(&mut self, len: usize) -> Result<()> {
        self.label_bytes = self.label_bytes.saturating_add(len);
        if self.label_bytes > MAX_OC_ORDER_LABEL_BYTES {
            return Err(optional_content_limit(format!(
                "PDF optional-content /Order labels exceed the {MAX_OC_ORDER_LABEL_BYTES}-byte ceiling"
            )));
        }
        Ok(())
    }
}

fn parse_oc_order_array(
    document: &Document,
    items: &[Object],
    depth: usize,
    order_budget: &mut OcOrderBudget,
) -> Result<Vec<OcOrderNode>> {
    if depth > MAX_OC_GRAPH_DEPTH {
        return Err(optional_content_limit(format!(
            "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
        )));
    }
    order_budget.charge_node()?;
    let mut leading_label = None;
    let mut members = Vec::new();
    for (index, item) in items.iter().enumerate() {
        order_budget.charge_node()?;
        match resolve_oc(document, item) {
            ResolvedOc::TooDeep => {
                return Err(optional_content_limit(format!(
                    "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                )));
            }
            ResolvedOc::Value(Some(id), Object::Dictionary(dictionary))
                if is_ocg_dictionary(document, dictionary)? =>
            {
                members.push(OcOrderNode::Group(id));
            }
            ResolvedOc::Value(_, Object::Array(sub_items)) => {
                let sub = parse_oc_order_array(document, sub_items, depth + 1, order_budget)?;
                if !sub.is_empty() {
                    members.push(OcOrderNode::SubArray(sub));
                }
            }
            ResolvedOc::Value(_, Object::String(bytes, format)) if index == 0 => {
                order_budget.charge_label_bytes(bytes.len())?;
                leading_label = Some(Object::String(bytes.clone(), *format));
            }
            _ => {}
        }
    }
    if members.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(label) = leading_label {
        let mut with_label = Vec::with_capacity(members.len() + 1);
        with_label.push(OcOrderNode::Label(label));
        with_label.extend(members);
        Ok(with_label)
    } else {
        Ok(members)
    }
}

fn parse_oc_order(
    document: &Document,
    config: &Dictionary,
    order_budget: &mut OcOrderBudget,
) -> Result<OcOrderSpec> {
    let Ok(entry) = config.get(b"Order") else {
        return Ok(OcOrderSpec::Absent);
    };
    if entry.is_null() {
        return Ok(OcOrderSpec::Absent);
    }
    let items = match resolve_oc(document, entry) {
        ResolvedOc::Value(_, Object::Null) => return Ok(OcOrderSpec::Absent),
        ResolvedOc::Value(_, Object::Array(items)) => items,
        ResolvedOc::TooDeep => {
            return Err(optional_content_limit(format!(
                "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
            )));
        }
        _ => return Ok(OcOrderSpec::Absent),
    };
    if items.is_empty() {
        order_budget.charge_node()?;
        return Ok(OcOrderSpec::ExplicitEmpty);
    }
    let parsed = parse_oc_order_array(document, items, 0, order_budget)?;
    if parsed.is_empty() {
        Ok(OcOrderSpec::Absent)
    } else {
        Ok(OcOrderSpec::Items(parsed))
    }
}

#[derive(Clone)]
struct OcUsageApplication {
    event: Vec<u8>,
    categories: Vec<Vec<u8>>,
    ocgs: Vec<ObjectId>,
}

fn parse_oc_usage_applications(
    document: &Document,
    config: &Dictionary,
    require_readable: bool,
) -> Result<Vec<OcUsageApplication>> {
    let Ok(entry) = config.get(b"AS") else {
        return Ok(Vec::new());
    };
    if entry.is_null() {
        return Ok(Vec::new());
    }
    let items = match resolve_oc(document, entry) {
        ResolvedOc::Value(_, Object::Null) => return Ok(Vec::new()),
        ResolvedOc::Value(_, Object::Array(items)) => items,
        ResolvedOc::TooDeep => {
            return Err(optional_content_limit(format!(
                "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
            )));
        }
        _ if require_readable => {
            return Err(optional_content_invalid(
                "PDF optional-content /AS array is unreadable",
            ));
        }
        _ => return Ok(Vec::new()),
    };
    let mut rules = Vec::new();
    for item in items {
        let dict = match resolve_oc(document, item) {
            ResolvedOc::Value(_, Object::Dictionary(dict)) => dict,
            ResolvedOc::TooDeep => {
                return Err(optional_content_limit(format!(
                    "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                )));
            }
            _ => continue,
        };
        let event = match dict
            .get(b"Event")
            .ok()
            .map(|value| resolve_oc(document, value))
        {
            Some(ResolvedOc::Value(_, Object::Name(name))) => name.clone(),
            Some(ResolvedOc::TooDeep) => {
                return Err(optional_content_limit(format!(
                    "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                )));
            }
            _ => continue,
        };
        let categories_arr = match dict
            .get(b"Category")
            .ok()
            .map(|value| resolve_oc(document, value))
        {
            Some(ResolvedOc::Value(_, Object::Array(items))) => items,
            Some(ResolvedOc::TooDeep) => {
                return Err(optional_content_limit(format!(
                    "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                )));
            }
            _ => continue,
        };
        let mut categories = Vec::new();
        for cat in categories_arr {
            match resolve_oc(document, cat) {
                ResolvedOc::Value(_, Object::Name(name)) => categories.push(name.clone()),
                ResolvedOc::TooDeep => {
                    return Err(optional_content_limit(format!(
                        "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                    )));
                }
                _ => {}
            }
        }
        if categories.is_empty() {
            continue;
        }
        let ocgs = parse_oc_group_array(document, dict, b"OCGs", false)?;
        if ocgs.is_empty() {
            continue;
        }
        rules.push(OcUsageApplication {
            event,
            categories,
            ocgs,
        });
    }
    Ok(rules)
}

fn parse_oc_rb_groups(document: &Document, config: &Dictionary) -> Result<Vec<Vec<ObjectId>>> {
    let Ok(entry) = config.get(b"RBGroups") else {
        return Ok(Vec::new());
    };
    if entry.is_null() {
        return Ok(Vec::new());
    }
    let rows = match resolve_oc(document, entry) {
        ResolvedOc::Value(_, Object::Null) => return Ok(Vec::new()),
        ResolvedOc::Value(_, Object::Array(rows)) => rows,
        ResolvedOc::TooDeep => {
            return Err(optional_content_limit(format!(
                "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
            )));
        }
        _ => return Ok(Vec::new()),
    };
    let mut output = Vec::new();
    for row in rows {
        let items = match resolve_oc(document, row) {
            ResolvedOc::Value(_, Object::Array(items)) => items,
            ResolvedOc::TooDeep => {
                return Err(optional_content_limit(format!(
                    "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                )));
            }
            _ => continue,
        };
        let mut seen = HashSet::new();
        let mut group_row = Vec::new();
        for item in items {
            if let Some(id) = resolve_ocg_id(document, item)? {
                if seen.insert(id) {
                    group_row.push(id);
                }
            }
        }
        if group_row.len() >= 2 {
            output.push(group_row);
        }
    }
    Ok(output)
}

#[derive(Clone, Default)]
struct OcConfigMetadata {
    name: Option<Object>,
    creator: Option<Object>,
    intent: Option<Object>,
    list_mode: Option<Vec<u8>>,
}

fn parse_oc_config_metadata(document: &Document, config: &Dictionary) -> Result<OcConfigMetadata> {
    let mut metadata = OcConfigMetadata::default();
    if let Ok(value) = config.get(b"Name") {
        match resolve_oc(document, value) {
            ResolvedOc::Value(_, Object::String(bytes, fmt)) => {
                metadata.name = Some(Object::String(bytes.clone(), *fmt));
            }
            ResolvedOc::TooDeep => {
                return Err(optional_content_limit(format!(
                    "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                )));
            }
            _ => {}
        }
    }
    if let Ok(value) = config.get(b"Creator") {
        match resolve_oc(document, value) {
            ResolvedOc::Value(_, Object::String(bytes, fmt)) => {
                metadata.creator = Some(Object::String(bytes.clone(), *fmt));
            }
            ResolvedOc::TooDeep => {
                return Err(optional_content_limit(format!(
                    "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                )));
            }
            _ => {}
        }
    }
    if let Ok(value) = config.get(b"Intent") {
        match resolve_oc(document, value) {
            ResolvedOc::Value(_, Object::Name(name)) => {
                metadata.intent = Some(Object::Name(name.clone()));
            }
            ResolvedOc::Value(_, Object::Array(items)) => {
                let mut names = Vec::new();
                for item in items {
                    match resolve_oc(document, item) {
                        ResolvedOc::Value(_, Object::Name(name)) => {
                            names.push(Object::Name(name.clone()));
                        }
                        ResolvedOc::TooDeep => {
                            return Err(optional_content_limit(format!(
                                "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                            )));
                        }
                        _ => {}
                    }
                }
                if !names.is_empty() {
                    metadata.intent = Some(Object::Array(names));
                }
            }
            ResolvedOc::TooDeep => {
                return Err(optional_content_limit(format!(
                    "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                )));
            }
            _ => {}
        }
    }
    if let Ok(value) = config.get(b"ListMode") {
        match resolve_oc(document, value) {
            ResolvedOc::Value(_, Object::Name(name))
                if matches!(name.as_slice(), b"AllPages" | b"VisiblePages") =>
            {
                metadata.list_mode = Some(name.clone());
            }
            ResolvedOc::TooDeep => {
                return Err(optional_content_limit(format!(
                    "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                )));
            }
            _ => {}
        }
    }
    Ok(metadata)
}

fn read_ocg_print_state(document: &Document, group_id: ObjectId) -> Result<Option<bool>> {
    let Ok(group) = document.get_dictionary(group_id) else {
        return Ok(None);
    };
    let Ok(usage) = group.get(b"Usage") else {
        return Ok(None);
    };
    let ResolvedOc::Value(_, Object::Dictionary(usage)) = resolve_oc(document, usage) else {
        return Ok(None);
    };
    let Ok(print) = usage.get(b"Print") else {
        return Ok(None);
    };
    let ResolvedOc::Value(_, Object::Dictionary(print)) = resolve_oc(document, print) else {
        return Ok(None);
    };
    let Ok(state) = print.get(b"PrintState") else {
        return Ok(None);
    };
    match resolve_oc(document, state) {
        ResolvedOc::Value(_, Object::Name(name)) if name == b"ON" => Ok(Some(true)),
        ResolvedOc::Value(_, Object::Name(name)) if name == b"OFF" => Ok(Some(false)),
        ResolvedOc::TooDeep => Err(optional_content_limit(format!(
            "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
        ))),
        _ => Ok(None),
    }
}

struct ParsedAltConfig {
    base_state: OcBaseState,
    on: Vec<ObjectId>,
    off: Vec<ObjectId>,
    order: OcOrderSpec,
    usage_apps: Vec<OcUsageApplication>,
    rb_groups: Vec<Vec<ObjectId>>,
    locked: Vec<ObjectId>,
    metadata: OcConfigMetadata,
}

struct ParsedOcSource {
    source_index: usize,
    has_properties: bool,
    ocgs: Vec<ObjectId>,
    off_groups: Vec<ObjectId>,
    order: OcOrderSpec,
    usage_apps: Vec<OcUsageApplication>,
    rb_groups: Vec<Vec<ObjectId>>,
    locked: Vec<ObjectId>,
    metadata: OcConfigMetadata,
    configs: Vec<ParsedAltConfig>,
}

fn collect_source_resource_ocgs(
    document: &Document,
    catalog_id: ObjectId,
) -> Result<Vec<ObjectId>> {
    let mut seen_objects = HashSet::new();
    let mut seen_ocgs = HashSet::new();
    let mut ocgs = Vec::new();
    let mut visited_nodes = 0usize;
    let pages =
        crate::pdf_source::collect_document_pages_bounded(document, Some(MAX_OC_GRAPH_NODES))
            .unwrap_or_default();
    let mut stack: Vec<(&Object, usize)> = Vec::new();
    for page_id in pages.values() {
        if let Ok(Some(resources)) =
            crate::page_geometry::resolve_inherited_object(document, *page_id, b"Resources")
        {
            stack.push((resources, 0));
        }
        if let Ok(page) = document.get_dictionary(*page_id) {
            if let Ok(annots) = page.get(b"Annots") {
                stack.push((annots, 0));
            }
        }
    }
    let _ = catalog_id;
    while let Some((object, depth)) = stack.pop() {
        if visited_nodes >= MAX_OC_GRAPH_NODES {
            break;
        }
        visited_nodes += 1;
        if depth > MAX_OC_GRAPH_DEPTH {
            continue;
        }
        match object {
            Object::Reference(id) => {
                if !seen_objects.insert(*id) {
                    continue;
                }
                let Some(referenced) = document.objects.get(id) else {
                    continue;
                };
                if let Object::Dictionary(dict) = referenced {
                    if is_ocg_dictionary(document, dict)? {
                        if seen_ocgs.insert(*id) {
                            ocgs.push(*id);
                        }
                        continue;
                    }
                    if matches!(
                        dict.get(b"Type").and_then(Object::as_name),
                        Ok(b"Page" | b"Pages" | b"Catalog")
                    ) {
                        continue;
                    }
                    for (key, value) in dict.iter() {
                        if matches!(
                            key.as_slice(),
                            b"Properties"
                                | b"XObject"
                                | b"Resources"
                                | b"OC"
                                | b"OCGs"
                                | b"VE"
                                | b"AP"
                                | b"N"
                                | b"R"
                                | b"D"
                        ) {
                            stack.push((value, depth + 1));
                        }
                    }
                } else if let Object::Stream(stream) = referenced {
                    for (key, value) in stream.dict.iter() {
                        if matches!(key.as_slice(), b"Resources" | b"OC") {
                            stack.push((value, depth + 1));
                        }
                    }
                } else if let Object::Array(items) = referenced {
                    for item in items {
                        stack.push((item, depth + 1));
                    }
                }
            }
            Object::Dictionary(dict) => {
                for (key, value) in dict.iter() {
                    if matches!(
                        key.as_slice(),
                        b"Properties"
                            | b"XObject"
                            | b"Resources"
                            | b"OC"
                            | b"OCGs"
                            | b"VE"
                            | b"AP"
                            | b"N"
                            | b"R"
                            | b"D"
                    ) || depth > 0
                    {
                        stack.push((value, depth + 1));
                    }
                }
            }
            Object::Array(items) => {
                for item in items {
                    stack.push((item, depth + 1));
                }
            }
            _ => {}
        }
    }
    Ok(ocgs)
}

fn parse_oc_source(
    source: &OptionalContentSource<'_>,
    mode: OptionalContentMode,
    order_budget: &mut OcOrderBudget,
) -> Result<Option<ParsedOcSource>> {
    let catalog = source
        .document
        .get_dictionary(source.catalog_id)
        .map_err(|_| optional_content_invalid("PDF catalog could not be read"))?;
    let Ok(properties_obj) = catalog.get(b"OCProperties") else {
        return Ok(None);
    };
    check_oc_graph_limits_with(
        source.document,
        properties_obj,
        MAX_OC_GRAPH_DEPTH,
        MAX_OC_GRAPH_NODES,
    )?;
    if properties_obj.is_null() {
        return Ok(None);
    }
    let properties = match resolve_oc(source.document, properties_obj) {
        ResolvedOc::Value(_, Object::Null) => return Ok(None),
        ResolvedOc::Value(_, Object::Dictionary(dict)) => dict,
        ResolvedOc::TooDeep => {
            return Err(optional_content_limit(format!(
                "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
            )));
        }
        _ => {
            return Err(optional_content_invalid(
                "PDF /OCProperties must be a dictionary",
            ));
        }
    };

    // Required /D must be readable; never drop /OCProperties and reveal hidden layers.
    let d_obj = properties.get(b"D").map_err(|_| {
        optional_content_invalid("PDF /OCProperties is missing required /D configuration")
    })?;
    if d_obj.is_null() {
        return Err(optional_content_invalid(
            "PDF /OCProperties /D must be a dictionary",
        ));
    }
    let d_dict = match resolve_oc(source.document, d_obj) {
        ResolvedOc::Value(_, Object::Dictionary(dict)) => dict,
        ResolvedOc::TooDeep => {
            return Err(optional_content_limit(format!(
                "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
            )));
        }
        _ => {
            return Err(optional_content_invalid(
                "PDF /OCProperties /D is unreadable or malformed",
            ));
        }
    };

    let has_ocgs_key = properties
        .get(b"OCGs")
        .ok()
        .is_some_and(|value| !value.is_null());
    let mut ocgs = parse_oc_group_array(source.document, properties, b"OCGs", has_ocgs_key)?;
    let mut ocg_set: HashSet<ObjectId> = ocgs.iter().copied().collect();

    let base_state = parse_oc_base_state(source.document, d_dict, true)?;
    let d_on = parse_oc_group_array(source.document, d_dict, b"ON", true)?;
    let d_off = parse_oc_group_array(source.document, d_dict, b"OFF", true)?;
    let locked = parse_oc_group_array(source.document, d_dict, b"Locked", false)?;
    let order = parse_oc_order(source.document, d_dict, order_budget)?;
    let usage_apps = parse_oc_usage_applications(
        source.document,
        d_dict,
        matches!(mode, OptionalContentMode::Print),
    )?;
    let rb_groups = parse_oc_rb_groups(source.document, d_dict)?;
    let metadata = parse_oc_config_metadata(source.document, d_dict)?;

    // Include valid OCGs named in D's ON/OFF even if omitted from /OCGs.
    for id in d_on.iter().chain(d_off.iter()) {
        if ocg_set.insert(*id) {
            ocgs.push(*id);
        }
    }
    let mut configs = Vec::new();
    if matches!(mode, OptionalContentMode::Preserve) {
        if let Ok(configs_obj) = properties.get(b"Configs") {
            if let ResolvedOc::Value(_, Object::Array(config_items)) =
                resolve_oc(source.document, configs_obj)
            {
                for item in config_items {
                    let dict = match resolve_oc(source.document, item) {
                        ResolvedOc::Value(_, Object::Dictionary(dict)) => dict,
                        ResolvedOc::TooDeep => {
                            return Err(optional_content_limit(format!(
                                "PDF optional-content graph exceeds the {MAX_OC_GRAPH_DEPTH}-level traversal ceiling"
                            )));
                        }
                        _ => continue,
                    };
                    let Ok(alt_base) = parse_oc_base_state(source.document, dict, false) else {
                        continue;
                    };
                    let alt_on = parse_oc_group_array(source.document, dict, b"ON", false)?;
                    let alt_off = parse_oc_group_array(source.document, dict, b"OFF", false)?;
                    for id in alt_on.iter().chain(alt_off.iter()) {
                        if ocg_set.insert(*id) {
                            ocgs.push(*id);
                        }
                    }
                    let alt_order = parse_oc_order(source.document, dict, order_budget)?;
                    let alt_usage_apps = parse_oc_usage_applications(source.document, dict, false)?;
                    let alt_rb_groups = parse_oc_rb_groups(source.document, dict)?;
                    let alt_locked = parse_oc_group_array(source.document, dict, b"Locked", false)?;
                    let alt_metadata = parse_oc_config_metadata(source.document, dict)?;
                    configs.push(ParsedAltConfig {
                        base_state: alt_base,
                        on: alt_on,
                        off: alt_off,
                        order: alt_order,
                        usage_apps: alt_usage_apps,
                        rb_groups: alt_rb_groups,
                        locked: alt_locked,
                        metadata: alt_metadata,
                    });
                }
            }
        }
    }

    if !has_ocgs_key && ocgs.is_empty() && base_state == OcBaseState::Off {
        return Err(optional_content_invalid(
            "PDF /OCProperties /OCGs is missing while /D /BaseState is /OFF",
        ));
    }
    if ocgs.is_empty() {
        return Ok(None);
    }

    // Evaluate effective default visibility: BaseState, then ON, then OFF wins conflicts.
    let mut visible: HashMap<ObjectId, bool> = ocgs
        .iter()
        .map(|&id| (id, !matches!(base_state, OcBaseState::Off)))
        .collect();
    for id in &d_on {
        visible.insert(*id, true);
    }
    for id in &d_off {
        visible.insert(*id, false);
    }

    if matches!(mode, OptionalContentMode::Print) {
        let mut print_states = HashMap::with_capacity(ocgs.len());
        for &id in &ocgs {
            if let Some(state) = read_ocg_print_state(source.document, id)? {
                print_states.insert(id, state);
            }
        }
        let mut scoped_off = HashSet::new();
        let mut scoped_on = HashSet::new();
        for rule in &usage_apps {
            if rule.event == b"Print" && rule.categories.iter().any(|c| c == b"Print") {
                for &id in &rule.ocgs {
                    match print_states.get(&id).copied() {
                        Some(false) => {
                            scoped_off.insert(id);
                        }
                        Some(true) => {
                            scoped_on.insert(id);
                        }
                        None => {}
                    }
                }
            }
        }
        for &id in &ocgs {
            let final_vis = if scoped_off.contains(&id) {
                false
            } else if scoped_on.contains(&id) {
                true
            } else if print_states.get(&id).copied() == Some(false) {
                false
            } else {
                *visible.get(&id).unwrap_or(&true)
            };
            visible.insert(id, final_vis);
        }
    }

    let off_groups = ocgs
        .iter()
        .copied()
        .filter(|id| !visible.get(id).copied().unwrap_or(true))
        .collect::<Vec<_>>();

    Ok(Some(ParsedOcSource {
        source_index: source.index,
        has_properties: true,
        ocgs,
        off_groups,
        order,
        usage_apps,
        rb_groups,
        locked,
        metadata,
        configs,
    }))
}

fn remap_order_nodes(
    source_index: usize,
    nodes: &[OcOrderNode],
    order_budget: &mut OcOrderBudget,
    map_id: &mut impl FnMut(usize, ObjectId) -> Result<ObjectId>,
) -> Result<Vec<Object>> {
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        order_budget.charge_node()?;
        match node {
            OcOrderNode::Group(id) => out.push(Object::Reference(map_id(source_index, *id)?)),
            OcOrderNode::Label(label) => {
                if let Object::String(bytes, _) = label {
                    order_budget.charge_label_bytes(bytes.len())?;
                }
                out.push(label.clone());
            }
            OcOrderNode::SubArray(children) => {
                let mapped = remap_order_nodes(source_index, children, order_budget, map_id)?;
                if !mapped.is_empty() {
                    out.push(Object::Array(mapped));
                }
            }
        }
    }
    Ok(out)
}

fn remap_group_list(
    source_index: usize,
    ids: &[ObjectId],
    map_id: &mut impl FnMut(usize, ObjectId) -> Result<ObjectId>,
) -> Result<Vec<ObjectId>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for &id in ids {
        let mapped = map_id(source_index, id)?;
        if seen.insert(mapped) {
            out.push(mapped);
        }
    }
    Ok(out)
}

fn emit_usage_apps(
    items: &[(usize, &[OcUsageApplication])],
    map_id: &mut impl FnMut(usize, ObjectId) -> Result<ObjectId>,
) -> Result<Vec<Object>> {
    let mut out = Vec::new();
    for &(source_index, rules) in items {
        for rule in rules {
            let mapped_ocgs = remap_group_list(source_index, &rule.ocgs, map_id)?;
            if mapped_ocgs.is_empty() {
                continue;
            }
            let categories = rule
                .categories
                .iter()
                .map(|c| Object::Name(c.clone()))
                .collect::<Vec<_>>();
            out.push(Object::Dictionary(dictionary! {
                "Event" => Object::Name(rule.event.clone()),
                "Category" => Object::Array(categories),
                "OCGs" => Object::Array(mapped_ocgs.into_iter().map(Object::Reference).collect()),
            }));
        }
    }
    Ok(out)
}

fn emit_rb_groups(
    items: &[(usize, &[Vec<ObjectId>])],
    map_id: &mut impl FnMut(usize, ObjectId) -> Result<ObjectId>,
) -> Result<Vec<Object>> {
    let mut out = Vec::new();
    for &(source_index, rows) in items {
        for row in rows {
            let mapped = remap_group_list(source_index, row, map_id)?;
            if mapped.len() >= 2 {
                out.push(Object::Array(
                    mapped.into_iter().map(Object::Reference).collect(),
                ));
            }
        }
    }
    Ok(out)
}

fn apply_config_metadata(
    dict: &mut Dictionary,
    metadata: &OcConfigMetadata,
    force_view_intent: bool,
) {
    if let Some(name) = &metadata.name {
        dict.set("Name", name.clone());
    }
    if let Some(creator) = &metadata.creator {
        dict.set("Creator", creator.clone());
    }
    if force_view_intent {
        dict.set("Intent", Object::Name(b"View".to_vec()));
    } else if let Some(intent) = &metadata.intent {
        dict.set("Intent", intent.clone());
    }
    if let Some(list_mode) = &metadata.list_mode {
        dict.set("ListMode", Object::Name(list_mode.clone()));
    }
}

pub(crate) fn merge_optional_content(
    sources: &[OptionalContentSource<'_>],
    mode: OptionalContentMode,
    mut map_ref: impl FnMut(usize, ObjectId) -> Result<ObjectId>,
) -> Result<Option<Dictionary>> {
    let mut parsed: Vec<ParsedOcSource> = Vec::new();
    let mut absent_indices: Vec<usize> = Vec::new();
    let mut order_budget = OcOrderBudget::default();

    for (pos, source) in sources.iter().enumerate() {
        if let Some(oc_source) = parse_oc_source(source, mode, &mut order_budget)? {
            parsed.push(oc_source);
        } else {
            absent_indices.push(pos);
        }
    }

    if parsed.is_empty() {
        return Ok(None);
    }

    // If any contributing source lacked /OCProperties but carries resource OCGs,
    // register those groups as ON so a merged catalog keeps them visible.
    if !absent_indices.is_empty() {
        for pos in absent_indices {
            let source = &sources[pos];
            let resource_ocgs = collect_source_resource_ocgs(source.document, source.catalog_id)?;
            if !resource_ocgs.is_empty() {
                parsed.push(ParsedOcSource {
                    source_index: source.index,
                    has_properties: false,
                    ocgs: resource_ocgs,
                    off_groups: Vec::new(),
                    order: OcOrderSpec::Absent,
                    usage_apps: Vec::new(),
                    rb_groups: Vec::new(),
                    locked: Vec::new(),
                    metadata: OcConfigMetadata::default(),
                    configs: Vec::new(),
                });
            }
        }
        parsed.sort_by_key(|entry| entry.source_index);
    }

    // Cache mapped IDs so each (source_index, source_id) is mapped once.
    let mut mapped_cache: HashMap<(usize, ObjectId), ObjectId> = HashMap::new();
    let mut map_id = |source_index: usize, source_id: ObjectId| -> Result<ObjectId> {
        if let Some(&target_id) = mapped_cache.get(&(source_index, source_id)) {
            return Ok(target_id);
        }
        let target_id = map_ref(source_index, source_id)?;
        mapped_cache.insert((source_index, source_id), target_id);
        Ok(target_id)
    };

    let mut all_ocgs_seen = HashSet::new();
    let mut all_ocgs = Vec::new();
    let mut all_off_seen = HashSet::new();
    let mut all_off = Vec::new();
    let mut all_locked_seen = HashSet::new();
    let mut all_locked = Vec::new();

    for entry in &parsed {
        for &id in &entry.ocgs {
            let mapped = map_id(entry.source_index, id)?;
            if all_ocgs_seen.insert(mapped) {
                all_ocgs.push(Object::Reference(mapped));
            }
        }
        for &id in &entry.off_groups {
            let mapped = map_id(entry.source_index, id)?;
            if all_off_seen.insert(mapped) {
                all_off.push(Object::Reference(mapped));
            }
        }
        if matches!(mode, OptionalContentMode::Preserve) {
            for &id in &entry.locked {
                let mapped = map_id(entry.source_index, id)?;
                if all_locked_seen.insert(mapped) {
                    all_locked.push(Object::Reference(mapped));
                }
            }
        }
    }

    if all_ocgs.is_empty() {
        return Ok(None);
    }

    let multi_source = parsed.len() > 1;
    let mut default_dict = Dictionary::new();
    let primary_metadata = parsed
        .iter()
        .find(|entry| entry.has_properties)
        .map(|entry| &entry.metadata);
    if let Some(metadata) = primary_metadata {
        apply_config_metadata(
            &mut default_dict,
            metadata,
            multi_source && matches!(mode, OptionalContentMode::Preserve),
        );
    }
    default_dict.set("BaseState", Object::Name(b"ON".to_vec()));
    if !all_off.is_empty() {
        default_dict.set("OFF", Object::Array(all_off));
    }

    // Remap /Order across sources.
    let mut remap_budget = OcOrderBudget::default();
    let mut combined_order = Vec::new();
    let mut any_explicit_empty_order = false;
    let mut any_present_order = false;
    for entry in &parsed {
        match &entry.order {
            OcOrderSpec::Absent => {}
            OcOrderSpec::ExplicitEmpty => {
                any_explicit_empty_order = true;
            }
            OcOrderSpec::Items(nodes) => {
                any_present_order = true;
                combined_order.extend(remap_order_nodes(
                    entry.source_index,
                    nodes,
                    &mut remap_budget,
                    &mut map_id,
                )?);
            }
        }
    }
    if any_present_order && !combined_order.is_empty() {
        default_dict.set("Order", Object::Array(combined_order));
    } else if any_explicit_empty_order && !any_present_order {
        default_dict.set("Order", Object::Array(Vec::new()));
    }

    let mut properties = Dictionary::new();
    properties.set("OCGs", Object::Array(all_ocgs));

    if matches!(mode, OptionalContentMode::Preserve) {
        if !all_locked.is_empty() {
            default_dict.set("Locked", Object::Array(all_locked));
        }
        let as_slices = parsed
            .iter()
            .map(|entry| (entry.source_index, entry.usage_apps.as_slice()))
            .collect::<Vec<_>>();
        let merged_as = emit_usage_apps(&as_slices, &mut map_id)?;
        if !merged_as.is_empty() {
            default_dict.set("AS", Object::Array(merged_as));
        }
        let rb_slices = parsed
            .iter()
            .map(|entry| (entry.source_index, entry.rb_groups.as_slice()))
            .collect::<Vec<_>>();
        let merged_rb = emit_rb_groups(&rb_slices, &mut map_id)?;
        if !merged_rb.is_empty() {
            default_dict.set("RBGroups", Object::Array(merged_rb));
        }

        // Remap /Configs in source order.
        let mut out_configs = Vec::new();
        for (owner_pos, entry) in parsed.iter().enumerate() {
            for alt in &entry.configs {
                let mut cfg = Dictionary::new();
                apply_config_metadata(&mut cfg, &alt.metadata, false);
                if !multi_source {
                    let base_name = match alt.base_state {
                        OcBaseState::On => b"ON".as_slice(),
                        OcBaseState::Off => b"OFF".as_slice(),
                        OcBaseState::Unchanged => b"Unchanged".as_slice(),
                    };
                    cfg.set("BaseState", Object::Name(base_name.to_vec()));
                    let mapped_on = remap_group_list(entry.source_index, &alt.on, &mut map_id)?;
                    let mapped_off = remap_group_list(entry.source_index, &alt.off, &mut map_id)?;
                    if !mapped_on.is_empty() {
                        cfg.set(
                            "ON",
                            Object::Array(mapped_on.into_iter().map(Object::Reference).collect()),
                        );
                    }
                    if !mapped_off.is_empty() {
                        cfg.set(
                            "OFF",
                            Object::Array(mapped_off.into_iter().map(Object::Reference).collect()),
                        );
                    }
                    match &alt.order {
                        OcOrderSpec::Absent => {}
                        OcOrderSpec::ExplicitEmpty => {
                            cfg.set("Order", Object::Array(Vec::new()));
                        }
                        OcOrderSpec::Items(nodes) => {
                            let mapped = remap_order_nodes(
                                entry.source_index,
                                nodes,
                                &mut remap_budget,
                                &mut map_id,
                            )?;
                            if !mapped.is_empty() {
                                cfg.set("Order", Object::Array(mapped));
                            }
                        }
                    }
                    let mapped_as = emit_usage_apps(
                        &[(entry.source_index, alt.usage_apps.as_slice())],
                        &mut map_id,
                    )?;
                    if !mapped_as.is_empty() {
                        cfg.set("AS", Object::Array(mapped_as));
                    }
                    let mapped_rb = emit_rb_groups(
                        &[(entry.source_index, alt.rb_groups.as_slice())],
                        &mut map_id,
                    )?;
                    if !mapped_rb.is_empty() {
                        cfg.set("RBGroups", Object::Array(mapped_rb));
                    }
                    let mapped_locked =
                        remap_group_list(entry.source_index, &alt.locked, &mut map_id)?;
                    if !mapped_locked.is_empty() {
                        cfg.set(
                            "Locked",
                            Object::Array(
                                mapped_locked.into_iter().map(Object::Reference).collect(),
                            ),
                        );
                    }
                } else {
                    // Multi-source alternate: confine toggling to this source via /BaseState /Unchanged.
                    cfg.set("BaseState", Object::Name(b"Unchanged".to_vec()));
                    let mut alt_on_ids = Vec::new();
                    let mut alt_off_ids = Vec::new();
                    match alt.base_state {
                        OcBaseState::On | OcBaseState::Off => {
                            let default_vis = matches!(alt.base_state, OcBaseState::On);
                            let mut vis: HashMap<ObjectId, bool> =
                                entry.ocgs.iter().map(|&id| (id, default_vis)).collect();
                            for &id in &alt.on {
                                vis.insert(id, true);
                            }
                            for &id in &alt.off {
                                vis.insert(id, false);
                            }
                            for &id in &entry.ocgs {
                                if vis.get(&id).copied().unwrap_or(default_vis) {
                                    alt_on_ids.push(id);
                                } else {
                                    alt_off_ids.push(id);
                                }
                            }
                        }
                        OcBaseState::Unchanged => {
                            let off_set: HashSet<ObjectId> = alt.off.iter().copied().collect();
                            alt_on_ids
                                .extend(alt.on.iter().copied().filter(|id| !off_set.contains(id)));
                            alt_off_ids.extend(alt.off.iter().copied());
                        }
                    }
                    let mapped_on = remap_group_list(entry.source_index, &alt_on_ids, &mut map_id)?;
                    let mapped_off =
                        remap_group_list(entry.source_index, &alt_off_ids, &mut map_id)?;
                    if !mapped_on.is_empty() {
                        cfg.set(
                            "ON",
                            Object::Array(mapped_on.into_iter().map(Object::Reference).collect()),
                        );
                    }
                    if !mapped_off.is_empty() {
                        cfg.set(
                            "OFF",
                            Object::Array(mapped_off.into_iter().map(Object::Reference).collect()),
                        );
                    }

                    // Compose this source's alternate Order (or its D Order) with other sources' D Order.
                    let mut alt_order_items = Vec::new();
                    let mut alt_explicit_empty = false;
                    let mut alt_any_present = false;
                    for (pos, other) in parsed.iter().enumerate() {
                        let spec = if pos == owner_pos {
                            match &alt.order {
                                OcOrderSpec::Absent => &other.order,
                                explicit => explicit,
                            }
                        } else {
                            &other.order
                        };
                        match spec {
                            OcOrderSpec::Absent => {}
                            OcOrderSpec::ExplicitEmpty => {
                                alt_explicit_empty = true;
                            }
                            OcOrderSpec::Items(nodes) => {
                                alt_any_present = true;
                                alt_order_items.extend(remap_order_nodes(
                                    other.source_index,
                                    nodes,
                                    &mut remap_budget,
                                    &mut map_id,
                                )?);
                            }
                        }
                    }
                    if alt_any_present && !alt_order_items.is_empty() {
                        cfg.set("Order", Object::Array(alt_order_items));
                    } else if alt_explicit_empty && !alt_any_present {
                        cfg.set("Order", Object::Array(Vec::new()));
                    }

                    let alt_as_slices = parsed
                        .iter()
                        .enumerate()
                        .map(|(pos, other)| {
                            if pos == owner_pos {
                                (other.source_index, alt.usage_apps.as_slice())
                            } else {
                                (other.source_index, other.usage_apps.as_slice())
                            }
                        })
                        .collect::<Vec<_>>();
                    let mapped_as = emit_usage_apps(&alt_as_slices, &mut map_id)?;
                    if !mapped_as.is_empty() {
                        cfg.set("AS", Object::Array(mapped_as));
                    }

                    let alt_rb_slices = parsed
                        .iter()
                        .enumerate()
                        .map(|(pos, other)| {
                            if pos == owner_pos {
                                (other.source_index, alt.rb_groups.as_slice())
                            } else {
                                (other.source_index, other.rb_groups.as_slice())
                            }
                        })
                        .collect::<Vec<_>>();
                    let mapped_rb = emit_rb_groups(&alt_rb_slices, &mut map_id)?;
                    if !mapped_rb.is_empty() {
                        cfg.set("RBGroups", Object::Array(mapped_rb));
                    }

                    let mut alt_locked_seen = HashSet::new();
                    let mut alt_locked = Vec::new();
                    for (pos, other) in parsed.iter().enumerate() {
                        let list = if pos == owner_pos {
                            alt.locked.as_slice()
                        } else {
                            other.locked.as_slice()
                        };
                        for &id in list {
                            let mapped = map_id(other.source_index, id)?;
                            if alt_locked_seen.insert(mapped) {
                                alt_locked.push(Object::Reference(mapped));
                            }
                        }
                    }
                    if !alt_locked.is_empty() {
                        cfg.set("Locked", Object::Array(alt_locked));
                    }
                }
                out_configs.push(Object::Dictionary(cfg));
            }
        }
        if !out_configs.is_empty() {
            properties.set("Configs", Object::Array(out_configs));
        }
    }

    properties.set("D", Object::Dictionary(default_dict));
    Ok(Some(properties))
}

/// The catalog parts a document shows. Each is read on its own and carries
/// either its value or, as `<part>Error`, the reason it could not be read, so a
/// broken outline leaves the page labels readable and the reverse.
pub(crate) fn read_pdf_document_catalog(document: &impl PdfObjectSource) -> serde_json::Value {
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

pub(super) fn resolve_catalog_dictionary<'a>(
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
pub(crate) fn read_page_label_ranges(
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
pub(crate) fn add_implicit_default_page_label_range(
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

pub(crate) fn assert_mutation_page_count(
    document: &impl PdfObjectSource,
    total_pages: u32,
    label: &str,
) -> Result<()> {
    assert_mutation_page_count_with_resolver(
        &PageLookup::new(document, document.located_pages())?,
        total_pages,
        label,
    )
}

pub(super) fn assert_mutation_page_count_with_resolver(
    page_resolver: &PageLookup<'_>,
    total_pages: u32,
    label: &str,
) -> Result<()> {
    let actual_pages = page_resolver.page_count();
    if total_pages != actual_pages {
        return Err(format!(
            "{label} page count {total_pages} does not match document page count {actual_pages}"
        )
        .into());
    }
    Ok(())
}

pub(crate) fn page_label_dictionary(range: &PageLabelRange) -> Object {
    let mut label_dict = Dictionary::new();
    label_dict.set("Type", Object::Name(b"PageLabel".to_vec()));
    if let Some(style) = range.style.as_deref() {
        label_dict.set("S", Object::Name(style.as_bytes().to_vec()));
    }
    if !range.prefix.is_empty() {
        label_dict.set(
            "P",
            Object::String(
                encode_pdf_text_string(&range.prefix),
                StringFormat::Hexadecimal,
            ),
        );
    }
    if range.style.is_some() && range.start_number > 1 {
        label_dict.set("St", Object::Integer(i64::from(range.start_number)));
    }
    Object::Dictionary(label_dict)
}

fn collect_existing_page_label_entries(
    document: &impl PdfObjectSource,
    catalog: &Dictionary,
) -> Result<BTreeMap<i64, Object>> {
    let mut entries = BTreeMap::new();
    let Ok(page_labels_object) = catalog.get(b"PageLabels") else {
        return Ok(entries);
    };
    let page_labels = resolve_dictionary_object(document, page_labels_object, "PageLabels")?;
    let nums = page_labels.get(b"Nums")?.as_array()?;
    if nums.len() % 2 != 0 {
        return Err("PageLabels Nums must contain key/value pairs".into());
    }
    for pair in nums.chunks_exact(2) {
        entries.insert(pair[0].as_i64()?, pair[1].clone());
    }
    Ok(entries)
}

/// Writes the page-label tree. A later chunk of a chunked save
/// (`continuation`) extends the tree the earlier chunks wrote; any other save
/// replaces it, and drops it when it says only the default decimal labels.
pub(crate) fn set_page_labels(
    document: &mut impl PdfObjectStore,
    page_labels: &PageLabelsMutation,
    continuation: bool,
) -> Result<()> {
    assert_mutation_page_count(document, page_labels.total_pages, "Page-label mutation")?;
    let total_pages = page_labels.total_pages;
    for range in &page_labels.ranges {
        if range.start_page == 0 || range.start_page > total_pages || range.start_number == 0 {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                format!(
                    "Page-label range startPage {} / startNumber {} is outside valid bounds for {total_pages} pages",
                    range.start_page, range.start_number
                ),
            ));
        }
        if let Some(style) = range.style.as_deref() {
            if !matches!(style, "D" | "R" | "r" | "A" | "a") {
                return Err(domain_error(
                    NativeErrorCode::InvalidRequest,
                    format!("Invalid page-label style {style}"),
                ));
            }
        }
    }
    let catalog_id = document.root_id()?;
    let mut entries = if continuation {
        collect_existing_page_label_entries(document, document.dictionary(catalog_id)?)?
    } else {
        BTreeMap::new()
    };
    let ranges = if entries.is_empty() {
        normalize_page_label_ranges(&page_labels.ranges, total_pages)
    } else {
        page_labels
            .ranges
            .iter()
            .filter_map(|range| normalize_page_label_range(range, total_pages))
            .collect()
    };
    for range in ranges {
        entries.insert(
            i64::from(range.start_page.saturating_sub(1)),
            page_label_dictionary(&range),
        );
    }
    let catalog = document.dictionary_mut(catalog_id)?;
    if entries.is_empty()
        || (!continuation && is_implicit_default_page_labels(&page_labels.ranges, total_pages))
    {
        catalog.remove(b"PageLabels");
        return Ok(());
    }
    let nums = entries
        .into_iter()
        .flat_map(|(start_page, label)| [Object::Integer(start_page), label])
        .collect();
    catalog.set("PageLabels", dictionary! { "Nums" => Object::Array(nums) });
    Ok(())
}

#[cfg(test)]
mod optional_content_traversal_tests {
    use super::*;

    fn assert_too_large<T: std::fmt::Debug>(result: Result<T>, message_fragment: &str) {
        let error = result.unwrap_err();
        let native_error = error.downcast_ref::<NativeError>().unwrap();
        assert_eq!(native_error.code, NativeErrorCode::TooLarge);
        assert!(native_error.message.contains(message_fragment));
    }

    #[test]
    fn rejects_deep_direct_optional_content_nesting_without_recursion() {
        let document = Document::new();
        let mut nested = Object::Null;
        for _ in 0..65 {
            nested = Object::Array(vec![nested]);
        }

        assert_too_large(
            check_oc_graph_limits_with(&document, &nested, MAX_OC_GRAPH_DEPTH, MAX_OC_GRAPH_NODES),
            "64-level traversal ceiling",
        );
    }

    #[test]
    fn rejects_broad_optional_content_graphs_at_the_node_ceiling() {
        let document = Document::new();
        let broad = Object::Array(vec![Object::Null; 8]);

        assert_too_large(
            check_oc_graph_limits_with(&document, &broad, 4, 4),
            "4-node traversal ceiling",
        );
    }

    #[test]
    fn accepts_optional_content_reference_cycles_once_each() {
        let mut document = Document::new();
        document.set_object((1, 0), Object::Reference((2, 0)));
        document.set_object(
            (2, 0),
            dictionary! {
                "Back" => Object::Reference((1, 0)),
            },
        );

        check_oc_graph_limits_with(&document, &Object::Reference((1, 0)), 8, 8).unwrap();
    }

    #[test]
    fn accepts_valid_nested_optional_content_arrays_dictionaries_and_streams() {
        let mut document = Document::new();
        let pages_id = document.add_object(dictionary! {
            "Type" => "Pages",
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });
        let group_id = document.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("Layer"),
        });
        let usage_id = document.add_object(Stream::new(
            dictionary! {
                "Nested" => dictionary! {
                    "Values" => vec![Object::Reference(group_id)],
                },
            },
            Vec::new(),
        ));
        let properties_id = document.add_object(dictionary! {
            "OCGs" => vec![Object::Reference(group_id)],
            "D" => dictionary! {
                "Order" => vec![
                    Object::string_literal("Layers"),
                    Object::Array(vec![Object::Reference(group_id)]),
                ],
                "UsageApplication" => usage_id,
            },
        });
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "OCProperties" => properties_id,
        });
        document.trailer.set("Root", catalog_id);

        let merged = merge_optional_content(
            &[OptionalContentSource {
                index: 0,
                document: &document,
                catalog_id,
            }],
            OptionalContentMode::Preserve,
            |_, id| Ok(id),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            merged.get(b"OCGs").unwrap().as_array().unwrap(),
            &vec![Object::Reference(group_id)]
        );
        let d = merged.get(b"D").unwrap().as_dict().unwrap();
        assert_eq!(
            d.get(b"Order").unwrap().as_array().unwrap(),
            &vec![
                Object::string_literal("Layers"),
                Object::Array(vec![Object::Reference(group_id)]),
            ]
        );
    }

    #[test]
    fn prunes_dangling_configs_and_refuses_unreadable_default_configuration() {
        let mut document = Document::new();
        let pages_id = document.add_object(dictionary! {
            "Type" => "Pages",
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });
        let group_id = document.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("Hidden"),
        });
        let properties_id = document.add_object(dictionary! {
            "OCGs" => vec![Object::Reference(group_id), Object::Reference((999, 0))],
            "D" => dictionary! {
                "OFF" => vec![Object::Reference(group_id), Object::Reference((998, 0))],
                "Order" => vec![
                    Object::Array(vec![
                        Object::string_literal("EmptyGroup"),
                        Object::Reference((997, 0)),
                    ]),
                    Object::Array(vec![
                        Object::string_literal("LiveGroup"),
                        Object::Reference(group_id),
                    ]),
                ],
            },
            "Configs" => vec![Object::Reference((996, 0))],
        });
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "OCProperties" => properties_id,
        });
        document.trailer.set("Root", catalog_id);

        let merged = merge_optional_content(
            &[OptionalContentSource {
                index: 0,
                document: &document,
                catalog_id,
            }],
            OptionalContentMode::Preserve,
            |_, id| Ok(id),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            merged.get(b"OCGs").unwrap().as_array().unwrap(),
            &vec![Object::Reference(group_id)]
        );
        assert!(merged.get(b"Configs").is_err());
        let d = merged.get(b"D").unwrap().as_dict().unwrap();
        assert_eq!(
            d.get(b"OFF").unwrap().as_array().unwrap(),
            &vec![Object::Reference(group_id)]
        );
        assert_eq!(
            d.get(b"Order").unwrap().as_array().unwrap(),
            &vec![Object::Array(vec![
                Object::string_literal("LiveGroup"),
                Object::Reference(group_id),
            ])]
        );

        // Unreadable /D (dangling reference) must refuse with InvalidPdf.
        document
            .get_dictionary_mut(properties_id)
            .unwrap()
            .set("D", Object::Reference((888, 0)));
        let err = merge_optional_content(
            &[OptionalContentSource {
                index: 0,
                document: &document,
                catalog_id,
            }],
            OptionalContentMode::Preserve,
            |_, id| Ok(id),
        )
        .unwrap_err();
        let native_error = err.downcast_ref::<NativeError>().unwrap();
        assert_eq!(native_error.code, NativeErrorCode::InvalidRequest);
    }

    #[test]
    fn print_mode_freezes_scoped_and_unscoped_print_states_and_omits_configs() {
        let mut document = Document::new();
        let pages_id = document.add_object(dictionary! {
            "Type" => "Pages",
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });
        // Base-OFF, promoted ON by scoped Print /AS rule.
        let promoted = document.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("PrintOnly"),
            "Usage" => dictionary! { "Print" => dictionary! { "PrintState" => "ON" } },
        });
        // Base-ON, suppressed OFF by unscoped PrintState /OFF fallback.
        let suppressed = document.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("ScreenOnly"),
            "Usage" => dictionary! { "Print" => dictionary! { "PrintState" => "OFF" } },
        });
        // Base-OFF, PrintState ON but NOT in /AS -> stays OFF.
        let unscoped_on = document.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("UnscopedPrintOn"),
            "Usage" => dictionary! { "Print" => dictionary! { "PrintState" => "ON" } },
        });
        let properties_id = document.add_object(dictionary! {
            "OCGs" => vec![
                Object::Reference(promoted),
                Object::Reference(suppressed),
                Object::Reference(unscoped_on),
            ],
            "D" => dictionary! {
                "BaseState" => "ON",
                "OFF" => vec![Object::Reference(promoted), Object::Reference(unscoped_on)],
                "AS" => vec![Object::Dictionary(dictionary! {
                    "Event" => "Print",
                    "Category" => vec![Object::Name(b"Print".to_vec())],
                    "OCGs" => vec![Object::Reference(promoted)],
                })],
            },
            "Configs" => vec![Object::Dictionary(dictionary! {
                "Name" => Object::string_literal("Alt"),
                "BaseState" => "ON",
            })],
        });
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "OCProperties" => properties_id,
        });
        document.trailer.set("Root", catalog_id);

        let merged = merge_optional_content(
            &[OptionalContentSource {
                index: 0,
                document: &document,
                catalog_id,
            }],
            OptionalContentMode::Print,
            |_, id| Ok(id),
        )
        .unwrap()
        .unwrap();
        assert!(merged.get(b"Configs").is_err());
        let d = merged.get(b"D").unwrap().as_dict().unwrap();
        assert!(d.get(b"AS").is_err());
        assert_eq!(
            d.get(b"OFF").unwrap().as_array().unwrap(),
            &vec![
                Object::Reference(suppressed),
                Object::Reference(unscoped_on)
            ]
        );
    }

    #[test]
    fn rejects_shared_order_dag_beyond_node_budget() {
        for empty_leaf in [false, true] {
            let mut document = Document::new();
            let pages_id = document.add_object(dictionary! {
                "Type" => "Pages",
                "Kids" => Vec::<Object>::new(),
                "Count" => 0,
            });
            let group_id = document.add_object(dictionary! {
                "Type" => "OCG",
                "Name" => Object::string_literal("Layer"),
            });
            let mut current = document.add_object(Object::Array(if empty_leaf {
                Vec::new()
            } else {
                vec![Object::Reference(group_id)]
            }));
            // 27-level binary DAG: 28 objects total (well inside preflight depth/node limits),
            // but >134M leaves when expanded without a shared parsing budget.
            for _ in 0..27 {
                current = document.add_object(Object::Array(vec![
                    Object::Reference(current),
                    Object::Reference(current),
                ]));
            }
            let properties_id = document.add_object(dictionary! {
                "OCGs" => vec![Object::Reference(group_id)],
                "D" => dictionary! {
                    "Order" => Object::Reference(current),
                },
            });
            let catalog_id = document.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
                "OCProperties" => properties_id,
            });
            document.trailer.set("Root", catalog_id);

            // Memoized graph preflight accepts the compact DAG; /Order expansion must enforce
            // the bounded node budget and return TooLarge quickly without OOM.
            check_oc_graph_limits_with(
                &document,
                &Object::Reference(properties_id),
                MAX_OC_GRAPH_DEPTH,
                MAX_OC_GRAPH_NODES,
            )
            .unwrap();

            assert_too_large(
                merge_optional_content(
                    &[OptionalContentSource {
                        index: 0,
                        document: &document,
                        catalog_id,
                    }],
                    OptionalContentMode::Preserve,
                    |_, id| Ok(id),
                ),
                "100000-node traversal ceiling",
            );
        }
    }

    #[test]
    fn rejects_shared_order_dag_beyond_label_byte_budget() {
        // 1. Parse-time ceiling: compact 7-level binary DAG referencing one 64 KiB label string
        //    128 times (8 MiB > 4 MiB ceiling, well under MAX_OC_GRAPH_NODES).
        let mut document = Document::new();
        let pages_id = document.add_object(dictionary! {
            "Type" => "Pages",
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });
        let group_id = document.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("Layer"),
        });
        let big_label_id = document.add_object(Object::string_literal(vec![b'A'; 64 * 1024]));
        let mut current = document.add_object(Object::Array(vec![
            Object::Reference(big_label_id),
            Object::Reference(group_id),
        ]));
        for _ in 0..7 {
            current = document.add_object(Object::Array(vec![
                Object::Reference(current),
                Object::Reference(current),
            ]));
        }
        let properties_id = document.add_object(dictionary! {
            "OCGs" => vec![Object::Reference(group_id)],
            "D" => dictionary! {
                "Order" => Object::Reference(current),
            },
        });
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "OCProperties" => properties_id,
        });
        document.trailer.set("Root", catalog_id);

        assert_too_large(
            merge_optional_content(
                &[OptionalContentSource {
                    index: 0,
                    document: &document,
                    catalog_id,
                }],
                OptionalContentMode::Preserve,
                |_, id| Ok(id),
            ),
            "byte ceiling",
        );

        // 2. Remap-time ceiling: source 0 carries one 1 MiB label (under the 4 MiB parse
        //    ceiling), while source 1 carries 5 alternate configs that would clone source 0's
        //    /Order 5 times during multi-source remapping (> 4 MiB remap ceiling).
        let mut src0 = Document::new();
        let s0_pages = src0.add_object(dictionary! {
            "Type" => "Pages",
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });
        let s0_group = src0.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("S0"),
        });
        let s0_label = src0.add_object(Object::string_literal(vec![b'B'; 1024 * 1024]));
        let s0_props = src0.add_object(dictionary! {
            "OCGs" => vec![Object::Reference(s0_group)],
            "D" => dictionary! {
                "Order" => vec![Object::Reference(s0_label), Object::Reference(s0_group)],
            },
        });
        let s0_catalog = src0.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => s0_pages,
            "OCProperties" => s0_props,
        });

        let mut src1 = Document::new();
        let s1_pages = src1.add_object(dictionary! {
            "Type" => "Pages",
            "Kids" => Vec::<Object>::new(),
            "Count" => 0,
        });
        let s1_group = src1.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("S1"),
        });
        let alt_configs: Vec<Object> = (0..5)
            .map(|i| {
                Object::Dictionary(dictionary! {
                    "Name" => Object::string_literal(format!("Alt {i}")),
                    "BaseState" => "ON",
                })
            })
            .collect();
        let s1_props = src1.add_object(dictionary! {
            "OCGs" => vec![Object::Reference(s1_group)],
            "D" => dictionary! {},
            "Configs" => alt_configs,
        });
        let s1_catalog = src1.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => s1_pages,
            "OCProperties" => s1_props,
        });

        assert_too_large(
            merge_optional_content(
                &[
                    OptionalContentSource {
                        index: 0,
                        document: &src0,
                        catalog_id: s0_catalog,
                    },
                    OptionalContentSource {
                        index: 1,
                        document: &src1,
                        catalog_id: s1_catalog,
                    },
                ],
                OptionalContentMode::Preserve,
                |source_index, id| Ok((id.0 + (source_index as u32) * 100, id.1)),
            ),
            "byte ceiling",
        );
    }
}
