//! EVB-specific appearance selection & slice hooks (adding live FreeText
//! `edits`, `stamp` extraction, and full EVB `flatten_viewer_appearances` on
//! top of `evb_pdf_reader`'s shared slice pipeline).
use super::{stamp, Reference, ViewerSourceSession};
use crate::pdf_source::{ByteSource, TargetedLoader};
use crate::print_layout::flatten_viewer_appearances;
use crate::types::{
    annotation_print_flags, domain_error, format_pdf_object_ref, rect_object, set_print_flag,
    PdfObjectSource, Result,
};
use evb_native_support::NativeErrorCode;
use evb_pdf_reader::pdf_source::viewer::appearances::{
    build_untouched_appearance, flags_visible, prepare_slice_page_box, Intent, PageBox, SliceHooks,
    WidgetPaint, MAX_ANNOTATIONS, MAX_SLICE_BYTES,
};
use evb_pdf_reader::pdf_source::viewer::layers;
use evb_pdf_reader::pdf_source::viewer::slice;
use lopdf::{Dictionary, Document, Object, ObjectId};
use serde::Deserialize;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

#[path = "viewer_edits.rs"]
mod edits;
#[cfg(test)]
#[path = "viewer_edits_tests.rs"]
mod edits_tests;

#[cfg(test)]
pub(super) type SliceOptions = EvbSliceOptions;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct EvbSliceOptions {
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
    let mut session = ViewerSourceSession::request(source, len)?;
    evb_read_viewer_slice_with_prefix(&mut session, page_number, tail, prefix_len)
}

pub fn evb_read_viewer_slice_with_prefix<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    page_number: u32,
    tail: &[u8],
    prefix_len: usize,
) -> Result<Vec<u8>> {
    read_selected_slice(session, page_number, tail, prefix_len, None)
}

/// Flatten visible appearances for document jobs under the requested rendering intent.
pub fn page_slice<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    page_number: u32,
    intent: Intent,
) -> Result<Vec<u8>> {
    let options = EvbSliceOptions {
        intent,
        ..Default::default()
    };
    let hooks = EvbSliceHooks {
        options: &options,
        source: &session.source,
        file_scan: None,
        large_packed_scans: !cfg!(target_arch = "wasm32"),
    };
    slice::read_selected_page_slice(
        &session.source,
        session.len,
        &mut session.indexes,
        page_number,
        MAX_SLICE_BYTES,
        0,
        &hooks,
    )
}

pub(crate) fn read_selected_slice<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    page_number: u32,
    tail: &[u8],
    prefix_len: usize,
    file_scan: Option<&Cell<Option<slice::FileScan>>>,
) -> Result<Vec<u8>> {
    let (source, len, indexes) = (&session.source, session.len, &mut session.indexes);
    if tail.len() > edits::MAX_EDITS_TAIL_BYTES {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Oversized viewer appearance options",
        ));
    }
    let mut options: EvbSliceOptions =
        crate::parse_json_sidecar_bytes(tail, "viewer appearance options")?;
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
    if let Some(slice_edits) = options.edits.take() {
        let prepared = edits::prepare_slice_edits(slice_edits)?;
        *options.prepared_edits.borrow_mut() = Some(prepared);
    }
    let hooks = EvbSliceHooks {
        options: &options,
        source,
        file_scan,
        large_packed_scans: file_scan.is_some(),
    };
    slice::read_selected_page_slice(
        source,
        len,
        indexes,
        page_number,
        MAX_SLICE_BYTES,
        prefix_len,
        &hooks,
    )
}

pub(super) struct EvbSliceHooks<'a, B: ByteSource + ?Sized> {
    pub(super) options: &'a EvbSliceOptions,
    pub(super) source: &'a B,
    pub(super) file_scan: Option<&'a Cell<Option<slice::FileScan>>>,
    pub(super) large_packed_scans: bool,
}

impl<B: ByteSource + ?Sized> SliceHooks for EvbSliceHooks<'_, B> {
    fn file_scan(&self) -> Option<&Cell<Option<slice::FileScan>>> {
        self.file_scan
    }

    fn large_packed_scans(&self) -> bool {
        self.large_packed_scans
    }

    fn print(&self) -> bool {
        self.options.print()
    }

    fn has_edits(&self) -> bool {
        self.options.has_edits()
    }

    fn layer_config(&self) -> layers::LayerConfig {
        self.options.layer_config()
    }

    fn select<S: ByteSource + ?Sized>(
        &self,
        target: &mut TargetedLoader<'_, '_, S>,
        page_id: ObjectId,
        page_number: u32,
        page: &mut Dictionary,
    ) -> Result<()> {
        self.options.select_impl(target, page_id, page_number, page)
    }

    fn apply_edits(
        &self,
        document: &mut Document,
        page_id: ObjectId,
        max_bytes: usize,
    ) -> Result<()> {
        self.options.apply_edits_impl(document, page_id, max_bytes)
    }

    fn flatten_appearances(
        &self,
        document: &mut Document,
        page_id: ObjectId,
        source_streams: &HashMap<ObjectId, (u64, u64)>,
    ) -> Result<()> {
        flatten_viewer_appearances(
            document,
            page_id,
            source_streams,
            self.options.print(),
            self.source,
        )
    }
}

