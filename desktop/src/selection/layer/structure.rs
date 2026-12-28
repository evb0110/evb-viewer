//! Nested tagged-PDF accessibility tree builder matching Stable's
//! `createPdfStructTreeLayer.ts` role and attribute mapping.
//!
//! Built once per page when its text, structure tree, or links settle so
//! per-frame `Layer::accessible()` only projects cached PDF-space bounds
//! and emits bounded AccessKit nodes without re-walking the raw structure tree.
use super::{Element, Link, LinkKey, MAX_ELEMENTS, PageAction, Placement, Press, Target, reading};
use crate::selection::Inventory;
use gpui::{A11ySubtreeBuilder, Role};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

pub(super) const MAX_STRUCT_TREE_DEPTH: usize = 128;
pub(super) const MAX_STRUCT_TREE_NODES: usize = 100_000;
const MAX_TABLE_SPAN: u32 = 10_000;
const MAX_HEADING_LEVEL: usize = 100;
const LEGACY_ANNOTATION_PREFIX: &str = "pdfjs_internal_id_";

/// Precompiled nested accessibility plan for one tagged PDF page.
#[derive(Clone, Debug)]
pub(in crate::selection) struct TaggedPlan {
    nodes: Vec<PlannedNode>,
    roots: Vec<usize>,
}

#[derive(Clone, Debug)]
struct PlannedNode {
    role: Role,
    label: Option<String>,
    value: Option<String>,
    description: Option<String>,
    lang: Option<String>,
    level: Option<usize>,
    row_span: Option<usize>,
    col_span: Option<usize>,
    subscript: bool,
    character_lengths: Vec<u8>,
    selection_spans: Vec<reading::SelectionSpan>,
    /// Indices into `TaggedPlan::nodes` of direct children, in tree order.
    children: Vec<usize>,
    /// Indices into `TaggedPlan::nodes` referenced by table cell `headers`.
    described_by: Vec<usize>,
    /// Union bounding box in PDF user space `[x0, y0, x1, y1]`, if known.
    pdf_bounds: Option<[f64; 4]>,
    /// Resolved link action key for interactive `Link` nodes.
    link_action: Option<LinkKey>,
}

impl PlannedNode {
    fn text_run(
        text: String,
        selection_spans: Vec<reading::SelectionSpan>,
        pdf_bounds: Option<[f64; 4]>,
        subscript: bool,
    ) -> Self {
        let character_lengths = text.chars().map(|c| c.len_utf8() as u8).collect();
        Self {
            role: Role::TextRun,
            label: None,
            value: Some(text),
            description: None,
            lang: None,
            level: None,
            row_span: None,
            col_span: None,
            subscript,
            character_lengths,
            selection_spans,
            children: Vec::new(),
            described_by: Vec::new(),
            pdf_bounds,
            link_action: None,
        }
    }
}

#[derive(Clone)]
struct ContentSlice {
    text: String,
    page_byte_start: usize,
    pdf_bounds: Option<[f64; 4]>,
    subscript: bool,
}

enum BuiltPart {
    Node(usize),
    Content(ContentSlice),
    Annotation {
        link_index: usize,
        fallback_alt: Option<String>,
        fallback_lang: Option<String>,
    },
}

struct Frame<'a> {
    role: &'a str,
    explicit_label: Option<String>,
    lang: Option<String>,
    summary: Option<String>,
    short: Option<String>,
    struct_id: Option<&'a str>,
    scope: Option<&'a str>,
    row_span: Option<usize>,
    col_span: Option<usize>,
    headers: Option<&'a [String]>,
    bbox: Option<[f64; 4]>,
    is_root: bool,
    is_link: bool,
    is_wrapper_for_link: bool,
    in_subscript: bool,
    children: &'a [Element],
    child_index: usize,
    parts: Vec<BuiltPart>,
}

