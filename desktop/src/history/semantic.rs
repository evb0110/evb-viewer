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

/// Marker-space (`[0, 1]` page fraction) and opacity tolerance: covers PDF `f32` rounding even on
/// a narrow crop box (200 pt) at a large crop origin (> 10,000 pt), while keeping a 5e-6 move and
/// a 1 pt move on a 14,400 pt page (~6.94e-5) distinct.
pub const PAGE_TOLERANCE: f64 = 4e-6;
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

/// `#rrggbb` for the hex and named spellings the editors and parsers produce; anything else stays as
/// written, lower case, so a malformed value still compares stably.
pub fn color(value: Option<&Value>) -> Value {
    match value.and_then(Value::as_str).map(normalize_color_str) {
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

fn normalize_author(author: Option<&str>) -> Option<Cow<'_, str>> {
    author
        .map(str::trim)
        .filter(|author| !author.is_empty())
        .map(strip_placeholders)
}

fn parse_rect(value: &Value) -> Option<[f64; 4]> {
    let map = value.as_object()?;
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

fn authored_names(kind: Kind) -> &'static [&'static str] {
    &names(kind)[4..]
}

#[derive(Clone, Debug)]
enum Val<'a> {
    Text(Cow<'a, str>),
    Color(Cow<'a, str>),
    Str(Cow<'a, str>),
    Rect([f64; 4]),
    Rects(Vec<[f64; 4]>),
    Points(Vec<[f64; 2]>),
    Strokes(Vec<Vec<[f64; 2]>>),
    Page(f64),
    Point(f64),
    Angle(f64),
    Flag(bool),
    Image {
        bytes: Option<u64>,
        sha256: Option<Cow<'a, str>>,
    },
    Raw(Cow<'a, Value>),
    Absent,
}

impl Val<'_> {
    fn into_owned(self) -> Val<'static> {
        match self {
            Self::Text(s) => Val::Text(Cow::Owned(s.into_owned())),
            Self::Color(s) => Val::Color(Cow::Owned(s.into_owned())),
            Self::Str(s) => Val::Str(Cow::Owned(s.into_owned())),
            Self::Rect(r) => Val::Rect(r),
            Self::Rects(v) => Val::Rects(v),
            Self::Points(v) => Val::Points(v),
            Self::Strokes(v) => Val::Strokes(v),
            Self::Page(n) => Val::Page(n),
            Self::Point(n) => Val::Point(n),
            Self::Angle(n) => Val::Angle(n),
            Self::Flag(b) => Val::Flag(b),
            Self::Image { bytes, sha256 } => Val::Image {
                bytes,
                sha256: sha256.map(|s| Cow::Owned(s.to_ascii_lowercase())),
            },
            Self::Raw(v) => Val::Raw(Cow::Owned(v.into_owned())),
            Self::Absent => Val::Absent,
        }
    }

    fn same(&self, other: &Val<'_>, exact: bool) -> bool {
        use Val::*;
        match (self, other) {
            (Text(a), Text(b)) | (Color(a), Color(b)) | (Str(a), Str(b)) => a == b,
            (Rect(a), Rect(b)) => {
                if exact {
                    a == b
                } else {
                    same_rect(*a, *b)
                }
            }
            (Rects(a), Rects(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b)
                        .all(|(x, y)| if exact { x == y } else { same_rect(*x, *y) })
            }
            (Points(a), Points(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b)
                        .all(|(x, y)| if exact { x == y } else { same_point(*x, *y) })
            }
            (Strokes(a), Strokes(b)) => {
                a.len() == b.len()
                    && a.iter().zip(b).all(|(x, y)| {
                        x.len() == y.len()
                            && x.iter()
                                .zip(y)
                                .all(|(p, q)| if exact { p == q } else { same_point(*p, *q) })
                    })
            }
            (Page(a), Page(b)) => {
                if exact {
                    a == b
                } else {
                    same_page_number(*a, *b)
                }
            }
            (Point(a), Point(b)) => {
                if exact {
                    a == b
                } else {
                    same_point_number(*a, *b)
                }
            }
            (Angle(a), Angle(b)) => {
                if exact {
                    a == b
                } else {
                    same_angle(*a, *b)
                }
            }
            (Flag(a), Flag(b)) => a == b,
            (
                Image {
                    bytes: ab,
                    sha256: asha,
                },
                Image {
                    bytes: bb,
                    sha256: bsha,
                },
            ) => {
                ab == bb
                    && match (asha, bsha) {
                        (None, None) => true,
                        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                        _ => false,
                    }
            }
            (Raw(a), Raw(b)) => a == b,
            (Absent, Absent) => true,
            _ => false,
        }
    }

    fn key_val(self) -> KeyVal {
        match self {
            Self::Text(s) | Self::Color(s) | Self::Str(s) => KeyVal::Str(s.into_owned()),
            Self::Flag(b) => KeyVal::Flag(b),
            Self::Image { bytes, sha256 } => {
                KeyVal::Image(bytes, sha256.map(|s| s.to_ascii_lowercase()))
            }
            Self::Rects(v) => KeyVal::Len(v.len()),
            Self::Points(v) => KeyVal::Len(v.len()),
            Self::Strokes(v) => KeyVal::Len(v.len()),
            Self::Rect(_) | Self::Page(_) | Self::Point(_) | Self::Angle(_) => KeyVal::Numeric,
            Self::Raw(_) | Self::Absent => KeyVal::Absent,
        }
    }
}

fn read_value<'a>(kind: Kind, key: &str, value: Option<&'a Value>) -> Val<'a> {
    match (kind, key) {
        (Kind::TextBox, "text") | (Kind::Note | Kind::TextMarkup, "contents") => value
            .and_then(Value::as_str)
            .map(strip_placeholders)
            .map_or(Val::Absent, Val::Text),
        (Kind::TextBox | Kind::PlacedImage | Kind::Shape, "rect") | (Kind::Note, "position") => {
            value.and_then(parse_rect).map_or(Val::Absent, Val::Rect)
        }
        (Kind::TextMarkup, "quadPoints") => value
            .and_then(Value::as_array)
            .and_then(|items| items.iter().map(parse_rect).collect::<Option<Vec<_>>>())
            .map_or(Val::Absent, Val::Rects),
        (Kind::Shape, "points") => value
            .and_then(Value::as_array)
            .and_then(|items| items.iter().map(parse_point).collect::<Option<Vec<_>>>())
            .map_or(Val::Absent, Val::Points),
        (Kind::Shape, "strokes") => value
            .and_then(Value::as_array)
            .and_then(|strokes| {
                strokes
                    .iter()
                    .map(|stroke| {
                        stroke
                            .as_array()?
                            .iter()
                            .map(parse_point)
                            .collect::<Option<Vec<_>>>()
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .map_or(Val::Absent, Val::Strokes),
        (Kind::TextBox, "fontSize") | (Kind::Shape, "strokeWidth") => value
            .and_then(Value::as_f64)
            .map_or(Val::Absent, Val::Point),
        (Kind::TextBox | Kind::PlacedImage, "rotation") => value
            .and_then(Value::as_f64)
            .map_or(Val::Absent, Val::Angle),
        (Kind::TextMarkup | Kind::Shape, "opacity") => {
            value.and_then(Value::as_f64).map_or(Val::Absent, Val::Page)
        }
        (Kind::TextBox | Kind::Note | Kind::TextMarkup, "color")
        | (Kind::Shape, "strokeColor" | "fill") => value
            .and_then(Value::as_str)
            .map(normalize_color_str)
            .map_or(Val::Absent, Val::Color),
        (Kind::Note, "open") => value
            .and_then(Value::as_bool)
            .map_or(Val::Absent, Val::Flag),
        (Kind::TextMarkup, "subtype")
        | (Kind::Shape, "tool" | "pdfSubtype" | "lineStartStyle" | "lineEndStyle") => value
            .and_then(Value::as_str)
            .map(Cow::Borrowed)
            .map_or(Val::Absent, Val::Str),
        (Kind::PlacedImage, "image") => match value.and_then(Value::as_object) {
            Some(map) => Val::Image {
                bytes: map.get("byteLength").and_then(Value::as_u64),
                sha256: map.get("sha256").and_then(Value::as_str).map(Cow::Borrowed),
            },
            None => Val::Image {
                bytes: None,
                sha256: None,
            },
        },
        _ => value.map_or(Val::Absent, |v| Val::Raw(Cow::Borrowed(v))),
    }
}

fn read<'a>(kind: Kind, key: &str, fields: &'a Map<String, Value>) -> Val<'a> {
    match (kind, key) {
        (Kind::Shape, "pdfSubtype" | "lineStartStyle" | "lineEndStyle") => {
            Val::Str(Cow::Borrowed(shape_default(fields, key)))
        }
        _ => read_value(kind, key, fields.get(key)),
    }
}

/// Compares one authored field of `kind` using the PDF-rounding rule for numeric fields and
/// canonical normalization for text and colours. Non-semantic keys fall back to exact equality.
pub fn same_field(kind: Kind, key: &str, a: Option<&Value>, b: Option<&Value>) -> bool {
    read_value(kind, key, a).same(&read_value(kind, key, b), false)
}

/// Compares two live entities directly under the PDF-rounding rule.
pub fn same_entity(a: &Entity, b: &Entity) -> bool {
    a.kind == b.kind
        && a.page_index == b.page_index
        && a.deleted == b.deleted
        && normalize_author(a.author.as_deref()) == normalize_author(b.author.as_deref())
        && authored_names(a.kind)
            .iter()
            .all(|&key| read(a.kind, key, &a.fields).same(&read(b.kind, key, &b.fields), false))
}

/// An owned, unquantized semantic snapshot of one annotation: what `SavedEntry`, original-label
/// tracking, and the in-memory preview cache keep instead of a quantized JSON string.
#[derive(Clone, Debug)]
pub struct Snapshot {
    kind: Kind,
    page_index: u32,
    deleted: bool,
    author: Option<String>,
    values: Vec<Val<'static>>,
}

impl Snapshot {
    pub fn from_entity(entity: &Entity) -> Self {
        Self {
            kind: entity.kind,
            page_index: entity.page_index,
            deleted: entity.deleted,
            author: normalize_author(entity.author.as_deref()).map(Cow::into_owned),
            values: authored_names(entity.kind)
                .iter()
                .map(|&key| read(entity.kind, key, &entity.fields).into_owned())
                .collect(),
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
        self.kind == other.kind
            && self.page_index == other.page_index
            && self.deleted == other.deleted
            && self.author == other.author
            && self
                .values
                .iter()
                .zip(&other.values)
                .all(|(a, b)| a.same(b, false))
    }

    /// Tolerant comparison against a live `Entity`.
    pub fn matches_entity(&self, entity: &Entity) -> bool {
        self.matches_entity_mode(entity, false)
    }

    /// Exact float comparison against a live `Entity`: for the in-memory FreeText preview cache,
    /// which never crosses a PDF write/read round-trip.
    pub fn exact_matches_entity(&self, entity: &Entity) -> bool {
        self.matches_entity_mode(entity, true)
    }

    fn matches_entity_mode(&self, entity: &Entity, exact: bool) -> bool {
        self.kind == entity.kind
            && self.page_index == entity.page_index
            && self.deleted == entity.deleted
            && self.author.as_deref() == normalize_author(entity.author.as_deref()).as_deref()
            && authored_names(entity.kind)
                .iter()
                .zip(&self.values)
                .all(|(&key, base)| base.same(&read(entity.kind, key, &entity.fields), exact))
    }

    /// Semantic field names of `entity` that differ from `self`, in Electron's v3 `changedFields` order.
    pub fn changed_fields(&self, entity: &Entity) -> Vec<String> {
        let mut changed = Vec::new();
        if self.kind != entity.kind {
            changed.push("kind".to_owned());
        }
        if self.page_index != entity.page_index {
            changed.push("pageIndex".to_owned());
        }
        if self.deleted != entity.deleted {
            changed.push("deleted".to_owned());
        }
        if self.author.as_deref() != normalize_author(entity.author.as_deref()).as_deref() {
            changed.push("author".to_owned());
        }
        if self.kind != entity.kind {
            changed.extend(authored_names(entity.kind).iter().map(|&k| k.to_owned()));
        } else {
            for (&key, base) in authored_names(entity.kind).iter().zip(&self.values) {
                if !base.same(&read(entity.kind, key, &entity.fields), false) {
                    changed.push(key.to_owned());
                }
            }
        }
        changed
    }

    /// Authored semantic field names of `entity` still matching `self`.
    pub fn unchanged_authored_fields(&self, entity: &Entity) -> BTreeSet<String> {
        if self.kind != entity.kind {
            return BTreeSet::new();
        }
        authored_names(entity.kind)
            .iter()
            .zip(&self.values)
            .filter(|&(&key, base)| base.same(&read(entity.kind, key, &entity.fields), false))
            .map(|(&key, _)| key.to_owned())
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
    values: Vec<KeyVal>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum KeyVal {
    Str(String),
    Flag(bool),
    Image(Option<u64>, Option<String>),
    Len(usize),
    Numeric,
    Absent,
}

pub fn reconcile_key(entity: &Entity) -> ReconcileKey {
    ReconcileKey {
        kind: entity.kind,
        page_index: entity.page_index,
        author: normalize_author(entity.author.as_deref()).map(Cow::into_owned),
        values: authored_names(entity.kind)
            .iter()
            .map(|&key| read(entity.kind, key, &entity.fields).key_val())
            .collect(),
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
        assert!(snap.matches(&Snapshot::from_entity(&read)));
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

        // 5e-6 remains a real move above PAGE_TOLERANCE (4e-6).
        let five_micro = entity(
            Kind::TextBox,
            json!({"text": "Hi", "rect": {"left": 0.100_049_9 + 5e-6, "top": 0.2, "width": 0.3, "height": 0.05},
                "rotation": 0, "fontSize": 14.12344, "color": "#111827"}),
        );
        assert!(!snap.matches_entity(&five_micro));
    }

    #[test]
    fn malformed_list_elements_compare_consistently_across_all_paths() {
        let bad_quads = entity(
            Kind::TextMarkup,
            json!({"subtype": "Highlight", "contents": "", "color": "#ffdf40", "opacity": 0.5,
                "quadPoints": [{"left": 0.1, "top": 0.2, "width": 0.3, "height": 0.05}, "corrupt"]}),
        );
        let good_quads = entity(
            Kind::TextMarkup,
            json!({"subtype": "Highlight", "contents": "", "color": "#ffdf40", "opacity": 0.5,
                "quadPoints": [{"left": 0.1, "top": 0.2, "width": 0.3, "height": 0.05}]}),
        );
        let bad_snap = Snapshot::from_entity(&bad_quads);
        assert!(bad_snap.matches_entity(&bad_quads));
        assert!(bad_snap.exact_matches_entity(&bad_quads));
        assert!(bad_snap.matches(&bad_snap));
        assert!(same_entity(&bad_quads, &bad_quads));
        assert!(same_field(
            Kind::TextMarkup,
            "quadPoints",
            bad_quads.fields.get("quadPoints"),
            bad_quads.fields.get("quadPoints"),
        ));
        assert!(bad_snap.changed_fields(&bad_quads).is_empty());
        assert!(!bad_snap.matches_entity(&good_quads));
        assert!(!same_entity(&bad_quads, &good_quads));

        let bad_strokes = entity(
            Kind::Shape,
            json!({"tool": "draw", "strokes": [[{"x": 0.1, "y": 0.2}, {"x": "bad"}]],
                "strokeColor": "#000000", "strokeWidth": 2, "opacity": 1}),
        );
        let strokes_snap = Snapshot::from_entity(&bad_strokes);
        assert!(strokes_snap.matches_entity(&bad_strokes));
        assert!(same_entity(&bad_strokes, &bad_strokes));
        assert!(strokes_snap.changed_fields(&bad_strokes).is_empty());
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
