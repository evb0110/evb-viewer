//! Typed AcroForm model, ISO 32000-1 flags, safety budgets, and lossless PDF Name codec.

use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

// Bound call stack use for nested fields and inherited properties.
pub(super) const MAX_FORM_DEPTH: usize = 64;
// Bound the visited set and traversal work for an entire field tree.
pub(super) const MAX_FORM_NODES: usize = 16_384;
// Bound memory for the form's widget index and its page references.
pub(super) const MAX_FORM_WIDGETS: usize = 16_384;
// Limit the memory a single field value can occupy after decoding.
pub(super) const MAX_FORM_TEXT_BYTES: usize = 256 * 1024;
// Limit the input buffer for one compressed field value before decoding.
pub(super) const MAX_FORM_ENCODED_STREAM_BYTES: usize = 1024 * 1024;
// Bound the aggregate decoded text retained during a form scan.
pub(super) const MAX_FORM_TOTAL_DECODED_BYTES: usize = 8 * 1024 * 1024;
// Keep each copied field name within the metadata memory budget.
pub(super) const MAX_FIELD_NAME_BYTES: usize = 16 * 1024;
// Bound the buffer parsed for one field's default drawing instructions.
pub(super) const MAX_DEFAULT_APPEARANCE_BYTES: usize = 4 * 1024;
// Bound the menu entries allocated for one choice field.
pub(super) const MAX_CHOICE_OPTIONS: usize = 4_096;
// Bound the export values retained for one button group.
pub(super) const MAX_BUTTON_OPTIONS: usize = 4_096;
// Bound memory for the field names covered by a single lock.
pub(super) const MAX_LOCK_FIELDS: usize = 4_096;
// Bound signature transform traversal per signature dictionary.
pub(super) const MAX_SIG_REFERENCES: usize = 256;
// Limit the lock records retained and compared against each field.
pub(super) const MAX_ACTIVE_LOCKS: usize = 256;
// Limit traversal of deeply nested structure tags when deriving tab order.
pub(super) const MAX_STRUCT_TREE_DEPTH: usize = 128;
// Bound the work spent finding widget order in the structure tree.
pub(super) const MAX_STRUCT_TREE_NODES: usize = 65_536;
// Bound pending traversal memory even for a very wide structure tree.
pub(super) const MAX_STRUCT_TREE_STACK: usize = 131_072;
// Limit the work spent following linked actions in a field dictionary.
pub(super) const MAX_ACTION_CHAIN: usize = 32;
// Bound the scan of page annotations used to locate widgets across the document.
pub(super) const MAX_PAGE_WIDGET_ANNOTS: usize = 65_536;

// ISO 32000-1 /Ff (Tables 221/226/228/230), widget /F (Table 165), /SigFlags (Table 219)
pub(super) const FF_READ_ONLY: u32 = 1 << 0;
pub(super) const FF_REQUIRED: u32 = 1 << 1;
pub(super) const FF_MULTILINE: u32 = 1 << 12;
pub(super) const FF_PASSWORD: u32 = 1 << 13;
pub(super) const FF_NO_TOGGLE_TO_OFF: u32 = 1 << 14;
pub(super) const FF_RADIO: u32 = 1 << 15;
pub(super) const FF_PUSHBUTTON: u32 = 1 << 16;
pub(super) const FF_COMBO: u32 = 1 << 17;
pub(super) const FF_EDIT: u32 = 1 << 18;
pub(super) const FF_FILE_SELECT: u32 = 1 << 20;
pub(super) const FF_MULTI_SELECT: u32 = 1 << 21;
pub(super) const FF_COMB: u32 = 1 << 24;
pub(super) const FF_RADIOS_IN_UNISON: u32 = 1 << 25;
pub(super) const FF_RICH_TEXT: u32 = 1 << 25;
pub(super) const AF_HIDDEN: u32 = 1 << 1;
pub(super) const AF_NO_VIEW: u32 = 1 << 5;
pub(super) const AF_READ_ONLY: u32 = 1 << 6;
pub(super) const SIG_FLAG_SIGNATURES_EXIST: u32 = 1 << 0;

/// Losslessly encodes raw PDF Name bytes as UTF-8 (`#XX` for non-UTF-8 bytes, `#23` for `#`).
pub fn encode_pdf_name_lossless(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for ch in chunk.valid().chars() {
            if ch == '#' {
                out.push_str("#23");
            } else {
                out.push(ch);
            }
        }
        for &byte in chunk.invalid() {
            let _ = write!(&mut out, "#{byte:02X}");
        }
    }
    out
}

