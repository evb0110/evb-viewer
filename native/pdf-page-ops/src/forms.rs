//! Read-only PDF AcroForm model for form inspection, tab order, accessibility,
//! and future form-filling mutations (Issue #3622, Step 1).
//!
//! Reads document-level form metadata (`/AcroForm`, `/NeedAppearances`, `/CO`,
//! `/SigFlags`, `/XFA`, `/Perms /DocMDP`, document scripts), per-page `/Tabs`
//! order (including `/StructTreeRoot` `OBJR` order for `/Tabs /S`), and every
//! terminal field with all of its widget annotations into one typed model.
//!
//! Bounded against cyclic or oversized `/Fields`, `/Kids`, `/Parent`, `/Next`,
//! and `/StructTreeRoot` graphs. Never executes JavaScript or external actions.

use crate::annotations::get_page_annots;
use crate::load_policy::decompressed_stream_with_limit;
use crate::page_geometry::{
    object_to_f64, read_normalized_rect, resolve_page_rotation, resolve_page_view,
};
use crate::types::{
    annotation_flags, format_pdf_object_ref, parse_default_appearance_bytes, pdf_string_to_text,
    PageTreeResolver, PdfObjectSource, PdfRect, Result, PDF_REFERENCE_LIMIT,
};
use lopdf::{Dictionary, Object, ObjectId, Stream, StringFormat};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const MAX_FORM_DEPTH: usize = 64;
const MAX_FORM_NODES: usize = 16_384;
const MAX_FORM_TEXT_BYTES: usize = 256 * 1024;
const MAX_STRUCT_TREE_DEPTH: usize = 128;
const MAX_STRUCT_TREE_NODES: usize = 65_536;
const MAX_ACTION_CHAIN: usize = 32;
const MAX_PAGE_WIDGET_ANNOTS: usize = 65_536;

// Common field flags (ISO 32000-1 Table 221)
const FF_READ_ONLY: u32 = 1 << 0;
const FF_REQUIRED: u32 = 1 << 1;
const FF_NO_EXPORT: u32 = 1 << 2;

// Button field flags (ISO 32000-1 Table 226)
const FF_NO_TOGGLE_TO_OFF: u32 = 1 << 14;
const FF_RADIO: u32 = 1 << 15;
const FF_PUSHBUTTON: u32 = 1 << 16;
const FF_RADIOS_IN_UNISON: u32 = 1 << 25;

// Text field flags (ISO 32000-1 Table 228)
const FF_MULTILINE: u32 = 1 << 12;
const FF_PASSWORD: u32 = 1 << 13;
const FF_FILE_SELECT: u32 = 1 << 20;
const FF_DO_NOT_SPELL_CHECK: u32 = 1 << 22;
const FF_DO_NOT_SCROLL: u32 = 1 << 23;
const FF_COMB: u32 = 1 << 24;
const FF_RICH_TEXT: u32 = 1 << 25;

// Choice field flags (ISO 32000-1 Table 230)
const FF_COMBO: u32 = 1 << 17;
const FF_EDIT: u32 = 1 << 18;
const FF_SORT: u32 = 1 << 19;
const FF_MULTI_SELECT: u32 = 1 << 21;
const FF_COMMIT_ON_SEL_CHANGE: u32 = 1 << 26;

// Annotation flags (ISO 32000-1 Table 165)
const AF_INVISIBLE: u32 = 1 << 0;
const AF_HIDDEN: u32 = 1 << 1;
const AF_PRINT: u32 = 1 << 2;
const AF_NO_ZOOM: u32 = 1 << 3;
const AF_NO_ROTATE: u32 = 1 << 4;
const AF_NO_VIEW: u32 = 1 << 5;
const AF_READ_ONLY: u32 = 1 << 6;
const AF_LOCKED: u32 = 1 << 7;
const AF_TOGGLE_NO_VIEW: u32 = 1 << 8;
const AF_LOCKED_CONTENTS: u32 = 1 << 9;

// AcroForm /SigFlags (ISO 32000-1 Table 219)
const SIG_FLAG_SIGNATURES_EXIST: u32 = 1 << 0;
const SIG_FLAG_APPEND_ONLY: u32 = 1 << 1;

/// Complete typed representation of a PDF document's interactive form layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormDocument {
    pub has_acro_form: bool,
    pub need_appearances: bool,
    pub sig_flags: SignatureFlags,
    pub is_signed: bool,
    pub doc_mdp_permission: Option<DocMdpPermission>,
    pub xfa: XfaKind,
    /// Compact object references (for example `"14R"`) in `/AcroForm /CO` order.
    pub calculation_order: Vec<String>,
    pub has_document_scripts: bool,
    pub has_any_scripts: bool,
    pub has_calculations: bool,
    pub default_appearance: Option<FormDefaultAppearance>,
    pub default_alignment: TextAlignment,
    pub pages: Vec<FormPage>,
    pub fields: Vec<FormField>,
    pub diagnostics: Vec<FormDiagnostic>,
}

/// Decoded `/AcroForm /SigFlags`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureFlags {
    pub signatures_exist: bool,
    pub append_only: bool,
    pub raw: u32,
}

impl SignatureFlags {
    fn from_raw(raw: u32) -> Self {
        Self {
            signatures_exist: (raw & SIG_FLAG_SIGNATURES_EXIST) != 0,
            append_only: (raw & SIG_FLAG_APPEND_ONLY) != 0,
            raw,
        }
    }
}

/// Certification permission level from `/Catalog /Perms /DocMDP` (ISO 32000-1 Table 254).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum DocMdpPermission {
    /// `P = 1`: no changes permitted.
    NoChanges,
    /// `P = 2`: filling in forms, instantiating page templates, and signing.
    FormFillAndSign,
    /// `P = 3`: form fill, signing, and annotation creation/modification/deletion.
    FormFillSignAndAnnotate,
    /// Non-standard `/P` value.
    Unknown(i64),
}

/// XFA classification matching `conformance::catalog_xfa_form`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum XfaKind {
    None,
    Pure,
    Hybrid,
}

/// Page-level tab order declaration (`/Tabs`, ISO 32000-1 Table 30 / ISO 32000-2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PageTabOrder {
    /// `/R`: row order (top-to-bottom, left-to-right in displayed page space).
    Row,
    /// `/C`: column order (left-to-right, top-to-bottom in displayed page space).
    Column,
    /// `/S`: structure tree order (`/StructTreeRoot` `OBJR` traversal order).
    Structure,
    /// `/A`: page `/Annots` array order.
    Annotations,
    /// `/W`: widget order (PDF 2.0, `/Annots` widget sequence).
    Widget,
    /// `/Tabs` key omitted.
    Unspecified,
}

/// Pointer to one widget inside `FormDocument::fields`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetRef {
    pub field_index: usize,
    pub widget_index: usize,
}

/// Per-page form widget index in the page's effective tab order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormPage {
    pub page_index: u32,
    pub tab_order: PageTabOrder,
    pub tab_widgets: Vec<WidgetRef>,
}

/// Common field flags decoded from `/Ff`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldFlags {
    pub read_only: bool,
    pub required: bool,
    pub no_export: bool,
    pub raw: u32,
}

impl FieldFlags {
    fn from_raw(raw: u32) -> Self {
        Self {
            read_only: (raw & FF_READ_ONLY) != 0,
            required: (raw & FF_REQUIRED) != 0,
            no_export: (raw & FF_NO_EXPORT) != 0,
            raw,
        }
    }
}

/// Text quadding (`/Q`, ISO 32000-1 Table 222).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextAlignment {
    #[default]
    Left,
    Center,
    Right,
}

impl TextAlignment {
    fn from_pdf_int(value: i64) -> Self {
        match value {
            1 => Self::Center,
            2 => Self::Right,
            _ => Self::Left,
        }
    }
}

/// Parsed `/DA` default appearance string.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormDefaultAppearance {
    pub raw: String,
    pub font_name: Option<String>,
    /// Font size in points (`Some(0.0)` means PDF auto-size).
    pub font_size: Option<f64>,
    pub fill_color: Option<Vec<f64>>,
    pub stroke_color: Option<Vec<f64>>,
    pub malformed: bool,
}

/// High-level action classification for `/A` and `/AA` entries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "camelCase")]
pub enum WidgetActionKind {
    JavaScript,
    SubmitForm,
    ResetForm,
    ImportData,
    GoTo,
    GoToR,
    Uri,
    Named(String),
    SetOcgState,
    Other(String),
}

/// Script and trigger summary detected on a field or widget without executing anything.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldActions {
    pub has_calculate: bool,
    pub has_validate: bool,
    pub has_format: bool,
    pub has_keystroke: bool,
    pub has_other_additional_actions: bool,
    pub has_javascript: bool,
    pub action_kind: Option<WidgetActionKind>,
}

impl FieldActions {
    fn merge_from(&mut self, other: &Self) {
        self.has_calculate |= other.has_calculate;
        self.has_validate |= other.has_validate;
        self.has_format |= other.has_format;
        self.has_keystroke |= other.has_keystroke;
        self.has_other_additional_actions |= other.has_other_additional_actions;
        self.has_javascript |= other.has_javascript;
        if self.action_kind.is_none() {
            self.action_kind = other.action_kind.clone();
        }
    }

    fn has_unsupported_script_or_action(&self) -> bool {
        self.has_javascript
            || self.has_calculate
            || self.has_validate
            || self.has_format
            || self.has_keystroke
            || self.has_other_additional_actions
            || matches!(
                self.action_kind,
                Some(
                    WidgetActionKind::JavaScript
                        | WidgetActionKind::SubmitForm
                        | WidgetActionKind::ResetForm
                        | WidgetActionKind::ImportData
                )
            )
    }
}

/// One logical terminal PDF form field and all of its presenting widgets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormField {
    /// Canonical compact object reference (`"12R"` / `"12R1"`) of the terminal field dictionary,
    /// or `None` when the field exists only as an inline `/Annots` dictionary.
    pub field_id: Option<String>,
    /// Fully qualified dotted field name (ISO 32000-1 §12.7.3.2).
    pub full_name: String,
    pub partial_name: Option<String>,
    /// Alternate human-readable description (`/TU`), preferred by screen readers.
    pub tooltip: Option<String>,
    /// Mapping name (`/TM`).
    pub mapping_name: Option<String>,
    /// True when discovered only from page `/Annots` and absent from `/AcroForm /Fields`.
    pub orphan_widget_only: bool,
    pub flags: FieldFlags,
    pub alignment: TextAlignment,
    pub default_appearance: Option<FormDefaultAppearance>,
    pub actions: FieldActions,
    /// True when locked by a signed `/Sig` `/Lock`, `FieldMDP`, or `/DocMDP` `P = 1`.
    pub locked_by_signature: bool,
    pub kind: FormFieldKind,
    pub widgets: Vec<FormWidget>,
}

/// Field-type-specific value and behavior properties.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FormFieldKind {
    Text(TextFieldData),
    CheckBox(CheckBoxData),
    RadioGroup(RadioGroupData),
    Choice(ChoiceFieldData),
    PushButton(PushButtonData),
    Signature(SignatureFieldData),
    Unknown { raw_field_type: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextFieldData {
    pub value: String,
    pub value_from_stream: bool,
    pub default_value: Option<String>,
    pub rich_text_value: Option<String>,
    pub default_style: Option<String>,
    pub max_len: Option<u32>,
    pub multiline: bool,
    pub password: bool,
    pub file_select: bool,
    pub do_not_spell_check: bool,
    pub do_not_scroll: bool,
    /// Effective comb mode per ISO 32000-1 Table 228: comb bit set, `max_len > 0`,
    /// and `multiline`, `password`, and `file_select` all clear.
    pub comb: bool,
    pub rich_text: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckBoxData {
    pub checked: bool,
    /// Current state name (for example `"Yes"` or `"Off"`).
    pub value: String,
    pub default_value: Option<String>,
    /// Primary export value when checked (from `/Opt`, `/AP /N`, or `"Yes"` fallback).
    pub export_value: String,
    pub opt_values: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadioGroupData {
    pub selected_widget_index: Option<usize>,
    pub selected_value: Option<String>,
    pub default_value: Option<String>,
    pub no_toggle_to_off: bool,
    pub radios_in_unison: bool,
    pub opt_values: Vec<String>,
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
    pub sort: bool,
    pub multi_select: bool,
    pub do_not_spell_check: bool,
    pub commit_on_sel_change: bool,
    pub options: Vec<ChoiceOption>,
    pub selected_indices: Vec<usize>,
    pub selected_values: Vec<String>,
    pub default_values: Vec<String>,
    pub top_index: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushButtonData {
    pub caption: Option<String>,
    pub action_kind: Option<WidgetActionKind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SignatureLockAction {
    All,
    Include,
    Exclude,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureLock {
    pub action: SignatureLockAction,
    pub fields: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureFieldData {
    pub signed: bool,
    pub signer_name: Option<String>,
    pub signing_time: Option<String>,
    pub reason: Option<String>,
    pub location: Option<String>,
    pub sub_filter: Option<String>,
    pub byte_range_present: bool,
    pub lock: Option<SignatureLock>,
}

/// Where a widget dictionary lives in the PDF.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WidgetLocation {
    Indirect { object_ref: String },
    Inline { page_index: u32, annot_index: usize },
}

/// Decoded `/F` flags on a widget annotation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetAnnotationFlags {
    pub invisible: bool,
    pub hidden: bool,
    pub print: bool,
    pub no_zoom: bool,
    pub no_rotate: bool,
    pub no_view: bool,
    pub read_only: bool,
    pub locked: bool,
    pub toggle_no_view: bool,
    pub locked_contents: bool,
    pub raw: u32,
}

impl WidgetAnnotationFlags {
    fn from_raw(raw: u32) -> Self {
        Self {
            invisible: (raw & AF_INVISIBLE) != 0,
            hidden: (raw & AF_HIDDEN) != 0,
            print: (raw & AF_PRINT) != 0,
            no_zoom: (raw & AF_NO_ZOOM) != 0,
            no_rotate: (raw & AF_NO_ROTATE) != 0,
            no_view: (raw & AF_NO_VIEW) != 0,
            read_only: (raw & AF_READ_ONLY) != 0,
            locked: (raw & AF_LOCKED) != 0,
            toggle_no_view: (raw & AF_TOGGLE_NO_VIEW) != 0,
            locked_contents: (raw & AF_LOCKED_CONTENTS) != 0,
            raw,
        }
    }
}

/// Shape of the widget's `/AP /N` normal appearance entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "states", rename_all = "camelCase")]
pub enum NormalAppearanceInfo {
    None,
    SingleStream,
    States(Vec<String>),
}

/// One widget annotation presenting a terminal `FormField`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormWidget {
    pub location: WidgetLocation,
    pub page_index: Option<u32>,
    pub annot_index: Option<usize>,
    /// Normalized `[x1, y1, x2, y2]` in default page user space.
    pub rect: Option<[f64; 4]>,
    pub annotation_flags: WidgetAnnotationFlags,
    /// Rotation in degrees (`0 | 90 | 180 | 270`) from `/MK /R` or `/Rotate`.
    pub rotation: i64,
    pub appearance_state: Option<String>,
    pub normal_appearance: NormalAppearanceInfo,
    pub on_state: Option<String>,
    pub export_value: Option<String>,
    pub is_selected: bool,
    pub caption: Option<String>,
    pub border_color: Option<Vec<f64>>,
    pub background_color: Option<Vec<f64>>,
    pub border_width: Option<f64>,
    pub struct_parent: Option<i64>,
    pub actions: FieldActions,
}

/// Document- or field-level caveats surfaced without failing the form read.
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
}

/// Inherited field attributes propagated from `/AcroForm` and ancestor field dictionaries.
#[derive(Clone, Default)]
struct InheritedAttrs<'a> {
    name_parts: Vec<String>,
    field_type: Option<Vec<u8>>,
    field_flags: u32,
    value: Option<&'a Object>,
    default_value: Option<&'a Object>,
    rich_text_value: Option<&'a Object>,
    default_style: Option<&'a Object>,
    max_len: Option<u32>,
    options: Option<&'a Object>,
    selected_indices: Option<&'a Object>,
    top_index: Option<u32>,
    default_appearance: Option<FormDefaultAppearance>,
    alignment: Option<TextAlignment>,
    actions: FieldActions,
    in_calc_order: bool,
}

#[derive(Clone, Copy)]
struct PageInfo {
    page_id: ObjectId,
    page_index: u32,
    tab_order: PageTabOrder,
    view: Option<PdfRect>,
    rotation: i64,
}

#[derive(Clone)]
struct IndirectPlacement {
    page_index: u32,
    annot_index: usize,
}

struct InlineWidgetEntry<'a> {
    page_index: u32,
    annot_index: usize,
    dict: &'a Dictionary,
}

struct FieldCollector<'a, D: PdfObjectSource> {
    document: &'a D,
    calc_order_ids: HashSet<ObjectId>,
    indirect_placements: HashMap<ObjectId, Vec<IndirectPlacement>>,
    visited_widgets: HashSet<ObjectId>,
    visited_field_ids: HashSet<ObjectId>,
    fields: Vec<FormField>,
    /// Parallel to `fields`: indirect `ObjectId` of each widget when indirect.
    widget_object_ids: Vec<Vec<Option<ObjectId>>>,
    diagnostics: Vec<FormDiagnostic>,
    active_signature_locks: Vec<SignatureLock>,
    any_signed_field: bool,
    nodes_visited: usize,
    truncated: bool,
}

