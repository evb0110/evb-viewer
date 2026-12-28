use super::*;

#[test]
fn hand_cut_keeps_only_sheet_evidence() {
    let mut input = json!({
        "pageOverride":{"rotationDegrees":0, "manualSplit":{"xNormalized":0.55,"rotationDegrees":0}},
        "automaticSplit":{"xNormalized":0.5,"rotationDegrees":0},
        "automaticContentBoxes":{"left":{}},
        "sourceCleanupGeometry":{"rotationDegrees":0, "verticalOwnership":[{"knots":"measured"}],
            "leafBoundaries":{"leftEndXNormalized":0.49,"rightStartXNormalized":0.51}}
    });
    let opts = effective(&input);
    assert_eq!(
        opts["sourceCleanupGeometry"]["verticalOwnership"],
        input["sourceCleanupGeometry"]["verticalOwnership"]
    );
    assert!(opts["sourceCleanupGeometry"]["leafBoundaries"].is_null());
    assert!(opts["automaticSplit"].is_null() && opts["automaticContentBoxes"].is_null());
    input["sourceCleanupGeometry"]["rotationDegrees"] = json!(90);
    assert!(effective(&input)["sourceCleanupGeometry"].is_null());
    input["sourceCleanupGeometry"]["rotationDegrees"] = json!(0);
    input["pageOverride"]["manualContentBoxes"] = json!({"left":{}});
    assert!(effective(&input)["sourceCleanupGeometry"].is_null());
}

#[test]
fn solid_binding() {
    family(0);
}
#[test]
fn broken_binding() {
    family(1);
}
#[test]
fn speckled_binding() {
    family(2);
}

