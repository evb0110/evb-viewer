//! Per-page tab order (`/Tabs /R`, `/C`, `/S`, `/A`, `/W`) and bounded `/StructTreeRoot` walk.

use super::decode::{dict_name, dict_sub, resolve_with_id};
use super::model::{
    FormField, FormPage, PageTabOrder, WidgetRef, MAX_STRUCT_TREE_DEPTH, MAX_STRUCT_TREE_NODES,
    MAX_STRUCT_TREE_STACK,
};
use crate::types::PdfRect;
use lopdf::{Dictionary, Document, Object, ObjectId};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
pub(super) struct PageInfo {
    pub(super) page_id: ObjectId,
    pub(super) page_index: u32,
    pub(super) tab_order: PageTabOrder,
    pub(super) view: Option<PdfRect>,
    pub(super) rotation: i64,
}

#[derive(Clone, Copy)]
struct PageWidgetEntry {
    wref: WidgetRef,
    annot_index: usize,
    rect: Option<[f64; 4]>,
    object_id: Option<ObjectId>,
}

fn collect_struct_tree_widget_order(
    doc: &Document,
    catalog: &Dictionary,
) -> HashMap<ObjectId, usize> {
    let mut order = HashMap::new();
    let Some(kids) = dict_sub(doc, catalog, b"StructTreeRoot").and_then(|r| r.get(b"K").ok())
    else {
        return order;
    };
    let (mut stack, mut seen, mut visited, mut rank) = (vec![(kids, 0)], HashSet::new(), 0, 0);
    while let Some((obj, depth)) = stack.pop() {
        if visited >= MAX_STRUCT_TREE_NODES {
            break;
        }
        if depth > MAX_STRUCT_TREE_DEPTH || matches!(obj, Object::Integer(_)) {
            continue;
        }
        visited += 1;
        let Some((id, resolved)) = resolve_with_id(doc, obj) else {
            continue;
        };
        if id.is_some_and(|oid| {
            matches!(resolved, Object::Array(_) | Object::Dictionary(_)) && !seen.insert(oid)
        }) {
            continue;
        }
        match resolved {
            Object::Array(items) => {
                for item in items.iter().rev() {
                    if matches!(item, Object::Integer(_)) {
                        continue;
                    }
                    if stack.len() >= MAX_STRUCT_TREE_STACK {
                        break;
                    }
                    stack.push((item, depth + 1));
                }
            }
            Object::Dictionary(d) if dict_name(doc, d, b"Type") == Some(b"OBJR") => {
                if let Some((Some(tid), _)) =
                    d.get(b"Obj").ok().and_then(|t| resolve_with_id(doc, t))
                {
                    order.entry(tid).or_insert_with(|| {
                        rank += 1;
                        rank - 1
                    });
                }
            }
            Object::Dictionary(d) => {
                if let Ok(ck) = d.get(b"K") {
                    if !matches!(ck, Object::Integer(_)) && stack.len() < MAX_STRUCT_TREE_STACK {
                        stack.push((ck, depth + 1));
                    }
                }
            }
            _ => {}
        }
    }
    order
}