/// Reads all AcroForm metadata, fields, widgets, and page tab orders from `document`.
pub fn read_form_document(document: &impl PdfObjectSource) -> Result<FormDocument> {
    let catalog_id = document.root_id()?;
    let catalog = document.dictionary(catalog_id)?;

    let pages_info = collect_pages(document)?;
    let (indirect_placements, page_indirect_widgets, inline_widgets) =
        scan_page_widgets(document, &pages_info)?;

    let acro_form = optional_dict(document, catalog.get(b"AcroForm").ok());
    let has_acro_form = acro_form.is_some();

    let need_appearances = acro_form
        .and_then(|form| resolve_opt(document, form.get(b"NeedAppearances").ok()))
        .and_then(|obj| obj.as_bool().ok())
        .unwrap_or(false);

    let sig_flags_raw = acro_form
        .and_then(|form| resolve_opt(document, form.get(b"SigFlags").ok()))
        .and_then(|obj| obj.as_i64().ok())
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let sig_flags = SignatureFlags::from_raw(sig_flags_raw);

    let default_appearance = acro_form.and_then(|form| read_default_appearance(document, form));
    let default_alignment = acro_form
        .and_then(|form| resolve_opt(document, form.get(b"Q").ok()))
        .and_then(|obj| obj.as_i64().ok())
        .map(TextAlignment::from_pdf_int)
        .unwrap_or_default();

    let (calculation_order, calc_order_ids) = read_calculation_order(document, acro_form);
    let (doc_mdp_permission, perms_signed) = read_doc_mdp(document, catalog);
    let has_document_scripts = detect_document_scripts(document, catalog);

    let mut collector = FieldCollector {
        document,
        calc_order_ids,
        indirect_placements,
        visited_widgets: HashSet::new(),
        visited_field_ids: HashSet::new(),
        fields: Vec::new(),
        widget_object_ids: Vec::new(),
        diagnostics: Vec::new(),
        active_signature_locks: Vec::new(),
        any_signed_field: false,
        nodes_visited: 0,
        truncated: false,
    };

    let root_inherited = InheritedAttrs {
        default_appearance: default_appearance.clone(),
        alignment: Some(default_alignment),
        ..InheritedAttrs::default()
    };

    if let Some(form) = acro_form {
        if let Some(Object::Array(root_fields)) = resolve_opt(document, form.get(b"Fields").ok()) {
            let mut path = Vec::new();
            for item in root_fields {
                collector.visit_field_object(item, &root_inherited, 0, &mut path);
                if collector.truncated {
                    break;
                }
            }
        }
    }

    collector.collect_orphan_indirect_widgets(&page_indirect_widgets, &root_inherited);
    collector.collect_inline_widgets(&inline_widgets, &root_inherited);

    let is_signed = perms_signed || collector.any_signed_field;

    apply_signature_locks(
        &mut collector.fields,
        &collector.active_signature_locks,
        doc_mdp_permission,
    );

    record_duplicate_field_name_diagnostics(&collector.fields, &mut collector.diagnostics);

    let xfa = classify_xfa(document, catalog, acro_form, &collector.fields);

    let has_calculations = !calculation_order.is_empty()
        || collector.fields.iter().any(|field| {
            field.actions.has_calculate || field.widgets.iter().any(|w| w.actions.has_calculate)
        });
    let has_any_scripts = has_document_scripts
        || has_calculations
        || collector.fields.iter().any(|field| {
            field.actions.has_unsupported_script_or_action()
                || field
                    .widgets
                    .iter()
                    .any(|w| w.actions.has_unsupported_script_or_action())
        });

    let mut diagnostics = Vec::new();
    match xfa {
        XfaKind::Pure => diagnostics.push(FormDiagnostic::PureXfaUnsupported),
        XfaKind::Hybrid => diagnostics.push(FormDiagnostic::HybridXfaUnsupported),
        XfaKind::None => {}
    }
    if has_calculations {
        diagnostics.push(FormDiagnostic::CalculationsNotExecuted);
    }
    if has_any_scripts {
        diagnostics.push(FormDiagnostic::ScriptsNotExecuted);
    }
    if is_signed {
        diagnostics.push(FormDiagnostic::SignedDocument);
    }
    diagnostics.extend(collector.diagnostics);

    let needs_struct_order = pages_info
        .iter()
        .any(|p| p.tab_order == PageTabOrder::Structure);
    let struct_order = if needs_struct_order {
        collect_struct_tree_widget_order(document, catalog)
    } else {
        HashMap::new()
    };

    let pages = build_form_pages(
        &pages_info,
        &collector.fields,
        &collector.widget_object_ids,
        &struct_order,
    );

    Ok(FormDocument {
        has_acro_form,
        need_appearances,
        sig_flags,
        is_signed,
        doc_mdp_permission,
        xfa,
        calculation_order,
        has_document_scripts,
        has_any_scripts,
        has_calculations,
        default_appearance,
        default_alignment,
        pages,
        fields: collector.fields,
        diagnostics,
    })
}

fn collect_pages(document: &impl PdfObjectSource) -> Result<Vec<PageInfo>> {
    let resolver = PageTreeResolver::new(document)?;
    let mut pages = Vec::new();
    let mut index: u32 = 0;
    resolver.for_each_page_id(document, |page_id| {
        let page_dict = document.dictionary(page_id)?;
        let tab_order = match resolve_opt(document, page_dict.get(b"Tabs").ok()) {
            Some(Object::Name(name)) => match name.as_slice() {
                b"R" => PageTabOrder::Row,
                b"C" => PageTabOrder::Column,
                b"S" => PageTabOrder::Structure,
                b"A" => PageTabOrder::Annotations,
                b"W" => PageTabOrder::Widget,
                _ => PageTabOrder::Unspecified,
            },
            _ => PageTabOrder::Unspecified,
        };
        let view = resolve_page_view(document, page_id).ok();
        let rotation = resolve_page_rotation(document, page_id)
            .unwrap_or(0)
            .rem_euclid(360);
        pages.push(PageInfo {
            page_id,
            page_index: index,
            tab_order,
            view,
            rotation,
        });
        index = index
            .checked_add(1)
            .ok_or("PDF page count exceeded u32 range")?;
        Ok(())
    })?;
    Ok(pages)
}

#[allow(clippy::type_complexity)]
fn scan_page_widgets<'a>(
    document: &'a impl PdfObjectSource,
    pages: &[PageInfo],
) -> Result<(
    HashMap<ObjectId, Vec<IndirectPlacement>>,
    Vec<(ObjectId, u32, usize)>,
    Vec<InlineWidgetEntry<'a>>,
)> {
    let mut placements: HashMap<ObjectId, Vec<IndirectPlacement>> = HashMap::new();
    let mut ordered_indirect = Vec::new();
    let mut inline_widgets = Vec::new();

    for page in pages {
        let Ok(annots) = get_page_annots(document, page.page_id) else {
            continue;
        };
        let page_dict = document.dictionary(page.page_id).ok();
        let direct_annots_slice = page_dict
            .and_then(|dict| resolve_opt(document, dict.get(b"Annots").ok()))
            .and_then(|obj| obj.as_array().ok());

        let count = annots.len().min(MAX_PAGE_WIDGET_ANNOTS);
        for (annot_index, item) in annots.iter().enumerate().take(count) {
            if let Ok(raw_id) = item.as_reference() {
                if raw_id.0 == 0 {
                    continue;
                }
                let Some((canonical_id, Object::Dictionary(dict))) =
                    resolve_with_id(document, item)
                else {
                    continue;
                };
                if !is_widget_dict(document, dict) {
                    continue;
                }
                let widget_id = canonical_id.unwrap_or(raw_id);
                placements
                    .entry(widget_id)
                    .or_default()
                    .push(IndirectPlacement {
                        page_index: page.page_index,
                        annot_index,
                    });
                ordered_indirect.push((widget_id, page.page_index, annot_index));
            } else if let Some(Object::Dictionary(dict)) =
                direct_annots_slice.and_then(|slice| slice.get(annot_index))
            {
                if is_widget_dict(document, dict) {
                    inline_widgets.push(InlineWidgetEntry {
                        page_index: page.page_index,
                        annot_index,
                        dict,
                    });
                }
            }
        }
    }

    Ok((placements, ordered_indirect, inline_widgets))
}

impl<'a, D: PdfObjectSource> FieldCollector<'a, D> {
    fn bump_node_budget(&mut self) -> bool {
        self.nodes_visited += 1;
        if self.nodes_visited > MAX_FORM_NODES {
            if !self.truncated {
                self.truncated = true;
                self.diagnostics.push(FormDiagnostic::FieldGraphTruncated {
                    reason: format!("AcroForm exceeded {MAX_FORM_NODES} nodes"),
                });
            }
            return false;
        }
        true
    }

