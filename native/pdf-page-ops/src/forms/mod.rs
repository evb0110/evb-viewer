//! Read-only PDF AcroForm model for inspection, tab order, accessibility, and
//! future form-filling mutations (Issue #3622, Step 1).
//!
//! Fails closed: encrypted documents are refused, unreadable/oversized/unread
//! streams and ambiguous button states become `FormFieldKind::CannotFill`, and
//! graph walks and expanded values have separate work and byte limits.

mod decode;
mod model;
mod tab_order;
#[cfg(test)]
mod tests;

pub use model::*;
use model::{
    SignatureLock, SignatureLockAction, AF_HIDDEN, AF_NO_VIEW, AF_READ_ONLY, FF_READ_ONLY,
    FF_REQUIRED, MAX_ACTIVE_LOCKS, MAX_DEFAULT_APPEARANCE_BYTES, MAX_FORM_DEPTH, MAX_FORM_NODES,
    MAX_FORM_WIDGETS, MAX_PAGE_WIDGET_ANNOTS, SIG_FLAG_SIGNATURES_EXIST,
};

use crate::load_policy::MAX_PATH_INPUT_PDF_PAGES;
use crate::page_geometry::{read_normalized_rect, resolve_page_rotation, resolve_page_view};
use crate::pdf_source::{collect_document_pages_bounded, ByteSource, SourcePdf};
use crate::split_catalog::split_forms::order_fields_parents_first;
use crate::types::{annotation_flags, domain_error, format_pdf_object_ref, Result};
use decode::{
    aa_has_scripts, collect_ancestor_chain, decode_button_field, decode_choice_field,
    decode_signature_field, decode_text_field, detect_document_scripts, dict_arr, dict_i64,
    dict_name, dict_sub, dict_val, is_unnamed_widget_kid, is_widget_dict, parse_da, read_actions,
    read_ap_on_state, read_da_bytes, read_dict_text, read_perms_signatures, resolve_opt,
    resolve_parent_id, resolve_with_id, InheritedAttrs, ReadBudget, StreamTextReader,
};
use evb_native_support::NativeErrorCode;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use tab_order::{build_form_pages, PageInfo};

struct PendingWidget<'a> {
    id: Option<ObjectId>,
    dict: &'a Dictionary,
    kid_index: Option<usize>,
    inline: Option<(u32, usize)>,
}

struct PendingField<'a> {
    owner_id: Option<ObjectId>,
    dict: &'a Dictionary,
    name_parts: Vec<String>,
    attrs: InheritedAttrs<'a>,
    widgets: Vec<PendingWidget<'a>>,
}

struct FieldCollector<'a> {
    doc: &'a Document,
    calc_order_ids: HashSet<ObjectId>,
    placements: HashMap<ObjectId, Vec<(u32, usize)>>,
    visited_widgets: HashSet<ObjectId>,
    visited_fields: HashSet<ObjectId>,
    pending: Vec<PendingField<'a>>,
    by_owner: HashMap<ObjectId, usize>,
    name_stack: Vec<String>,
    diagnostics: Vec<FormDiagnostic>,
    nodes_visited: usize,
    metadata: ReadBudget,
    truncated: bool,
}

/// Reads AcroForm metadata, fields, widgets, and page tab orders from an
/// in-memory `lopdf::Document`. Refuses encrypted documents and fails closed on
/// unread lazy base streams.
pub fn read_form_document(document: &Document) -> Result<FormDocument> {
    read_form_document_with_reader(document, |_, stream, _| Ok(Cow::Borrowed(stream)))
}

/// Reads AcroForm metadata from a lazy `SourcePdf`, loading stream-backed `/V`
/// and `/RV` bytes on demand.
pub fn read_form_document_from_source<S: ByteSource>(
    source: &SourcePdf<S>,
) -> Result<FormDocument> {
    read_form_document_with_reader(&source.document, |id, stream, max_bytes| {
        source.with_bytes(id, stream, max_bytes)
    })
}

