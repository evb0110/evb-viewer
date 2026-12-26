use super::external_tool;
use super::requests::{self, Op, Reply};

use lopdf::{Dictionary, Document, Object, ObjectId};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use unicode_normalization::UnicodeNormalization;

const MODIFIED_AT: &str = "D:20260831120000Z";
const EDITED_NOTE_TEXT: &str = "Cafe\u{301} note";
const EDITED_HIGHLIGHT_COLOR: &str = "#123456";
const EDITED_SHAPE_COLOR: &str = "#224466";
const GEOMETRY_QUANTUM: f64 = 10_000.0;
const MAX_REFERENCE_DEPTH: usize = 64;
const LEGACY_MARKER_MAX_NORMALIZED_SIZE: f64 = 0.020_000_000_1;
const INTEROP_REQUIRED_KINDS: [&str; 5] = ["highlight", "note", "shape", "stamp", "text-box"];
const INTEROP_REQUIRED_CASES: [&str; 8] = [
    "nativeText",
    "legacyFreeTextPopup",
    "replyChain",
    "unknownVendorKey",
    "missingName",
    "richText",
    "appearance",
    "reviewState",
];

#[derive(Clone)]
struct FixtureSource {
    label: String,
    bytes: Vec<u8>,
    preserved_keys: Vec<String>,
    declared_kinds: Vec<String>,
}

struct TempPaths {
    root: PathBuf,
    pdf: PathBuf,
    parse_before: PathBuf,
    parse_after: PathBuf,
    mutations: PathBuf,
    image: PathBuf,
}

impl TempPaths {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after the Unix epoch")
            .as_nanos();
        let short_label = Path::new(label)
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or(label);
        let root = std::env::temp_dir().join(format!(
            "evb-pdf-page-ops-annotation-round-trip-{}-{nonce}",
            sanitize_label(short_label)
        ));
        fs::create_dir_all(&root).expect("temporary round-trip directory should be created");
        Self {
            pdf: root.join("fixture.pdf"),
            parse_before: root.join("before.jsonl"),
            parse_after: root.join("after.jsonl"),
            mutations: root.join("mutations.json"),
            image: root.join("stamp.jpg"),
            root,
        }
    }
}

impl Drop for TempPaths {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn sanitize_label(label: &str) -> String {
    label
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
struct Rect {
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
}

impl Rect {
    fn width(self) -> f64 {
        self.x2 - self.x1
    }

    fn height(self) -> f64 {
        self.y2 - self.y1
    }
}

fn object_f64(document: &Document, object: &Object) -> Option<f64> {
    match resolved(document, object)? {
        Object::Integer(value) => Some(*value as f64),
        Object::Real(value) => Some(f64::from(*value)),
        _ => None,
    }
}

fn resolved<'a>(document: &'a Document, object: &'a Object) -> Option<&'a Object> {
    let mut current = object;
    for _ in 0..MAX_REFERENCE_DEPTH {
        let Object::Reference(object_id) = current else {
            return Some(current);
        };
        current = document.get_object(*object_id).ok()?;
    }
    None
}

fn object_rect(document: &Document, object: &Object) -> Option<Rect> {
    let values = resolved(document, object)?.as_array().ok()?;
    if values.len() != 4 {
        return None;
    }
    Some(Rect {
        x1: object_f64(document, &values[0])?,
        y1: object_f64(document, &values[1])?,
        x2: object_f64(document, &values[2])?,
        y2: object_f64(document, &values[3])?,
    })
}

fn inherited_page_value<'a>(
    document: &'a Document,
    page_id: ObjectId,
    key: &[u8],
) -> Option<&'a Object> {
    let mut current = Some(page_id);
    for _ in 0..MAX_REFERENCE_DEPTH {
        let object_id = current?;
        let dictionary = document.get_dictionary(object_id).ok()?;
        if let Ok(value) = dictionary.get(key) {
            return resolved(document, value);
        }
        current = dictionary
            .get(b"Parent")
            .ok()
            .and_then(|value| value.as_reference().ok());
    }
    None
}

fn page_view(document: &Document, page_index: u64) -> Rect {
    let page_id = *document
        .get_pages()
        .get(&(u32::try_from(page_index + 1).expect("page index should fit")))
        .expect("fixture page should exist");
    let media_box = object_rect(
        document,
        inherited_page_value(document, page_id, b"MediaBox")
            .expect("fixture page should have a MediaBox"),
    )
    .expect("fixture MediaBox should be rectangular");
    let Some(crop_box) = inherited_page_value(document, page_id, b"CropBox")
        .and_then(|value| object_rect(document, value))
    else {
        return media_box;
    };
    let clipped = Rect {
        x1: media_box.x1.max(crop_box.x1),
        y1: media_box.y1.max(crop_box.y1),
        x2: media_box.x2.min(crop_box.x2),
        y2: media_box.y2.min(crop_box.y2),
    };
    if clipped.width() > 0.0 && clipped.height() > 0.0 {
        clipped
    } else {
        media_box
    }
}

fn page_rotation(document: &Document, page_index: u64) -> i64 {
    let page_id = *document
        .get_pages()
        .get(&(u32::try_from(page_index + 1).expect("page index should fit")))
        .expect("fixture page should exist");
    inherited_page_value(document, page_id, b"Rotate")
        .and_then(|value| object_f64(document, value))
        .unwrap_or(0.0)
        .round() as i64
}

fn marker_rect_from_pdf(rect: Rect, page: Rect, rotation: i64) -> [f64; 4] {
    let rotation = rotation.rem_euclid(360);
    match rotation {
        90 => [
            (rect.y1 - page.y1) / page.height(),
            (rect.x1 - page.x1) / page.width(),
            rect.height() / page.height(),
            rect.width() / page.width(),
        ],
        180 => [
            1.0 - (rect.x2 - page.x1) / page.width(),
            (rect.y1 - page.y1) / page.height(),
            rect.width() / page.width(),
            rect.height() / page.height(),
        ],
        270 => [
            1.0 - (rect.y2 - page.y1) / page.height(),
            1.0 - (rect.x2 - page.x1) / page.width(),
            rect.height() / page.height(),
            rect.width() / page.width(),
        ],
        _ => [
            (rect.x1 - page.x1) / page.width(),
            1.0 - (rect.y2 - page.y1) / page.height(),
            rect.width() / page.width(),
            rect.height() / page.height(),
        ],
    }
}

fn annotation_rect(document: &Document, dictionary: &Dictionary) -> Rect {
    object_rect(
        document,
        dictionary
            .get(b"Rect")
            .expect("annotation should have a Rect"),
    )
    .expect("annotation Rect should be numeric")
}

fn pdf_ref(object_id: ObjectId) -> String {
    if object_id.1 == 0 {
        format!("{}R", object_id.0)
    } else {
        format!("{}R{}", object_id.0, object_id.1)
    }
}

fn parsed_object_id(entry: &Value) -> ObjectId {
    (
        u32::try_from(entry["objectNumber"].as_u64().expect("object number"))
            .expect("object number should fit"),
        u16::try_from(
            entry["generationNumber"]
                .as_u64()
                .expect("generation number"),
        )
        .expect("generation number should fit"),
    )
}

fn parsed_kind(entry: &Value) -> &str {
    entry["kind"].as_str().expect("parse entry kind")
}

fn parsed_name(entry: &Value) -> &str {
    entry["name"].as_str().expect("parse entry name")
}

fn parsed_page_index(entry: &Value) -> u64 {
    entry["pageIndex"].as_u64().expect("parse page index")
}

fn find_entry<'a>(entries: &'a [Value], kind: &str) -> Option<&'a Value> {
    entries.iter().find(|entry| parsed_kind(entry) == kind)
}

fn parse_rgb(value: &str) -> [u8; 3] {
    let value = value.strip_prefix('#').expect("parser colors are hex");
    assert_eq!(value.len(), 6, "parser colors should have six digits");
    [
        u8::from_str_radix(&value[0..2], 16).expect("red channel"),
        u8::from_str_radix(&value[2..4], 16).expect("green channel"),
        u8::from_str_radix(&value[4..6], 16).expect("blue channel"),
    ]
}

fn canonical_color(value: &Value) -> Value {
    match value {
        Value::String(value) => {
            Value::Array(parse_rgb(value).into_iter().map(Value::from).collect())
        }
        Value::Null => Value::Null,
        _ => panic!("annotation color should be a hex string or null"),
    }
}

fn shift_pdf_rect(rect: Rect, page: Rect) -> Rect {
    let dx = (page.width() * 0.01).max(1.0);
    let dy = (page.height() * 0.01).max(1.0);
    let shifted_x = if rect.x2 + dx <= page.x2 {
        dx
    } else if rect.x1 - dx >= page.x1 {
        -dx
    } else {
        0.0
    };
    let shifted_y = if rect.y2 + dy <= page.y2 {
        dy
    } else if rect.y1 - dy >= page.y1 {
        -dy
    } else {
        0.0
    };
    let shifted = Rect {
        x1: rect.x1 + shifted_x,
        y1: rect.y1 + shifted_y,
        x2: rect.x2 + shifted_x,
        y2: rect.y2 + shifted_y,
    };
    assert!(
        shifted.x1 != rect.x1 || shifted.y1 != rect.y1,
        "text-box fixture must leave room for a move"
    );
    shifted
}

fn page_annotation_dicts(document: &Document) -> BTreeMap<ObjectId, Dictionary> {
    let mut result = BTreeMap::new();
    for page_id in document.get_pages().values().copied() {
        let Some(annots) = document
            .get_dictionary(page_id)
            .ok()
            .and_then(|page| page.get(b"Annots").ok())
            .and_then(|value| resolved(document, value))
            .and_then(|value| value.as_array().ok())
        else {
            continue;
        };
        for object in annots {
            let Ok(object_id) = object.as_reference() else {
                continue;
            };
            if let Ok(dictionary) = document.get_dictionary(object_id) {
                result.insert(object_id, dictionary.clone());
            }
        }
    }
    result
}

fn decode_hex(source: &str) -> Vec<u8> {
    let bytes = source
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect::<Vec<_>>();
    assert_eq!(bytes.len() % 2, 0, "hex fixture should contain whole bytes");
    bytes
        .chunks_exact(2)
        .map(|pair| {
            let high = (pair[0] as char)
                .to_digit(16)
                .expect("hex fixture should use hexadecimal digits");
            let low = (pair[1] as char)
                .to_digit(16)
                .expect("hex fixture should use hexadecimal digits");
            ((high << 4) | low) as u8
        })
        .collect()
}

fn crate_fixture_sources() -> Vec<FixtureSource> {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut paths = fs::read_dir(&directory)
        .expect("crate fixture directory should exist")
        .map(|entry| entry.expect("fixture directory entry").path())
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("hex"))
        .collect::<Vec<_>>();
    paths.sort();
    paths
        .into_iter()
        .map(|path| FixtureSource {
            label: path.display().to_string(),
            bytes: decode_hex(&fs::read_to_string(&path).expect("hex fixture should be readable")),
            preserved_keys: Vec::new(),
            declared_kinds: Vec::new(),
        })
        .collect()
}

fn manifest_preserved_keys(entry: &Value) -> Vec<String> {
    match entry.get("preservedKeys") {
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .expect("preserved key should be a string")
                    .to_string()
            })
            .collect(),
        Some(Value::Object(values)) => values.keys().cloned().collect(),
        Some(Value::Null) | None => Vec::new(),
        Some(_) => panic!("manifest preservedKeys should be an array or object"),
    }
}

