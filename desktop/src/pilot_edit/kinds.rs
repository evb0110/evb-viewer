//! Each annotation kind on its way in and out of the PDF. `read` maps the engine's annotation parse onto
//! canonical entities (`mapPdfAnnotationParseEntity.ts`); `payload` projects the entities a Save writes onto
//! bounded `saveMutations` requests (the native projections of `nativeMutationProjection.ts`); `bounds` and
//! `moved` are the marker geometry that selection, hit tests and moves use.
//!
//! Every geometry field is in marker space, fractions of the page's crop turned by its own rotation, as the
//! parser and the predecessor's drafts store it. An annotation the PDF already holds is edited in place
//! through its object reference, so replies and unrelated keys stay with it; a new one is created under its
//! canonical identity, which the writer stores as `/NM` and reports back as its binding.
pub(crate) mod handles;
use super::{Error, PageBox, geometry::Rect};
use crate::{
    engine::{self, Scratch},
    history::{
        annotations::{Entity, Identity, Kind},
        metadata::Metadata,
        plan::normalize_object_ref,
    },
    jobs::{self, Spec, Stop},
};
use serde_json::{Map, Value, json};
use std::{
    borrow::Cow,
    fs::File,
    io::{BufRead, BufReader, Write},
    path::Path,
};

/// Native mutation and identity-binding limits shared directly with
/// `packages/contracts/nativePdfMutationAdmission.ts` and
/// `packages/contracts/nativePdfIdentityBindings.ts`.
pub(crate) mod limits {
    include!(concat!(env!("OUT_DIR"), "/native_mutation_limits.rs"));
}

/// The shape writer's managed identity prefix; a shape's canonical id carries it.
pub(crate) const SHAPE_PREFIX: &str = "evb-shape:";

/// One `N G R` reference as the writer's object number and generation.
pub(super) fn object(pdf_ref: Option<&str>) -> Option<(u32, u16)> {
    let normalized = normalize_object_ref(pdf_ref)?;
    let mut parts = normalized.split(' ');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn rect_of(value: Option<&Value>) -> Option<Rect> {
    serde_json::from_value(value?.clone()).ok()
}

/// Bound the number of rows the annotation UI must index.
pub const MAX_ANNOTATION_RECORDS: usize = 100_000;
/// Bound the retained annotation payload in RAM before history and UI copies.
/// Charge owned strings and collection slots, including nested replies and
/// image metadata. Allocator overhead and temporary parse buffers are separate.
const MAX_ANNOTATION_BYTES: usize = 128 * 1024 * 1024;

fn retained_bytes(entity: &Entity) -> usize {
    fn map_bytes(fields: &Map<String, Value>) -> usize {
        fields
            .iter()
            .map(|(key, value)| size_of::<(String, Value)>() + key.capacity() + heap_bytes(value))
            .sum()
    }
    fn heap_bytes(value: &Value) -> usize {
        match value {
            Value::String(text) => text.capacity(),
            Value::Array(items) => {
                items.capacity() * size_of::<Value>() + items.iter().map(heap_bytes).sum::<usize>()
            }
            Value::Object(fields) => map_bytes(fields),
            _ => 0,
        }
    }
    size_of::<Entity>()
        + entity.identity.id.capacity()
        + entity.identity.pdf_ref.as_ref().map_or(0, String::capacity)
        + entity.author.as_ref().map_or(0, String::capacity)
        + map_bytes(&entity.fields)
}

/// Why a background annotation import stopped short of the whole document (`TAnnotationInventoryOmission`, ED-36).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InventoryOmission {
    RecordCap,
    UnreadablePages,
    DocumentParseFailure,
    Cancelled,
}

impl InventoryOmission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RecordCap => "record-cap",
            Self::UnreadablePages => "unreadable-pages",
            Self::DocumentParseFailure => "document-parse-failure",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Completeness of the background annotation inventory (`IAnnotationInventoryCompleteness`, ED-36).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnotationInventory {
    pub complete: bool,
    pub omissions: Vec<InventoryOmission>,
    pub scanned_page_count: usize,
    pub total_page_count: usize,
    pub total_records: usize,
    /// Zero-based page indices whose annotations could not be read.
    pub unreadable_pages: Vec<u32>,
}

impl AnnotationInventory {
    pub fn interrupted(total_page_count: usize, omission: InventoryOmission) -> Self {
        Self {
            complete: false,
            omissions: vec![omission],
            scanned_page_count: 0,
            total_records: 0,
            total_page_count,
            unreadable_pages: Vec::new(),
        }
    }

    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "complete": self.complete,
            "omissions": self.omissions.iter().map(|o| o.as_str()).collect::<Vec<_>>(),
            "scannedPageCount": self.scanned_page_count,
            "totalPageCount": self.total_page_count,
            "totalRecords": self.total_records,
        });
        if !self.unreadable_pages.is_empty() {
            value["unreadablePages"] = json!(self.unreadable_pages);
        }
        value
    }
}

/// Every annotation the bytes at `path` hold that an editor can take, in page order. Foreign records
/// (widgets, links, unsupported subtypes) are not read; the writers leave them as they are.
pub(super) fn read(path: &Path, stop: &Stop) -> Result<Vec<Entity>, Error> {
    let (entities, inventory) = read_with_inventory(path, 0, stop)?;
    if !inventory.complete {
        return Err(Error::new(
            "invalid-pdf",
            "Some annotations could not be read.",
        ));
    }
    Ok(entities)
}

pub(super) fn read_with_inventory(
    path: &Path,
    total_pages: usize,
    stop: &Stop,
) -> Result<(Vec<Entity>, AnnotationInventory), Error> {
    let scratch = Scratch::create()?;
    let stopped = || stop.stopped();
    let result = engine::run_cancellable(&[path], &scratch, annotation_job(), &stopped, |_, _| {})?;
    let output = result
        .output
        .ok_or_else(|| Error::new("protocol", "Missing annotation parse"))?;
    let (entities, inventory) = parse_bounded_stream(
        BufReader::new(File::open(output)?),
        total_pages,
        usize::MAX,
        stop,
    )?;
    if inventory.omissions.contains(&InventoryOmission::RecordCap) {
        return Err(Error::new(
            "too-large",
            "The annotations use too much memory to load them all.",
        ));
    }
    Ok((entities, inventory))
}

fn annotation_job() -> Value {
    json!({"kind": "pdf-operation", "options": {"operation": "parseAnnotationsToSink"}})
}

fn cancelled() -> Error {
    Error::new("cancelled", "Annotation read cancelled")
}

/// What the read of a whole document gives its history: the annotations, how complete the read is
/// and the labels, bookmarks and opening page.
pub(crate) type Inventoried = (Vec<Entity>, AnnotationInventory, Metadata);

/// What `read_inventory` finds in a blank document of `pages` pages.
pub(crate) fn blank_inventory(pages: usize) -> Inventoried {
    let catalog = json!({"pageLabels": [], "bookmarks": []});
    (
        Vec::new(),
        AnnotationInventory {
            complete: true,
            omissions: Vec::new(),
            scanned_page_count: pages,
            total_page_count: pages,
            total_records: 0,
            unreadable_pages: Vec::new(),
        },
        Metadata::from_catalog(&catalog, pages as u32),
    )
}

/// Read the catalog and one complete annotation stream in the same cancellable task. The parser resolves duplicate names and
/// replies across all pages.
pub(crate) fn read_inventory(
    path: &Path,
    total_pages: usize,
    owner: jobs::OwnerId,
    stop: &Stop,
    max_records: usize,
) -> Result<Inventoried, Error> {
    read_inventory_in(&jobs::app()?, path, total_pages, owner, stop, max_records)
}

/// A Save waits for this read, so it does not wait for long jobs.
pub(crate) fn read_inventory_in(
    supervisor: &jobs::Supervisor,
    path: &Path,
    total_pages: usize,
    owner: jobs::OwnerId,
    stop: &Stop,
    max_records: usize,
) -> Result<Inventoried, Error> {
    let run = |job| {
        if stop.stopped() {
            return Err(cancelled());
        }
        let spec = Spec {
            owner,
            job,
            inputs: vec![path.to_owned()],
            resumable: false,
        };
        supervisor
            .run_short(spec, stop)
            .map_err(|error| error.unwrap_or_else(cancelled))
    };
    let catalog = || {
        run(super::metadata::catalog_job())
            .and_then(|(_, report)| super::metadata::from_report(&report, total_pages as u32))
    };
    // A failure can pass. A catalog that stays unreadable must remain unavailable for editing.
    let metadata = catalog().or_else(|_| catalog()).unwrap_or_default();
    let (output, _) = run(annotation_job()).or_else(|error| {
        if stop.stopped() {
            Err(error)
        } else {
            run(annotation_job())
        }
    })?;
    let output = output.ok_or_else(|| Error::new("protocol", "Missing annotation parse"))?;
    let (entities, inventory) = parse_bounded_stream(
        BufReader::new(File::open(&output.path)?),
        total_pages,
        max_records,
        stop,
    )?;
    Ok((entities, inventory, metadata))
}

