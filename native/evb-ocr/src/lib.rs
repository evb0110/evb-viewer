//! In-memory page recognition using EVB's pinned traineddata files.
//! Caller supplies an ordered model list including any enabled sublanguages.
//! Raster coordinates are top-left, right and bottom exclusive.
mod arabic_numbers;
mod cuts;
mod dictionary;
mod projection;
pub use dictionary::{read_lexicon, read_word_list};
pub use projection::Recognition;

pub use evb_ocr_inference::result::{iter::StrongDirection, BBox, BlockKind, Orientation};
use evb_ocr_inference::{
    multilang::MultiEngine,
    page::{api::recognize_page_multi, thresh::ThresholdMethod},
    result::iter::Level,
    Engine, ImageRef as InferenceImageRef, PageOptions,
};
use evb_ocr_policy::recognition;
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

/// Raise this whenever the same page may be read differently, so that saved
/// results of an older reader are not mixed with new ones.
pub const REVISION: u32 = 11;

/// Set from outside when the job is cancelled.
#[derive(Clone, Copy, Default)]
pub(crate) struct Stop<'a>(Option<&'a AtomicBool>);

impl Stop<'_> {
    fn check(self) -> Result<(), String> {
        match self.0 {
            Some(stop) if stop.load(Ordering::Relaxed) => Err("the job was cancelled".into()),
            _ => Ok(()),
        }
    }
}

#[derive(Clone)]
pub struct Model {
    engine: Arc<Engine>,
}

impl Model {
    /// The caller must authenticate downloaded model bytes against the registry.
    pub fn from_bytes(code: &str, data: &[u8]) -> Result<Self, String> {
        let mut engine = Engine::from_bytes(data, None).map_err(|e| format!("{code}: {e}"))?;
        engine.code = code.to_owned();
        Ok(Self {
            engine: Arc::new(engine),
        })
    }
    pub fn from_path(code: &str, path: impl AsRef<Path>) -> Result<Self, String> {
        Self::from_bytes(code, &std::fs::read(path).map_err(|e| e.to_string())?)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Quality {
    #[default]
    Balanced,
    Accurate,
    PoorScan,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub dpi: i32,
    pub psm: i32,
    pub quality: Quality,
    pub characters: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            dpi: 300,
            psm: 3,
            quality: Quality::Balanced,
            characters: false,
        }
    }
}

/// Packed, row-major samples with no stride padding.
pub enum Image {
    Gray {
        width: usize,
        height: usize,
        data: Vec<u8>,
    },
    Rgb {
        width: usize,
        height: usize,
        data: Vec<u8>,
    },
}

/// Borrowed view of packed row-major samples, avoiding full-page buffer clones.
#[derive(Clone, Copy)]
pub enum ImageRef<'a> {
    Gray {
        width: usize,
        height: usize,
        data: &'a [u8],
    },
    Rgb {
        width: usize,
        height: usize,
        data: &'a [u8],
    },
}

impl Image {
    pub fn as_ref(&self) -> ImageRef<'_> {
        match self {
            Self::Gray {
                width,
                height,
                data,
            } => ImageRef::Gray {
                width: *width,
                height: *height,
                data,
            },
            Self::Rgb {
                width,
                height,
                data,
            } => ImageRef::Rgb {
                width: *width,
                height: *height,
                data,
            },
        }
    }
}

impl<'a> ImageRef<'a> {
    fn into_inference_ref(self) -> Result<(InferenceImageRef<'a>, bool), String> {
        let (w, h, data, channels) = match self {
            Self::Gray {
                width,
                height,
                data,
            } => (width, height, data, 1),
            Self::Rgb {
                width,
                height,
                data,
            } => (width, height, data, 3),
        };
        if w.checked_mul(h).and_then(|n| n.checked_mul(channels)) != Some(data.len()) {
            return Err("invalid OCR raster dimensions or length".into());
        }
        Ok(if channels == 1 {
            let is_binary = data.iter().all(|&v| v == 0 || v == 255);
            (InferenceImageRef::from_gray_slice(w, h, data), is_binary)
        } else {
            (InferenceImageRef::from_rgb_slice(w, h, data), false)
        })
    }
}

impl arabic_numbers::Lines for ImageRef<'_> {
    fn size(&self) -> [usize; 2] {
        let (Self::Gray { width, height, .. } | Self::Rgb { width, height, .. }) = *self;
        [width, height]
    }
    fn line(&self, y: usize, out: &mut Vec<u8>) {
        out.clear();
        match *self {
            Self::Gray { width, data, .. } => out.extend(&data[y * width..][..width]),
            Self::Rgb { width, data, .. } => {
                out.extend(data[3 * y * width..][..3 * width].chunks_exact(3).map(|p| {
                    let [r, g, b] = [p[0], p[1], p[2]].map(u32::from);
                    ((r * 19595 + g * 38470 + b * 7471 + 0x8000) >> 16) as u8
                }));
            }
        }
    }
}

