use super::*;
use crate::domain::source_geometry::{
    SourceCleanupGeometry, SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
};
use crate::OrthogonalRotation;

const WIDTH: usize = 1200;
const HEIGHT: usize = 800;
const DPI: f64 = 150.0;

struct Sheet {
    image: GrayImage,
}

impl Sheet {
    fn new() -> Self {
        Self {
            image: GrayImage::new(WIDTH, HEIGHT, 255),
        }
    }

    fn fill(&mut self, x0: usize, y0: usize, width: usize, height: usize, value: u8) {
        for y in y0..(y0 + height).min(HEIGHT) {
            for x in x0..(x0 + width).min(WIDTH) {
                self.image.set(x, y, value);
            }
        }
    }

    /// Two text blocks of glyph boxes, one per leaf.
    fn text_blocks(mut self) -> Self {
        for row in 0..24 {
            let y = 80 + row * 26;
            for glyph in 0..36 {
                self.fill(100 + glyph * 11, y, 6, 11, 0);
                self.fill(700 + glyph * 11, y, 6, 11, 0);
            }
        }
        self
    }

    /// A slanted 3-pixel binding trunk from `top_x` at the head to
    /// `bottom_x` at the tail.
    fn trunk(mut self, top_x: f64, bottom_x: f64, rows: std::ops::Range<usize>) -> Self {
        for y in rows {
            let x = rail_x(top_x, bottom_x, y);
            self.fill(x, y, 3, 1, 0);
        }
        self
    }

    fn search<'a>(&'a self, ink: &'a LocalInk, hints: &'a [f64]) -> TrackSearch<'a> {
        TrackSearch {
            raw: &self.image,
            color: None,
            ink,
            dpi: DPI,
            binding_hints: hints,
            seam_supported: true,
            outer_sides: [true, true],
            manual_protected: None,
            x_height_px: Some(11.0),
        }
    }

    fn ownership(&self, hints: &[f64]) -> (VerticalOwnership, BinaryImage) {
        let ink = local_ink(&self.image, DPI);
        let ownership = detect_vertical_tracks(&self.search(&ink, hints));
        let mask = ownership.mask(WIDTH, HEIGHT);
        (ownership, mask)
    }
}

fn rail_x(top_x: f64, bottom_x: f64, y: usize) -> usize {
    (top_x + (bottom_x - top_x) * y as f64 / (HEIGHT - 1) as f64).round() as usize
}

fn owns_rail_row(mask: &BinaryImage, top_x: f64, bottom_x: f64, y: usize) -> bool {
    let x = rail_x(top_x, bottom_x, y);
    (x..x + 3).all(|column| mask.get(column, y))
}

fn covers_any(mask: &BinaryImage, x0: usize, y0: usize, width: usize, height: usize) -> bool {
    (y0..y0 + height).any(|y| (x0..x0 + width).any(|x| mask.get(x, y)))
}

#[test]
fn chromatic_rules_near_the_binding_and_outer_edge_are_protected() {
    let mut sheet = Sheet::new().text_blocks();
    let mut color = scan_primitives::RgbImage::new(WIDTH, HEIGHT, [255; 3]);
    for (x, rgb, gray) in [(12, [0, 0, 192], 22), (580, [192, 0, 0], 57)] {
        sheet.fill(x, 20, 4, HEIGHT - 40, gray);
        for y in 20..HEIGHT - 20 {
            for column in x..x + 4 {
                color.set(column, y, rgb);
            }
        }
    }
    let ink = local_ink(&sheet.image, DPI);
    let mut search = sheet.search(&ink, &[600.0]);
    let without_color = detect_vertical_tracks(&search).mask(WIDTH, HEIGHT);
    for x in [12, 580] {
        assert!(without_color.get(x, HEIGHT / 2));
    }

    search.color = Some(&color);
    let ownership = detect_vertical_tracks(&search);
    for mask in [
        ownership.mask(WIDTH, HEIGHT),
        ownership.cutter_support_mask(WIDTH, HEIGHT),
    ] {
        for x in [12, 580] {
            assert!(!covers_any(&mask, x, 20, 4, HEIGHT - 40));
        }
    }
}

