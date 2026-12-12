//! Live native FreeText edit plans (`retain`, `delete`, `replace`, `append`)
//! for viewer page slices.
//!
//! Writer appearance PDFs are decoded under strict per-document and aggregate
//! ceilings, verified as single-page plaintext PDFs, and only the selected
//! `/AP /N` Form XObject streams and their sanitized resource subgraphs are
//! imported with fresh object IDs after the main slice graph is renumbered.

use super::super::viewer_index;
use super::*;
use base64::Engine as _;

pub(super) const MAX_ORDINARY_TAIL_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_EDITS_TAIL_BYTES: usize = 52 * 1024 * 1024;
pub(super) const MAX_EDIT_DOCUMENTS: usize = 256;
pub(super) const MAX_EDIT_ENTRIES: usize = 16_384;
pub(super) const MAX_EDIT_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_EDIT_AGGREGATE_BYTES: usize = 32 * 1024 * 1024;

const MAX_ANNOTATION_ID_BYTES: usize = 128;
const MIN_BYTES_PER_INDIRECT_OBJECT: usize = 16;

/// ISO 32000-1 Table 33: complete set of standard `/Resources` dictionary keys.
const RESOURCE_CATEGORY_KEYS: &[&[u8]] = &[
    b"ExtGState",
    b"ColorSpace",
    b"Pattern",
    b"Shading",
    b"XObject",
    b"Font",
    b"ProcSet",
    b"Properties",
];

/// Object `/Type` values that must never be admitted from a writer appearance
/// document into a viewer page slice.
const FORBIDDEN_WRITER_OBJECT_TYPES: &[&[u8]] = &[
    b"Page",
    b"Pages",
    b"Catalog",
    b"Annot",
    b"Action",
    b"Filespec",
    b"EmbeddedFile",
    b"Outlines",
    b"Outline",
    b"StructTreeRoot",
    b"StructElem",
    b"Metadata",
    b"Threads",
    b"Bead",
    b"Sig",
    b"ObjStm",
    b"XRef",
];

/// Untyped action `/S` values that must never be admitted from a writer
/// appearance document even if `/Type /Action` was omitted.
const FORBIDDEN_ACTION_SUBTYPES: &[&[u8]] = &[
    b"JavaScript",
    b"Launch",
    b"URI",
    b"GoTo",
    b"GoToR",
    b"GoToE",
    b"Named",
    b"SubmitForm",
    b"ResetForm",
    b"ImportData",
    b"RichMediaExecute",
];