fn interop_fixture_sources() -> Vec<FixtureSource> {
    let directory = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/electron/interop"
    ));
    assert!(
        directory.is_dir(),
        "required interop annotation corpus directory is missing: {}",
        directory.display()
    );
    let manifest_path = directory.join("corpus-manifest.json");
    assert!(
        manifest_path.is_file(),
        "required interop annotation corpus manifest is missing: {}",
        manifest_path.display()
    );
    let manifest: Value = serde_json::from_slice(
        &fs::read(&manifest_path).expect("interop corpus manifest should be readable"),
    )
    .expect("interop corpus manifest should be valid JSON");
    let entries = manifest["entries"]
        .as_array()
        .expect("interop corpus manifest should have an entries array");
    assert!(
        !entries.is_empty(),
        "required interop annotation corpus manifest has no entries"
    );
    let declared_kinds = manifest["requiredKinds"]
        .as_array()
        .expect("interop corpus manifest should have requiredKinds")
        .iter()
        .map(|kind| {
            kind.as_str()
                .expect("required interop kind should be a string")
                .to_string()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        declared_kinds,
        INTEROP_REQUIRED_KINDS
            .into_iter()
            .map(str::to_string)
            .collect::<BTreeSet<_>>(),
        "required interop manifest must declare all five canonical kinds"
    );
    let required_cases = manifest["requiredCases"]
        .as_object()
        .expect("interop corpus manifest should have requiredCases");
    for case in INTEROP_REQUIRED_CASES {
        assert_eq!(
            required_cases.get(case),
            Some(&Value::Bool(true)),
            "required interop manifest must cover scenario case {case}"
        );
    }
    assert!(
        entries
            .iter()
            .all(|entry| entry["status"].as_str() == Some("ready")),
        "required interop corpus cannot contain non-ready entries"
    );
    let ready = entries
        .iter()
        .filter(|entry| entry["status"].as_str() == Some("ready"))
        .collect::<Vec<_>>();
    assert!(
        !ready.is_empty(),
        "required interop annotation corpus manifest has no ready entries"
    );
    ready
        .into_iter()
        .map(|entry| {
            let inventory = entry["subtypes"]
                .as_array()
                .expect("ready interop entry should have a subtype inventory");
            assert!(
                !inventory.is_empty(),
                "ready interop entry should have a non-empty subtype inventory"
            );
            let declared_kinds: Vec<String> = entry["kinds"]
                .as_array()
                .expect("ready interop entry should have a kinds inventory")
                .iter()
                .map(|kind| {
                    kind.as_str()
                        .expect("interop kind should be a string")
                        .to_string()
                })
                .collect();
            assert!(
                !declared_kinds.is_empty(),
                "ready interop entry should have a non-empty kind inventory"
            );
            let relative = ["file", "path", "fixture", "filename"]
                .into_iter()
                .find_map(|key| entry.get(key).and_then(Value::as_str))
                .expect("ready interop entry should name a fixture file");
            let relative_path = Path::new(relative);
            assert!(
                !relative_path.is_absolute()
                    && !relative_path
                        .components()
                        .any(|component| matches!(component, std::path::Component::ParentDir)),
                "interop fixture path must stay inside its corpus directory: {relative}"
            );
            let path = directory.join(relative_path);
            assert!(
                path.is_file(),
                "ready interop fixture is missing: {}",
                path.display()
            );
            FixtureSource {
                label: path.display().to_string(),
                bytes: fs::read(&path).expect("interop fixture should be readable"),
                preserved_keys: manifest_preserved_keys(entry),
                declared_kinds,
            }
        })
        .collect()
}

fn run_parse(input: &Path, output: &Path) -> Vec<Value> {
    let result = requests::run(
        Op::ParseAnnotationsToSink,
        &[input],
        Some(output),
        0,
        &[],
        MODIFIED_AT.as_bytes(),
    );
    assert_success(result, "parse-annotations");
    let lines = fs::read_to_string(output).expect("parse sidecar should be readable");
    let mut lines = lines.lines();
    let header: Value = serde_json::from_str(lines.next().expect("parse sidecar header"))
        .expect("parse sidecar header should be JSON");
    assert_eq!(header["format"], "evb-pdf-annotation-parse");
    assert_eq!(header["schemaVersion"], 1);
    let mut entries = Vec::new();
    for line in lines {
        let chunk: Value = serde_json::from_str(line).expect("parse chunk should be JSON");
        entries.extend(
            chunk["entries"]
                .as_array()
                .expect("parse chunk should contain entries")
                .iter()
                .cloned(),
        );
    }
    entries
}

fn assert_success(output: Reply, operation: &str) {
    assert!(
        output.is_ok(),
        "{operation} failed: {}",
        String::from_utf8_lossy(&output.error)
    );
}

fn write_mutations(paths: &TempPaths, mutations: &Value) {
    fs::write(
        &paths.mutations,
        serde_json::to_vec_pretty(mutations).expect("mutations should serialize"),
    )
    .expect("mutation sidecar should be writable");
}

fn run_save(paths: &TempPaths) {
    let result = requests::mutations(&paths.pdf, &paths.pdf, &paths.mutations, MODIFIED_AT, None);
    assert_success(result, "save-mutations");
}

fn normalized_text(value: &Value) -> Value {
    value
        .as_str()
        .map(|value| Value::String(value.nfc().collect()))
        .unwrap_or_else(|| value.clone())
}

fn quantize(value: f64) -> f64 {
    (value * GEOMETRY_QUANTUM).round() / GEOMETRY_QUANTUM
}

fn rounded_opacity(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn canonical_number(value: &Value) -> Value {
    Value::from(quantize(value.as_f64().expect("canonical number")))
}

fn canonical_rect(value: &Value) -> Value {
    let object = value.as_object().expect("canonical rectangle object");
    json!({
        "left": quantize(object["left"].as_f64().expect("rectangle left")),
        "top": quantize(object["top"].as_f64().expect("rectangle top")),
        "width": quantize(object["width"].as_f64().expect("rectangle width")),
        "height": quantize(object["height"].as_f64().expect("rectangle height")),
    })
}

fn canonical_point(value: &Value) -> Value {
    let object = value.as_object().expect("canonical point object");
    json!({
        "x": quantize(object["x"].as_f64().expect("point x")),
        "y": quantize(object["y"].as_f64().expect("point y")),
    })
}

fn canonical_optional_points(value: &Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.iter().map(canonical_point).collect()),
        Value::Null => Value::Null,
        _ => panic!("shape points should be an array or null"),
    }
}

fn canonical_optional_strokes(value: &Value) -> Value {
    match value {
        Value::Array(strokes) => Value::Array(
            strokes
                .iter()
                .map(|stroke| {
                    Value::Array(
                        stroke
                            .as_array()
                            .expect("shape stroke should be an array")
                            .iter()
                            .map(canonical_point)
                            .collect(),
                    )
                })
                .collect(),
        ),
        Value::Null => Value::Null,
        _ => panic!("shape strokes should be an array or null"),
    }
}

fn canonical_entry(entry: &Value) -> Value {
    let kind = parsed_kind(entry);
    let mut result = Map::new();
    result.insert("kind".to_string(), Value::String(kind.to_string()));
    match kind {
        "text-box" => {
            result.insert("pageIndex".to_string(), entry["pageIndex"].clone());
            result.insert("author".to_string(), normalized_text(&entry["author"]));
            result.insert("text".to_string(), normalized_text(&entry["text"]));
            result.insert("rect".to_string(), canonical_rect(&entry["rect"]));
            result.insert(
                "rotation".to_string(),
                Value::from(entry["rotation"].as_f64().expect("annotation rotation")),
            );
            result.insert("fontSize".to_string(), canonical_number(&entry["fontSize"]));
            result.insert("color".to_string(), canonical_color(&entry["color"]));
        }
        "note" => {
            result.insert("pageIndex".to_string(), entry["pageIndex"].clone());
            result.insert("author".to_string(), normalized_text(&entry["author"]));
            result.insert("position".to_string(), canonical_rect(&entry["position"]));
            result.insert("contents".to_string(), normalized_text(&entry["contents"]));
            result.insert("color".to_string(), canonical_color(&entry["color"]));
            result.insert("open".to_string(), entry["open"].clone());
        }
        "highlight" => {
            result.insert("pageIndex".to_string(), entry["pageIndex"].clone());
            result.insert("author".to_string(), normalized_text(&entry["author"]));
            result.insert("subtype".to_string(), entry["subtype"].clone());
            result.insert(
                "quadPoints".to_string(),
                Value::Array(
                    entry["quadPoints"]
                        .as_array()
                        .expect("highlight quad points")
                        .iter()
                        .map(canonical_rect)
                        .collect(),
                ),
            );
            result.insert("color".to_string(), canonical_color(&entry["color"]));
            result.insert(
                "opacity".to_string(),
                Value::from(rounded_opacity(
                    entry["opacity"].as_f64().expect("highlight opacity"),
                )),
            );
            result.insert("contents".to_string(), normalized_text(&entry["contents"]));
        }
        "stamp" => {
            result.insert("pageIndex".to_string(), entry["pageIndex"].clone());
            result.insert("author".to_string(), normalized_text(&entry["author"]));
            result.insert("rect".to_string(), canonical_rect(&entry["rect"]));
            result.insert(
                "rotation".to_string(),
                Value::from(entry["rotation"].as_f64().expect("annotation rotation")),
            );
            let image = entry["image"].as_object().expect("stamp image");
            result.insert(
                "image".to_string(),
                json!({
                    "byteLength": image["byteLength"].clone(),
                    "sha256": image["sha256"].clone(),
                }),
            );
        }
        "shape" => {
            result.insert("pageIndex".to_string(), entry["pageIndex"].clone());
            result.insert("author".to_string(), normalized_text(&entry["author"]));
            result.insert("pdfSubtype".to_string(), entry["pdfSubtype"].clone());
            result.insert("type".to_string(), entry["type"].clone());
            for key in ["x", "y", "width", "height", "x2", "y2"] {
                result.insert(
                    key.to_string(),
                    if entry[key].is_null() {
                        Value::Null
                    } else {
                        canonical_number(&entry[key])
                    },
                );
            }
            result.insert("color".to_string(), canonical_color(&entry["color"]));
            result.insert(
                "fillColor".to_string(),
                canonical_color(&entry["fillColor"]),
            );
            result.insert(
                "opacity".to_string(),
                Value::from(rounded_opacity(
                    entry["opacity"].as_f64().expect("shape opacity"),
                )),
            );
            result.insert(
                "strokeWidth".to_string(),
                canonical_number(&entry["strokeWidth"]),
            );
            result.insert(
                "points".to_string(),
                canonical_optional_points(&entry["points"]),
            );
            result.insert(
                "strokes".to_string(),
                canonical_optional_strokes(&entry["strokes"]),
            );
            result.insert(
                "lineStartStyle".to_string(),
                entry["lineStartStyle"].clone(),
            );
            result.insert("lineEndStyle".to_string(), entry["lineEndStyle"].clone());
        }
        "foreign" => {
            result.insert("subtype".to_string(), entry["subtype"].clone());
        }
        _ => panic!("unknown parser entry kind: {kind}"),
    }
    Value::Object(result)
}

fn canonical_entries(entries: &[Value]) -> BTreeMap<String, Value> {
    let mut result = BTreeMap::new();
    for entry in entries {
        let key = format!("{}:{}", parsed_kind(entry), parsed_name(entry));
        assert!(
            result.insert(key.clone(), canonical_entry(entry)).is_none(),
            "duplicate parsed annotation identity: {key}"
        );
    }
    result
}

#[derive(Default)]
struct Edit {
    object_id: ObjectId,
    kind: &'static str,
    expected_rect: Option<Value>,
    expected_position: Option<Value>,
    expected_color: Option<&'static str>,
    expected_contents: Option<&'static str>,
    expected_rotation: Option<i64>,
    expected_opacity: Option<f64>,
    expected_stroke_width: Option<f64>,
    allowed_keys: BTreeSet<Vec<u8>>,
}

fn apply_expected_edit(entries: &mut [Value], edit: &Edit) {
    let entry = entries
        .iter_mut()
        .find(|entry| parsed_object_id(entry) == edit.object_id)
        .expect("edited annotation should remain in parse output");
    assert_eq!(parsed_kind(entry), edit.kind);
    if let Some(rect) = &edit.expected_rect {
        match edit.kind {
            "text-box" | "stamp" => entry["rect"] = rect.clone(),
            _ => panic!("unexpected rectangle edit kind"),
        }
    }
    if let Some(position) = &edit.expected_position {
        entry["position"] = position.clone();
    }
    if let Some(color) = edit.expected_color {
        if !matches!(edit.kind, "highlight" | "shape") {
            panic!("unexpected color edit kind");
        }
        entry["color"] = Value::String(color.to_string());
    }
    if let Some(contents) = edit.expected_contents {
        entry["contents"] = Value::String(contents.to_string());
    }
    if let Some(rotation) = edit.expected_rotation {
        entry["rotation"] = Value::from(rotation);
    }
    if let Some(opacity) = edit.expected_opacity {
        entry["opacity"] = Value::from(opacity);
    }
    if let Some(stroke_width) = edit.expected_stroke_width {
        entry["strokeWidth"] = Value::from(stroke_width);
    }
}