// Twenty-four sheets, each measured once and then rendered automatically and
// at the fold and 1%, 3% and 5% of the sheet width to either side.
fn family(kind: usize) {
    use evb_scan_cleanup::{
        engine::render::{analyze_page, clean_page},
        io::raster::decode_gray_bytes,
        CleanupOptions,
    };
    let mut faults = Vec::new();
    let mut cases = 0;
    for dpi in [100usize, 150] {
        let (w, h) = (10 * dpi, 7 * dpi);
        for tilt in [-1isize, 1] {
            for sparse in [true, false] {
                let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
                ppm.resize(ppm.len() + 3 * w * h, 248);
                let mut image = decode_gray_bytes(&ppm, 2_000_000, 2000).unwrap();
                let fold = w * (48 + 2 * kind) / 100;
                for y in 0..h {
                    let x = fold
                        .checked_add_signed(tilt * (y as isize - h as isize / 2) / 100)
                        .unwrap();
                    let period = dpi / 4;
                    if kind == 0 || y % period < period * 3 / 4 {
                        for dx in 0..(dpi / 65 + kind) {
                            image.set(x + dx, y, 20 + kind as u8 * 25);
                        }
                    }
                    if kind == 2 && y % 11 < 3 {
                        image.set(x + 5 + y % 3, y, 45);
                    }
                }
                let mut marks = Vec::new();
                for side in [1, 6] {
                    let rows = if sparse && side == 6 { 3 } else { 24 };
                    for row in 0..rows {
                        for col in 0..30 {
                            let x = side * dpi + col * dpi / 10;
                            let y = dpi + row * dpi / 5;
                            for a in x..x + dpi / 20 {
                                for b in y..y + dpi / 10 {
                                    image.set(a, b, 0);
                                }
                            }
                            marks.push((x + dpi / 40, y + dpi / 20));
                        }
                    }
                }
                let mut stamp = Vec::new();
                // Handwritten margin ticks and a ring stamp close to the outermost cuts.
                if !sparse {
                    for letter in 0..4 {
                        for y in 0..dpi / 10 {
                            let x = fold - 9 * dpi / 10 + letter * dpi / 12 + y / 3;
                            for dx in 0..3 {
                                image.set(x + dx, 3 * dpi + y, 0);
                            }
                            marks.push((x + 1, 3 * dpi + y));
                        }
                    }
                    // Small printed folio “12” above the stamp, next to the cut.
                    let unit = dpi / 50;
                    for (y, row) in ["0100111", "1100001", "0100111", "0100100", "1110111"]
                        .iter()
                        .enumerate()
                    {
                        for (x, _) in row.bytes().enumerate().filter(|&(_, b)| b == b'1') {
                            let a = fold + 3 * dpi / 5 + x * unit;
                            let b = 2 * dpi + y * unit;
                            for dx in 0..unit {
                                for dy in 0..unit {
                                    image.set(a + dx, b + dy, 0);
                                }
                            }
                            marks.push((a + unit / 2, b + unit / 2));
                        }
                    }
                    let radius = dpi / 6;
                    for dx in 0..=2 * radius {
                        for dy in 0..=2 * radius {
                            let d = dx.abs_diff(radius).pow(2) + dy.abs_diff(radius).pow(2);
                            if ((radius - 3).pow(2)..=radius.pow(2)).contains(&d) {
                                let pt = (fold + 3 * dpi / 5 + dx, 4 * dpi + dy);
                                image.set(pt.0, pt.1, 0);
                                if d >= (radius - 2).pow(2) && d <= (radius - 1).pow(2) {
                                    stamp.push(pt);
                                }
                            }
                        }
                    }
                }
                let mut input = json!({
                  "dpi":dpi,
                  "options":{"layoutMode":"auto","outputMode":"bw","crop":true,"matchPageSize":false},
                  "pageOverride":{"rotationDegrees":0,"manualSkewDegrees":0.0}
                });
                let options =
                    |i: &V| serde_json::from_value::<CleanupOptions>(effective(i)).unwrap();
                let plan = analyze_page(&image, &options(&input)).unwrap();
                let Some(x) = plan.cutter_x else {
                    panic!("no auto cut {dpi} {kind} {sparse}");
                };
                input["observedLayout"] = json!("two-page-spread");
                input["automaticSplit"] = json!({"xNormalized":x/w as f64,"rotationDegrees":0});
                input["sourceCleanupGeometry"] = json!(plan.source_cleanup_geometry);
                let mut sizes = vec![];
                let mut auto_stamp = Vec::new();
                for shift in [
                    None,
                    Some(0),
                    Some(-1),
                    Some(1),
                    Some(-3),
                    Some(3),
                    Some(-5),
                    Some(5),
                ] {
                    if let Some(offset) = shift {
                        let cut = fold as f64 / w as f64 + f64::from(offset) / 100.;
                        input["pageOverride"]["manualSplit"] =
                            json!({"xNormalized":cut,"rotationDegrees":0});
                    }
                    let opts = options(&input);
                    let page = clean_page(&image, &opts, 0).unwrap();
                    cases += 1;
                    assert_eq!(page.outputs.len(), 2);
                    if let Some(offset) = shift {
                        assert!(
                            (page.cutter_x.unwrap()
                                - fold as f64
                                - w as f64 * f64::from(offset) / 100.)
                                .abs()
                                <= 1.
                        );
                    } else {
                        sizes = page
                            .outputs
                            .iter()
                            .map(|o| (o.image.width(), o.image.height()))
                            .collect();
                    }
                    let mut lost = 0;
                    let mut dirt = 0;
                    let mut stamp_ink = Vec::new();

                    let mut seen = 0;
                    for out in &page.outputs {
                        let m = &out.metadata;
                        let r = m.source_region;
                        let c = m.crop_rect;
                        let raster = &out.image;
                        for (i, &(x, y)) in marks.iter().chain(&stamp).enumerate() {
                            if (x as f64) < r.x || (x as f64) >= r.right() {
                                continue;
                            }
                            seen += 1;
                            let u = (x as f64 + 0.5 - r.x - c.x) * raster.width() as f64 / c.width;
                            let v = (y as f64 + 0.5 - c.y) * raster.height() as f64 / c.height;
                            let missing = u < 0.
                                || v < 0.
                                || u >= raster.width() as f64
                                || v >= raster.height() as f64
                                || raster.get(u as usize, v as usize) > 128;
                            if i >= marks.len() {
                                stamp_ink.push(!missing);
                            } else if missing {
                                lost += 1;
                            }
                        }
                        for u in 0..raster.width() {
                            let sx = r.x + c.x + (u as f64 + 0.5) * c.width / raster.width() as f64;
                            if (sx - fold as f64).abs() < dpi as f64 / 3. {
                                // Only the detached flecks may remain. Reject ink
                                // anywhere on the measured stroke, including its gaps.
                                for v in (0..raster.height()).filter(|&v| raster.get(u, v) < 128) {
                                    let y = (c.y
                                        + (v as f64 + 0.5) * c.height / raster.height() as f64)
                                        as isize;
                                    let axis = fold as isize + tilt * (y - h as isize / 2) / 100;
                                    assert!(
                                        kind == 2 && (4..=8).contains(&(sx as isize - axis)),
                                        "unexpected gutter ink at {sx}, {y}"
                                    );
                                    dirt += 1;
                                }
                            }
                        }
                    }
                    assert_eq!(seen, marks.len() + stamp.len());

                    if !stamp.is_empty() && stamp_ink.contains(&false) {
                        eprintln!("STAMP {dpi} {tilt} {kind} {shift:?}");
                    }
                    if shift.is_none() {
                        auto_stamp = stamp_ink.clone();
                    }
                    // Compare the stamp with automatic output so this test isolates
                    // damage caused by moving the divider from B&W despeckling.
                    assert!(stamp_ink
                        .iter()
                        .zip(&auto_stamp)
                        .all(|(hand, auto)| !*auto || *hand));
                    let changed = page
                        .outputs
                        .iter()
                        .map(|o| (o.image.width(), o.image.height()))
                        .ne(sizes.iter().copied());
                    if kind == 2 && (changed || dirt > 0) {
                        eprintln!("FLECK {dpi} {tilt} {sparse} {shift:?} {changed} {dirt}");
                    }
                    if lost > 0 || (kind != 2 && (changed || dirt > 0)) {
                        faults.push((dpi, tilt, kind, sparse, shift, lost, dirt, changed));
                    }
                }
            }
        }
    }
    assert_eq!(cases, 64);
    assert!(faults.is_empty(),
        "{}/{cases} faults (dpi, tilt, kind, sparse, shift, print lost, debris, size changed): {faults:?}",
        faults.len());
}

