use super::*;

#[test]
fn a_fore_edge_rail_reports_the_column_its_inner_edge_reaches() {
    let mut page = BinaryImage::new(800, 1000);
    let mut fill = |x: Range<usize>, y: Range<usize>| {
        for row in y {
            for column in x.clone() {
                page.set(column, row, true);
            }
        }
    };
    // Lines of glyphs, and a fore-edge strip a few pixels inside the
    // right edge of the raster.
    for line in 0..20 {
        for glyph in 0..30 {
            fill(
                100 + glyph * 20..112 + glyph * 20,
                100 + line * 40..116 + line * 40,
            );
        }
    }
    fill(785..790, 100..900);

    let (rails, reach) = side_edge_rails(&page, None);

    assert_eq!(reach, [None, Some(785)]);
    assert!(rails.get(787, 500), "the strip is not a rail");
    assert!(!rails.get(105, 105), "a glyph became a rail");
}

/// Builds a continuous-tone synthetic leaf (`w x h`) with an outer pure-white
/// scanner surround (`sur_l, sur_t, sur_r, sur_b`) and warm textured paper
/// inside, plus a folio/running-head/horizontal-rule block well inside.
fn continuous_tone_leaf(w: usize, h: usize, sur: [usize; 4], paper: u8) -> GrayImage {
    let mut img = GrayImage::new(w, h, 255);
    for y in sur[1]..h.saturating_sub(sur[3]) {
        for x in sur[0]..w.saturating_sub(sur[2]) {
            // Continuous-tone paper variation + subtle grain so midtone
            // statistics match real scans.
            let grain = ((x.wrapping_mul(17) ^ y.wrapping_mul(31)) % 14) as u8;
            let value = paper.saturating_sub(grain);
            img.set(x, y, value);
        }
    }
    // Authored folio, running head, and header rule.
    for y in 95..112 {
        for x in 120..132 {
            img.set(x, y, 22);
        }
    }
    for word in 0..5 {
        let x0 = 260 + word * 44;
        for y in 94..108 {
            for x in x0..x0 + 28 {
                img.set(x, y, 24);
            }
        }
    }
    for y in 122..124 {
        for x in 120..w.saturating_sub(80) {
            img.set(x, y, 26);
        }
    }
    // Body text lines so interior paper has normal print contrast.
    for line in 0..16 {
        let y0 = 170 + line * 48;
        if y0 + 12 >= h.saturating_sub(sur[3] + 40) {
            break;
        }
        for glyph in 0..24 {
            let x0 = 120 + glyph * 24;
            if x0 + 14 >= w.saturating_sub(sur[2] + 40) {
                break;
            }
            for y in y0..y0 + 12 {
                for x in x0..x0 + 12 {
                    img.set(x, y, 28);
                }
            }
        }
    }
    img
}

#[test]
fn inset_tapered_l_wedge_is_detected_while_authored_header_survives() {
    let mut leaf = continuous_tone_leaf(860, 1200, [14, 12, 12, 12], 246);
    // Tapered L-shaped scanner bar along left and top physical sheet edges.
    for y in 12..1188 {
        let x0 = 14 + (y / 300);
        for x in x0..x0 + 6 {
            leaf.set(x, y, 24);
        }
        leaf.set(x0 + 6, y, 180);
        leaf.set(x0 + 7, y, 212);
    }
    for x in 14..380 {
        let thick = 6usize.saturating_sub(x / 100).max(3);
        for y in 12..12 + thick {
            leaf.set(x, y, 20);
        }
        leaf.set(x, 12 + thick, 185);
        leaf.set(x, 12 + thick + 1, 215);
    }

    let verdict = detect_acquisition_edge_bars(
        &leaf,
        150.0,
        allowed_acquisition_sides(PageHalf::Left),
        None,
    );

    // Both arms and the L-corner junction are flagged.
    assert!(
        verdict.mask.get(16, 14),
        "L-corner junction must be detected"
    );
    assert!(
        verdict.mask.get(17, 600),
        "left vertical bar must be detected"
    );
    assert!(
        verdict.mask.get(220, 14),
        "top horizontal bar must be detected"
    );
    // Detached authored folio, running head, and header rule are untouched.
    assert!(!verdict.mask.get(124, 102), "folio must never be flagged");
    assert!(
        !verdict.mask.get(270, 100),
        "running head must never be flagged"
    );
    assert!(
        !verdict.mask.get(300, 123),
        "header rule must never be flagged"
    );
}

