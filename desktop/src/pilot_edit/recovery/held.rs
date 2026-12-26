//! What the predecessor says the bytes held of a changed field: `heldFields` of a draft names a digest of
//! each value in its canonical JSON. The rules are those of its `semanticEntityFingerprint` and
//! `fieldDigest`. A value this app spells otherwise gives another digest, which reads as another value.
use crate::history::{
    annotations::Entity,
    semantic::{self, names},
};
use serde_json::Value;

/// The field `name` of `entity` as the predecessor's canonical JSON, at the precision it compares.
pub(in crate::pilot_edit) fn canonical(entity: &Entity, name: &str) -> String {
    let value = match name {
        "kind" => return serde_json::to_string(&entity.kind).unwrap_or_default(),
        "author" => return text(entity.author.as_deref()),
        _ => entity.fields.get(name).unwrap_or(&Value::Null),
    };
    match name {
        "text" | "contents" => text(value.as_str()),
        "color" | "strokeColor" | "fill" => semantic::color(Some(value)).to_string(),
        "rect" | "position" => rect(value),
        "quadPoints" => list(value, rect),
        "points" => list(value, point),
        "strokes" => list(value, |stroke| list(stroke, point)),
        "opacity" => value
            .as_f64()
            .map_or("null".into(), |value| number(round(value * 100.) / 100.)),
        "rotation" | "fontSize" | "strokeWidth" => value.as_f64().map_or("null".into(), number),
        "pdfSubtype" | "lineStartStyle" | "lineEndStyle" => {
            text(Some(semantic::shape_default(&entity.fields, name)))
        }
        "image" => format!(
            r#"{{"byteLength":{},"sha256":{}}}"#,
            value["byteLength"],
            text(
                value["sha256"]
                    .as_str()
                    .map(str::to_ascii_lowercase)
                    .as_deref()
            )
        ),
        _ => value.to_string(),
    }
}

/// The semantic fields of an annotation, apart from its page and its deletion.
pub(in crate::pilot_edit) fn fields(entity: &Entity) -> impl Iterator<Item = &'static str> {
    names(entity.kind)
        .iter()
        .copied()
        .filter(|name| !matches!(*name, "pageIndex" | "deleted"))
}

pub(in crate::pilot_edit) fn digest(canonical: &str) -> String {
    format!("{}{}", hash53(canonical, 1), hash53(canonical, 2))
}

fn text(value: Option<&str>) -> String {
    value.map_or("null".into(), |value| {
        Value::String(value.replace(['\u{200B}', '\u{FEFF}'], "")).to_string()
    })
}

fn list(value: &Value, item: impl Fn(&Value) -> String) -> String {
    value.as_array().map_or("null".into(), |items| {
        let items: Vec<String> = items.iter().map(item).collect();
        format!("[{}]", items.join(","))
    })
}

fn rect(value: &Value) -> String {
    geometry(value, &["left", "top", "width", "height"])
}

fn point(value: &Value) -> String {
    geometry(value, &["x", "y"])
}

/// Four decimals, as the predecessor compares places.
fn geometry(value: &Value, names: &[&str]) -> String {
    let numbers: Vec<String> = names
        .iter()
        .map(|name| {
            let value = value[*name].as_f64().map_or("null".into(), |value| {
                number(round(round(value / 1e-4) * 1e-4 * 1e4) / 1e4)
            });
            format!(r#""{name}":{value}"#)
        })
        .collect();
    format!("{{{}}}", numbers.join(","))
}

/// `Math.round`: a half goes up.
fn round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 {
        floor + 1.
    } else {
        floor
    }
}

/// A number as JavaScript writes it, for the sizes a page can have.
fn number(value: f64) -> String {
    if value == 0. {
        "0".into()
    } else {
        value.to_string()
    }
}

/// The predecessor's 53-bit hash (cyrb53) over UTF-16.
fn hash53(text: &str, seed: u32) -> String {
    let mut first = 0xdead_beef ^ seed;
    let mut second = 0x41c6_ce57 ^ seed;
    for code in text.encode_utf16() {
        first = (first ^ u32::from(code)).wrapping_mul(2_654_435_761);
        second = (second ^ u32::from(code)).wrapping_mul(1_597_334_677);
    }
    first = (first ^ (first >> 16)).wrapping_mul(2_246_822_507)
        ^ (second ^ (second >> 13)).wrapping_mul(3_266_489_909);
    second = (second ^ (second >> 16)).wrapping_mul(2_246_822_507)
        ^ (first ^ (first >> 13)).wrapping_mul(3_266_489_909);
    format!(
        "{:014x}",
        (u64::from(second & 0x1f_ffff) << 32) + u64::from(first)
    )
}
