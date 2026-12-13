//! Select appearances before page-local object renumbering. No annotation
//! dictionaries, actions, attachments or source-page references leave the slice.
use super::{
    annotations, collect_widget_chain, inherited_value, layers, slice, stamp, Reference,
    ViewerIndexes, ViewerSourceSession,
};
use crate::annotation_identity::format_pdfjs_annotation_ref;
use crate::annotations::rect_object;
use crate::page_geometry::{intersect_rect, read_normalized_rect};
use crate::pdf_source::{ByteSource, TargetedLoader};
use crate::shapes::{annotation_print_flags, set_print_flag};
use crate::text_box_appearance::parse_default_appearance_bytes;
use crate::types::{domain_error, PdfObjectSource, Result};
use evb_native_support::NativeErrorCode;
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId};
use serde::Deserialize;
use std::cell::RefCell;
use std::collections::HashSet;

#[path = "viewer_edits.rs"]
mod edits;
#[cfg(test)]
#[path = "viewer_edits_tests.rs"]
mod edits_tests;

const MAX_SLICE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ANNOTATIONS: usize = 16_384;

#[derive(Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum Intent {
    #[default]
    None,
    Display,
    Print,
}

#[derive(Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum PageBox {
    #[default]
    View,
    Media,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SliceOptions {
    intent: Intent,
    #[serde(default, rename = "box")]
    page_box: PageBox,
    #[serde(default)]
    hidden_annotation_ids: HashSet<String>,
    annotation_id: Option<String>,
    stamp: Option<Reference>,
    #[serde(default)]
    layer_policy: layers::LayerPolicy,
    #[serde(default)]
    layer_intent: Option<layers::LayerIntent>,
    #[serde(default)]
    edits: Option<edits::SliceEdits>,
    #[serde(skip)]
    prepared_edits: RefCell<Option<edits::PreparedSliceEdits>>,
}

#[cfg(test)]
pub(crate) fn read_viewer_slice<S: ByteSource>(
    source: S,
    len: u64,
    page_number: u32,
    tail: &[u8],
) -> Result<Vec<u8>> {
    read_viewer_slice_with_prefix(source, len, page_number, tail, 0)
}

#[cfg(test)]
pub(crate) fn read_viewer_slice_with_prefix<S: ByteSource>(
    source: S,
    len: u64,
    page_number: u32,
    tail: &[u8],
    prefix_len: usize,
) -> Result<Vec<u8>> {
    ViewerSourceSession::request(source, len)?.read_viewer_slice_with_prefix(
        page_number,
        tail,
        prefix_len,
    )
}

impl<S: ByteSource> ViewerSourceSession<S> {
    /// One page's rendering slice (`OP_READ_VIEWER_SLICE`) after
    /// `prefix_len` reserved bytes.
    pub(crate) fn read_viewer_slice_with_prefix(
        &mut self,
        page_number: u32,
        tail: &[u8],
        prefix_len: usize,
    ) -> Result<Vec<u8>> {
        read_selected_slice(
            &self.source,
            self.len,
            &mut self.indexes,
            page_number,
            tail,
            prefix_len,
        )
    }
}

fn read_selected_slice<B: ByteSource + ?Sized>(
    source: &B,
    len: u64,
    indexes: &mut ViewerIndexes,
    page_number: u32,
    tail: &[u8],
    prefix_len: usize,
) -> Result<Vec<u8>> {
    if tail.len() > edits::MAX_EDITS_TAIL_BYTES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Oversized viewer appearance options",
        ));
    }
    let options: SliceOptions = crate::parse_json_sidecar_bytes(tail, "viewer appearance options")?;
    if options.edits.is_none() && tail.len() > edits::MAX_ORDINARY_TAIL_BYTES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Oversized viewer appearance options",
        ));
    }
    if let Some(image) = options.stamp {
        if options.intent != Intent::None
            || options.annotation_id.is_some()
            || !options.hidden_annotation_ids.is_empty()
            || options.edits.is_some()
        {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "Cannot combine stamp extraction with annotation rendering",
            ));
        }
        return stamp::read_stamp_slice_with_prefix(
            source,
            len,
            indexes,
            page_number,
            (image.num, image.gen),
            MAX_SLICE_BYTES,
            prefix_len,
        );
    }
    if options.hidden_annotation_ids.len() > MAX_ANNOTATIONS
        || options
            .hidden_annotation_ids
            .iter()
            .chain(options.annotation_id.iter())
            .any(|id| id.is_empty() || id.len() > 128)
    {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "Invalid viewer appearance selection",
        ));
    }
    if let Some(ref slice_edits) = options.edits {
        let prepared = edits::prepare_slice_edits(slice_edits)?;
        *options.prepared_edits.borrow_mut() = Some(prepared);
    }
    slice::read_selected_page_slice(
        source,
        len,
        indexes,
        page_number,
        MAX_SLICE_BYTES,
        prefix_len,
        &options,
    )
}