fn empty_mutations() -> Value {
    json!({
        "updates": [],
        "freeTextNotes": [],
        "textBoxes": [],
        "deletes": [],
        "placedImages": [],
    })
}

fn expected_rect_value(rect: [f64; 4]) -> Value {
    json!({
        "left": rect[0],
        "top": rect[1],
        "width": rect[2],
        "height": rect[3],
    })
}

fn is_legacy_marker(document: &Document, entry: &Value, dictionary: &Dictionary) -> bool {
    if dictionary
        .get(b"Subtype")
        .ok()
        .and_then(|value| value.as_name().ok())
        != Some(b"FreeText")
        || dictionary.get(b"Popup").is_err()
    {
        return false;
    }
    let position = entry["position"].as_object().expect("note position");
    let width = position["width"].as_f64().expect("marker width");
    let height = position["height"].as_f64().expect("marker height");
    if width > LEGACY_MARKER_MAX_NORMALIZED_SIZE || height > LEGACY_MARKER_MAX_NORMALIZED_SIZE {
        return false;
    }
    let Some(appearance) = dictionary
        .get(b"AP")
        .ok()
        .and_then(|value| resolved(document, value))
        .and_then(|value| value.as_dict().ok())
        .and_then(|appearance| appearance.get(b"N").ok())
        .and_then(|value| resolved(document, value))
        .and_then(|value| value.as_stream().ok())
    else {
        return false;
    };
    appearance.content.is_empty()
}

fn push_json_array(parent: &mut Value, key: &str, value: Value) {
    parent[key]
        .as_array_mut()
        .expect("mutation collection should be an array")
        .push(value);
}

fn build_shape_mutation(entry: &Value, object_id: ObjectId, page_count: usize) -> Value {
    let mut shape = json!({
        "type": entry["type"].clone(),
        "pageIndex": entry["pageIndex"].clone(),
        "x": entry["x"].clone(),
        "y": entry["y"].clone(),
        "width": entry["width"].clone(),
        "height": entry["height"].clone(),
        "color": EDITED_SHAPE_COLOR,
        "opacity": entry["opacity"].clone(),
        "strokeWidth": entry["strokeWidth"].as_f64().expect("shape stroke width") + 1.0,
        "annotationId": pdf_ref(object_id),
        "stableKey": parsed_name(entry),
    });
    for key in [
        "x2",
        "y2",
        "fillColor",
        "pdfSubtype",
        "lineStartStyle",
        "lineEndStyle",
    ] {
        if !entry[key].is_null() {
            shape[key] = entry[key].clone();
        }
    }
    if !entry["points"].is_null() {
        shape["points"] = entry["points"].clone();
    }
    if !entry["strokes"].is_null() {
        shape["strokes"] = entry["strokes"].clone();
    }
    json!({
        "totalPages": page_count,
        "shapes": [shape],
        "deletedAnnotationIds": [],
        "deletedStableKeys": [],
    })
}

fn build_mutations(
    entries: &[Value],
    document: &Document,
    paths: &TempPaths,
) -> (Value, Vec<Edit>) {
    let mut mutations = empty_mutations();
    let mut edits = Vec::new();
    let dictionaries = page_annotation_dicts(document);

    if let Some(entry) = find_entry(entries, "text-box") {
        let object_id = parsed_object_id(entry);
        let dictionary = dictionaries
            .get(&object_id)
            .expect("text-box dictionary should be on a page");
        let page = page_view(document, parsed_page_index(entry));
        let old_rect = annotation_rect(document, dictionary);
        let new_rect = shift_pdf_rect(old_rect, page);
        let rotation = page_rotation(document, parsed_page_index(entry));
        let marker_rect = marker_rect_from_pdf(new_rect, page, rotation);
        push_json_array(
            &mut mutations,
            "textBoxes",
            json!({
                "pageIndex": entry["pageIndex"],
                "stableKey": parsed_name(entry),
                "annotationId": pdf_ref(object_id),
                "text": entry["text"],
                "rect": [new_rect.x1, new_rect.y1, new_rect.x2, new_rect.y2],
                "rotation": entry["rotation"],
                "fontSize": entry["fontSize"],
                "color": parse_rgb(entry["color"].as_str().expect("text-box color")),
            }),
        );
        edits.push(Edit {
            object_id,
            kind: "text-box",
            expected_rect: Some(expected_rect_value(marker_rect)),
            allowed_keys: keys(&[
                "Rect",
                "Contents",
                "M",
                "Rotate",
                "DA",
                "AP",
                "EVBTextGeometry",
            ]),
            ..Edit::default()
        });
    }

    if let Some(entry) = find_entry(entries, "highlight") {
        let object_id = parsed_object_id(entry);
        let marker_rect = entry["quadPoints"]
            .as_array()
            .and_then(|values| values.first())
            .expect("highlight should have geometry")
            .clone();
        mutations["markup"] = json!({
            "hints": [{
                "subtype": entry["subtype"],
                "pageIndex": entry["pageIndex"],
                "markerRect": marker_rect,
                "markupGeometry": entry["quadPoints"],
                "annotationId": pdf_ref(object_id),
                "color": EDITED_HIGHLIGHT_COLOR,
            }],
        });
        edits.push(Edit {
            object_id,
            kind: "highlight",
            expected_color: Some(EDITED_HIGHLIGHT_COLOR),
            expected_rotation: None,
            expected_opacity: Some(
                entry["opacity"]
                    .as_f64()
                    .expect("highlight opacity should survive an omitted rewrite hint"),
            ),
            allowed_keys: keys(&["C", "CA", "AP", "M"]),
            ..Edit::default()
        });
    }

    if let Some(entry) = entries
        .iter()
        .filter(|entry| parsed_kind(entry) == "note")
        .find(|entry| parsed_name(entry).contains("marker-edited"))
        .or_else(|| find_entry(entries, "note"))
    {
        let object_id = parsed_object_id(entry);
        let dictionary = dictionaries
            .get(&object_id)
            .expect("note dictionary should be on a page");
        push_json_array(
            &mut mutations,
            "updates",
            json!({
                "objectNumber": object_id.0,
                "generationNumber": object_id.1,
                "text": EDITED_NOTE_TEXT,
            }),
        );
        let legacy_marker = is_legacy_marker(document, entry, dictionary);
        let marker_position = if legacy_marker {
            let page = page_view(document, parsed_page_index(entry));
            let (width, height) =
                match page_rotation(document, parsed_page_index(entry)).rem_euclid(360) {
                    90 | 270 => (20.0 / page.height(), 20.0 / page.width()),
                    _ => (20.0 / page.width(), 20.0 / page.height()),
                };
            let source = entry["position"].as_object().expect("marker position");
            Some(expected_rect_value([
                source["left"]
                    .as_f64()
                    .expect("marker left")
                    .min(1.0 - width),
                source["top"]
                    .as_f64()
                    .expect("marker top")
                    .min(1.0 - height),
                width,
                height,
            ]))
        } else {
            None
        };
        let popup_edit = dictionary
            .get(b"Popup")
            .ok()
            .and_then(|value| value.as_reference().ok())
            .map(|popup_id| (popup_id, keys(&["Contents", "M"])));
        if let Some((popup_id, allowed_keys)) = popup_edit {
            edits.push(Edit {
                object_id: popup_id,
                kind: "note-popup",
                allowed_keys,
                ..Edit::default()
            });
        }
        let allowed_keys = if legacy_marker {
            keys(&[
                "Subtype",
                "Name",
                "F",
                "Rect",
                "Contents",
                "CreationDate",
                "M",
                "AP",
                "DA",
            ])
        } else {
            keys(&["Contents", "M"])
        };
        edits.push(Edit {
            object_id,
            kind: "note",
            expected_position: marker_position,
            expected_contents: Some(EDITED_NOTE_TEXT),
            allowed_keys,
            ..Edit::default()
        });
    }

    if let Some(entry) = find_entry(entries, "stamp") {
        let object_id = parsed_object_id(entry);
        let image = entry["image"].as_object().expect("stamp image");
        let image_id = (
            u32::try_from(
                image["objectNumber"]
                    .as_u64()
                    .expect("stamp image object number"),
            )
            .expect("stamp image object number should fit"),
            u16::try_from(
                image["generationNumber"]
                    .as_u64()
                    .expect("stamp image generation number"),
            )
            .expect("stamp image generation should fit"),
        );
        let bytes = resolved(
            document,
            document
                .get_object(image_id)
                .expect("stamp image object should exist"),
        )
        .and_then(|value| value.as_stream().ok())
        .expect("stamp image should be a stream")
        .content
        .clone();
        fs::write(&paths.image, &bytes).expect("stamp image payload should be writable");
        let x = 0.12;
        let y = 0.17;
        let width = 0.12;
        let height = 0.24;
        push_json_array(
            &mut mutations,
            "placedImages",
            json!({
                "pageIndex": entry["pageIndex"],
                "stableKey": parsed_name(entry),
                "annotationId": pdf_ref(object_id),
                "x": x,
                "y": y,
                "width": width,
                "height": height,
                "rotationDegrees": 0,
                "mimeType": "image/jpeg",
                "bytesPath": paths.image,
                "byteLength": bytes.len(),
                "sha256": image["sha256"],
            }),
        );
        edits.push(Edit {
            object_id,
            kind: "stamp",
            expected_rect: Some(expected_rect_value([x, y, width, height])),
            expected_rotation: Some(0),
            allowed_keys: keys(&[
                "Rect",
                "AP",
                "F",
                "M",
                "Rotate",
                "EVBPlacedImage",
                "EVBImageRotation",
            ]),
            ..Edit::default()
        });
    }

    if let Some(entry) = find_entry(entries, "shape") {
        let object_id = parsed_object_id(entry);
        let page_count = document.get_pages().len();
        let shape_mutation = build_shape_mutation(entry, object_id, page_count);
        mutations["shapes"] = shape_mutation;
        edits.push(Edit {
            object_id,
            kind: "shape",
            expected_color: Some(EDITED_SHAPE_COLOR),
            expected_stroke_width: Some(
                entry["strokeWidth"].as_f64().expect("shape stroke width") + 1.0,
            ),
            allowed_keys: keys(&[
                "Rect",
                "C",
                "IC",
                "CA",
                "Border",
                "BS",
                "CreationDate",
                "AP",
                "M",
            ]),
            ..Edit::default()
        });
    }

    (mutations, edits)
}

fn keys(values: &[&str]) -> BTreeSet<Vec<u8>> {
    values
        .iter()
        .map(|value| value.as_bytes().to_vec())
        .collect()
}

fn changed_keys(before: &Dictionary, after: &Dictionary) -> BTreeSet<Vec<u8>> {
    let mut all_keys = BTreeSet::new();
    all_keys.extend(before.iter().map(|(key, _)| key.to_vec()));
    all_keys.extend(after.iter().map(|(key, _)| key.to_vec()));
    all_keys
        .into_iter()
        .filter(|key| before.get(key).ok() != after.get(key).ok())
        .collect()
}

fn key_name(key: &[u8]) -> String {
    String::from_utf8_lossy(key).into_owned()
}

