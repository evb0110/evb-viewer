//! In-memory page recognition using EVB's pinned traineddata files.
//! Caller supplies an ordered model list including any enabled sublanguages.
//! Raster coordinates are top-left, right and bottom exclusive.
mod dictionary;
mod projection;
pub use dictionary::{read_lexicon, read_word_list};
pub use projection::Recognition;

pub use evb_ocr_inference::result::{iter::StrongDirection, BBox, BlockKind, Orientation};
use evb_ocr_inference::{
    multilang::MultiEngine,
    page::{api::recognize_page_multi, thresh::ThresholdMethod},
    result::iter::Level,
    Engine, Gray, PageOptions, Pix, Rgb,
};
use evb_ocr_policy::recognition;
use std::path::Path;

pub struct Model {
    engine: Engine,
}

impl Model {
    /// The caller must authenticate downloaded model bytes against the registry.
    pub fn from_bytes(code: &str, data: &[u8]) -> Result<Self, String> {
        let mut engine = Engine::from_bytes(data, None).map_err(|e| format!("{code}: {e}"))?;
        engine.code = code.to_owned();
        Ok(Self { engine })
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
impl Image {
    fn into_pix(self) -> Result<Pix, String> {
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
            Pix::Gray(Gray { w, h, data })
        } else {
            Pix::Rgb(Rgb { w, h, data })
        })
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
        let config = recognition::language_config(&codes, options.quality == Quality::Accurate);
        let mut langs = Vec::with_capacity(models.len());
        for Model { mut engine } in models {
            let p = &mut engine.params;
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
            let params = p.clone();
            let us = engine.us.clone();
            langs.push((engine.code.clone(), engine, params, us));
        }
        let mut engine = MultiEngine::from_engines(langs);
        engine.set_page_seg_mode(options.psm);
        Ok(Self { engine, options })
    }
    pub fn recognize(&self, image: Image) -> Result<Vec<Line>, String> {
        let pix = image.into_pix()?;
        let params = self.engine.main_params();
        let mut settings = PageOptions::from_params(params, 0);
        settings.user_dpi = self.options.dpi;
        if self.options.quality == Quality::PoorScan
            && !matches!(&pix, Pix::Gray(g) if g.data.iter().all(|&v| v == 0 || v == 255))
        {
            settings.threshold.method = ThresholdMethod::Sauvola;
        }
        let page = recognize_page_multi(&self.engine, (&pix).into(), &settings)
            .map_err(|e| e.to_string())?;
        let mut it = page.iter();
        it.set_preserve_interword_spaces(params.bool("preserve_interword_spaces"));
        let mut lines = Vec::<Line>::new();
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
                    lines
                        .last_mut()
                        .ok_or("missing OCR line")?
                        .words
                        .push(Word {
                            text: text.to_owned(),
                            bbox: word.bbox,
                            confidence: word.confidence as u8,
                            language: word.lang.clone(),
                            spaces_before: it.blanks_before_word(),
                            direction: it.word_direction(),
                            characters,
                        });
                }
            }
            if !it.next(Level::Word) {
                break;
            }
        }
        lines.retain(|line| !line.words.is_empty());
        Ok(lines)
    }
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
