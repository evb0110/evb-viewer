//! Select appearances before page-local object renumbering. No annotation
//! dictionaries, actions, attachments or source-page references leave the slice.
use super::{
    annotations, collect_widget_chain, flatten_readonly_viewer_appearances, inherited_value,
    layers, slice, ViewerIndexes, ViewerSourceSession,
};
use crate::page_geometry::{intersect_rect, read_normalized_rect};
use crate::pdf_source::{ByteSource, ObjectHeaders, TargetedLoader};
use crate::types::{
    annotation_print_flags, domain_error, format_pdfjs_annotation_ref,
    parse_default_appearance_bytes, parse_json_sidecar_bytes, set_print_flag, Result,
};
use evb_pdf_wasm_support::NativeErrorCode;
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

pub const MAX_SLICE_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_ANNOTATIONS: usize = 16_384;
pub const MAX_ORDINARY_TAIL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Intent {
    #[default]
    None,
    Display,
    Print,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PageBox {
    #[default]
    View,
    Media,
}

/// Extension hook allowing `evb-pdf-page-ops` to plug in EVB-specific live
/// FreeText edits and full FreeText/markup appearance synthesis while sharing
/// 100% of `evb-pdf-reader`'s slice extraction, layer freezing, bilevel scan
/// tiling, knockout clipping, and JPX handling.
pub trait SliceHooks {
    fn print(&self) -> bool;

    fn has_edits(&self) -> bool {
        false
    }

    fn layer_config(&self) -> layers::LayerConfig;

    fn select<S: ByteSource + ?Sized>(
        &self,
        target: &mut TargetedLoader<'_, '_, S>,
        page_id: ObjectId,
        page_number: u32,
        page: &mut Dictionary,
    ) -> Result<()>;

    fn apply_edits(
        &self,
        _document: &mut Document,
        _page_id: ObjectId,
        _max_bytes: usize,
    ) -> Result<()> {
        Ok(())
    }

    fn flatten_appearances(
        &self,
        document: &mut Document,
        page_id: ObjectId,
        source_streams: &HashMap<ObjectId, (u64, u64)>,
    ) -> Result<()> {
        flatten_readonly_viewer_appearances(document, page_id, source_streams)
    }
}

/// Read-only slice options accepted by `evb-pdf-reader.wasm` (op 55).
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReaderSliceOptions {
    #[serde(default)]
    pub intent: Intent,
    #[serde(default, rename = "box")]
    pub page_box: PageBox,
    #[serde(default)]
    pub hidden_annotation_ids: HashSet<String>,
    pub annotation_id: Option<String>,
    #[serde(default)]
    pub layer_policy: layers::LayerPolicy,
    #[serde(default)]
    pub layer_intent: Option<layers::LayerIntent>,
    #[serde(default)]
    pub password: Option<String>,
}

pub fn flags_visible(flags: i64, print: bool) -> bool {
    if flags & 2 != 0 {
        return false;
    }
    if print {
        flags & 4 != 0
    } else {
        flags & 32 == 0
    }
}

/// Normalizes CropBox/MediaBox selection and clears `/Contents` + `/Group` when
/// rendering a single isolated annotation.
pub fn prepare_slice_page_box<S: ByteSource + ?Sized>(
    target: &TargetedLoader<'_, '_, S>,
    page_box: PageBox,
    has_single_annotation: bool,
    page: &mut Dictionary,
) {
    // Hayro clips to the raw intersection. Match resolve_page_view's
    // MediaBox fallback when the inherited CropBox has no visible area.
    let rect = |key: &[u8]| {
        read_normalized_rect(&target.document, page.get(key).ok()?)
            .ok()
            .flatten()
    };
    if page_box == PageBox::Media
        || (page.has(b"CropBox")
            && rect(b"CropBox")
                .and_then(|crop| intersect_rect(crop, rect(b"MediaBox")?))
                .is_none())
    {
        page.remove(b"CropBox");
    }
    if has_single_annotation {
        page.remove(b"Contents");
        page.remove(b"Group");
    }
}

pub fn build_untouched_appearance<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    dict: &Dictionary,
    widgets: &mut WidgetPaint,
    print: bool,
) -> Result<Option<Dictionary>> {
    target.load_dict_keys_shallow(dict, &[b"F", b"Subtype"])?;
    let flags = annotation_print_flags(&target.document, dict);
    if !flags_visible(flags, print) {
        return Ok(None);
    }
    let Ok(subtype) = dict
        .get_deref(b"Subtype", &target.document)
        .and_then(Object::as_name)
    else {
        return Ok(None);
    };
    if matches!(subtype, b"Popup" | b"FileAttachment" | b"Text") && !dict.has(b"AP") && !print {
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

impl SliceHooks for ReaderSliceOptions {
    fn print(&self) -> bool {
        self.intent == Intent::Print
    }

    fn layer_config(&self) -> layers::LayerConfig {
        let intent = self.layer_intent.unwrap_or(match self.intent {
            Intent::Print => layers::LayerIntent::Print,
            Intent::None | Intent::Display => layers::LayerIntent::Display,
        });
        layers::LayerConfig::new(self.layer_policy, intent)
    }

    fn select<S: ByteSource + ?Sized>(
        &self,
        target: &mut TargetedLoader<'_, '_, S>,
        page_id: ObjectId,
        page_number: u32,
        page: &mut Dictionary,
    ) -> Result<()> {
        prepare_slice_page_box(target, self.page_box, self.annotation_id.is_some(), page);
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

        let mut widgets = WidgetPaint::new();
        let mut selected = Vec::new();
        let mut seen = HashSet::new();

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
            let excluded_by_filter = self
                .annotation_id
                .as_ref()
                .is_some_and(|selected| selected != &id)
                || self.hidden_annotation_ids.contains(&id);
            if excluded_by_filter {
                continue;
            }
            let Object::Dictionary(dict) = target.ensure_resolved_object(entry)? else {
                continue;
            };
            if let Some(appearance) =
                build_untouched_appearance(target, &dict, &mut widgets, self.print())?
            {
                selected.push(Object::Dictionary(appearance));
            }
        }
        if !selected.is_empty() {
            page.set("Annots", selected);
        }
        Ok(())
    }
}

pub fn read_viewer_slice<S: ByteSource>(
    source: S,
    len: u64,
    page_number: u32,
    tail: &[u8],
) -> Result<Vec<u8>> {
    ViewerSourceSession::request_decrypting(source, len)?.read_viewer_slice_with_prefix(
        page_number,
        tail,
        0,
    )
}

impl<S: ByteSource> ViewerSourceSession<S> {
    /// One page's rendering slice (`OP_READ_VIEWER_SLICE`) after `prefix_len`
    /// reserved bytes, using read-only appearance flattening.
    pub fn read_viewer_slice_with_prefix(
        &mut self,
        page_number: u32,
        tail: &[u8],
        prefix_len: usize,
    ) -> Result<Vec<u8>> {
        if tail.len() > MAX_ORDINARY_TAIL_BYTES {
            return Err(domain_error(
                NativeErrorCode::TooLarge,
                "Oversized viewer appearance options",
            ));
        }
        let options: ReaderSliceOptions =
            parse_json_sidecar_bytes(tail, "viewer appearance options")?;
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
        self.prepare_backing(ObjectHeaders::Viewer, options.password.as_deref())?;
        let (source, len, indexes) = self.active_backing();
        slice::read_selected_page_slice(
            &source,
            len,
            indexes,
            page_number,
            MAX_SLICE_BYTES,
            prefix_len,
            &options,
        )
    }

    /// Runs `slice::read_selected_page_slice` with custom EVB slice hooks
    /// (edits + full EVB appearance flattener).
    pub fn read_viewer_slice_with_hooks(
        &mut self,
        page_number: u32,
        max_bytes: usize,
        prefix_len: usize,
        password: Option<&str>,
        hooks: &impl SliceHooks,
    ) -> Result<Vec<u8>> {
        self.prepare_backing(ObjectHeaders::Viewer, password)?;
        let (source, len, indexes) = self.active_backing();
        slice::read_selected_page_slice(
            &source,
            len,
            indexes,
            page_number,
            max_bytes,
            prefix_len,
            hooks,
        )
    }
}

/// One lazy set of form defaults per page. The field tree, its other pages,
/// actions, and XFA packets are never copied into a rendering slice.
pub struct WidgetPaint {
    defaults: Option<Dictionary>,
    work: annotations::WorkBudget,
}

impl Default for WidgetPaint {
    fn default() -> Self {
        Self::new()
    }
}

impl WidgetPaint {
    pub fn new() -> Self {
        Self {
            defaults: None,
            work: annotations::WorkBudget::for_page(),
        }
    }

    pub fn select<S: ByteSource + ?Sized>(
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
pub fn selected_appearance<S: ByteSource + ?Sized>(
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

pub fn read_selected_page_slice_pub<B: ByteSource + ?Sized>(
    source: &B,
    len: u64,
    indexes: &mut ViewerIndexes,
    page_number: u32,
    max_bytes: usize,
    prefix_len: usize,
    hooks: &impl SliceHooks,
) -> Result<Vec<u8>> {
    slice::read_selected_page_slice(
        source,
        len,
        indexes,
        page_number,
        max_bytes,
        prefix_len,
        hooks,
    )
}