pub(crate) fn parse_bounded_stream(
    reader: impl BufRead,
    total_page_count: usize,
    max_records: usize,
    stop: &Stop,
) -> Result<(Vec<Entity>, AnnotationInventory), Error> {
    let mut lines = reader.lines();
    let header = lines
        .next()
        .transpose()?
        .ok_or_else(|| Error::new("protocol", "Empty annotation parse"))?;
    let header: Value = serde_json::from_str(&header).map_err(|e| Error::new("protocol", e))?;
    if header["format"] != "evb-pdf-annotation-parse" || header["schemaVersion"] != 1 {
        return Err(Error::new("protocol", "Unknown annotation parse format"));
    }
    let mut unreadable_pages: Vec<u32> = header
        .get("unreadablePages")
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()
        .map_err(|e| Error::new("protocol", e))?
        .unwrap_or_default();
    let count = header["pageCount"]
        .as_u64()
        .unwrap_or(total_page_count as u64);
    if unreadable_pages.iter().any(|&page| {
        u64::from(page) >= count || (total_page_count != 0 && page as usize >= total_page_count)
    }) {
        return Err(Error::new("protocol", "Invalid unreadable page index"));
    }
    unreadable_pages.sort_unstable();
    unreadable_pages.dedup();
    let mut entities = Vec::new();
    let mut total_records = 0;
    let mut bytes_left = MAX_ANNOTATION_BYTES;
    for line in lines {
        if stop.stopped() {
            return Err(cancelled());
        }
        let chunk: Value = serde_json::from_str(&line?).map_err(|e| Error::new("protocol", e))?;
        let Some(entries) = chunk["entries"].as_array() else {
            return Err(Error::new("protocol", "Malformed annotation parse chunk"));
        };
        for entity in entries.iter().filter_map(from_parse) {
            total_records += 1;
            // Keep a prefix, but scan the rest for an accurate omission count.
            if entities.len() < max_records && bytes_left != 0 {
                if let Some(left) = bytes_left.checked_sub(retained_bytes(&entity)) {
                    bytes_left = left;
                    entities.push(entity);
                } else {
                    bytes_left = 0;
                }
            }
        }
    }
    // History keys are unique after normalization. Refuse here, before a
    // page operation can commit the new bytes to the document directory.
    let mut names = std::collections::HashSet::new();
    if entities
        .iter()
        .any(|entity| !names.insert(&entity.identity.id))
    {
        return Err(Error::new("protocol", "Duplicate PDF annotation name"));
    }
    let mut omissions = Vec::new();
    if !unreadable_pages.is_empty() {
        omissions.push(InventoryOmission::UnreadablePages);
    }
    if entities.len() < total_records {
        omissions.push(InventoryOmission::RecordCap);
    }
    let complete = omissions.is_empty();
    let scanned_page_count = total_page_count.saturating_sub(unreadable_pages.len());
    let inventory = AnnotationInventory {
        complete,
        omissions,
        scanned_page_count,
        total_page_count,
        total_records,
        unreadable_pages,
    };
    Ok((entities, inventory))
}

/// One parse entry as a canonical entity; `None` for a foreign record or a malformed entry.
pub(super) fn from_parse(entry: &Value) -> Option<Entity> {
    let Value::Object(entry) = entry else {
        return None;
    };
    let kind = match entry.get("kind")?.as_str()? {
        "text-box" => Kind::TextBox,
        "note" => Kind::Note,
        "highlight" => Kind::TextMarkup,
        "stamp" => Kind::PlacedImage,
        "shape" => Kind::Shape,
        _ => return None,
    };
    let name = entry.get("name")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    let pdf_ref = if let Some(inline_key) = entry.get("inlineKey").and_then(Value::as_str) {
        if kind != Kind::Note
            || !inline_key.starts_with("inline:")
            || entry.get("readOnly") != Some(&Value::Bool(true))
            || entry.get("objectNumber").is_some()
            || entry.get("generationNumber").is_some()
        {
            return None;
        }
        None
    } else {
        let object_number = entry.get("objectNumber")?.as_u64()?;
        let generation = entry.get("generationNumber")?.as_u64()?;
        if object_number == 0 {
            return None;
        }
        Some(format!("{object_number} {generation} R"))
    };
    let take = |key: &str| entry.get(key).cloned().unwrap_or(Value::Null);
    let mut fields = Map::new();
    let mut put = |key: &str, value: Value| {
        fields.insert(key.to_owned(), value);
    };
    // The writers know no date before 1970. Without one they leave the date in the file as it is.
    for key in ["createdAt", "modifiedAt"] {
        let date = entry.get(key).filter(|date| date.as_u64().is_some());
        put(key, date.cloned().unwrap_or(Value::Null));
    }
    if let Some(replies) = entry.get("replies").filter(|r| r.is_array()) {
        put("replies", replies.clone());
    }
    match kind {
        Kind::TextBox => {
            for key in ["text", "rect", "rotation", "fontSize", "color"] {
                put(key, take(key));
            }
            for key in ["frame", "source", "recoveryData"] {
                if let Some(value) = entry.get(key) {
                    put(key, value.clone());
                }
            }
            if entry.get("readOnly") == Some(&Value::Bool(true)) {
                put("readOnly", Value::Bool(true));
            }
        }
        Kind::Note => {
            for key in ["contents", "position", "color", "open"] {
                put(key, take(key));
            }
            if entry.get("readOnly") == Some(&Value::Bool(true)) {
                put("readOnly", Value::Bool(true));
            }
            if let Some(value) = entry.get("recoveryData") {
                put("recoveryData", value.clone());
            }
        }
        Kind::TextMarkup => {
            for key in ["subtype", "contents", "quadPoints", "color", "opacity"] {
                put(key, take(key));
            }
        }
        Kind::PlacedImage => {
            for key in ["rect", "rotation", "image"] {
                put(key, take(key));
            }
        }
        Kind::Shape => {
            let shape_type = entry.get("type")?.as_str()?;
            let tool = match shape_type {
                "polyline" | "polygon" => "draw",
                other => other,
            };
            let num = |key: &str| entry.get(key).and_then(Value::as_f64);
            let (x, y, width, height) = (num("x")?, num("y")?, num("width")?, num("height")?);
            put("tool", tool.into());
            put("pdfSubtype", take("pdfSubtype"));
            for key in ["lineStartStyle", "lineEndStyle"] {
                if let Some(value) = entry.get(key).filter(|v| !v.is_null()) {
                    put(key, value.clone());
                }
            }
            // The parser reports a line's ordered endpoints apart from its absolute extent.
            if matches!(tool, "line" | "arrow") {
                let (x2, y2) = (
                    num("x2").unwrap_or(x + width),
                    num("y2").unwrap_or(y + height),
                );
                put(
                    "rect",
                    json!({"left": x.min(x2), "top": y.min(y2), "width": width, "height": height}),
                );
                put("points", json!([{"x": x, "y": y}, {"x": x2, "y": y2}]));
            } else {
                put(
                    "rect",
                    json!({"left": x, "top": y, "width": width, "height": height}),
                );
                if let Some(points) = entry.get("points").filter(|v| v.is_array()) {
                    put("points", points.clone());
                }
            }
            if let Some(strokes) = entry.get("strokes").filter(|v| v.is_array()) {
                put("strokes", strokes.clone());
            }
            put("strokeColor", take("color"));
            put("strokeWidth", take("strokeWidth"));
            put("fill", take("fillColor"));
            put("opacity", take("opacity"));
        }
    }
    Some(Entity {
        kind,
        identity: Identity {
            id: name.to_owned(),
            pdf_ref,
        },
        page_index: u32::try_from(entry.get("pageIndex")?.as_u64()?).ok()?,
        revision: 0,
        persisted_revision: 0,
        deleted: false,
        author: entry
            .get("author")
            .and_then(Value::as_str)
            .map(str::to_owned),
        materialized: false,
        image_data: None,
        fields,
    })
}

/// `#rrggbb` as the text box writer's RGB triple.
pub(crate) fn rgb(value: Option<&Value>) -> Option<[u8; 3]> {
    let [_, r, g, b] =
        crate::shell::settings::parse_hex_rrggbb_exact(value?.as_str()?)?.to_be_bytes();
    Some([r, g, b])
}

fn field(entity: &Entity, key: &str) -> Value {
    entity.fields.get(key).cloned().unwrap_or(Value::Null)
}

fn timestamps(entity: &Entity) -> (Value, Value) {
    let created = field(entity, "createdAt");
    let modified = entity
        .fields
        .get("modifiedAt")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| created.clone());
    (created, modified)
}

