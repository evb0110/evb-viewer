use crate::{
    bw::{despeckle_connected_calibrated, rescue_component_scoped_faint_strokes},
    calibration::{CalibrationConfig, PageCalibration},
    edge_artifacts::{
        border_artifact_mask_from_binary, is_scanner_border_shadow, scanner_bed_labels,
        touches_raster_edge,
    },
    engine::prepare::build_analysis_level,
    protocol::manifest_v3::{
        ContentAcceptedTrim, ContentBlockEvidence, ContentDiagnosticRect, ContentDiagnostics,
        ContentSideConfidence, ContentTextMaskSummary, ContentTrimSide,
    },
    BinarizationMode,
};
use scan_primitives::{
    distance::squared_euclidean_distance,
    morphology::{dilate, open},
    threshold::{threshold_local, LocalThreshold},
    BinaryImage, Component, ComponentMap, GrayImage, Rect,
};

#[derive(Clone, Debug)]
pub struct ContentResult {
    pub content: Option<Rect>,
    pub output_rect: Rect,
    pub margins: [f64; 4],
    pub diagnostics: Option<ContentDiagnostics>,
    pub(crate) analysis_ink: Option<BinaryImage>,
}

/// Semantic text evidence; the crop scan alone owns bounds and side confidence.
pub(crate) struct ContentAnalysisEvidence {
    pub text_line_count: usize,
    pub median_line_height: usize,
    pub protected_blocks: Vec<ContentBlockEvidence>,
    pub text_mask: BinaryImage,
    pub text_vicinity_mask: BinaryImage,
    /// The columns of a page written from top to bottom, each filled whole.
    pub written_columns: Option<BinaryImage>,
}

enum ContentScan {
    Crop(Option<Rect>, ContentDiagnostics, BinaryImage),
    Semantic(ContentAnalysisEvidence),
}

impl ContentScan {
    fn crop(self) -> (Option<Rect>, ContentDiagnostics, BinaryImage) {
        match self {
            Self::Crop(bounds, diagnostics, ink) => (bounds, diagnostics, ink),
            Self::Semantic(_) => unreachable!("a crop scan reports crop bounds"),
        }
    }
}

#[derive(Clone, Copy)]
enum ContentAnalysisPurpose<'a> {
    Semantic,
    Crop {
        manual_picture_authority: Option<&'a BinaryImage>,
        faint_stroke_masks: [Option<&'a BinaryImage>; 2],
        acquisition_artifacts: Option<&'a BinaryImage>,
    },
}

pub fn detect_content_and_margins(
    source: &GrayImage,
    dpi: f64,
    margins_mm: Option<[f64; 4]>,
    margins_pixels: Option<[f64; 4]>,
) -> ContentResult {
    detect_content_and_margins_with_calibration_config(
        source,
        dpi,
        margins_mm,
        margins_pixels,
        CalibrationConfig::default(),
    )
}

#[doc(hidden)]
pub fn detect_content_and_margins_with_calibration_config(
    source: &GrayImage,
    dpi: f64,
    margins_mm: Option<[f64; 4]>,
    margins_pixels: Option<[f64; 4]>,
    calibration_config: CalibrationConfig,
) -> ContentResult {
    let level = build_analysis_level(source, dpi, 150.0);
    let calibration =
        PageCalibration::estimate(&level.image, level.effective_dpi, calibration_config);
    let (detected, diagnostics, analysis_ink) = detect_content_at_analysis_scale(
        &level.image,
        None,
        ContentAnalysisPurpose::Crop {
            manual_picture_authority: None,
            faint_stroke_masks: [None, None],
            acquisition_artifacts: None,
        },
        calibration,
        None,
    )
    .crop();
    let content = detected.map(|content| {
        Rect::new(
            content.x / level.scale_x,
            content.y / level.scale_y,
            content.width / level.scale_x,
            content.height / level.scale_y,
        )
    });
    let mut result = content_with_margins(source, dpi, content, margins_mm, margins_pixels);
    result.diagnostics = Some(diagnostics);
    result.analysis_ink = Some(analysis_ink);
    result
}

#[cfg(test)]
pub(crate) fn detect_content_and_margins_calibrated(
    source: &GrayImage,
    picture_mask: Option<&BinaryImage>,
    dpi: f64,
    margins_mm: Option<[f64; 4]>,
    margins_pixels: Option<[f64; 4]>,
    calibration: PageCalibration,
) -> ContentResult {
    detect_content_and_margins_calibrated_with_crop_authority(
        source,
        picture_mask,
        None,
        [None, None],
        None,
        dpi,
        margins_mm,
        margins_pixels,
        calibration,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn detect_content_and_margins_calibrated_with_crop_authority(
    source: &GrayImage,
    picture_mask: Option<&BinaryImage>,
    crop_authoritative_picture_mask: Option<&BinaryImage>,
    faint_stroke_masks: [Option<&BinaryImage>; 2],
    acquisition_artifacts: Option<&BinaryImage>,
    dpi: f64,
    margins_mm: Option<[f64; 4]>,
    margins_pixels: Option<[f64; 4]>,
    calibration: PageCalibration,
) -> ContentResult {
    let (content, diagnostics, analysis_ink) = detect_content_at_analysis_scale(
        source,
        picture_mask,
        ContentAnalysisPurpose::Crop {
            manual_picture_authority: crop_authoritative_picture_mask,
            faint_stroke_masks,
            acquisition_artifacts,
        },
        calibration,
        None,
    )
    .crop();
    let mut result = content_with_margins(source, dpi, content, margins_mm, margins_pixels);
    result.diagnostics = Some(diagnostics);
    result.analysis_ink = Some(analysis_ink);
    result
}

pub(crate) fn analyze_content_evidence_calibrated_with_wolf(
    source: &GrayImage,
    picture_mask: Option<&BinaryImage>,
    calibration: PageCalibration,
    precomputed_wolf: Option<&BinaryImage>,
) -> ContentAnalysisEvidence {
    match detect_content_at_analysis_scale(
        source,
        picture_mask,
        ContentAnalysisPurpose::Semantic,
        calibration,
        precomputed_wolf,
    ) {
        ContentScan::Semantic(evidence) => evidence,
        ContentScan::Crop(..) => unreachable!("a semantic scan reports text evidence"),
    }
}

// A filled spot or hole has no stroke. Keep even a solid stem.
pub(crate) fn filled_spot(component: &Component) -> bool {
    let w = component.right - component.left + 1;
    let h = component.bottom - component.top + 1;
    w.min(h) * 2 >= w.max(h) && component.area * 4 >= 3 * w * h
}

fn detect_content_at_analysis_scale(
    working: &GrayImage,
    picture_mask: Option<&BinaryImage>,
    purpose: ContentAnalysisPurpose<'_>,
    calibration: PageCalibration,
    precomputed_wolf: Option<&BinaryImage>,
) -> ContentScan {
    let (manual_picture_authority, [preserved_strokes, rejected_strokes], acquisition_artifacts) =
        match purpose {
            ContentAnalysisPurpose::Semantic => (None, [None, None], None),
            ContentAnalysisPurpose::Crop {
                manual_picture_authority,
                faint_stroke_masks,
                acquisition_artifacts,
            } => (
                manual_picture_authority,
                faint_stroke_masks,
                acquisition_artifacts,
            ),
        };
    for mask in [
        picture_mask,
        manual_picture_authority,
        acquisition_artifacts,
    ]
    .into_iter()
    .flatten()
    {
        assert_eq!(
            (working.width(), working.height()),
            (mask.width(), mask.height())
        );
    }
    let certified_acquisition = acquisition_artifacts
        .filter(|mask| mask.count_black() > 0)
        .map(|mask| {
            manual_picture_authority.map_or_else(|| mask.clone(), |manual| mask.subtract(manual))
        })
        .filter(|mask| mask.count_black() > 0);
    let effective_acquisition = certified_acquisition.as_ref().map(|mask| {
        let expanded = dilate(mask, 1, 1);
        manual_picture_authority.map_or(expanded.clone(), |manual| expanded.subtract(manual))
    });
    let filtered_picture_mask = picture_mask
        .zip(effective_acquisition.as_ref())
        .filter(|(mask, acq)| {
            mask.words()
                .iter()
                .zip(acq.words())
                .any(|(&mw, &aw)| (mw & aw) != 0)
        })
        .map(|(mask, acq)| mask.subtract(acq));
    let effective_picture_mask = filtered_picture_mask.as_ref().or(picture_mask);
    // Paint bright white-canvas acquisition borders (e.g. 255 surround around 233 paper)
    // to interior paper before local Wolf thresholding so the step never fabricates
    // a black border frame in crop detection, while leaving dark scanner rails visible
    // to `side_edge_rails` (and subsequently stripped by `borders.or(acq)`).
    // Compute the sheet paper reference from pixels outside `acq` so a wide (>= 25%)
    // white surround cannot saturate the 75th percentile to 255.
    let fill_paper_ref = match effective_acquisition.as_ref() {
        Some(acq) => {
            let mut hist = [0u32; 256];
            let mut count = 0u64;
            for y in (0..working.height()).step_by(2) {
                let row = working.row(y);
                for x in (0..working.width()).step_by(2) {
                    if !acq.get(x, y) {
                        hist[usize::from(row[x])] += 1;
                        count += 1;
                    }
                }
            }
            if count > 0 {
                let target = (count * 3) / 4;
                let mut acc = 0u64;
                let mut p75 = 255u8;
                for (v, &c) in hist.iter().enumerate() {
                    acc += u64::from(c);
                    if acc > target {
                        p75 = v as u8;
                        break;
                    }
                }
                p75
            } else {
                crate::bw::paper_reference(working)
            }
        }
        None => crate::bw::paper_reference(working),
    };
    let working_owned = effective_acquisition.as_ref().and_then(|acq| {
        let bright_cutoff = fill_paper_ref.saturating_add(8);
        let mut has_bright = false;
        'check: for y in (0..working.height()).step_by(2) {
            let row = working.row(y);
            for x in (0..working.width()).step_by(2) {
                if acq.get(x, y) && row[x] >= bright_cutoff {
                    has_bright = true;
                    break 'check;
                }
            }
        }
        has_bright.then(|| {
            let mut out = working.clone();
            for y in 0..out.height() {
                let row = out.row_mut(y);
                for (x, px) in row.iter_mut().enumerate() {
                    if acq.get(x, y) && *px >= bright_cutoff {
                        *px = fill_paper_ref;
                    }
                }
            }
            out
        })
    });
    let crop_working = working_owned.as_ref().unwrap_or(working);
    let owned_raw_binary;
    let raw_binary: &BinaryImage = match precomputed_wolf.filter(|_| working_owned.is_none()) {
        Some(wolf) => wolf,
        None => {
            owned_raw_binary = threshold_local(
                crop_working,
                25,
                LocalThreshold::Wolf {
                    k: 0.5,
                    deviation_floor: 3.0,
                    minimum_percentile: 0.01,
                    hard_ink: 48,
                    hard_paper: 248,
                },
            );
            &owned_raw_binary
        }
    };
    // Reject shallow show-through (< 28 gray levels below interior paper) that
    // Wolf promotes inside blank margins (e.g. reverse-page illustration ghosts),
    // but only on pages that actually have dark printed ink inside the sheet
    // (contrast >= 100, excluding dark scanner beds under `effective_acquisition`),
    // so faint-pencil-only pages keep all of their subtle strokes intact.
    let crop_paper = crate::bw::paper_reference(crop_working);
    let has_strong_ink = {
        let dark_cutoff = crop_paper.saturating_sub(100);
        let mut dark_count = 0usize;
        let needed = (crop_working.width() * crop_working.height() / 1000).max(24);
        'scan: for y in (0..crop_working.height()).step_by(2) {
            let row = crop_working.row(y);
            for x in (0..crop_working.width()).step_by(2) {
                if effective_acquisition
                    .as_ref()
                    .is_some_and(|acq| acq.get(x, y))
                {
                    continue;
                }
                if row[x] <= dark_cutoff {
                    dark_count += 1;
                    if dark_count >= needed {
                        break 'scan;
                    }
                }
            }
        }
        dark_count >= needed
    };
    let binary = if crop_paper >= 180 && has_strong_ink {
        let show_through_ceiling = crop_paper.saturating_sub(28);
        BinaryImage::from_row_words(raw_binary.width(), raw_binary.height(), |y, out_row| {
            let raw_words = raw_binary.row_words(y);
            let gray_row = crop_working.row(y);
            let width = gray_row.len();
            for (wi, (&rw, target)) in raw_words.iter().zip(out_row.iter_mut()).enumerate() {
                if rw == 0 {
                    *target = 0;
                    continue;
                }
                let base = wi * 32;
                let mut bits = rw;
                let mut kept = 0u32;
                while bits != 0 {
                    let bit = bits.leading_zeros() as usize;
                    let mask = 1u32 << (31 - bit);
                    bits &= !mask;
                    let x = base + bit;
                    if x < width && gray_row[x] <= show_through_ceiling {
                        kept |= mask;
                    }
                }
                *target = kept;
            }
        })
    } else {
        raw_binary.clone()
    };
    // Include dark acquisition rails (masked out before illumination normalization)
    // in edge-rail reach measurement, while keeping bright white-canvas surrounds
    // out of `rail_reach` so picture bounds inside white canvases stay unclamped.
    let rail_binary = effective_acquisition.as_ref().map(|acq| {
        let bright_cutoff = fill_paper_ref.saturating_add(8);
        BinaryImage::from_row_words(binary.width(), binary.height(), |y, out_row| {
            let bin_words = binary.row_words(y);
            let acq_words = acq.row_words(y);
            let gray_row = working.row(y);
            let width = gray_row.len();
            for (wi, ((&bw, &aw), target)) in bin_words
                .iter()
                .zip(acq_words.iter())
                .zip(out_row.iter_mut())
                .enumerate()
            {
                let mut extra = aw & !bw;
                if extra == 0 {
                    *target = bw;
                    continue;
                }
                let base = wi * 32;
                let mut kept = bw;
                while extra != 0 {
                    let bit = extra.leading_zeros() as usize;
                    let mask = 1u32 << (31 - bit);
                    extra &= !mask;
                    let x = base + bit;
                    if x < width && gray_row[x] < bright_cutoff {
                        kept |= mask;
                    }
                }
                *target = kept;
            }
        })
    });
    let rail_source = rail_binary.as_ref().unwrap_or(&binary);
    let rail_map = ComponentMap::from_binary(rail_source);
    // A rim belongs only to the raw ink object that actually met the
    // certificate. Dilating across white paper cannot claim another glyph.
    let certified_ink = certified_acquisition.as_ref().map(|mask| {
        let seeds = mask.and(&binary);
        let linked = scan_primitives::morphology::reconstruct_binary(&seeds, &binary);
        (dilate(&seeds, 2, 2).and(&linked), linked)
    });
    let (rails, side_rail_reach) = crate::edge_artifacts::side_edge_rails_with_map(
        rail_source.width(),
        rail_source.height(),
        &rail_map,
        None,
    );
    let (horizontal_rails, horizontal_rail_reach) =
        crate::edge_artifacts::horizontal_edge_rails_with_map(
            rail_source.width(),
            rail_source.height(),
            &rail_map,
        );
    let rail_reach = [
        side_rail_reach[0],
        horizontal_rail_reach[0],
        side_rail_reach[1],
        horizontal_rail_reach[1],
    ];
    let base_borders = if rail_binary.is_none() {
        crate::edge_artifacts::border_artifact_mask_from_binary_without_horizontal_rails(
            working, &binary,
        )
    } else {
        border_artifact_mask_from_binary(working, &binary)
    };
    let borders = base_borders.or(&rails).or(&horizontal_rails);
    let borders = match effective_acquisition.as_ref() {
        Some(acq) => borders.or(acq),
        None => borders,
    };
    // Picture ownership is semantic/render state, but content bounds need a
    // stricter authority. Qualify it after the spread has been split into
    // local pages: a central gutter is not an outer-sheet rail, while each
    // remnant it leaves at the inner edge of a half is. Removing rejected rail
    // pixels before component and text-line construction is essential; if we
    // only ignore their final picture bounds, the same ink can first become a
    // picture-supported, text-protected block that trimming is forbidden to
    // cross. Semantic analysis deliberately keeps the original mask.
    let early_picture_qualification = match purpose {
        ContentAnalysisPurpose::Semantic => None,
        ContentAnalysisPurpose::Crop {
            manual_picture_authority,
            ..
        } => effective_picture_mask.map(|mask| {
            let mut qualification = qualify_picture_mask_for_crop_with_authority(
                mask,
                filtered_picture_mask.as_ref().and(picture_mask),
                manual_picture_authority,
            );
            // A vetted owner can contain a detached text-shaped island inside
            // a rejected frame rail. Keep that island out of picture bounds,
            // but do not let the rail veto erase its underlying glyph ink
            // before content blocks can recognize it.
            if qualification.excluded.count_black() > 0 {
                let faint_stroke_binary = rescue_component_scoped_faint_strokes(
                    &binary,
                    working,
                    Some(&qualification.included),
                    None,
                    Some(&qualification.excluded),
                    BinarizationMode::Wolf,
                    BinarizationMode::Wolf,
                    calibration.content_despeckle_dpi(),
                    false,
                );
                let structured_text = restore_structured_text_from_rejected_picture_rail(
                    &faint_stroke_binary.subtract(&qualification.included),
                    &qualification.excluded,
                    calibration,
                );
                qualification.structured_text = structured_text;
                qualification.structured_text_edge_sides = structured_text_edge_sides(
                    &qualification.excluded,
                    &qualification.structured_text,
                    calibration,
                );
            }
            qualification
        }),
    };
    let analysis_picture_mask = early_picture_qualification
        .as_ref()
        .map(|qualification| &qualification.included)
        .or(effective_picture_mask);
    let crop_artifacts = early_picture_qualification
        .as_ref()
        .map(|qualification| borders.or(&qualification.excluded));
    // Only the part outside the measured strip can extend the shipped crop.
    // Keep it out of the size vote by using this map only for the census.
    let mut detached = Vec::new();
    let mut conserved_marks = Vec::new();
    let mut rail_map = rail_map;
    if matches!(purpose, ContentAnalysisPurpose::Crop { .. }) {
        let minimum = (calibration.effective_dpi / 25.4).round() as usize;
        let (w, h) = (working.width(), working.height());
        let qualifies = |map: &ComponentMap, component: &Component| {
            let rect = component_bounds(component);
            let long = rect.width().max(rect.height());
            if long >= minimum && crate::edge_artifacts::corner_connected_rule(map, component, h) {
                return true;
            }
            if long < minimum || touches_raster_edge(component, w, h) {
                return false;
            }
            // The scanner bed may sit inside an outer paper margin.
            let frame = (rect.width() * 2 >= w
                && (rect.top < h.div_ceil(40) || rect.bottom + h.div_ceil(40) >= h))
                || (rect.height() * 2 >= h
                    && (rect.left < w.div_ceil(40) || rect.right + w.div_ceil(40) >= w));
            !filled_spot(component) && !frame
        };
        let mut original = Vec::new();
        let artifacts = crop_artifacts.as_ref().unwrap_or(&borders);
        if artifacts.count_black() > 0 {
            let mut residual = rail_source.subtract(artifacts);
            if let Some(body) =
                crate::engine::edge_band::measured_rail_mask(&rail_map, &rails, &horizontal_rails)
            {
                // A short detached stroke can be grouped with a long rail.
                // Group membership alone cannot certify that stroke for cropping.
                let mut candidates = rails.or(&horizontal_rails).subtract(&body);
                if let Some((_, linked)) = &certified_ink {
                    let isolated = body.and(&binary).subtract(linked);
                    let short = rail_map.retain(|c| {
                        (c.bottom + 1 - c.top) * 40 < working.height()
                            && (c.right + 1 - c.left) * 40 < working.width()
                    });
                    candidates = candidates.or(&isolated.and(&short));
                }
                residual = residual.or(&candidates);
                if let Some(acq) = &effective_acquisition {
                    residual = residual.subtract(acq);
                }
            }
            // A heuristic border or picture halo cannot shorten a stroke
            // that the original census kept. Only certified ink may do so.
            let covered = rail_map.mask_counts_by_component(artifacts);
            let mut partial = rail_map.retain(|c| {
                let count = covered[c.label as usize];
                count > 0 && count * 2 < c.area
            });
            if let Some(certified) = &certified_acquisition {
                partial = partial.subtract(certified);
            }
            residual = residual.or(&partial);
            // Keep the original census outside certified ink. Inferred rim and
            // grain evidence may reject only newly recovered marks.
            let counted = rail_map
                .retain(|c| covered[c.label as usize] * 2 < c.area && qualifies(&rail_map, c));
            rail_map = ComponentMap::from_binary(&residual);
            original = rail_map.mask_counts_by_component(&counted);
        }
        for component in rail_map.components() {
            let mark = (component_bounds(component), component.label, component.area);
            if original
                .get(component.label as usize)
                .is_some_and(|&n| n > 0)
            {
                conserved_marks.push(mark);
            } else if qualifies(&rail_map, component) {
                detached.push(mark);
            }
        }
        // Only crop evidence discounts repeated bed grain at 20% coverage.
        if base_borders.count_black() != 0 {
            let contact = rail_map.mask_counts_by_component(&dilate(&base_borders, 1, 1));
            let limit = calibration.nominal_text_height() * calibration.stroke_width_px;
            let substantial = calibration.despeckle_substantial_area(calibration.effective_dpi);
            let grain = |label: u32| {
                let i = label as usize;
                let area = rail_map.components()[i - 1].area;
                contact[i] != 0 && area < substantial && area as f64 <= limit
            };
            let (mut rows, mut cols) = (vec![0; h], vec![0; w]);
            rail_map.for_each_run(|y, start, end, label| {
                if grain(label) {
                    rows[y] += end - start;
                    for col in &mut cols[start..end] {
                        *col += 1;
                    }
                }
            });
            // Dense grain elsewhere on the same rows cannot identify a
            // detached stroke. Look for another grain on either side of it.
            let (dx, dy) = calibration.content_neighborhood();
            let isolated = |counts: &[usize], start: usize, end: usize, reach: usize| {
                counts[start.saturating_sub(reach)..start]
                    .iter()
                    .chain(&counts[end + 1..(end + 1 + reach).min(counts.len())])
                    .all(|&n| n == 0)
            };
            detached.retain(|&(r, label, _)| {
                !grain(label)
                    || ((rows[r.top..=r.bottom].iter().any(|n| n * 5 < w)
                        || isolated(&cols, r.left, r.right, dx))
                        && (cols[r.left..=r.right].iter().any(|n| n * 5 < h)
                            || isolated(&rows, r.top, r.bottom, dy)))
            });
        }
    }
    let mut artifact_free_binary = binary.subtract(crop_artifacts.as_ref().unwrap_or(&borders));
    if let Some(qualification) = early_picture_qualification.as_ref() {
        artifact_free_binary = artifact_free_binary.or(&qualification.structured_text);
    }
    let despeckled = despeckle_connected_calibrated(
        &artifact_free_binary,
        calibration.content_despeckle_dpi(),
        calibration,
    );
    let cleaned = match purpose {
        ContentAnalysisPurpose::Semantic => despeckled,
        ContentAnalysisPurpose::Crop { .. } => {
            let rescued = rescue_component_scoped_faint_strokes(
                &despeckled,
                working,
                effective_picture_mask,
                None,
                Some(crop_artifacts.as_ref().unwrap_or(&borders)),
                BinarizationMode::Wolf,
                BinarizationMode::Wolf,
                calibration.content_despeckle_dpi(),
                false,
            );
            // Rescue reads the raw page, so it also finds the marks beside the
            // leaf again. Those are the scan's, never the page's print.
            let rescued = match effective_acquisition.as_ref() {
                Some(acquisition) => rescued.subtract(acquisition),
                None => rescued,
            };
            // Rescue restores faint words and small print that despeckling
            // dropped, but it can also re-select isolated margin specks. Ink
            // surviving despeckling stays directly; thresholded ink that failed
            // despeckling stays only when another rescued component sits inside
            // the local text neighborhood (such as a line of small footnotes),
            // never as a lone isolated speck that final cleanup discards.
            let despeckled_rescued = despeckle_connected_calibrated(
                &rescued,
                calibration.content_despeckle_dpi(),
                calibration,
            );
            let rescued_thresholded = rescued.and(&artifact_free_binary);
            let rescued_map = ComponentMap::from_binary(&rescued_thresholded);
            let (neighborhood_x, neighborhood_y) = calibration.content_neighborhood();
            let rescued_grid = ComponentCenterGrid::build(
                rescued_map.components(),
                neighborhood_x,
                neighborhood_y,
            );
            let clustered_small_print = rescued_map.retain(|component| {
                let index = component.label as usize - 1;
                rescued_grid.neighbor_count(rescued_map.components(), index) > 0
            });
            despeckled_rescued.or(&clustered_small_print)
        }
    };
    let cleaned = if let Some(qualification) = early_picture_qualification.as_ref() {
        cleaned.or(&qualification.structured_text)
    } else {
        cleaned
    };
    let map = ComponentMap::from_binary(&cleaned);
    let rejected_overlap = rejected_strokes.map(|mask| map.mask_counts_by_component(mask));
    let preserved_overlap = preserved_strokes.map(|mask| map.mask_counts_by_component(mask));
    let distance_to_white = map.squared_euclidean_distance_to_white(&cleaned);
    let inscribed_maxima = map.maximum_values_by_component(&distance_to_white);
    let distance_peaks = map.find_distance_peaks(&distance_to_white);
    let picture_overlap_counts =
        analysis_picture_mask.map(|mask| map.mask_counts_by_component(mask));
    let mut candidates = Vec::new();
    let (neighborhood_x, neighborhood_y) = calibration.content_neighborhood();
    let dirt_radius_squared = calibration.content_dirt_radius_squared();
    let centers = ComponentCenterGrid::build(map.components(), neighborhood_x, neighborhood_y);
    let (beds, _) = scanner_bed_labels(&map, &cleaned, calibration.nominal_text_height());
    for (index, component) in map.components().iter().enumerate() {
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        let solid_rule =
            (width > height * 25 && height <= 3) || (height > width * 25 && width <= 3);
        let nearby_components = centers.neighbor_count(map.components(), index);
        let maximum_inscribed_radius_squared = inscribed_maxima[component.label as usize];
        let isolated_thick_dirt = nearby_components == 0
            && maximum_inscribed_radius_squared > dirt_radius_squared
            && component.area < working.width().saturating_mul(working.height()) / 20;
        let border_shadow = beds[component.label as usize]
            || is_scanner_border_shadow(component, working.width(), working.height());
        let picture_mask_overlap_pixels = picture_overlap_counts
            .as_ref()
            .map_or(0, |counts| counts[component.label as usize]);
        let grayscale_supported = (solid_rule || isolated_thick_dirt)
            && !touches_raster_edge(component, working.width(), working.height())
            && grayscale_structure_evidence(working, component);
        let picture_supported = picture_mask_overlap_pixels != 0;
        if (border_shadow || ((solid_rule || isolated_thick_dirt) && !grayscale_supported))
            && !picture_supported
        {
            continue;
        }
        candidates.push(ContentCandidate {
            component,
            grayscale_supported,
            picture_mask_overlap_pixels,
        });
    }
    let certified_rim = certified_ink.map(|(rim, _)| rim);
    let rim_labels = |components: &ComponentMap, rim: &BinaryImage| {
        let counts = components.mask_counts_by_component(rim);
        let minimum = (calibration.effective_dpi / 25.4).round() as usize;
        let explained = |c: &Component| {
            let covered = counts[c.label as usize];
            if covered == c.area {
                return true;
            }
            if covered == 0 || c.area - covered >= minimum * minimum {
                return false;
            }
            // Apply the same speck rule to what protrudes beyond a certified rim.
            let mut tip = Component {
                left: c.right,
                right: c.left,
                top: c.bottom,
                bottom: c.top,
                area: c.area - covered,
                label: c.label,
            };
            for y in c.top..=c.bottom {
                for x in c.left..=c.right {
                    if components.label_at(x, y) == c.label && !rim.get(x, y) {
                        tip.left = tip.left.min(x);
                        tip.right = tip.right.max(x);
                        tip.top = tip.top.min(y);
                        tip.bottom = tip.bottom.max(y);
                    }
                }
            }
            tip.right + 1 - tip.left < minimum
                && tip.bottom + 1 - tip.top < minimum
                && filled_spot(&tip)
        };
        std::iter::once(false)
            .chain(components.components().iter().map(explained))
            .collect::<Vec<_>>()
    };
    let acquisition_owned = certified_rim.as_ref().map(|rim| rim_labels(&map, rim));
    if let Some(rim) = &certified_rim {
        let owned = rim_labels(&rail_map, rim);
        detached.retain(|&(_, label, _)| !owned[label as usize]);
    }
    detached.append(&mut conserved_marks);
    let clustered = cluster_content_blocks(
        &map,
        &candidates,
        analysis_picture_mask,
        acquisition_owned.as_deref(),
        &distance_peaks,
        calibration,
        matches!(purpose, ContentAnalysisPurpose::Crop { .. })
            && calibration.tells_print_from_dust(),
    );
    // An edge block can surround an unrelated glyph. Only its actual
    // foreground pixels can claim a source component.
    if !clustered.crop_artifact_footprints.is_empty() {
        let edge_ink = map.retain(|c| {
            clustered.fragmented_edge_continuations[clustered.component_blocks[c.label as usize]]
                != 0
        });
        let counts = rail_map.mask_counts_by_component(&edge_ink);
        detached.retain(|&(_, label, area)| counts[label as usize] < area);
    }
    drop(rail_map);
    let mut retained = clustered.retained;
    let all_candidates_retained = clustered.all_candidates_retained;
    let (mut blocks, mut component_blocks, reused_image, reused_text) = if all_candidates_retained {
        (
            clustered.blocks,
            clustered.component_blocks,
            Some(clustered.candidate_image),
            Some(clustered.text_lines),
        )
    } else {
        let (blocks, component_blocks, retained_image) = retained_content_blocks(
            &map,
            &candidates,
            &retained,
            analysis_picture_mask,
            calibration,
        );
        (blocks, component_blocks, Some(retained_image), None)
    };
    // Only multi-line shallow blocks lose crop authority; compact furniture
    // and any block intersecting the veto's coherent stroke remain candidates.
    let mut rejected_any = false;
    if let Some(overlap) = rejected_overlap.as_ref() {
        for block in blocks.iter_mut().filter(|block| {
            block.component_count >= 3
                && block.height() as f64 > heading_nominal_glyph_height(calibration) * 2.0
                && block.picture_mask_overlap_pixels == 0
                && block.labels.iter().all(|&label| {
                    overlap[label as usize] > 0
                        && preserved_overlap
                            .as_ref()
                            .is_none_or(|counts| counts[label as usize] == 0)
                })
        }) {
            rejected_any = true;
            for &label in &block.labels {
                retained[label as usize] = false;
                component_blocks[label as usize] = 0;
            }
            *block = BlockStats::default();
        }
    }
    let candidate_image = if !rejected_any {
        reused_image.expect("retained image available when no blocks rejected")
    } else {
        map.retain(|component| retained[component.label as usize])
    };
    annotate_heading_evidence(&map, &mut blocks, calibration);
    let text = if let Some(text) = reused_text.filter(|_| !rejected_any) {
        text
    } else {
        let text = build_text_line_mask(&candidate_image, &blocks, &distance_peaks, calibration);
        annotate_text_evidence(
            &map,
            &component_blocks,
            &mut blocks,
            &text.mask,
            calibration,
        );
        text
    };
    let protected_blocks = blocks
        .iter()
        .filter(|block| block.initialized && block.protected(calibration))
        .map(block_evidence)
        .collect();
    if matches!(purpose, ContentAnalysisPurpose::Semantic) {
        // The text evidence is complete here. Everything below trims and
        // qualifies crop bounds, which only the crop scan reports.
        let text = with_written_columns(text, &candidate_image, calibration);
        return ContentScan::Semantic(ContentAnalysisEvidence {
            text_line_count: text.summary.line_count,
            median_line_height: text.median_line_height,
            protected_blocks,
            text_mask: text.mask,
            text_vicinity_mask: text.vicinity_mask,
            written_columns: text.written_columns,
        });
    }
    let protected_mask = build_protected_mask(
        working.width(),
        working.height(),
        analysis_picture_mask,
        &blocks,
        calibration,
    );
    let garbage = garbage_seed_labels(&borders, &cleaned, &protected_mask, calibration);
    let (mut bounds, side_confidence, accepted_trims, active_blocks) = trim_content_bounds(
        &candidate_image,
        &map,
        &blocks,
        &component_blocks,
        &text.mask,
        &protected_mask,
        garbage,
        calibration,
    );
    // Accepted trims remain outer limits when later crop evidence expands bounds.
    let mut trim_authority = AcceptedTrimAuthority::new(bounds, &accepted_trims, rail_reach);
    let mut rescued_content: Option<PixelBounds> = None;
    let mut structured_expanded_sides: u8 = 0;
    if let Some(body) = bounds {
        if let Some(marks) = detached_running_marks(
            body,
            &artifact_free_binary,
            &candidate_image,
            rejected_strokes,
            calibration,
        ) {
            bounds = union_crop_bounds(bounds, marks, trim_authority);
            rescued_content = union_crop_bounds(rescued_content, marks, trim_authority);
        }
        let printed = rejected_strokes.map(|rejected| artifact_free_binary.subtract(rejected));
        let ink = printed.as_ref().unwrap_or(&artifact_free_binary);
        if let Some(number) = lone_page_numbers(body, ink, calibration) {
            bounds = union_crop_bounds(bounds, number, trim_authority);
            rescued_content = union_crop_bounds(rescued_content, number, trim_authority);
        }
    }
    trim_authority.pin_rail_sides(bounds, rail_reach);
    if let Some(qualification) = early_picture_qualification.as_ref() {
        let before = bounds;
        expand_bounds_for_structured_edge_text(
            &mut bounds,
            qualification.structured_text_edge_sides,
            working.width(),
            working.height(),
            trim_authority,
        );
        if bounds != before {
            structured_expanded_sides |= qualification.structured_text_edge_sides;
        }
    }
    let retained_ink_pixels = blocks
        .iter()
        .filter(|block| block.initialized)
        .map(|block| block.ink_area)
        .sum();
    let ordinary_evidence = crop_evidence_supports_bounds(
        text.summary.ink_pixels,
        retained_ink_pixels,
        analysis_picture_mask,
        working.width(),
        working.height(),
    );
    if !ordinary_evidence
        && !sparse_text_evidence_supports_bounds(
            text.summary.ink_pixels,
            &map,
            &blocks,
            working.width(),
            working.height(),
            calibration,
        )
    {
        bounds = None;
    }
    if let Some(picture_bounds) = early_picture_qualification
        .as_ref()
        .and_then(|qualification| {
            qualification.bounds_excluding_fragmented_artifacts(
                &clustered.crop_artifact_footprints,
                working.width(),
                working.height(),
                calibration,
            )
        })
    {
        bounds = union_crop_bounds(bounds, picture_bounds, trim_authority);
        rescued_content = union_crop_bounds(rescued_content, picture_bounds, trim_authority);
    }
    // The kept-ink census owns this extent. Accepted edge trims still
    // constrain it; shallow ink never acquires picture ownership.
    let filtered_preserved_strokes = preserved_strokes
        .zip(effective_acquisition.as_ref())
        .map(|(mask, acq)| mask.subtract(acq));
    let effective_preserved_strokes = filtered_preserved_strokes.as_ref().or(preserved_strokes);
    if let Some(ink) = effective_preserved_strokes {
        if let Some(strokes) = binary_bounds(ink) {
            bounds = union_crop_bounds(bounds, strokes, trim_authority);
            // Only a fully protected row may reclaim a trimmed edge.
            for y in [0, ink.height() - 1] {
                if ink.count_black_in_row_range(y, 0, ink.width() - 1) == ink.width() {
                    let edge = PixelBounds {
                        top: y,
                        bottom: y,
                        ..strokes
                    };
                    bounds = Some(bounds.map_or(edge, |body| body.union(edge)));
                }
            }
        }
    }
    if bounds.is_some_and(|bounds| is_edge_sliver(bounds, working.width(), working.height())) {
        bounds = None;
    }
    // The body votes at its measured size. Conserving an uncertain mark
    // may enlarge this automatic crop but must not resize other leaves.
    let size_voting_bounds = bounds.and_then(|shipped| {
        let voting = compute_size_voting_bounds(
            shipped,
            &blocks,
            &active_blocks,
            &map,
            &text.mask,
            text.summary.bounds,
            analysis_picture_mask,
            rescued_content,
            structured_expanded_sides,
            effective_preserved_strokes,
            effective_acquisition.as_ref(),
            &clustered.unowned_loose,
            (working.width(), working.height()),
            calibration,
        );
        let conserved = detached
            .into_iter()
            .map(|(mark, _, _)| mark)
            .filter(|&mark| clamp_bounds_inside(mark, shipped) != Some(mark))
            .fold(shipped, PixelBounds::union);
        bounds = Some(conserved);
        (voting != conserved).then_some(voting)
    });
    let diagnostics = ContentDiagnostics {
        side_confidence: ContentSideConfidence {
            left: side_confidence[0],
            top: side_confidence[1],
            right: side_confidence[2],
            bottom: side_confidence[3],
        },
        text_mask: text.summary,
        shipped_bounds: bounds.map(diagnostic_rect),
        size_voting_bounds: size_voting_bounds.map(diagnostic_rect),
        accepted_trims,
        protected_blocks,
    };
    ContentScan::Crop(
        bounds.map(|bounds| {
            Rect::new(
                bounds.left as f64,
                bounds.top as f64,
                bounds.width() as f64,
                bounds.height() as f64,
            )
        }),
        diagnostics,
        binary,
    )
}