fn normalize_text(value: Option<&str>) -> Option<String> {
    value.filter(|s| !s.trim().is_empty()).map(str::to_owned)
}

fn normalize_lang(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b <= 0x1f || b == 0x7f) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn normalize_span(value: Option<u32>) -> Option<usize> {
    let count = value?;
    (2..=MAX_TABLE_SPAN)
        .contains(&count)
        .then_some(count as usize)
}

fn normalize_bbox(value: Option<[f64; 4]>) -> Option<[f64; 4]> {
    let [x1, y1, x2, y2] = value?;
    if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
        return None;
    }
    if x1 == x2 || y1 == y2 {
        return None;
    }
    Some([x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)])
}

fn quads_pdf_bounds(quads: &[[f64; 8]]) -> Option<[f64; 4]> {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for quad in quads {
        for &[x, y] in quad.as_chunks::<2>().0 {
            if x.is_finite() && y.is_finite() {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    (x0 <= x1 && y0 <= y1).then_some([x0, y0, x1, y1])
}

fn union_bounds(a: Option<[f64; 4]>, b: Option<[f64; 4]>) -> Option<[f64; 4]> {
    match (a, b) {
        (Some([ax0, ay0, ax1, ay1]), Some([bx0, by0, bx1, by1])) => {
            Some([ax0.min(bx0), ay0.min(by0), ax1.max(bx1), ay1.max(by1)])
        }
        (Some(rect), None) | (None, Some(rect)) => Some(rect),
        (None, None) => None,
    }
}

pub(super) fn project_pdf_rect(
    rect: [f64; 4],
    [a, b, c, d, e, f]: [f64; 6],
    scale: f32,
) -> accesskit::Rect {
    let [l, bt, r, t] = rect;
    let s = f64::from(scale);
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for (u, v) in [(l, bt), (r, bt), (l, t), (r, t)] {
        let px = (a * u + c * v + e) * s;
        let py = (b * u + d * v + f) * s;
        x0 = x0.min(px);
        y0 = y0.min(py);
        x1 = x1.max(px);
        y1 = y1.max(py);
    }
    accesskit::Rect { x0, y0, x1, y1 }
}

/// Maps a PDF structure role to an AccessKit role and optional heading level,
/// matching Stable's `resolveAriaRole` in `createPdfStructTreeLayer.ts`.
pub(in crate::selection) fn resolve_role(
    role: &str,
    scope: Option<&str>,
    has_accessible_name: bool,
) -> Option<(Role, Option<usize>)> {
    let role = role.trim();
    if role.is_empty() || role == "Root" {
        return None;
    }
    if let Some(digits) = role.strip_prefix('H')
        && !digits.is_empty()
        && !digits.starts_with('0')
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        let level = digits
            .parse::<usize>()
            .ok()
            .filter(|&n| (1..=MAX_HEADING_LEVEL).contains(&n));
        return Some((Role::Heading, level));
    }
    match role {
        "Document" | "DocumentFragment" => Some((Role::Document, None)),
        "Part" | "Index" => Some((Role::Group, None)),
        "Art" => Some((Role::Article, None)),
        "Sect" => Some((
            if has_accessible_name {
                Role::Region
            } else {
                Role::Group
            },
            None,
        )),
        "Aside" => Some((Role::Complementary, None)),
        "BlockQuote" => Some((Role::Blockquote, None)),
        "Caption" => Some((Role::Caption, None)),
        "TOC" | "L" => Some((Role::List, None)),
        "TOCI" | "LI" => Some((Role::ListItem, None)),
        "Title" => Some((Role::Heading, Some(1))),
        "P" => Some((Role::Paragraph, None)),
        "H" => Some((Role::Heading, None)),
        "Table" => Some((Role::Table, None)),
        "THead" | "TBody" | "TFoot" => Some((Role::RowGroup, None)),
        "TR" => Some((Role::Row, None)),
        "TH" => {
            let is_row = scope.is_some_and(|s| s.trim().eq_ignore_ascii_case("row"));
            Some((
                if is_row {
                    Role::RowHeader
                } else {
                    Role::ColumnHeader
                },
                None,
            ))
        }
        "TD" => Some((Role::Cell, None)),
        "Note" | "FENote" => Some((Role::Note, None)),
        "Code" => Some((Role::Code, None)),
        "Em" => Some((Role::Emphasis, None)),
        "Strong" => Some((Role::Strong, None)),
        "Link" => Some((Role::Link, None)),
        "Figure" => Some((Role::Figure, None)),
        "Formula" => Some((Role::Math, None)),
        "Form" => Some((
            if has_accessible_name {
                Role::Form
            } else {
                Role::Group
            },
            None,
        )),
        _ => None,
    }
}

/// Grouping containers whose accessible name should only come from an explicit
/// `Alt`/`ActualText` attribute, never by concatenating descendant text.
fn is_structural_container(role: Role) -> bool {
    matches!(
        role,
        Role::Document
            | Role::Table
            | Role::RowGroup
            | Role::Row
            | Role::List
            | Role::Article
            | Role::Region
            | Role::Group
            | Role::Complementary
            | Role::Form
            | Role::Blockquote
    )
}

fn is_inline_semantic(role: Role) -> bool {
    matches!(
        role,
        Role::Code | Role::Emphasis | Role::Strong | Role::Link | Role::Math
    )
}

fn normalize_annotation_id(id: &str) -> &str {
    let trimmed = id.trim();
    trimmed
        .strip_prefix(LEGACY_ANNOTATION_PREFIX)
        .unwrap_or(trimmed)
}

fn frame_from_element<'a>(
    element: &'a Element,
    is_root: bool,
    parent_subscript: bool,
) -> Option<Frame<'a>> {
    let Element::Node(node) = element else {
        return None;
    };
    let trimmed_role = node.role.trim();
    if !is_root && trimmed_role == "Artifact" {
        return None;
    }
    let is_table_cell = trimmed_role == "TH" || trimmed_role == "TD";
    let explicit_label =
        normalize_text(node.alt.as_deref()).or_else(|| normalize_text(node.actual_text.as_deref()));
    Some(Frame {
        role: trimmed_role,
        explicit_label,
        lang: normalize_lang(node.lang.as_deref()),
        summary: (trimmed_role == "Table")
            .then(|| normalize_text(node.summary.as_deref()))
            .flatten(),
        short: (trimmed_role == "TH")
            .then(|| normalize_text(node.short.as_deref()))
            .flatten(),
        struct_id: node.struct_id.as_deref().filter(|s| !s.trim().is_empty()),
        scope: node.scope.as_deref(),
        row_span: is_table_cell
            .then(|| normalize_span(node.row_span))
            .flatten(),
        col_span: is_table_cell
            .then(|| normalize_span(node.col_span))
            .flatten(),
        headers: is_table_cell
            .then_some(node.headers.as_deref())
            .flatten()
            .filter(|h| !h.is_empty()),
        bbox: normalize_bbox(node.bbox),
        is_root,
        is_link: !is_root && trimmed_role == "Link",
        is_wrapper_for_link: !is_root
            && matches!(trimmed_role, "Annot" | "Span" | "NonStruct" | ""),
        in_subscript: parent_subscript || trimmed_role == "Sub",
        children: &node.children,
        child_index: 0,
        parts: Vec::new(),
    })
}