#[test]
fn slanted_partial_head_bar_is_detected_on_right_leaf() {
    let mut leaf = continuous_tone_leaf(820, 1200, [0, 12, 12, 12], 248);
    // Slanted top-right head bar tapering into the right physical corner.
    for x in 320..808 {
        let thick = 3 + ((x - 320) * 6) / 488;
        for y in 12..12 + thick {
            leaf.set(x, y, 18);
        }
        leaf.set(x, 12 + thick, 195);
    }

    let verdict = detect_acquisition_edge_bars(
        &leaf,
        150.0,
        allowed_acquisition_sides(PageHalf::Right),
        None,
    );

    assert!(
        verdict.mask.get(600, 14),
        "slanted head bar must be detected"
    );
    assert!(!verdict.mask.get(124, 102), "folio must remain intact");
    assert!(
        !verdict.mask.get(300, 123),
        "header rule must remain intact"
    );
}

#[test]
fn binary_edge_frame_and_authored_box_tab_and_pale_shadow_are_not_detected() {
    // 1. Binary edge-frame scan (06-arabic-edge-frame archetype): flush 0/255.
    let mut binary_frame = GrayImage::new(800, 1100, 255);
    for y in 0..14 {
        for x in 0..700 {
            binary_frame.set(x, y, 0);
        }
    }
    for y in 0..1100 {
        for x in 0..14 {
            binary_frame.set(x, y, 0);
        }
    }
    assert!(
        detect_acquisition_edge_bars(&binary_frame, 150.0, [true; 4], None).is_empty(),
        "binary flush edge frame must remain untouched"
    );

    // 2. Authored marginal tab box turning 90 deg inward (r09 archetype).
    let mut tab_page = continuous_tone_leaf(800, 1100, [0, 0, 24, 0], 254);
    for y in 80..380 {
        for x in 770..774 {
            tab_page.set(x, y, 25);
        }
    }
    for x in 720..774 {
        for y in 80..84 {
            tab_page.set(x, y, 25);
        }
        for y in 376..380 {
            tab_page.set(x, y, 25);
        }
    }
    assert!(
        detect_acquisition_edge_bars(&tab_page, 150.0, [true; 4], None).is_empty(),
        "authored inward-turning marginal tab box must remain untouched"
    );

    // 3. Pale gray sheet-edge shading (r12 archetype, luminance ~155).
    let mut pale_shadow = continuous_tone_leaf(800, 1100, [0, 12, 12, 12], 248);
    for x in 10..788 {
        for y in 12..22 {
            pale_shadow.set(x, y, 155);
        }
    }
    assert!(
        detect_acquisition_edge_bars(&pale_shadow, 150.0, [true; 4], None).is_empty(),
        "pale gray shadow must not trigger dark scanner-bar removal"
    );

    // 4. Manual protection strictly preserves user-protected region.
    let mut with_bar = continuous_tone_leaf(820, 1200, [0, 12, 12, 12], 248);
    for x in 320..808 {
        for y in 12..18 {
            with_bar.set(x, y, 18);
        }
        with_bar.set(x, 18, 195);
    }
    let mut manual_protected = BinaryImage::new(820, 1200);
    for x in 500..700 {
        for y in 0..40 {
            manual_protected.set(x, y, true);
        }
    }
    let verdict = detect_acquisition_edge_bars(
        &with_bar,
        150.0,
        allowed_acquisition_sides(PageHalf::Right),
        Some(&manual_protected),
    );
    assert!(
        !verdict.mask.get(600, 14),
        "manually protected region must stay out of acquisition-bar verdict"
    );
    assert!(
        verdict.mask.get(400, 14),
        "unprotected bar segment outside manual zone is still detected"
    );
}

