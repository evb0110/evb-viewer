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

// Charge each expanded reference, including empty entries. An array of
// references can be much larger in the returned model than in the PDF.
pub(super) struct ReadBudget(pub(super) usize);

impl ReadBudget {
    pub(super) fn charge(&mut self, bytes: usize) -> bool {
        match self.0.checked_sub(bytes.max(64)) {
            Some(left) => {
                self.0 = left;
                true
            }
            None => {
                self.0 = 0;
                false
            }
        }
    }

    pub(super) fn text(&mut self, obj: &Object) -> Option<String> {
        let bytes = obj.as_str().ok()?;
        if !self.charge(bytes.len()) {
            return None;
        }
        read_str(obj, MAX_FIELD_NAME_BYTES)
    }
}

type StreamLoader<'d, 'r> =
    dyn Fn(ObjectId, &'d Stream, usize) -> lopdf::Result<Cow<'d, Stream>> + 'r;

/// Bounded text & stream reader enforcing per-stream and aggregate decoded RAM limits.
pub(super) struct StreamTextReader<'d, 'r> {
    doc: &'d Document,
    read_stream: &'r StreamLoader<'d, 'r>,
    cache: HashMap<(ObjectId, usize), Option<String>>,
    remaining: ReadBudget,
}

impl<'d, 'r> StreamTextReader<'d, 'r> {
    pub(super) fn new(doc: &'d Document, read_stream: &'r StreamLoader<'d, 'r>) -> Self {
        Self {
            doc,
            read_stream,
            cache: HashMap::new(),
            remaining: ReadBudget(MAX_FORM_TOTAL_DECODED_BYTES),
        }
    }

    fn read_text(
        &mut self,
        entry: Option<(Option<ObjectId>, &'d Object)>,
        max_bytes: usize,
    ) -> Option<String> {
        match entry {
            None | Some((_, Object::Null)) => Some(String::new()),
            Some((_, obj @ Object::String(_, _))) => read_str(obj, max_bytes.min(self.remaining.0))
                .filter(|t| self.remaining.charge(t.len())),
            Some((id, Object::Stream(stream))) => self.decode_stream(id, stream, max_bytes),
            _ => None,
        }
    }

    fn decode_stream(&mut self, id: Option<ObjectId>, s: &'d Stream, max: usize) -> Option<String> {
        if s.content.len() > MAX_FORM_ENCODED_STREAM_BYTES || self.remaining.0 == 0 {
            return None;
        }
        if let Some(oid) = id {
            if let Some(cached) = self.cache.get(&(oid, max)) {
                let text = cached.as_ref()?;
                return self.remaining.charge(text.len()).then(|| text.clone());
            }
        }
        let lim = max.min(self.remaining.0);
        let loaded = match id {
            Some(oid) => (self.read_stream)(oid, s, MAX_FORM_ENCODED_STREAM_BYTES).ok(),
            None => Some(Cow::Borrowed(s)),
        };
        let decoded = loaded
            .filter(|stream| {
                !is_unread_base_stream(self.doc, stream)
                    && stream.content.len() <= MAX_FORM_ENCODED_STREAM_BYTES
            })
            .and_then(|stream| value_bytes(self.doc, &stream, lim))
            .and_then(decode_stream_text_bytes)
            .filter(|text| text.len() <= lim);
        if let Some(oid) = id {
            self.cache.insert((oid, max), decoded.clone());
        }
        decoded.filter(|t| self.remaining.charge(t.len()))
    }
}

// The display decoder tolerates partial output after a corrupt Flate or
// LZW stream. A field value must be complete. Only admit plain bytes and a
// single verified Flate stream, resolving indirect filters and parameters.
fn value_bytes(doc: &Document, stream: &Stream, limit: usize) -> Option<Vec<u8>> {
    let filter = match stream.dict.get(b"Filter") {
        Err(_) => &Object::Null,
        Ok(raw) => resolve_opt(doc, Some(raw))?,
    };
    let name = match filter {
        Object::Null => return (stream.content.len() <= limit).then(|| stream.content.clone()),
        Object::Array(items) if items.len() == 1 => {
            resolve_opt(doc, items.first())?.as_name().ok()?
        }
        other => other.as_name().ok()?,
    };
    if name != b"FlateDecode" || stream.content.is_empty() {
        return None;
    }
    let mut bytes = vec![0; limit];
    let mut out = bytes.as_mut_slice();
    crate::structure::inflate(&stream.content, &mut out).ok()?;
    let len = limit - out.len();
    if stream.dict.has(b"DecodeParms") {
        return decompressed_stream_with_limit_in_document(doc, stream, limit).ok();
    }
    bytes.truncate(len);
    bytes.shrink_to_fit();
    Some(bytes)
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
        && read_dict_text(doc, d, b"T").is_none_or(|t| t.is_empty())
        && dict_arr(doc, d, b"Kids").is_none_or(|a| a.is_empty())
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
    let states = dict_sub(doc, dict_sub(doc, d, b"AP")?, b"N")?;
    if states.len() > 256 {
        return None;
    }
    states
        .iter()
        .filter(|(k, v)| {
            k.len() <= 256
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
        aa.len() > MAX_ACTION_CHAIN
            || aa
                .iter()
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
            n += 1;
            if n > MAX_FORM_NODES {
                return true;
            }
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
        scripts |= aa.len() > MAX_ACTION_CHAIN;
        for (k, v) in aa.iter().take(MAX_ACTION_CHAIN) {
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
        _ => WidgetActionKind::Other,
    });
    let (mut stack, mut seen, mut steps) = (vec![start], HashSet::new(), 1usize);
    while let Some(act) = stack.pop() {
        if act.has(b"JS")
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
            steps += 1;
            if steps > MAX_ACTION_CHAIN {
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
    budget: &mut ReadBudget,
) -> (Option<DocMdpPermission>, bool, Vec<SignatureLock>) {
    let Some(perms) = dict_sub(doc, cat, b"Perms") else {
        return (None, false, Vec::new());
    };
    let signed = [b"UR3".as_slice(), b"UR".as_slice()]
        .into_iter()
        .any(|k| dict_sub(doc, perms, k).is_some_and(|d| is_signature_value_dictionary(doc, d)));
    match dict_sub(doc, perms, b"DocMDP").filter(|d| is_signature_value_dictionary(doc, d)) {
        Some(sig) => {
            let (mdp, locks) = read_sig_refs(doc, sig, true, budget);
            (mdp, true, locks)
        }
        None => (None, signed, Vec::new()),
    }
}

fn read_sig_refs(
    doc: &Document,
    sig: &Dictionary,
    want_doc_mdp: bool,
    budget: &mut ReadBudget,
) -> (Option<DocMdpPermission>, Vec<SignatureLock>) {
    let Some(refs) = dict_arr(doc, sig, b"Reference") else {
        let locks = if sig.has(b"Reference") {
            vec![SignatureLock::all()]
        } else {
            Vec::new()
        };
        return (None, locks);
    };
    if refs.len() > MAX_SIG_REFERENCES {
        return (
            want_doc_mdp.then_some(DocMdpPermission::NoChanges),
            vec![SignatureLock::all()],
        );
    }
    let (mut doc_mdp, mut locks) = (None, Vec::new());
    for item in refs {
        let Some(Object::Dictionary(rd)) = resolve_opt(doc, Some(item)) else {
            locks.push(SignatureLock::all());
            break;
        };
        let tp = dict_sub(doc, rd, b"TransformParams");
        match dict_name(doc, rd, b"TransformMethod") {
            Some(b"DocMDP") if want_doc_mdp => {
                doc_mdp = Some(match tp.and_then(|d| dict_val(doc, d, b"P")) {
                    _ if doc_mdp.is_some() => DocMdpPermission::NoChanges,
                    None if tp.is_some_and(|d| d.has(b"P"))
                        || (tp.is_none() && rd.has(b"TransformParams")) =>
                    {
                        DocMdpPermission::Unknown(-1)
                    }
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
                    tp.map(|d| read_lock_dict(doc, d, budget))
                        .unwrap_or_else(SignatureLock::all),
                );
            }
            None => locks.push(SignatureLock::all()),
            _ => {}
        }
    }
    (doc_mdp, locks)
}

fn read_lock_dict(doc: &Document, d: &Dictionary, budget: &mut ReadBudget) -> SignatureLock {
    if d.has(b"P")
        && !matches!(
            dict_val(doc, d, b"P"),
            Some(Object::Null | Object::Integer(2 | 3))
        )
    {
        return SignatureLock::all();
    }
    let action = match dict_name(doc, d, b"Action") {
        Some(b"Include") => SignatureLockAction::Include,
        Some(b"Exclude") => SignatureLockAction::Exclude,
        _ => return SignatureLock::all(),
    };
    let fields = match dict_val(doc, d, b"Fields") {
        Some(Object::Array(a)) if a.len() <= MAX_LOCK_FIELDS => {
            let Some(f) = a
                .iter()
                .map(|it| budget.text(resolve_opt(doc, Some(it))?))
                .collect::<Option<Vec<_>>>()
            else {
                return SignatureLock::all();
            };
            f
        }
        _ => return SignatureLock::all(),
    };
    SignatureLock { action, fields }
}

pub(super) fn decode_signature_field(
    doc: &Document,
    field_dict: &Dictionary,
    attrs: &InheritedAttrs<'_>,
    budget: &mut ReadBudget,
) -> (SignatureFieldData, Vec<SignatureLock>) {
    let sig = attrs.value.and_then(|(_, v)| v.as_dict().ok());
    let signed = sig.is_some_and(|d| is_signature_value_dictionary(doc, d));
    let mut locks = sig
        .filter(|_| signed)
        .map(|d| read_sig_refs(doc, d, false, budget).1)
        .unwrap_or_default();
    if signed && field_dict.has(b"Lock") {
        locks.push(
            dict_sub(doc, field_dict, b"Lock")
                .map(|l| read_lock_dict(doc, l, budget))
                .unwrap_or_else(SignatureLock::all),
        );
    }
    let mut text = |key: &[u8]| budget.text(dict_val(doc, sig?, key)?);
    (
        SignatureFieldData {
            signed,
            signer_name: text(b"Name"),
            signing_time: text(b"M"),
            reason: text(b"Reason"),
            location: text(b"Location"),
        },
        locks,
    )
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
    let Some(mut value) = streams.read_text(attrs.value, MAX_FORM_TEXT_BYTES) else {
        return cannot_fill("Tx", CannotFillReason::UnreadableValue, name, diags);
    };
    if value.is_empty() && rv.is_some() {
        let Some(plain) = streams
            .read_text(rv, MAX_RICH_TEXT_BYTES)
            .and_then(|xml| extract_rich_text_plain_text(&xml))
        else {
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
    push: (Option<String>, Option<WidgetActionKind>),
    budget: &mut ReadBudget,
    widgets: &mut [FormWidget],
    diags: &mut Vec<FormDiagnostic>,
) -> FormFieldKind {
    if (attrs.field_flags & FF_PUSHBUTTON) != 0 {
        return FormFieldKind::PushButton {
            caption: push.0,
            action_kind: push.1,
        };
    }
    let opts: Vec<Option<String>> = match attrs.options.filter(|o| !matches!(o, Object::Null)) {
        None => Vec::new(),
        Some(Object::Array(a)) if a.len() <= MAX_BUTTON_OPTIONS => a
            .iter()
            .map(|it| budget.text(resolve_opt(doc, Some(it))?))
            .collect(),
        Some(Object::Array(_)) => {
            return cannot_fill("Btn", CannotFillReason::TruncatedOptions, name, diags);
        }
        Some(_) => return cannot_fill("Btn", CannotFillReason::UnreadableValue, name, diags),
    };
    if budget.0 == 0 {
        return cannot_fill("Btn", CannotFillReason::TruncatedOptions, name, diags);
    }
    let val = match attrs.value.map(|(_, o)| o) {
        None | Some(Object::Null) => None,
        Some(Object::Name(b)) if b.len() <= MAX_FIELD_NAME_BYTES => {
            Some(encode_pdf_name_lossless(b))
        }
        Some(o @ Object::String(_, _)) => match budget.text(o) {
            Some(s) => Some(s),
            None => return cannot_fill("Btn", CannotFillReason::UnreadableValue, name, diags),
        },
        Some(_) => return cannot_fill("Btn", CannotFillReason::UnreadableValue, name, diags),
    };

    for (i, w) in widgets.iter_mut().enumerate() {
        if let Some(Some(opt)) = opts.get(w.kid_index.unwrap_or(i)) {
            if !budget.charge(opt.len()) {
                return cannot_fill("Btn", CannotFillReason::TruncatedOptions, name, diags);
            }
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
    for w in widgets.iter_mut().filter(|w| w.export_value.is_none()) {
        if !budget.charge(primary.len()) {
            return cannot_fill("Btn", CannotFillReason::TruncatedOptions, name, diags);
        }
        w.export_value = Some(primary.clone());
    }
    let index = val
        .as_deref()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&k| {
            !opts.is_empty() && (k < opts.len() || widgets.iter().any(|w| w.kid_index == Some(k)))
        });
    match (val.as_deref(), index) {
        (Some("Off" | ""), _) => {}
        (Some(v), _)
            if widgets.iter().any(|w| {
                w.export_value.as_deref() == Some(v) || w.on_state.as_deref() == Some(v)
            }) =>
        {
            for w in widgets.iter_mut() {
                w.is_selected =
                    w.export_value.as_deref() == Some(v) || w.on_state.as_deref() == Some(v);
            }
        }
        (_, Some(kt)) => {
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
    as_hits: &HashSet<usize>,
    unison: bool,
) -> Result<(), CannotFillReason> {
    let Some(&first) = cands.first() else {
        return Err(CannotFillReason::AmbiguousState);
    };
    if cands.len() == 1 {
        select_radio(w, opts, first, unison);
        return Ok(());
    }
    if unison
        && (opts.is_empty()
            || opt_at(w, opts, first)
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
    let as_hits: HashSet<_> = w
        .iter()
        .enumerate()
        .filter(|(_, x)| x.appearance_state.as_deref().is_some_and(|s| s != "Off"))
        .map(|(i, _)| i)
        .collect();
    let from_as = |w: &mut [FormWidget]| {
        let Some(&first) = as_hits.iter().min() else {
            return if val.is_none() {
                Ok(())
            } else {
                Err(CannotFillReason::AmbiguousState)
            };
        };
        select_radio(w, opts, first, unison);
        if as_hits.iter().all(|&i| w[i].is_selected) {
            Ok(())
        } else {
            Err(CannotFillReason::AmbiguousState)
        }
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
        .then_some(v)
        .and_then(|v| v.parse::<usize>().ok())
        .and_then(|k| {
            w.iter()
                .enumerate()
                .position(|(i, x)| x.kid_index.unwrap_or(i) == k)
        });
    let primary = if !st_hits.is_empty() {
        &st_hits
    } else if !ex_hits.is_empty() {
        &ex_hits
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
        } else {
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
    budget: &mut ReadBudget,
) -> FormFieldKind {
    let combo = (attrs.field_flags & FF_COMBO) != 0;
    let editable = combo && (attrs.field_flags & FF_EDIT) != 0;
    let multi = !combo && (attrs.field_flags & FF_MULTI_SELECT) != 0;
    let options = match read_choice_opts(doc, attrs.options, budget) {
        Ok(o) => o,
        Err(r) => return cannot_fill("Ch", r, name, diags),
    };
    let raw_vals = match attrs.value.map(|(_, o)| o) {
        None | Some(Object::Null) => None,
        Some(s @ Object::String(_, _)) => match budget.text(s) {
            Some(v) => Some(vec![v]),
            None => return cannot_fill("Ch", CannotFillReason::UnreadableValue, name, diags),
        },
        Some(Object::Array(a)) if a.len() <= MAX_CHOICE_OPTIONS => {
            let Some(vs) = a
                .iter()
                .map(|it| budget.text(resolve_opt(doc, Some(it))?))
                .collect::<Option<Vec<_>>>()
            else {
                return cannot_fill("Ch", CannotFillReason::UnreadableValue, name, diags);
            };
            Some(vs)
        }
        Some(_) => return cannot_fill("Ch", CannotFillReason::UnreadableValue, name, diags),
    };
    if !multi && raw_vals.as_ref().is_some_and(|vs| vs.len() > 1) {
        return cannot_fill("Ch", CannotFillReason::UnreadableValue, name, diags);
    }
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
    // /V stores exports. A label may equal another option's export or
    // text typed into an editable combo. Never use it to validate stale /I.
    let selected_indices = match &raw_vals {
        None if multi || raw_i.len() <= 1 => raw_i,
        None => return cannot_fill("Ch", CannotFillReason::UnreadableValue, name, diags),
        Some(vs) if indices_match_multiset(&options, &raw_i, vs) => raw_i,
        Some(vs) => {
            let mut by_export = HashMap::new();
            for (i, option) in options.iter().enumerate() {
                by_export
                    .entry(option.export_value.as_str())
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(i));
            }
            let mut indices = Vec::new();
            let mut seen = HashSet::new();
            for value in vs {
                match by_export.get(value.as_str()).copied() {
                    Some(Some(i)) if seen.insert(i) => indices.push(i),
                    None if editable || value.is_empty() => {}
                    _ => return cannot_fill("Ch", CannotFillReason::UnreadableValue, name, diags),
                }
            }
            indices
        }
    };
    let selected_values = if selected_indices.is_empty() {
        raw_vals.unwrap_or_default()
    } else {
        selected_indices
            .iter()
            .map(|&i| options[i].export_value.clone())
            .collect()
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
        } else {
            return false;
        }
    }
    counts.values().all(|&c| c == 0)
}

fn read_choice_opts(
    doc: &Document,
    opt: Option<&Object>,
    budget: &mut ReadBudget,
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
    let mut str_at = |o: Option<&Object>| {
        resolve_opt(doc, o)
            .and_then(|v| budget.text(v))
            .ok_or(if budget.0 == 0 {
                CannotFillReason::TruncatedOptions
            } else {
                CannotFillReason::UnreadableValue
            })
    };
    items
        .iter()
        .map(|it| match resolve_opt(doc, Some(it)) {
            Some(s @ Object::String(_, _)) => {
                let t = str_at(Some(s))?;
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