fn assert_preservation(
    before: &Document,
    after: &Document,
    edits: &[Edit],
    preserved_keys: &[String],
) {
    let before_dicts = page_annotation_dicts(before);
    let after_dicts = page_annotation_dicts(after);
    for (object_id, before_dictionary) in &before_dicts {
        let after_dictionary = after_dicts.get(object_id).unwrap_or_else(|| {
            panic!(
                "annotation {} disappeared after append",
                pdf_ref(*object_id)
            )
        });
        let edit = edits.iter().find(|edit| edit.object_id == *object_id);
        if let Some(edit) = edit {
            let changed = changed_keys(before_dictionary, after_dictionary);
            let unexpected = changed
                .difference(&edit.allowed_keys)
                .map(|key| key_name(key))
                .collect::<Vec<_>>();
            assert!(
                unexpected.is_empty(),
                "{} annotation {} changed unowned keys: {unexpected:?}; all changes: {:?}",
                edit.kind,
                pdf_ref(*object_id),
                changed.iter().map(|key| key_name(key)).collect::<Vec<_>>()
            );
        } else {
            assert_eq!(
                before_dictionary,
                after_dictionary,
                "untouched annotation {} changed during append",
                pdf_ref(*object_id)
            );
        }
    }

    for preserved_key in preserved_keys {
        let key = preserved_key.trim().trim_start_matches('/').as_bytes();
        for (object_id, before_dictionary) in &before_dicts {
            if edits
                .iter()
                .any(|edit| edit.object_id == *object_id && edit.allowed_keys.contains(key))
            {
                continue;
            }
            let Some(before_value) = before_dictionary.get(key).ok() else {
                continue;
            };
            let after_value = after_dicts
                .get(object_id)
                .and_then(|dictionary| dictionary.get(key).ok())
                .unwrap_or_else(|| {
                    panic!(
                        "manifest preserved key {preserved_key} disappeared from annotation {}",
                        pdf_ref(*object_id)
                    )
                });
            assert_eq!(
                before_value,
                after_value,
                "manifest preserved key {preserved_key} changed on annotation {}",
                pdf_ref(*object_id)
            );
        }
    }
}

fn run_fixture_source(source: &FixtureSource) -> BTreeSet<String> {
    let paths = TempPaths::new(&source.label);
    fs::write(&paths.pdf, &source.bytes).expect("fixture should be copied to temporary storage");
    let before_document = Document::load(&paths.pdf).expect("fixture PDF should load");
    let before_entries = run_parse(&paths.pdf, &paths.parse_before);
    let editable_kinds = before_entries
        .iter()
        .filter(|entry| {
            matches!(
                parsed_kind(entry),
                "text-box" | "note" | "highlight" | "stamp" | "shape"
            )
        })
        .map(|entry| parsed_kind(entry).to_string())
        .collect::<BTreeSet<_>>();
    if !source.declared_kinds.is_empty() {
        let declared_kinds = source
            .declared_kinds
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>();
        assert_eq!(
            editable_kinds, declared_kinds,
            "manifest kind inventory does not match parsed fixture {}",
            source.label
        );
    }
    if editable_kinds.is_empty() {
        println!("skipping annotation-free fixture {}", source.label);
        return BTreeSet::new();
    }

    let (mutations, edits) = build_mutations(&before_entries, &before_document, &paths);
    assert!(
        !edits.is_empty(),
        "editable fixture {} should produce at least one mutation",
        source.label
    );
    write_mutations(&paths, &mutations);
    run_save(&paths);

    let after_document = Document::load(&paths.pdf).expect("saved fixture PDF should load");
    let after_entries = run_parse(&paths.pdf, &paths.parse_after);
    let mut expected_entries = before_entries.clone();
    for edit in &edits {
        if edit.kind != "note-popup" {
            apply_expected_edit(&mut expected_entries, edit);
        }
    }
    assert_eq!(
        canonical_entries(&after_entries),
        canonical_entries(&expected_entries),
        "canonical annotation round trip failed for {}",
        source.label
    );
    assert_preservation(
        &before_document,
        &after_document,
        &edits,
        &source.preserved_keys,
    );
    editable_kinds
}

#[test]
fn native_annotation_round_trip_discovers_crate_and_ready_interop_fixtures() {
    let crate_sources = crate_fixture_sources();
    assert!(
        !crate_sources.is_empty(),
        "the crate should provide at least one hex fixture"
    );
    let mut crate_kinds = BTreeSet::new();
    for source in &crate_sources {
        crate_kinds.extend(run_fixture_source(source));
    }
    for kind in ["text-box", "highlight", "note", "stamp", "shape"] {
        assert!(
            crate_kinds.contains(kind),
            "crate fixtures must cover the {kind} annotation kind"
        );
    }

    let interop_sources = interop_fixture_sources();
    let mut interop_kinds = BTreeSet::new();
    let mut declared_interop_kinds = BTreeSet::new();
    for source in &interop_sources {
        declared_interop_kinds.extend(source.declared_kinds.iter().cloned());
        interop_kinds.extend(run_fixture_source(source));
    }
    for kind in ["text-box", "highlight", "note", "stamp", "shape"] {
        assert!(
            declared_interop_kinds.contains(kind),
            "ready interop manifest entries must declare the {kind} annotation kind"
        );
        assert!(
            interop_kinds.contains(kind),
            "ready interop fixtures must cover the {kind} annotation kind"
        );
    }
}

#[test]
fn canonical_annotation_comparator_has_independent_negative_oracles() {
    let base = json!({
        "kind": "text-box",
        "pageIndex": 0,
        "author": "Author",
        "text": "Cafe\u{301}",
        "rect": {"left": 0.1, "top": 0.2, "width": 0.3, "height": 0.4},
        "rotation": 0,
        "fontSize": 12.0,
        "color": "#112233",
        "name": "oracle",
        "objectNumber": 1,
        "generationNumber": 0,
    });
    let mut coordinate = base.clone();
    coordinate["rect"]["left"] = Value::from(0.1002);
    assert_ne!(
        canonical_entry(&coordinate),
        canonical_entry(&base),
        "a 2e-4 normalized coordinate change must fail the comparator"
    );

    let mut sub_quantum = base.clone();
    sub_quantum["rect"]["left"] = Value::from(0.100_002);
    assert_eq!(
        canonical_entry(&sub_quantum),
        canonical_entry(&base),
        "a sub-quantum normalized coordinate change must compare equal"
    );

    let mut color = base.clone();
    color["color"] = Value::String("#122233".to_string());
    assert_ne!(
        canonical_entry(&color),
        canonical_entry(&base),
        "a one-channel RGB change must fail the comparator"
    );

    for kind in ["text-box", "stamp"] {
        let mut original = base.clone();
        original["kind"] = Value::from(kind);
        original["image"] = json!({"byteLength": 23, "sha256": "rotation-oracle"});
        let mut floating_rotation = original.clone();
        floating_rotation["rotation"] = Value::from(0.0);
        assert_eq!(
            canonical_entry(&floating_rotation),
            canonical_entry(&original),
            "integer and floating representations of the same angle must compare equal"
        );
        floating_rotation["rotation"] = Value::from(0.5);
        assert_ne!(
            canonical_entry(&floating_rotation),
            canonical_entry(&original),
            "a fractional angle change must fail the comparator"
        );
    }

    let mut composed = base.clone();
    composed["text"] = Value::String("Caf\u{00e9}".to_string());
    assert_eq!(
        canonical_entry(&composed),
        canonical_entry(&base),
        "composed and decomposed text must compare equal after NFC"
    );

    let opacity_base = json!({
        "kind": "highlight",
        "pageIndex": 0,
        "author": "Author",
        "subtype": "Highlight",
        "quadPoints": [{"left": 0.1, "top": 0.2, "width": 0.3, "height": 0.4}],
        "color": "#112233",
        "opacity": 0.42,
        "contents": "note",
    });
    let mut opacity_changed = opacity_base.clone();
    opacity_changed["opacity"] = Value::from(0.43);
    assert_ne!(
        canonical_entry(&opacity_changed),
        canonical_entry(&opacity_base),
        "a 0.01 opacity change must fail the comparator"
    );
}

fn write_single_square_pdf(path: &Path, border: &str) {
    write_single_annotation_pdf(
        path,
        &format!("/Subtype /Square /Rect [100 500 300 700] /C [1 0 0] {border}"),
    );
}

fn write_single_annotation_pdf(path: &Path, annotation: &str) {
    write_pdf_objects(
        path,
        &[
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595.28 841.89] /Resources << >> /Annots [4 0 R] >>".to_string(),
            format!("<< /Type /Annot {annotation} /F 4 >>"),
        ],
    );
}

fn write_pdf_objects(path: &Path, objects: &[String]) {
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = bytes.len();
    bytes.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        bytes.extend(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend(
        format!(
            "trailer\n<< /Root 1 0 R /Size {} >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    fs::write(path, bytes).unwrap();
}

/// Ink pixels (any channel below 220) of the first page, rendered by Poppler.
fn poppler_pixels(pdf: &Path) -> Vec<u8> {
    let rendered = Command::new(external_tool::tool_path(
        "PDFTOPPM_PATH",
        "poppler",
        "pdftoppm",
    ))
    .args(["-r", "72", "-singlefile"])
    .arg(pdf)
    .output()
    .unwrap();
    assert!(rendered.status.success());
    let mut header = rendered.stdout.splitn(4, |byte| *byte == b'\n');
    assert_eq!(header.next().unwrap(), b"P6");
    header.next().unwrap();
    assert_eq!(header.next().unwrap(), b"255");
    header.next().unwrap().to_vec()
}

#[test]
fn print_draws_square_borders_with_the_width_and_dash_poppler_draws() {
    let temp = TempPaths::new("print-square-border");
    let cases = [
        ("width-four", "/BS << /W 4 >>", 3136),
        ("zero-width", "/BS << /W 0 >>", 0),
        ("dashed", "/BS << /W 4 /S /D /D [8 8] >>", 1568),
        ("empty-bs-dash", "/BS << /W 4 /S /D /D [] >>", 3136),
        ("empty-border-dash", "/Border [0 0 4 []]", 3136),
        ("unknown", "/BS << /W 4 /S /Mystery >>", 3136),
        ("beveled", "/BS << /W 4 /S /B >>", 3136),
        ("inset", "/BS << /W 4 /S /I >>", 3136),
        ("cloud-zero", "/BS << /W 4 >> /BE << /S /C /I 0 >>", 3136),
    ];
    for (label, border, expected_ink) in cases {
        let source = temp.root.join(format!("{label}.pdf"));
        let printed = temp.root.join(format!("{label}-print.pdf"));
        write_single_square_pdf(&source, border);
        let output = requests::run(
            Op::PrintLayoutFile,
            &[&source],
            Some(&printed),
            0,
            &[],
            format!("{} {}", "single", "portrait").as_bytes(),
        );
        assert_success(output, "print-layout");
        let poppler = poppler_ink_pixels(&source);
        assert_eq!(poppler, expected_ink, "{label} as Poppler draws it");
        assert_eq!(poppler_ink_pixels(&printed), poppler, "{label} as printed");
    }
}

#[test]
fn print_falls_back_to_solid_for_invalid_dashes_and_cloud_borders() {
    let temp = TempPaths::new("print-border-fallback");
    for border in [
        "/BS << /W 4 /S /D /D [-1 2] >>",
        "/BS << /W 4 /S /D /D [0 0] >>",
        "/BS << /W 4 >> /BE << /S /C /I 2 >>",
    ] {
        write_single_square_pdf(&temp.pdf, border);
        print_annotation_pdf(&temp.pdf, &temp.root.join("printed.pdf"));
        assert_eq!(poppler_ink_pixels(&temp.root.join("printed.pdf")), 3136);
    }
}

fn print_annotation_pdf(source: &Path, printed: &Path) {
    let output = requests::run(
        Op::PrintLayoutFile,
        &[source],
        Some(printed),
        0,
        &[],
        format!("{} {}", "single", "auto").as_bytes(),
    );
    assert_success(output, "print-layout");
}

#[test]
fn auto_print_keeps_every_page_and_appends_only_the_missing_appearance() {
    let temp = TempPaths::new("auto-print-mixed-geometry");
    let printed = temp.root.join("printed.pdf");
    let pages = [
        ("306 396", 0),
        ("1000 250", 90),
        ("500 700", 180),
        ("612 792", 270),
    ];
    let drawing = "q 1 0 0 RG 2 w 1 1 118 58 re S Q";
    // Page n, its Square and that Square's stored appearance are objects
    // 3n, 3n + 1 and 3n + 2; `missing` leaves one Square without /AP.
    let write = |missing: Option<usize>| {
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 6 0 R 9 0 R 12 0 R] /Count 4 >>".to_string(),
        ];
        for (index, (size, rotation)) in pages.iter().enumerate() {
            let page = 3 * (index + 1);
            let appearance = if missing == Some(index) {
                String::new()
            } else {
                format!("/AP << /N {} 0 R >>", page + 2)
            };
            objects.extend([
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {size}] /Rotate {rotation} /Resources << >> /Annots [{} 0 R] >>", page + 1),
                format!("<< /Type /Annot /Subtype /Square /Rect [30 120 150 180] /C [1 0 0] /BS << /W 2 >> /F 4 {appearance} >>"),
                format!("<< /Type /XObject /Subtype /Form /BBox [0 0 120 60] /Length {} >>\nstream\n{drawing}\nendstream", drawing.len()),
            ]);
        }
        write_pdf_objects(&temp.pdf, &objects);
    };
    let geometry = |document: &Document| {
        document
            .get_pages()
            .values()
            .map(|id| {
                let page = document.get_dictionary(*id).unwrap();
                (
                    page.get(b"MediaBox").unwrap().clone(),
                    page.get(b"Rotate").unwrap().clone(),
                )
            })
            .collect::<Vec<_>>()
    };

    write(Some(1));
    print_annotation_pdf(&temp.pdf, &printed);
    let source = fs::read(&temp.pdf).unwrap();
    let output = fs::read(&printed).unwrap();
    assert!(
        output.starts_with(&source),
        "Auto print appends to the source bytes"
    );
    let (before, after) = (
        Document::load_mem(&source).unwrap(),
        Document::load_mem(&output).unwrap(),
    );
    assert_eq!(geometry(&after), geometry(&before));
    for square in [4, 10, 13] {
        assert_eq!(
            after.get_dictionary((square, 0)).unwrap(),
            before.get_dictionary((square, 0)).unwrap()
        );
    }
    let normal = after
        .get_dictionary((7, 0))
        .and_then(|square| square.get(b"AP"))
        .and_then(Object::as_dict)
        .and_then(|appearance| appearance.get(b"N"))
        .and_then(Object::as_reference)
        .unwrap();
    let stream = after.get_object(normal).unwrap().as_stream().unwrap();
    assert!(!stream.content.is_empty());

    // With every appearance stored, the source prints as it is.
    fs::remove_file(&printed).unwrap();
    write(None);
    print_annotation_pdf(&temp.pdf, &printed);
    assert!(!printed.exists());
}

