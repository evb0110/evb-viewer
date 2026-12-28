//! Decisions made before decoding any page pixels.
use serde_json::{json, Value as V};

pub const EDGE: u64 = 40_000;
pub const ANALYSIS: u64 = 45_000_000;
pub fn limit(mode: &str) -> u64 {
    if matches!(mode, "auto" | "bw") {
        160_000_000
    } else {
        80_000_000
    }
}
pub fn num(v: &V) -> f64 {
    v.as_f64().unwrap_or_default()
}
fn or<'a>(v: &'a V, default: &'a V) -> &'a V {
    if v.is_null() {
        default
    } else {
        v
    }
}
pub fn physical(p: &V) -> (f64, f64) {
    let unit = p["userUnit"].as_f64().filter(|x| *x > 0.).unwrap_or(1.);
    let (w, h) = (
        num(&p["widthPoints"]) * unit,
        num(&p["heightPoints"]) * unit,
    );
    if p["rotation"].as_i64().unwrap_or(0) % 180 != 0 {
        (h, w)
    } else {
        (w, h)
    }
}
pub fn dominant(p: &V) -> Option<f64> {
    let unit = p["userUnit"].as_f64().unwrap_or(1.);
    let w = num(&p["dominantImageWidthPx"]) / num(&p["dominantImageWidthPoints"]);
    let h = num(&p["dominantImageHeightPx"]) / num(&p["dominantImageHeightPoints"]);
    let dpi = (72. / unit * w.max(h)).round();
    (dpi.is_finite() && dpi >= 1.).then_some(dpi)
}
pub fn requested(source: f64, binary: bool, detected: bool) -> f64 {
    if binary && !detected {
        source.max(600.)
    } else {
        source
    }
}
pub fn bounded((w, h): (f64, f64), dpi: f64, pixels: u64) -> u32 {
    let mut dpi = dpi
        .min(72. * EDGE as f64 / w.max(h))
        .min(72. * (pixels as f64 / (w * h)).sqrt())
        .max(1.) as u32;
    // The renderer rounds each edge up independently.
    while dpi > 1 {
        let (width, height) = dimensions((w, h), dpi);
        if width.saturating_mul(height) <= pixels && width.max(height) <= EDGE {
            break;
        }
        dpi -= 1;
    }
    dpi
}
pub fn dimensions(size: (f64, f64), dpi: u32) -> (u64, u64) {
    let px = |x: f64| (x * dpi as f64 / 72.).ceil() as u64;
    (px(size.0), px(size.1))
}
pub fn analysis(size: (f64, f64), source: f64) -> u32 {
    let scale = evb_scan_cleanup::scan_placement_scale(size.0.max(size.1), source);
    bounded(size, source.min((150. / scale.min(1.)).ceil()), ANALYSIS)
}

pub fn override_for(settings: &V, page: usize) -> V {
    let mut value =
        json!({"rotationDegrees":0,"excluded":false,"layoutOverride":"auto","manualSplit":null});
    let overrides = or(
        &settings["pageOverrides"][page.to_string()],
        &settings["pageOverrideDefaults"],
    );
    {
        if let Some(map) = overrides.as_object() {
            for (k, v) in map {
                value[k] = v.clone();
            }
        }
    }
    value
}
#[cfg(test)]
fn effective(input: &V) -> V {
    effective_for(&input["options"], input)
}

