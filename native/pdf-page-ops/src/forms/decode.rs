//! Bounded PDF object, stream, script, signature, and fail-closed field decoders.

use super::model::{
    encode_pdf_name_lossless, CannotFillReason, CheckBoxData, ChoiceFieldData, ChoiceOption,
    DocMdpPermission, FormDefaultAppearance, FormDiagnostic, FormFieldKind, FormWidget,
    RadioGroupData, SignatureFieldData, SignatureLock, SignatureLockAction, TextAlignment,
    TextFieldData, WidgetActionKind, FF_COMB, FF_COMBO, FF_EDIT, FF_FILE_SELECT, FF_MULTILINE,
    FF_MULTI_SELECT, FF_NO_TOGGLE_TO_OFF, FF_PASSWORD, FF_PUSHBUTTON, FF_RADIO,
    FF_RADIOS_IN_UNISON, FF_RICH_TEXT, MAX_ACTION_CHAIN, MAX_BUTTON_OPTIONS, MAX_CHOICE_OPTIONS,
    MAX_DEFAULT_APPEARANCE_BYTES, MAX_FIELD_NAME_BYTES, MAX_FORM_DEPTH,
    MAX_FORM_ENCODED_STREAM_BYTES, MAX_FORM_NODES, MAX_FORM_TEXT_BYTES,
    MAX_FORM_TOTAL_DECODED_BYTES, MAX_LOCK_FIELDS, MAX_SIG_REFERENCES,
};
use crate::conformance::is_signature_value_dictionary;
use crate::load_policy::decompressed_stream_with_limit_in_document;
use crate::rich_text::{
    decode_stream_text_bytes, extract_rich_text_plain_text, MAX_RICH_TEXT_BYTES,
};
use crate::types::{
    is_unread_base_stream, parse_default_appearance_bytes, pdf_string_to_text, PDF_REFERENCE_LIMIT,
};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

/// ISO 32000-1 inheritable field attributes (`/FT`, `/Ff`, `/V`, `/MaxLen`, `/Opt`, `/DA`, `/Q`,
/// actions). Non-inheritable entries (`/I`, `/TI`, `/RV`, `/CO`) stay on the terminal field dict.
#[derive(Clone, Default)]
pub(super) struct InheritedAttrs<'a> {
    pub(super) field_type: Option<&'a [u8]>,
    pub(super) field_flags: u32,
    pub(super) value: Option<(Option<ObjectId>, &'a Object)>,
    pub(super) max_len: Option<u32>,
    pub(super) options: Option<&'a Object>,
    pub(super) raw_da: Option<&'a [u8]>,
    pub(super) alignment: Option<TextAlignment>,
    pub(super) has_calculate: bool,
    pub(super) has_scripts: bool,
    pub(super) action_kind: Option<WidgetActionKind>,
}

pub(super) enum TextReadOutcome {
    Absent,
    Value(String),
    Unreadable,
}

/// Bounded text & stream reader enforcing per-stream and aggregate decoded RAM limits.
pub(super) struct StreamTextReader<'d, 'r> {
    doc: &'d Document,
    read_stream: &'r dyn Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<Cow<'d, Stream>>,
    cache: HashMap<(ObjectId, usize), Option<String>>,
    total_bytes: usize,
}

impl<'d, 'r> StreamTextReader<'d, 'r> {
    pub(super) fn new(
        doc: &'d Document,
        read_stream: &'r dyn Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<Cow<'d, Stream>>,
    ) -> Self {
        Self {
            doc,
            read_stream,
            cache: HashMap::new(),
            total_bytes: 0,
        }
    }

    fn charge(&mut self, n: usize) -> bool {
        let next = self.total_bytes.saturating_add(n);
        if next > MAX_FORM_TOTAL_DECODED_BYTES {
            return false;
        }
        self.total_bytes = next;
        true
    }