/// A folio can be too small to survive despeckling or clustering. On a
/// reduced analysis plane an entire word can become one component. Measure
/// it against the surviving end of the running line on the same rows.
/// This is crop evidence only. Never seed more lines or expand a manual box.
fn detached_running_marks(
    body: PixelBounds,
    ink: &BinaryImage,
    retained: &BinaryImage,
    rejected: Option<&BinaryImage>,
    calibration: PageCalibration,
) -> Option<PixelBounds> {
    let nominal = calibration.nominal_text_height().ceil() as usize;
    let row = |y| retained.count_black_in_row_range(y, body.left, body.right) >= 2 * nominal;
    let mut marks: Option<PixelBounds> = None;
    for bottom in [false, true] {
        let line = (0..body.height()).map(|i| {
            if bottom {
                body.bottom - i
            } else {
                body.top + i
            }
        });
        let mut printed = line.skip_while(|&y| !row(y)).take_while(|&y| row(y));
        let Some(edge) = printed.next() else { continue };
        let height = 1 + printed.count();
        if height < 2 || height > 2 * nominal {
            continue;
        }
        let top = if bottom { edge + 1 - height } else { edge };
        let start = top.saturating_sub(2 * height);
        let end = (top + 3 * height).min(ink.height());
        let strip = |image: &BinaryImage| image.crop_rect(0, start, ink.width(), end - start);
        let mut dropped = strip(ink);
        if let Some(rejected) = rejected {
            dropped = dropped.subtract(&strip(rejected));
        }
        for mark in ComponentMap::from_binary(&dropped).components() {
            let rect = PixelBounds {
                left: mark.left,
                top: start + mark.top,
                right: mark.right,
                bottom: start + mark.bottom,
            };
            if (rect.right < body.left || rect.left > body.right)
                && rect.top < top + height
                && rect.bottom >= top
                && rect.height() >= height.div_ceil(2).max(2)
                && rect.height() <= 2 * height
                && (2..=4 * rect.height()).contains(&rect.width())
                && mark.area >= 2 * rect.height()
                // Only complete components inside the strip. The ordinary
                // scanner-edge allowance can span a whole reduced glyph.
                && mark.left > 0
                && mark.right + 1 < dropped.width()
                && mark.top > 0
                && mark.bottom + 1 < dropped.height()
            {
                marks = Some(marks.map_or(rect, |current| current.union(rect)));
            }
        }
    }
    marks
}

/// A page number standing alone above or below the text is content, though
/// one figure can weigh too little for the block rules. It is made of this
/// page's print, characters of its height and stroke, and it stands on the
/// axis of the text or on one of its outer edges. Dust of a figure's size is
/// a solid dot, or stands anywhere.
/// This is crop evidence only, like [`detached_running_marks`].
fn lone_page_numbers(
    body: PixelBounds,
    ink: &BinaryImage,
    calibration: PageCalibration,
) -> Option<PixelBounds> {
    // Without measured print there is nothing to compare a mark with.
    if !calibration.valid {
        return None;
    }
    let nominal = calibration.nominal_text_height();
    let (group_x, group_y) = calibration.content_dilation();
    let (reach, _) = calibration.content_block_gaps();
    let tolerance = 2.0 * nominal;
    let widest = (8.0 * nominal) as usize;
    let above = body.top.saturating_sub(reach)..body.top;
    let below = body.bottom + 1..(body.bottom + 1 + reach).min(ink.height());
    let mut marks: Option<PixelBounds> = None;
    for rows in [above, below].into_iter().filter(|rows| !rows.is_empty()) {
        let strip = ink.crop_rect(0, rows.start, ink.width(), rows.len());
        let map = ComponentMap::from_binary(&strip);
        let radii = map.maximum_inscribed_radius_squared(&strip);
        let groups = ComponentMap::from_binary(&dilate(&strip, group_x, group_y));
        let mut numbers: Vec<Option<PixelBounds>> = vec![None; groups.components().len() + 1];
        let mut foreign = vec![false; numbers.len()];
        let mut figures = vec![false; numbers.len()];
        for component in map.components() {
            let group = content_block_label(&map, component, &groups);
            let rect = PixelBounds {
                left: component.left,
                top: rows.start + component.top,
                right: component.right,
                bottom: rows.start + component.bottom,
            };
            let stroke = f64::from(radii[component.label as usize]).sqrt();
            // Twice the page's usual stroke is still a figure, never a dot.
            let printed = stroke < calibration.stroke_width_px;
            let glyph = heading_glyph_like(component, nominal);
            // A dot of an "i" or a dash belongs to the number beside it.
            foreign[group] |= !printed
                || (!glyph && rect.height() as f64 > nominal)
                || component.left == 0
                || component.right + 1 == strip.width()
                || component.top == 0
                || component.bottom + 1 == strip.height();
            figures[group] |= glyph && component.area >= 2 * rect.height();
            numbers[group] = Some(numbers[group].map_or(rect, |number| number.union(rect)));
        }
        for ((number, foreign), figure) in numbers.into_iter().zip(foreign).zip(figures) {
            let Some(number) = number.filter(|_| figure && !foreign) else {
                continue;
            };
            let offsets = [
                (number.left + number.right).abs_diff(body.left + body.right) as f64 / 2.0,
                number.left.abs_diff(body.left) as f64,
                number.right.abs_diff(body.right) as f64,
            ];
            if number.width() <= widest
                && number.height() as f64 <= 4.0 * nominal
                && offsets.into_iter().any(|offset| offset <= tolerance)
            {
                marks = Some(marks.map_or(number, |current| current.union(number)));
            }
        }
    }
    marks
}

/// Fold shadows, rails and dust cannot establish a crop without page ink.
/// Below both floors, emit the full leaf. Text's floor sits an order of
/// magnitude below the sparsest prose page; line art uses retained block ink.
const CROP_TEXT_EVIDENCE_MINIMUM_FRACTION: f64 = 0.0005;
/// Above blank-leaf shadow fragments (0.47 per mille), below the sparsest
/// pinned ruled page (28 per mille).
const CROP_RETAINED_INK_MINIMUM_FRACTION: f64 = 0.002;

fn crop_evidence_supports_bounds(
    text_ink_pixels: usize,
    retained_ink_pixels: usize,
    picture_mask: Option<&BinaryImage>,
    width: usize,
    height: usize,
) -> bool {
    let picture_area = picture_mask.map_or(0, |mask| mask.count_black());
    let area = width.saturating_mul(height) as f64;
    let text_evidence = text_ink_pixels.saturating_add(picture_area) as f64
        >= area * CROP_TEXT_EVIDENCE_MINIMUM_FRACTION;
    let ink_evidence = retained_ink_pixels as f64 >= area * CROP_RETAINED_INK_MINIMUM_FRACTION;
    text_evidence || ink_evidence
}

/// A folio or short running mark can be genuine page content while remaining
/// below every page-wide ink-density floor. Admit that case only when all of
/// the retained evidence is one compact, internally recognized text block.
/// Requiring multiple glyph components and a majority of the block's ink in
/// the text mask keeps isolated dust and blank-leaf fold fragments on the
/// conservative no-crop path.
fn sparse_text_evidence_supports_bounds(
    text_ink_pixels: usize,
    map: &ComponentMap,
    blocks: &[BlockStats],
    width: usize,
    height: usize,
    calibration: PageCalibration,
) -> bool {
    let mut retained = blocks.iter().filter(|block| block.initialized);
    let Some(block) = retained.next() else {
        return false;
    };
    if retained.next().is_some()
        || !(block.text_evidence || block.heading_evidence)
        || !(2..=16).contains(&block.component_count)
        || block.ink_area <= block.component_count.saturating_mul(16)
        || text_ink_pixels.saturating_mul(2) < block.ink_area
        || block.width().saturating_mul(3) > width
        || block.height().saturating_mul(3) > height
    {
        return false;
    }
    let nominal_height = heading_nominal_glyph_height(calibration);
    let components = map.components();
    let glyph_like_components = block
        .labels
        .iter()
        .filter_map(|&label| {
            label
                .checked_sub(1)
                .and_then(|index| components.get(index as usize))
                .filter(|component| component.label == label)
        })
        .filter(|component| heading_glyph_like(component, nominal_height))
        .count();
    glyph_like_components == block.component_count
}

/// A page never prints a column narrower than a margin, so a box that thin
/// against a leaf edge is the fold shadow or the scanner rail wearing the
/// crop's authority. Withdrawing it costs the crop, never a pixel.
const CROP_SLIVER_MAXIMUM_FRACTION: f64 = 0.05;

fn is_edge_sliver(bounds: PixelBounds, width: usize, height: usize) -> bool {
    let horizontal_margin = (width as f64 * CROP_SLIVER_MAXIMUM_FRACTION) as usize;
    let vertical_margin = (height as f64 * CROP_SLIVER_MAXIMUM_FRACTION) as usize;
    let narrow = bounds.width() <= horizontal_margin
        && (bounds.left <= horizontal_margin || bounds.right + horizontal_margin >= width);
    let short = bounds.height() <= vertical_margin
        && (bounds.top <= vertical_margin || bounds.bottom + vertical_margin >= height);
    narrow || short
}

fn component_center(component: &Component) -> (usize, usize) {
    (
        (component.left + component.right) / 2,
        (component.top + component.bottom) / 2,
    )
}

/// Uniform grid over component centres, bucketed at exactly the neighbourhood
/// extent. The neighbour test is a box test of half-extent `(neighborhood_x,
/// neighborhood_y)`, so with that cell size every match lies in the 3x3 cell
/// block around the query cell: the counts are exact, not approximate, and the
/// scan stops being quadratic in the component count.
struct ComponentCenterGrid {
    neighborhood_x: usize,
    neighborhood_y: usize,
    columns: usize,
    rows: usize,
    cell_starts: Vec<u32>,
    entries: Vec<u32>,
}

impl ComponentCenterGrid {
    fn build(components: &[Component], neighborhood_x: usize, neighborhood_y: usize) -> Self {
        let cell_width = neighborhood_x.max(1);
        let cell_height = neighborhood_y.max(1);
        let mut columns = 1;
        let mut rows = 1;
        let mut placements = Vec::with_capacity(components.len());
        for component in components {
            let (center_x, center_y) = component_center(component);
            let column = center_x / cell_width;
            let row = center_y / cell_height;
            columns = columns.max(column + 1);
            rows = rows.max(row + 1);
            placements.push((column, row));
        }
        let mut cell_starts = vec![0u32; columns * rows + 1];
        for &(column, row) in &placements {
            cell_starts[row * columns + column + 1] += 1;
        }
        for cell in 1..cell_starts.len() {
            cell_starts[cell] += cell_starts[cell - 1];
        }
        let mut cursors = cell_starts.clone();
        let mut entries = vec![0u32; components.len()];
        for (index, &(column, row)) in placements.iter().enumerate() {
            let cell = row * columns + column;
            entries[cursors[cell] as usize] = index as u32;
            cursors[cell] += 1;
        }
        Self {
            neighborhood_x,
            neighborhood_y,
            columns,
            rows,
            cell_starts,
            entries,
        }
    }

    fn neighbor_count(&self, components: &[Component], index: usize) -> usize {
        let component = &components[index];
        let (center_x, center_y) = component_center(component);
        let column = center_x / self.neighborhood_x.max(1);
        let row = center_y / self.neighborhood_y.max(1);
        let mut nearby = 0;
        for cell_row in row.saturating_sub(1)..=(row + 1).min(self.rows - 1) {
            for cell_column in column.saturating_sub(1)..=(column + 1).min(self.columns - 1) {
                let cell = cell_row * self.columns + cell_column;
                let occupants = &self.entries
                    [self.cell_starts[cell] as usize..self.cell_starts[cell + 1] as usize];
                for &entry in occupants {
                    let other = &components[entry as usize];
                    if other.label == component.label {
                        continue;
                    }
                    let (other_x, other_y) = component_center(other);
                    if center_x.abs_diff(other_x) <= self.neighborhood_x
                        && center_y.abs_diff(other_y) <= self.neighborhood_y
                    {
                        nearby += 1;
                    }
                }
            }
        }
        nearby
    }
}

#[derive(Clone, Copy)]
struct ContentCandidate<'a> {
    component: &'a Component,
    grayscale_supported: bool,
    picture_mask_overlap_pixels: usize,
}

#[derive(Clone, Debug, Default)]
struct BlockStats {
    component_count: usize,
    ink_area: usize,
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
    initialized: bool,
    grayscale_supported: bool,
    picture_mask_overlap_pixels: usize,
    heading_evidence: bool,
    text_evidence: bool,
    labels: Vec<u32>,
}

impl BlockStats {
    fn protected(&self, calibration: PageCalibration) -> bool {
        self.grayscale_supported
            || self.picture_mask_overlap_pixels
                >= calibration.content_minimum_picture_overlap_pixels()
            || self.heading_evidence
            || self.text_evidence
    }

    fn width(&self) -> usize {
        self.right - self.left + 1
    }

    fn height(&self) -> usize {
        self.bottom - self.top + 1
    }
}

// Dilation contains every source pixel, but need not fill a component's hollow center.
fn content_block_label(map: &ComponentMap, component: &Component, blocks: &ComponentMap) -> usize {
    let x = (component.left..=component.right)
        .find(|&x| map.label_at(x, component.top) == component.label)
        .expect("a component occupies its top row");
    blocks.label_at(x, component.top) as usize
}

fn cluster_content_blocks(
    map: &ComponentMap,
    candidates: &[ContentCandidate<'_>],
    picture_mask: Option<&BinaryImage>,
    acquisition_owned: Option<&[bool]>,
    distance_peaks: &[(usize, usize)],
    calibration: PageCalibration,
    judge_marks: bool,
) -> ClusteredContent {
    let print = judge_marks
        .then(|| PagePrint::read(map, candidates, calibration))
        .flatten();
    let raw_loose = match &print {
        Some(print) => loose_marks(map, print, calibration),
        None => LooseMarks::empty(map.components().len() + 1),
    };
    let mut loose = vec![false; map.components().len() + 1];
    if let Some(owned) = acquisition_owned {
        for (label, flag) in loose.iter_mut().enumerate() {
            *flag = (raw_loose.scattered[label] || raw_loose.leaf_edge[label])
                && owned.get(label).copied().unwrap_or(false);
        }
    }
    let mut candidate_labels = vec![false; map.components().len() + 1];
    for candidate in candidates {
        let label = candidate.component.label as usize;
        candidate_labels[label] = !loose[label];
    }
    let candidate_image = map.retain(|component| candidate_labels[component.label as usize]);
    let (dilation_x, dilation_y) = calibration.content_dilation();
    let block_map = ComponentMap::from_binary(&dilate(&candidate_image, dilation_x, dilation_y));
    let mut blocks = vec![BlockStats::default(); block_map.components().len() + 1];
    let mut component_blocks = vec![0usize; map.components().len() + 1];
    for candidate in candidates {
        let component = candidate.component;
        if loose[component.label as usize] {
            continue;
        }
        let block_label = content_block_label(map, component, &block_map);
        component_blocks[component.label as usize] = block_label;
        let block = &mut blocks[block_label];
        if !block.initialized {
            block.left = component.left;
            block.top = component.top;
            block.right = component.right;
            block.bottom = component.bottom;
            block.initialized = true;
        } else {
            block.left = block.left.min(component.left);
            block.top = block.top.min(component.top);
            block.right = block.right.max(component.right);
            block.bottom = block.bottom.max(component.bottom);
        }
        block.component_count += 1;
        block.ink_area += component.area;
        block.grayscale_supported |= candidate.grayscale_supported;
        block.picture_mask_overlap_pixels += candidate.picture_mask_overlap_pixels;
        block.labels.push(component.label);
    }
    annotate_picture_overlap(&mut blocks, picture_mask);
    // Text-line evidence has to exist before retention, not after it. Retention
    // decides which components survive into the block set that later grows the
    // text mask, so a block judged only by relative ink mass — a footnote
    // paragraph under a full page of body text — was deleted before it could
    // ever prove it was text, and the crop bound followed the deletion.
    let text_lines = build_text_line_mask(&candidate_image, &blocks, distance_peaks, calibration);
    annotate_text_evidence(
        map,
        &component_blocks,
        &mut blocks,
        &text_lines.mask,
        calibration,
    );
    let fragmented_edge_continuations = blocks
        .iter()
        .map(|block| {
            fragmented_edge_continuation_sides(
                block,
                block_map.width(),
                block_map.height(),
                calibration,
            )
        })
        .collect::<Vec<_>>();
    let maximum_area = blocks
        .iter()
        .zip(&fragmented_edge_continuations)
        .filter(|(_, &edge_continuation)| edge_continuation == 0)
        .map(|(block, _)| block.ink_area)
        .max()
        .unwrap_or(0);
    let maximum_count = blocks
        .iter()
        .zip(&fragmented_edge_continuations)
        .filter(|(_, &edge_continuation)| edge_continuation == 0)
        .map(|(block, _)| block.component_count)
        .max()
        .unwrap_or(0);
    let minimum_block_area = calibration.content_min_block_area();
    let dominant = blocks
        .iter()
        .zip(&fragmented_edge_continuations)
        .map(|(block, &edge_continuation)| {
            block.initialized
                && edge_continuation == 0
                && (block.protected(calibration)
                    || block.ink_area >= (maximum_area / 12).max(minimum_block_area)
                    || block.component_count >= (maximum_count / 8).max(3))
        })
        .collect::<Vec<_>>();
    // Running heads, folio lines and chapter ornaments sit above the whole
    // text column, and on chapter openers the whitespace below them exceeds
    // any marginalia gap (16.8-38.8 mm measured against pages 208/339/360
    // of the calibration book) because the only block in between — the
    // chapter heading — is not yet protected at this stage. Positional
    // evidence identifies this furniture directly: a band above the primary
    // block, sharing its horizontal extent, at least half its width, and
    // reaching below the outer 1/20 scanner-junk frame is page content no
    // matter how far the body starts.
    let primary_block = dominant
        .iter()
        .enumerate()
        .filter(|&(_, &is_dominant)| is_dominant)
        .map(|(label, _)| &blocks[label])
        .filter(|block| block.initialized)
        .max_by_key(|block| block.ink_area);
    let frame_band_bottom = block_map.height() / 20;
    let mark_kinds = match &print {
        Some(print) => classify_block_marks(
            map,
            print,
            &component_blocks,
            &blocks,
            acquisition_owned,
            (block_map.width(), block_map.height()),
            calibration,
        ),
        None => vec![BlockMarks::Ordinary; blocks.len()],
    };
    let mut kept_blocks = blocks
        .iter()
        .enumerate()
        .map(|(label, block)| {
            let top_furniture = primary_block.is_some_and(|primary| {
                block.bottom < primary.top
                    && block.bottom >= frame_band_bottom
                    && axis_gap(block.left, block.right, primary.left, primary.right) == 0
                    && block.width().saturating_mul(2) >= primary.width()
            });
            block.initialized
                && fragmented_edge_continuations[label] == 0
                && mark_kinds[label] != BlockMarks::RasterEnd
                && (dominant[label] || top_furniture)
        })
        .collect::<Vec<_>>();
    // Pale print breaks into one small block per line, so a headline may stand
    // within reach of the next line only, not of a dominant block. A kept line
    // of print supports its neighbors in turn; loose marks never do.
    let mut supporters = (0..blocks.len())
        .filter(|&label| {
            kept_blocks[label] && (dominant[label] || mark_kinds[label] == BlockMarks::PrintedLine)
        })
        .collect::<Vec<_>>();
    while let Some(supporter) = supporters.pop() {
        for (label, block) in blocks.iter().enumerate() {
            if kept_blocks[label]
                || !block.initialized
                || block.ink_area < 4
                || fragmented_edge_continuations[label] != 0
                || mark_kinds[label] == BlockMarks::RasterEnd
                || !block_is_supported_outlier(
                    block,
                    &blocks[supporter],
                    mark_kinds[label],
                    calibration,
                )
            {
                continue;
            }
            kept_blocks[label] = true;
            if mark_kinds[label] == BlockMarks::PrintedLine {
                supporters.push(label);
            }
        }
    }
    let mut retained = vec![false; map.components().len() + 1];
    let mut all_candidates_retained = true;
    for candidate in candidates {
        let label = candidate.component.label as usize;
        let keep = kept_blocks[component_blocks[label]];
        retained[label] = keep;
        all_candidates_retained &= keep;
    }
    let crop_artifact_footprints = blocks
        .iter()
        .zip(&fragmented_edge_continuations)
        .filter(|(block, &sides)| block.initialized && sides != 0)
        .map(|(block, &sides)| {
            (
                PixelBounds {
                    left: block.left,
                    top: block.top,
                    right: block.right,
                    bottom: block.bottom,
                },
                sides,
            )
        })
        .collect::<Vec<_>>();
    ClusteredContent {
        retained,
        crop_artifact_footprints,
        fragmented_edge_continuations,
        all_candidates_retained,
        blocks,
        component_blocks,
        candidate_image,
        text_lines,
        unowned_loose: raw_loose,
    }
}

/// What a content block can vouch for, judged by the size of its marks against
/// the page's own print.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BlockMarks {
    /// Several glyph-sized marks. Such a line vouches for the line beside it.
    PrintedLine,
    /// It may be print, but it vouches for nothing: a folio, a rule, a word.
    Ordinary,
    /// Off the lines of print, and less ink than the stem of a letter, or one or
    /// two marks below a letter's height. Print of that size, a signature or a note sign, stands close to
    /// its text.
    Small,
    /// A dark strip or corner at the end of the raster.
    RasterEnd,
}

pub(crate) fn is_glyph_sized(component: &Component, nominal_height: f64) -> bool {
    let width = (component.right - component.left + 1) as f64;
    let height = (component.bottom - component.top + 1) as f64;
    height >= 0.6 * nominal_height && height <= 4.0 * nominal_height && width <= 4.0 * height
}

fn classify_block_marks(
    map: &ComponentMap,
    print: &PagePrint,
    component_blocks: &[usize],
    blocks: &[BlockStats],
    acquisition_owned: Option<&[bool]>,
    (page_width, page_height): (usize, usize),
    calibration: PageCalibration,
) -> Vec<BlockMarks> {
    const PRINTED_LINE_GLYPHS: usize = 5;
    let nominal = calibration.small_mark_text_height();
    let edge_strip = (1.25 * nominal).round() as usize;
    let mut glyphs = vec![0usize; blocks.len()];
    let mut on_a_line = vec![false; blocks.len()];
    for component in map.components() {
        let block = component_blocks[component.label as usize];
        glyphs[block] += usize::from(is_glyph_sized(component, nominal));
        on_a_line[block] |= print.is_level_with_a_line(component);
    }
    let block_acquisition_owned = |block: &BlockStats| {
        acquisition_owned.is_some_and(|owned| {
            !block.labels.is_empty()
                && block
                    .labels
                    .iter()
                    .all(|&label| owned.get(label as usize).copied().unwrap_or(false))
        })
    };
    blocks
        .iter()
        .zip(glyphs)
        .zip(on_a_line)
        .map(|((block, glyphs), on_a_line)| {
            if !block.initialized || block.picture_mask_overlap_pixels > 0 {
                return BlockMarks::Ordinary;
            }
            let (width, height) = (block.width(), block.height());
            let above_or_below = block.bottom < edge_strip || block.top + edge_strip >= page_height;
            let beside = block.right < edge_strip || block.left + edge_strip >= page_width;
            let strip = (above_or_below && width >= 4 * height) || (beside && height >= 4 * width);
            // A bar along the whole edge is left to the artifact trim, which
            // also keeps pictures from bringing that side back.
            let short = 2 * width < page_width && 2 * height < page_height;
            let reaches_corner = (block.top < edge_strip
                || block.bottom + edge_strip >= page_height)
                && block.bottom.min(page_height - 1 - block.top) < page_height / 12;
            let dark_corner =
                reaches_corner && glyphs <= 1 && width.max(height) as f64 >= 2.0 * nominal;
            let thin_strip = strip && (width.min(height) as f64) < 0.85 * nominal && glyphs < 3;
            if short && (thin_strip || dark_corner) && block_acquisition_owned(block) {
                BlockMarks::RasterEnd
            } else if glyphs >= PRINTED_LINE_GLYPHS {
                BlockMarks::PrintedLine
            } else if !on_a_line
                && ((block.ink_area as f64) < nominal * calibration.stroke_width_px
                    || (block.component_count <= 2 && (width.max(height) as f64) < 0.85 * nominal))
            {
                BlockMarks::Small
            } else {
                BlockMarks::Ordinary
            }
        })
        .collect()
}

/// Dots that run level across the page join an entry to its page number.
fn dot_leader_rows(
    map: &ComponentMap,
    detached: &BinaryImage,
    marks: &[(&Component, usize)],
    nominal_height: f64,
) -> Vec<bool> {
    const FEWEST_DOTS: usize = 5;
    let rows = ComponentMap::from_binary(&dilate(
        detached,
        (1.5 * nominal_height).round() as usize,
        0,
    ));
    let row_of = |component: &Component| content_block_label(map, component, &rows);
    let mut dots = vec![0usize; rows.components().len() + 1];
    for &(component, _) in marks {
        dots[row_of(component)] += 1;
    }
    let mut leaders = vec![false; map.components().len() + 1];
    for &(component, _) in marks {
        let row = row_of(component);
        let extent = &rows.components()[row - 1];
        leaders[component.label as usize] = dots[row] >= FEWEST_DOTS
            && (extent.bottom - extent.top + 1) as f64 <= 0.6 * nominal_height;
    }
    leaders
}

/// The broken hairline a scanner leaves along the edge of a leaf: fragments on
/// one upright line down the page. Small signs in a margin can stand like that
/// too, but level with the lines of print. An edge runs on between the lines.
struct LeafEdges {
    fragment_columns: Vec<Option<LeafEdgeColumn>>,
    widest: usize,
    minimum_extent: f64,
}

#[derive(Clone, Copy)]
struct LeafEdgeColumn {
    fragments: usize,
    between_rows: usize,
    top: usize,
    bottom: usize,
    right: usize,
}

impl LeafEdges {
    fn build<'a>(
        hairlines: impl Iterator<Item = &'a Component>,
        ink_on_lines: &[usize],
        width: usize,
        nominal_height: f64,
    ) -> Self {
        let mut fragment_columns = vec![None; width];
        let mut widest = 0;
        for component in hairlines {
            widest = widest.max(component.right - component.left + 1);
            let column = fragment_columns[component.left].get_or_insert(LeafEdgeColumn {
                fragments: 0,
                between_rows: 0,
                top: component.top,
                bottom: component.bottom,
                right: component.right,
            });
            let ink_between_rows = component.area - ink_on_lines[component.label as usize];
            column.fragments += 1;
            column.between_rows += usize::from(4 * ink_between_rows >= component.area);
            column.top = column.top.min(component.top);
            column.bottom = column.bottom.max(component.bottom);
            column.right = column.right.max(component.right);
        }
        Self {
            fragment_columns,
            widest,
            minimum_extent: 4.0 * nominal_height,
        }
    }

    fn owns(&self, left: usize, right: usize) -> bool {
        let first = left.saturating_sub(self.widest + 1);
        let last = (right + 2).min(self.fragment_columns.len() - 1);
        let columns = self.fragment_columns[first..=last]
            .iter()
            .flatten()
            .filter(|column| column.right + 2 >= left);
        let (mut fragments, mut between_rows, mut top, mut bottom) = (0, 0, usize::MAX, 0);
        for column in columns {
            fragments += column.fragments;
            between_rows += column.between_rows;
            top = top.min(column.top);
            bottom = bottom.max(column.bottom);
        }
        fragments >= 3
            && between_rows >= 2
            && 2 * between_rows >= fragments
            && bottom.saturating_sub(top) as f64 + 1.0 >= self.minimum_extent
    }
}

