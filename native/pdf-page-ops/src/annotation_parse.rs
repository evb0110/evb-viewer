use super::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

pub(crate) const ANNOTATION_PARSE_FORMAT: &str = "evb-pdf-annotation-parse";
pub(crate) const ANNOTATION_PARSE_SCHEMA_VERSION: u64 = 1;
pub(crate) const ANNOTATION_PARSE_CHUNK_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_PAGE_ANNOTATIONS: usize = 100_000;
const TOLERANT_PAGE_TREE_DEPTH_LIMIT: usize = 64;
const MAX_ANNOTATION_REPLIES: usize = 4_096;
const MAX_HIGHLIGHT_QUADS: usize = 4_096;
const MAX_STAMP_IMAGE_GRAPH_NODES: usize = 32;
pub(crate) const MAX_STAMP_APPEARANCE_STREAM_BYTES: usize = 1024 * 1024;
const MARKER_RECT_THRESHOLD: f64 = 0.02;
const MARKER_RECT_EPSILON: f64 = f64::EPSILON * 16.0;
const PDF_REFERENCE_LIMIT: usize = 128;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum DateField {
    CreatedAt,
    ModifiedAt,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PdfAnnotationParseTextBox {
    pub(crate) page_index: u64,
    pub(crate) object_number: u64,
    pub(crate) generation_number: u64,
    pub(crate) name: String,
    pub(crate) author: Option<String>,
    pub(crate) created_at: Option<i64>,
    pub(crate) modified_at: Option<i64>,
    /// Fields whose dates were written without a time zone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) zoneless_dates: Vec<DateField>,
    pub(crate) text: String,
    pub(crate) rect: MarkerRect,
    pub(crate) rotation: i64,
    pub(crate) font_size: f64,
    pub(crate) color: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) frame: Option<crate::free_text_frame::TextBoxFrame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source: Option<TextBoxSourceDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) recovery_data: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) read_only: bool,
    #[serde(default)]
    pub(crate) replies: Vec<PdfAnnotationParseReply>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PdfAnnotationParseReply {
    pub(crate) object_number: u64,
    pub(crate) generation_number: u64,
    pub(crate) contents: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) state_model: Option<String>,
    pub(crate) author: Option<String>,
    pub(crate) created_at: Option<i64>,
    pub(crate) modified_at: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PdfAnnotationParseNote {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) generated_name: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) recovery_data: Option<String>,
    pub(crate) page_index: u64,
    #[serde(flatten)]
    pub(crate) location: PdfAnnotationParseLocation,
    pub(crate) name: String,
    pub(crate) author: Option<String>,
    pub(crate) created_at: Option<i64>,
    pub(crate) modified_at: Option<i64>,
    /// Fields whose dates were written without a time zone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) zoneless_dates: Vec<DateField>,
    pub(crate) position: MarkerRect,
    pub(crate) contents: String,
    pub(crate) color: Option<String>,
    pub(crate) open: bool,
    /// Locked, read-only, grouped or inline in the file: shown, never changed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) read_only: bool,
    pub(crate) replies: Vec<PdfAnnotationParseReply>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum PdfAnnotationParseLocation {
    #[serde(rename_all = "camelCase")]
    Indirect {
        object_number: u64,
        generation_number: u64,
    },
    #[serde(rename_all = "camelCase")]
    Inline { inline_key: String },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PdfAnnotationParseForeign {
    pub(crate) page_index: u64,
    #[serde(flatten)]
    pub(crate) location: PdfAnnotationParseLocation,
    pub(crate) name: String,
    pub(crate) subtype: String,
    pub(crate) reason: String,
}

#[cfg(test)]
impl PdfAnnotationParseForeign {
    pub(crate) fn object_number(&self) -> Option<u64> {
        match &self.location {
            PdfAnnotationParseLocation::Indirect { object_number, .. } => Some(*object_number),
            PdfAnnotationParseLocation::Inline { .. } => None,
        }
    }

    pub(crate) fn inline_key(&self) -> Option<&str> {
        match &self.location {
            PdfAnnotationParseLocation::Inline { inline_key } => Some(inline_key.as_str()),
            PdfAnnotationParseLocation::Indirect { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AnnotationRelationship {
    Reply(ObjectId),
    Group(ObjectId),
    Unsupported {
        parent: Option<ObjectId>,
        reason: String,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PdfAnnotationParseHighlight {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) generated_name: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) recovery_data: Option<String>,
    pub(crate) page_index: u64,
    pub(crate) object_number: u64,
    pub(crate) generation_number: u64,
    pub(crate) name: String,
    pub(crate) author: Option<String>,
    pub(crate) created_at: Option<i64>,
    pub(crate) modified_at: Option<i64>,
    /// Fields whose dates were written without a time zone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) zoneless_dates: Vec<DateField>,
    pub(crate) subtype: String,
    pub(crate) quad_points: Vec<MarkerRect>,
    pub(crate) color: String,
    pub(crate) opacity: f64,
    pub(crate) contents: String,
    #[serde(default)]
    pub(crate) replies: Vec<PdfAnnotationParseReply>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PdfAnnotationParseStampImage {
    pub(crate) object_number: u64,
    pub(crate) generation_number: u64,
    pub(crate) byte_length: u64,
    pub(crate) sha256: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PdfAnnotationParseStamp {
    pub(crate) page_index: u64,
    pub(crate) object_number: u64,
    pub(crate) generation_number: u64,
    pub(crate) name: String,
    pub(crate) author: Option<String>,
    pub(crate) created_at: Option<i64>,
    pub(crate) modified_at: Option<i64>,
    /// Fields whose dates were written without a time zone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) zoneless_dates: Vec<DateField>,
    pub(crate) rect: MarkerRect,
    pub(crate) rotation: f64,
    pub(crate) image: PdfAnnotationParseStampImage,
    #[serde(default)]
    pub(crate) replies: Vec<PdfAnnotationParseReply>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PdfAnnotationParseShapePoint {
    pub(crate) x: f64,
    pub(crate) y: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PdfAnnotationParseShape {
    pub(crate) page_index: u64,
    pub(crate) object_number: u64,
    pub(crate) generation_number: u64,
    pub(crate) name: String,
    pub(crate) author: Option<String>,
    pub(crate) created_at: Option<i64>,
    pub(crate) modified_at: Option<i64>,
    /// Fields whose dates were written without a time zone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) zoneless_dates: Vec<DateField>,
    pub(crate) stable_key: Option<String>,
    #[serde(rename = "pdfSubtype")]
    pub(crate) pdf_subtype: String,
    #[serde(rename = "type")]
    pub(crate) shape_type: String,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
    pub(crate) x2: Option<f64>,
    pub(crate) y2: Option<f64>,
    pub(crate) color: String,
    pub(crate) fill_color: Option<String>,
    pub(crate) opacity: f64,
    pub(crate) stroke_width: f64,
    pub(crate) points: Option<Vec<PdfAnnotationParseShapePoint>>,
    pub(crate) strokes: Option<Vec<Vec<PdfAnnotationParseShapePoint>>>,
    pub(crate) line_start_style: Option<String>,
    pub(crate) line_end_style: Option<String>,
    #[serde(default)]
    pub(crate) replies: Vec<PdfAnnotationParseReply>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum PdfAnnotationParseEntry {
    TextBox(PdfAnnotationParseTextBox),
    Note(PdfAnnotationParseNote),
    Highlight(PdfAnnotationParseHighlight),
    Stamp(PdfAnnotationParseStamp),
    Shape(PdfAnnotationParseShape),
    Foreign(PdfAnnotationParseForeign),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AnnotationParseScan {
    pub(crate) page_count: u64,
    pub(crate) entry_count: u64,
    /// `N G R` references of parsed non-foreign parent annotations whose reply
    /// thread contains a locked reply or a reply with unreadable `/F` flags.
    pub(crate) locked_reply_parents: Vec<String>,
    pub(crate) unreadable_pages: Vec<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TolerantPageSlot {
    Readable(ObjectId),
    Unreadable,
}

/// Walks the document's `/Pages` tree tolerantly for read-only annotation
/// parsing: the root `/Catalog` and root `/Pages` node must be readable, while
/// individual broken `/Kids` leaves or subtrees yield `Unreadable` slots so
/// readable pages still parse.
pub(crate) fn for_each_tolerant_page(
    document: &impl PdfObjectSource,
    mut visit: impl FnMut(u64, TolerantPageSlot) -> Result<()>,
) -> Result<u64> {
    for_each_tolerant_page_with_state(document, |page_index, slot, _| visit(page_index, slot))
}

fn for_each_tolerant_page_with_state(
    document: &impl PdfObjectSource,
    mut visit: impl FnMut(
        u64,
        TolerantPageSlot,
        Option<crate::page_geometry::PageTreeInheritedState>,
    ) -> Result<()>,
) -> Result<u64> {
    let catalog = document.dictionary(document.root_id()?)?;
    let root_pages_id = catalog
        .get(b"Pages")?
        .as_reference()
        .map_err(|_| "PDF catalog /Pages must be an indirect reference")?;
    let root_pages = document.dictionary(root_pages_id)?;
    let root_type = root_pages
        .get(b"Type")
        .ok()
        .and_then(|value| document.resolved(value).ok())
        .and_then(|value| value.as_name().ok());
    if root_type != Some(b"Pages") {
        return Err("PDF catalog /Pages must reference a /Pages node".into());
    }
    let root_kids = root_pages
        .get(b"Kids")
        .ok()
        .and_then(|value| document.resolved(value).ok())
        .and_then(|value| value.as_array().ok())
        .ok_or("PDF root /Pages node is missing a readable /Kids array")?;

    let mut uncertain = false;
    let mut visited = HashSet::from([root_pages_id]);
    let root_state = crate::page_geometry::PageTreeInheritedState::root(document, root_pages_id);
    let mut stack: Vec<(
        ObjectId,
        &[Object],
        usize,
        crate::page_geometry::PageTreeInheritedState,
    )> = vec![(root_pages_id, root_kids.as_slice(), 0, root_state)];
    let mut page_index = 0_u64;

    let emit_unreadable_span = |count: u64,
                                page_index: &mut u64,
                                visit: &mut dyn FnMut(
        u64,
        TolerantPageSlot,
        Option<crate::page_geometry::PageTreeInheritedState>,
    ) -> Result<()>|
     -> Result<()> {
        for _ in 0..count {
            let next_total = page_index
                .checked_add(1)
                .ok_or("PDF annotation parse page index overflow")?;
            check_page_count_ceiling(usize::try_from(next_total).unwrap_or(usize::MAX))?;
            visit(*page_index, TolerantPageSlot::Unreadable, None)?;
            *page_index = next_total;
        }
        Ok(())
    };

    while let Some((parent_id, kids, next, parent_state)) = stack.last_mut() {
        if *next >= kids.len() {
            stack.pop();
            continue;
        }
        let parent_id = *parent_id;
        let parent_state = *parent_state;
        let kid = &kids[*next];
        *next += 1;
        let Ok(kid_id) = kid.as_reference() else {
            uncertain = true;
            emit_unreadable_span(1, &mut page_index, &mut visit)?;
            continue;
        };
        if !visited.insert(kid_id) {
            uncertain = true;
            emit_unreadable_span(1, &mut page_index, &mut visit)?;
            continue;
        }
        let Ok(dict) = document.dictionary(kid_id) else {
            uncertain = true;
            emit_unreadable_span(1, &mut page_index, &mut visit)?;
            continue;
        };
        let node_type = dict
            .get(b"Type")
            .ok()
            .and_then(|value| document.resolved(value).ok())
            .and_then(|value| value.as_name().ok());
        match node_type {
            Some(b"Page") => {
                let next_total = page_index
                    .checked_add(1)
                    .ok_or("PDF annotation parse page index overflow")?;
                check_page_count_ceiling(usize::try_from(next_total).unwrap_or(usize::MAX))?;
                let page_state = parent_state.advance(document, Some(parent_id), kid_id, None);
                visit(
                    page_index,
                    TolerantPageSlot::Readable(kid_id),
                    Some(page_state),
                )?;
                page_index = next_total;
            }
            Some(b"Pages") => {
                let declared_count = dict
                    .get(b"Count")
                    .ok()
                    .and_then(|value| document.resolved(value).ok())
                    .and_then(|value| value.as_i64().ok())
                    .and_then(|count| u64::try_from(count).ok());
                let kids_array = (stack.len() < TOLERANT_PAGE_TREE_DEPTH_LIMIT)
                    .then(|| {
                        dict.get(b"Kids")
                            .ok()
                            .and_then(|value| document.resolved(value).ok())
                            .and_then(|value| value.as_array().ok())
                    })
                    .flatten();
                if let Some(child_kids) = kids_array {
                    let child_state = parent_state.advance(document, Some(parent_id), kid_id, None);
                    stack.push((kid_id, child_kids.as_slice(), 0, child_state));
                } else {
                    uncertain = true;
                    emit_unreadable_span(
                        declared_count.ok_or("Unknown damaged page subtree size")?,
                        &mut page_index,
                        &mut visit,
                    )?;
                }
            }
            _ => {
                uncertain = true;
                emit_unreadable_span(1, &mut page_index, &mut visit)?;
            }
        }
    }
    if uncertain
        && root_pages
            .get(b"Count")
            .ok()
            .and_then(|count| document.resolved(count).ok())
            .and_then(|count| count.as_i64().ok())
            != Some(page_index as i64)
    {
        return Err("Cannot determine page numbers in a damaged PDF page tree".into());
    }
    Ok(page_index)
}

struct ReadablePage {
    page_index: u64,
    page_id: ObjectId,
    page_view: PdfRect,
    page_rotation: i64,
}

struct PreparedAnnotationParseScan {
    page_count: u64,
    readable_pages: Vec<ReadablePage>,
    relationship_index: ParsedRelationshipIndex,
    unreadable_annotations: HashSet<ObjectId>,
    unreadable_pages: BTreeSet<u64>,
}

/// Direct replies have no object number for Undo. Protect their entire chain or refuse.
pub(crate) fn protect_inline_ancestors<'a>(
    document: &'a impl PdfObjectSource,
    mut dict: &'a Dictionary,
    protected: &mut HashSet<ObjectId>,
) -> bool {
    let mut chain = HashSet::new();
    while dict.has(b"IRT") {
        let Ok(Some(AnnotationRelationship::Reply(parent))) =
            classify_annotation_relationship(document, dict)
        else {
            return false;
        };
        if protected.contains(&parent) {
            break;
        }
        if !chain.insert(parent) || chain.len() > MAX_ANNOTATION_REPLIES {
            return false;
        }
        let Ok(ancestor) = document.dictionary(parent) else {
            return false;
        };
        if annotation_subtype_name(document, ancestor).eq_ignore_ascii_case("Popup") {
            return false;
        }
        dict = ancestor;
    }
    protected.extend(chain);
    true
}

struct ParsedRelationshipIndex {
    shared_popups: HashSet<ObjectId>,
    inline_ancestors: HashSet<ObjectId>,
    /// Ordinary `/R` replies keyed by canonical parent `ObjectId`, storing
    /// `(listed_reply_id, canonical_reply_id, page_index)` in page & array order.
    reply_children: HashMap<ObjectId, Vec<(ObjectId, ObjectId, u64)>>,
    /// Canonical `ObjectId`s targeted by at least one `/RT /Group` member.
    group_primaries: HashSet<ObjectId>,
    /// Classified relationship for each listed indirect annotation with `/IRT`,
    /// keyed by canonical `ObjectId`.
    relationships: HashMap<ObjectId, AnnotationRelationship>,
    /// Listed indirect annotations with `/IRT` in page & array order (deduplicated
    /// by canonical `ObjectId`): `(listed_id, canonical_id, page_index)`.
    relationship_records: Vec<(ObjectId, ObjectId, u64)>,
}

fn prepare_annotation_parse_scan(
    document: &impl PdfObjectSource,
    scope: Option<&LocatedPages>,
    initial_unreadable_pages: &BTreeSet<u64>,
) -> Result<PreparedAnnotationParseScan> {
    let mut unreadable_pages = initial_unreadable_pages.clone();
    let mut readable_pages = Vec::new();
    let mut inline_pages = BTreeSet::new();
    let mut popups = HashSet::new();
    let mut relationship_index = ParsedRelationshipIndex {
        shared_popups: HashSet::new(),
        inline_ancestors: HashSet::new(),
        reply_children: HashMap::new(),
        group_primaries: HashSet::new(),
        relationships: HashMap::new(),
        relationship_records: Vec::new(),
    };
    let mut unreadable_annotations = HashSet::new();
    let mut relationship_count = 0usize;
    let mut geometry_cache = crate::page_geometry::PageGeometryCache::default();

    let mut visit_page = |page_index: u64,
                          slot: TolerantPageSlot,
                          state: Option<crate::page_geometry::PageTreeInheritedState>|
     -> Result<()> {
        let TolerantPageSlot::Readable(page_id) = slot else {
            unreadable_pages.insert(page_index);
            return Ok(());
        };
        let (page_view_res, page_rotation_res) = match state {
            Some(state) => (
                geometry_cache
                    .resolve_page_boxes(document, page_id, state)
                    .map(|(_, _, view)| view),
                geometry_cache.resolve_rotation(document, page_id, state, false),
            ),
            None => (
                resolve_page_view(document, page_id),
                resolve_page_rotation(document, page_id),
            ),
        };
        let (Ok(page_view), Ok(page_rotation), Ok(annots)) = (
            page_view_res,
            page_rotation_res,
            document
                .dictionary(page_id)
                .and_then(|page| page_annotation_array(document, page)),
        ) else {
            unreadable_pages.insert(page_index);
            return Ok(());
        };
        if annots.len() > MAX_PAGE_ANNOTATIONS {
            unreadable_pages.insert(page_index);
            return Ok(());
        }
        readable_pages.push(ReadablePage {
            page_index,
            page_id,
            page_view,
            page_rotation,
        });
        for object in annots {
            let mut record_popup = |dict: &Dictionary| {
                if let Some(id) = annotation_related_ref(dict, b"Popup")
                    .and_then(|id| canonical_indirect_id(document, id))
                {
                    if !popups.insert(id) {
                        relationship_index.shared_popups.insert(id);
                    }
                }
            };
            let Ok(listed_id) = object.as_reference() else {
                let protected = &mut relationship_index.inline_ancestors;
                if let Object::Dictionary(dict) = object {
                    record_popup(dict);
                    if dict.has(b"IRT") {
                        inline_pages.insert(page_index);
                    }
                    if !protect_inline_ancestors(document, dict, protected) {
                        unreadable_pages.insert(page_index);
                    }
                } else if !matches!(object, Object::Null) {
                    unreadable_pages.insert(page_index);
                }
                continue;
            };
            let Ok(dict) = document.dictionary(listed_id) else {
                unreadable_pages.insert(page_index);
                continue;
            };
            record_popup(dict);
            if annotation_subtype_name(document, dict).eq_ignore_ascii_case("Popup") {
                continue;
            }
            let relationship = match classify_annotation_relationship(document, dict) {
                Ok(Some(relationship)) => relationship,
                Ok(None) => continue,
                Err(_) => {
                    unreadable_pages.insert(page_index);
                    unreadable_annotations.insert(listed_id);
                    if let Some(canonical_id) = canonical_indirect_id(document, listed_id) {
                        unreadable_annotations.insert(canonical_id);
                    }
                    continue;
                }
            };
            let canonical_id = canonical_indirect_id(document, listed_id).unwrap_or(listed_id);
            if relationship_index.relationships.contains_key(&canonical_id) {
                continue;
            }
            relationship_count += 1;
            if relationship_count > MAX_PAGE_ANNOTATIONS {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "PDF document reply index exceeds the admission ceiling",
                ));
            }
            match &relationship {
                AnnotationRelationship::Reply(parent_id) => {
                    relationship_index
                        .reply_children
                        .entry(*parent_id)
                        .or_default()
                        .push((listed_id, canonical_id, page_index));
                }
                AnnotationRelationship::Group(primary_id) => {
                    relationship_index.group_primaries.insert(*primary_id);
                }
                AnnotationRelationship::Unsupported { .. } => {}
            }
            relationship_index
                .relationships
                .insert(canonical_id, relationship);
            relationship_index
                .relationship_records
                .push((listed_id, canonical_id, page_index));
        }
        Ok(())
    };

    let page_count = match scope {
        Some(located) => {
            for (&page_index, &page_id) in &located.ids {
                visit_page(
                    u64::from(page_index),
                    TolerantPageSlot::Readable(page_id),
                    None,
                )?;
            }
            u64::from(located.count)
        }
        None => for_each_tolerant_page_with_state(document, visit_page)?,
    };

    // Only inline replies need proof that every ancestor is listed in /Annots.
    let mut missing = relationship_index.inline_ancestors.clone();
    for page in &readable_pages {
        if missing.is_empty() {
            break;
        }
        let list = document
            .dictionary(page.page_id)
            .and_then(|p| page_annotation_array(document, p));
        for item in list.unwrap_or_default() {
            if let Ok(id) = item.as_reference() {
                missing.remove(&canonical_indirect_id(document, id).unwrap_or(id));
            }
        }
    }
    if !missing.is_empty() {
        unreadable_pages.extend(inline_pages);
    }

    // The header precedes the streamed entries. Verify indexed replies before
    // publishing it, including a reply that became unavailable after indexing.
    for &(listed, _, page) in &relationship_index.relationship_records {
        if document.dictionary(listed).is_err() {
            unreadable_pages.insert(page);
        }
    }
    Ok(PreparedAnnotationParseScan {
        page_count,
        readable_pages,
        relationship_index,
        unreadable_annotations,
        unreadable_pages,
    })
}

/// The viewer resolves optional content against the same PDF objects as the scan.
pub(crate) trait AnnotationSource: PdfObjectSource {
    fn layer_document(&self) -> &Document;
}

impl AnnotationSource for IncrementalDocument {
    fn layer_document(&self) -> &Document {
        self.get_prev_documents()
    }
}

#[cfg(test)]
impl AnnotationSource for Document {
    fn layer_document(&self) -> &Document {
        self
    }
}

fn emit_parsed_annotations<F>(
    document: &impl AnnotationSource,
    prepared: PreparedAnnotationParseScan,
    mut on_entry: F,
) -> Result<AnnotationParseScan>
where
    F: FnMut(PdfAnnotationParseEntry) -> Result<()>,
{
    let PreparedAnnotationParseScan {
        page_count,
        readable_pages,
        relationship_index,
        unreadable_annotations,
        mut unreadable_pages,
    } = prepared;
    let mut entry_count = 0_u64;
    let mut locked_reply_parents = Vec::new();
    let mut existing_names = HashSet::new();
    // Independent document allowances in raw bytes. Hex doubles the side-file cost.
    let mut text_box_bytes = MAX_RECOVERY_BYTES;
    let mut markup_bytes = 16 * 1024 * 1024;
    let mut visited_replies = HashSet::new();
    // Resolve once, only for layer-bound shapes. An uncertain layer must
    // never make an invisible drawing a destructive pointer target.
    let layers = std::cell::OnceCell::new();
    let shape_visible = |dict: &Dictionary| {
        use evb_pdf_reader::pdf_source::viewer::layers::ResolvedLayers;
        if !dict.has(b"OC") {
            return true;
        }
        let pdf = document.layer_document();
        layers
            .get_or_init(|| {
                ResolvedLayers::from_document(pdf, pdf.root_id().ok()?, Default::default())
                    .ok()
                    .flatten()
            })
            .as_ref()
            .is_some_and(|state| state.is_annotation_visible(pdf, dict).unwrap_or(false))
    };
    for page in &readable_pages {
        scan_page_annotations(
            document,
            page,
            &mut on_entry,
            &mut text_box_bytes,
            &mut markup_bytes,
            &mut entry_count,
            &mut locked_reply_parents,
            &mut existing_names,
            &relationship_index,
            &unreadable_annotations,
            &mut unreadable_pages,
            &mut visited_replies,
            &shape_visible,
        )?;
    }
    emit_unvisited_relationships(
        document,
        &relationship_index,
        &visited_replies,
        &mut existing_names,
        &mut on_entry,
        &mut entry_count,
    )?;
    Ok(AnnotationParseScan {
        page_count,
        entry_count,
        locked_reply_parents,
        unreadable_pages: unreadable_pages.into_iter().collect(),
    })
}

/// Scan the document one page at a time. The callback receives only the
/// current entry, so callers can stream a large document without retaining its
/// entity set in the renderer or native process. A scope reads only its pages:
/// replies and names then come from those pages alone.
#[cfg(test)]
pub(crate) fn scan_parsed_annotations<F>(
    document: &impl AnnotationSource,
    _modified_at: &str,
    scope: Option<&LocatedPages>,
    on_entry: F,
) -> Result<AnnotationParseScan>
where
    F: FnMut(PdfAnnotationParseEntry) -> Result<()>,
{
    let prepared = prepare_annotation_parse_scan(document, scope, &BTreeSet::new())?;
    emit_parsed_annotations(document, prepared, on_entry)
}

/// Write the parse result as the same bounded JSONL envelope used by the
/// existing annotation sidecars. `sink` is called for each header or chunk and
/// owns the destination-specific byte limit.
#[cfg(test)]
pub(crate) fn write_annotation_parse_stream<F>(
    document: &impl AnnotationSource,
    modified_at: &str,
    scope: Option<&LocatedPages>,
    chunk_limit: usize,
    sink: F,
) -> Result<AnnotationParseScan>
where
    F: FnMut(&[u8]) -> Result<()>,
{
    write_annotation_parse_stream_with_unreadable(
        document,
        modified_at,
        scope,
        &BTreeSet::new(),
        chunk_limit,
        sink,
    )
}

fn write_annotation_parse_stream_with_unreadable<F>(
    document: &impl AnnotationSource,
    _modified_at: &str,
    scope: Option<&LocatedPages>,
    initial_unreadable_pages: &BTreeSet<u64>,
    chunk_limit: usize,
    mut sink: F,
) -> Result<AnnotationParseScan>
where
    F: FnMut(&[u8]) -> Result<()>,
{
    if !(64..=ANNOTATION_PARSE_CHUNK_BYTES).contains(&chunk_limit) {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Annotation parse chunk limit must fit its JSON envelope and stay within 4 MiB",
        ));
    }
    let prepared = prepare_annotation_parse_scan(document, scope, initial_unreadable_pages)?;
    let page_count = prepared.page_count;
    // A scoped parse names its pages; the reader replaces only theirs.
    let page_indices = scope
        .map(|located| {
            serde_json::to_string(&located.ids.keys().collect::<Vec<_>>())
                .map(|indices| format!(",\"pageIndices\":{indices}"))
        })
        .transpose()?
        .unwrap_or_default();
    let unreadable_pages = if prepared.unreadable_pages.is_empty() {
        String::new()
    } else {
        let encoded = serde_json::to_string(&prepared.unreadable_pages)?;
        format!(",\"unreadablePages\":{encoded}")
    };
    let header = format!(
        "{{\"format\":\"{ANNOTATION_PARSE_FORMAT}\",\"schemaVersion\":{ANNOTATION_PARSE_SCHEMA_VERSION},\"pageCount\":{page_count},\"chunkBytes\":{chunk_limit}{page_indices}{unreadable_pages}}}\n"
    );
    sink(header.as_bytes())?;

    let mut chunk = AnnotationParseChunk::new(0);
    let mut next_chunk_index = 0_u64;
    let scan = emit_parsed_annotations(document, prepared, |entry| {
        let encoded_entry = serde_json::to_vec(&entry)?;
        if !chunk.try_push(&encoded_entry, chunk_limit) {
            if chunk.entry_count == 0 {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Annotation parse entry exceeds the 4 MiB chunk limit",
                ));
            }
            next_chunk_index = next_chunk_index
                .checked_add(1)
                .ok_or("Annotation parse chunk number overflow")?;
            let finished_chunk =
                std::mem::replace(&mut chunk, AnnotationParseChunk::new(next_chunk_index)).finish();
            sink(&finished_chunk)?;
            if !chunk.try_push(&encoded_entry, chunk_limit) {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Annotation parse entry exceeds the 4 MiB chunk limit",
                ));
            }
        }
        Ok(())
    })?;
    if chunk.entry_count > 0 {
        sink(&chunk.finish())?;
    }
    Ok(scan)
}

/// The document a parse reads, through its cross-reference index, with the
/// appearance and stamp streams the parse decodes read by range. A page scope
/// (zero-based `indexes`) locates its pages, and only their streams are read.
fn annotation_parse_base<S: ByteSource>(
    source: S,
    len: u64,
    indexes: Option<&BTreeSet<u32>>,
) -> Result<IncrementalDocument> {
    let (pdf, unreadable_pages) = SourcePdf::open_for_annotations_tolerant(source, len, indexes)?;
    annotation_parse_base_of_with_unreadable(pdf, indexes, unreadable_pages)
}

#[cfg(test)]
fn annotation_parse_base_of<S: ByteSource>(
    source: SourcePdf<S>,
    indexes: Option<&BTreeSet<u32>>,
) -> Result<IncrementalDocument> {
    annotation_parse_base_of_with_unreadable(source, indexes, BTreeSet::new())
}

fn annotation_parse_base_of_with_unreadable<S: ByteSource>(
    mut source: SourcePdf<S>,
    indexes: Option<&BTreeSet<u32>>,
    unreadable_pages: BTreeSet<u64>,
) -> Result<IncrementalDocument> {
    let mut incremental = source.take_append_base_unchecked()?;
    incremental.unreadable_annotation_pages = unreadable_pages;
    if let Some(indexes) = indexes {
        incremental.located_pages = Some(LocatedPages::resolve(&incremental, indexes)?);
    }
    materialize_annotation_appearance_streams(&mut incremental, &source as StructuralSource)?;
    Ok(incremental)
}

/// Test oracle for the streamed annotation sidecar.
#[cfg(test)]
pub(crate) fn annotation_parse_from_source<S: ByteSource>(
    source: S,
    len: u64,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let incremental = annotation_parse_base(source, len, None)?;
    let mut output = Vec::new();
    write_annotation_parse_stream_with_unreadable(
        &incremental,
        "D:19700101000000Z",
        incremental.located_pages.as_ref(),
        &incremental.unreadable_annotation_pages,
        ANNOTATION_PARSE_CHUNK_BYTES,
        |bytes| {
            let next_len = output
                .len()
                .checked_add(bytes.len())
                .ok_or("Annotation parse output length overflow")?;
            if next_len > max_bytes {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Annotation parse WASM output exceeds the admission ceiling",
                ));
            }
            output.try_reserve(bytes.len()).map_err(|_| {
                domain_error(
                    NativeErrorCode::TooLarge,
                    "Annotation parse WASM output exceeds the admission ceiling",
                )
            })?;
            output.extend_from_slice(bytes);
            Ok(())
        },
    )?;
    Ok(output)
}

/// Streams the JSONL annotation parse of `source` into `write_chunk`, optionally
/// restricted to one-based `pages`. Mirrors `write_annotation_parse_path`.
pub(crate) fn write_annotation_parse_from_source<S: ByteSource>(
    source: S,
    len: u64,
    modified_at: &str,
    pages: Option<&[u32]>,
    mut write_chunk: impl FnMut(&[u8]) -> Result<()>,
) -> Result<(u32, Vec<String>)> {
    let indexes = pages.map(|pages| {
        pages
            .iter()
            .map(|page| page.saturating_sub(1))
            .collect::<BTreeSet<_>>()
    });
    let incremental = annotation_parse_base(source, len, indexes.as_ref())
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let mut total_bytes = 0_u64;
    let scan = write_annotation_parse_stream_with_unreadable(
        &incremental,
        modified_at,
        incremental.located_pages.as_ref(),
        &incremental.unreadable_annotation_pages,
        ANNOTATION_PARSE_CHUNK_BYTES,
        |bytes| {
            let next_total = total_bytes
                .checked_add(u64::try_from(bytes.len())?)
                .ok_or("Annotation parse sidecar byte count overflow")?;
            if next_total > u64::try_from(MAX_SIDECAR_BYTES)? {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Annotation parse exceeds the sidecar byte limit",
                ));
            }
            write_chunk(bytes)?;
            total_bytes = next_total;
            Ok(())
        },
    )?;
    let page_count = u32::try_from(scan.page_count)
        .map_err(|_| "PDF page count exceeds the WASM response range")?;
    Ok((page_count, scan.locked_reply_parents))
}