    pub(super) fn read_text(
        &mut self,
        entry: Option<(Option<ObjectId>, &'d Object)>,
        max_bytes: usize,
    ) -> TextReadOutcome {
        let Some((id, obj)) = entry else {
            return TextReadOutcome::Absent;
        };
        match obj {
            Object::Null => TextReadOutcome::Absent,
            Object::String(_, _) => read_str(obj, max_bytes)
                .filter(|t| self.charge(t.len()))
                .map_or(TextReadOutcome::Unreadable, TextReadOutcome::Value),
            Object::Stream(stream) => self
                .decode_stream(id, stream, max_bytes)
                .map_or(TextReadOutcome::Unreadable, TextReadOutcome::Value),
            _ => TextReadOutcome::Unreadable,
        }
    }

    fn decode_stream(&mut self, id: Option<ObjectId>, s: &'d Stream, max: usize) -> Option<String> {
        if s.content.len() > MAX_FORM_ENCODED_STREAM_BYTES {
            return None;
        }
        if let Some(oid) = id {
            if let Some(cached) = self.cache.get(&(oid, max)) {
                let len = cached.as_ref()?.len();
                return self
                    .charge(len)
                    .then(|| {
                        self.cache
                            .get(&(oid, max))
                            .and_then(Option::as_ref)
                            .cloned()
                    })
                    .flatten();
            }
        }
        let lim = max.min(MAX_FORM_TOTAL_DECODED_BYTES.saturating_sub(self.total_bytes));
        let decoded = (lim > 0)
            .then(|| {
                let loaded = match id {
                    Some(oid) => (self.read_stream)(oid, s, MAX_FORM_ENCODED_STREAM_BYTES).ok()?,
                    None => Cow::Borrowed(s),
                };
                if is_unread_base_stream(self.doc, &loaded)
                    || loaded.content.len() > MAX_FORM_ENCODED_STREAM_BYTES
                {
                    return None;
                }
                let raw =
                    decompressed_stream_with_limit_in_document(self.doc, &loaded, lim).ok()?;
                decode_stream_text_bytes(raw).filter(|t| t.len() <= max)
            })
            .flatten();
        if let Some(oid) = id {
            self.cache.insert((oid, max), decoded.clone());
        }
        decoded.filter(|t| self.charge(t.len()))
    }
}

// --- Bounded PDF object helpers ---

pub(super) fn resolve_with_id<'a>(
    doc: &'a Document,
    obj: &'a Object,
) -> Option<(Option<ObjectId>, &'a Object)> {
    let (mut cur, mut id) = (obj, None);
    for _ in 0..PDF_REFERENCE_LIMIT {
        let Ok(next) = cur.as_reference() else {
            return Some((id, cur));
        };
        id = Some(next);
        cur = doc.objects.get(&next)?;
    }
    None
}

pub(super) fn resolve_opt<'a>(doc: &'a Document, o: Option<&'a Object>) -> Option<&'a Object> {
    resolve_with_id(doc, o?).map(|(_, v)| v)
}

pub(super) fn dict_val<'a>(doc: &'a Document, d: &'a Dictionary, k: &[u8]) -> Option<&'a Object> {
    resolve_opt(doc, d.get(k).ok())
}

pub(super) fn dict_sub<'a>(
    doc: &'a Document,
    d: &'a Dictionary,
    k: &[u8],
) -> Option<&'a Dictionary> {
    dict_val(doc, d, k)?.as_dict().ok()
}

pub(super) fn dict_arr<'a>(doc: &'a Document, d: &'a Dictionary, k: &[u8]) -> Option<&'a [Object]> {
    dict_val(doc, d, k)?.as_array().ok().map(Vec::as_slice)
}

pub(super) fn dict_name<'a>(doc: &'a Document, d: &'a Dictionary, k: &[u8]) -> Option<&'a [u8]> {
    dict_val(doc, d, k)?.as_name().ok()
}

pub(super) fn dict_i64(doc: &Document, d: &Dictionary, k: &[u8]) -> Option<i64> {
    dict_val(doc, d, k)?.as_i64().ok()
}

pub(super) fn is_widget_dict(doc: &Document, d: &Dictionary) -> bool {
    dict_name(doc, d, b"Subtype") == Some(b"Widget")
}

pub(super) fn is_unnamed_widget_kid(doc: &Document, d: &Dictionary) -> bool {
    is_widget_dict(doc, d)
        && !read_dict_text(doc, d, b"T").is_some_and(|t| !t.is_empty())
        && !dict_arr(doc, d, b"Kids").is_some_and(|a| !a.is_empty())
}

pub(super) fn resolve_parent_id(doc: &Document, d: &Dictionary) -> Option<ObjectId> {
    let (Some(pid), Object::Dictionary(pd)) = resolve_with_id(doc, d.get(b"Parent").ok()?)? else {
        return None;
    };
    (!matches!(
        dict_name(doc, pd, b"Type"),
        Some(b"Page" | b"Pages" | b"Catalog")
    ))
    .then_some(pid)
}

pub(super) fn collect_ancestor_chain(
    doc: &Document,
    start: ObjectId,
) -> Vec<(ObjectId, &Dictionary)> {
    let (mut chain, mut seen, mut cur) = (Vec::new(), HashSet::from([start]), start);
    for _ in 0..MAX_FORM_DEPTH {
        let Some(pid) = doc
            .get_dictionary(cur)
            .ok()
            .and_then(|d| resolve_parent_id(doc, d))
        else {
            break;
        };
        let Ok(pd) = doc.get_dictionary(pid) else {
            break;
        };
        if !seen.insert(pid) {
            break;
        }
        chain.push((pid, pd));
        cur = pid;
    }
    chain.reverse();
    chain
}

pub(super) fn read_str(obj: &Object, max_bytes: usize) -> Option<String> {
    match obj {
        Object::String(b, _) if b.len() <= max_bytes => {
            pdf_string_to_text(obj).filter(|t| t.len() <= max_bytes)
        }
        _ => None,
    }
}