fn is_hairline(component: &Component, nominal_height: f64) -> bool {
    (component.right - component.left + 1) as f64 <= 0.35 * nominal_height
}

/// The least ink a letter leaves: a stem 0.6 of its height.
fn letter_stem_area(calibration: PageCalibration) -> f64 {
    0.6 * calibration.small_mark_text_height() * calibration.stroke_width_px
}

/// The page's own print, which tells where a lone mark may be print too.
struct PagePrint {
    letters: Vec<bool>,
    /// Specks and hairlines, which are no letters by themselves.
    small: Vec<bool>,
    /// Pixels of each mark that lie on a line of print, or beside one.
    ink_on_lines: Vec<usize>,
}

impl PagePrint {
    fn read(
        map: &ComponentMap,
        candidates: &[ContentCandidate<'_>],
        calibration: PageCalibration,
    ) -> Option<Self> {
        const FEWEST_LETTERS_OF_A_WORD: usize = 3;
        let nominal = calibration.small_mark_text_height();
        let stem_area = letter_stem_area(calibration);
        let mut letters = vec![false; map.components().len() + 1];
        let mut small = vec![false; map.components().len() + 1];
        for candidate in candidates {
            let component = candidate.component;
            if candidate.picture_mask_overlap_pixels > 0 {
                continue;
            }
            let side =
                (component.right - component.left + 1).max(component.bottom - component.top + 1);
            let speck = (side as f64) < 0.6 * nominal || (component.area as f64) < stem_area;
            let is_small = speck || is_hairline(component, nominal);
            letters[component.label as usize] = !is_small;
            small[component.label as usize] = is_small;
        }
        // A line of print holds words. A blot or a bar down the page makes none,
        // and neither does the edge of a leaf. Thin strokes side by side do.
        let may_be_letter = |component: &Component| {
            let label = component.label as usize;
            let height = (component.bottom - component.top + 1) as f64;
            let width = (component.right - component.left + 1) as f64;
            // A letter of a large headline is broad, a bar is not.
            let of_a_headline = height <= 3.0 * width && height <= map.height() as f64 / 8.0;
            (height <= 4.0 * nominal || of_a_headline)
                && (letters[label]
                    || (small[label]
                        && height >= 0.6 * nominal
                        && component.area as f64 >= stem_area))
        };
        let reach = (1.25 * nominal).round() as usize;
        let words = ComponentMap::from_binary(&dilate(&map.retain(may_be_letter), reach, 0));
        let word_marks = map
            .components()
            .iter()
            .filter(|component| may_be_letter(component))
            .map(|component| (component.label, content_block_label(map, component, &words)))
            .collect::<Vec<_>>();
        let mut letters_in_word = vec![0usize; words.components().len() + 1];
        for &(_, word) in &word_marks {
            letters_in_word[word] += 1;
        }
        let mut in_word = vec![false; map.components().len() + 1];
        for (label, word) in word_marks {
            let extent = &words.components()[word - 1];
            let width = (extent.right - extent.left + 1).saturating_sub(2 * reach);
            if letters_in_word[word] >= FEWEST_LETTERS_OF_A_WORD && width as f64 >= nominal {
                in_word[label as usize] = true;
                letters[label as usize] = true;
                small[label as usize] = false;
            }
        }
        let line_letters = map.retain(|component| in_word[component.label as usize]);
        // Without a line of print there is nothing to judge a mark against.
        if line_letters.count_black() == 0 {
            return None;
        }
        // The lines reach on into the margins, and a large headline to the
        // accents over and under its letters.
        let height = |component: &Component| component.bottom - component.top + 1;
        let headlines = map.retain(|component| {
            in_word[component.label as usize] && height(component) as f64 > 4.0 * nominal
        });
        let tallest = map
            .components()
            .iter()
            .filter(|component| in_word[component.label as usize])
            .map(height)
            .max()
            .unwrap_or(0);
        let lines =
            dilate(&line_letters, map.width() / 4, 0).or(&dilate(&headlines, 0, tallest / 2));
        Some(Self {
            letters,
            small,
            ink_on_lines: map.mask_counts_by_component(&lines),
        })
    }

    fn is_level_with_a_line(&self, component: &Component) -> bool {
        self.ink_on_lines[component.label as usize] > 0
    }
}

/// Marks that stand away from every letter and show that they are no print: lone
/// specks and sparse dust off the lines, and the broken hairline a scanner leaves
/// along the edge of a leaf. The clustering below joins ink up to 6 mm apart, so
/// one of these would otherwise move the edge of a text block. In doubt a mark is
/// print: one level with a line always stays, as do an accent or a dot leader
/// beside its letters, and the dense fragments of a pale word that broke up.
struct LooseMarks {
    scattered: Vec<bool>,
    leaf_edge: Vec<bool>,
}

impl LooseMarks {
    fn empty(len: usize) -> Self {
        Self {
            scattered: vec![false; len],
            leaf_edge: vec![false; len],
        }
    }
}

fn loose_marks(map: &ComponentMap, print: &PagePrint, calibration: PageCalibration) -> LooseMarks {
    const FEWEST_FRAGMENTS_OF_A_WORD: usize = 6;
    const FEWEST_PEN_STROKES: usize = 4;
    let nominal = calibration.small_mark_text_height();
    let stem_area = letter_stem_area(calibration);
    let hairline = |component: &Component| is_hairline(component, nominal);
    let small = &print.small;
    let reach = (1.25 * nominal).round() as usize;
    let near_letters = map.mask_counts_by_component(&dilate(
        &map.retain(|component| print.letters[component.label as usize]),
        reach,
        reach,
    ));
    let stands_alone = |component: &Component| {
        let label = component.label as usize;
        small[label] && near_letters[label] == 0
    };
    let detached = map.retain(stands_alone);
    let mut result = LooseMarks::empty(map.components().len() + 1);
    if detached.count_black() == 0 {
        return result;
    }
    let groups = ComponentMap::from_binary(&dilate(&detached, reach, reach));
    let marks = map
        .components()
        .iter()
        .filter(|component| stands_alone(component))
        .map(|component| (component, content_block_label(map, component, &groups)))
        .collect::<Vec<_>>();
    let leaders = dot_leader_rows(map, &detached, &marks, nominal);
    let mut group_stats = vec![(0usize, 0usize, 0usize, false); groups.components().len() + 1];
    for &(component, group) in &marks {
        let (count, area, strokes, upright) = &mut group_stats[group];
        let side = (component.right - component.left).max(component.bottom - component.top) + 1;
        *count += 1;
        *area += component.area;
        *strokes += usize::from(side as f64 >= 0.6 * nominal);
        *upright |= hairline(component)
            && (component.bottom - component.top + 1) as f64 >= 0.6 * nominal
            && component.area as f64 >= stem_area;
    }
    let leaf_edges = LeafEdges::build(
        marks
            .iter()
            .map(|&(component, _)| component)
            .filter(|component| hairline(component)),
        &print.ink_on_lines,
        map.width(),
        nominal,
    );
    for &(component, group) in &marks {
        let (count, area, strokes, upright) = group_stats[group];
        let extent = &groups.components()[group - 1];
        let box_area = (extent.right - extent.left + 1)
            .saturating_sub(2 * reach)
            .max(1)
            * (extent.bottom - extent.top + 1)
                .saturating_sub(2 * reach)
                .max(1);
        // A pencilled note is as thin as dust, but its strokes are letter-tall.
        let scattered = !upright
            && strokes < FEWEST_PEN_STROKES
            && (count < FEWEST_FRAGMENTS_OF_A_WORD || area * 20 < box_area);
        let on_leaf_edge = hairline(component) && leaf_edges.owns(component.left, component.right);
        // Level with a line, a lone mark may be a sign or a full stop.
        let off_rows = !print.is_level_with_a_line(component);
        let label = component.label as usize;
        if !leaders[label] {
            result.scattered[label] = scattered && off_rows;
            result.leaf_edge[label] = on_leaf_edge;
        }
    }
    result
}

struct ClusteredContent {
    retained: Vec<bool>,
    crop_artifact_footprints: Vec<(PixelBounds, u8)>,
    fragmented_edge_continuations: Vec<u8>,
    all_candidates_retained: bool,
    blocks: Vec<BlockStats>,
    component_blocks: Vec<usize>,
    candidate_image: BinaryImage,
    text_lines: TextLineMask,
    unowned_loose: LooseMarks,
}

const CROP_ARTIFACT_LEFT: u8 = 1;
const CROP_ARTIFACT_TOP: u8 = 2;
const CROP_ARTIFACT_RIGHT: u8 = 4;
const CROP_ARTIFACT_BOTTOM: u8 = 8;

/// After the outer 1/40 border mask is subtracted, a broad gutter shadow can
/// survive as hundreds of tiny fragments just inside that clipped zone. The
/// fragments cluster into a "dominant" block despite carrying no authored
/// structure, and its end pieces pin the crop to the top and bottom edges.
///
/// Reject only a fragmented block that is wholly inside an outer 1/8 corridor
/// and attached to the orthogonal page frame. Real marginalia does not usually
/// touch that frame, while clipped running furniture spans beyond the narrow
/// corridor. The calibrated per-component area guard preserves glyph-bearing
/// edge blocks even when their geometry is unusual.
fn fragmented_edge_continuation_sides(
    block: &BlockStats,
    page_width: usize,
    page_height: usize,
    calibration: PageCalibration,
) -> u8 {
    if !block.initialized || block.component_count < 3 {
        return 0;
    }
    let horizontal_corridor = page_width.div_ceil(8).max(1);
    let vertical_corridor = page_height.div_ceil(8).max(1);
    let attached_to_horizontal_frame = block.top == 0 || block.bottom + 1 == page_height;
    let attached_to_vertical_frame = block.left == 0 || block.right + 1 == page_width;
    let nominal_height = calibration.nominal_text_height();
    let maximum_fragment_area = (0.06 * nominal_height * nominal_height).round().max(4.0) as usize;
    if block.ink_area > block.component_count.saturating_mul(maximum_fragment_area) {
        return 0;
    }
    let mut sides = 0;
    if attached_to_horizontal_frame && block.right < horizontal_corridor {
        sides |= CROP_ARTIFACT_LEFT;
    }
    if attached_to_vertical_frame && block.bottom < vertical_corridor {
        sides |= CROP_ARTIFACT_TOP;
    }
    if attached_to_horizontal_frame && block.left.saturating_add(horizontal_corridor) >= page_width
    {
        sides |= CROP_ARTIFACT_RIGHT;
    }
    if attached_to_vertical_frame && block.top.saturating_add(vertical_corridor) >= page_height {
        sides |= CROP_ARTIFACT_BOTTOM;
    }
    sides
}

struct RetainedCropPicture {
    bounds: PixelBounds,
    manually_authoritative: bool,
}

struct CropPictureQualification {
    included: BinaryImage,
    excluded: BinaryImage,
    structured_text: BinaryImage,
    structured_text_edge_sides: u8,
    retained: Vec<RetainedCropPicture>,
}

impl CropPictureQualification {
    fn bounds_excluding_fragmented_artifacts(
        &self,
        crop_artifact_footprints: &[(PixelBounds, u8)],
        width: usize,
        height: usize,
        calibration: PageCalibration,
    ) -> Option<PixelBounds> {
        let nominal_height = calibration.nominal_text_height();
        // Picture masks deliberately grow around tonal regions. Exclude a
        // non-manual picture piece only when it stays inside the outer corridor
        // AND locally intersects an actual fragmented edge-continuation
        // footprint on that side — never via a side-wide ban that would drop an
        // unrelated marginal illustration or stamp elsewhere along the same edge.
        let picture_growth = (3.0 * nominal_height).round() as usize;
        let horizontal_corridor = width.div_ceil(8).saturating_add(picture_growth).max(1);
        let vertical_corridor = height.div_ceil(8).saturating_add(picture_growth).max(1);
        let local_reach = (nominal_height * 0.5).round().max(2.0) as usize;
        self.retained
            .iter()
            .filter(|piece| {
                if piece.manually_authoritative {
                    return true;
                }
                let matches_footprint =
                    crop_artifact_footprints.iter().any(|&(footprint, sides)| {
                        let in_corridor = (sides & CROP_ARTIFACT_LEFT != 0
                            && piece.bounds.right < horizontal_corridor)
                            || (sides & CROP_ARTIFACT_TOP != 0
                                && piece.bounds.bottom < vertical_corridor)
                            || (sides & CROP_ARTIFACT_RIGHT != 0
                                && piece.bounds.left.saturating_add(horizontal_corridor) >= width)
                            || (sides & CROP_ARTIFACT_BOTTOM != 0
                                && piece.bounds.top.saturating_add(vertical_corridor) >= height);
                        in_corridor
                            && axis_gap(
                                piece.bounds.left,
                                piece.bounds.right,
                                footprint.left,
                                footprint.right,
                            ) <= local_reach
                            && axis_gap(
                                piece.bounds.top,
                                piece.bounds.bottom,
                                footprint.top,
                                footprint.bottom,
                            ) <= local_reach
                    });
                !matches_footprint
            })
            .map(|piece| piece.bounds)
            .reduce(PixelBounds::union)
    }
}

fn qualify_picture_mask_for_crop_with_authority(
    picture_mask: &BinaryImage,
    raw_picture_mask: Option<&BinaryImage>,
    crop_authoritative_picture_mask: Option<&BinaryImage>,
) -> CropPictureQualification {
    let frame_horizontal_corridor = picture_mask.width().div_ceil(8).max(1);
    let frame_vertical_corridor = picture_mask.height().div_ceil(8).max(1);
    let map = ComponentMap::from_binary(picture_mask);
    let corridor_sides = |component: &Component| {
        let mut sides = 0;
        if component.right < frame_horizontal_corridor {
            sides |= CROP_ARTIFACT_LEFT;
        }
        if component.bottom < frame_vertical_corridor {
            sides |= CROP_ARTIFACT_TOP;
        }
        if component.left.saturating_add(frame_horizontal_corridor) >= picture_mask.width() {
            sides |= CROP_ARTIFACT_RIGHT;
        }
        if component.top.saturating_add(frame_vertical_corridor) >= picture_mask.height() {
            sides |= CROP_ARTIFACT_BOTTOM;
        }
        sides
    };
    let is_frame_attached = |mask: &BinaryImage, component: &Component| {
        component.left == 0
            || component.top == 0
            || component.right + 1 == mask.width()
            || component.bottom + 1 == mask.height()
    };
    // Carving owned gutter ribbons out of a frame-attached shadow can detach
    // its leftover halo from the page edge without leaving any remaining
    // component touching the frame. Attribute each remaining fragment strictly
    // to itself or its own pre-acquisition connected component so neither a
    // removed rail nor a surviving frame-attached rail ever disqualifies a
    // separate marginal illustration or stamp on the same side.
    let mut raw_rail_sides = vec![0u8; map.components().len() + 1];
    let needs_raw_rail_check = map.components().iter().any(|component| {
        corridor_sides(component) != 0 && !is_frame_attached(picture_mask, component)
    });
    if needs_raw_rail_check {
        if let Some(raw_mask) = raw_picture_mask {
            let raw_map = ComponentMap::from_binary(raw_mask);
            let mut raw_component_sides = vec![0u8; raw_map.components().len() + 1];
            for raw_component in raw_map.components() {
                if is_frame_attached(raw_mask, raw_component) {
                    raw_component_sides[raw_component.label as usize] =
                        corridor_sides(raw_component);
                }
            }
            let mut resolved = vec![false; map.components().len() + 1];
            map.for_each_run(|y, start, _end, label| {
                let slot = label as usize;
                if !resolved[slot] {
                    let raw_label = raw_map.label_at(start, y);
                    if raw_label != 0 {
                        raw_rail_sides[slot] = raw_component_sides[raw_label as usize];
                        resolved[slot] = true;
                    }
                }
            });
        }
    }
    let mut excluded_rail = vec![0u8; map.components().len() + 1];
    let mut rail_queue = Vec::new();
    for component in map.components() {
        let own_corridor = corridor_sides(component);
        let self_attached = is_frame_attached(picture_mask, component) && own_corridor != 0;
        let raw_attached = (raw_rail_sides[component.label as usize] & own_corridor) != 0;
        if self_attached || raw_attached {
            excluded_rail[component.label as usize] = own_corridor;
            rail_queue.push(component);
        }
    }
    // Locally chain only immediately adjacent halo/fragment tiles that belong
    // to the same physical rail (e.g. a broken gutter seam or a 5 px detached
    // halo right beside a rail), never across the full page edge onto an
    // unrelated marginal illustration or stamp on the same side.
    let along_gap = (picture_mask.width().min(picture_mask.height()) / 40).clamp(8, 16);
    let cross_x_gap = (frame_horizontal_corridor / 2).max(along_gap);
    let cross_y_gap = (frame_vertical_corridor / 2).max(along_gap);
    let mut head = 0usize;
    while head < rail_queue.len() {
        let current = rail_queue[head];
        head += 1;
        let current_sides = excluded_rail[current.label as usize];
        for candidate in map.components() {
            let slot = candidate.label as usize;
            if excluded_rail[slot] != 0 {
                continue;
            }
            let shared_sides = corridor_sides(candidate) & current_sides;
            if shared_sides == 0 {
                continue;
            }
            let gap_x = axis_gap(candidate.left, candidate.right, current.left, current.right);
            let gap_y = axis_gap(candidate.top, candidate.bottom, current.top, current.bottom);
            let near_vertical_rail = (shared_sides & (CROP_ARTIFACT_LEFT | CROP_ARTIFACT_RIGHT))
                != 0
                && gap_x <= cross_x_gap
                && gap_y <= along_gap;
            let near_horizontal_rail = (shared_sides & (CROP_ARTIFACT_TOP | CROP_ARTIFACT_BOTTOM))
                != 0
                && gap_x <= along_gap
                && gap_y <= cross_y_gap;
            if near_vertical_rail || near_horizontal_rail {
                excluded_rail[slot] = shared_sides;
                rail_queue.push(candidate);
            }
        }
    }
    let mut keep_by_label = vec![false; map.components().len() + 1];
    let mut retained = Vec::new();
    for component in map.components() {
        // Picture ownership is semantic/render state and remains untouched.
        // Crop geometry applies one component-local trust check: a component
        // wholly inside an outer 1/8 corridor is scanner gutter/frame tone only
        // when THAT component itself (or its own pre-acquisition connected
        // component, or its immediate local halo chain) touches the page frame
        // within that corridor. Separate marginal photos/stamps on the same
        // side remain authoritative.
        let frame_attached_rail = excluded_rail[component.label as usize] != 0;
        let manually_authoritative = crop_authoritative_picture_mask
            .is_some_and(|mask| component_mask_overlap(&map, component, Some(mask)) > 0);
        let keep = manually_authoritative || !frame_attached_rail;
        keep_by_label[component.label as usize] = keep;
        if keep {
            retained.push(RetainedCropPicture {
                bounds: PixelBounds {
                    left: component.left,
                    top: component.top,
                    right: component.right,
                    bottom: component.bottom,
                },
                manually_authoritative,
            });
        }
    }
    let included = map.retain(|component| keep_by_label[component.label as usize]);
    let excluded = picture_mask.subtract(&included);
    CropPictureQualification {
        included,
        excluded,
        structured_text: BinaryImage::new(picture_mask.width(), picture_mask.height()),
        structured_text_edge_sides: 0,
        retained,
    }
}

/// Restores authored glyph components that a rejected picture rail happened
/// to cover. Picture masks are deliberately allowed to grow around tonal
/// evidence, so a sparse margin number can become a detached mask island in
/// the same outer corridor as scanner/fold ink. The island must remain
/// non-authoritative for crop geometry; only its compact, glyph-like source
/// components may return to the content binary.
fn restore_structured_text_from_rejected_picture_rail(
    binary: &BinaryImage,
    excluded_picture: &BinaryImage,
    calibration: PageCalibration,
) -> BinaryImage {
    debug_assert_eq!(
        (binary.width(), binary.height()),
        (excluded_picture.width(), excluded_picture.height())
    );
    let mut restored = BinaryImage::new(binary.width(), binary.height());
    if binary.count_black() == 0 || excluded_picture.count_black() == 0 {
        return restored;
    }

    let nominal_height = calibration.nominal_text_height();
    let edge_corridor = binary.width().div_ceil(8).max(1);
    // The rejected owner rail can stop several pixels before the authored
    // margin column. Keep the allowance tied to calibrated type height, not
    // to the broad edge corridor: a sparse footnote/line-number column may
    // sit one glyph-width away from the rail after resampling and deskew.
    let maximum_gap = (3.0 * nominal_height).round().max(8.0) as usize;
    let maximum_extent = (4.5 * nominal_height).round().max(8.0) as usize;
    let maximum_area = (8.0 * nominal_height.powi(2)).round().max(32.0) as usize;
    let minimum_row_ink = (nominal_height * 0.75).round().max(8.0) as usize;
    let mut interior_row_ink = vec![0usize; binary.height()];
    for (y, row_ink) in interior_row_ink.iter_mut().enumerate() {
        for x in 0..binary.width() {
            if binary.get(x, y) && !excluded_picture.get(x, y) {
                *row_ink += 1;
            }
        }
    }
    let left_excluded_right = (0..edge_corridor.min(binary.width()))
        .filter(|&x| (0..binary.height()).any(|y| excluded_picture.get(x, y)))
        .max();
    let right_excluded_left = (edge_corridor.min(binary.width())..binary.width())
        .filter(|&x| (0..binary.height()).any(|y| excluded_picture.get(x, y)))
        .min();

    // Do not let the rejected owner rail join authored glyphs into one large
    // edge component. The rail remains an adjacency witness below, but its
    // pixels are never eligible for restoration or crop evidence.
    let candidate_binary = binary.subtract(excluded_picture);
    let map = ComponentMap::from_binary(&candidate_binary);
    let mut candidates = Vec::new();
    for component in map.components() {
        let width = component.right - component.left + 1;
        let height = component.bottom - component.top + 1;
        let major = width.max(height);
        let minor = width.min(height);
        let box_area = width.saturating_mul(height).max(1);
        let compact_glyph = component.area >= 2
            && major <= maximum_extent
            && minor >= 1
            && component.area <= maximum_area
            && component.area.saturating_mul(100) < box_area.saturating_mul(90)
            && major <= minor.saturating_mul(10);
        let near_left = component.right < edge_corridor.saturating_mul(2);
        let near_right = component
            .left
            .saturating_add(edge_corridor.saturating_mul(2))
            >= binary.width();
        if !near_left && !near_right {
            continue;
        }
        let adjacent_to_excluded = (near_left
            && left_excluded_right.is_some_and(|right| {
                component.left > right && component.left - right - 1 <= maximum_gap
            }))
            || (near_right
                && right_excluded_left.is_some_and(|left| {
                    component.right < left && left - component.right - 1 <= maximum_gap
                }));
        let row_supported =
            (component.top..=component.bottom).any(|y| interior_row_ink[y] >= minimum_row_ink);
        if !compact_glyph
            || component.left == 0
            || component.top == 0
            || component.right + 1 == binary.width()
            || component.bottom + 1 == binary.height()
        {
            continue;
        }
        if !adjacent_to_excluded {
            continue;
        }
        if !row_supported {
            continue;
        }
        candidates.push(component);
    }

    if candidates.len() < 2 {
        return restored;
    }
    for component in &candidates {
        for y in component.top..=component.bottom {
            for x in component.left..=component.right {
                if map.label_at(x, y) == component.label {
                    restored.set(x, y, true);
                }
            }
        }
    }
    restored
}

/// A crop envelope may safely include an excluded frame rail when authored
/// text has been proved to sit immediately on its page-facing side. The rail
/// remains excluded from every ink mask; this only keeps a later render-side
/// remeasurement from moving the crop boundary through the text column.
fn structured_text_edge_sides(
    excluded_picture: &BinaryImage,
    structured_text: &BinaryImage,
    calibration: PageCalibration,
) -> u8 {
    debug_assert_eq!(
        (excluded_picture.width(), excluded_picture.height()),
        (structured_text.width(), structured_text.height())
    );
    if excluded_picture.count_black() == 0 || structured_text.count_black() == 0 {
        return 0;
    }
    let nominal_height = calibration.nominal_text_height();
    let maximum_gap = (3.0 * nominal_height).round().max(8.0) as usize;
    // Edge authority is local in both axes. A fragmented rail may sit close
    // to a text column along the crop axis while belonging to a wholly
    // different part of the page; one x-height keeps genuine neighbouring
    // fragments connected without letting that rail reopen a distant title.
    let maximum_perpendicular_gap = nominal_height.round().max(4.0) as usize;
    let horizontal_corridor = excluded_picture.width().div_ceil(8).max(1);
    let vertical_corridor = excluded_picture.height().div_ceil(8).max(1);
    let excluded_map = ComponentMap::from_binary(excluded_picture);
    let structured_components = ComponentMap::from_binary(structured_text);
    let mut sides = 0;
    for rail in excluded_map.components() {
        let left_rail = rail.left == 0 && rail.right < horizontal_corridor;
        let right_rail = rail.right + 1 == excluded_picture.width()
            && rail.left.saturating_add(horizontal_corridor) >= excluded_picture.width();
        let top_rail = rail.top == 0 && rail.bottom < vertical_corridor;
        let bottom_rail = rail.bottom + 1 == excluded_picture.height()
            && rail.top.saturating_add(vertical_corridor) >= excluded_picture.height();

        for text in structured_components.components() {
            if left_rail
                && text.left > rail.right
                && text.left - rail.right - 1 <= maximum_gap
                && text.left < horizontal_corridor.saturating_mul(2)
                && intervals_are_local(
                    rail.top,
                    rail.bottom,
                    text.top,
                    text.bottom,
                    maximum_perpendicular_gap,
                )
            {
                sides |= CROP_ARTIFACT_LEFT;
            }
            if right_rail
                && text.right < rail.left
                && rail.left - text.right - 1 <= maximum_gap
                && text
                    .right
                    .saturating_add(horizontal_corridor.saturating_mul(2))
                    >= excluded_picture.width()
                && intervals_are_local(
                    rail.top,
                    rail.bottom,
                    text.top,
                    text.bottom,
                    maximum_perpendicular_gap,
                )
            {
                sides |= CROP_ARTIFACT_RIGHT;
            }
            if top_rail
                && text.top > rail.bottom
                && text.top - rail.bottom - 1 <= maximum_gap
                && text.top < vertical_corridor.saturating_mul(2)
                && intervals_are_local(
                    rail.left,
                    rail.right,
                    text.left,
                    text.right,
                    maximum_perpendicular_gap,
                )
            {
                sides |= CROP_ARTIFACT_TOP;
            }
            if bottom_rail
                && text.bottom < rail.top
                && rail.top - text.bottom - 1 <= maximum_gap
                && text
                    .bottom
                    .saturating_add(vertical_corridor.saturating_mul(2))
                    >= excluded_picture.height()
                && intervals_are_local(
                    rail.left,
                    rail.right,
                    text.left,
                    text.right,
                    maximum_perpendicular_gap,
                )
            {
                sides |= CROP_ARTIFACT_BOTTOM;
            }
        }
    }
    sides
}

fn intervals_are_local(
    first_start: usize,
    first_end: usize,
    second_start: usize,
    second_end: usize,
    maximum_gap: usize,
) -> bool {
    if first_end < second_start {
        second_start - first_end - 1 <= maximum_gap
    } else if second_end < first_start {
        first_start - second_end - 1 <= maximum_gap
    } else {
        true
    }
}

fn expand_bounds_for_structured_edge_text(
    bounds: &mut Option<PixelBounds>,
    edge_sides: u8,
    width: usize,
    height: usize,
    trim_authority: AcceptedTrimAuthority,
) {
    if edge_sides == 0 {
        return;
    }
    let Some(retained) = *bounds else {
        return;
    };
    let mut expanded = retained;
    if edge_sides & CROP_ARTIFACT_LEFT != 0 {
        expanded.left = 0;
    }
    if edge_sides & CROP_ARTIFACT_TOP != 0 {
        expanded.top = 0;
    }
    if edge_sides & CROP_ARTIFACT_RIGHT != 0 {
        expanded.right = width.saturating_sub(1);
    }
    if edge_sides & CROP_ARTIFACT_BOTTOM != 0 {
        expanded.bottom = height.saturating_sub(1);
    }
    *bounds = Some(match trim_authority.clamp(Some(expanded)) {
        Some(clamped) => retained.union(clamped),
        None => retained,
    });
}

fn retained_content_blocks(
    map: &ComponentMap,
    candidates: &[ContentCandidate<'_>],
    retained: &[bool],
    picture_mask: Option<&BinaryImage>,
    calibration: PageCalibration,
) -> (Vec<BlockStats>, Vec<usize>, BinaryImage) {
    let retained_image = map.retain(|component| retained[component.label as usize]);
    let (dilation_x, dilation_y) = calibration.content_dilation();
    let block_map = ComponentMap::from_binary(&dilate(&retained_image, dilation_x, dilation_y));
    let mut blocks = vec![BlockStats::default(); block_map.components().len() + 1];
    let mut component_blocks = vec![0usize; map.components().len() + 1];
    for candidate in candidates {
        let component = candidate.component;
        if !retained[component.label as usize] {
            continue;
        }
        let block_label = content_block_label(map, component, &block_map);
        component_blocks[component.label as usize] = block_label;
        let block = &mut blocks[block_label];
        if !block.initialized {
            block.left = component.left;
            block.top = component.top;
            block.right = component.right;
            block.bottom = component.bottom;
            block.initialized = true;
        } else {
            block.left = block.left.min(component.left);
            block.top = block.top.min(component.top);
            block.right = block.right.max(component.right);
            block.bottom = block.bottom.max(component.bottom);
        }
        block.component_count += 1;
        block.ink_area += component.area;
        block.grayscale_supported |= candidate.grayscale_supported;
        block.picture_mask_overlap_pixels += candidate.picture_mask_overlap_pixels;
        block.labels.push(component.label);
    }
    annotate_picture_overlap(&mut blocks, picture_mask);
    (blocks, component_blocks, retained_image)
}

fn annotate_picture_overlap(blocks: &mut [BlockStats], picture_mask: Option<&BinaryImage>) {
    let Some(mask) = picture_mask else {
        return;
    };
    for block in blocks.iter_mut().filter(|block| block.initialized) {
        let mut overlap = 0usize;
        for y in block.top..=block.bottom {
            overlap += mask.count_black_in_row_range(y, block.left, block.right);
        }
        block.picture_mask_overlap_pixels = overlap;
    }
}

fn component_mask_overlap(
    map: &ComponentMap,
    component: &Component,
    mask: Option<&BinaryImage>,
) -> usize {
    mask.map_or(0, |mask| {
        (component.top..=component.bottom)
            .flat_map(|y| (component.left..=component.right).map(move |x| (x, y)))
            .filter(|&(x, y)| map.label_at(x, y) == component.label && mask.get(x, y))
            .count()
    })
}

fn annotate_heading_evidence(
    map: &ComponentMap,
    blocks: &mut [BlockStats],
    calibration: PageCalibration,
) {
    let nominal_height = heading_nominal_glyph_height(calibration);
    let maximum_gap = (12.0 * nominal_height).round().max(12.0) as usize;
    let alignment_tolerance = (2.0 * nominal_height).round().max(4.0) as usize;
    let heading_flags = blocks
        .iter()
        .map(|candidate| {
            if !candidate.initialized
                || candidate.component_count < 3
                || candidate.component_count > 64
                || candidate.height() as f64 > 5.0 * nominal_height
            {
                return false;
            }
            let components = map.components();
            let mut component_heights = Vec::with_capacity(candidate.labels.len());
            let mut glyph_like = 0usize;
            for component in candidate.labels.iter().filter_map(|&label| {
                label
                    .checked_sub(1)
                    .and_then(|index| components.get(index as usize))
                    .filter(|component| component.label == label)
            }) {
                let height = component.bottom - component.top + 1;
                component_heights.push(height);
                if heading_glyph_like(component, nominal_height) {
                    glyph_like += 1;
                }
            }
            if component_heights.is_empty() || glyph_like * 2 < component_heights.len() {
                return false;
            }
            component_heights.sort_unstable();
            let median_height = component_heights[component_heights.len() / 2] as f64;
            // Running heads are often set at the body text's x-height. Requiring
            // a heading to be visibly larger misclassified the narrow header on
            // dictionary pages as scanner-edge garbage, so a text-like line at
            // the same calibrated height remains ownership evidence too.
            if median_height < 0.9 * nominal_height || median_height > 4.0 * nominal_height {
                return false;
            }
            let candidate_center = (candidate.left + candidate.right) / 2;
            let body_envelope = blocks
                .iter()
                .filter(|body| {
                    body.initialized
                        && body.top > candidate.bottom
                        && body.component_count >= 8
                        && (body.height() as f64) >= 2.0 * nominal_height
                        && body.top - candidate.bottom - 1 <= maximum_gap
                })
                .fold(None, |envelope: Option<(usize, usize)>, body| {
                    Some(match envelope {
                        None => (body.left, body.right),
                        Some((left, right)) => (left.min(body.left), right.max(body.right)),
                    })
                });
            body_envelope.is_some_and(|(body_left, body_right)| {
                let overlap = candidate
                    .right
                    .min(body_right)
                    .saturating_sub(candidate.left.max(body_left));
                let aligned_center = candidate_center.saturating_add(alignment_tolerance)
                    >= body_left
                    && candidate_center <= body_right.saturating_add(alignment_tolerance);
                aligned_center || overlap.saturating_mul(4) >= candidate.width()
            })
        })
        .collect::<Vec<_>>();
    for (block, heading_evidence) in blocks.iter_mut().zip(heading_flags) {
        block.heading_evidence = heading_evidence;
    }
}

fn heading_nominal_glyph_height(calibration: PageCalibration) -> f64 {
    if calibration.valid {
        calibration.x_height_px.max(1.0)
    } else {
        (8.0 * calibration.effective_dpi / 150.0).max(4.0)
    }
}

fn heading_glyph_like(component: &Component, nominal_height: f64) -> bool {
    let width = component.right - component.left + 1;
    let height = component.bottom - component.top + 1;
    let height = height as f64;
    height >= 0.7 * nominal_height
        && height <= 4.0 * nominal_height
        && width as f64 <= 4.0 * height
        && component.area >= 3
}

fn build_protected_mask(
    width: usize,
    height: usize,
    picture_mask: Option<&BinaryImage>,
    blocks: &[BlockStats],
    calibration: PageCalibration,
) -> BinaryImage {
    let mut protected = picture_mask
        .cloned()
        .unwrap_or_else(|| BinaryImage::new(width, height));
    for block in blocks
        .iter()
        .filter(|block| block.initialized && block.protected(calibration))
    {
        let end = block.right + 1;
        for y in block.top..=block.bottom {
            protected.set_row_range(y, block.left, end);
        }
    }
    protected
}

fn annotate_text_evidence(
    map: &ComponentMap,
    component_blocks: &[usize],
    blocks: &mut [BlockStats],
    text_mask: &BinaryImage,
    calibration: PageCalibration,
) {
    let mut evidence_pixels = vec![0usize; blocks.len()];
    let counts = map.mask_counts_by_component(text_mask);
    for (component_label, &count) in counts.iter().enumerate() {
        if count == 0 {
            continue;
        }
        let block_label = component_blocks
            .get(component_label)
            .copied()
            .unwrap_or_default();
        if block_label != 0 {
            evidence_pixels[block_label] += count;
        }
    }
    let minimum = calibration.content_minimum_text_evidence_pixels();
    for (block, pixels) in blocks.iter_mut().zip(evidence_pixels) {
        block.text_evidence = pixels >= minimum;
    }
}

fn block_evidence(block: &BlockStats) -> ContentBlockEvidence {
    ContentBlockEvidence {
        bounds: diagnostic_rect(PixelBounds {
            left: block.left,
            top: block.top,
            right: block.right,
            bottom: block.bottom,
        }),
        picture_mask_overlap_pixels: block.picture_mask_overlap_pixels,
        heading_evidence: block.heading_evidence,
        grayscale_evidence: block.grayscale_supported,
        text_evidence: block.text_evidence,
    }
}

/// Fewest columns that show a page is written from top to bottom.
const MIN_WRITTEN_COLUMNS: usize = 3;

struct TextLineMask {
    median_line_height: usize,
    mask: BinaryImage,
    vicinity_mask: BinaryImage,
    written_columns: Option<BinaryImage>,
    summary: ContentTextMaskSummary,
}

fn build_text_line_mask(
    content: &BinaryImage,
    blocks: &[BlockStats],
    peaks: &[(usize, usize)],
    calibration: PageCalibration,
) -> TextLineMask {
    let img_h = content.height();
    let mut mask = BinaryImage::new(content.width(), img_h);
    let mut vicinity_mask = BinaryImage::new(content.width(), img_h);
    // Index peaks by row `y` (pre-filtered by `content.get(x, y)`) so each band
    // only scans rows `top..=bottom` instead of all page peaks.
    let mut peak_row_counts = vec![0usize; img_h];
    for &(px, py) in peaks {
        if py < img_h && content.get(px, py) {
            peak_row_counts[py] += 1;
        }
    }
    let mut peak_row_offsets = vec![0usize; img_h + 1];
    for y in 0..img_h {
        peak_row_offsets[y + 1] = peak_row_offsets[y] + peak_row_counts[y];
    }
    let mut peaks_x_by_row = vec![0usize; peak_row_offsets[img_h]];
    let mut write_cursor = peak_row_offsets[..img_h].to_vec();
    for &(px, py) in peaks {
        if py < img_h && content.get(px, py) {
            let slot = write_cursor[py];
            peaks_x_by_row[slot] = px;
            write_cursor[py] = slot + 1;
        }
    }
    let mut line_heights = Vec::new();
    for block in blocks.iter().filter(|block| block.initialized) {
        let mut histogram = vec![0usize; block.bottom - block.top + 1];
        for y in block.top..=block.bottom {
            histogram[y - block.top] = content.count_black_in_row_range(y, block.left, block.right);
        }
        let mut bands = Vec::new();
        split_histogram_bands(
            &histogram,
            0,
            histogram.len(),
            calibration.content_minimum_band_rows(),
            &mut bands,
        );
        for (start, end) in bands {
            let Some(first_row) = (start..end).find(|&row| histogram[row] != 0) else {
                continue;
            };
            let last_row = (start..end)
                .rev()
                .find(|&row| histogram[row] != 0)
                .expect("a nonempty band has a last row");
            let top = block.top + first_row;
            let bottom = block.top + last_row;
            let mut left = block.right;
            let mut right = block.left;
            let mut ink = 0usize;
            for y in top..=bottom {
                if let Some((row_left, row_right, row_ink)) =
                    content.row_black_bounds_and_count(y, block.left, block.right)
                {
                    left = left.min(row_left);
                    right = right.max(row_right);
                    ink += row_ink;
                }
            }
            if ink == 0 || right < left {
                continue;
            }
            let width = right - left + 1;
            let height = bottom - top + 1;
            let fill_ratio = ink as f64 / width.saturating_mul(height).max(1) as f64;
            if !(0.22..=0.65).contains(&fill_ratio) {
                continue;
            }
            let required_peaks = ((0.4 * width as f64 / height.max(1) as f64) as usize).max(2);
            let peak_start = peak_row_offsets[top];
            let peak_end = peak_row_offsets[bottom + 1];
            let peak_count = peaks_x_by_row[peak_start..peak_end]
                .iter()
                .filter(|&&x| (left..=right).contains(&x))
                .count();
            if peak_count < required_peaks {
                continue;
            }
            line_heights.push(height);
            for y in top..=bottom {
                // This rectangle is measurement evidence only. Including
                // inter-glyph and inter-word paper prevents the tonal-page
                // refusal from mistaking the interior of a recognized text
                // line for unrelated continuous-tone content.
                vicinity_mask.set_row_range(y, left, right);
                mask.or_row_range_from(content, y, left, right);
            }
        }
    }
    let bounds = binary_bounds(&mask).map(|bounds| ContentDiagnosticRect {
        x_px: bounds.left,
        y_px: bounds.top,
        width_px: bounds.width(),
        height_px: bounds.height(),
    });
    let line_count = line_heights.len();
    let median_line_height = if line_count == 0 {
        0
    } else {
        *line_heights.select_nth_unstable(line_count / 2).1
    };
    TextLineMask {
        median_line_height,
        summary: ContentTextMaskSummary {
            analysis_width_px: content.width(),
            analysis_height_px: content.height(),
            ink_pixels: mask.count_black(),
            line_count,
            bounds,
        },
        mask,
        vicinity_mask,
        written_columns: None,
    }
}

/// On a page written from top to bottom the columns are its lines. Rows
/// across them hold none, only chance gaps between signs. Such a page has most
/// of its ink in long columns one sign wide, and the signs of a column follow
/// each other closer than half a sign. The numbers of a table stand farther
/// apart, a line gap each. Any other page keeps the lines found in `text`.
///
/// The page is read as one piece: the boxes of content blocks can overlap, so
/// a column could count twice there.
fn with_written_columns(
    mut text: TextLineMask,
    content: &BinaryImage,
    calibration: PageCalibration,
) -> TextLineMask {
    let Some(bounds) = binary_bounds(content) else {
        return text;
    };
    let sign = calibration.nominal_text_height();
    let half_sign = (0.5 * sign) as usize;
    let mut histogram = vec![0usize; content.width()];
    for y in bounds.top..=bounds.bottom {
        for (index, &word) in content.row_words(y).iter().enumerate() {
            let mut ink = word;
            while ink != 0 {
                let bit = ink.leading_zeros();
                histogram[index * 32 + bit as usize] += 1;
                ink &= !(1 << (31 - bit));
            }
        }
    }
    let mut columns = Vec::new();
    let mut column_ink = 0;
    let mut next = 0;
    // A running head, a line under it and specks leave a little ink between
    // the columns.
    for band in histogram.split(|&count| 20 * count <= bounds.height()) {
        let (left, width) = (next, band.len());
        next += width + 1;
        if !(0.5 * sign..=2.5 * sign).contains(&(width as f64)) {
            continue;
        }
        let right = left + width - 1;
        let inked: Vec<usize> = (bounds.top..=bounds.bottom)
            .filter(|&y| content.count_black_in_row_range(y, left, right) > 0)
            .collect();
        let mut gaps: Vec<usize> = inked
            .windows(2)
            .map(|pair| pair[1] - pair[0] - 1)
            .filter(|&gap| gap > 0)
            .collect();
        // A solid bar has no gaps, a column has one after most signs.
        if gaps.len() < 3 || inked.len() < 3 * width {
            continue;
        }
        let middle = gaps.len() / 2;
        if *gaps.select_nth_unstable(middle).1 > half_sign {
            continue;
        }
        columns.push((left, right, inked[0], inked[inked.len() - 1]));
        column_ink += band.iter().sum::<usize>();
    }
    if columns.len() < MIN_WRITTEN_COLUMNS || 2 * column_ink <= histogram.iter().sum::<usize>() {
        return text;
    }
    let mut filled = BinaryImage::new(content.width(), content.height());
    for &(left, right, top, bottom) in &columns {
        // Small signs beside a column explain how to read it.
        let beside_left = left.saturating_sub(half_sign);
        let beside_right = (right + half_sign).min(content.width() - 1);
        for y in top..=bottom {
            filled.set_row_range(y, left, right);
            text.vicinity_mask
                .set_row_range(y, beside_left, beside_right);
            text.mask
                .or_row_range_from(content, y, beside_left, beside_right);
        }
    }
    let mut widths: Vec<usize> = columns
        .iter()
        .map(|column| column.1 + 1 - column.0)
        .collect();
    text.summary.line_count = widths.len();
    let middle = widths.len() / 2;
    text.median_line_height = *widths.select_nth_unstable(middle).1;
    text.written_columns = Some(filled);
    text
}

fn split_histogram_bands(
    histogram: &[usize],
    start: usize,
    end: usize,
    minimum_rows: usize,
    output: &mut Vec<(usize, usize)>,
) {
    if end.saturating_sub(start) < minimum_rows.saturating_mul(2) {
        output.push((start, end));
        return;
    }
    let mut best: Option<(usize, f64)> = None;
    // Running maxima give each candidate valley its two peaks without
    // rescanning the band per candidate.
    let mut right_peaks = vec![0; end - start + 1];
    for row in (start..end).rev() {
        right_peaks[row - start] = right_peaks[row - start + 1].max(histogram[row]);
    }
    let first_valley = start + minimum_rows;
    let mut left_peak = histogram[start..first_valley]
        .iter()
        .copied()
        .max()
        .unwrap_or(0);
    for valley in first_valley..=end - minimum_rows {
        if valley > first_valley {
            left_peak = left_peak.max(histogram[valley - 1]);
        }
        let right_peak = right_peaks[valley - start];
        let smaller = left_peak.min(right_peak);
        let larger = left_peak.max(right_peak);
        if smaller.saturating_mul(20) < larger || larger == 0 {
            continue;
        }
        let valley_height = histogram[valley];
        if valley_height as f64 * 3.5 > 0.5 * (left_peak + right_peak) as f64 {
            continue;
        }
        let depth = 1.0 - valley_height as f64 / ((left_peak + right_peak) as f64 * 0.5);
        if best.is_none_or(|(_, best_depth)| depth > best_depth) {
            best = Some((valley, depth));
        }
    }
    // Recursion must not keep every frame's maxima alive.
    drop(right_peaks);
    if let Some((valley, _)) = best {
        split_histogram_bands(histogram, start, valley, minimum_rows, output);
        split_histogram_bands(histogram, valley, end, minimum_rows, output);
    } else {
        output.push((start, end));
    }
}

const HORIZONTAL_GARBAGE: u32 = 1;
const VERTICAL_GARBAGE: u32 = 2;
const REMOVED_GARBAGE: u32 = 3;

fn garbage_seed_labels(
    borders: &BinaryImage,
    cleaned: &BinaryImage,
    protected: &BinaryImage,
    calibration: PageCalibration,
) -> Vec<u32> {
    let width = cleaned.width();
    let height = cleaned.height();
    let (long_size, thin_size) = calibration.content_long_opening_size();
    let long_radius = long_size.saturating_sub(1) / 2;
    let thin_radius = thin_size.saturating_sub(1) / 2;
    let horizontal = border_zone_long_lines(&open(cleaned, long_radius, thin_radius), true);
    let vertical = border_zone_long_lines(&open(cleaned, thin_radius, long_radius), false);
    let border_map = ComponentMap::from_binary(borders);
    let mut border_labels = vec![0u32; border_map.components().len() + 1];
    for component in border_map.components() {
        let component_width = component.right - component.left + 1;
        let component_height = component.bottom - component.top + 1;
        border_labels[component.label as usize] = if component_width >= component_height {
            HORIZONTAL_GARBAGE
        } else {
            VERTICAL_GARBAGE
        };
    }
    let mut labels = vec![0u32; width.saturating_mul(height)];
    border_map.for_each_run(|y, start, end, label| {
        let tag = border_labels[label as usize];
        if tag == 0 {
            return;
        }
        let row_off = y * width;
        let prot_words = protected.row_words(y);
        for x in start..end {
            if (prot_words[x >> 5] & (1u32 << (31 - (x & 31)))) == 0 {
                labels[row_off + x] = tag;
            }
        }
    });
    let apply_line_mask = |labels: &mut [u32], mask: &BinaryImage, tag: u32| {
        if mask.count_black() == 0 {
            return;
        }
        for y in 0..height {
            let m_words = mask.row_words(y);
            let p_words = protected.row_words(y);
            let row_off = y * width;
            for (wi, (&mw, &pw)) in m_words.iter().zip(p_words.iter()).enumerate() {
                let mut bits = mw & !pw;
                if bits == 0 {
                    continue;
                }
                let base_x = wi * 32;
                while bits != 0 {
                    let bit = bits.leading_zeros() as usize;
                    bits &= !(1u32 << (31 - bit));
                    let x = base_x + bit;
                    if x < width {
                        labels[row_off + x] = tag;
                    }
                }
            }
        }
    };
    apply_line_mask(&mut labels, &horizontal, HORIZONTAL_GARBAGE);
    apply_line_mask(&mut labels, &vertical, VERTICAL_GARBAGE);
    labels
}

fn border_zone_long_lines(source: &BinaryImage, horizontal: bool) -> BinaryImage {
    if source.count_black() == 0 {
        return BinaryImage::new(source.width(), source.height());
    }
    let map = ComponentMap::from_binary(source);
    let horizontal_zone = source.height().div_ceil(10).max(1);
    let vertical_zone = source.width().div_ceil(10).max(1);
    map.retain(|component| {
        if horizontal {
            component.top < horizontal_zone
                || component.bottom.saturating_add(horizontal_zone) >= source.height()
        } else {
            component.left < vertical_zone
                || component.right.saturating_add(vertical_zone) >= source.width()
        }
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PixelBounds {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

impl PixelBounds {
    fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    fn width(self) -> usize {
        self.right - self.left + 1
    }

    fn height(self) -> usize {
        self.bottom - self.top + 1
    }
}

fn diagnostic_rect(bounds: PixelBounds) -> ContentDiagnosticRect {
    ContentDiagnosticRect {
        x_px: bounds.left,
        y_px: bounds.top,
        width_px: bounds.width(),
        height_px: bounds.height(),
    }
}

/// Final authority for the four content-box sides. Every side retracted by an
/// accepted trim owns its new outer limit, including extrema that moved as
/// collateral when the accepted proposal removed a corner-spanning block. A
/// side whose edge rail was removed before trimming is owned the same way,
/// and no crop covers the rail, even where trimming left no bounds.
#[derive(Clone, Copy, Debug, Default)]
struct AcceptedTrimAuthority {
    /// Left, top, right and bottom: the outermost pixel the crop may reach.
    limits: [Option<usize>; 4],
}

impl AcceptedTrimAuthority {
    fn new(
        trimmed_bounds: Option<PixelBounds>,
        accepted_trims: &[ContentAcceptedTrim],
        rail_reach: [Option<usize>; 4],
    ) -> Self {
        let mut accepted_sides = [false; 4];
        for trim in accepted_trims {
            let index = match trim.side {
                ContentTrimSide::Left => 0,
                ContentTrimSide::Top => 1,
                ContentTrimSide::Right => 2,
                ContentTrimSide::Bottom => 3,
            };
            accepted_sides[index] = true;
        }
        let mut limits = [None; 4];
        if let Some(trimmed) = trimmed_bounds {
            let before_trims = accepted_trims
                .iter()
                .flat_map(|trim| &trim.removed_blocks)
                .fold(trimmed, |bounds, block| {
                    let removed = PixelBounds {
                        left: block.bounds.x_px,
                        top: block.bounds.y_px,
                        right: block
                            .bounds
                            .x_px
                            .saturating_add(block.bounds.width_px.saturating_sub(1)),
                        bottom: block
                            .bounds
                            .y_px
                            .saturating_add(block.bounds.height_px.saturating_sub(1)),
                    };
                    bounds.union(removed)
                });
            accepted_sides[0] |= trimmed.left > before_trims.left;
            accepted_sides[1] |= trimmed.top > before_trims.top;
            accepted_sides[2] |= trimmed.right < before_trims.right;
            accepted_sides[3] |= trimmed.bottom < before_trims.bottom;
            let edges = [trimmed.left, trimmed.top, trimmed.right, trimmed.bottom];
            for ((limit, accepted), edge) in limits.iter_mut().zip(accepted_sides).zip(edges) {
                if accepted {
                    *limit = Some(edge);
                }
            }
        }
        limits[0] = limits[0].max(rail_reach[0].map(|rail| rail + 1));
        limits[1] = limits[1].max(rail_reach[1].map(|rail| rail + 1));
        limits[2] = rail_reach[2]
            .map(|rail| limits[2].unwrap_or(rail).min(rail.saturating_sub(1)))
            .or(limits[2]);
        limits[3] = rail_reach[3]
            .map(|rail| limits[3].unwrap_or(rail).min(rail.saturating_sub(1)))
            .or(limits[3]);
        Self { limits }
    }

    // Authored ink can occupy the gap between the text column and the
    // scanner rail. Lock that side to the retained print only after the
    // running marks are accounted for, before adding broader picture masks.
    fn pin_rail_sides(&mut self, bounds: Option<PixelBounds>, rails: [Option<usize>; 4]) {
        if let Some(body) = bounds {
            let edges = [body.left, body.top, body.right, body.bottom];
            for (side, rail) in rails.iter().enumerate() {
                if rail.is_some() {
                    self.limits[side] = Some(edges[side]);
                }
            }
        }
    }

    fn clamp(self, bounds: Option<PixelBounds>) -> Option<PixelBounds> {
        let mut bounds = bounds?;
        let [left, top, right, bottom] = self.limits;
        bounds.left = bounds.left.max(left.unwrap_or(0));
        bounds.top = bounds.top.max(top.unwrap_or(0));
        bounds.right = bounds.right.min(right.unwrap_or(usize::MAX));
        bounds.bottom = bounds.bottom.min(bottom.unwrap_or(usize::MAX));
        (bounds.left <= bounds.right && bounds.top <= bounds.bottom).then_some(bounds)
    }
}

fn union_crop_bounds(
    bounds: Option<PixelBounds>,
    extra_bounds: PixelBounds,
    trim_authority: AcceptedTrimAuthority,
) -> Option<PixelBounds> {
    match (bounds, trim_authority.clamp(Some(extra_bounds))) {
        (Some(retained), Some(extra)) => Some(retained.union(extra)),
        (Some(retained), None) => Some(retained),
        (None, clamped) => clamped,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TrimSide {
    Left,
    Top,
    Right,
    Bottom,
}

impl TrimSide {
    const ALL: [Self; 4] = [Self::Left, Self::Top, Self::Right, Self::Bottom];

    fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Top => 1,
            Self::Right => 2,
            Self::Bottom => 3,
        }
    }

    fn strip_thickness(self, current: PixelBounds, next: PixelBounds) -> usize {
        match self {
            Self::Left => next.left.saturating_sub(current.left),
            Self::Top => next.top.saturating_sub(current.top),
            Self::Right => current.right.saturating_sub(next.right),
            Self::Bottom => current.bottom.saturating_sub(next.bottom),
        }
    }

    fn diagnostic(self) -> ContentTrimSide {
        match self {
            Self::Left => ContentTrimSide::Left,
            Self::Top => ContentTrimSide::Top,
            Self::Right => ContentTrimSide::Right,
            Self::Bottom => ContentTrimSide::Bottom,
        }
    }
}

struct TrimProposal {
    side: TrimSide,
    removed_blocks: Vec<bool>,
    next_bounds: PixelBounds,
    score: f64,
    threshold: f64,
    content_distance_sum: f64,
    garbage_distance_sum: f64,
}

struct TrimGeometry {
    removed_blocks: Vec<bool>,
    next_bounds: PixelBounds,
}

fn trim_is_frame_admissible(
    side: TrimSide,
    removed_blocks: &[bool],
    blocks: &[BlockStats],
    component_map: &ComponentMap,
    page_width: usize,
    page_height: usize,
) -> bool {
    let horizontal_zone = page_width.div_ceil(20).max(1);
    let vertical_zone = page_height.div_ceil(20).max(1);
    let right_zone_start = page_width.saturating_sub(horizontal_zone);
    let bottom_zone_start = page_height.saturating_sub(vertical_zone);

    blocks.iter().enumerate().all(|(block_label, block)| {
        if !removed_blocks.get(block_label).copied().unwrap_or(false) {
            return true;
        }
        let in_border_zone = match side {
            TrimSide::Left => block.right < horizontal_zone,
            TrimSide::Top => block.bottom < vertical_zone,
            TrimSide::Right => block.left >= right_zone_start,
            TrimSide::Bottom => block.top >= bottom_zone_start,
        };
        let edge_attached = block.labels.iter().any(|&component_label| {
            let Some(component) = component_label
                .checked_sub(1)
                .and_then(|label| component_map.components().get(label as usize))
            else {
                return false;
            };
            match side {
                TrimSide::Left => component.left == 0,
                TrimSide::Top => component.top == 0,
                TrimSide::Right => component.right.saturating_add(1) == page_width,
                TrimSide::Bottom => component.bottom.saturating_add(1) == page_height,
            }
        });
        in_border_zone || edge_attached
    })
}

#[allow(clippy::too_many_arguments)]
fn trim_content_bounds(
    content: &BinaryImage,
    component_map: &ComponentMap,
    blocks: &[BlockStats],
    component_blocks: &[usize],
    text_mask: &BinaryImage,
    protected_mask: &BinaryImage,
    mut garbage_labels: Vec<u32>,
    calibration: PageCalibration,
) -> (
    Option<PixelBounds>,
    [f64; 4],
    Vec<ContentAcceptedTrim>,
    Vec<bool>,
) {
    let mut active = blocks
        .iter()
        .map(|block| block.initialized)
        .collect::<Vec<_>>();
    if let Some(first) = active.first_mut() {
        *first = false;
    }
    let Some(mut bounds) = bounds_for_active_blocks(blocks, &active) else {
        return (None, [0.0; 4], Vec::new(), active);
    };
    let mut confidence = [0.0f64; 4];
    let mut accepted_trims = Vec::new();
    let mut iteration = 1usize;
    loop {
        if active.iter().filter(|&&is_active| is_active).count() <= 1 {
            break;
        }
        if !TrimSide::ALL
            .iter()
            .any(|&side| build_trim_geometry(side, bounds, blocks, &active, calibration).is_some())
        {
            break;
        }
        let Some(garbage_influence) =
            garbage_influence(content.width(), content.height(), &garbage_labels)
        else {
            break;
        };
        let mut best: Option<TrimProposal> = None;
        for side in TrimSide::ALL {
            let Some(proposal) = build_trim_proposal(
                side,
                bounds,
                content,
                component_map,
                blocks,
                component_blocks,
                &active,
                text_mask,
                &garbage_influence,
                calibration,
            ) else {
                continue;
            };
            confidence[side.index()] = confidence[side.index()].max(proposal.score);
            if proposal.score <= proposal.threshold {
                continue;
            }
            if !trim_is_frame_admissible(
                side,
                &proposal.removed_blocks,
                blocks,
                component_map,
                content.width(),
                content.height(),
            ) {
                continue;
            }
            let margin = proposal.score - proposal.threshold;
            if best
                .as_ref()
                .is_none_or(|current| margin > current.score - current.threshold)
            {
                best = Some(proposal);
            }
        }
        let Some(proposal) = best else {
            break;
        };
        for (block_active, remove) in active.iter_mut().zip(&proposal.removed_blocks) {
            if *remove {
                *block_active = false;
            }
        }
        mark_removed_strip(
            &mut garbage_labels,
            content.width(),
            bounds,
            proposal.next_bounds,
            proposal.side,
            protected_mask,
        );
        accepted_trims.push(ContentAcceptedTrim {
            side: proposal.side.diagnostic(),
            iteration,
            score: proposal.score,
            threshold: proposal.threshold,
            content_distance_sum: proposal.content_distance_sum,
            garbage_distance_sum: proposal.garbage_distance_sum,
            removed_blocks: blocks
                .iter()
                .enumerate()
                .filter(|(label, _)| proposal.removed_blocks[*label])
                .map(|(_, block)| block_evidence(block))
                .collect(),
        });
        iteration += 1;
        bounds = bounds_for_active_blocks(blocks, &active)
            .expect("an accepted trim proposal retains at least one content block");
    }
    (Some(bounds), confidence, accepted_trims, active)
}

fn component_bounds(c: &Component) -> PixelBounds {
    PixelBounds {
        left: c.left,
        top: c.top,
        right: c.right,
        bottom: c.bottom,
    }
}

fn clamp_bounds_inside(inner: PixelBounds, outer: PixelBounds) -> Option<PixelBounds> {
    let (left, top, right, bottom) = (
        inner.left.max(outer.left),
        inner.top.max(outer.top),
        inner.right.min(outer.right),
        inner.bottom.min(outer.bottom),
    );
    (left <= right && top <= bottom).then_some(PixelBounds {
        left,
        top,
        right,
        bottom,
    })
}

fn pixel_bounds_from_diagnostic(rect: ContentDiagnosticRect) -> Option<PixelBounds> {
    (rect.width_px > 0 && rect.height_px > 0).then_some(PixelBounds {
        left: rect.x_px,
        top: rect.y_px,
        right: rect.x_px + rect.width_px - 1,
        bottom: rect.y_px + rect.height_px - 1,
    })
}

/// Size-voting classification for marks outside the core print box. Used only
/// for matched-page-size voting, never to erase pixels: rule 1 uses positively
/// owned acquisition masks; rules 2-4 are shape-only likely-surplus verdicts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SizeVotingSurplus {
    Keep,
    LikelyEdgeOrFrame,
    LikelyDustIfIsolated,
}

#[allow(clippy::too_many_arguments)]
fn classify_size_voting_surplus(
    c: &Component,
    core: PixelBounds,
    acquired_pixels: usize,
    is_leaf_edge: bool,
    is_scattered_loose: bool,
    block_components: usize,
    block_glyphs: usize,
    (page_w, page_h): (usize, usize),
    cal: PageCalibration,
) -> SizeVotingSurplus {
    let nominal = cal.small_mark_text_height().max(4.0);
    let stem_area = letter_stem_area(cal);
    let gap_x = axis_gap(c.left, c.right, core.left, core.right);
    let gap_y = axis_gap(c.top, c.bottom, core.top, core.bottom);
    let (min_gap, dust_gap) = (
        (1.5 * nominal).round() as usize,
        (3.0 * nominal).round() as usize,
    );
    if gap_x.max(gap_y) < min_gap {
        return SizeVotingSurplus::Keep;
    }

    // 1. Positively owned acquisition edge mask.
    if c.area > 0
        && (!is_glyph_sized(c, nominal) || gap_x.max(gap_y) >= dust_gap)
        && acquired_pixels.saturating_mul(5) >= c.area.saturating_mul(4)
    {
        return SizeVotingSurplus::LikelyEdgeOrFrame;
    }

    let (cw, ch) = (c.right - c.left + 1, c.bottom - c.top + 1);
    let out_x = c.right < core.left || c.left > core.right;
    let out_y = c.bottom < core.top || c.top > core.bottom;
    let near_side = c.left <= page_w / 5 || c.right + page_w / 5 >= page_w;

    // 2. Shape-only likely vertical scan/gutter hairline, broken leaf edge, or corner sliver.
    let tall_hairline = out_x
        && near_side
        && gap_x >= min_gap
        && (cw as f64) <= (0.45 * nominal).max(4.0)
        && ch >= cw.saturating_mul(4)
        && (ch as f64) >= 3.0 * nominal;
    let likely_leaf_edge = is_leaf_edge && out_x && gap_x >= min_gap;
    let corner_sliver = out_x
        && out_y
        && gap_x >= dust_gap
        && gap_y >= (2.0 * nominal).round() as usize
        && (cw as f64) <= (0.35 * nominal).max(3.0)
        && ch >= cw.saturating_mul(3);
    if tall_hairline || likely_leaf_edge || corner_sliver {
        return SizeVotingSurplus::LikelyEdgeOrFrame;
    }

    // 3. Shape-only likely outer top/bottom strip, hollow leaf corner, or isolated dark corner.
    let edge_strip = (1.5 * nominal).round() as usize;
    let near_tb = c.top <= edge_strip || c.bottom + edge_strip >= page_h;
    let overhangs_x = c.left < core.left || c.right > core.right;
    if out_y && near_tb && gap_y >= (2.0 * nominal).round() as usize {
        let outer_strip = (ch as f64) <= (0.85 * nominal).max(4.0)
            && cw >= ch.saturating_mul(4)
            && (cw.saturating_mul(2) < core.width() || overhangs_x);
        let hollow_corner = overhangs_x
            && (cw.max(ch) as f64) >= 2.0 * nominal
            && c.area.saturating_mul(10) <= cw.saturating_mul(ch);
        let dark_corner = gap_y >= (4.0 * nominal).round() as usize
            && block_components <= 8
            && block_glyphs <= 1
            && (cw.max(ch) as f64) >= 2.0 * nominal
            && (c.left <= page_w / 4 || c.right + page_w / 4 >= page_w)
            && (c.area.saturating_mul(3) >= cw.saturating_mul(ch)
                || c.area.saturating_mul(10) <= cw.saturating_mul(ch));
        if outer_strip || hollow_corner || dark_corner {
            return SizeVotingSurplus::LikelyEdgeOrFrame;
        }
    }

    // 4. Shape-only likely loose dust speck (verified isolated in pass 2).
    let tiny_speck = gap_x.max(gap_y) >= dust_gap
        && (cw.max(ch) as f64) < 0.75 * nominal
        && (c.area as f64) <= stem_area.max(16.0);
    let far_margin_speck = gap_x.max(gap_y) >= (4.0 * nominal).round() as usize
        && (cw.max(ch) as f64) <= 0.95 * nominal
        && (cw.min(ch) as f64) <= 0.6 * nominal
        && (c.area as f64) <= (1.5 * stem_area).max(20.0);
    let scattered = is_scattered_loose && gap_x.max(gap_y) >= (2.0 * nominal).round() as usize;
    if tiny_speck || far_margin_speck || scattered {
        return SizeVotingSurplus::LikelyDustIfIsolated;
    }

    SizeVotingSurplus::Keep
}

/// Retained extent minus likely acquisition-edge, outer-frame, or loose-dust
/// surplus for matched-page-size voting. Never alters `shipped_bounds`.
#[allow(clippy::too_many_arguments)]
fn compute_size_voting_bounds(
    shipped: PixelBounds,
    blocks: &[BlockStats],
    active_blocks: &[bool],
    map: &ComponentMap,
    text_mask: &BinaryImage,
    text_bounds: Option<ContentDiagnosticRect>,
    picture_mask: Option<&BinaryImage>,
    rescued_content: Option<PixelBounds>,
    structured_expanded_sides: u8,
    preserved_strokes: Option<&BinaryImage>,
    effective_acquisition: Option<&BinaryImage>,
    unowned_loose: &LooseMarks,
    dims: (usize, usize),
    cal: PageCalibration,
) -> PixelBounds {
    let text_ov = map.mask_counts_by_component(text_mask);
    let pic_ov = picture_mask.map(|m| map.mask_counts_by_component(m));
    let acq_ov = effective_acquisition.map(|m| map.mask_counts_by_component(m));
    let nominal = cal.small_mark_text_height().max(4.0);
    let stem_area = letter_stem_area(cal);
    let speck_area = stem_area.max(16.0);
    let edge_strip = (1.5 * nominal).round() as usize;
    let components = map.components();
    let block_glyphs: Vec<usize> = blocks
        .iter()
        .map(|b| {
            b.labels
                .iter()
                .filter_map(|&l| components.get(l.saturating_sub(1) as usize))
                .filter(|c| is_glyph_sized(c, nominal))
                .count()
        })
        .collect();

    // Seed `core` from rescued content and individually verified text, picture,
    // and heading components (excluding marks bridged only by line dilation).
    let mut core = rescued_content.and_then(|b| clamp_bounds_inside(b, shipped));
    for (idx, block) in blocks.iter().enumerate() {
        if !active_blocks.get(idx).copied().unwrap_or(false) || !block.initialized {
            continue;
        }
        for &label in &block.labels {
            let Some(c) = components.get(label.saturating_sub(1) as usize) else {
                continue;
            };
            let (cw, ch) = (c.right - c.left + 1, c.bottom - c.top + 1);
            let near_tb = c.top <= edge_strip || c.bottom + edge_strip >= dims.1;
            let hairline = (cw as f64) <= (0.35 * nominal).max(2.0) && (ch as f64) > 2.5 * nominal;
            let speck = (cw.max(ch) as f64) < 0.75 * nominal && (c.area as f64) <= speck_area;
            let loose = unowned_loose
                .scattered
                .get(label as usize)
                .copied()
                .unwrap_or(false)
                || unowned_loose
                    .leaf_edge
                    .get(label as usize)
                    .copied()
                    .unwrap_or(false);
            let tb_strip =
                near_tb && (ch as f64) <= (0.85 * nominal).max(4.0) && cw >= ch.saturating_mul(4);
            let dark_corner = near_tb
                && block.component_count <= 8
                && block_glyphs[idx] <= 1
                && (cw.max(ch) as f64) >= 2.0 * nominal
                && (c.area.saturating_mul(3) >= cw.saturating_mul(ch)
                    || c.area.saturating_mul(10) <= cw.saturating_mul(ch));
            let in_text = text_ov.get(label as usize).copied().unwrap_or(0) > 0
                && !hairline
                && !speck
                && !loose
                && !tb_strip
                && !dark_corner;
            let in_pic = pic_ov
                .as_ref()
                .is_some_and(|ov| ov.get(label as usize).copied().unwrap_or(0) > 0);
            let in_head = block.heading_evidence
                && !hairline
                && !tb_strip
                && is_glyph_sized(c, nominal)
                && (c.area as f64) >= stem_area;
            if in_text || in_pic || in_head {
                if let Some(b) = clamp_bounds_inside(component_bounds(c), shipped) {
                    core = Some(core.map_or(b, |acc| acc.union(b)));
                }
            }
        }
    }
    let Some(mut core) = core.or_else(|| {
        text_bounds
            .and_then(pixel_bounds_from_diagnostic)
            .and_then(|b| clamp_bounds_inside(b, shipped))
    }) else {
        return shipped;
    };
    if structured_expanded_sides & CROP_ARTIFACT_LEFT != 0 {
        core.left = shipped.left;
    }
    if structured_expanded_sides & CROP_ARTIFACT_TOP != 0 {
        core.top = shipped.top;
    }
    if structured_expanded_sides & CROP_ARTIFACT_RIGHT != 0 {
        core.right = shipped.right;
    }
    if structured_expanded_sides & CROP_ARTIFACT_BOTTOM != 0 {
        core.bottom = shipped.bottom;
    }

    let inside = |b: PixelBounds, outer: PixelBounds| {
        b.left >= outer.left
            && b.top >= outer.top
            && b.right <= outer.right
            && b.bottom <= outer.bottom
    };
    let mut outside = Vec::new();
    let mut outside_meta = Vec::new();
    for (idx, block) in blocks.iter().enumerate() {
        if !active_blocks.get(idx).copied().unwrap_or(false) || !block.initialized {
            continue;
        }
        for &label in &block.labels {
            let Some(c) = components.get(label.saturating_sub(1) as usize) else {
                continue;
            };
            if let Some(b) = clamp_bounds_inside(component_bounds(c), shipped) {
                if !inside(b, core) {
                    outside.push(c.clone());
                    outside_meta.push((block.component_count, block_glyphs[idx]));
                }
            }
        }
    }

    let mut voting = core;
    let dust_gap = (2.0 * nominal).round() as usize;
    if !outside.is_empty() {
        let mut dust_indices = Vec::new();
        for (i, c) in outside.iter().enumerate() {
            let l = c.label as usize;
            let acq = acq_ov
                .as_ref()
                .and_then(|ov| ov.get(l).copied())
                .unwrap_or(0);
            let (bc, bg) = outside_meta[i];
            match classify_size_voting_surplus(
                c,
                core,
                acq,
                unowned_loose.leaf_edge.get(l).copied().unwrap_or(false),
                unowned_loose.scattered.get(l).copied().unwrap_or(false),
                bc,
                bg,
                dims,
                cal,
            ) {
                SizeVotingSurplus::Keep => {
                    if let Some(b) = clamp_bounds_inside(component_bounds(c), shipped) {
                        voting = voting.union(b);
                    }
                }
                SizeVotingSurplus::LikelyEdgeOrFrame => {}
                SizeVotingSurplus::LikelyDustIfIsolated => dust_indices.push(i),
            }
        }
        if !dust_indices.is_empty() {
            let r = (1.5 * nominal).round().max(6.0) as usize;
            let grid = ComponentCenterGrid::build(&outside, r, r);
            for i in dust_indices {
                let c = &outside[i];
                let Some(b) = clamp_bounds_inside(component_bounds(c), shipped) else {
                    continue;
                };
                if inside(b, voting) {
                    continue;
                }
                let gx = axis_gap(c.left, c.right, voting.left, voting.right);
                let gy = axis_gap(c.top, c.bottom, voting.top, voting.bottom);
                if gx.max(gy) < dust_gap || grid.neighbor_count(&outside, i) >= 5 {
                    voting = voting.union(b);
                }
            }
        }
    }

    if let Some(strokes) = preserved_strokes {
        if binary_bounds(strokes)
            .and_then(|b| clamp_bounds_inside(b, shipped))
            .is_some_and(|sb| !inside(sb, voting))
        {
            let stroke_map = ComponentMap::from_binary(strokes);
            for c in stroke_map.components() {
                let Some(b) = clamp_bounds_inside(component_bounds(c), shipped) else {
                    continue;
                };
                if inside(b, voting) {
                    continue;
                }
                let verdict = classify_size_voting_surplus(
                    c,
                    core,
                    0,
                    false,
                    false,
                    1,
                    usize::from(is_glyph_sized(c, nominal)),
                    dims,
                    cal,
                );
                let keep = verdict == SizeVotingSurplus::Keep
                    || (verdict == SizeVotingSurplus::LikelyDustIfIsolated
                        && axis_gap(c.left, c.right, voting.left, voting.right).max(axis_gap(
                            c.top,
                            c.bottom,
                            voting.top,
                            voting.bottom,
                        )) < dust_gap);
                if keep {
                    voting = voting.union(b);
                }
            }
        }
    }

    clamp_bounds_inside(voting, shipped).unwrap_or(shipped)
}

#[allow(clippy::too_many_arguments)]
fn build_trim_proposal(
    side: TrimSide,
    current: PixelBounds,
    content: &BinaryImage,
    component_map: &ComponentMap,
    blocks: &[BlockStats],
    component_blocks: &[usize],
    active: &[bool],
    text_mask: &BinaryImage,
    garbage_influence: &[u32],
    calibration: PageCalibration,
) -> Option<TrimProposal> {
    let geometry = build_trim_geometry(side, current, blocks, active, calibration)?;
    let removed_blocks = geometry.removed_blocks;
    let next = geometry.next_bounds;

    let mut content_seeds = BinaryImage::new(content.width(), content.height());
    let mut removed_pixels = Vec::new();
    let mut text_area = 0usize;
    component_map.for_each_run(|y, start, end, component| {
        if y < current.top || y > current.bottom {
            return;
        }
        let block = component_blocks
            .get(component as usize)
            .copied()
            .unwrap_or(0);
        if block == 0 || !active[block] {
            return;
        }
        let rx0 = start.max(current.left);
        let rx1 = end.min(current.right + 1);
        if rx0 >= rx1 {
            return;
        }
        let content_words = content.row_words(y);
        if removed_blocks[block] {
            let text_words = text_mask.row_words(y);
            for x in rx0..rx1 {
                let bit = 1u32 << (31 - (x & 31));
                if (content_words[x >> 5] & bit) != 0 {
                    removed_pixels.push((x, y));
                    text_area += usize::from((text_words[x >> 5] & bit) != 0);
                }
            }
        } else {
            content_seeds.or_row_range_from(content, y, rx0, rx1 - 1);
        }
    });
    if removed_pixels.is_empty() || content_seeds.count_black() == 0 {
        return None;
    }
    let content_influence = squared_euclidean_distance(&content_seeds);
    let mut content_distance_sum = 0.0;
    let mut garbage_distance_sum = 0.0;
    for (x, y) in removed_pixels {
        content_distance_sum += f64::from(content_influence[y * content.width() + x]).sqrt();
        garbage_distance_sum += f64::from(garbage_influence[y * content.width() + x]).sqrt();
    }
    let score = content_distance_sum / (content_distance_sum + garbage_distance_sum).max(1.0);
    let threshold = trimming_bias(side, text_area, calibration.content_text_bias_area_cap());
    Some(TrimProposal {
        side,
        removed_blocks,
        next_bounds: next,
        score,
        threshold,
        content_distance_sum,
        garbage_distance_sum,
    })
}

fn build_trim_geometry(
    side: TrimSide,
    current: PixelBounds,
    blocks: &[BlockStats],
    active: &[bool],
    calibration: PageCalibration,
) -> Option<TrimGeometry> {
    let mut removed_blocks = vec![false; blocks.len()];
    for (label, block) in blocks.iter().enumerate() {
        if !active[label] {
            continue;
        }
        let touches = match side {
            TrimSide::Left => block.left == current.left,
            TrimSide::Top => block.top == current.top,
            TrimSide::Right => block.right == current.right,
            TrimSide::Bottom => block.bottom == current.bottom,
        };
        removed_blocks[label] = touches && !block.protected(calibration);
    }
    if !removed_blocks.iter().any(|&remove| remove) {
        return None;
    }
    let remaining_active = active
        .iter()
        .zip(&removed_blocks)
        .map(|(&is_active, &remove)| is_active && !remove)
        .collect::<Vec<_>>();
    let remaining_bounds = bounds_for_active_blocks(blocks, &remaining_active)?;
    let mut next = current;
    match side {
        TrimSide::Left => next.left = remaining_bounds.left,
        TrimSide::Top => next.top = remaining_bounds.top,
        TrimSide::Right => next.right = remaining_bounds.right,
        TrimSide::Bottom => next.bottom = remaining_bounds.bottom,
    }
    let thickness = side.strip_thickness(current, next);
    if thickness == 0 {
        return None;
    }
    let removed_area = blocks
        .iter()
        .enumerate()
        .filter(|(label, _)| removed_blocks[*label])
        .map(|(_, block)| block.ink_area)
        .sum::<usize>();
    let remaining_area = blocks
        .iter()
        .enumerate()
        .filter(|(label, _)| remaining_active[*label])
        .map(|(_, block)| block.ink_area)
        .sum::<usize>();
    let minimum_strip = calibration.content_minimum_band_rows();
    if thickness >= minimum_strip && removed_area as f64 > 0.3 * remaining_area as f64 {
        return None;
    }
    let (minimum_width, minimum_height, narrow_width) = calibration.content_trim_geometry();
    if next.width() < minimum_width
        || next.height() < minimum_height
        || (next.width() < narrow_width && next.height() > next.width().saturating_mul(20))
    {
        return None;
    }

    Some(TrimGeometry {
        removed_blocks,
        next_bounds: next,
    })
}

/// Exact squared distance from every pixel to the nearest garbage seed.
fn garbage_influence(width: usize, height: usize, labels: &[u32]) -> Option<Vec<u32>> {
    labels.iter().any(|&label| label != 0).then(|| {
        squared_euclidean_distance(&BinaryImage::from_fn_parallel(width, height, |x, y| {
            labels[y * width + x] != 0
        }))
    })
}

fn trimming_bias(side: TrimSide, text_area: usize, text_area_cap: usize) -> f64 {
    let (without_text, with_text) = match side {
        TrimSide::Top | TrimSide::Bottom => (0.4, 0.5),
        TrimSide::Left | TrimSide::Right => (0.5, 0.65),
    };
    let capped = text_area.min(text_area_cap) as f64;
    let increase = (capped + 1.0).ln() / (text_area_cap.max(1) as f64 + 1.0).ln();
    without_text + (with_text - without_text) * increase
}

fn mark_removed_strip(
    labels: &mut [u32],
    width: usize,
    previous: PixelBounds,
    next: PixelBounds,
    side: TrimSide,
    protected: &BinaryImage,
) {
    let (left, top, right, bottom) = match side {
        TrimSide::Left => (previous.left, previous.top, next.left - 1, previous.bottom),
        TrimSide::Top => (previous.left, previous.top, previous.right, next.top - 1),
        TrimSide::Right => (
            next.right + 1,
            previous.top,
            previous.right,
            previous.bottom,
        ),
        TrimSide::Bottom => (
            previous.left,
            next.bottom + 1,
            previous.right,
            previous.bottom,
        ),
    };
    match side {
        TrimSide::Left => {
            for y in top..=bottom {
                for x in left..=right {
                    if protected.get(x, y) {
                        break;
                    }
                    labels[y * width + x] = REMOVED_GARBAGE;
                }
            }
        }
        TrimSide::Top => {
            for x in left..=right {
                for y in top..=bottom {
                    if protected.get(x, y) {
                        break;
                    }
                    labels[y * width + x] = REMOVED_GARBAGE;
                }
            }
        }
        TrimSide::Right => {
            for y in top..=bottom {
                for x in (left..=right).rev() {
                    if protected.get(x, y) {
                        break;
                    }
                    labels[y * width + x] = REMOVED_GARBAGE;
                }
            }
        }
        TrimSide::Bottom => {
            for x in left..=right {
                for y in (top..=bottom).rev() {
                    if protected.get(x, y) {
                        break;
                    }
                    labels[y * width + x] = REMOVED_GARBAGE;
                }
            }
        }
    }
}

fn bounds_for_active_blocks(blocks: &[BlockStats], active: &[bool]) -> Option<PixelBounds> {
    blocks
        .iter()
        .zip(active)
        .filter(|(block, is_active)| **is_active && block.initialized)
        .map(|(block, _)| PixelBounds {
            left: block.left,
            top: block.top,
            right: block.right,
            bottom: block.bottom,
        })
        .reduce(PixelBounds::union)
}

fn binary_bounds(image: &BinaryImage) -> Option<PixelBounds> {
    image
        .black_bounds()
        .map(|(left, top, right, bottom)| PixelBounds {
            left,
            top,
            right,
            bottom,
        })
}

fn block_is_supported_outlier(
    block: &BlockStats,
    dominant: &BlockStats,
    marks: BlockMarks,
    calibration: PageCalibration,
) -> bool {
    let x_gap = axis_gap(block.left, block.right, dominant.left, dominant.right);
    let y_gap = axis_gap(block.top, block.bottom, dominant.top, dominant.bottom);
    let (vertical_gap, horizontal_gap) = calibration.content_block_gaps();
    match marks {
        // All of a small mark lies close to the print, not only its near side.
        BlockMarks::Small => {
            (x_gap == 0 && y_gap + block.height() <= vertical_gap / 3)
                || (y_gap == 0 && x_gap + block.width() <= horizontal_gap / 3)
        }
        // A headline may stand farther from its text than a stray mark may.
        BlockMarks::PrintedLine => {
            (x_gap == 0 && y_gap <= vertical_gap * 3 / 2) || (y_gap == 0 && x_gap <= horizontal_gap)
        }
        BlockMarks::Ordinary | BlockMarks::RasterEnd => {
            (x_gap == 0 && y_gap <= vertical_gap) || (y_gap == 0 && x_gap <= horizontal_gap)
        }
    }
}

fn axis_gap(first_start: usize, first_end: usize, second_start: usize, second_end: usize) -> usize {
    if first_end < second_start {
        second_start - first_end - 1
    } else if second_end < first_start {
        first_start - second_end - 1
    } else {
        0
    }
}

fn grayscale_structure_evidence(image: &GrayImage, component: &Component) -> bool {
    let left = component.left.saturating_sub(2);
    let top = component.top.saturating_sub(2);
    let right = (component.right + 2).min(image.width() - 1);
    let bottom = (component.bottom + 2).min(image.height() - 1);
    let area = (right - left + 1).saturating_mul(bottom - top + 1);
    if area < 64 {
        return false;
    }
    let mut midtones = 0usize;
    let mut edges = 0usize;
    let mut samples = 0usize;
    for y in top..=bottom {
        for x in left..=right {
            let value = image.get(x, y);
            midtones += usize::from((40..=224).contains(&value));
            if x > left {
                edges += usize::from(value.abs_diff(image.get(x - 1, y)) >= 24);
            }
            if y > top {
                edges += usize::from(value.abs_diff(image.get(x, y - 1)) >= 24);
            }
            samples += 1;
        }
    }
    let midtone_fraction = midtones as f64 / samples.max(1) as f64;
    let edge_fraction = edges as f64 / samples.saturating_mul(2).max(1) as f64;
    (midtone_fraction >= 0.04 && edge_fraction >= 0.03) || edge_fraction >= 0.12
}

pub fn content_with_margins(
    source: &GrayImage,
    dpi: f64,
    content: Option<Rect>,
    margins_mm: Option<[f64; 4]>,
    margins_pixels: Option<[f64; 4]>,
) -> ContentResult {
    content_with_margins_for_dimensions(
        source.width(),
        source.height(),
        dpi,
        content,
        margins_mm,
        margins_pixels,
    )
}

pub(crate) fn content_with_margins_for_dimensions(
    width: usize,
    height: usize,
    dpi: f64,
    content: Option<Rect>,
    margins_mm: Option<[f64; 4]>,
    margins_pixels: Option<[f64; 4]>,
) -> ContentResult {
    let margins = margins_pixels.unwrap_or_else(|| {
        margins_mm
            .unwrap_or([0.0; 4])
            .map(|millimeters| millimeters * dpi / 25.4)
    });
    let base = content.unwrap_or(Rect::new(0.0, 0.0, width as f64, height as f64));
    let expanded = base.expand(margins[0], margins[1], margins[2], margins[3]);
    // Cropping is a selection, not a geometric transform. Fractional
    // millimetre margins previously made an otherwise unrotated raster pass
    // through subpixel interpolation (5 mm at 100 DPI starts at .685 px),
    // changing every antialiased glyph before it was placed back on the
    // matched canvas. Round outward so the requested margin is never reduced
    // and integer-aligned scans retain their exact sample grid.
    // Margins are output paper, not merely more source pixels to retain. Let
    // the crop extend beyond the scanned sheet so the inverse renderer fills
    // the uncovered area with white. Clamping here silently erased a requested
    // margin whenever detected content reached an edge (most visibly on book
    // covers). Callers that keep intrinsic margins retain this complete padded
    // raster. Matched-canvas callers intentionally omit crop-time margins and
    // let final placement own them; lossless assembly represents the same
    // outward rectangle directly in PDF user space.
    let left = expanded.x.floor();
    let top = expanded.y.floor();
    let right = expanded.right().ceil();
    let bottom = expanded.bottom().ceil();
    let output_rect = Rect::new(left, top, right - left, bottom - top);
    ContentResult {
        content,
        output_rect,
        margins,
        diagnostics: None,
        analysis_ink: None,
    }
}

/// Computes the content crop using checked floating-point arithmetic.
///
/// This is the native rendering path: callers must reject an overflow rather
/// than allowing Rust's saturating float-to-integer cast to turn it into a
/// tiny, apparently valid raster.
pub(crate) fn checked_content_with_margins_for_dimensions(
    width: usize,
    height: usize,
    dpi: f64,
    content: Option<Rect>,
    margins_mm: Option<[f64; 4]>,
    margins_pixels: Option<[f64; 4]>,
) -> Result<ContentResult, String> {
    let margins = match margins_pixels {
        Some(margins) => margins,
        None => margins_mm
            .unwrap_or([0.0; 4])
            .map(|millimeters| millimeters * dpi / 25.4),
    };
    if !dpi.is_finite()
        || !margins
            .into_iter()
            .all(|margin| margin.is_finite() && margin >= 0.0)
    {
        return Err("Derived margin geometry must be finite and nonnegative".into());
    }
    let base = content.unwrap_or(Rect::new(0.0, 0.0, width as f64, height as f64));
    if ![base.x, base.y, base.width, base.height]
        .into_iter()
        .all(f64::is_finite)
    {
        return Err("Derived content geometry must be finite".into());
    }
    let left = base.x - margins[0];
    let top = base.y - margins[1];
    let right = base.x + base.width + margins[2];
    let bottom = base.y + base.height + margins[3];
    if ![left, top, right, bottom].into_iter().all(f64::is_finite) {
        return Err("Derived content geometry must be finite".into());
    }
    let output_rect = Rect::new(
        left.floor(),
        top.floor(),
        right.ceil() - left.floor(),
        bottom.ceil() - top.floor(),
    );
    if !output_rect.width.is_finite()
        || !output_rect.height.is_finite()
        || output_rect.width <= 0.0
        || output_rect.height <= 0.0
    {
        return Err("Derived content geometry must be positive and finite".into());
    }
    Ok(ContentResult {
        content,
        output_rect,
        margins,
        diagnostics: None,
        analysis_ink: None,
    })
}

#[cfg(test)]
mod tests {

    use super::*;
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    const CENSUS_NEIGHBORHOOD: (usize, usize) = (40, 24);

    fn calibration_at_150_dpi(stroke_width_px: f64, x_height_px: f64) -> PageCalibration {
        PageCalibration {
            effective_dpi: 150.0,
            stroke_width_px,
            x_height_px,
            valid: true,
            config: CalibrationConfig::default(),
        }
    }

    fn calibrated_content(
        image: &GrayImage,
        picture: Option<&BinaryImage>,
        calibration: PageCalibration,
    ) -> ContentResult {
        detect_content_and_margins_calibrated(
            image,
            picture,
            150.0,
            None,
            Some([0.0; 4]),
            calibration,
        )
    }

    /// The evidence of a page with a `width` by 14 pixel sign, a closed box with
    /// a cross in it, at each place. `columns` turns the page on its side.
    fn signs(
        width: usize,
        columns: bool,
        places: impl Iterator<Item = (usize, usize)>,
    ) -> ContentAnalysisEvidence {
        sheet_evidence(&sign_sheet(width, columns, places))
    }

    fn sign_sheet(
        width: usize,
        columns: bool,
        places: impl Iterator<Item = (usize, usize)>,
    ) -> GrayImage {
        let mut image = GrayImage::new(760, 760, 235);
        for (along, across) in places {
            for i in 0..width {
                for j in 0..14 {
                    let stroke = |at: usize, size: usize| {
                        at < 2 || at + 2 >= size || (size / 2 - 1..size / 2 + 1).contains(&at)
                    };
                    if stroke(i, width) || stroke(j, 14) {
                        let (x, y) = (along + i, across + j);
                        let (x, y) = if columns { (y, x) } else { (x, y) };
                        image.set(x, y, 30);
                    }
                }
            }
        }
        image
    }

    fn sheet_evidence(image: &GrayImage) -> ContentAnalysisEvidence {
        analyze_content_evidence_calibrated_with_wolf(
            image,
            None,
            calibration_at_150_dpi(2.0, 14.0),
            None,
        )
    }

    #[test]
    fn a_page_written_in_columns_counts_its_columns_as_lines() {
        for columns in [true, false] {
            let text =
                (0..14).flat_map(|line| (0..26).map(move |sign| (80 + sign * 18, 90 + line * 32)));
            let evidence = signs(14, columns, text);
            assert_eq!(evidence.text_line_count, 14, "columns={columns}");
            assert_eq!(evidence.written_columns.is_some(), columns);
            assert!(
                (12..=16).contains(&evidence.median_line_height),
                "columns={columns} {}",
                evidence.median_line_height
            );
            let ink = evidence.text_mask.count_black();
            assert!(ink > 14 * 26 * 100, "columns={columns} {ink}");
            let gap = (95, 90 + 32 - 9);
            let (x, y) = if columns { (gap.1, gap.0) } else { gap };
            assert!(!evidence.text_vicinity_mask.get(x, y), "columns={columns}");
        }
    }

    #[test]
    fn a_running_head_and_its_line_leave_the_columns_below_apart() {
        // Places run along the column first: the head stands before the text.
        let text =
            (0..14).flat_map(|line| (0..26).map(move |sign| (120 + sign * 18, 90 + line * 32)));
        let head = (0..20).map(|sign| (82, 150 + sign * 16));
        let mut image = sign_sheet(14, true, text.chain(head));
        for x in 85..525 {
            image.set(x, 105, 30);
            image.set(x, 106, 30);
        }
        let evidence = sheet_evidence(&image);
        assert_eq!(evidence.text_line_count, 14);
        assert!(evidence.written_columns.is_some());
    }

    #[test]
    fn a_column_broken_by_paper_counts_once() {
        // Paragraphs of different length leave wide gaps at different heights.
        let text = (0..14).flat_map(|line| {
            let pause = 8 + line * 5 % 11;
            (0..30)
                .filter(move |sign| !(pause..pause + 3).contains(sign))
                .map(move |sign| (80 + sign * 18, 90 + line * 32))
        });
        assert_eq!(signs(14, true, text).text_line_count, 14);
    }

    #[test]
    fn rows_of_numbers_captions_and_short_marks_are_not_written_columns() {
        // Eight columns of numbers, as (rows, digits, row pitch), close
        // together and far apart. Too little of a wide row is ink for a line.
        for (rows, digits, pitch) in [
            (4, 2, 34),
            (5, 1, 24),
            (24, 1, 24),
            (24, 2, 24),
            (14, 3, 32),
        ] {
            for space in [10, 50] {
                let table = (0..rows).flat_map(|row| {
                    (0..8 * digits).map(move |digit| {
                        let along = 80 + digit * 11 + digit / digits * space;
                        (along, 80 + row * pitch)
                    })
                });
                let evidence = signs(8, false, table);
                let name = format!("{rows} rows of {digits} digits, {pitch} by {space} apart");
                assert!(evidence.written_columns.is_none(), "{name}");
                let lines = evidence.text_line_count;
                assert!(
                    lines == rows || space == 50 && lines < rows,
                    "{name}: {lines}"
                );
            }
        }
        let caption =
            (0..3).flat_map(|line| (0..40).map(move |sign| (80 + sign * 14, 600 + line * 24)));
        let evidence = signs(10, false, caption);
        assert!(evidence.written_columns.is_none());
        assert_eq!(evidence.text_line_count, 3);
        // One long column and short ones at its head share one tall block.
        let heads = (0..30).map(|sign| (80 + sign * 18, 80)).chain(
            (1..9).flat_map(|line| (0..2).map(move |sign| (80 + sign * 18, 80 + line * 20))),
        );
        assert!(signs(14, true, heads).written_columns.is_none());
        // Solid bars, as at the edges of a book.
        let mut image = GrayImage::new(760, 760, 235);
        for x in (100..600).filter(|x| x % 100 < 16) {
            (80..680).for_each(|y| image.set(x, y, 30));
        }
        assert!(sheet_evidence(&image).written_columns.is_none());
    }

    #[test]
    fn physical_margins_expand_outward_to_an_integer_raster_crop() {
        let image = GrayImage::new(850, 1_100, 255);
        let result = content_with_margins(
            &image,
            100.0,
            Some(Rect::new(56.0, 46.0, 745.0, 947.0)),
            Some([5.0; 4]),
            None,
        );

        assert_eq!(result.output_rect, Rect::new(36.0, 26.0, 785.0, 987.0));
        assert_eq!(result.margins, [5.0 / 25.4 * 100.0; 4]);
    }

    #[test]
    fn physical_margins_add_output_paper_beyond_page_edges() {
        let image = GrayImage::new(2_199, 3_279, 255);
        let result = content_with_margins(
            &image,
            400.0,
            Some(Rect::new(50.64, 34.66, 2_097.71, 3_145.71)),
            Some([5.0; 4]),
            None,
        );

        assert_eq!(
            result.output_rect,
            Rect::new(-29.0, -45.0, 2_257.0, 3_305.0)
        );
        assert!(result.output_rect.x < 0.0);
        assert!(result.output_rect.y < 0.0);
        assert!(result.output_rect.right() > image.width() as f64);
    }

    #[test]
    fn checked_margin_geometry_rejects_mm_to_pixel_overflow() {
        let error = checked_content_with_margins_for_dimensions(
            10,
            10,
            300.0,
            Some(Rect::new(0.0, 0.0, 10.0, 10.0)),
            Some([1e308; 4]),
            None,
        )
        .unwrap_err();
        assert!(error.contains("finite"));
    }

    fn component_census(columns: usize, rows: usize) -> Vec<Component> {
        let mut components = Vec::with_capacity(columns * rows);
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut jitter = |bound: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) % bound) as usize
        };
        for row in 0..rows {
            for column in 0..columns {
                let left = column * 9 + jitter(5);
                let top = row * 7 + jitter(4);
                components.push(Component {
                    label: components.len() as u32 + 1,
                    area: 4,
                    left,
                    top,
                    right: left + 1,
                    bottom: top + 1,
                });
            }
        }
        components
    }

    fn all_pairs_neighbor_count(components: &[Component], index: usize) -> usize {
        let component = &components[index];
        let (center_x, center_y) = component_center(component);
        components
            .iter()
            .filter(|other| {
                if other.label == component.label {
                    return false;
                }
                let (other_x, other_y) = component_center(other);
                center_x.abs_diff(other_x) <= CENSUS_NEIGHBORHOOD.0
                    && center_y.abs_diff(other_y) <= CENSUS_NEIGHBORHOOD.1
            })
            .count()
    }

    #[test]
    fn grid_neighbor_counts_match_the_all_pairs_scan() {
        let components = component_census(102, 102);
        assert!(components.len() > 10_000);
        let grid =
            ComponentCenterGrid::build(&components, CENSUS_NEIGHBORHOOD.0, CENSUS_NEIGHBORHOOD.1);
        for index in 0..components.len() {
            assert_eq!(
                grid.neighbor_count(&components, index),
                all_pairs_neighbor_count(&components, index),
                "component {index} at {:?}",
                component_center(&components[index])
            );
        }
    }

    #[test]
    fn grid_neighbor_counts_survive_degenerate_geometries() {
        let empty: Vec<Component> = Vec::new();
        ComponentCenterGrid::build(&empty, 40, 24);

        let stacked = vec![
            Component {
                label: 1,
                area: 1,
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            Component {
                label: 2,
                area: 1,
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            Component {
                label: 3,
                area: 1,
                left: 4_000,
                top: 3_000,
                right: 4_000,
                bottom: 3_000,
            },
        ];
        for (neighborhood_x, neighborhood_y) in [(0usize, 0usize), (1, 1), (40, 24)] {
            let grid = ComponentCenterGrid::build(&stacked, neighborhood_x, neighborhood_y);
            assert_eq!(grid.neighbor_count(&stacked, 0), 1);
            assert_eq!(grid.neighbor_count(&stacked, 1), 1);
            assert_eq!(grid.neighbor_count(&stacked, 2), 0);
        }
    }

    #[test]
    fn a_dense_component_census_does_not_pay_an_all_pairs_neighbor_scan() {
        const DEADLINE: Duration = Duration::from_secs(60);
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let components = component_census(500, 400);
            let started = Instant::now();
            let grid = ComponentCenterGrid::build(
                &components,
                CENSUS_NEIGHBORHOOD.0,
                CENSUS_NEIGHBORHOOD.1,
            );
            let mut nearby = 0usize;
            for index in 0..components.len() {
                nearby += grid.neighbor_count(&components, index);
            }
            let _ = sender.send((components.len(), nearby, started.elapsed()));
        });
        let (count, nearby, elapsed) = receiver.recv_timeout(DEADLINE).unwrap_or_else(|_| {
            panic!(
                "counting neighbours for 200 000 components did not finish within {DEADLINE:?}: \
                 the query is scanning every component for every component \
                 (4 x 10^10 centre comparisons) instead of a 3x3 block of centre-bucketed cells"
            )
        });
        assert!(nearby > count * 10, "the census produced no neighbours");
        assert!(
            elapsed < DEADLINE,
            "{count} components took {elapsed:?} to count neighbours"
        );
    }

    fn draw_glyph_line(
        image: &mut GrayImage,
        left: usize,
        top: usize,
        glyphs: usize,
        glyph_width: usize,
        glyph_height: usize,
        gap: usize,
    ) {
        for glyph in 0..glyphs {
            let glyph_left = left + glyph * (glyph_width + gap);
            for y in top..top + glyph_height {
                for x in glyph_left..glyph_left + glyph_width {
                    if x == glyph_left
                        || x + 1 == glyph_left + glyph_width
                        || y == top
                        || y + 1 == top + glyph_height
                    {
                        image.set(x, y, 24);
                    }
                }
            }
        }
    }

    fn iou(left: Rect, right: Rect) -> f64 {
        let x0 = left.x.max(right.x);
        let y0 = left.y.max(right.y);
        let x1 = left.right().min(right.right());
        let y1 = left.bottom().min(right.bottom());
        let intersection = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
        intersection / (left.width * left.height + right.width * right.height - intersection)
    }

    #[test]
    fn recovers_synthetic_content_box_and_ignores_border_shadow() {
        let mut image = GrayImage::new(240, 180, 238);
        for x in 0..240 {
            image.set(x, 3, 30);
            image.set(x, 4, 30);
        }
        for y in (40..140).step_by(14) {
            for word in 0..7 {
                let left = 42 + word * 23;
                for x in left..(left + 18).min(198) {
                    image.set(x, y, 20);
                    image.set(x, y + 1, 20);
                    image.set(x, y + 2, 20);
                }
            }
        }
        image.set(48, 33, 10);
        image.set(49, 33, 10);
        let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
        let expected = Rect::new(42.0, 33.0, 156.0, 96.0);
        assert!(
            iou(result.content.unwrap(), expected) > 0.82,
            "actual={:?}",
            result.content
        );
    }

    #[test]
    fn a_scanner_bed_behind_a_paper_margin_is_not_content() {
        // A scan placed on a larger page: paper margin, then the bed's top
        // band and right wedge, then the sheet.
        let mut image = GrayImage::new(700, 1_000, 236);
        for y in 12..988 {
            for x in 12..688 {
                if y < 70 || x >= 610 {
                    image.set(x, y, 0);
                }
            }
        }
        for row in 0..22 {
            let y = 200 + row * 21;
            for x in (62..560).filter(|x| x % 10 < 6) {
                for y in y..y + 3 {
                    image.set(x, y, 24);
                }
            }
        }

        let content = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]))
            .content
            .expect("the text block is content");

