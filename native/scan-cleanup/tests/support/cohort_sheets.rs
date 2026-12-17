//! Synthetic 1-bit-style book sheets shaped like the CPA Vol. 3 scans: one
//! landscape sheet size, most sheets clean spreads, and the sheets whose own
//! evidence abstains. Shared by the CLI manifest tests and the WASM parity
//! tests so both read identical pixels.
#![allow(dead_code)]

use scan_primitives::GrayImage;

/// Sheet size at 150 DPI: the CPA CropBox aspect (1.432) at half resolution.
pub const WIDTH: usize = 980;
pub const HEIGHT: usize = 684;
pub const DPI: f64 = 150.0;
const PAPER: u8 = 250;
const INK: u8 = 15;
const TEXT_TOP: usize = 44;
const TEXT_BOTTOM: usize = HEIGHT - 44;

#[derive(Clone, Copy, Debug)]
pub enum Sheet {
    /// Two text pages meeting at a printed fold line, the cohort's anchors.
    Anchor { cutter: usize },
    /// Text on both leaves and a clean paper gutter with no fold line
    /// (cohort pages 30, 48 and 50).
    BilateralCleanGutter { left_end: usize, right_start: usize },
    /// Two text columns on the left leaf, a blank right leaf, and a narrow
    /// acquisition mark at the outer right edge (cohort page 72).
    LeftColumnsBlankRight,
    /// A short title on the right leaf and an intermittent binding mark at
    /// the fold (cohort page 54).
    SparseRightTitle,
    /// A dense right leaf facing a blank left leaf with a dark fold mark
    /// (CPA Vol. 5 page 3).
    DenseRightBlankLeftFold { fold: usize },
    /// Text lines running across the whole sheet: one landscape page.
    CrossingText,
    /// A hatched plate and its caption across the middle of the sheet.
    CrossingArtwork,
    /// Paper only.
    Blank,
    /// A portrait cover, a different sheet size.
    PortraitCover,
    /// A wider foldout, a different sheet size.
    Foldout,
}

fn text_block(gray: &mut GrayImage, x1: usize, x2: usize, top: usize, bottom: usize) {
    // Words of uneven length separated by gaps, on an 18 px baseline grid.
    for (row, y) in (top..bottom).step_by(18).enumerate() {
        let mut x = x1;
        let mut word = row % 5;
        while x < x2 {
            let length = 14 + (word * 7) % 23;
            for px in x..(x + length).min(x2) {
                for dy in 0..3 {
                    gray.set(px, y + dy, INK);
                }
            }
            x += length + 5;
            word += 1;
        }
    }
}

/// A title line of stroked capitals, 16 px tall with 2 px stems.
fn title(gray: &mut GrayImage, x1: usize, x2: usize, top: usize) {
    let mut x = x1;
    let mut letter = 0usize;
    while x + 10 <= x2 {
        for y in top..top + 16 {
            for dx in 0..2 {
                gray.set(x + dx, y, INK);
                gray.set(x + 7 + dx, y, INK);
            }
        }
        let bar = if letter.is_multiple_of(2) {
            top + 7
        } else {
            top
        };
        for px in x..x + 9 {
            for dy in 0..2 {
                gray.set(px, bar + dy, INK);
            }
        }
        x += 13 + if letter % 5 == 4 { 7 } else { 0 };
        letter += 1;
    }
}

fn vertical_mark(
    gray: &mut GrayImage,
    x: usize,
    width: usize,
    top: usize,
    bottom: usize,
    value: u8,
) {
    for y in top..bottom.min(gray.height()) {
        for px in x..(x + width).min(gray.width()) {
            gray.set(px, y, value);
        }
    }
}