pub(super) fn read_dict_text(doc: &Document, d: &Dictionary, k: &[u8]) -> Option<String> {
    read_str(dict_val(doc, d, k)?, MAX_FIELD_NAME_BYTES)
}

pub(super) fn parse_da(bytes: &[u8]) -> Option<FormDefaultAppearance> {
    if bytes.len() > MAX_DEFAULT_APPEARANCE_BYTES {
        return None;
    }
    let da = parse_default_appearance_bytes(bytes).map(|p| p.da);
    Some(FormDefaultAppearance {
        raw: String::from_utf8_lossy(bytes).into_owned(),
        font_name: da
            .as_ref()
            .and_then(|p| p.font.as_deref())
            .map(encode_pdf_name_lossless),
        font_size: da.as_ref().and_then(|p| p.size),
        fill_color: da.and_then(|p| p.fill),
    })
}

pub(super) fn read_da_bytes<'a>(doc: &'a Document, d: &'a Dictionary) -> Option<&'a [u8]> {
    dict_val(doc, d, b"DA")?
        .as_str()
        .ok()
        .filter(|b| b.len() <= MAX_DEFAULT_APPEARANCE_BYTES)
}

/// First sorted non-`"Off"` stream key in `/AP /N`, ignoring non-stream entries.
pub(super) fn read_ap_on_state(doc: &Document, d: &Dictionary) -> Option<String> {
    dict_sub(doc, dict_sub(doc, d, b"AP")?, b"N")?
        .iter()
        .filter(|(k, v)| {
            k.len() <= MAX_FIELD_NAME_BYTES
                && k.as_slice() != b"Off"
                && matches!(resolve_opt(doc, Some(v)), Some(Object::Stream(_)))
        })
        .map(|(k, _)| encode_pdf_name_lossless(k))
        .min()
}

// --- Scripts & actions (never executed) ---

pub(super) fn detect_document_scripts(doc: &Document, cat: &Dictionary) -> bool {
    dict_sub(doc, cat, b"OpenAction").is_some_and(|a| inspect_action_chain(doc, a).1)
        || aa_has_scripts(doc, cat)
        || dict_sub(doc, cat, b"Names")
            .and_then(|n| dict_sub(doc, n, b"JavaScript"))
            .is_some_and(|t| name_tree_non_empty(doc, t))
}

pub(super) fn aa_has_scripts(doc: &Document, d: &Dictionary) -> bool {
    dict_sub(doc, d, b"AA").is_some_and(|aa| {
        aa.iter()
            .filter_map(|(_, v)| resolve_opt(doc, Some(v))?.as_dict().ok())
            .any(|a| inspect_action_chain(doc, a).1)
    })
}

fn name_tree_non_empty(doc: &Document, root: &Dictionary) -> bool {
    let (mut stack, mut seen, mut n) = (vec![root], HashSet::new(), 0usize);
    while let Some(node) = stack.pop() {
        n += 1;
        if n > MAX_FORM_NODES || dict_arr(doc, node, b"Names").is_some_and(|a| !a.is_empty()) {
            return true;
        }
        for kid in dict_arr(doc, node, b"Kids").unwrap_or(&[]) {
            if stack.len() >= MAX_FORM_NODES {
                return true;
            }
            if let Some((id, Object::Dictionary(d))) = resolve_with_id(doc, kid) {
                if id.is_none_or(|id| seen.insert(id)) {
                    stack.push(d);
                }
            }
        }
    }
    false
}

/// Returns `(has_calculate, has_scripts, action_kind)` for a field or widget dict.
pub(super) fn read_actions(
    doc: &Document,
    d: &Dictionary,
) -> (bool, bool, Option<WidgetActionKind>) {
    let (mut calc, mut scripts, mut kind) = (false, false, None);
    if let Some(act) = dict_sub(doc, d, b"A") {
        let (k, s) = inspect_action_chain(doc, act);
        kind = k;
        scripts |= s;
    }
    if let Some(aa) = dict_sub(doc, d, b"AA") {
        for (k, v) in aa.iter() {
            if resolve_opt(doc, Some(v)).is_some_and(|o| o.as_dict().is_ok()) {
                calc |= k.as_slice() == b"C";
                scripts = true;
            }
        }
    }
    (calc, scripts, kind)
}