#[derive(Debug)]
pub struct Character {
    pub text: String,
    pub bbox: BBox,
    pub confidence: f32,
    pub alternatives: Vec<(String, f32)>,
}
#[derive(Debug)]
pub struct Word {
    pub text: String,
    pub bbox: BBox,
    pub confidence: u8,
    pub direction: StrongDirection,
    pub language: String,
    pub spaces_before: i32,
    pub characters: Vec<Character>,
    cuts: Option<Box<[u16]>>,
}
#[derive(Debug)]
pub struct Line {
    pub kind: BlockKind,
    pub orientation: Orientation,
    pub letter_height: f32,
    pub block_bbox: BBox,
    pub paragraph_bbox: BBox,
    pub block: usize,
    pub paragraph: usize,
    pub bbox: BBox,
    pub baseline: Option<[i32; 4]>,
    pub rtl: bool,
    pub words: Vec<Word>,
}
/// Reuse the loaded networks across pages with the same recipe. Each call
/// starts a fresh recognition session, including language selection state.
pub struct Recognizer {
    engine: MultiEngine,
    options: Options,
    /// The Arabic or Persian model reads the page, so its digits get a second
    /// reading.
    arabic: bool,
    stop: Option<Arc<AtomicBool>>,
}
impl Recognizer {
    pub fn new(models: Vec<Model>, options: Options) -> Result<Self, String> {
        if models.is_empty() {
            return Err("no OCR models".into());
        }
        if !matches!(options.psm, 3..=11 | 13) || !(1..=10_000).contains(&options.dpi) {
            return Err("invalid page segmentation mode or DPI".into());
        }
        let codes: Vec<_> = models.iter().map(|m| m.engine.code.clone()).collect();
        let arabic = !options.characters
            && codes
                .iter()
                .any(|code| matches!(code.as_str(), "ara" | "fas"));
        let config = recognition::language_config(&codes, options.quality == Quality::Accurate);
        let mut langs = Vec::with_capacity(models.len());
        for Model { engine } in models {
            let mut p = engine.params.clone();
            // The legacy dictionary flags are distinct from the network's
            // own LSTM system DAWG, which is loaded with the model.
            for &(name, value) in &config.init_variables {
                if !p.set(name, value) {
                    return Err(format!("unsupported OCR parameter {name}"));
                }
            }
            if options.characters {
                p.set("lstm_choice_mode", "2");
            }
            let us = engine.us.clone();
            langs.push((engine.code.clone(), engine, p, us));
        }
        let mut engine = MultiEngine::from_shared_engines(langs);
        engine.set_page_seg_mode(options.psm);
        Ok(Self {
            engine,
            options,
            arabic,
            stop: None,
        })
    }
    /// The recognizer fails soon after `stop` is set.
    pub fn stopped_by(mut self, stop: Option<Arc<AtomicBool>>) -> Self {
        self.stop = stop;
        self
    }
    pub fn recognize(&self, image: Image) -> Result<Vec<Line>, String> {
        self.recognize_borrowed_with_threads(image.as_ref(), 1)
    }
    pub fn recognize_borrowed(&self, image: ImageRef<'_>) -> Result<Vec<Line>, String> {
        self.recognize_borrowed_with_threads(image, 1)
    }
    pub fn recognize_borrowed_with_threads(
        &self,
        image: ImageRef<'_>,
        threads: usize,
    ) -> Result<Vec<Line>, String> {
        let (img_ref, is_binary_gray) = image.into_inference_ref()?;
        let params = self.engine.main_params();
        let mut settings = PageOptions::from_params(params, 0);
        settings.user_dpi = self.options.dpi;
        settings.threads = threads.max(1);
        if self.options.quality == Quality::PoorScan && !is_binary_gray {
            settings.threshold.method = ThresholdMethod::Sauvola;
        }
        let page =
            recognize_page_multi(&self.engine, img_ref, &settings).map_err(|e| e.to_string())?;
        let mut it = page.iter();
        it.set_preserve_interword_spaces(params.bool("preserve_interword_spaces"));
        let mut lines = Vec::<Line>::new();
        let mut readings = Vec::new();
        let (mut block, mut paragraph) = (0, 0);
        while !it.empty(Level::Block) {
            if it.block_kind().is_image() || it.block_kind().is_line() {
                if !it.next(Level::Block) {
                    break;
                }
                continue;
            }
            if let (Some(word), Some(line), Some(area), Some(para)) =
                (it.word(), it.line(), it.block(), it.paragraph())
            {
                if it.is_at_beginning_of(Level::Block) {
                    block += 1;
                }
                if it.is_at_beginning_of(Level::Para) {
                    paragraph += 1;
                }
                if it.is_at_beginning_of(Level::TextLine) {
                    lines.push(Line {
                        block,
                        paragraph,
                        kind: area.kind,
                        orientation: area.orientation,
                        block_bbox: area.bbox,
                        paragraph_bbox: para.bbox,
                        letter_height: it.row_attributes().unwrap_or_default().0,
                        bbox: line.bbox,
                        baseline: it.baseline(Level::TextLine),
                        rtl: !it.paragraph_is_ltr(),
                        words: vec![],
                    });
                }
                // The word iterator adds bidi controls for plain text exports.
                // EVB keeps direction separately and drops whitespace-only boxes.
                let raw = it.utf8_text(Level::Word).unwrap_or_default();
                let text = raw.trim_matches(|c: char| {
                    c.is_whitespace() || matches!(c, '\u{200e}' | '\u{200f}')
                });
                if !text.is_empty() {
                    let characters = if self.options.characters {
                        character_choices(
                            it.clone(),
                            word,
                            params.double("lstm_rating_coefficient"),
                        )
                    } else {
                        Vec::new()
                    };
                    let line = lines.last_mut().ok_or("missing OCR line")?;
                    let place = line.words.len();
                    let direction = it.word_direction();
                    line.words.push(Word {
                        cuts: if area.orientation == Orientation::PageUp {
                            cuts::measure(word, text, direction)
                        } else {
                            None
                        },
                        text: text.to_owned(),
                        bbox: word.bbox,
                        confidence: word.confidence as u8,
                        language: word.lang.clone(),
                        spaces_before: it.blanks_before_word(),
                        direction,
                        characters,
                    });
                    if self.arabic {
                        readings.push(arabic_numbers::Reading {
                            line: lines.len() - 1,
                            word: place,
                            signs: symbols(it.clone()),
                        });
                    }
                }
            }
            if !it.next(Level::Word) {
                break;
            }
        }
        if self.arabic {
            let stop = Stop(self.stop.as_deref());
            arabic_numbers::correct(&mut lines, readings, image, stop)?;
        }
        lines.retain(|line| !line.words.is_empty());
        Ok(lines)
    }
}