#[test]
fn detached_printed_rule_and_corner_inset_box_stay_intact() {
    // 1. Detached 3 px black printed rule sitting 3 px inside 230-tone
    // paper behind a 12 px white surround (columns 24..776 on an 800 px
    // leaf at 150 DPI). Must NOT inherit the sheet's outer surround step.
    let mut rule_page = continuous_tone_leaf(800, 1100, [12, 12, 12, 12], 230);
    for y in 15..18 {
        for x in 24..776 {
            rule_page.set(x, y, 0);
        }
    }
    assert!(
        detect_acquisition_edge_bars(&rule_page, 150.0, [true; 4], None).is_empty(),
        "detached printed rule inside toned paper must not be removed as a scanner bar"
    );

    // 2. Authored border box inset past the physical sheet corner (x=24
    // when left surround is 12 px) turning inward at both ends.
    let mut box_page = continuous_tone_leaf(800, 1100, [12, 12, 12, 12], 235);
    for y in 12..16 {
        for x in 24..776 {
            box_page.set(x, y, 10);
        }
    }
    for y in 16..80 {
        for x in 24..28 {
            box_page.set(x, y, 10);
        }
        for x in 772..776 {
            box_page.set(x, y, 10);
        }
    }
    assert!(
        detect_acquisition_edge_bars(&box_page, 150.0, [true; 4], None).is_empty(),
        "inward-turning authored border box inset from sheet corner must remain intact"
    );

    // 3. Flush black authored frame on toned paper with only a 1 px
    // antialiasing ramp at `b + 1` must remain intact, while a genuine
    // flush continuous-tone scanner bar with multi-pixel shadow penumbra
    // is detected.
    let mut flush_frame = continuous_tone_leaf(800, 1100, [0, 0, 0, 0], 230);
    for x in 0..800 {
        for y in 0..4 {
            flush_frame.set(x, y, 0);
        }
        flush_frame.set(x, 4, 210);
    }
    for y in 0..1100 {
        for x in 0..4 {
            flush_frame.set(x, y, 0);
        }
        for x in 796..800 {
            flush_frame.set(x, y, 0);
        }
    }
    assert!(
        detect_acquisition_edge_bars(&flush_frame, 150.0, [true; 4], None).is_empty(),
        "flush authored frame with 1 px antialiasing ramp on toned paper must remain intact"
    );

    let mut flush_bed = continuous_tone_leaf(800, 1100, [0, 0, 0, 0], 235);
    for x in 0..760 {
        for y in 0..8 {
            flush_bed.set(x, y, 18);
        }
        flush_bed.set(x, 8, 130);
        flush_bed.set(x, 9, 175);
        flush_bed.set(x, 10, 200);
        flush_bed.set(x, 11, 215);
        flush_bed.set(x, 12, 221);
    }
    let flush_verdict = detect_acquisition_edge_bars(&flush_bed, 150.0, [true; 4], None);
    assert!(
        flush_verdict.mask.get(400, 4),
        "genuine flush continuous-tone scanner bed with multi-pixel penumbra must be detected"
    );

    // 4. A separate deeper stroke inside a short break in an accepted top
    // bar must not be marked by the mask writer.
    let mut gapped_bar = continuous_tone_leaf(800, 1100, [12, 12, 12, 12], 244);
    for x in 12..620 {
        if (300..308).contains(&x) {
            // Separate stroke at depth 24..27 inside the break.
            for y in 24..27 {
                gapped_bar.set(x, y, 15);
            }
            continue;
        }
        for y in 12..18 {
            gapped_bar.set(x, y, 16);
        }
        gapped_bar.set(x, 18, 190);
    }
    let gapped_verdict = detect_acquisition_edge_bars(&gapped_bar, 150.0, [true; 4], None);
    assert!(
        gapped_verdict.mask.get(200, 14),
        "accepted bar span must be detected"
    );
    assert!(
        !gapped_verdict.mask.get(304, 25),
        "separate deeper stroke inside a bar break must not be marked"
    );
}