#[cfg(test)]
pub(crate) fn serialize_annotation_parse(
    document: &impl AnnotationSource,
    modified_at: &str,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    write_annotation_parse_stream(
        document,
        modified_at,
        None,
        ANNOTATION_PARSE_CHUNK_BYTES,
        |bytes| {
            let next_len = output
                .len()
                .checked_add(bytes.len())
                .ok_or("Annotation parse output length overflow")?;
            if next_len > max_bytes {
                return Err(domain_error(
                    NativeErrorCode::TooLarge,
                    "Annotation parse WASM output exceeds the admission ceiling",
                ));
            }
            output.try_reserve(bytes.len()).map_err(|_| {
                domain_error(
                    NativeErrorCode::TooLarge,
                    "Annotation parse WASM output exceeds the admission ceiling",
                )
            })?;
            output.extend_from_slice(bytes);
            Ok(())
        },
    )?;
    Ok(output)
}

#[cfg(test)]
pub(crate) fn collect_parsed_annotations(
    document: &impl AnnotationSource,
    modified_at: &str,
) -> Result<Vec<PdfAnnotationParseEntry>> {
    let mut entries = Vec::new();
    scan_parsed_annotations(document, modified_at, None, |entry| {
        entries.push(entry);
        Ok(())
    })?;
    Ok(entries)
}

#[allow(clippy::too_many_arguments)]
fn parse_note_entry(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    page_index: u64,
    location: PdfAnnotationParseLocation,
    name: String,
    page_view: PdfRect,
    page_rotation: i64,
    force_read_only: bool,
) -> std::result::Result<PdfAnnotationParseNote, String> {
    if annotation_is_hidden(document, dict)? {
        return Err("Note is hidden".to_string());
    }
    let contents = read_optional_annotation_text(document, dict, b"Contents")?.unwrap_or_default();
    let read_only = force_read_only
        || annotation_is_restricted(document, dict)?
        || rich_only(document, dict, &contents)?;
    let rect = read_annotation_rect(document, dict)?;
    let position = pdf_rect_to_note_marker_rect(rect, page_view, page_rotation)
        .map_err(|error| error.to_string())?;
    let color = read_annotation_color(document, dict);
    let open = read_optional(document, dict, b"Open", Object::as_bool)?.unwrap_or(false);
    let (created_at, modified_at, zoneless_dates) = read_annotation_dates(document, dict);
    Ok(PdfAnnotationParseNote {
        generated_name: read_annotation_name(dict).as_deref() != Some(name.as_str()),
        recovery_data: None,
        page_index,
        location,
        name,
        author: read_optional_annotation_author(document, dict)?,
        created_at,
        modified_at,
        zoneless_dates,
        position,
        contents,
        color,
        open,
        read_only,
        replies: Vec::new(),
    })
}