/// Decodes a string produced by [`encode_pdf_name_lossless`] back into raw PDF Name bytes.
pub fn decode_pdf_name_lossless(encoded: &str) -> Vec<u8> {
    let (bytes, mut out, mut i) = (encoded.as_bytes(), Vec::with_capacity(encoded.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'#' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((hi as u8) << 4) | (lo as u8));
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SignatureLockAction {
    All,
    Include,
    Exclude,
}

#[derive(Clone)]
pub(super) struct SignatureLock {
    pub(super) action: SignatureLockAction,
    pub(super) fields: Vec<String>,
}

impl SignatureLock {
    pub(super) fn all() -> Self {
        Self {
            action: SignatureLockAction::All,
            fields: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormDocument {
    pub has_acro_form: bool,
    pub need_appearances: bool,
    pub is_signed: bool,
    pub doc_mdp_permission: Option<DocMdpPermission>,
    pub xfa: XfaKind,
    pub has_any_scripts: bool,
    pub has_calculations: bool,
    pub pages: Vec<FormPage>,
    pub fields: Vec<FormField>,
    pub diagnostics: Vec<FormDiagnostic>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum DocMdpPermission {
    NoChanges,
    FormFillAndSign,
    FormFillSignAndAnnotate,
    Unknown(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum XfaKind {
    None,
    Pure,
    Hybrid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PageTabOrder {
    Row,
    Column,
    Structure,
    Annotations,
    Widget,
    Unspecified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetRef {
    pub field_index: usize,
    pub widget_index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormPage {
    pub page_index: u32,
    pub tab_order: PageTabOrder,
    pub tab_widgets: Vec<WidgetRef>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextAlignment {
    #[default]
    Left,
    Center,
    Right,
}

impl TextAlignment {
    pub(super) fn from_pdf_int(value: i64) -> Self {
        match value {
            1 => Self::Center,
            2 => Self::Right,
            _ => Self::Left,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormDefaultAppearance {
    pub raw: String,
    pub font_name: Option<String>,
    pub font_size: Option<f64>,
    pub fill_color: Option<Vec<f64>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "camelCase")]
pub enum WidgetActionKind {
    JavaScript,
    SubmitForm,
    ResetForm,
    ImportData,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CannotFillReason {
    UnreadableValue,
    AmbiguousState,
    UnsupportedFieldType,
    FileSelect,
    TruncatedOptions,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormField {
    pub field_id: Option<String>,
    pub full_name: String,
    pub partial_name: Option<String>,
    pub tooltip: Option<String>,
    pub read_only: bool,
    pub required: bool,
    pub calculated: bool,
    pub alignment: TextAlignment,
    pub default_appearance: Option<FormDefaultAppearance>,
    pub locked_by_signature: bool,
    pub kind: FormFieldKind,
    pub widgets: Vec<FormWidget>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FormFieldKind {
    Text(TextFieldData),
    CheckBox(CheckBoxData),
    RadioGroup(RadioGroupData),
    Choice(ChoiceFieldData),
    PushButton {
        caption: Option<String>,
        action_kind: Option<WidgetActionKind>,
    },
    Signature(SignatureFieldData),
    CannotFill {
        raw_field_type: Option<String>,
        reason: CannotFillReason,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextFieldData {
    pub value: String,
    pub has_rich_text_value: bool,
    pub max_len: Option<u32>,
    pub multiline: bool,
    pub password: bool,
    pub comb: bool,
    pub rich_text: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckBoxData {
    pub checked: bool,
    pub value: String,
    pub export_value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadioGroupData {
    pub selected_widget_index: Option<usize>,
    pub selected_value: Option<String>,
    pub no_toggle_to_off: bool,
    pub radios_in_unison: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChoiceOption {
    pub export_value: String,
    pub display_value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChoiceFieldData {
    pub combo: bool,
    pub editable: bool,
    pub multi_select: bool,
    pub options: Vec<ChoiceOption>,
    pub selected_indices: Vec<usize>,
    pub selected_values: Vec<String>,
    pub top_index: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureFieldData {
    pub signed: bool,
    pub signer_name: Option<String>,
    pub signing_time: Option<String>,
    pub reason: Option<String>,
    pub location: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WidgetLocation {
    Indirect { object_ref: String },
    Inline { page_index: u32, annot_index: usize },
    Unplaced,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormWidget {
    pub location: WidgetLocation,
    pub kid_index: Option<usize>,
    pub page_index: Option<u32>,
    pub annot_index: Option<usize>,
    pub rect: Option<[f64; 4]>,
    pub hidden: bool,
    pub no_view: bool,
    pub read_only: bool,
    pub default_appearance: Option<FormDefaultAppearance>,
    pub alignment: Option<TextAlignment>,
    pub appearance_state: Option<String>,
    pub on_state: Option<String>,
    pub export_value: Option<String>,
    pub is_selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FormDiagnostic {
    PureXfaUnsupported,
    HybridXfaUnsupported,
    CalculationsNotExecuted,
    ScriptsNotExecuted,
    SignedDocument,
    InlineWidget { page_index: u32, annot_index: usize },
    OrphanWidget { field_name: String },
    WidgetNotOnAnyPage { field_name: String },
    DuplicateFieldName { full_name: String },
    FieldGraphTruncated { reason: String },
    AmbiguousWidgetState { field_name: String },
    UnreadableFieldValue { field_name: String },
}