#[test]
fn drop_acquisition_owned_components_keeps_light_plate_touching_halo() {
    let mut raw = GrayImage::new(200, 200, 240);
    // Dark scanner bar on top-left so Otsu threshold sits below the light plate.
    for y in 0..20 {
        for x in 0..160 {
            raw.set(x, y, 20);
        }
    }
    // Flat light continuous-tone plate touching the bar halo at y=18..20.
    let mut mask = BinaryImage::new(200, 200);
    for y in 18..120 {
        for x in 30..150 {
            raw.set(x, y, 210);
            mask.set(x, y, true);
        }
    }
    let mut acq_dilated = BinaryImage::new(200, 200);
    for y in 0..22 {
        for x in 0..160 {
            acq_dilated.set(x, y, true);
        }
    }
    let retained = drop_acquisition_owned_components(&mask, &raw, &acq_dilated);
    assert!(
        retained.get(80, 60),
        "light plate with zero below-Otsu dark pixels touching the halo must be retained"
    );
}

#[test]
fn inset_sheet_rail_follows_faint_lower_tail_while_sparing_nearby_authored_mark() {
    let mut page = continuous_tone_leaf(800, 1100, [14, 14, 14, 14], 242);
    // Strong upper fore-edge rail at x=14..18 running y=14..700.
    for y in 14..700 {
        for x in 14..18 {
            page.set(x, y, 22);
        }
        page.set(18, y, 175);
    }
    // Faint lower continuation along the same fore-edge trajectory (above core_cut
    // so it misses the primary run, yet darker than paper by ~28 gray levels).
    for y in 706..960 {
        for x in 15..18 {
            page.set(x, y, 212);
        }
    }
    // Separate authored mark deeper inside the page margin at x=65..74.
    for y in 740..790 {
        for x in 65..74 {
            page.set(x, y, 30);
        }
    }

    let verdict = detect_acquisition_edge_bars(&page, 150.0, [true; 4], None);
    assert!(
        verdict.mask.get(16, 300),
        "primary inset fore-edge rail must be detected"
    );
    assert!(
        verdict.mask.get(16, 840),
        "faint lower continuation along the accepted fore-edge trajectory must be detected"
    );
    assert!(
        !verdict.mask.get(69, 760),
        "unrelated inward authored mark must not be absorbed by tail continuation"
    );
}

#[test]
fn inset_sheet_rail_tail_continuation_spares_detached_dark_mark_along_same_column() {
    let mut page = continuous_tone_leaf(800, 1100, [14, 14, 14, 14], 242);
    // Strong upper fore-edge rail at x=14..18 running y=14..700.
    for y in 14..700 {
        for x in 14..18 {
            page.set(x, y, 22);
        }
        page.set(18, y, 175);
    }
    // Faint lower continuation running y=706..960.
    for y in 706..960 {
        for x in 15..18 {
            page.set(x, y, 212);
        }
    }
    // Detached dark margin digit/mark 10 rows below the faint tail along the
    // exact same column (x=16..18, y=970..1000).
    for y in 970..1000 {
        for x in 16..18 {
            page.set(x, y, 20);
        }
    }

    let verdict = detect_acquisition_edge_bars(&page, 150.0, [true; 4], None);
    assert!(
        verdict.mask.get(16, 840),
        "faint lower continuation must still be detected"
    );
    assert!(
        !verdict.mask.get(17, 985),
        "detached dark mark below a gap must not be erased by faint-tail tracking"
    );
}