/// The signs of a word with their boxes, in reading order.
fn symbols(mut symbol: evb_ocr_inference::result::iter::ResultIter<'_>) -> Vec<Character> {
    let mut characters = Vec::new();
    while let Some(ch) = symbol.symbol() {
        characters.push(Character {
            text: ch.text.clone(),
            bbox: ch.bbox,
            confidence: ch.confidence,
            alternatives: Vec::new(),
        });
        if !symbol.next(Level::Symbol) || symbol.is_at_beginning_of(Level::Word) {
            break;
        }
    }
    characters
}

// As in Tesseract's ChoiceIterator, leading spaces consume groups only
// when the network actually returned a leading space. A symbol index is
// a geometric index even when iteration proceeds in RTL reading order.
fn character_choices(
    mut symbol: evb_ocr_inference::result::iter::ResultIter<'_>,
    word: &evb_ocr_inference::result::WordResult,
    coefficient: f64,
) -> Vec<Character> {
    let mut characters = Vec::with_capacity(word.symbols.len());
    let offset = if word
        .lstm_choices
        .first()
        .and_then(|g| g.first())
        .is_some_and(|c| c.0 != " ")
    {
        0
    } else {
        symbol.blanks_before_word().max(0) as usize
    };
    while let Some(ch) = symbol.symbol() {
        let alternatives = word
            .lstm_choices
            .get(symbol.symbol_index() + offset)
            .into_iter()
            .flatten()
            .filter(|(s, _)| s != " ")
            .map(|(s, r)| {
                (
                    s.clone(),
                    ((100. - coefficient * f64::from(*r)) as f32).clamp(0., 100.),
                )
            })
            .collect();
        characters.push(Character {
            text: ch.text.clone(),
            bbox: ch.bbox,
            confidence: ch.confidence,
            alternatives,
        });
        if !symbol.next(Level::Symbol) || symbol.is_at_beginning_of(Level::Word) {
            break;
        }
    }

    characters
}