// Borrow the book separately. Serializing it into each page copies every override.
pub fn effective_for(o: &V, input: &V) -> V {
    let p = &input["pageOverride"];
    let lossless = input["qualityPath"] == "lossless";
    let configured = match p["layoutOverride"].as_str() {
        Some("single") => "force-single",
        Some("spread") => "force-two-page",
        Some(side @ ("keep-left" | "keep-right")) => side,
        _ => o["layoutMode"].as_str().unwrap_or("auto"),
    };
    let replay = configured == "auto" && p["manualSplit"].is_null();
    let split = &input["automaticSplit"];
    let layout = if replay {
        match input["observedLayout"].as_str() {
            Some("single-uncut-page") => "force-single",
            Some("two-page-spread") if !split.is_null() => "force-two-page",
            Some("page-with-offcut") if !split.is_null() => "page-with-offcut",
            _ => "auto",
        }
    } else {
        configured
    };
    let configured_mode = or(&p["outputModeOverride"], &o["outputMode"])
        .as_str()
        .unwrap_or("auto");
    let auto = configured_mode == "auto";
    let per_leaf = auto
        && input["lockResolvedOutputMode"] != true
        && (layout == "force-two-page" || input["observedLayout"] == "two-page-spread");
    let mode = if lossless {
        "color"
    } else if per_leaf {
        "auto"
    } else {
        input["resolvedOutputMode"]
            .as_str()
            .unwrap_or(if o["preserveOriginalQuality"] == true {
                "color"
            } else {
                configured_mode
            })
    };
    let level = if lossless || matches!(mode, "color" | "grayscale") {
        "off"
    } else {
        o["despeckleLevel"]
            .as_str()
            .unwrap_or(if o["despeckle"] == false {
                "off"
            } else {
                "normal"
            })
    };
    let dewarp = !lossless && input["experimental"]["autoDewarp"] == true;
    let mut result = json!({
 "dpi":input["dpi"],"sourceDpi":or(&input["sourceDpi"],&input["dpi"]),"requestedRenderDpi":or(&input["requestedRenderDpi"],&input["dpi"]),
 "binarization":o["binarization"].as_str().unwrap_or("auto"),"thickness":if lossless{0}else{o["thickness"].as_i64().unwrap_or(0)},
 "normalizeIllumination":!(lossless||auto&&!per_leaf&&input["resolvedOutputMode"]=="color")&&o["normalizeIllumination"]!=false,
 "despeckle":level!="off","despeckleLevel":level,"outputMode":mode,"ocrMode":false,"layout":layout,
 "manualSplit":p["manualSplit"],"manualContentBoxes":or(&p["manualContentBoxes"],&json!({})),"manualZones":or(&p["manualZones"],&json!({"picture":[],"fill":[]})),
 "cropContent":o["crop"]==true,"matchPageSize":o["matchPageSize"]==true,"pageAlignment":o["pageAlignment"].as_str().unwrap_or("top-center"),
 "placementOverrides":or(&p["placementOverrides"],&json!({})),"margins":or(&p["marginsMm"],&o["marginsMm"]),
 "experimental":{"autoDewarp":dewarp},"rotationDegrees":p["rotationDegrees"],"excluded":p["excluded"]==true,
 "skipBlankPages":!lossless&&o["skipBlankPages"]==true,"maxPixels":limit(mode),"maxDimensionPx":EDGE});
    if !lossless && configured_mode == "bw" {
        result["explicitlyRequestedBw"] = json!(true)
    }
    if dewarp && !input["experimental"]["autoDewarpDepth"].is_null() {
        result["experimental"] = input["experimental"].clone()
    }
    for key in ["sourceHasBilevelLayer", "facingPairGeometry"] {
        if input[key] == true {
            result[key] = json!(true)
        }
    }
    for key in [
        "sourceBackgroundDpi",
        "renderCrop",
        "preferSoftAlphaForeground",
        "resolvedTextToneDiagnostics",
        "placementAnchors",
        "annotationRects",
    ] {
        if !input[key].is_null() {
            result[key] = input[key].clone()
        }
    }
    if !p["manualSkewDegrees"].is_null() {
        result["manualSkewDegrees"] = p["manualSkewDegrees"].clone()
    }
    if replay {
        for key in [
            "automaticSplit",
            "automaticContentBoxes",
            "sizeVotingContentBoxes",
            "automaticSkewDegrees",
        ] {
            if !input[key].is_null() {
                result[key] = input[key].clone()
            }
        }
        let g = &input["sourceCleanupGeometry"];
        let boundaries = &g["leafBoundaries"];
        let encloses = boundaries.is_null()
            || split["xNormalized"].as_f64().is_some_and(|x| {
                num(&boundaries["leftEndXNormalized"]) <= x + 1e-6
                    && num(&boundaries["rightStartXNormalized"]) >= x - 1e-6
            });
        if !g.is_null()
            && g["rotationDegrees"] == p["rotationDegrees"]
            && (split.is_null() || split["rotationDegrees"] == p["rotationDegrees"])
            && p["manualContentBoxes"]
                .as_object()
                .is_none_or(|m| m.is_empty())
            && encloses
        {
            result["sourceCleanupGeometry"] = g.clone()
        }
    } else if matches!(configured, "keep-left" | "keep-right")
        && p["manualSplit"].is_null()
        && !split.is_null()
        && split["rotationDegrees"] == p["rotationDegrees"]
    {
        result["automaticSplit"] = split.clone();
    }
    result
}