#[allow(clippy::too_many_arguments)]
fn scan_page_annotations<F>(
    document: &impl PdfObjectSource,
    page: &ReadablePage,
    on_entry: &mut F,
    text_box_bytes: &mut usize,
    markup_bytes: &mut usize,
    entry_count: &mut u64,
    locked_reply_parents: &mut Vec<String>,
    existing_names: &mut HashSet<String>,
    relationship_index: &ParsedRelationshipIndex,
    unreadable_annotations: &HashSet<ObjectId>,
    unreadable_pages: &mut BTreeSet<u64>,
    visited_replies: &mut HashSet<ObjectId>,
    shape_visible: &impl Fn(&Dictionary) -> bool,
) -> Result<()>
where
    F: FnMut(PdfAnnotationParseEntry) -> Result<()>,
{
    let ReadablePage {
        page_index,
        page_id,
        page_view,
        page_rotation,
    } = *page;
    let Ok(annots) = document
        .dictionary(page_id)
        .and_then(|page| page_annotation_array(document, page))
    else {
        unreadable_pages.insert(page_index);
        return Ok(());
    };
    for (slot_index, object) in annots.iter().enumerate() {
        // Inline /Annots dictionaries have display identity only (never 0R0).
        // Comments (/Text and FreeText note markers) are shown read-only;
        // every other inline subtype stays on the foreign path.
        if let Object::Dictionary(dict) = object {
            let subtype = annotation_subtype_name(document, dict);
            if subtype.eq_ignore_ascii_case("Popup") {
                continue;
            }
            if subtype.eq_ignore_ascii_case("Link") {
                existing_names.extend(read_annotation_name(dict));
                continue;
            }
            let inline_key = format!("inline:{page_index}:{slot_index}");
            // A slot identifies the direct dictionary, but is not a reserved
            // name: another annotation can legally use that string as /NM.
            let name =
                if read_annotation_name(dict).is_none() && !existing_names.contains(&inline_key) {
                    inline_key.clone()
                } else {
                    resolve_or_mint_name(dict, existing_names, page_index, (0, 0), &inline_key)
                };
            existing_names.insert(name.clone());
            let kind = parsed_annotation_subtype(&subtype);
            let is_note = (kind == "Text"
                || kind == "FreeText"
                    && is_free_text_note_marker(document, dict, page_view, page_rotation))
                && matches!(classify_annotation_relationship(document, dict), Ok(None));
            let entry = if is_note {
                match parse_note_entry(
                    document,
                    dict,
                    page_index,
                    PdfAnnotationParseLocation::Inline {
                        inline_key: inline_key.clone(),
                    },
                    name.clone(),
                    page_view,
                    page_rotation,
                    true,
                ) {
                    Ok(note) => PdfAnnotationParseEntry::Note(note),
                    Err(reason) => {
                        inline_foreign_entry(page_index, inline_key, name, subtype, &reason)
                    }
                }
            } else {
                inline_foreign_entry(
                    page_index,
                    inline_key,
                    name,
                    subtype,
                    "Inline annotation dictionary is read-only",
                )
            };
            on_entry(entry)?;
            *entry_count = entry_count
                .checked_add(1)
                .ok_or("PDF annotation parse entry count overflow")?;
            continue;
        }
        let Ok(object_id) = object.as_reference() else {
            continue;
        };
        if object_id.0 == 0 {
            continue;
        }
        let Ok(dict) = document.dictionary(object_id) else {
            continue;
        };
        let canonical_id = canonical_indirect_id(document, object_id).unwrap_or(object_id);
        if unreadable_annotations.contains(&object_id)
            || unreadable_annotations.contains(&canonical_id)
        {
            continue;
        }
        let subtype = annotation_subtype_name(document, dict);
        // Popups are auxiliary; annotations with /IRT are handled under their
        // editable parent's reply thread or in the post-root foreign pass.
        if subtype.eq_ignore_ascii_case("Popup")
            || relationship_index.relationships.contains_key(&canonical_id)
        {
            continue;
        }

        // Links are omitted from editable imports; reserve their existing source names first.
        if subtype.eq_ignore_ascii_case("Link") {
            existing_names.extend(read_annotation_name(dict));
            continue;
        }

        let name = resolve_or_mint_name(dict, existing_names, page_index, object_id, &subtype);
        existing_names.insert(name.clone());
        let kind = parsed_annotation_subtype(&subtype);
        let grouped = relationship_index.group_primaries.contains(&canonical_id);
        let is_note = kind == "Text"
            || kind == "FreeText"
                && is_free_text_note_marker(document, dict, page_view, page_rotation);
        let entry = if grouped && !is_note {
            Err("Annotation is the primary of an annotation group".to_string())
        } else {
            match kind {
                _ if is_note => parse_note_entry(
                    document,
                    dict,
                    page_index,
                    PdfAnnotationParseLocation::Indirect {
                        object_number: u64::from(object_id.0),
                        generation_number: u64::from(object_id.1),
                    },
                    name.clone(),
                    page_view,
                    page_rotation,
                    grouped,
                )
                .map(PdfAnnotationParseEntry::Note),
                "FreeText" => (|| {
                    if annotation_is_restricted(document, dict)? {
                        return Err("FreeText has visibility or edit restrictions".to_string());
                    }
                    parse_text_box_entry(
                        document,
                        dict,
                        object_id,
                        page_index,
                        page_view,
                        page_rotation,
                        &name,
                    )
                    .map(PdfAnnotationParseEntry::TextBox)
                })(),
                "Highlight" | "Underline" | "StrikeOut" | "Squiggly" => parse_highlight_entry(
                    document,
                    dict,
                    object_id,
                    page_index,
                    page_view,
                    page_rotation,
                    kind,
                    &name,
                )
                .map(PdfAnnotationParseEntry::Highlight),
                "Stamp" => parse_stamp_entry(
                    document,
                    dict,
                    object_id,
                    page_index,
                    page_view,
                    page_rotation,
                    &name,
                )
                .map(PdfAnnotationParseEntry::Stamp),
                "Square" | "Circle" | "Line" | "PolyLine" | "Polygon" | "Ink" => parse_shape_entry(
                    document,
                    dict,
                    object_id,
                    page_index,
                    page_view,
                    page_rotation,
                    kind,
                    &name,
                )
                .and_then(|shape| {
                    if shape_visible(dict) {
                        Ok(PdfAnnotationParseEntry::Shape(shape))
                    } else {
                        Err("Shape is on a hidden or unreadable layer".into())
                    }
                }),
                _ => Err(format!("Unsupported annotation subtype /{subtype}")),
            }
        };

        let mut reply_refs = BTreeMap::new();
        let mut reply_canonical_ids = Vec::new();
        let mut unreadable_replies = Vec::new();
        let mut has_locked_reply = relationship_index.inline_ancestors.contains(&canonical_id);
        let replies = if entry.is_ok() {
            parse_replies(
                document,
                canonical_id,
                relationship_index,
                &mut reply_refs,
                &mut reply_canonical_ids,
                &mut unreadable_replies,
                &mut has_locked_reply,
                unreadable_pages,
            )?
        } else {
            Ok(Vec::new())
        };
        let entry = entry.and_then(|mut entry| {
            let replies = replies?;
            let target = match &mut entry {
                PdfAnnotationParseEntry::TextBox(parent) => {
                    if !parent.read_only {
                        parent.recovery_data =
                            capture_text_box_recovery(document, object_id, text_box_bytes).ok();
                    }
                    &mut parent.replies
                }
                PdfAnnotationParseEntry::Highlight(parent) => {
                    if !reply_refs.is_empty() {
                        parent.recovery_data = capture_markup_thread(
                            document,
                            (object_id, page_index),
                            &reply_refs,
                            &relationship_index.shared_popups,
                            markup_bytes,
                        )
                        .ok();
                        has_locked_reply |= parent.recovery_data.is_none();
                    }
                    &mut parent.replies
                }
                PdfAnnotationParseEntry::Stamp(parent) => &mut parent.replies,
                PdfAnnotationParseEntry::Shape(parent) => &mut parent.replies,
                PdfAnnotationParseEntry::Note(parent) if parent.read_only => &mut parent.replies,
                PdfAnnotationParseEntry::Note(parent) => {
                    parent.recovery_data = Some(
                        capture_note_recovery(
                            document,
                            (object_id, page_index),
                            &reply_refs,
                            MAX_RECOVERY_BYTES,
                        )
                        .map_err(|error| error.to_string())?,
                    );
                    &mut parent.replies
                }
                PdfAnnotationParseEntry::Foreign(_) => return Ok(entry),
            };
            *target = replies;
            Ok(entry)
        });
        match entry {
            Ok(parsed_entry) => {
                if has_locked_reply && !matches!(parsed_entry, PdfAnnotationParseEntry::Foreign(_))
                {
                    locked_reply_parents.push(format!("{} {} R", object_id.0, object_id.1));
                }
                // Only after the parent succeeds (parse, reply cap, and recovery),
                // emit individual unreadable replies and mark the thread visited.
                for (reply_id, reply_page_index, reason) in unreadable_replies {
                    let Ok(reply_dict) = document.dictionary(reply_id) else {
                        unreadable_pages.insert(reply_page_index);
                        continue;
                    };
                    let reply_subtype = annotation_subtype_name(document, reply_dict);
                    let reply_name = resolve_or_mint_name(
                        reply_dict,
                        existing_names,
                        reply_page_index,
                        reply_id,
                        &reply_subtype,
                    );
                    existing_names.insert(reply_name.clone());
                    on_entry(foreign_entry(
                        reply_page_index,
                        reply_id,
                        reply_name,
                        reply_subtype,
                        &reason,
                    ))?;
                    *entry_count = entry_count
                        .checked_add(1)
                        .ok_or("PDF annotation parse entry count overflow")?;
                }
                visited_replies.extend(reply_canonical_ids);
                on_entry(parsed_entry)?;
            }
            Err(reason) => {
                on_entry(foreign_entry(page_index, object_id, name, subtype, &reason))?;
            }
        }
        *entry_count = entry_count
            .checked_add(1)
            .ok_or("PDF annotation parse entry count overflow")?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnvisitedRelationshipState {
    InCycle,
    LeadsToCycle,
    GroupMember,
    Unsupported,
    ForeignOrUnreachableParent,
}

fn classify_unvisited_relationships(
    relationship_index: &ParsedRelationshipIndex,
    visited_replies: &HashSet<ObjectId>,
) -> HashMap<ObjectId, UnvisitedRelationshipState> {
    let mut states: HashMap<ObjectId, UnvisitedRelationshipState> = HashMap::new();
    let mut path: Vec<ObjectId> = Vec::new();
    let mut path_pos: HashMap<ObjectId, usize> = HashMap::new();

    for &(_, start_id, _) in &relationship_index.relationship_records {
        if visited_replies.contains(&start_id) || states.contains_key(&start_id) {
            continue;
        }
        path.clear();
        path_pos.clear();
        let mut current = start_id;
        loop {
            if let Some(&done) = states.get(&current) {
                let tail_state = match done {
                    UnvisitedRelationshipState::InCycle
                    | UnvisitedRelationshipState::LeadsToCycle => {
                        UnvisitedRelationshipState::LeadsToCycle
                    }
                    _ => UnvisitedRelationshipState::ForeignOrUnreachableParent,
                };
                for node in path.drain(..) {
                    let node_state = match relationship_index.relationships.get(&node) {
                        Some(AnnotationRelationship::Group(_)) => {
                            UnvisitedRelationshipState::GroupMember
                        }
                        Some(AnnotationRelationship::Unsupported { .. }) => {
                            UnvisitedRelationshipState::Unsupported
                        }
                        _ => tail_state,
                    };
                    states.insert(node, node_state);
                }
                break;
            }
            if let Some(&cycle_start) = path_pos.get(&current) {
                for &node in &path[cycle_start..] {
                    let node_state = match relationship_index.relationships.get(&node) {
                        Some(AnnotationRelationship::Group(_)) => {
                            UnvisitedRelationshipState::GroupMember
                        }
                        Some(AnnotationRelationship::Unsupported { .. }) => {
                            UnvisitedRelationshipState::Unsupported
                        }
                        _ => UnvisitedRelationshipState::InCycle,
                    };
                    states.insert(node, node_state);
                }
                for &node in &path[..cycle_start] {
                    let node_state = match relationship_index.relationships.get(&node) {
                        Some(AnnotationRelationship::Group(_)) => {
                            UnvisitedRelationshipState::GroupMember
                        }
                        Some(AnnotationRelationship::Unsupported { .. }) => {
                            UnvisitedRelationshipState::Unsupported
                        }
                        _ => UnvisitedRelationshipState::LeadsToCycle,
                    };
                    states.insert(node, node_state);
                }
                path.clear();
                break;
            }
            match relationship_index.relationships.get(&current) {
                Some(AnnotationRelationship::Group(_)) => {
                    states.insert(current, UnvisitedRelationshipState::GroupMember);
                    for node in path.drain(..) {
                        states.insert(node, UnvisitedRelationshipState::ForeignOrUnreachableParent);
                    }
                    break;
                }
                Some(AnnotationRelationship::Unsupported { .. }) => {
                    states.insert(current, UnvisitedRelationshipState::Unsupported);
                    for node in path.drain(..) {
                        states.insert(node, UnvisitedRelationshipState::ForeignOrUnreachableParent);
                    }
                    break;
                }
                Some(AnnotationRelationship::Reply(parent_id)) => {
                    path_pos.insert(current, path.len());
                    path.push(current);
                    current = *parent_id;
                }
                None => {
                    for node in path.drain(..) {
                        states.insert(node, UnvisitedRelationshipState::ForeignOrUnreachableParent);
                    }
                    break;
                }
            }
        }
    }
    states
}

fn emit_unvisited_relationships<F>(
    document: &impl PdfObjectSource,
    relationship_index: &ParsedRelationshipIndex,
    visited_replies: &HashSet<ObjectId>,
    existing_names: &mut HashSet<String>,
    on_entry: &mut F,
    entry_count: &mut u64,
) -> Result<()>
where
    F: FnMut(PdfAnnotationParseEntry) -> Result<()>,
{
    let states = classify_unvisited_relationships(relationship_index, visited_replies);
    for &(listed_id, canonical_id, page_index) in &relationship_index.relationship_records {
        if visited_replies.contains(&canonical_id) {
            continue;
        }
        let Ok(dict) = document.dictionary(listed_id) else {
            continue;
        };
        let subtype = annotation_subtype_name(document, dict);
        let name = resolve_or_mint_name(dict, existing_names, page_index, listed_id, &subtype);
        existing_names.insert(name.clone());
        let reason = match states.get(&canonical_id) {
            Some(UnvisitedRelationshipState::GroupMember) => {
                "Annotation belongs to an annotation group (/RT /Group)"
            }
            Some(UnvisitedRelationshipState::InCycle) => {
                "Annotation /IRT relationship forms a cycle"
            }
            Some(UnvisitedRelationshipState::LeadsToCycle) => {
                "Annotation /IRT relationship leads into a cycle"
            }
            Some(UnvisitedRelationshipState::Unsupported) => {
                match relationship_index.relationships.get(&canonical_id) {
                    Some(AnnotationRelationship::Unsupported { reason, .. }) => reason.as_str(),
                    _ => "Unsupported annotation relationship",
                }
            }
            _ => "Reply parent is not an editable annotation",
        };
        on_entry(foreign_entry(page_index, listed_id, name, subtype, reason))?;
        *entry_count = entry_count
            .checked_add(1)
            .ok_or("PDF annotation parse entry count overflow")?;
    }
    Ok(())
}

fn foreign_entry(
    page_index: u64,
    object_id: ObjectId,
    name: String,
    subtype: String,
    reason: &str,
) -> PdfAnnotationParseEntry {
    PdfAnnotationParseEntry::Foreign(PdfAnnotationParseForeign {
        page_index,
        location: PdfAnnotationParseLocation::Indirect {
            object_number: u64::from(object_id.0),
            generation_number: u64::from(object_id.1),
        },
        name,
        subtype: if subtype.is_empty() {
            "Unknown".to_string()
        } else {
            subtype
        },
        reason: truncate_reason(reason),
    })
}

fn inline_foreign_entry(
    page_index: u64,
    inline_key: String,
    name: String,
    subtype: String,
    reason: &str,
) -> PdfAnnotationParseEntry {
    PdfAnnotationParseEntry::Foreign(PdfAnnotationParseForeign {
        page_index,
        location: PdfAnnotationParseLocation::Inline { inline_key },
        name,
        subtype: if subtype.is_empty() {
            "Unknown".to_string()
        } else {
            subtype
        },
        reason: truncate_reason(reason),
    })
}

pub(crate) use crate::text_box_appearance::parse_text_box_entry;

/// Parse one of the four text-markup subtypes. The four corner orders found in
/// real files (PDF spec order, lower-left first, and their rotations) all
/// collapse to the same bounding quad, so unusual corner order parses
/// identically. A markup annotation without `/QuadPoints` falls back to one
/// quad derived from `/Rect`, mirroring the writer's fallback.
#[allow(clippy::too_many_arguments)]
fn parse_highlight_entry(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    object_id: ObjectId,
    page_index: u64,
    page_view: PdfRect,
    page_rotation: i64,
    subtype: &str,
    name: &str,
) -> std::result::Result<PdfAnnotationParseHighlight, String> {
    if annotation_is_restricted(document, dict)? {
        return Err("Text markup has visibility or edit restrictions".to_string());
    }
    let quad_points = parse_highlight_quad_points(document, dict, page_view, page_rotation)?;
    let color = read_annotation_color(document, dict).unwrap_or_else(|| {
        if subtype == "Highlight" {
            "#ffff00"
        } else {
            "#ff0000"
        }
        .to_string()
    });
    let (created_at, modified_at, zoneless_dates) = read_annotation_dates(document, dict);
    let contents = read_optional_annotation_text(document, dict, b"Contents")?.unwrap_or_default();
    if rich_only(document, dict, &contents)? {
        return Err("Text markup has rich text without plain text contents".into());
    }
    Ok(PdfAnnotationParseHighlight {
        generated_name: read_annotation_name(dict).as_deref() != Some(name),
        recovery_data: None,
        replies: Vec::new(),
        page_index,
        object_number: u64::from(object_id.0),
        generation_number: u64::from(object_id.1),
        name: name.to_string(),
        author: read_optional_annotation_author(document, dict)?,
        created_at,
        modified_at,
        zoneless_dates,
        subtype: subtype.to_string(),
        quad_points,
        color,
        opacity: read_shape_opacity(document, dict),
        contents,
    })
}

pub(crate) fn rich_only(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    text: &str,
) -> std::result::Result<bool, String> {
    if !text.is_empty() {
        return Ok(false);
    }
    if resolve_optional(document, dict, b"RC")?.is_some() {
        return Ok(true);
    }
    let Some(Object::Dictionary(popup)) = resolve_optional(document, dict, b"Popup")? else {
        return Ok(false);
    };
    Ok(resolve_optional(document, popup, b"RC")?.is_some())
}

fn parse_highlight_quad_points(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    page_view: PdfRect,
    page_rotation: i64,
) -> std::result::Result<Vec<MarkerRect>, String> {
    let rect = read_annotation_rect(document, dict)?;
    if resolve_optional(document, dict, b"QuadPoints")?.is_none() {
        // No quad points at all: fall back to one quad derived from `/Rect`,
        // mirroring the writer's `ensure_markup_quad_points` fallback.
        return pdf_rect_to_marker_rect(rect, page_view, page_rotation)
            .map(|marker_rect| vec![marker_rect])
            .map_err(|error| error.to_string());
    }
    let values = read_markup_quad_points(document, dict)
        .ok_or_else(|| "Highlight quad points are malformed".to_string())?;
    if values.len() > MAX_HIGHLIGHT_QUADS * 8 {
        return Err("Highlight quad points exceed the admission ceiling".to_string());
    }
    // Corner order inside one quad does not matter: the markup writer reads
    // quads as bounding boxes for the same reason, so parse and write stay
    // inverses regardless of the order a foreign viewer used.
    let quads = to_text_markup_quads(&values)
        .ok_or_else(|| "Highlight quad points are malformed".to_string())?;
    quads
        .iter()
        .map(|quad| {
            pdf_rect_to_marker_rect(
                PdfRect {
                    x1: quad.left,
                    y1: quad.bottom,
                    x2: quad.right,
                    y2: quad.top,
                },
                page_view,
                page_rotation,
            )
            .map_err(|error| error.to_string())
        })
        .collect()
}

/// Parse a stamp into its rect, rotation and a reference to the JPEG bytes in
/// its appearance graph. Byte extraction stays with the image; the sidecar
/// only carries the reference, per the bounded-memory rule.
#[allow(clippy::too_many_arguments)]
fn parse_stamp_entry(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    object_id: ObjectId,
    page_index: u64,
    page_view: PdfRect,
    page_rotation: i64,
    name: &str,
) -> std::result::Result<PdfAnnotationParseStamp, String> {
    if annotation_is_restricted(document, dict)? {
        return Err("Stamp has visibility or edit restrictions".to_string());
    }
    let validated = validate_stamp_image_graph(document, dict, page_view, page_rotation)?;
    let image = stamp_image_reference(document, validated.image_id, validated.image_stream)?;
    let (created_at, modified_at, zoneless_dates) = read_annotation_dates(document, dict);
    Ok(PdfAnnotationParseStamp {
        replies: Vec::new(),
        page_index,
        object_number: u64::from(object_id.0),
        generation_number: u64::from(object_id.1),
        name: name.to_string(),
        author: read_optional_annotation_author(document, dict)?,
        created_at,
        modified_at,
        zoneless_dates,
        rect: validated.marker_rect,
        rotation: validated.rotation,
        image,
    })
}

const MAX_STAMP_GRAPHICS_STATE_DEPTH: usize = 64;

pub(crate) struct StampFormNode<'a> {
    pub(crate) id: ObjectId,
    pub(crate) stream: &'a Stream,
    pub(crate) child_name: Vec<u8>,
}

pub(crate) struct DiscoveredStampImageGraph<'a> {
    pub(crate) forms: Vec<StampFormNode<'a>>,
    pub(crate) image_id: ObjectId,
    pub(crate) image_stream: &'a Stream,
}

impl DiscoveredStampImageGraph<'_> {
    pub(crate) fn appearance_id(&self) -> ObjectId {
        self.forms[0].id
    }
}

pub(crate) struct ValidatedStampImageGraph<'a> {
    pub(crate) appearance_id: ObjectId,
    pub(crate) image_id: ObjectId,
    pub(crate) image_stream: &'a Stream,
    pub(crate) marker_rect: MarkerRect,
    pub(crate) rotation: f64,
}

/// Dictionary-only discovery of a single-chain stamp appearance graph:
/// `/AP /N` -> one indirect `/XObject` per Form -> terminal indirect Image.
/// Shared by stream materialization, parse admission, geometry save, and
/// postconditions so unread structural base streams can be discovered before
/// loading their bytes.
pub(crate) fn discover_stamp_image_graph<'a>(
    document: &'a impl PdfObjectSource,
    dict: &Dictionary,
) -> std::result::Result<DiscoveredStampImageGraph<'a>, String> {
    let appearance = resolve_optional(document, dict, b"AP")?
        .and_then(|object| object.as_dict().ok())
        .ok_or_else(|| "Stamp has no JPEG image in its appearance graph".to_string())?;
    let appearance_id = annotation_related_ref(appearance, b"N")
        .filter(|id| id.0 > 0)
        .ok_or_else(|| "Stamp has no JPEG image in its appearance graph".to_string())?;

    let mut visited = HashSet::new();
    let mut forms = Vec::new();
    let mut current_id = appearance_id;
    loop {
        if visited.len() >= MAX_STAMP_IMAGE_GRAPH_NODES {
            return Err("Stamp appearance graph exceeds the admission ceiling".to_string());
        }
        if !visited.insert(current_id) {
            return Err("Stamp appearance graph contains a cycle".to_string());
        }
        let Object::Stream(stream) = document
            .object(current_id)
            .map_err(|_| "Stamp appearance graph references a missing XObject".to_string())?
        else {
            return Err("Stamp appearance graph references a non-stream XObject".to_string());
        };
        let subtype = resolve_optional(document, &stream.dict, b"Subtype")?
            .and_then(|value| value.as_name().ok());
        if subtype == Some(b"Image".as_slice()) {
            if forms.is_empty() {
                return Err("Stamp has no JPEG image appearance form".to_string());
            }
            validate_stamp_image_dict(document, dict, stream, forms.len() > 1)?;
            return Ok(DiscoveredStampImageGraph {
                forms,
                image_id: current_id,
                image_stream: stream,
            });
        }
        if subtype != Some(b"Form".as_slice()) {
            return Err("Stamp appearance graph references an unsupported XObject".to_string());
        }
        if resolve_optional(document, &stream.dict, b"Group")?.is_some() {
            return Err("Stamp appearance Form uses a transparency group".to_string());
        }
        if resolve_optional(document, &stream.dict, b"SMask")?.is_some()
            || resolve_optional(document, &stream.dict, b"Mask")?.is_some()
        {
            return Err("Stamp appearance Form uses an unsupported mask".to_string());
        }
        let resources = resolve_optional(document, &stream.dict, b"Resources")?
            .and_then(|value| value.as_dict().ok())
            .ok_or_else(|| "Stamp appearance Form has no JPEG image resources".to_string())?;
        let xobjects = resolve_optional(document, resources, b"XObject")?
            .and_then(|value| value.as_dict().ok())
            .ok_or_else(|| "Stamp appearance Form has no JPEG image XObject".to_string())?;
        if xobjects.is_empty() {
            return Err("Stamp appearance Form has no JPEG image XObject".to_string());
        }
        if xobjects.len() > 1 {
            return Err("Stamp appearance Form declares multiple XObjects".to_string());
        }
        let (child_name, child_value) = xobjects
            .iter()
            .next()
            .ok_or_else(|| "Stamp appearance Form has no JPEG image XObject".to_string())?;
        let child_id = child_value
            .as_reference()
            .ok()
            .filter(|id| id.0 > 0)
            .ok_or_else(|| {
                "Stamp appearance Form XObject must be an indirect reference".to_string()
            })?;
        forms.push(StampFormNode {
            id: current_id,
            stream,
            child_name: child_name.clone(),
        });
        current_id = child_id;
    }
}