fn read_form_document_with_reader<'d>(
    doc: &'d Document,
    read_stream: impl Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<Cow<'d, Stream>>,
) -> Result<FormDocument> {
    let encrypted = doc.is_encrypted()
        || doc.trailer.get(b"Encrypt").is_ok_and(|v| {
            !matches!(v, Object::Null) && !matches!(resolve_opt(doc, Some(v)), Some(Object::Null))
        });
    if encrypted {
        return Err(domain_error(
            NativeErrorCode::Encrypted,
            "Cannot read forms from an encrypted PDF document",
        ));
    }

    let catalog = doc.catalog()?;
    let acro = dict_sub(doc, catalog, b"AcroForm");
    let scan = scan_pages(doc)?;

    let sigs_exist = acro
        .and_then(|f| dict_i64(doc, f, b"SigFlags"))
        .and_then(|v| u32::try_from(v).ok())
        .is_some_and(|sf| (sf & SIG_FLAG_SIGNATURES_EXIST) != 0);
    let root_attrs = InheritedAttrs {
        raw_da: acro.and_then(|f| read_da_bytes(doc, f)),
        alignment: acro
            .and_then(|f| dict_i64(doc, f, b"Q"))
            .map(TextAlignment::from_pdf_int),
        ..InheritedAttrs::default()
    };
    let calc_order_ids: HashSet<ObjectId> = acro
        .and_then(|f| dict_arr(doc, f, b"CO"))
        .unwrap_or(&[])
        .iter()
        .take(MAX_FORM_NODES)
        .filter_map(|it| resolve_with_id(doc, it).and_then(|(id, _)| id))
        .collect();

    let mut collector = FieldCollector {
        doc,
        calc_order_ids,
        placements: scan.placements,
        visited_widgets: HashSet::new(),
        visited_fields: HashSet::new(),
        pending: Vec::new(),
        by_owner: HashMap::new(),
        name_stack: Vec::new(),
        diagnostics: Vec::new(),
        nodes_visited: 0,
        metadata: ReadBudget(model::MAX_FORM_TOTAL_DECODED_BYTES),
        truncated: false,
    };
    if scan.truncated {
        collector.mark_truncated("Form annotation scan limit exceeded".into());
    }
    if let Some(root_fields) = acro.and_then(|f| dict_arr(doc, f, b"Fields")) {
        if root_fields.len() > MAX_FORM_NODES {
            collector.mark_truncated(format!(
                "AcroForm /Fields exceeded {MAX_FORM_NODES} entries"
            ));
        }
        let mut path = Vec::new();
        for item in
            order_fields_parents_first(doc, root_fields.iter().take(MAX_FORM_NODES).collect())
        {
            collector.visit_root(item, &root_attrs, &mut path);
            if collector.nodes_visited > MAX_FORM_NODES {
                break;
            }
        }
    }
    collector.collect_orphans(&scan.ordered, &root_attrs);
    collector.collect_inline(&scan.inline, &root_attrs);

    let mut streams = StreamTextReader::new(doc, &read_stream);
    Ok(collector.finish(
        catalog,
        acro,
        &scan.pages,
        sigs_exist,
        scan.has_scripts,
        &mut streams,
    ))
}

#[derive(Default)]
struct PageScan<'a> {
    pages: Vec<PageInfo>,
    placements: HashMap<ObjectId, Vec<(u32, usize)>>,
    ordered: Vec<ObjectId>,
    inline: Vec<(u32, usize, &'a Dictionary)>,
    has_scripts: bool,
    truncated: bool,
}

fn scan_pages(doc: &Document) -> Result<PageScan<'_>> {
    let mut scan = PageScan::default();
    let mut remaining = MAX_PAGE_WIDGET_ANNOTS;
    for (page_num, page_id) in collect_document_pages_bounded(doc, Some(MAX_PATH_INPUT_PDF_PAGES))?
    {
        let Ok(pd) = doc.get_dictionary(page_id) else {
            continue;
        };
        let page_index = page_num.saturating_sub(1);
        let tab_order = match dict_name(doc, pd, b"Tabs") {
            Some(b"R") => PageTabOrder::Row,
            Some(b"C") => PageTabOrder::Column,
            Some(b"S") => PageTabOrder::Structure,
            Some(b"A") => PageTabOrder::Annotations,
            Some(b"W") => PageTabOrder::Widget,
            _ => PageTabOrder::Unspecified,
        };
        scan.pages.push(PageInfo {
            page_index,
            tab_order,
            view: resolve_page_view(doc, page_id).ok(),
            rotation: resolve_page_rotation(doc, page_id)
                .unwrap_or(0)
                .rem_euclid(360),
        });
        scan.has_scripts |= aa_has_scripts(doc, pd);
        if scan.truncated {
            continue;
        }
        let Some(annots) = dict_arr(doc, pd, b"Annots") else {
            continue;
        };
        let count = annots.len().min(remaining);
        remaining -= count;
        scan.truncated |= count < annots.len();
        let mut seen = HashSet::new();
        for (ai, item) in annots.iter().enumerate().take(count) {
            let Some((id, Object::Dictionary(d))) = resolve_with_id(doc, item) else {
                continue;
            };
            if !is_widget_dict(doc, d) || id.is_some_and(|wid| wid.0 == 0 || !seen.insert(wid)) {
                continue;
            }
            if scan.ordered.len() + scan.inline.len() >= MAX_FORM_WIDGETS {
                scan.truncated = true;
                break;
            }
            if let Some(wid) = id {
                scan.placements
                    .entry(wid)
                    .or_default()
                    .push((page_index, ai));
                scan.ordered.push(wid);
            } else {
                scan.inline.push((page_index, ai, d));
            }
        }
    }
    Ok(scan)
}

