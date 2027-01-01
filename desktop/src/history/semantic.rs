//! The semantic identity and comparison of one annotation: a whitelist per kind, colours as
//! `#rrggbb`, exact authored text, and exact numeric comparison in memory. Identity,
//! revisions, timestamps and derived values (replies, selected text, recovery graphs, a label's
//! frame) are not read. Stored values keep authored precision.
//!
//! PDF rounding is considered ONLY at file borders where values read from a PDF meet values in
//! memory, measured from that page's `PageBox` (`PageRounding`: half an `f32` ULP per axis plus
//! the writer's integer snap, and four decimals for content-stream numbers). When a `PageBox` is
//! not known, the border falls back to exact comparison ("different", never "same").
//!
//! D28: text is not put in Unicode NFC here. The writers store what the editor committed, and a
//! read of the same bytes returns the same code points, so a round trip is unaffected.
use super::annotations::{Entity, Kind};
use crate::layout::PageBox;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::BTreeSet;

/// PDF point/degree tolerance for content-stream numbers (font sizes, stroke widths, rotations):
/// content streams format numbers to four decimals (max rounding 5e-5).
const POINT_TOLERANCE: f64 = 1e-4;
/// PDF `/CA` opacity tolerance: `f32` in `[0, 1]` (half-step ~6e-8) plus `1e-6` integer snap.
const OPACITY_TOLERANCE: f64 = 2e-6;

/// Half the distance to the next `f32` value at `x`: the tightest upper bound on
/// `|x - (x as f32) as f64|` evaluated at either the original or the rounded coordinate.
pub fn f32_half_step(x: f64) -> f64 {
    let abs = x.abs();
    if !abs.is_finite() {
        return 0.0;
    }
    let f = abs as f32;
    if !f.is_finite() {
        return 0.0;
    }
    0.5 * (f64::from(f.next_up()) - f64::from(f))
}

fn axis_tolerance(lo: f64, hi: f64) -> f64 {
    let span = (hi - lo).abs();
    if !lo.is_finite() || !hi.is_finite() || !span.is_finite() || span <= 0.0 {
        return 0.0;
    }
    // Each PDF edge rounds by at most half an f32 ULP at the largest coordinate on the axis,
    // plus the writer's 1e-6 integer snap (and up to 1e-6 cm rounding on placed images).
    (f32_half_step(lo.abs().max(hi.abs())) + 2e-6) / span
}

/// Per-axis PDF file rounding in marker space (`[0, 1]` fractions of the displayed page),
/// derived from one `PageBox`. Used only at borders where file reads meet in-memory values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageRounding {
    pub x: f64,
    pub y: f64,
}

impl PageRounding {
    pub fn for_page(page: PageBox) -> Self {
        let [x0, y0, x1, y1] = page.view_box;
        let (px, py) = (axis_tolerance(x0, x1), axis_tolerance(y0, y1));
        if page.rotation % 180 == 90 {
            Self { x: py, y: px }
        } else {
            Self { x: px, y: py }
        }
    }
}

/// Compares two marker-space `[left, top, width, height]` rectangles. Under file rounding, edges
/// `[left, top, right, bottom]` are compared independently so opposite-edge rounding never doubles.
fn same_rect_within(a: [f64; 4], b: [f64; 4], rounding: Option<PageRounding>) -> bool {
    match rounding {
        None => a == b,
        Some(r) => {
            let [al, at, aw, ah] = a;
            let [bl, bt, bw, bh] = b;
            (al - bl).abs() <= r.x
                && (at - bt).abs() <= r.y
                && ((al + aw) - (bl + bw)).abs() <= r.x
                && ((at + ah) - (bt + bh)).abs() <= r.y
        }
    }
}