impl SliceOptions {
    pub(super) fn print(&self) -> bool {
        self.intent == Intent::Print
    }

    pub(super) fn has_edits(&self) -> bool {
        self.edits.is_some()
    }

    pub(super) fn layer_config(&self) -> layers::LayerConfig {
        let intent = self.layer_intent.unwrap_or(match self.intent {
            Intent::Print => layers::LayerIntent::Print,
            Intent::None | Intent::Display => layers::LayerIntent::Display,
        });
        layers::LayerConfig::new(self.layer_policy, intent)
    }

    fn flags_visible(&self, flags: i64) -> bool {
        if flags & 2 != 0 {
            return false;
        }
        if self.print() {
            flags & 4 != 0
        } else {
            flags & 32 == 0
        }
    }

    fn build_untouched_appearance<S: ByteSource + ?Sized>(
        &self,
        target: &mut TargetedLoader<'_, '_, S>,
        dict: &Dictionary,
        widgets: &mut WidgetPaint,
    ) -> Result<Option<Dictionary>> {
        target.load_dict_keys_shallow(dict, &[b"F", b"Subtype"])?;
        let flags = annotation_print_flags(&target.document, dict);
        if !self.flags_visible(flags) {
            return Ok(None);
        }
        let Ok(subtype) = dict
            .get_deref(b"Subtype", &target.document)
            .and_then(Object::as_name)
        else {
            return Ok(None);
        };
        if matches!(subtype, b"Popup" | b"FileAttachment" | b"Text")
            && !dict.has(b"AP")
            && !self.print()
        {
            // The interactive text and attachment icons belong to the DOM layer.
            return Ok(None);
        }
        let mut appearance = Dictionary::new();
        appearance.set("Subtype", Object::Name(subtype.to_vec()));
        // The shared compositor accepts printable annotations. This is a
        // private copy of the entries already selected by the requested intent.
        set_print_flag(&mut appearance, flags);
        for key in [b"Rect".as_slice(), b"OC", b"CA", b"BM"] {
            if let Ok(value) = dict.get(key) {
                appearance.set(key.to_vec(), value.clone());
            }
        }
        let widget = subtype == b"Widget";
        let normal = if widget {
            widgets.select(target, dict, &mut appearance)?
        } else {
            selected_appearance(target, dict)?
        };
        if let Some(reference) = normal {
            appearance.set("AP", dictionary! { "N" => reference });
        } else if widget {
            // Never follow unrelated /Contents, /A, /AA, /Kids, or /Parent.
            for key in [b"AS".as_slice(), b"MK", b"BS", b"Border", b"RD", b"C"] {
                if let Ok(value) = dict.get(key) {
                    appearance.set(key.to_vec(), value.clone());
                }
            }
        } else {
            for key in [
                b"C".as_slice(),
                b"IC",
                b"BS",
                b"Border",
                b"RD",
                b"LE",
                b"L",
                b"Vertices",
                b"InkList",
                b"QuadPoints",
                b"Contents",
                b"DA",
                b"Q",
                b"DS",
                b"IT",
                b"CL",
                b"Rotate",
                b"AS",
                b"MK",
            ] {
                if !appearance.has(key) {
                    if let Ok(value) = dict.get(key) {
                        appearance.set(key.to_vec(), value.clone());
                    }
                }
            }
        }
        Ok(Some(appearance))
    }