fn validate_stamp_image_dict(
    document: &impl PdfObjectSource,
    stamp_dict: &Dictionary,
    image_stream: &Stream,
    nested: bool,
) -> std::result::Result<(), String> {
    if resolve_optional(document, &image_stream.dict, b"Mask")?.is_some()
        || resolve_optional(document, &image_stream.dict, b"ImageMask")?.is_some()
    {
        return Err("Stamp image uses an unsupported mask".to_string());
    }
    let has_smask = resolve_optional(document, &image_stream.dict, b"SMask")?.is_some();
    let is_jpeg =
        resolve_optional(document, &image_stream.dict, b"Filter")?.is_some_and(
            |value| match value {
                Object::Name(name) => name == b"DCTDecode",
                Object::Array(names) => {
                    names.len() == 1
                        && document
                            .resolved(&names[0])
                            .ok()
                            .and_then(|item| item.as_name().ok())
                            == Some(b"DCTDecode".as_slice())
                }
                _ => false,
            },
        );
    if is_jpeg {
        if has_smask
            || resolve_optional(document, &image_stream.dict, b"Decode")?.is_some()
            || resolve_optional(document, &image_stream.dict, b"DecodeParms")?.is_some()
        {
            return Err("Unsupported JPEG sample interpretation".to_string());
        }
        return Ok(());
    }
    if nested {
        return Err("Nested stamp appearance must reference a JPEG image".to_string());
    }
    if !is_managed_placed_image_stamp(stamp_dict) || !image_stream.dict.has(b"EVBImageSourceLength")
    {
        return Err("Stamp image is not JPEG-encoded or an EVB raster".to_string());
    }
    Ok(())
}

fn stamp_matrix_is_finite(matrix: crate::split_pages::PdfMatrix) -> bool {
    [matrix.a, matrix.b, matrix.c, matrix.d, matrix.e, matrix.f]
        .iter()
        .all(|value| value.is_finite())
}

fn read_stamp_form_bbox(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> std::result::Result<PdfRect, String> {
    let values = resolve_optional(document, dict, b"BBox")?
        .and_then(|value| value.as_array().ok())
        .ok_or_else(|| "Stamp appearance Form is missing a valid BBox".to_string())?;
    if values.len() != 4 {
        return Err("Stamp appearance Form BBox must contain 4 values".to_string());
    }
    let mut coords = [0.0f64; 4];
    for (slot, value) in coords.iter_mut().zip(values.iter()) {
        let resolved = document
            .resolved(value)
            .map_err(|error| error.to_string())?;
        *slot = object_to_f64(resolved).map_err(|error| error.to_string())?;
    }
    let rect = PdfRect {
        x1: coords[0].min(coords[2]),
        y1: coords[1].min(coords[3]),
        x2: coords[0].max(coords[2]),
        y2: coords[1].max(coords[3]),
    };
    if !rect.width().is_finite()
        || !rect.height().is_finite()
        || rect.width() <= 0.0
        || rect.height() <= 0.0
    {
        return Err("Stamp appearance Form BBox has degenerate dimensions".to_string());
    }
    Ok(rect)
}

fn read_stamp_form_matrix(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> std::result::Result<crate::split_pages::PdfMatrix, String> {
    let Some(value) = resolve_optional(document, dict, b"Matrix")? else {
        return Ok(crate::split_pages::PdfMatrix::IDENTITY);
    };
    let values = value
        .as_array()
        .map_err(|_| "Stamp appearance Form Matrix must be an array".to_string())?;
    if values.len() != 6 {
        return Err("Stamp appearance Form Matrix must contain 6 numbers".to_string());
    }
    let mut entries = [0.0f64; 6];
    for (slot, item) in entries.iter_mut().zip(values.iter()) {
        let resolved = document.resolved(item).map_err(|error| error.to_string())?;
        *slot = object_to_f64(resolved).map_err(|error| error.to_string())?;
    }
    let matrix = crate::split_pages::PdfMatrix::from_values(entries);
    if !stamp_matrix_is_finite(matrix) {
        return Err("Stamp appearance Form Matrix is not finite".to_string());
    }
    Ok(matrix)
}

fn parse_stamp_form_content_ctm(
    bytes: &[u8],
    expected_child_name: &[u8],
) -> std::result::Result<crate::split_pages::PdfMatrix, String> {
    let content = crate::content_parse::parse_content(bytes)
        .map_err(|error| error.to_string())?
        .map_err(|_| "Stamp appearance stream could not be parsed".to_string())?;
    let mut ctm = crate::split_pages::PdfMatrix::IDENTITY;
    let mut stack: Vec<crate::split_pages::PdfMatrix> = Vec::new();
    let mut do_ctm: Option<crate::split_pages::PdfMatrix> = None;
    for operation in &content.operations {
        match operation.operator.as_str() {
            "q" => {
                if !operation.operands.is_empty() {
                    return Err("Stamp appearance q operator has unexpected operands".to_string());
                }
                if stack.len() >= MAX_STAMP_GRAPHICS_STATE_DEPTH {
                    return Err(
                        "Stamp appearance graphics state nesting exceeds the admission ceiling"
                            .to_string(),
                    );
                }
                stack.push(ctm);
            }
            "Q" => {
                if !operation.operands.is_empty() {
                    return Err("Stamp appearance Q operator has unexpected operands".to_string());
                }
                ctm = stack.pop().ok_or_else(|| {
                    "Stamp appearance has unbalanced Q graphics state".to_string()
                })?;
            }
            "cm" => {
                let matrix = crate::split_pages::PdfMatrix::from_operation(operation)
                    .filter(|matrix| stamp_matrix_is_finite(*matrix))
                    .ok_or_else(|| {
                        "Stamp appearance cm operator must have six finite numbers".to_string()
                    })?;
                ctm = ctm.concat(matrix);
                if !stamp_matrix_is_finite(ctm) {
                    return Err("Stamp appearance transform overflowed".to_string());
                }
            }
            "Do" => {
                if operation.operands.len() != 1 {
                    return Err("Stamp appearance Do operator has unexpected operands".to_string());
                }
                let name = operation.operands[0].as_name().map_err(|_| {
                    "Stamp appearance Do operand must be an XObject name".to_string()
                })?;
                if name != expected_child_name {
                    return Err("Stamp appearance Do targets an unexpected XObject".to_string());
                }
                if do_ctm.is_some() {
                    return Err("Stamp appearance draws multiple XObjects".to_string());
                }
                do_ctm = Some(ctm);
            }
            _ => {
                return Err(format!(
                    "Stamp appearance uses unsupported operator '{}'",
                    operation.operator
                ));
            }
        }
    }
    if !stack.is_empty() {
        return Err("Stamp appearance has unbalanced q graphics state".to_string());
    }
    do_ctm.ok_or_else(|| "Stamp appearance Form does not draw its XObject".to_string())
}

fn unit_square_within_bbox(matrix: crate::split_pages::PdfMatrix, bbox: PdfRect) -> bool {
    let tolerance = bbox.width().max(bbox.height()).max(1.0) * 1e-4 + 1e-4;
    [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]
        .into_iter()
        .all(|(u, v)| {
            let (x, y) = matrix.transform(u, v);
            x.is_finite()
                && y.is_finite()
                && x >= bbox.x1 - tolerance
                && x <= bbox.x2 + tolerance
                && y >= bbox.y1 - tolerance
                && y <= bbox.y2 + tolerance
        })
}

/// Validates a stamp's loaded appearance graph end-to-end and proves that a
/// single canonical placed-image Form can faithfully rebuild it. Used by parse
/// admission, geometry save, and postconditions.
pub(crate) fn validate_stamp_image_graph<'a>(
    document: &'a impl PdfObjectSource,
    dict: &Dictionary,
    page_view: PdfRect,
    page_rotation: i64,
) -> std::result::Result<ValidatedStampImageGraph<'a>, String> {
    let discovered = discover_stamp_image_graph(document, dict)?;
    struct FormStep {
        bbox: PdfRect,
        matrix: crate::split_pages::PdfMatrix,
        content_ctm: crate::split_pages::PdfMatrix,
    }
    let mut remaining_bytes = MAX_STAMP_APPEARANCE_STREAM_BYTES;
    let mut steps = Vec::with_capacity(discovered.forms.len());
    for form in &discovered.forms {
        if is_unread_base_stream(document, form.stream) {
            return Err("Stamp appearance Form stream is unavailable".to_string());
        }
        let bbox = read_stamp_form_bbox(document, &form.stream.dict)?;
        let matrix = read_stamp_form_matrix(document, &form.stream.dict)?;
        let bytes = decompressed_stream_with_limit(form.stream, remaining_bytes)
            .map_err(|error| error.to_string())?;
        remaining_bytes = remaining_bytes.saturating_sub(bytes.len());
        let content_ctm = parse_stamp_form_content_ctm(&bytes, &form.child_name)?;
        steps.push(FormStep {
            bbox,
            matrix,
            content_ctm,
        });
    }

    let mut image_in_form = crate::split_pages::PdfMatrix::IDENTITY;
    for (index, step) in steps.iter().enumerate().rev() {
        image_in_form = if index + 1 == steps.len() {
            step.content_ctm
        } else {
            step.content_ctm
                .concat(steps[index + 1].matrix)
                .concat(image_in_form)
        };
        if !stamp_matrix_is_finite(image_in_form) {
            return Err("Stamp appearance transform is not finite".to_string());
        }
        if !unit_square_within_bbox(image_in_form, step.bbox) {
            return Err("Stamp appearance Form clips its image outside BBox".to_string());
        }
    }

    let painted_rect = read_annotation_rect(document, dict)?;
    let rect_width = painted_rect.width();
    let rect_height = painted_rect.height();
    if !rect_width.is_finite()
        || !rect_height.is_finite()
        || rect_width <= 0.0
        || rect_height <= 0.0
    {
        return Err("Stamp annotation rectangle is degenerate".to_string());
    }
    let top = &steps[0];
    let top_bounds = top.matrix.bounds(top.bbox);
    if !top_bounds.width().is_finite()
        || !top_bounds.height().is_finite()
        || top_bounds.width() <= 0.0
        || top_bounds.height() <= 0.0
    {
        return Err("Stamp appearance bounds are degenerate".to_string());
    }
    // PDF stores /Rect and /BBox coordinates as f32 reals (and snaps values within 1e-6 of
    // integers). At large page coordinates or crop origins, independent f32 quantization of the
    // four edges can shift rect_width and rect_height by up to half an f32 ULP per edge (plus the
    // 1e-6 integer snap), which would otherwise introduce spurious anisotropic scaling (sx != sy)
    // and shear a rotated stamp's angle.
    let f32_half_step = |value: f64| -> f64 {
        let abs = value.abs();
        if !abs.is_finite() {
            return 0.0;
        }
        let f = abs as f32;
        if !f.is_finite() {
            return 0.0;
        }
        0.5 * (f64::from(f.next_up()) - f64::from(f))
    };
    let edge_tol = |value: f64| f32_half_step(value) + 1e-6;
    let axis_scale = |rect_lo: f64, rect_hi: f64, bounds_lo: f64, bounds_hi: f64| {
        let rect_span = rect_hi - rect_lo;
        let bounds_span = bounds_hi - bounds_lo;
        let tol = edge_tol(rect_lo) + edge_tol(rect_hi) + edge_tol(bounds_lo) + edge_tol(bounds_hi);
        if (rect_span - bounds_span).abs() <= tol && tol < rect_span.min(bounds_span) * 0.01 {
            1.0
        } else {
            rect_span / bounds_span
        }
    };
    let sx = axis_scale(
        painted_rect.x1,
        painted_rect.x2,
        top_bounds.x1,
        top_bounds.x2,
    );
    let sy = axis_scale(
        painted_rect.y1,
        painted_rect.y2,
        top_bounds.y1,
        top_bounds.y2,
    );
    let ap_to_rect_local = crate::split_pages::PdfMatrix::from_values([
        sx,
        0.0,
        0.0,
        sy,
        -sx * top_bounds.x1,
        -sy * top_bounds.y1,
    ]);
    let image_in_rect = ap_to_rect_local.concat(top.matrix).concat(image_in_form);
    if !stamp_matrix_is_finite(image_in_rect) {
        return Err("Stamp image transform is not finite".to_string());
    }
    let determinant = image_in_rect.a * image_in_rect.d - image_in_rect.b * image_in_rect.c;
    if !determinant.is_finite() || determinant <= 0.0 {
        return Err("Stamp image transform is flipped or degenerate".to_string());
    }
    let width = image_in_rect.a.hypot(image_in_rect.b);
    let height = image_in_rect.c.hypot(image_in_rect.d);
    if !width.is_finite()
        || !height.is_finite()
        || width <= 1e-6
        || height <= 1e-6
        || (image_in_rect.a * image_in_rect.c + image_in_rect.b * image_in_rect.d).abs()
            > width * height * 1e-4 + (width + height) * 1e-4
    {
        return Err("Stamp image transform is not rectangular".to_string());
    }

    let managed = is_managed_placed_image_stamp(dict);
    let rotate = read_optional(document, dict, b"Rotate", Object::as_i64)?;
    let measured_pdf_angle = -image_in_rect.b.atan2(image_in_rect.a).to_degrees();
    if !measured_pdf_angle.is_finite() {
        return Err("Stamp rotation is not finite".to_string());
    }
    let measured = (page_rotation as f64 + measured_pdf_angle).rem_euclid(360.0);
    let rotation = if managed {
        if rotate.is_some_and(|rotation| rotation != 0) {
            return Err("Managed stamp has an unsupported external rotation override".to_string());
        }
        if let Some(authored) = read_optional_annotation_text(document, dict, b"EVBImageRotation")?
        {
            let authored = authored
                .parse::<f64>()
                .map_err(|_| "Managed stamp rotation metadata is invalid".to_string())?;
            if !authored.is_finite() {
                return Err("Managed stamp rotation metadata is not finite".to_string());
            }
            let authored = authored.rem_euclid(360.0);
            let difference = (authored - measured + 180.0).rem_euclid(360.0) - 180.0;
            let angle_tol = 0.0001_f64.max((2e-6 / width.min(height)).to_degrees());
            if difference.abs() > angle_tol {
                return Err(
                    "Managed stamp rotation metadata differs from its appearance".to_string(),
                );
            }
            authored
        } else {
            measured
        }
    } else {
        let quarter_turn = (measured / 90.0).round() * 90.0;
        if (measured - quarter_turn).abs() > 0.001 {
            return Err("Foreign stamp rotation is not representable by the editor".to_string());
        }
        let quarter_turn = quarter_turn.rem_euclid(360.0);
        if let Some(rotate) = rotate {
            if rotate.rem_euclid(90) != 0 {
                return Err("Foreign stamp rotation is not representable by the editor".to_string());
            }
            let rotate_degrees = (rotate as f64).rem_euclid(360.0);
            let difference = (rotate_degrees - quarter_turn + 180.0).rem_euclid(360.0) - 180.0;
            if difference.abs() > 0.001 {
                return Err(
                    "Foreign stamp rotation metadata differs from its appearance".to_string(),
                );
            }
        }
        quarter_turn
    };

    let (unrotated_width, unrotated_height) =
        if matches!(normalize_page_rotation(page_rotation), 90 | 270) {
            (height, width)
        } else {
            (width, height)
        };
    let center_x = (painted_rect.x1 + painted_rect.x2) / 2.0;
    let center_y = (painted_rect.y1 + painted_rect.y2) / 2.0;
    let marker_rect = pdf_rect_to_marker_rect_unbounded(
        PdfRect {
            x1: center_x - unrotated_width / 2.0,
            y1: center_y - unrotated_height / 2.0,
            x2: center_x + unrotated_width / 2.0,
            y2: center_y + unrotated_height / 2.0,
        },
        page_view,
        page_rotation,
    )
    .map_err(|error| error.to_string())?;
    let probe = placed_image_geometry_probe(&PlacedImageGeometryUpdate {
        author: None,
        page_index: 0,
        source_image: None,
        stable_key: None,
        annotation_id: None,
        x: marker_rect.left,
        y: marker_rect.top,
        width: marker_rect.width,
        height: marker_rect.height,
        rotation_degrees: Some(rotation),
    });
    let geometry = placed_image_geometry(&probe, page_view, page_rotation)
        .map_err(|error| error.to_string())?;
    validate_rect_approximately(painted_rect, geometry.rect, "Stamp painted rectangle")
        .map_err(|error| error.to_string())?;

    let radians = geometry.rotation_degrees.to_radians();
    let canonical_in_rect = crate::split_pages::PdfMatrix::from_values([
        geometry.width * radians.cos(),
        geometry.width * radians.sin(),
        -geometry.height * radians.sin(),
        geometry.height * radians.cos(),
        geometry.image_x,
        geometry.image_y,
    ]);
    let corner_tol = rect_width.max(rect_height).max(1.0) * 1e-4 + 0.01;
    for (u, v) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
        let (ax, ay) = image_in_rect.transform(u, v);
        let (ex, ey) = canonical_in_rect.transform(u, v);
        if (ax - ex).abs() > corner_tol || (ay - ey).abs() > corner_tol {
            return Err("Stamp appearance transform differs from canonical placement".to_string());
        }
    }

    Ok(ValidatedStampImageGraph {
        appearance_id: discovered.appearance_id(),
        image_id: discovered.image_id,
        image_stream: discovered.image_stream,
        marker_rect,
        rotation,
    })
}

fn stamp_image_reference(
    document: &impl PdfObjectSource,
    object_id: ObjectId,
    stream: &Stream,
) -> std::result::Result<PdfAnnotationParseStampImage, String> {
    let (byte_length, sha256) =
        placed_raster_source_identity(document, stream).map_err(|error| error.to_string())?;
    Ok(PdfAnnotationParseStampImage {
        object_number: u64::from(object_id.0),
        generation_number: u64::from(object_id.1),
        byte_length,
        sha256,
    })
}

