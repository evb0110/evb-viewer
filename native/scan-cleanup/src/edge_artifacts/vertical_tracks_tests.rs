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

#[test]
fn a_variable_width_binding_shadow_with_embedded_specks_is_owned_continuously() {
    let mut sheet = Sheet::new().text_blocks();
    // Simulate a curved book-binding shadow (26..44 px wide) with hard black
    // JBIG2 specks embedded inside the shadow and pale gray shoulder variation.
    for y in 0..HEIGHT {
        let swell = ((y as f64 / HEIGHT as f64) * std::f64::consts::PI).sin();
        let half_w = (13.0 + 9.0 * swell).round() as usize;
        let left = 600 - half_w;
        let right = 600 + half_w;
        for x in left..=right {
            let dist = (x as isize - 600).unsigned_abs();
            let shade = if dist + 3 >= half_w { 218 } else { 196 };
            sheet.image.set(x, y, shade);
        }
        // Dark JBIG2-like speckles embedded inside the spine band.
        if (y % 17) < 6 {
            let sx = 592 + ((y * 7) % 16);
            sheet.fill(sx, y, 2, 1, 0);
        }
    }
    // Detached 2x6 dark speck sitting inside the shadow envelope behind a
    // white moat so it is its own non-leading component (tests enclosed_in_envelope).
    sheet.fill(610, 218, 6, 10, 255);
    sheet.fill(612, 220, 2, 6, 0);
    // Stray 1x1 pixel outside the envelope within textual reach must not veto
    // ownership of the enclosed speck.
    sheet.fill(640, 222, 1, 1, 0);
    // Abrupt sustained pale tonal shoulder bump (+7 px wide for 14 rows at
    // gray 218 on the 196 shadow) to exercise the pale-shoulder exemption.
    sheet.fill(600 + 21, 500, 7, 14, 218);

    let (ownership, mask) = sheet.ownership(&[600.0]);
    assert!(!ownership.is_empty());
    assert!(
        ownership.ribbons.len() <= MAX_OWNERSHIP_RIBBONS,
        "ribbon count {} exceeded cap",
        ownership.ribbons.len()
    );
    for y in [40, 222, 350, 400, 505, 740] {
        assert!(
            mask.get(600, y),
            "spine shadow centre was left unowned at row {y}"
        );
    }
    assert!(
        mask.get(612, 222),
        "detached speck inside the shadow envelope was not owned"
    );
    let support = ownership.cutter_support_mask(WIDTH, HEIGHT);
    let supported_rows = (0..HEIGHT).filter(|&y| support.get(600, y)).count();
    assert!(
        supported_rows * 100 >= HEIGHT * 95,
        "cutter support covered only {supported_rows}/{HEIGHT} rows"
    );
    assert!(!covers_any(&mask, 100, 80, 400, 640));
    assert!(!covers_any(&mask, 700, 80, 400, 640));
}