#[test]
fn isolated_dot_beside_binding_survives_displaced_hand_cut() {
    use evb_scan_cleanup::{
        engine::render::{analyze_page, clean_page},
        io::raster::decode_gray_bytes,
        CleanupOptions,
    };
    let mut ppm = b"P6\n1500 1050\n255\n".to_vec();
    ppm.resize(ppm.len() + 3 * 1500 * 1050, 248);
    let mut image = decode_gray_bytes(&ppm, 2_000_000, 2000).unwrap();
    let mut fill = |x, y, w, h| {
        for a in x..x + w {
            for b in y..y + h {
                image.set(a, b, 0);
            }
        }
    };
    for side in [150, 900] {
        for row in 0..24 {
            for col in 0..30 {
                fill(side + col * 15, 150 + row * 30, 7, 18);
            }
        }
    }
    fill(750, 0, 3, 1050);
    fill(757, 525, 2, 2);
    let mut input = json!({
        "dpi":150,
        "options":{"layoutMode":"auto","outputMode":"mixed","despeckle":false,"crop":false,"matchPageSize":false},
        "pageOverride":{"rotationDegrees":0,"manualSkewDegrees":0.0}
    });
    let options = |i: &V| serde_json::from_value::<CleanupOptions>(effective(i)).unwrap();
    let plan = analyze_page(&image, &options(&input)).unwrap();
    input["observedLayout"] = json!("two-page-spread");
    input["automaticSplit"] =
        json!({"xNormalized":plan.cutter_x.unwrap()/1500.,"rotationDegrees":0});
    input["sourceCleanupGeometry"] = json!(plan.source_cleanup_geometry);
    input["pageOverride"]["manualSplit"] = json!({"xNormalized":0.55,"rotationDegrees":0});
    let page = clean_page(&image, &options(&input), 0).unwrap();
    assert_eq!(page.cutter_x, Some(0.55 * 1500.));
    let left = &page.outputs[0].image;
    assert_eq!(left.width(), 825);
    assert!(left.get(751, 525) > 128, "binding survived");
    for x in 757..759 {
        for y in 525..527 {
            assert!(left.get(x, y) < 128, "dot erased at {x},{y}");
        }
    }
}