pub fn composition(output: &V) -> V {
    let m = &output["metadata"];
    let dpi = num(&output["dpi"]);
    let size = |target: &str, canvas: &str| {
        m[target]
            .as_f64()
            .unwrap_or_else(|| num(&m[canvas]) / dpi * 72.)
    };
    let mut v = json!({"pageSize":[size("matchedCanvasTargetWidthPoints","canvasWidthPx"),size("matchedCanvasTargetHeightPoints","canvasHeightPx")]});
    let place = &m["pdfImagePlacement"];
    if !place.is_null() {
        v["placement"] = json!([
            place["xPoints"],
            place["yPoints"],
            place["widthPoints"],
            place["heightPoints"]
        ]);
    }
    let bw = &output["bilevelPath"];
    if !bw.is_null() {
        if place.is_null() {
            v["kind"] = json!("image-bilevel");
            v["bilevel"] = bw.clone()
        } else {
            v["kind"] = json!("image");
            v["composite"] = bw.clone()
        }
    } else if !output["backgroundPath"].is_null()
        && (!output["foregroundAlphaPath"].is_null() || !output["foregroundMaskPath"].is_null())
    {
        v["background"] = output["backgroundPath"].clone();
        v["quality"] = json!(if output["backgroundIsColor"] == true {
            87
        } else {
            85
        });
        if !output["foregroundAlphaPath"].is_null() {
            v["kind"] = json!("soft-layered-jpeg");
            v["foregroundAlpha"] = output["foregroundAlphaPath"].clone()
        } else {
            v["kind"] = json!("layered-jpeg");
            v["foregroundMask"] = output["foregroundMaskPath"].clone()
        }
    } else {
        v["composite"] = output["path"].clone();
        if output["resolvedOutputMode"] == "bw" {
            v["kind"] = json!("image")
        } else {
            v["kind"] = json!("image-jpeg");
            v["quality"] = json!(if output["resolvedOutputMode"] == "color" {
                87
            } else {
                85
            })
        }
    }
    v
}