#[test]
fn auto_print_synthesizes_form_fields_and_preserves_valid_appearances() {
    let temp = TempPaths::new("auto-print-form-field");
    let printed = temp.root.join("printed.pdf");
    write_pdf_objects(
        &temp.pdf,
        &[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /NeedAppearances true /DR << /Font << /Helv 6 0 R >> >> /DA (/Helv 0 Tf 0 g) >> >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Annots [4 0 R 5 0 R] >>".to_string(),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (Field value) /DA (/Helv 12 Tf 0 g) /Rect [72 600 300 630] /F 4 /P 3 0 R >>".to_string(),
            "<< /Type /Annot /Subtype /FreeText /Rect [72 400 300 460] /Contents (Printed note) /DA (/Helv 14 Tf 0 0 1 rg) /F 4 /P 3 0 R >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ],
    );

    let source = fs::read(&temp.pdf).unwrap();
    print_annotation_pdf(&temp.pdf, &printed);
    assert_eq!(
        fs::read(&temp.pdf).unwrap(),
        source,
        "Auto print must never modify the input file"
    );
    let output = fs::read(&printed).unwrap();
    assert!(
        output.starts_with(&source),
        "Auto print appends to the source bytes"
    );
    let after = Document::load_mem(&output).unwrap();
    let field_ap = after
        .get_dictionary((4, 0))
        .and_then(|widget| widget.get(b"AP"))
        .and_then(Object::as_dict)
        .and_then(|ap| ap.get(b"N"))
        .and_then(Object::as_reference)
        .expect("Auto print must synthesize /AP /N for missing form widget");
    let field_content = String::from_utf8_lossy(
        &after
            .get_object(field_ap)
            .unwrap()
            .as_stream()
            .unwrap()
            .content,
    )
    .into_owned();
    assert!(
        field_content.contains("Tj"),
        "Synthesized widget appearance must draw text: {field_content}"
    );
    let acro = after
        .catalog()
        .unwrap()
        .get(b"AcroForm")
        .unwrap()
        .as_dict()
        .unwrap();
    assert!(
        !acro.get(b"NeedAppearances").unwrap().as_bool().unwrap(),
        "Auto print clears NeedAppearances in the printed copy once all printed widgets have /AP /N"
    );
    assert!(after.get_dictionary((5, 0)).unwrap().has(b"AP"));

    // Without /NeedAppearances, a widget with a valid stored /AP stays untouched.
    fs::remove_file(&printed).unwrap();
    write_pdf_objects(
        &temp.pdf,
        &[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /DR << /Font << /Helv 6 0 R >> >> >> >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Annots [4 0 R 5 0 R] >>".to_string(),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (Ignored) /AP << /N 7 0 R >> /Rect [72 600 300 630] /F 4 /P 3 0 R >>".to_string(),
            "<< /Type /Annot /Subtype /FreeText /Rect [72 400 300 460] /Contents (Printed note) /DA (/Helv 14 Tf 0 0 1 rg) /F 4 /P 3 0 R >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            "<< /Type /XObject /Subtype /Form /BBox [0 0 228 30] /Length 22 >>\nstream\n0 0 1 rg 0 0 228 30 re f\nendstream".to_string(),
        ],
    );
    let source2 = fs::read(&temp.pdf).unwrap();
    print_annotation_pdf(&temp.pdf, &printed);
    let before2 = Document::load_mem(&source2).unwrap();
    let after2 = Document::load(&printed).unwrap();
    assert_eq!(
        after2.get_dictionary((4, 0)).unwrap(),
        before2.get_dictionary((4, 0)).unwrap(),
        "Valid stored widget /AP stays untouched when NeedAppearances is absent"
    );
}

#[test]
fn auto_print_draws_free_text_text_on_a_page_without_a_media_box() {
    let temp = TempPaths::new("auto-print-no-media-box");
    let printed = temp.root.join("printed.pdf");
    // Readers take such a page as Letter; its FreeText names a standard font.
    write_pdf_objects(
        &temp.pdf,
        &[
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /Annots [4 0 R] >>".to_string(),
            "<< /Type /Annot /Subtype /FreeText /Rect [60 600 400 700] /F 4 /Contents (Margin note) /DA (/Helv 18 Tf 0 0 1 rg) >>".to_string(),
        ],
    );
    let output = requests::run(
        Op::PrintLayoutFile,
        &[&temp.pdf],
        Some(&printed),
        0,
        &[],
        format!("{} {}", "single", "auto").as_bytes(),
    );
    assert_success(output, "print-layout");
    let document = Document::load(&printed).unwrap();
    let normal = document
        .get_dictionary((4, 0))
        .and_then(|note| note.get(b"AP"))
        .and_then(Object::as_dict)
        .and_then(|appearance| appearance.get(b"N"))
        .and_then(Object::as_reference)
        .unwrap();
    let content = &document
        .get_object(normal)
        .unwrap()
        .as_stream()
        .unwrap()
        .content;
    assert!(
        String::from_utf8_lossy(content).matches("> Tj").count() >= "Margin note".len() - 1,
        "the note prints its text"
    );

    // Labels across the job's pages draw from one subset of each font they use.
    write_pdf_objects(
        &temp.pdf,
        &[
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /Annots [5 0 R 6 0 R] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /Annots [7 0 R] >>".to_string(),
            "<< /Type /Annot /Subtype /FreeText /Rect [60 600 400 700] /F 4 /Contents (First label) /DA (/Helv 18 Tf 0 g) >>".to_string(),
            "<< /Type /Annot /Subtype /FreeText /Rect [60 400 400 500] /F 4 /Contents (Second label) /DA (/Helv 18 Tf 0 g) >>".to_string(),
            "<< /Type /Annot /Subtype /FreeText /Rect [60 600 400 700] /F 4 /Contents (Third label) /DA (/Helv 18 Tf 0 g) >>".to_string(),
        ],
    );
    fs::remove_file(&printed).unwrap();
    print_annotation_pdf(&temp.pdf, &printed);
    let document = Document::load(&printed).unwrap();
    let programs = document
        .objects
        .values()
        .filter(|object| object.as_dict().is_ok_and(|dict| dict.has(b"FontFile2")))
        .count();
    assert_eq!(programs, 1, "three labels share one DejaVu Sans subset");
}

#[test]
fn print_underlines_only_the_bottom_edge() {
    let temp = TempPaths::new("print-underline");
    write_single_square_pdf(&temp.pdf, "/BS << /W 4 /S /U >>");
    let printed = temp.root.join("printed.pdf");
    print_annotation_pdf(&temp.pdf, &printed);
    let ink = poppler_ink_pixels(&printed);
    assert!((780..=800).contains(&ink), "one bottom edge, got {ink}");
}

fn poppler_ink_pixels(pdf: &Path) -> usize {
    poppler_pixels(pdf)
        .chunks_exact(3)
        .filter(|rgb| rgb.iter().any(|c| *c < 220))
        .count()
}

#[test]
fn print_draws_all_standard_endings_and_adjacent_polyline_directions() {
    let temp = TempPaths::new("print-endings");
    let printed = temp.root.join("printed.pdf");
    for ending in [
        "Square",
        "Circle",
        "Diamond",
        "Butt",
        "ROpenArrow",
        "RClosedArrow",
        "Slash",
    ] {
        write_single_annotation_pdf(&temp.pdf, &format!("/Subtype /Line /Rect [80 470 420 550] /C [0 0 0] /BS << /W 4 /S /D /D [8 8] >> /L [100 510 400 510] /LE [/{ending} /{ending}]"));
        print_annotation_pdf(&temp.pdf, &printed);
        assert!(poppler_ink_pixels(&printed) > 608, "missing {ending}");
    }
    write_single_annotation_pdf(&temp.pdf, "/Subtype /PolyLine /Rect [80 480 420 720] /C [0 0 0] /BS << /W 4 >> /Vertices [100 500 100 700 400 700] /LE [/OpenArrow /OpenArrow]");
    print_annotation_pdf(&temp.pdf, &printed);
    let pixels = poppler_pixels(&printed);
    let ink = |x1: usize, x2: usize, y1: usize, y2: usize| {
        (y1..y2)
            .flat_map(|y| (x1..x2).map(move |x| (y * 596 + x) * 3))
            .filter(|i| pixels[*i..*i + 3].iter().any(|c| *c < 220))
            .count()
    };
    // Start arrow has an arm to its right and above; end arrow points right.
    assert!(
        ink(106, 125, 308, 329) > 0,
        "start must point down along first segment"
    );
    assert!(
        ink(380, 390, 128, 137) > 0,
        "end must point right along last segment"
    );
    write_single_annotation_pdf(&temp.pdf, "/Subtype /Polygon /Rect [90 490 310 710] /C [1 0 0] /BS << /W 4 >> /Vertices [100 500 200 700 300 500]");
    print_annotation_pdf(&temp.pdf, &printed);
    let polygon = poppler_pixels(&printed);
    write_single_annotation_pdf(&temp.pdf, "/Subtype /Polygon /Rect [90 490 310 710] /C [1 0 0] /BS << /W 4 >> /Vertices [100 500 200 700 300 500] /LE [/Square /Square]");
    print_annotation_pdf(&temp.pdf, &printed);
    assert_eq!(
        poppler_pixels(&printed),
        polygon,
        "LE is not a Polygon field"
    );
    write_single_annotation_pdf(&temp.pdf, "/Subtype /Line /Rect [190 590 210 610] /C [1 0 0] /BS << /W 4 >> /L [200 600 200 600] /LE [/OpenArrow /OpenArrow]");
    print_annotation_pdf(&temp.pdf, &printed);
    assert!(
        poppler_ink_pixels(&printed) > 0,
        "keep the zero-length round stroke"
    );
}

#[test]
fn print_closed_endings_stroke_red_independently_of_the_interior() {
    let temp = TempPaths::new("print-ending-fill");
    let printed = temp.root.join("printed.pdf");
    for interior in ["", "/IC []", "/IC [0 0 1]"] {
        write_single_annotation_pdf(&temp.pdf, &format!("/Subtype /Line /Rect [80 470 420 550] /C [1 0 0] /BS << /W 4 >> /L [100 510 400 510] /LE [/ClosedArrow /ClosedArrow] {interior}"));
        print_annotation_pdf(&temp.pdf, &printed);
        let pixels = poppler_pixels(&printed);
        let at = |x: usize, y: usize| &pixels[(y * 596 + x) * 3..(y * 596 + x) * 3 + 3];
        let center = at(115, 335);
        if interior.contains("0 0 1") {
            assert!(
                center[2] > 220 && center[0] < 30,
                "blue interior {center:?}"
            );
        } else {
            assert!(
                center.iter().all(|c| *c > 220),
                "transparent interior {center:?}"
            );
        }
        assert!(
            at(110, 337)[0] > 220 && at(110, 337)[1] < 100,
            "red outline"
        );
    }
}

#[test]
fn print_applies_rectangle_differences_before_stroking() {
    let temp = TempPaths::new("print-rd");
    write_single_square_pdf(&temp.pdf, "/BS << /W 4 >> /RD [30 30 30 30]");
    let printed = temp.root.join("printed.pdf");
    print_annotation_pdf(&temp.pdf, &printed);
    assert_eq!(poppler_ink_pixels(&printed), 2176);
}

#[test]
fn print_draws_ink_paths_without_an_appearance() {
    let temp = TempPaths::new("print-ink");
    write_single_annotation_pdf(&temp.pdf, "/Subtype /Ink /Rect [90 490 310 710] /C [1 0 0] /BS << /W 4 >> /InkList [[100 500 200 700 300 500]]");
    let printed = temp.root.join("printed.pdf");
    print_annotation_pdf(&temp.pdf, &printed);
    let stock = poppler_ink_pixels(&temp.pdf);
    assert!(stock > 1000);
    let pixels = poppler_pixels(&printed);
    let tip = &pixels[(343 * 596 + 100) * 3..(343 * 596 + 100) * 3 + 3];
    assert!(tip[0] > 220 && tip[1] < 220, "round endpoint {tip:?}");
    assert!(poppler_ink_pixels(&printed) > 1000);
}

#[test]
fn print_preserves_freetext_background_border_and_text() {
    let temp = TempPaths::new("print-freetext-fields");
    write_single_annotation_pdf(&temp.pdf, "/Subtype /FreeText /Rect [100 500 300 700] /C [1 0 0] /BS << /W 4 >> /Contents (Printable text) /DA (/Helv 12 Tf 0 g)");
    let mut doc = Document::load(&temp.pdf).unwrap();
    let font = doc.add_object(
        lopdf::dictionary! {"Type"=>"Font", "Subtype"=>"Type1", "BaseFont"=>"Helvetica"},
    );
    doc.get_dictionary_mut((3, 0)).unwrap().set(
        "Resources",
        lopdf::dictionary! {"Font"=>lopdf::dictionary! {"Helv"=>font}},
    );
    doc.save(&temp.pdf).unwrap();
    let printed = temp.root.join("printed.pdf");
    print_annotation_pdf(&temp.pdf, &printed);
    assert_eq!(poppler_ink_pixels(&printed), 40_000);
    let pixels = poppler_pixels(&printed);
    let at = |x: usize, y: usize| &pixels[(y * 596 + x) * 3..(y * 596 + x) * 3 + 3];
    assert!(
        at(200, 200)[0] > 220 && at(200, 200)[1] < 30,
        "red background"
    );
    assert!(at(101, 200).iter().all(|c| *c < 30), "black border");
    let black_text = (145..160)
        .flat_map(|y| (106..180).map(move |x| (y * 596 + x) * 3))
        .filter(|i| pixels[*i..*i + 3].iter().all(|c| *c < 100))
        .count();
    assert!(black_text > 50, "DA black text, got {black_text}");
}

fn write_print_text_pdf(
    path: &Path,
    text: &str,
    font: Option<&str>,
    page: i64,
    own: i64,
    rect: [i64; 4],
    size: i64,
) {
    let contents = std::iter::once(0xfeff)
        .chain(text.encode_utf16())
        .map(|unit| format!("{unit:04X}"))
        .collect::<String>();
    write_single_annotation_pdf(path, &format!("/Subtype /FreeText /Rect [{} {} {} {}] /BS << /W 0 >> /Rotate {own} /Contents <{contents}> /DA (/Helv {size} Tf 0 g)", rect[0], rect[1], rect[2], rect[3]));
    let mut document = Document::load(path).unwrap();
    let page_id = document.get_pages()[&1];
    document
        .get_dictionary_mut(page_id)
        .unwrap()
        .set("Rotate", page);
    if let Some(name) = font {
        let font = document
            .add_object(lopdf::dictionary! {"Type"=>"Font", "Subtype"=>"Type1", "BaseFont"=> name});
        document.get_dictionary_mut(page_id).unwrap().set(
            "Resources",
            lopdf::dictionary! {"Font"=>lopdf::dictionary! {"Helv"=>font}},
        );
    }
    document.save(path).unwrap();
}

#[test]
fn print_freetext_keeps_supported_runs_and_replaces_unknown_glyphs() {
    let temp = TempPaths::new("print-text-runs");
    let printed = temp.root.join("printed.pdf");
    for text in [
        "Latin abc ܐ xyz",
        "ܫܠܡܐ ܥܠܝܟܘܢ",
        "שלום עולם\nשורה שנייה",
        "السلام عليكم\nمرحبا بالعالم",
        "שלום abc 123\nمرحبا xyz",
        "Latin abc 日本語 xyz",
    ] {
        write_print_text_pdf(&temp.pdf, text, None, 0, 0, [100, 450, 400, 700], 20);
        print_annotation_pdf(&temp.pdf, &printed);
        assert!(
            poppler_ink_pixels(&printed) > 300,
            "lost supported text: {text}"
        );
    }
    // A DA size its box cannot hold prints at the size a Save of that box
    // fits, with every mark inside the box. With an appearance, as printed
    // once, it prints as it is.
    let mut rows = Vec::new();
    for (text, font) in [
        ("بَسْمِ لَا بــِسْمِ", None),
        ("ܡܲܠܟܹ̈ܐ ܛܵܒܹ̈ܐ", None),
        ("הַקְּדֻשָּׁה וְהַטָּהֳרָה", None),
        ("Latin label, pp. 12-15", None),
        ("Latin label, pp. 12-15", Some("Helvetica")),
        ("مرحبا Latin 12 بالعالم", None),
    ] {
        write_print_text_pdf(&temp.pdf, text, font, 0, 0, [100, 450, 400, 480], 28);
        print_annotation_pdf(&temp.pdf, &printed);
        let hidden = clipped_ink(&printed);
        // The first annotation's appearance content.
        let appearance = |pdf: &Path| {
            let document = Document::load(pdf).unwrap();
            let page = document.get_dictionary(document.get_pages()[&1]).unwrap();
            let annotation = page.get(b"Annots").unwrap().as_array().unwrap()[0].as_reference();
            let annotation = document.get_dictionary(annotation.unwrap()).unwrap();
            let normal = annotation
                .get(b"AP")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"N")
                .unwrap();
            let normal = document.get_object(normal.as_reference().unwrap()).unwrap();
            let mut stream = normal.as_stream().unwrap().clone();
            stream.decompress().unwrap();
            String::from_utf8(stream.content).unwrap()
        };
        // The size its Tf records and where it places each glyph.
        let drawn = |content: String| {
            let (before, _) = content.split_once(" Tf").unwrap();
            let size = before.rsplit(' ').next().unwrap().parse::<f64>().unwrap();
            let glyphs = content
                .lines()
                .filter(|op| op.ends_with("> Tj"))
                .map(str::to_string);
            (size, glyphs.collect::<Vec<_>>())
        };
        let saved = TempPaths::new("print-text-fit-save");
        let blank = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/semtext/blank.pdf");
        fs::copy(blank, &saved.pdf).unwrap();
        write_mutations(
            &saved,
            &json!({"textBoxes": [{
                "pageIndex": 0, "stableKey": "fit", "text": text, "rect": [100, 450, 400, 480],
                "rotation": 0, "fontSize": 28, "color": [0, 0, 0],
            }]}),
        );
        run_save(&saved);
        let (printed_size, printed_glyphs) = drawn(appearance(&printed));
        let (saved_size, saved_glyphs) = drawn(appearance(&saved.pdf));
        // Glyph placements, RTL right alignment included; a simple Latin font
        // prints its text as strings.
        let placed_alike = font.is_some() || printed_glyphs == saved_glyphs;
        let again = temp.root.join("again.pdf");
        print_annotation_pdf(&printed, &again);
        rows.push((
            text,
            font,
            hidden,
            printed_size,
            saved_size,
            placed_alike,
            again.exists(),
        ));
    }
    // Whole, at the size and glyph positions Save gives it, and unchanged once
    // it has an appearance.
    let whole = |row: &&(_, _, usize, f64, f64, bool, bool)| {
        row.2 == 0 && row.3 == row.4 && row.5 && !row.6
    };
    assert!(rows.iter().all(|row| whole(&row)), "{rows:#?}");
    // A compact label in the document's Helvetica, too narrow for its W at
    // the DA size, prints whole: its measured advance fits the box.
    write_print_text_pdf(
        &temp.pdf,
        "W",
        Some("Helvetica"),
        0,
        0,
        [100, 600, 125, 650],
        22,
    );
    print_annotation_pdf(&temp.pdf, &printed);
    assert_eq!(
        clipped_ink(&printed),
        0,
        "the compact Helvetica W prints whole"
    );
    // Covered characters must paint their own glyphs, not replacement boxes.
    // The directional mark preserves the RTL paragraph for the comparison.
    for text in ["Latin abc xyz", "אבג", "مرحبا", "ܫܠܡܐ"] {
        write_print_text_pdf(&temp.pdf, text, None, 0, 0, [100, 450, 400, 700], 20);
        print_annotation_pdf(&temp.pdf, &printed);
        let supported = poppler_pixels(&printed);
        let replacement = format!(
            "{}{}",
            if text.is_ascii() { "" } else { "\u{200f}" },
            "�".repeat(text.chars().count())
        );
        write_print_text_pdf(
            &temp.pdf,
            &replacement,
            None,
            0,
            0,
            [100, 450, 400, 700],
            20,
        );
        print_annotation_pdf(&temp.pdf, &printed);
        assert_ne!(
            supported,
            poppler_pixels(&printed),
            "covered glyphs: {text}"
        );
    }
    // Each paragraph takes the direction of its first strong character, as
    // the editor shows it and Save lays it out. An explicit RTL mark must
    // produce the same visible ordering.
    let mixed = "שלום abc 123\nمرحبا xyz";
    write_print_text_pdf(&temp.pdf, mixed, None, 0, 0, [100, 450, 400, 700], 20);
    print_annotation_pdf(&temp.pdf, &printed);
    let automatic = poppler_pixels(&printed);
    let marked = mixed
        .split('\n')
        .map(|line| format!("\u{200f}{line}"))
        .collect::<Vec<_>>()
        .join("\n");
    write_print_text_pdf(&temp.pdf, &marked, None, 0, 0, [100, 450, 400, 700], 20);
    print_annotation_pdf(&temp.pdf, &printed);
    assert_eq!(automatic, poppler_pixels(&printed), "viewer bidi ordering");
    // A document-provided bold Syriac program must win over the regular
    // bundled fallback, while Latin still comes from a supporting font.
    write_print_text_pdf(
        &temp.pdf,
        "Latin ܫܠܡܐ xyz",
        None,
        0,
        0,
        [100, 450, 400, 700],
        20,
    );
    print_annotation_pdf(&temp.pdf, &printed);
    let regular = poppler_pixels(&printed);
    let mut document = Document::load(&temp.pdf).unwrap();
    let program = document.add_object(lopdf::Stream::new(
        lopdf::dictionary! {},
        include_bytes!("../../../../scripts/fixtures/ocr-language-fonts/NotoSansSyriac-Black.ttf")
            .to_vec(),
    ));
    let descriptor = document.add_object(lopdf::dictionary! {"Type"=>"FontDescriptor", "FontName"=>"NotoSansSyriacBlack", "FontFile2"=>program, "Flags"=>32, "FontBBox"=>vec![0.into(),(-300).into(),1500.into(),1500.into()], "ItalicAngle"=>0, "Ascent"=>1000, "Descent"=>-300, "CapHeight"=>1000, "StemV"=>80});
    let source_font = document.add_object(lopdf::dictionary! {"Type"=>"Font", "Subtype"=>"TrueType", "BaseFont"=>"NotoSansSyriacBlack", "FontDescriptor"=>descriptor, "FirstChar"=>0, "LastChar"=>0, "Widths"=>vec![0.into()]});
    let page_id = document.get_pages()[&1];
    document.get_dictionary_mut(page_id).unwrap().set(
        "Resources",
        lopdf::dictionary! {"Font"=>lopdf::dictionary! {"Helv"=>source_font}},
    );
    document.save(&temp.pdf).unwrap();
    print_annotation_pdf(&temp.pdf, &printed);
    assert_ne!(
        poppler_pixels(&printed),
        regular,
        "paint with the glyph-capable source program"
    );
    write_print_text_pdf(
        &temp.pdf,
        "Latin abc \u{10FFFF} xyz",
        None,
        0,
        0,
        [100, 450, 400, 700],
        20,
    );
    print_annotation_pdf(&temp.pdf, &printed);
    let unknown = poppler_pixels(&printed);
    write_print_text_pdf(
        &temp.pdf,
        "Latin abc � xyz",
        None,
        0,
        0,
        [100, 450, 400, 700],
        20,
    );
    print_annotation_pdf(&temp.pdf, &printed);
    assert_eq!(
        unknown,
        poppler_pixels(&printed),
        "one visible replacement, keeping surrounding text"
    );
}
// Limit the document font's Unicode cmap to one letter while retaining its
// original glyph outlines and shaping tables, just like a retained-GID subset.
fn partial_print_font(program: &[u8], character: char) -> Vec<u8> {
    use skrifa::MetadataProvider;
    let face = skrifa::FontRef::from_index(program, 0).unwrap();
    let glyph = face.charmap().map(character).unwrap().to_u32();
    let mut bytes = program.to_vec();
    let count = u16::from_be_bytes(bytes[4..6].try_into().unwrap()) as usize;
    let record = (0..count)
        .map(|i| 12 + i * 16)
        .find(|i| &bytes[*i..*i + 4] == b"cmap")
        .unwrap();
    let mut cmap = vec![0, 0, 0, 1, 0, 3, 0, 10, 0, 0, 0, 12, 0, 12, 0, 0];
    for value in [28, 0, 1, character as u32, character as u32, glyph] {
        cmap.extend(value.to_be_bytes());
    }
    let checksum = cmap.chunks_exact(4).fold(0u32, |sum, word| {
        sum.wrapping_add(u32::from_be_bytes(word.try_into().unwrap()))
    });
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    let offset = bytes.len() as u32;
    bytes[record + 4..record + 8].copy_from_slice(&checksum.to_be_bytes());
    bytes[record + 8..record + 12].copy_from_slice(&offset.to_be_bytes());
    bytes[record + 12..record + 16].copy_from_slice(&(cmap.len() as u32).to_be_bytes());
    bytes.extend(cmap);
    let head = (0..count)
        .map(|i| 12 + i * 16)
        .find(|i| &bytes[*i..*i + 4] == b"head")
        .unwrap();
    let head = u32::from_be_bytes(bytes[head + 8..head + 12].try_into().unwrap()) as usize;
    bytes[head + 8..head + 12].fill(0);
    let checksum = bytes.chunks_exact(4).fold(0u32, |sum, word| {
        sum.wrapping_add(u32::from_be_bytes(word.try_into().unwrap()))
    });
    bytes[head + 8..head + 12].copy_from_slice(&0xb1b0afbau32.wrapping_sub(checksum).to_be_bytes());
    bytes
}