fn flush_content_run(
    run_slices: &mut Vec<ContentSlice>,
    nodes: &mut Vec<PlannedNode>,
    child_ids: &mut Vec<usize>,
    bounds: &mut Option<[f64; 4]>,
    spoken_parts: &mut Vec<String>,
    budget_limit: usize,
) {
    if run_slices.is_empty() {
        return;
    }
    let mut value = String::new();
    let mut selection_spans = Vec::with_capacity(run_slices.len());
    let mut run_bounds = None;
    let subscript = run_slices[0].subscript;
    let mut char_prefix = 0usize;
    for slice in run_slices.drain(..) {
        if !value.is_empty() {
            value.push(' ');
            char_prefix += 1;
        }
        let run_byte_start = value.len();
        value.push_str(&slice.text);
        selection_spans.push(reading::SelectionSpan {
            page_byte_start: slice.page_byte_start,
            page_byte_len: slice.text.len(),
            run_byte_start,
            run_char_prefix: char_prefix,
        });
        char_prefix += slice.text.chars().count();
        run_bounds = union_bounds(run_bounds, slice.pdf_bounds);
    }
    if value.is_empty() {
        return;
    }
    *bounds = union_bounds(*bounds, run_bounds);
    spoken_parts.push(value.clone());
    if nodes.len() < budget_limit {
        let idx = nodes.len();
        nodes.push(PlannedNode::text_run(
            value,
            selection_spans,
            run_bounds,
            subscript,
        ));
        child_ids.push(idx);
    }
}

