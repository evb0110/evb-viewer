//! The OCR layer's content and fonts for a page that another crate writes. Its text is then the
//! same invisible layer as recognized text: it is searched, corrected and replaced alike.

use super::*;

pub struct Word {
    pub text: String,
    /// `[left, top, right, bottom]`, from the top left of the displayed page.
    pub rect: [f64; 4],
    pub space_after: bool,
}

pub struct Line {
    pub words: Vec<Word>,
    /// Degrees counterclockwise, for a line that is not upright.
    pub angle: Option<f64>,
}

pub struct Font {
    /// Its name in the page's resources.
    pub name: Vec<u8>,
    /// Two fonts with one key are the same font.
    pub key: Vec<u8>,
    pub objects: Document,
    pub root: ObjectId,
}

pub struct Text {
    pub content: Vec<u8>,
    pub fonts: Vec<Font>,
}

/// Draws `lines`, measured on a page of `size`, on an unturned page of `points` from `(0, 0)`.
pub fn draw(size: [f64; 2], points: [f64; 2], lines: Vec<Line>) -> Result<Text> {
    let direction = |text: &str| {
        if crate::text_layer::contains_rtl(text) {
            OcrTextDirection::Rtl
        } else {
            OcrTextDirection::Ltr
        }
    };
    let lines = lines
        .into_iter()
        .filter(|line| !line.words.is_empty())
        .map(|line| {
            let mut bbox = line.words[0].rect;
            for word in &line.words {
                bbox = [
                    bbox[0].min(word.rect[0]),
                    bbox[1].min(word.rect[1]),
                    bbox[2].max(word.rect[2]),
                    bbox[3].max(word.rect[3]),
                ];
            }
            let words: Vec<_> = line
                .words
                .into_iter()
                .map(|word| OcrStructuredWord {
                    direction: direction(&word.text),
                    text: word.text,
                    bbox: word.rect,
                    space_after: word.space_after,
                })
                .collect();
            let rtl = words
                .iter()
                .filter(|word| word.direction == OcrTextDirection::Rtl)
                .count();
            OcrStructuredLine {
                bbox,
                direction: if rtl * 2 > words.len() {
                    OcrTextDirection::Rtl
                } else {
                    OcrTextDirection::Ltr
                },
                baseline: None,
                text_angle: line.angle,
                paragraph_break: None,
                words,
            }
        })
        .collect();
    let mut layer = OcrStructuredPageLayer {
        raster_width_px: size[0],
        raster_height_px: size[1],
        rendered_width_px: None,
        rendered_height_px: None,
        preprocess_inverse: None,
        blocks: vec![OcrStructuredBlock {
            role: None,
            heading_level: None,
            table_cell: None,
            lines,
        }],
        has_bmp_words: false,
        has_astral_words: false,
    };
    layer.validate()?;
    let mut fonts = Vec::new();
    let mut font = |source: &[u8], key: &[u8], add: &dyn Fn(&mut Document) -> ObjectId| {
        let name = crate::text_layer::unique_font_name(&Dictionary::new(), source);
        let mut objects = Document::with_version("1.5");
        let root = add(&mut objects);
        fonts.push(Font {
            name: name.clone(),
            key: key.to_vec(),
            objects,
            root,
        });
        name
    };
    let page_fonts = OcrPageFonts {
        bmp: layer
            .has_bmp_words
            .then(|| font(b"f-0-0", b"", &add_tesseract_font)),
        companion: CompanionCodebook::from_layer(&layer)?.map(|codebook| OcrCompanionPageFont {
            name: font(b"astral", codebook.digest.as_bytes(), &|document| {
                add_companion_font(document, &codebook)
            }),
            codebook,
        }),
    };
    let scale = (points[0] / size[0], points[1] / size[1]);
    let content = layer_content(&layer, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], scale, &page_fonts)?;
    Ok(Text {
        content: [
            EVB_OCR_LAYER_BEGIN,
            content.bytes.as_slice(),
            EVB_OCR_LAYER_END,
        ]
        .concat(),
        fonts,
    })
}