#[test]
fn print_freetext_partial_fonts_preserve_joining_and_pointed_words() {
    let temp = TempPaths::new("print-partial-font-joining");
    let printed = temp.root.join("printed.pdf");
    let dejavu = include_bytes!("../../../../public/fonts/annotation/DejaVuSans.ttf").as_slice();
    let syriac =
        include_bytes!("../../../../public/fonts/annotation/NotoSansSyriac-Regular.ttf").as_slice();
    for (text, character, program) in [
        ("بسم", 'ب', dejavu),
        ("ܒܫܒ", 'ܒ', syriac),
        ("שָׁלוֹם", 'ש', dejavu),
    ] {
        write_print_text_pdf(&temp.pdf, text, None, 0, 0, [70, 430, 540, 760], 32);
        print_annotation_pdf(&temp.pdf, &printed);
        let complete = poppler_pixels(&printed);
        assert!(poppler_ink_pixels(&printed) > 300);
        let mut document = Document::load(&temp.pdf).unwrap();
        let program = document.add_object(lopdf::Stream::new(
            lopdf::dictionary! {},
            partial_print_font(program, character),
        ));
        let descriptor = document.add_object(lopdf::dictionary! {"Type"=>"FontDescriptor", "FontName"=>"Partial", "FontFile2"=>program});
        let descendant = document.add_object(lopdf::dictionary! {"Type"=>"Font", "Subtype"=>"CIDFontType2", "BaseFont"=>"Partial", "CIDSystemInfo"=>lopdf::dictionary! {"Registry"=>Object::string_literal("Adobe"), "Ordering"=>Object::string_literal("Identity"), "Supplement"=>0}, "FontDescriptor"=>descriptor, "CIDToGIDMap"=>"Identity"});
        let font = document.add_object(lopdf::dictionary! {"Type"=>"Font", "Subtype"=>"Type0", "BaseFont"=>"Partial", "Encoding"=>"Identity-H", "DescendantFonts"=>vec![Object::Reference(descendant)]});
        let page = document.get_pages()[&1];
        document.get_dictionary_mut(page).unwrap().set(
            "Resources",
            lopdf::dictionary! {"Font"=>lopdf::dictionary! {"Helv"=>font}},
        );
        document.save(&temp.pdf).unwrap();
        print_annotation_pdf(&temp.pdf, &printed);
        assert!(
            poppler_pixels(&printed) == complete,
            "partial document font must not split {text}"
        );
    }
}