fn collect_inline_text(nodes: &[PlannedNode], idx: usize, out: &mut Vec<String>) {
    let node = &nodes[idx];
    if node.role == Role::TextRun {
        if let Some(val) = node.value.as_deref()
            && !val.is_empty()
        {
            out.push(val.to_owned());
        }
        return;
    }
    if let Some(label) = node.label.as_deref()
        && !label.is_empty()
    {
        out.push(label.to_owned());
        return;
    }
    for &child in &node.children {
        collect_inline_text(nodes, child, out);
    }
}

impl TaggedPlan {
    /// Compiles a page's structure tree into a bounded nested accessibility plan.
    ///
    /// Runs iteratively in linear time with O(1) marked-content and link lookups,
    /// bounded by `MAX_STRUCT_TREE_DEPTH`, `MAX_STRUCT_TREE_NODES`, and `MAX_ELEMENTS`.
    pub(in crate::selection) fn build(
        page_number: usize,
        text: &Inventory,
        tree: &Element,
        links: &[Link],
    ) -> Arc<Self> {
        let mut nodes: Vec<PlannedNode> = Vec::new();
        let mut roots: Vec<usize> = Vec::new();
        let mut struct_id_to_node: HashMap<&str, usize> = HashMap::new();
        let mut pending_headers: Vec<(usize, &[String])> = Vec::new();
        let mut claimed_content: HashSet<&str> = HashSet::new();
        let mut claimed_annotations: HashSet<&str> = HashSet::new();
        let link_by_id: HashMap<&str, usize> = links
            .iter()
            .enumerate()
            .map(|(i, link)| (normalize_annotation_id(&link.id), i))
            .collect();

        let root_is_synthetic = matches!(tree, Element::Node(node) if node.role.trim() == "Root");
        let Some(root_frame) = frame_from_element(tree, root_is_synthetic, false) else {
            return Arc::new(Self { nodes, roots });
        };

        let mut stack: Vec<Frame<'_>> = Vec::with_capacity(32);
        stack.push(root_frame);
        let mut visited_nodes = 1usize;

        while !stack.is_empty() {
            let stack_depth = stack.len();
            // Reserve one slot per active ancestor so truncating a very long
            // tagged page never drops open table/list/row containers.
            let budget_remaining = MAX_ELEMENTS.saturating_sub(nodes.len() + stack_depth);

            let next_child = {
                let frame = stack.last_mut().expect("non-empty stack");
                if frame.child_index < frame.children.len() && budget_remaining > 0 {
                    let child = &frame.children[frame.child_index];
                    frame.child_index += 1;
                    Some((child, frame.in_subscript))
                } else {
                    None
                }
            };

            if let Some((child, in_subscript)) = next_child {
                match child {
                    Element::Leaf { id, kind } => {
                        let trimmed = id.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if kind == "content" {
                            if !claimed_content.insert(trimmed) {
                                continue;
                            }
                            if let Some(sel) = text.marked(trimmed) {
                                let trimmed_text = sel.text.trim();
                                if !trimmed_text.is_empty() {
                                    let leading = sel.text.len() - sel.text.trim_start().len();
                                    stack.last_mut().expect("non-empty stack").parts.push(
                                        BuiltPart::Content(ContentSlice {
                                            text: trimmed_text.to_owned(),
                                            page_byte_start: sel.bytes.start + leading,
                                            pdf_bounds: quads_pdf_bounds(&sel.quads),
                                            subscript: in_subscript,
                                        }),
                                    );
                                }
                            }
                        } else if kind == "annotation" {
                            let logical_id = normalize_annotation_id(trimmed);
                            if !logical_id.is_empty()
                                && claimed_annotations.insert(logical_id)
                                && let Some(&link_index) = link_by_id.get(logical_id)
                            {
                                stack.last_mut().expect("non-empty stack").parts.push(
                                    BuiltPart::Annotation {
                                        link_index,
                                        fallback_alt: None,
                                        fallback_lang: None,
                                    },
                                );
                            }
                        }
                    }
                    Element::Node(_) => {
                        if stack_depth >= MAX_STRUCT_TREE_DEPTH
                            || visited_nodes >= MAX_STRUCT_TREE_NODES
                        {
                            continue;
                        }
                        if let Some(child_frame) = frame_from_element(child, false, in_subscript) {
                            visited_nodes += 1;
                            stack.push(child_frame);
                        }
                    }
                }
                continue;
            }

            let frame = stack.pop().expect("non-empty stack");
            let remaining_depth = stack.len();
            let enclosing_link = stack.iter().any(|ancestor| ancestor.is_link);
            let mapped = if frame.is_root {
                None
            } else {
                resolve_role(frame.role, frame.scope, frame.explicit_label.is_some())
            };

            let Some((role, heading_level)) = mapped else {
                // Transparent wrapper (`Root`, `Span`, `Div`, `NonStruct`, `Lbl`, `LBody`, `Sub`, `Annot`).
                if let Some(parent) = stack.last_mut() {
                    let propagate_link_meta = frame.is_wrapper_for_link && enclosing_link;
                    if frame.parts.is_empty() {
                        if let Some(label) = frame.explicit_label
                            && nodes.len() + remaining_depth < MAX_ELEMENTS
                        {
                            let idx = nodes.len();
                            nodes.push(PlannedNode {
                                role: Role::Group,
                                label: Some(label),
                                value: None,
                                description: None,
                                lang: frame.lang,
                                level: None,
                                row_span: None,
                                col_span: None,
                                subscript: frame.in_subscript,
                                character_lengths: Vec::new(),
                                selection_spans: Vec::new(),
                                children: Vec::new(),
                                described_by: Vec::new(),
                                pdf_bounds: frame.bbox,
                                link_action: None,
                            });
                            parent.parts.push(BuiltPart::Node(idx));
                        }
                    } else {
                        for part in frame.parts {
                            match part {
                                BuiltPart::Annotation {
                                    link_index,
                                    fallback_alt,
                                    fallback_lang,
                                } if propagate_link_meta => {
                                    parent.parts.push(BuiltPart::Annotation {
                                        link_index,
                                        fallback_alt: frame.explicit_label.clone().or(fallback_alt),
                                        fallback_lang: frame.lang.clone().or(fallback_lang),
                                    });
                                }
                                other => parent.parts.push(other),
                            }
                        }
                    }
                } else {
                    // Top-level root wrapper: emit child nodes and any loose content runs.
                    let mut pending_slices: Vec<ContentSlice> = Vec::new();
                    let mut dummy_bounds = None;
                    let mut dummy_spoken = Vec::new();
                    for part in frame.parts {
                        match part {
                            BuiltPart::Content(slice) => {
                                if let Some(prev) = pending_slices.last()
                                    && prev.subscript != slice.subscript
                                {
                                    flush_content_run(
                                        &mut pending_slices,
                                        &mut nodes,
                                        &mut roots,
                                        &mut dummy_bounds,
                                        &mut dummy_spoken,
                                        MAX_ELEMENTS,
                                    );
                                }
                                pending_slices.push(slice);
                            }
                            BuiltPart::Node(idx) => {
                                flush_content_run(
                                    &mut pending_slices,
                                    &mut nodes,
                                    &mut roots,
                                    &mut dummy_bounds,
                                    &mut dummy_spoken,
                                    MAX_ELEMENTS,
                                );
                                roots.push(idx);
                            }
                            BuiltPart::Annotation { .. } => {}
                        }
                    }
                    flush_content_run(
                        &mut pending_slices,
                        &mut nodes,
                        &mut roots,
                        &mut dummy_bounds,
                        &mut dummy_spoken,
                        MAX_ELEMENTS,
                    );
                }
                continue;
            };

            // Semantic node: reserve 1 slot for this node itself.
            let child_budget = MAX_ELEMENTS.saturating_sub(stack.len() + 1);
            let mut child_ids: Vec<usize> = Vec::new();
            let mut bounds = frame.bbox;
            let mut direct_spoken: Vec<String> = Vec::new();
            let mut pending_slices: Vec<ContentSlice> = Vec::new();
            let mut matched_link: Option<(usize, Option<String>, Option<String>)> = None;
            let mut has_block_child = false;

            for part in frame.parts {
                match part {
                    BuiltPart::Content(slice) => {
                        if let Some(prev) = pending_slices.last()
                            && prev.subscript != slice.subscript
                        {
                            flush_content_run(
                                &mut pending_slices,
                                &mut nodes,
                                &mut child_ids,
                                &mut bounds,
                                &mut direct_spoken,
                                child_budget,
                            );
                        }
                        pending_slices.push(slice);
                    }
                    BuiltPart::Node(idx) => {
                        flush_content_run(
                            &mut pending_slices,
                            &mut nodes,
                            &mut child_ids,
                            &mut bounds,
                            &mut direct_spoken,
                            child_budget,
                        );
                        bounds = union_bounds(bounds, nodes[idx].pdf_bounds);
                        if !is_inline_semantic(nodes[idx].role) {
                            has_block_child = true;
                        }
                        child_ids.push(idx);
                    }
                    BuiltPart::Annotation {
                        link_index,
                        fallback_alt,
                        fallback_lang,
                    } => {
                        if frame.is_link && matched_link.is_none() {
                            matched_link = Some((link_index, fallback_alt, fallback_lang));
                        }
                    }
                }
            }
            flush_content_run(
                &mut pending_slices,
                &mut nodes,
                &mut child_ids,
                &mut bounds,
                &mut direct_spoken,
                child_budget,
            );

            let mut link_action = None;
            let mut description = frame.summary.clone();
            let mut lang = frame.lang;
            let mut explicit_label = frame.explicit_label;

            if frame.is_link
                && let Some((link_index, fallback_alt, fallback_lang)) = matched_link
            {
                if explicit_label.is_none() {
                    explicit_label = fallback_alt;
                }
                if lang.is_none() {
                    lang = fallback_lang;
                }
                let link = &links[link_index];
                let [l, bt, r, t] = link.rect;
                if l.is_finite() && bt.is_finite() && r.is_finite() && t.is_finite() {
                    bounds = Some([l.min(r), bt.min(t), l.max(r), bt.max(t)]);
                }
                if matches!(link.target, Target::Ready(_)) {
                    link_action = Some(LinkKey {
                        page: page_number,
                        index: link_index,
                    });
                }
            }

            let has_own_meaning = explicit_label.is_some()
                || description.is_some()
                || frame.bbox.is_some()
                || link_action.is_some();
            if child_ids.is_empty() && !has_own_meaning {
                continue;
            }

            if description.is_none() && explicit_label.is_none() {
                description = frame.short;
            }

            let label = if let Some(label) = explicit_label {
                Some(label)
            } else if is_structural_container(role) {
                None
            } else if matches!(role, Role::Heading | Role::Link) {
                let mut parts = Vec::new();
                for &child in &child_ids {
                    collect_inline_text(&nodes, child, &mut parts);
                }
                let joined = parts.join(" ");
                (!joined.is_empty()).then_some(joined)
            } else if direct_spoken.is_empty() {
                // Only semantic child elements (e.g., `TD -> P` or `TD -> Link`):
                // let the child elements supply their own names without doubling.
                None
            } else if !has_block_child {
                let mut parts = Vec::new();
                for &child in &child_ids {
                    collect_inline_text(&nodes, child, &mut parts);
                }
                let joined = parts.join(" ");
                (!joined.is_empty()).then_some(joined)
            } else {
                Some(direct_spoken.join(" "))
            };

            if role == Role::Link
                && label.is_none()
                && child_ids.is_empty()
                && link_action.is_none()
            {
                continue;
            }

            if nodes.len() >= MAX_ELEMENTS {
                continue;
            }

            let idx = nodes.len();
            nodes.push(PlannedNode {
                role,
                label,
                value: None,
                description,
                lang,
                level: heading_level,
                row_span: frame.row_span,
                col_span: frame.col_span,
                subscript: false,
                character_lengths: Vec::new(),
                selection_spans: Vec::new(),
                children: child_ids,
                described_by: Vec::new(),
                pdf_bounds: bounds,
                link_action,
            });

            if let Some(struct_id) = frame.struct_id {
                struct_id_to_node.entry(struct_id).or_insert(idx);
            }
            if let Some(headers) = frame.headers {
                pending_headers.push((idx, headers));
            }

            if let Some(parent) = stack.last_mut() {
                parent.parts.push(BuiltPart::Node(idx));
            } else {
                roots.push(idx);
            }
        }

        // Resolve table cell `headers` -> `described_by` references in O(H).
        for (node_idx, headers) in pending_headers {
            let mut resolved = Vec::new();
            for header_id in headers {
                let trimmed = header_id.trim();
                if let Some(&target_idx) = struct_id_to_node.get(trimmed)
                    && target_idx != node_idx
                    && !resolved.contains(&target_idx)
                {
                    resolved.push(target_idx);
                }
            }
            if !resolved.is_empty() {
                nodes[node_idx].described_by = resolved;
            }
        }

        Arc::new(Self { nodes, roots })
    }