fn inspect_action_chain(doc: &Document, start: &Dictionary) -> (Option<WidgetActionKind>, bool) {
    let head = dict_name(doc, start, b"S").map(|n| match n {
        b"JavaScript" => WidgetActionKind::JavaScript,
        b"SubmitForm" => WidgetActionKind::SubmitForm,
        b"ResetForm" => WidgetActionKind::ResetForm,
        b"ImportData" => WidgetActionKind::ImportData,
        other => WidgetActionKind::Other(encode_pdf_name_lossless(other)),
    });
    let (mut stack, mut seen, mut steps) = (vec![start], HashSet::new(), 0usize);
    while let Some(act) = stack.pop() {
        steps += 1;
        if steps > MAX_ACTION_CHAIN
            || act.has(b"JS")
            || matches!(
                dict_name(doc, act, b"S"),
                Some(b"JavaScript" | b"SubmitForm" | b"ResetForm" | b"ImportData")
            )
        {
            return (head, true);
        }
        let Ok(raw) = act.get(b"Next") else {
            continue;
        };
        let items: &[Object] = match resolve_opt(doc, Some(raw)) {
            Some(Object::Array(a)) => a.as_slice(),
            Some(_) => std::slice::from_ref(raw),
            None => continue,
        };
        for item in items {
            if stack.len() >= MAX_ACTION_CHAIN * 4 {
                return (head, true);
            }
            if let Some((id, Object::Dictionary(d))) = resolve_with_id(doc, item) {
                if id.is_none_or(|id| seen.insert(id)) {
                    stack.push(d);
                }
            }
        }
    }
    (head, false)
}

// --- Signatures, /Perms (/DocMDP, /UR3, /UR), FieldMDP, and /Lock ---

pub(super) fn read_perms_signatures(
    doc: &Document,
    cat: &Dictionary,
) -> (Option<DocMdpPermission>, bool, Vec<SignatureLock>) {
    let Some(perms) = dict_sub(doc, cat, b"Perms") else {
        return (None, false, Vec::new());
    };
    let mut signed = [b"UR3".as_slice(), b"UR".as_slice()]
        .into_iter()
        .any(|k| dict_sub(doc, perms, k).is_some_and(|d| is_signature_value_dictionary(doc, d)));
    match dict_sub(doc, perms, b"DocMDP").filter(|d| is_signature_value_dictionary(doc, d)) {
        Some(sig) => {
            signed = true;
            let (mdp, locks) = read_sig_refs(doc, sig, true);
            (mdp, signed, locks)
        }
        None => (None, signed, Vec::new()),
    }
}

fn read_sig_refs(
    doc: &Document,
    sig: &Dictionary,
    want_doc_mdp: bool,
) -> (Option<DocMdpPermission>, Vec<SignatureLock>) {
    let Some(refs) = dict_arr(doc, sig, b"Reference") else {
        return (None, Vec::new());
    };
    if refs.len() > MAX_SIG_REFERENCES {
        return (
            want_doc_mdp.then_some(DocMdpPermission::NoChanges),
            vec![SignatureLock::all()],
        );
    }
    let (mut doc_mdp, mut locks) = (None, Vec::new());
    for rd in refs
        .iter()
        .filter_map(|it| resolve_opt(doc, Some(it))?.as_dict().ok())
    {
        let tp = dict_sub(doc, rd, b"TransformParams");
        match dict_name(doc, rd, b"TransformMethod") {
            Some(b"DocMDP") if want_doc_mdp && doc_mdp.is_none() => {
                doc_mdp = Some(match tp.and_then(|d| dict_val(doc, d, b"P")) {
                    None | Some(Object::Null | Object::Integer(2)) => {
                        DocMdpPermission::FormFillAndSign
                    }
                    Some(Object::Integer(1)) => DocMdpPermission::NoChanges,
                    Some(Object::Integer(3)) => DocMdpPermission::FormFillSignAndAnnotate,
                    Some(Object::Integer(v)) => DocMdpPermission::Unknown(*v),
                    Some(_) => DocMdpPermission::Unknown(-1),
                });
            }
            Some(b"FieldMDP") => {
                locks.push(
                    tp.and_then(|d| read_lock_dict(doc, d))
                        .unwrap_or_else(SignatureLock::all),
                );
            }
            _ => {}
        }
    }
    (doc_mdp, locks)
}

fn read_lock_dict(doc: &Document, d: &Dictionary) -> Option<SignatureLock> {
    if dict_val(doc, d, b"P").is_some_and(|p| !matches!(p, Object::Null | Object::Integer(2 | 3))) {
        return Some(SignatureLock::all());
    }
    let act = dict_val(doc, d, b"Action")?;
    if matches!(act, Object::Null) {
        return None;
    }
    let action = match act.as_name().ok() {
        Some(b"All") => return Some(SignatureLock::all()),
        Some(b"Include") => SignatureLockAction::Include,
        Some(b"Exclude") => SignatureLockAction::Exclude,
        _ => return Some(SignatureLock::all()),
    };
    let fields = match dict_val(doc, d, b"Fields") {
        None | Some(Object::Null) => Vec::new(),
        Some(Object::Array(a)) if a.len() <= MAX_LOCK_FIELDS => {
            let Some(f) = a
                .iter()
                .map(|it| read_str(resolve_opt(doc, Some(it))?, MAX_FIELD_NAME_BYTES))
                .collect::<Option<Vec<_>>>()
            else {
                return Some(SignatureLock::all());
            };
            f
        }
        Some(_) => return Some(SignatureLock::all()),
    };
    Some(SignatureLock { action, fields })
}