    pub(super) fn select<S: ByteSource + ?Sized>(
        &self,
        target: &mut TargetedLoader<'_, '_, S>,
        page_id: ObjectId,
        page_number: u32,
        page: &mut Dictionary,
    ) -> Result<()> {
        // Hayro clips to the raw intersection. Match resolve_page_view's
        // MediaBox fallback when the inherited CropBox has no visible area.
        let rect = |key: &[u8]| {
            read_normalized_rect(&target.document, page.get(key).ok()?)
                .ok()
                .flatten()
        };
        if self.page_box == PageBox::Media
            || (page.has(b"CropBox")
                && rect(b"CropBox")
                    .and_then(|crop| intersect_rect(crop, rect(b"MediaBox")?))
                    .is_none())
        {
            page.remove(b"CropBox");
        }
        if self.annotation_id.is_some() {
            page.remove(b"Contents");
            page.remove(b"Group");
        }
        if self.intent == Intent::None {
            return Ok(());
        }
        let entries = match target
            .document
            .get_dictionary(page_id)?
            .get(b"Annots")
            .cloned()
        {
            Ok(raw) => match target.ensure_resolved_object(raw)? {
                Object::Array(entries) => entries,
                _ => Vec::new(),
            },
            Err(_) => Vec::new(),
        };
        if entries.len() > MAX_ANNOTATIONS {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Viewer appearance count exceeds its limit",
            ));
        }

        let mut prepared_guard = self.prepared_edits.borrow_mut();
        let prepared = prepared_guard.as_mut();
        let mut widgets = WidgetPaint {
            defaults: None,
            work: annotations::WorkBudget::for_page(),
        };
        let mut selected = Vec::new();
        let mut seen = HashSet::new();
        let mut matched_source_ids = HashSet::new();
        let mut pending_imports = Vec::new();

        for (index, entry) in entries.into_iter().enumerate() {
            let id = match entry {
                Object::Reference(reference) => {
                    let actual = target.resolve_object_id(reference)?;
                    if !seen.insert(actual) {
                        continue;
                    }
                    format_pdfjs_annotation_ref(actual)
                }
                Object::Dictionary(_) => format!("inline_{page_number}_{index}"),
                _ => continue,
            };
            let edit_kind = prepared
                .as_ref()
                .and_then(|plan| plan.by_id.get(&id).copied());
            let excluded_by_filter = self
                .annotation_id
                .as_ref()
                .is_some_and(|selected| selected != &id)
                || self.hidden_annotation_ids.contains(&id);

            if edit_kind.is_none() && excluded_by_filter {
                continue;
            }

            let Object::Dictionary(dict) = target.ensure_resolved_object(entry)? else {
                continue;
            };

            match edit_kind {
                Some(edits::SourceEntryKind::Append) => {
                    return Err(domain_error(
                        NativeErrorCode::InvalidRequest,
                        "Native append ID already exists in the loaded page",
                    ));
                }
                Some(edits::SourceEntryKind::Delete) => {
                    matched_source_ids.insert(id);
                }
                Some(edits::SourceEntryKind::Replace {
                    appearance_document,
                    rect,
                    ap_stream_id,
                }) => {
                    matched_source_ids.insert(id);
                    target.load_dict_keys_shallow(&dict, &[b"F", b"Subtype"])?;
                    let subtype = dict
                        .get(b"Subtype")
                        .ok()
                        .and_then(|value| target.document.resolved(value).ok())
                        .and_then(|value| value.as_name().ok());
                    if subtype != Some(b"FreeText") {
                        return Err(domain_error(
                            NativeErrorCode::InvalidRequest,
                            "Native appearance replacement requires a FreeText source",
                        ));
                    }
                    if excluded_by_filter {
                        continue;
                    }
                    let flags = annotation_print_flags(&target.document, &dict);
                    if !self.flags_visible(flags) {
                        continue;
                    }
                    let mut appearance = Dictionary::new();
                    appearance.set("Subtype", Object::Name(b"FreeText".to_vec()));
                    set_print_flag(&mut appearance, flags);
                    appearance.set("Rect", rect_object(rect));
                    if let Ok(oc) = dict.get(b"OC") {
                        appearance.set("OC", oc.clone());
                    }
                    let slot_index = selected.len();
                    selected.push(Object::Dictionary(appearance));
                    pending_imports.push(edits::PendingImport {
                        slot_index,
                        appearance_document,
                        ap_stream_id,
                    });
                }
                Some(edits::SourceEntryKind::Retain) => {
                    matched_source_ids.insert(id);
                    if excluded_by_filter {
                        continue;
                    }
                    if let Some(appearance) =
                        self.build_untouched_appearance(target, &dict, &mut widgets)?
                    {
                        selected.push(Object::Dictionary(appearance));
                    }
                }
                None => {
                    if let Some(appearance) =
                        self.build_untouched_appearance(target, &dict, &mut widgets)?
                    {
                        selected.push(Object::Dictionary(appearance));
                    }
                }
            }
        }

        let Some(prepared) = prepared else {
            if !selected.is_empty() {
                page.set("Annots", selected);
            }
            return Ok(());
        };
        if matched_source_ids.len() != prepared.required_source_count {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "Native source annotation is absent from the loaded page",
            ));
        }

        for append in &prepared.appends {
            if self
                .annotation_id
                .as_ref()
                .is_some_and(|selected| selected != &append.id)
                || self.hidden_annotation_ids.contains(&append.id)
            {
                continue;
            }
            if !self.flags_visible(append.flags) {
                continue;
            }
            if selected.len() >= MAX_ANNOTATIONS {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Viewer appearance count exceeds its limit",
                ));
            }
            let mut appearance = Dictionary::new();
            appearance.set("Subtype", Object::Name(b"FreeText".to_vec()));
            set_print_flag(&mut appearance, append.flags);
            appearance.set("Rect", rect_object(append.rect));
            let slot_index = selected.len();
            selected.push(Object::Dictionary(appearance));
            pending_imports.push(edits::PendingImport {
                slot_index,
                appearance_document: append.appearance_document,
                ap_stream_id: append.ap_stream_id,
            });
        }

        prepared.pending_imports = pending_imports;
        if !selected.is_empty() {
            page.set("Annots", selected);
        }
        Ok(())
    }

    pub(super) fn apply_edits(
        &self,
        document: &mut Document,
        page_id: ObjectId,
        max_bytes: usize,
    ) -> Result<()> {
        let prepared = self.prepared_edits.borrow();
        let Some(prepared) = prepared.as_ref() else {
            return Ok(());
        };
        edits::apply_prepared_edits(prepared, document, page_id, max_bytes)
    }
}

