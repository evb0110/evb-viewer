use super::*;
use crate::domain::source_geometry::{
    SourceCleanupGeometry, MAX_OWNERSHIP_RIBBONS, SOURCE_CLEANUP_GEOMETRY_SCHEMA_VERSION,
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
            allow_divider: true,
            seam_supported: true,
            outer_sides: [true, true],
            manual_protected: None,
            x_height_px: Some(11.0),
        }
    }

    fn ownership(&self, hints: &[f64]) -> (VerticalOwnership, BinaryImage) {
        let ink = local_ink(&self.image, DPI);
        let mut ownership = measure_tracks(&self.search(&ink, hints));
        if let Some(cut) = ownership.divider.divider_x {
            let pieces =
                ownership
                    .divider
                    .clone()
                    .beside_cut(cut.round() as usize, &ink.ink, DPI, None);
            ownership.adopt_divider(pieces, WIDTH, HEIGHT);
        }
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
        sheet.fill(x, 0, 4, HEIGHT - 20, gray);
        for y in 0..HEIGHT - 20 {
            for column in x..x + 4 {
                color.set(column, y, rgb);
            }
        }
    }
    let ink = local_ink(&sheet.image, DPI);
    let mut search = sheet.search(&ink, &[600.0]);
    let without_color = measure_tracks(&search).mask(WIDTH, HEIGHT);
    for x in [12, 580] {
        assert!(without_color.get(x, HEIGHT / 2));
    }

    search.color = Some(&color);
    let ownership = measure_tracks(&search);
    for mask in [
        ownership.mask(WIDTH, HEIGHT),
        ownership.cutter_support_mask(WIDTH, HEIGHT),
    ] {
        for x in [12, 580] {
            assert!(!covers_any(&mask, x, 0, 4, HEIGHT - 20));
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
    // At 150 dpi a 0.7 mm x-height lands on the fourth pixel. At that
    // size we must still distinguish a flush rule from a scanner surround.
    for ([top, right, bottom, left], printed) in [
        ([2, 2, 2, 2], true),
        ([2, 3, 3, 2], true),
        ([2, 4, 2, 2], false),
        ([14; 4], false),
        ([2, 2, 0, 2], false),
    ] {
        let mut sheet = Sheet::new().text_blocks();
        sheet.fill(0, 0, WIDTH, top, 0);
        sheet.fill(0, 0, left, HEIGHT, 0);
        sheet.fill(WIDTH - right, 0, right, HEIGHT, 0);
        sheet.fill(0, HEIGHT - bottom, WIDTH, bottom, 0);
        let ink = local_ink(&sheet.image, DPI);
        let mut search = sheet.search(&ink, &[600.0]);
        for height in [3., 4., 5.] {
            search.x_height_px = Some(height);
            let mask = measure_tracks(&search).mask(WIDTH, HEIGHT);
            let remove = !printed && height >= 4.;
            assert_eq!(mask.get(100, 0), remove, "head at {height} px");
            assert_eq!(mask.get(0, 400), remove, "left at {height} px");
            assert_eq!(mask.get(WIDTH - 1, 400), remove, "right at {height} px");
            assert_eq!(
                mask.get(100, HEIGHT - 1),
                remove && bottom > 0,
                "tail at {height} px"
            );
        }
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

/// Comb binding holes copied with a book: dashes of 44 to 48 rows, 6 mm
/// apart, stepping up to 1 mm sideways from one to the next. Returns each
/// dash's centre column and middle row.
fn comb_dashes(sheet: &mut Sheet) -> Vec<(usize, usize)> {
    let mut dashes = Vec::new();
    for (index, (x, length)) in [
        (22, 46),
        (21, 47),
        (27, 48),
        (28, 46),
        (25, 47),
        (27, 44),
        (23, 48),
        (26, 47),
        (28, 46),
        (25, 47),
    ]
    .into_iter()
    .enumerate()
    {
        let top = 10 + index * 84;
        if top + length > HEIGHT {
            break;
        }
        sheet.fill(x, top, 18, length, 0);
        dashes.push((x + 9, top + length / 2));
    }
    dashes
}

#[test]
fn a_comb_binding_dash_column_is_owned_whole_beside_a_scan_border() {
    let mut sheet = Sheet::new().text_blocks();
    let dashes = comb_dashes(&mut sheet);
    // The scan's bottom bar and right rail are one component whose box spans
    // the sheet, so it lies "near" every dash.
    sheet.fill(0, HEIGHT - 14, WIDTH - 6, 6, 0);
    sheet.fill(WIDTH - 12, 4, 6, HEIGHT - 12, 0);
    let (_, mask) = sheet.ownership(&[600.0]);
    for &(x, y) in &dashes {
        assert!(mask.get(x, y), "dash at row {y} stays in the page");
    }
    assert!(!covers_any(&mask, 100, 80, 400, 640));
}

#[test]
fn a_comb_binding_dash_column_inside_a_leaf_edge_line_is_owned() {
    let mut sheet = Sheet::new().text_blocks();
    let dashes = comb_dashes(&mut sheet);
    // The leaf's own edge, a hairline between the dashes and the sheet edge.
    sheet.fill(4, 0, 2, 300, 0);
    let (_, mask) = sheet.ownership(&[600.0]);
    for &(x, y) in &dashes {
        assert!(mask.get(x, y), "dash at row {y} stays in the page");
    }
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
    let mask = measure_tracks(&search).mask(WIDTH, HEIGHT);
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
        allow_divider: true,
        seam_supported: true,
        outer_sides: [true, true],
        manual_protected: None,
        x_height_px: Some(11.0),
    };
    let ownership = measure_tracks(&search);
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
        allow_divider: true,
        seam_supported: false,
        outer_sides: [true, true],
        manual_protected: None,
        x_height_px: Some(11.0),
    };
    let ownership = measure_tracks(&search);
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

/// The leaf's own edge 12 mm in from the raster edge, broken as a bilevel
/// scan breaks it.
fn broken_leaf_edge(sheet: &mut Sheet, x: usize) -> Vec<usize> {
    let rows: Vec<usize> = (60..740).step_by(9).collect();
    for &y in &rows {
        sheet.fill(x, y, 2, 6, 0);
    }
    rows
}

#[test]
fn a_broken_leaf_edge_deep_in_the_outer_margin_is_owned_with_what_lies_beyond_it() {
    let mut sheet = Sheet::new().text_blocks();
    let rows = broken_leaf_edge(&mut sheet, 70);
    let specks = [(20, 150), (35, 420), (50, 610)];
    for (x, y) in specks {
        sheet.fill(x, y, 2, 2, 0);
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    for y in rows {
        assert!(
            mask.get(70, y + 2),
            "edge fragment at row {y} stays in the page"
        );
    }
    for (x, y) in specks {
        assert!(mask.get(x, y), "speck beyond the edge at row {y} stays");
    }
    assert!(!covers_any(&mask, 100, 80, 400, 640));
    assert!(!covers_any(&mask, 700, 80, 400, 640));
}

#[test]
fn a_comb_column_with_fanned_leaf_edges_beside_it_is_owned_whole() {
    let mut sheet = Sheet::new().text_blocks();
    let dashes = comb_dashes(&mut sheet);
    // The other leaves' edges fan out beside the comb as broken streaks.
    let mut streaks = Vec::new();
    for (index, x) in [52usize, 57, 63].into_iter().enumerate() {
        for y in (30 + index * 7..760).step_by(23) {
            let column = x + y / 250;
            sheet.fill(column, y, 1, 15, 0);
            streaks.push((column, y + 7));
        }
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    for &(x, y) in &dashes {
        assert!(mask.get(x, y), "dash at row {y} stays in the page");
    }
    for &(x, y) in &streaks {
        assert!(
            mask.get(x, y),
            "leaf edge streak at row {y} stays in the page"
        );
    }
    assert!(!covers_any(&mask, 100, 80, 400, 640));
}

#[test]
fn a_leaf_edge_along_the_tail_is_owned_and_the_text_above_it_is_not() {
    let mut sheet = Sheet::new().text_blocks();
    // The leaf's bottom edge 3 mm above the raster edge, broken, running the
    // sheet's width.
    let pieces: Vec<usize> = (4..1192).step_by(11).collect();
    for &x in &pieces {
        sheet.fill(x, HEIGHT - 18, 8, 2, 0);
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    for x in pieces {
        assert!(
            mask.get(x + 3, HEIGHT - 17),
            "tail edge at column {x} stays"
        );
    }
    assert!(!covers_any(&mask, 100, 80, 400, 640));
    assert!(!covers_any(&mask, 700, 80, 400, 640));
}

#[test]
fn a_margin_rule_joined_to_its_cross_rules_stays_authored() {
    let mut sheet = Sheet::new();
    // A table's outer rule deep in the margin, its cross rules running in.
    sheet.fill(60, 100, 2, 600, 0);
    for y in (100..=700).step_by(100) {
        sheet.fill(60, y, 440, 2, 0);
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(!covers_any(&mask, 60, 100, 2, 600));
}

#[test]
fn a_marginal_note_cut_by_the_raster_edge_keeps_the_outer_zone_off() {
    let mut sheet = Sheet::new().text_blocks();
    broken_leaf_edge(&mut sheet, 70);
    // A marginal note's glyphs, the first cut by the scan's edge.
    for (x, width) in [(0usize, 5usize), (9, 7), (20, 6)] {
        sheet.fill(x, 400, width, 11, 0);
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(!covers_any(&mask, 0, 400, 26, 11));
}

#[test]
fn a_running_head_and_its_rule_near_the_head_stay_authored() {
    let mut sheet = Sheet::new().text_blocks();
    // A running head and folio over a head rule that spans the print, not
    // the sheet, with clean paper below it.
    let mut marks = Vec::new();
    for glyph in 0..12 {
        sheet.fill(100 + glyph * 11, 24, 7, 11, 0);
        marks.push((103 + glyph * 11, 29));
    }
    for glyph in 0..3 {
        sheet.fill(470 + glyph * 9, 24, 6, 11, 0);
        marks.push((472 + glyph * 9, 29));
    }
    sheet.fill(100, 42, 997, 2, 0);
    let (_, mask) = sheet.ownership(&[600.0]);
    for (x, y) in marks {
        assert!(!mask.get(x, y), "running head mark at column {x} was owned");
    }
    assert!(!covers_any(&mask, 100, 42, 997, 2));
}

#[test]
fn a_broken_binding_scanner_line_and_wide_tail_flare_are_both_owned() {
    let mut sheet = Sheet::new().text_blocks();
    // Main binding shadow at x = 615: graded ~30 px shadow in the body,
    // flaring in the bottom 18% to a 75 px (> 2 paper tiles, > 10 mm) wide
    // flat tonal wedge with pale-shoulder width chatter and a detached dark
    // speck enclosed inside the tail flare.
    for y in 0..660 {
        for x in 600..=630 {
            let dist = (x as f64 - 615.0).abs() / 15.0;
            let shade = (176.0 + 62.0 * dist).round() as u8;
            sheet.image.set(x, y, shade);
        }
        if (y % 11) < 4 {
            sheet.fill(612 + ((y * 3) % 6), y, 2, 1, 0);
        }
    }
    for y in 660..HEIGHT {
        // One pale-shoulder narrowing step at y = 700 (74 -> 48 px, no dark overhang)
        // must not abort the binding tail flare.
        let right_ext = if y == 700 { 27 } else { 53 };
        sheet.fill(594, y, (615 + right_ext) - 594 + 1, 1, 216);
    }
    // Detached 3x5 dark speck sitting inside the tail flare behind a narrow moat.
    sheet.fill(623, 788, 7, 9, 255);
    sheet.fill(625, 790, 3, 5, 0);

    // Offset broken vertical scanner line at x = 578..579: dense core (80% hit
    // share across 120 rows) diluted to ~62% overall by sparse fading tips,
    // plus an intermediate dot and a collinear bottom edge cap.
    for y in 430usize..610 {
        let lit = if (460..580).contains(&y) {
            !y.is_multiple_of(5)
        } else {
            y.is_multiple_of(4)
        };
        if lit {
            sheet.fill(578, y, 2, 1, 0);
        }
    }
    sheet.fill(578, 700, 2, 2, 0);
    sheet.fill(578, 784, 2, 7, 0);

    // A nearby real word standing left of the broken line must stay unowned.
    for glyph in 0..4 {
        sheet.fill(512 + glyph * 10, 510, 6, 11, 0);
    }

    let (ownership, mask) = sheet.ownership(&[615.0, 578.0]);
    assert!(ownership.ribbons.len() <= MAX_OWNERSHIP_RIBBONS);
    assert!(
        mask.get(615, 740) && mask.get(626, 792),
        "wide binding tail flare and enclosed tail speck must be owned"
    );
    assert!(
        mask.get(578, 520) && mask.get(578, 700) && mask.get(578, 786),
        "broken binding scanner line, intermediate dot and bottom cap must be owned"
    );
    assert!(
        !covers_any(&mask, 512, 510, 36, 11),
        "real printed word beside the broken scanner line must stay unowned"
    );
    assert!(!covers_any(&mask, 100, 80, 400, 640));
    assert!(!covers_any(&mask, 700, 80, 400, 640));
}

#[test]
fn a_binding_flare_stops_before_adjacent_bottom_line_letters() {
    let mut sheet = Sheet::new().text_blocks();
    // Wide pale tonal binding shadow centered at x = 615 spanning the full
    // sheet, with a faint shadow shoulder (222..234) reaching x = 675 in the
    // bottom 18% of the page.
    for y in 0..HEIGHT {
        for x in 592..=648 {
            let dist = ((x as f64 - 620.0) / 28.0).abs().min(1.0);
            let shade = (182.0 + 48.0 * dist).round() as u8;
            sheet.image.set(x, y, shade);
        }
        if y >= 650 {
            for x in 649..=675 {
                sheet.image.set(x, y, 226);
            }
        }
    }
    // Bottom text line at ~89% of sheet height sitting right against the pale
    // shadow shoulder (within BINDING_FLARE_LATERAL_MM of the shadow center):
    // the pale shoulder continues between the first two letters, yet the
    // binding flare must stop before dark core ink and leave every glyph intact.
    for glyph in 0..6 {
        sheet.fill(660 + glyph * 10, 708, 6, 13, 0);
    }

    let (_, mask) = sheet.ownership(&[615.0]);
    assert!(
        mask.get(615, 400) && mask.get(615, 760),
        "binding shadow away from the bottom text line stays owned"
    );
    assert!(
        !covers_any(&mask, 660, 708, 56, 13),
        "bottom-line printed letters beside a binding shadow flare must stay unowned"
    );
}

#[test]
fn an_unevenly_lit_soft_gutter_leaf_does_not_flare_into_margin_text() {
    let mut sheet = Sheet::new().text_blocks();
    // Bright left leaf (248) meeting a uniformly darker shaded right leaf (148
    // near the gutter, warming gradually to 202 across 80 px) with low-contrast
    // margin text standing inside the top 20% soft shadow.
    for y in 0..HEIGHT {
        for x in 596..WIDTH {
            let dist = ((x - 596) as f64 / 90.0).min(1.0);
            let shade = (146.0 + 56.0 * dist).round() as u8;
            sheet.image.set(x, y, shade);
        }
        sheet.fill(598, y, 5, 1, 118);
    }
    for glyph in 0..4 {
        sheet.fill(628 + glyph * 10, 112, 6, 13, 72);
    }

    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(
        !covers_any(&mask, 628, 112, 36, 13),
        "soft-gutter margin text on a darker leaf must stay unowned"
    );
    assert!(
        !covers_any(&mask, 620, 40, 30, 60),
        "broad soft-gutter page shading on a darker leaf must not widen into a binding flare"
    );
}

#[test]
fn extended_binding_flare_requires_a_full_trunk_and_edge_contact() {
    // 1. A short binding stub (14% of height, < SEAM_SPAN_FRACTION) starting
    //    at 15% from the head cannot use the extended 20% flare zone to
    //    bootstrap edge contact over a >10 mm tonal wedge above it.
    let mut stub_sheet = Sheet::new().text_blocks();
    stub_sheet.fill(564, 0, 72, 120, 170);
    stub_sheet.fill(596, 120, 8, 112, 80);
    let (_, stub_mask) = stub_sheet.ownership(&[600.0]);
    assert!(
        !covers_any(&stub_mask, 564, 0, 72, 120),
        "short binding stub must not fabricate a head flare above 10%"
    );

    // 2. A long binding trunk (>= 35% of height) starting at 18% from the head
    //    and its flare both end on paper, so neither belongs to the binding.
    let mut unreached_sheet = Sheet::new().text_blocks();
    unreached_sheet.fill(595, 144, 10, 440, 80);
    // >10 mm tonal wedge extending upward from y=144 to y=92 (stops 92 px short
    // of the top edge, outside contact reach).
    unreached_sheet.fill(564, 92, 72, 52, 185);
    let (_, unreached_mask) = unreached_sheet.ownership(&[600.0]);
    assert!(
        !covers_any(&unreached_mask, 595, 144, 10, 440),
        "a long interior line is not evidence of a binding"
    );
    assert!(
        !covers_any(&unreached_mask, 564, 92, 72, 48),
        "extended binding flare that does not reach the sheet edge must be discarded"
    );
}

#[test]
fn detached_cap_row_index_excludes_textual_rows_and_keeps_clean_edge_caps() {
    let mut sheet = Sheet::new().text_blocks();
    // Seam-supported broken vertical scanner line at x = 598..599 with trunk
    // spanning y = 180..620.
    for y in (180..620).step_by(3) {
        sheet.fill(598, y, 2, 2, 0);
    }
    // Clean bottom detached cap reaching the physical edge at y = 784..799.
    sheet.fill(598, 784, 2, 16, 0);
    // Collinear dash at y = 710..722 flanked by a dense row of glyphs within
    // textual reach: the row-indexed neighbour check must leave it unowned.
    sheet.fill(598, 710, 2, 12, 0);
    for glyph in 0..8 {
        sheet.fill(510 + glyph * 10, 710, 6, 12, 0);
        sheet.fill(612 + glyph * 10, 710, 6, 12, 0);
    }
    // Add many unrelated glyphs across the page to exercise row-index filtering.
    for row in 0..20 {
        let y = 90 + row * 30;
        for col in 0..25 {
            sheet.fill(110 + col * 14, y, 6, 11, 0);
        }
    }

    let (_, mask) = sheet.ownership(&[600.0]);
    assert!(
        mask.get(598, 790),
        "clean detached edge cap must stay owned"
    );
    assert!(
        !covers_any(&mask, 598, 710, 2, 12),
        "collinear mark on a textual row must stay unowned"
    );
    assert!(
        !covers_any(&mask, 612, 710, 76, 12),
        "adjacent glyphs on the textual row must stay unowned"
    );
}

#[test]
fn divider_bar_requires_more_than_a_column_rule_or_picture_edge() {
    for case in
        "column newspaper table frame photo grey thin inset one_row speckled".split_whitespace()
    {
        let mut sheet = Sheet::new().text_blocks();
        match case {
            "column" => sheet.fill(594, 70, 12, 660, 0),
            "newspaper" => {
                for x in [300, 600, 900] {
                    sheet.fill(x, 50, 2, 700, 0);
                }
            }
            "table" | "frame" => {
                sheet.fill(594, 0, 12, HEIGHT, 0);
                sheet.fill(850, 0, 12, HEIGHT, 0);
                for y in (0..HEIGHT).step_by(if case == "table" { 80 } else { 796 }) {
                    sheet.fill(594, y, 268, 4, 0);
                }
            }
            "photo" => sheet.fill(440, 50, 320, 700, 32),
            "grey" => sheet.fill(594, 0, 12, HEIGHT, 147),
            "inset" => sheet.fill(598, 8, 4, HEIGHT - 16, 0),
            "one_row" => sheet.fill(594, 1, 12, HEIGHT - 1, 0),
            "thin" => sheet.fill(600, 0, 2, HEIGHT, 0),
            _ => {
                for y in (0..HEIGHT).step_by(4) {
                    sheet.fill(599, y, 3, 2, 0);
                }
            }
        }
        assert_eq!(
            sheet.ownership(&[600.0]).0.divider.divider_x,
            None,
            "{case}"
        );
    }
}

#[test]
fn divider_bar_follows_its_core_through_close_print() {
    for width in [4, 8, 12, 16] {
        for (slope, wave) in [(0.0, false), (0.010, false), (0.024, false), (0.010, true)] {
            let mut sheet = Sheet::new();
            let bounds = |y: usize| {
                let variation = 0.6 * (y as f64 / 70.0).sin();
                let factor = if wave { 1.2 + variation } else { 1.0 };
                let span = (width as f64 * factor).round() as usize;
                let l = 585 + (slope * y as f64).round() as usize - span / 2;
                (
                    l + usize::from(y % 5 == 1),
                    l + span + usize::from(y % 7 == 2),
                )
            };
            for y in 0..HEIGHT {
                let (l, r) = bounds(y);
                sheet.fill(l, y, r - l, 1, 0);
                if y % 26 < 11 && (40..760).contains(&y) {
                    let row = y / 26;
                    let gap = if row % 12 == 0 { 0 } else { 2 + row % 9 };
                    for i in 0..35 {
                        for x in [l - gap - 6 - i * 11, r + gap + i * 11] {
                            sheet.fill(x, y, 6, 1, 0);
                        }
                    }
                }
            }
            let (owner, mask) = sheet.ownership(&[600.0]);
            assert!(owner.divider.divider_x.is_some(), "{width} {slope}");
            let mut cleaned = 0;
            for y in 0..HEIGHT {
                let (l, r) = bounds(y);
                let core = 585 + (slope * y as f64).round() as usize;
                cleaned += usize::from(mask.get(core, y));
                assert!(
                    (l - 6..l).chain(r..r + 6).all(|x| !mask.get(x, y)),
                    "outside bar {width} {slope} {y}"
                );
            }
            // Contact rows can interrupt a ribbon. Require the core to be
            // removed on the majority of the sheet even with wavy shoulders.
            assert!(cleaned > HEIGHT / 2, "{width} {slope} {wave} {cleaned}");
        }
    }
}

#[test]
fn divider_bar_rejects_form_junctions_and_displaced_rules() {
    for form in [true, false] {
        let mut sheet = Sheet::new().text_blocks();
        sheet.fill(642, 0, 12, HEIGHT, 0);
        if form {
            for y in (180..600).step_by(80) {
                sheet.fill(300, y, 550, 2, 0);
            }
        } else {
            sheet.fill(544, 0, 16, HEIGHT, 220);
        }
        let hints = if form { [648.0, 600.0] } else { [552.0, 600.0] };
        let (owner, mask) = sheet.ownership(&hints);
        assert_eq!(owner.divider.divider_x, None, "form={form}");
        assert!(!mask.get(648, 345), "form={form}");
    }
}

#[test]
fn divider_bar_keeps_form_ticks_and_footnotes() {
    for h in [2, 4] {
        let mut sheet = Sheet::new().text_blocks();
        sheet.fill(594, 0, 12, HEIGHT, 0);
        for y in [644, 664, 684, 704] {
            sheet.fill(606, y, 14, h, 0);
        }
        let (owner, mask) = sheet.ownership(&[600.0]);
        assert!(owner.divider.divider_x.is_none());
        assert!(!covers_any(&mask, 606, 644, 14, 65));
    }
}

#[test]
fn divider_bar_printed_stripe_is_not_acquisition_evidence() {
    let mut sheet = Sheet::new().text_blocks();
    sheet.fill(594, 0, 12, HEIGHT, 0);
    let ink = local_ink(&sheet.image, DPI);
    let mut search = sheet.search(&ink, &[600.0]);
    search.seam_supported = false;
    let owner = measure_tracks(&search);
    assert_eq!(owner.divider.divider_x, None);
    assert!(!owner.mask(WIDTH, HEIGHT).get(600, 400));
}

#[test]
fn divider_bar_isolated_contact_on_noisy_shoulder() {
    let mut sheet = Sheet::new().text_blocks();
    sheet.fill(594, 0, 12, HEIGHT, 0);
    for y in (0..HEIGHT).step_by(5) {
        sheet.fill(606, y, 1, 1, 0);
    }
    sheet.fill(606, 362, 1, 1, 0);
    let (_, mask) = sheet.ownership(&[600.]);
    assert!(mask.get(600, 362));
    assert!(!mask.get(606, 362));
}

#[test]
fn binding_bundle_preserves_touching_and_separate_letters() {
    use crate::engine::render::PageHalf;
    for scale in [1, 2, 4] {
        let (w, h) = (800 * scale, 660 * scale);
        let mut image = GrayImage::new(w, h, 255);
        let mut print = BinaryImage::new(w, h);
        let (l, r) = (392 * scale, 407 * scale);
        for y in 0..h {
            image.row_mut(y)[l..r].fill(0);
        }
        for (i, gap) in [0, 1, 4, 8, 12].into_iter().enumerate() {
            for side in [PageHalf::Left, PageHalf::Right] {
                let left = side == PageHalf::Left;
                let top = (110 + 110 * i + usize::from(!left) * 46) * scale;
                let start = if left {
                    l - (gap + 11) * scale
                } else {
                    r + gap * scale
                };
                for dy in 0..12 * scale {
                    for dx in 0..11 * scale {
                        // Only the two horizontal strokes approach the binding.
                        if dy < 2 * scale
                            || dy >= 10 * scale
                            || if left {
                                dx < 2 * scale
                            } else {
                                dx >= 9 * scale
                            }
                        {
                            image.set(start + dx, top + dy, 0);
                            print.set(start + dx, top + dy, true);
                        }
                    }
                }
            }
        }
        let dpi = 150. * scale as f64;
        let ink = local_ink(&image, dpi);
        let owner = measure_tracks(&TrackSearch {
            raw: &image,
            ink: &ink,
            dpi,
            allow_divider: false,
            binding_hints: &[400. * scale as f64],
            seam_supported: true,
            outer_sides: [true, true],
            manual_protected: None,
            color: None,
            x_height_px: Some(12. * scale as f64),
        });
        let mask = owner.mask(w, h);
        assert!(mask.get(400 * scale, 60 * scale));
        let support = owner.cutter_support_mask(w, h);
        for i in 0..5 {
            for offset in [0, 46] {
                let y = (110 + 110 * i + offset) * scale;
                // The certified centre stays available on a closed row,
                // even where touching print prevents erasure.
                assert!(support.get(400 * scale, y), "cut {dpi} {i} {offset}");
                if i >= 2 {
                    assert!(mask.get(400 * scale, y), "bar {dpi} {i} {offset}");
                }
            }
        }
        let foreground = scan_primitives::threshold::threshold_global(&image, 128);
        let (removed, _) =
            crate::edge_artifacts::remove_acquisition_edge_bars(&foreground, &mask, None, dpi, dpi);
        assert_eq!(removed.and(&print).count_black(), 0, "{dpi} dpi");
        assert_eq!(support.and(&print).count_black(), 0, "cut at {dpi} dpi");
    }
}

#[test]
fn outer_rail_does_not_own_a_bridged_zero() {
    for s in [1, 2, 4] {
        let w = 480 * s;
        let dpi = 150. * s as f64;
        for mirror in [false, true] {
            let mut image = GrayImage::new(w, w, 255);
            let x = |d| if mirror { w - 1 - d } else { d };
            for y in 0..w {
                for d in 0..12 * s {
                    let (u, v) = (d / s, y / s);
                    if u < 2
                        || (u < 4 && v == 240)
                        || (u >= 4
                            && (240..252).contains(&v)
                            && (!(6..10).contains(&u) || !(242..250).contains(&v)))
                    {
                        image.set(x(d), y, 0);
                    }
                }
            }
            let ink = local_ink(&image, dpi);
            let mask = measure_tracks(&TrackSearch {
                raw: &image,
                ink: &ink,
                dpi,
                allow_divider: false,
                binding_hints: &[],
                seam_supported: false,
                outer_sides: [true, true],
                manual_protected: None,
                color: None,
                x_height_px: None,
            })
            .mask(w, w);
            assert!(mask.get(x(0), 60 * s));
            for y in 0..w {
                assert!(
                    (2 * s..w).all(|d| !mask.get(x(d), y)),
                    "{dpi} {mirror} y={y} {:?}",
                    mask.black_bounds()
                );
            }
        }
    }
}

#[test]
fn a_closed_gap_between_line_ends_cannot_certify_a_cut() {
    let mut sheet = Sheet::new().text_blocks();
    sheet.fill(593, 0, 15, HEIGHT, 0);
    sheet.fill(593, 394, 15, 12, 255);
    // Closing spans the single white column at the fitted axis. Neither
    // letter belongs to the binding above and below the break.
    for x in [593, 601] {
        sheet.fill(x, 398, 7, 2, 0);
        sheet.fill(x, 402, 7, 2, 0);
    }
    for x in [593, 606] {
        sheet.fill(x, 398, 2, 6, 0);
    }
    let (owner, mask) = sheet.ownership(&[600.]);
    let mut support = BinaryImage::new(WIDTH, HEIGHT);
    for (x, y) in owner.divider.clear {
        support.set(x, y, true);
    }
    assert!(support.get(600, 200));
    for y in [398, 399, 402, 403] {
        for x in 593..608 {
            assert!(!support.get(x, y), "uncertified cut at {x},{y}");
            assert!(!mask.get(x, y), "removal at {x},{y}");
        }
    }
}

#[test]
fn a_tilted_parallel_rail_survives_divider_adoption() {
    let line = |x| {
        [0, HEIGHT - 1]
            .map(|y| {
                let at = x + y / 40;
                Knot {
                    y: quantize_row(y, HEIGHT),
                    left: quantize_left(at, WIDTH),
                    right: quantize_right(at + 4, WIDTH),
                }
            })
            .to_vec()
    };
    let mut plain = VerticalOwnership::from_ribbons(vec![line(594)]);
    let trial = VerticalOwnership::from_ribbons(vec![line(604)]);
    plain.adopt_divider((trial.ribbons, false), WIDTH, HEIGHT);
    let mask = plain.mask(WIDTH, HEIGHT);
    for y in 0..HEIGHT {
        let x = 596 + y / 40;
        assert!(mask.get(x, y) && mask.get(x + 10, y));
        assert!(!mask.get(x + 5, y));
    }
}

#[test]
fn divider_excess_fragments_leave_ordinary_tracks_alone() {
    let d = Divider {
        divider_rows: (0..HEIGHT)
            .map(|y| (y, (y % 10 != 0).then_some((594, 606))))
            .collect(),
        ..Divider::default()
    };
    let pieces = d.beside_cut(600, &BinaryImage::new(WIDTH, HEIGHT), DPI, None);
    assert!(
        pieces.0.is_empty(),
        "{} pieces after budget exhaustion",
        pieces.0.len()
    );
}

#[test]
fn divider_final_rows_are_the_only_cut_authority() {
    let mut sheet = Sheet::new().text_blocks();
    sheet.fill(596, 0, 8, HEIGHT, 0);
    sheet.fill(589, 400, 6, 11, 0);
    sheet.fill(604, 405, 2, 1, 0);
    let d = sheet.ownership(&[600.]).0.divider;
    assert!(d.clear.contains(&(600, 300)));
    assert_eq!(d.divider_rows[405].1, None);
    for (x, y) in d.clear {
        assert!(
            d.divider_rows[y].1.is_some_and(|(l, r)| l <= x && x < r),
            "{x},{y}"
        );
    }
}

#[test]
fn slanted_divider_cannot_round_outward_onto_unchecked_color() {
    let ink = local_ink(&Sheet::new().image, DPI);
    let (w, h) = (4 * WIDTH, 4 * HEIGHT);
    let mut erased = Vec::new();
    for mirror in [false, true] {
        let mut divider = Divider {
            tilt: if mirror { -10. } else { 10. },
            divider_rows: (0..HEIGHT)
                .map(|y| {
                    let a = 600 + y.div_ceil(100);
                    let b = 606 + (y + 11) / 100;
                    (
                        y,
                        Some(if mirror {
                            (WIDTH - b, WIDTH - a)
                        } else {
                            (a, b)
                        }),
                    )
                })
                .collect(),
            ..Default::default()
        };
        // Row 88 ends at 606. Interpolation at its last native row reaches
        // one column past the checked edge, still inside the dark run.
        let stem = if mirror { w - 2425 } else { 2424 };
        divider.check_source(&ink, w, h, |x, y| {
            let x = if mirror { w - 1 - x } else { x };
            let left = 2398 + 4 * (y / 400);
            if x == 2424 && (352..356).contains(&y) {
                [42, 0, 0]
            } else if (left..left + 32).contains(&x) {
                [0; 3]
            } else {
                [255; 3]
            }
        });
        let reaches_stem = |knots: &Vec<Knot>| {
            ribbon_columns_at(knots, 355, w, h).is_some_and(|(a, b)| (a..b).contains(&stem))
        };
        assert!(fit_divider(
            &divider,
            WIDTH,
            &Scale {
                px_per_mm: DPI / 25.4
            }
        )
        .iter()
        .any(reaches_stem));
        let (pieces, _) = divider.beside_cut(600, &ink.ink, DPI, None);
        if pieces.iter().any(reaches_stem) {
            erased.push(stem);
        }
    }
    assert!(erased.is_empty(), "erased colored stems at {erased:?}");
}

/// An open book on a scanner bed: the outline of its leaves runs into a wide
/// binding bar, which steps aside below the leaves and, with `head`, above.
fn book_on_a_bar(head: bool) -> Sheet {
    let mut sheet = Sheet::new().text_blocks();
    sheet.fill(592, 50, 14, 700, 0);
    sheet.fill(606, 750, 26, 50, 0);
    if head {
        sheet.fill(590, 0, 26, 50, 0);
    }
    for y in [48, 748] {
        sheet.fill(60, y, 1080, 2, 0);
    }
    for x in [60, 1138] {
        sheet.fill(x, 48, 2, 702, 0);
    }
    sheet
}

#[test]
fn a_bar_under_the_book_and_the_edge_of_its_leaves_go_even_as_one_outline() {
    let (ownership, mask) = book_on_a_bar(true).ownership(&[600.0]);
    let cut = ownership.cutter_support_mask(WIDTH, HEIGHT);
    for y in 0..HEIGHT {
        let bar = match y {
            0..50 => 592..614,
            50..750 => 594..604,
            _ => 608..630,
        };
        assert!(bar.clone().all(|x| cut.get(x, y)), "row {y} blocks the cut");
        // Beside the edges of the leaves the removal may leave a stub.
        if y.abs_diff(49) > 8 && y.abs_diff(749) > 8 {
            assert!(bar.clone().all(|x| mask.get(x, y)), "row {y} keeps the bar");
        }
    }
    for (x, y) in [(300, 48), (900, 748), (60, 400), (1138, 400)] {
        assert!(mask.get(x, y), "the edge of the leaves stays");
    }
    assert!(!covers_any(&mask, 100, 80, 391, 620) && !covers_any(&mask, 700, 80, 391, 620));

    // A divided printed frame does not leave the sheet at both ends.
    let (ownership, mask) = book_on_a_bar(false).ownership(&[600.0]);
    assert!(!covers_any(&mask, 592, 60, 14, 680));
    assert!(!covers_any(
        &ownership.cutter_support_mask(WIDTH, HEIGHT),
        592,
        60,
        14,
        680
    ));
}

#[test]
fn a_bar_whose_slit_passes_for_a_divider_goes_in_its_whole_width() {
    let mut sheet = Sheet::new().text_blocks();
    let bar = |y: usize| {
        let (left, width) = if (50..750).contains(&y) {
            (597, 8)
        } else {
            (588, 26)
        };
        left + y / 40..left + y / 40 + width
    };
    for y in 0..HEIGHT {
        sheet.fill(bar(y).start, y, bar(y).len(), 1, 0);
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    for y in (0..HEIGHT).filter(|y| y.abs_diff(50) > 8 && y.abs_diff(750) > 8) {
        assert!(bar(y).all(|x| mask.get(x, y)), "row {y} keeps the bar");
    }
    assert!(!covers_any(&mask, 100, 80, 391, 620) && !covers_any(&mask, 700, 80, 391, 620));
}

#[test]
fn a_frame_printed_across_a_bar_of_one_width_is_not_the_edge_of_the_leaves() {
    let mut sheet = book_on_a_bar(true);
    sheet.fill(588, 0, 30, 48, 255);
    sheet.fill(604, 750, 30, 50, 255);
    sheet.fill(592, 0, 14, HEIGHT, 0);
    let (_, mask) = sheet.ownership(&[600.0]);
    for (x, y) in [(300, 48), (900, 748), (60, 400), (1138, 400)] {
        assert!(!mask.get(x, y), "the frame at {x}, {y} was taken");
    }
}

#[test]
fn an_outer_strip_that_leans_out_of_its_corridor_is_owned_to_its_end() {
    let mut sheet = Sheet::new().text_blocks();
    let left = |y: usize| 30 + y * 22 / HEIGHT;
    for y in 0..HEIGHT {
        sheet.fill(left(y), y, 14, 1, 120);
    }
    let (_, mask) = sheet.ownership(&[600.0]);
    for y in (10..HEIGHT - 10).step_by(20) {
        assert!((left(y)..left(y) + 14).all(|x| mask.get(x, y)), "row {y}");
    }
    assert!(!covers_any(&mask, 100, 80, 391, 620));
}
