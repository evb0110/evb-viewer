//! The semantic fields of one annotation, as `canonicalSemanticEntity` in `annotationEntity.ts` reads them:
//! a whitelist per kind, geometry quantized to 1e-4 of the page, opacity to hundredths, colours as
//! `#rrggbb`, text without editor placeholders. Identity, revisions, timestamps and derived values (replies,
//! selected text, recovery graphs, a label's frame) are not read. Stored values keep authored precision;
//! only this comparison quantizes.
//!
//! D28: text is not put in Unicode NFC here. The writers store what the editor committed, and a read of the
//! same bytes returns the same code points, so the comparison of a round trip is unaffected.
use super::annotations::Kind;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const QUANTUM: f64 = 1e-4;

fn round(value: f64, decimals: i32) -> f64 {
    let factor = 10f64.powi(decimals);
    let rounded = (value * factor).round() / factor;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn number(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

fn quantize(value: &Value) -> Value {
    match value.as_f64() {
        Some(n) => number(round((n / QUANTUM).round() * QUANTUM, 4)),
        None => value.clone(),
    }
}

fn rect(value: Option<&Value>) -> Value {
    let Some(Value::Object(rect)) = value else {
        return value.cloned().unwrap_or(Value::Null);
    };
    json!({
        "left": quantize(&rect.get("left").cloned().unwrap_or(Value::Null)),
        "top": quantize(&rect.get("top").cloned().unwrap_or(Value::Null)),
        "width": quantize(&rect.get("width").cloned().unwrap_or(Value::Null)),
        "height": quantize(&rect.get("height").cloned().unwrap_or(Value::Null)),
    })
}

fn rects(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Array(items)) => items.iter().map(|item| rect(Some(item))).collect(),
        other => other.cloned().unwrap_or(Value::Null),
    }
}

fn point(value: &Value) -> Value {
    json!({
        "x": quantize(value.get("x").unwrap_or(&Value::Null)),
        "y": quantize(value.get("y").unwrap_or(&Value::Null)),
    })
}

fn points(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Array(items)) => items.iter().map(point).collect(),
        _ => Value::Null,
    }
}

fn strokes(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Array(items)) => items.iter().map(|stroke| points(Some(stroke))).collect(),
        _ => Value::Null,
    }
}

fn opacity(value: Option<&Value>) -> Value {
    match value.and_then(Value::as_f64) {
        Some(n) => number(round(n, 2)),
        None => Value::Null,
    }
}

const NAMED: [(&str, &str); 17] = [
    ("black", "#000000"),
    ("blue", "#0000ff"),
    ("fuchsia", "#ff00ff"),
    ("gray", "#808080"),
    ("green", "#008000"),
    ("lime", "#00ff00"),
    ("maroon", "#800000"),
    ("navy", "#000080"),
    ("olive", "#808000"),
    ("orange", "#ffa500"),
    ("purple", "#800080"),
    ("red", "#ff0000"),
    ("silver", "#c0c0c0"),
    ("teal", "#008080"),
    ("transparent", "transparent"),
    ("white", "#ffffff"),
    ("yellow", "#ffff00"),
];

/// `#rrggbb` for the hex and named spellings the editors and parsers produce; anything else stays as
/// written, lower case, so a malformed value still compares stably.
pub fn color(value: Option<&Value>) -> Value {
    let Some(text) = value.and_then(Value::as_str) else {
        return Value::Null;
    };
    let text = text.trim().to_ascii_lowercase();
    if let Some((_, hex)) = NAMED.iter().find(|(name, _)| *name == text) {
        return Value::String((*hex).to_owned());
    }
    if let Some(digits) = text.strip_prefix('#')
        && digits.bytes().all(|b| b.is_ascii_hexdigit())
    {
        let expanded: String = match digits.len() {
            3 | 4 => digits[..3].chars().flat_map(|c| [c, c]).collect(),
            6 | 8 => digits[..6].to_owned(),
            _ => return Value::String(text),
        };
        return Value::String(format!("#{expanded}"));
    }
    Value::String(text)
}

/// Removes the editor's placeholder characters.
pub fn text(value: Option<&Value>) -> Value {
    match value.and_then(Value::as_str) {
        Some(text) => Value::String(text.replace(['\u{200B}', '\u{FEFF}'], "")),
        None => value.cloned().unwrap_or(Value::Null),
    }
}

fn subtype(tool: Option<&str>) -> &'static str {
    match tool {
        Some("draw") => "Ink",
        Some("rectangle") => "Square",
        Some("circle") => "Circle",
        _ => "Line",
    }
}

/// Every semantic field name of `kind` in the predecessor's order: the base fields, then the kind's.
pub fn names(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::TextBox => &[
            "kind",
            "pageIndex",
            "deleted",
            "author",
            "text",
            "rect",
            "rotation",
            "fontSize",
            "color",
        ],
        Kind::Note => &[
            "kind",
            "pageIndex",
            "deleted",
            "author",
            "contents",
            "position",
            "color",
            "open",
        ],
        Kind::TextMarkup => &[
            "kind",
            "pageIndex",
            "deleted",
            "author",
            "subtype",
            "contents",
            "quadPoints",
            "color",
            "opacity",
        ],
        Kind::PlacedImage => &[
            "kind",
            "pageIndex",
            "deleted",
            "author",
            "rect",
            "rotation",
            "image",
        ],
        Kind::Shape => &[
            "kind",
            "pageIndex",
            "deleted",
            "author",
            "tool",
            "pdfSubtype",
            "lineStartStyle",
            "lineEndStyle",
            "rect",
            "points",
            "strokes",
            "strokeColor",
            "strokeWidth",
            "fill",
            "opacity",
        ],
    }
}