/// One lazy set of form defaults per page. The field tree, its other pages,
/// actions, and XFA packets are never copied into a rendering slice.
struct WidgetPaint {
    defaults: Option<Dictionary>,
    work: annotations::WorkBudget,
}

impl WidgetPaint {
    fn select<S: ByteSource + ?Sized>(
        &mut self,
        target: &mut TargetedLoader<'_, '_, S>,
        widget: &Dictionary,
        appearance: &mut Dictionary,
    ) -> Result<Option<ObjectId>> {
        if self.defaults.is_none() {
            let raw = target
                .document
                .catalog()
                .and_then(|d| d.get(b"AcroForm"))
                .ok()
                .cloned();
            let defaults = match raw
                .map(|raw| target.ensure_resolved_object(raw))
                .transpose()?
            {
                Some(Object::Dictionary(form)) => form,
                _ => Dictionary::new(),
            };
            target.load_dict_keys_shallow(&defaults, &[b"NeedAppearances"])?;
            self.defaults = Some(defaults);
        }
        let defaults = self.defaults.as_ref().unwrap();
        let regenerate = matches!(
            defaults.get_deref(b"NeedAppearances", &target.document),
            Ok(Object::Boolean(true))
        );
        if !regenerate {
            if let Some(normal) = selected_appearance(target, widget)? {
                return Ok(Some(normal));
            }
        }
        // A stored appearance remains authoritative for button/signature
        // widgets, and for fields whose data cannot safely be reconstructed.
        let fallback = |target: &mut TargetedLoader<'_, '_, S>| {
            if regenerate {
                selected_appearance(target, widget)
            } else {
                Ok(None)
            }
        };
        let Some(chain) = collect_widget_chain(target, widget, &mut self.work.remaining)? else {
            return fallback(target);
        };
        let Some(Object::Name(kind)) = inherited_value(target, &chain, b"FT")? else {
            return fallback(target);
        };
        if !matches!(kind.as_slice(), b"Tx" | b"Ch" | b"Btn") {
            return fallback(target);
        }
        if regenerate && kind == b"Btn" {
            if let Some(normal) = selected_appearance(target, widget)? {
                return Ok(Some(normal));
            }
        }
        // Resolve scalars before object collection. In particular an indirect
        // password value must not survive as an orphan object after flattening.
        for key in [b"Ff".as_slice(), b"DA", b"Q", b"MaxLen"] {
            let mut value = inherited_value(target, &chain, key)?;
            if value.is_none() && matches!(key, b"DA" | b"Q") {
                value = inherited_value(target, std::slice::from_ref(defaults), key)?;
            }
            if let Some(value @ (Object::Integer(_) | Object::String(..))) = value {
                appearance.set(key.to_vec(), value);
            }
        }
        if kind == b"Ch" {
            if !annotations::project_choice(target, &chain, &mut self.work, appearance)? {
                return fallback(target);
            }
        } else if let Some(value @ (Object::Integer(_) | Object::String(..) | Object::Name(_))) =
            inherited_value(target, &chain, b"V")?
        {
            appearance.set("V", value);
        }
        if kind != b"Btn" {
            let font = appearance
                .get(b"DA")
                .ok()
                .and_then(|obj| obj.as_str().ok())
                .and_then(parse_default_appearance_bytes)
                .and_then(|parsed| parsed.da.font)
                .unwrap_or_else(|| b"Helv".to_vec());
            for dict in chain.iter().chain([defaults]) {
                let Some(value) = widget_font(target, dict, &font)? else {
                    continue;
                };
                appearance.set(
                    "DR",
                    dictionary! { "Font" => Dictionary::from_iter([(font, value)]) },
                );
                break;
            }
        }
        appearance.set("FT", Object::Name(kind));
        Ok(None)
    }
}

