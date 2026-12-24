//! The semantic identity and comparison of one annotation: a whitelist per kind, colours as
//! `#rrggbb`, text without editor placeholders, and one numeric rule for numbers that pass through
//! a PDF file. Identity, revisions, timestamps and derived values (replies, selected text,
//! recovery graphs, a label's frame) are not read. Stored values keep authored precision.
//!
//! A PDF stores coordinates as `f32` and content-stream numbers (font sizes, stroke widths) to
//! four decimals. Two values that differ by no more than that rounding are the same; anything
//! larger is a real edit (no quantization grid, so no grid boundaries and no dropped 1 pt moves
//! on 14,400 pt pages).
//!
//! D28: text is not put in Unicode NFC here. The writers store what the editor committed, and a
//! read of the same bytes returns the same code points, so a round trip is unaffected.
use super::annotations::{Entity, Kind};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::BTreeSet;

/// Marker-space (`[0, 1]` page fraction) and opacity tolerance: larger than PDF `f32` rounding,
/// well below a 1 pt move on a 14,400 pt page (~6.94e-5) or any deliberate edit.
pub const PAGE_TOLERANCE: f64 = 1e-6;
/// PDF point/degree tolerance for font sizes, stroke widths and rotations: content streams format
/// numbers to four decimals (max rounding 5e-5).
pub const POINT_TOLERANCE: f64 = 1e-4;

pub fn same_page_number(a: f64, b: f64) -> bool {
    (a - b).abs() < PAGE_TOLERANCE
}

pub fn same_point_number(a: f64, b: f64) -> bool {
    (a - b).abs() < POINT_TOLERANCE
}

pub fn same_angle(a: f64, b: f64) -> bool {
    ((a - b + 180.0).rem_euclid(360.0) - 180.0).abs() < POINT_TOLERANCE
}

/// Compares two marker-space `[left, top, width, height]` rectangles by the four edges the PDF
/// stores (`[x1, y1, x2, y2]`), so independent rounding of opposite edges does not double the
/// apparent difference on width or height.
pub fn same_rect(a: [f64; 4], b: [f64; 4]) -> bool {
    let [al, at, aw, ah] = a;
    let [bl, bt, bw, bh] = b;
    same_page_number(al, bl)
        && same_page_number(at, bt)
        && same_page_number(al + aw, bl + bw)
        && same_page_number(at + ah, bt + bh)
}

fn same_point(a: [f64; 2], b: [f64; 2]) -> bool {
    same_page_number(a[0], b[0]) && same_page_number(a[1], b[1])
}

fn same_opt<T>(a: Option<T>, b: Option<T>, same: impl FnOnce(T, T) -> bool) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => same(a, b),
        _ => false,
    }
}

fn same_slice<A, B>(a: Option<&[A]>, b: Option<&[B]>, same: impl Fn(&A, &B) -> bool) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) if a.len() == b.len() => a.iter().zip(b).all(|(x, y)| same(x, y)),
        _ => false,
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

fn normalize_color_str(raw: &str) -> Cow<'_, str> {
    let trimmed = raw.trim();
    if trimmed.len() == 7
        && trimmed.starts_with('#')
        && trimmed.as_bytes()[1..]
            .iter()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Cow::Borrowed(trimmed);
    }
    let text = trimmed.to_ascii_lowercase();
    if let Some((_, hex)) = NAMED.iter().find(|(name, _)| *name == text) {
        return Cow::Borrowed(*hex);
    }
    if let Some(digits) = text.strip_prefix('#')
        && digits.bytes().all(|b| b.is_ascii_hexdigit())
    {
        let expanded: String = match digits.len() {
            3 | 4 => digits[..3].chars().flat_map(|c| [c, c]).collect(),
            6 | 8 => digits[..6].to_owned(),
            _ => return Cow::Owned(text),
        };
        return Cow::Owned(format!("#{expanded}"));
    }
    Cow::Owned(text)
}

fn normalize_color(value: Option<&Value>) -> Option<Cow<'_, str>> {
    value.and_then(Value::as_str).map(normalize_color_str)
}