fn annotation_is_hidden(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> std::result::Result<bool, String> {
    Ok(read_optional(document, dict, b"F", Object::as_i64)?.unwrap_or(0) & (2 | 32) != 0)
}

pub(crate) fn annotation_is_locked(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> std::result::Result<bool, String> {
    let flags = read_optional(document, dict, b"F", Object::as_i64)?.unwrap_or(0);
    if flags < 0 {
        return Err("Annotation /F flags must be non-negative".to_string());
    }
    Ok(flags & (64 | 128 | 512) != 0)
}

pub(crate) fn annotation_is_restricted(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> std::result::Result<bool, String> {
    Ok(
        read_optional(document, dict, b"F", Object::as_i64)?.unwrap_or(0)
            & (2 | 32 | 64 | 128 | 512)
            != 0,
    )
}

/// Delegate shapes to the embedded shape index parser so the two read paths
/// cannot drift. A shape the app cannot represent returns a reason string and
/// is reported as foreign by the caller.
#[allow(clippy::too_many_arguments)]
fn parse_shape_entry(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    object_id: ObjectId,
    page_index: u64,
    page_view: PdfRect,
    page_rotation: i64,
    subtype: &str,
    name: &str,
) -> std::result::Result<PdfAnnotationParseShape, String> {
    if annotation_is_restricted(document, dict)? {
        return Err("Shape has visibility or edit restrictions".to_string());
    }
    let entry = parse_shape_index_entry(
        document,
        dict,
        page_index,
        object_id,
        subtype,
        page_view,
        page_rotation,
    )?;
    if matches!(subtype, "Line" | "PolyLine")
        && [
            entry.line_start_style.as_deref(),
            entry.line_end_style.as_deref(),
        ]
        .contains(&Some("closedArrow"))
    {
        let color = dict.get(b"C").ok().and_then(|v| document.resolved(v).ok());
        let interior = dict.get(b"IC").ok().and_then(|v| document.resolved(v).ok());
        if read_annotation_color(document, dict).is_none() || color != interior {
            return Err(
                "Closed arrow interior color is not representable by the editor".to_string(),
            );
        }
    }
    let convert_points = |points: Option<&[EmbeddedShapeIndexPoint]>| {
        points.map(|points| {
            points
                .iter()
                .map(|point| PdfAnnotationParseShapePoint {
                    x: point.x,
                    y: point.y,
                })
                .collect()
        })
    };
    let (created_at, modified_at, zoneless_dates) = read_annotation_dates(document, dict);
    Ok(PdfAnnotationParseShape {
        replies: Vec::new(),
        page_index,
        object_number: u64::from(object_id.0),
        generation_number: u64::from(object_id.1),
        name: name.to_string(),
        author: read_optional_annotation_author(document, dict)?,
        created_at,
        modified_at,
        zoneless_dates,
        stable_key: entry.stable_key,
        pdf_subtype: entry.pdf_subtype,
        shape_type: entry.shape_type,
        x: entry.x,
        y: entry.y,
        width: entry.width,
        height: entry.height,
        x2: entry.x2,
        y2: entry.y2,
        color: entry.color,
        fill_color: entry.fill_color,
        opacity: entry.opacity,
        stroke_width: entry.stroke_width,
        points: convert_points(entry.points.as_deref()),
        strokes: entry.strokes.as_deref().map(|strokes| {
            strokes
                .iter()
                .map(|stroke| convert_points(Some(stroke.as_slice())).unwrap_or_default())
                .collect()
        }),
        line_start_style: entry.line_start_style,
        line_end_style: entry.line_end_style,
    })
}

pub(crate) fn parsed_annotation_subtype(subtype: &str) -> &'static str {
    match subtype.to_ascii_lowercase().as_str() {
        "text" => "Text",
        "freetext" => "FreeText",
        "highlight" => "Highlight",
        "underline" => "Underline",
        "strikeout" => "StrikeOut",
        "squiggly" => "Squiggly",
        "stamp" => "Stamp",
        "square" => "Square",
        "circle" => "Circle",
        "line" => "Line",
        "polyline" => "PolyLine",
        "polygon" => "Polygon",
        "ink" => "Ink",
        _ => "",
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_replies(
    document: &impl PdfObjectSource,
    parent_canonical_id: ObjectId,
    relationship_index: &ParsedRelationshipIndex,
    reply_refs: &mut BTreeMap<ObjectId, u64>,
    reply_canonical_ids: &mut Vec<ObjectId>,
    unreadable_replies: &mut Vec<(ObjectId, u64, String)>,
    has_locked_reply: &mut bool,
    unreadable_pages: &mut BTreeSet<u64>,
) -> Result<std::result::Result<Vec<PdfAnnotationParseReply>, String>> {
    let mut replies = Vec::new();
    let mut seen_canonical = HashSet::new();
    let mut pending = VecDeque::from(
        relationship_index
            .reply_children
            .get(&parent_canonical_id)
            .cloned()
            .unwrap_or_default(),
    );
    while let Some((reply_id, canonical_reply_id, page_index)) = pending.pop_front() {
        if relationship_index
            .group_primaries
            .contains(&canonical_reply_id)
        {
            // A reply that anchors an annotation group stays unvisited so the
            // post-root pass emits it and its group as read-only foreign.
            continue;
        }
        if !seen_canonical.insert(canonical_reply_id) {
            continue;
        }
        let Ok(dict) = document.dictionary(reply_id) else {
            unreadable_pages.insert(page_index);
            continue;
        };
        reply_refs.insert(reply_id, page_index);
        reply_canonical_ids.push(canonical_reply_id);
        if reply_refs.len() > MAX_ANNOTATION_REPLIES {
            return Ok(Err(
                "Annotation reply chain exceeds the admission ceiling".to_string()
            ));
        }
        let locked = annotation_is_locked(document, dict);
        if !matches!(locked, Ok(false)) {
            *has_locked_reply = true;
        }
        let reply: std::result::Result<_, String> = (|| {
            let _ = locked?;
            Ok(PdfAnnotationParseReply {
                object_number: u64::from(reply_id.0),
                generation_number: u64::from(reply_id.1),
                contents: read_optional_annotation_text(document, dict, b"Contents")?
                    .unwrap_or_default(),
                state: read_optional_annotation_text(document, dict, b"State")?,
                state_model: read_optional_annotation_text(document, dict, b"StateModel")?,
                author: read_optional_annotation_author(document, dict)?,
                created_at: read_annotation_date(document, dict, b"CreationDate"),
                modified_at: read_annotation_date(document, dict, b"M"),
            })
        })();
        match reply {
            Ok(reply) => replies.push(reply),
            Err(reason) => {
                unreadable_replies.push((reply_id, page_index, reason));
            }
        }
        if let Some(children) = relationship_index.reply_children.get(&canonical_reply_id) {
            pending.extend(children.iter().copied());
        }
    }
    Ok(Ok(replies))
}

/// Follows indirect-to-indirect references to the final stored object ID.
/// Returns `None` for object 0, dangling references, resolved `null`, or cycles.
pub(crate) fn canonical_indirect_id(
    document: &impl PdfObjectSource,
    mut object_id: ObjectId,
) -> Option<ObjectId> {
    if object_id.0 == 0 {
        return None;
    }
    for _ in 0..PDF_REFERENCE_LIMIT {
        match document.stored_object(object_id)? {
            Object::Null => return None,
            Object::Reference(next_id) => {
                if next_id.0 == 0 {
                    return None;
                }
                object_id = *next_id;
            }
            _ => return Some(object_id),
        }
    }
    None
}

fn resolve_optional_with_source_errors<'a>(
    document: &'a impl PdfObjectSource,
    dict: &'a Dictionary,
    key: &[u8],
) -> Result<Option<&'a Object>> {
    let Some(object) = dict.get(key).ok() else {
        return Ok(None);
    };
    match document.resolved(object) {
        Ok(Object::Null) => Ok(None),
        Ok(resolved) => Ok(Some(resolved)),
        Err(error) if is_dangling_reference(document, object, error.as_ref()) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Classifies an annotation's `/IRT` + `/RT` relationship using the WS-03
/// optional-reference policy: absent, `null`, or dangling `/IRT` returns
/// `Ok(None)`; source read errors on `/IRT` propagate as `Err`; non-null `/IRT`
/// resolves `/RT` (absent/null/dangling -> `/R`, `/Group` -> `Group`,
/// anything else -> `Unsupported`).
pub(crate) fn classify_annotation_relationship(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> Result<Option<AnnotationRelationship>> {
    let Some(resolved_irt) = resolve_optional_with_source_errors(document, dict, b"IRT")? else {
        return Ok(None);
    };
    let raw_irt = dict
        .get(b"IRT")
        .expect("resolved /IRT must exist in dictionary");
    let Ok(raw_parent_id) = raw_irt.as_reference() else {
        return Ok(Some(AnnotationRelationship::Unsupported {
            parent: None,
            reason: "/IRT must be an indirect reference".to_string(),
        }));
    };
    let Some(parent_id) = canonical_indirect_id(document, raw_parent_id) else {
        return Ok(Some(AnnotationRelationship::Unsupported {
            parent: None,
            reason: "/IRT reference could not be resolved".to_string(),
        }));
    };
    if resolved_irt.as_dict().is_err() {
        return Ok(Some(AnnotationRelationship::Unsupported {
            parent: None,
            reason: "/IRT must reference an annotation dictionary".to_string(),
        }));
    }
    match resolve_optional_with_source_errors(document, dict, b"RT") {
        Ok(None) => Ok(Some(AnnotationRelationship::Reply(parent_id))),
        Ok(Some(resolved_rt)) => match resolved_rt.as_name() {
            Ok(b"R") => Ok(Some(AnnotationRelationship::Reply(parent_id))),
            Ok(b"Group") => Ok(Some(AnnotationRelationship::Group(parent_id))),
            Ok(other) => Ok(Some(AnnotationRelationship::Unsupported {
                parent: Some(parent_id),
                reason: format!(
                    "Unsupported annotation relationship /RT /{}",
                    String::from_utf8_lossy(other)
                ),
            })),
            Err(error) => Ok(Some(AnnotationRelationship::Unsupported {
                parent: Some(parent_id),
                reason: format!("/RT: {error}"),
            })),
        },
        Err(error)
            if error.downcast_ref::<NativeError>().is_some()
                || error.downcast_ref::<std::io::Error>().is_some() =>
        {
            Err(error)
        }
        Err(error) => Ok(Some(AnnotationRelationship::Unsupported {
            parent: Some(parent_id),
            reason: format!("/RT: {error}"),
        })),
    }
}

pub(crate) fn annotation_subtype_name(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> String {
    dict.get(b"Subtype")
        .ok()
        .and_then(|object| document.resolved(object).ok())
        .and_then(|object| object.as_name().ok())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .unwrap_or_default()
}

pub(crate) fn read_annotation_rect_object(
    document: &impl PdfObjectSource,
    object: &Object,
) -> std::result::Result<PdfRect, String> {
    let resolved = document
        .resolved(object)
        .map_err(|error| error.to_string())?;
    let values = resolved.as_array().map_err(|error| error.to_string())?;
    if values.len() != 4 {
        return Err("PDF rectangle must contain 4 values".to_string());
    }
    let mut coords = [0.0f64; 4];
    for (slot, value) in coords.iter_mut().zip(values.iter()) {
        let resolved = document
            .resolved(value)
            .map_err(|error| error.to_string())?;
        *slot = object_to_f64(resolved).map_err(|error| error.to_string())?;
    }
    let rect = PdfRect {
        x1: coords[0].min(coords[2]),
        y1: coords[1].min(coords[3]),
        x2: coords[0].max(coords[2]),
        y2: coords[1].max(coords[3]),
    };
    let width = rect.width();
    let height = rect.height();
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err("Invalid /Rect".to_string());
    }
    Ok(rect)
}

pub(crate) fn read_annotation_rect(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> std::result::Result<PdfRect, String> {
    let object = dict.get(b"Rect").map_err(|_| "Missing /Rect".to_string())?;
    read_annotation_rect_object(document, object)
}

fn is_dangling_reference(
    document: &impl PdfObjectSource,
    object: &Object,
    error: &(dyn std::error::Error + 'static),
) -> bool {
    if error.downcast_ref::<NativeError>().is_some()
        || error.downcast_ref::<std::io::Error>().is_some()
    {
        return false;
    }
    let mut current = object;
    for _ in 0..PDF_REFERENCE_LIMIT {
        let Ok(object_id) = current.as_reference() else {
            return false;
        };
        let Some(next) = document.stored_object(object_id) else {
            return error.to_string()
                == format!("Object {}R{} was not found", object_id.0, object_id.1);
        };
        current = next;
    }
    false
}

pub(crate) fn resolve_optional<'a>(
    document: &'a impl PdfObjectSource,
    dict: &'a Dictionary,
    key: &[u8],
) -> std::result::Result<Option<&'a Object>, String> {
    let Some(object) = dict.get(key).ok() else {
        return Ok(None);
    };
    match document.resolved(object) {
        Ok(Object::Null) => Ok(None),
        Ok(resolved) => Ok(Some(resolved)),
        Err(error) if is_dangling_reference(document, object, error.as_ref()) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) fn read_optional_annotation_text(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    key: &[u8],
) -> std::result::Result<Option<String>, String> {
    let Some(resolved) = resolve_optional(document, dict, key)? else {
        return Ok(None);
    };
    if resolved.as_str().is_err() {
        return Err(format!(
            "/{} must be a PDF string",
            String::from_utf8_lossy(key)
        ));
    }
    Ok(pdf_string_to_text(resolved).map(|value| {
        let trimmed = value.trim_matches('\0');
        if trimmed.is_empty() {
            String::new()
        } else {
            trimmed.to_string()
        }
    }))
}

pub(crate) fn read_optional_annotation_author(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> std::result::Result<Option<String>, String> {
    Ok(read_optional_annotation_text(document, dict, b"T")?.filter(|value| !value.is_empty()))
}

/// An optional entry read by `read`, such as `Object::as_i64`.
/// Absent keys, resolved `Null` values, and references to missing objects
/// return `Ok(None)`; wrong non-null types and dereference/read errors fail.
pub(crate) fn read_optional<T>(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    key: &[u8],
    read: fn(&Object) -> lopdf::Result<T>,
) -> std::result::Result<Option<T>, String> {
    let Some(resolved) = resolve_optional(document, dict, key)? else {
        return Ok(None);
    };
    let key = String::from_utf8_lossy(key);
    read(resolved)
        .map(Some)
        .map_err(|error| format!("/{key}: {error}"))
}

pub(crate) fn read_annotation_date(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    key: &[u8],
) -> Option<i64> {
    read_date(document, dict, key).map(|(timestamp, _)| timestamp)
}

fn read_date(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    key: &[u8],
) -> Option<(i64, bool)> {
    dict.get(key)
        .ok()
        .and_then(|object| document.resolved(object).ok())
        .and_then(pdf_string_to_text)
        .and_then(|value| parse_pdf_date(&value))
}

pub(crate) fn read_annotation_dates(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> (Option<i64>, Option<i64>, Vec<DateField>) {
    let mut zoneless = Vec::new();
    let mut date = |key: &[u8], field| {
        let (timestamp, zoned) = read_date(document, dict, key)?;
        if !zoned {
            zoneless.push(field);
        }
        Some(timestamp)
    };
    let created = date(b"CreationDate", DateField::CreatedAt);
    let modified = date(b"M", DateField::ModifiedAt);
    (created, modified, zoneless)
}

pub(crate) fn read_annotation_color(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> Option<String> {
    let object = dict.get(b"C").ok()?;
    let values = document.resolved(object).ok()?.as_array().ok()?;
    if !matches!(values.len(), 1 | 3 | 4) {
        return None;
    }
    let mut components = Vec::with_capacity(values.len());
    for value in values {
        let resolved = document.resolved(value).ok()?;
        let number = object_to_f64(resolved).ok()?;
        if !number.is_finite() {
            return None;
        }
        components.push(number);
    }
    Some(pdf_color_to_hex(Some(&components), "#000000"))
}

/// The page-independent part of the legacy FreeText note-marker test: a
/// FreeText annotation with a popup and an empty normal appearance. Only a
/// candidate needs its page to finish the test. An appearance the structural
/// reader left unread is unknown, not empty, so a file above the eager-load
/// ceiling gets the same answer as an eagerly loaded one.
pub(crate) fn is_free_text_note_marker_candidate(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
) -> bool {
    annotation_subtype_name(document, dict).eq_ignore_ascii_case("FreeText")
        && annotation_related_ref(dict, b"Popup").is_some()
        && dict
            .get(b"AP")
            .ok()
            .and_then(|object| document.resolved(object).ok())
            .and_then(|object| object.as_dict().ok())
            .and_then(|appearance| appearance.get(b"N").ok())
            .and_then(|object| document.resolved(object).ok())
            .and_then(|object| object.as_stream().ok())
            .is_some_and(|appearance| {
                appearance.content.is_empty() && !is_unread_base_stream(document, appearance)
            })
}

/// Return true only for the legacy FreeText note representation. The parser
/// and the later marker-rewrite writer share this predicate so the 0.02
/// normalized page-side threshold (plus floating-point rounding tolerance)
/// cannot drift between read and edit paths.
pub(crate) fn is_free_text_note_marker(
    document: &impl PdfObjectSource,
    dict: &Dictionary,
    page_view: PdfRect,
    page_rotation: i64,
) -> bool {
    if !is_free_text_note_marker_candidate(document, dict) {
        return false;
    }
    let Ok(rect) = read_annotation_rect(document, dict) else {
        return false;
    };
    let Ok(marker_rect) = pdf_rect_to_note_marker_rect(rect, page_view, page_rotation) else {
        return false;
    };
    let marker_limit = MARKER_RECT_THRESHOLD + MARKER_RECT_EPSILON;
    marker_rect.width <= marker_limit && marker_rect.height <= marker_limit
}

fn truncate_reason(reason: &str) -> String {
    const MAX_REASON_BYTES: usize = 256;
    if reason.len() <= MAX_REASON_BYTES {
        return reason.to_string();
    }
    reason
        .char_indices()
        .take_while(|(index, _)| *index < MAX_REASON_BYTES)
        .map(|(_, character)| character)
        .collect()
}

struct AnnotationParseChunk {
    bytes: Vec<u8>,
    entry_count: usize,
}

impl AnnotationParseChunk {
    fn new(index: u64) -> Self {
        Self {
            bytes: format!("{{\"chunkIndex\":{index},\"entries\":[").into_bytes(),
            entry_count: 0,
        }
    }

    fn try_push(&mut self, entry: &[u8], chunk_limit: usize) -> bool {
        let separator_bytes = usize::from(self.entry_count > 0);
        let Some(candidate_len) = self
            .bytes
            .len()
            .checked_add(separator_bytes)
            .and_then(|length| length.checked_add(entry.len()))
            .and_then(|length| length.checked_add(3))
        else {
            return false;
        };
        if candidate_len > chunk_limit {
            return false;
        }
        if separator_bytes != 0 {
            self.bytes.push(b',');
        }
        self.bytes.extend_from_slice(entry);
        self.entry_count += 1;
        true
    }

    fn finish(mut self) -> Vec<u8> {
        self.bytes.extend_from_slice(b"]}\n");
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object, Stream};

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct AnnotationParseProtocolFixture {
        format: String,
        schema_version: u64,
        page_count: u64,
        chunk_bytes: usize,
        chunk_index: u64,
        entries: Vec<PdfAnnotationParseEntry>,
    }

    fn text(value: &str) -> Object {
        Object::String(encode_pdf_text_string(value), StringFormat::Hexadecimal)
    }

    fn rect(left: f64, bottom: f64, right: f64, top: f64) -> Object {
        Object::Array(vec![
            number_object(left),
            number_object(bottom),
            number_object(right),
            number_object(top),
        ])
    }

    fn test_document() -> Document {
        let (mut document, page_id) = single_page_writer_document();
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("MediaBox", rect(0.0, 0.0, 200.0, 100.0));
        let mut annots = Vec::new();

        let note_id = document.new_object_id();
        let popup_id = document.new_object_id();
        document.set_object(
            note_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => rect(10.0, 20.0, 30.0, 40.0),
                "NM" => text("note-name"),
                "Contents" => text("note contents"),
                "T" => text("Author"),
                "CreationDate" => Object::string_literal("D:20260830120000Z"),
                "M" => Object::string_literal("D:20260830120100Z"),
                "C" => vec![1.into(), 0.into(), 0.into()],
                "Open" => true,
                "Popup" => popup_id,
                "P" => page_id,
            },
        );
        document.set_object(
            popup_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "Popup",
                "Parent" => note_id,
                "Rect" => rect(10.0, 20.0, 30.0, 40.0),
                "P" => page_id,
            },
        );
        let reply_id = document.new_object_id();
        document.set_object(
            reply_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => rect(10.0, 20.0, 30.0, 40.0),
                "IRT" => note_id,
                "Contents" => text("note reply"),
                "T" => text("Reply Author"),
                "M" => Object::string_literal("D:20260830120200Z"),
                "P" => page_id,
            },
        );
        annots.extend([
            Object::Reference(note_id),
            Object::Reference(popup_id),
            Object::Reference(reply_id),
        ]);

        let second_note_id = document.new_object_id();
        let second_popup_id = document.new_object_id();
        document.set_object(
            second_note_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => rect(40.0, 20.0, 60.0, 40.0),
                "NM" => text("note-name-two"),
                "Contents" => text("second note contents"),
                "T" => text("Second Author"),
                "Open" => false,
                "Popup" => second_popup_id,
                "P" => page_id,
            },
        );
        document.set_object(
            second_popup_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "Popup",
                "Parent" => second_note_id,
                "Rect" => rect(40.0, 20.0, 60.0, 40.0),
                "P" => page_id,
            },
        );
        annots.extend([
            Object::Reference(second_note_id),
            Object::Reference(second_popup_id),
        ]);

        let marker_id = document.new_object_id();
        let marker_popup_id = document.new_object_id();
        let blank_ap_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => rect(0.0, 0.0, 0.0, 0.0),
            },
            Vec::new(),
        ));
        document.set_object(
            marker_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "FreeText",
                "Rect" => rect(0.0, 99.99, 0.01, 100.0),
                "NM" => text("marker-name"),
                "Contents" => text("legacy note"),
                "Popup" => marker_popup_id,
                "AP" => dictionary! {"N" => blank_ap_id},
                "P" => page_id,
            },
        );
        document.set_object(
            marker_popup_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "Popup",
                "Parent" => marker_id,
                "Rect" => rect(0.0, 99.99, 0.01, 100.0),
                "P" => page_id,
            },
        );
        annots.extend([
            Object::Reference(marker_id),
            Object::Reference(marker_popup_id),
        ]);

        for (name, text_value, rect_value) in [
            ("text-box-one", "first box", rect(10.0, 10.0, 90.0, 30.0)),
            ("text-box-two", "second box", rect(100.0, 50.0, 190.0, 70.0)),
        ] {
            let text_box_id = document.new_object_id();
            document.set_object(
                text_box_id,
                dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "FreeText",
                    "Rect" => rect_value,
                    "NM" => text(name),
                    "Contents" => text(text_value),
                    "DA" => Object::string_literal("/Helv 12 Tf 0 0 1 rg"),
                    "P" => page_id,
                },
            );
            annots.push(Object::Reference(text_box_id));
        }

        let link_id = document.new_object_id();
        document.set_object(
            link_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "Link",
                "Rect" => rect(1.0, 1.0, 2.0, 2.0),
                "P" => page_id,
            },
        );
        let widget_id = document.new_object_id();
        document.set_object(
            widget_id,
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "Widget",
                "Rect" => rect(3.0, 3.0, 4.0, 4.0),
                "P" => page_id,
            },
        );
        annots.extend([Object::Reference(link_id), Object::Reference(widget_id)]);

        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", Object::Array(annots));
        document
    }

    #[test]
    fn parses_text_boxes_notes_and_foreign_annotations() {
        let document = test_document();
        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        assert_eq!(entries.len(), 6);
        assert_eq!(
            entries
                .iter()
                .filter(|entry| matches!(entry, PdfAnnotationParseEntry::Note(_)))
                .count(),
            3
        );
        assert_eq!(
            entries
                .iter()
                .filter(|entry| matches!(entry, PdfAnnotationParseEntry::TextBox(_)))
                .count(),
            2
        );
        assert_eq!(
            entries
                .iter()
                .filter(|entry| matches!(entry, PdfAnnotationParseEntry::Foreign(_)))
                .count(),
            1
        );
        let text_box = entries
            .iter()
            .find_map(|entry| match entry {
                PdfAnnotationParseEntry::TextBox(value) if value.name == "text-box-one" => {
                    Some(value)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(text_box.text, "first box");
        assert_eq!(text_box.author, None);
        assert_eq!(text_box.created_at, None);
        assert_eq!(text_box.rect.left, 0.05);
        assert_eq!(text_box.rect.top, 0.7);
        assert_eq!(text_box.color, "#0000ff");
        let marker = entries
            .iter()
            .find_map(|entry| match entry {
                PdfAnnotationParseEntry::Note(value) if value.name == "marker-name" => Some(value),
                _ => None,
            })
            .unwrap();
        assert_eq!(marker.contents, "legacy note");
        let first_note = entries
            .iter()
            .find_map(|entry| match entry {
                PdfAnnotationParseEntry::Note(value) if value.name == "note-name" => Some(value),
                _ => None,
            })
            .unwrap();
        assert_eq!(first_note.author.as_deref(), Some("Author"));
        assert_eq!(first_note.created_at, Some(1_788_091_200_000));
        assert_eq!(first_note.modified_at, Some(1_788_091_260_000));
        assert_eq!(first_note.replies.len(), 1);
        assert_eq!(first_note.replies[0].contents, "note reply");
    }

    #[test]
    fn a_date_without_a_time_zone_is_named() {
        // 14:00 on 15 June 2026, as UTC.
        let clock = 1_781_532_000_000;
        let hour = 3_600_000;
        for (written, timestamp, zoned) in [
            ("D:20260615140000", clock, false),
            ("D:202606151400", clock, false),
            ("D:20260615140000Z", clock, true),
            ("D:20260615140000+04'00'", clock - 4 * hour, true),
            ("D:20260615140000+04'", clock - 4 * hour, true),
            ("D:20260615140000-04", clock + 4 * hour, true),
        ] {
            assert_eq!(
                parse_pdf_date(written),
                Some((timestamp, zoned)),
                "{written}"
            );
            let mut document = test_document();
            let note = document
                .objects
                .values_mut()
                .filter_map(|object| object.as_dict_mut().ok())
                .find(|dict| read_annotation_name(dict).as_deref() == Some("note-name"))
                .unwrap();
            note.set("CreationDate", Object::string_literal(written));
            note.set("M", Object::string_literal("D:20260615140000Z"));
            let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
            let entry = entries
                .iter()
                .map(|entry| serde_json::to_value(entry).unwrap())
                .find(|entry| entry["name"] == "note-name")
                .unwrap();
            assert_eq!(entry["createdAt"], timestamp, "{written}");
            let zoneless = (!zoned).then(|| serde_json::json!(["createdAt"]));
            assert_eq!(entry.get("zonelessDates"), zoneless.as_ref(), "{written}");
        }
    }

    #[test]
    fn skips_all_irt_annotations_from_top_level_results() {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let first_page_id = document.new_object_id();
        let second_page_id = document.new_object_id();
        let parent_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => rect(20.0, 20.0, 40.0, 40.0),
            "NM" => text("parent-on-second-page"),
            "Contents" => text("parent contents"),
        });
        let unlisted_parent_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => rect(5.0, 5.0, 15.0, 15.0),
            "Contents" => text("unlisted parent"),
        });
        let unlisted_parent_reply_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => rect(1.0, 1.0, 10.0, 10.0),
            "IRT" => Object::Reference(unlisted_parent_id),
            "Contents" => text("reply with unlisted parent"),
        });
        let dangling_irt_note_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => rect(31.0, 1.0, 40.0, 10.0),
            "NM" => text("dangling-irt-note"),
            "IRT" => Object::Reference((999_999, 0)),
            "Contents" => text("note with dangling irt"),
        });
        let null_irt_note_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => rect(41.0, 1.0, 50.0, 10.0),
            "NM" => text("null-irt-note"),
            "IRT" => Object::Null,
            "Contents" => text("note with null irt"),
        });
        let cross_page_reply_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => rect(11.0, 1.0, 20.0, 10.0),
            "IRT" => parent_id,
            "Contents" => text("reply to another page"),
        });
        let malformed_reply_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => rect(21.0, 1.0, 30.0, 10.0),
            "IRT" => Object::string_literal("not-an-object-reference"),
            "Contents" => text("reply with malformed parent"),
        });
        document.set_object(
            first_page_id,
            dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => rect(0.0, 0.0, 200.0, 100.0),
                "Annots" => Object::Array(vec![
                    Object::Reference(unlisted_parent_reply_id),
                    Object::Reference(dangling_irt_note_id),
                    Object::Reference(null_irt_note_id),
                    Object::Reference(cross_page_reply_id),
                    Object::Reference(malformed_reply_id),
                ]),
            },
        );
        document.set_object(
            second_page_id,
            dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => rect(0.0, 0.0, 200.0, 100.0),
                "Annots" => Object::Array(vec![Object::Reference(parent_id)]),
            },
        );
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => Object::Array(vec![
                    Object::Reference(first_page_id),
                    Object::Reference(second_page_id),
                ]),
                "Count" => 2,
                "MediaBox" => rect(0.0, 0.0, 200.0, 100.0),
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);

        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        assert_eq!(entries.len(), 5);
        assert!(entries.iter().any(|entry| matches!(
            entry,
            PdfAnnotationParseEntry::Foreign(foreign)
                if foreign.object_number() == Some(u64::from(unlisted_parent_reply_id.0))
        )));
        assert!(entries.iter().any(|entry| matches!(
            entry,
            PdfAnnotationParseEntry::Foreign(foreign)
                if foreign.object_number() == Some(u64::from(malformed_reply_id.0))
        )));
        let parent = entries
            .iter()
            .find_map(|entry| match entry {
                PdfAnnotationParseEntry::Note(note) if note.name == "parent-on-second-page" => {
                    Some(note)
                }
                _ => None,
            })
            .expect("expected the cross-page parent note");
        assert_eq!(parent.contents, "parent contents");
        assert_eq!(parent.replies.len(), 1);
        assert_eq!(parent.replies[0].contents, "reply to another page");
        assert_eq!(
            parent.replies[0].object_number,
            u64::from(cross_page_reply_id.0)
        );
        assert_eq!(
            parent.replies[0].generation_number,
            u64::from(cross_page_reply_id.1)
        );
        // A dangling /IRT is treated as absent by the top-level /IRT filter
        // (matching ISO 32000-1 §7.3.9), so it is not silently dropped; on a
        // raw in-memory Document without SourcePdf normalization, note recovery
        // still demotes the dangling reference to Foreign instead of losing it.
        assert!(entries.iter().any(|entry| matches!(
            entry,
            PdfAnnotationParseEntry::Note(note) if note.name == "dangling-irt-note"
        ) || matches!(
            entry,
            PdfAnnotationParseEntry::Foreign(foreign) if foreign.name == "dangling-irt-note"
        )));
        assert!(entries.iter().any(|entry| matches!(
            entry,
            PdfAnnotationParseEntry::Note(note)
                if note.name == "null-irt-note" && note.contents == "note with null irt"
        )));
        assert!(entries.iter().all(|entry| {
            !matches!(entry, PdfAnnotationParseEntry::Note(note)
                if note.contents.contains("reply"))
        }));
    }

    #[test]
    fn unsupported_annotation_color_array_is_reported_as_absent() {
        let mut document = test_document();
        let page_id = document.get_pages().values().next().copied().unwrap();
        let note_id = get_page_annots(&document, page_id)
            .unwrap()
            .iter()
            .filter_map(|object| object.as_reference().ok())
            .find(|object_id| {
                document
                    .get_dictionary(*object_id)
                    .ok()
                    .and_then(read_annotation_name)
                    .as_deref()
                    == Some("note-name")
            })
            .unwrap();
        document
            .get_dictionary_mut(note_id)
            .unwrap()
            .set("C", Object::Array(vec![0.2.into(), 0.8.into()]));

        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        let note = entries
            .iter()
            .find_map(|entry| match entry {
                PdfAnnotationParseEntry::Note(value) if value.name == "note-name" => Some(value),
                _ => None,
            })
            .unwrap();
        assert_eq!(note.color, None);

        document
            .get_dictionary_mut(note_id)
            .unwrap()
            .set("C", Object::Array(Vec::new()));
        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        let note = entries
            .iter()
            .find_map(|entry| match entry {
                PdfAnnotationParseEntry::Note(value) if value.name == "note-name" => Some(value),
                _ => None,
            })
            .unwrap();
        assert_eq!(note.color, None);
    }

    #[test]
    fn oversized_reply_chain_reports_the_note_as_foreign() {
        let mut document = test_document();
        let page_id = document.get_pages().values().next().copied().unwrap();
        let mut annots = get_page_annots(&document, page_id).unwrap();
        let note_id = annots
            .iter()
            .filter_map(|object| object.as_reference().ok())
            .find(|object_id| {
                document
                    .get_dictionary(*object_id)
                    .ok()
                    .and_then(read_annotation_name)
                    .as_deref()
                    == Some("note-name")
            })
            .unwrap();

        for _ in 0..MAX_ANNOTATION_REPLIES {
            let reply_id = document.new_object_id();
            document.set_object(
                reply_id,
                dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Text",
                    "Rect" => rect(10.0, 20.0, 30.0, 40.0),
                    "IRT" => note_id,
                    "Contents" => text("oversized reply"),
                    "P" => page_id,
                },
            );
            annots.push(Object::Reference(reply_id));
        }
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", Object::Array(annots));

        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        // When a parent fails the reply cap and becomes foreign, its unrepresented
        // replies remain eligible for the post-root foreign pass instead of vanishing.
        assert_eq!(entries.len(), 6 + MAX_ANNOTATION_REPLIES + 1);
        let note = entries
            .iter()
            .find(|entry| match entry {
                PdfAnnotationParseEntry::Foreign(value) => value.name == "note-name",
                _ => false,
            })
            .expect("the oversized note should be reported as foreign");
        let PdfAnnotationParseEntry::Foreign(note) = note else {
            unreachable!("the entry was selected by its foreign name");
        };
        assert!(note
            .reason
            .contains("reply chain exceeds the admission ceiling"));
    }

    #[test]
    fn duplicate_and_missing_names_get_distinct_deterministic_ids() {
        let mut document = test_document();
        let page_id = document.get_pages().values().next().copied().unwrap();
        let mut annots = get_page_annots(&document, page_id).unwrap();
        let source_id = annots
            .iter()
            .filter_map(|object| object.as_reference().ok())
            .find(|object_id| {
                document
                    .get_dictionary(*object_id)
                    .ok()
                    .and_then(read_annotation_name)
                    .as_deref()
                    == Some("text-box-one")
            })
            .unwrap();
        let duplicate_id = document.new_object_id();
        let duplicate = document.get_dictionary(source_id).unwrap().clone();
        document.set_object(duplicate_id, Object::Dictionary(duplicate));
        annots.push(Object::Reference(duplicate_id));
        let missing_id = document.new_object_id();
        let mut missing = document.get_dictionary(source_id).unwrap().clone();
        missing.remove(b"NM");
        document.set_object(missing_id, Object::Dictionary(missing));
        annots.push(Object::Reference(missing_id));
        let page = document.get_dictionary_mut(page_id).unwrap();
        page.set("Annots", Object::Array(annots));

        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        let names = entries
            .iter()
            .filter_map(|entry| match entry {
                PdfAnnotationParseEntry::TextBox(value) => Some(value.name.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(names.contains(&"text-box-one".to_string()));
        assert_eq!(
            names.iter().filter(|name| *name == "text-box-one").count(),
            1
        );
        assert_eq!(names.len(), 4);
        assert_eq!(names.iter().filter(|name| name.len() == 36).count(), 2);
        let entries_again = collect_parsed_annotations(&document, "D:20260831130000Z").unwrap();
        assert_eq!(entries, entries_again);
    }

    #[test]
    fn sidecar_has_bounded_jsonl_header_and_chunks() {
        let document = test_document();
        let bytes =
            serialize_annotation_parse(&document, "D:20260830130000Z", 4 * 1024 * 1024).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        let mut lines = text.lines();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(lines.next().unwrap()).unwrap()["format"],
            ANNOTATION_PARSE_FORMAT
        );
        let chunk = serde_json::from_str::<serde_json::Value>(lines.next().unwrap()).unwrap();
        assert_eq!(chunk["chunkIndex"], 0);
        assert_eq!(chunk["entries"].as_array().unwrap().len(), 6);
        assert!(lines.next().is_none());
    }

    #[test]
    fn marker_requires_popup_and_blank_appearance() {
        let document = test_document();
        let page_id = document.get_pages().values().next().copied().unwrap();
        let marker_id = get_page_annots(&document, page_id)
            .unwrap()
            .iter()
            .filter_map(|object| object.as_reference().ok())
            .find(|object_id| {
                document
                    .get_dictionary(*object_id)
                    .ok()
                    .map(|dict| {
                        is_free_text_note_marker(
                            &document,
                            dict,
                            resolve_page_view(&document, page_id).unwrap(),
                            resolve_page_rotation(&document, page_id).unwrap(),
                        )
                    })
                    .unwrap_or(false)
            })
            .unwrap();
        let page_view = resolve_page_view(&document, page_id).unwrap();
        assert!(is_free_text_note_marker(
            &document,
            document.get_dictionary(marker_id).unwrap(),
            page_view,
            resolve_page_rotation(&document, page_id).unwrap(),
        ));
    }

    #[test]
    fn normalized_rect_inverse_matches_all_page_rotations() {
        let page_view = PdfRect {
            x1: 10.0,
            y1: 20.0,
            x2: 210.0,
            y2: 120.0,
        };
        let expected = MarkerRect {
            left: 0.17,
            top: 0.23,
            width: 0.31,
            height: 0.19,
        };
        for rotation in [0, 90, 180, 270] {
            let pdf_rect = marker_rect_to_pdf_rect(expected, page_view, rotation).unwrap();
            let actual = pdf_rect_to_marker_rect(pdf_rect, page_view, rotation).unwrap();
            assert!((actual.left - expected.left).abs() < 1e-12);
            assert!((actual.top - expected.top).abs() < 1e-12);
            assert!((actual.width - expected.width).abs() < 1e-12);
            assert!((actual.height - expected.height).abs() < 1e-12);
        }
    }

    #[test]
    fn shared_protocol_fixture_round_trips_and_rejects_unknown_fields() {
        let source = include_str!("../../protocol-fixtures/pdf-page-ops-parse-annotations.json");
        let fixture: AnnotationParseProtocolFixture = serde_json::from_str(source).unwrap();
        assert_eq!(fixture.format, ANNOTATION_PARSE_FORMAT);
        assert_eq!(fixture.schema_version, ANNOTATION_PARSE_SCHEMA_VERSION);
        assert_eq!(fixture.page_count, 1);
        assert_eq!(fixture.chunk_bytes, 512 * 1024);
        assert_eq!(fixture.chunk_index, 0);
        assert_eq!(fixture.entries.len(), 6);
        assert!(matches!(
            fixture.entries.first(),
            Some(PdfAnnotationParseEntry::TextBox(_))
        ));
        assert!(matches!(
            fixture.entries.get(1),
            Some(PdfAnnotationParseEntry::Note(_))
        ));
        assert!(matches!(
            fixture.entries.get(2),
            Some(PdfAnnotationParseEntry::Highlight(_))
        ));
        assert!(matches!(
            fixture.entries.get(3),
            Some(PdfAnnotationParseEntry::Stamp(_))
        ));
        assert!(matches!(
            fixture.entries.get(4),
            Some(PdfAnnotationParseEntry::Shape(_))
        ));
        assert!(matches!(
            fixture.entries.get(5),
            Some(PdfAnnotationParseEntry::Foreign(_))
        ));

        let with_unknown = source.replacen("{", r#"{"unknownField":true,"#, 1);
        assert!(serde_json::from_str::<AnnotationParseProtocolFixture>(&with_unknown).is_err());
    }

    fn assert_marker_rect_approx(rect: &MarkerRect, left: f64, top: f64, width: f64, height: f64) {
        assert!(
            (rect.left - left).abs() < 1e-9,
            "left {} != {left}",
            rect.left
        );
        assert!((rect.top - top).abs() < 1e-9, "top {} != {top}", rect.top);
        assert!(
            (rect.width - width).abs() < 1e-9,
            "width {} != {width}",
            rect.width
        );
        assert!(
            (rect.height - height).abs() < 1e-9,
            "height {} != {height}",
            rect.height
        );
    }

    fn single_page_document(annotations: Vec<(Dictionary, bool)>) -> Document {
        let (mut document, page_id) = single_page_writer_document();
        let annots = annotations
            .into_iter()
            .map(|(dict, indirect)| {
                if indirect {
                    Object::Reference(document.add_object(Object::Dictionary(dict)))
                } else {
                    Object::Dictionary(dict)
                }
            })
            .collect::<Vec<_>>();
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", annots);
        document
    }

    fn highlight_dict(subtype: &str, quad_values: &[f64]) -> Dictionary {
        dictionary! {
            "Type" => "Annot",
            "Subtype" => subtype,
            "Rect" => rect(20.0, 20.0, 120.0, 35.0),
            "NM" => text("highlight-one"),
            "QuadPoints" => Object::Array(
                quad_values.iter().copied().map(number_object).collect(),
            ),
            "C" => vec![1.into(), 0.8.into(), 0.0.into()],
            "CA" => number_object(0.5),
            "Contents" => text("marked text"),
        }
    }

    #[test]
    fn parses_highlights_with_unusual_corner_order_and_defaults() {
        // PDF spec order (upper-left, upper-right, lower-left, lower-right),
        // then a rotated file's lower-left-first order. Both quads describe
        // the same rectangle and must parse identically.
        let spec_order = highlight_dict(
            "Highlight",
            &[20.0, 80.0, 120.0, 80.0, 20.0, 70.0, 120.0, 70.0],
        );
        let rotated_order = highlight_dict(
            "Underline",
            &[20.0, 70.0, 120.0, 70.0, 20.0, 80.0, 120.0, 80.0],
        );
        let document = single_page_document(vec![(spec_order, true), (rotated_order, true)]);

        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        assert_eq!(entries.len(), 2);
        let highlight = match &entries[0] {
            PdfAnnotationParseEntry::Highlight(value) => value,
            other => panic!("expected highlight, got {other:?}"),
        };
        assert_eq!(highlight.subtype, "Highlight");
        assert_eq!(highlight.name, "highlight-one");
        assert_eq!(highlight.quad_points.len(), 1);
        assert_marker_rect_approx(&highlight.quad_points[0], 0.1, 0.2, 0.5, 0.1);
        assert_eq!(highlight.color, "#ffcc00");
        assert_eq!(highlight.opacity, 0.5);
        assert_eq!(highlight.contents, "marked text");
        let underline = match &entries[1] {
            PdfAnnotationParseEntry::Highlight(value) => value,
            other => panic!("expected highlight, got {other:?}"),
        };
        assert_eq!(underline.subtype, "Underline");
        assert_eq!(underline.quad_points, highlight.quad_points);

        // A markup annotation without QuadPoints falls back to its rect, and
        // one without a color falls back to the renderer's default paint.
        let mut bare = highlight_dict("Squiggly", &[]);
        bare.remove(b"QuadPoints");
        bare.remove(b"C");
        bare.remove(b"CA");
        let document = single_page_document(vec![(bare, true)]);
        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        let squiggly = match &entries[0] {
            PdfAnnotationParseEntry::Highlight(value) => value,
            other => panic!("expected highlight, got {other:?}"),
        };
        assert_eq!(squiggly.subtype, "Squiggly");
        assert_eq!(squiggly.quad_points.len(), 1);
        assert_marker_rect_approx(&squiggly.quad_points[0], 0.1, 0.65, 0.5, 0.15);
        assert_eq!(squiggly.color, "#ff0000");
        assert_eq!(squiggly.opacity, 1.0);

        // Malformed quad points are foreign, never a lossy highlight.
        let malformed = highlight_dict("Highlight", &[1.0, 2.0, 3.0]);
        let document = single_page_document(vec![(malformed, true)]);
        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        let foreign = match &entries[0] {
            PdfAnnotationParseEntry::Foreign(value) => value,
            other => panic!("expected foreign, got {other:?}"),
        };
        assert!(foreign.reason.contains("quad points are malformed"));
    }

    #[test]
    fn restricted_text_markup_stays_foreign() {
        for subtype in ["Highlight", "Underline", "StrikeOut", "Squiggly"] {
            for flags in [2, 32, 36, 64, 128, 132, 512, 644, 4] {
                let mut mark =
                    highlight_dict(subtype, &[20.0, 80.0, 120.0, 80.0, 20.0, 70.0, 120.0, 70.0]);
                mark.set("F", flags);
                let document = single_page_document(vec![(mark, true)]);
                let entries = collect_parsed_annotations(&document, "").unwrap();
                assert_eq!(entries.len(), 1);
                assert_eq!(
                    matches!(entries[0], PdfAnnotationParseEntry::Foreign(_)),
                    flags != 4,
                    "{subtype} /F {flags}"
                );
            }
        }
    }

    #[test]
    fn parses_a_stamp_with_its_image_reference_and_rotation() {
        let jpeg_bytes = minimal_stamp_jpeg_bytes();
        let (mut document, page_id) = single_page_writer_document();
        let image_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 1,
                "Height" => 1,
                "BitsPerComponent" => 8,
                "ColorSpace" => "DeviceRGB",
                "Filter" => "DCTDecode",
            },
            jpeg_bytes.clone(),
        ));
        let appearance_90 = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => rect(0.0, 0.0, 60.0, 20.0),
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Im5" => image_id },
                },
            },
            b"q\n0 -20 60 0 0 20 cm\n/Im5 Do\nQ\n".to_vec(),
        ));
        let appearance_180 = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => rect(0.0, 0.0, 40.0, 20.0),
                "Matrix" => vec![
                    (-1).into(),
                    0.into(),
                    0.into(),
                    (-1).into(),
                    40.into(),
                    20.into(),
                ],
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Im5" => image_id },
                },
            },
            b"q\n40 0 0 20 0 0 cm\n/Im5 Do\nQ\n".to_vec(),
        ));
        let stamp = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => rect(20.0, 50.0, 80.0, 70.0),
            "NM" => text("stamp-one"),
            "AP" => dictionary! { "N" => appearance_90 },
        };
        let acrobat_stamp = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => rect(20.0, 20.0, 60.0, 40.0),
            "NM" => text("stamp-two"),
            "Rotate" => 180,
            "AP" => dictionary! { "N" => appearance_180 },
        };
        let annots = vec![
            Object::Reference(document.add_object(Object::Dictionary(stamp))),
            Object::Reference(document.add_object(Object::Dictionary(acrobat_stamp))),
        ];
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", annots);

        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        assert_eq!(entries.len(), 2);
        let stamp_entry = match &entries[0] {
            PdfAnnotationParseEntry::Stamp(value) => value,
            other => panic!("expected stamp, got {other:?}"),
        };
        // The appearance matrix rotates by -90 degrees in PDF space, which is
        // +90 in marker space (the writer negates marker-space rotation).
        assert_eq!(stamp_entry.rotation, 90.0);
        // Unrotated 20x60 box centered at (50, 60) on a 200x100 page.
        assert_marker_rect_approx(&stamp_entry.rect, 0.2, 0.1, 0.1, 0.6);
        assert_eq!(stamp_entry.image.object_number, u64::from(image_id.0));
        assert_eq!(stamp_entry.image.generation_number, u64::from(image_id.1));
        assert_eq!(
            stamp_entry.image.byte_length,
            u64::try_from(jpeg_bytes.len()).unwrap()
        );
        assert_eq!(stamp_entry.image.sha256, sha256_hex(&jpeg_bytes));
        let acrobat_entry = match &entries[1] {
            PdfAnnotationParseEntry::Stamp(value) => value,
            other => panic!("expected stamp, got {other:?}"),
        };
        assert_eq!(acrobat_entry.rotation, 180.0);
        assert_marker_rect_approx(&acrobat_entry.rect, 0.1, 0.6, 0.2, 0.2);
    }

    #[test]
    fn reports_unknown_stamp_forms_as_foreign() {
        let (mut document, page_id) = single_page_writer_document();
        let flate_image_id = document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Filter" => "FlateDecode",
            },
            vec![1, 2, 3],
        ));
        let no_image = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => rect(20.0, 50.0, 80.0, 70.0),
            "NM" => text("stamp-no-image"),
        };
        let not_jpeg = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Stamp",
            "Rect" => rect(20.0, 20.0, 60.0, 40.0),
            "NM" => text("stamp-flate"),
            "AP" => dictionary! { "N" => flate_image_id },
        };
        let annots = vec![
            Object::Reference(document.add_object(Object::Dictionary(no_image))),
            Object::Reference(document.add_object(Object::Dictionary(not_jpeg))),
        ];
        document
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", annots);

        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        assert_eq!(entries.len(), 2);
        for entry in &entries {
            let foreign = match entry {
                PdfAnnotationParseEntry::Foreign(value) => value,
                other => panic!("expected foreign, got {other:?}"),
            };
            assert!(foreign.reason.contains("JPEG"), "{}", foreign.reason);
        }
    }

    #[test]
    fn only_visible_shapes_are_available_to_the_eraser() {
        for (enabled, view, visible) in [
            (true, "ON", true),
            (false, "ON", false),
            (true, "OFF", false),
        ] {
            let square = dictionary! {
                "Type" => "Annot", "Subtype" => "Square", "F" => 4,
                "Rect" => rect(20., 20., 120., 60.), "Border" => vec![0.into(), 0.into(), 2.into()],
            };
            let line = dictionary! {
                "Type" => "Annot", "Subtype" => "Line", "F" => 4,
                "Rect" => rect(10., 10., 190., 90.),
                "L" => vec![20.into(), 80.into(), 120.into(), 20.into()],
            };
            let mut doc = single_page_document(vec![(square, true), (line, true)]);
            let page = doc.get_pages()[&1];
            let id = get_page_annots(&doc, page).unwrap()[0]
                .as_reference()
                .unwrap();
            let group = doc.add_object(dictionary! {
                "Type" => "OCG", "Name" => text("Layer"),
                "Usage" => dictionary! {"View" => dictionary! {"ViewState" => view}},
            });
            doc.get_dictionary_mut(id).unwrap().set("OC", group);
            let off = if enabled {
                vec![]
            } else {
                vec![Object::Reference(group)]
            };
            let config = doc.add_object(dictionary! {"BaseState" => "ON", "OFF" => off});
            let props = doc.add_object(dictionary! {
                "OCGs" => vec![Object::Reference(group)], "D" => config
            });
            doc.catalog_mut().unwrap().set("OCProperties", props);
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            let indexed =
                annotation_parse_base(bytes.as_slice(), bytes.len() as u64, None).unwrap();
            let entries = collect_parsed_annotations(&indexed, "").unwrap();
            assert_eq!(entries, collect_parsed_annotations(&doc, "").unwrap());
            assert!(matches!(entries[1], PdfAnnotationParseEntry::Shape(_)));
            assert_eq!(
                matches!(entries[0], PdfAnnotationParseEntry::Shape(_)),
                visible
            );
        }
    }

    #[test]
    fn restricted_shapes_and_two_color_closed_arrows_stay_foreign() {
        for flags in [2, 32, 36, 64, 128, 132, 512, 644, 4] {
            let square = dictionary! {
                "Type" => "Annot", "Subtype" => "Square",
                "Rect" => rect(20.0, 20.0, 120.0, 60.0), "F" => flags,
            };
            let document = single_page_document(vec![(square, true)]);
            let entries = collect_parsed_annotations(&document, "").unwrap();
            assert_eq!(
                matches!(entries[0], PdfAnnotationParseEntry::Foreign(_)),
                flags != 4,
                "/F {flags}"
            );
        }
        for (interior, foreign) in [
            (vec![0.into(), 0.into(), 1.into()], true),
            (vec![1.into(), 0.into(), 0.into()], false),
        ] {
            let line = dictionary! {
                "Type" => "Annot", "Subtype" => "Line",
                "Rect" => rect(10.0, 10.0, 190.0, 90.0),
                "L" => vec![20.into(), 80.into(), 120.into(), 20.into()],
                "C" => vec![1.into(), 0.into(), 0.into()], "IC" => interior,
                "LE" => vec![Object::Name(b"None".to_vec()), Object::Name(b"ClosedArrow".to_vec())],
            };
            let document = single_page_document(vec![(line, true)]);
            let entries = collect_parsed_annotations(&document, "").unwrap();
            assert_eq!(
                matches!(entries[0], PdfAnnotationParseEntry::Foreign(_)),
                foreign
            );
        }
    }

    #[test]
    fn parses_shapes_by_delegating_to_the_shape_index() {
        let square = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => rect(20.0, 20.0, 120.0, 60.0),
            "NM" => text("evb-shape:square"),
            "EVBShapeKey" => Object::string_literal("evb-shape:square"),
            "C" => vec![1.into(), 0.0.into(), 0.0.into()],
            "IC" => vec![0.0.into(), 1.into(), 0.0.into()],
            "CA" => number_object(0.5),
            "Border" => vec![0.into(), 0.into(), 2.into()],
            "T" => text("Shape Author"),
        };
        let line = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Line",
            "Rect" => rect(10.0, 10.0, 190.0, 90.0),
            "NM" => text("evb-shape:line"),
            "L" => vec![20.into(), 80.into(), 120.into(), 20.into()],
            "C" => vec![0.into(), 0.into(), 1.into()],
            "LE" => vec![
                Object::Name(b"OpenArrow".to_vec()),
                Object::Name(b"None".to_vec()),
            ],
        };
        let malformed = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Ink",
            "Rect" => rect(10.0, 10.0, 50.0, 50.0),
            "EVBShapeKey" => Object::string_literal("evb-shape:malformed"),
            "InkList" => Object::Array(vec![Object::Integer(9)]),
        };
        let document = single_page_document(vec![(square, true), (line, true), (malformed, true)]);

        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        assert_eq!(entries.len(), 3);
        let square_entry = match &entries[0] {
            PdfAnnotationParseEntry::Shape(value) => value,
            other => panic!("expected shape, got {other:?}"),
        };
        assert_eq!(square_entry.pdf_subtype, "Square");
        assert_eq!(square_entry.shape_type, "rectangle");
        assert_eq!(square_entry.stable_key.as_deref(), Some("evb-shape:square"));
        assert_eq!(square_entry.color, "#ff0000");
        assert_eq!(square_entry.fill_color.as_deref(), Some("#00ff00"));
        assert_eq!(square_entry.opacity, 0.5);
        assert_eq!(square_entry.stroke_width, 2.0);
        assert_eq!(square_entry.author.as_deref(), Some("Shape Author"));
        let line_entry = match &entries[1] {
            PdfAnnotationParseEntry::Shape(value) => value,
            other => panic!("expected shape, got {other:?}"),
        };
        assert_eq!(line_entry.pdf_subtype, "Line");
        assert_eq!(line_entry.shape_type, "arrow");
        let x2 = line_entry.x2.expect("line x2");
        let y2 = line_entry.y2.expect("line y2");
        assert!((x2 - 0.6).abs() < 1e-9);
        assert!((y2 - 0.8).abs() < 1e-9);
        assert_eq!(line_entry.line_start_style.as_deref(), Some("openArrow"));
        assert_eq!(line_entry.line_end_style.as_deref(), Some("none"));
        let foreign = match &entries[2] {
            PdfAnnotationParseEntry::Foreign(value) => value,
            other => panic!("expected foreign, got {other:?}"),
        };
        assert!(foreign.reason.contains("InkList"), "{}", foreign.reason);
    }

    #[test]
    fn caps_highlight_and_shape_opacity_at_one() {
        let mut highlight = highlight_dict(
            "Highlight",
            &[20.0, 80.0, 120.0, 80.0, 20.0, 70.0, 120.0, 70.0],
        );
        highlight.set("CA", number_object(2.0));
        let square = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => rect(20.0, 20.0, 120.0, 60.0),
            "NM" => text("evb-shape:opacity"),
            "EVBShapeKey" => Object::string_literal("evb-shape:opacity"),
            "CA" => number_object(2.0),
        };
        let document = single_page_document(vec![(highlight, true), (square, true)]);
        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();

        let PdfAnnotationParseEntry::Highlight(highlight) = &entries[0] else {
            panic!("expected highlight, got {:?}", entries[0]);
        };
        assert_eq!(highlight.opacity, 1.0);
        let PdfAnnotationParseEntry::Shape(shape) = &entries[1] else {
            panic!("expected shape, got {:?}", entries[1]);
        };
        assert_eq!(shape.opacity, 1.0);
    }

    #[test]
    fn rejects_text_box_font_size_above_512() {
        let text_box = dictionary! {
            "Type" => "Annot",
            "Subtype" => "FreeText",
            "Rect" => rect(20.0, 20.0, 120.0, 60.0),
            "NM" => text("text-box-too-large"),
            "Contents" => text("too large"),
            "DA" => Object::string_literal("/Helv 512.01 Tf 0 0 0 rg"),
        };
        let document = single_page_document(vec![(text_box, true)]);
        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        let PdfAnnotationParseEntry::Foreign(foreign) = &entries[0] else {
            panic!("expected foreign, got {:?}", entries[0]);
        };
        assert!(foreign.reason.contains("font size"), "{}", foreign.reason);
    }

    #[test]
    fn parses_fixtures_written_by_the_current_app_for_every_new_kind() {
        // Highlight: created through the writer's markup mutation path.
        let (mut document, _) = single_page_writer_document();
        apply_markup_mutations(
            &mut document,
            &MarkupMutation {
                hints: vec![MarkupSubtypeHint {
                    create_only: false,
                    written_name: Default::default(),
                    recovery_data: None,
                    subtype: "Highlight".to_string(),
                    page_index: 0,
                    marker_rect: MarkerRect {
                        left: 0.1,
                        top: 0.2,
                        width: 0.5,
                        height: 0.1,
                    },
                    markup_geometry: None,
                    annotation_id: None,
                    app_annotation_id: None,
                    color: Some("#ffcc00".to_string()),
                    author: None,
                    created_at: None,
                    modified_at: None,
                    contents: Some("app text".to_string()),
                    id: Some("app-highlight".to_string()),
                    page_markup_index: Some(0),
                    source: Some("editor".to_string()),
                    opacity: None,
                }],
            },
            "D:20260830130000Z",
        )
        .unwrap();
        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        let highlight = match &entries[0] {
            PdfAnnotationParseEntry::Highlight(value) => value,
            other => panic!("expected highlight, got {other:?}"),
        };
        assert_eq!(highlight.subtype, "Highlight");
        assert_eq!(highlight.contents, "app text");
        assert_eq!(highlight.quad_points.len(), 1);
        assert!((highlight.quad_points[0].left - 0.1).abs() < 1e-6);
        assert!((highlight.quad_points[0].top - 0.2).abs() < 1e-6);
        assert!((highlight.quad_points[0].width - 0.5).abs() < 1e-6);
        assert!((highlight.quad_points[0].height - 0.1).abs() < 1e-6);
        assert_eq!(highlight.opacity, 1.0);

        // Stamp: created through the placed-image writer path. The writer
        // must also report the new object as an identity binding.
        let (mut document, _) = single_page_writer_document();
        let jpeg_bytes = minimal_stamp_jpeg_bytes();
        let mut stamp_bindings = Vec::new();
        apply_placed_images(
            &mut document,
            &[PlacedImage {
                author: None,
                bytes_base64: None,
                bytes_source_index: None,
                page_index: 0,
                stable_key: Some("stamp-stable".to_string()),
                annotation_id: None,
                x: 0.1,
                y: 0.3,
                width: 0.3,
                height: 0.2,
                rotation_degrees: None,
                mime_type: "image/jpeg".to_string(),
                bytes_path: PathBuf::from("stamp-fixture.jpg"),
                byte_length: jpeg_bytes.len() as u64,
                sha256: sha256_hex(&jpeg_bytes),
                validated_bytes: std::cell::RefCell::new(None),
            }],
            vec![jpeg_bytes.clone()],
            0,
            "D:20260830130000Z",
            &mut Some(&mut stamp_bindings),
        )
        .unwrap();
        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        let stamp = match &entries[0] {
            PdfAnnotationParseEntry::Stamp(value) => value,
            other => panic!("expected stamp, got {other:?}"),
        };
        assert_marker_rect_approx(&stamp.rect, 0.1, 0.3, 0.3, 0.2);
        assert_eq!(stamp.rotation, 0.0);
        assert_eq!(stamp.image.sha256, sha256_hex(&jpeg_bytes));
        assert_eq!(stamp_bindings.len(), 1);
        assert_eq!(stamp_bindings[0].annotation_id, "stamp-stable");

        // Shape: created through the shape writer path, with bindings.
        let (mut document, _) = single_page_writer_document();
        let mut shape_bindings = Vec::new();
        apply_shape_annotations(
            &mut document,
            &ShapesMutation {
                total_pages: 1,
                rewrite_shape_state: false,
                shapes: vec![ShapeAnnotation {
                    author: None,
                    shape_type: "rectangle".to_string(),
                    page_index: 0,
                    x: 0.1,
                    y: 0.2,
                    width: 0.5,
                    height: 0.4,
                    x2: None,
                    y2: None,
                    color: "#ff0000".to_string(),
                    fill_color: None,
                    opacity: 1.0,
                    stroke_width: 2.0,
                    points: Vec::new(),
                    strokes: Vec::new(),
                    annotation_id: None,
                    stable_key: Some("shape-stable".to_string()),
                    pdf_subtype: None,
                    line_start_style: None,
                    line_end_style: None,
                    created_at: None,
                    modified_at: None,
                }],
                deleted_annotation_ids: Vec::new(),
                deleted_stable_keys: Vec::new(),
            },
            "D:20260830130000Z",
            &mut Some(&mut shape_bindings),
        )
        .unwrap();
        let entries = collect_parsed_annotations(&document, "D:20260830130000Z").unwrap();
        let shape = match &entries[0] {
            PdfAnnotationParseEntry::Shape(value) => value,
            other => panic!("expected shape, got {other:?}"),
        };
        assert_eq!(shape.pdf_subtype, "Square");
        assert_eq!(shape.shape_type, "rectangle");
        assert!((shape.x - 0.1).abs() < 1e-6);
        assert!((shape.y - 0.2).abs() < 1e-6);
        assert_eq!(shape_bindings.len(), 1);
        assert_eq!(shape_bindings[0].annotation_id, "shape-stable");
        assert_eq!(
            shape_bindings[0].pdf_ref,
            format!("{} {} R", shape.object_number, shape.generation_number)
        );
    }

    #[test]
    fn restricted_notes_are_read_only_and_restricted_free_text_and_stamps_stay_foreign() {
        let jpeg_bytes = minimal_stamp_jpeg_bytes();
        for flags in [0, 1, 2, 4, 8, 16, 32, 36, 64, 128, 132, 256, 512, 644] {
            let expected_foreign = (flags & (2 | 32 | 64 | 128 | 512)) != 0;

            let note = dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => rect(10.0, 20.0, 30.0, 40.0),
                "NM" => text("restricted-note"),
                "Contents" => text("note"),
                "F" => flags,
            };
            let free_text = dictionary! {
                "Type" => "Annot",
                "Subtype" => "FreeText",
                "Rect" => rect(10.0, 10.0, 90.0, 30.0),
                "NM" => text("restricted-freetext"),
                "Contents" => text("box"),
                "DA" => Object::string_literal("/Helv 12 Tf 0 0 1 rg"),
                "F" => flags,
            };
            let (mut document, page_id) = single_page_writer_document();
            let blank_ap = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => rect(0.0, 0.0, 0.0, 0.0),
                },
                Vec::new(),
            ));
            let marker_id = document.new_object_id();
            let marker_popup_id = document.new_object_id();
            document.set_object(
                marker_id,
                dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "FreeText",
                    "Rect" => rect(0.0, 99.99, 0.01, 100.0),
                    "NM" => text("restricted-marker"),
                    "Contents" => text("legacy"),
                    "Popup" => marker_popup_id,
                    "AP" => dictionary! {"N" => blank_ap},
                    "F" => flags,
                },
            );
            document.set_object(
                marker_popup_id,
                dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Popup",
                    "Parent" => marker_id,
                    "Rect" => rect(0.0, 99.99, 0.01, 100.0),
                },
            );
            let image_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => 1,
                    "Height" => 1,
                    "BitsPerComponent" => 8,
                    "ColorSpace" => "DeviceRGB",
                    "Filter" => "DCTDecode",
                },
                jpeg_bytes.clone(),
            ));
            let appearance_id = document.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => rect(0.0, 0.0, 60.0, 20.0),
                    "Resources" => dictionary! {
                        "XObject" => dictionary! { "Im5" => image_id },
                    },
                },
                b"q\n60 0 0 20 0 0 cm\n/Im5 Do\nQ\n".to_vec(),
            ));
            let stamp = dictionary! {
                "Type" => "Annot",
                "Subtype" => "Stamp",
                "Rect" => rect(20.0, 50.0, 80.0, 70.0),
                "NM" => text("restricted-stamp"),
                "AP" => dictionary! { "N" => appearance_id },
                "F" => flags,
            };
            let annots = vec![
                Object::Reference(document.add_object(Object::Dictionary(note))),
                Object::Reference(marker_id),
                Object::Reference(marker_popup_id),
                Object::Reference(document.add_object(Object::Dictionary(free_text))),
                Object::Reference(document.add_object(Object::Dictionary(stamp))),
            ];
            document
                .get_dictionary_mut(page_id)
                .unwrap()
                .set("Annots", annots);

            let entries = collect_parsed_annotations(&document, "").unwrap();
            assert_eq!(entries.len(), 4, "/F {flags}");
            let hidden = (flags & (2 | 32)) != 0;
            for entry in &entries {
                if let PdfAnnotationParseEntry::Note(note) = entry {
                    assert!(!hidden, "/F {flags}, entry={entry:?}");
                    assert_eq!(note.read_only, expected_foreign, "/F {flags}");
                    assert!(["note", "legacy"].contains(&note.contents.as_str()));
                    continue;
                }
                assert_eq!(
                    matches!(entry, PdfAnnotationParseEntry::Foreign(_)),
                    expected_foreign,
                    "/F {flags}, entry={entry:?}"
                );
            }
            let notes = entries
                .iter()
                .filter(|entry| matches!(entry, PdfAnnotationParseEntry::Note(_)));
            assert_eq!(notes.count(), if hidden { 0 } else { 2 }, "/F {flags}");
        }
    }

    #[test]
    fn the_first_note_of_a_group_is_shown_with_its_answers_and_read_only() {
        let (mut document, page_id) = single_page_writer_document();
        let note = |contents: &str| {
            dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => rect(10.0, 20.0, 30.0, 40.0),
                "Contents" => text(contents),
            }
        };
        let first = document.add_object(Object::Dictionary(note("first")));
        let mut member = note("member");
        member.set("IRT", first);
        member.set("RT", "Group");
        let mut answer = note("answer");
        answer.set("IRT", first);
        let member = document.add_object(Object::Dictionary(member));
        let answer = document.add_object(Object::Dictionary(answer));
        document.get_dictionary_mut(page_id).unwrap().set(
            "Annots",
            vec![first.into(), member.into(), Object::Reference(answer)],
        );

        let entries = collect_parsed_annotations(&document, "").unwrap();
        let notes: Vec<_> = entries
            .iter()
            .filter_map(|entry| match entry {
                PdfAnnotationParseEntry::Note(note) => Some(note),
                _ => None,
            })
            .collect();
        assert_eq!(notes.len(), 1, "{entries:?}");
        assert_eq!(notes[0].contents, "first");
        assert!(notes[0].read_only);
        assert_eq!(notes[0].replies.len(), 1);
        assert_eq!(notes[0].replies[0].contents, "answer");
    }

    #[test]
    fn read_optional_distinguishes_absent_wrong_type_and_read_errors() {
        struct FailingSource {
            document: Document,
            fail_id: ObjectId,
        }

        impl AnnotationSource for FailingSource {
            fn layer_document(&self) -> &Document {
                &self.document
            }
        }

        impl PdfObjectSource for FailingSource {
            fn stored_object(&self, object_id: ObjectId) -> Option<&Object> {
                self.document.stored_object(object_id)
            }

            fn page_ids(&self) -> BTreeMap<u32, ObjectId> {
                self.document.page_ids()
            }

            fn root_id(&self) -> Result<ObjectId> {
                self.document.root_id()
            }

            fn resolved<'a>(&'a self, object: &'a Object) -> Result<&'a Object> {
                if object.as_reference().ok() == Some(self.fail_id) {
                    return Err(domain_error(NativeErrorCode::Io, "injected read error"));
                }
                self.document.resolved(object)
            }
        }

        let (mut document, page_id) = single_page_writer_document();
        let indirect_null = document.add_object(Object::Null);
        let indirect_text = document.add_object(Object::string_literal("Indirect value"));
        let cycle_a = document.new_object_id();
        let cycle_b = document.new_object_id();
        document.set_object(cycle_a, Object::Reference(cycle_b));
        document.set_object(cycle_b, Object::Reference(cycle_a));
        let failing_id = document.add_object(Object::Boolean(true));
        let dict = dictionary! {
            "DirectNull" => Object::Null,
            "IndirectNull" => Object::Reference(indirect_null),
            "Dangling" => Object::Reference((999_999, 0)),
            "IndirectText" => Object::Reference(indirect_text),
            "WrongType" => Object::Integer(7),
            "Cycle" => Object::Reference(cycle_a),
            "Failing" => Object::Reference(failing_id),
        };
        let failing_source = FailingSource {
            document: document.clone(),
            fail_id: failing_id,
        };

        assert_eq!(
            read_optional(&failing_source, &dict, b"Missing", Object::as_bool).unwrap(),
            None
        );
        assert_eq!(
            read_optional(&failing_source, &dict, b"DirectNull", Object::as_bool).unwrap(),
            None
        );
        assert_eq!(
            read_optional(&failing_source, &dict, b"IndirectNull", Object::as_bool).unwrap(),
            None
        );
        assert_eq!(
            read_optional(&failing_source, &dict, b"Dangling", Object::as_bool).unwrap(),
            None
        );
        assert_eq!(
            read_optional_annotation_text(&failing_source, &dict, b"DirectNull").unwrap(),
            None
        );
        assert_eq!(
            read_optional_annotation_text(&failing_source, &dict, b"Dangling").unwrap(),
            None
        );
        assert_eq!(
            read_optional_annotation_text(&failing_source, &dict, b"IndirectText")
                .unwrap()
                .as_deref(),
            Some("Indirect value")
        );
        assert!(read_optional(&failing_source, &dict, b"WrongType", Object::as_bool).is_err());
        assert_eq!(
            read_optional_annotation_text(&failing_source, &dict, b"WrongType").unwrap_err(),
            "/WrongType must be a PDF string"
        );
        assert!(
            read_optional(&failing_source, &dict, b"Cycle", Object::as_bool)
                .unwrap_err()
                .contains("dereference limit")
        );
        assert!(
            read_optional(&failing_source, &dict, b"Failing", Object::as_bool)
                .unwrap_err()
                .contains("injected read error")
        );
        assert!(
            read_optional_annotation_text(&failing_source, &dict, b"Failing")
                .unwrap_err()
                .contains("injected read error")
        );

        // Injected read error on /IRT fails classify_annotation_relationship,
        // and the document scan records the page as unreadable while keeping
        // readable annotations on the same page instead of aborting.
        let good_note_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "NM" => text("good-sibling"),
            "Contents" => text("Sibling survives"),
            "Rect" => rect(50.0, 20.0, 70.0, 40.0),
        });
        let note_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => rect(10.0, 20.0, 30.0, 40.0),
            "IRT" => Object::Reference(failing_id),
        });
        document.get_dictionary_mut(page_id).unwrap().set(
            "Annots",
            vec![Object::Reference(note_id), Object::Reference(good_note_id)],
        );
        let failing_scan_source = FailingSource {
            document,
            fail_id: failing_id,
        };
        let note_dict = failing_scan_source.dictionary(note_id).unwrap();
        let error = classify_annotation_relationship(&failing_scan_source, note_dict).unwrap_err();
        assert!(error.to_string().contains("injected read error"), "{error}");

        let mut entries = Vec::new();
        let scan = scan_parsed_annotations(&failing_scan_source, "", None, |entry| {
            entries.push(entry);
            Ok(())
        })
        .unwrap();
        assert_eq!(scan.unreadable_pages, vec![0]);
        assert!(entries.iter().any(|entry| matches!(
            entry,
            PdfAnnotationParseEntry::Note(note) if note.name == "good-sibling"
        )));
    }

    #[test]
    fn missing_reply_object_in_pass_two_skips_reply_and_reports_page() {
        struct DropOnSecondRead {
            document: Document,
            drop_id: ObjectId,
            reads: std::cell::Cell<usize>,
        }
        impl AnnotationSource for DropOnSecondRead {
            fn layer_document(&self) -> &Document {
                &self.document
            }
        }

        impl PdfObjectSource for DropOnSecondRead {
            fn stored_object(&self, object_id: ObjectId) -> Option<&Object> {
                if object_id == self.drop_id {
                    let count = self.reads.get();
                    self.reads.set(count + 1);
                    if count >= 1 {
                        return None;
                    }
                }
                self.document.stored_object(object_id)
            }
            fn page_ids(&self) -> BTreeMap<u32, ObjectId> {
                self.document.page_ids()
            }
            fn root_id(&self) -> Result<ObjectId> {
                self.document.root_id()
            }
            fn object(&self, object_id: ObjectId) -> Result<&Object> {
                if object_id == self.drop_id {
                    let count = self.reads.get();
                    self.reads.set(count + 1);
                    if count >= 1 {
                        return Err("missing reply object".into());
                    }
                }
                self.document.object(object_id)
            }
            fn resolved<'a>(&'a self, object: &'a Object) -> Result<&'a Object> {
                match object {
                    Object::Reference(id) if *id == self.drop_id => self.object(*id),
                    _ => self.document.resolved(object),
                }
            }
        }

        let (mut document, page_id) = single_page_writer_document();
        let parent_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "NM" => text("parent-note"),
            "Contents" => text("Parent text"),
            "Rect" => rect(10.0, 20.0, 30.0, 40.0),
        });
        let reply_id = document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "NM" => text("vanishing-reply"),
            "Contents" => text("Reply text"),
            "Rect" => rect(10.0, 20.0, 30.0, 40.0),
            "IRT" => Object::Reference(parent_id),
        });
        document.get_dictionary_mut(page_id).unwrap().set(
            "Annots",
            vec![Object::Reference(parent_id), Object::Reference(reply_id)],
        );
        let source = DropOnSecondRead {
            document,
            drop_id: reply_id,
            reads: std::cell::Cell::new(0),
        };
        let mut wire = Vec::new();
        write_annotation_parse_stream(&source, "", None, ANNOTATION_PARSE_CHUNK_BYTES, |chunk| {
            wire.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
        let header: serde_json::Value =
            serde_json::from_slice(wire.split(|b| *b == b'\n').next().unwrap()).unwrap();
        assert_eq!(header["unreadablePages"], serde_json::json!([0]));
        source.reads.set(0);
        let mut entries = Vec::new();
        let scan = scan_parsed_annotations(&source, "", None, |entry| {
            entries.push(entry);
            Ok(())
        })
        .unwrap();
        assert_eq!(scan.unreadable_pages, vec![0]);
        assert!(entries.iter().any(|entry| matches!(
            entry,
            PdfAnnotationParseEntry::Note(note) if note.name == "parent-note"
        )));
    }

    #[test]
    fn foreign_location_union_round_trips_indirect_and_inline_exclusively() {
        let indirect = foreign_entry(0, (5, 1), "indirect-foreign".into(), "Text".into(), "group");
        let indirect_json = serde_json::to_string(&indirect).unwrap();
        assert!(indirect_json.contains("\"objectNumber\":5"));
        assert!(indirect_json.contains("\"generationNumber\":1"));
        assert!(!indirect_json.contains("inlineKey"));
        let decoded_indirect: PdfAnnotationParseEntry =
            serde_json::from_str(&indirect_json).unwrap();
        assert_eq!(decoded_indirect, indirect);

        let inline = inline_foreign_entry(
            2,
            "inline:2:3".into(),
            "inline-note".into(),
            "Text".into(),
            "Inline annotation dictionary is read-only",
        );
        let inline_json = serde_json::to_string(&inline).unwrap();
        assert!(inline_json.contains("\"inlineKey\":\"inline:2:3\""));
        assert!(!inline_json.contains("objectNumber"));
        assert!(!inline_json.contains("generationNumber"));
        let decoded_inline: PdfAnnotationParseEntry = serde_json::from_str(&inline_json).unwrap();
        assert_eq!(decoded_inline, inline);
        let PdfAnnotationParseEntry::Foreign(decoded_inline_foreign) = decoded_inline else {
            panic!("expected foreign entry");
        };
        assert_eq!(decoded_inline_foreign.inline_key(), Some("inline:2:3"));
        assert_eq!(decoded_inline_foreign.object_number(), None);

        // Mixing both indirect ref fields and inlineKey must fail deserialization.
        let mixed = r#"{"kind":"foreign","pageIndex":0,"objectNumber":5,"generationNumber":0,"inlineKey":"inline:0:0","name":"x","subtype":"Text","reason":"bad"}"#;
        assert!(serde_json::from_str::<PdfAnnotationParseEntry>(mixed).is_err());
    }

    fn minimal_stamp_jpeg_bytes() -> Vec<u8> {
        vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x01, 0x00, 0x01, 0x03, 0x01, 0x11,
            0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0xFF, 0xD9,
        ]
    }

    #[test]
    fn damaged_list_never_becomes_empty_and_an_unknown_reply_prevents_deletion() {
        let (mut doc, page) = single_page_writer_document();
        let note = dictionary! { "Subtype" => "Text", "Contents" => text("sentinel"), "Rect" => rect(10.,10.,30.,30.) };
        let parent = doc.add_object(note.clone());
        for malformed in [
            Object::Dictionary(note.clone()),
            Object::Reference((998, 0)),
        ] {
            doc.get_dictionary_mut(page)
                .unwrap()
                .set("Annots", malformed);
            assert!(get_page_annots(&doc, page).is_err());
            assert!(crate::split_navigation::source_annotation_entries(&doc, page).is_err());
        }
        let page_two = doc.add_object(doc.get_dictionary(page).unwrap().clone());
        let pages = doc
            .get_dictionary(page)
            .unwrap()
            .get(b"Parent")
            .unwrap()
            .as_reference()
            .unwrap();
        let root = doc.get_dictionary_mut(pages).unwrap();
        root.set(
            "Kids",
            vec![Object::Reference(page), Object::Reference(page_two)],
        );
        root.set("Count", 2);
        doc.get_dictionary_mut(page)
            .unwrap()
            .set("Annots", vec![Object::Reference(parent)]);
        let reply = doc.add_object(
            dictionary! {"Subtype" => "Text", "IRT" => parent, "Contents" => text("kept")},
        );
        let mut list = vec![Object::Reference(reply)];
        list.resize(MAX_PAGE_ANNOTATIONS + 1, Object::Null);
        doc.get_dictionary_mut(page_two)
            .unwrap()
            .set("Annots", list);
        let listing = AnnotationListing::new(&doc);
        let error =
            collect_annotation_delete_batch(&doc, &listing, parent, &mut DeleteBatch::default())
                .unwrap_err();
        assert!(error.to_string().contains("replies"), "{error}");
        assert_eq!(
            get_page_annots(&doc, page_two).unwrap()[0],
            Object::Reference(reply)
        );
        doc.get_dictionary_mut(page_two)
            .unwrap()
            .set("Annots", Object::Null);
        assert!(get_page_annots(&doc, page_two).unwrap().is_empty());
        collect_annotation_delete_batch(
            &doc,
            &AnnotationListing::new(&doc),
            parent,
            &mut DeleteBatch::default(),
        )
        .unwrap();
    }

    #[test]
    fn inline_names_cannot_shadow_a_slot_and_inline_replies_block_parent_deletion() {
        let (mut doc, page) = single_page_writer_document();
        let mut note = dictionary! {"Subtype" => "Text", "Contents" => text("ordinary"), "Rect" => rect(10.,10.,30.,30.)};
        let inline = Object::Dictionary(note.clone());
        note.set("NM", text("inline:0:1"));
        let parent = doc.add_object(note);
        for entries in [
            vec![Object::Reference(parent), inline.clone()],
            vec![inline, Object::Reference(parent)],
        ] {
            doc.get_dictionary_mut(page).unwrap().set("Annots", entries);
            let mut names = HashSet::new();
            scan_parsed_annotations(&doc, "", None, |entry| {
                if let PdfAnnotationParseEntry::Note(note) = entry {
                    assert!(names.insert(note.name));
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(names.len(), 2);
        }
        let reply =
            dictionary! {"Subtype" => "Text", "IRT" => parent, "Contents" => text("direct reply")};
        doc.get_dictionary_mut(page).unwrap().set(
            "Annots",
            vec![Object::Reference(parent), Object::Dictionary(reply)],
        );
        let error = collect_annotation_delete_batch(
            &doc,
            &AnnotationListing::new(&doc),
            parent,
            &mut DeleteBatch::default(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("replies"));
    }

    #[test]
    fn inline_reply_protects_only_its_listed_ancestors_unless_the_chain_is_uncertain() {
        let (mut doc, page) = single_page_writer_document();
        let note = dictionary! {"Subtype" => "Text", "Contents" => text("ordinary"), "Rect" => rect(10.,10.,30.,30.)};
        let other = doc.add_object(note.clone());
        let parent = doc.add_object(note);
        let middle = doc.add_object(dictionary! {"Subtype" => "Text", "IRT" => parent});
        let alias = doc.add_object(Object::Reference(middle));
        let reply = Object::Dictionary(dictionary! {"Subtype" => "Text", "IRT" => alias});
        let entries = vec![reply, parent.into(), middle.into(), other.into()];
        doc.get_dictionary_mut(page)
            .unwrap()
            .set("Annots", entries.clone());
        let delete = |doc: &Document, target| {
            collect_annotation_delete_batch(
                doc,
                &AnnotationListing::new(doc),
                target,
                &mut DeleteBatch::default(),
            )
        };
        let scan = |doc: &Document| scan_parsed_annotations(doc, "", None, |_| Ok(())).unwrap();
        let read = scan(&doc);
        assert!(read.unreadable_pages.is_empty());
        assert_eq!(read.locked_reply_parents, [format!("{} 0 R", parent.0)]);
        assert!(delete(&doc, parent).is_err());
        assert!(delete(&doc, middle).is_err());
        delete(&doc, other).unwrap();

        // An unlisted parent, a cycle and a dangling reference all leave the scope unknown.
        let mut unlisted = entries.clone();
        unlisted.remove(2);
        doc.get_dictionary_mut(page)
            .unwrap()
            .set("Annots", unlisted);
        assert_eq!(scan(&doc).unreadable_pages, [0]);
        assert!(delete(&doc, other).is_err());
        doc.get_dictionary_mut(page).unwrap().set("Annots", entries);
        for target in [middle, (999, 0)] {
            doc.get_dictionary_mut(middle).unwrap().set("IRT", target);
            assert_eq!(scan(&doc).unreadable_pages, [0]);
            assert!(delete(&doc, other).is_err());
        }
    }

    fn single_page_writer_document() -> (Document, ObjectId) {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
        });
        document.set_object(
            pages_id,
            dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
                "MediaBox" => rect(0.0, 0.0, 200.0, 100.0),
            },
        );
        let catalog_id = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog_id);
        (document, page_id)
    }
}

