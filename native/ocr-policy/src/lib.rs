//! OCR quality decisions shared by the recognizer and the document job.
//! All recognition geometry is in raster pixels, before mapping back to PDF.
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use unicode_properties::{GeneralCategoryGroup as Category, UnicodeGeneralCategory};
use unicode_script::{Script as UnicodeScriptId, UnicodeScript};

pub mod early;
pub mod fusion;
pub mod language;
pub mod layer;
pub mod layout;
pub mod raster;
pub mod recognition;
pub mod selection;
pub mod sideways;
pub mod syriac;
pub mod tables;
pub use recognition::Script;

/// Left, top, right, bottom. PDF-painted and ML regions use unit coordinates.
pub type Rect = [f64; 4];
pub type Affine = [f64; 6];
/// Zero-based word ordinal in recognition order to corrected text.
pub type Edits = HashMap<usize, String>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Baseline {
    pub slope: f64,
    pub intercept: f64,
}

impl Baseline {
    fn moved(mut self, old: Rect, new: Rect) -> Self {
        self.intercept = old[3] + self.intercept + self.slope * (new[0] - old[0]) - new[3];
        self
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Word {
    /// Interior grapheme boundaries in reading order, as fractions of
    /// u16::MAX from the leading edge. Zero joins a multi-grapheme symbol.
    #[serde(skip)]
    pub cuts: Option<Box<[u16]>>,
    pub text: String,
    #[serde(rename = "box")]
    pub bbox: Rect,
    pub confidence: f64,
    pub direction: Direction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    pub kind: String,
    #[serde(rename = "box")]
    pub bbox: Rect,
    pub direction: Direction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline: Option<Baseline>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_angle: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub letter_height: Option<f64>,
    pub words: Vec<Word>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Paragraph {
    #[serde(rename = "box")]
    pub bbox: Rect,
    pub direction: Direction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    pub lines: Vec<Line>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Block {
    #[serde(rename = "box")]
    pub bbox: Rect,
    pub paragraphs: Vec<Paragraph>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Page {
    #[serde(rename = "box")]
    pub bbox: Rect,
    pub width: f64,
    pub height: f64,
    pub blocks: Vec<Block>,
}

impl Page {
    pub fn lines(&self) -> impl Iterator<Item = &Line> {
        self.blocks
            .iter()
            .flat_map(|b| &b.paragraphs)
            .flat_map(|p| &p.lines)
    }

    pub fn words(&self) -> impl Iterator<Item = &Word> {
        self.lines().flat_map(|l| &l.words)
    }
}

fn letter(c: char) -> bool {
    c.general_category_group() == Category::Letter
}

fn mark(c: char) -> bool {
    c.general_category_group() == Category::Mark
}

fn number(c: char) -> bool {
    c.general_category_group() == Category::Number
}

fn union(a: Rect, b: Rect) -> Rect {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn area([l, t, r, b]: Rect) -> f64 {
    (r - l).max(0.) * (b - t).max(0.)
}

fn intersection(a: Rect, b: Rect) -> f64 {
    area([
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ])
}

fn median(mut v: Vec<f64>) -> f64 {
    let i = v.len() / 2;
    if v.is_empty() {
        0.
    } else {
        *v.select_nth_unstable_by(i, f64::total_cmp).1
    }
}