#[test]
fn bottom_right_tapered_edge_bar_is_detected_as_horizontal_rail() {
    let mut page = BinaryImage::new(1069, 1423);
    // Body text ending well above the bottom edge.
    for line in 0..24 {
        for glyph in 0..28 {
            for y in 160 + line * 45..174 + line * 45 {
                for x in 175 + glyph * 25..187 + glyph * 25 {
                    page.set(x, y, true);
                }
            }
        }
    }
    // Fragmented thin scanner-edge wedge touching the bottom-right raster edge.
    for y in 1421..1423 {
        for x in 707..=908 {
            page.set(x, y, true);
        }
    }
    for x in 922..=941 {
        page.set(x, 1420, true);
    }
    for y in 1418..1423 {
        for x in 938..1069 {
            page.set(x, y, true);
        }
    }

    let (rails, reach) = horizontal_edge_rails(&page);

    assert_eq!(reach, [None, Some(1418)]);
    assert!(
        rails.get(800, 1422),
        "left segment of bottom edge bar must be flagged"
    );
    assert!(
        rails.get(930, 1420),
        "bridged dash segment of bottom edge bar must be flagged"
    );
    assert!(
        rails.get(1000, 1420),
        "right wedge segment of bottom edge bar must be flagged"
    );
    assert!(
        !rails.get(200, 165),
        "body text glyphs must never be flagged as horizontal edge rails"
    );
}

#[test]
fn horizontal_edge_rails_spares_inset_rules_and_edge_frames_with_legs() {
    let mut page = BinaryImage::new(800, 1100);
    // Inset top rule (not touching raster edge).
    for y in 24..27 {
        for x in 60..740 {
            page.set(x, y, true);
        }
    }
    // Flush bottom rule with detached vertical frame legs immediately above it.
    for y in 1097..1100 {
        for x in 80..720 {
            page.set(x, y, true);
        }
    }
    for y in 1040..1095 {
        for x in 80..84 {
            page.set(x, y, true);
        }
        for x in 716..720 {
            page.set(x, y, true);
        }
    }

    let (rails, reach) = horizontal_edge_rails(&page);

    assert_eq!(reach, [None, None]);
    assert!(
        !rails.get(400, 25),
        "inset horizontal rule must remain untouched"
    );
    assert!(
        !rails.get(400, 1098),
        "flush frame rule backed by perpendicular legs must remain untouched"
    );
}

#[test]
fn padded_bilevel_bottom_platen_bar_with_l_corner_and_antialiased_thin_bar_is_detected() {
    let (w, h) = (1754usize, 1248usize);
    let mut page = GrayImage::new(w, h, 255);
    // Shifted left physical edge at x = 70, right edge at x = 1747, bottom
    // padding of 8 px (y = 1240..1248).
    for y in 1234..1240 {
        for x in 70..1748 {
            page.set(x, y, 0);
        }
    }
    // 6-px-thick vertical outer edge legs meeting the bar at both corners.
    for y in 650..1240 {
        for x in 70..76 {
            page.set(x, y, 0);
        }
        for x in 1742..1748 {
            page.set(x, y, 0);
        }
    }
    // Printed text interior well above the bar.
    for row in 0..16 {
        let y0 = 120 + row * 48;
        for col in 0..24 {
            let x0 = 220 + col * 24;
            for y in y0..y0 + 12 {
                for x in x0..x0 + 14 {
                    page.set(x, y, 0);
                }
            }
        }
    }

    let verdict = detect_acquisition_edge_bars(&page, 150.0, [true; 4], None);
    assert!(
        verdict.mask.get(900, 1236),
        "padded bilevel bottom platen bar must be detected"
    );
    assert!(
        verdict.mask.get(72, 1236) && verdict.mask.get(1745, 1236),
        "L-corner pixels of the bottom bar must be closed within bar depth"
    );
    assert!(
        !verdict.mask.get(72, 900) && !verdict.mask.get(1745, 900),
        "horizontal bar detector must not climb vertical legs"
    );
    assert!(
        !verdict.mask.get(225, 125),
        "interior printed text must never be owned"
    );

    // A 1-px downscaled antialiased bar (gray = 160) on white paper (255)
    // must also be caught.
    let mut thin_page = GrayImage::new(w, h, 255);
    for x in 116..1748 {
        thin_page.set(x, 1239, 160);
    }
    for y in 120..160 {
        for x in 240..600 {
            thin_page.set(x, y, 0);
        }
    }
    let thin_verdict = detect_acquisition_edge_bars(&thin_page, 150.0, [true; 4], None);
    assert!(
        thin_verdict.mask.get(900, 1239),
        "antialiased 1-px downscaled bottom platen bar must be detected"
    );
    assert!(!thin_verdict.mask.get(300, 140));
}

