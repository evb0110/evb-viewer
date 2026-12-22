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
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};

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

/// Maximum annotation entities imported during background annotation import on open (ED-36).
pub const MAX_ANNOTATION_RECORDS: usize = 10_000;

/// Why a background annotation import stopped short of the whole document (`TAnnotationInventoryOmission`, ED-36).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InventoryOmission {
    RecordCap,
    DocumentParseFailure,
    Cancelled,
}

impl InventoryOmission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RecordCap => "record-cap",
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
}

impl AnnotationInventory {
    pub fn interrupted(total_page_count: usize, omission: InventoryOmission) -> Self {
        Self {
            complete: false,
            omissions: vec![omission],
            scanned_page_count: 0,
            total_records: 0,
            total_page_count,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "complete": self.complete,
            "omissions": self.omissions.iter().map(|o| o.as_str()).collect::<Vec<_>>(),
            "scannedPageCount": self.scanned_page_count,
            "totalPageCount": self.total_page_count,
            "totalRecords": self.total_records,
        })
    }
}

/// Every annotation the bytes at `path` hold that an editor can take, in page order. Foreign records
/// (widgets, links, unsupported subtypes) are not read; the writers leave them as they are.
pub(super) fn read(path: &Path) -> Result<Vec<Entity>, Error> {
    let scratch = Scratch::create()?;
    let result = engine::run(&[path], &scratch, annotation_job())?;
    let output = result
        .output
        .ok_or_else(|| Error::new("protocol", "Missing annotation parse"))?;
    parse_bounded_stream(
        BufReader::new(File::open(output)?),
        0,
        usize::MAX,
        &Stop::default(),
    )
    .map(|(entities, _)| entities)
}

fn annotation_job() -> Value {
    json!({"kind": "pdf-operation", "options": {"operation": "parseAnnotationsToSink"}})
}

fn cancelled() -> Error {
    Error::new("cancelled", "Annotation read cancelled")
}

/// Read the catalog and one complete annotation stream in the same cancellable
/// task. The parser resolves duplicate names and replies across all pages.
pub(crate) fn read_inventory(
    path: &Path,
    total_pages: usize,
    owner: jobs::OwnerId,
    stop: &Stop,
    max_records: usize,
) -> Result<(Vec<Entity>, AnnotationInventory, Metadata), Error> {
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
        jobs::app()?
            .run(spec, stop, &mut |_, _| {})
            .map_err(|error| error.unwrap_or_else(cancelled))
    };
    // An unreadable catalog must remain unavailable for editing.
    let metadata = run(super::metadata::catalog_job())
        .and_then(|(_, report)| super::metadata::from_report(&report, total_pages as u32))
        .unwrap_or_default();
    let (output, _) = run(annotation_job())?;
    let output = output.ok_or_else(|| Error::new("protocol", "Missing annotation parse"))?;
    let (entities, inventory) = parse_bounded_stream(
        BufReader::new(File::open(&output.path)?),
        total_pages,
        max_records,
        stop,
    )?;
    Ok((entities, inventory, metadata))
}

fn parse_bounded_stream(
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
    let mut entities = Vec::new();
    let mut total_records = 0;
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
            if entities.len() < max_records {
                entities.push(entity);
            }
        }
    }
    let complete = total_records <= max_records;
    let inventory = AnnotationInventory {
        complete,
        omissions: if complete {
            Vec::new()
        } else {
            vec![InventoryOmission::RecordCap]
        },
        scanned_page_count: total_page_count,
        total_page_count,
        total_records,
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
    let object_number = entry.get("objectNumber")?.as_u64()?;
    let generation = entry.get("generationNumber")?.as_u64()?;
    if name.is_empty() || object_number == 0 {
        return None;
    }
    let take = |key: &str| entry.get(key).cloned().unwrap_or(Value::Null);
    let mut fields = Map::new();
    let mut put = |key: &str, value: Value| {
        fields.insert(key.to_owned(), value);
    };
    put("createdAt", take("createdAt"));
    put("modifiedAt", take("modifiedAt"));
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
            pdf_ref: Some(format!("{object_number} {generation} R")),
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
        fields,
    })
}

