//! EVB-specific appearance selection & slice hooks (adding live FreeText
//! `edits`, `stamp` extraction, and full EVB `flatten_viewer_appearances` on
//! top of `evb_pdf_reader`'s shared slice pipeline).
use super::{stamp, Reference, ViewerIndexes, ViewerSourceSession};
use crate::pdf_source::{ByteSource, TargetedLoader};
use crate::print_layout::flatten_viewer_appearances;
use crate::types::{
    annotation_print_flags, domain_error, format_pdfjs_annotation_ref, rect_object, set_print_flag,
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
use std::cell::RefCell;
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

pub(crate) fn evb_read_viewer_slice_with_prefix<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    page_number: u32,
    tail: &[u8],
    prefix_len: usize,
) -> Result<Vec<u8>> {
    read_selected_slice(
        &session.source,
        session.len,
        &mut session.indexes,
        page_number,
        tail,
        prefix_len,
    )
}

/// Flatten visible appearances for document jobs using the viewer's display policy.
pub fn page_slice<S: ByteSource>(
    session: &mut ViewerSourceSession<S>,
    page_number: u32,
    annotations: bool,
) -> Result<Vec<u8>> {
    let options = EvbSliceOptions {
        intent: if annotations {
            Intent::Display
        } else {
            Intent::None
        },
        ..Default::default()
    };
    slice::read_selected_page_slice(
        &session.source,
        session.len,
        &mut session.indexes,
        page_number,
        MAX_SLICE_BYTES,
        0,
        &options,
    )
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
    let options: EvbSliceOptions =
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

impl SliceHooks for EvbSliceOptions {
    fn print(&self) -> bool {
        self.intent == Intent::Print
    }

    fn has_edits(&self) -> bool {
        self.edits.is_some()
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

        let mut prepared_guard = self.prepared_edits.borrow_mut();
        let prepared = prepared_guard.as_mut();
        let mut widgets = WidgetPaint::new();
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
                Some(edits::SourceEntryKind::Retain) => {
                    matched_source_ids.insert(id);
                    if excluded_by_filter {
                        continue;
                    }
                    if let Some(appearance) =
                        build_untouched_appearance(target, &dict, &mut widgets, print)?
                    {
                        selected.push(Object::Dictionary(appearance));
                    }
                }
                None => {
                    if let Some(appearance) =
                        build_untouched_appearance(target, &dict, &mut widgets, print)?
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

    fn apply_edits(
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

    fn flatten_appearances(
        &self,
        document: &mut Document,
        page_id: ObjectId,
        source_streams: &HashMap<ObjectId, (u64, u64)>,
    ) -> Result<()> {
        flatten_viewer_appearances(document, page_id, source_streams, self.print())
    }
}