    fn visit_field_object(
        &mut self,
        object: &'a Object,
        inherited: &InheritedAttrs<'a>,
        depth: usize,
        path: &mut Vec<ObjectId>,
    ) {
        if depth > MAX_FORM_DEPTH {
            if !self.truncated {
                self.truncated = true;
                self.diagnostics.push(FormDiagnostic::FieldGraphTruncated {
                    reason: format!("AcroForm exceeded nesting depth {MAX_FORM_DEPTH}"),
                });
            }
            return;
        }
        if !self.bump_node_budget() {
            return;
        }
        let Some((node_id, Object::Dictionary(dict))) = resolve_with_id(self.document, object)
        else {
            return;
        };
        if let Some(id) = node_id {
            if path.contains(&id) {
                self.diagnostics.push(FormDiagnostic::FieldGraphTruncated {
                    reason: format!(
                        "Cycle detected in AcroForm field graph at {}",
                        format_pdf_object_ref(id)
                    ),
                });
                return;
            }
            if !self.visited_field_ids.insert(id) {
                return;
            }
            path.push(id);
        }

        let current = self.extend_inherited(inherited, node_id, dict);

        let kids =
            resolve_opt(self.document, dict.get(b"Kids").ok()).and_then(|obj| obj.as_array().ok());

        match kids {
            Some(kids) if !kids.is_empty() => {
                let mut child_field_items = Vec::new();
                let mut widget_kid_items: Vec<(Option<ObjectId>, &'a Dictionary)> = Vec::new();

                for kid in kids {
                    let Some((kid_id, Object::Dictionary(kid_dict))) =
                        resolve_with_id(self.document, kid)
                    else {
                        continue;
                    };
                    if let Some(id) = kid_id {
                        if path.contains(&id) {
                            self.diagnostics.push(FormDiagnostic::FieldGraphTruncated {
                                reason: format!(
                                    "Cycle detected in AcroForm /Kids at {}",
                                    format_pdf_object_ref(id)
                                ),
                            });
                            continue;
                        }
                    }
                    if is_unnamed_widget_kid(self.document, kid_dict) {
                        widget_kid_items.push((kid_id, kid_dict));
                    } else {
                        child_field_items.push(kid);
                    }
                }

                if !widget_kid_items.is_empty()
                    || (child_field_items.is_empty() && current.field_type.is_some())
                {
                    self.emit_terminal_field(node_id, dict, &current, &widget_kid_items, false);
                }

                for child in child_field_items {
                    self.visit_field_object(child, &current, depth + 1, path);
                    if self.truncated {
                        break;
                    }
                }
            }
            _ => {
                // Leaf dictionary: either a combined field+widget or a non-widget field.
                let widgets = if is_widget_dict(self.document, dict) || dict.has(b"Rect") {
                    vec![(node_id, dict)]
                } else {
                    Vec::new()
                };
                self.emit_terminal_field(node_id, dict, &current, &widgets, false);
            }
        }

        if node_id.is_some() {
            path.pop();
        }
    }

    fn collect_orphan_indirect_widgets(
        &mut self,
        ordered_indirect: &[(ObjectId, u32, usize)],
        root_inherited: &InheritedAttrs<'a>,
    ) {
        // Group unvisited widgets by their terminal field owner so an orphan
        // radio group or multi-widget checkbox stays ONE logical FormField.
        let mut grouped_order: Vec<ObjectId> = Vec::new();
        let mut grouped_widgets: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();

        for &(widget_id, _, _) in ordered_indirect {
            if self.visited_widgets.contains(&widget_id) {
                continue;
            }
            let Ok(widget_dict) = self.document.dictionary(widget_id) else {
                continue;
            };
            let owner_id = if is_unnamed_widget_kid(self.document, widget_dict) {
                resolve_parent_id(self.document, widget_dict).unwrap_or(widget_id)
            } else {
                widget_id
            };
            if !grouped_widgets.contains_key(&owner_id) {
                grouped_order.push(owner_id);
            }
            let list = grouped_widgets.entry(owner_id).or_default();
            if !list.contains(&widget_id) {
                list.push(widget_id);
            }
        }

        for owner_id in grouped_order {
            if !self.bump_node_budget() {
                break;
            }
            let Ok(owner_dict) = self.document.dictionary(owner_id) else {
                continue;
            };
            let chain = collect_ancestor_chain(self.document, owner_id);
            let mut inherited = root_inherited.clone();
            for (anc_id, anc_dict) in &chain {
                inherited = self.extend_inherited(&inherited, Some(*anc_id), anc_dict);
            }
            let current = self.extend_inherited(&inherited, Some(owner_id), owner_dict);
            let mut widget_ids = grouped_widgets.remove(&owner_id).unwrap_or_default();
            // Align orphan widget kids with the parent's /Kids order when present
            // so positional /Opt arrays stay synchronized with their widgets.
            if let Some(Object::Array(kids)) =
                resolve_opt(self.document, owner_dict.get(b"Kids").ok())
            {
                let mut ordered = Vec::with_capacity(widget_ids.len());
                for kid in kids {
                    if let Some((Some(kid_id), _)) = resolve_with_id(self.document, kid) {
                        if widget_ids.contains(&kid_id) && !ordered.contains(&kid_id) {
                            ordered.push(kid_id);
                        }
                    }
                }
                for wid in widget_ids {
                    if !ordered.contains(&wid) {
                        ordered.push(wid);
                    }
                }
                widget_ids = ordered;
            }
            let widget_pairs: Vec<(Option<ObjectId>, &'a Dictionary)> = widget_ids
                .into_iter()
                .filter_map(|wid| {
                    self.document
                        .dictionary(wid)
                        .ok()
                        .map(|dict| (Some(wid), dict))
                })
                .collect();
            self.emit_terminal_field(Some(owner_id), owner_dict, &current, &widget_pairs, true);
        }
    }

    fn collect_inline_widgets(
        &mut self,
        inline_widgets: &[InlineWidgetEntry<'a>],
        root_inherited: &InheritedAttrs<'a>,
    ) {
        for entry in inline_widgets {
            if !self.bump_node_budget() {
                break;
            }
            self.diagnostics.push(FormDiagnostic::InlineWidget {
                page_index: entry.page_index,
                annot_index: entry.annot_index,
            });
            let mut inherited = root_inherited.clone();
            if let Some(parent_id) = resolve_parent_id(self.document, entry.dict) {
                let mut chain = collect_ancestor_chain(self.document, parent_id);
                if let Ok(parent_dict) = self.document.dictionary(parent_id) {
                    chain.push((parent_id, parent_dict));
                }
                for (anc_id, anc_dict) in &chain {
                    inherited = self.extend_inherited(&inherited, Some(*anc_id), anc_dict);
                }
            }
            let current = self.extend_inherited(&inherited, None, entry.dict);
            let widget = self.build_inline_widget(entry);
            self.emit_inline_field(entry.dict, &current, widget);
        }
    }

    fn extend_inherited(
        &self,
        parent: &InheritedAttrs<'a>,
        node_id: Option<ObjectId>,
        dict: &'a Dictionary,
    ) -> InheritedAttrs<'a> {
        let mut next = parent.clone();

        if let Some(partial) = read_dict_text(self.document, dict, b"T") {
            if !partial.is_empty() {
                next.name_parts.push(partial);
            }
        }
        if let Some(Object::Name(ft)) = resolve_opt(self.document, dict.get(b"FT").ok()) {
            next.field_type = Some(ft.clone());
        }
        if let Some(Object::Integer(ff)) = resolve_opt(self.document, dict.get(b"Ff").ok()) {
            next.field_flags = *ff as u32;
        }
        if let Some(value) = resolve_opt(self.document, dict.get(b"V").ok()) {
            if !matches!(value, Object::Null) {
                next.value = Some(value);
            }
        }
        if let Some(dv) = resolve_opt(self.document, dict.get(b"DV").ok()) {
            if !matches!(dv, Object::Null) {
                next.default_value = Some(dv);
            }
        }
        if let Some(rv) = resolve_opt(self.document, dict.get(b"RV").ok()) {
            if !matches!(rv, Object::Null) {
                next.rich_text_value = Some(rv);
            }
        }
        if let Some(ds) = resolve_opt(self.document, dict.get(b"DS").ok()) {
            if !matches!(ds, Object::Null) {
                next.default_style = Some(ds);
            }
        }
        if let Some(Object::Integer(max_len)) = resolve_opt(self.document, dict.get(b"MaxLen").ok())
        {
            if let Ok(v) = u32::try_from(*max_len) {
                next.max_len = Some(v);
            }
        }
        if let Some(opt) = resolve_opt(self.document, dict.get(b"Opt").ok()) {
            if !matches!(opt, Object::Null) {
                next.options = Some(opt);
            }
        }
        if let Some(indices) = resolve_opt(self.document, dict.get(b"I").ok()) {
            if !matches!(indices, Object::Null) {
                next.selected_indices = Some(indices);
            }
        }
        if let Some(Object::Integer(ti)) = resolve_opt(self.document, dict.get(b"TI").ok()) {
            if let Ok(v) = u32::try_from(*ti) {
                next.top_index = Some(v);
            }
        }
        if let Some(da) = read_default_appearance(self.document, dict) {
            next.default_appearance = Some(da);
        }
        if let Some(Object::Integer(q)) = resolve_opt(self.document, dict.get(b"Q").ok()) {
            next.alignment = Some(TextAlignment::from_pdf_int(*q));
        }

        let own_actions = read_actions(self.document, dict);
        next.actions.merge_from(&own_actions);
        if node_id.is_some_and(|id| self.calc_order_ids.contains(&id)) {
            next.in_calc_order = true;
            next.actions.has_calculate = true;
        }

        next
    }

    fn emit_terminal_field(
        &mut self,
        field_id: Option<ObjectId>,
        field_dict: &'a Dictionary,
        attrs: &InheritedAttrs<'a>,
        widget_entries: &[(Option<ObjectId>, &'a Dictionary)],
        orphan_widget_only: bool,
    ) {
        let mut widgets = Vec::new();
        let mut widget_ids = Vec::new();
        let full_name = attrs.name_parts.join(".");

        for &(wid, wdict) in widget_entries {
            if let Some(id) = wid {
                self.visited_widgets.insert(id);
            }
            let placements = wid
                .and_then(|id| self.indirect_placements.get(&id))
                .cloned()
                .unwrap_or_default();

            if placements.is_empty() {
                if !full_name.is_empty() {
                    self.diagnostics.push(FormDiagnostic::WidgetNotOnAnyPage {
                        field_name: full_name.clone(),
                    });
                }
                widgets.push(self.build_indirect_widget(wid, wdict, None, None));
                widget_ids.push(wid);
            } else {
                for placement in placements {
                    widgets.push(self.build_indirect_widget(
                        wid,
                        wdict,
                        Some(placement.page_index),
                        Some(placement.annot_index),
                    ));
                    widget_ids.push(wid);
                }
            }
        }

        if orphan_widget_only {
            self.diagnostics.push(FormDiagnostic::OrphanWidget {
                field_name: full_name.clone(),
            });
        }

        let field = self.finish_field(
            field_id.map(format_pdf_object_ref),
            field_dict,
            attrs,
            orphan_widget_only,
            widgets,
        );
        self.fields.push(field);
        self.widget_object_ids.push(widget_ids);
    }

    fn emit_inline_field(
        &mut self,
        dict: &'a Dictionary,
        attrs: &InheritedAttrs<'a>,
        widget: FormWidget,
    ) {
        let field = self.finish_field(None, dict, attrs, true, vec![widget]);
        self.fields.push(field);
        self.widget_object_ids.push(vec![None]);
    }

    fn finish_field(
        &mut self,
        field_id: Option<String>,
        field_dict: &'a Dictionary,
        attrs: &InheritedAttrs<'a>,
        orphan_widget_only: bool,
        mut widgets: Vec<FormWidget>,
    ) -> FormField {
        let full_name = attrs.name_parts.join(".");
        let partial_name = read_dict_text(self.document, field_dict, b"T");
        let tooltip = read_dict_text(self.document, field_dict, b"TU");
        let mapping_name = read_dict_text(self.document, field_dict, b"TM");
        let flags = FieldFlags::from_raw(attrs.field_flags);
        let alignment = attrs.alignment.unwrap_or_default();
        let mut actions = attrs.actions.clone();
        if attrs.in_calc_order {
            actions.has_calculate = true;
        }

        let kind = match attrs.field_type.as_deref() {
            Some(b"Tx") => FormFieldKind::Text(self.decode_text_field(attrs)),
            Some(b"Btn") => self.decode_button_field(attrs, &mut widgets),
            Some(b"Ch") => FormFieldKind::Choice(self.decode_choice_field(attrs)),
            Some(b"Sig") => {
                let sig = self.decode_signature_field(field_dict, attrs);
                if sig.signed {
                    self.any_signed_field = true;
                    if let Some(lock) = &sig.lock {
                        self.active_signature_locks.push(lock.clone());
                    }
                }
                FormFieldKind::Signature(sig)
            }
            other => FormFieldKind::Unknown {
                raw_field_type: other.map(|bytes| String::from_utf8_lossy(bytes).into_owned()),
            },
        };

        FormField {
            field_id,
            full_name,
            partial_name,
            tooltip,
            mapping_name,
            orphan_widget_only,
            flags,
            alignment,
            default_appearance: attrs.default_appearance.clone(),
            actions,
            locked_by_signature: false,
            kind,
            widgets,
        }
    }

    fn build_indirect_widget(
        &self,
        wid: Option<ObjectId>,
        dict: &Dictionary,
        page_index: Option<u32>,
        annot_index: Option<usize>,
    ) -> FormWidget {
        let location = match wid {
            Some(id) => WidgetLocation::Indirect {
                object_ref: format_pdf_object_ref(id),
            },
            None => WidgetLocation::Inline {
                page_index: page_index.unwrap_or(0),
                annot_index: annot_index.unwrap_or(0),
            },
        };
        self.build_widget_common(location, dict, page_index, annot_index)
    }

    fn build_inline_widget(&self, entry: &InlineWidgetEntry<'a>) -> FormWidget {
        let location = WidgetLocation::Inline {
            page_index: entry.page_index,
            annot_index: entry.annot_index,
        };
        self.build_widget_common(
            location,
            entry.dict,
            Some(entry.page_index),
            Some(entry.annot_index),
        )
    }

    fn build_widget_common(
        &self,
        location: WidgetLocation,
        dict: &Dictionary,
        page_index: Option<u32>,
        annot_index: Option<usize>,
    ) -> FormWidget {
        let rect = dict
            .get(b"Rect")
            .ok()
            .and_then(|obj| read_normalized_rect(self.document, obj).ok().flatten())
            .filter(|r| {
                r.x1.is_finite()
                    && r.y1.is_finite()
                    && r.x2.is_finite()
                    && r.y2.is_finite()
                    && r.width() >= 0.0
                    && r.height() >= 0.0
            })
            .map(|r| [r.x1, r.y1, r.x2, r.y2]);

        let raw_flags = annotation_flags(self.document, dict);
        let annotation_flags = WidgetAnnotationFlags::from_raw(raw_flags as u32);

        let mk = optional_dict(self.document, dict.get(b"MK").ok());
        let rotation = mk
            .and_then(|mk| resolve_opt(self.document, mk.get(b"R").ok()))
            .and_then(|v| v.as_i64().ok())
            .or_else(|| {
                resolve_opt(self.document, dict.get(b"Rotate").ok()).and_then(|v| v.as_i64().ok())
            })
            .map(|angle| angle.rem_euclid(360))
            .filter(|angle| matches!(angle, 0 | 90 | 180 | 270))
            .unwrap_or(0);

        let caption = mk.and_then(|mk| read_dict_text(self.document, mk, b"CA"));
        let border_color = mk.and_then(|mk| read_color_array(self.document, mk, b"BC"));
        let background_color = mk
            .and_then(|mk| read_color_array(self.document, mk, b"BG"))
            .or_else(|| read_color_array(self.document, dict, b"IC"));
        let border_width = read_border_width(self.document, dict);

        let appearance_state = resolve_opt(self.document, dict.get(b"AS").ok())
            .and_then(|obj| obj.as_name().ok())
            .map(|name| String::from_utf8_lossy(name).into_owned());

        let normal_appearance = read_normal_appearance_info(self.document, dict);
        let on_state = match &normal_appearance {
            NormalAppearanceInfo::States(states) => {
                states.iter().find(|s| s.as_str() != "Off").cloned()
            }
            _ => None,
        };

        let struct_parent = resolve_opt(self.document, dict.get(b"StructParent").ok())
            .and_then(|obj| obj.as_i64().ok());

        let actions = read_actions(self.document, dict);

        FormWidget {
            location,
            page_index,
            annot_index,
            rect,
            annotation_flags,
            rotation,
            appearance_state,
            normal_appearance,
            on_state: on_state.clone(),
            export_value: on_state,
            is_selected: false,
            caption,
            border_color,
            background_color,
            border_width,
            struct_parent,
            actions,
        }
    }

    fn decode_text_field(&self, attrs: &InheritedAttrs<'a>) -> TextFieldData {
        let (value, value_from_stream) = attrs
            .value
            .map(|obj| read_text_or_stream(self.document, obj))
            .unwrap_or_else(|| (String::new(), false));
        let default_value = attrs
            .default_value
            .map(|obj| read_text_or_stream(self.document, obj).0);
        let rich_text_value = attrs
            .rich_text_value
            .map(|obj| read_text_or_stream(self.document, obj).0);
        let default_style = attrs.default_style.and_then(pdf_string_to_text);

        let raw = attrs.field_flags;
        let multiline = (raw & FF_MULTILINE) != 0;
        let password = (raw & FF_PASSWORD) != 0;
        let file_select = (raw & FF_FILE_SELECT) != 0;
        let do_not_spell_check = (raw & FF_DO_NOT_SPELL_CHECK) != 0;
        let do_not_scroll = (raw & FF_DO_NOT_SCROLL) != 0;
        let comb_flag = (raw & FF_COMB) != 0;
        let rich_text = (raw & FF_RICH_TEXT) != 0;
        let comb = comb_flag
            && attrs.max_len.is_some_and(|n| n > 0)
            && !multiline
            && !password
            && !file_select;

        TextFieldData {
            value,
            value_from_stream,
            default_value,
            rich_text_value,
            default_style,
            max_len: attrs.max_len,
            multiline,
            password,
            file_select,
            do_not_spell_check,
            do_not_scroll,
            comb,
            rich_text,
        }
    }

    fn decode_button_field(
        &self,
        attrs: &InheritedAttrs<'a>,
        widgets: &mut [FormWidget],
    ) -> FormFieldKind {
        let raw = attrs.field_flags;
        if (raw & FF_PUSHBUTTON) != 0 {
            let caption = widgets.iter().find_map(|w| w.caption.clone());
            let action_kind = attrs
                .actions
                .action_kind
                .clone()
                .or_else(|| widgets.iter().find_map(|w| w.actions.action_kind.clone()));
            return FormFieldKind::PushButton(PushButtonData {
                caption,
                action_kind,
            });
        }

        let opt_values = read_button_opt_values(self.document, attrs.options);
        let field_value = attrs.value.and_then(object_as_name_or_text);
        let default_value = attrs.default_value.and_then(object_as_name_or_text);

        for (kid_index, widget) in widgets.iter_mut().enumerate() {
            if let Some(opt_value) = opt_values.get(kid_index) {
                widget.export_value = Some(opt_value.clone());
            } else if widget.export_value.is_none() {
                widget.export_value = widget
                    .appearance_state
                    .as_ref()
                    .filter(|state| state.as_str() != "Off")
                    .cloned();
            }
        }

        if (raw & FF_RADIO) != 0 {
            let no_toggle_to_off = (raw & FF_NO_TOGGLE_TO_OFF) != 0;
            let radios_in_unison = (raw & FF_RADIOS_IN_UNISON) != 0;
            resolve_radio_selection(
                widgets,
                field_value.as_deref(),
                &opt_values,
                radios_in_unison,
            );
            let selected_widget_index = widgets.iter().position(|w| w.is_selected);
            let selected_value = selected_widget_index.and_then(|idx| {
                widgets[idx]
                    .export_value
                    .clone()
                    .or_else(|| widgets[idx].on_state.clone())
                    .or_else(|| field_value.clone())
            });
            return FormFieldKind::RadioGroup(RadioGroupData {
                selected_widget_index,
                selected_value,
                default_value,
                no_toggle_to_off,
                radios_in_unison,
                opt_values,
            });
        }

        // Check box
        let primary_export = opt_values
            .first()
            .cloned()
            .or_else(|| widgets.iter().find_map(|w| w.export_value.clone()))
            .or_else(|| widgets.iter().find_map(|w| w.on_state.clone()))
            .unwrap_or_else(|| "Yes".to_string());

        for widget in widgets.iter_mut() {
            if widget.export_value.is_none() {
                widget.export_value = Some(primary_export.clone());
            }
        }

        match field_value.as_deref() {
            Some("Off") => {
                for widget in widgets.iter_mut() {
                    widget.is_selected = false;
                }
            }
            Some(v) => {
                let any_specific_match = widgets.iter().any(|w| {
                    w.export_value.as_deref() == Some(v) || w.on_state.as_deref() == Some(v)
                });
                if any_specific_match {
                    for widget in widgets.iter_mut() {
                        widget.is_selected = widget.export_value.as_deref() == Some(v)
                            || widget.on_state.as_deref() == Some(v);
                    }
                } else if let Some(idx) = (!opt_values.is_empty())
                    .then(|| v.parse::<usize>().ok())
                    .flatten()
                    .filter(|&idx| idx < widgets.len())
                {
                    let target = opt_values.get(idx);
                    for (i, widget) in widgets.iter_mut().enumerate() {
                        widget.is_selected = opt_values.get(i) == target;
                    }
                } else {
                    for widget in widgets.iter_mut() {
                        widget.is_selected = true;
                    }
                }
            }
            None => {
                for widget in widgets.iter_mut() {
                    widget.is_selected = widget
                        .appearance_state
                        .as_deref()
                        .is_some_and(|state| state != "Off");
                }
            }
        }

        let checked = if widgets.is_empty() {
            field_value.as_deref().is_some_and(|v| v != "Off")
        } else {
            widgets.iter().any(|w| w.is_selected)
        };

        let value = if checked {
            field_value.unwrap_or_else(|| primary_export.clone())
        } else {
            "Off".to_string()
        };

        FormFieldKind::CheckBox(CheckBoxData {
            checked,
            value,
            default_value,
            export_value: primary_export,
            opt_values,
        })
    }

    fn decode_choice_field(&self, attrs: &InheritedAttrs<'a>) -> ChoiceFieldData {
        let raw = attrs.field_flags;
        let combo = (raw & FF_COMBO) != 0;
        let editable = combo && (raw & FF_EDIT) != 0;
        let sort = (raw & FF_SORT) != 0;
        let multi_select = (raw & FF_MULTI_SELECT) != 0;
        let do_not_spell_check = (raw & FF_DO_NOT_SPELL_CHECK) != 0;
        let commit_on_sel_change = (raw & FF_COMMIT_ON_SEL_CHANGE) != 0;

        let options = read_choice_options(self.document, attrs.options);
        let raw_values = read_choice_value_list(self.document, attrs.value);
        let default_values = read_choice_value_list(self.document, attrs.default_value);
        let raw_indices =
            read_choice_index_list(self.document, attrs.selected_indices, options.len());

        let (selected_indices, selected_values) = if !raw_indices.is_empty() {
            if multi_select {
                let values = raw_indices
                    .iter()
                    .map(|&idx| options[idx].export_value.clone())
                    .collect();
                (raw_indices, values)
            } else {
                let idx = raw_indices[0];
                let opt = &options[idx];
                // Editable combo with a custom /V string overrides stale /I.
                if editable
                    && raw_values
                        .first()
                        .is_some_and(|v| v != &opt.export_value && v != &opt.display_value)
                {
                    (Vec::new(), vec![raw_values[0].clone()])
                } else {
                    (vec![idx], vec![opt.export_value.clone()])
                }
            }
        } else if !raw_values.is_empty() {
            let mut indices = Vec::new();
            let values = if multi_select {
                raw_values
            } else {
                vec![raw_values[0].clone()]
            };
            for val in &values {
                if let Some(pos) = options
                    .iter()
                    .position(|opt| &opt.export_value == val)
                    .or_else(|| options.iter().position(|opt| &opt.display_value == val))
                {
                    if !indices.contains(&pos) {
                        indices.push(pos);
                    }
                }
            }
            (indices, values)
        } else {
            (Vec::new(), Vec::new())
        };

        ChoiceFieldData {
            combo,
            editable,
            sort,
            multi_select,
            do_not_spell_check,
            commit_on_sel_change,
            options,
            selected_indices,
            selected_values,
            default_values,
            top_index: attrs.top_index,
        }
    }

    fn decode_signature_field(
        &self,
        field_dict: &'a Dictionary,
        attrs: &InheritedAttrs<'a>,
    ) -> SignatureFieldData {
        let sig_dict = attrs.value.and_then(|v| v.as_dict().ok());
        let byte_range_present = sig_dict.is_some_and(|d| d.has(b"ByteRange"));
        let signed = sig_dict.is_some_and(|d| is_signature_value_dict(self.document, d));
        let signer_name = sig_dict.and_then(|d| read_dict_text(self.document, d, b"Name"));
        let signing_time = sig_dict.and_then(|d| read_dict_text(self.document, d, b"M"));
        let reason = sig_dict.and_then(|d| read_dict_text(self.document, d, b"Reason"));
        let location = sig_dict.and_then(|d| read_dict_text(self.document, d, b"Location"));
        let sub_filter = sig_dict
            .and_then(|d| resolve_opt(self.document, d.get(b"SubFilter").ok()))
            .and_then(|obj| obj.as_name().ok())
            .map(|name| String::from_utf8_lossy(name).into_owned());

        // Check FieldMDP inside /V /Reference first, then field /Lock dictionary.
        let lock = sig_dict
            .and_then(|d| read_field_mdp_lock(self.document, d))
            .or_else(|| read_signature_lock_dict(self.document, field_dict.get(b"Lock").ok()));

        SignatureFieldData {
            signed,
            signer_name,
            signing_time,
            reason,
            location,
            sub_filter,
            byte_range_present,
            lock,
        }
    }
}

fn resolve_radio_selection(
    widgets: &mut [FormWidget],
    field_value: Option<&str>,
    opt_values: &[String],
    radios_in_unison: bool,
) {
    match field_value {
        Some("Off") => {
            for w in widgets {
                w.is_selected = false;
            }
        }
        Some(value) => {
            // 1. Numeric index into /Opt (Acrobat writes /V /0, /V /1, ... when /Opt is present).
            if !opt_values.is_empty() {
                if let Ok(index) = value.parse::<usize>() {
                    if index < widgets.len() {
                        if radios_in_unison {
                            let target = opt_values.get(index);
                            for (i, w) in widgets.iter_mut().enumerate() {
                                w.is_selected = opt_values.get(i) == target;
                            }
                        } else {
                            widgets[index].is_selected = true;
                        }
                        return;
                    }
                }
            }

            // 2. Match against export_value (which incorporates /Opt) or on_state.
            let mut matched: Vec<usize> = widgets
                .iter()
                .enumerate()
                .filter_map(|(i, w)| {
                    let export_hit = w.export_value.as_deref() == Some(value);
                    let state_hit = w.on_state.as_deref() == Some(value);
                    (export_hit || state_hit).then_some(i)
                })
                .collect();

            if matched.len() > 1 && !radios_in_unison {
                // Disambiguate duplicate on-state names using widget /AS.
                let as_matched: Vec<usize> = matched
                    .iter()
                    .copied()
                    .filter(|&i| {
                        widgets[i]
                            .appearance_state
                            .as_deref()
                            .is_some_and(|s| s != "Off")
                    })
                    .collect();
                if !as_matched.is_empty() {
                    matched = vec![as_matched[0]];
                } else {
                    matched.truncate(1);
                }
            }

            for i in matched {
                widgets[i].is_selected = true;
            }
        }
        None => {
            // Fall back to widget /AS when /V is omitted.
            for w in widgets.iter_mut() {
                if w.appearance_state
                    .as_deref()
                    .is_some_and(|state| state != "Off")
                {
                    w.is_selected = true;
                    if !radios_in_unison {
                        break;
                    }
                }
            }
        }
    }
}

fn apply_signature_locks(
    fields: &mut [FormField],
    locks: &[SignatureLock],
    doc_mdp: Option<DocMdpPermission>,
) {
    let lock_all = doc_mdp == Some(DocMdpPermission::NoChanges)
        || locks
            .iter()
            .any(|lock| lock.action == SignatureLockAction::All);

    if lock_all {
        for field in fields {
            field.locked_by_signature = true;
        }
        return;
    }

    for field in fields {
        for lock in locks {
            let matches_list = lock.fields.iter().any(|target| {
                field.full_name == *target
                    || field
                        .full_name
                        .strip_prefix(target.as_str())
                        .is_some_and(|rest| rest.starts_with('.'))
            });
            let locked = match lock.action {
                SignatureLockAction::All => true,
                SignatureLockAction::Include => matches_list,
                SignatureLockAction::Exclude => !matches_list,
            };
            if locked {
                field.locked_by_signature = true;
                break;
            }
        }
    }
}

fn record_duplicate_field_name_diagnostics(
    fields: &[FormField],
    diagnostics: &mut Vec<FormDiagnostic>,
) {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut reported: HashSet<&str> = HashSet::new();
    for field in fields {
        if field.full_name.is_empty() {
            continue;
        }
        if !seen.insert(field.full_name.as_str()) && reported.insert(field.full_name.as_str()) {
            diagnostics.push(FormDiagnostic::DuplicateFieldName {
                full_name: field.full_name.clone(),
            });
        }
    }
}

fn classify_xfa(
    document: &impl PdfObjectSource,
    catalog: &Dictionary,
    acro_form: Option<&Dictionary>,
    fields: &[FormField],
) -> XfaKind {
    let has_xfa = acro_form
        .and_then(|form| resolve_opt(document, form.get(b"XFA").ok()))
        .is_some_and(|obj| !matches!(obj, Object::Null));
    if !has_xfa {
        return XfaKind::None;
    }
    let needs_rendering = resolve_opt(document, catalog.get(b"NeedsRendering").ok())
        .and_then(|obj| obj.as_bool().ok())
        .unwrap_or(false);
    let has_interactive_field = fields.iter().any(|field| match &field.kind {
        FormFieldKind::Signature(_) => field.widgets.iter().any(|w| {
            w.rect
                .is_some_and(|[x1, y1, x2, y2]| (x2 - x1) > 0.0 || (y2 - y1) > 0.0)
        }),
        _ => true,
    });
    if needs_rendering || !has_interactive_field {
        XfaKind::Pure
    } else {
        XfaKind::Hybrid
    }
}

fn read_calculation_order(
    document: &impl PdfObjectSource,
    acro_form: Option<&Dictionary>,
) -> (Vec<String>, HashSet<ObjectId>) {
    let mut refs = Vec::new();
    let mut ids = HashSet::new();
    let Some(Object::Array(items)) =
        acro_form.and_then(|form| resolve_opt(document, form.get(b"CO").ok()))
    else {
        return (refs, ids);
    };
    for item in items.iter().take(MAX_FORM_NODES) {
        if let Some((Some(id), _)) = resolve_with_id(document, item) {
            if ids.insert(id) {
                refs.push(format_pdf_object_ref(id));
            }
        }
    }
    (refs, ids)
}

fn read_doc_mdp(
    document: &impl PdfObjectSource,
    catalog: &Dictionary,
) -> (Option<DocMdpPermission>, bool) {
    let Some(perms) = optional_dict(document, catalog.get(b"Perms").ok()) else {
        return (None, false);
    };
    let Some(sig_dict) = optional_dict(document, perms.get(b"DocMDP").ok()) else {
        return (None, false);
    };
    let is_sig = is_signature_value_dict(document, sig_dict);
    let mut permission = None;
    if let Some(Object::Array(refs)) = resolve_opt(document, sig_dict.get(b"Reference").ok()) {
        for item in refs {
            let Some(ref_dict) = optional_dict(document, Some(item)) else {
                continue;
            };
            let is_doc_mdp = resolve_opt(document, ref_dict.get(b"TransformMethod").ok())
                .and_then(|obj| obj.as_name().ok())
                == Some(b"DocMDP");
            if !is_doc_mdp {
                continue;
            }
            let p = optional_dict(document, ref_dict.get(b"TransformParams").ok())
                .and_then(|params| resolve_opt(document, params.get(b"P").ok()))
                .and_then(|obj| obj.as_i64().ok())
                .unwrap_or(2);
            permission = Some(match p {
                1 => DocMdpPermission::NoChanges,
                2 => DocMdpPermission::FormFillAndSign,
                3 => DocMdpPermission::FormFillSignAndAnnotate,
                other => DocMdpPermission::Unknown(other),
            });
            break;
        }
    }
    (permission, is_sig)
}

fn detect_document_scripts(document: &impl PdfObjectSource, catalog: &Dictionary) -> bool {
    if let Some(open_action) = optional_dict(document, catalog.get(b"OpenAction").ok()) {
        if action_chain_has_javascript(document, open_action) {
            return true;
        }
    }
    if let Some(aa) = optional_dict(document, catalog.get(b"AA").ok()) {
        for (_, val) in aa.iter() {
            if let Some(act) = optional_dict(document, Some(val)) {
                if action_chain_has_javascript(document, act) {
                    return true;
                }
            }
        }
    }
    if let Some(names) = optional_dict(document, catalog.get(b"Names").ok()) {
        if let Some(js_tree) = optional_dict(document, names.get(b"JavaScript").ok()) {
            if name_tree_has_entries(document, js_tree) {
                return true;
            }
        }
    }
    false
}

fn name_tree_has_entries(document: &impl PdfObjectSource, root: &Dictionary) -> bool {
    let mut stack = vec![root];
    let mut seen_ids = HashSet::new();
    let mut visits = 0usize;
    while let Some(node) = stack.pop() {
        visits += 1;
        if visits > MAX_FORM_NODES {
            return true;
        }
        if let Some(Object::Array(names)) = resolve_opt(document, node.get(b"Names").ok()) {
            if !names.is_empty() {
                return true;
            }
        }
        if let Some(Object::Array(kids)) = resolve_opt(document, node.get(b"Kids").ok()) {
            for kid in kids {
                if let Some((kid_id, Object::Dictionary(kid_dict))) = resolve_with_id(document, kid)
                {
                    if kid_id.is_none_or(|id| seen_ids.insert(id)) {
                        stack.push(kid_dict);
                    }
                }
            }
        }
    }
    false
}

fn read_actions(document: &impl PdfObjectSource, dict: &Dictionary) -> FieldActions {
    let mut actions = FieldActions::default();

    if let Some(act) = optional_dict(document, dict.get(b"A").ok()) {
        actions.action_kind = classify_action(document, act);
        if action_chain_has_javascript(document, act) {
            actions.has_javascript = true;
        }
    }

    if let Some(aa) = optional_dict(document, dict.get(b"AA").ok()) {
        for (key, value) in aa.iter() {
            let Some(act) = optional_dict(document, Some(value)) else {
                continue;
            };
            match key.as_slice() {
                b"C" => actions.has_calculate = true,
                b"V" => actions.has_validate = true,
                b"F" => actions.has_format = true,
                b"K" => actions.has_keystroke = true,
                _ => actions.has_other_additional_actions = true,
            }
            if action_chain_has_javascript(document, act) {
                actions.has_javascript = true;
            }
        }
    }

    actions
}

fn classify_action(document: &impl PdfObjectSource, dict: &Dictionary) -> Option<WidgetActionKind> {
    let name = resolve_opt(document, dict.get(b"S").ok()).and_then(|obj| obj.as_name().ok())?;
    Some(match name {
        b"JavaScript" => WidgetActionKind::JavaScript,
        b"SubmitForm" => WidgetActionKind::SubmitForm,
        b"ResetForm" => WidgetActionKind::ResetForm,
        b"ImportData" => WidgetActionKind::ImportData,
        b"GoTo" => WidgetActionKind::GoTo,
        b"GoToR" => WidgetActionKind::GoToR,
        b"URI" => WidgetActionKind::Uri,
        b"SetOCGState" => WidgetActionKind::SetOcgState,
        b"Named" => {
            let named = resolve_opt(document, dict.get(b"N").ok())
                .and_then(|obj| obj.as_name().ok())
                .map(|n| String::from_utf8_lossy(n).into_owned())
                .unwrap_or_default();
            WidgetActionKind::Named(named)
        }
        other => WidgetActionKind::Other(String::from_utf8_lossy(other).into_owned()),
    })
}

fn action_chain_has_javascript(document: &impl PdfObjectSource, start: &Dictionary) -> bool {
    let mut stack = vec![start];
    let mut seen_ids = HashSet::new();
    let mut steps = 0usize;

    while let Some(act) = stack.pop() {
        steps += 1;
        if steps > MAX_ACTION_CHAIN {
            break;
        }
        let is_js = resolve_opt(document, act.get(b"S").ok()).and_then(|obj| obj.as_name().ok())
            == Some(b"JavaScript")
            || act.has(b"JS");
        if is_js {
            return true;
        }
        let Some(next) = resolve_opt(document, act.get(b"Next").ok()) else {
            continue;
        };
        match next {
            Object::Dictionary(next_dict) => {
                if let Ok(next_id) = act.get(b"Next").and_then(Object::as_reference) {
                    if !seen_ids.insert(next_id) {
                        continue;
                    }
                }
                stack.push(next_dict);
            }
            Object::Array(items) => {
                for item in items {
                    if let Some((id, Object::Dictionary(next_dict))) =
                        resolve_with_id(document, item)
                    {
                        if id.is_none_or(|id| seen_ids.insert(id)) {
                            stack.push(next_dict);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn collect_struct_tree_widget_order(
    document: &impl PdfObjectSource,
    catalog: &Dictionary,
) -> HashMap<ObjectId, usize> {
    let mut order = HashMap::new();
    let Some(root) = optional_dict(document, catalog.get(b"StructTreeRoot").ok()) else {
        return order;
    };
    let Ok(kids) = root.get(b"K") else {
        return order;
    };

    let mut stack: Vec<(&Object, usize)> = vec![(kids, 0)];
    let mut seen_elems = HashSet::new();
    let mut visited = 0usize;
    let mut rank = 0usize;

    while let Some((obj, depth)) = stack.pop() {
        if depth > MAX_STRUCT_TREE_DEPTH || visited >= MAX_STRUCT_TREE_NODES {
            break;
        }
        visited += 1;
        let Some((id, resolved)) = resolve_with_id(document, obj) else {
            continue;
        };
        match resolved {
            Object::Array(items) => {
                for item in items.iter().rev() {
                    stack.push((item, depth + 1));
                }
            }
            Object::Dictionary(dict) => {
                if let Some(elem_id) = id {
                    if !seen_elems.insert(elem_id) {
                        continue;
                    }
                }
                let is_objr = resolve_opt(document, dict.get(b"Type").ok())
                    .and_then(|v| v.as_name().ok())
                    == Some(b"OBJR");
                if is_objr {
                    if let Ok(target) = dict.get(b"Obj") {
                        if let Some((Some(target_id), _)) = resolve_with_id(document, target) {
                            order.entry(target_id).or_insert_with(|| {
                                let r = rank;
                                rank += 1;
                                r
                            });
                        }
                    }
                } else if let Ok(child_k) = dict.get(b"K") {
                    stack.push((child_k, depth + 1));
                }
            }
            _ => {}
        }
    }

    order
}

#[derive(Clone, Copy)]
struct PageWidgetEntry {
    wref: WidgetRef,
    annot_index: usize,
    rect: Option<[f64; 4]>,
    object_id: Option<ObjectId>,
}

fn build_form_pages(
    pages_info: &[PageInfo],
    fields: &[FormField],
    widget_object_ids: &[Vec<Option<ObjectId>>],
    struct_order: &HashMap<ObjectId, usize>,
) -> Vec<FormPage> {
    let mut per_page: Vec<Vec<PageWidgetEntry>> = vec![Vec::new(); pages_info.len()];

    for (field_index, field) in fields.iter().enumerate() {
        for (widget_index, widget) in field.widgets.iter().enumerate() {
            let Some(page_index) = widget.page_index else {
                continue;
            };
            let Some(bucket) = per_page.get_mut(page_index as usize) else {
                continue;
            };
            let annot_index = widget.annot_index.unwrap_or(usize::MAX);
            let object_id = widget_object_ids
                .get(field_index)
                .and_then(|v| v.get(widget_index))
                .copied()
                .flatten();
            bucket.push(PageWidgetEntry {
                wref: WidgetRef {
                    field_index,
                    widget_index,
                },
                annot_index,
                rect: widget.rect,
                object_id,
            });
        }
    }

    pages_info
        .iter()
        .zip(per_page)
        .map(|(page, mut entries)| {
            let tab_widgets = match page.tab_order {
                PageTabOrder::Annotations | PageTabOrder::Widget | PageTabOrder::Unspecified => {
                    entries.sort_by_key(|entry| {
                        (
                            entry.annot_index,
                            entry.wref.field_index,
                            entry.wref.widget_index,
                        )
                    });
                    entries.into_iter().map(|entry| entry.wref).collect()
                }
                PageTabOrder::Structure => {
                    entries.sort_by_key(|entry| {
                        let rank = entry
                            .object_id
                            .and_then(|id| struct_order.get(&id).copied())
                            .unwrap_or(usize::MAX);
                        (
                            rank,
                            entry.annot_index,
                            entry.wref.field_index,
                            entry.wref.widget_index,
                        )
                    });
                    entries.into_iter().map(|entry| entry.wref).collect()
                }
                PageTabOrder::Row => sort_visual_grid(entries, page, true),
                PageTabOrder::Column => sort_visual_grid(entries, page, false),
            };
            FormPage {
                page_index: page.page_index,
                tab_order: page.tab_order,
                tab_widgets,
            }
        })
        .collect()
}

#[derive(Clone, Copy)]
struct VisualEntry {
    wref: WidgetRef,
    annot_index: usize,
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

fn project_visual_box(rect: [f64; 4], view: PdfRect, rotation: i64) -> [f64; 4] {
    let [x1, y1, x2, y2] = rect;
    match rotation.rem_euclid(360) {
        90 => [y1 - view.y1, x1 - view.x1, y2 - view.y1, x2 - view.x1],
        180 => [view.x2 - x2, y1 - view.y1, view.x2 - x1, y2 - view.y1],
        270 => [view.y2 - y2, view.x2 - x2, view.y2 - y1, view.x2 - x1],
        _ => [x1 - view.x1, view.y2 - y2, x2 - view.x1, view.y2 - y1],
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
    let mut positioned = Vec::new();
    let mut unpositioned = Vec::new();

    for entry in entries {
        if let Some(rect) = entry.rect {
            let [left, top, right, bottom] = project_visual_box(rect, view, page.rotation);
            positioned.push(VisualEntry {
                wref: entry.wref,
                annot_index: entry.annot_index,
                left,
                top,
                right,
                bottom,
            });
        } else {
            unpositioned.push((entry.wref, entry.annot_index));
        }
    }

    if by_row {
        positioned.sort_by(|a, b| {
            a.top
                .total_cmp(&b.top)
                .then_with(|| a.left.total_cmp(&b.left))
                .then_with(|| a.annot_index.cmp(&b.annot_index))
        });
    } else {
        positioned.sort_by(|a, b| {
            a.left
                .total_cmp(&b.left)
                .then_with(|| a.top.total_cmp(&b.top))
                .then_with(|| a.annot_index.cmp(&b.annot_index))
        });
    }

    let mut result = Vec::with_capacity(positioned.len() + unpositioned.len());
    let mut idx = 0;
    while idx < positioned.len() {
        let anchor = positioned[idx];
        let mut band = vec![anchor];
        idx += 1;
        while idx < positioned.len() {
            let candidate = positioned[idx];
            let same_band = if by_row {
                let a_cy = 0.5 * (anchor.top + anchor.bottom);
                let c_cy = 0.5 * (candidate.top + candidate.bottom);
                (c_cy >= anchor.top && c_cy <= anchor.bottom)
                    && (a_cy >= candidate.top && a_cy <= candidate.bottom)
            } else {
                let a_cx = 0.5 * (anchor.left + anchor.right);
                let c_cx = 0.5 * (candidate.left + candidate.right);
                (c_cx >= anchor.left && c_cx <= anchor.right)
                    && (a_cx >= candidate.left && a_cx <= candidate.right)
            };
            if same_band {
                band.push(candidate);
                idx += 1;
            } else {
                break;
            }
        }
        if by_row {
            band.sort_by(|a, b| {
                a.left
                    .total_cmp(&b.left)
                    .then_with(|| a.top.total_cmp(&b.top))
                    .then_with(|| a.annot_index.cmp(&b.annot_index))
            });
        } else {
            band.sort_by(|a, b| {
                a.top
                    .total_cmp(&b.top)
                    .then_with(|| a.left.total_cmp(&b.left))
                    .then_with(|| a.annot_index.cmp(&b.annot_index))
            });
        }
        result.extend(band.into_iter().map(|entry| entry.wref));
    }

    unpositioned.sort_by_key(|&(wref, annot_idx)| (annot_idx, wref.field_index, wref.widget_index));
    result.extend(unpositioned.into_iter().map(|(wref, _)| wref));
    result
}

// ---------------------------------------------------------------------------
// Low-level bounded PDF object helpers
// ---------------------------------------------------------------------------

fn resolve_with_id<'a>(
    document: &'a impl PdfObjectSource,
    object: &'a Object,
) -> Option<(Option<ObjectId>, &'a Object)> {
    let mut current = object;
    let mut terminal_id = None;
    for _ in 0..PDF_REFERENCE_LIMIT {
        let Ok(id) = current.as_reference() else {
            return Some((terminal_id, current));
        };
        terminal_id = Some(id);
        current = document.stored_object(id)?;
    }
    None
}

fn resolve_opt<'a>(
    document: &'a impl PdfObjectSource,
    object: Option<&'a Object>,
) -> Option<&'a Object> {
    resolve_with_id(document, object?).map(|(_, obj)| obj)
}

fn optional_dict<'a>(
    document: &'a impl PdfObjectSource,
    object: Option<&'a Object>,
) -> Option<&'a Dictionary> {
    resolve_opt(document, object)?.as_dict().ok()
}

fn is_widget_dict(document: &impl PdfObjectSource, dict: &Dictionary) -> bool {
    resolve_opt(document, dict.get(b"Subtype").ok()).and_then(|obj| obj.as_name().ok())
        == Some(b"Widget")
}

fn is_unnamed_widget_kid(document: &impl PdfObjectSource, dict: &Dictionary) -> bool {
    if !is_widget_dict(document, dict) {
        return false;
    }
    let has_t =
        resolve_opt(document, dict.get(b"T").ok()).is_some_and(|obj| !matches!(obj, Object::Null));
    let has_kids = resolve_opt(document, dict.get(b"Kids").ok())
        .and_then(|obj| obj.as_array().ok())
        .is_some_and(|arr| !arr.is_empty());
    !has_t && !has_kids
}

fn resolve_parent_id(document: &impl PdfObjectSource, dict: &Dictionary) -> Option<ObjectId> {
    let parent_obj = dict.get(b"Parent").ok()?;
    let (Some(parent_id), Object::Dictionary(parent_dict)) = resolve_with_id(document, parent_obj)?
    else {
        return None;
    };
    let parent_type =
        resolve_opt(document, parent_dict.get(b"Type").ok()).and_then(|v| v.as_name().ok());
    if matches!(parent_type, Some(b"Page" | b"Pages" | b"Catalog")) {
        return None;
    }
    Some(parent_id)
}

/// Returns ancestors of `start_id` in root-to-parent order (excluding `start_id`).
fn collect_ancestor_chain(
    document: &impl PdfObjectSource,
    start_id: ObjectId,
) -> Vec<(ObjectId, &Dictionary)> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(start_id);
    let mut current_id = start_id;
    for _ in 0..MAX_FORM_DEPTH {
        let Ok(current_dict) = document.dictionary(current_id) else {
            break;
        };
        let Some(parent_id) = resolve_parent_id(document, current_dict) else {
            break;
        };
        if !seen.insert(parent_id) {
            break;
        }
        let Ok(parent_dict) = document.dictionary(parent_id) else {
            break;
        };
        chain.push((parent_id, parent_dict));
        current_id = parent_id;
    }
    chain.reverse();
    chain
}

fn read_dict_text(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    key: &[u8],
) -> Option<String> {
    let resolved = resolve_opt(document, dict.get(key).ok())?;
    pdf_string_to_text(resolved)
}

fn object_as_name_or_text(object: &Object) -> Option<String> {
    match object {
        Object::Name(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        Object::String(_, _) => pdf_string_to_text(object),
        _ => None,
    }
}

fn read_text_or_stream(document: &impl PdfObjectSource, object: &Object) -> (String, bool) {
    match object {
        Object::String(_, _) => (pdf_string_to_text(object).unwrap_or_default(), false),
        Object::Stream(stream) => {
            let bytes = decode_bounded_stream(document, stream);
            let text = pdf_string_to_text(&Object::String(bytes, StringFormat::Literal))
                .unwrap_or_default();
            (text, true)
        }
        _ => (String::new(), false),
    }
}

fn decode_bounded_stream(document: &impl PdfObjectSource, stream: &Stream) -> Vec<u8> {
    let mut cloned = stream.clone();
    if let Ok(filter) = stream.dict.get(b"Filter") {
        if let Some(resolved) = resolve_opt(document, Some(filter)) {
            let resolved_filter = match resolved {
                Object::Array(items) => Object::Array(
                    items
                        .iter()
                        .map(|item| {
                            resolve_opt(document, Some(item))
                                .cloned()
                                .unwrap_or_else(|| item.clone())
                        })
                        .collect(),
                ),
                other => other.clone(),
            };
            cloned.dict.set(b"Filter", resolved_filter);
        }
    }
    if let Ok(parms) = stream.dict.get(b"DecodeParms") {
        if let Some(resolved) = resolve_opt(document, Some(parms)) {
            cloned.dict.set(b"DecodeParms", resolved.clone());
        }
    }
    decompressed_stream_with_limit(&cloned, MAX_FORM_TEXT_BYTES).unwrap_or_else(|_| {
        let len = stream.content.len().min(MAX_FORM_TEXT_BYTES);
        stream.content[..len].to_vec()
    })
}

fn read_default_appearance(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> Option<FormDefaultAppearance> {
    let resolved = resolve_opt(document, dict.get(b"DA").ok())?;
    let bytes = resolved.as_str().ok()?;
    let raw = String::from_utf8_lossy(bytes).into_owned();
    let Some(parsed) = parse_default_appearance_bytes(bytes) else {
        return Some(FormDefaultAppearance {
            raw,
            font_name: None,
            font_size: None,
            fill_color: None,
            stroke_color: None,
            malformed: true,
        });
    };
    Some(FormDefaultAppearance {
        raw,
        font_name: parsed
            .da
            .font
            .map(|f| String::from_utf8_lossy(&f).into_owned()),
        font_size: parsed.da.size,
        fill_color: parsed.da.fill,
        stroke_color: parsed.da.stroke,
        malformed: parsed.has_malformed_tf,
    })
}

fn read_normal_appearance_info(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> NormalAppearanceInfo {
    let Some(ap) = optional_dict(document, dict.get(b"AP").ok()) else {
        return NormalAppearanceInfo::None;
    };
    let Some(normal) = resolve_opt(document, ap.get(b"N").ok()) else {
        return NormalAppearanceInfo::None;
    };
    match normal {
        Object::Stream(_) => NormalAppearanceInfo::SingleStream,
        Object::Dictionary(states_dict) => {
            let mut states: Vec<String> = states_dict
                .iter()
                .map(|(k, _)| String::from_utf8_lossy(k).into_owned())
                .collect();
            states.sort();
            NormalAppearanceInfo::States(states)
        }
        _ => NormalAppearanceInfo::None,
    }
}

fn read_color_array(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    key: &[u8],
) -> Option<Vec<f64>> {
    let arr = resolve_opt(document, dict.get(key).ok())?.as_array().ok()?;
    if !matches!(arr.len(), 1 | 3 | 4) {
        return None;
    }
    let mut values = Vec::with_capacity(arr.len());
    for item in arr {
        let resolved = resolve_opt(document, Some(item))?;
        let n = object_to_f64(resolved).ok()?;
        if !n.is_finite() || !(0.0..=1.0).contains(&n) {
            return None;
        }
        values.push(n);
    }
    Some(values)
}

fn read_border_width(document: &impl PdfObjectSource, dict: &Dictionary) -> Option<f64> {
    if let Some(bs) = optional_dict(document, dict.get(b"BS").ok()) {
        if let Some(w) = resolve_opt(document, bs.get(b"W").ok())
            .and_then(|obj| object_to_f64(obj).ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            return Some(w);
        }
    }
    if let Some(Object::Array(border)) = resolve_opt(document, dict.get(b"Border").ok()) {
        if let Some(w) = border
            .get(2)
            .and_then(|obj| resolve_opt(document, Some(obj)))
            .and_then(|obj| object_to_f64(obj).ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            return Some(w);
        }
    }
    None
}

fn read_button_opt_values(
    document: &impl PdfObjectSource,
    opt_obj: Option<&Object>,
) -> Vec<String> {
    let Some(Object::Array(items)) = opt_obj else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| resolve_opt(document, Some(item)).and_then(pdf_string_to_text))
        .collect()
}

fn read_choice_options(
    document: &impl PdfObjectSource,
    opt_obj: Option<&Object>,
) -> Vec<ChoiceOption> {
    let Some(Object::Array(items)) = opt_obj else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(resolved) = resolve_opt(document, Some(item)) else {
            continue;
        };
        match resolved {
            Object::String(_, _) => {
                if let Some(text) = pdf_string_to_text(resolved) {
                    out.push(ChoiceOption {
                        export_value: text.clone(),
                        display_value: text,
                    });
                }
            }
            Object::Array(pair) if !pair.is_empty() => {
                let export = resolve_opt(document, pair.first())
                    .and_then(pdf_string_to_text)
                    .unwrap_or_default();
                let display = resolve_opt(document, pair.get(1))
                    .and_then(pdf_string_to_text)
                    .unwrap_or_else(|| export.clone());
                out.push(ChoiceOption {
                    export_value: export,
                    display_value: display,
                });
            }
            _ => {}
        }
    }
    out
}

fn read_choice_value_list(
    document: &impl PdfObjectSource,
    val_obj: Option<&Object>,
) -> Vec<String> {
    let Some(obj) = val_obj else {
        return Vec::new();
    };
    match obj {
        Object::String(_, _) => pdf_string_to_text(obj).into_iter().collect(),
        Object::Array(items) => items
            .iter()
            .filter_map(|item| resolve_opt(document, Some(item)).and_then(pdf_string_to_text))
            .collect(),
        _ => Vec::new(),
    }
}

fn read_choice_index_list(
    document: &impl PdfObjectSource,
    idx_obj: Option<&Object>,
    option_count: usize,
) -> Vec<usize> {
    let Some(Object::Array(items)) = idx_obj else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(Object::Integer(i)) = resolve_opt(document, Some(item)) else {
            continue;
        };
        if let Ok(idx) = usize::try_from(*i) {
            if idx < option_count && !out.contains(&idx) {
                out.push(idx);
            }
        }
    }
    out
}

fn is_signature_value_dict(document: &impl PdfObjectSource, dict: &Dictionary) -> bool {
    let is_sig_type = resolve_opt(document, dict.get(b"Type").ok())
        .and_then(|obj| obj.as_name().ok())
        == Some(b"Sig");
    let has_sig_entries = dict.has(b"ByteRange") && dict.has(b"Contents");
    is_sig_type || has_sig_entries
}

fn read_field_mdp_lock(
    document: &impl PdfObjectSource,
    sig_dict: &Dictionary,
) -> Option<SignatureLock> {
    let Object::Array(refs) = resolve_opt(document, sig_dict.get(b"Reference").ok())? else {
        return None;
    };
    for item in refs {
        let Some(ref_dict) = optional_dict(document, Some(item)) else {
            continue;
        };
        let is_field_mdp = resolve_opt(document, ref_dict.get(b"TransformMethod").ok())
            .and_then(|obj| obj.as_name().ok())
            == Some(b"FieldMDP");
        if !is_field_mdp {
            continue;
        }
        if let Some(lock) =
            read_signature_lock_dict(document, ref_dict.get(b"TransformParams").ok())
        {
            return Some(lock);
        }
    }
    None
}

fn read_signature_lock_dict(
    document: &impl PdfObjectSource,
    lock_obj: Option<&Object>,
) -> Option<SignatureLock> {
    let dict = optional_dict(document, lock_obj)?;
    let action_name =
        resolve_opt(document, dict.get(b"Action").ok()).and_then(|obj| obj.as_name().ok())?;
    let action = match action_name {
        b"All" => SignatureLockAction::All,
        b"Include" => SignatureLockAction::Include,
        b"Exclude" => SignatureLockAction::Exclude,
        _ => return None,
    };
    let fields = match resolve_opt(document, dict.get(b"Fields").ok()) {
        Some(Object::Array(items)) => items
            .iter()
            .filter_map(|item| resolve_opt(document, Some(item)).and_then(pdf_string_to_text))
            .collect(),
        _ => Vec::new(),
    };
    Some(SignatureLock { action, fields })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::text_object;
    use flate2::{write::ZlibEncoder, Compression};
    use lopdf::{dictionary, Document};
    use std::io::Write;

    fn make_blank_doc(page_count: usize) -> (Document, ObjectId, Vec<ObjectId>) {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let mut page_ids = Vec::with_capacity(page_count);
        for _ in 0..page_count {
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            });
            page_ids.push(page_id);
        }
        doc.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
                "Count" => page_count as i64,
            },
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        (doc, catalog_id, page_ids)
    }

    fn make_ap_stream(doc: &mut Document) -> ObjectId {
        doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 12.into(), 12.into()],
            },
            b"q Q".to_vec(),
        ))
    }