/// `#rrggbb` for the hex and named spellings the editors and parsers produce; anything else stays as
/// written, lower case, so a malformed value still compares stably.
pub fn color(value: Option<&Value>) -> Value {
    match normalize_color(value) {
        Some(text) => Value::String(text.into_owned()),
        None => Value::Null,
    }
}

fn strip_placeholders(raw: &str) -> Cow<'_, str> {
    if raw.contains(['\u{200B}', '\u{FEFF}']) {
        Cow::Owned(raw.replace(['\u{200B}', '\u{FEFF}'], ""))
    } else {
        Cow::Borrowed(raw)
    }
}

fn normalize_text(value: Option<&Value>) -> Option<Cow<'_, str>> {
    value.and_then(Value::as_str).map(strip_placeholders)
}

fn normalize_author(author: Option<&str>) -> Option<Cow<'_, str>> {
    author
        .map(str::trim)
        .filter(|author| !author.is_empty())
        .map(strip_placeholders)
}

fn parse_rect(value: Option<&Value>) -> Option<[f64; 4]> {
    let map = value?.as_object()?;
    Some([
        map.get("left")?.as_f64()?,
        map.get("top")?.as_f64()?,
        map.get("width")?.as_f64()?,
        map.get("height")?.as_f64()?,
    ])
}

fn parse_point(value: &Value) -> Option<[f64; 2]> {
    let map = value.as_object()?;
    Some([map.get("x")?.as_f64()?, map.get("y")?.as_f64()?])
}

fn parse_image(value: Option<&Value>) -> (Option<u64>, Option<&str>) {
    let Some(map) = value.and_then(Value::as_object) else {
        return (None, None);
    };
    (
        map.get("byteLength").and_then(Value::as_u64),
        map.get("sha256").and_then(Value::as_str),
    )
}

fn shape_default<'a>(fields: &'a Map<String, Value>, key: &str) -> &'a str {
    if let Some(value) = fields.get(key).and_then(Value::as_str) {
        return value;
    }
    let tool = fields.get("tool").and_then(Value::as_str);
    match key {
        "pdfSubtype" => match tool {
            Some("draw") => "Ink",
            Some("rectangle") => "Square",
            Some("circle") => "Circle",
            _ => "Line",
        },
        "lineEndStyle" if tool == Some("arrow") => "closedArrow",
        _ => "none",
    }
}