fn same_point_within(a: [f64; 2], b: [f64; 2], rounding: Option<PageRounding>) -> bool {
    match rounding {
        None => a == b,
        Some(r) => (a[0] - b[0]).abs() <= r.x && (a[1] - b[1]).abs() <= r.y,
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

pub(crate) fn normalize_color_str(raw: &str) -> Cow<'_, str> {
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

fn normalize_author(author: Option<&str>) -> Option<&str> {
    author.map(str::trim).filter(|author| !author.is_empty())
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

pub(crate) fn shape_default<'a>(fields: &'a Map<String, Value>, key: &str) -> &'a str {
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
    Opacity(f64),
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
    fn is_numeric(&self) -> bool {
        matches!(
            self,
            Self::Rect(_)
                | Self::Rects(_)
                | Self::Points(_)
                | Self::Strokes(_)
                | Self::Opacity(_)
                | Self::Point(_)
                | Self::Angle(_)
        )
    }

    fn into_owned(self) -> Val<'static> {
        match self {
            Self::Text(s) => Val::Text(Cow::Owned(s.into_owned())),
            Self::Color(s) => Val::Color(Cow::Owned(s.into_owned())),
            Self::Str(s) => Val::Str(Cow::Owned(s.into_owned())),
            Self::Rect(r) => Val::Rect(r),
            Self::Rects(v) => Val::Rects(v),
            Self::Points(v) => Val::Points(v),
            Self::Strokes(v) => Val::Strokes(v),
            Self::Opacity(n) => Val::Opacity(n),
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

    // FreeText paint lives in the box's own frame. Its position on the page
    // matters to history, but only the dimensions affect its contents.
    fn same_label_paint(&self, other: &Val<'_>, rounding: Option<PageRounding>) -> bool {
        if let (Val::Rect([_, _, w, h]), Val::Rect([_, _, width, height])) = (self, other) {
            return same_rect_within([0., 0., *w, *h], [0., 0., *width, *height], rounding);
        }
        self.same(other, rounding)
    }

    fn same(&self, other: &Val<'_>, rounding: Option<PageRounding>) -> bool {
        use Val::*;
        match (self, other) {
            (Text(a), Text(b)) | (Color(a), Color(b)) | (Str(a), Str(b)) => a == b,
            (Rect(a), Rect(b)) => same_rect_within(*a, *b, rounding),
            (Rects(a), Rects(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b)
                        .all(|(x, y)| same_rect_within(*x, *y, rounding))
            }
            (Points(a), Points(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b)
                        .all(|(x, y)| same_point_within(*x, *y, rounding))
            }
            (Strokes(a), Strokes(b)) => {
                a.len() == b.len()
                    && a.iter().zip(b).all(|(x, y)| {
                        x.len() == y.len()
                            && x.iter()
                                .zip(y)
                                .all(|(p, q)| same_point_within(*p, *q, rounding))
                    })
            }
            (Opacity(a), Opacity(b)) => match rounding {
                None => a == b,
                Some(_) => (a - b).abs() <= OPACITY_TOLERANCE,
            },
            (Point(a), Point(b)) => match rounding {
                None => a == b,
                Some(_) => (a - b).abs() <= POINT_TOLERANCE,
            },
            (Angle(a), Angle(b)) => match rounding {
                None => a.rem_euclid(360.0) == b.rem_euclid(360.0),
                Some(_) => ((a - b + 180.0).rem_euclid(360.0) - 180.0).abs() <= POINT_TOLERANCE,
            },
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
            Self::Rect(_) | Self::Opacity(_) | Self::Point(_) | Self::Angle(_) => KeyVal::Numeric,
            Self::Raw(_) | Self::Absent => KeyVal::Absent,
        }
    }
}

fn read_value<'a>(kind: Kind, key: &str, value: Option<&'a Value>) -> Val<'a> {
    match (kind, key) {
        (Kind::TextBox, "text") | (Kind::Note | Kind::TextMarkup, "contents") => value
            .and_then(Value::as_str)
            .map(Cow::Borrowed)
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
        (Kind::TextMarkup | Kind::Shape, "opacity") => value
            .and_then(Value::as_f64)
            .map_or(Val::Absent, Val::Opacity),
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

/// Exact comparison of one authored field in memory (canonical text/colour normalization, exact numbers).
pub fn same_field(kind: Kind, key: &str, a: Option<&Value>, b: Option<&Value>) -> bool {
    same_field_within(kind, key, a, b, None)
}

/// Border comparison of one authored field under `rounding` (`None` = exact).
pub fn same_field_within(
    kind: Kind,
    key: &str,
    a: Option<&Value>,
    b: Option<&Value>,
    rounding: Option<PageRounding>,
) -> bool {
    read_value(kind, key, a).same(&read_value(kind, key, b), rounding)
}

pub fn keeps_label_paint(label: &Entity, key: &str, value: &Value) -> bool {
    read(label.kind, key, &label.fields)
        .same_label_paint(&read_value(label.kind, key, Some(value)), None)
}

/// Exact comparison of two live entities in memory.
pub fn same_entity(a: &Entity, b: &Entity) -> bool {
    same_entity_within(a, b, None)
}

/// Border comparison of two entities under `rounding` (`None` = exact).
pub fn same_entity_within(a: &Entity, b: &Entity, rounding: Option<PageRounding>) -> bool {
    a.kind == b.kind
        && a.page_index == b.page_index
        && a.deleted == b.deleted
        && normalize_author(a.author.as_deref()) == normalize_author(b.author.as_deref())
        && authored_names(a.kind)
            .iter()
            .all(|&key| read(a.kind, key, &a.fields).same(&read(b.kind, key, &b.fields), rounding))
}

fn keep_numeric_within(
    base: &Entity,
    preferred: &Entity,
    rounding: Option<PageRounding>,
    keep: impl Fn(&str) -> bool,
) -> Entity {
    let mut out = base.clone();
    let Some(rounding) = rounding else {
        return out;
    };
    if base.kind != preferred.kind {
        return out;
    }
    for &key in authored_names(base.kind) {
        if !keep(key) {
            continue;
        }
        let b = read(base.kind, key, &base.fields);
        if !b.is_numeric() {
            continue;
        }
        let p = read(preferred.kind, key, &preferred.fields);
        if !b.same(&p, None)
            && b.same(&p, Some(rounding))
            && let Some(value) = preferred.fields.get(key)
        {
            out.fields.insert(key.to_owned(), value.clone());
        }
    }
    out
}

/// Border 1 (re-read after Save or page operation): returns `parsed` while keeping `authored`'s
/// exact numeric fields wherever `parsed` equals `authored` within `rounding`.
pub fn preserve_authored_fields(
    authored: &Entity,
    parsed: &Entity,
    rounding: Option<PageRounding>,
) -> Entity {
    keep_numeric_within(parsed, authored, rounding, |_| true)
}

/// Border 1 for a dirty entity: preserves `authored`'s exact numeric fields only for keys selected
/// by `keep` (the fields still at the working baseline that were written to the file).
pub fn preserve_authored_fields_matching(
    authored: &Entity,
    parsed: &Entity,
    rounding: Option<PageRounding>,
    keep: impl Fn(&str) -> bool,
) -> Entity {
    keep_numeric_within(parsed, authored, rounding, keep)
}

/// Border 2 (crash recovery): returns `envelope` while adopting `file`'s exact numeric fields
/// wherever `envelope` equals `file` within `rounding` and `adopt(key)` is true.
pub fn adopt_file_fields_matching(
    envelope: &Entity,
    file: &Entity,
    rounding: Option<PageRounding>,
    adopt: impl Fn(&str) -> bool,
) -> Entity {
    keep_numeric_within(envelope, file, rounding, adopt)
}

#[cfg(test)]
pub fn adopt_file_fields(
    envelope: &Entity,
    file: &Entity,
    rounding: Option<PageRounding>,
) -> Entity {
    adopt_file_fields_matching(envelope, file, rounding, |_| true)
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
            author: normalize_author(entity.author.as_deref()).map(str::to_owned),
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

    /// Exact comparison between two snapshots.
    pub fn matches(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.page_index == other.page_index
            && self.deleted == other.deleted
            && self.author == other.author
            && self
                .values
                .iter()
                .zip(&other.values)
                .all(|(a, b)| a.same(b, None))
    }

    /// Exact comparison against a live `Entity`.
    pub fn matches_entity(&self, entity: &Entity) -> bool {
        self.matches_entity_within(entity, None)
    }

    /// Border comparison against a live `Entity` under `rounding` (`None` = exact).
    pub fn matches_entity_within(&self, entity: &Entity, rounding: Option<PageRounding>) -> bool {
        self.kind == entity.kind
            && self.page_index == entity.page_index
            && self.deleted == entity.deleted
            && self.author.as_deref() == normalize_author(entity.author.as_deref())
            && authored_names(entity.kind)
                .iter()
                .zip(&self.values)
                .all(|(&key, base)| base.same(&read(entity.kind, key, &entity.fields), rounding))
    }

    pub fn matches_label_paint(&self, label: &Entity, rounding: Option<PageRounding>) -> bool {
        self.kind == Kind::TextBox
            && label.kind == Kind::TextBox
            && self.page_index == label.page_index
            && authored_names(label.kind)
                .iter()
                .zip(&self.values)
                .all(|(&key, base)| {
                    base.same_label_paint(&read(label.kind, key, &label.fields), rounding)
                })
    }

    /// Border 1: rebuilds this baseline from `parsed` while preserving any authored numeric value
    /// from `self` that `parsed` matches within `rounding`.
    pub fn preserve_within(&self, parsed: &Entity, rounding: Option<PageRounding>) -> Self {
        let Some(rounding) = rounding else {
            return Self::from_entity(parsed);
        };
        if self.kind != parsed.kind || self.page_index != parsed.page_index {
            return Self::from_entity(parsed);
        }
        Self {
            kind: parsed.kind,
            page_index: parsed.page_index,
            deleted: parsed.deleted,
            author: normalize_author(parsed.author.as_deref()).map(str::to_owned),
            values: authored_names(parsed.kind)
                .iter()
                .zip(&self.values)
                .map(|(&key, base)| {
                    let read_val = read(parsed.kind, key, &parsed.fields);
                    if base.is_numeric() && base.same(&read_val, Some(rounding)) {
                        base.clone()
                    } else {
                        read_val.into_owned()
                    }
                })
                .collect(),
        }
    }

    /// Semantic field names of `entity` that differ from `self` (exact), in Electron's v3 `changedFields` order.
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
        if self.author.as_deref() != normalize_author(entity.author.as_deref()) {
            changed.push("author".to_owned());
        }
        if self.kind != entity.kind {
            changed.extend(authored_names(entity.kind).iter().map(|&k| k.to_owned()));
        } else {
            for (&key, base) in authored_names(entity.kind).iter().zip(&self.values) {
                if !base.same(&read(entity.kind, key, &entity.fields), None) {
                    changed.push(key.to_owned());
                }
            }
        }
        changed
    }

    /// Authored semantic field names of `entity` still matching `self` (exact).
    pub fn unchanged_authored_fields(&self, entity: &Entity) -> BTreeSet<String> {
        if self.kind != entity.kind {
            return BTreeSet::new();
        }
        authored_names(entity.kind)
            .iter()
            .zip(&self.values)
            .filter(|&(&key, base)| base.same(&read(entity.kind, key, &entity.fields), None))
            .map(|(&key, _)| key.to_owned())
            .collect()
    }
}

/// Exact, float-free bucket key for matching parsed annotations without an id or object reference.
/// Any two annotations with `same_entity_within(a, b, r)` share one `ReconcileKey`, so no rounding
/// boundary can hide a match; candidates inside the bucket are then filtered with `same_entity_within`.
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
        author: normalize_author(entity.author.as_deref()).map(str::to_owned),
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

    fn page(view_box: [f64; 4], rotation: u16, user_unit: f64) -> PageBox {
        PageBox {
            view_box,
            rotation,
            user_unit,
        }
    }

    #[test]
    fn in_memory_comparison_is_exact_while_border_uses_page_rounding() {
        let letter = page([0.0, 0.0, 612.0, 792.0], 0, 1.0);
        let rounding = Some(PageRounding::for_page(letter));
        let authored = entity(
            Kind::TextMarkup,
            json!({"subtype": "Underline", "contents": "a", "opacity": 0.8,
                "color": "#AA0000", "quadPoints": [{"left": 0.1, "top": 0.5, "width": 0.3, "height": 0.05}]}),
        );
        let read = entity(
            Kind::TextMarkup,
            json!({"subtype": "Underline", "contents": "a", "opacity": 0.800000011920929,
                "color": "#aa0000", "quadPoints": [{"left": 0.10000000001, "top": 0.49999999, "width": 0.3, "height": 0.05}],
                "selectedText": "derived"}),
        );
        let snap = Snapshot::from_entity(&authored);
        // In memory: exact, so even f32 opacity/coord drift differs until reconciled at a border.
        assert!(!snap.matches_entity(&read));
        assert!(!same_entity(&authored, &read));
        // At the border with the page box: within letter's f32 rounding.
        assert!(snap.matches_entity_within(&read, rounding));
        assert!(same_entity_within(&authored, &read, rounding));
        // Without a page box: safe direction is different.
        assert!(!same_entity_within(&authored, &read, None));
        assert_eq!(reconcile_key(&authored), reconcile_key(&read));

        // Border 1 preserves authored numbers; after that, exact comparison matches.
        let kept = preserve_authored_fields(&authored, &read, rounding);
        assert!(snap.matches_entity(&kept));
        assert_eq!(kept.fields["selectedText"], "derived");
        // Border 2 adopts the file's numbers; after that, exact comparison matches the file.
        let adopted = adopt_file_fields(&authored, &read, rounding);
        assert!(same_entity(&adopted, &read));
    }

    #[test]
    fn authored_text_and_author_preserve_zero_width_space_and_inner_bom() {
        let letter = page([0.0, 0.0, 612.0, 792.0], 0, 1.0);
        let rounding = Some(PageRounding::for_page(letter));
        for (kind, field) in [
            (Kind::TextBox, "text"),
            (Kind::Note, "contents"),
            (Kind::TextMarkup, "contents"),
        ] {
            let plain = entity(kind, json!({ field: "ab" }));
            for variant in ["a\u{200B}b", "ab\u{200B}", "a\u{FEFF}b", "\u{FEFF}ab"] {
                let with_sign = entity(kind, json!({ field: variant }));
                assert!(!same_entity(&plain, &with_sign), "{kind:?} {variant:?}");
                assert!(
                    !same_entity_within(&plain, &with_sign, rounding),
                    "{kind:?} {variant:?}"
                );
                assert!(!same_field(
                    kind,
                    field,
                    plain.fields.get(field),
                    with_sign.fields.get(field)
                ));
                assert_ne!(reconcile_key(&plain), reconcile_key(&with_sign));
                // Identical text with trailing U+200B or inner U+FEFF still matches itself.
                let same_again = entity(kind, json!({ field: variant }));
                assert!(same_entity(&with_sign, &same_again));
                assert!(Snapshot::from_entity(&with_sign).matches_entity(&same_again));
            }
        }
        let mut a = entity(Kind::Note, json!({"contents": "x"}));
        let mut b = a.clone();
        a.author = Some("Ada".into());
        b.author = Some("A\u{200B}da".into());
        assert!(!same_entity(&a, &b));
        assert!(!same_entity_within(&a, &b, rounding));
        b.author = Some("A\u{FEFF}da".into());
        assert!(!same_entity(&a, &b));
    }

    #[test]
    fn case_a_and_case_b_satisfy_both_rules_simultaneously() {
        // Case A: 14,400-unit page with /UserUnit 2, 7 px drag at 6400% zoom = 3.8e-6 of page.
        let wide = page([0.0, 0.0, 14_400.0, 14_400.0], 0, 2.0);
        let wide_round = PageRounding::for_page(wide);
        assert!(
            wide_round.x < 1e-7,
            "14400 pt page rounding should be ~3.4e-8, got {}",
            wide_round.x
        );
        let a_before = entity(
            Kind::TextBox,
            json!({"text": "Wide", "rect": {"left": 0.1, "top": 0.2, "width": 0.05, "height": 0.02},
                "rotation": 0, "fontSize": 24, "color": "#111827"}),
        );
        let a_moved = entity(
            Kind::TextBox,
            json!({"text": "Wide", "rect": {"left": 0.1 + 3.8e-6, "top": 0.2, "width": 0.05, "height": 0.02},
                "rotation": 0, "fontSize": 24, "color": "#111827"}),
        );
        assert!(!same_entity(&a_before, &a_moved));
        assert!(!same_entity_within(&a_before, &a_moved, Some(wide_round)));

        // Case B: narrow crop X [10000, 10100], authored 10012.00045 vs file 10012 (4.5e-6 of page).
        let crop = page([10_000.0, 0.0, 10_100.0, 792.0], 0, 1.0);
        let crop_round = PageRounding::for_page(crop);
        assert!(
            crop_round.x > 4.5e-6 && crop_round.x < 5.0e-6,
            "narrow crop rounding should cover 4.5e-6 without reaching 5e-6, got {}",
            crop_round.x
        );
        let authored_left = (10_012.000_45 - 10_000.0) / 100.0;
        let file_left = (10_012.0 - 10_000.0) / 100.0;
        let b_authored = [authored_left, 0.2, 0.68 - (authored_left - file_left), 0.1];
        let b_file = [file_left, 0.2, 0.68, 0.1];
        assert!(same_rect_within(b_authored, b_file, Some(crop_round)));
        assert!(!same_rect_within(b_authored, b_file, None));
        // A real 0.001 pt move (1e-5 of page) on the same crop still differs.
        let b_moved = [file_left + 1e-5, 0.2, 0.68, 0.1];
        assert!(!same_rect_within(b_moved, b_file, Some(crop_round)));
    }

    #[test]
    fn rotated_page_swaps_axis_rounding() {
        let rotated = page([10_000.0, 0.0, 10_100.0, 792.0], 90, 1.0);
        let r = PageRounding::for_page(rotated);
        assert!(r.y > 4.5e-6);
        assert!(r.x < 1e-7);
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