fn widget_font<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    name: &[u8],
) -> Result<Option<Object>> {
    let Ok(resources) = dict.get(b"DR") else {
        return Ok(None);
    };
    let Object::Dictionary(resources) = target.ensure_resolved_object(resources.clone())? else {
        return Ok(None);
    };
    let Ok(fonts) = resources.get(b"Font") else {
        return Ok(None);
    };
    let Object::Dictionary(fonts) = target.ensure_resolved_object(fonts.clone())? else {
        return Ok(None);
    };
    Ok(fonts.get(name).ok().cloned())
}

/// Select just the normal appearance. Do not load rollover, down, or
/// unselected widget state streams.
fn selected_appearance<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
) -> Result<Option<ObjectId>> {
    let Ok(raw) = dict.get(b"AP") else {
        return Ok(None);
    };
    let Object::Dictionary(ap) = target.ensure_resolved_object(raw.clone())? else {
        return Ok(None);
    };
    let Ok(normal) = ap.get(b"N") else {
        return Ok(None);
    };
    let raw_id = match target.ensure_resolved_object(normal.clone())? {
        Object::Stream(_) => normal.as_reference().ok(),
        Object::Dictionary(states) => {
            target.load_dict_keys_shallow(dict, &[b"AS", b"V"])?;
            let state = dict
                .get_deref(b"AS", &target.document)
                .or_else(|_| dict.get_deref(b"V", &target.document))
                .and_then(Object::as_name)
                .unwrap_or(b"Off");
            states.get(state).and_then(Object::as_reference).ok()
        }
        _ => None,
    };
    let Some(id) = raw_id else { return Ok(None) };
    let id = target.resolve_object_id(id)?;
    Ok(match target.document.objects.get_mut(&id) {
        Some(Object::Stream(stream)) => {
            // ISO 32000 defines annotation appearance streams as Form XObjects.
            // Older writers omit the redundant subtype when under /AP.
            if !stream.dict.has(b"Subtype") {
                stream.dict.set("Subtype", "Form");
            }
            Some(id)
        }
        _ => None,
    })
}