        assert!(
            content.y >= 70.0 && content.right() <= 610.0,
            "the crop kept the scanner bed: {content:?}"
        );
        assert!(
            content.x <= 62.0 && content.y <= 200.0 && content.bottom() >= 643.0,
            "the crop lost text: {content:?}"
        );
    }

    #[test]
    fn sedm_scoring_rejects_isolated_scan_bed_dirt_without_losing_marginalia() {
        let mut image = GrayImage::new(320, 220, 245);
        for y in (55..170).step_by(15) {
            for x in 72..245 {
                if x % 28 < 20 {
                    image.set(x, y, 20);
                    image.set(x, y + 1, 20);
                    image.set(x, y + 2, 20);
                }
            }
        }
        for y in 80..100 {
            for x in 18..21 {
                image.set(x, y, 25);
            }
        }
        for y in 190..205 {
            for x in 290..305 {
                image.set(x, y, 5);
            }
        }
        let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
        let bounds = result.content.unwrap();
        assert!(bounds.x <= 21.0, "marginalia was lost: {bounds:?}");
        assert!(
            bounds.right() < 270.0,
            "isolated dirt expanded crop: {bounds:?}"
        );
    }

    #[test]
    fn competing_fields_trim_a_remote_long_stain_strip() {
        let mut image = GrayImage::new(420, 320, 245);
        for y in (70..245).step_by(16) {
            for x in 92..300 {
                if x % 31 < 20 {
                    for stroke_y in y..y + 4 {
                        image.set(x, stroke_y, 20);
                    }
                }
            }
        }
        for y in 55..275 {
            for x in 404..412 {
                image.set(x, y, 18);
            }
        }
        let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
        let bounds = result.content.unwrap();
        assert!(bounds.right() < 350.0, "remote stain survived: {bounds:?}");
    }

    #[test]
    fn hollow_figure_is_inside_the_detected_content_box() {
        let image = crate::io::png::decode_gray(
            include_bytes!("../tests/fixtures/content-box/hollow-figure.png"),
            400 * 600,
            600,
        )
        .unwrap();
        let bounds = detect_content_and_margins(&image, 150.0, None, None)
            .content
            .unwrap();
        assert_eq!(bounds, Rect::new(60.0, 60.0, 275.0, 440.0));
    }

    #[test]
    fn grayscale_evidence_preserves_table_rules_and_photo_blocks() {
        let mut image = GrayImage::new(360, 260, 245);
        for y in (55..155).step_by(14) {
            for x in 72..245 {
                if x % 30 < 21 {
                    image.set(x, y, 18);
                    image.set(x, y + 1, 18);
                    image.set(x, y + 2, 18);
                }
            }
        }
        for x in 48..312 {
            image.set(x, 205, 35);
            image.set(x, 206, 35);
        }
        for y in 76..143 {
            for x in 282..337 {
                image.set(x, y, if (x / 4 + y / 4) % 2 == 0 { 58 } else { 178 });
            }
        }
        let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
        let bounds = result.content.unwrap();
        assert!(bounds.right() >= 335.0, "photo block was lost: {bounds:?}");
        assert!(bounds.bottom() >= 206.0, "table rule was lost: {bounds:?}");
    }

    #[test]
    fn display_heading_is_hard_protected_above_body_text() {
        let mut image = GrayImage::new(520, 560, 245);
        for x in 30..490 {
            image.set(x, 24, 18);
            image.set(x, 25, 18);
        }
        draw_glyph_line(&mut image, 196, 116, 8, 11, 24, 6);
        for row in 0..14 {
            let top = 210 + row * 19;
            draw_glyph_line(&mut image, 62, top, 13, 6, 10, 4);
            draw_glyph_line(&mut image, 292, top, 13, 6, 10, 4);
        }

        let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
        let bounds = result.content.unwrap();
        assert!(bounds.y <= 116.0, "display heading was trimmed: {bounds:?}");
        let diagnostics = result.diagnostics.unwrap();
        assert!(
            diagnostics
                .protected_blocks
                .iter()
                .any(|block| block.heading_evidence && block.bounds.y_px <= 116),
            "heading evidence was not recorded: {diagnostics:?}"
        );
    }

    #[test]
    fn running_head_is_protected_by_the_page_frame_policy() {
        let mut image = GrayImage::new(700, 1000, 200);
        for y in 40..52 {
            for x in 60..75 {
                image.set(x, y, 20);
            }
            for x in 560..640 {
                image.set(x, y, 20);
            }
        }
        for y in 58..61 {
            for x in 60..641 {
                image.set(x, y, 20);
            }
        }
        for y in (120..900).step_by(18) {
            for line_y in y..y + 2 {
                for x in 60..641 {
                    image.set(x, line_y, 20);
                }
            }
        }

        let result = detect_content_and_margins(&image, 120.0, None, Some([0.0; 4]));
        let bounds = result.content.expect("running head and body are content");
        assert!(bounds.y <= 45.0, "running head was trimmed: {bounds:?}");
        let diagnostics = result.diagnostics.expect("content diagnostics");
        assert!(
            diagnostics
                .accepted_trims
                .iter()
                .flat_map(|trim| trim.removed_blocks.iter())
                .all(|block| block.bounds.y_px > 60),
            "the in-frame running head entered an accepted trim: {diagnostics:?}"
        );
    }

    #[test]
    fn isolated_running_head_and_underline_far_above_body_are_content() {
        let mut image = GrayImage::new(700, 1_000, 236);
        draw_glyph_line(&mut image, 62, 92, 18, 6, 11, 4);
        for x in 60..641 {
            image.set(x, 124, 22);
            image.set(x, 125, 22);
        }
        for row in 0..22 {
            let top = 420 + row * 21;
            draw_glyph_line(&mut image, 62, top, 15, 6, 11, 4);
            draw_glyph_line(&mut image, 360, top, 15, 6, 11, 4);
        }

        let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
        let bounds = result
            .content
            .expect("header, underline, and body are content");

        assert!(
            bounds.y <= 92.0,
            "isolated running head was trimmed: {bounds:?}"
        );
        assert!(
            bounds.right() >= 640.0,
            "running-head underline was trimmed: {bounds:?}"
        );
    }

    #[test]
    fn scanner_noise_band_above_running_head_stays_excluded() {
        let mut image = GrayImage::new(700, 1_000, 236);
        for y in 0..10 {
            for x in 0..700 {
                image.set(x, y, 18 + ((x + y) % 9) as u8);
            }
        }
        draw_glyph_line(&mut image, 62, 92, 18, 6, 11, 4);
        for x in 60..641 {
            image.set(x, 124, 22);
            image.set(x, 125, 22);
        }
        for row in 0..22 {
            let top = 420 + row * 21;
            draw_glyph_line(&mut image, 62, top, 15, 6, 11, 4);
            draw_glyph_line(&mut image, 360, top, 15, 6, 11, 4);
        }

        let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
        let bounds = result.content.expect("running head and body are content");

        assert!(bounds.y > 10.0, "scanner-edge band survived: {bounds:?}");
        assert!(
            bounds.y <= 92.0,
            "running head was trimmed with the band: {bounds:?}"
        );
    }

    #[test]
    fn fragmented_gutter_ends_do_not_expand_the_content_box() {
        let mut image = GrayImage::new(600, 800, 242);
        draw_glyph_line(&mut image, 150, 95, 22, 7, 12, 5);
        for row in 0..18 {
            draw_glyph_line(&mut image, 145, 165 + row * 25, 24, 6, 11, 4);
        }
        draw_glyph_line(&mut image, 205, 720, 12, 7, 12, 5);

        // Thresholded gutter texture is not one solid border component. The
        // clipped border mask leaves small fragments that dilation clusters
        // into tall blocks at the two page-frame ends.
        for top in (0..210).step_by(11) {
            let left = 35 + (top / 11 % 5) * 5;
            for y in top..(top + 8).min(image.height()) {
                for x in left..left + 4 {
                    image.set(x, y, 18);
                }
            }
        }
        for top in (748..800).step_by(10) {
            let left = 32 + (top / 10 % 6) * 5;
            for y in top..(top + 8).min(image.height()) {
                for x in left..left + 4 {
                    image.set(x, y, 18);
                }
            }
        }

        let calibration = calibration_at_150_dpi(4.0, 40.0);
        let bounds = calibrated_content(&image, None, calibration)
            .content
            .expect("authored text is content");
        assert!(bounds.x >= 140.0, "gutter fragments survived: {bounds:?}");
        assert!(
            bounds.y >= 90.0,
            "top gutter fragments survived: {bounds:?}"
        );
        assert!(
            bounds.bottom() <= 735.0,
            "bottom gutter fragments survived: {bounds:?}"
        );
    }

    fn calibrated_text_page() -> (GrayImage, PageCalibration) {
        (
            GrayImage::new(1_096, 1_626, 244),
            PageCalibration {
                effective_dpi: 150.0,
                stroke_width_px: 4.0,
                x_height_px: 40.0,
                valid: true,
                config: CalibrationConfig::default(),
            },
        )
    }

    #[test]
    fn glyphs_cut_by_the_raster_edge_keep_their_words_in_the_crop() {
        let (mut image, calibration) = calibrated_text_page();
        // A tight scan crop: every line's first glyph touches the left border.
        for row in 0..25 {
            draw_glyph_line(&mut image, 0, 312 + row * 31, 60, 4, 12, 7);
        }
        let bounds = detect_content_and_margins_calibrated(
            &image,
            None,
            150.0,
            None,
            Some([0.0; 4]),
            calibration,
        )
        .content
        .expect("authored text is content");
        assert!(
            bounds.x <= 1.0,
            "the line-initial glyphs were cropped away: {bounds:?}"
        );
    }

    fn footnote_page_below_a_fold_shadow() -> GrayImage {
        let mut image = GrayImage::new(1_096, 1_626, 244);
        for row in 0..25 {
            draw_glyph_line(&mut image, 400, 312 + row * 31, 60, 4, 12, 7);
            draw_glyph_line(&mut image, 125, 312 + row * 31, 18, 4, 12, 7);
        }
        for x in 120..522 {
            if x % 3 != 0 {
                image.set(x, 1_484, 70);
            }
        }
        draw_glyph_line(&mut image, 125, 1_500, 33, 2, 6, 7);
        draw_glyph_line(&mut image, 125, 1_526, 33, 2, 6, 7);
        for y in 0..image.height() {
            for x in 0..16 {
                let shading = (40 + x * 9 + (y % 7) * 3).min(244);
                image.set(x, y, shading as u8);
            }
        }
        image
    }

    #[test]
    fn footnotes_near_the_page_edge_survive_a_full_page_of_body_text() {
        let calibration = PageCalibration {
            effective_dpi: 150.0,
            stroke_width_px: 4.0,
            x_height_px: 40.0,
            valid: true,
            config: CalibrationConfig::default(),
        };
        let image = footnote_page_below_a_fold_shadow();
        let result = detect_content_and_margins_calibrated(
            &image,
            None,
            150.0,
            None,
            Some([0.0; 4]),
            calibration,
        );
        let bounds = result.content.expect("authored text is content");
        assert!(
            bounds.bottom() >= 1_532.0,
            "footnote block below the body text was cropped away: {bounds:?}"
        );
        assert!(
            bounds.x >= 100.0,
            "the fold shadow was taken for content: {bounds:?}"
        );
        let diagnostics = result.diagnostics.expect("analysis reports diagnostics");
        let text_bounds = diagnostics
            .text_mask
            .bounds
            .expect("text lines were detected");
        assert!(
            text_bounds.y_px + text_bounds.height_px >= 1_532,
            "the footnote lines never earned text evidence: {text_bounds:?}",
        );
    }

    #[test]
    fn a_leaf_carrying_only_a_fold_shadow_yields_no_crop_box() {
        let calibration = PageCalibration {
            effective_dpi: 150.0,
            stroke_width_px: 4.0,
            x_height_px: 40.0,
            valid: true,
            config: CalibrationConfig::default(),
        };
        let mut image = GrayImage::new(600, 800, 244);
        for y in 0..image.height() {
            for x in 0..18 {
                let shading = (26 + x * 11 + (y % 5) * 4).min(244);
                image.set(x, y, shading as u8);
            }
        }
        for speck in 0..12 {
            let x = 120 + speck * 34;
            let y = 90 + (speck % 5) * 130;
            image.set(x, y, 60);
            image.set(x + 1, y, 70);
        }
        for y in (72..744).step_by(28) {
            for x in 24..28 {
                image.set(x, y, 220);
                image.set(x, y + 1, 218);
            }
        }

        let content = detect_content_and_margins_calibrated(
            &image,
            None,
            150.0,
            None,
            Some([0.0; 4]),
            calibration,
        )
        .content;
        assert!(
            content.is_none(),
            "a blank leaf's fold shadow was published as a content box: {content:?}",
        );
    }

    #[test]
    fn an_edge_hugging_sliver_is_not_a_content_box() {
        assert!(is_edge_sliver(
            PixelBounds {
                left: 0,
                top: 40,
                right: 14,
                bottom: 2_060,
            },
            2_238,
            3_252,
        ));
        assert!(is_edge_sliver(
            PixelBounds {
                left: 2_200,
                top: 40,
                right: 2_237,
                bottom: 3_000,
            },
            2_238,
            3_252,
        ));
        assert!(!is_edge_sliver(
            PixelBounds {
                left: 0,
                top: 40,
                right: 400,
                bottom: 3_000,
            },
            2_238,
            3_252,
        ));
    }

    #[test]
    fn crop_evidence_requires_page_ink_rather_than_edge_dirt() {
        // Measured on the calibration book's page 3 verso: a blank leaf's fold
        // shadow reaches 0.22 per mille of text ink and 0.47 of retained ink.
        assert!(!crop_evidence_supports_bounds(415, 872, None, 1_138, 1_626));
        // A page of prose on the same leaf.
        assert!(crop_evidence_supports_bounds(
            88_489, 90_767, None, 1_138, 1_626
        ));
        // Line art never enters the text mask; retained ink answers for it.
        assert!(crop_evidence_supports_bounds(0, 51_128, None, 700, 1_000));
        let mut picture = BinaryImage::new(2_238, 3_252);
        for y in 500..1_500 {
            for x in 400..1_400 {
                picture.set(x, y, true);
            }
        }
        assert!(crop_evidence_supports_bounds(
            0,
            0,
            Some(&picture),
            2_238,
            3_252
        ));
    }

    #[test]
    fn isolated_two_glyph_folio_earns_a_sparse_content_box() {
        let mut image = GrayImage::new(360, 480, 246);
        for left in [170, 177] {
            for y in 445..452 {
                for x in left..left + 2 {
                    image.set(x, y, 80);
                }
            }
            for y in 445..447 {
                for x in left..left + 5 {
                    image.set(x, y, 80);
                }
            }
            for x in left..left + 4 {
                image.set(x, 448, 80);
            }
        }

        let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
        let content = result.content.expect("the two-glyph folio is page content");
        assert!(
            content.x <= 170.0,
            "left folio stroke was clipped: {content:?}"
        );
        assert!(
            content.y <= 445.0,
            "top folio stroke was clipped: {content:?}"
        );
        assert!(
            content.right() >= 181.0,
            "folio right edge was clipped: {content:?}"
        );
        assert!(
            content.bottom() >= 452.0,
            "folio bottom edge was clipped: {content:?}"
        );
    }

    #[test]
    fn sparse_speck_groups_never_earn_a_content_box() {
        type SpeckCase<'a> = (&'a str, usize, usize, &'a [(usize, usize)]);
        let cases: &[SpeckCase<'_>] = &[
            ("two-central-5x6", 5, 6, &[(170, 230), (180, 230)]),
            ("three-corner-4x4", 4, 4, &[(8, 8), (16, 8), (24, 8)]),
            (
                "four-fold-5x6",
                5,
                6,
                &[(330, 180), (338, 190), (330, 205), (338, 215)],
            ),
            (
                "four-mixed-5x6",
                5,
                6,
                &[(8, 8), (170, 230), (338, 120), (338, 440)],
            ),
        ];
        for &(name, speck_width, speck_height, positions) in cases {
            let mut image = GrayImage::new(360, 480, 246);
            for &(left, top) in positions {
                for y in top..top + speck_height {
                    for x in left..left + speck_width {
                        image.set(x, y, 70);
                    }
                }
            }

            let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
            assert_eq!(
                result.content, None,
                "{name} dust produced a crop: {:?}",
                result.content
            );
        }
    }

    /// Paper whose local contrast is high enough to feed the faint-stroke
    /// rescue's row-support profile, as a real scan's grain does.
    fn textured_paper(width: usize, height: usize) -> GrayImage {
        let mut image = GrayImage::new(width, height, 246);
        for y in 0..height {
            for x in 0..width {
                if (x * 29 + y * 17) % 11 == 0 {
                    image.set(x, y, 226);
                }
            }
        }
        image
    }

    fn draw_body_text(image: &mut GrayImage, top: usize, bottom: usize) {
        let mut y = top;
        while y + 14 <= bottom {
            let mut x = 60;
            while x + 4 <= 300 {
                for stroke_y in y..y + 14 {
                    for stroke_x in x..x + 4 {
                        image.set(stroke_x, stroke_y, 40);
                    }
                }
                x += 12;
            }
            y += 24;
        }
    }

    /// Faint marks are only ever rescued through their local contrast, so a
    /// synthetic stroke needs the grain a scan has for the rescue to restore
    /// more than its rim.
    fn draw_faint_marks(
        image: &mut GrayImage,
        left: usize,
        top: usize,
        width: usize,
        height: usize,
        advance: usize,
        columns: usize,
    ) {
        for column in 0..columns {
            let start = left + column * advance;
            for y in top..top + height {
                for x in start..start + width {
                    image.set(x, y, if (x + y) % 2 == 0 { 205 } else { 170 });
                }
            }
        }
    }

    #[test]
    fn a_faint_speck_near_the_text_cannot_raise_the_content_box() {
        let mut image = textured_paper(360, 520);
        draw_body_text(&mut image, 240, 430);
        // Close enough to the body block to qualify as supported marginalia,
        // which is what let this mark set the crop before it was required to
        // survive despeckling.
        for y in 150..153 {
            for x in 200..202 {
                image.set(x, y, 212);
            }
        }

        let content = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]))
            .content
            .expect("body text must produce a content box");

        assert!(
            content.y >= 240.0,
            "a speck the page cleanup discards raised the box top to {}",
            content.y
        );
    }

    #[test]
    fn faint_marks_above_the_text_still_set_the_content_box() {
        let mut image = textured_paper(360, 520);
        draw_body_text(&mut image, 240, 430);
        draw_faint_marks(&mut image, 100, 40, 4, 14, 10, 14);

        let content = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]))
            .content
            .expect("body text must produce a content box");

        assert!(
            content.y <= 40.0,
            "a faint heading the binarizer missed was excluded from the box top: {}",
            content.y
        );
    }

    #[test]
    fn sparse_numeric_margin_inside_rejected_picture_rail_stays_in_crop_box() {
        let mut image = GrayImage::new(520, 720, 244);
        for row in 0..14 {
            let top = 150 + row * 34;
            draw_glyph_line(&mut image, 120, top, 22, 5, 14, 5);
            if row % 3 == 0 {
                draw_glyph_line(&mut image, 36, top, 2, 5, 12, 2);
            }
        }

        let mut picture = BinaryImage::new(image.width(), image.height());
        // A full-height outer rail is rejected as crop authority. The small
        // rectangles are the owner’s detached edge islands over the sparse
        // numeric margin column; they must remain rejected as picture, while
        // their underlying glyph ink returns as text content.
        for y in 0..image.height() {
            for x in 0..25 {
                picture.set(x, y, true);
            }
        }
        for row in (0..14).step_by(3) {
            let top = 150 + row * 34;
            for y in top..top + 14 {
                for x in 30..35 {
                    picture.set(x, y, true);
                }
            }
        }
        let calibration = calibration_at_150_dpi(4.0, 14.0);
        let qualification = qualify_picture_mask_for_crop_with_authority(&picture, None, None);
        assert_eq!(binary_bounds(&qualification.included), None);
        assert!(
            qualification.excluded.get(5, 300),
            "the rail was not rejected"
        );
        let thresholded = threshold_local(
            &image,
            25,
            LocalThreshold::Wolf {
                k: 0.5,
                deviation_floor: 3.0,
                minimum_percentile: 0.01,
                hard_ink: 48,
                hard_paper: 248,
            },
        );
        let restored = restore_structured_text_from_rejected_picture_rail(
            &thresholded,
            &qualification.excluded,
            calibration,
        );
        assert!(
            restored.count_black() > 0,
            "the sparse margin column did not earn structured-text rescue"
        );
        assert!(
            (0..25).all(|x| (0..image.height()).all(|y| !restored.get(x, y))),
            "picture-rail pixels were restored as text"
        );
        assert_eq!(
            structured_text_edge_sides(&qualification.excluded, &restored, calibration),
            CROP_ARTIFACT_LEFT,
            "the crop envelope did not recognize text beside the rejected rail"
        );

        let bounds = calibrated_content(&image, Some(&picture), calibration)
            .content
            .expect("body and margin text are content");
        assert!(
            bounds.x <= 36.0,
            "the numeric margin was cropped with the rejected rail: {bounds:?}"
        );
        assert!(bounds.right() >= 335.0, "body text was cropped: {bounds:?}");
    }

    #[test]
    fn a_rejected_picture_halo_cannot_shorten_an_independent_stroke() {
        for scale in [1, 2, 4] {
            let n = 480 * scale;
            let dpi = 150. * scale as f64;
            let mut body = GrayImage::new(n, n, 246);
            for row in 0..10 {
                draw_glyph_line(
                    &mut body,
                    100 * scale,
                    (60 + row * 34) * scale,
                    16,
                    7 * scale,
                    18 * scale,
                    14 * scale,
                );
            }
            for side in 0..4 {
                let point = |i, j| match side {
                    0 => (i, j),
                    1 => (n - 1 - i, j),
                    2 => (j, i),
                    _ => (j, n - 1 - i),
                };
                let mut page = body.clone();
                let start = 40 * scale;
                for i in start..start + 7 * scale {
                    let (x, y) = point(i, n / 2);
                    page.set(x, y, 0);
                }
                let (x, y) = point(start, n / 2);
                for overlap in [0, 1, 2] {
                    let mut halo = BinaryImage::new(n, n);
                    for i in 0..start + overlap {
                        for j in n / 3..2 * n / 3 {
                            let (u, v) = point(i, j);
                            halo.set(u, v, true);
                        }
                    }
                    let crop = detect_content_and_margins_calibrated_with_crop_authority(
                        &page,
                        Some(&halo),
                        None,
                        [None, None],
                        None,
                        dpi,
                        None,
                        Some([0.; 4]),
                        PageCalibration {
                            effective_dpi: dpi,
                            stroke_width_px: 3. * scale as f64,
                            x_height_px: 14. * scale as f64,
                            valid: true,
                            config: CalibrationConfig::default(),
                        },
                    )
                    .content
                    .unwrap();
                    assert!(
                        crop.x <= x as f64
                            && crop.y <= y as f64
                            && crop.right() > x as f64
                            && crop.bottom() > y as f64,
                        "{dpi} dpi side {side} overlap {overlap} stroke ({x},{y}) crop {crop:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_white_gap_keeps_a_separate_stem_out_of_the_scanner_rim() {
        for scale in [1, 2, 4] {
            let n = 480 * scale;
            let dpi = 150. * scale as f64;
            let mut body = GrayImage::new(n, n, 246);
            for row in 0..10 {
                draw_glyph_line(
                    &mut body,
                    100 * scale,
                    (60 + row * 34) * scale,
                    16,
                    7 * scale,
                    18 * scale,
                    14 * scale,
                );
            }
            for side in 0..4 {
                let point = |x, y| match side {
                    0 => (x, y),
                    1 => (n - 1 - x, y),
                    2 => (y, x),
                    _ => (y, n - 1 - x),
                };
                let mut page = body.clone();
                let mut rail = BinaryImage::new(n, n);
                for y in 0..n {
                    for x in 0..4 * scale {
                        let (u, v) = point(x, y);
                        rail.set(u, v, true);
                        page.set(u, v, 0);
                    }
                }
                let measure = |image: &GrayImage| {
                    let result = detect_content_and_margins_calibrated_with_crop_authority(
                        image,
                        None,
                        None,
                        [None, None],
                        Some(&rail),
                        dpi,
                        None,
                        Some([0.; 4]),
                        PageCalibration {
                            effective_dpi: dpi,
                            stroke_width_px: 3. * scale as f64,
                            x_height_px: 14. * scale as f64,
                            valid: true,
                            config: CalibrationConfig::default(),
                        },
                    );
                    let d = result.diagnostics.unwrap();
                    (
                        result.content.unwrap(),
                        d.size_voting_bounds.or(d.shipped_bounds),
                    )
                };
                let (_, vote) = measure(&page);
                for gap in [1, 2] {
                    let mut marked = page.clone();
                    let (x, y) = point(4 * scale + gap, n / 2);
                    for i in 0..7 * scale {
                        let (u, v) = point(4 * scale + gap, n / 2 + i);
                        marked.set(u, v, 0);
                    }
                    let (crop, marked_vote) = measure(&marked);
                    assert!(
                        crop.x <= x as f64
                            && crop.y <= y as f64
                            && crop.right() > x as f64
                            && crop.bottom() > y as f64,
                        "{dpi} dpi side {side} gap {gap} stem ({x},{y}) crop {crop:?}"
                    );
                    // The original size voter already includes the 28px horizontal
                    // rule at 600 dpi when two white rows separate it from the bar.
                    let mut expected = vote.unwrap();
                    if scale == 4 && gap == 2 && side >= 2 {
                        if side == 2 {
                            expected.height_px += expected.y_px - y;
                            expected.y_px = y;
                        } else {
                            expected.height_px = y + 1 - expected.y_px;
                        }
                    }
                    assert_eq!(
                        marked_vote,
                        Some(expected),
                        "{dpi} dpi side {side} gap {gap}"
                    );
                }
            }
        }
    }

    #[test]
    fn crop_conserves_a_digit_joined_to_a_rail_without_a_size_vote() {
        let mut image = GrayImage::new(600, 800, 246);
        for row in 0..12 {
            draw_glyph_line(&mut image, 100, 60 + row * 34, 18, 7, 18, 14);
        }
        let mut acquisition = BinaryImage::new(600, 800);
        for y in 0..800 {
            for x in 0..4 {
                acquisition.set(x, y, true);
                image.set(x, y, 0);
            }
        }
        let crop = |page: &GrayImage| {
            detect_content_and_margins_calibrated_with_crop_authority(
                page,
                None,
                None,
                [None, None],
                Some(&acquisition),
                150.0,
                None,
                Some([0.; 4]),
                PageCalibration {
                    effective_dpi: 150.,
                    stroke_width_px: 3.,
                    x_height_px: 14.,
                    valid: true,
                    config: CalibrationConfig::default(),
                },
            )
        };
        let reference = crop(&image);
        for y in 400..414 {
            for x in 4..15 {
                if y == 400 || (x >= 7 && (!(9..13).contains(&x) || y >= 412)) {
                    image.set(x, y, 0);
                }
            }
        }
        let result = crop(&image);
        let body = reference.content.unwrap();
        let shipped = result.content.unwrap();
        assert!(
            body.x > 50. && shipped.x <= 7.,
            "body {body:?} crop {shipped:?}"
        );
        let diagnostics = result.diagnostics.unwrap();
        assert_eq!(
            diagnostics.size_voting_bounds,
            reference.diagnostics.unwrap().shipped_bounds
        );
    }

    #[test]
    fn scanner_bed_does_not_claim_a_connected_thin_stem() {
        let mut image = GrayImage::new(600, 800, 246);
        for y in 0..800 {
            for x in 0..40 {
                image.set(x, y, 10);
            }
        }
        for x in 40..60 {
            image.set(x, 400, 10);
        }
        let bed = crate::edge_artifacts::scanner_bed_mask(&image, 14.);
        assert!(bed.get(20, 400));
        assert!(!bed.get(58, 400));
    }

    #[test]
    fn acquisition_carved_gutter_picture_halo_stays_excluded_from_crop() {
        let mut image = GrayImage::new(600, 800, 246);
        for row in 0..6 {
            draw_glyph_line(&mut image, 100, 60 + row * 34, 18, 7, 18, 14);
        }
        // Frame-attached gutter shadow in the right 1/8 corridor whose outer
        // columns are covered by an owned acquisition ribbon.
        let mut picture = BinaryImage::new(600, 800);
        for y in 640..796 {
            for x in 550..600 {
                picture.set(x, y, true);
            }
        }
        let mut acquisition = BinaryImage::new(600, 800);
        for y in 620..800 {
            for x in 572..600 {
                acquisition.set(x, y, true);
            }
        }
        let calibration = calibration_at_150_dpi(3.0, 14.0);
        let cropped = detect_content_and_margins_calibrated_with_crop_authority(
            &image,
            Some(&picture),
            None,
            [None, None],
            Some(&acquisition),
            150.0,
            None,
            Some([0.0; 4]),
            calibration,
        )
        .content
        .expect("upper body text is content");
        assert!(
            cropped.bottom() < 340.0 && cropped.right() < 480.0,
            "acquisition-carved gutter halo must not expand crop: {cropped:?}"
        );

        // A genuine interior picture remains included alongside the excluded gutter rail.
        for y in 500..650 {
            for x in 180..320 {
                picture.set(x, y, true);
            }
        }
        let with_interior = detect_content_and_margins_calibrated_with_crop_authority(
            &image,
            Some(&picture),
            None,
            [None, None],
            Some(&acquisition),
            150.0,
            None,
            Some([0.0; 4]),
            calibration,
        )
        .content
        .expect("body text and interior picture are content");
        assert!(
            with_interior.bottom() >= 640.0 && with_interior.right() < 480.0,
            "interior picture must stay while gutter halo stays excluded: {with_interior:?}"
        );
    }

    #[test]
    fn removed_scanner_rail_preserves_separate_marginal_illustration_on_both_sides_and_rotations() {
        let rotate_gray_cw = |src: &GrayImage| {
            let mut dst = GrayImage::new(src.height(), src.width(), 246);
            for y in 0..src.height() {
                for x in 0..src.width() {
                    dst.set(src.height() - 1 - y, x, src.get(x, y));
                }
            }
            dst
        };
        let rotate_binary_cw = |src: &BinaryImage| {
            let mut dst = BinaryImage::new(src.height(), src.width());
            for y in 0..src.height() {
                for x in 0..src.width() {
                    if src.get(x, y) {
                        dst.set(src.height() - 1 - y, x, true);
                    }
                }
            }
            dst
        };
        let rotate_rect_cw = |rect: (usize, usize, usize, usize), width: usize, height: usize| {
            let (x0, y0, x1, y1) = rect;
            let _ = width;
            // Exclusive [x0, x1) x [y0, y1) -> CW: x' = height - y1..height - y0, y' = x0..x1
            (height - y1, x0, height - y0, x1)
        };
        let calibration = calibration_at_150_dpi(3.0, 14.0);

        for on_left in [false, true] {
            let (width, height) = (600usize, 800usize);
            let mut image = GrayImage::new(width, height, 246);
            for row in 0..10 {
                draw_glyph_line(&mut image, 160, 140 + row * 40, 12, 7, 18, 14);
            }
            // Narrow pale marginal illustration (no independently qualifying dark
            // text; relies on its picture mask) wholly inside the outer 1/8
            // corridor (75 px wide), floating clear of the page frame.
            let illus = if on_left {
                (32usize, 220usize, 66usize, 360usize)
            } else {
                (534usize, 220usize, 568usize, 360usize)
            };
            for y in illus.1..illus.3 {
                for x in illus.0..illus.2 {
                    image.set(x, y, 226);
                }
            }
            // Separate frame-attached scanner rail on the SAME side (wider than
            // the 1/40 thin side-edge rail zone so picture qualification owns it),
            // completely removed by acquisition cleanup, plus a partial-carve
            // case that leaves a detached halo from the rail.
            let rail = if on_left {
                (0usize, 560usize, 28usize, 780usize)
            } else {
                (572usize, 560usize, 600usize, 780usize)
            };
            let mut picture = BinaryImage::new(width, height);
            for y in illus.1..illus.3 {
                for x in illus.0..illus.2 {
                    picture.set(x, y, true);
                }
            }
            for y in rail.1..rail.3 {
                for x in rail.0..rail.2 {
                    picture.set(x, y, true);
                }
            }
            // Complete removal of the rail by acquisition cleanup.
            let mut acquisition = BinaryImage::new(width, height);
            for y in rail.1..rail.3 {
                for x in rail.0..rail.2 {
                    acquisition.set(x, y, true);
                }
            }

            let mut cur_image = image.clone();
            let mut cur_picture = picture.clone();
            let mut cur_acquisition = acquisition.clone();
            let mut cur_illus = illus;
            for turns in 0..4 {
                let bounds = detect_content_and_margins_calibrated_with_crop_authority(
                    &cur_image,
                    Some(&cur_picture),
                    None,
                    [None, None],
                    Some(&cur_acquisition),
                    150.0,
                    None,
                    Some([0.0; 4]),
                    calibration,
                )
                .content
                .expect("body text and marginal illustration are content");
                assert!(
                    bounds.x <= cur_illus.0 as f64 + 1.0
                        && bounds.y <= cur_illus.1 as f64 + 1.0
                        && bounds.right() >= cur_illus.2 as f64 - 1.0
                        && bounds.bottom() >= cur_illus.3 as f64 - 1.0,
                    "on_left={on_left}, turns={turns}: marginal illustration {cur_illus:?} was cropped out of {bounds:?}"
                );
                let (w, h) = (cur_image.width(), cur_image.height());
                cur_image = rotate_gray_cw(&cur_image);
                cur_picture = rotate_binary_cw(&cur_picture);
                cur_acquisition = rotate_binary_cw(&cur_acquisition);
                cur_illus = rotate_rect_cw(cur_illus, w, h);
            }

            // Partial removal leaving a detached 10 px halo from the rail
            // alongside the separate marginal illustration: halo is excluded by
            // its own raw component, while the separate illustration stays.
            let mut partial_acq = BinaryImage::new(width, height);
            let carved = if on_left {
                (0usize, 560usize, 18usize, 780usize)
            } else {
                (582usize, 560usize, 600usize, 780usize)
            };
            for y in carved.1..carved.3 {
                for x in carved.0..carved.2 {
                    partial_acq.set(x, y, true);
                }
            }
            let partial_bounds = detect_content_and_margins_calibrated_with_crop_authority(
                &image,
                Some(&picture),
                None,
                [None, None],
                Some(&partial_acq),
                150.0,
                None,
                Some([0.0; 4]),
                calibration,
            )
            .content
            .expect("body text and marginal illustration are content");
            assert!(
                partial_bounds.x <= illus.0 as f64 + 1.0
                    && partial_bounds.right() >= illus.2 as f64 - 1.0,
                "on_left={on_left}: marginal illustration must stay when rail halo is carved: {partial_bounds:?}"
            );
            assert!(
                partial_bounds.bottom() < 550.0,
                "on_left={on_left}: carved rail halo must stay excluded: {partial_bounds:?}"
            );

            // Manual picture authority still overrides a frame-attached rail.
            let mut manual = BinaryImage::new(width, height);
            for y in rail.1..rail.3 {
                for x in rail.0..rail.2 {
                    manual.set(x, y, true);
                }
            }
            let manual_qual = qualify_picture_mask_for_crop_with_authority(
                &picture.subtract(&partial_acq),
                Some(&picture),
                Some(&manual),
            );
            let manual_bounds = manual_qual
                .bounds_excluding_fragmented_artifacts(
                    &[(
                        PixelBounds {
                            left: rail.0,
                            top: rail.1,
                            right: rail.2 - 1,
                            bottom: rail.3 - 1,
                        },
                        CROP_ARTIFACT_LEFT | CROP_ARTIFACT_RIGHT,
                    )],
                    width,
                    height,
                    calibration,
                )
                .expect("manual authority keeps carved rail component");
            assert!(
                manual_bounds.bottom >= rail.3 - 1,
                "on_left={on_left}: manual picture authority must override rail/contaminated exclusion: {manual_bounds:?}"
            );

            // Surviving leftover rail STILL touching the raster edge (no
            // acquisition cleanup) alongside a separate marginal stamp/photo on
            // the same side: the leftover rail is excluded while the separate
            // stamp stays in the crop.
            let surviving_rail_bounds = detect_content_and_margins_calibrated_with_crop_authority(
                &image,
                Some(&picture),
                None,
                [None, None],
                None,
                150.0,
                None,
                Some([0.0; 4]),
                calibration,
            )
            .content
            .expect("body text and marginal stamp are content");
            assert!(
                surviving_rail_bounds.x <= illus.0 as f64 + 1.0
                    && surviving_rail_bounds.right() >= illus.2 as f64 - 1.0,
                "on_left={on_left}: leftover edge-touching rail must not drop a separate stamp on the same side: {surviving_rail_bounds:?}"
            );
            assert!(
                surviving_rail_bounds.bottom() < 550.0,
                "on_left={on_left}: leftover edge-touching rail itself stays excluded: {surviving_rail_bounds:?}"
            );
        }
    }

    #[test]
    fn fragmented_edge_block_does_not_drop_unrelated_marginal_stamp_on_same_side() {
        let mut image = GrayImage::new(600, 800, 242);
        draw_glyph_line(&mut image, 150, 95, 22, 7, 12, 5);
        for row in 0..18 {
            draw_glyph_line(&mut image, 145, 165 + row * 25, 24, 6, 11, 4);
        }
        draw_glyph_line(&mut image, 205, 720, 12, 7, 12, 5);
        let mut picture = BinaryImage::new(image.width(), image.height());
        // Fragmented gutter cluster touching the top frame on the left side.
        for top in (0..180).step_by(11) {
            let left = 35 + (top / 11 % 5) * 5;
            for y in top..(top + 8).min(image.height()) {
                for x in left..left + 4 {
                    image.set(x, y, 18);
                    picture.set(x, y, true);
                }
            }
        }
        // Separate pale marginal stamp well below the fragmented cluster on the
        // same left side, inside the outer 1/8 corridor.
        for y in 360..460 {
            for x in 30..64 {
                image.set(x, y, 224);
                picture.set(x, y, true);
            }
        }
        let calibration = PageCalibration {
            effective_dpi: 150.0,
            stroke_width_px: 4.0,
            x_height_px: 40.0,
            valid: true,
            config: CalibrationConfig::default(),
        };
        let bounds = detect_content_and_margins_calibrated(
            &image,
            Some(&picture),
            150.0,
            None,
            Some([0.0; 4]),
            calibration,
        )
        .content
        .expect("body text and marginal stamp are content");
        assert!(
            bounds.y >= 90.0,
            "top fragmented cluster must stay excluded: {bounds:?}"
        );
        assert!(
            bounds.x <= 32.0,
            "separate marginal stamp on the same side must stay in the crop: {bounds:?}"
        );
    }

    #[test]
    fn rejected_picture_rails_cannot_protect_seam_ink_as_text_content() {
        let mut image = GrayImage::new(600, 800, 244);
        draw_glyph_line(&mut image, 150, 95, 15, 8, 24, 16);
        for row in 0..16 {
            draw_glyph_line(&mut image, 145, 165 + row * 35, 16, 7, 20, 15);
        }
        draw_glyph_line(&mut image, 205, 720, 10, 8, 24, 16);

        // Deskew leaves short coherent ends of the inner gutter near opposite
        // corners. Their row density is text-like enough to be protected if
        // the automatic picture owner is allowed to establish crop authority
        // before its frame-rail qualification is applied.
        for segment in 0..14 {
            let top = 31 + segment * 8;
            for y in top..top + 5 {
                for x in 590..600 {
                    image.set(x, y, 18);
                }
            }
        }
        for segment in 0..4 {
            let top = 760 + segment * 9;
            for y in top..(top + 6).min(image.height()) {
                for x in 3..27 {
                    image.set(x, y, 18);
                }
            }
        }

        let mut picture = BinaryImage::new(image.width(), image.height());
        for y in 0..260 {
            for x in 570..600 {
                picture.set(x, y, true);
            }
        }
        for y in 600..800 {
            for x in 0..35 {
                picture.set(x, y, true);
            }
        }
        let calibration = calibration_at_150_dpi(4.0, 27.0);
        let bounds = calibrated_content(&image, Some(&picture), calibration)
            .content
            .expect("authored title text is content");
        assert!(
            bounds.x >= 140.0,
            "lower seam end pinned left crop: {bounds:?}"
        );
        assert!(
            bounds.right() <= 500.0,
            "upper seam end pinned right crop: {bounds:?}"
        );
        assert!(bounds.y <= 100.0, "title was cropped: {bounds:?}");
        assert!(bounds.bottom() >= 740.0, "footer was cropped: {bounds:?}");
    }

    #[test]
    fn crop_only_edge_filter_overrides_false_picture_ownership() {
        let mut image = GrayImage::new(600, 800, 242);
        draw_glyph_line(&mut image, 150, 95, 22, 7, 12, 5);
        for row in 0..18 {
            draw_glyph_line(&mut image, 145, 165 + row * 25, 24, 6, 11, 4);
        }
        draw_glyph_line(&mut image, 205, 720, 12, 7, 12, 5);
        let mut picture = BinaryImage::new(image.width(), image.height());
        for top in (0..210).step_by(11) {
            let left = 35 + (top / 11 % 5) * 5;
            for y in top..(top + 8).min(image.height()) {
                for x in left..left + 4 {
                    image.set(x, y, 18);
                    picture.set(x, y, true);
                }
            }
        }
        for top in (748..800).step_by(10) {
            let left = 32 + (top / 10 % 6) * 5;
            for y in top..(top + 8).min(image.height()) {
                for x in left..left + 4 {
                    image.set(x, y, 18);
                    picture.set(x, y, true);
                }
            }
        }
        // A central stamp remains semantic picture content. The crop-only
        // override must not alter or discard its ownership.
        for y in 510..590 {
            for x in 260..340 {
                if x == 260 || x == 339 || y == 510 || y == 589 {
                    picture.set(x, y, true);
                }
            }
        }
        let calibration = PageCalibration {
            effective_dpi: 150.0,
            stroke_width_px: 4.0,
            x_height_px: 40.0,
            valid: true,
            config: CalibrationConfig::default(),
        };
        let bounds = detect_content_and_margins_calibrated(
            &image,
            Some(&picture),
            150.0,
            None,
            Some([0.0; 4]),
            calibration,
        )
        .content
        .expect("authored text and stamp are content");
        assert!(
            bounds.x >= 140.0,
            "false picture gutter survived: {bounds:?}"
        );
        assert!(bounds.y >= 90.0, "top picture gutter survived: {bounds:?}");
        assert!(
            bounds.bottom() <= 735.0,
            "bottom picture gutter survived: {bounds:?}"
        );
        assert!(
            bounds.x <= 260.0 && bounds.right() >= 340.0,
            "central stamp was excluded: {bounds:?}"
        );
    }

    #[test]
    fn recognized_text_blocks_cannot_be_consumed_by_a_cascading_edge_trim() {
        let mut image = GrayImage::new(620, 760, 245);
        // A scanner-edge rule and running header are legitimate trim
        // candidates. The body above the next chapter is not: once recognized
        // as text it must remain protected even if the first trim makes it the
        // block nearest the same edge.
        for x in 28..592 {
            image.set(x, 24, 18);
            image.set(x, 25, 18);
        }
        draw_glyph_line(&mut image, 52, 46, 18, 5, 8, 3);
        for row in 0..6 {
            let top = 104 + row * 19;
            draw_glyph_line(&mut image, 62, top, 14, 6, 10, 4);
            draw_glyph_line(&mut image, 330, top, 14, 6, 10, 4);
        }
        draw_glyph_line(&mut image, 226, 322, 8, 11, 24, 6);
        for row in 0..16 {
            let top = 388 + row * 19;
            draw_glyph_line(&mut image, 62, top, 14, 6, 10, 4);
            draw_glyph_line(&mut image, 330, top, 14, 6, 10, 4);
        }

        let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
        let bounds = result.content.unwrap();
        assert!(
            bounds.y <= 104.0,
            "recognized body text was lost in an edge-trim cascade: {bounds:?}"
        );
        let diagnostics = result.diagnostics.unwrap();
        assert!(
            diagnostics
                .protected_blocks
                .iter()
                .any(|block| block.text_evidence && block.bounds.y_px <= 104),
            "text protection was not recorded: {diagnostics:?}"
        );
    }

    fn accepted_top_trim_raster() -> (GrayImage, BinaryImage, PageCalibration) {
        let mut image = GrayImage::new(620, 760, 245);
        for y in 8..18 {
            for x in 32..588 {
                image.set(x, y, 16);
            }
        }
        for y in 44..62 {
            for x in 286..304 {
                image.set(x, y, 20);
            }
        }
        for panel in 0..4 {
            let left = 150 + panel * 74;
            for y in 132..280 {
                for x in left..left + 52 {
                    image.set(x, y, 45 + ((x * 17 + y * 11 + panel * 23) % 165) as u8);
                }
            }
        }
        draw_glyph_line(&mut image, 226, 342, 8, 11, 24, 6);
        for row in 0..16 {
            let top = 408 + row * 19;
            draw_glyph_line(&mut image, 62, top, 14, 6, 10, 4);
            draw_glyph_line(&mut image, 330, top, 14, 6, 10, 4);
        }
        let mut picture_mask = BinaryImage::new(image.width(), image.height());
        for y in 126..286 {
            for x in 144..430 {
                picture_mask.set(x, y, true);
            }
        }
        let calibration = PageCalibration::estimate(&image, 150.0, CalibrationConfig::default());
        (image, picture_mask, calibration)
    }

    #[test]
    fn accepted_artifact_trim_cannot_cascade_through_picture_or_heading() {
        let (image, picture_mask, calibration) = accepted_top_trim_raster();
        let result = calibrated_content(&image, Some(&picture_mask), calibration);
        let bounds = result.content.unwrap();
        assert!(
            bounds.y <= 132.0 && bounds.bottom() >= 695.0,
            "protected content was lost after artifact trimming: {bounds:?}"
        );
        let diagnostics = result.diagnostics.unwrap();
        assert!(
            diagnostics
                .accepted_trims
                .iter()
                .any(|trim| trim.side == ContentTrimSide::Top && trim.iteration == 1),
            "top artifact was not removed first: {diagnostics:?}"
        );
        assert!(
            diagnostics
                .protected_blocks
                .iter()
                .any(|block| { block.picture_mask_overlap_pixels > 0 && block.bounds.y_px <= 132 }),
            "picture evidence was not retained: {diagnostics:?}"
        );
        assert!(
            diagnostics
                .protected_blocks
                .iter()
                .any(|block| block.heading_evidence),
            "heading evidence was not retained: {diagnostics:?}"
        );
    }

    #[test]
    fn vetted_picture_geometry_contributes_its_full_extent_to_content_bounds() {
        let mut image = GrayImage::new(320, 420, 245);
        draw_glyph_line(&mut image, 96, 170, 8, 8, 14, 5);
        let mut picture_mask = BinaryImage::new(image.width(), image.height());
        for y in 48..382 {
            for x in 34..286 {
                picture_mask.set(x, y, true);
            }
        }
        let calibration = PageCalibration::estimate(&image, 150.0, CalibrationConfig::default());

        let result = calibrated_content(&image, Some(&picture_mask), calibration);
        let bounds = result.content.expect("picture geometry is content");

        assert!(bounds.x <= 34.0);
        assert!(bounds.y <= 48.0);
        assert!(bounds.right() >= 286.0);
        assert!(bounds.bottom() >= 382.0);
        let shipped = result
            .diagnostics
            .expect("content diagnostics")
            .shipped_bounds
            .expect("the shipped crop has diagnostic geometry");
        assert_eq!(shipped.x_px as f64, bounds.x);
        assert_eq!(shipped.y_px as f64, bounds.y);
        assert_eq!(shipped.width_px as f64, bounds.width);
        assert_eq!(shipped.height_px as f64, bounds.height);
    }

    #[test]
    fn accepted_top_trim_owns_the_side_through_qualified_picture_union() {
        let (image, picture_mask, calibration) = accepted_top_trim_raster();
        let baseline = calibrated_content(&image, Some(&picture_mask), calibration)
            .content
            .expect("the fixture has retained content");
        let mut expanded_picture = picture_mask.clone();
        let mut manual_authority = BinaryImage::new(image.width(), image.height());
        for y in 70..100 {
            for x in 480..520 {
                expanded_picture.set(x, y, true);
                manual_authority.set(x, y, true);
            }
        }

        let result = detect_content_and_margins_calibrated_with_crop_authority(
            &image,
            Some(&expanded_picture),
            Some(&manual_authority),
            [None, None],
            None,
            150.0,
            None,
            Some([0.0; 4]),
            calibration,
        );
        let shipped = result
            .content
            .expect("qualified picture geometry is content");
        let diagnostics = result.diagnostics.expect("content diagnostics");

        assert!(
            70.0 < baseline.y,
            "the picture must reach outside the accepted trim"
        );
        assert!(diagnostics
            .accepted_trims
            .iter()
            .any(|trim| trim.side == ContentTrimSide::Top));
        assert_eq!(shipped.y, baseline.y);
        assert_eq!(diagnostics.shipped_bounds.unwrap().y_px as f64, baseline.y);
    }

    #[test]
    fn collateral_side_retraction_owns_the_side_through_qualified_picture_union() {
        let (image, picture_mask, calibration) = accepted_top_trim_raster();
        let baseline = calibrated_content(&image, Some(&picture_mask), calibration);
        let baseline_bounds = baseline.content.expect("the fixture has retained content");
        let mut expanded_picture = picture_mask.clone();
        let mut manual_authority = BinaryImage::new(image.width(), image.height());
        for y in 300..330 {
            for x in 40..52 {
                expanded_picture.set(x, y, true);
                manual_authority.set(x, y, true);
            }
        }

        let result = detect_content_and_margins_calibrated_with_crop_authority(
            &image,
            Some(&expanded_picture),
            Some(&manual_authority),
            [None, None],
            None,
            150.0,
            None,
            Some([0.0; 4]),
            calibration,
        );
        let shipped = result
            .content
            .expect("qualified picture geometry is content");
        let diagnostics = result.diagnostics.expect("content diagnostics");
        let top_trim = diagnostics
            .accepted_trims
            .iter()
            .find(|trim| trim.side == ContentTrimSide::Top)
            .expect("the top proposal is accepted");

        assert!(
            baseline_bounds.x > 40.0,
            "the picture must reach outside the collateral trim"
        );
        assert!(top_trim
            .removed_blocks
            .iter()
            .any(|block| block.bounds.x_px < baseline_bounds.x as usize));
        assert!(!diagnostics
            .accepted_trims
            .iter()
            .any(|trim| trim.side == ContentTrimSide::Left));
        assert_eq!(shipped.x, baseline_bounds.x);
        assert_eq!(
            diagnostics.shipped_bounds.unwrap().x_px as f64,
            baseline_bounds.x
        );
    }

    #[test]
    fn fold_side_rail_never_shrinks_already_retained_authored_bounds() {
        let mut image = GrayImage::new(700, 1000, 245);
        // Full-height vertical table border inside the left edge rail search zone (x=14..16).
        for y in 120..880 {
            for x in 14..17 {
                image.set(x, y, 20);
            }
        }
        // Authored heading + left column text sitting right beside the border (x=20..640).
        for row in (130..860).step_by(34) {
            for x in (20..640).step_by(12) {
                for dy in 0..10 {
                    for dx in 0..6 {
                        image.set(x + dx, row + dy, 25);
                    }
                }
            }
        }
        let mut picture_mask = BinaryImage::new(700, 1000);
        for y in 400..520 {
            for x in 200..450 {
                picture_mask.set(x, y, true);
            }
        }
        let calibration = PageCalibration::estimate(&image, 150.0, CalibrationConfig::default());

        let result = detect_content_and_margins_calibrated(
            &image,
            Some(&picture_mask),
            150.0,
            None,
            Some([0.0; 4]),
            calibration,
        );
        let bounds = result.content.expect("fixture has retained content");
        let diagnostics = result.diagnostics.expect("content diagnostics");
        assert!(
            diagnostics.accepted_trims.is_empty(),
            "fixture must have no accepted trim on the left edge: {:?}",
            diagnostics.accepted_trims
        );
        assert!(
            bounds.x <= 20.0,
            "rail candidate with no accepted trim must never clip retained authored text (bounds.x = {})",
            bounds.x
        );
    }

    #[test]
    fn isolated_bottom_right_edge_bar_does_not_expand_the_content_box() {
        let mut image = GrayImage::new(1069, 1423, 255);
        for row in 0..24 {
            draw_glyph_line(&mut image, 175, 160 + row * 46, 44, 6, 12, 10);
        }
        // Tapered dark scan-edge streak hugging the bottom-right raster edge.
        for y in 1421..1423 {
            for x in 707..=908 {
                image.set(x, y, if (x + y) % 5 == 0 { 127 } else { 0 });
            }
        }
        for x in 922..=941 {
            image.set(x, 1420, 64);
        }
        for y in 1418..1423 {
            let start = 938 + (1422 - y) * 26;
            for x in start..1069 {
                image.set(x, y, if (x + y) % 4 == 0 { 127 } else { 0 });
            }
        }

        let bounds = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]))
            .content
            .expect("body text produces a content box");

        assert!(
            bounds.right() < 920.0,
            "bottom-right edge bar widened content box: {bounds:?}"
        );
        assert!(
            bounds.bottom() < 1300.0,
            "bottom-right edge bar lengthened content box: {bounds:?}"
        );
    }

    #[test]
    fn isolated_dark_margin_speck_does_not_expand_the_content_box() {
        let mut image = GrayImage::new(1069, 1423, 255);
        for row in 0..24 {
            draw_glyph_line(&mut image, 178, 160 + row * 46, 44, 6, 12, 10);
        }
        // Lone 3x3 dark dust speck aligned on a text row ~95 px past the body.
        for y in 1138..=1140 {
            for x in 984..=986 {
                image.set(x, y, if x == 985 && y == 1139 { 0 } else { 127 });
            }
        }

        let bounds = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]))
            .content
            .expect("body text produces a content box");

        assert!(
            bounds.right() < 920.0,
            "isolated dark margin speck widened content box: {bounds:?}"
        );
        let options = crate::CleanupOptions {
            dpi: 150.,
            measure_paper: true,
            crop_content: true,
            match_page_size: true,
            layout: crate::LayoutMode::Single,
            ..Default::default()
        };
        let check = |image: &GrayImage| {
            let page = crate::engine::render::analyze_page(image, &options).unwrap();
            let leaf = &page.outputs[0];
            assert!(leaf.paper_turn.is_some());
            assert!(leaf.trim_margin_specks);
            leaf.crop_rect
        };
        assert!(check(&image).right() < 920.);
        draw_glyph_line(&mut image, 540, 1360, 1, 6, 12, 10);
        let crop = check(&image);
        assert!(crop.right() < 920. && crop.bottom() >= 1372.);
    }

    #[test]
    fn margin_dust_cannot_authorize_removing_unrelated_writing() {
        let options = crate::CleanupOptions {
            dpi: 150.,
            measure_paper: true,
            crop_content: true,
            match_page_size: true,
            layout: crate::LayoutMode::Single,
            ..Default::default()
        };
        let mut trimmed = Vec::new();
        for case in [
            "tick",
            "tick and dust",
            "adjacent",
            "comma",
            "light and dust",
        ] {
            let light = case == "light and dust";
            let mut image = GrayImage::new(1069, 1423, if light { 230 } else { 255 });
            for row in 0..24 {
                draw_glyph_line(&mut image, 178, 160 + row * 46, 44, 6, 12, 10);
            }
            if case != "tick" && case != "comma" {
                for y in 1138..1141 {
                    image.row_mut(y)[984..987].fill(127);
                }
                image.set(985, 1139, 0);
            }
            if case == "comma" {
                for y in 510..513 {
                    image.row_mut(y)[82..85].fill(24);
                }
                image.set(83, 513, 24);
                image.set(82, 514, 24);
            } else {
                let (x, y) = if case == "adjacent" {
                    (978, 1120)
                } else {
                    (82, 510)
                };
                for row in y..y + 15 {
                    image.row_mut(row)[x..x + 2].fill(240);
                }
                for row in y + 11..y + 13 {
                    image.row_mut(row)[x - 4..x].fill(240);
                }
            }
            let page = crate::engine::render::analyze_page(&image, &options).unwrap();
            let leaf = &page.outputs[0];
            assert!(leaf.paper_turn.is_some(), "{case}");
            if leaf.trim_margin_specks {
                trimmed.push(case);
            }
        }
        assert!(trimmed.is_empty(), "{trimmed:?}");
    }

    #[test]
    fn corner_edge_speckle_cluster_does_not_expand_the_content_box() {
        let mut image = GrayImage::new(880, 1180, 255);
        // Title-page display text with large x_height (~20 px).
        for row in 0..4 {
            draw_glyph_line(&mut image, 140, 120 + row * 60, 22, 10, 20, 14);
        }
        draw_glyph_line(&mut image, 220, 1080, 18, 10, 20, 14);
        // Scattered small JBIG2 corner specks hugging the bottom-left frame
        // (mean component area ~14 px at nominal_height=20 -> < 0.06 * 20^2).
        for &(x, y, w, h) in &[
            (10usize, 1168usize, 3usize, 4usize),
            (18, 1174, 4, 4),
            (26, 1164, 3, 5),
            (32, 1175, 4, 5),
            (40, 1176, 3, 4),
            (48, 1172, 4, 4),
            (55, 1176, 3, 4),
            (62, 1162, 3, 5),
        ] {
            for py in y..(y + h).min(1180) {
                for px in x..x + w {
                    image.set(px, py, 0);
                }
            }
        }
        let calibration = PageCalibration {
            effective_dpi: 150.0,
            stroke_width_px: 3.0,
            x_height_px: 20.0,
            valid: true,
            config: CalibrationConfig::default(),
        };
        let bounds = detect_content_and_margins_calibrated(
            &image,
            None,
            150.0,
            None,
            Some([0.0; 4]),
            calibration,
        )
        .content
        .expect("title page text produces a content box");

        assert!(
            bounds.x >= 120.0,
            "bottom-left corner speckles pulled content box left: {bounds:?}"
        );
        assert!(
            bounds.bottom() <= 1120.0,
            "bottom-left corner speckles pulled content box to bottom edge: {bounds:?}"
        );
    }

    #[test]
    fn a_small_detached_folio_survives_an_undersampled_analysis_plane() {
        let mut page = GrayImage::new(1440, 2028, 255);
        let mut glyph = |left: usize, top: usize, width: usize, height: usize| {
            for y in 0..height {
                for x in 0..width {
                    if x < 2 || x >= width - 2 || y < 2 || y >= height - 2 {
                        page.set(left + x, top + y, 20);
                    }
                }
            }
        };
        for row in 0..40 {
            for col in 0..58 {
                glyph(260 + col * 19, 128 + row * 43, 11, 14);
            }
        }
        for col in 0..12 {
            glyph(918 + col * 15, 1990, 9, 16);
        }
        // Two letters, punctuation and a numeral in the opposite corner.
        // These merge into just one or two components at analysis resolution.
        glyph(90, 1996, 16, 16);
        glyph(108, 2002, 10, 10);
        glyph(122, 2009, 3, 3);
        glyph(138, 1996, 5, 16);
        // A speck on the same baseline and a dark frame are expendable.
        glyph(20, 2006, 3, 3);
        for y in 0..page.height() {
            for x in 0..6 {
                page.set(x, y, 0);
            }
        }
        for dpi in [800.0, 950.0, 1000.0, 1200.0] {
            let bounds = detect_content_and_margins(&page, dpi, None, Some([0.0; 4]))
                .content
                .expect("a page of text establishes a crop");
            let sample = dpi / 150.0;
            assert!(
                (90.0 - sample..=90.0 + sample).contains(&bounds.x)
                    && bounds.bottom() >= 2012.0 - sample,
                "detached print outside the column was lost at {dpi} DPI: {bounds:?}"
            );
        }
    }

    /// A made-up two-column page of 150 DPI print, its text from 120 to 1120
    /// across and from 100 to 1505 down, with `marks` painted on it.
    fn two_column_page(marks: &[(usize, usize, usize, usize)]) -> GrayImage {
        let mut page = GrayImage::new(1240, 1650, 255);
        let mut fill = |left: usize, top: usize, width: usize, height: usize| {
            for y in top..top + height {
                for x in left..left + width {
                    page.set(x, y, 0);
                }
            }
        };
        for top in (100..1500).step_by(29) {
            for column in [120, 660] {
                for letter in 0..29 {
                    let left = column + letter * 16;
                    // An "n": two stems and a bar.
                    fill(left, top, 3, 14);
                    fill(left + 9, top, 3, 14);
                    fill(left, top, 12, 3);
                }
            }
        }
        for &(left, top, width, height) in marks {
            fill(left, top, width, height);
        }
        page
    }

    #[test]
    fn irregular_bed_grain_does_not_claim_corner_connected_print() {
        let mut page = two_column_page(&[(0, 0, 1240, 40)]);
        let mut seed = 594u32;
        let mut draw = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 16
        };
        // Stagger one- to three-pixel runs along the bed. The row density
        // falls as runs end. Leave space to add each print control below.
        for x in (0..1236).step_by(4) {
            if (592..644).contains(&x) {
                continue;
            }
            page.set(x, 40, 0);
            let mut y = 41;
            let mut dx = 1;
            while y < 50 {
                let len = 1 + draw() as usize % 3;
                for row in y..(y + len).min(50) {
                    page.set(x + dx, row, 0);
                }
                if draw().is_multiple_of(50) {
                    break;
                }
                y += len;
                dx = 3 - dx;
            }
        }
        assert!(crop_of(&page).y >= 100.);
        for marks in [
            &[(600, 41, 1, 20)][..],
            &[
                (600, 41, 8, 1),
                (600, 48, 8, 1),
                (600, 42, 1, 6),
                (607, 42, 1, 6),
            ],
            &[(600, 41, 36, 1), (600, 42, 1, 7)],
        ] {
            let mut printed = page.clone();
            printed.set(599, 40, 0);
            for &(x, y, w, h) in marks {
                for j in y..y + h {
                    for i in x..x + w {
                        printed.set(i, j, 0);
                    }
                }
            }
            let crop = crop_of(&printed);
            assert!(crop.y <= 41., "{marks:?} cropped to {crop:?}");
        }
    }

    #[test]
    fn minority_acquisition_contacts_keep_the_detached_stroke() {
        let page = two_column_page(&[(1148, 700, 1, 8), (1146, 702, 2, 1), (1146, 706, 2, 1)]);
        let mask = acquisition_bordering((1240, 1650), &[(1146, 702, 1, 1), (1146, 706, 1, 1)]);
        let crop = crop_of_with_acquisition(&page, &mask);
        assert!(crop.right() >= 1149., "lost stroke: {crop:?}");
    }

    fn crop_of(page: &GrayImage) -> Rect {
        detect_content_and_margins(page, 150.0, None, Some([0.0; 4]))
            .content
            .expect("a page of text establishes a crop")
    }

    /// A figure "1", 16 rows high, too light for the block rules.
    fn one(left: usize, top: usize) -> [(usize, usize, usize, usize); 2] {
        [(left + 2, top, 3, 16), (left, top + 2, 2, 2)]
    }

    #[test]
    fn a_page_number_standing_alone_stays_in_the_crop() {
        let foot = 1555;
        let bare = crop_of(&two_column_page(&[]));
        assert!(bare.bottom() < 1510.0, "{bare:?}");
        // "vi" at the height of the text: a "v" as two legs, an "i" with a dot.
        let roman = [
            (610, foot, 3, 14),
            (613, foot + 11, 3, 3),
            (616, foot, 3, 14),
            (624, foot, 3, 14),
            (624, foot - 5, 3, 3),
        ];
        let twelve = [&one(607, foot)[..], &one(620, foot)[..]].concat();
        for (name, marks) in [
            ("1", one(616, foot).to_vec()),
            ("12", twelve),
            ("vi", roman.to_vec()),
            ("1 at the left edge", one(108, foot).to_vec()),
            ("1 at the right edge", one(1126, foot).to_vec()),
        ] {
            let top = marks.iter().map(|mark| mark.1).min().unwrap() as f64;
            let bottom = marks.iter().map(|mark| mark.1 + mark.3).max().unwrap() as f64;
            assert!(top > bare.bottom());
            let content = crop_of(&two_column_page(&marks));
            assert!(content.bottom() >= bottom, "{name}: {content:?}");
            assert_eq!(content.y, bare.y, "{name}");
        }
        let head = crop_of(&two_column_page(&one(616, 40)));
        assert!(head.y <= 40.0, "{head:?}");
    }

    #[test]
    fn marginal_numeral_overlapping_one_row_of_the_body_is_kept_whole() {
        let top = crop_of(&two_column_page(&[])).y as usize;
        // A narrow "1" in the column gap. Only its last row is inside the box.
        let page = two_column_page(&[(618, top - 11, 3, 1), (620, top - 11, 1, 12)]);
        assert!(crop_of(&page).y <= (top - 11) as f64);
    }

    #[test]
    fn detached_print_outside_the_body_alignment_stays_in_the_crop() {
        // A short line of type need not span the physical centre of the page.
        let mut lost = Vec::new();
        for (label, marks) in [
            ("single digit", one(750, 1555).to_vec()),
            ("top corner", one(1190, 39).to_vec()),
            ("bottom corner", one(38, 1555).to_vec()),
            ("thin roman", vec![(740, 39, 2, 16), (746, 39, 2, 16)]),
            ("Hebrew dalet", vec![(760, 1555, 12, 3), (768, 1555, 3, 15)]),
            (
                "running title",
                (0..14).flat_map(|i| one(680 + 14 * i, 39)).collect(),
            ),
            ("margin note", one(1166, 751).to_vec()),
        ] {
            let bounds = crop_of(&two_column_page(&marks));
            if marks.iter().any(|&(x, y, w, h)| {
                bounds.x > x as f64
                    || bounds.y > y as f64
                    || bounds.right() < (x + w) as f64
                    || bounds.bottom() < (y + h) as f64
            }) {
                lost.push(label);
            }
        }
        assert!(lost.is_empty(), "clipped {lost:?}");
    }

    #[test]
    fn dust_of_a_figures_size_is_not_a_page_number() {
        let bare = crop_of(&two_column_page(&[]));
        // A solid dot where the number would stand.
        let dot = [(613, 1555, 14, 14)];
        // A thin fibre of a figure's height, off the axis and off both edges.
        let stray = [(60, 1555, 3, 15), (63, 1555, 4, 3)];
        assert_eq!(crop_of(&two_column_page(&dot)), bare, "dot");
        // No acquisition evidence distinguishes this fibre from a printed
        // stroke. Keep it on this leaf without letting it resize the book.
        let page = two_column_page(&stray);
        let result = detect_content_and_margins(&page, 150.0, None, Some([0.0; 4]));
        let bounds = result.content.unwrap();
        assert!(bounds.x <= 60.0 && bounds.bottom() >= 1570.0);
        let vote = result.diagnostics.unwrap().size_voting_bounds.unwrap();
        assert_eq!(
            (vote.x_px, vote.y_px, vote.width_px, vote.height_px),
            (
                bare.x as usize,
                bare.y as usize,
                bare.width as usize,
                bare.height as usize
            )
        );
    }

    /// The page with `marks` on it has the box of the page without them.
    fn assert_marks_set_no_edge(name: &str, marks: &[(usize, usize, usize, usize)]) {
        assert_eq!(
            crop_of(&two_column_page(marks)),
            crop_of(&two_column_page(&[])),
            "{name}"
        );
    }

    fn crop_of_with_acquisition(page: &GrayImage, acquisition: &BinaryImage) -> Rect {
        let calibration = PageCalibration::estimate(page, 150.0, CalibrationConfig::default());
        match detect_content_at_analysis_scale(
            page,
            None,
            ContentAnalysisPurpose::Crop {
                manual_picture_authority: None,
                faint_stroke_masks: [None, None],
                acquisition_artifacts: Some(acquisition),
            },
            calibration,
            None,
        ) {
            ContentScan::Crop(Some(bounds), ..) => bounds,
            ContentScan::Crop(None, ..) => panic!("a page of text establishes a crop"),
            ContentScan::Semantic(_) => unreachable!(),
        }
    }

    fn acquisition_bordering(
        (width, height): (usize, usize),
        rects: &[(usize, usize, usize, usize)],
    ) -> BinaryImage {
        let mut mask = BinaryImage::new(width, height);
        for &(left, top, w, h) in rects {
            for y in top..(top + h).min(height) {
                for x in left..(left + w).min(width) {
                    mask.set(x, y, true);
                }
            }
        }
        mask
    }

    #[test]
    fn a_speck_joined_to_a_certified_rim_changes_neither_crop_nor_size_vote() {
        let acquisition = acquisition_bordering((1240, 1650), &[(1146, 700, 3, 9)]);
        let measure = |marks: &[(usize, usize, usize, usize)]| {
            let page = two_column_page(marks);
            let result = detect_content_and_margins_calibrated_with_crop_authority(
                &page,
                None,
                None,
                [None, None],
                Some(&acquisition),
                150.0,
                None,
                Some([0.; 4]),
                PageCalibration::estimate(&page, 150.0, CalibrationConfig::default()),
            );
            let diagnostics = result.diagnostics.unwrap();
            (
                result.content.unwrap(),
                diagnostics
                    .size_voting_bounds
                    .or(diagnostics.shipped_bounds),
            )
        };
        let body = measure(&[]);
        assert_eq!(measure(&[(1144, 700, 5, 9)]), body);
        assert_eq!(measure(&[(1144, 700, 5, 9), (1143, 704, 1, 1)]), body);
    }

    #[test]
    fn loose_specks_beside_the_text_set_no_edge() {
        // 4 mm, 9 mm and 15 mm from the text. Unowned specks stay out via
        // despeckling/outlier distance, while a thin upright mark right beside
        // the text stays unless positive acquisition evidence owns it.
        assert_marks_set_no_edge("one speck", &[(1143, 700, 3, 3)]);
        assert_marks_set_no_edge("far blot", &[(1210, 900, 5, 9)]);
        assert_marks_set_no_edge(
            "sparse dust between the lines",
            &[
                (60, 406, 2, 2),
                (72, 412, 2, 3),
                (58, 436, 3, 2),
                (75, 445, 2, 2),
                (63, 465, 2, 2),
                (70, 475, 3, 2),
                (59, 494, 2, 2),
            ],
        );
        let thin_page = two_column_page(&[(1144, 700, 2, 9)]);
        let bare = crop_of(&two_column_page(&[]));
        assert!(
            crop_of(&thin_page).right() >= 1146.0,
            "uncertain thin mark without acquisition ownership must stay"
        );
        // An adjacent empty mask touching the mark cannot claim it.
        let touching_only = acquisition_bordering((1240, 1650), &[(1146, 700, 2, 9)]);
        assert!(
            crop_of_with_acquisition(&thin_page, &touching_only).right() >= 1145.0,
            "mere adjacency without certified acquisition ink must not drop the mark"
        );
        // When the mark itself is the 1 px carved residual rim of a wider
        // positively certified acquisition streak, it is excluded.
        let certified_streak = two_column_page(&[(1144, 700, 5, 9)]);
        let owned = acquisition_bordering((1240, 1650), &[(1146, 700, 3, 9)]);
        assert_eq!(crop_of_with_acquisition(&certified_streak, &owned), bare);
    }

    #[test]
    fn the_broken_edge_of_a_leaf_sets_no_edge() {
        let fragments = [
            (1172, 200, 2, 20),
            (1172, 231, 2, 4),
            (1173, 262, 2, 52),
            (1172, 340, 2, 5),
            (1172, 520, 2, 14),
        ];
        let page = two_column_page(&fragments);
        let bare = crop_of(&two_column_page(&[]));
        assert!(
            crop_of(&page).right() >= 1174.0,
            "unowned broken vertical marks must not be dropped without acquisition evidence"
        );
        // A separate synthetic mask one pixel away without certified ink cannot
        // claim unrelated broken marks.
        let beside_only = acquisition_bordering(
            (1240, 1650),
            &[
                (1175, 200, 1, 20),
                (1175, 231, 1, 4),
                (1176, 262, 1, 52),
                (1175, 340, 1, 5),
                (1175, 520, 1, 14),
            ],
        );
        assert!(
            crop_of_with_acquisition(&page, &beside_only).right() >= 1174.0,
            "adjacent unlinked mask must not drop separate vertical marks"
        );
        // Genuine carved residual rims of certified leaf-edge ink segments are excluded.
        let certified_page = two_column_page(&[
            (1172, 200, 5, 20),
            (1172, 232, 5, 9),
            (1173, 262, 5, 52),
            (1172, 348, 5, 9),
            (1172, 520, 5, 14),
        ]);
        let owned = acquisition_bordering(
            (1240, 1650),
            &[
                (1174, 200, 3, 20),
                (1174, 232, 3, 9),
                (1175, 262, 3, 52),
                (1174, 348, 3, 9),
                (1174, 520, 3, 14),
            ],
        );
        assert_eq!(crop_of_with_acquisition(&certified_page, &owned), bare);
        // One unbroken bar of the same length is a change bar.
        let bar = crop_of(&two_column_page(&[(1172, 200, 3, 150)]));
        assert!(bar.right() >= 1175.0, "{bar:?}");
    }

    #[test]
    fn a_dark_strip_at_the_end_of_the_sheet_sets_no_edge() {
        let bare = crop_of(&two_column_page(&[]));
        // A solid isolated dirt square is already rejected by inscribed-radius
        // dirt filtering; a short dark top rule or thin corner rule stays in
        // the crop unless positive acquisition evidence owns it.
        assert_marks_set_no_edge("corner", &[(1080, 6, 28, 26)]);
        for (name, unowned_marks, certified_marks, acq) in [
            (
                "strip",
                &[(700, 6, 90, 3)][..],
                &[(700, 0, 90, 9)][..],
                &[(700, 0, 90, 7)][..],
            ),
            (
                "thin leaf corner",
                &[(20, 1556, 4, 88), (20, 1640, 150, 4)],
                &[(20, 1556, 8, 94), (20, 1640, 150, 10)],
                &[(20, 1556, 6, 94), (20, 1642, 150, 8)],
            ),
        ] {
            let unowned_page = two_column_page(unowned_marks);
            assert_ne!(
                crop_of(&unowned_page),
                bare,
                "{name} without acquisition ownership must stay in the crop"
            );
            let certified_page = two_column_page(certified_marks);
            let owned = acquisition_bordering((1240, 1650), acq);
            assert_eq!(
                crop_of_with_acquisition(&certified_page, &owned),
                bare,
                "{name} residual rim of certified acquisition ink should be excluded"
            );
        }
    }

    #[test]
    fn header_rule_one_pixel_beside_scan_edge_stays_in_crop() {
        let build_page = |extra: &[(usize, usize, usize, usize)]| {
            let mut page = GrayImage::new(1240, 1650, 255);
            let mut fill = |left: usize, top: usize, width: usize, height: usize| {
                for y in top..top + height {
                    for x in left..left + width {
                        page.set(x, y, 0);
                    }
                }
            };
            // Body column spans x=260..980 (width 720), starting at y=180.
            for top in (180..1500).step_by(29) {
                for letter in 0..45 {
                    let left = 260 + letter * 16;
                    fill(left, top, 3, 14);
                    fill(left + 9, top, 3, 14);
                    fill(left, top, 12, 3);
                }
            }
            for &(l, t, w, h) in extra {
                fill(l, t, w, h);
            }
            page
        };

        // 1. Unowned short dark header rule near the top stays in the crop.
        let unowned = build_page(&[(390, 10, 460, 3)]);
        let crop = crop_of(&unowned);
        assert!(
            crop.y <= 12.0,
            "unowned short dark header rule near the top must stay in the crop: {crop:?}"
        );

        // 2. Real header rule sitting 1 white pixel below a certified top scan
        // edge (y=0..8 scan edge, y=8 white paper, y=9..12 header rule) MUST stay.
        let one_px_gap = build_page(&[(0, 0, 1240, 8), (390, 9, 460, 3)]);
        let top_scan_edge = acquisition_bordering((1240, 1650), &[(0, 0, 1240, 8)]);
        let gap_crop = crop_of_with_acquisition(&one_px_gap, &top_scan_edge);
        assert!(
            gap_crop.y <= 11.0,
            "real header rule one pixel below certified scan edge must stay: {gap_crop:?}"
        );

        // 3. Real 3 px header rule sitting directly beside a certified scan mask
        // whose over-segmentation reaches the white 1 px border row (y=0..7 dark
        // edge, y=8 white paper, y=9..12 rule, certified mask covers y=0..9)
        // STILL keeps its body even though `effective_acquisition` clips y=9.
        let oversegmented_mask = acquisition_bordering((1240, 1650), &[(0, 0, 1240, 9)]);
        let overseg_crop = crop_of_with_acquisition(&one_px_gap, &oversegmented_mask);
        assert!(
            overseg_crop.y <= 11.0,
            "real header rule touching certified scan mask boundary must stay: {overseg_crop:?}"
        );

        // 4. Real header rule whose left tip sits 1 px beside a certified left
        // scan edge (x=0..10 scan edge, x=10 white, x=11..471 header rule) MUST
        // stay in full, even if the certified mask extends onto x=10.
        let beside_left = build_page(&[(0, 0, 10, 1650), (11, 10, 460, 3)]);
        let left_scan_edge = acquisition_bordering((1240, 1650), &[(0, 0, 11, 1650)]);
        let left_crop = crop_of_with_acquisition(&beside_left, &left_scan_edge);
        assert!(
            left_crop.y <= 12.0 && left_crop.x <= 15.0,
            "real header rule 1 px beside left scan edge must stay: {left_crop:?}"
        );

        // 5. Real header rule 1 px below a heuristic horizontal_edge_rails top
        // border (no certified acquisition mask) MUST stay.
        let heuristic_border = build_page(&[(0, 0, 1240, 2), (390, 3, 460, 3)]);
        let heuristic_crop = crop_of(&heuristic_border);
        assert!(
            heuristic_crop.y <= 5.0,
            "real header rule beside heuristic top rail must stay: {heuristic_crop:?}"
        );

        // 6. By contrast, a genuine 1 px carved residual rim of a certified top
        // acquisition strip IS excluded by RasterEnd.
        let certified_strip = build_page(&[(390, 0, 460, 12)]);
        let strip_acq = acquisition_bordering((1240, 1650), &[(390, 0, 460, 10)]);
        let strip_crop = crop_of_with_acquisition(&certified_strip, &strip_acq);
        assert!(
            strip_crop.y >= 175.0,
            "carved residual rim of certified top scan strip should be excluded: {strip_crop:?}"
        );
    }

    #[test]
    fn small_print_beside_the_text_keeps_its_edge() {
        // A note sign near the column, a verse number in the margin, a full stop
        // after the last word and a vowel point below the last line.
        let note = crop_of(&two_column_page(&[(1138, 700, 9, 9)]));
        assert!(note.right() >= 1147.0, "{note:?}");
        let mut verse = one(1190, 700).to_vec();
        verse.extend([(1200, 700, 3, 14), (1209, 700, 3, 14), (1200, 700, 12, 3)]);
        let verse = crop_of(&two_column_page(&verse));
        assert!(verse.right() >= 1212.0, "{verse:?}");
        // A thin numeral a word space from the end of its line.
        let numeral = crop_of(&two_column_page(&[(1138, 700, 2, 14)]));
        assert!(numeral.right() >= 1140.0, "{numeral:?}");
        let stop = crop_of(&two_column_page(&[(1123, 709, 4, 4)]));
        assert!(stop.right() >= 1127.0, "{stop:?}");
        let vowel = crop_of(&two_column_page(&[(1110, 1513, 7, 4)]));
        assert!(vowel.bottom() >= 1517.0, "{vowel:?}");
    }

    #[test]
    fn small_signs_level_with_the_lines_are_print_and_not_a_leaf_edge() {
        // An "i" beside three lines, all on one upright line in the margin.
        let signs = [245, 535, 825]
            .into_iter()
            .flat_map(|top| [(1165, top, 3, 3), (1165, top + 5, 3, 9)])
            .collect::<Vec<_>>();
        let content = crop_of(&two_column_page(&signs));
        assert!(content.right() >= 1168.0, "{content:?}");
        // The same signs as bare stems, one of them broken.
        let stems = [(1165, 245, 3, 14), (1165, 535, 3, 6), (1165, 825, 3, 14)];
        let content = crop_of(&two_column_page(&stems));
        assert!(content.right() >= 1168.0, "{content:?}");
    }

    #[test]
    fn closing_punctuation_away_from_its_line_is_print() {
        // Rows of print are 14 px high; this one starts at 535.
        for (name, mark) in [
            ("full stop", &[(1155, 545, 4, 4)][..]),
            ("comma", &[(1156, 546, 3, 7)]),
            ("closing quote", &[(1151, 535, 3, 5), (1156, 535, 3, 5)]),
        ] {
            let content = crop_of(&two_column_page(mark));
            assert!(content.right() >= 1159.0, "{name}: {content:?}");
        }
        let every_line = (100..1500)
            .step_by(29)
            .map(|top| (1155, top + 10, 4, 4))
            .collect::<Vec<_>>();
        let content = crop_of(&two_column_page(&every_line));
        assert!(content.right() >= 1159.0, "{content:?}");
    }

    #[test]
    fn a_small_sign_beside_a_large_headline_is_print() {
        for (name, scale) in [
            ("7 mm letters", 3),
            ("9 mm letters", 4),
            ("14 mm letters", 6),
        ] {
            let beside = (1000 + 10 * scale, 200 + 7 * scale);
            // An accent 2 mm above the third letter.
            let above = (1000 - 40 * scale, 184);
            for ((left, top), width, height) in [(beside, 4, 4), (beside, 3, 9), (above, 4, 4)] {
                let mut page = GrayImage::new(1240, 1650, 255);
                let mut fill = |left: usize, top: usize, width: usize, height: usize| {
                    for y in top..top + height {
                        for x in left..left + width {
                            page.set(x, y, 0);
                        }
                    }
                };
                let letters = (0..36 * 36)
                    .map(|at| (120 + at % 36 * 16, 400 + at / 36 * 29, 1))
                    .chain((0..5).map(|at| (1000 - (5 - at) * 16 * scale, 200, scale)));
                // Each letter is an "n": two stems and a bar.
                for (left, top, scale) in letters {
                    fill(left, top, 3 * scale, 14 * scale);
                    fill(left + 9 * scale, top, 3 * scale, 14 * scale);
                    fill(left, top, 12 * scale, 3 * scale);
                }
                fill(left, top, width, height);
                let content = crop_of(&page);
                assert!(
                    content.right() >= (left + width) as f64 && content.y <= top as f64,
                    "{name}, sign {width} by {height} at {left}, {top}: {content:?}"
                );
            }
        }
    }

    #[test]
    fn a_headline_joined_to_its_text_by_light_lines_stays_in_the_crop() {
        // Headline, two short entries, then the body. Only the entries stand
        // within reach of the headline, and only the second within the body's.
        let mut page = GrayImage::new(1240, 1650, 255);
        let mut line = |left: usize, top: usize, letters: usize| {
            for letter in 0..letters {
                draw_glyph_line(&mut page, left + letter * 16, top, 1, 12, 14, 0);
            }
        };
        line(500, 300, 8);
        line(480, 400, 9);
        line(470, 500, 9);
        for row in 0..30 {
            line(120, 600 + row * 29, 60);
        }
        let content = crop_of(&page);
        assert!(content.y <= 300.0, "{content:?}");
    }

    #[test]
    fn a_dot_leader_is_print_and_not_dust() {
        let dots = (0..24)
            .map(|dot| (200 + dot * 30, 1550, 3, 3))
            .collect::<Vec<_>>();
        let mut entry = dots.clone();
        entry.extend(one(950, 1537));
        let content = crop_of(&two_column_page(&entry));
        assert!(content.bottom() >= 1553.0, "{content:?}");
    }

    #[test]
    fn a_folio_touching_the_bottom_corner_stays_in_the_crop() {
        let mut image = GrayImage::new(880, 1180, 255);
        for row in 0..20 {
            draw_glyph_line(&mut image, 160, 140 + row * 40, 32, 6, 12, 10);
        }
        // A real 3-digit folio whose descender/bottom stroke touches the bottom
        // raster edge inside the left 1/8 corridor.
        draw_glyph_line(&mut image, 24, 1166, 3, 6, 14, 10);

        let calibration = calibration_at_150_dpi(2.0, 12.0);
        let bounds = calibrated_content(&image, None, calibration)
            .content
            .expect("body text plus corner folio produces a content box");

        assert!(
            bounds.x <= 30.0 && bounds.bottom() >= 1175.0,
            "glyph-sized corner folio was clipped: {bounds:?}"
        );
    }

    #[test]
    fn sparse_and_heading_direct_label_lookup_matches_linear_scan() {
        let mut ink = BinaryImage::new(600, 800);
        // Short heading block (4 glyphs) above body block (24 glyphs).
        for glyph in 0..4 {
            let x0 = 240 + glyph * 18;
            for y in 60..74 {
                for x in x0..x0 + 8 {
                    ink.set(x, y, true);
                }
            }
        }
        for row in 0..2 {
            for glyph in 0..12 {
                let x0 = 120 + glyph * 24;
                let y0 = 120 + row * 28;
                for y in y0..y0 + 12 {
                    for x in x0..x0 + 8 {
                        ink.set(x, y, true);
                    }
                }
            }
        }
        let map = ComponentMap::from_binary(&ink);
        let calibration = calibration_at_150_dpi(2.0, 12.0);
        let mut heading = BlockStats::default();
        let mut body = BlockStats::default();
        for c in map.components() {
            let block = if c.top < 100 { &mut heading } else { &mut body };
            if !block.initialized {
                block.left = c.left;
                block.top = c.top;
                block.right = c.right;
                block.bottom = c.bottom;
                block.initialized = true;
            } else {
                block.left = block.left.min(c.left);
                block.top = block.top.min(c.top);
                block.right = block.right.max(c.right);
                block.bottom = block.bottom.max(c.bottom);
            }
            block.component_count += 1;
            block.ink_area += c.area;
            block.labels.push(c.label);
        }
        let mut blocks = vec![heading.clone(), body];
        annotate_heading_evidence(&map, &mut blocks, calibration);
        assert!(blocks[0].heading_evidence);
        assert!(!blocks[1].heading_evidence);

        // Single sparse heading block passes sparse_text_evidence_supports_bounds.
        let mut solo = heading;
        solo.heading_evidence = true;
        assert!(sparse_text_evidence_supports_bounds(
            solo.ink_area,
            &map,
            &[solo.clone()],
            600,
            800,
            calibration
        ));
        // Two retained blocks short-circuit to false.
        assert!(!sparse_text_evidence_supports_bounds(
            solo.ink_area,
            &map,
            &blocks,
            600,
            800,
            calibration
        ));
    }

    fn draw_synthetic_body_page(width: usize, height: usize) -> GrayImage {
        let mut image = GrayImage::new(width, height, 255);
        for row in 0..16 {
            let y0 = 120 + row * 32;
            for glyph in 0..24 {
                let x0 = 180 + glyph * 16;
                // Draw stroked "n" glyphs so PageCalibration measures real
                // text x-height and stroke width (`tells_print_from_dust`).
                for y in y0..y0 + 14 {
                    for x in x0..x0 + 2 {
                        image.set(x, y, 20);
                    }
                    for x in x0 + 8..x0 + 10 {
                        image.set(x, y, 20);
                    }
                }
                for y in y0..y0 + 2 {
                    for x in x0..x0 + 10 {
                        image.set(x, y, 20);
                    }
                }
            }
        }
        image
    }

    #[test]
    fn size_voting_excludes_likely_vertical_edge_line_and_loose_dust() {
        let mut image = draw_synthetic_body_page(640, 800);
        // Vertical gutter hairline in the left margin, separated from body text.
        for y in 130..580 {
            for x in 24..26 {
                image.set(x, y, 15);
            }
        }
        // Loose dust speck in the right margin, including one close enough to
        // be bridged into the body text block by `content_dilation`.
        for y in 300..303 {
            for x in 590..593 {
                image.set(x, y, 15);
            }
            for x in 610..613 {
                image.set(x, y, 15);
            }
        }
        let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
        let diag = result.diagnostics.expect("expected content diagnostics");
        let voting = diag
            .size_voting_bounds
            .or(diag.shipped_bounds)
            .expect("expected size_voting_bounds or shipped_bounds");
        assert!(
            voting.x_px >= 160,
            "vertical edge hairline must be excluded from size_voting_bounds, got {voting:?}"
        );
        assert!(
            voting.x_px + voting.width_px <= 575,
            "loose dust specks (even bridged by dilation) must be excluded from size_voting_bounds, got {voting:?}"
        );
        // Every pixel of body text [180..558] x [120..614] must remain inside size_voting_bounds.
        assert!(voting.x_px <= 180 && voting.x_px + voting.width_px >= 558);
        assert!(voting.y_px <= 120 && voting.y_px + voting.height_px >= 614);
    }

    #[test]
    fn size_voting_preserves_marginal_note_wide_table_and_footnote_rule() {
        let mut image = draw_synthetic_body_page(640, 800);
        // Marginal note in the left margin: 4 glyph-sized marks at x=70..130.
        for glyph in 0..4 {
            let x0 = 70 + glyph * 14;
            for y in 260..274 {
                for x in x0..x0 + 10 {
                    image.set(x, y, 20);
                }
            }
        }
        // Wide table extending right to x=615 with text cells.
        for glyph in 0..27 {
            let x0 = 180 + glyph * 16;
            for y in 440..454 {
                for x in x0..x0 + 10 {
                    image.set(x, y, 20);
                }
            }
        }
        // Footnote rule right below body text at y=632 (gap < 2 * nominal).
        for y in 632..635 {
            for x in 180..360 {
                image.set(x, y, 20);
            }
        }
        let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
        let diag = result.diagnostics.expect("expected content diagnostics");
        let voting = diag
            .size_voting_bounds
            .or(diag.shipped_bounds)
            .expect("expected size_voting_bounds or shipped_bounds");
        assert!(
            voting.x_px <= 72,
            "marginal note must stay inside size_voting_bounds, got {voting:?}"
        );
        assert!(
            voting.x_px + voting.width_px >= 605,
            "wide table must stay inside size_voting_bounds, got {voting:?}"
        );
        assert!(
            voting.y_px + voting.height_px >= 634,
            "footnote rule must stay inside size_voting_bounds, got {voting:?}"
        );
    }

    #[test]
    fn size_voting_excludes_unowned_leaf_corner_broken_leaf_edge_and_outer_top_strip_but_keeps_header_rule(
    ) {
        // Unowned hollow thin leaf corner + broken vertical leaf edge + narrow
        // outer top strip: kept in shipped_bounds (no silent crop loss), but
        // excluded from size_voting_bounds.
        let mut image = draw_synthetic_body_page(640, 800);
        // Narrow outer top strip at y=6..8, x=40..130 (overhangs left of body 180).
        for y in 6..9 {
            for x in 40..130 {
                image.set(x, y, 15);
            }
        }
        // Hollow thin L-shaped leaf corner at bottom-left: x=40..190, y=735..792.
        for y in 735..793 {
            for x in 40..43 {
                image.set(x, y, 15);
            }
        }
        for y in 790..793 {
            for x in 40..190 {
                image.set(x, y, 15);
            }
        }
        // Broken vertical leaf-edge hairline in right margin at x=612.
        for &(y0, h) in &[(160, 18), (220, 22), (310, 16), (420, 20), (520, 18)] {
            for y in y0..y0 + h {
                for x in 612..615 {
                    image.set(x, y, 15);
                }
            }
        }
        // Solid dark top-right corner blot with a companion speck at y=6..34.
        for y in 6..32 {
            for x in 560..586 {
                image.set(x, y, 15);
            }
        }
        for y in 35..38 {
            for x in 568..573 {
                image.set(x, y, 15);
            }
        }
        // Far-margin thin dust flake at x=622, y=450 (64 px from body text).
        for y in 450..458 {
            for x in 622..624 {
                image.set(x, y, 15);
            }
        }
        let result = detect_content_and_margins(&image, 150.0, None, Some([0.0; 4]));
        let diag = result.diagnostics.expect("expected content diagnostics");
        let voting = diag
            .size_voting_bounds
            .or(diag.shipped_bounds)
            .expect("expected size_voting_bounds or shipped_bounds");
        assert!(
            voting.x_px >= 165,
            "thin leaf corner and overhanging top strip must not widen left voting edge: {voting:?}"
        );
        assert!(
            voting.x_px + voting.width_px <= 575,
            "broken vertical leaf edge must not widen right voting edge: {voting:?}"
        );
        assert!(
            voting.y_px >= 100,
            "narrow outer top strip must not raise top voting edge: {voting:?}"
        );
        assert!(
            voting.y_px + voting.height_px <= 630,
            "hollow bottom-left leaf corner must not lower bottom voting edge: {voting:?}"
        );

        // Centered printed header rule (> half body width, inside body x span,
        // separated above body text) must stay inside size_voting_bounds.
        let mut with_header = draw_synthetic_body_page(640, 800);
        for y in 60..63 {
            for x in 220..520 {
                with_header.set(x, y, 15);
            }
        }
        let header_result = detect_content_and_margins(&with_header, 150.0, None, Some([0.0; 4]));
        let header_diag = header_result.diagnostics.expect("expected diagnostics");
        let header_shipped = header_diag.shipped_bounds.expect("expected shipped_bounds");
        let header_voting = header_diag
            .size_voting_bounds
            .or(header_diag.shipped_bounds)
            .expect("expected size_voting_bounds or shipped_bounds");
        assert!(
            header_shipped.y_px <= 62,
            "test setup: centered printed header rule must be in shipped_bounds: {header_shipped:?}"
        );
        assert!(
            header_voting.y_px <= 62,
            "centered printed header rule must stay in size_voting_bounds: {header_voting:?}"
        );
    }
}