fn same_image_ref(a: (Option<u64>, Option<&str>), b: (Option<u64>, Option<&str>)) -> bool {
    a.0 == b.0 && same_opt(a.1, b.1, str::eq_ignore_ascii_case)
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

/// Compares one authored field of `kind` using the PDF-rounding rule for numeric fields and
/// canonical normalization for text and colours. Non-semantic keys fall back to exact equality.
pub fn same_field(kind: Kind, key: &str, a: Option<&Value>, b: Option<&Value>) -> bool {
    match (kind, key) {
        (Kind::TextBox, "text") | (Kind::Note | Kind::TextMarkup, "contents") => {
            normalize_text(a) == normalize_text(b)
        }
        (Kind::TextBox | Kind::PlacedImage | Kind::Shape, "rect") | (Kind::Note, "position") => {
            same_opt(parse_rect(a), parse_rect(b), same_rect)
        }
        (Kind::TextMarkup, "quadPoints") => same_slice(
            a.and_then(Value::as_array).map(Vec::as_slice),
            b.and_then(Value::as_array).map(Vec::as_slice),
            |x, y| same_opt(parse_rect(Some(x)), parse_rect(Some(y)), same_rect),
        ),
        (Kind::Shape, "points") => same_slice(
            a.and_then(Value::as_array).map(Vec::as_slice),
            b.and_then(Value::as_array).map(Vec::as_slice),
            |x, y| same_opt(parse_point(x), parse_point(y), same_point),
        ),
        (Kind::Shape, "strokes") => same_slice(
            a.and_then(Value::as_array).map(Vec::as_slice),
            b.and_then(Value::as_array).map(Vec::as_slice),
            |x, y| {
                same_slice(
                    x.as_array().map(Vec::as_slice),
                    y.as_array().map(Vec::as_slice),
                    |p, q| same_opt(parse_point(p), parse_point(q), same_point),
                )
            },
        ),
        (Kind::TextBox, "fontSize") | (Kind::Shape, "strokeWidth") => same_opt(
            a.and_then(Value::as_f64),
            b.and_then(Value::as_f64),
            same_point_number,
        ),
        (Kind::TextBox | Kind::PlacedImage, "rotation") => same_opt(
            a.and_then(Value::as_f64),
            b.and_then(Value::as_f64),
            same_angle,
        ),
        (Kind::TextMarkup | Kind::Shape, "opacity") => same_opt(
            a.and_then(Value::as_f64),
            b.and_then(Value::as_f64),
            same_page_number,
        ),
        (Kind::TextBox | Kind::Note | Kind::TextMarkup, "color")
        | (Kind::Shape, "strokeColor" | "fill") => normalize_color(a) == normalize_color(b),
        (Kind::Note, "open") => a.and_then(Value::as_bool) == b.and_then(Value::as_bool),
        (Kind::TextMarkup, "subtype")
        | (Kind::Shape, "tool" | "pdfSubtype" | "lineStartStyle" | "lineEndStyle") => {
            a.and_then(Value::as_str) == b.and_then(Value::as_str)
        }
        (Kind::PlacedImage, "image") => same_image_ref(parse_image(a), parse_image(b)),
        _ => a == b,
    }
}

/// Compares two live entities directly under the PDF-rounding rule, without allocating.
pub fn same_entity(a: &Entity, b: &Entity) -> bool {
    if a.kind != b.kind
        || a.page_index != b.page_index
        || a.deleted != b.deleted
        || normalize_author(a.author.as_deref()) != normalize_author(b.author.as_deref())
    {
        return false;
    }
    names(a.kind)
        .iter()
        .skip(4)
        .all(|&key| match (a.kind, key) {
            (Kind::Shape, "pdfSubtype" | "lineStartStyle" | "lineEndStyle") => {
                shape_default(&a.fields, key) == shape_default(&b.fields, key)
            }
            _ => same_field(a.kind, key, a.fields.get(key), b.fields.get(key)),
        })
}

#[derive(Clone, Debug)]
enum Body {
    TextBox {
        text: Option<String>,
        rect: Option<[f64; 4]>,
        rotation: Option<f64>,
        font_size: Option<f64>,
        color: Option<String>,
    },
    Note {
        contents: Option<String>,
        position: Option<[f64; 4]>,
        color: Option<String>,
        open: Option<bool>,
    },
    TextMarkup {
        subtype: Option<String>,
        contents: Option<String>,
        quad_points: Option<Vec<[f64; 4]>>,
        color: Option<String>,
        opacity: Option<f64>,
    },
    PlacedImage {
        rect: Option<[f64; 4]>,
        rotation: Option<f64>,
        image_bytes: Option<u64>,
        image_sha256: Option<String>,
    },
    Shape {
        tool: Option<String>,
        pdf_subtype: String,
        line_start_style: String,
        line_end_style: String,
        rect: Option<[f64; 4]>,
        points: Option<Vec<[f64; 2]>>,
        strokes: Option<Vec<Vec<[f64; 2]>>>,
        stroke_color: Option<String>,
        stroke_width: Option<f64>,
        fill: Option<String>,
        opacity: Option<f64>,
    },
}

/// An owned, unquantized semantic snapshot of one annotation: what `SavedEntry`, original-label
/// tracking, and the in-memory preview cache keep instead of a quantized JSON string.
#[derive(Clone, Debug)]
pub struct Snapshot {
    kind: Kind,
    page_index: u32,
    deleted: bool,
    author: Option<String>,
    body: Body,
}

impl Snapshot {
    pub fn from_entity(entity: &Entity) -> Self {
        let fields = &entity.fields;
        let get = |key: &str| fields.get(key);
        let parse_rects = |v: Option<&Value>| -> Option<Vec<[f64; 4]>> {
            v?.as_array()?
                .iter()
                .map(|item| parse_rect(Some(item)))
                .collect()
        };
        let parse_points = |v: Option<&Value>| -> Option<Vec<[f64; 2]>> {
            v?.as_array()?.iter().map(parse_point).collect()
        };
        let parse_strokes = |v: Option<&Value>| -> Option<Vec<Vec<[f64; 2]>>> {
            v?.as_array()?
                .iter()
                .map(|stroke| parse_points(Some(stroke)))
                .collect()
        };
        let body = match entity.kind {
            Kind::TextBox => Body::TextBox {
                text: normalize_text(get("text")).map(Cow::into_owned),
                rect: parse_rect(get("rect")),
                rotation: get("rotation").and_then(Value::as_f64),
                font_size: get("fontSize").and_then(Value::as_f64),
                color: normalize_color(get("color")).map(Cow::into_owned),
            },
            Kind::Note => Body::Note {
                contents: normalize_text(get("contents")).map(Cow::into_owned),
                position: parse_rect(get("position")),
                color: normalize_color(get("color")).map(Cow::into_owned),
                open: get("open").and_then(Value::as_bool),
            },
            Kind::TextMarkup => Body::TextMarkup {
                subtype: get("subtype").and_then(Value::as_str).map(str::to_owned),
                contents: normalize_text(get("contents")).map(Cow::into_owned),
                quad_points: parse_rects(get("quadPoints")),
                color: normalize_color(get("color")).map(Cow::into_owned),
                opacity: get("opacity").and_then(Value::as_f64),
            },
            Kind::PlacedImage => {
                let (image_bytes, sha) = parse_image(get("image"));
                Body::PlacedImage {
                    rect: parse_rect(get("rect")),
                    rotation: get("rotation").and_then(Value::as_f64),
                    image_bytes,
                    image_sha256: sha.map(str::to_ascii_lowercase),
                }
            }
            Kind::Shape => Body::Shape {
                tool: get("tool").and_then(Value::as_str).map(str::to_owned),
                pdf_subtype: shape_default(fields, "pdfSubtype").to_owned(),
                line_start_style: shape_default(fields, "lineStartStyle").to_owned(),
                line_end_style: shape_default(fields, "lineEndStyle").to_owned(),
                rect: parse_rect(get("rect")),
                points: parse_points(get("points")),
                strokes: parse_strokes(get("strokes")),
                stroke_color: normalize_color(get("strokeColor")).map(Cow::into_owned),
                stroke_width: get("strokeWidth").and_then(Value::as_f64),
                fill: normalize_color(get("fill")).map(Cow::into_owned),
                opacity: get("opacity").and_then(Value::as_f64),
            },
        };
        Self {
            kind: entity.kind,
            page_index: entity.page_index,
            deleted: entity.deleted,
            author: normalize_author(entity.author.as_deref()).map(Cow::into_owned),
            body,
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn deleted(&self) -> bool {
        self.deleted
    }

    /// Tolerant comparison between two snapshots (PDF rounding counts as equal).
    pub fn matches(&self, other: &Self) -> bool {
        if self.kind != other.kind
            || self.page_index != other.page_index
            || self.deleted != other.deleted
            || self.author != other.author
        {
            return false;
        }
        match (&self.body, &other.body) {
            (
                Body::TextBox {
                    text: at,
                    rect: ar,
                    rotation: arot,
                    font_size: af,
                    color: ac,
                },
                Body::TextBox {
                    text: bt,
                    rect: br,
                    rotation: brot,
                    font_size: bf,
                    color: bc,
                },
            ) => {
                at == bt
                    && ac == bc
                    && same_opt(*ar, *br, same_rect)
                    && same_opt(*arot, *brot, same_angle)
                    && same_opt(*af, *bf, same_point_number)
            }
            (
                Body::Note {
                    contents: ac,
                    position: ap,
                    color: acol,
                    open: ao,
                },
                Body::Note {
                    contents: bc,
                    position: bp,
                    color: bcol,
                    open: bo,
                },
            ) => ac == bc && acol == bcol && ao == bo && same_opt(*ap, *bp, same_rect),
            (
                Body::TextMarkup {
                    subtype: asub,
                    contents: ac,
                    quad_points: aq,
                    color: acol,
                    opacity: aop,
                },
                Body::TextMarkup {
                    subtype: bsub,
                    contents: bc,
                    quad_points: bq,
                    color: bcol,
                    opacity: bop,
                },
            ) => {
                asub == bsub
                    && ac == bc
                    && acol == bcol
                    && same_opt(*aop, *bop, same_page_number)
                    && same_slice(aq.as_deref(), bq.as_deref(), |&x, &y| same_rect(x, y))
            }
            (
                Body::PlacedImage {
                    rect: ar,
                    rotation: arot,
                    image_bytes: ab,
                    image_sha256: asha,
                },
                Body::PlacedImage {
                    rect: br,
                    rotation: brot,
                    image_bytes: bb,
                    image_sha256: bsha,
                },
            ) => {
                ab == bb
                    && asha == bsha
                    && same_opt(*ar, *br, same_rect)
                    && same_opt(*arot, *brot, same_angle)
            }
            (
                Body::Shape {
                    tool: at,
                    pdf_subtype: asub,
                    line_start_style: als,
                    line_end_style: ale,
                    rect: ar,
                    points: ap,
                    strokes: ast,
                    stroke_color: asc,
                    stroke_width: asw,
                    fill: af,
                    opacity: aop,
                },
                Body::Shape {
                    tool: bt,
                    pdf_subtype: bsub,
                    line_start_style: bls,
                    line_end_style: ble,
                    rect: br,
                    points: bp,
                    strokes: bst,
                    stroke_color: bsc,
                    stroke_width: bsw,
                    fill: bf,
                    opacity: bop,
                },
            ) => {
                at == bt
                    && asub == bsub
                    && als == bls
                    && ale == ble
                    && asc == bsc
                    && af == bf
                    && same_opt(*ar, *br, same_rect)
                    && same_opt(*asw, *bsw, same_point_number)
                    && same_opt(*aop, *bop, same_page_number)
                    && same_slice(ap.as_deref(), bp.as_deref(), |&x, &y| same_point(x, y))
                    && same_slice(ast.as_deref(), bst.as_deref(), |x, y| {
                        same_slice(Some(x.as_slice()), Some(y.as_slice()), |&p, &q| {
                            same_point(p, q)
                        })
                    })
            }
            _ => false,
        }
    }

    /// Tolerant comparison against a live `Entity`, without allocating.
    pub fn matches_entity(&self, entity: &Entity) -> bool {
        self.kind == entity.kind
            && names(entity.kind)
                .iter()
                .skip(1)
                .all(|&key| self.field_matches(entity, key, false))
    }

    /// Exact float comparison against a live `Entity`, without allocating: for the in-memory
    /// FreeText preview cache, which never crosses a PDF write/read round-trip.
    pub fn exact_matches_entity(&self, entity: &Entity) -> bool {
        self.kind == entity.kind
            && names(entity.kind)
                .iter()
                .skip(1)
                .all(|&key| self.field_matches(entity, key, true))
    }

    fn field_matches(&self, entity: &Entity, key: &str, exact: bool) -> bool {
        match key {
            "kind" => return self.kind == entity.kind,
            "pageIndex" => return self.page_index == entity.page_index,
            "deleted" => return self.deleted == entity.deleted,
            "author" => {
                return self.author.as_deref()
                    == normalize_author(entity.author.as_deref()).as_deref();
            }
            _ => {}
        }
        if self.kind != entity.kind {
            return false;
        }
        let fields = &entity.fields;
        let get = |k: &str| fields.get(k);
        let rect_eq = |a: Option<[f64; 4]>, b: Option<[f64; 4]>| {
            same_opt(a, b, |x, y| if exact { x == y } else { same_rect(x, y) })
        };
        let point_eq = |a: [f64; 2], b: [f64; 2]| if exact { a == b } else { same_point(a, b) };
        let num_eq = |a: Option<f64>, b: Option<f64>, tol: fn(f64, f64) -> bool| {
            same_opt(a, b, |x, y| if exact { x == y } else { tol(x, y) })
        };
        match (&self.body, key) {
            (Body::TextBox { text, .. }, "text") => {
                text.as_deref() == normalize_text(get("text")).as_deref()
            }
            (Body::TextBox { rect, .. }, "rect") => rect_eq(*rect, parse_rect(get("rect"))),
            (Body::TextBox { rotation, .. }, "rotation") => num_eq(
                *rotation,
                get("rotation").and_then(Value::as_f64),
                same_angle,
            ),
            (Body::TextBox { font_size, .. }, "fontSize") => num_eq(
                *font_size,
                get("fontSize").and_then(Value::as_f64),
                same_point_number,
            ),
            (Body::TextBox { color, .. }, "color") => {
                color.as_deref() == normalize_color(get("color")).as_deref()
            }
            (Body::Note { contents, .. }, "contents") => {
                contents.as_deref() == normalize_text(get("contents")).as_deref()
            }
            (Body::Note { position, .. }, "position") => {
                rect_eq(*position, parse_rect(get("position")))
            }
            (Body::Note { color, .. }, "color") => {
                color.as_deref() == normalize_color(get("color")).as_deref()
            }
            (Body::Note { open, .. }, "open") => *open == get("open").and_then(Value::as_bool),
            (Body::TextMarkup { subtype, .. }, "subtype") => {
                subtype.as_deref() == get("subtype").and_then(Value::as_str)
            }
            (Body::TextMarkup { contents, .. }, "contents") => {
                contents.as_deref() == normalize_text(get("contents")).as_deref()
            }
            (Body::TextMarkup { quad_points, .. }, "quadPoints") => same_slice(
                quad_points.as_deref(),
                get("quadPoints")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice),
                |&a, b| {
                    parse_rect(Some(b))
                        .is_some_and(|b| if exact { a == b } else { same_rect(a, b) })
                },
            ),
            (Body::TextMarkup { color, .. }, "color") => {
                color.as_deref() == normalize_color(get("color")).as_deref()
            }
            (Body::TextMarkup { opacity, .. }, "opacity") => num_eq(
                *opacity,
                get("opacity").and_then(Value::as_f64),
                same_page_number,
            ),
            (Body::PlacedImage { rect, .. }, "rect") => rect_eq(*rect, parse_rect(get("rect"))),
            (Body::PlacedImage { rotation, .. }, "rotation") => num_eq(
                *rotation,
                get("rotation").and_then(Value::as_f64),
                same_angle,
            ),
            (
                Body::PlacedImage {
                    image_bytes,
                    image_sha256,
                    ..
                },
                "image",
            ) => same_image_ref(
                (*image_bytes, image_sha256.as_deref()),
                parse_image(get("image")),
            ),
            (Body::Shape { tool, .. }, "tool") => {
                tool.as_deref() == get("tool").and_then(Value::as_str)
            }
            (Body::Shape { pdf_subtype, .. }, "pdfSubtype") => {
                pdf_subtype.as_str() == shape_default(fields, "pdfSubtype")
            }
            (
                Body::Shape {
                    line_start_style, ..
                },
                "lineStartStyle",
            ) => line_start_style.as_str() == shape_default(fields, "lineStartStyle"),
            (Body::Shape { line_end_style, .. }, "lineEndStyle") => {
                line_end_style.as_str() == shape_default(fields, "lineEndStyle")
            }
            (Body::Shape { rect, .. }, "rect") => rect_eq(*rect, parse_rect(get("rect"))),
            (Body::Shape { points, .. }, "points") => same_slice(
                points.as_deref(),
                get("points").and_then(Value::as_array).map(Vec::as_slice),
                |&a, b| parse_point(b).is_some_and(|b| point_eq(a, b)),
            ),
            (Body::Shape { strokes, .. }, "strokes") => same_slice(
                strokes.as_deref(),
                get("strokes").and_then(Value::as_array).map(Vec::as_slice),
                |a, b| {
                    same_slice(
                        Some(a.as_slice()),
                        b.as_array().map(Vec::as_slice),
                        |&p, q| parse_point(q).is_some_and(|q| point_eq(p, q)),
                    )
                },
            ),
            (Body::Shape { stroke_color, .. }, "strokeColor") => {
                stroke_color.as_deref() == normalize_color(get("strokeColor")).as_deref()
            }
            (Body::Shape { stroke_width, .. }, "strokeWidth") => num_eq(
                *stroke_width,
                get("strokeWidth").and_then(Value::as_f64),
                same_point_number,
            ),
            (Body::Shape { fill, .. }, "fill") => {
                fill.as_deref() == normalize_color(get("fill")).as_deref()
            }
            (Body::Shape { opacity, .. }, "opacity") => num_eq(
                *opacity,
                get("opacity").and_then(Value::as_f64),
                same_page_number,
            ),
            _ => false,
        }
    }

    /// Semantic field names of `entity` that differ from `self`, in Electron's v3 `changedFields` order.
    pub fn changed_fields(&self, entity: &Entity) -> Vec<String> {
        names(entity.kind)
            .iter()
            .filter(|&&key| !self.field_matches(entity, key, false))
            .map(|&key| key.to_owned())
            .collect()
    }

    /// Authored semantic field names of `entity` still matching `self`.
    pub fn unchanged_authored_fields(&self, entity: &Entity) -> BTreeSet<String> {
        names(entity.kind)
            .iter()
            .skip(4)
            .filter(|&&key| self.field_matches(entity, key, false))
            .map(|&key| key.to_owned())
            .collect()
    }
}

/// Exact, float-free bucket key for matching parsed annotations without an id or object reference.
/// Any two annotations with `same_entity(a, b)` share one `ReconcileKey`, so no rounding boundary
/// can hide a match; candidates inside the bucket are then filtered with `same_entity`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ReconcileKey {
    kind: Kind,
    page_index: u32,
    author: Option<String>,
    body: ReconcileBody,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ReconcileBody {
    TextBox {
        text: Option<String>,
        color: Option<String>,
    },
    Note {
        contents: Option<String>,
        color: Option<String>,
        open: Option<bool>,
    },
    TextMarkup {
        subtype: Option<String>,
        contents: Option<String>,
        color: Option<String>,
        quads: usize,
    },
    PlacedImage {
        image_bytes: Option<u64>,
        image_sha256: Option<String>,
    },
    Shape {
        tool: Option<String>,
        pdf_subtype: String,
        line_start_style: String,
        line_end_style: String,
        stroke_color: Option<String>,
        fill: Option<String>,
        points: usize,
        strokes: usize,
    },
}

pub fn reconcile_key(entity: &Entity) -> ReconcileKey {
    let fields = &entity.fields;
    let get = |key: &str| fields.get(key);
    let array_len = |key: &str| get(key).and_then(Value::as_array).map_or(0, Vec::len);
    let body = match entity.kind {
        Kind::TextBox => ReconcileBody::TextBox {
            text: normalize_text(get("text")).map(Cow::into_owned),
            color: normalize_color(get("color")).map(Cow::into_owned),
        },
        Kind::Note => ReconcileBody::Note {
            contents: normalize_text(get("contents")).map(Cow::into_owned),
            color: normalize_color(get("color")).map(Cow::into_owned),
            open: get("open").and_then(Value::as_bool),
        },
        Kind::TextMarkup => ReconcileBody::TextMarkup {
            subtype: get("subtype").and_then(Value::as_str).map(str::to_owned),
            contents: normalize_text(get("contents")).map(Cow::into_owned),
            color: normalize_color(get("color")).map(Cow::into_owned),
            quads: array_len("quadPoints"),
        },
        Kind::PlacedImage => {
            let (image_bytes, sha) = parse_image(get("image"));
            ReconcileBody::PlacedImage {
                image_bytes,
                image_sha256: sha.map(str::to_ascii_lowercase),
            }
        }
        Kind::Shape => ReconcileBody::Shape {
            tool: get("tool").and_then(Value::as_str).map(str::to_owned),
            pdf_subtype: shape_default(fields, "pdfSubtype").to_owned(),
            line_start_style: shape_default(fields, "lineStartStyle").to_owned(),
            line_end_style: shape_default(fields, "lineEndStyle").to_owned(),
            stroke_color: normalize_color(get("strokeColor")).map(Cow::into_owned),
            fill: normalize_color(get("fill")).map(Cow::into_owned),
            points: array_len("points"),
            strokes: array_len("strokes"),
        },
    };
    ReconcileKey {
        kind: entity.kind,
        page_index: entity.page_index,
        author: normalize_author(entity.author.as_deref()).map(Cow::into_owned),
        body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::annotations::Identity;
    use serde_json::json;

    fn entity(kind: Kind, value: Value) -> Entity {
        Entity {
            kind,
            identity: Identity {
                id: "e".into(),
                pdf_ref: None,
            },
            page_index: 0,
            revision: 0,
            persisted_revision: 0,
            deleted: false,
            author: None,
            materialized: false,
            image_data: None,
            fields: value.as_object().unwrap().clone(),
        }
    }

    #[test]
    fn writer_precision_and_spellings_compare_equal() {
        let authored = entity(
            Kind::TextMarkup,
            json!({"subtype": "Underline", "contents": "a\u{200B}", "opacity": 0.8,
                "color": "#AA0000", "quadPoints": [{"left": 0.1, "top": 0.5, "width": 0.3, "height": 0.05}]}),
        );
        let read = entity(
            Kind::TextMarkup,
            json!({"subtype": "Underline", "contents": "a", "opacity": 0.800000011920929,
                "color": "#aa0000", "quadPoints": [{"left": 0.10000000001, "top": 0.49999999, "width": 0.3, "height": 0.05}],
                "selectedText": "derived"}),
        );
        let snap = Snapshot::from_entity(&authored);
        assert!(snap.matches_entity(&read));
        assert!(same_entity(&authored, &read));
        assert!(snap.changed_fields(&read).is_empty());
        assert_eq!(reconcile_key(&authored), reconcile_key(&read));
    }

    #[test]
    fn no_grid_boundary_and_one_point_on_a_14400_pt_page_differs() {
        let before = entity(
            Kind::TextBox,
            json!({"text": "Hi", "rect": {"left": 0.100_049_9, "top": 0.2, "width": 0.3, "height": 0.05},
                "rotation": 0, "fontSize": 14.12344, "color": "#111827"}),
        );
        let read_back = entity(
            Kind::TextBox,
            json!({"text": "Hi", "rect": {"left": 0.100_050_1, "top": 0.2, "width": 0.3, "height": 0.05},
                "rotation": 0, "fontSize": 14.1235, "color": "#111827"}),
        );
        let snap = Snapshot::from_entity(&before);
        assert!(snap.matches_entity(&read_back));
        assert!(snap.changed_fields(&read_back).is_empty());

        let moved = entity(
            Kind::TextBox,
            json!({"text": "Hi", "rect": {"left": 0.100_049_9 + 1.0 / 14_400.0, "top": 0.2, "width": 0.3, "height": 0.05},
                "rotation": 0, "fontSize": 14.12344, "color": "#111827"}),
        );
        assert!(!snap.matches_entity(&moved));
        assert_eq!(snap.changed_fields(&moved), vec!["rect"]);
    }

    #[test]
    fn integers_and_floats_of_one_value_compare_equal() {
        let a = entity(Kind::Shape, json!({"strokeWidth": 2, "tool": "draw"}));
        let b = entity(Kind::Shape, json!({"strokeWidth": 2.0, "tool": "draw"}));
        assert!(same_entity(&a, &b));
        assert!(Snapshot::from_entity(&a).matches_entity(&b));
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
        let implicit = entity(Kind::Shape, json!({"tool": "arrow"}));
        let explicit = entity(
            Kind::Shape,
            json!({"tool": "arrow", "pdfSubtype": "Line", "lineStartStyle": "none", "lineEndStyle": "closedArrow"}),
        );
        assert!(same_entity(&implicit, &explicit));
        assert!(Snapshot::from_entity(&implicit).matches_entity(&explicit));
        assert_eq!(reconcile_key(&implicit), reconcile_key(&explicit));
    }
}