pub(super) fn decode_signature_field(
    doc: &Document,
    field_dict: &Dictionary,
    attrs: &InheritedAttrs<'_>,
) -> (SignatureFieldData, Vec<SignatureLock>) {
    let sig = attrs.value.and_then(|(_, v)| v.as_dict().ok());
    let signed = sig.is_some_and(|d| is_signature_value_dictionary(doc, d));
    let mut locks = sig
        .map(|d| read_sig_refs(doc, d, false).1)
        .unwrap_or_default();
    if let Some(lock) = dict_sub(doc, field_dict, b"Lock").and_then(|l| read_lock_dict(doc, l)) {
        locks.push(lock);
    }
    let data = SignatureFieldData {
        signed,
        signer_name: sig.and_then(|d| read_dict_text(doc, d, b"Name")),
        signing_time: sig.and_then(|d| read_dict_text(doc, d, b"M")),
        reason: sig.and_then(|d| read_dict_text(doc, d, b"Reason")),
        location: sig.and_then(|d| read_dict_text(doc, d, b"Location")),
    };
    (data, locks)
}

// --- Fail-closed field-kind decoders ---

fn cannot_fill(
    raw_type: &str,
    reason: CannotFillReason,
    name: &str,
    diags: &mut Vec<FormDiagnostic>,
) -> FormFieldKind {
    diags.push(match reason {
        CannotFillReason::AmbiguousState => FormDiagnostic::AmbiguousWidgetState {
            field_name: name.into(),
        },
        _ => FormDiagnostic::UnreadableFieldValue {
            field_name: name.into(),
        },
    });
    FormFieldKind::CannotFill {
        raw_field_type: Some(raw_type.into()),
        reason,
    }
}

pub(super) fn decode_text_field<'d>(
    doc: &'d Document,
    field_dict: &'d Dictionary,
    name: &str,
    attrs: &InheritedAttrs<'d>,
    streams: &mut StreamTextReader<'d, '_>,
    diags: &mut Vec<FormDiagnostic>,
) -> FormFieldKind {
    if (attrs.field_flags & FF_FILE_SELECT) != 0 {
        return FormFieldKind::CannotFill {
            raw_field_type: Some("Tx".into()),
            reason: CannotFillReason::FileSelect,
        };
    }
    let rv = field_dict
        .get(b"RV")
        .ok()
        .map(|raw| resolve_with_id(doc, raw).unwrap_or((None, raw)))
        .filter(|(_, o)| !matches!(o, Object::Null));
    let mut value = match streams.read_text(attrs.value, MAX_FORM_TEXT_BYTES) {
        TextReadOutcome::Absent => String::new(),
        TextReadOutcome::Value(t) => t,
        TextReadOutcome::Unreadable => {
            return cannot_fill("Tx", CannotFillReason::UnreadableValue, name, diags);
        }
    };
    if value.is_empty() && rv.is_some() {
        let TextReadOutcome::Value(xml) = streams.read_text(rv, MAX_RICH_TEXT_BYTES) else {
            return cannot_fill("Tx", CannotFillReason::UnreadableValue, name, diags);
        };
        let Some(plain) = extract_rich_text_plain_text(&xml) else {
            return cannot_fill("Tx", CannotFillReason::UnreadableValue, name, diags);
        };
        value = plain;
    }
    let (ml, pw) = (
        (attrs.field_flags & FF_MULTILINE) != 0,
        (attrs.field_flags & FF_PASSWORD) != 0,
    );
    FormFieldKind::Text(TextFieldData {
        value,
        has_rich_text_value: rv.is_some(),
        max_len: attrs.max_len,
        multiline: ml,
        password: pw,
        comb: (attrs.field_flags & FF_COMB) != 0
            && attrs.max_len.is_some_and(|n| n > 0)
            && !ml
            && !pw,
        rich_text: (attrs.field_flags & FF_RICH_TEXT) != 0,
    })
}