impl EvbSliceOptions {
    fn print(&self) -> bool {
        self.intent == Intent::Print
    }

    fn has_edits(&self) -> bool {
        self.edits.is_some() || self.prepared_edits.borrow().is_some()
    }

    fn layer_config(&self) -> layers::LayerConfig {
        let intent = self.layer_intent.unwrap_or(match self.intent {
            Intent::Print => layers::LayerIntent::Print,
            Intent::None | Intent::Display => layers::LayerIntent::Display,
        });
        layers::LayerConfig::new(self.layer_policy, intent)
    }

    fn select_impl<S: ByteSource + ?Sized>(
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

        let mut prepared_guard = self.prepared_edits.borrow_mut();
        let prepared = prepared_guard.as_mut();
        let mut widgets = WidgetPaint::new();
        let mut parent_budget = MAX_ANNOTATIONS;
        let mut selected = Vec::new();
        let mut seen = HashSet::new();
        let mut matched_source_ids = HashSet::new();
        let mut pending_imports = Vec::new();
        let print = self.print();

        for (index, entry) in entries.into_iter().enumerate() {
            let id = match entry {
                Object::Reference(reference) => {
                    let actual = target.resolve_object_id(reference)?;
                    if !seen.insert(actual) {
                        continue;
                    }
                    format_pdf_object_ref(actual)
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
                    if !flags_visible(flags, print) {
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
                Some(edits::SourceEntryKind::Retain) | None => {
                    if edit_kind.is_some() {
                        matched_source_ids.insert(id);
                    }
                    if excluded_by_filter {
                        continue;
                    }
                    let Some(appearance) =
                        build_untouched_appearance(target, &dict, &mut widgets, print)?
                    else {
                        continue;
                    };
                    // Projection drops the field flags when it selects stored art.
                    // Check them here, before copying that stream into a print slice.
                    if print
                        && appearance.has(b"AP")
                        && matches!(
                            appearance.get(b"Subtype").and_then(Object::as_name),
                            Ok(b"Widget")
                        )
                    {
                        use evb_pdf_reader::pdf_source::viewer::{
                            collect_widget_chain, inherited_value,
                        };
                        let Some(chain) = collect_widget_chain(target, &dict, &mut parent_budget)?
                        else {
                            continue;
                        };
                        if matches!(inherited_value(target,&chain,b"Ff")?,Some(Object::Integer(flags)) if flags & (1<<13)!=0)
                        {
                            continue;
                        }
                    }
                    selected.push(Object::Dictionary(appearance));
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
            if !flags_visible(append.flags, print) {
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

    fn apply_edits_impl(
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

#[cfg(test)]
mod page_slice_tests {
    use super::*;
    use lopdf::{dictionary, Stream};

    fn build_print_intent_fixture() -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let make_annot = |doc: &mut Document, rect: [i64; 4], flags: i64, op: &str| {
            let ap = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                },
                format!("q {op} 0 0 100 100 re f Q").into_bytes(),
            ));
            doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Square",
                "Rect" => rect.into_iter().map(Object::from).collect::<Vec<_>>(),
                "F" => flags,
                "AP" => dictionary! { "N" => ap },
            })
        };
        let print_only = make_annot(&mut doc, [20, 180, 120, 280], 4, "0.88 0.08 0.08 rg");
        let display_only = make_annot(&mut doc, [180, 180, 280, 280], 0, "0.08 0.14 0.88 rg");
        let noview_print = make_annot(&mut doc, [20, 20, 120, 120], 36, "0.08 0.72 0.14 rg");
        let hidden = make_annot(&mut doc, [180, 20, 280, 120], 2, "0.84 0.08 0.84 rg");

        let ocg_print = doc.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("PrintOnlyLayer"),
            "Usage" => dictionary! {
                "Print" => dictionary! { "PrintState" => "ON" },
                "View" => dictionary! { "ViewState" => "OFF" },
            },
        });
        let ocg_screen = doc.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("ScreenOnlyLayer"),
            "Usage" => dictionary! {
                "Print" => dictionary! { "PrintState" => "OFF" },
                "View" => dictionary! { "ViewState" => "ON" },
            },
        });
        let ocg_default_off = doc.add_object(dictionary! {
            "Type" => "OCG",
            "Name" => Object::string_literal("DefaultOffLayer"),
            "Usage" => dictionary! {
                "Print" => dictionary! { "PrintState" => "ON" },
                "View" => dictionary! { "ViewState" => "OFF" },
            },
        });
        let contents = doc.add_object(Stream::new(
            dictionary! {},
            b"/OC /P BDC 0 0 10 10 re f EMC /OC /S BDC 20 0 10 10 re f EMC /OC /D BDC 40 0 10 10 re f EMC"
                .to_vec(),
        ));
        let pages_id = doc.new_object_id();
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 300.into()],
            "Contents" => contents,
            "Resources" => dictionary! {
                "Properties" => dictionary! {
                    "P" => ocg_print,
                    "S" => ocg_screen,
                    "D" => ocg_default_off,
                },
            },
            "Annots" => vec![
                Object::Reference(print_only),
                Object::Reference(display_only),
                Object::Reference(noview_print),
                Object::Reference(hidden),
            ],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1_i64,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "OCProperties" => dictionary! {
                "OCGs" => vec![
                    Object::Reference(ocg_print),
                    Object::Reference(ocg_screen),
                    Object::Reference(ocg_default_off),
                ],
                "D" => dictionary! {
                    "BaseState" => "ON",
                    "ON" => vec![Object::Reference(ocg_print), Object::Reference(ocg_screen)],
                    "OFF" => vec![Object::Reference(ocg_default_off)],
                },
            },
        });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn slice_flattened_xobject_colors(slice_bytes: &[u8]) -> Vec<String> {
        let doc = Document::load_mem(slice_bytes).unwrap();
        let page_id = *doc.get_pages().get(&1).unwrap();
        let page = doc.get_dictionary(page_id).unwrap();
        assert!(!page.has(b"Annots"), "slice should flatten annotations");
        let Ok(res) = page.get_deref(b"Resources", &doc).and_then(Object::as_dict) else {
            return Vec::new();
        };
        let Ok(xobjs) = res.get_deref(b"XObject", &doc).and_then(Object::as_dict) else {
            return Vec::new();
        };
        let mut colors = Vec::new();
        for (_, obj) in xobjs.iter() {
            if let Some(stream) = doc.resolved(obj).ok().and_then(|v| v.as_stream().ok()) {
                let text = String::from_utf8_lossy(&stream.content).into_owned();
                colors.push(text);
            }
        }
        colors
    }

    fn slice_off_ocg_names(slice_bytes: &[u8]) -> Vec<String> {
        let doc = Document::load_mem(slice_bytes).unwrap();
        let catalog = doc.catalog().unwrap();
        let props = catalog
            .get_deref(b"OCProperties", &doc)
            .unwrap()
            .as_dict()
            .unwrap();
        let d = props.get_deref(b"D", &doc).unwrap().as_dict().unwrap();
        let off = d.get_deref(b"OFF", &doc).unwrap().as_array().unwrap();
        let mut names: Vec<String> = off
            .iter()
            .map(|entry| {
                let ocg = doc.resolved(entry).unwrap().as_dict().unwrap();
                String::from_utf8_lossy(ocg.get(b"Name").unwrap().as_str().unwrap()).into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn page_slice_selects_print_vs_display_annotations_and_layers() {
        let pdf = build_print_intent_fixture();
        let mut session =
            ViewerSourceSession::persistent(pdf.as_slice(), pdf.len() as u64).unwrap();

        let print_slice = page_slice(&mut session, 1, Intent::Print).unwrap();
        let print_colors = slice_flattened_xobject_colors(&print_slice);
        assert_eq!(print_colors.len(), 2);
        assert!(print_colors.iter().any(|s| s.contains("0.88 0.08 0.08 rg")));
        assert!(print_colors.iter().any(|s| s.contains("0.08 0.72 0.14 rg")));
        assert_eq!(
            slice_off_ocg_names(&print_slice),
            vec!["DefaultOffLayer", "ScreenOnlyLayer"]
        );

        let display_slice = page_slice(&mut session, 1, Intent::Display).unwrap();
        let display_colors = slice_flattened_xobject_colors(&display_slice);
        assert_eq!(display_colors.len(), 2);
        assert!(display_colors
            .iter()
            .any(|s| s.contains("0.88 0.08 0.08 rg")));
        assert!(display_colors
            .iter()
            .any(|s| s.contains("0.08 0.14 0.88 rg")));
        assert_eq!(
            slice_off_ocg_names(&display_slice),
            vec!["DefaultOffLayer", "PrintOnlyLayer"]
        );

        let none_slice = page_slice(&mut session, 1, Intent::None).unwrap();
        assert!(slice_flattened_xobject_colors(&none_slice).is_empty());
    }
}