#[test]
fn padded_bilevel_horizontal_bars_spares_closed_frames_flush_frames_and_inset_rules() {
    let (w, h) = (1000usize, 1200usize);

    // 1. 4-sided closed inset authored frame with white padding on all sides.
    let mut four_sided = BinaryImage::new(w, h);
    for x in 10..w - 10 {
        for d in 0..4 {
            four_sided.set(x, 10 + d, true);
            four_sided.set(x, h - 14 + d, true);
        }
    }
    for y in 10..h - 10 {
        for d in 0..4 {
            four_sided.set(10 + d, y, true);
            four_sided.set(w - 14 + d, y, true);
        }
    }
    assert_eq!(
        padded_bilevel_horizontal_bars_from_binary(&four_sided, 150.0, [true; 4]).count_black(),
        0,
        "4-sided closed inset authored frame must stay untouched"
    );

    // 2. Symmetric 3-sided inset authored border frame.
    let mut three_sided = BinaryImage::new(w, h);
    for x in 12..w - 12 {
        for y in h - 14..h - 10 {
            three_sided.set(x, y, true);
        }
    }
    for y in 200..h - 10 {
        for d in 0..4 {
            three_sided.set(12 + d, y, true);
            three_sided.set(w - 16 + d, y, true);
        }
    }
    assert_eq!(
        padded_bilevel_horizontal_bars_from_binary(&three_sided, 150.0, [true; 4]).count_black(),
        0,
        "symmetric 3-sided inset authored border must stay untouched"
    );

    // 3. Flush binary frame (sur_depth == 0, like 06-arabic-edge-frame).
    let mut flush = BinaryImage::new(w, h);
    for x in 0..w {
        for y in h - 6..h {
            flush.set(x, y, true);
        }
    }
    assert_eq!(
        padded_bilevel_horizontal_bars_from_binary(&flush, 150.0, [true; 4]).count_black(),
        0,
        "flush binary edge frame without white padding must stay untouched"
    );

    // 4. Centered inset rule reaching neither physical side edge.
    let mut centered = BinaryImage::new(w, h);
    for x in 180..820 {
        for y in h - 14..h - 10 {
            centered.set(x, y, true);
        }
    }
    assert_eq!(
        padded_bilevel_horizontal_bars_from_binary(&centered, 150.0, [true; 4]).count_black(),
        0,
        "centered inset horizontal rule must stay untouched"
    );

    // 5. Text-adjacent bottom rule (fails inward white-margin clearance).
    let mut text_adjacent = BinaryImage::new(w, h);
    for x in 10..w - 10 {
        for y in h - 14..h - 10 {
            text_adjacent.set(x, y, true);
        }
    }
    for col in (60..w - 60).step_by(14) {
        for y in h - 22..h - 16 {
            for x in col..col + 8 {
                text_adjacent.set(x, y, true);
            }
        }
    }
    assert_eq!(
        padded_bilevel_horizontal_bars_from_binary(&text_adjacent, 150.0, [true; 4]).count_black(),
        0,
        "horizontal rule immediately beneath text must stay untouched"
    );
}