impl<'a> FieldCollector<'a> {
    fn mark_truncated(&mut self, reason: String) {
        if !self.truncated {
            self.truncated = true;
            self.diagnostics
                .push(FormDiagnostic::FieldGraphTruncated { reason });
        }
    }

    fn bump_budget(&mut self) -> bool {
        self.nodes_visited += 1;
        if self.nodes_visited > MAX_FORM_NODES {
            self.mark_truncated(format!("AcroForm exceeded {MAX_FORM_NODES} nodes"));
            return false;
        }
        true
    }

    fn apply_chain(
        &self,
        base: &InheritedAttrs<'a>,
        chain: &[(ObjectId, &'a Dictionary)],
    ) -> (InheritedAttrs<'a>, Vec<String>) {
        let (mut cur, mut names) = (base.clone(), Vec::with_capacity(chain.len()));
        for &(_, d) in chain {
            if let Some(t) = read_dict_text(self.doc, d, b"T").filter(|s| !s.is_empty()) {
                names.push(t);
            }
            cur = self.extend(&cur, d);
        }
        (cur, names)
    }

    fn visit_root(&mut self, obj: &'a Object, root: &InheritedAttrs<'a>, path: &mut Vec<ObjectId>) {
        if !self.bump_budget() {
            return;
        }
        let Some((node_id, Object::Dictionary(dict))) = resolve_with_id(self.doc, obj) else {
            return;
        };
        if let Some(id) = node_id {
            if self.visited_fields.contains(&id) || self.visited_widgets.contains(&id) {
                return;
            }
            let chain = collect_ancestor_chain(self.doc, id);
            if let Some(&(pid, pdict)) = chain.last() {
                let (tid, tdict, anc) = if is_unnamed_widget_kid(self.doc, dict) {
                    if let Some(&idx) = self.by_owner.get(&pid) {
                        self.append_widgets(
                            idx,
                            vec![PendingWidget {
                                id: Some(id),
                                dict,
                                kid_index: None,
                                inline: None,
                            }],
                        );
                        return;
                    }
                    (pid, pdict, &chain[..chain.len() - 1])
                } else {
                    (id, dict, chain.as_slice())
                };
                let (inherited, names) = self.apply_chain(root, anc);
                let (pn, pp) = (self.name_stack.len(), path.len());
                self.name_stack.extend(names);
                path.extend(anc.iter().map(|&(aid, _)| aid));
                self.visit_field(Some(tid), tdict, &inherited, anc.len(), path);
                self.name_stack.truncate(pn);
                path.truncate(pp);
                return;
            }
        }
        self.visit_field(node_id, dict, root, 0, path);
    }

    fn visit_field(
        &mut self,
        node_id: Option<ObjectId>,
        dict: &'a Dictionary,
        inherited: &InheritedAttrs<'a>,
        depth: usize,
        path: &mut Vec<ObjectId>,
    ) {
        if depth > MAX_FORM_DEPTH {
            self.mark_truncated(format!("AcroForm exceeded nesting depth {MAX_FORM_DEPTH}"));
            return;
        }
        if let Some(id) = node_id {
            if path.contains(&id) {
                self.mark_truncated(format!(
                    "Cycle in AcroForm at {}",
                    format_pdf_object_ref(id)
                ));
                return;
            }
            if !self.visited_fields.insert(id) {
                return;
            }
            path.push(id);
        }

        let prev_n = self.name_stack.len();
        if let Some(t) = read_dict_text(self.doc, dict, b"T").filter(|s| !s.is_empty()) {
            self.name_stack.push(t);
        }
        let cur = self.extend(inherited, dict);

        match dict_arr(self.doc, dict, b"Kids") {
            Some(kids) if !kids.is_empty() => {
                let count = kids
                    .len()
                    .min(MAX_FORM_NODES.saturating_sub(self.nodes_visited));
                self.nodes_visited += count;
                if count < kids.len() {
                    self.mark_truncated(format!("Field /Kids exceeded {MAX_FORM_NODES} entries"));
                }
                let (mut children, mut widgets) = (Vec::new(), Vec::new());
                for (ki, kid) in kids.iter().enumerate().take(count) {
                    let Some((kid_id, Object::Dictionary(kd))) = resolve_with_id(self.doc, kid)
                    else {
                        continue;
                    };
                    if let Some(id) = kid_id.filter(|id| path.contains(id)) {
                        self.mark_truncated(format!(
                            "Cycle in AcroForm /Kids at {}",
                            format_pdf_object_ref(id)
                        ));
                        continue;
                    }
                    if is_unnamed_widget_kid(self.doc, kd) {
                        widgets.push(PendingWidget {
                            id: kid_id,
                            dict: kd,
                            kid_index: Some(ki),
                            inline: None,
                        });
                    } else {
                        children.push((kid_id, kd));
                    }
                }
                if !widgets.is_empty() {
                    self.upsert(node_id, dict, self.name_stack.clone(), &cur, widgets);
                }
                for (cid, cd) in children {
                    self.visit_field(cid, cd, &cur, depth + 1, path);
                }
            }
            _ => {
                let widgets = (is_widget_dict(self.doc, dict) || dict.has(b"Rect"))
                    .then_some(PendingWidget {
                        id: node_id,
                        dict,
                        kid_index: Some(0),
                        inline: None,
                    })
                    .into_iter()
                    .collect();
                self.upsert(node_id, dict, self.name_stack.clone(), &cur, widgets);
            }
        }
        self.name_stack.truncate(prev_n);
        if node_id.is_some() {
            path.pop();
        }
    }

    fn collect_orphans(&mut self, ordered: &[ObjectId], root: &InheritedAttrs<'a>) {
        let (mut groups, mut gidx, mut queued) = (
            Vec::<(ObjectId, Vec<ObjectId>)>::new(),
            HashMap::new(),
            HashSet::new(),
        );
        for &wid in ordered {
            if self.visited_widgets.contains(&wid) || !queued.insert(wid) {
                continue;
            }
            let Ok(wd) = self.doc.get_dictionary(wid) else {
                continue;
            };
            let owner = if is_unnamed_widget_kid(self.doc, wd) {
                resolve_parent_id(self.doc, wd).unwrap_or(wid)
            } else {
                wid
            };
            let slot = *gidx.entry(owner).or_insert_with(|| {
                groups.push((owner, Vec::new()));
                groups.len() - 1
            });
            groups[slot].1.push(wid);
        }
        for (owner, mut wids) in groups {
            if !self.bump_budget() {
                break;
            }
            let Ok(od) = self.doc.get_dictionary(owner) else {
                continue;
            };
            let mut kidx = HashMap::new();
            let kids = dict_arr(self.doc, od, b"Kids").unwrap_or(&[]);
            if !self.metadata.charge(kids.len()) {
                self.mark_truncated("Too many orphan widget references".into());
                break;
            }
            for (i, k) in kids.iter().enumerate().take(MAX_FORM_WIDGETS) {
                if let Some((Some(id), _)) = resolve_with_id(self.doc, k) {
                    kidx.entry(id).or_insert(i);
                }
            }
            if !kidx.is_empty() {
                wids.sort_by_key(|wid| kidx.get(wid).copied().unwrap_or(usize::MAX));
            }
            let widgets: Vec<_> = wids
                .into_iter()
                .filter_map(|wid| {
                    Some(PendingWidget {
                        id: Some(wid),
                        dict: self.doc.get_dictionary(wid).ok()?,
                        kid_index: kidx.get(&wid).copied(),
                        inline: None,
                    })
                })
                .collect();
            if let Some(&idx) = self.by_owner.get(&owner) {
                let name = self.pending[idx].name_parts.join(".");
                if self.append_widgets(idx, widgets) && self.metadata.charge(name.len()) {
                    self.diagnostics
                        .push(FormDiagnostic::OrphanWidget { field_name: name });
                }
                continue;
            }
            let mut chain = collect_ancestor_chain(self.doc, owner);
            chain.push((owner, od));
            let (attrs, names) = self.apply_chain(root, &chain);
            if self.metadata.charge(names.iter().map(String::len).sum()) {
                self.diagnostics.push(FormDiagnostic::OrphanWidget {
                    field_name: names.join("."),
                });
            }
            self.upsert(Some(owner), od, names, &attrs, widgets);
        }
    }

    fn collect_inline(
        &mut self,
        inline: &[(u32, usize, &'a Dictionary)],
        root: &InheritedAttrs<'a>,
    ) {
        for &(pi, ai, dict) in inline {
            if !self.bump_budget() {
                break;
            }
            self.diagnostics.push(FormDiagnostic::InlineWidget {
                page_index: pi,
                annot_index: ai,
            });
            let mut chain = resolve_parent_id(self.doc, dict)
                .map(|pid| {
                    let mut c = collect_ancestor_chain(self.doc, pid);
                    if let Ok(pd) = self.doc.get_dictionary(pid) {
                        c.push((pid, pd));
                    }
                    c
                })
                .unwrap_or_default();
            chain.push(((0, 0), dict));
            let (attrs, names) = self.apply_chain(root, &chain);
            self.upsert(
                None,
                dict,
                names,
                &attrs,
                vec![PendingWidget {
                    id: None,
                    dict,
                    kid_index: Some(0),
                    inline: Some((pi, ai)),
                }],
            );
        }
    }

    fn extend(&self, parent: &InheritedAttrs<'a>, d: &'a Dictionary) -> InheritedAttrs<'a> {
        let mut next = parent.clone();
        match dict_val(self.doc, d, b"FT") {
            Some(Object::Null) => next.field_type = None,
            Some(Object::Name(ft)) => next.field_type = Some(ft.as_slice()),
            _ => {}
        }
        match dict_val(self.doc, d, b"Ff") {
            Some(Object::Null) => next.field_flags = 0,
            Some(Object::Integer(ff)) => {
                if let Ok(v) = u32::try_from(*ff) {
                    next.field_flags = v;
                }
            }
            _ => {}
        }
        if let Ok(raw) = d.get(b"V") {
            let (vid, obj) = resolve_with_id(self.doc, raw).unwrap_or((None, raw));
            next.value = (!matches!(obj, Object::Null)).then_some((vid, obj));
        }
        match dict_val(self.doc, d, b"MaxLen") {
            Some(Object::Null) => next.max_len = None,
            Some(Object::Integer(m)) => next.max_len = u32::try_from(*m).ok().filter(|&v| v > 0),
            _ => {}
        }
        if let Ok(raw) = d.get(b"Opt") {
            let obj = resolve_opt(self.doc, Some(raw)).unwrap_or(raw);
            next.options = (!matches!(obj, Object::Null)).then_some(obj);
        }
        match dict_val(self.doc, d, b"DA") {
            Some(Object::Null) => next.raw_da = None,
            Some(o) => {
                if let Some(b) = o
                    .as_str()
                    .ok()
                    .filter(|b| b.len() <= MAX_DEFAULT_APPEARANCE_BYTES)
                {
                    next.raw_da = Some(b);
                }
            }
            None => {}
        }
        match dict_val(self.doc, d, b"Q") {
            Some(Object::Null) => next.alignment = None,
            Some(Object::Integer(q)) => next.alignment = Some(TextAlignment::from_pdf_int(*q)),
            _ => {}
        }
        let (c, s, k) = read_actions(self.doc, d);
        next.has_calculate |= c;
        next.has_scripts |= s;
        if k.is_some() {
            next.action_kind = k;
        }
        next
    }

    fn append_widgets(&mut self, idx: usize, widgets: Vec<PendingWidget<'a>>) -> bool {
        let mut added = false;
        for w in widgets {
            if w.id.is_some_and(|wid| !self.visited_widgets.insert(wid)) {
                continue;
            }
            self.pending[idx].widgets.push(w);
            added = true;
        }
        added
    }

    fn upsert(
        &mut self,
        owner_id: Option<ObjectId>,
        dict: &'a Dictionary,
        name_parts: Vec<String>,
        attrs: &InheritedAttrs<'a>,
        widgets: Vec<PendingWidget<'a>>,
    ) {
        if let Some(idx) = owner_id.and_then(|id| self.by_owner.get(&id).copied()) {
            self.append_widgets(idx, widgets);
            return;
        }
        let name_bytes = name_parts.iter().map(String::len).sum::<usize>() + name_parts.len();
        if !self
            .metadata
            .charge(name_bytes + attrs.raw_da.map_or(0, <[u8]>::len))
        {
            self.mark_truncated("Form metadata exceeds the document limit".into());
            return;
        }
        let idx = self.pending.len();
        if let Some(id) = owner_id {
            self.by_owner.insert(id, idx);
        }
        self.pending.push(PendingField {
            owner_id,
            dict,
            name_parts,
            attrs: attrs.clone(),
            widgets: Vec::with_capacity(widgets.len()),
        });
        self.append_widgets(idx, widgets);
    }

    fn finish(
        mut self,
        catalog: &'a Dictionary,
        acro: Option<&'a Dictionary>,
        pages_info: &[PageInfo],
        sigs_exist: bool,
        page_scripts: bool,
        streams: &mut StreamTextReader<'a, '_>,
    ) -> FormDocument {
        let doc = self.doc;
        let (doc_mdp, perms_signed, mut active_locks) =
            read_perms_signatures(doc, catalog, &mut self.metadata);
        let pending_list = std::mem::take(&mut self.pending);
        let (mut fields, mut names_out, mut wids_out) = (
            Vec::with_capacity(pending_list.len()),
            Vec::with_capacity(pending_list.len()),
            Vec::with_capacity(pending_list.len()),
        );
        let (mut any_signed, mut any_calc, mut any_scripts) = (
            false,
            !self.calc_order_ids.is_empty(),
            detect_document_scripts(doc, catalog) || page_scripts,
        );
        let (mut locks_over, mut total_w) = (active_locks.len() > MAX_ACTIVE_LOCKS, 0usize);

        let mut entries = ReadBudget(model::MAX_FORM_TOTAL_DECODED_BYTES);
        for pending in pending_list {
            let full_name = pending.name_parts.join(".");
            let mut calculated = pending.attrs.has_calculate
                || pending
                    .owner_id
                    .is_some_and(|id| self.calc_order_ids.contains(&id));
            let mut scripts = pending.attrs.has_scripts || calculated;
            let push_caption = pending
                .widgets
                .iter()
                .map(|pw| pw.dict)
                .chain(std::iter::once(pending.dict))
                .find_map(|d| {
                    self.metadata
                        .text(dict_val(doc, dict_sub(doc, d, b"MK")?, b"CA")?)
                });

            let (mut widgets, mut widget_ids, mut cap_hit) = (Vec::new(), Vec::new(), false);
            let mut kid_kind = None;
            for pw in pending.widgets {
                let (kc, ks, kk) = read_actions(doc, pw.dict);
                calculated |= kc;
                scripts |= ks;
                if kid_kind.is_none() {
                    kid_kind = kk;
                }
                let placements = pw
                    .id
                    .and_then(|id| self.placements.get(&id))
                    .map_or(&[][..], Vec::as_slice);
                let unplaced = placements.is_empty() && pw.inline.is_none();
                if unplaced && !full_name.is_empty() && self.metadata.charge(full_name.len()) {
                    self.diagnostics.push(FormDiagnostic::WidgetNotOnAnyPage {
                        field_name: full_name.clone(),
                    });
                }
                let positions = placements
                    .iter()
                    .copied()
                    .map(Some)
                    .chain(placements.is_empty().then_some(pw.inline));
                for position in positions {
                    if total_w >= MAX_FORM_WIDGETS
                        || !self
                            .metadata
                            .charge(read_da_bytes(doc, pw.dict).map_or(0, <[u8]>::len))
                    {
                        cap_hit = true;
                        break;
                    }
                    total_w += 1;
                    let location = match (pw.id, pw.inline) {
                        (Some(id), _) => WidgetLocation::Indirect {
                            object_ref: format_pdf_object_ref(id),
                        },
                        (_, Some((page_index, annot_index))) => WidgetLocation::Inline {
                            page_index,
                            annot_index,
                        },
                        _ => WidgetLocation::Unplaced,
                    };
                    let (pi, ai) = position.unzip();
                    widgets.push(build_widget(doc, location, pw.kid_index, pw.dict, pi, ai));
                    widget_ids.push(pw.id);
                }
            }
            any_calc |= calculated;
            any_scripts |= scripts || calculated;
            if cap_hit {
                self.mark_truncated("Form widget limit exceeded".into());
            }

            let mut default_appearance = pending.attrs.raw_da.and_then(parse_da);
            let mut alignment = pending.attrs.alignment.unwrap_or_default();
            if let [only] = widgets.as_slice() {
                if let Some(wda) = &only.default_appearance {
                    default_appearance = Some(wda.clone());
                }
                if let Some(wq) = only.alignment {
                    alignment = wq;
                }
            }

            let kind = match pending.attrs.field_type {
                Some(b"Tx") => decode_text_field(
                    doc,
                    pending.dict,
                    &full_name,
                    &pending.attrs,
                    streams,
                    &mut self.diagnostics,
                ),
                Some(b"Btn") => decode_button_field(
                    doc,
                    &full_name,
                    &pending.attrs,
                    (push_caption, kid_kind.or(pending.attrs.action_kind)),
                    &mut entries,
                    &mut widgets,
                    &mut self.diagnostics,
                ),
                Some(b"Ch") => decode_choice_field(
                    doc,
                    pending.dict,
                    &full_name,
                    &pending.attrs,
                    &mut self.diagnostics,
                    &mut entries,
                ),
                Some(b"Sig") => {
                    let (sig, sig_locks) = decode_signature_field(
                        doc,
                        pending.dict,
                        &pending.attrs,
                        &mut self.metadata,
                    );
                    if sig.signed {
                        any_signed = true;
                        for lock in sig_locks {
                            if active_locks.len() >= MAX_ACTIVE_LOCKS {
                                locks_over = true;
                                break;
                            }
                            active_locks.push(lock);
                        }
                    }
                    FormFieldKind::Signature(sig)
                }
                other => FormFieldKind::CannotFill {
                    raw_field_type: other
                        .filter(|t| t.len() <= 256)
                        .map(encode_pdf_name_lossless),
                    reason: CannotFillReason::UnsupportedFieldType,
                },
            };

            let ff = pending.attrs.field_flags;
            fields.push(FormField {
                field_id: pending.owner_id.map(format_pdf_object_ref),
                full_name,
                partial_name: read_dict_text(doc, pending.dict, b"T"),
                tooltip: dict_val(doc, pending.dict, b"TU").and_then(|v| self.metadata.text(v)),
                read_only: (ff & FF_READ_ONLY) != 0,
                required: (ff & FF_REQUIRED) != 0,
                calculated,
                alignment,
                default_appearance,
                locked_by_signature: false,
                kind,
                widgets,
            });
            names_out.push(pending.name_parts);
            wids_out.push(widget_ids);
        }

        let incomplete = self.truncated;
        if incomplete {
            for field in &mut fields {
                field.read_only = true;
            }
        }
        let is_signed = perms_signed || any_signed || (incomplete && sigs_exist);
        apply_signature_locks(
            &mut fields,
            &names_out,
            &active_locks,
            doc_mdp,
            (incomplete && is_signed) || locks_over,
        );

        let (mut seen_n, mut rep_n) = (HashSet::new(), HashSet::new());
        for f in &fields {
            if !f.full_name.is_empty()
                && !seen_n.insert(f.full_name.as_str())
                && rep_n.insert(f.full_name.as_str())
            {
                self.diagnostics.push(FormDiagnostic::DuplicateFieldName {
                    full_name: f.full_name.clone(),
                });
            }
        }
        let xfa = classify_xfa(doc, catalog, acro, &fields);
        let mut diagnostics = Vec::new();
        match xfa {
            XfaKind::Pure => diagnostics.push(FormDiagnostic::PureXfaUnsupported),
            XfaKind::Hybrid => diagnostics.push(FormDiagnostic::HybridXfaUnsupported),
            XfaKind::None => {}
        }
        if any_calc {
            diagnostics.push(FormDiagnostic::CalculationsNotExecuted);
        }
        if any_scripts {
            diagnostics.push(FormDiagnostic::ScriptsNotExecuted);
        }
        if is_signed {
            diagnostics.push(FormDiagnostic::SignedDocument);
        }
        diagnostics.extend(self.diagnostics);

        FormDocument {
            has_acro_form: acro.is_some(),
            need_appearances: acro
                .and_then(|f| dict_val(doc, f, b"NeedAppearances")?.as_bool().ok())
                .unwrap_or(false),
            is_signed,
            doc_mdp_permission: doc_mdp,
            xfa,
            has_any_scripts: any_scripts,
            has_calculations: any_calc,
            pages: build_form_pages(doc, catalog, pages_info, &fields, &wids_out),
            fields,
            diagnostics,
        }
    }
}

fn build_widget(
    doc: &Document,
    location: WidgetLocation,
    kid_index: Option<usize>,
    d: &Dictionary,
    page_index: Option<u32>,
    annot_index: Option<usize>,
) -> FormWidget {
    let rect = d
        .get(b"Rect")
        .ok()
        .and_then(|o| read_normalized_rect(doc, o).ok().flatten())
        .filter(|r| {
            [r.x1, r.y1, r.x2, r.y2].into_iter().all(f64::is_finite)
                && r.width() >= 0.0
                && r.height() >= 0.0
        })
        .map(|r| [r.x1, r.y1, r.x2, r.y2]);
    let raw_f = annotation_flags(doc, d) as u32;
    let on_state = read_ap_on_state(doc, d);
    FormWidget {
        location,
        kid_index,
        page_index,
        annot_index,
        rect,
        hidden: (raw_f & AF_HIDDEN) != 0,
        no_view: (raw_f & AF_NO_VIEW) != 0,
        read_only: (raw_f & AF_READ_ONLY) != 0,
        default_appearance: read_da_bytes(doc, d).and_then(parse_da),
        alignment: dict_i64(doc, d, b"Q").map(TextAlignment::from_pdf_int),
        appearance_state: dict_name(doc, d, b"AS")
            .filter(|n| n.len() <= 256)
            .map(encode_pdf_name_lossless),
        on_state: on_state.clone(),
        export_value: on_state,
        is_selected: false,
    }
}

fn apply_signature_locks(
    fields: &mut [FormField],
    name_parts: &[Vec<String>],
    locks: &[SignatureLock],
    doc_mdp: Option<DocMdpPermission>,
    force_all: bool,
) {
    if force_all
        || matches!(
            doc_mdp,
            Some(DocMdpPermission::NoChanges | DocMdpPermission::Unknown(_))
        )
        || locks.iter().any(|l| l.action == SignatureLockAction::All)
    {
        fields.iter_mut().for_each(|f| f.locked_by_signature = true);
        return;
    }
    if locks.is_empty() {
        return;
    }
    // Each Exclude lock must exempt the field or an actual ancestor. A
    // literal dot in a partial name does not add an ancestor boundary.
    let mut included = HashSet::new();
    let mut excluded = HashMap::<&str, HashSet<usize>>::new();
    let mut exclusions = 0;
    for (index, lock) in locks.iter().enumerate() {
        if lock.action == SignatureLockAction::Exclude {
            exclusions += 1;
        }
        for name in lock
            .fields
            .iter()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
        {
            if lock.action == SignatureLockAction::Include {
                included.insert(name);
            } else {
                excluded.entry(name).or_default().insert(index);
            }
        }
    }
    let mut matched = HashSet::<usize>::new();
    for (field, parts) in fields.iter_mut().zip(name_parts) {
        matched.clear();
        let mut end = 0;
        field.locked_by_signature = parts.iter().any(|part| {
            end += part.len();
            let prefix = &field.full_name[..end];
            end += 1;
            if let Some(ids) = excluded.get(prefix) {
                matched.extend(ids.iter().copied());
            }
            included.contains(prefix)
        }) || matched.len() != exclusions;
    }
}

fn classify_xfa(
    doc: &Document,
    cat: &Dictionary,
    acro: Option<&Dictionary>,
    fields: &[FormField],
) -> XfaKind {
    let has_xfa = acro
        .and_then(|f| dict_val(doc, f, b"XFA"))
        .is_some_and(|o| {
            matches!(o, Object::Stream(_)) || matches!(o, Object::Array(a) if !a.is_empty())
        });
    if !has_xfa {
        return XfaKind::None;
    }
    let needs_render = dict_val(doc, cat, b"NeedsRendering")
        .and_then(|o| o.as_bool().ok())
        .unwrap_or(false);
    let has_interactive = fields.iter().any(|f| match &f.kind {
        FormFieldKind::Signature(_) => f.widgets.iter().any(|w| {
            w.rect
                .is_some_and(|[x1, y1, x2, y2]| (x2 - x1) > 0.0 && (y2 - y1) > 0.0)
        }),
        FormFieldKind::CannotFill {
            raw_field_type: None,
            ..
        } if f.widgets.is_empty() => false,
        _ => true,
    });
    if needs_render || !has_interactive {
        XfaKind::Pure
    } else {
        XfaKind::Hybrid
    }
}