pub(super) fn decode_button_field(
    doc: &Document,
    name: &str,
    attrs: &InheritedAttrs<'_>,
    push_caption: Option<String>,
    action_kind: Option<WidgetActionKind>,
    widgets: &mut [FormWidget],
    diags: &mut Vec<FormDiagnostic>,
) -> FormFieldKind {
    if (attrs.field_flags & FF_PUSHBUTTON) != 0 {
        return FormFieldKind::PushButton {
            caption: push_caption,
            action_kind,
        };
    }
    let opts: Vec<Option<String>> = match attrs.options.filter(|o| !matches!(o, Object::Null)) {
        None => Vec::new(),
        Some(Object::Array(a)) if a.len() <= MAX_BUTTON_OPTIONS => a
            .iter()
            .map(|it| read_str(resolve_opt(doc, Some(it))?, MAX_FIELD_NAME_BYTES))
            .collect(),
        Some(Object::Array(_)) => {
            return cannot_fill("Btn", CannotFillReason::TruncatedOptions, name, diags);
        }
        Some(_) => return cannot_fill("Btn", CannotFillReason::UnreadableValue, name, diags),
    };
    let val = match attrs.value.map(|(_, o)| o) {
        None | Some(Object::Null) => None,
        Some(Object::Name(b)) if b.len() <= MAX_FIELD_NAME_BYTES => {
            Some(encode_pdf_name_lossless(b))
        }
        Some(o @ Object::String(_, _)) => match read_str(o, MAX_FIELD_NAME_BYTES) {
            Some(s) => Some(s),
            None => return cannot_fill("Btn", CannotFillReason::UnreadableValue, name, diags),
        },
        Some(_) => return cannot_fill("Btn", CannotFillReason::UnreadableValue, name, diags),
    };

    for (i, w) in widgets.iter_mut().enumerate() {
        if let Some(Some(opt)) = opts.get(w.kid_index.unwrap_or(i)) {
            w.export_value = Some(opt.clone());
        } else if w.export_value.is_none() {
            w.export_value = w.appearance_state.clone().filter(|s| s != "Off");
        }
    }

    if (attrs.field_flags & FF_RADIO) != 0 {
        let unison = (attrs.field_flags & FF_RADIOS_IN_UNISON) != 0;
        if let Err(reason) = resolve_radio(widgets, val.as_deref(), &opts, unison) {
            return cannot_fill("Btn", reason, name, diags);
        }
        let sel = widgets.iter().position(|w| w.is_selected);
        let selected_value = sel.and_then(|i| {
            widgets[i]
                .export_value
                .clone()
                .or_else(|| widgets[i].on_state.clone())
                .or_else(|| val.clone())
        });
        return FormFieldKind::RadioGroup(RadioGroupData {
            selected_widget_index: sel,
            selected_value,
            no_toggle_to_off: (attrs.field_flags & FF_NO_TOGGLE_TO_OFF) != 0,
            radios_in_unison: unison,
        });
    }

    // Check box
    let primary = opts
        .iter()
        .find_map(Clone::clone)
        .or_else(|| {
            widgets
                .iter()
                .find_map(|w| w.export_value.clone().or_else(|| w.on_state.clone()))
        })
        .unwrap_or_else(|| "Yes".into());
    widgets.iter_mut().for_each(|w| {
        w.export_value.get_or_insert_with(|| primary.clone());
    });
    match val.as_deref() {
        Some("Off" | "") => {}
        Some(v)
            if widgets.iter().any(|w| {
                w.export_value.as_deref() == Some(v) || w.on_state.as_deref() == Some(v)
            }) =>
        {
            for w in widgets.iter_mut() {
                w.is_selected =
                    w.export_value.as_deref() == Some(v) || w.on_state.as_deref() == Some(v);
            }
        }
        Some(v)
            if !opts.is_empty()
                && v.parse::<usize>().ok().is_some_and(|k| {
                    k < opts.len() || widgets.iter().any(|w| w.kid_index == Some(k))
                }) =>
        {
            let kt = v.parse::<usize>().unwrap();
            let target_opt = opts.get(kt).and_then(Option::as_deref);
            for (i, w) in widgets.iter_mut().enumerate() {
                let k = w.kid_index.unwrap_or(i);
                w.is_selected = target_opt.map_or(k == kt, |o| {
                    opts.get(k).and_then(Option::as_deref) == Some(o)
                });
            }
        }
        _ => widgets.iter_mut().for_each(|w| {
            w.is_selected = w.appearance_state.as_deref().is_some_and(|s| s != "Off")
        }),
    }
    let checked = if widgets.is_empty() {
        val.as_deref() == Some(primary.as_str())
    } else {
        widgets.iter().any(|w| w.is_selected)
    };
    let value = if checked {
        widgets
            .iter()
            .find(|w| w.is_selected)
            .and_then(|w| w.export_value.clone().or_else(|| w.on_state.clone()))
            .or(val)
            .unwrap_or_else(|| primary.clone())
    } else {
        "Off".into()
    };
    FormFieldKind::CheckBox(CheckBoxData {
        checked,
        value,
        export_value: primary,
    })
}

fn opt_at<'a>(w: &[FormWidget], opts: &'a [Option<String>], i: usize) -> Option<&'a str> {
    opts.get(w[i].kid_index.unwrap_or(i))
        .and_then(Option::as_deref)
}

fn select_radio(w: &mut [FormWidget], opts: &[Option<String>], target: usize, unison: bool) {
    if unison {
        if let Some(t) = opt_at(w, opts, target) {
            for (i, widget) in w.iter_mut().enumerate() {
                widget.is_selected = opts
                    .get(widget.kid_index.unwrap_or(i))
                    .and_then(Option::as_deref)
                    == Some(t);
            }
            return;
        }
        if opts.is_empty() {
            if let Some(st) = w[target].on_state.clone() {
                w.iter_mut()
                    .for_each(|x| x.is_selected = x.on_state.as_deref() == Some(st.as_str()));
                return;
            }
        }
    }
    w[target].is_selected = true;
}