/// The text box writer's request for one FreeText entity on `page`. Shared by Save and the display preview.
pub(super) fn text_box(entity: &Entity, page: PageBox) -> Result<Value, Error> {
    let rect = rect_of(entity.fields.get("rect"))
        .ok_or_else(|| Error::new("free-text", "A FreeText note has no rectangle"))?;
    let rotation = entity
        .fields
        .get("rotation")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let rect = rect
        .label_pdf(page, rotation as u16)
        .map_err(|e| Error::new("free-text", e))?;
    let (created, modified) = timestamps(entity);
    let mut request = json!({
        "stableKey": entity.identity.id, "pageIndex": entity.page_index, "text": field(entity, "text"),
        "rect": rect, "rotation": rotation,
        "fontSize": field(entity, "fontSize"),
        "color": rgb(entity.fields.get("color")).unwrap_or([17, 24, 39]),
        "author": entity.author, "createdAt": created, "modifiedAt": modified,
    });
    if let Some(pdf_ref) = &entity.identity.pdf_ref {
        request["annotationId"] = pdf_ref.clone().into();
    }
    if let Some(data) = entity.fields.get("recoveryData").and_then(Value::as_str) {
        request["originalAppearance"] = json!({"recoveryData": data});
    } else if let Some(source) = entity.fields.get("source") {
        request["source"] = source.clone();
    }
    Ok(request)
}

fn markup(entity: &Entity) -> Result<Value, Error> {
    let lines: Vec<Rect> = serde_json::from_value(field(entity, "quadPoints"))
        .ok()
        .filter(|lines: &Vec<Rect>| !lines.is_empty() && lines.iter().all(Rect::valid))
        .ok_or_else(|| Error::new("markup", "Cannot save a text markup with invalid geometry"))?;
    let bounds = lines.iter().copied().reduce(Rect::union).unwrap();
    let (created, modified) = timestamps(entity);
    Ok(json!({
        "source": "editor", "appAnnotationId": entity.identity.id,
        "annotationId": entity.identity.pdf_ref,
        "subtype": field(entity, "subtype"), "contents": field(entity, "contents"),
        "pageIndex": entity.page_index, "markerRect": bounds, "markupGeometry": lines,
        "color": field(entity, "color"), "opacity": field(entity, "opacity"),
        "author": entity.author, "createdAt": created, "modifiedAt": modified,
    }))
}

/// The legacy shape record the shape writer reads (`toLegacyShapeAnnotation`).
fn shape(entity: &Entity) -> Result<Value, Error> {
    let rect = rect_of(entity.fields.get("rect"))
        .ok_or_else(|| Error::new("shape", "A shape has no rectangle"))?;
    let tool = entity
        .fields
        .get("tool")
        .and_then(Value::as_str)
        .unwrap_or("rectangle");
    let points = entity.fields.get("points").and_then(Value::as_array);
    let (created, modified) = timestamps(entity);
    let pdf_subtype = entity.fields.get("pdfSubtype").and_then(Value::as_str);
    let shape_type = match (tool, pdf_subtype) {
        (_, Some("Polygon")) => "polygon",
        ("draw", _) => "polyline",
        (other, _) => other,
    };
    let mut record = json!({
        "type": shape_type, "pageIndex": entity.page_index,
        "x": rect.left, "y": rect.top, "width": rect.width, "height": rect.height,
        "color": field(entity, "strokeColor"), "opacity": field(entity, "opacity"),
        "strokeWidth": field(entity, "strokeWidth"),
        "stableKey": stable_key(&entity.identity.id),
        "annotationId": entity.identity.pdf_ref,
        "pdfSubtype": pdf_subtype.unwrap_or(match tool {
            "draw" => "Ink",
            "rectangle" => "Square",
            "circle" => "Circle",
            _ => "Line",
        }),
        "lineStartStyle": entity.fields.get("lineStartStyle").and_then(Value::as_str).unwrap_or("none"),
        "lineEndStyle": entity.fields.get("lineEndStyle").and_then(Value::as_str)
            .unwrap_or(if tool == "arrow" { "closedArrow" } else { "none" }),
        "author": entity.author, "createdAt": created, "modifiedAt": modified,
    });
    if let Some(fill) = entity.fields.get("fill").filter(|v| !v.is_null()) {
        record["fillColor"] = fill.clone();
    }
    if matches!(tool, "line" | "arrow") {
        let first = points.and_then(|p| p.first());
        let last = points.and_then(|p| p.last());
        let coordinate = |point: Option<&Value>, key: &str, fallback: f64| {
            point.and_then(|p| p[key].as_f64()).unwrap_or(fallback)
        };
        record["x"] = coordinate(first, "x", rect.left).into();
        record["y"] = coordinate(first, "y", rect.top).into();
        record["x2"] = coordinate(last, "x", rect.left + rect.width).into();
        record["y2"] = coordinate(last, "y", rect.top + rect.height).into();
    }
    if let Some(points) = points {
        record["points"] = Value::Array(points.clone());
    }
    if let Some(strokes) = entity.fields.get("strokes").filter(|v| v.is_array()) {
        record["strokes"] = strokes.clone();
    }
    Ok(record)
}

pub(super) fn stable_key(id: &str) -> String {
    if id.starts_with(SHAPE_PREFIX) {
        id.to_owned()
    } else {
        format!("{SHAPE_PREFIX}{id}")
    }
}

/// A placed image: created from its retained bytes, or moved in place with its stored image.
fn placed_image(entity: &Entity, payload: &mut Value) -> Result<(), Error> {
    let rect = rect_of(entity.fields.get("rect"))
        .ok_or_else(|| Error::new("image", "An image has no rectangle"))?;
    let image = field(entity, "image");
    let rotation = entity
        .fields
        .get("rotation")
        .and_then(Value::as_f64)
        .unwrap_or(0.);
    let mut record = json!({
        "pageIndex": entity.page_index, "stableKey": entity.identity.id,
        "x": rect.left, "y": rect.top, "width": rect.width, "height": rect.height,
        "rotationDegrees": rotation, "author": entity.author,
    });
    if entity.identity.pdf_ref.is_some() {
        record["annotationId"] = entity.identity.pdf_ref.clone().into();
        if image.get("objectNumber").is_some() {
            record["sourceImage"] = image;
        }
        push(payload, "placedImageGeometryUpdates", record);
        return Ok(());
    }
    if entity.saved_object().is_some() {
        // Its deletion was saved: the writer shows the image object still in the file again.
        record["sourceImage"] = image;
        push(payload, "placedImageGeometryUpdates", record);
        return Ok(());
    }
    if image["kind"] != "raster" {
        return Err(Error::new(
            "image",
            "The image's bytes are no longer available. It stays unsaved.",
        )
        .with_reason(crate::engine::UserReason::ImageBytesMissing));
    }
    let Some(bytes_base64) = entity.image_data_base64() else {
        return Err(Error::new(
            "image",
            "The image's bytes are no longer available. It stays unsaved.",
        )
        .with_reason(crate::engine::UserReason::ImageBytesMissing));
    };
    for key in ["mimeType", "byteLength", "sha256"] {
        record[key] = image[key].clone();
    }
    record["bytesBase64"] = Value::String(bytes_base64.to_owned());
    push(payload, "placedImages", record);
    Ok(())
}

fn push(payload: &mut Value, key: &str, value: Value) {
    match payload.get_mut(key).and_then(Value::as_array_mut) {
        Some(items) => items.push(value),
        None => payload[key] = json!([value]),
    }
}

/// One saved annotation the writer deletes, found again in the bytes being edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Target {
    pub(super) page_index: u32,
    pub(super) object_number: u32,
    pub(super) generation_number: u16,
}

/// One bounded `saveMutations` slice of written annotations, deletions, and metadata.
#[derive(Debug)]
pub(super) struct Batch<'a> {
    pub(super) written: &'a [Entity],
    pub(super) deletes: &'a [Target],
    pub(super) metadata: Map<String, Value>,
}

const MAX_CANONICAL_IDENTITY_REF: &str = "4294967295 65535 R";

fn identity_entry_bytes(annotation_id: &str) -> usize {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Entry<'a> {
        annotation_id: &'a str,
        pdf_ref: &'static str,
    }
    struct Counter(usize);
    impl Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    let _ = serde_json::to_writer(
        &mut counter,
        &Entry {
            annotation_id,
            pdf_ref: MAX_CANONICAL_IDENTITY_REF,
        },
    );
    counter.0
}

fn count_bookmark_items(items: &[Value]) -> usize {
    items.iter().fold(0usize, |total, item| {
        let children = item
            .get("items")
            .and_then(Value::as_array)
            .map_or(0, |kids| count_bookmark_items(kids));
        total.saturating_add(1).saturating_add(children)
    })
}