#[test]
fn a_slanted_binding_trunk_with_its_head_flare_is_owned_and_text_is_not() {
    let mut sheet = Sheet::new().text_blocks().trunk(604.0, 592.0, 12..HEIGHT);
    // A flare widening toward the head edge, connected to the trunk.
    for y in 0..12 {
        let spread = (12 - y) / 2;
        sheet.fill(604 - spread.min(4), y, 3 + spread * 2, 1, 0);
    }
    let (ownership, mask) = sheet.ownership(&[600.0]);
    assert!(!ownership.is_empty());
    for y in [20, 200, 400, 600, 790] {
        assert!(
            owns_rail_row(&mask, 604.0, 592.0, y),
            "row {y} keeps rail ink"
        );
    }
    assert!(mask.get(605, 2), "the head flare belongs to its trunk");
    // No glyph pixel of either leaf is owned.
    assert!(!covers_any(&mask, 100, 80, 400, 640));
    assert!(!covers_any(&mask, 700, 80, 400, 640));
    // Empty rows of the corridor away from the trunk stay unowned.
    assert!(!mask.get(560, 400) && !mask.get(640, 400));
}

#[test]
fn a_detached_head_cap_aligned_with_the_trunk_is_owned() {
    let mut sheet = Sheet::new().text_blocks().trunk(600.0, 600.0, 40..HEIGHT);
    sheet.fill(597, 0, 9, 10, 0);
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(mask.get(598, 4) && mask.get(604, 8), "the cap is owned");
    assert!(owns_rail_row(&mask, 600.0, 600.0, 300));
}

#[test]
fn a_glyph_beside_the_rail_splits_the_ribbon_and_stays_untouched() {
    let mut sheet = Sheet::new().trunk(600.0, 600.0, 0..HEIGHT);
    // A disjoint glyph 3 px right of the rail.
    sheet.fill(606, 400, 6, 11, 0);
    let (ownership, mask) = sheet.ownership(&[600.0]);
    assert!(
        ownership.ribbons.len() >= 2,
        "the protected rows split the ribbon"
    );
    assert!(
        !covers_any(&mask, 606, 400, 6, 11),
        "the glyph is never owned"
    );
    assert!(
        !owns_rail_row(&mask, 600.0, 600.0, 405),
        "rows beside the glyph abstain"
    );
    assert!(owns_rail_row(&mask, 600.0, 600.0, 200) && owns_rail_row(&mask, 600.0, 600.0, 650));
}

#[test]
fn a_glyph_joined_to_the_rail_is_never_cut_through() {
    let mut sheet = Sheet::new().trunk(600.0, 600.0, 0..HEIGHT);
    // A glyph touching the rail's right side over a glyph's height.
    sheet.fill(603, 300, 7, 11, 0);
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(!covers_any(&mask, 603, 300, 7, 11));
    assert!(!owns_rail_row(&mask, 600.0, 600.0, 305));
    assert!(owns_rail_row(&mask, 600.0, 600.0, 100) && owns_rail_row(&mask, 600.0, 600.0, 700));
}

#[test]
fn a_one_pixel_diacritic_beside_the_rail_is_protected() {
    let mut sheet = Sheet::new().trunk(600.0, 600.0, 0..HEIGHT);
    // A one-pixel mark between the rail and a glyph of its textual row.
    sheet.fill(605, 402, 1, 1, 0);
    sheet.fill(612, 404, 6, 11, 0);
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(!mask.get(605, 402));
    assert!(!covers_any(&mask, 612, 404, 6, 11));
}

#[test]
fn one_pixel_marks_joined_to_a_rail_are_protected() {
    let mut sheet = Sheet::new().trunk(600.0, 600.0, 0..HEIGHT);
    sheet.fill(603, 300, 1, 1, 0);
    sheet.fill(600, 402, 3, 1, 255);
    sheet.fill(603, 402, 1, 1, 0);
    // A partly covered scanner tap on another row is an antialiased
    // shoulder and must not split the ribbon.
    sheet.fill(603, 500, 1, 1, 127);
    let (ownership, mask) = sheet.ownership(&[600.0]);
    let cutter = ownership.cutter_support_mask(WIDTH, HEIGHT);
    for y in [300, 402] {
        assert!(!mask.get(603, y));
        assert!(!cutter.get(603, y));
    }
    assert!(mask.get(603, 500));
    assert!(owns_rail_row(&mask, 600.0, 600.0, 200));
    assert!(owns_rail_row(&mask, 600.0, 600.0, 650));
}