#[test]
fn print_freetext_syriac_punctuation_keeps_the_joining_word() {
    print_freetext_punctuation_matches_harfbuzz("syriac");
}

#[test]
fn print_freetext_hebrew_punctuation_keeps_cantillation_with_its_base() {
    print_freetext_punctuation_matches_harfbuzz("hebrew");
}

fn print_freetext_punctuation_matches_harfbuzz(script: &str) {
    let temp = TempPaths::new("print-punctuation-fonts");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/electron/interop/print-semitic");
    let printed = temp.root.join("printed.pdf");
    print_annotation_pdf(&fixture.join(format!("{script}-punctuation.pdf")), &printed);
    assert!(
        poppler_pixels(&printed)
            == poppler_pixels(&fixture.join(format!("{script}-punctuation-reference.pdf"))),
        "punctuation must preserve HarfBuzz joining and base/mark positions: {script}"
    );
}

#[test]
fn print_freetext_collapsed_text_keeps_background_and_border_colors() {
    let temp = TempPaths::new("print-collapsed-freetext-colors");
    let printed = temp.root.join("printed.pdf");
    for font in [None, Some("Courier")] {
        for width in [30, 60] {
            write_print_text_pdf(&temp.pdf, "ABC", font, 0, 0, [100, 500, 300, 620], 20);
            let mut document = Document::load(&temp.pdf).unwrap();
            let annotation = document.get_dictionary_mut((4, 0)).unwrap();
            annotation.set("C", vec![0.into(), 1.into(), 0.into()]);
            annotation.set("DA", Object::string_literal("/Helv 20 Tf 1 0 0 rg"));
            annotation.set("BS", lopdf::dictionary! {"W"=>width});
            document.save(&temp.pdf).unwrap();
            print_annotation_pdf(&temp.pdf, &printed);
            let pixels = poppler_pixels(&printed);
            let red = pixels
                .chunks_exact(3)
                .filter(|p| p[0] > 200 && p[1] < 100 && p[2] < 100)
                .count();
            let green = pixels
                .chunks_exact(3)
                .filter(|p| p[1] > 200 && p[0] < 100 && p[2] < 100)
                .count();
            assert!(
                red > 15_000,
                "red DA border, font={font:?}, width={width}, red={red}"
            );
            if width == 30 {
                assert!(
                    green > 8_000,
                    "green interior, font={font:?}, green={green}"
                );
                let center = &pixels[(282 * 596 + 200) * 3..(282 * 596 + 200) * 3 + 3];
                assert!(
                    center[1] > 200 && center[0] < 100 && center[2] < 100,
                    "center stays green: {center:?}"
                );
            }
        }
    }
}

#[test]
fn print_freetext_tabs_use_the_painted_font_units() {
    let temp = TempPaths::new("print-tab-font-units");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/electron/interop/print-semitic");
    let printed = temp.root.join("printed.pdf");
    print_annotation_pdf(&fixture.join("semitic.pdf"), &printed);
    let actual = poppler_pixels(&printed);
    let reference = poppler_pixels(&fixture.join("reference.pdf"));
    let band = 230 * 596 * 3..290 * 596 * 3;
    assert!(
        actual[band.clone()] == reference[band],
        "tab stops use the same font units as the painted Latin glyphs"
    );
    // The whole page: the bordered label's mitred frame and the text inside it too.
    assert!(
        actual == reference,
        "the printed page matches its reference"
    );
}

#[test]
fn print_freetext_cantillation_matches_independent_harfbuzz_marks() {
    let temp = TempPaths::new("print-hebrew-cantillation");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/electron/interop/print-semitic");
    let printed = temp.root.join("printed.pdf");
    print_annotation_pdf(&fixture.join("hebrew.pdf"), &printed);
    let actual = poppler_pixels(&printed);
    let reference = poppler_pixels(&fixture.join("hebrew-reference.pdf"));
    assert!(
        actual == reference,
        "Hebrew letters, points and cantillation must paint the HarfBuzz positions"
    );
}

#[test]
fn authored_semitic_text_boxes_save_harfbuzz_appearances() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/semtext");
    for (script, text) in [
        ("arabic", "بَسْمِ لَا بــِسْمِ"),
        ("syriac", "ܫܠܵܡܵܐ"),
        ("hebrew", "בְּרֵאשִׁ֖ית"),
    ] {
        let temp = TempPaths::new("authored-semitic-fonts");
        fs::copy(fixture.join("blank.pdf"), &temp.pdf).unwrap();
        write_mutations(
            &temp,
            &json!({"textBoxes": [{
                "pageIndex": 0, "stableKey": script, "text": text,
                "rect": [70, 200, 540, 760], "rotation": 0, "fontSize": 32,
                "color": [17, 24, 39],
            }]}),
        );
        run_save(&temp);
        let saved = Document::load(&temp.pdf).unwrap();
        let page = saved.get_dictionary(saved.get_pages()[&1]).unwrap();
        let annotation = saved
            .get_dictionary(
                page.get(b"Annots").unwrap().as_array().unwrap()[0]
                    .as_reference()
                    .unwrap(),
            )
            .unwrap();
        assert!(
            annotation.has(b"AP"),
            "saved {script} FreeText has an appearance"
        );
        assert!(
            poppler_pixels(&temp.pdf)
                == poppler_pixels(&fixture.join(format!("{script}-reference.pdf"))),
            "saved {script} glyphs and mark positions match independent HarfBuzz content"
        );
        // Its appearance is complete, so Auto prints the saved file as it is.
        let printed = temp.root.join("printed.pdf");
        print_annotation_pdf(&temp.pdf, &printed);
        assert!(
            !printed.exists(),
            "printing keeps the authored {script} appearance"
        );
    }
    // A 150 x 20 pt box at 13.33 pt hid two kasra strokes below its nominal
    // line. Vowel points below and above the line stay in the box.
    for text in ["بَسْمِ لَا بــِسْمِ", "ܡܲܠܟܹ̈ܐ ܛܵܒܹ̈ܐ", "הַקְּדֻשָּׁה וְהַטָּהֳרָה"]
    {
        let temp = TempPaths::new("short-semitic-marks");
        fs::copy(fixture.join("blank.pdf"), &temp.pdf).unwrap();
        write_mutations(
            &temp,
            &json!({"textBoxes": [{
                "pageIndex": 0, "stableKey": "short", "text": text,
                "rect": [70, 250, 220, 270], "rotation": 0, "fontSize": 13.33,
                "color": [17, 24, 39],
            }]}),
        );
        run_save(&temp);
        assert_eq!(
            clipped_ink(&temp.pdf),
            0,
            "{text} keeps every mark inside its box"
        );
    }
}