fn split_bookmark_items(items: &[Value]) -> Vec<(Vec<Value>, Vec<u32>)> {
    if items.is_empty() || count_bookmark_items(items) <= limits::BOOKMARK_ITEMS {
        return vec![(items.to_vec(), Vec::new())];
    }
    struct Splitter {
        chunks: Vec<(Vec<Value>, Vec<u32>)>,
        current: Vec<Value>,
        current_count: usize,
    }
    impl Splitter {
        fn flush(&mut self, path: &[u32]) {
            if self.current.is_empty() {
                return;
            }
            self.chunks
                .push((std::mem::take(&mut self.current), path.to_vec()));
            self.current_count = 0;
        }

        fn emit_level(&mut self, level: &[Value], path: &[u32]) {
            for (index, item) in level.iter().enumerate() {
                let item_count = count_bookmark_items(std::slice::from_ref(item));
                if item_count <= limits::BOOKMARK_ITEMS
                    && self.current_count + item_count <= limits::BOOKMARK_ITEMS
                {
                    self.current.push(item.clone());
                    self.current_count += item_count;
                    continue;
                }
                if item_count <= limits::BOOKMARK_ITEMS {
                    self.flush(path);
                    self.current.push(item.clone());
                    self.current_count = item_count;
                    continue;
                }
                if self.current_count == limits::BOOKMARK_ITEMS {
                    self.flush(path);
                }
                let mut shell = item.clone();
                if let Value::Object(map) = &mut shell {
                    map.insert("items".into(), Value::Array(Vec::new()));
                }
                self.current.push(shell);
                self.current_count += 1;
                self.flush(path);
                if let Some(children) = item.get("items").and_then(Value::as_array) {
                    let mut next_path = path.to_vec();
                    next_path.push(index as u32);
                    self.emit_level(children, &next_path);
                }
            }
            self.flush(path);
        }
    }
    let mut splitter = Splitter {
        chunks: Vec::new(),
        current: Vec::new(),
        current_count: 0,
    };
    splitter.emit_level(items, &[]);
    splitter.chunks
}

fn split_metadata(metadata: &Map<String, Value>) -> (Map<String, Value>, Vec<Map<String, Value>>) {
    if metadata.is_empty() {
        return (Map::new(), Vec::new());
    }
    let mut first = Map::new();
    let mut continuations = Vec::new();
    for (key, value) in metadata {
        match key.as_str() {
            "pageLabels" => {
                if let Some(ranges) = value.get("ranges").and_then(Value::as_array)
                    && ranges.len() > limits::PAGE_LABEL_RANGES
                {
                    let total_pages = value["totalPages"].clone();
                    let chunks: Vec<&[Value]> = ranges.chunks(limits::PAGE_LABEL_RANGES).collect();
                    let chunk_count = chunks.len();
                    for (index, chunk) in chunks.into_iter().enumerate() {
                        let entry = json!({
                            "totalPages": total_pages,
                            "ranges": chunk,
                        });
                        if index == 0 {
                            first.insert(key.clone(), entry);
                        } else {
                            let mut cont = Map::new();
                            cont.insert(key.clone(), entry);
                            cont.insert(
                                "continuation".into(),
                                json!({
                                    "family": "pageLabels",
                                    "chunkIndex": index,
                                    "chunkCount": chunk_count,
                                }),
                            );
                            continuations.push(cont);
                        }
                    }
                    continue;
                }
                first.insert(key.clone(), value.clone());
            }
            "bookmarks" => {
                if let Some(items) = value.get("items").and_then(Value::as_array)
                    && count_bookmark_items(items) > limits::BOOKMARK_ITEMS
                {
                    let total_pages = value["totalPages"].clone();
                    let untitled = value["untitledLabel"].clone();
                    let chunks = split_bookmark_items(items);
                    let chunk_count = chunks.len();
                    for (index, (chunk_items, path)) in chunks.into_iter().enumerate() {
                        let entry = json!({
                            "totalPages": total_pages,
                            "untitledLabel": untitled,
                            "items": chunk_items,
                        });
                        if index == 0 {
                            first.insert(key.clone(), entry);
                        } else {
                            let mut continuation = json!({
                                "family": "bookmarks",
                                "chunkIndex": index,
                                "chunkCount": chunk_count,
                            });
                            if !path.is_empty() {
                                continuation["bookmarkPath"] = json!(path);
                            }
                            let mut cont = Map::new();
                            cont.insert(key.clone(), entry);
                            cont.insert("continuation".into(), continuation);
                            continuations.push(cont);
                        }
                    }
                    continue;
                }
                first.insert(key.clone(), value.clone());
            }
            _ => {
                first.insert(key.clone(), value.clone());
            }
        }
    }
    (first, continuations)
}

fn metadata_collection_items(metadata: &Map<String, Value>) -> usize {
    usize::from(metadata.contains_key("openingPage"))
        + metadata
            .get("bookmarks")
            .and_then(|v| v.get("items"))
            .and_then(Value::as_array)
            .map_or(0, |items| count_bookmark_items(items))
        + metadata
            .get("pageLabels")
            .and_then(|v| v.get("ranges"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
}

#[derive(Clone, Default)]
struct Budget {
    has_work: bool,
    collection_items: usize,
    note_text_updates: usize,
    note_geometry_updates: usize,
    note_creates: usize,
    deletes: usize,
    text_boxes: usize,
    shapes: usize,
    shape_points: usize,
    markup_hints: usize,
    markup_geometry: usize,
    placed_images: usize,
    placed_image_geometry_updates: usize,
    inline_payload_bytes: usize,
    placed_image_raw_bytes: u64,
    placed_image_decoded_bytes: u64,
    new_identities: usize,
    identity_report_bytes: usize,
}

impl Budget {
    fn with_metadata(metadata: &Map<String, Value>) -> Self {
        Self {
            has_work: !metadata.is_empty(),
            collection_items: metadata_collection_items(metadata),
            identity_report_bytes: 2,
            ..Self::default()
        }
    }

    fn note_changes(&self) -> usize {
        self.note_text_updates
            .saturating_add(self.note_geometry_updates)
            .saturating_add(self.note_creates)
            .saturating_add(self.deletes)
    }

    fn within_limits(&self) -> bool {
        self.collection_items <= limits::COLLECTION_ITEMS
            && self.note_text_updates <= limits::NOTE_TEXT_UPDATES
            && self.note_geometry_updates <= limits::NOTE_GEOMETRY_UPDATES
            && self.note_creates <= limits::NOTE_CHANGES
            && self.deletes <= limits::NOTE_CHANGES
            && self.note_changes() <= limits::NOTE_CHANGES
            && self.text_boxes <= limits::TEXT_BOXES
            && self.shapes <= limits::SHAPES
            && self.shape_points <= limits::SHAPE_CHUNK_POINTS
            && self.markup_hints <= limits::MARKUP_GEOMETRY_ITEMS
            && self.markup_geometry <= limits::MARKUP_GEOMETRY_ITEMS
            && self.placed_images <= limits::PLACED_IMAGES
            && self.placed_image_geometry_updates <= limits::PLACED_IMAGE_GEOMETRY_UPDATES
            && self.inline_payload_bytes <= limits::PLACED_IMAGES_INLINE_CHUNK_BYTES
            && self.placed_image_raw_bytes <= limits::PLACED_IMAGES_TOTAL_BYTES
            && self.placed_image_decoded_bytes <= limits::PLACED_IMAGES_TOTAL_BYTES
            && self.new_identities <= limits::IDENTITY_CHUNK_ITEMS
            && self.identity_report_bytes <= limits::IDENTITY_CHUNK_BYTES
    }

    fn try_add_delete(&mut self) -> bool {
        let mut next = self.clone();
        next.collection_items = next.collection_items.saturating_add(1);
        next.deletes = next.deletes.saturating_add(1);
        if !next.within_limits() {
            return false;
        }
        next.has_work = true;
        *self = next;
        true
    }

    fn try_add_entity(&mut self, entity: &Entity) -> bool {
        let mut next = self.clone();
        let array = |key: &str| entity.fields.get(key).and_then(Value::as_array);
        let has_saved_ref = match entity.kind {
            Kind::Note => object(entity.identity.pdf_ref.as_deref()).is_some(),
            _ => entity.identity.pdf_ref.is_some(),
        };
        if !has_saved_ref {
            let key: Cow<'_, str> = match entity.kind {
                Kind::Shape => Cow::Owned(stable_key(&entity.identity.id)),
                _ => Cow::Borrowed(&entity.identity.id),
            };
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                let separator = usize::from(next.new_identities > 0);
                next.new_identities = next.new_identities.saturating_add(1);
                next.identity_report_bytes = next
                    .identity_report_bytes
                    .saturating_add(separator)
                    .saturating_add(identity_entry_bytes(trimmed));
            }
        }
        if let Some(recovery) = entity.fields.get("recoveryData").and_then(Value::as_str) {
            next.inline_payload_bytes = next.inline_payload_bytes.saturating_add(recovery.len());
        }
        match entity.kind {
            Kind::Note => {
                if has_saved_ref {
                    next.collection_items = next.collection_items.saturating_add(2);
                    next.note_text_updates = next.note_text_updates.saturating_add(1);
                    next.note_geometry_updates = next.note_geometry_updates.saturating_add(1);
                } else {
                    next.collection_items = next.collection_items.saturating_add(1);
                    next.note_creates = next.note_creates.saturating_add(1);
                }
            }
            Kind::TextBox => {
                next.collection_items = next.collection_items.saturating_add(1);
                next.text_boxes = next.text_boxes.saturating_add(1);
            }
            Kind::TextMarkup => {
                let quads = array("quadPoints").map_or(0, Vec::len);
                next.collection_items = next
                    .collection_items
                    .saturating_add(1)
                    .saturating_add(quads);
                next.markup_hints = next.markup_hints.saturating_add(1);
                next.markup_geometry = next.markup_geometry.saturating_add(quads);
            }
            Kind::Shape => {
                let points = array("points").map_or(0, Vec::len);
                let strokes = array("strokes");
                let stroke_count = strokes.map_or(0, Vec::len);
                let stroke_points: usize = strokes
                    .into_iter()
                    .flatten()
                    .map(|s| s.as_array().map_or(0, Vec::len))
                    .sum();
                let total_points = points.saturating_add(stroke_points);
                next.collection_items = next
                    .collection_items
                    .saturating_add(1)
                    .saturating_add(stroke_count)
                    .saturating_add(total_points);
                next.shapes = next.shapes.saturating_add(1);
                next.shape_points = next.shape_points.saturating_add(total_points);
            }
            Kind::PlacedImage => {
                next.collection_items = next.collection_items.saturating_add(1);
                if has_saved_ref || entity.saved_object().is_some() {
                    next.placed_image_geometry_updates =
                        next.placed_image_geometry_updates.saturating_add(1);
                } else {
                    next.placed_images = next.placed_images.saturating_add(1);
                    if let Some(image) = entity.fields.get("image") {
                        let inline = entity.image_data_base64().map_or(0, str::len);
                        let raw = image.get("byteLength").and_then(Value::as_u64).unwrap_or(0);
                        let is_png = image
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .is_some_and(|m| m.eq_ignore_ascii_case("image/png"));
                        let decoded = if is_png {
                            let w = image.get("width").and_then(Value::as_u64).unwrap_or(0);
                            let h = image.get("height").and_then(Value::as_u64).unwrap_or(0);
                            w.saturating_mul(h).saturating_mul(4)
                        } else {
                            0
                        };
                        next.inline_payload_bytes =
                            next.inline_payload_bytes.saturating_add(inline);
                        next.placed_image_raw_bytes =
                            next.placed_image_raw_bytes.saturating_add(raw);
                        next.placed_image_decoded_bytes =
                            next.placed_image_decoded_bytes.saturating_add(decoded);
                    }
                }
            }
        }
        if !next.within_limits() {
            return false;
        }
        next.has_work = true;
        *self = next;
        true
    }
}