/// `#rrggbb` as the text box writer's RGB triple.
pub(crate) fn rgb(value: Option<&Value>) -> Option<[u8; 3]> {
    let s = value?.as_str()?.strip_prefix('#')?;
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(s, 16).ok()?.to_be_bytes();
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
    if image["kind"] != "raster" {
        return Err(Error::new(
            "image",
            "The image's bytes are no longer available. It stays unsaved.",
        ));
    }
    for key in ["mimeType", "byteLength", "sha256"] {
        record[key] = image[key].clone();
    }
    record["bytesBase64"] = image["dataBase64"].clone();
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
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Target {
    pub(super) page_index: u32,
    pub(super) object_number: u32,
    pub(super) generation_number: u16,
}

/// The engine counts collection entries, including every stroke and point, per request
/// (`count_native_mutation_items`). Keep an annotation whole, even when the engine must
/// reject an oversized individual shape. Only the first request carries the catalog and deletes.
pub(super) fn batch<'a>(
    written: &'a [Entity],
    deletes: &[Target],
    metadata: &Map<String, Value>,
) -> (&'a [Entity], &'a [Entity]) {
    const COLLECTION_ITEMS: usize = 100_000;
    fn bookmarks(tree: &Value) -> usize {
        tree["items"].as_array().map_or(0, |items| {
            items.len() + items.iter().map(bookmarks).sum::<usize>()
        })
    }
    let mut items = deletes.len()
        + usize::from(metadata.contains_key("openingPage"))
        + metadata.get("bookmarks").map_or(0, bookmarks)
        + metadata
            .get("pageLabels")
            .and_then(|v| v["ranges"].as_array())
            .map_or(0, Vec::len);
    for (i, entity) in written.iter().enumerate() {
        let array = |key: &str| entity.fields.get(key).and_then(Value::as_array);
        let cost = match entity.kind {
            Kind::Shape => {
                let strokes = array("strokes").into_iter().flatten();
                1 + array("points").map_or(0, Vec::len)
                    + strokes
                        .map(|s| 1 + s.as_array().map_or(0, Vec::len))
                        .sum::<usize>()
            }
            Kind::TextMarkup => 1 + array("quadPoints").map_or(0, Vec::len),
            Kind::Note if entity.identity.pdf_ref.is_some() => 2, // text and geometry
            _ => 1,
        };
        if items > 0 && items + cost > COLLECTION_ITEMS {
            return written.split_at(i);
        }
        items += cost;
    }
    (written, &[])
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
    (takes && entity.fields.get(key) != Some(value))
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
pub(crate) fn moved(entity: &Entity, dx: f64, dy: f64) -> Option<Map<String, Value>> {
    if !movable(entity) {
        return None;
    }
    let bounds = bounds(entity)?;
    let (dx, dy) = clamp_delta(bounds, (dx, dy));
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
    fn ink_batches_count_both_point_lists_and_keep_whole_strokes() {
        let mut ink = from_parse(&parsed()[3]).unwrap();
        // A recovered Ink can carry the first stroke in both points and strokes.
        // Each shape uses 1 + 9,999 + 1 + 9,999 entries in the engine's collection.
        let points = Value::Array(vec![json!({"x": 0.5, "y": 0.5}); 9_999]);
        ink.fields.insert("points".into(), points.clone());
        ink.fields
            .insert("strokes".into(), Value::Array(vec![points]));
        let entities = vec![ink; 6];
        let (first, rest) = batch(&entities, &[], &Map::new());
        assert_eq!((first.len(), rest.len()), (5, 1));

        let mut metadata = Map::new();
        metadata.insert(
            "openingPage".into(),
            json!({"totalPages": 1, "pageIndex": 0}),
        );
        let (first, rest) = batch(&entities, &[], &metadata);
        assert_eq!((first.len(), rest.len()), (4, 2));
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
}