#[test]
fn a_fifteen_pixel_transverse_rule_on_a_supported_row_stays_authored() {
    let mut sheet = Sheet::new().trunk(600.0, 600.0, 0..HEIGHT);
    sheet.fill(594, 402, 15, 1, 0);
    let (ownership, mask) = sheet.ownership(&[600.0]);
    assert!(!covers_any(&mask, 594, 402, 15, 1));
    assert!(!covers_any(
        &ownership.cutter_support_mask(WIDTH, HEIGHT),
        594,
        402,
        15,
        1
    ));
}

#[test]
fn an_antialiased_shoulder_is_owned_with_its_trunk() {
    let mut sheet = Sheet::new().trunk(600.0, 600.0, 0..HEIGHT);
    for y in 0..HEIGHT {
        sheet.fill(599, y, 1, 1, 200);
        sheet.fill(603, y, 1, 1, 200);
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(mask.get(599, 400) && mask.get(603, 400));
    assert!(!mask.get(596, 400) && !mask.get(606, 400));
}

#[test]
fn a_table_rule_with_a_transverse_branch_stays_authored() {
    let mut sheet = Sheet::new();
    // A full-height-ish column rule crossed by a table rule at its head.
    sheet.fill(600, 100, 3, 600, 0);
    sheet.fill(400, 100, 400, 3, 0);
    let (ownership, _) = sheet.ownership(&[600.0]);
    assert!(ownership.is_empty());
}

#[test]
fn a_frame_and_a_frame_with_a_broken_corner_stay_authored() {
    for gap in [0, 2] {
        let mut sheet = Sheet::new();
        // A cover frame near both outer edges, joined head and tail.
        sheet.fill(24, 40, 3, 720, 0);
        sheet.fill(1172, 40, 3, 720, 0);
        sheet.fill(24 + 3 + gap, 40, 1172 - 27 - gap, 3, 0);
        sheet.fill(24, 757, 1151, 3, 0);
        let (ownership, _) = sheet.ownership(&[600.0]);
        assert!(
            ownership.is_empty(),
            "frame with corner gap {gap} is authored"
        );
    }
}

#[test]
fn an_outer_leaf_edge_line_and_a_chain_of_dashes_are_owned() {
    let mut sheet = Sheet::new().text_blocks();
    sheet.fill(10, 0, 2, HEIGHT, 0);
    for dash in 0..10 {
        sheet.fill(1188, 10 + dash * 78, 2, 60, 0);
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(mask.get(10, 400) && mask.get(11, 50));
    assert!(mask.get(1188, 40) && mask.get(1189, 600));
    // Gaps between dashes hold no ink and own nothing of the text.
    assert!(!covers_any(&mask, 100, 80, 400, 640));
}

#[test]
fn a_plate_edge_with_adjacent_tone_stays_authored() {
    let mut sheet = Sheet::new();
    sheet.fill(600, 0, 3, HEIGHT, 0);
    // A toned plate begins right beside the dark edge.
    sheet.fill(605, 60, 300, 680, 150);
    let (ownership, mask) = sheet.ownership(&[600.0]);
    assert!(!covers_any(&mask, 605, 60, 300, 680));
    assert!(!owns_rail_row(&mask, 600.0, 600.0, 400) || ownership.ribbons.len() > 1);
}

#[test]
fn manual_protection_withholds_ownership() {
    let sheet = Sheet::new().trunk(600.0, 600.0, 0..HEIGHT);
    let ink = local_ink(&sheet.image, DPI);
    let mut manual = BinaryImage::new(WIDTH, HEIGHT);
    for y in 300..400 {
        for x in 590..620 {
            manual.set(x, y, true);
        }
    }
    let mut search = sheet.search(&ink, &[600.0]);
    search.manual_protected = Some(&manual);
    let mask = detect_vertical_tracks(&search).mask(WIDTH, HEIGHT);
    assert!(!covers_any(&mask, 590, 300, 30, 100));
    assert!(owns_rail_row(&mask, 600.0, 600.0, 100));
}

#[test]
fn a_clean_spread_owns_nothing() {
    let sheet = Sheet::new().text_blocks();
    let (ownership, _) = sheet.ownership(&[600.0]);
    assert!(ownership.is_empty());
}

#[test]
fn the_wire_packet_reproduces_the_analysis_mask_on_every_row() {
    let mut sheet = Sheet::new().text_blocks().trunk(604.0, 592.0, 0..HEIGHT);
    sheet.fill(606, 410, 6, 11, 0);
    sheet.fill(10, 0, 2, HEIGHT, 0);
    let (ownership, mask) = sheet.ownership(&[600.0]);
    let geometry = SourceCleanupGeometry {
        schema_version: SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
        rotation_degrees: OrthogonalRotation::None,
        grid_width_px: WIDTH as u32,
        grid_height_px: HEIGHT as u32,
        leaf_boundaries: None,
        vertical_ownership: ownership.encoded(),
    };
    let wire = serde_json::to_string(&geometry).unwrap();
    let decoded: SourceCleanupGeometry = serde_json::from_str(&wire).unwrap();
    decoded.validate(OrthogonalRotation::None, None).unwrap();
    let replayed = VerticalOwnership::from_ribbons(decoded.ribbons()).mask(WIDTH, HEIGHT);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            assert_eq!(mask.get(x, y), replayed.get(x, y), "({x}, {y})");
        }
    }
    assert!(wire.len() <= crate::domain::source_geometry::MAX_SOURCE_CLEANUP_GEOMETRY_BYTES);
}