/// Keys stripped from writer stream dictionaries and typed PDF dictionaries so
/// scripts, actions, metadata, file specs, external links, and page-tree
/// backlinks are neither loaded nor emitted.
const STRIPPED_WRITER_NON_PAINT_KEYS: &[&[u8]] = &[
    b"Parent",
    b"Annots",
    b"A",
    b"AA",
    b"OpenAction",
    b"JS",
    b"JavaScript",
    b"Metadata",
    b"PieceInfo",
    b"LastModified",
    b"StructParent",
    b"StructParents",
    b"StructTreeRoot",
    b"Outlines",
    b"AcroForm",
    b"Thumb",
    b"Threads",
    b"PageLabels",
    b"ViewerPreferences",
    b"OPI",
    b"Measure",
    b"PTData",
    b"FS",
    b"EF",
    b"URI",
    b"GoToR",
    b"GoToE",
    b"Launch",
    b"Ref",
    b"F",
    b"FFilter",
    b"FDecodeParms",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SliceEdits {
    #[serde(deserialize_with = "deserialize_edit_documents")]
    pub(super) documents: Vec<String>,
    #[serde(deserialize_with = "deserialize_edit_entries")]
    pub(super) entries: Vec<SliceEditEntry>,
}

fn deserialize_edit_documents<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<String>, D::Error> {
    deserialize_bounded_vec::<D, String, MAX_EDIT_DOCUMENTS>(deserializer)
}

fn deserialize_edit_entries<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<SliceEditEntry>, D::Error> {
    deserialize_bounded_vec::<D, SliceEditEntry, MAX_EDIT_ENTRIES>(deserializer)
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum SliceEditEntry {
    Retain {
        id: String,
    },
    Delete {
        id: String,
    },
    Append {
        id: String,
        appearance_document: usize,
        appearance_index: usize,
    },
    Replace {
        id: String,
        appearance_document: usize,
        appearance_index: usize,
    },
}

impl SliceEditEntry {
    pub(super) fn id(&self) -> &str {
        match self {
            Self::Retain { id }
            | Self::Delete { id }
            | Self::Append { id, .. }
            | Self::Replace { id, .. } => id,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum SourceEntryKind {
    Retain,
    Delete,
    Replace {
        appearance_document: usize,
        rect: PdfRect,
        ap_stream_id: ObjectId,
    },
    Append,
}

#[derive(Clone)]
pub(super) struct AppendEntry {
    pub(super) id: String,
    pub(super) appearance_document: usize,
    pub(super) rect: PdfRect,
    pub(super) flags: i64,
    pub(super) ap_stream_id: ObjectId,
}

#[derive(Clone, Copy)]
pub(super) struct PendingImport {
    pub(super) slot_index: usize,
    pub(super) appearance_document: usize,
    pub(super) ap_stream_id: ObjectId,
}

struct PreparedWriterDocument {
    bytes: Vec<u8>,
    base: u64,
    version: String,
    index: XrefIndex,
    parts: TargetedParts,
    alias_map: HashMap<ObjectId, Option<ObjectId>>,
    forbidden_ids: HashSet<ObjectId>,
}

pub(super) struct PreparedSliceEdits {
    writer_docs: Vec<Option<PreparedWriterDocument>>,
    pub(super) by_id: HashMap<String, SourceEntryKind>,
    pub(super) required_source_count: usize,
    pub(super) appends: Vec<AppendEntry>,
    pub(super) pending_imports: Vec<PendingImport>,
}

#[derive(Clone, Copy)]
struct ValidatedWriterAnnotation {
    rect: PdfRect,
    flags: i64,
    ap_stream_id: ObjectId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitKind {
    General,
    Resources,
}

fn invalid_edit(message: impl Into<String>) -> Box<dyn Error> {
    domain_error(NativeErrorCode::InvalidRequest, message)
}

fn edit_too_large(message: impl Into<String>) -> Box<dyn Error> {
    domain_error(NativeErrorCode::TooLarge, message)
}

fn slice_too_large(max_bytes: usize) -> Box<dyn Error> {
    domain_error(
        NativeErrorCode::TooLarge,
        format!("Viewer page slice exceeds the {max_bytes}-byte admission ceiling"),
    )
}

pub(super) fn prepare_slice_edits(edits: &mut SliceEdits) -> Result<PreparedSliceEdits> {
    if edits.documents.len() > MAX_EDIT_DOCUMENTS {
        return Err(edit_too_large(
            "Viewer edit appearance document count exceeds its limit",
        ));
    }
    if edits.entries.len() > MAX_EDIT_ENTRIES {
        return Err(edit_too_large("Viewer edit entry count exceeds its limit"));
    }

    let mut seen_ids = HashSet::with_capacity(edits.entries.len());
    let mut referenced_by_doc: BTreeMap<usize, HashSet<usize>> = BTreeMap::new();
    for entry in &edits.entries {
        let id = entry.id();
        if id.is_empty() || id.len() > MAX_ANNOTATION_ID_BYTES {
            return Err(invalid_edit("Invalid viewer edit annotation id"));
        }
        if !seen_ids.insert(id) {
            return Err(invalid_edit("Duplicate viewer edit annotation id"));
        }
        if let SliceEditEntry::Append {
            appearance_document,
            appearance_index,
            ..
        }
        | SliceEditEntry::Replace {
            appearance_document,
            appearance_index,
            ..
        } = entry
        {
            if *appearance_document >= edits.documents.len() {
                return Err(invalid_edit(
                    "Viewer edit appearance document index is out of bounds",
                ));
            }
            referenced_by_doc
                .entry(*appearance_document)
                .or_default()
                .insert(*appearance_index);
        }
    }

    let max_doc_base64_bytes = MAX_EDIT_DOCUMENT_BYTES.div_ceil(3) * 4;
    let doc_count = edits.documents.len();
    let mut decoded_documents = Vec::with_capacity(doc_count);
    let mut aggregate_bytes = 0usize;
    // Drain base64 strings as they decode so we never retain both base64 and
    // decoded PDF bytes simultaneously, while preserving aggregate size checks
    // before parsing any individual document.
    for encoded in edits.documents.drain(..) {
        if encoded.len() > max_doc_base64_bytes {
            return Err(edit_too_large(
                "Viewer edit appearance document exceeds the 16 MiB ceiling",
            ));
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&encoded)
            .map_err(|_| invalid_edit("Invalid base64 in viewer edit appearance document"))?;
        drop(encoded);
        if decoded.len() > MAX_EDIT_DOCUMENT_BYTES {
            return Err(edit_too_large(
                "Viewer edit appearance document exceeds the 16 MiB ceiling",
            ));
        }
        aggregate_bytes = aggregate_bytes
            .checked_add(decoded.len())
            .filter(|&total| total <= MAX_EDIT_AGGREGATE_BYTES)
            .ok_or_else(|| {
                edit_too_large(
                    "Aggregate viewer edit appearance documents exceed the 32 MiB ceiling",
                )
            })?;
        decoded_documents.push(decoded);
    }

    // Validate and keep each referenced parsed writer document once so
    // `apply_prepared_edits` never double-parses it.
    let mut writer_docs = Vec::with_capacity(doc_count);
    let mut validated: HashMap<(usize, usize), ValidatedWriterAnnotation> = HashMap::new();
    let empty_indices = HashSet::new();
    for (doc_idx, decoded) in decoded_documents.drain(..).enumerate() {
        let indices = referenced_by_doc.get(&doc_idx).unwrap_or(&empty_indices);
        let (validated_doc, prepared_doc) = validate_writer_document(decoded, indices)?;
        for (annot_idx, info) in validated_doc {
            validated.insert((doc_idx, annot_idx), info);
        }
        writer_docs.push(if indices.is_empty() {
            None
        } else {
            Some(prepared_doc)
        });
    }

    let mut by_id = HashMap::with_capacity(edits.entries.len());
    let mut appends = Vec::new();
    let mut required_source_count = 0usize;
    for entry in edits.entries.drain(..) {
        match entry {
            SliceEditEntry::Retain { id } => {
                by_id.insert(id, SourceEntryKind::Retain);
                required_source_count += 1;
            }
            SliceEditEntry::Delete { id } => {
                by_id.insert(id, SourceEntryKind::Delete);
                required_source_count += 1;
            }
            SliceEditEntry::Replace {
                id,
                appearance_document,
                appearance_index,
            } => {
                let info = validated[&(appearance_document, appearance_index)];
                by_id.insert(
                    id,
                    SourceEntryKind::Replace {
                        appearance_document,
                        rect: info.rect,
                        ap_stream_id: info.ap_stream_id,
                    },
                );
                required_source_count += 1;
            }
            SliceEditEntry::Append {
                id,
                appearance_document,
                appearance_index,
            } => {
                let info = validated[&(appearance_document, appearance_index)];
                by_id.insert(id.clone(), SourceEntryKind::Append);
                appends.push(AppendEntry {
                    id,
                    appearance_document,
                    rect: info.rect,
                    flags: info.flags,
                    ap_stream_id: info.ap_stream_id,
                });
            }
        }
    }

    Ok(PreparedSliceEdits {
        writer_docs,
        by_id,
        required_source_count,
        appends,
        pending_imports: Vec::new(),
    })
}

struct OpenedWriterDoc<'r, 'a> {
    target: TargetedLoader<'r, 'a, [u8]>,
    alias_map: HashMap<ObjectId, Option<ObjectId>>,
    forbidden_ids: HashSet<ObjectId>,
    annots: Vec<Object>,
}

fn open_writer_document<'r, 'a>(
    reader: &'a Reader<'r, [u8]>,
    index: &'a XrefIndex,
) -> Result<OpenedWriterDoc<'r, 'a>> {
    let mut target = TargetedLoader::new(reader, index);
    let (sparse_page_id, raw_ancestors) = target.load_viewer_page_branch(1)?;
    let resolver = PageTreeResolver::new(&target.document)?;
    if resolver.page_count() != 1 {
        return Err(invalid_edit(
            "Viewer edit appearance document must contain exactly one page",
        ));
    }
    let verified_page_id = resolver.page_id(&target.document, 1)?;
    if verified_page_id != sparse_page_id {
        return Err(invalid_edit(
            "Viewer edit appearance document page tree is damaged",
        ));
    }

    let mut alias_map: HashMap<ObjectId, Option<ObjectId>> = HashMap::new();
    let mut forbidden_ids: HashSet<ObjectId> = HashSet::new();

    let root_id = target
        .document
        .trailer
        .get(b"Root")?
        .as_reference()
        .map_err(|_| invalid_edit("Appearance document trailer /Root must be indirect"))?;
    let catalog_id = resolve_alias_strict(&mut target, root_id, &mut alias_map, &forbidden_ids)?
        .ok_or_else(|| invalid_edit("Appearance document catalog is missing or null"))?;
    let resolved_page_id = resolve_alias_strict(
        &mut target,
        verified_page_id,
        &mut alias_map,
        &forbidden_ids,
    )?
    .ok_or_else(|| invalid_edit("Appearance document page is missing or null"))?;

    let mut resolved_ancestors = Vec::with_capacity(raw_ancestors.len());
    for &ancestor_id in &raw_ancestors {
        let resolved =
            resolve_alias_strict(&mut target, ancestor_id, &mut alias_map, &forbidden_ids)?
                .ok_or_else(|| invalid_edit("Appearance document page ancestor is missing"))?;
        resolved_ancestors.push(resolved);
    }

    let annots = match target
        .document
        .get_dictionary(resolved_page_id)?
        .get(b"Annots")
        .cloned()
    {
        Ok(raw) => match resolve_object_strict(&mut target, raw, &mut alias_map, &forbidden_ids)? {
            Some(Object::Array(items)) => {
                if items.len() > MAX_EDIT_ENTRIES {
                    return Err(edit_too_large(
                        "Appearance document annotation count exceeds its limit",
                    ));
                }
                items
            }
            Some(Object::Null) | None => Vec::new(),
            Some(_) => {
                return Err(invalid_edit(
                    "Appearance document page /Annots must be an array",
                ));
            }
        },
        Err(_) => Vec::new(),
    };

    forbidden_ids.insert(root_id);
    forbidden_ids.insert(catalog_id);
    forbidden_ids.insert(verified_page_id);
    forbidden_ids.insert(resolved_page_id);
    for &id in raw_ancestors.iter().chain(resolved_ancestors.iter()) {
        forbidden_ids.insert(id);
    }
    if let Ok(Object::Reference(pages_ref)) =
        target.document.get_dictionary(catalog_id)?.get(b"Pages")
    {
        forbidden_ids.insert(*pages_ref);
    }
    for entry in &annots {
        if let Object::Reference(annot_ref) = *entry {
            forbidden_ids.insert(annot_ref);
        }
    }

    Ok(OpenedWriterDoc {
        target,
        alias_map,
        forbidden_ids,
        annots,
    })
}

fn validate_writer_document(
    doc_bytes: Vec<u8>,
    referenced_indices: &HashSet<usize>,
) -> Result<(
    HashMap<usize, ValidatedWriterAnnotation>,
    PreparedWriterDocument,
)> {
    let (base, version, index, results, parts, alias_map, forbidden_ids) = {
        let bytes = doc_bytes.as_slice();
        let (reader, index) = viewer_index(bytes, bytes.len() as u64, ObjectHeaders::Standard)?;
        let base = reader.base;
        let version = reader.version.clone();
        let mut doc = open_writer_document(&reader, &index)?;
        let mut results = HashMap::with_capacity(referenced_indices.len());

        let mut sorted_indices: Vec<usize> = referenced_indices.iter().copied().collect();
        sorted_indices.sort_unstable();

        for annot_idx in sorted_indices {
            let entry = doc
                .annots
                .get(annot_idx)
                .cloned()
                .ok_or_else(|| invalid_edit("Viewer edit appearance index is out of bounds"))?;
            let mut annot_forbidden = doc.forbidden_ids.clone();
            if let Object::Reference(annot_ref) = entry {
                annot_forbidden.remove(&annot_ref);
            }
            let Some(Object::Dictionary(annot_dict)) = resolve_object_strict(
                &mut doc.target,
                entry,
                &mut doc.alias_map,
                &annot_forbidden,
            )?
            else {
                return Err(invalid_edit(
                    "Viewer edit appearance entry is not an annotation dictionary",
                ));
            };

            doc.target
                .load_dict_keys_shallow(&annot_dict, &[b"Subtype", b"F"])?;
            let subtype = annot_dict
                .get(b"Subtype")
                .ok()
                .and_then(|value| doc.target.document.resolved(value).ok())
                .and_then(|value| value.as_name().ok());
            if subtype != Some(b"FreeText") {
                return Err(invalid_edit(
                    "Viewer edit appearance entry must be a FreeText annotation",
                ));
            }

            let rect_raw = annot_dict
                .get(b"Rect")
                .cloned()
                .map_err(|_| invalid_edit("Viewer edit FreeText appearance is missing /Rect"))?;
            preload_shallow_array_refs(
                &mut doc.target,
                &rect_raw,
                &mut doc.alias_map,
                &doc.forbidden_ids,
            )?;
            let rect = read_normalized_rect(&doc.target.document, &rect_raw)?
                .filter(|rect| {
                    rect.x1.is_finite()
                        && rect.y1.is_finite()
                        && rect.x2.is_finite()
                        && rect.y2.is_finite()
                        && rect.width() > 0.0
                        && rect.height() > 0.0
                })
                .ok_or_else(|| invalid_edit("Viewer edit FreeText appearance has invalid /Rect"))?;

            let flags = annotation_print_flags(&doc.target.document, &annot_dict);

            let ap_raw = annot_dict
                .get(b"AP")
                .cloned()
                .map_err(|_| invalid_edit("Viewer edit FreeText appearance is missing /AP"))?;
            let Some(Object::Dictionary(ap_dict)) = resolve_object_strict(
                &mut doc.target,
                ap_raw,
                &mut doc.alias_map,
                &doc.forbidden_ids,
            )?
            else {
                return Err(invalid_edit(
                    "Viewer edit FreeText appearance /AP must be a dictionary",
                ));
            };
            let normal_raw = ap_dict
                .get(b"N")
                .cloned()
                .map_err(|_| invalid_edit("Viewer edit FreeText appearance is missing /AP /N"))?;
            let Object::Reference(raw_ap_id) = normal_raw else {
                return Err(invalid_edit(
                    "Viewer edit FreeText appearance /AP /N must be an indirect Form XObject stream",
                ));
            };
            let ap_stream_id = resolve_alias_strict(
                &mut doc.target,
                raw_ap_id,
                &mut doc.alias_map,
                &doc.forbidden_ids,
            )?
            .ok_or_else(|| {
                invalid_edit(
                    "Viewer edit FreeText appearance /AP /N stream is missing or forbidden",
                )
            })?;
            if !matches!(
                doc.target.document.objects.get(&ap_stream_id),
                Some(Object::Stream(_))
            ) {
                return Err(invalid_edit(
                    "Viewer edit FreeText appearance /AP /N must resolve to a Form XObject stream",
                ));
            }

            validate_writer_ap_stream_header(
                &mut doc.target,
                ap_stream_id,
                bytes.len() as u64,
                &mut doc.alias_map,
                &doc.forbidden_ids,
            )?;

            results.insert(
                annot_idx,
                ValidatedWriterAnnotation {
                    rect,
                    flags,
                    ap_stream_id,
                },
            );
        }

        let parts = doc.target.into_parts();
        let alias_map = doc.alias_map;
        let forbidden_ids = doc.forbidden_ids;
        (
            base,
            version,
            index,
            results,
            parts,
            alias_map,
            forbidden_ids,
        )
    };

    Ok((
        results,
        PreparedWriterDocument {
            bytes: doc_bytes,
            base,
            version,
            index,
            parts,
            alias_map,
            forbidden_ids,
        },
    ))
}

fn validate_writer_ap_stream_header(
    target: &mut TargetedLoader<'_, '_, [u8]>,
    ap_stream_id: ObjectId,
    doc_len: u64,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
    forbidden_ids: &HashSet<ObjectId>,
) -> Result<()> {
    check_writer_stream_supported(target, ap_stream_id, doc_len, alias_map, forbidden_ids)?;
    let (type_obj, subtype_obj, bbox_obj, matrix_obj) =
        match target.document.objects.get(&ap_stream_id) {
            Some(Object::Stream(stream)) => (
                stream.dict.get(b"Type").ok().cloned(),
                stream.dict.get(b"Subtype").ok().cloned(),
                stream.dict.get(b"BBox").ok().cloned(),
                stream.dict.get(b"Matrix").ok().cloned(),
            ),
            _ => {
                return Err(invalid_edit(
                    "Viewer edit FreeText appearance /AP /N must be a stream",
                ))
            }
        };

    if let Some(type_obj) = type_obj {
        let resolved = resolve_object_strict(target, type_obj, alias_map, forbidden_ids)?;
        if !matches!(resolved, Some(Object::Name(name)) if name == b"XObject") {
            return Err(invalid_edit(
                "Viewer edit appearance /AP /N stream has invalid /Type",
            ));
        }
    }
    if let Some(subtype_obj) = subtype_obj {
        let resolved = resolve_object_strict(target, subtype_obj, alias_map, forbidden_ids)?;
        if !matches!(resolved, Some(Object::Name(name)) if name == b"Form") {
            return Err(invalid_edit(
                "Viewer edit appearance /AP /N stream must have /Subtype /Form",
            ));
        }
    }

    let bbox_obj = bbox_obj
        .ok_or_else(|| invalid_edit("Viewer edit appearance /AP /N stream is missing /BBox"))?;
    preload_shallow_array_refs(target, &bbox_obj, alias_map, forbidden_ids)?;
    let valid_bbox = read_normalized_rect(&target.document, &bbox_obj)?.is_some_and(|bbox| {
        bbox.x1.is_finite()
            && bbox.y1.is_finite()
            && bbox.x2.is_finite()
            && bbox.y2.is_finite()
            && bbox.width() > 0.0
            && bbox.height() > 0.0
    });
    if !valid_bbox {
        return Err(invalid_edit(
            "Viewer edit appearance /AP /N stream has invalid /BBox",
        ));
    }

    if let Some(matrix_obj) = matrix_obj {
        preload_shallow_array_refs(target, &matrix_obj, alias_map, forbidden_ids)?;
        let valid_matrix = numbers(&target.document, &matrix_obj, 6).is_some_and(|values| {
            values.iter().all(|v| v.is_finite())
                && values[0] * values[3] - values[1] * values[2] != 0.0
        });
        if !valid_matrix {
            return Err(invalid_edit(
                "Viewer edit appearance /AP /N stream has invalid /Matrix",
            ));
        }
    }
    Ok(())
}

pub(super) fn apply_prepared_edits(
    prepared: &mut PreparedSliceEdits,
    slice_doc: &mut Document,
    page_id: ObjectId,
    max_bytes: usize,
) -> Result<()> {
    if prepared.pending_imports.is_empty() {
        return Ok(());
    }
    let max_slice_objects = (max_bytes / MIN_BYTES_PER_INDIRECT_OBJECT).min(MAX_PDF_OBJECTS);
    let mut by_doc: BTreeMap<usize, Vec<(usize, ObjectId)>> = BTreeMap::new();
    for import in &prepared.pending_imports {
        by_doc
            .entry(import.appearance_document)
            .or_default()
            .push((import.slot_index, import.ap_stream_id));
    }

    let mut imported_stream_bytes: u64 = 0;
    let mut slot_ap_refs: Vec<(usize, ObjectId)> =
        Vec::with_capacity(prepared.pending_imports.len());

    for (doc_idx, entries) in by_doc {
        let Some(mut prepared_doc) = prepared.writer_docs.get_mut(doc_idx).and_then(Option::take)
        else {
            return Err(invalid_edit(
                "Viewer edit appearance document was not prepared for import",
            ));
        };
        let doc_bytes = prepared_doc.bytes.as_slice();
        let reader = Reader {
            bytes: doc_bytes,
            len: doc_bytes.len() as u64,
            base: prepared_doc.base,
            version: prepared_doc.version,
            strict: false,
            conformance: false,
            track_reals: false,
            object_headers: ObjectHeaders::Standard,
        };
        let mut target = TargetedLoader::new(&reader, &prepared_doc.index);
        target.document = prepared_doc.parts.document;
        target.loader.streams = prepared_doc.parts.streams;
        target.loader.reals = prepared_doc.parts.reals;
        target.loader.values = prepared_doc.parts.xref_budget.values;
        let mut writer_doc = OpenedWriterDoc {
            target,
            alias_map: std::mem::take(&mut prepared_doc.alias_map),
            forbidden_ids: std::mem::take(&mut prepared_doc.forbidden_ids),
            annots: Vec::new(),
        };

        let mut pending: Vec<(ObjectId, VisitKind)> = Vec::new();
        for &(_, ap_stream_id) in &entries {
            pending.push((ap_stream_id, VisitKind::General));
        }

        let mut admitted: Vec<ObjectId> = Vec::new();
        let mut admitted_set: HashSet<ObjectId> = HashSet::new();
        let mut id_map: HashMap<ObjectId, ObjectId> = HashMap::new();
        let root_ap_ids: HashSet<ObjectId> = entries.iter().map(|&(_, id)| id).collect();

        while let Some((raw_id, kind)) = pending.pop() {
            if writer_doc.forbidden_ids.contains(&raw_id) {
                continue;
            }
            let Some(terminal_id) = resolve_alias_strict(
                &mut writer_doc.target,
                raw_id,
                &mut writer_doc.alias_map,
                &writer_doc.forbidden_ids,
            )?
            else {
                continue;
            };
            if writer_doc.forbidden_ids.contains(&terminal_id)
                || admitted_set.contains(&terminal_id)
            {
                continue;
            }
            if is_forbidden_writer_object(
                &mut writer_doc.target,
                terminal_id,
                &mut writer_doc.alias_map,
                &writer_doc.forbidden_ids,
            )? {
                if root_ap_ids.contains(&terminal_id) {
                    return Err(invalid_edit(
                        "Viewer edit appearance /AP /N stream is a forbidden object",
                    ));
                }
                writer_doc.forbidden_ids.insert(terminal_id);
                writer_doc.alias_map.insert(raw_id, None);
                writer_doc.alias_map.insert(terminal_id, None);
                continue;
            }

            if kind == VisitKind::Resources
                && !matches!(
                    writer_doc.target.document.objects.get(&terminal_id),
                    Some(Object::Dictionary(_))
                )
            {
                return Err(corrupt("Appearance /Resources must be a dictionary"));
            }

            if matches!(
                writer_doc.target.document.objects.get(&terminal_id),
                Some(Object::Stream(_))
            ) {
                let (offset, stream_len) = check_writer_stream_supported(
                    &mut writer_doc.target,
                    terminal_id,
                    doc_bytes.len() as u64,
                    &mut writer_doc.alias_map,
                    &writer_doc.forbidden_ids,
                )?;
                imported_stream_bytes = imported_stream_bytes
                    .checked_add(stream_len)
                    .ok_or_else(|| slice_too_large(max_bytes))?;
                if imported_stream_bytes > max_bytes as u64
                    || imported_stream_bytes > MAX_EDIT_AGGREGATE_BYTES as u64
                {
                    return Err(slice_too_large(max_bytes));
                }
                let start = usize::try_from(offset).map_err(|_| slice_too_large(max_bytes))?;
                let len = usize::try_from(stream_len).map_err(|_| slice_too_large(max_bytes))?;
                let end = start
                    .checked_add(len)
                    .filter(|&end| end <= doc_bytes.len())
                    .ok_or_else(|| {
                        domain_error(
                            NativeErrorCode::CorruptXref,
                            "Appearance stream byte range exceeds document length",
                        )
                    })?;
                let raw_bytes = doc_bytes[start..end].to_vec();
                if let Some(Object::Stream(stream)) =
                    writer_doc.target.document.objects.get_mut(&terminal_id)
                {
                    stream.set_content(raw_bytes);
                    if root_ap_ids.contains(&terminal_id) && !stream.dict.has(b"Subtype") {
                        stream.dict.set("Subtype", "Form");
                    }
                }
            }

            let next_object_count = slice_doc
                .objects
                .len()
                .saturating_add(admitted.len())
                .saturating_add(1);
            if next_object_count > max_slice_objects {
                return Err(slice_too_large(max_bytes));
            }
            let new_id = slice_doc.new_object_id();
            id_map.insert(terminal_id, new_id);
            admitted_set.insert(terminal_id);
            admitted.push(terminal_id);

            if let Some(object) = writer_doc.target.document.objects.get_mut(&terminal_id) {
                sanitize_and_collect_writer_object(
                    object,
                    kind,
                    &writer_doc.forbidden_ids,
                    &mut pending,
                )?;
            }
        }

        let mut source_objects = writer_doc.target.into_parts().document.objects;
        for src_id in admitted {
            let new_id = id_map[&src_id];
            let mut object = source_objects.remove(&src_id).ok_or_else(|| {
                corrupt(format!(
                    "Admitted appearance object {}R{} disappeared before import",
                    src_id.0, src_id.1
                ))
            })?;
            rewrite_references_in_place(
                &mut object,
                &writer_doc.alias_map,
                &id_map,
                &writer_doc.forbidden_ids,
            )?;
            slice_doc.objects.insert(new_id, object);
        }

        for (slot_index, ap_stream_id) in entries {
            let new_ap_id = remap_id(
                ap_stream_id,
                &writer_doc.alias_map,
                &id_map,
                &writer_doc.forbidden_ids,
            )
            .ok_or_else(|| {
                invalid_edit("Selected viewer edit appearance stream could not be imported")
            })?;
            slot_ap_refs.push((slot_index, new_ap_id));
        }
    }

    let page = slice_doc.get_dictionary_mut(page_id)?;
    let Object::Array(annots) = page.get_mut(b"Annots")? else {
        return Err(corrupt("Viewer slice page /Annots must be an array"));
    };
    for (slot_index, new_ap_id) in slot_ap_refs {
        let Some(Object::Dictionary(annot_dict)) = annots.get_mut(slot_index) else {
            return Err(corrupt(
                "Viewer edit target annotation slot is missing from page /Annots",
            ));
        };
        annot_dict.set("AP", dictionary! { "N" => new_ap_id });
    }
    Ok(())
}

fn resolve_alias_strict<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    start: ObjectId,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
    forbidden_ids: &HashSet<ObjectId>,
) -> Result<Option<ObjectId>> {
    if forbidden_ids.contains(&start) {
        return Ok(None);
    }
    if let Some(&cached) = alias_map.get(&start) {
        return Ok(cached.filter(|id| !forbidden_ids.contains(id)));
    }

    let mut current = start;
    let mut hops: Vec<ObjectId> = Vec::new();
    for _ in 0..PDF_REFERENCE_LIMIT {
        if forbidden_ids.contains(&current) {
            for hop in hops {
                alias_map.insert(hop, None);
            }
            alias_map.insert(current, None);
            return Ok(None);
        }
        if let Some(&cached) = alias_map.get(&current) {
            let resolved = cached.filter(|id| !forbidden_ids.contains(id));
            for hop in hops {
                alias_map.insert(hop, resolved);
            }
            return Ok(resolved);
        }
        if hops.contains(&current) {
            return Err(corrupt(
                "Appearance document indirect reference chain contains a cycle",
            ));
        }
        hops.push(current);
        target.ensure_object(current)?;
        match target.document.objects.get(&current) {
            Some(Object::Reference(next_id)) => current = *next_id,
            Some(Object::Null) | None => {
                for hop in hops {
                    alias_map.insert(hop, None);
                }
                return Ok(None);
            }
            Some(_) => {
                for hop in hops {
                    alias_map.insert(hop, Some(current));
                }
                return Ok(Some(current));
            }
        }
    }
    Err(corrupt(
        "Appearance document reference chain exceeded the dereference limit",
    ))
}

fn resolve_object_strict<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    value: Object,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
    forbidden_ids: &HashSet<ObjectId>,
) -> Result<Option<Object>> {
    match value {
        Object::Reference(id) => Ok(resolve_alias_strict(target, id, alias_map, forbidden_ids)?
            .and_then(|terminal| target.document.objects.get(&terminal).cloned())),
        Object::Null => Ok(None),
        other => Ok(Some(other)),
    }
}

fn preload_shallow_array_refs<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    value: &Object,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
    forbidden_ids: &HashSet<ObjectId>,
) -> Result<()> {
    let mut stack: Vec<(Object, usize)> = vec![(value.clone(), 0)];
    while let Some((current, depth)) = stack.pop() {
        if depth > MAX_PDF_STRUCTURAL_NESTING {
            return Err(corrupt("Appearance array nesting exceeded limit"));
        }
        let resolved = match current {
            Object::Reference(id) => resolve_alias_strict(target, id, alias_map, forbidden_ids)?
                .and_then(|terminal| target.document.objects.get(&terminal).cloned()),
            other => Some(other),
        };
        if let Some(Object::Array(items)) = resolved {
            for item in items {
                if matches!(item, Object::Reference(_) | Object::Array(_)) {
                    stack.push((item, depth + 1));
                }
            }
        }
    }
    Ok(())
}

fn check_writer_stream_supported(
    target: &mut TargetedLoader<'_, '_, [u8]>,
    stream_id: ObjectId,
    doc_len: u64,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
    forbidden_ids: &HashSet<ObjectId>,
) -> Result<(u64, u64)> {
    let (file_spec, ref_xobj, filter_obj) = match target.document.objects.get(&stream_id) {
        Some(Object::Stream(stream)) => (
            stream.dict.get(b"F").ok().cloned(),
            stream.dict.get(b"Ref").ok().cloned(),
            stream.dict.get(b"Filter").ok().cloned(),
        ),
        _ => {
            return Err(invalid_edit("Expected PDF stream in appearance document"));
        }
    };

    if let Some(file_spec) = file_spec {
        if resolve_object_strict(target, file_spec, alias_map, forbidden_ids)?.is_some() {
            return Err(invalid_edit(
                "External PDF streams (/F) are not supported in viewer edit appearances",
            ));
        }
    }
    if let Some(ref_xobj) = ref_xobj {
        if resolve_object_strict(target, ref_xobj, alias_map, forbidden_ids)?.is_some() {
            return Err(invalid_edit(
                "External reference XObjects (/Ref) are not supported in viewer edit appearances",
            ));
        }
    }

    if let Some(filter_obj) = filter_obj {
        let mut inlined_filter: Option<Object> = None;
        let is_indirect = matches!(filter_obj, Object::Reference(_));
        let resolved = resolve_object_strict(target, filter_obj, alias_map, forbidden_ids)?;
        match resolved {
            Some(Object::Name(name)) if name == b"Crypt" => {
                return Err(domain_error(
                    NativeErrorCode::Encrypted,
                    "Crypt-filtered streams are not supported in viewer edit appearances",
                ));
            }
            Some(Object::Name(name)) if is_indirect => {
                inlined_filter = Some(Object::Name(name));
            }
            Some(Object::Array(items)) => {
                let mut resolved_names = Vec::with_capacity(items.len());
                let mut had_indirect_item = is_indirect;
                let mut all_names = true;
                for item in items {
                    if matches!(item, Object::Reference(_)) {
                        had_indirect_item = true;
                    }
                    let resolved_item =
                        resolve_object_strict(target, item, alias_map, forbidden_ids)?;
                    match resolved_item {
                        Some(Object::Name(name)) if name == b"Crypt" => {
                            return Err(domain_error(
                                NativeErrorCode::Encrypted,
                                "Crypt-filtered streams are not supported in viewer edit appearances",
                            ));
                        }
                        Some(Object::Name(name)) => resolved_names.push(Object::Name(name)),
                        _ => all_names = false,
                    }
                }
                if had_indirect_item && all_names {
                    inlined_filter = Some(Object::Array(resolved_names));
                }
            }
            _ => {}
        }
        if let Some(direct_filter) = inlined_filter {
            if let Some(Object::Stream(stream)) = target.document.objects.get_mut(&stream_id) {
                stream.dict.set("Filter", direct_filter);
            }
        }
    }

    let (offset, stream_len) = target
        .loader
        .streams
        .get(&stream_id)
        .copied()
        .ok_or_else(|| {
            domain_error(
                NativeErrorCode::CorruptXref,
                "Appearance stream is not backed by a readable byte range",
            )
        })?;
    if offset
        .checked_add(stream_len)
        .is_none_or(|end| end > doc_len)
    {
        return Err(domain_error(
            NativeErrorCode::CorruptXref,
            "Appearance stream byte range exceeds document length",
        ));
    }
    Ok((offset, stream_len))
}

fn is_forbidden_writer_object<S: ByteSource + ?Sized>(
    target: &mut TargetedLoader<'_, '_, S>,
    id: ObjectId,
    alias_map: &mut HashMap<ObjectId, Option<ObjectId>>,
    forbidden_ids: &HashSet<ObjectId>,
) -> Result<bool> {
    let (type_entry, s_entry, untyped_forbidden) = {
        let dict = match target.document.objects.get(&id) {
            Some(Object::Dictionary(dict)) => dict,
            Some(Object::Stream(stream)) => &stream.dict,
            _ => return Ok(false),
        };
        let untyped = (dict.has(b"Kids") && dict.has(b"Count"))
            || (dict.has(b"MediaBox")
                && dict.has(b"Parent")
                && (dict.has(b"Contents") || dict.has(b"Annots")))
            || (dict.has(b"AP") && dict.has(b"Rect") && dict.has(b"Subtype"))
            || dict.has(b"JS")
            || dict.has(b"JavaScript");
        (
            dict.get(b"Type").ok().cloned(),
            dict.get(b"S").ok().cloned(),
            untyped,
        )
    };

    if untyped_forbidden {
        return Ok(true);
    }

    if let Some(kind_obj) = type_entry {
        if let Some(Object::Name(name)) =
            resolve_object_strict(target, kind_obj, alias_map, forbidden_ids)?
        {
            if FORBIDDEN_WRITER_OBJECT_TYPES.contains(&name.as_slice()) {
                return Ok(true);
            }
        }
    }

    if let Some(s_obj) = s_entry {
        if let Some(Object::Name(name)) =
            resolve_object_strict(target, s_obj, alias_map, forbidden_ids)?
        {
            if FORBIDDEN_ACTION_SUBTYPES.contains(&name.as_slice()) {
                return Ok(true);
            }
        }
    }

    Ok(false)
}

fn is_forbidden_inline_dict(dict: &Dictionary) -> bool {
    matches!(
        dict.get(b"Type"),
        Ok(Object::Name(name)) if FORBIDDEN_WRITER_OBJECT_TYPES.contains(&name.as_slice())
    ) || matches!(
        dict.get(b"S"),
        Ok(Object::Name(name)) if FORBIDDEN_ACTION_SUBTYPES.contains(&name.as_slice())
    ) || dict.has(b"JS")
        || dict.has(b"JavaScript")
}

fn is_typed_pdf_dict(dict: &Dictionary) -> bool {
    matches!(dict.get(b"Type"), Ok(Object::Name(_)))
        || matches!(dict.get(b"Subtype"), Ok(Object::Name(_)))
        || matches!(dict.get(b"S"), Ok(Object::Name(_)))
        || matches!(dict.get(b"ShadingType"), Ok(Object::Integer(_)))
        || matches!(dict.get(b"PatternType"), Ok(Object::Integer(_)))
        || matches!(dict.get(b"FunctionType"), Ok(Object::Integer(_)))
        || matches!(dict.get(b"HalftoneType"), Ok(Object::Integer(_)))
        || matches!(dict.get(b"BaseState"), Ok(Object::Name(_)))
        || dict.has(b"DestOutputProfile")
        || dict.has(b"FontDescriptor")
}

fn retain_dict_keys(dict: &mut Dictionary, allowed: &[&[u8]]) {
    let remove_keys: Vec<Vec<u8>> = dict
        .iter()
        .map(|(k, _)| k)
        .filter(|k| !allowed.contains(&k.as_slice()))
        .cloned()
        .collect();
    for key in remove_keys {
        dict.remove(&key);
    }
}

fn strip_non_paint_writer_keys(dict: &mut Dictionary) {
    for &key in STRIPPED_WRITER_NON_PAINT_KEYS {
        dict.remove(key);
    }
}

fn sanitize_and_collect_writer_object(
    root: &mut Object,
    root_kind: VisitKind,
    forbidden_ids: &HashSet<ObjectId>,
    pending: &mut Vec<(ObjectId, VisitKind)>,
) -> Result<()> {
    let mut stack: Vec<(&mut Object, VisitKind, usize)> = vec![(root, root_kind, 0)];
    while let Some((object, kind, depth)) = stack.pop() {
        if depth > MAX_PDF_STRUCTURAL_NESTING {
            return Err(corrupt(
                "Appearance object nesting exceeded the structural limit",
            ));
        }
        if depth > 0 && matches!(object, Object::Dictionary(dict) if is_forbidden_inline_dict(dict))
        {
            *object = Object::Null;
            continue;
        }
        match object {
            Object::Real(value) if !value.is_finite() => {
                return Err(corrupt(
                    "Appearance object contains a non-finite real number",
                ));
            }
            Object::Reference(id) => {
                if !forbidden_ids.contains(id) {
                    pending.push((*id, kind));
                }
            }
            Object::Array(items) => {
                for item in items.iter_mut() {
                    stack.push((item, VisitKind::General, depth + 1));
                }
            }
            Object::Dictionary(dict) => {
                match kind {
                    VisitKind::Resources => retain_dict_keys(dict, RESOURCE_CATEGORY_KEYS),
                    VisitKind::General => {
                        if is_typed_pdf_dict(dict) {
                            strip_non_paint_writer_keys(dict);
                        }
                    }
                }
                let dict_is_typed = kind == VisitKind::General && is_typed_pdf_dict(dict);
                for (key, value) in dict.iter_mut() {
                    let child_kind = if dict_is_typed && key.as_slice() == b"Resources" {
                        VisitKind::Resources
                    } else {
                        VisitKind::General
                    };
                    stack.push((value, child_kind, depth + 1));
                }
            }
            Object::Stream(stream) => {
                if depth > 0 {
                    return Err(corrupt("A PDF stream cannot appear as a direct sub-object"));
                }
                strip_non_paint_writer_keys(&mut stream.dict);
                for (key, value) in stream.dict.iter_mut() {
                    let child_kind = if key.as_slice() == b"Resources" {
                        VisitKind::Resources
                    } else {
                        VisitKind::General
                    };
                    stack.push((value, child_kind, depth + 1));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn remap_id(
    raw_id: ObjectId,
    alias_map: &HashMap<ObjectId, Option<ObjectId>>,
    id_map: &HashMap<ObjectId, ObjectId>,
    forbidden_ids: &HashSet<ObjectId>,
) -> Option<ObjectId> {
    if forbidden_ids.contains(&raw_id) {
        return None;
    }
    let terminal = match alias_map.get(&raw_id) {
        Some(Some(id)) => *id,
        Some(None) => return None,
        None => raw_id,
    };
    if forbidden_ids.contains(&terminal) {
        return None;
    }
    id_map.get(&terminal).copied()
}

fn rewrite_references_in_place(
    root: &mut Object,
    alias_map: &HashMap<ObjectId, Option<ObjectId>>,
    id_map: &HashMap<ObjectId, ObjectId>,
    forbidden_ids: &HashSet<ObjectId>,
) -> Result<()> {
    let mut stack: Vec<(&mut Object, usize)> = vec![(root, 0)];
    while let Some((object, depth)) = stack.pop() {
        if depth > MAX_PDF_STRUCTURAL_NESTING {
            return Err(corrupt(
                "Appearance object nesting exceeded the structural limit",
            ));
        }
        match object {
            Object::Reference(id) => match remap_id(*id, alias_map, id_map, forbidden_ids) {
                Some(new_id) => *id = new_id,
                None => *object = Object::Null,
            },
            Object::Array(items) => {
                for item in items.iter_mut() {
                    stack.push((item, depth + 1));
                }
            }
            Object::Dictionary(dict) => {
                rewrite_dict_references(dict, alias_map, id_map, forbidden_ids, depth, &mut stack);
            }
            Object::Stream(stream) => {
                rewrite_dict_references(
                    &mut stream.dict,
                    alias_map,
                    id_map,
                    forbidden_ids,
                    depth,
                    &mut stack,
                );
            }
            _ => {}
        }
    }
    Ok(())
}

fn rewrite_dict_references<'a>(
    dict: &'a mut Dictionary,
    alias_map: &HashMap<ObjectId, Option<ObjectId>>,
    id_map: &HashMap<ObjectId, ObjectId>,
    forbidden_ids: &HashSet<ObjectId>,
    depth: usize,
    stack: &mut Vec<(&'a mut Object, usize)>,
) {
    let drop_keys: Vec<Vec<u8>> = dict
        .iter()
        .filter_map(|(k, v)| match v {
            Object::Reference(id) if remap_id(*id, alias_map, id_map, forbidden_ids).is_none() => {
                Some(k.clone())
            }
            _ => None,
        })
        .collect();
    for key in drop_keys {
        dict.remove(&key);
    }
    for (_, value) in dict.iter_mut() {
        stack.push((value, depth + 1));
    }
}