/// Splits `written`, `deletes`, and `metadata` into bounded `saveMutations` requests matching the
/// native writer's per-family, byte, collection, and identity-report limits. Each annotation stays
/// whole (even when the engine must reject an oversized individual annotation), deletes continue
/// across batches, and catalog metadata is emitted once (with continuation chunks only when page
/// label ranges or bookmarks exceed their single-request caps).
pub(super) fn batches<'a>(
    written: &'a [Entity],
    deletes: &'a [Target],
    metadata: &Map<String, Value>,
) -> Vec<Batch<'a>> {
    let (mut first_metadata, continuation_metadata) = split_metadata(metadata);
    let mut remaining_written = written;
    let mut remaining_deletes = deletes;
    let mut result = Vec::new();
    while !remaining_written.is_empty()
        || !remaining_deletes.is_empty()
        || !first_metadata.is_empty()
    {
        let batch_metadata = std::mem::take(&mut first_metadata);
        let mut budget = Budget::with_metadata(&batch_metadata);
        let mut delete_count = 0;
        for _ in remaining_deletes {
            if budget.try_add_delete() {
                delete_count += 1;
            } else {
                break;
            }
        }
        let (batch_deletes, rest_deletes) = remaining_deletes.split_at(delete_count);
        remaining_deletes = rest_deletes;

        let mut written_count = 0;
        for entity in remaining_written {
            if budget.try_add_entity(entity) {
                written_count += 1;
            } else {
                if !budget.has_work {
                    written_count = 1;
                }
                break;
            }
        }
        let (batch_written, rest_written) = remaining_written.split_at(written_count);
        remaining_written = rest_written;

        result.push(Batch {
            written: batch_written,
            deletes: batch_deletes,
            metadata: batch_metadata,
        });
    }
    for metadata in continuation_metadata {
        result.push(Batch {
            written: &[],
            deletes: &[],
            metadata,
        });
    }
    result
}

/// The `saveMutations` request that writes `written` and deletes `deletes` on a document of `pages`.
pub(super) fn payload(
    written: &[Entity],
    deletes: &[Target],
    pages: &[PageBox],
) -> Result<Value, Error> {
    let mut payload = json!({});
    if !deletes.is_empty() {
        payload["deletes"] = deletes
            .iter()
            .map(|t| {
                json!({"pageIndex": t.page_index, "objectNumber": t.object_number,
                    "generationNumber": t.generation_number})
            })
            .collect();
    }
    let page = |entity: &Entity| {
        pages
            .get(entity.page_index as usize)
            .copied()
            .ok_or_else(|| Error::new("revision", "An annotation's page is not in this document"))
    };
    let mut hints = Vec::new();
    let mut shapes = Vec::new();
    for entity in written {
        match entity.kind {
            Kind::TextMarkup => hints.push(markup(entity)?),
            Kind::TextBox => push(&mut payload, "textBoxes", text_box(entity, page(entity)?)?),
            Kind::Note => note(entity, &mut payload)?,
            Kind::Shape => shapes.push(shape(entity)?),
            Kind::PlacedImage => placed_image(entity, &mut payload)?,
        }
    }
    if !hints.is_empty() {
        payload["markup"] = json!({ "hints": hints });
    }
    if !shapes.is_empty() {
        payload["shapes"] = json!({ "totalPages": pages.len(), "shapes": shapes });
    }
    Ok(payload)
}

/// A sticky note: a new `/Text` annotation, or its saved object's text and geometry updated in place.
fn note(entity: &Entity, payload: &mut Value) -> Result<(), Error> {
    let position = rect_of(entity.fields.get("position"))
        .filter(Rect::valid)
        .ok_or_else(|| Error::new("note", "A note has no position"))?;
    let contents = field(entity, "contents");
    let color = field(entity, "color");
    let open = entity
        .fields
        .get("open")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    match object(entity.identity.pdf_ref.as_deref()) {
        Some((object_number, generation_number)) => {
            push(
                payload,
                "updates",
                json!({"objectNumber": object_number, "generationNumber": generation_number,
                    "text": contents}),
            );
            push(
                payload,
                "geometryUpdates",
                json!({"objectNumber": object_number, "generationNumber": generation_number,
                    "pageIndex": entity.page_index, "markerRect": position, "color": color, "open": open}),
            );
        }
        None => {
            let mut record = json!({
                "pageIndex": entity.page_index, "stableKey": entity.identity.id, "text": contents,
                "markerRect": position, "author": entity.author, "color": color,
                "createdAt": field(entity, "createdAt"), "open": open,
            });
            if let Some(recovery) = entity.fields.get("recoveryData") {
                record["recoveryData"] = recovery.clone();
            }
            push(payload, "notes", record);
        }
    }
    Ok(())
}

/// Where an annotation is on its page, in marker space: what a click finds and a selection outlines.
pub(crate) fn bounds(entity: &Entity) -> Option<Rect> {
    match entity.kind {
        Kind::TextBox | Kind::PlacedImage | Kind::Shape => rect_of(entity.fields.get("rect")),
        Kind::Note => rect_of(entity.fields.get("position")),
        Kind::TextMarkup => {
            let lines: Vec<Rect> = serde_json::from_value(field(entity, "quadPoints")).ok()?;
            lines.into_iter().reduce(Rect::union)
        }
    }
}

/// Whether a pointer can carry the annotation: text markup belongs to its text, and a label whose border
/// the editor cannot draw is never changed (ADR 0002).
pub(crate) fn movable(entity: &Entity) -> bool {
    entity.kind != Kind::TextMarkup && entity.fields.get("readOnly") != Some(&Value::Bool(true))
}

fn shift(value: &Value, dx: f64, dy: f64) -> Value {
    match value {
        Value::Object(point) if point.contains_key("x") => json!({
            "x": point["x"].as_f64().unwrap_or_default() + dx,
            "y": point["y"].as_f64().unwrap_or_default() + dy,
        }),
        Value::Array(items) => items.iter().map(|item| shift(item, dx, dy)).collect(),
        other => other.clone(),
    }
}