/// The authored semantic fields of `kind`, without the base fields (kind, page, deletion, author).
pub fn fields(kind: Kind, fields: &Map<String, Value>) -> BTreeMap<String, Value> {
    let get = |key: &str| fields.get(key);
    // JavaScript has one number type: `2` and `2.0` are the same value there.
    let raw = |key: &str| match get(key) {
        Some(Value::Number(n)) => n.as_f64().map_or(Value::Null, number),
        other => other.cloned().unwrap_or(Value::Null),
    };
    let entries: Vec<(&str, Value)> = match kind {
        Kind::TextBox => vec![
            ("text", text(get("text"))),
            ("rect", rect(get("rect"))),
            ("rotation", raw("rotation")),
            ("fontSize", raw("fontSize")),
            ("color", color(get("color"))),
        ],
        Kind::Note => vec![
            ("contents", text(get("contents"))),
            ("position", rect(get("position"))),
            ("color", color(get("color"))),
            ("open", raw("open")),
        ],
        Kind::TextMarkup => vec![
            ("subtype", raw("subtype")),
            ("contents", text(get("contents"))),
            ("quadPoints", rects(get("quadPoints"))),
            ("color", color(get("color"))),
            ("opacity", opacity(get("opacity"))),
        ],
        Kind::PlacedImage => vec![
            ("rect", rect(get("rect"))),
            ("rotation", raw("rotation")),
            (
                "image",
                json!({
                    "byteLength": get("image").and_then(|image| image.get("byteLength")),
                    "sha256": get("image")
                        .and_then(|image| image.get("sha256"))
                        .and_then(Value::as_str)
                        .map(str::to_ascii_lowercase),
                }),
            ),
        ],
        Kind::Shape => {
            let tool = get("tool").and_then(Value::as_str);
            vec![
                ("tool", raw("tool")),
                (
                    "pdfSubtype",
                    get("pdfSubtype")
                        .cloned()
                        .unwrap_or_else(|| subtype(tool).into()),
                ),
                (
                    "lineStartStyle",
                    get("lineStartStyle")
                        .cloned()
                        .unwrap_or_else(|| "none".into()),
                ),
                (
                    "lineEndStyle",
                    get("lineEndStyle").cloned().unwrap_or_else(|| {
                        if tool == Some("arrow") {
                            "closedArrow"
                        } else {
                            "none"
                        }
                        .into()
                    }),
                ),
                ("rect", rect(get("rect"))),
                ("points", points(get("points"))),
                ("strokes", strokes(get("strokes"))),
                ("strokeColor", color(get("strokeColor"))),
                ("strokeWidth", raw("strokeWidth")),
                ("fill", color(get("fill"))),
                ("opacity", opacity(get("opacity"))),
            ]
        }
    };
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_precision_and_spellings_compare_equal() {
        let authored = json!({"subtype": "Underline", "contents": "a\u{200B}", "opacity": 0.8,
            "color": "#AA0000", "quadPoints": [{"left": 0.1, "top": 0.5, "width": 0.3, "height": 0.05}]});
        let read = json!({"subtype": "Underline", "contents": "a", "opacity": 0.800000011920929,
            "color": "#aa0000", "quadPoints": [{"left": 0.10000000001, "top": 0.49999999, "width": 0.3, "height": 0.05}],
            "selectedText": "derived"});
        let [Value::Object(a), Value::Object(b)] = [authored, read] else {
            unreachable!()
        };
        assert_eq!(fields(Kind::TextMarkup, &a), fields(Kind::TextMarkup, &b));
    }

    #[test]
    fn integers_and_floats_of_one_value_compare_equal() {
        let [Value::Object(a), Value::Object(b)] = [
            json!({"strokeWidth": 2, "tool": "draw"}),
            json!({"strokeWidth": 2.0, "tool": "draw"}),
        ] else {
            unreachable!()
        };
        assert_eq!(fields(Kind::Shape, &a), fields(Kind::Shape, &b));
    }

    #[test]
    fn colours_follow_the_typescript_normalization() {
        assert_eq!(color(Some(&json!("Red"))), json!("#ff0000"));
        assert_eq!(color(Some(&json!("#AbC"))), json!("#aabbcc"));
        assert_eq!(color(Some(&json!("#11223344"))), json!("#112233"));
        assert_eq!(color(Some(&json!("bogus"))), json!("bogus"));
        assert_eq!(color(None), Value::Null);
    }

    #[test]
    fn shape_defaults_follow_the_tool() {
        let Value::Object(arrow) = json!({"tool": "arrow"}) else {
            unreachable!()
        };
        let semantic = fields(Kind::Shape, &arrow);
        assert_eq!(semantic["pdfSubtype"], "Line");
        assert_eq!(semantic["lineEndStyle"], "closedArrow");
        assert_eq!(semantic["lineStartStyle"], "none");
    }
}