#[cfg(test)]
mod targeted_open_parity {
    use super::*;

    fn parse(incremental: &IncrementalDocument) -> std::result::Result<String, String> {
        let mut out = Vec::new();
        write_annotation_parse_stream(
            incremental,
            "D:20260101000000Z",
            incremental.located_pages.as_ref(),
            ANNOTATION_PARSE_CHUNK_BYTES,
            |bytes| {
                out.extend_from_slice(bytes);
                Ok(())
            },
        )
        .map_err(|error| error.to_string())?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// The parse of the annotation subgraphs matches the parse of the whole
    /// document, for every page and for one page.
    #[test]
    fn targeted_open_parses_like_the_whole_document_on_every_fixture() {
        let mut compared = 0;
        for path in crate::pdf_source::repository_fixture_pdfs() {
            let bytes = std::fs::read(&path).expect("read fixture");
            let len = bytes.len() as u64;
            for indexes in [None, Some(BTreeSet::from([0_u32]))] {
                let Ok(whole) = SourcePdf::open(bytes.as_slice(), len)
                    .and_then(|pdf| annotation_parse_base_of(pdf, indexes.as_ref()))
                else {
                    continue;
                };
                let targeted = annotation_parse_base(bytes.as_slice(), len, indexes.as_ref())
                    .unwrap_or_else(|error| panic!("{path:?}: {error}"));
                assert_eq!(
                    parse(&targeted),
                    parse(&whole),
                    "{path:?} pages {indexes:?}"
                );
                compared += 1;
            }
        }
        assert!(compared >= 60, "compared only {compared} parses");
    }
}