/// Pixels at 4x that the first annotation's box clip hides: the page around
/// the box, rendered as saved and again unclipped with room around the box.
fn clipped_ink(pdf: &Path) -> usize {
    let mut document = Document::load(pdf).unwrap();
    let page = document.get_dictionary(document.get_pages()[&1]).unwrap();
    let numbers = |object: &Object| -> Vec<f32> {
        let values = object.as_array().unwrap().iter();
        values.map(|value| value.as_float().unwrap()).collect()
    };
    let height = numbers(page.get(b"MediaBox").unwrap())[3];
    let annotation = page.get(b"Annots").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();
    let annotation_dict = document.get_dictionary(annotation).unwrap();
    let rect = numbers(annotation_dict.get(b"Rect").unwrap());
    let appearance = annotation_dict.get(b"AP").unwrap().as_dict().unwrap();
    let normal = appearance.get(b"N").unwrap().as_reference().unwrap();
    let grow = |dict: &mut Dictionary, key: &[u8]| {
        let grown = numbers(dict.get(key).unwrap()).into_iter();
        let grown = grown
            .zip([-100.0, -100.0, 100.0, 100.0])
            .map(|(v, d)| Object::Real(v + d));
        dict.set(key, grown.collect::<Vec<_>>());
    };
    grow(document.get_dictionary_mut(annotation).unwrap(), b"Rect");
    let stream = document
        .get_object_mut(normal)
        .unwrap()
        .as_stream_mut()
        .unwrap();
    stream.decompress().unwrap();
    let content = String::from_utf8(stream.content.clone()).unwrap();
    assert!(
        content.contains(" re W n"),
        "the appearance clips to its box"
    );
    stream.set_content(content.replace(" re W n", " re n").into_bytes());
    grow(&mut stream.dict, b"BBox");
    let unclipped = pdf.with_extension("unclipped.pdf");
    document.save(&unclipped).unwrap();
    let [x1, y1, x2, y2] = [rect[0], rect[1], rect[2], rect[3]].map(|v| (v * 4.0) as i64);
    let top = (height * 4.0) as i64 - y2;
    let crop = [x1 - 120, top - 120, x2 - x1 + 240, y2 - y1 + 240].map(|v| v.to_string());
    let render = |pdf: &Path| {
        let tool = external_tool::tool_path("PDFTOPPM_PATH", "poppler", "pdftoppm");
        let mut command = Command::new(tool);
        command.args(["-r", "288", "-singlefile", "-x", &crop[0], "-y", &crop[1]]);
        command.args(["-W", &crop[2], "-H", &crop[3]]).arg(pdf);
        let ppm = command.output().unwrap().stdout;
        ppm.splitn(4, |byte| *byte == b'\n')
            .nth(3)
            .unwrap()
            .to_vec()
    };
    let (clipped, unclipped) = (render(pdf), render(&unclipped));
    assert!(
        clipped.iter().any(|channel| *channel < 128),
        "the crop shows the box"
    );
    let pixels = clipped.chunks(3).zip(unclipped.chunks(3));
    pixels.filter(|(a, b)| a != b).count()
}

#[test]
fn print_freetext_missing_fonts_use_pdf_rotation_without_editor_metadata() {
    let temp = TempPaths::new("print-text-pdf-rotation");
    let printed = temp.root.join("printed.pdf");
    for page in [0, 90, 180, 270] {
        for own in [0, 90, 180, 270] {
            write_print_text_pdf(
                &temp.pdf,
                "Rotate ABC",
                None,
                page,
                own,
                [100, 500, 300, 620],
                20,
            );
            print_annotation_pdf(&temp.pdf, &printed);
            assert!(
                poppler_ink_pixels(&printed) > 500,
                "missing font page={page} annotation={own}"
            );
        }
    }
}
#[test]
fn print_freetext_retained_fonts_follow_annotation_rotation() {
    let temp = TempPaths::new("print-text-retained-rotation");
    let printed = temp.root.join("printed.pdf");
    for page in [0, 90, 180, 270] {
        for own in [0, 90, 180, 270] {
            write_print_text_pdf(
                &temp.pdf,
                "Rotate ABC",
                Some("Helvetica"),
                page,
                own,
                [100, 500, 300, 620],
                20,
            );
            print_annotation_pdf(&temp.pdf, &printed);
            let row_width = if page % 180 == 0 { 596 } else { 842 };
            let ink: Vec<_> = poppler_pixels(&printed)
                .chunks_exact(3)
                .enumerate()
                .filter(|(_, rgb)| rgb.iter().any(|c| *c < 220))
                .map(|(i, _)| (i % row_width, i / row_width))
                .collect();
            assert!(ink.len() > 500);
            let width =
                ink.iter().map(|p| p.0).max().unwrap() - ink.iter().map(|p| p.0).min().unwrap();
            let height =
                ink.iter().map(|p| p.1).max().unwrap() - ink.iter().map(|p| p.1).min().unwrap();
            assert_eq!(
                height > width,
                (own + page) % 180 != 0,
                "page rotation {page}, annotation rotation {own}"
            );
        }
    }
}
#[test]
fn print_freetext_courier_wraps_all_sixty_glyphs_in_six_lines() {
    let temp = TempPaths::new("print-text-courier-metrics");
    let printed = temp.root.join("printed.pdf");
    write_print_text_pdf(
        &temp.pdf,
        &"i".repeat(60),
        Some("Courier"),
        0,
        0,
        [100, 450, 220, 700],
        18,
    );
    print_annotation_pdf(&temp.pdf, &printed);
    let pixels = poppler_pixels(&printed);
    // Printing lays text out as a saved text box does: 0.3 em side padding,
    // 1.35 em lines and the DejaVu Sans line box. The 109.2 pt content width
    // holds ten 10.8 pt glyphs. The dot and stem of i can occupy separate
    // horizontal bands, but belong to one glyph.
    let mut columns = [[false; 596]; 6];
    for (index, rgb) in pixels.chunks_exact(3).enumerate() {
        if rgb.iter().all(|c| *c < 100) {
            let y = index / 596;
            assert!(y >= 142, "text stays inside its rectangle");
            let line = ((y - 142) as f64 / 24.3) as usize;
            columns.get_mut(line).expect("six visible lines")[index % 596] = true;
        }
    }
    let glyph_counts: Vec<_> = columns
        .iter()
        .map(|line| {
            line.iter()
                .zip(std::iter::once(&false).chain(line.iter()))
                .filter(|(column, prior)| **column && !**prior)
                .count()
        })
        .collect();
    assert_eq!(glyph_counts, vec![10; 6]);
    // Render an independent, ordinary page-content Courier reference with
    // this run's reader. Host font substitutions must not change the verdict.
    use skrifa::MetadataProvider;
    let dejavu = include_bytes!("../../../../public/fonts/annotation/DejaVuSans.ttf");
    let metrics = skrifa::FontRef::new(dejavu).unwrap().metrics(
        skrifa::instance::Size::unscaled(),
        skrifa::instance::LocationRef::default(),
    );
    let line_box = f64::from(metrics.ascent + metrics.descent) / f64::from(metrics.units_per_em);
    let first_baseline = (0.15 + 1.35 / 2.0 + line_box / 2.0) * 18.0;
    let reference = temp.root.join("courier-reference.pdf");
    let mut document = Document::load(&temp.pdf).unwrap();
    let mut content = String::from("q 1 0 0 1 100 450 cm BT /Helv 18 Tf 0 g\n");
    for index in 0..6 {
        let baseline = 250.0 - first_baseline - index as f64 * 1.35 * 18.0;
        content.push_str(&format!(
            "1 0 0 1 {} {baseline} Tm ({}) Tj\n",
            0.3 * 18.0,
            "i".repeat(10)
        ));
    }
    content.push_str("ET Q\n");
    let content = document.add_object(lopdf::Stream::new(
        lopdf::dictionary! {},
        content.into_bytes(),
    ));
    let page = document.get_pages()[&1];
    let page = document.get_dictionary_mut(page).unwrap();
    page.remove(b"Annots");
    page.set("Contents", content);
    document.save(&reference).unwrap();
    assert!(
        poppler_pixels(&printed) == poppler_pixels(&reference),
        "all Courier pixels match the same-reader reference"
    );
}
#[test]
fn print_collapsed_lines_keep_geometric_endings() {
    let temp = TempPaths::new("print-collapsed-endings");
    let printed = temp.root.join("printed.pdf");
    for ending in ["Circle", "Square", "Diamond"] {
        write_single_annotation_pdf(&temp.pdf, &format!("/Subtype /Line /Rect [170 570 230 630] /C [1 0 0] /IC [0 0 1] /BS << /W 4 >> /L [200 600 200 600] /LE [/{ending} /{ending}]"));
        print_annotation_pdf(&temp.pdf, &printed);
        let blue = poppler_pixels(&printed)
            .chunks_exact(3)
            .filter(|rgb| rgb[2] > 220 && rgb[0] < 100 && rgb[1] < 100)
            .count();
        // MuPDF retains geometric decoration here; Poppler drops it. These
        // endings have no directional requirement in ISO 32000 table 176.
        assert!(
            blue > 100,
            "collapsed {ending} must retain its filled interior, got {blue}"
        );
    }
}

#[test]
fn print_legacy_shape_flag_and_refuse_missing_composed_appearances() {
    let temp = TempPaths::new("print-legacy-and-unsupported");
    let printed = temp.root.join("printed.pdf");
    let write = |annotation: &str| {
        write_pdf_objects(&temp.pdf, &[
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Annots [4 0 R] >>".to_string(),
            annotation.to_string(),
        ]);
    };
    write("<< /Type /Annot /Subtype /Square /Rect [30 120 150 180] /C [1 0 0] /EVBShapeKey (evb-shape:legacy) >>");
    let source = fs::read(&temp.pdf).unwrap();
    print_annotation_pdf(&temp.pdf, &printed);
    let output = fs::read(&printed).unwrap();
    assert!(output.starts_with(&source));
    assert_eq!(
        Document::load_mem(&output)
            .unwrap()
            .get_dictionary((4, 0))
            .unwrap()
            .get(b"F")
            .unwrap()
            .as_i64()
            .unwrap(),
        4
    );
    for (subtype, expected_reason) in [
        ("Widget", "unsupported-widget"),
        ("Highlight", "invalid-geometry"),
        ("Underline", "invalid-geometry"),
        ("StrikeOut", "invalid-geometry"),
        ("Squiggly", "invalid-geometry"),
    ] {
        write(&format!(
            "<< /Type /Annot /Subtype /{subtype} /Rect [30 120 150 180] /F 4 >>"
        ));
        let output = requests::run(
            Op::PrintLayoutFile,
            &[&temp.pdf],
            Some(&printed),
            0,
            &[],
            format!("{} {}", "single", "portrait").as_bytes(),
        );
        assert!(
            output.is_ok(),
            "{subtype} without synthesizable data should degrade with a warning, not abort: {}",
            String::from_utf8_lossy(&output.error)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.data).unwrap();
        assert_eq!(report["omittedAnnotationCount"], 1);
        assert_eq!(
            report["warnings"][0]["code"],
            "annotation-appearance-omitted"
        );
        assert_eq!(report["warnings"][0]["reason"], expected_reason);
        let composed = Document::load(&printed).unwrap();
        let sheet_id = *composed.get_pages().values().next().unwrap();
        let xobjects = composed
            .get_dictionary(sheet_id)
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"XObject")
            .unwrap()
            .as_dict()
            .unwrap();
        assert!(
            xobjects.get(b"PrintAnnot0").is_err(),
            "{subtype} must not print as a rectangle"
        );
    }
}