    #[cfg(test)]
    pub(in crate::selection) fn node_count(&self) -> usize {
        self.nodes.len()
    }

    #[cfg(test)]
    pub(in crate::selection) fn has_role(&self, role: Role) -> bool {
        self.nodes.iter().any(|node| node.role == role)
    }

    /// Whether the tags name any text of the page.
    pub(super) fn speaks(&self) -> bool {
        let text = |node: &PlannedNode| {
            node.role == Role::TextRun
                && node
                    .value
                    .as_deref()
                    .is_some_and(|text| !text.trim().is_empty())
        };
        self.nodes.iter().any(text)
    }

    /// Emits this page's nested accessibility subtree into `builder`, appending
    /// only its top-level node IDs into `top_children`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit(
        &self,
        document: u64,
        page_number: usize,
        placement: Placement,
        scale: f32,
        page_rect: accesskit::Rect,
        builder: &mut A11ySubtreeBuilder,
        selection: &mut Option<reading::Reading>,
        actions: &mut Vec<PageAction>,
        runs: &mut Vec<reading::PublishedRun>,
        top_children: &mut Vec<accesskit::NodeId>,
        link_name: impl Fn(LinkKey) -> Option<String>,
        link_bounds: impl Fn(LinkKey) -> Option<accesskit::Rect>,
    ) {
        if self.roots.is_empty() {
            return;
        }
        let ids: Vec<accesskit::NodeId> = (0..self.nodes.len())
            .map(|index| builder.synthetic_node_id((document, page_number, index)))
            .collect();

        let mut emitted = vec![false; self.nodes.len()];
        for (index, planned) in self.nodes.iter().enumerate() {
            let id = ids[index];
            let visible_link = planned
                .link_action
                .and_then(|key| link_bounds(key).map(|bounds| (key, bounds)));
            let role = if planned.link_action.is_some() && visible_link.is_none() {
                Role::GenericContainer
            } else {
                planned.role
            };
            let mut node = accesskit::Node::new(role);
            if let Some(label) = planned.label.as_deref() {
                node.set_label(label);
            }
            if let Some(value) = planned.value.as_deref() {
                node.set_value(value);
            }
            // A cached tag outlives the current language and printed page labels.
            // Keep the author's name and summary alongside the live destination.
            if let Some((link_key, _)) = visible_link
                && let Some(destination) = link_name(link_key)
            {
                if let Some(summary) = planned.description.as_deref() {
                    node.set_description(format!("{summary}\n{destination}"));
                } else {
                    node.set_description(destination);
                }
            } else if let Some(description) = planned.description.as_deref() {
                node.set_description(description);
            }
            if let Some(lang) = planned.lang.as_deref() {
                node.set_language(lang);
            }
            if let Some(level) = planned.level {
                // AccessKit counts levels from zero.
                node.set_level(level - 1);
            }
            if let Some(row_span) = planned.row_span {
                node.set_row_span(row_span);
            }
            if let Some(col_span) = planned.col_span {
                node.set_column_span(col_span);
            }
            if planned.subscript {
                node.set_vertical_offset(accesskit::VerticalOffset::Subscript);
            }
            if !planned.character_lengths.is_empty() {
                node.set_character_lengths(planned.character_lengths.clone());
            }
            if !planned.children.is_empty() {
                node.set_children(
                    planned
                        .children
                        .iter()
                        .map(|&child_idx| ids[child_idx])
                        .collect::<Vec<_>>(),
                );
            }
            if !planned.described_by.is_empty() {
                node.set_described_by(
                    planned
                        .described_by
                        .iter()
                        .map(|&target_idx| ids[target_idx])
                        .collect::<Vec<_>>(),
                );
            }
            if let Some((link_key, bounds)) = visible_link {
                node.set_bounds(bounds);
                node.add_action(accesskit::Action::Click);
                node.add_action(accesskit::Action::Focus);
                actions.push((id, Press::Link(link_key)));
            } else if planned.link_action.is_none() {
                let bounds = planned
                    .pdf_bounds
                    .map(|rect| project_pdf_rect(rect, placement.matrix, scale))
                    .unwrap_or(page_rect);
                node.set_bounds(bounds);
            }

            emitted[index] = builder.push_child(id, node);
        }

        // Inline links may be allocated before the paragraph's preceding text.
        // Map endpoints in the same order a reader walks the published tree.
        let mut pending: Vec<_> = self.roots.iter().rev().copied().collect();
        while let Some(index) = pending.pop() {
            if !emitted[index] {
                continue;
            }
            let planned = &self.nodes[index];
            pending.extend(planned.children.iter().rev().copied());
            if planned.role == Role::TextRun
                && let Some(value) = planned.value.as_deref()
            {
                let id = ids[index];
                if let Some(sel) = selection.as_mut() {
                    sel.marked_spans(page_number, id, value, &planned.selection_spans);
                }
                runs.push(reading::PublishedRun::from_marked(
                    page_number,
                    id,
                    &planned.character_lengths,
                    &planned.selection_spans,
                ));
            }
        }

        for &root_idx in &self.roots {
            top_children.push(ids[root_idx]);
        }
    }
}