fn pick_radio(
    w: &mut [FormWidget],
    opts: &[Option<String>],
    cands: &[usize],
    as_hits: &[usize],
    unison: bool,
) -> Result<(), CannotFillReason> {
    if cands.len() == 1 {
        select_radio(w, opts, cands[0], unison);
        return Ok(());
    }
    if unison
        && (opts.is_empty()
            || opt_at(w, opts, cands[0])
                .is_some_and(|f| cands.iter().all(|&i| opt_at(w, opts, i) == Some(f))))
    {
        cands.iter().for_each(|&i| w[i].is_selected = true);
        return Ok(());
    }
    let narrow: Vec<_> = cands
        .iter()
        .copied()
        .filter(|i| as_hits.contains(i))
        .collect();
    if narrow.len() == 1 {
        select_radio(w, opts, narrow[0], unison);
        Ok(())
    } else {
        Err(CannotFillReason::AmbiguousState)
    }
}

fn resolve_radio(
    w: &mut [FormWidget],
    val: Option<&str>,
    opts: &[Option<String>],
    unison: bool,
) -> Result<(), CannotFillReason> {
    let as_hits: Vec<_> = w
        .iter()
        .enumerate()
        .filter(|(_, x)| x.appearance_state.as_deref().is_some_and(|s| s != "Off"))
        .map(|(i, _)| i)
        .collect();
    let from_as = |w: &mut [FormWidget]| match as_hits.len() {
        0 => Ok(()),
        1 => {
            select_radio(w, opts, as_hits[0], unison);
            Ok(())
        }
        _ if unison => {
            as_hits.iter().for_each(|&i| w[i].is_selected = true);
            Ok(())
        }
        _ => Err(CannotFillReason::AmbiguousState),
    };
    let Some(v) = val else {
        return from_as(w);
    };
    if matches!(v, "Off" | "") {
        return Ok(());
    }
    let st_hits: Vec<_> = w
        .iter()
        .enumerate()
        .filter(|(_, x)| x.on_state.as_deref() == Some(v))
        .map(|(i, _)| i)
        .collect();
    let ex_hits: Vec<_> = w
        .iter()
        .enumerate()
        .filter(|(_, x)| x.export_value.as_deref() == Some(v))
        .map(|(i, _)| i)
        .collect();
    let idx_hit = (!opts.is_empty())
        .then(|| v.parse::<usize>().ok())
        .flatten()
        .and_then(|k| {
            w.iter()
                .enumerate()
                .position(|(i, x)| x.kid_index.unwrap_or(i) == k)
        });
    let (primary, agree) = if !st_hits.is_empty() {
        (&st_hits, ex_hits == st_hits)
    } else if !ex_hits.is_empty() {
        (&ex_hits, false)
    } else if let Some(k) = idx_hit {
        select_radio(w, opts, k, unison);
        return Ok(());
    } else {
        return from_as(w);
    };
    if let Some(k) = idx_hit.filter(|&k| primary.as_slice() != [k]) {
        let (as_p, as_k) = (
            primary.iter().any(|i| as_hits.contains(i)),
            as_hits.contains(&k),
        );
        if as_k && !as_p {
            select_radio(w, opts, k, unison);
            return Ok(());
        } else if as_p && !as_k {
            let narrow: Vec<_> = primary
                .iter()
                .copied()
                .filter(|i| as_hits.contains(i))
                .collect();
            return pick_radio(w, opts, &narrow, &as_hits, unison);
        } else if !agree {
            return Err(CannotFillReason::AmbiguousState);
        }
    }
    pick_radio(w, opts, primary, &as_hits, unison)
}