#[test]
fn typescript_policy() {
    let cases: Vec<V> =
        serde_json::from_str(include_str!("../../protocol-fixtures/scan-policy.json")).unwrap();
    for case in cases {
        let args = &case["args"];
        let a = &args[0];
        let source = num(&a["sourceDpi"]);
        let dpi = requested(
            source,
            a["outputCarriesBinaryLayer"] == true,
            a["sourceRasterDetected"] == true,
        );
        let actual = match case["name"].as_str().unwrap() {
            "resolveEffectiveScanCleanupOptions" => effective(a),
            "planScanCleanupCombinePage" => composition(a),
            "resolveCompactSourcePreservation" => {
                let sheet = crate::source::Sheet {
                    view: args[4].clone(),
                    media: None,
                    inspected: true,
                    inspection_error: None,
                    annotated: false,
                    has_associated_files: false,
                    hidden_answers: Vec::new(),
                    annotations: Vec::new(),
                    complete: true,
                    turn_pixels: Some(0),
                    facing: false,
                    binary: args[5]["hasBilevelLayer"] == true,
                    background: args[5]["backgroundDpi"].as_f64(),
                    detected: true,
                    dpi: num(&args[5]["dpi"]),
                };
                let mut m = args[3]["metadata"].clone();
                m["outputMode"] = args[3]["resolvedOutputMode"].clone();
                let n = num(&args[1]) as usize;
                if crate::export::preserved(
                    &sheet,
                    &a["options"],
                    n,
                    &args[2],
                    &m,
                    &a["pagePlanEvidenceByPage"][n.to_string()],
                ) {
                    let mut placement = m["sourcePdfPlacement"].clone();
                    placement.as_object_mut().unwrap().remove("contentScaled");
                    placement["sourcePageIndex"] = json!(n - 1);
                    placement["rotationQuarterTurns"] = json!(0);
                    placement["reason"] = json!("auto-color-compact-layered-no-raster-change");
                    placement
                } else {
                    V::Null
                }
            }
            "resolveScanCleanupRequestedRenderDpi" => json!(dpi),
            "resolveScanCleanupDocumentGuardrail" => {
                let (w, h) = physical(&args[2]);
                json!({"width":w,"height":h,"dpi":72})
            }
            "resolveScanCleanupPlannedDpi" => {
                let g = &a["guardrail"];
                json!({"sourceDpi":source,"requestedRenderDpi":dpi,"dpi":bounded((num(&g["width"]),num(&g["height"])),dpi,a["maxPixels"].as_u64().unwrap())})
            }
            "resolveScanCleanupAnalysisDpi" => {
                json!(analysis(physical(a), dominant(a).unwrap_or(150.)))
            }
            "resolveScanCleanupRasterRenderLimits" => {
                let (w, h) = dimensions(physical(a), num(&args[1]) as u32);
                json!({"expectedWidthPx":w,"expectedHeightPx":h,"maxPixels":ANALYSIS,"maxDimensionPx":EDGE})
            }
            name => panic!("{name}"),
        };
        fn canonical(v: &mut V) {
            match v {
                V::Array(a) => a.iter_mut().for_each(canonical),
                V::Object(o) => o.values_mut().for_each(canonical),
                V::Number(n) => *v = json!(n.as_f64().unwrap()),
                _ => {}
            }
        }
        let mut expected = case["result"].clone();
        let mut actual = actual;
        canonical(&mut actual);
        canonical(&mut expected);
        assert_eq!(actual, expected, "{args}");
    }
}

#[test]
fn keep_half_replays_matching_automatic_split_without_inventing_one() {
    let base = json!({
        "options": {
            "preserveOriginalQuality": false,
            "layoutMode": "auto",
            "outputMode": "color",
            "crop": false,
            "matchPageSize": false,
            "pageAlignment": "top-center",
            "marginsMm": {"leftMm": 0, "topMm": 0, "rightMm": 0, "bottomMm": 0},
            "despeckle": false,
            "skipBlankPages": false,
            "pageOverrides": {}
        },
        "pageOverride": {
            "rotationDegrees": 0,
            "layoutOverride": "keep-left",
            "excluded": false,
            "manualSplit": null
        },
        "dpi": 150,
        "observedLayout": "two-page-spread",
        "automaticSplit": {"xNormalized": 0.56, "rotationDegrees": 0},
        "qualityPath": "raster"
    });

    // Previously detected off-center cut on the same sheet and rotation is preserved.
    let kept_left = effective(&base);
    assert_eq!(kept_left["layout"], "keep-left");
    assert_eq!(kept_left["automaticSplit"]["xNormalized"], 0.56);

    let mut right_input = base.clone();
    right_input["pageOverride"]["layoutOverride"] = json!("keep-right");
    let kept_right = effective(&right_input);
    assert_eq!(kept_right["layout"], "keep-right");
    assert_eq!(kept_right["automaticSplit"]["xNormalized"], 0.56);

    // Rotation mismatch must not replay a stale cut.
    let mut rotated = base.clone();
    rotated["pageOverride"]["rotationDegrees"] = json!(90);
    assert!(effective(&rotated).get("automaticSplit").is_none());

    // A sheet never measured has no automaticSplit and stays unseeded.
    let mut unmeasured = base.clone();
    unmeasured["automaticSplit"] = V::Null;
    assert!(effective(&unmeasured).get("automaticSplit").is_none());

    // An explicit manualSplit overrides automaticSplit.
    let mut manual = base;
    manual["pageOverride"]["manualSplit"] = json!({"xNormalized": 0.42, "rotationDegrees": 0});
    let with_manual = effective(&manual);
    assert_eq!(with_manual["manualSplit"]["xNormalized"], 0.42);
    assert!(with_manual.get("automaticSplit").is_none());
}