#[test]
fn an_aligned_column_of_glyphs_near_the_outer_edge_is_text() {
    let mut sheet = Sheet::new();
    // Tall narrow glyphs stacked into perfect columns at the outer margin,
    // each standing on a textual row.
    for row in 0..28 {
        let y = 20 + row * 27;
        for column in 0..8 {
            sheet.fill(14 + column * 14, y, 4, 20, 0);
        }
    }
    let (ownership, _) = sheet.ownership(&[600.0]);
    assert!(ownership.is_empty());
}

#[test]
fn binding_track_connected_to_outer_spread_perimeter_is_still_owned() {
    let mut sheet = Sheet::new().text_blocks();
    // Outer book perimeter on a padded scanner canvas, joined across top and
    // bottom edges to a tilted center binding crease.
    sheet.fill(20, 12, 6, HEIGHT - 24, 0);
    sheet.fill(WIDTH - 26, 12, 6, HEIGHT - 24, 0);
    sheet.fill(20, 12, WIDTH - 40, 5, 0);
    sheet.fill(20, HEIGHT - 17, WIDTH - 40, 5, 0);
    sheet = sheet.trunk(606.0, 594.0, 14..HEIGHT - 14);
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(owns_rail_row(&mask, 606.0, 594.0, 400));
    assert!(!covers_any(&mask, 100, 80, 400, 640));
    assert!(!covers_any(&mask, 700, 80, 400, 640));
}

#[test]
fn inset_authored_frame_with_center_divider_is_not_exempted_from_paired_border() {
    let mut sheet = Sheet::new();
    // Tall inset box (100 px from outer edges, well inside the sheet perimeter)
    // divided down the center: must remain vetoed as authored artwork.
    sheet.fill(100, 40, 6, HEIGHT - 80, 0);
    sheet.fill(WIDTH - 106, 40, 6, HEIGHT - 80, 0);
    sheet.fill(100, 40, WIDTH - 200, 5, 0);
    sheet.fill(100, HEIGHT - 45, WIDTH - 200, 5, 0);
    sheet = sheet.trunk(600.0, 600.0, 40..HEIGHT - 40);
    let (ownership, _) = sheet.ownership(&[600.0]);
    assert!(ownership.is_empty());
}

#[test]
fn certified_wide_binding_gutter_bar_is_owned() {
    let mut sheet = Sheet::new().text_blocks();
    // A 7 mm wide dark book-binding gutter bar (~41 px at 150 DPI).
    sheet.fill(580, 0, 41, HEIGHT, 0);
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(mask.get(600, 400));
    assert!(!covers_any(&mask, 100, 80, 400, 640));
}

#[test]
fn padded_pdf_canvas_binding_tail_wedge_is_owned() {
    let mut sheet = Sheet::new();
    // Grayscale scanned paper (230) mounted inside a 24 px pure-white (255)
    // PDF canvas border, exceeding the 3 mm (18 px) edge-contact tolerance.
    sheet.fill(24, 24, WIDTH - 48, HEIGHT - 48, 230);
    sheet = sheet.text_blocks().trunk(602.0, 598.0, 24..HEIGHT - 24);
    // Widened tail flare at the physical bottom edge of the scanned sheet,
    // with a bright scanner glare strip (254) on the right side of the spine.
    sheet.fill(594, HEIGHT - 96, 10, 72, 120);
    sheet.fill(605, HEIGHT - 140, 20, 116, 254);
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(mask.get(599, HEIGHT - 50));
    assert!(!covers_any(&mask, 100, 80, 400, 640));
}