    fn attach_annots(doc: &mut Document, page_id: ObjectId, annots: Vec<Object>) {
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", Object::Array(annots));
    }

    #[test]
    fn reads_text_field_variants_rtl_unicode_comb_password_and_stream_value() {
        let (mut doc, catalog_id, pages) = make_blank_doc(1);

        // 1. Hierarchical inherited text field with RTL Hebrew/Arabic value in UTF-16BE + /RV
        let rtl_text = "שלום العربية 123";
        let parent_id = doc.add_object(dictionary! {
            "T" => Object::string_literal("applicant"),
            "FT" => "Tx",
            "Q" => 2,
            "DA" => Object::string_literal("/Helv 11 Tf 0.1 0.2 0.3 rg"),
            "Kids" => Vec::<Object>::new(),
        });
        let name_field_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "Parent" => parent_id,
            "T" => Object::string_literal("fullName"),
            "TU" => text_object("שם מלא"),
            "TM" => Object::string_literal("full_name"),
            "Rect" => vec![50.into(), 700.into(), 300.into(), 724.into()],
            "F" => 4, // Print
            "Ff" => (FF_REQUIRED | FF_RICH_TEXT) as i64,
            "V" => text_object(rtl_text),
            "DV" => text_object("ברירת מחדל"),
            "RV" => text_object("<p>שלום</p>"),
            "DS" => Object::string_literal("font: 11pt Helvetica"),
            "MK" => dictionary! {
                "BC" => vec![0.into(), 0.into(), 0.into()],
                "BG" => vec![1.into(), 1.into(), 1.into()],
                "R" => 90,
            },
            "BS" => dictionary! { "W" => 1.5 },
        });
        doc.get_dictionary_mut(parent_id)
            .unwrap()
            .set("Kids", vec![Object::Reference(name_field_id)]);

        // 2. Comb text field with MaxLen=6
        let comb_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Tx",
            "T" => Object::string_literal("zip"),
            "Rect" => vec![50.into(), 650.into(), 200.into(), 670.into()],
            "Ff" => FF_COMB as i64,
            "MaxLen" => 6,
            "V" => Object::string_literal("90210"),
        });

        // 3. Password text field (comb flag set too, must NOT become effective comb per spec)
        let pass_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Tx",
            "T" => Object::string_literal("pin"),
            "Rect" => vec![50.into(), 610.into(), 200.into(), 630.into()],
            "Ff" => (FF_PASSWORD | FF_COMB | FF_DO_NOT_SCROLL) as i64,
            "MaxLen" => 4,
            "V" => Object::string_literal("1234"),
        });

        // 4. Multiline text field with FlateDecode stream-backed /V
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(b"Line one\nLine two").unwrap();
        let compressed = encoder.finish().unwrap();
        let value_stream_id = doc.add_object(Stream::new(
            dictionary! { "Filter" => "FlateDecode" },
            compressed,
        ));
        let notes_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Tx",
            "T" => Object::string_literal("notes"),
            "Rect" => vec![50.into(), 500.into(), 300.into(), 590.into()],
            "Ff" => (FF_MULTILINE | FF_DO_NOT_SPELL_CHECK) as i64,
            "V" => value_stream_id,
        });

        attach_annots(
            &mut doc,
            pages[0],
            vec![
                name_field_id.into(),
                comb_id.into(),
                pass_id.into(),
                notes_id.into(),
            ],
        );

        let acro_id = doc.add_object(dictionary! {
            "NeedAppearances" => true,
            "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
            "Fields" => vec![
                parent_id.into(),
                comb_id.into(),
                pass_id.into(),
                notes_id.into(),
            ],
        });
        doc.get_dictionary_mut(catalog_id)
            .unwrap()
            .set("AcroForm", acro_id);

        let form = read_form_document(&doc).unwrap();
        assert!(form.has_acro_form);
        assert!(form.need_appearances);
        assert_eq!(form.xfa, XfaKind::None);
        assert!(!form.is_signed);
        assert_eq!(form.fields.len(), 4);

        // Verify inherited RTL rich-text field
        let f0 = &form.fields[0];
        assert_eq!(f0.full_name, "applicant.fullName");
        assert_eq!(f0.tooltip.as_deref(), Some("שם מלא"));
        assert_eq!(f0.mapping_name.as_deref(), Some("full_name"));
        assert!(f0.flags.required);
        assert_eq!(f0.alignment, TextAlignment::Right);
        assert_eq!(
            f0.default_appearance
                .as_ref()
                .and_then(|da| da.font_name.as_deref()),
            Some("Helv")
        );
        assert_eq!(
            f0.default_appearance.as_ref().and_then(|da| da.font_size),
            Some(11.0)
        );
        assert_eq!(f0.widgets.len(), 1);
        assert_eq!(f0.widgets[0].rotation, 90);
        assert_eq!(f0.widgets[0].border_width, Some(1.5));
        assert!(f0.widgets[0].annotation_flags.print);
        match &f0.kind {
            FormFieldKind::Text(t) => {
                assert_eq!(t.value, rtl_text);
                assert!(!t.value_from_stream);
                assert_eq!(t.default_value.as_deref(), Some("ברירת מחדל"));
                assert_eq!(t.rich_text_value.as_deref(), Some("<p>שלום</p>"));
                assert!(t.rich_text);
                assert!(!t.comb);
            }
            other => panic!("expected text field, got {other:?}"),
        }

        // Verify comb field
        match &form.fields[1].kind {
            FormFieldKind::Text(t) => {
                assert!(t.comb);
                assert_eq!(t.max_len, Some(6));
                assert_eq!(t.value, "90210");
            }
            other => panic!("expected comb text field, got {other:?}"),
        }

        // Verify password field disables comb
        match &form.fields[2].kind {
            FormFieldKind::Text(t) => {
                assert!(t.password);
                assert!(!t.comb, "password fields must not activate comb mode");
                assert!(t.do_not_scroll);
            }
            other => panic!("expected password field, got {other:?}"),
        }

        // Verify stream-backed /V
        match &form.fields[3].kind {
            FormFieldKind::Text(t) => {
                assert_eq!(t.value, "Line one\nLine two");
                assert!(t.value_from_stream);
                assert!(t.multiline);
                assert!(t.do_not_spell_check);
            }
            other => panic!("expected stream text field, got {other:?}"),
        }
    }

    #[test]
    fn reads_multi_widget_checkbox_and_radio_group_with_opt_and_unison() {
        let (mut doc, catalog_id, pages) = make_blank_doc(2);
        let ap_on = make_ap_stream(&mut doc);
        let ap_off = make_ap_stream(&mut doc);

        // Multi-widget checkbox spanning page 0 and page 1
        let cb_parent = doc.new_object_id();
        let cb_w0 = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "Parent" => cb_parent,
            "Rect" => vec![40.into(), 700.into(), 56.into(), 716.into()],
            "AS" => "Agree",
            "AP" => dictionary! { "N" => dictionary! { "Agree" => ap_on, "Off" => ap_off } },
            "MK" => dictionary! { "CA" => Object::string_literal("4") },
        });
        let cb_w1 = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "Parent" => cb_parent,
            "Rect" => vec![40.into(), 700.into(), 56.into(), 716.into()],
            "AS" => "Agree",
            "AP" => dictionary! { "N" => dictionary! { "Agree" => ap_on, "Off" => ap_off } },
        });
        doc.set_object(
            cb_parent,
            dictionary! {
                "FT" => "Btn",
                "T" => Object::string_literal("agreeTerms"),
                "V" => "Agree",
                "DV" => "Off",
                "Kids" => vec![cb_w0.into(), cb_w1.into()],
            },
        );

        // Radio group with duplicate on-state names (/Yes) disambiguated by /Opt + /V /1
        let radio_parent = doc.new_object_id();
        let r0 = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "Parent" => radio_parent,
            "Rect" => vec![40.into(), 650.into(), 56.into(), 666.into()],
            "AS" => "Off",
            "AP" => dictionary! { "N" => dictionary! { "Yes" => ap_on, "Off" => ap_off } },
        });
        let r1 = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "Parent" => radio_parent,
            "Rect" => vec![100.into(), 650.into(), 116.into(), 666.into()],
            "AS" => "Yes",
            "AP" => dictionary! { "N" => dictionary! { "Yes" => ap_on, "Off" => ap_off } },
        });
        let r2 = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "Parent" => radio_parent,
            "Rect" => vec![160.into(), 650.into(), 176.into(), 666.into()],
            "AS" => "Off",
            "AP" => dictionary! { "N" => dictionary! { "Yes" => ap_on, "Off" => ap_off } },
        });
        doc.set_object(
            radio_parent,
            dictionary! {
                "FT" => "Btn",
                "Ff" => (FF_RADIO | FF_NO_TOGGLE_TO_OFF) as i64,
                "T" => Object::string_literal("shipping"),
                "Opt" => vec![
                    Object::string_literal("Standard"),
                    Object::string_literal("Express"),
                    Object::string_literal("Overnight"),
                ],
                "V" => "1",
                "Kids" => vec![r0.into(), r1.into(), r2.into()],
            },
        );

        // Radio group with RadiosInUnison sharing export value across 2 widgets
        let unison_parent = doc.new_object_id();
        let u0 = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "Parent" => unison_parent,
            "Rect" => vec![40.into(), 600.into(), 56.into(), 616.into()],
            "AS" => "Yes",
            "AP" => dictionary! { "N" => dictionary! { "Yes" => ap_on, "Off" => ap_off } },
        });
        let u1 = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "Parent" => unison_parent,
            "Rect" => vec![100.into(), 600.into(), 116.into(), 616.into()],
            "AS" => "Yes",
            "AP" => dictionary! { "N" => dictionary! { "Yes" => ap_on, "Off" => ap_off } },
        });
        doc.set_object(
            unison_parent,
            dictionary! {
                "FT" => "Btn",
                "Ff" => (FF_RADIO | FF_RADIOS_IN_UNISON) as i64,
                "T" => Object::string_literal("unisonChoice"),
                "V" => "Yes",
                "Kids" => vec![u0.into(), u1.into()],
            },
        );

        attach_annots(
            &mut doc,
            pages[0],
            vec![
                cb_w0.into(),
                r0.into(),
                r1.into(),
                r2.into(),
                u0.into(),
                u1.into(),
            ],
        );
        attach_annots(&mut doc, pages[1], vec![cb_w1.into()]);

        let acro_id = doc.add_object(dictionary! {
            "Fields" => vec![cb_parent.into(), radio_parent.into(), unison_parent.into()],
        });
        doc.get_dictionary_mut(catalog_id)
            .unwrap()
            .set("AcroForm", acro_id);

        let form = read_form_document(&doc).unwrap();
        assert_eq!(form.fields.len(), 3);

        // Multi-page checkbox is ONE logical field with 2 widgets on pages 0 and 1
        let cb = &form.fields[0];
        assert_eq!(cb.widgets.len(), 2);
        assert_eq!(cb.widgets[0].page_index, Some(0));
        assert_eq!(cb.widgets[1].page_index, Some(1));
        assert_eq!(cb.widgets[0].caption.as_deref(), Some("4"));
        assert!(cb.widgets.iter().all(|w| w.is_selected));
        match &cb.kind {
            FormFieldKind::CheckBox(c) => {
                assert!(c.checked);
                assert_eq!(c.export_value, "Agree");
                assert_eq!(c.value, "Agree");
                assert_eq!(c.default_value.as_deref(), Some("Off"));
            }
            other => panic!("expected checkbox, got {other:?}"),
        }

        // Radio group with /Opt + /V /1 selects index 1 ("Express") only
        let radio = &form.fields[1];
        assert_eq!(radio.widgets.len(), 3);
        assert!(!radio.widgets[0].is_selected);
        assert!(radio.widgets[1].is_selected);
        assert!(!radio.widgets[2].is_selected);
        assert_eq!(radio.widgets[1].export_value.as_deref(), Some("Express"));
        match &radio.kind {
            FormFieldKind::RadioGroup(r) => {
                assert_eq!(r.selected_widget_index, Some(1));
                assert_eq!(r.selected_value.as_deref(), Some("Express"));
                assert!(r.no_toggle_to_off);
                assert!(!r.radios_in_unison);
            }
            other => panic!("expected radio group, got {other:?}"),
        }

        // RadiosInUnison selects both matching widgets
        let unison = &form.fields[2];
        assert!(unison.widgets[0].is_selected);
        assert!(unison.widgets[1].is_selected);
    }

    #[test]
    fn reads_choice_combo_editable_and_multiselect_with_index_disambiguation() {
        let (mut doc, catalog_id, pages) = make_blank_doc(1);

        // 1. Multi-select list box with duplicate export values disambiguated by /I
        let list_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Ch",
            "T" => Object::string_literal("regions"),
            "Rect" => vec![40.into(), 600.into(), 200.into(), 700.into()],
            "Ff" => (FF_MULTI_SELECT | FF_SORT) as i64,
            "Opt" => vec![
                Object::Array(vec![Object::string_literal("EU"), Object::string_literal("Europe West")]),
                Object::Array(vec![Object::string_literal("EU"), Object::string_literal("Europe East")]),
                Object::Array(vec![Object::string_literal("US"), Object::string_literal("United States")]),
            ],
            "V" => vec![Object::string_literal("EU"), Object::string_literal("US")],
            "I" => vec![1.into(), 2.into()],
            "TI" => 1,
        });

        // 2. Editable combo box with custom value not in /Opt (overrides stale /I)
        let combo_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Ch",
            "T" => Object::string_literal("role"),
            "Rect" => vec![40.into(), 540.into(), 200.into(), 564.into()],
            "Ff" => (FF_COMBO | FF_EDIT | FF_COMMIT_ON_SEL_CHANGE) as i64,
            "Opt" => vec![
                Object::string_literal("Engineer"),
                Object::string_literal("Designer"),
            ],
            "V" => Object::string_literal("Architect"),
            "I" => vec![0.into()],
        });

        attach_annots(&mut doc, pages[0], vec![list_id.into(), combo_id.into()]);
        let acro_id = doc.add_object(dictionary! {
            "Fields" => vec![list_id.into(), combo_id.into()],
        });
        doc.get_dictionary_mut(catalog_id)
            .unwrap()
            .set("AcroForm", acro_id);

        let form = read_form_document(&doc).unwrap();
        assert_eq!(form.fields.len(), 2);

        match &form.fields[0].kind {
            FormFieldKind::Choice(c) => {
                assert!(!c.combo);
                assert!(c.multi_select);
                assert!(c.sort);
                assert_eq!(c.options.len(), 3);
                assert_eq!(c.options[1].display_value, "Europe East");
                assert_eq!(c.selected_indices, vec![1, 2]);
                assert_eq!(c.selected_values, vec!["EU", "US"]);
                assert_eq!(c.top_index, Some(1));
            }
            other => panic!("expected choice list, got {other:?}"),
        }

        match &form.fields[1].kind {
            FormFieldKind::Choice(c) => {
                assert!(c.combo);
                assert!(c.editable);
                assert!(c.commit_on_sel_change);
                assert!(c.selected_indices.is_empty());
                assert_eq!(c.selected_values, vec!["Architect"]);
            }
            other => panic!("expected editable combo, got {other:?}"),
        }
    }

    #[test]
    fn detects_scripts_calculation_order_signed_locks_and_xfa_kinds() {
        let (mut doc, catalog_id, pages) = make_blank_doc(1);

        let price_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Tx",
            "T" => Object::string_literal("price"),
            "Rect" => vec![40.into(), 700.into(), 140.into(), 720.into()],
            "V" => Object::string_literal("10"),
        });
        let total_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Tx",
            "T" => Object::string_literal("total"),
            "Rect" => vec![40.into(), 660.into(), 140.into(), 680.into()],
            "AA" => dictionary! {
                "C" => dictionary! {
                    "S" => "JavaScript",
                    "JS" => Object::string_literal("event.value = this.getField('price').value * 2;"),
                },
            },
        });
        let note_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Tx",
            "T" => Object::string_literal("unsignedNote"),
            "Rect" => vec![40.into(), 620.into(), 140.into(), 640.into()],
        });

        // Signed signature field locking "price" via /Lock /Include
        let sig_val_id = doc.add_object(dictionary! {
            "Type" => "Sig",
            "SubFilter" => "adbe.pkcs7.detached",
            "Name" => Object::string_literal("Signer A"),
            "Reason" => Object::string_literal("Approved"),
            "ByteRange" => vec![0.into(), 100.into(), 200.into(), 50.into()],
            "Contents" => Object::String(vec![0x30, 0x82], StringFormat::Hexadecimal),
        });
        let sig_field_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Sig",
            "T" => Object::string_literal("sig1"),
            "Rect" => vec![40.into(), 560.into(), 200.into(), 600.into()],
            "V" => sig_val_id,
            "Lock" => dictionary! {
                "Type" => "SigFieldLock",
                "Action" => "Include",
                "Fields" => vec![Object::string_literal("price")],
            },
        });
        // Unsigned signature field whose /Lock /All must NOT lock fields yet
        let empty_sig_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Sig",
            "T" => Object::string_literal("sig2"),
            "Rect" => vec![220.into(), 560.into(), 380.into(), 600.into()],
            "Lock" => dictionary! {
                "Type" => "SigFieldLock",
                "Action" => "All",
            },
        });

        attach_annots(
            &mut doc,
            pages[0],
            vec![
                price_id.into(),
                total_id.into(),
                note_id.into(),
                sig_field_id.into(),
                empty_sig_id.into(),
            ],
        );

        let xfa_stream = doc.add_object(Stream::new(dictionary! {}, b"<xdp/>".to_vec()));
        let acro_id = doc.add_object(dictionary! {
            "SigFlags" => 3,
            "XFA" => xfa_stream,
            "CO" => vec![Object::Reference(total_id)],
            "Fields" => vec![
                price_id.into(),
                total_id.into(),
                note_id.into(),
                sig_field_id.into(),
                empty_sig_id.into(),
            ],
        });
        doc.get_dictionary_mut(catalog_id)
            .unwrap()
            .set("AcroForm", acro_id);

        let form = read_form_document(&doc).unwrap();
        assert_eq!(form.xfa, XfaKind::Hybrid);
        assert!(form.is_signed);
        assert!(form.sig_flags.signatures_exist && form.sig_flags.append_only);
        assert!(form.has_calculations);
        assert!(form.has_any_scripts);
        assert_eq!(
            form.calculation_order,
            vec![format_pdf_object_ref(total_id)]
        );
        assert!(form
            .diagnostics
            .contains(&FormDiagnostic::HybridXfaUnsupported));
        assert!(form
            .diagnostics
            .contains(&FormDiagnostic::CalculationsNotExecuted));
        assert!(form.diagnostics.contains(&FormDiagnostic::SignedDocument));

        // Only "price" is locked by sig1; "unsignedNote" stays unlocked because sig2 is unsigned.
        assert!(form.fields[0].locked_by_signature);
        assert!(!form.fields[2].locked_by_signature);
        assert!(form.fields[1].actions.has_calculate);
        assert!(form.fields[1].actions.has_javascript);

        match &form.fields[3].kind {
            FormFieldKind::Signature(s) => {
                assert!(s.signed);
                assert_eq!(s.signer_name.as_deref(), Some("Signer A"));
                assert_eq!(s.reason.as_deref(), Some("Approved"));
                assert_eq!(s.sub_filter.as_deref(), Some("adbe.pkcs7.detached"));
            }
            other => panic!("expected signed sig field, got {other:?}"),
        }
        match &form.fields[4].kind {
            FormFieldKind::Signature(s) => assert!(!s.signed),
            other => panic!("expected unsigned sig field, got {other:?}"),
        }

        // Flipping /NeedsRendering true turns hybrid XFA into pure XFA.
        doc.get_dictionary_mut(catalog_id)
            .unwrap()
            .set("NeedsRendering", true);
        let pure = read_form_document(&doc).unwrap();
        assert_eq!(pure.xfa, XfaKind::Pure);
        assert!(pure
            .diagnostics
            .contains(&FormDiagnostic::PureXfaUnsupported));
    }

    #[test]
    fn unsigned_signature_field_does_not_mark_document_as_signed() {
        let (mut doc, catalog_id, pages) = make_blank_doc(1);
        let sig_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Sig",
            "T" => Object::string_literal("emptySig"),
            "Rect" => vec![40.into(), 600.into(), 200.into(), 640.into()],
            "V" => Object::Null,
        });
        attach_annots(&mut doc, pages[0], vec![sig_id.into()]);
        let acro_id = doc.add_object(dictionary! {
            "Fields" => vec![sig_id.into()],
        });
        doc.get_dictionary_mut(catalog_id)
            .unwrap()
            .set("AcroForm", acro_id);

        let form = read_form_document(&doc).unwrap();
        assert!(!form.is_signed);
        assert!(!form.diagnostics.contains(&FormDiagnostic::SignedDocument));
    }

    #[test]
    fn sorts_tab_order_for_row_column_rotated_and_structure_tree() {
        let (mut doc, catalog_id, pages) = make_blank_doc(3);

        // Page 0: /Tabs /R with slight baseline jitter on top row
        let p0_br = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("bottomRight"),
            "Rect" => vec![300.into(), 500.into(), 400.into(), 520.into()],
        });
        let p0_tr = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("topRight"),
            "Rect" => vec![300.into(), 702.into(), 400.into(), 718.into()],
        });
        let p0_tl = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("topLeft"),
            "Rect" => vec![50.into(), 700.into(), 150.into(), 720.into()],
        });
        let p0_bl = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("bottomLeft"),
            "Rect" => vec![50.into(), 500.into(), 150.into(), 520.into()],
        });
        doc.get_dictionary_mut(pages[0]).unwrap().set("Tabs", "R");
        attach_annots(
            &mut doc,
            pages[0],
            vec![p0_br.into(), p0_tr.into(), p0_tl.into(), p0_bl.into()],
        );

        // Page 1: /Tabs /C (column order)
        let p1_tr = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("col2Top"),
            "Rect" => vec![300.into(), 700.into(), 400.into(), 720.into()],
        });
        let p1_bl = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("col1Bottom"),
            "Rect" => vec![50.into(), 500.into(), 150.into(), 520.into()],
        });
        let p1_tl = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("col1Top"),
            "Rect" => vec![50.into(), 700.into(), 150.into(), 720.into()],
        });
        doc.get_dictionary_mut(pages[1]).unwrap().set("Tabs", "C");
        attach_annots(
            &mut doc,
            pages[1],
            vec![p1_tr.into(), p1_bl.into(), p1_tl.into()],
        );

        // Page 2: /Tabs /S (structure tree OBJR order overrides /Annots order)
        let p2_first_in_annots = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("structSecond"),
            "Rect" => vec![50.into(), 700.into(), 150.into(), 720.into()],
        });
        let p2_second_in_annots = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("structFirst"),
            "Rect" => vec![50.into(), 600.into(), 150.into(), 620.into()],
        });
        doc.get_dictionary_mut(pages[2]).unwrap().set("Tabs", "S");
        attach_annots(
            &mut doc,
            pages[2],
            vec![p2_first_in_annots.into(), p2_second_in_annots.into()],
        );

        let form_elem_1 = doc.add_object(dictionary! {
            "Type" => "StructElem",
            "S" => "Form",
            "K" => dictionary! { "Type" => "OBJR", "Obj" => p2_second_in_annots },
        });
        let form_elem_2 = doc.add_object(dictionary! {
            "Type" => "StructElem",
            "S" => "Form",
            "K" => dictionary! { "Type" => "OBJR", "Obj" => p2_first_in_annots },
        });
        let struct_root = doc.add_object(dictionary! {
            "Type" => "StructTreeRoot",
            "K" => vec![form_elem_1.into(), form_elem_2.into()],
        });

        let acro_id = doc.add_object(dictionary! {
            "Fields" => vec![
                p0_br.into(), p0_tr.into(), p0_tl.into(), p0_bl.into(),
                p1_tr.into(), p1_bl.into(), p1_tl.into(),
                p2_first_in_annots.into(), p2_second_in_annots.into(),
            ],
        });
        let catalog = doc.get_dictionary_mut(catalog_id).unwrap();
        catalog.set("AcroForm", acro_id);
        catalog.set("StructTreeRoot", struct_root);

        let form = read_form_document(&doc).unwrap();
        let page_names = |page_idx: usize| -> Vec<&str> {
            form.pages[page_idx]
                .tab_widgets
                .iter()
                .map(|wref| form.fields[wref.field_index].full_name.as_str())
                .collect()
        };

        assert_eq!(form.pages[0].tab_order, PageTabOrder::Row);
        assert_eq!(
            page_names(0),
            vec!["topLeft", "topRight", "bottomLeft", "bottomRight"]
        );

        assert_eq!(form.pages[1].tab_order, PageTabOrder::Column);
        assert_eq!(page_names(1), vec!["col1Top", "col1Bottom", "col2Top"]);

        assert_eq!(form.pages[2].tab_order, PageTabOrder::Structure);
        assert_eq!(page_names(2), vec!["structFirst", "structSecond"]);
    }

    #[test]
    fn handles_orphan_inline_duplicate_and_cyclic_field_graphs_safely() {
        let (mut doc, catalog_id, pages) = make_blank_doc(1);

        // Cyclic pair inside /AcroForm /Fields
        let cyc_a = doc.new_object_id();
        let cyc_b = doc.new_object_id();
        doc.set_object(
            cyc_a,
            dictionary! {
                "T" => Object::string_literal("loop"),
                "Kids" => vec![cyc_b.into()],
            },
        );
        doc.set_object(
            cyc_b,
            dictionary! {
                "T" => Object::string_literal("inner"),
                "Parent" => cyc_a,
                "Kids" => vec![cyc_a.into()],
            },
        );

        // Two distinct fields sharing the exact same full_name
        let dup_1 = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("email"),
            "Rect" => vec![40.into(), 700.into(), 180.into(), 720.into()],
        });
        let dup_2 = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("email"),
            "Rect" => vec![40.into(), 660.into(), 180.into(), 680.into()],
        });

        // Orphan indirect widget missing from /AcroForm /Fields
        let orphan_id = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("orphanField"),
            "Rect" => vec![40.into(), 620.into(), 180.into(), 640.into()],
            "V" => Object::string_literal("found"),
        });

        // Inline widget dictionary directly inside /Annots
        let inline_widget = Object::Dictionary(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("inlineField"),
            "Rect" => vec![40.into(), 580.into(), 180.into(), 600.into()],
            "V" => Object::string_literal("direct"),
        });

        attach_annots(
            &mut doc,
            pages[0],
            vec![dup_1.into(), dup_2.into(), orphan_id.into(), inline_widget],
        );

        let acro_id = doc.add_object(dictionary! {
            "Fields" => vec![cyc_a.into(), dup_1.into(), dup_2.into()],
        });
        doc.get_dictionary_mut(catalog_id)
            .unwrap()
            .set("AcroForm", acro_id);

        let form = read_form_document(&doc).unwrap();
        assert!(form
            .diagnostics
            .iter()
            .any(|d| matches!(d, FormDiagnostic::FieldGraphTruncated { .. })));
        assert!(form
            .diagnostics
            .contains(&FormDiagnostic::DuplicateFieldName {
                full_name: "email".to_string(),
            }));
        assert!(form.diagnostics.contains(&FormDiagnostic::OrphanWidget {
            field_name: "orphanField".to_string(),
        }));
        assert!(form.diagnostics.contains(&FormDiagnostic::InlineWidget {
            page_index: 0,
            annot_index: 3,
        }));

        let orphan = form
            .fields
            .iter()
            .find(|f| f.full_name == "orphanField")
            .expect("orphan widget must be discovered");
        assert!(orphan.orphan_widget_only);

        let inline = form
            .fields
            .iter()
            .find(|f| f.full_name == "inlineField")
            .expect("inline widget must be discovered");
        assert!(inline.field_id.is_none());
        assert_eq!(
            inline.widgets[0].location,
            WidgetLocation::Inline {
                page_index: 0,
                annot_index: 3,
            }
        );

        // Model round-trips cleanly through JSON for Step 2 engine/IPC plumbing.
        let json = serde_json::to_string(&form).unwrap();
        let decoded: FormDocument = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, form);
    }

    #[test]
    fn reads_doc_mdp_certification_and_document_javascript_triggers() {
        let (mut doc, catalog_id, pages) = make_blank_doc(1);

        let field_id = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("certifiedField"),
            "Rect" => vec![40.into(), 700.into(), 200.into(), 720.into()],
        });
        attach_annots(&mut doc, pages[0], vec![field_id.into()]);

        let doc_mdp_sig = doc.add_object(dictionary! {
            "Type" => "Sig",
            "ByteRange" => vec![0.into(), 10.into(), 20.into(), 30.into()],
            "Contents" => Object::String(vec![0x01], StringFormat::Hexadecimal),
            "Reference" => vec![Object::Dictionary(dictionary! {
                "Type" => "SigRef",
                "TransformMethod" => "DocMDP",
                "TransformParams" => dictionary! {
                    "Type" => "TransformParams",
                    "V" => "1.2",
                    "P" => 1,
                },
            })],
        });
        let js_action = doc.add_object(dictionary! {
            "S" => "JavaScript",
            "JS" => Object::string_literal("app.alert('hi');"),
        });
        let acro_id = doc.add_object(dictionary! {
            "Fields" => vec![field_id.into()],
        });

        let catalog = doc.get_dictionary_mut(catalog_id).unwrap();
        catalog.set("AcroForm", acro_id);
        catalog.set("Perms", dictionary! { "DocMDP" => doc_mdp_sig });
        catalog.set("AA", dictionary! { "WS" => js_action });

        let form = read_form_document(&doc).unwrap();
        assert!(form.is_signed);
        assert_eq!(form.doc_mdp_permission, Some(DocMdpPermission::NoChanges));
        assert!(form.has_document_scripts);
        assert!(form.has_any_scripts);
        assert!(
            form.fields[0].locked_by_signature,
            "DocMDP P=1 must lock all fields"
        );
    }

    #[test]
    fn sorts_row_tab_order_on_90_degree_rotated_page() {
        let (mut doc, catalog_id, pages) = make_blank_doc(1);
        doc.get_dictionary_mut(pages[0]).unwrap().set("Rotate", 90);
        doc.get_dictionary_mut(pages[0]).unwrap().set("Tabs", "R");

        // On a 90° CW rotated page (0..612 x 0..792):
        // visual top is small PDF x; visual left is small PDF y.
        let top_right = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("rotTopRight"),
            "Rect" => vec![50.into(), 600.into(), 70.into(), 700.into()],
        });
        let top_left = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("rotTopLeft"),
            "Rect" => vec![50.into(), 100.into(), 70.into(), 200.into()],
        });
        let bottom_left = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("rotBottomLeft"),
            "Rect" => vec![400.into(), 100.into(), 420.into(), 200.into()],
        });
        attach_annots(
            &mut doc,
            pages[0],
            vec![bottom_left.into(), top_right.into(), top_left.into()],
        );
        let acro_id = doc.add_object(dictionary! {
            "Fields" => vec![bottom_left.into(), top_right.into(), top_left.into()],
        });
        doc.get_dictionary_mut(catalog_id)
            .unwrap()
            .set("AcroForm", acro_id);

        let form = read_form_document(&doc).unwrap();
        let names: Vec<&str> = form.pages[0]
            .tab_widgets
            .iter()
            .map(|wref| form.fields[wref.field_index].full_name.as_str())
            .collect();
        assert_eq!(names, vec!["rotTopLeft", "rotTopRight", "rotBottomLeft"]);
    }

    #[test]
    fn reads_document_without_acro_form_cleanly() {
        let (doc, _, _) = make_blank_doc(2);
        let form = read_form_document(&doc).unwrap();
        assert!(!form.has_acro_form);
        assert!(!form.is_signed);
        assert_eq!(form.xfa, XfaKind::None);
        assert!(form.fields.is_empty());
        assert!(form.diagnostics.is_empty());
        assert_eq!(form.pages.len(), 2);
        assert!(form.pages.iter().all(|p| p.tab_widgets.is_empty()));
    }

    #[test]
    fn reads_push_button_actions_field_mdp_exclude_and_distinct_checkbox_exports() {
        let (mut doc, catalog_id, pages) = make_blank_doc(1);
        let ap_on = make_ap_stream(&mut doc);
        let ap_off = make_ap_stream(&mut doc);

        // Push button with SubmitForm action
        let submit_id = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "FT" => "Btn",
            "Ff" => FF_PUSHBUTTON as i64,
            "T" => Object::string_literal("submitBtn"),
            "Rect" => vec![40.into(), 700.into(), 120.into(), 724.into()],
            "MK" => dictionary! { "CA" => Object::string_literal("Submit") },
            "A" => dictionary! { "S" => "SubmitForm", "F" => Object::string_literal("https://example.invalid") },
        });

        // Two checkboxes sharing one parent with distinct export values ("YesA" vs "YesB")
        let cb_parent = doc.new_object_id();
        let cb_a = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "Parent" => cb_parent,
            "Rect" => vec![40.into(), 650.into(), 56.into(), 666.into()],
            "AS" => "YesA",
            "AP" => dictionary! { "N" => dictionary! { "YesA" => ap_on, "Off" => ap_off } },
        });
        let cb_b = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "Parent" => cb_parent,
            "Rect" => vec![80.into(), 650.into(), 96.into(), 666.into()],
            "AS" => "Off",
            "AP" => dictionary! { "N" => dictionary! { "YesB" => ap_on, "Off" => ap_off } },
        });
        doc.set_object(
            cb_parent,
            dictionary! {
                "FT" => "Btn",
                "T" => Object::string_literal("dualCheck"),
                "V" => "YesA",
                "Kids" => vec![cb_a.into(), cb_b.into()],
            },
        );

        // FieldMDP Exclude signature: locks everything EXCEPT "dualCheck"
        let sig_val = doc.add_object(dictionary! {
            "Type" => "Sig",
            "ByteRange" => vec![0.into(), 10.into(), 20.into(), 30.into()],
            "Contents" => Object::String(vec![0xAA], StringFormat::Hexadecimal),
            "Reference" => vec![Object::Dictionary(dictionary! {
                "Type" => "SigRef",
                "TransformMethod" => "FieldMDP",
                "TransformParams" => dictionary! {
                    "Type" => "TransformParams",
                    "V" => "1.2",
                    "Action" => "Exclude",
                    "Fields" => vec![Object::string_literal("dualCheck")],
                },
            })],
        });
        let sig_id = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "FT" => "Sig",
            "T" => Object::string_literal("approverSig"),
            "Rect" => vec![40.into(), 580.into(), 200.into(), 620.into()],
            "V" => sig_val,
        });

        // Orphan radio group with /Annots order reversed relative to /Kids order
        let orphan_radio = doc.new_object_id();
        let or_0 = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "Parent" => orphan_radio,
            "Rect" => vec![40.into(), 520.into(), 56.into(), 536.into()],
            "AS" => "Yes",
            "AP" => dictionary! { "N" => dictionary! { "Yes" => ap_on, "Off" => ap_off } },
        });
        let or_1 = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "Parent" => orphan_radio,
            "Rect" => vec![80.into(), 520.into(), 96.into(), 536.into()],
            "AS" => "Off",
            "AP" => dictionary! { "N" => dictionary! { "Yes" => ap_on, "Off" => ap_off } },
        });
        doc.set_object(
            orphan_radio,
            dictionary! {
                "FT" => "Btn",
                "Ff" => FF_RADIO as i64,
                "T" => Object::string_literal("orphanRadio"),
                "Opt" => vec![Object::string_literal("First"), Object::string_literal("Second")],
                "V" => "0",
                "Kids" => vec![or_0.into(), or_1.into()],
            },
        );

        attach_annots(
            &mut doc,
            pages[0],
            vec![
                submit_id.into(),
                cb_a.into(),
                cb_b.into(),
                sig_id.into(),
                or_1.into(), // intentionally reversed relative to /Kids!
                or_0.into(),
            ],
        );

        let acro_id = doc.add_object(dictionary! {
            "Fields" => vec![submit_id.into(), cb_parent.into(), sig_id.into()],
        });
        doc.get_dictionary_mut(catalog_id)
            .unwrap()
            .set("AcroForm", acro_id);

        let form = read_form_document(&doc).unwrap();
        assert!(form.has_any_scripts, "SubmitForm must set has_any_scripts");
        assert!(form.is_signed);

        // Push button
        match &form.fields[0].kind {
            FormFieldKind::PushButton(btn) => {
                assert_eq!(btn.caption.as_deref(), Some("Submit"));
                assert_eq!(btn.action_kind, Some(WidgetActionKind::SubmitForm));
            }
            other => panic!("expected push button, got {other:?}"),
        }
        assert!(form.fields[0].locked_by_signature);

        // Distinct checkbox exports: only YesA selected, and excluded from FieldMDP lock
        assert!(!form.fields[1].locked_by_signature);
        assert!(form.fields[1].widgets[0].is_selected);
        assert!(!form.fields[1].widgets[1].is_selected);

        // Orphan radio group preserves /Kids order so /V /0 selects "First" (or_0)
        let orphan = form
            .fields
            .iter()
            .find(|f| f.full_name == "orphanRadio")
            .unwrap();
        assert!(orphan.orphan_widget_only);
        assert!(orphan.locked_by_signature);
        match &orphan.kind {
            FormFieldKind::RadioGroup(r) => {
                assert_eq!(r.selected_widget_index, Some(0));
                assert_eq!(r.selected_value.as_deref(), Some("First"));
            }
            other => panic!("expected orphan radio group, got {other:?}"),
        }
    }
}