#[test]
fn odd_page_sizes_keep_layout_detail_within_source_and_analysis_limits() {
    for mm in [100., 150.] {
        let long = mm * 72. / 25.4;
        let size = (long * 0.7, long);
        for dpi in 600..=2400 {
            assert_eq!(evb_scan_cleanup::scan_placement_scale(long, dpi as f64), 1.);
            assert_eq!(analysis(size, dpi as f64), 150);
        }
    }
    for (size, source) in [
        ((5.39815, 8.78606), 20487.),
        ((12.4974, 16.5616), 14403.),
        ((1536., 2500.), 72.),
    ] {
        if source > 2400. {
            let scale = evb_scan_cleanup::scan_placement_scale(size.1, source);
            assert!((scale - size.1 / 72. * 150. / 1024.).abs() < 1e-12);
        }
        let dpi = analysis(size, source);
        let (w, h) = dimensions(size, dpi);
        assert!(
            w.min(h) >= 512 && w * h <= ANALYSIS && w.max(h) <= EDGE && dpi as f64 <= source,
            "{size:?}: {w}x{h}"
        );
    }
}

#[test]
fn a_broken_spine_and_loose_specks_do_not_widen_the_automatic_title_crop() {
    use evb_scan_cleanup::{
        engine::render::{analyze_page, clean_page},
        io::raster::decode_gray_bytes,
        CleanupOptions,
    };
    let (w, h, dpi, fold) = (1000usize, 700usize, 100usize, 536usize);
    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    ppm.resize(ppm.len() + 3 * w * h, 248);
    let mut base = decode_gray_bytes(&ppm, 2_000_000, 2000).unwrap();
    for origin in [110, 660] {
        for y in [110, 135, 380, 510] {
            for x in (origin..origin + 235).step_by(11) {
                for row in y..y + 12 {
                    base.row_mut(row)[x..x + 5].fill(15);
                }
            }
        }
    }
    for x in 710usize..790 {
        for y in 215usize..295 {
            if (36 * 36..40 * 40).contains(&(x.abs_diff(750).pow(2) + y.abs_diff(255).pow(2))) {
                base.set(x, y, 15);
            }
        }
    }
    // A broken spine, with shorter dashes between longer runs and
    // detached specks on the otherwise empty side of the title.
    for y in 0..h {
        if y % 20 < 8 || y % 4 < 2 {
            base.set(fold, y, 35);
        }
        if y % 71 < 2 {
            base.row_mut(y)[fold + 6..fold + 8].fill(60);
        }
    }
    let mut input = json!({
        "dpi": dpi,
        "options":{"layoutMode":"auto","outputMode":"bw","crop":true,"matchPageSize":false},
        "pageOverride":{"rotationDegrees":0,"manualSkewDegrees":0.0}
    });
    let options = |i: &V| serde_json::from_value::<CleanupOptions>(effective(i)).unwrap();
    let plan = analyze_page(&base, &options(&input)).unwrap();
    let x = plan.cutter_x.expect("automatic spread");
    input["observedLayout"] = json!("two-page-spread");
    input["automaticSplit"] = json!({"xNormalized":x/w as f64,"rotationDegrees":0});
    input["sourceCleanupGeometry"] = json!(plan.source_cleanup_geometry);
    let page = clean_page(&base, &options(&input), 0).unwrap();
    let right = &page.outputs[1].metadata;
    let start = right.source_region.x + right.crop_rect.x;
    assert_eq!((start, right.crop_rect.width), (660.0, 236.0));
}