#[test]
fn a_paragraph_of_glyphs_joined_to_a_thin_rail_stays_protected() {
    let mut sheet = Sheet::new().text_blocks().trunk(600.0, 600.0, 0..HEIGHT);
    // Twelve consecutive text lines touching the right edge of a thin rail:
    // more than half the rows in a local median window protrude, so only an
    // inner-quantile envelope keeps all 12 glyphs protected.
    for line in 0..12 {
        let y = 200 + line * 26;
        sheet.fill(603, y, 6, 16, 0);
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(
        mask.get(600, 60) && mask.get(600, 720),
        "thin rail outside the joined paragraph must remain owned"
    );
    for line in 0..12 {
        let y = 200 + line * 26;
        assert!(
            !covers_any(&mask, 603, y, 6, 16),
            "joined paragraph glyph on line {line} (y={y}) was owned"
        );
    }
}

#[test]
fn faint_glyphs_joined_to_a_dark_rail_stay_protected() {
    let mut sheet = Sheet::new().text_blocks().trunk(600.0, 600.0, 0..HEIGHT);
    // Faint/pencil/colored glyphs joined to a solid dark rail must stay
    // protected even when lighter than gray 160.
    let shades: [u8; 5] = [120, 150, 170, 185, 200];
    for (idx, &shade) in shades.iter().enumerate() {
        let y = 160 + idx * 90;
        sheet.fill(603, y, 7, 11, shade);
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(
        mask.get(600, 60) && mask.get(600, 720),
        "dark rail outside the faint glyphs must remain owned"
    );
    for (idx, &shade) in shades.iter().enumerate() {
        let y = 160 + idx * 90;
        assert!(
            !covers_any(&mask, 603, y, 7, 11),
            "faint glyph (gray={shade}) joined to a dark rail was owned"
        );
    }
}

#[test]
fn a_ragged_dark_rail_is_still_owned() {
    let mut sheet = Sheet::new().text_blocks();
    // A 12 px dark rail (gray 30) whose left and right edges jitter outward
    // by 0..=6 px every row (deterministic LCG) must stay owned just as on
    // solid-rail baseline.
    let mut state = 0x5eed_cafe_u64;
    let mut next_jitter = || -> usize {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        ((state >> 33) as usize) % 7
    };
    for y in 0..HEIGHT {
        let left = 594 - next_jitter();
        let right = 605 + next_jitter();
        sheet.fill(left, y, right + 1 - left, 1, 30);
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    let owned_rows = (0..HEIGHT).filter(|&y| mask.get(600, y)).count();
    assert!(
        owned_rows * 100 >= HEIGHT * 90,
        "ragged dark rail owned only {owned_rows}/{HEIGHT} rows"
    );
    assert!(!covers_any(&mask, 100, 80, 400, 640));
    assert!(!covers_any(&mask, 700, 80, 400, 640));
}

#[test]
fn densely_set_text_crossing_a_thin_rail_stays_protected() {
    let mut sheet = Sheet::new().text_blocks().trunk(600.0, 600.0, 0..HEIGHT);
    // Twelve consecutive lines of 4x22 black glyphs at pitch 24 px (~92% of
    // rows occupied) touching a 3 px black rail: none of the glyphs may be
    // owned.
    for line in 0..12 {
        let y = 160 + line * 24;
        sheet.fill(603, y, 4, 22, 0);
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(
        mask.get(600, 60) && mask.get(600, 720),
        "thin rail outside dense text must remain owned"
    );
    for line in 0..12 {
        let y = 160 + line * 24;
        assert!(
            !covers_any(&mask, 603, y, 4, 22),
            "densely set glyph on line {line} (y={y}) was owned"
        );
    }
}

#[test]
fn a_glyph_joined_to_a_wide_binding_shadow_stays_protected() {
    let mut sheet = Sheet::new().text_blocks();
    // Wide 32 px binding shadow along the centre with dark core ink.
    sheet.fill(584, 0, 32, HEIGHT, 190);
    for y in (0..HEIGHT).step_by(8) {
        sheet.fill(598, y, 4, 4, 0);
    }
    // A real dark 7x11 glyph touching the right edge of the wide shadow.
    sheet.fill(616, 360, 7, 11, 0);

    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(
        !covers_any(&mask, 616, 360, 7, 11),
        "glyph joined to a wide binding shadow was owned"
    );
    assert!(mask.get(600, 150) && mask.get(600, 600));
}

#[test]
fn an_embedded_mark_on_a_textual_row_inside_the_envelope_stays_authored() {
    let build = |with_outside_text: bool| {
        let mut sheet = Sheet::new();
        // Wide 30 px binding shadow with a detached glyph-scale mark inside its
        // envelope on a textual row that continues right outside the envelope.
        sheet.fill(585, 0, 30, HEIGHT, 195);
        // Clear a narrow white moat inside the shadow so the mark is its own component.
        sheet.fill(606, 396, 8, 17, 255);
        sheet.fill(608, 399, 5, 11, 0);
        if with_outside_text {
            // Textual row continuing just outside the envelope.
            sheet.fill(620, 399, 6, 11, 0);
            sheet.fill(630, 399, 6, 11, 0);
        }
        sheet.ownership(&[600.0]).1
    };

    let mask_with_text = build(true);
    assert!(
        mask_with_text.get(600, 150) && mask_with_text.get(600, 650),
        "binding shadow away from the textual row must remain owned"
    );
    assert!(
        !covers_any(&mask_with_text, 608, 399, 5, 11),
        "textual-row glyph inside the shadow envelope was owned"
    );
    assert!(!covers_any(&mask_with_text, 620, 399, 16, 11));

    // Control: removing only the outside glyphs lets the enclosed mark be owned.
    let mask_without_text = build(false);
    assert!(
        mask_without_text.get(610, 404),
        "enclosed mark without outside textual neighbours should be owned"
    );
}

#[test]
fn a_dashed_crease_beside_a_pale_binding_shadow_stays_owned_without_splitting() {
    let mut sheet = Sheet::new().text_blocks();
    // Wide 36 px pale binding shadow (gray 195).
    sheet.fill(590, 0, 36, HEIGHT, 195);
    // Dashed 2 px black spine crease 4 px to the left of the shadow (80 px
    // dashes, 30 px gaps across the full height).
    let mut dash_rows = 0usize;
    let mut y = 0usize;
    while y < HEIGHT {
        let len = 80.min(HEIGHT - y);
        sheet.fill(584, y, 2, len, 0);
        dash_rows += len;
        y += 110;
    }

    let (ownership, mask) = sheet.ownership(&[605.0]);
    assert!(
        ownership.ribbons.len() <= 2,
        "dashed spine crease fragmented the ribbon into {} pieces",
        ownership.ribbons.len()
    );
    let owned_dash_rows = (0..HEIGHT)
        .filter(|&row| (row % 110) < 80 && mask.get(584, row) && mask.get(585, row))
        .count();
    assert!(
        owned_dash_rows * 100 >= dash_rows * 95,
        "dashed crease rows must stay owned: {owned_dash_rows}/{dash_rows}"
    );
    assert!(
        !covers_any(&mask, 120, 120, 320, 560),
        "left text block was owned"
    );
    assert!(
        !covers_any(&mask, 760, 120, 320, 560),
        "right text block was owned"
    );
}

#[test]
fn a_detached_thin_glyph_and_normal_glyph_beside_a_pale_shadow_stay_protected() {
    let mut sheet = Sheet::new().text_blocks();
    // Wide 36 px pale binding shadow (gray 195), no spine crease.
    sheet.fill(590, 0, 36, HEIGHT, 195);
    // Detached thin `l` (2x20) 4 px left of the shadow.
    sheet.fill(584, 220, 2, 20, 0);
    // Detached normal 6x11 glyph 4 px left of the shadow.
    sheet.fill(580, 440, 6, 11, 0);

    let (_, mask) = sheet.ownership(&[605.0]);
    assert!(
        mask.get(605, 100) && mask.get(605, 650),
        "pale shadow away from the glyphs must stay owned"
    );
    assert!(
        !covers_any(&mask, 584, 220, 2, 20),
        "detached 2x20 thin glyph beside pale shadow was owned"
    );
    assert!(
        !covers_any(&mask, 580, 440, 6, 11),
        "detached 6x11 glyph beside pale shadow was owned"
    );
}

#[test]
fn a_glyph_protruding_beside_a_creased_pale_binding_shadow_stays_protected() {
    let mut sheet = Sheet::new().text_blocks();
    sheet.fill(590, 0, 36, HEIGHT, 195);
    let mut y = 0usize;
    while y < HEIGHT {
        sheet.fill(584, y, 2, 80.min(HEIGHT - y), 0);
        y += 110;
    }
    // Real 6x11 dark glyph protruding from the same left edge of the shadow.
    sheet.fill(580, 360, 6, 11, 0);

    let (_, mask) = sheet.ownership(&[605.0]);
    assert!(
        mask.get(584, 40) && mask.get(584, 600),
        "crease away from the glyph must stay owned"
    );
    assert!(
        !covers_any(&mask, 580, 360, 6, 11),
        "real 6x11 glyph beside creased pale shadow was owned"
    );
}

#[test]
fn warm_aged_paper_gutter_rail_is_owned_while_red_and_blue_rules_stay_protected() {
    let mut image = GrayImage::new(WIDTH, HEIGHT, 175);
    let mut color = scan_primitives::RgbImage::new(WIDTH, HEIGHT, [202, 177, 140]);
    for row in 0..24 {
        let y = 80 + row * 26;
        for glyph in 0..32 {
            for dy in 0..11 {
                for dx in 0..6 {
                    let x = 100 + glyph * 11 + dx;
                    image.set(x, y + dy, 48);
                    color.set(x, y + dy, [58, 45, 25]);
                }
            }
        }
    }
    // Warm brown outer-right gutter crease on aged parchment (same warm hue as paper).
    for y in 4..HEIGHT - 4 {
        for dx in 0..5 {
            let x = WIDTH - 20 + dx;
            image.set(x, y, 108);
            color.set(x, y, [156, 109, 50]);
        }
    }
    // Red rubric rule on the left outer corridor must stay protected.
    for y in 20..HEIGHT - 20 {
        for dx in 0..4 {
            let x = 14 + dx;
            image.set(x, y, 78);
            color.set(x, y, [180, 35, 35]);
        }
    }
    // Blue rule along the centre binding corridor must stay protected.
    for y in 20..HEIGHT - 20 {
        for dx in 0..4 {
            let x = 600 + dx;
            image.set(x, y, 64);
            color.set(x, y, [30, 50, 170]);
        }
    }
    let ink = local_ink(&image, DPI);
    let search = TrackSearch {
        raw: &image,
        color: Some(&color),
        ink: &ink,
        dpi: DPI,
        binding_hints: &[600.0],
        seam_supported: true,
        outer_sides: [true, true],
        manual_protected: None,
        x_height_px: Some(11.0),
    };
    let ownership = detect_vertical_tracks(&search);
    let mask = ownership.mask(WIDTH, HEIGHT);
    assert!(
        mask.get(WIDTH - 18, HEIGHT / 2),
        "warm brown outer rail on aged parchment must be owned"
    );
    assert!(
        !covers_any(&mask, 14, 20, 4, HEIGHT - 40),
        "red rubric rule on aged parchment must stay protected"
    );
    assert!(
        !covers_any(&mask, 600, 20, 4, HEIGHT - 40),
        "blue binding rule on aged parchment must stay protected"
    );
}

#[test]
fn pale_paper_shading_beside_outer_rail_neither_vetoes_junction_nor_splits_ribbon() {
    // Aged paper (182) with a dark outer-right gutter rail (72) and a pale
    // GROW_CONTRAST paper-shading bulge (160, only 22 levels below paper).
    let mut image = GrayImage::new(WIDTH, HEIGHT, 182);
    for row in 0..24 {
        let y = 80 + row * 26;
        for glyph in 0..32 {
            for dy in 0..11 {
                for dx in 0..6 {
                    image.set(100 + glyph * 11 + dx, y + dy, 40);
                }
            }
        }
    }
    for y in 4..HEIGHT - 4 {
        for x in WIDTH - 20..WIDTH - 14 {
            image.set(x, y, 72);
        }
        // Soft paper penumbra beside the rail.
        for x in WIDTH - 25..WIDTH - 20 {
            image.set(x, y, 162);
        }
    }
    // 2-row pale shading bulge (160) extending 14 px inboard: must not trigger
    // `has_junction_rule` (which requires seed-level ink in a crossing rule).
    for y in 600..602 {
        for x in WIDTH - 39..WIDTH - 25 {
            image.set(x, y, 160);
        }
    }
    // 20-row pale shading swell (158) extending 8 px inboard: must not split
    // the rail ribbon as a joined glyph.
    for y in 340..360 {
        for x in WIDTH - 33..WIDTH - 25 {
            image.set(x, y, 158);
        }
    }
    let ink = local_ink(&image, DPI);
    let search = TrackSearch {
        raw: &image,
        color: None,
        ink: &ink,
        dpi: DPI,
        binding_hints: &[],
        seam_supported: false,
        outer_sides: [true, true],
        manual_protected: None,
        x_height_px: Some(11.0),
    };
    let ownership = detect_vertical_tracks(&search);
    let mask = ownership.mask(WIDTH, HEIGHT);
    assert_eq!(
        ownership.ribbons.len(),
        1,
        "outer rail should remain one continuous ribbon"
    );
    for y in [100, 350, 601, 700] {
        assert!(
            mask.get(WIDTH - 17, y),
            "outer rail was left unowned at row {y}"
        );
    }
}

#[test]
fn outer_comb_binding_punch_holes_and_outboard_edge_are_owned_in_one_ribbon() {
    let (w, h) = (1754usize, 1248usize);
    let mut image = GrayImage::new(w, h, 255);
    // 14 periodic comb-binding punch holes along OuterLeft (x = 18..37, h = 47, pitch = 84).
    for idx in 0..14 {
        let y0 = 10 + idx * 84;
        for y in y0..y0 + 47 {
            for x in 18..37 {
                image.set(x, y, 0);
            }
        }
    }
    // Thin vertical tear fiber in the gap between hole 5 and hole 6, plus a
    // tiny corner burr off hole 7 and a 1-px outer bed edge at x = 0.
    for y in 478..512 {
        image.set(27, y, 0);
    }
    for y in 646..650 {
        for x in 38..41 {
            image.set(x, y, 0);
        }
    }
    for y in 10..260 {
        image.set(0, y, 0);
    }
    // L-shaped right-edge + bottom-bar scanner perimeter component.
    for x in 0..1748 {
        for y in 1234..1240 {
            image.set(x, y, 0);
        }
    }
    for y in 400..1240 {
        image.set(1747, y, 0);
    }
    // Interior body text on both halves.
    for row in 0..20 {
        let y0 = 90 + row * 50;
        for col in 0..28 {
            let lx = 180 + col * 22;
            let rx = 1050 + col * 22;
            for dy in 0..12 {
                for dx in 0..10 {
                    image.set(lx + dx, y0 + dy, 0);
                    image.set(rx + dx, y0 + dy, 0);
                }
            }
        }
    }
    let ink = local_ink(&image, DPI);
    let search = TrackSearch {
        raw: &image,
        color: None,
        ink: &ink,
        dpi: DPI,
        binding_hints: &[],
        seam_supported: false,
        outer_sides: [true, true],
        manual_protected: None,
        x_height_px: Some(12.0),
    };
    let ownership = detect_vertical_tracks(&search);
    let mask = ownership.mask(w, h);
    for idx in 0..14 {
        let mid_y = 10 + idx * 84 + 23;
        assert!(
            mask.get(27, mid_y),
            "punch hole #{idx} at row {mid_y} must be owned"
        );
    }
    assert!(
        mask.get(0, 120),
        "outboard raster-edge shadow beside punch holes must be absorbed"
    );
    assert!(
        !covers_any(&mask, 175, 85, 620, 1020),
        "body text must remain completely untouched"
    );
}

#[test]
fn fused_outer_comb_binding_band_with_hollow_cutouts_is_owned_while_uniform_frame_is_spared() {
    let (w, h) = (1754usize, 1248usize);
    let mut image = GrayImage::new(w, h, 255);
    // Jagged fused comb-binding band along OuterLeft: alternating narrow
    // notches (w = 18) and wide comb teeth (w = 46) with hollow punch cutouts
    // inside the teeth and a 1-px outer hairline at x = 0.
    for y in 12..1230 {
        if y < 140 {
            image.set(0, y, 0);
        }
        let phase = (y - 12) % 84;
        if phase < 48 {
            // Wide comb tooth with an internal 8-px white punch cutout.
            for x in 12..34 {
                image.set(x, y, 0);
            }
            for x in 42..58 {
                image.set(x, y, 0);
            }
        } else {
            // Narrower connecting tear between teeth.
            for x in 14..32 {
                image.set(x, y, 0);
            }
        }
    }
    // Interior body text starting well inboard.
    for row in 0..18 {
        let y0 = 100 + row * 52;
        for col in 0..24 {
            let x0 = 220 + col * 24;
            for dy in 0..12 {
                for dx in 0..10 {
                    image.set(x0 + dx, y0 + dy, 0);
                }
            }
        }
    }
    let ink = local_ink(&image, DPI);
    let search = TrackSearch {
        raw: &image,
        color: None,
        ink: &ink,
        dpi: DPI,
        binding_hints: &[],
        seam_supported: false,
        outer_sides: [true, true],
        manual_protected: None,
        x_height_px: Some(12.0),
    };
    let ownership = detect_vertical_tracks(&search);
    let mask = ownership.mask(w, h);
    for y in [36, 120, 450, 900, 1200] {
        assert!(
            mask.get(22, y),
            "fused comb-binding band must be owned at row {y}"
        );
    }
    assert!(
        mask.get(50, 36),
        "outer tooth beyond hollow cutout must be owned"
    );
    assert!(!covers_any(&mask, 215, 95, 600, 960));

    // Negative guard: a uniform-width flush outer frame wall (no comb width
    // modulation) paired with horizontal frame bars must stay untouched.
    let mut uniform_frame = GrayImage::new(w, h, 255);
    for y in 0..h {
        for x in 0..38 {
            uniform_frame.set(x, y, 0);
        }
        for x in w - 38..w {
            uniform_frame.set(x, y, 0);
        }
    }
    for x in 0..w {
        for y in 0..20 {
            uniform_frame.set(x, y, 0);
        }
        for y in h - 20..h {
            uniform_frame.set(x, y, 0);
        }
    }
    let frame_ink = local_ink(&uniform_frame, DPI);
    let frame_search = TrackSearch {
        raw: &uniform_frame,
        color: None,
        ink: &frame_ink,
        dpi: DPI,
        binding_hints: &[],
        seam_supported: false,
        outer_sides: [true, true],
        manual_protected: None,
        x_height_px: Some(12.0),
    };
    assert!(
        detect_vertical_tracks(&frame_search).is_empty(),
        "uniform-width flush outer frame must not be owned as a comb-binding band"
    );
}

#[test]
fn l_shaped_outer_perimeter_does_not_truncate_interior_binding_track() {
    let (w, h) = (1754usize, 1248usize);
    let mut image = GrayImage::new(w, h, 255);
    // Straight solid spine line down the spread center.
    for y in 20..1208 {
        for x in 958..964 {
            image.set(x, y, 0);
        }
    }
    // L-shaped right-edge + bottom-bar component whose bounding box spans
    // x = 70..1747, y = 200..1238 (crossing the spine's X range without any
    // pixels near the spine on rows 200..1208).
    for y in 1234..1239 {
        for x in 70..1748 {
            image.set(x, y, 0);
        }
    }
    for y in 200..1239 {
        image.set(1747, y, 0);
    }
    // Text blocks on both leaves away from the gutter.
    for row in 0..18 {
        let y0 = 100 + row * 52;
        for col in 0..22 {
            let lx = 200 + col * 24;
            let rx = 1060 + col * 24;
            for dy in 0..12 {
                for dx in 0..10 {
                    image.set(lx + dx, y0 + dy, 0);
                    image.set(rx + dx, y0 + dy, 0);
                }
            }
        }
    }
    let ink = local_ink(&image, DPI);
    let search = TrackSearch {
        raw: &image,
        color: None,
        ink: &ink,
        dpi: DPI,
        binding_hints: &[961.0],
        seam_supported: true,
        outer_sides: [true, true],
        manual_protected: None,
        x_height_px: Some(12.0),
    };
    let ownership = detect_vertical_tracks(&search);
    let mask = ownership.mask(w, h);
    for y in [40, 250, 600, 950, 1180] {
        assert!(
            mask.get(961, y),
            "spine track must stay owned across row {y} despite L-shaped outer perimeter"
        );
    }
}

#[test]
fn marginal_numbers_beside_text_and_chromatic_or_protected_punches_are_not_owned() {
    let (w, h) = (1754usize, 1248usize);
    let mut image = GrayImage::new(w, h, 255);
    // Column of solid rectangular-ish marginal markers along OuterLeft sitting
    // on textual rows immediately beside body glyphs (within textual_reach).
    // Height 24 px (~4.1 mm) satisfies punch-hole candidate dimensions while
    // remaining glyph-scale (< 2.5 * x_height).
    for idx in 0..10 {
        let y0 = 100 + idx * 90;
        for y in y0..y0 + 24 {
            for x in 20..36 {
                image.set(x, y, 0);
            }
        }
        // Adjacent text line starting 16 px inboard (clear of inboard_clear
        // yet inside textual_reach = 3 * x_height = 42 px).
        for col in 0..16 {
            let x0 = 52 + col * 18;
            for y in y0 + 4..y0 + 20 {
                for x in x0..x0 + 10 {
                    image.set(x, y, 0);
                }
            }
        }
    }
    let ink = local_ink(&image, DPI);
    let search = TrackSearch {
        raw: &image,
        color: None,
        ink: &ink,
        dpi: DPI,
        binding_hints: &[],
        seam_supported: false,
        outer_sides: [true, true],
        manual_protected: None,
        x_height_px: Some(14.0),
    };
    assert!(
        detect_vertical_tracks(&search).is_empty(),
        "marginal marks beside textual rows must stay protected"
    );

    // Chromatic punch-like marks must never be owned.
    let mut punch_gray = GrayImage::new(w, h, 255);
    let mut punch_rgb = RgbImage::new(w, h, [255, 255, 255]);
    for idx in 0..12 {
        let y0 = 20 + idx * 84;
        for y in y0..y0 + 44 {
            for x in 18..36 {
                punch_gray.set(x, y, 40);
                punch_rgb.set(x, y, [200, 20, 20]);
            }
        }
    }
    let punch_ink = local_ink(&punch_gray, DPI);
    let chromatic_search = TrackSearch {
        raw: &punch_gray,
        color: Some(&punch_rgb),
        ink: &punch_ink,
        dpi: DPI,
        binding_hints: &[],
        seam_supported: false,
        outer_sides: [true, true],
        manual_protected: None,
        x_height_px: Some(12.0),
    };
    assert!(
        detect_vertical_tracks(&chromatic_search).is_empty(),
        "chromatic outer marks must stay protected"
    );

    // Manual protection on punch-like marks must withhold ownership.
    let mut manual = BinaryImage::new(w, h);
    for y in 0..h {
        for x in 0..50 {
            manual.set(x, y, true);
        }
    }
    let protected_search = TrackSearch {
        raw: &punch_gray,
        color: None,
        ink: &punch_ink,
        dpi: DPI,
        binding_hints: &[],
        seam_supported: false,
        outer_sides: [true, true],
        manual_protected: Some(&manual),
        x_height_px: Some(12.0),
    };
    assert!(
        detect_vertical_tracks(&protected_search).is_empty(),
        "manual protection must withhold punch-hole ownership"
    );
}