pub fn render(sheet: Sheet) -> GrayImage {
    let (width, height) = match sheet {
        Sheet::PortraitCover => (HEIGHT, WIDTH),
        Sheet::Foldout => (WIDTH * 3 / 2, HEIGHT),
        _ => (WIDTH, HEIGHT),
    };
    let mut gray = GrayImage::new(width, height, PAPER);
    match sheet {
        Sheet::Anchor { cutter } => {
            text_block(&mut gray, 60, cutter - 48, TEXT_TOP, TEXT_BOTTOM);
            text_block(&mut gray, cutter + 48, WIDTH - 60, TEXT_TOP, TEXT_BOTTOM);
            for y in 4..HEIGHT - 4 {
                gray.set(cutter, y, 95);
                gray.set(cutter + 1, y, 175);
            }
        }
        Sheet::BilateralCleanGutter {
            left_end,
            right_start,
        } => {
            text_block(&mut gray, 60, left_end, TEXT_TOP, TEXT_BOTTOM);
            text_block(&mut gray, right_start, WIDTH - 60, TEXT_TOP, TEXT_BOTTOM);
        }
        Sheet::LeftColumnsBlankRight => {
            text_block(&mut gray, 66, 228, TEXT_TOP, TEXT_BOTTOM);
            text_block(&mut gray, 262, 440, TEXT_TOP, TEXT_BOTTOM);
            vertical_mark(
                &mut gray,
                WIDTH - 14,
                5,
                HEIGHT / 2 - 60,
                HEIGHT / 2 + 60,
                30,
            );
        }
        Sheet::SparseRightTitle => {
            title(&mut gray, 704, 772, 66);
            for top in (12..HEIGHT - 12).step_by(46) {
                vertical_mark(&mut gray, 486, 3, top, top + 16, 40);
            }
        }
        Sheet::DenseRightBlankLeftFold { fold } => {
            text_block(&mut gray, fold + 56, WIDTH - 60, TEXT_TOP, TEXT_BOTTOM);
            vertical_mark(&mut gray, fold, 6, 6, HEIGHT - 6, 40);
        }
        Sheet::CrossingText => {
            text_block(&mut gray, 60, WIDTH - 60, TEXT_TOP, TEXT_BOTTOM);
        }
        Sheet::CrossingArtwork => {
            // A framed, hatched plate across the middle with its caption: an
            // illustration printed on one landscape page.
            for y in HEIGHT / 6..HEIGHT * 3 / 4 {
                for x in WIDTH / 4..WIDTH * 3 / 4 {
                    let frame = !(HEIGHT / 6 + 3..HEIGHT * 3 / 4 - 3).contains(&y)
                        || !(WIDTH / 4 + 3..WIDTH * 3 / 4 - 3).contains(&x);
                    if frame || (x + y) % 9 < 2 {
                        gray.set(x, y, INK);
                    }
                }
            }
            title(&mut gray, WIDTH / 3, WIDTH * 2 / 3, HEIGHT * 3 / 4 + 24);
        }
        Sheet::Blank => {}
        Sheet::PortraitCover => {
            text_block(&mut gray, 120, HEIGHT - 120, 200, 330);
        }
        Sheet::Foldout => {
            text_block(&mut gray, 60, WIDTH * 3 / 2 - 60, TEXT_TOP, TEXT_BOTTOM);
        }
    }
    gray
}

/// The CPA-shaped cohort: anchors cut at 0.50 and 0.53, the five sheets whose
/// own evidence abstained, and the negative controls of the same size.
pub fn cohort() -> Vec<(&'static str, Sheet)> {
    let at = |ratio: f64| (WIDTH as f64 * ratio).round() as usize;
    vec![
        ("anchor-0.50-a", Sheet::Anchor { cutter: at(0.50) }),
        ("anchor-0.50-b", Sheet::Anchor { cutter: at(0.50) }),
        ("anchor-0.50-c", Sheet::Anchor { cutter: at(0.50) }),
        ("anchor-0.53-a", Sheet::Anchor { cutter: at(0.53) }),
        (
            "bilateral-text-edge",
            Sheet::BilateralCleanGutter {
                left_end: at(0.44),
                right_start: at(0.555),
            },
        ),
        (
            "bilateral-tight-right",
            Sheet::BilateralCleanGutter {
                left_end: at(0.445),
                right_start: at(0.502),
            },
        ),
        ("anchor-0.53-b", Sheet::Anchor { cutter: at(0.53) }),
        ("left-columns-blank-right", Sheet::LeftColumnsBlankRight),
        ("sparse-right-title", Sheet::SparseRightTitle),
        ("anchor-0.53-c", Sheet::Anchor { cutter: at(0.53) }),
        (
            "dense-right-blank-left-fold",
            Sheet::DenseRightBlankLeftFold { fold: at(0.48) },
        ),
        ("crossing-text", Sheet::CrossingText),
        ("crossing-artwork", Sheet::CrossingArtwork),
        ("blank", Sheet::Blank),
        ("anchor-0.50-d", Sheet::Anchor { cutter: at(0.50) }),
    ]
}