pub(super) fn build_form_pages(
    doc: &Document,
    catalog: &Dictionary,
    pages_info: &[PageInfo],
    fields: &[FormField],
    widget_ids: &[Vec<Option<ObjectId>>],
) -> Vec<FormPage> {
    let slots: HashMap<u32, usize> = pages_info
        .iter()
        .enumerate()
        .map(|(s, p)| (p.page_index, s))
        .collect();
    let mut per_page: Vec<Vec<PageWidgetEntry>> = vec![Vec::new(); pages_info.len()];
    for (fi, field) in fields.iter().enumerate() {
        for (wi, w) in field.widgets.iter().enumerate() {
            let Some(&slot) = w.page_index.and_then(|pi| slots.get(&pi)) else {
                continue;
            };
            per_page[slot].push(PageWidgetEntry {
                wref: WidgetRef {
                    field_index: fi,
                    widget_index: wi,
                },
                annot_index: w.annot_index.unwrap_or(usize::MAX),
                rect: w.rect,
                object_id: widget_ids
                    .get(fi)
                    .and_then(|v| v.get(wi))
                    .copied()
                    .flatten(),
            });
        }
    }
    let struct_order = pages_info
        .iter()
        .zip(&per_page)
        .any(|(p, e)| p.tab_order == PageTabOrder::Structure && e.len() >= 2)
        .then(|| collect_struct_tree_widget_order(doc, catalog))
        .unwrap_or_default();

    pages_info
        .iter()
        .zip(per_page)
        .map(|(page, mut entries)| {
            let tab_widgets = match page.tab_order {
                PageTabOrder::Row => sort_visual_grid(entries, page, true),
                PageTabOrder::Column => sort_visual_grid(entries, page, false),
                PageTabOrder::Structure => {
                    entries.sort_by_key(|e| {
                        let r = e
                            .object_id
                            .and_then(|id| struct_order.get(&id).copied())
                            .unwrap_or(usize::MAX);
                        (r, e.annot_index, e.wref.field_index, e.wref.widget_index)
                    });
                    entries.into_iter().map(|e| e.wref).collect()
                }
                _ => {
                    entries
                        .sort_by_key(|e| (e.annot_index, e.wref.field_index, e.wref.widget_index));
                    entries.into_iter().map(|e| e.wref).collect()
                }
            };
            FormPage {
                page_index: page.page_index,
                tab_order: page.tab_order,
                tab_widgets,
            }
        })
        .collect()
}

fn project_visual_box([x1, y1, x2, y2]: [f64; 4], v: PdfRect, rot: i64) -> [f64; 4] {
    match rot.rem_euclid(360) {
        90 => [y1 - v.y1, x1 - v.x1, y2 - v.y1, x2 - v.x1],
        180 => [v.x2 - x2, y1 - v.y1, v.x2 - x1, y2 - v.y1],
        270 => [v.y2 - y2, v.x2 - x2, v.y2 - y1, v.x2 - x1],
        _ => [x1 - v.x1, v.y2 - y2, x2 - v.x1, v.y2 - y1],
    }
}

fn sort_visual_grid(
    entries: Vec<PageWidgetEntry>,
    page: &PageInfo,
    by_row: bool,
) -> Vec<WidgetRef> {
    let view = page.view.unwrap_or(PdfRect {
        x1: 0.0,
        y1: 0.0,
        x2: 612.0,
        y2: 792.0,
    });
    let (mut items, mut unpos) = (Vec::new(), Vec::new());
    for e in entries {
        if let Some(rect) = e.rect {
            let [l, t, r, b] = project_visual_box(rect, view, page.rotation);
            let (p0, p1, s0) = if by_row { (t, b, l) } else { (l, r, t) };
            items.push((e.wref, e.annot_index, p0, p1, s0));
        } else {
            unpos.push((e.wref, e.annot_index));
        }
    }
    items.sort_by(|a, b| {
        a.2.total_cmp(&b.2)
            .then(a.4.total_cmp(&b.4))
            .then(a.1.cmp(&b.1))
    });
    let (mut out, mut i) = (Vec::with_capacity(items.len() + unpos.len()), 0);
    while i < items.len() {
        let (_, _, a0, a1, _) = items[i];
        let (a_mid, start) = (0.5 * (a0 + a1), i);
        i += 1;
        while i < items.len() {
            let (_, _, c0, c1, _) = items[i];
            let c_mid = 0.5 * (c0 + c1);
            if c_mid >= a0 && c_mid <= a1 && a_mid >= c0 && a_mid <= c1 {
                i += 1;
            } else {
                break;
            }
        }
        items[start..i].sort_by(|a, b| {
            a.4.total_cmp(&b.4)
                .then(a.2.total_cmp(&b.2))
                .then(a.1.cmp(&b.1))
        });
        out.extend(items[start..i].iter().map(|it| it.0));
    }
    unpos.sort_by_key(|&(w, ai)| (ai, w.field_index, w.widget_index));
    out.extend(unpos.into_iter().map(|(w, _)| w));
    out
}
