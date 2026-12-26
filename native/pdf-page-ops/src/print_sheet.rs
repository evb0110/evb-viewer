//! Pure sheet layout geometry shared across print backends.
//!
//! Coordinates are in PDF points (1/72 inch) with origin at the lower-left
//! corner of the physical sheet, X increasing right and Y increasing up.

const A4_WIDTH_PT: f64 = 595.28;
const A4_HEIGHT_PT: f64 = 841.89;
#[cfg(test)]
const PT_PER_INCH: f64 = 72.0;
#[cfg(test)]
const MM_PER_INCH: f64 = 25.4;

/// A gain smaller than one percent is treated as rounding rather than a reason
/// to turn a page or sheet.
const AUTO_TURN_GAIN: f64 = 1.01;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintViewMode {
    Single,
    Facing,
    FacingFirstSingle,
}

impl PrintViewMode {
    pub fn parse(value: &str) -> std::result::Result<Self, String> {
        match value {
            "single" => Ok(Self::Single),
            "facing" => Ok(Self::Facing),
            "facing-first-single" => Ok(Self::FacingFirstSingle),
            _ => Err(format!("Invalid print view mode: {value}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintOrientation {
    Auto,
    Portrait,
    Landscape,
}

impl PrintOrientation {
    pub fn parse(value: &str) -> std::result::Result<Self, String> {
        match value {
            "auto" => Ok(Self::Auto),
            "portrait" => Ok(Self::Portrait),
            "landscape" => Ok(Self::Landscape),
            _ => Err(format!("Invalid print orientation: {value}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintScaling {
    /// Shrink oversized content to fit the printable area; never enlarge.
    ShrinkToFit,
    /// Scale uniformly up or down to fill the printable area.
    Fit,
    /// Print at 1:1 (scale 1.0), centred in the printable area.
    ActualSize,
}

impl PrintScaling {
    pub fn parse(value: &str) -> std::result::Result<Self, String> {
        match value {
            "shrink-to-fit" => Ok(Self::ShrinkToFit),
            "fit" => Ok(Self::Fit),
            "actual-size" => Ok(Self::ActualSize),
            _ => Err(format!("Invalid print scaling: {value}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrintDirection {
    Ltr,
    Rtl,
}

impl PrintDirection {
    pub fn parse(value: &str) -> std::result::Result<Self, String> {
        match value {
            "ltr" => Ok(Self::Ltr),
            "rtl" => Ok(Self::Rtl),
            _ => Err(format!("Invalid print direction: {value}")),
        }
    }
}

/// An axis-aligned rectangle in physical sheet space (PDF points, lower-left origin).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SheetRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Physical paper dimensions and hardware margins, in PDF points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrintPaper {
    pub width: f64,
    pub height: f64,
    pub margin_left: f64,
    pub margin_right: f64,
    pub margin_top: f64,
    pub margin_bottom: f64,
}

impl PrintPaper {
    pub fn borderless(width: f64, height: f64) -> Self {
        Self {
            width: positive_dimension(width),
            height: positive_dimension(height),
            margin_left: 0.0,
            margin_right: 0.0,
            margin_top: 0.0,
            margin_bottom: 0.0,
        }
    }

    pub fn a4() -> Self {
        Self::borderless(A4_WIDTH_PT, A4_HEIGHT_PT)
    }

    /// Builds a paper description from physical size and a top-left printable
    /// area in points (as reported by GDI or Direct2D after unit conversion).
    #[cfg(test)]
    pub fn from_printable(
        width: f64,
        height: f64,
        offset_left: f64,
        offset_top: f64,
        printable_width: f64,
        printable_height: f64,
    ) -> Self {
        let width = positive_dimension(width);
        let height = positive_dimension(height);
        let margin_left = non_negative(offset_left);
        let margin_top = non_negative(offset_top);
        let printable_width = non_negative(printable_width);
        let printable_height = non_negative(printable_height);
        Self {
            width,
            height,
            margin_left,
            margin_right: (width - margin_left - printable_width).max(0.0),
            margin_top,
            margin_bottom: (height - margin_top - printable_height).max(0.0),
        }
    }

    /// Builds a paper description from millimeter values (as returned by the
    /// XDG Print portal `page-setup` dictionary).
    #[cfg(test)]
    pub fn from_millimeters(
        width_mm: f64,
        height_mm: f64,
        margin_left_mm: f64,
        margin_right_mm: f64,
        margin_top_mm: f64,
        margin_bottom_mm: f64,
    ) -> Self {
        let scale = PT_PER_INCH / MM_PER_INCH;
        Self {
            width: positive_dimension(width_mm * scale),
            height: positive_dimension(height_mm * scale),
            margin_left: non_negative(margin_left_mm * scale),
            margin_right: non_negative(margin_right_mm * scale),
            margin_top: non_negative(margin_top_mm * scale),
            margin_bottom: non_negative(margin_bottom_mm * scale),
        }
    }

    /// Builds a paper description from device pixel counts and DPI (as reported
    /// by Windows `GetDeviceCaps`).
    #[cfg(test)]
    pub fn from_device_pixels(
        dpi: (f64, f64),
        size: (f64, f64),
        offset: (f64, f64),
        printable: (f64, f64),
    ) -> Self {
        let sx = PT_PER_INCH / positive_dimension(dpi.0);
        let sy = PT_PER_INCH / positive_dimension(dpi.1);
        Self::from_printable(
            size.0 * sx,
            size.1 * sy,
            offset.0 * sx,
            offset.1 * sy,
            printable.0 * sx,
            printable.1 * sy,
        )
    }

    /// Rotates the sheet 90 degrees CCW (portrait to landscape) or 90 degrees
    /// CW (landscape to portrait) if needed to match `landscape`, carrying
    /// asymmetric hardware margins with the physical sheet.
    pub fn oriented(self, landscape: bool) -> Self {
        let is_landscape = self.width > self.height;
        if self.width == self.height || is_landscape == landscape {
            return self;
        }
        if landscape {
            Self {
                width: self.height,
                height: self.width,
                margin_left: self.margin_top,
                margin_right: self.margin_bottom,
                margin_top: self.margin_right,
                margin_bottom: self.margin_left,
            }
        } else {
            Self {
                width: self.height,
                height: self.width,
                margin_left: self.margin_bottom,
                margin_right: self.margin_top,
                margin_top: self.margin_left,
                margin_bottom: self.margin_right,
            }
        }
    }

    /// Printable area in physical sheet space (lower-left origin).
    /// Each axis falls back to the full sheet span independently if its
    /// margins leave no positive printable span.
    pub fn printable_rect(self) -> SheetRect {
        let width = positive_dimension(self.width);
        let height = positive_dimension(self.height);
        let left = non_negative(self.margin_left);
        let bottom = non_negative(self.margin_bottom);
        let right = non_negative(self.margin_right);
        let top = non_negative(self.margin_top);
        let (x, printable_width) = if width - left - right > 0.0 {
            (left, width - left - right)
        } else {
            (0.0, width)
        };
        let (y, printable_height) = if height - bottom - top > 0.0 {
            (bottom, height - bottom - top)
        } else {
            (0.0, height)
        };
        SheetRect {
            x,
            y,
            width: printable_width,
            height: printable_height,
        }
    }
}

/// How the output sheet size relates to the printer's paper.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TargetPaper {
    /// Original text protocol, including its spread and sub-point sizing rules.
    LegacyA4,
    /// Size each sheet to the natural bounding box of the page or spread so a
    /// downstream system dialog (such as macOS `NSPrintPanel`) chooses paper.
    Natural,
    /// Place onto a known paper size, orienting the sheet MediaBox to match the
    /// chosen orientation (for PDF output handed to CUPS, portal, or browser).
    FixedSheet(PrintPaper),
    /// Place onto a printer's fixed-orientation physical paper; turns content
    /// 90 degrees CCW on the sheet instead of changing sheet dimensions when
    /// Auto benefits from turning or when explicit Portrait/Landscape differs
    /// from the paper's physical orientation (for Windows GDI and Direct2D).
    FixedFeed(PrintPaper),
}

/// One placed page within a sheet, in physical sheet coordinates (PDF points).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotPlacement {
    pub page_index: usize,
    /// Lower-left corner of the page's axis-aligned box on the physical sheet.
    pub x: f64,
    pub y: f64,
    /// Axis-aligned size of the placed page on the physical sheet.
    pub width: f64,
    pub height: f64,
    pub scale: f64,
    /// True when the page is turned 90 degrees CCW so its top sits at the left
    /// edge of the sheet.
    pub turned: bool,
}

impl SlotPlacement {
    /// 2D affine matrix `[a, b, c, d, e, f]` mapping displayed upright page
    /// coordinates `[0..display_w] x [0..display_h]` into physical sheet space.
    pub fn matrix(&self) -> [f64; 6] {
        if self.turned {
            [
                0.0,
                self.scale,
                -self.scale,
                0.0,
                self.x + self.width,
                self.y,
            ]
        } else {
            [self.scale, 0.0, 0.0, self.scale, self.x, self.y]
        }
    }
}

/// Planned geometry of one physical sheet.
#[derive(Clone, Debug, PartialEq)]
pub struct SheetPlan {
    pub width: f64,
    pub height: f64,
    pub printable: SheetRect,
    /// Bounding box of the placed page or spread on the physical sheet. May
    /// extend beyond `printable` in `PrintScaling::ActualSize`.
    pub content: SheetRect,
    pub scale: f64,
    pub turned: bool,
    pub slots: Vec<SlotPlacement>,
}

/// Composes two PDF affine matrices `outer * inner`.
pub fn multiply_affine(outer: [f64; 6], inner: [f64; 6]) -> [f64; 6] {
    let [a2, b2, c2, d2, e2, f2] = outer;
    let [a1, b1, c1, d1, e1, f1] = inner;
    [
        a2 * a1 + c2 * b1,
        b2 * a1 + d2 * b1,
        a2 * c1 + c2 * d1,
        b2 * c1 + d2 * d1,
        a2 * e1 + c2 * f1 + e2,
        b2 * e1 + d2 * f1 + f2,
    ]
}

/// Indexes into the selected pages, two slots per spread. In LTR a lone cover
/// takes the right slot and a trailing lone page takes the left slot; RTL
/// mirrors every spread horizontally.
pub fn print_spreads(
    count: usize,
    view_mode: PrintViewMode,
    direction: PrintDirection,
) -> Vec<[Option<usize>; 2]> {
    if view_mode == PrintViewMode::Single {
        return (0..count).map(|index| [Some(index), None]).collect();
    }
    let mut spreads = Vec::new();
    let mut index = 0;
    if view_mode == PrintViewMode::FacingFirstSingle && count > 0 {
        spreads.push([None, Some(0)]);
        index = 1;
    }
    while index < count {
        let next = (index + 1 < count).then_some(index + 1);
        spreads.push([Some(index), next]);
        index += 2;
    }
    if direction == PrintDirection::Rtl {
        for spread in &mut spreads {
            spread.swap(0, 1);
        }
    }
    spreads
}

/// Plans every sheet for `pages` (each `(display_width_pt, display_height_pt)`).
pub fn plan_sheets(
    pages: &[(f64, f64)],
    view_mode: PrintViewMode,
    direction: PrintDirection,
    orientation: PrintOrientation,
    scaling: PrintScaling,
    target: TargetPaper,
) -> Vec<SheetPlan> {
    print_spreads(pages.len(), view_mode, direction)
        .into_iter()
        .map(|spread| plan_one_sheet(pages, view_mode, spread, orientation, scaling, target))
        .collect()
}

fn plan_one_sheet(
    pages: &[(f64, f64)],
    view_mode: PrintViewMode,
    spread: [Option<usize>; 2],
    orientation: PrintOrientation,
    scaling: PrintScaling,
    target: TargetPaper,
) -> SheetPlan {
    // Build the natural unscaled spread box and each slot's top-aligned local origin.
    let (natural_w, natural_h, local_slots) = if view_mode == PrintViewMode::Single {
        let page_index = spread[0].expect("single spread has one page");
        let (w, h) = positive_size(pages[page_index]);
        (w, h, vec![(page_index, 0.0, 0.0, w, h)])
    } else {
        let resolved = spread.map(|slot| slot.map(|index| (index, positive_size(pages[index]))));
        let first_visible = resolved
            .iter()
            .flatten()
            .next()
            .expect("spread has at least one page");
        let blank_w = first_visible.1 .0;
        let slot_widths = resolved.map(|slot| slot.map_or(blank_w, |(_, (w, _))| w));
        let natural_w = slot_widths[0] + slot_widths[1];
        let natural_h = resolved
            .iter()
            .flatten()
            .map(|(_, (_, h))| *h)
            .fold(0.0_f64, f64::max);
        let mut cursor_x = 0.0;
        let mut slots = Vec::with_capacity(2);
        for (slot, slot_w) in resolved.into_iter().zip(slot_widths) {
            if let Some((page_index, (w, h))) = slot {
                slots.push((page_index, cursor_x, natural_h - h, w, h));
            }
            cursor_x += slot_w;
        }
        (natural_w, natural_h, slots)
    };

    match target {
        TargetPaper::LegacyA4 => {
            let single = view_mode == PrintViewMode::Single;
            let landscape = match orientation {
                PrintOrientation::Auto => !single || natural_w > natural_h,
                PrintOrientation::Landscape => true,
                PrintOrientation::Portrait => false,
            };
            let paper = PrintPaper::a4().oriented(landscape);
            let scale = if single {
                (paper.width / natural_w.max(1.0)).min(paper.height / natural_h.max(1.0))
            } else {
                (paper.width / natural_w).min(paper.height / natural_h)
            };
            let x = (paper.width - natural_w * scale) / 2.0;
            let y = (paper.height - natural_h * scale) / 2.0;
            let content = SheetRect {
                x,
                y,
                width: natural_w * scale,
                height: natural_h * scale,
            };
            let slots = local_slots
                .into_iter()
                .map(|(page_index, lx, _, w, h)| SlotPlacement {
                    page_index,
                    x: x + lx * scale,
                    y: if single {
                        y
                    } else {
                        paper.height - y - h * scale
                    },
                    width: w * scale,
                    height: h * scale,
                    scale,
                    turned: false,
                })
                .collect();
            SheetPlan {
                width: paper.width,
                height: paper.height,
                printable: paper.printable_rect(),
                content,
                scale,
                turned: false,
                slots,
            }
        }
        TargetPaper::Natural => {
            let slots = local_slots
                .into_iter()
                .map(|(page_index, lx, ly, w, h)| SlotPlacement {
                    page_index,
                    x: lx,
                    y: ly,
                    width: w,
                    height: h,
                    scale: 1.0,
                    turned: false,
                })
                .collect();
            let rect = SheetRect {
                x: 0.0,
                y: 0.0,
                width: natural_w,
                height: natural_h,
            };
            SheetPlan {
                width: natural_w,
                height: natural_h,
                printable: rect,
                content: rect,
                scale: 1.0,
                turned: false,
                slots,
            }
        }
        TargetPaper::FixedSheet(paper) => {
            let chosen = match orientation {
                PrintOrientation::Portrait => paper.oriented(false),
                PrintOrientation::Landscape => paper.oriented(true),
                PrintOrientation::Auto => {
                    let upright_rect = paper.printable_rect();
                    let rotated = paper.oriented(paper.width <= paper.height);
                    let rotated_rect = rotated.printable_rect();
                    if should_turn_for_boxes(
                        natural_w,
                        natural_h,
                        (upright_rect.width, upright_rect.height),
                        (rotated_rect.width, rotated_rect.height),
                        scaling,
                    ) {
                        rotated
                    } else {
                        paper
                    }
                }
            };
            place_on_sheet(chosen, natural_w, natural_h, &local_slots, scaling, false)
        }
        TargetPaper::FixedFeed(paper) => {
            let printable = paper.printable_rect();
            let turned = match orientation {
                PrintOrientation::Portrait => paper.width > paper.height,
                PrintOrientation::Landscape => paper.width < paper.height,
                PrintOrientation::Auto => should_turn_for_boxes(
                    natural_w,
                    natural_h,
                    (printable.width, printable.height),
                    (printable.height, printable.width),
                    scaling,
                ),
            };
            place_on_sheet(paper, natural_w, natural_h, &local_slots, scaling, turned)
        }
    }
}

fn place_on_sheet(
    paper: PrintPaper,
    natural_w: f64,
    natural_h: f64,
    local_slots: &[(usize, f64, f64, f64, f64)],
    scaling: PrintScaling,
    turned: bool,
) -> SheetPlan {
    let printable = paper.printable_rect();
    let (eff_w, eff_h) = if turned {
        (natural_h, natural_w)
    } else {
        (natural_w, natural_h)
    };
    let scale = compute_scale(eff_w, eff_h, printable.width, printable.height, scaling);
    let drawn_w = eff_w * scale;
    let drawn_h = eff_h * scale;
    let origin_x = center_axis(paper.width, printable.x, printable.width, drawn_w, scaling);
    let origin_y = center_axis(
        paper.height,
        printable.y,
        printable.height,
        drawn_h,
        scaling,
    );

    let slots = local_slots
        .iter()
        .map(|&(page_index, lx, ly, w, h)| {
            if turned {
                SlotPlacement {
                    page_index,
                    x: origin_x + (natural_h - ly - h) * scale,
                    y: origin_y + lx * scale,
                    width: h * scale,
                    height: w * scale,
                    scale,
                    turned: true,
                }
            } else {
                SlotPlacement {
                    page_index,
                    x: origin_x + lx * scale,
                    y: origin_y + ly * scale,
                    width: w * scale,
                    height: h * scale,
                    scale,
                    turned: false,
                }
            }
        })
        .collect();

    SheetPlan {
        width: positive_dimension(paper.width),
        height: positive_dimension(paper.height),
        printable,
        content: SheetRect {
            x: origin_x,
            y: origin_y,
            width: drawn_w,
            height: drawn_h,
        },
        scale,
        turned,
        slots,
    }
}

fn compute_scale(
    content_w: f64,
    content_h: f64,
    printable_w: f64,
    printable_h: f64,
    scaling: PrintScaling,
) -> f64 {
    let fit = (printable_w / content_w).min(printable_h / content_h);
    match scaling {
        PrintScaling::Fit => fit,
        PrintScaling::ShrinkToFit => fit.min(1.0),
        PrintScaling::ActualSize => 1.0,
    }
}

/// Decides whether turning by 90 degrees meaningfully improves placement.
///
/// For `Fit` and `ShrinkToFit`, compares the resulting scale. For `ActualSize`,
/// scale is always 1.0, so compares the visible unclipped area inside the
/// printable box, falling back to long-edge alignment only when both orientations
/// clip the full printable box.
fn should_turn_for_boxes(
    content_w: f64,
    content_h: f64,
    upright_box: (f64, f64),
    turned_box: (f64, f64),
    scaling: PrintScaling,
) -> bool {
    match scaling {
        PrintScaling::Fit | PrintScaling::ShrinkToFit => {
            let upright =
                compute_scale(content_w, content_h, upright_box.0, upright_box.1, scaling);
            let turned = compute_scale(content_w, content_h, turned_box.0, turned_box.1, scaling);
            turned > upright * AUTO_TURN_GAIN
        }
        PrintScaling::ActualSize => {
            let fits = |b: (f64, f64)| content_w <= b.0 && content_h <= b.1;
            if fits(upright_box) || fits(turned_box) {
                return !fits(upright_box);
            }
            let upright_visible = content_w.min(upright_box.0) * content_h.min(upright_box.1);
            let turned_visible = content_w.min(turned_box.0) * content_h.min(turned_box.1);
            if turned_visible > upright_visible * AUTO_TURN_GAIN {
                return true;
            }
            if upright_visible > turned_visible * AUTO_TURN_GAIN {
                return false;
            }
            let upright_fit = (upright_box.0 / content_w).min(upright_box.1 / content_h);
            let turned_fit = (turned_box.0 / content_w).min(turned_box.1 / content_h);
            turned_fit > upright_fit * AUTO_TURN_GAIN
        }
    }
}

fn center_axis(sheet: f64, start: f64, span: f64, drawn: f64, scaling: PrintScaling) -> f64 {
    let remaining = span - drawn;
    if scaling == PrintScaling::ActualSize {
        return start + remaining / 2.0;
    }
    // A fitted edge can overshoot by one ULP. Subtract before adding the margin.
    ((sheet - drawn) / 2.0).clamp(start, start + remaining.max(0.0))
}

fn positive_dimension(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

fn non_negative(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

fn positive_size((w, h): (f64, f64)) -> (f64, f64) {
    (positive_dimension(w), positive_dimension(h))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LETTER: (f64, f64) = (612.0, 792.0);
    const A4: (f64, f64) = (595.28, 841.89);
    const A3: (f64, f64) = (841.89, 1190.55);

    /// Common 600 dpi A4 laser printer: 100 px left/right/top (12 pt), 300 px bottom (36 pt).
    fn asymmetric_a4() -> PrintPaper {
        PrintPaper::from_device_pixels(
            (600.0, 600.0),
            (4960.0, 7016.0),
            (100.0, 100.0),
            (4760.0, 6616.0),
        )
    }

    fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-2, "{a} != {b}");
    }

    fn apply(m: [f64; 6], (x, y): (f64, f64)) -> (f64, f64) {
        (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
    }

    #[test]
    fn natural_sheets_preserve_letter_single_and_a3_or_tabloid_spreads() {
        let single = plan_sheets(
            &[LETTER],
            PrintViewMode::Single,
            PrintDirection::Ltr,
            PrintOrientation::Portrait,
            PrintScaling::ActualSize,
            TargetPaper::Natural,
        );
        assert_eq!(single.len(), 1);
        approx(single[0].width, 612.0);
        approx(single[0].height, 792.0);
        approx(single[0].scale, 1.0);
        assert!(!single[0].turned);

        let a4_spread = plan_sheets(
            &[A4, A4],
            PrintViewMode::Facing,
            PrintDirection::Ltr,
            PrintOrientation::Auto,
            PrintScaling::ShrinkToFit,
            TargetPaper::Natural,
        );
        assert_eq!(a4_spread.len(), 1);
        // Two A4 portrait pages form one natural A3 landscape sheet without A4 squeezing.
        approx(a4_spread[0].width, 595.28 * 2.0);
        approx(a4_spread[0].height, 841.89);
        approx(a4_spread[0].scale, 1.0);
        assert_eq!(a4_spread[0].slots.len(), 2);
        approx(a4_spread[0].slots[0].x, 0.0);
        approx(a4_spread[0].slots[1].x, 595.28);

        // Two Letter pages form exact Tabloid landscape (1224 x 792).
        let letter_spread = plan_sheets(
            &[LETTER, LETTER],
            PrintViewMode::Facing,
            PrintDirection::Ltr,
            PrintOrientation::Auto,
            PrintScaling::ShrinkToFit,
            TargetPaper::Natural,
        );
        approx(letter_spread[0].width, 1224.0);
        approx(letter_spread[0].height, 792.0);
    }

    #[test]
    fn two_up_spread_on_a3_and_letter_uses_target_paper_not_a4() {
        let a3_paper = PrintPaper::borderless(A3.0, A3.1);
        let on_a3 = plan_sheets(
            &[A4, A4],
            PrintViewMode::Facing,
            PrintDirection::Ltr,
            PrintOrientation::Auto,
            PrintScaling::ShrinkToFit,
            TargetPaper::FixedSheet(a3_paper),
        );
        assert_eq!(on_a3.len(), 1);
        // Two A4 pages fit at ~100% on A3 landscape instead of being crushed to 70.7% on A4.
        approx(on_a3[0].width, A3.1);
        approx(on_a3[0].height, A3.0);
        assert!(on_a3[0].scale > 0.999);

        let letter_paper = PrintPaper::borderless(LETTER.0, LETTER.1);
        let single_letter = plan_sheets(
            &[LETTER],
            PrintViewMode::Single,
            PrintDirection::Ltr,
            PrintOrientation::Portrait,
            PrintScaling::ShrinkToFit,
            TargetPaper::FixedSheet(letter_paper),
        );
        approx(single_letter[0].width, 612.0);
        approx(single_letter[0].height, 792.0);
        approx(single_letter[0].scale, 1.0);
    }

    #[test]
    fn actual_size_keeps_exact_scale_and_printable_centre_with_asymmetric_margins() {
        let paper = asymmetric_a4();
        let actual = plan_sheets(
            &[A4],
            PrintViewMode::Single,
            PrintDirection::Ltr,
            PrintOrientation::Auto,
            PrintScaling::ActualSize,
            TargetPaper::FixedFeed(paper),
        );
        let plan = &actual[0];
        assert!(!plan.turned);
        approx(plan.scale, 1.0);
        approx(plan.content.width, A4.0);
        approx(plan.content.height, A4.1);

        approx(plan.content.x, (paper.width - A4.0) / 2.0);
        approx(plan.content.y, 36.0 + (plan.printable.height - A4.1) / 2.0);
        assert!(plan.content.y < plan.printable.y);

        // Contrast with ShrinkToFit: scales down (~0.943) to stay strictly inside printable area.
        let shrunk = plan_sheets(
            &[A4],
            PrintViewMode::Single,
            PrintDirection::Ltr,
            PrintOrientation::Auto,
            PrintScaling::ShrinkToFit,
            TargetPaper::FixedFeed(paper),
        );
        let s = &shrunk[0];
        assert!(s.scale < 0.95);
        assert!(s.content.x >= s.printable.x - 1e-6);
        assert!(s.content.y >= s.printable.y - 1e-6);
        assert!(s.content.x + s.content.width <= s.printable.x + s.printable.width + 1e-6);
        assert!(s.content.y + s.content.height <= s.printable.y + s.printable.height + 1e-6);
    }

    #[test]
    fn actual_size_auto_rotates_landscape_page_on_portrait_paper_to_avoid_clipping() {
        let paper = asymmetric_a4();
        let landscape_a4 = (A4.1, A4.0);

        let auto = plan_sheets(
            &[landscape_a4],
            PrintViewMode::Single,
            PrintDirection::Ltr,
            PrintOrientation::Auto,
            PrintScaling::ActualSize,
            TargetPaper::FixedFeed(paper),
        );
        assert!(auto[0].turned, "landscape A4 must turn onto portrait A4");
        approx(auto[0].scale, 1.0);

        // Explicit Portrait must never auto-rotate behind the user's back.
        let portrait = plan_sheets(
            &[landscape_a4],
            PrintViewMode::Single,
            PrintDirection::Ltr,
            PrintOrientation::Portrait,
            PrintScaling::ActualSize,
            TargetPaper::FixedFeed(paper),
        );
        assert!(!portrait[0].turned);
        approx(portrait[0].scale, 1.0);

        // A small landscape card that fits unclipped upright does not turn.
        let small = plan_sheets(
            &[(300.0, 200.0)],
            PrintViewMode::Single,
            PrintDirection::Ltr,
            PrintOrientation::Auto,
            PrintScaling::ActualSize,
            TargetPaper::FixedFeed(paper),
        );
        assert!(!small[0].turned);
        approx(small[0].scale, 1.0);

        let bottom = small[0].content.y;
        let top = paper.height - bottom - small[0].content.height;
        approx(top - paper.margin_top, bottom - paper.margin_bottom);
    }

    #[test]
    fn shrink_to_fit_never_enlarges_while_fit_enlarges_small_pages() {
        let paper = asymmetric_a4();
        let shrink = plan_sheets(
            &[(300.0, 200.0)],
            PrintViewMode::Single,
            PrintDirection::Ltr,
            PrintOrientation::Auto,
            PrintScaling::ShrinkToFit,
            TargetPaper::FixedFeed(paper),
        );
        assert!(!shrink[0].turned);
        approx(shrink[0].scale, 1.0);

        let fit = plan_sheets(
            &[(300.0, 200.0)],
            PrintViewMode::Single,
            PrintDirection::Ltr,
            PrintOrientation::Auto,
            PrintScaling::Fit,
            TargetPaper::FixedFeed(paper),
        );
        assert!(fit[0].turned);
        assert!(fit[0].scale > 2.5);
    }

    #[test]
    fn narrow_vertical_spread_stays_portrait_in_auto_orientation() {
        let tall_pages = [(200.0, 800.0), (200.0, 800.0)];
        let sheets = plan_sheets(
            &tall_pages,
            PrintViewMode::Facing,
            PrintDirection::Ltr,
            PrintOrientation::Auto,
            PrintScaling::Fit,
            TargetPaper::FixedSheet(PrintPaper::a4()),
        );
        assert_eq!(sheets.len(), 1);
        assert!(
            sheets[0].height > sheets[0].width,
            "400x800 spread fits 41% larger on portrait A4 than landscape A4"
        );
    }

    #[test]
    fn rtl_spreads_mirror_cover_pairs_and_trailing_lone_page() {
        assert_eq!(
            print_spreads(4, PrintViewMode::FacingFirstSingle, PrintDirection::Ltr),
            vec![[None, Some(0)], [Some(1), Some(2)], [Some(3), None]]
        );
        assert_eq!(
            print_spreads(4, PrintViewMode::FacingFirstSingle, PrintDirection::Rtl),
            vec![[Some(0), None], [Some(2), Some(1)], [None, Some(3)]]
        );
        assert_eq!(
            print_spreads(3, PrintViewMode::Facing, PrintDirection::Rtl),
            vec![[Some(1), Some(0)], [None, Some(2)]]
        );
    }

    #[test]
    fn turned_two_up_spread_matrix_keeps_pages_adjacent_and_top_aligned() {
        let paper = asymmetric_a4();
        let sheets = plan_sheets(
            &[(500.0, 700.0), (400.0, 600.0)],
            PrintViewMode::Facing,
            PrintDirection::Ltr,
            PrintOrientation::Auto,
            PrintScaling::ShrinkToFit,
            TargetPaper::FixedFeed(paper),
        );
        let plan = &sheets[0];
        assert!(plan.turned);
        assert_eq!(plan.slots.len(), 2);
        let left = plan.slots[0];
        let right = plan.slots[1];
        // Both pages' tops (v = page_h) land on the exact same left edge of the turned box.
        let left_top_left = apply(left.matrix(), (0.0, 700.0));
        let right_top_left = apply(right.matrix(), (0.0, 600.0));
        approx(left_top_left.0, plan.content.x);
        approx(right_top_left.0, plan.content.x);
        // Right page begins immediately above left page along the sheet's Y axis.
        let left_top_right = apply(left.matrix(), (500.0, 700.0));
        approx(left_top_right.1, right_top_left.1);
        approx(right.y, left.y + left.height);
    }

    #[test]
    fn non_square_dpi_and_millimeters_convert_to_consistent_physical_points() {
        let px_paper = PrintPaper::from_device_pixels(
            (360.0, 180.0),
            (3060.0, 1980.0),
            (90.0, 45.0),
            (2880.0, 1890.0),
        );
        // 3060 / 360 * 72 = 612 pt (8.5 in), 1980 / 180 * 72 = 792 pt (11 in).
        approx(px_paper.width, 612.0);
        approx(px_paper.height, 792.0);
        approx(px_paper.margin_left, 18.0);
        approx(px_paper.margin_right, 18.0);
        approx(px_paper.margin_top, 18.0);
        approx(px_paper.margin_bottom, 18.0);

        let mm_paper = PrintPaper::from_millimeters(210.0, 297.0, 5.0, 5.0, 5.0, 12.7);
        approx(mm_paper.width, 595.28);
        approx(mm_paper.height, 841.89);
        approx(mm_paper.margin_bottom, 36.0);

        // Asymmetric margin orientation round-trips without loss.
        let oriented = mm_paper.oriented(true);
        approx(oriented.width, mm_paper.height);
        approx(oriented.height, mm_paper.width);
        assert_eq!(oriented.oriented(false), mm_paper);
    }

    #[test]
    fn exact_and_rounded_fits_respect_asymmetric_margins() {
        let start = 113.0 * 0.12;
        let span = 595.2 - start - 12.0;
        assert_eq!(
            center_axis(595.2, start, span, span, PrintScaling::Fit),
            start
        );
        let paper = PrintPaper::from_printable(612., 792., 18., 18., 576., 738.);
        for scaling in [PrintScaling::Fit, PrintScaling::ShrinkToFit] {
            let plans = plan_sheets(
                &[(700., 1070.)],
                PrintViewMode::Single,
                PrintDirection::Ltr,
                PrintOrientation::Auto,
                scaling,
                TargetPaper::FixedFeed(paper),
            );
            approx(plans[0].slots[0].y, 36.);
        }
        let actual = |page, paper| {
            plan_sheets(
                &[page],
                PrintViewMode::Single,
                PrintDirection::Ltr,
                PrintOrientation::Auto,
                PrintScaling::ActualSize,
                TargetPaper::FixedFeed(paper),
            )
            .remove(0)
        };
        assert!(actual((580., 576.), paper).turned);
        let page = actual((500., 780.), asymmetric_a4());
        approx(page.content.y, 42.96);
        assert_eq!(page.scale, 1.);
    }

    #[test]
    fn legacy_auto_keeps_spreads_landscape_and_single_page_denominator() {
        let plan = |pages: &[(f64, f64)], mode| {
            plan_sheets(
                pages,
                mode,
                PrintDirection::Ltr,
                PrintOrientation::Auto,
                PrintScaling::Fit,
                TargetPaper::LegacyA4,
            )
            .remove(0)
        };
        approx(plan(&[(200., 800.); 2], PrintViewMode::Facing).width, A4.1);
        approx(plan(&[(601., 600.)], PrintViewMode::Single).width, A4.1);
        approx(plan(&[(0.5, 0.5)], PrintViewMode::Single).scale, A4.0);
    }

    #[test]
    fn fixed_feed_honors_explicit_portrait_and_landscape_without_double_rotation() {
        let portrait_paper = asymmetric_a4();
        let landscape_paper = portrait_paper.oriented(true);
        let square_paper = PrintPaper::borderless(600.0, 600.0);

        let landscape_on_portrait = plan_sheets(
            &[A4],
            PrintViewMode::Single,
            PrintDirection::Ltr,
            PrintOrientation::Landscape,
            PrintScaling::ShrinkToFit,
            TargetPaper::FixedFeed(portrait_paper),
        );
        assert!(
            landscape_on_portrait[0].turned,
            "explicit Landscape on portrait-fed paper must turn 90 degrees CCW"
        );

        let landscape_on_landscape = plan_sheets(
            &[A4],
            PrintViewMode::Single,
            PrintDirection::Ltr,
            PrintOrientation::Landscape,
            PrintScaling::ShrinkToFit,
            TargetPaper::FixedFeed(landscape_paper),
        );
        assert!(
            !landscape_on_landscape[0].turned,
            "explicit Landscape on already-landscape paper must not double-rotate"
        );

        let portrait_on_landscape = plan_sheets(
            &[A4],
            PrintViewMode::Single,
            PrintDirection::Ltr,
            PrintOrientation::Portrait,
            PrintScaling::ShrinkToFit,
            TargetPaper::FixedFeed(landscape_paper),
        );
        assert!(
            portrait_on_landscape[0].turned,
            "explicit Portrait on landscape-fed paper must turn 90 degrees CCW"
        );

        for orientation in [PrintOrientation::Portrait, PrintOrientation::Landscape] {
            let on_square = plan_sheets(
                &[A4],
                PrintViewMode::Single,
                PrintDirection::Ltr,
                orientation,
                PrintScaling::ShrinkToFit,
                TargetPaper::FixedFeed(square_paper),
            );
            assert!(!on_square[0].turned);
        }
    }

    #[test]
    fn printable_rect_falls_back_per_axis_when_only_one_axis_margins_overflow() {
        let bad_x = PrintPaper {
            width: 500.0,
            height: 800.0,
            margin_left: 300.0,
            margin_right: 300.0,
            margin_top: 20.0,
            margin_bottom: 40.0,
        };
        assert_eq!(
            bad_x.printable_rect(),
            SheetRect {
                x: 0.0,
                y: 40.0,
                width: 500.0,
                height: 740.0,
            }
        );

        let bad_y = PrintPaper {
            width: 500.0,
            height: 800.0,
            margin_left: 15.0,
            margin_right: 25.0,
            margin_top: 500.0,
            margin_bottom: 400.0,
        };
        assert_eq!(
            bad_y.printable_rect(),
            SheetRect {
                x: 15.0,
                y: 0.0,
                width: 460.0,
                height: 800.0,
            }
        );
    }
}