pub(crate) fn style_patch(entity: &Entity, key: &str, value: &Value) -> Option<Map<String, Value>> {
    let tool = entity.fields.get("tool").and_then(Value::as_str);
    let takes = match (entity.kind, key) {
        (Kind::Shape, "strokeColor" | "strokeWidth" | "opacity")
        | (Kind::TextMarkup, "color" | "opacity")
        | (Kind::Note, "color")
        | (Kind::TextBox, "color" | "fontSize") => true,
        (Kind::Shape, "fill") => matches!(tool, Some("rectangle" | "circle")),
        _ => false,
    };
    (takes
        && !crate::history::semantic::same_field(
            entity.kind,
            key,
            entity.fields.get(key),
            Some(value),
        ))
    .then(|| Map::from_iter([(key.into(), value.clone())]))
}

/// An explicit selection carries every highlight line with the group.
pub(crate) fn translated(entity: &Entity, dx: f64, dy: f64) -> Option<Map<String, Value>> {
    if entity.kind != Kind::TextMarkup {
        return moved(entity, dx, dy);
    }
    if dx == 0. && dy == 0. {
        return None;
    }
    let lines: Vec<Rect> = serde_json::from_value(entity.fields["quadPoints"].clone()).ok()?;
    let moved: Vec<_> = lines
        .into_iter()
        .map(|rect| rect.translated(dx, dy))
        .collect();
    Some(Map::from_iter([("quadPoints".into(), json!(moved))]))
}

pub(crate) fn clamp_delta(bounds: Rect, (dx, dy): (f64, f64)) -> (f64, f64) {
    let dx = dx.clamp(
        -bounds.left,
        (1. - bounds.left - bounds.width).max(-bounds.left),
    );
    let dy = dy.clamp(
        -bounds.top,
        (1. - bounds.top - bounds.height).max(-bounds.top),
    );
    (dx, dy)
}

/// The fields that move a movable annotation by `dx`, `dy` of its page, kept on the page.
/// The box of a label turned by 90 or 270 degrees may leave the page while its text is on it
/// (`Rect::valid_label`), so there the caller's limit by `Frame::visible` is the only one.
pub(crate) fn moved(entity: &Entity, dx: f64, dy: f64) -> Option<Map<String, Value>> {
    if !movable(entity) {
        return None;
    }
    let bounds = bounds(entity)?;
    let rotation = entity.fields.get("rotation").and_then(Value::as_f64);
    let on_its_side =
        entity.kind == Kind::TextBox && rotation.is_some_and(|turn| turn == 90. || turn == 270.);
    let (dx, dy) = if on_its_side {
        (dx, dy)
    } else {
        clamp_delta(bounds, (dx, dy))
    };
    if dx == 0. && dy == 0. {
        return None;
    }
    let key = if entity.kind == Kind::Note {
        "position"
    } else {
        "rect"
    };
    let mut patch = Map::new();
    patch.insert(key.into(), json!(bounds.translated(dx, dy)));
    for key in ["points", "strokes"] {
        if let Some(value) = entity.fields.get(key).filter(|v| v.is_array()) {
            patch.insert(key.into(), shift(value, dx, dy));
        }
    }
    Some(patch)
}

/// Whether a corner handle can resize the annotation: a label, an image or a shape.
pub(crate) fn resizable(entity: &Entity) -> bool {
    movable(entity) && matches!(entity.kind, Kind::TextBox | Kind::PlacedImage | Kind::Shape)
}

fn scale(value: &Value, from: Rect, to: Rect) -> Value {
    let along = |v: f64, start: f64, old: f64, new_start: f64, new: f64| {
        if old.abs() < 1e-12 {
            new_start + (v - start)
        } else {
            new_start + (v - start) * new / old
        }
    };
    match value {
        Value::Object(point) if point.contains_key("x") => json!({
            "x": along(point["x"].as_f64().unwrap_or_default(), from.left, from.width, to.left, to.width),
            "y": along(point["y"].as_f64().unwrap_or_default(), from.top, from.height, to.top, to.height),
        }),
        Value::Array(items) => items.iter().map(|item| scale(item, from, to)).collect(),
        other => other.clone(),
    }
}