pub(super) fn decode_choice_field(
    doc: &Document,
    d: &Dictionary,
    name: &str,
    attrs: &InheritedAttrs<'_>,
    diags: &mut Vec<FormDiagnostic>,
) -> FormFieldKind {
    let combo = (attrs.field_flags & FF_COMBO) != 0;
    let editable = combo && (attrs.field_flags & FF_EDIT) != 0;
    let multi = !combo && (attrs.field_flags & FF_MULTI_SELECT) != 0;
    let options = match read_choice_opts(doc, attrs.options) {
        Ok(o) => o,
        Err(r) => return cannot_fill("Ch", r, name, diags),
    };
    let raw_vals = match attrs.value.map(|(_, o)| o) {
        None | Some(Object::Null) => None,
        Some(s @ Object::String(_, _)) => match read_str(s, MAX_FIELD_NAME_BYTES) {
            Some(v) => Some(vec![v]),
            None => return cannot_fill("Ch", CannotFillReason::UnreadableValue, name, diags),
        },
        Some(Object::Array(a)) if a.len() <= MAX_CHOICE_OPTIONS => {
            let Some(vs) = a
                .iter()
                .map(|it| read_str(resolve_opt(doc, Some(it))?, MAX_FIELD_NAME_BYTES))
                .collect::<Option<Vec<_>>>()
            else {
                return cannot_fill("Ch", CannotFillReason::UnreadableValue, name, diags);
            };
            Some(vs)
        }
        Some(_) => return cannot_fill("Ch", CannotFillReason::UnreadableValue, name, diags),
    };
    let mut seen_i = HashSet::new();
    let raw_i: Vec<usize> = dict_arr(doc, d, b"I")
        .unwrap_or(&[])
        .iter()
        .take(MAX_CHOICE_OPTIONS)
        .filter_map(|it| match resolve_opt(doc, Some(it)) {
            Some(Object::Integer(i)) => usize::try_from(*i)
                .ok()
                .filter(|&x| x < options.len() && seen_i.insert(x)),
            _ => None,
        })
        .collect();
    let (mut by_exp, mut by_disp) = (HashMap::new(), HashMap::new());
    for (i, o) in options.iter().enumerate() {
        by_exp.entry(o.export_value.as_str()).or_insert(i);
        by_disp.entry(o.display_value.as_str()).or_insert(i);
    }
    let find = |v: &str| by_exp.get(v).or_else(|| by_disp.get(v)).copied();
    let (selected_indices, selected_values) = match raw_vals {
        None if raw_i.is_empty() => (Vec::new(), Vec::new()),
        None if multi => (
            raw_i.clone(),
            raw_i
                .iter()
                .map(|&i| options[i].export_value.clone())
                .collect(),
        ),
        None => (vec![raw_i[0]], vec![options[raw_i[0]].export_value.clone()]),
        Some(vs) if vs.is_empty() => (Vec::new(), Vec::new()),
        Some(vs) if !multi => {
            let v = &vs[0];
            match raw_i
                .first()
                .copied()
                .filter(|&i| options[i].export_value == *v || options[i].display_value == *v)
                .or_else(|| find(v))
            {
                Some(i) => (vec![i], vec![options[i].export_value.clone()]),
                None => (Vec::new(), vec![v.clone()]),
            }
        }
        Some(vs) if !raw_i.is_empty() && indices_match_multiset(&options, &raw_i, &vs) => (
            raw_i.clone(),
            raw_i
                .iter()
                .map(|&i| options[i].export_value.clone())
                .collect(),
        ),
        Some(vs) => {
            let mut seen = HashSet::new();
            (
                vs.iter()
                    .filter_map(|v| find(v).filter(|&i| seen.insert(i)))
                    .collect(),
                vs,
            )
        }
    };
    FormFieldKind::Choice(ChoiceFieldData {
        combo,
        editable,
        multi_select: multi,
        options,
        selected_indices,
        selected_values,
        top_index: dict_i64(doc, d, b"TI").and_then(|v| u32::try_from(v).ok()),
    })
}

fn indices_match_multiset(opts: &[ChoiceOption], idxs: &[usize], vals: &[String]) -> bool {
    if idxs.len() != vals.len() {
        return false;
    }
    let mut counts: HashMap<&str, usize> = HashMap::with_capacity(vals.len());
    vals.iter()
        .for_each(|v| *counts.entry(v.as_str()).or_insert(0) += 1);
    for &i in idxs {
        let o = &opts[i];
        if let Some(c) = counts.get_mut(o.export_value.as_str()).filter(|c| **c > 0) {
            *c -= 1;
        } else if let Some(c) = counts.get_mut(o.display_value.as_str()).filter(|c| **c > 0) {
            *c -= 1;
        } else {
            return false;
        }
    }
    counts.values().all(|&c| c == 0)
}

fn read_choice_opts(
    doc: &Document,
    opt: Option<&Object>,
) -> Result<Vec<ChoiceOption>, CannotFillReason> {
    let Some(obj) = opt.filter(|o| !matches!(o, Object::Null)) else {
        return Ok(Vec::new());
    };
    let Object::Array(items) = obj else {
        return Err(CannotFillReason::UnreadableValue);
    };
    if items.len() > MAX_CHOICE_OPTIONS {
        return Err(CannotFillReason::TruncatedOptions);
    }
    let str_at = |o: Option<&Object>| {
        resolve_opt(doc, o)
            .and_then(|v| read_str(v, MAX_FIELD_NAME_BYTES))
            .ok_or(CannotFillReason::UnreadableValue)
    };
    items
        .iter()
        .map(|it| match resolve_opt(doc, Some(it)) {
            Some(s @ Object::String(_, _)) => {
                let t =
                    read_str(s, MAX_FIELD_NAME_BYTES).ok_or(CannotFillReason::UnreadableValue)?;
                Ok(ChoiceOption {
                    export_value: t.clone(),
                    display_value: t,
                })
            }
            Some(Object::Array(p)) if p.len() == 2 => Ok(ChoiceOption {
                export_value: str_at(p.first())?,
                display_value: str_at(p.get(1))?,
            }),
            _ => Err(CannotFillReason::UnreadableValue),
        })
        .collect()
}