/// Apply a handle's new frame. A shape's points scale with it.
pub(crate) fn resized(entity: &Entity, to: Rect) -> Option<Map<String, Value>> {
    if !resizable(entity) {
        return None;
    }
    let from = bounds(entity)?;
    if (to.width - from.width).abs() < 1e-9 && (to.height - from.height).abs() < 1e-9 {
        return None;
    }
    let mut patch = Map::new();
    patch.insert("rect".into(), json!(to));
    for key in ["points", "strokes"] {
        if let Some(value) = entity.fields.get(key).filter(|v| v.is_array()) {
            patch.insert(key.into(), scale(value, from, to));
        }
    }
    Some(patch)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> PageBox {
        PageBox {
            view_box: [0., 0., 200., 200.],
            rotation: 0,
            user_unit: 1.,
        }
    }

    /// Entries the engine's parse wrote for one page of each kind (`exp1` of the M17 notes).
    fn parsed() -> Vec<Value> {
        serde_json::from_str(include_str!("kinds.parse.json")).unwrap()
    }

    #[test]
    fn a_date_before_1970_is_no_date_and_stops_no_save() {
        for entry in parsed() {
            for key in ["createdAt", "modifiedAt"] {
                let mut old = entry.clone();
                old[key] = json!(-86_400_000_i64);
                assert_eq!(field(&from_parse(&old).unwrap(), key), Value::Null);
                old[key] = json!(86_400_000);
                assert_eq!(field(&from_parse(&old).unwrap(), key), 86_400_000);
            }
        }
    }

    #[test]
    fn ink_batches_count_both_point_lists_and_keep_whole_strokes() {
        let mut ink = from_parse(&parsed()[3]).unwrap();
        // A recovered Ink can carry the first stroke in both points and strokes.
        // Each shape uses 1 + 9,999 + 1 + 9,999 entries in the engine's collection.
        let points = Value::Array(vec![json!({"x": 0.5, "y": 0.5}); 9_999]);
        ink.fields.insert("points".into(), points.clone());
        ink.fields
            .insert("strokes".into(), Value::Array(vec![points]));
        let entities = vec![ink; 6];
        let split = batches(&entities, &[], &Map::new());
        assert_eq!(split.len(), 2);
        assert_eq!((split[0].written.len(), split[1].written.len()), (5, 1));

        let mut metadata = Map::new();
        metadata.insert(
            "openingPage".into(),
            json!({"totalPages": 1, "pageIndex": 0}),
        );
        let split = batches(&entities, &[], &metadata);
        assert_eq!(split.len(), 2);
        assert_eq!((split[0].written.len(), split[1].written.len()), (4, 2));
        assert!(split[0].metadata.contains_key("openingPage"));
        assert!(split[1].metadata.is_empty());
    }

    fn new_entity(kind: Kind, id: &str, fields: Value) -> Entity {
        Entity {
            kind,
            identity: Identity {
                id: id.into(),
                pdf_ref: None,
            },
            page_index: 0,
            revision: 1,
            persisted_revision: -1,
            deleted: false,
            author: None,
            materialized: false,
            image_data: None,
            fields: fields.as_object().unwrap().clone(),
        }
    }

    fn saved_entity(kind: Kind, id: &str, obj: u32, fields: Value) -> Entity {
        Entity {
            identity: Identity {
                id: id.into(),
                pdf_ref: Some(format!("{obj} 0 R")),
            },
            persisted_revision: 0,
            ..new_entity(kind, id, fields)
        }
    }

    fn dummy_target(obj: u32) -> Target {
        Target {
            page_index: 0,
            object_number: obj,
            generation_number: 0,
        }
    }

    #[test]
    fn batches_split_every_limited_family_and_deletes_at_exact_writer_caps() {
        // Placed images: 16 fit in one batch, 17 split into 16 + 1.
        let image_fields = json!({
            "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2},
            "rotation": 0,
            "image": {
                "kind": "raster", "mimeType": "image/png",
                "dataBase64": "AAAA", "byteLength": 3,
                "sha256": "0".repeat(64), "width": 10, "height": 10,
            },
        });
        let imgs: Vec<Entity> = (0..17)
            .map(|i| new_entity(Kind::PlacedImage, &format!("img-{i}"), image_fields.clone()))
            .collect();
        assert_eq!(batches(&imgs[..16], &[], &Map::new()).len(), 1);
        let split = batches(&imgs, &[], &Map::new());
        assert_eq!(split.len(), 2);
        assert_eq!((split[0].written.len(), split[1].written.len()), (16, 1));

        // Placed images: inline byte budget (192 MiB) splits two 100 MiB base64 images.
        let big_b64 = "A".repeat(100 * 1024 * 1024);
        let big_img = |i| {
            new_entity(
                Kind::PlacedImage,
                &format!("big-{i}"),
                json!({
                    "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2},
                    "rotation": 0,
                    "image": {
                        "kind": "raster", "mimeType": "image/jpeg",
                        "dataBase64": big_b64, "byteLength": 75 * 1024 * 1024,
                        "sha256": "0".repeat(64), "width": 100, "height": 100,
                    },
                }),
            )
        };
        let big_imgs = vec![big_img(0), big_img(1)];
        let split = batches(&big_imgs, &[], &Map::new());
        assert_eq!(split.len(), 2);
        assert_eq!((split[0].written.len(), split[1].written.len()), (1, 1));

        // Placed images: decoded PNG byte budget (512 MiB) splits 9 x 4000x4000 PNGs into 8 + 1.
        let wide_png = |i| {
            new_entity(
                Kind::PlacedImage,
                &format!("png-{i}"),
                json!({
                    "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2},
                    "rotation": 0,
                    "image": {
                        "kind": "raster", "mimeType": "image/png",
                        "dataBase64": "AAAA", "byteLength": 3,
                        "sha256": "0".repeat(64), "width": 4096, "height": 4096,
                    },
                }),
            )
        };
        let wide_pngs: Vec<Entity> = (0..9).map(wide_png).collect();
        let split = batches(&wide_pngs, &[], &Map::new());
        assert_eq!(split.len(), 2);
        assert_eq!((split[0].written.len(), split[1].written.len()), (8, 1));

        // Four-line highlights: MARKUP_GEOMETRY_ITEMS / 4 fit in one batch, +1 splits.
        let quad = json!({"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.02});
        let hl4 = |i| {
            new_entity(
                Kind::TextMarkup,
                &format!("hl-{i}"),
                json!({
                    "subtype": "Highlight", "contents": "", "color": "#ffdf40", "opacity": 0.5,
                    "quadPoints": [quad, quad, quad, quad],
                }),
            )
        };
        let max_hl4 = limits::MARKUP_GEOMETRY_ITEMS / 4;
        let hls: Vec<Entity> = (0..=max_hl4).map(hl4).collect();
        assert_eq!(batches(&hls[..max_hl4], &[], &Map::new()).len(), 1);
        let split = batches(&hls, &[], &Map::new());
        assert_eq!(split.len(), 2);
        assert_eq!(
            (split[0].written.len(), split[1].written.len()),
            (max_hl4, 1)
        );

        // A single complex 50,000-point ink shape fits in one batch.
        let dense_ink = new_entity(
            Kind::Shape,
            "ink-50k",
            json!({
                "tool": "draw",
                "strokes": [vec![json!({"x": 0.1, "y": 0.2}); 50_000]],
                "strokeColor": "#111111",
                "strokeWidth": 2.0,
                "fill": null,
                "opacity": 1.0,
                "rect": {"left": 0.1, "top": 0.2, "width": 0.1, "height": 0.1},
            }),
        );
        assert_eq!(batches(&[dense_ink], &[], &Map::new()).len(), 1);

        // Deletions: 256 fit in one batch, 257 split 256 + 1 even with no written entities.
        let deletes: Vec<Target> = (1..=257).map(dummy_target).collect();
        assert_eq!(batches(&[], &deletes[..256], &Map::new()).len(), 1);
        let split = batches(&[], &deletes, &Map::new());
        assert_eq!(split.len(), 2);
        assert_eq!((split[0].deletes.len(), split[1].deletes.len()), (256, 1));

        // Edited saved notes cost 2 each (text + geometry): 128 fit, 129 split 128 + 1.
        let note_fields = json!({
            "contents": "edited", "color": "#ffcc00", "open": false,
            "position": {"left": 0.1, "top": 0.1, "width": 0.05, "height": 0.05},
        });
        let edited_notes: Vec<Entity> = (1..=129)
            .map(|i| saved_entity(Kind::Note, &format!("en-{i}"), i, note_fields.clone()))
            .collect();
        assert_eq!(batches(&edited_notes[..128], &[], &Map::new()).len(), 1);
        let split = batches(&edited_notes, &[], &Map::new());
        assert_eq!(split.len(), 2);
        assert_eq!((split[0].written.len(), split[1].written.len()), (128, 1));

        // Shared note-change cap: 255 deletes + 1 edited saved note (cost 2) splits so the note stays whole.
        let split = batches(&edited_notes[..1], &deletes[..255], &Map::new());
        assert_eq!(split.len(), 2);
        assert_eq!((split[0].deletes.len(), split[0].written.len()), (255, 0));
        assert_eq!((split[1].deletes.len(), split[1].written.len()), (0, 1));

        // New notes: 256 fit, 257 split 256 + 1.
        let new_notes: Vec<Entity> = (0..257)
            .map(|i| new_entity(Kind::Note, &format!("nn-{i}"), note_fields.clone()))
            .collect();
        assert_eq!(batches(&new_notes[..256], &[], &Map::new()).len(), 1);
        let split = batches(&new_notes, &[], &Map::new());
        assert_eq!(split.len(), 2);
        assert_eq!((split[0].written.len(), split[1].written.len()), (256, 1));

        // Text boxes: 256 fit, 257 split 256 + 1.
        let tb_fields = json!({
            "text": "hello", "fontSize": 12, "color": "#111827", "rotation": 0,
            "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.05},
        });
        let tbs: Vec<Entity> = (0..257)
            .map(|i| new_entity(Kind::TextBox, &format!("tb-{i}"), tb_fields.clone()))
            .collect();
        assert_eq!(batches(&tbs[..256], &[], &Map::new()).len(), 1);
        let split = batches(&tbs, &[], &Map::new());
        assert_eq!(split.len(), 2);
        assert_eq!((split[0].written.len(), split[1].written.len()), (256, 1));
    }

    #[test]
    fn batches_enforce_identity_report_item_and_byte_caps_and_split_large_metadata() {
        let shape_fields = json!({
            "tool": "rectangle", "strokeColor": "#2563eb", "strokeWidth": 2,
            "fill": null, "opacity": 1,
            "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.2},
        });
        // 4,096 new identities with compact ids (<= 13 bytes including `evb-shape:` prefix,
        // keeping the worst-case report under 256 KiB) fit in one batch; 4,097th splits.
        let mut mixed: Vec<Entity> = (0..256)
            .map(|i| {
                new_entity(
                    Kind::TextBox,
                    &format!("b{i:x}"),
                    json!({
                        "text": "x", "fontSize": 12, "color": "#111827", "rotation": 0,
                        "rect": {"left": 0.1, "top": 0.1, "width": 0.2, "height": 0.05},
                    }),
                )
            })
            .collect();
        mixed.extend(
            (0..3_841).map(|i| new_entity(Kind::Shape, &format!("{i:x}"), shape_fields.clone())),
        );
        assert_eq!(batches(&mixed[..4_096], &[], &Map::new()).len(), 1);
        let split = batches(&mixed, &[], &Map::new());
        assert_eq!(split.len(), 2);
        assert_eq!((split[0].written.len(), split[1].written.len()), (4_096, 1));

        // Long IDs hit the 256 KiB identity report byte cap well before 4,096 items.
        let long_shapes: Vec<Entity> = (0..2_000)
            .map(|i| {
                new_entity(
                    Kind::Shape,
                    &format!("long-{i:04}-{}", "x".repeat(120)),
                    shape_fields.clone(),
                )
            })
            .collect();
        let split = batches(&long_shapes, &[], &Map::new());
        assert!(split.len() >= 2);
        assert_eq!(
            split.iter().map(|b| b.written.len()).sum::<usize>(),
            long_shapes.len()
        );

        // Oversized pageLabels (> 2,048 ranges) and bookmarks (> 5,000 items) emit continuations.
        let ranges: Vec<Value> = (1..=2_050)
            .map(|p| json!({"startPage": p, "style": "D", "prefix": "", "startNumber": p}))
            .collect();
        let bookmarks: Vec<Value> = (0..5_002)
            .map(|i| json!({"title": format!("B{i}"), "pageIndex": 0, "items": []}))
            .collect();
        let mut metadata = Map::new();
        metadata.insert(
            "openingPage".into(),
            json!({"totalPages": 2_050, "pageIndex": 1}),
        );
        metadata.insert(
            "pageLabels".into(),
            json!({"totalPages": 2_050, "ranges": ranges}),
        );
        metadata.insert(
            "bookmarks".into(),
            json!({"totalPages": 2_050, "untitledLabel": "Untitled", "items": bookmarks}),
        );
        let split = batches(&[], &[], &metadata);
        assert_eq!(split.len(), 3);
        assert!(split[0].metadata.contains_key("openingPage"));
        assert!(!split[0].metadata.contains_key("continuation"));
        assert_eq!(
            split[0].metadata["pageLabels"]["ranges"]
                .as_array()
                .unwrap()
                .len(),
            limits::PAGE_LABEL_RANGES
        );
        assert_eq!(
            split[0].metadata["bookmarks"]["items"]
                .as_array()
                .unwrap()
                .len(),
            limits::BOOKMARK_ITEMS
        );
        assert_eq!(split[1].metadata["continuation"]["family"], "pageLabels");
        assert_eq!(
            split[1].metadata["pageLabels"]["ranges"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(split[2].metadata["continuation"]["family"], "bookmarks");
        assert_eq!(
            split[2].metadata["bookmarks"]["items"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn a_parse_reads_every_kind_with_its_object() {
        let entities: Vec<Entity> = parsed().iter().filter_map(from_parse).collect();
        let kinds: Vec<Kind> = entities.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            [
                Kind::Note,
                Kind::TextBox,
                Kind::Shape,
                Kind::Shape,
                Kind::TextMarkup
            ]
        );
        assert!(
            entities
                .iter()
                .all(|e| e.persisted_revision == 0 && !e.is_dirty())
        );
        let line = &entities[3];
        assert_eq!(line.identity.id, "evb-shape:anno_ink");
        assert_eq!(line.identity.pdf_ref.as_deref(), Some("17 0 R"));
        assert_eq!(line.fields["tool"], "draw");
        assert!(line.fields["strokes"].is_array());
        // Locked in the file: kept as such, so nothing changes it.
        let mut locked = parsed()
            .into_iter()
            .find(|entry| entry["kind"] == "note")
            .unwrap();
        locked["readOnly"] = json!(true);
        let locked = from_parse(&locked).unwrap();
        assert!(crate::pilot_edit::locked(&locked) && !movable(&locked));
        // A foreign record is not taken.
        assert!(
            from_parse(&json!({"kind": "foreign", "name": "x", "objectNumber": 3,
            "generationNumber": 0, "pageIndex": 0, "subtype": "Widget", "reason": "form"}))
            .is_none()
        );
    }

    #[test]
    fn saved_annotations_update_in_place_and_new_ones_create() {
        let mut entities: Vec<Entity> = parsed().iter().filter_map(from_parse).collect();
        let mut new_note = entities[0].clone();
        new_note.identity = Identity {
            id: "evb-new".into(),
            pdf_ref: None,
        };
        entities.push(new_note);
        let payload = payload(&entities, &[], &[page()]).unwrap();
        assert_eq!(payload["updates"][0]["objectNumber"], 5);
        assert_eq!(payload["geometryUpdates"][0]["markerRect"]["width"], 0.1);
        assert_eq!(payload["notes"][0]["stableKey"], "evb-new");
        assert_eq!(payload["textBoxes"][0]["annotationId"], "9 0 R");
        let rect = payload["textBoxes"][0]["rect"].as_array().unwrap();
        for (actual, expected) in rect.iter().zip([20., 20., 120., 60.]) {
            assert!((actual.as_f64().unwrap() - expected).abs() < 1e-9);
        }
        assert_eq!(payload["shapes"]["totalPages"], 1);
        assert_eq!(
            payload["shapes"]["shapes"][1]["stableKey"],
            "evb-shape:anno_ink"
        );
        assert_eq!(payload["markup"]["hints"][0]["annotationId"], "19 0 R");
        assert_eq!(payload["markup"]["hints"][0]["subtype"], "Underline");
    }

    #[test]
    fn a_move_stays_on_the_page_and_carries_the_points() {
        let entities: Vec<Entity> = parsed().iter().filter_map(from_parse).collect();
        let ink = &entities[3];
        let patch = moved(ink, 0.5, -0.1).unwrap();
        assert!((patch["rect"]["left"].as_f64().unwrap() - 0.7).abs() < 1e-9);
        assert!((patch["strokes"][0][0]["x"].as_f64().unwrap() - 0.7).abs() < 1e-9);
        assert!((patch["strokes"][0][0]["y"].as_f64().unwrap() - 0.4).abs() < 1e-9);
        assert!(
            moved(&entities[4], 0.1, 0.1).is_none(),
            "markup stays with its text"
        );
    }

    #[test]
    fn a_label_on_its_side_does_not_jump_when_it_moves_at_the_page_edge() {
        let left_after = |rotation: u16| {
            let label = new_entity(
                Kind::TextBox,
                "label",
                json!({
                    "text": "x", "rotation": rotation,
                    "rect": {"left": 0.813, "top": 0.4, "width": 0.333, "height": 0.025},
                }),
            );
            moved(&label, 0., 0.01).unwrap()["rect"]["left"]
                .as_f64()
                .unwrap()
        };
        assert_eq!(left_after(90), 0.813);
        assert_eq!(left_after(270), 0.813);
        assert!(
            (left_after(0) - 0.667).abs() < 1e-9,
            "an upright label stays on the page"
        );
    }

    #[test]
    fn bounded_annotation_parse_counts_the_whole_stream_and_honours_cancellation() {
        let header = json!({"format": "evb-pdf-annotation-parse", "schemaVersion": 1});
        let chunk = json!({"entries": parsed()});
        let stream = format!("{header}\n{chunk}\n");

        let stop = Stop::default();
        let (all, complete) = parse_bounded_stream(stream.as_bytes(), 2280, 5, &stop).unwrap();
        assert_eq!(all.len(), 5);
        assert!(complete.complete);
        assert_eq!(complete.scanned_page_count, 2280);
        assert!(complete.omissions.is_empty());

        let stream = format!("{stream}{chunk}\n");
        let (rec_limited, rec_inv) =
            parse_bounded_stream(stream.as_bytes(), 2280, 2, &stop).unwrap();
        assert_eq!(rec_limited.len(), 2);
        assert_eq!(rec_inv.total_records, 10);
        assert!(!rec_inv.complete);
        stop.stop();
        assert_eq!(
            parse_bounded_stream(stream.as_bytes(), 2280, 2, &stop)
                .unwrap_err()
                .code,
            "cancelled"
        );
        assert_eq!(rec_inv.omissions, vec![InventoryOmission::RecordCap]);
    }

    #[test]
    fn annotation_inventory_imports_more_than_10_000_records_completely() {
        let header = json!({"format": "evb-pdf-annotation-parse", "schemaVersion": 1});
        let count = 50_000usize;
        let scratch = Scratch::create().unwrap();
        let path = scratch.path().join("notes.jsonl");
        let mut file = std::io::BufWriter::new(File::create(&path).unwrap());
        writeln!(file, "{header}").unwrap();
        let text = "Review this passage against the next section. ".repeat(6);
        for page in 0..500 {
            let entries: Vec<Value> = (1..=100).map(|index| {
                let i = page * 100 + index;
                json!({
                    "kind": "note", "name": format!("note-{i}"), "pageIndex": page,
                    "objectNumber": i, "generationNumber": 0, "contents": text,
                    "replies": [{"contents": "Checked the cross-reference.", "author": "Reader"}],
                    "position": {"left": 0.1, "top": 0.2, "width": 0.1, "height": 0.1},
                    "color": "#ffdd00", "open": false
                })
            }).collect();
            writeln!(file, "{}", json!({"entries": entries})).unwrap();
        }
        drop(file);
        let (entities, inventory) = parse_bounded_stream(
            BufReader::new(File::open(path).unwrap()),
            500,
            MAX_ANNOTATION_RECORDS,
            &Stop::default(),
        )
        .unwrap();
        eprintln!(
            "retained annotation payload: {} bytes",
            entities.iter().map(retained_bytes).sum::<usize>()
        );
        assert_eq!(entities.len(), count);
        assert_eq!(entities[count - 1].fields["contents"], text);
        assert!(inventory.complete);
        assert_eq!(inventory.total_records, count);
        assert!(inventory.omissions.is_empty());
    }

    #[test]
    fn annotation_inventory_limits_nested_payload_before_record_count() {
        use std::io::Read;
        let header = b"{\"format\":\"evb-pdf-annotation-parse\",\"schemaVersion\":1}\n";
        let chunk = format!(
            "{}\n",
            json!({"entries": [
                {"kind":"note","name":"note-unique-id","objectNumber":1,"generationNumber":0,"pageIndex":0,
                 "replies":[{"contents":"a".repeat(512 * 1024)}]},
                {"kind":"stamp","name":"stamp-unique-id","objectNumber":2,"generationNumber":0,"pageIndex":0,
                 "image":{"dataBase64":"b".repeat(512 * 1024)}}
            ]})
        );
        let scratch = Scratch::create().unwrap();
        let path = scratch.path().join("payload.jsonl");
        let mut file = File::create(&path).unwrap();
        for index in 0..130 {
            file.write_all(chunk.replace("unique-id", &index.to_string()).as_bytes())
                .unwrap();
        }
        drop(file);
        let stream = header.as_slice().chain(File::open(path).unwrap());
        let (entities, inventory) = parse_bounded_stream(
            BufReader::new(stream),
            1,
            MAX_ANNOTATION_RECORDS,
            &Stop::default(),
        )
        .unwrap();
        assert_eq!(inventory.total_records, 260);
        assert!(!inventory.complete);
        assert_eq!(inventory.omissions, [InventoryOmission::RecordCap]);
        assert!(!entities.is_empty() && entities.len() < 256);
    }
}
