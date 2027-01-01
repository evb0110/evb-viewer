//! Typed handoff for document analysis and priors.

use super::*;
use crate::background::IlluminationPreparation;
use crate::edge_artifacts::drop_acquisition_owned_components;
use crate::protocol::manifest_v3::ContentBlockEvidence;
use scan_primitives::threshold::{threshold_local, LocalThreshold};
use std::cell::OnceCell;

pub(crate) struct PageAnalysisInput<'a, 'p> {
    pub source: &'a GrayImage,
    pub color_source: Option<&'a RgbImage>,
    pub options: &'a CleanupOptions,
    pub document_prior: Option<DocumentPrior>,
    pub recommend_output_mode: bool,
    pub plan_content: bool,
    pub timings: &'a mut PageStageTimings,
    pub cancellation: Option<&'p AtomicBool>,
}

pub(crate) fn analyze_page(
    input: PageAnalysisInput<'_, '_>,
) -> Result<PageAnalysisResult, super::AnalysisError> {
    let PageAnalysisInput {
        source,
        color_source,
        options,
        document_prior,
        recommend_output_mode,
        plan_content,
        timings,
        cancellation,
    } = input;
    options.validate()?;
    let recertified_options = options.without_unsealed_automatic_crops();
    let options = recertified_options.as_ref().unwrap_or(options);
    if options.excluded {
        return Ok(PageAnalysisResult {
            outputs: Vec::new(),
            classification: LayoutClassification::SingleUncutPage,
            confidence: 1.0,
            cutter_x: None,
            split_seam: None,
            excluded: true,
            rotation: options.rotation,
            reconciliation: ReconciliationMetadata {
                tier1_verdict: LayoutClassification::SingleUncutPage,
                reconciled: false,
                cluster_agreement: 0.0,
            },
            split_diagnostics: SplitDiagnostics::default(),
            decision_basis: crate::split::LayoutDecisionBasis::ExplicitOverride,
            cohort_conflict: None,
            suggested_keep_half: None,
            rotated_width: source.width(),
            rotated_height: source.height(),
            calibration_stroke_width_px: None,
            calibration_x_height_px: None,
            candidate_cutter_ratio: None,
            whitespace_score: 0.0,
            text_axis: None,
            output_mode_recommendation: None,
            source_cleanup_geometry: None,
        });
    }
    let prepared = document_analysis::run(document_analysis::Input {
        source,
        color_source,
        options,
        prepare_quality_raster: plan_content,
        render_policy: PageRenderPolicy {
            create_mixed_layers: false,
            create_mixed_composite: false,
            recommend_output_mode,
            analyze_layout: true,
            needs_text_axis: true,
            retain_detail_evidence: false,
            enlarge_bilevel: false,
            render_bw_tone_alpha: false,
            cancellation,
        },
        document_prior,
        calibration_config: CalibrationConfig::default(),
        trusted_mrc_background: None,
        timings,
    })?;
    let split = prepared.split;
    if !plan_content {
        return Ok(PageAnalysisResult {
            outputs: Vec::new(),
            classification: split.classification,
            confidence: split.confidence,
            cutter_x: split.cutter_x,
            split_seam: split.split_seam,
            excluded: false,
            rotation: options.rotation,
            reconciliation: split.reconciliation,
            split_diagnostics: split.diagnostics,
            decision_basis: split.decision_basis,
            cohort_conflict: split.cohort_conflict,
            suggested_keep_half: split.suggested_keep_half,
            rotated_width: prepared.full_width,
            rotated_height: prepared.full_height,
            calibration_stroke_width_px: prepared
                .calibration
                .valid
                .then_some(prepared.calibration.stroke_width_px),
            calibration_x_height_px: prepared
                .calibration
                .valid
                .then_some(prepared.calibration.x_height_px),
            candidate_cutter_ratio: prepared.candidate_cutter_ratio,
            whitespace_score: prepared.whitespace_score,
            text_axis: prepared.text_axis,
            output_mode_recommendation: prepared.output_mode_recommendation,
            source_cleanup_geometry: prepared.source_cleanup_geometry.clone(),
        });
    }
    let support_source = match options.rotation {
        OrthogonalRotation::None => Cow::Borrowed(source),
        rotation => Cow::Owned(rotate_orthogonal(source, rotation)),
    };
    let content_started = Instant::now();
    let manual_picture_crop_authority = manual_picture_crop_authority(
        options,
        prepared.normalized.width(),
        prepared.normalized.height(),
    );
    let outputs = output_regions(
        prepared.full_width,
        prepared.full_height,
        &split,
        options.layout,
    )
    .into_iter()
    .zip(&prepared.leaf_kinds)
    .map(|((region, half), &kind)| {
        let analysis_region = scale_analysis_region(
            region,
            prepared.scale_x,
            prepared.scale_y,
            prepared.normalized.width(),
            prepared.normalized.height(),
        );
        let working = crop_gray(&prepared.normalized, analysis_region);
        let text_tone_diagnostics =
            if prepared.resolved_output_mode == ResolvedOutputMode::Grayscale {
                prepared
                    .text_mask
                    .as_ref()
                    .zip(prepared.text_vicinity_mask.as_ref())
                    .map(|(text_mask, text_vicinity_mask)| {
                        let picture_mask = prepared
                            .picture_mask
                            .as_ref()
                            .map(|mask| crop_binary(mask, analysis_region))
                            .unwrap_or_else(|| BinaryImage::new(working.width(), working.height()));
                        derive_text_tone_diagnostics(
                            &working,
                            &crop_binary(text_mask, analysis_region),
                            &crop_binary(text_vicinity_mask, analysis_region),
                            &picture_mask,
                        )
                    })
            } else {
                None
            };
        let content_picture_mask = prepared
            .content_picture_mask
            .as_ref()
            .map(|mask| crop_binary(mask, analysis_region));
        let acquisition_edge_mask = prepared
            .acquisition_edge_mask
            .as_ref()
            .map(|mask| crop_binary(mask, analysis_region));
        let faint_stroke_masks = prepared
            .faint_stroke_masks
            .each_ref()
            .map(|mask| mask.as_ref().map(|mask| crop_binary(mask, analysis_region)));
        let manual_picture_crop_authority = manual_picture_crop_authority
            .as_ref()
            .map(|mask| crop_binary(mask, analysis_region));
        use blankness_policy::LeafKind;
        let blank_verdict = match kind {
            LeafKind::Blank => BlankVerdict::Blank,
            LeafKind::Sparse(_) | LeafKind::Ordinary => BlankVerdict::Kept,
        };
        let (detected_content, content_diagnostics, analysis_ink) =
            if !matches!(kind, LeafKind::Ordinary) {
                (None, None, None)
            } else if let Some(manual) =
                options.resolved_content_for(half, prepared.full_width, prepared.full_height)
            {
                let left = manual.x.clamp(0.0, region.width.max(1.0) - 1.0);
                let top = manual.y.clamp(0.0, region.height.max(1.0) - 1.0);
                let right = manual.right().clamp(left + 1.0, region.width);
                let bottom = manual.bottom().clamp(top + 1.0, region.height);
                (
                    Some(Rect::new(left, top, right - left, bottom - top)),
                    None,
                    None,
                )
            } else {
                let detected = detect_content_and_margins_calibrated_with_crop_authority(
                    &working,
                    content_picture_mask.as_ref(),
                    manual_picture_crop_authority.as_ref(),
                    faint_stroke_masks.each_ref().map(Option::as_ref),
                    acquisition_edge_mask.as_ref(),
                    prepared.calibration.effective_dpi,
                    None,
                    Some([0.0; 4]),
                    prepared.calibration,
                );
                let content = detected.content.map(|content| {
                    map_analysis_rect_to_source_support(
                        content,
                        prepared.scale_x,
                        prepared.scale_y,
                        region.width,
                        region.height,
                        SourceContentSupport::Rectilinear {
                            image: &support_source,
                            sample_scale: options.dpi / options.source_dpi(),
                            to_source: Affine::translation(region.x, region.y),
                            acquisition_excluded: prepared
                                .acquisition_edge_mask
                                .as_deref()
                                .map(|mask| (mask, prepared.scale_x, prepared.scale_y)),
                        },
                    )
                });
                (content, detected.diagnostics, detected.analysis_ink)
            };
        let detected_content = detected_content.map(|content| {
            options.content_over_annotations(
                half,
                region,
                (prepared.full_width, prepared.full_height),
                content,
            )
        });
        let print_landmarks = Some(crate::print_landmarks::measure_print_landmarks(
            crate::print_landmarks::LeafLandmarkInput {
                working: &working,
                acquisition: acquisition_edge_mask.as_ref(),
                pictures: [
                    content_picture_mask.as_ref(),
                    manual_picture_crop_authority.as_ref(),
                ],
                dpi: prepared.calibration.effective_dpi,
                x_height_px: prepared
                    .calibration
                    .valid
                    .then_some(prepared.calibration.x_height_px),
                analysis_origin: (analysis_region.x as usize, analysis_region.y as usize),
                analysis_sheet: (prepared.normalized.width(), prepared.normalized.height()),
            },
        ));
        if options.match_page_size {
            // Matched margins are composed on the final document grid, but
            // their untrusted request geometry still has to pass the same
            // finite-arithmetic checks before the engine omits them here.
            content_result_for_dimensions(
                region.width.ceil().max(1.0) as usize,
                region.height.ceil().max(1.0) as usize,
                options.dpi,
                detected_content,
                options.margins_mm.map(crate::MarginsMm::values),
                options.margins_pixels,
            )?;
        }
        let content = content_result_for_dimensions(
            region.width.ceil().max(1.0) as usize,
            region.height.ceil().max(1.0) as usize,
            options.dpi,
            detected_content,
            if options.match_page_size {
                None
            } else {
                options.margins_mm.map(crate::MarginsMm::values)
            },
            if options.match_page_size {
                Some([0.0; 4])
            } else {
                options.margins_pixels
            },
        )?;
        options.validate_derived_raster_dimensions(
            content.output_rect.width,
            content.output_rect.height,
        )?;
        let crop_enabled = options.crop_content && content.content.is_some();
        let local_crop = if crop_enabled {
            content.output_rect
        } else {
            Rect::new(0.0, 0.0, region.width, region.height)
        };
        // The shipped content box can deliberately omit scanner marks. Verify
        // the perimeter on the original samples, including marks outside it.
        let w = source.width();
        let h = source.height();
        let measure_sheet = options.measure_paper
            && half == PageHalf::Full
            && options.rotation == OrthogonalRotation::None
            && options.crop_content;
        // The acquisition mask already excludes protected print. An owned
        // scanner rail changes the pixels to clean, not the physical frame.
        let clear = |x: usize, y: usize| {
            let value = source.get(x, y);
            if value >= 225 {
                return true;
            }
            let u = x * working.width() / w;
            let v = y * working.height() / h;
            acquisition_edge_mask.as_ref().is_some_and(|m| m.get(u, v))
                || (value >= 200 && working.get(u, v) >= 225)
        };
        let clear_frame = measure_sheet
            && w > 4
            && h > 4
            && (0..2).all(|i| {
                (0..w).all(|x| clear(x, i) && clear(x, h - 1 - i))
                    && (0..h).all(|y| clear(i, y) && clear(w - 1 - i, y))
            });
        // Trim only dust at the original position. A larger outside mark may be print.
        let trim_margin_specks = clear_frame
            && acquisition_edge_mask
                .as_ref()
                .is_none_or(|mask| mask.count_black() == 0)
            && analysis_ink.as_ref().is_some_and(|ink| {
                let outside = |l: usize, t: usize, r: usize, b: usize| {
                    (l as f64) < local_crop.x * prepared.scale_x
                        || (t as f64) < local_crop.y * prepared.scale_y
                        || (r + 1) as f64 > local_crop.right() * prepared.scale_x
                        || (b + 1) as f64 > local_crop.bottom() * prepared.scale_y
                };
                let extends = |mask: &BinaryImage| {
                    mask.black_bounds()
                        .is_some_and(|(l, t, r, b)| outside(l, t, r, b))
                };
                if !extends(ink) || faint_stroke_masks[0].as_ref().is_some_and(extends) {
                    return false;
                }
                for c in ComponentMap::from_binary(ink).components() {
                    if outside(c.left, c.top, c.right, c.bottom)
                        && (!crate::content::filled_spot(c)
                            || ((c.right - c.left).max(c.bottom - c.top) + 1) as f64 * 25.4
                                > prepared.calibration.effective_dpi)
                    {
                        return false;
                    }
                }
                // The thresholded mask cannot speak for pale writing. Ask the
                // leaf policy about the original margins after removing only
                // the shipped box and the explained spots above.
                if (ink.width(), ink.height()) != (w, h) {
                    return false;
                }
                let paper = crate::mode_select::grayscale_percentile(source, 0.7);
                let mut margin = GrayImage::new(w, h, paper);
                for y in 0..h {
                    for (x, &v) in source.row(y).iter().enumerate() {
                        if outside(x, y, x, y) && !ink.get(x, y) {
                            margin.set(x, y, v);
                        }
                    }
                }
                matches!(
                    blankness_policy::leaf_kind(&margin, options.dpi, true, None),
                    LeafKind::Blank
                )
            });
        let paper_turn = clear_frame.then(|| {
            let pictures = union_optional_masks(
                prepared.content_picture_mask.as_ref(),
                prepared.tonal_protection_mask.as_ref(),
            );
            let excluded =
                union_optional_masks(pictures.as_ref(), prepared.acquisition_edge_mask.as_ref());
            let skew = crate::deskew::detect_skew_excluding(
                &working,
                prepared.calibration.effective_dpi,
                excluded.as_deref(),
            );
            if !skew.accepted {
                return PaperTurn::Unknown;
            }
            let turn = deskew_transform(w, h, skew);
            let displacement = |x, y| {
                let q = turn.apply(Point::new(x, y));
                ((q.x - x) * prepared.scale_x).hypot((q.y - y) * prepared.scale_y)
            };
            if [local_crop.x, local_crop.right()].into_iter().all(|x| {
                displacement(x, local_crop.y).max(displacement(x, local_crop.bottom())) < 0.5
            }) {
                return PaperTurn::Angle(0.);
            }
            // A positive claim can veto a turn even on equal-luminance paper.
            let safe = region.expand(-2., -2., -2., -2.);
            let crosses = |mask: &BinaryImage| {
                mask.black_bounds().is_some_and(|(l, t, r, b)| {
                    let (sx, sy) = (prepared.scale_x, prepared.scale_y);
                    let p = |x: usize, y: usize| Point::new(x as f64 / sx, y as f64 / sy);
                    [p(l, t), p(r + 1, t), p(l, b + 1), p(r + 1, b + 1)]
                        .into_iter()
                        .any(|q| !safe.contains(turn.apply(q)))
                })
            };
            if pictures.as_deref().is_some_and(crosses)
                || prepared.picture_mask.as_deref().is_some_and(crosses)
                || manual_picture_crop_authority.as_ref().is_some_and(crosses)
                || faint_stroke_masks[0].as_ref().is_some_and(crosses)
            {
                return PaperTurn::Held;
            }
            PaperTurn::Angle(skew.angle_degrees)
        });
        Ok(AnalysisOutputMetadata {
            paper_turn,
            trim_margin_specks: trim_margin_specks
                && matches!(paper_turn, Some(PaperTurn::Angle(0.) | PaperTurn::Unknown)),
            blank_verdict,
            half,
            source_region: region,
            content_box: content.content,
            content_diagnostics,
            text_tone_diagnostics,
            crop_rect: Rect::new(
                region.x + local_crop.x,
                region.y + local_crop.y,
                local_crop.width,
                local_crop.height,
            ),
            applied_margins: if crop_enabled {
                content.margins
            } else {
                [0.0; 4]
            }
            .into(),
            input_width: source.width(),
            input_height: source.height(),
            pdf_placement: None,
            print_landmarks,
        })
    })
    .collect::<Result<Vec<_>, AnalysisError>>()?;
    timings.content_ms += content_started.elapsed().as_secs_f64() * 1_000.0;
    Ok(PageAnalysisResult {
        outputs,
        classification: split.classification,
        confidence: split.confidence,
        cutter_x: split.cutter_x,
        split_seam: split.split_seam,
        excluded: false,
        rotation: options.rotation,
        reconciliation: split.reconciliation,
        split_diagnostics: split.diagnostics,
        decision_basis: split.decision_basis,
        cohort_conflict: split.cohort_conflict,
        suggested_keep_half: split.suggested_keep_half,
        rotated_width: prepared.full_width,
        rotated_height: prepared.full_height,
        calibration_stroke_width_px: prepared
            .calibration
            .valid
            .then_some(prepared.calibration.stroke_width_px),
        calibration_x_height_px: prepared
            .calibration
            .valid
            .then_some(prepared.calibration.x_height_px),
        candidate_cutter_ratio: prepared.candidate_cutter_ratio,
        whitespace_score: prepared.whitespace_score,
        text_axis: prepared.text_axis,
        output_mode_recommendation: prepared.output_mode_recommendation,
        source_cleanup_geometry: prepared.source_cleanup_geometry.clone(),
    })
}

pub(crate) struct Input<'a, 'p> {
    pub source: &'a GrayImage,
    pub color_source: Option<&'a RgbImage>,
    pub options: &'a CleanupOptions,
    pub prepare_quality_raster: bool,
    pub render_policy: PageRenderPolicy<'p>,
    pub document_prior: Option<DocumentPrior>,
    pub calibration_config: CalibrationConfig,
    pub trusted_mrc_background: Option<&'a GrayImage>,
    pub timings: &'a mut PageStageTimings,
}

pub(crate) fn run(input: Input<'_, '_>) -> Result<PreparedAnalysis, super::AnalysisError> {
    let Input {
        source,
        color_source,
        options,
        prepare_quality_raster,
        render_policy,
        document_prior,
        calibration_config,
        trusted_mrc_background,
        timings,
    } = input;
    render_policy.check_canceled()?;
    debug_assert!(
        render_policy.analyze_layout
            || matches!(options.layout, crate::LayoutMode::Single) && !options.has_split_evidence(),
        "skipping layout analysis requires an already-resolved single-region layout",
    );
    let analysis = build_analysis_artifact(ArtifactInput {
        source,
        color_source,
        options,
        prepare_quality_raster,
        render_policy,
        document_prior,
        calibration_config,
        trusted_mrc_background,
        timings,
    });
    render_policy.check_canceled()?;
    let split = analysis.split.clone();
    // A spread's candidate is the line it was decided at. A sheet kept whole
    // offers the quiet valley it observed: its decision line can be the edge
    // of a justified column, which says nothing about where the leaves meet.
    let candidate_x = if split.classification == LayoutClassification::TwoPageSpread {
        split.diagnostics.decision_x
    } else {
        split.diagnostics.whitespace_x
    };
    let candidate_cutter_ratio =
        (candidate_x > 0.0).then_some(candidate_x / analysis.normalized.width().max(1) as f64);
    let whitespace_score = split.diagnostics.whitespace_score;
    Ok(PreparedAnalysis {
        normalized: Arc::clone(&analysis.normalized),
        canonical_routing_source: Arc::clone(&analysis.canonical_routing_source),
        split,
        scale_x: analysis.scale_x,
        scale_y: analysis.scale_y,
        full_width: analysis.full_width,
        full_height: analysis.full_height,
        calibration: analysis.calibration,
        canonical_routing_dpi: analysis.canonical_routing_dpi,
        candidate_cutter_ratio,
        whitespace_score,
        text_axis: analysis.text_axis,
        acquisition_edge_mask: analysis.acquisition_edge_mask.clone(),
        perception_outside_mask: analysis.perception_outside_mask.clone(),
        source_cleanup_geometry: analysis.source_cleanup_geometry.clone(),
        content_picture_mask: analysis.content_picture_mask.clone(),
        faint_stroke_masks: analysis.faint_stroke_masks.clone(),
        faint_core: analysis.faint_core.clone(),
        picture_mask: analysis.picture_mask.clone(),
        halftone_zone_mask: analysis.halftone_zone_mask.clone(),
        spatial_tone_mask: analysis.spatial_tone_mask.clone(),
        chroma_picture_mask: analysis.chroma_picture_mask.clone(),
        tonal_protection_mask: analysis.tonal_protection_mask.clone(),
        semantic_preservation_alpha: analysis.semantic_preservation_alpha.clone(),
        photo_preservation_alpha: analysis.photo_preservation_alpha.clone(),
        tone_preservation_alpha: analysis.tone_preservation_alpha.clone(),
        text_mask: analysis.text_mask.clone(),
        text_vicinity_mask: analysis.text_vicinity_mask.clone(),
        leaf_kinds: analysis.leaf_kinds.clone(),
        output_mode_recommendation: analysis.output_mode_recommendation,
        preserve_confirmed_photo_tones: analysis.preserve_confirmed_photo_tones,
        use_soft_alpha_foreground: analysis.use_soft_alpha_foreground,
        resolved_output_mode: analysis.resolved_output_mode,
        leaf_resolved_output_modes: analysis.leaf_resolved_output_modes.clone(),
    })
}

struct ArtifactInput<'a, 'p> {
    source: &'a GrayImage,
    color_source: Option<&'a RgbImage>,
    options: &'a CleanupOptions,
    prepare_quality_raster: bool,
    render_policy: PageRenderPolicy<'p>,
    document_prior: Option<DocumentPrior>,
    calibration_config: CalibrationConfig,
    trusted_mrc_background: Option<&'a GrayImage>,
    timings: &'a mut PageStageTimings,
}

struct AnalysisPlaneInput<'a> {
    source: &'a GrayImage,
    color_source: Option<&'a RgbImage>,
    options: &'a CleanupOptions,
    timings: &'a mut PageStageTimings,
}

struct AnalysisPlaneOutput {
    effective_dpi: f64,
    rotated: GrayImage,
    analysis_rgb: Option<RgbImage>,
    full_width: usize,
    full_height: usize,
    scale_x: f64,
    scale_y: f64,
}

fn prepare_analysis_plane(input: AnalysisPlaneInput<'_>) -> AnalysisPlaneOutput {
    let AnalysisPlaneInput {
        source,
        color_source,
        options,
        timings,
    } = input;
    let analysis_started = Instant::now();
    // A compact MRC page has two independent sampling limits: its
    // high-resolution bilevel foreground and its much coarser
    // continuous-tone background. Running semantic tone detection above
    // the latter's native DPI only measures interpolation around the
    // foreground mask. The same page then acquires "new" coherent tone
    // when the PDF rasterizer is asked for a larger final image even
    // though the authored background contains no additional information.
    //
    // Keep every source at the same 150-DPI analysis ceiling. Producer
    // layers are evidence for optional hints, never a mode-resolution
    // override.
    let AnalysisLevel {
        image,
        effective_dpi,
        scale_x: _,
        scale_y: _,
    } = build_analysis_level(source, options.dpi, ANALYSIS_DPI_CEILING);
    let rotated = rotate_orthogonal(&image, options.rotation);
    let color_has_chroma = color_source.is_some_and(|rgb| {
        rgb.data()
            .chunks_exact(3)
            .any(|px| px[0] != px[1] || px[1] != px[2])
    });
    let analysis_rgb = color_source
        .filter(|_| color_has_chroma)
        .map(|rgb| rgb.resample_to_dimensions(image.width(), image.height()))
        .map(|rgb| rotate_rgb_orthogonal(&rgb, options.rotation));
    let (full_width, full_height) = match options.rotation {
        OrthogonalRotation::None | OrthogonalRotation::Clockwise180 => {
            (source.width(), source.height())
        }
        OrthogonalRotation::Clockwise90 | OrthogonalRotation::Clockwise270 => {
            (source.height(), source.width())
        }
    };
    let scale_x = rotated.width() as f64 / full_width.max(1) as f64;
    let scale_y = rotated.height() as f64 / full_height.max(1) as f64;
    timings.analysis_level_ms += analysis_started.elapsed().as_secs_f64() * 1_000.0;
    AnalysisPlaneOutput {
        effective_dpi,
        rotated,
        analysis_rgb,
        full_width,
        full_height,
        scale_x,
        scale_y,
    }
}

struct LayoutEvidenceInput<'a, 'p> {
    rotated: &'a GrayImage,
    effective_dpi: f64,
    full_width: usize,
    full_height: usize,
    render_policy: PageRenderPolicy<'p>,
    calibration_config: CalibrationConfig,
    options: &'a CleanupOptions,
    trusted_mrc_background: Option<&'a GrayImage>,
    timings: &'a mut PageStageTimings,
}

struct LayoutEvidenceOutput {
    illumination_preparation: Option<IlluminationPreparation>,
    /// None when illumination normalization is off: the layout plane is then
    /// the rotated analysis plane itself.
    layout_normalized: Option<GrayImage>,
    calibration: PageCalibration,
    /// Producer-authored tone on the page plane; each leaf qualifies its part.
    trusted_mrc_tone_mask: Option<BinaryImage>,
    content_evidence_complete: bool,
}

fn is_content_evidence_complete(
    options: &CleanupOptions,
    full_width: usize,
    full_height: usize,
) -> bool {
    match options.layout {
        crate::LayoutMode::Single => options
            .resolved_content_for(PageHalf::Full, full_width, full_height)
            .is_some(),
        crate::LayoutMode::TwoPage => {
            options
                .resolved_content_for(PageHalf::Left, full_width, full_height)
                .is_some()
                && options
                    .resolved_content_for(PageHalf::Right, full_width, full_height)
                    .is_some()
        }
        crate::LayoutMode::KeepLeft => options
            .resolved_content_for(PageHalf::Left, full_width, full_height)
            .is_some(),
        crate::LayoutMode::KeepRight => options
            .resolved_content_for(PageHalf::Right, full_width, full_height)
            .is_some(),
        crate::LayoutMode::Auto | crate::LayoutMode::PageWithOffcut => {
            [PageHalf::Full, PageHalf::Left, PageHalf::Right]
                .into_iter()
                .all(|half| {
                    options
                        .resolved_content_for(half, full_width, full_height)
                        .is_some()
                })
        }
    }
}

fn needs_picture_mask(
    options: &CleanupOptions,
    render_policy: PageRenderPolicy<'_>,
    content_evidence_complete: bool,
) -> bool {
    render_policy.analyze_layout
        && (options.output_mode != OutputMode::Bw
            || options.ocr_mode
            || render_policy.recommend_output_mode
            || !options.manual_zones.picture.is_empty()
            || (options.crop_content && !content_evidence_complete))
}

/// Page-domain evidence: what the split consumes, plus the calibration and
/// producer tone that every output leaf shares.
fn prepare_layout_evidence(input: LayoutEvidenceInput<'_, '_>) -> LayoutEvidenceOutput {
    let LayoutEvidenceInput {
        rotated,
        effective_dpi,
        full_width,
        full_height,
        render_policy,
        calibration_config,
        options,
        trusted_mrc_background,
        timings,
    } = input;
    let illumination_preparation_started = Instant::now();
    let illumination_preparation = options.normalize_illumination.then(|| {
        let preparation = prepare_illumination(rotated);
        timings.illumination_preparation_ms +=
            illumination_preparation_started.elapsed().as_secs_f64() * 1_000.0;
        preparation
    });
    let layout_normalization_started = Instant::now();
    let layout_normalized = illumination_preparation
        .as_ref()
        .map(|preparation| normalize_illumination_for_layout_prepared(rotated, preparation));
    timings.layout_normalization_ms +=
        layout_normalization_started.elapsed().as_secs_f64() * 1_000.0;
    let calibration_started = Instant::now();
    let calibration = PageCalibration::estimate(
        layout_normalized.as_ref().unwrap_or(rotated),
        effective_dpi,
        calibration_config,
    );
    timings.calibration_ms += calibration_started.elapsed().as_secs_f64() * 1_000.0;
    let content_evidence_complete = is_content_evidence_complete(options, full_width, full_height);
    let compute_picture_mask =
        needs_picture_mask(options, render_policy, content_evidence_complete);
    let trusted_mrc_tone_mask = trusted_mrc_background
        .filter(|_| compute_picture_mask && options.trusted_mrc_source_available)
        .map(|background| {
            let native_tone =
                detect_continuous_tone_mask(background, options.source_background_dpi());
            let rotated_tone = rotate_binary_orthogonal(&native_tone, options.rotation);
            resample_binary_mask_nearest(&rotated_tone, rotated.width(), rotated.height())
        });
    LayoutEvidenceOutput {
        illumination_preparation,
        layout_normalized,
        calibration,
        trusted_mrc_tone_mask,
        content_evidence_complete,
    }
}

struct LeafEvidenceInput<'a, 'p> {
    half: PageHalf,
    physical_fold_x: Option<usize>,
    rotated: &'a GrayImage,
    native_source: Option<&'a GrayImage>,
    layout_plane: &'a GrayImage,
    analysis_rgb: Option<&'a RgbImage>,
    trusted_mrc_tone_mask: Option<&'a BinaryImage>,
    perception_tone_mask: Option<&'a BinaryImage>,
    acquisition_edge_mask: Option<&'a BinaryImage>,
    effective_dpi: f64,
    calibration: PageCalibration,
    compute_picture_mask: bool,
    content_evidence_complete: bool,
    prepare_quality_raster: bool,
    render_policy: PageRenderPolicy<'p>,
    options: &'a CleanupOptions,
    timings: &'a mut PageStageTimings,
}

/// Semantic evidence of one output leaf, in that leaf's own pixels.
struct LeafEvidence {
    continuous_tone_mask: Option<Arc<BinaryImage>>,
    spatial_tone_mask: Option<Arc<BinaryImage>>,
    text_mask: Option<Arc<BinaryImage>>,
    text_vicinity_mask: Option<Arc<BinaryImage>>,
    content_picture_mask: Option<Arc<BinaryImage>>,
    picture_mask: Option<Arc<BinaryImage>>,
    tonal_protection_mask: Option<Arc<BinaryImage>>,
    tone_semantic_preservation_alpha: Option<Arc<GrayImage>>,
    semantic_preservation_alpha: Option<Arc<GrayImage>>,
    text_line_count: usize,
    median_line_height: usize,
    source_effectively_blank: bool,
    recommendation: Option<OutputModeRecommendation>,
    faint_strokes: Option<[Option<BinaryImage>; 2]>,
    chroma_mask: Option<BinaryImage>,
}

impl LeafEvidence {
    /// Final Mixed renders skip publishing a recommendation, but still
    /// measure chroma for the partition. An unsafe separation must keep the
    /// continuous composite when layer boundaries are inferred. A validated
    /// producer separation or manual zones already supply those boundaries.
    fn mixed_needs_color(&self, options: &CleanupOptions) -> bool {
        !options.trusted_mrc_source_available
            && options.manual_zones.picture.is_empty()
            && options.manual_zones.fill.is_empty()
            && self
                .recommendation
                .zip(self.picture_mask.as_deref())
                .is_some_and(|(rec, picture)| {
                    rec.mode == OutputMode::Color
                        && crate::mode_select::color_dominates_outside_pictures(
                            rec.diagnostics.colored_fraction,
                            self.chroma_mask.as_ref(),
                            picture,
                        )
                })
    }
}

fn resolve_bed_mask<'a>(
    bed: &'a OnceCell<BinaryImage>,
    rotated: &GrayImage,
    calibration: PageCalibration,
    acquisition_edge_mask: Option<&BinaryImage>,
) -> &'a BinaryImage {
    bed.get_or_init(|| {
        let base = scanner_bed_mask(rotated, calibration.nominal_text_height());
        match acquisition_edge_mask {
            Some(mask) => base.or(mask),
            None => base,
        }
    })
}

fn resolve_wolf_25<'a>(cell: &'a OnceCell<BinaryImage>, image: &GrayImage) -> &'a BinaryImage {
    cell.get_or_init(|| {
        threshold_local(
            image,
            25,
            LocalThreshold::Wolf {
                k: 0.5,
                deviation_floor: 3.0,
                minimum_percentile: 0.01,
                hard_ink: 48,
                hard_paper: 248,
            },
        )
    })
}

fn prepare_leaf_evidence(input: LeafEvidenceInput<'_, '_>) -> LeafEvidence {
    let LeafEvidenceInput {
        half,
        physical_fold_x,
        rotated,
        native_source,
        layout_plane,
        analysis_rgb,
        trusted_mrc_tone_mask,
        perception_tone_mask,
        acquisition_edge_mask,
        effective_dpi,
        calibration,
        compute_picture_mask,
        content_evidence_complete,
        prepare_quality_raster,
        render_policy,
        options,
        timings,
    } = input;
    let blank_scan_candidate = !blankness_policy::manual_content_declared(options, half, None)
        && options.manual_zones.picture.is_empty()
        && options.manual_zones.fill.is_empty()
        && options.annotation_rects.is_empty()
        && is_blank_scan_candidate(rotated, analysis_rgb);
    let rotated_wolf = OnceCell::new();
    let layout_wolf_storage = OnceCell::new();
    let layout_wolf = if std::ptr::eq(rotated, layout_plane) {
        &rotated_wolf
    } else {
        &layout_wolf_storage
    };
    let picture_mask_started = Instant::now();
    let continuous_tone_mask = compute_picture_mask.then(|| {
        Arc::new(if blank_scan_candidate {
            BinaryImage::new(rotated.width(), rotated.height())
        } else {
            derive_halftone_zones_with_wolf(
                rotated,
                effective_dpi,
                Some(resolve_wolf_25(&rotated_wolf, rotated)),
            )
        })
    });
    // The detector returns an owner that has already passed the
    // artifact/size vetoes, so every downstream consumer sees exactly the
    // same vetted owner. Tone evidence only corroborates its candidates.
    let automatic_picture_mask = compute_picture_mask.then(|| {
        Arc::new(if blank_scan_candidate {
            BinaryImage::new(rotated.width(), rotated.height())
        } else {
            let mut base = detect_picture_mask_with_continuous_tone_with_wolf(
                rotated,
                effective_dpi,
                calibration,
                continuous_tone_mask
                    .as_deref()
                    .expect("layout analysis must prepare continuous-tone evidence"),
                Some(resolve_wolf_25(&rotated_wolf, rotated)),
            );
            if let Some(ptone) = perception_tone_mask {
                let leaf_area = rotated.width() * rotated.height();
                if !options.trusted_mrc_source_available
                    && ptone.count_black() * 100 >= leaf_area * 30
                {
                    base = base.or(ptone);
                }
            }
            base
        })
    });
    let has_manual_picture_or_fill_zones =
        !options.manual_zones.picture.is_empty() || !options.manual_zones.fill.is_empty();
    let picture_mask = automatic_picture_mask.as_ref().map(|automatic| {
        if has_manual_picture_or_fill_zones {
            let mut mask = (**automatic).clone();
            apply_manual_zones(&mut mask, options);
            Arc::new(mask)
        } else {
            Arc::clone(automatic)
        }
    });
    // Keep producer evidence separate until real text-vicinity geometry is
    // available. A low-resolution MRC background can contain antialiased
    // text ghosts joined to a genuine photo; treating that whole joined
    // component as an owner either swallows text or makes the component
    // veto discard the photo with it.
    // The producer-authored continuous-tone layer is independent evidence
    // of photo ownership. Keep it separate until text geometry is known;
    // the existing flattened-page detector may cover only the darkest
    // lobe of the same photograph.
    let corroborated_picture_owner_pixels = automatic_picture_mask
        .as_deref()
        .map_or(0, BinaryImage::count_black);
    let trusted_mrc_tone_mask = trusted_mrc_tone_mask
        .filter(|mask| mask.count_black() > 0)
        // Producer tone is a recall fallback, not a second classifier.
        // Once the flattened source already has a corroborated owner,
        // letting the lower-resolution background enlarge it changes
        // otherwise-correct photos and can join paper texture to them.
        .filter(|_| corroborated_picture_owner_pixels == 0);
    timings.picture_mask_ms += picture_mask_started.elapsed().as_secs_f64() * 1_000.0;
    // Automatic mode reuses the normal line detector. A normalized crop
    // needs the same text-vicinity evidence even after Auto has resolved
    // to an explicit mode: quality normalization otherwise erases faint
    // running furniture before the crop detector sees it. Destructive
    // blank-page cleanup itself depends only on raw luminance, chroma and
    // coherent edge structure: normalized texture is exactly the unstable
    // evidence that caused preview/final disagreements here.
    let ContentTextEvidenceOutput {
        text_line_count,
        median_line_height,
        protected_text_blocks,
        text_mask,
        text_vicinity_mask,
        trusted_mrc_owned_tone_mask,
    } = prepare_content_text_evidence(ContentTextEvidenceInput {
        half,
        physical_fold_x,
        rotated,
        layout_normalized: layout_plane,
        layout_wolf,
        picture_mask: picture_mask.as_deref(),
        trusted_mrc_tone_mask,
        acquisition_edge_mask,
        render_policy,
        prepare_quality_raster,
        options,
        effective_dpi,
        calibration,
    });
    // Final ownership and glyph-topology exclusion consume the same raw-tone pass.
    let permissive_tone_mask = compute_picture_mask
        .then(|| {
            text_vicinity_mask
                .as_deref()
                .map(|_| detect_continuous_tone_mask(rotated, effective_dpi))
        })
        .flatten();
    let bed = OnceCell::new();
    let FinalPictureOwnershipOutput {
        picture_mask,
        content_picture_mask,
    } = finalize_picture_ownership(FinalPictureOwnershipInput {
        half,
        physical_fold_x,
        rotated,
        rotated_wolf: &rotated_wolf,
        automatic_picture_mask: automatic_picture_mask.as_deref(),
        trusted_mrc_owned_tone_mask: trusted_mrc_owned_tone_mask.as_deref(),
        text_mask: text_mask.as_deref(),
        text_vicinity_mask: text_vicinity_mask.as_deref(),
        permissive_tone_mask: permissive_tone_mask.as_ref(),
        picture_mask,
        bed: &bed,
        acquisition_edge_mask,
        options,
        effective_dpi,
        calibration,
        content_evidence_complete,
    });
    // Explicit Mixed without a recorded soft-alpha decision derives it from
    // the fidelity diagnostics the recommendation measures, as Auto does.
    let measure_text_fidelity = render_policy.recommend_output_mode
        || (options.output_mode == OutputMode::Mixed
            && options.prefer_soft_alpha_foreground.is_none());
    let TonalEvidenceOutput {
        outside_tone,
        continuous_tone_mask,
        spatial_tone_mask,
        picture_tone_evidence,
        independent_picture_evidence,
        tonal_protection_mask,
        tone_semantic_preservation_alpha,
        semantic_preservation_alpha,
        source_effectively_blank,
        text_soft_edge_ratio,
        picture_mask,
        content_picture_mask,
    } = prepare_tonal_evidence(TonalEvidenceInput {
        half,
        physical_fold_x,
        rotated,
        layout_normalized: layout_plane,
        rotated_wolf: &rotated_wolf,
        layout_wolf,
        text_vicinity_mask: text_vicinity_mask.as_deref(),
        bed: &bed,
        acquisition_edge_mask,
        permissive_tone_mask,
        picture_mask,
        automatic_picture_mask: automatic_picture_mask.as_deref(),
        trusted_mrc_owned_tone_mask,
        continuous_tone_mask,
        options,
        calibration,
        text_line_count,
        blank_scan_candidate,
        content_evidence_complete,
        content_picture_mask,
        compute_picture_mask,
        compute_soft_edge_ratio: measure_text_fidelity,
    });
    let mode_masks = ModeMaskRequest {
        // Concrete tonal modes discard faint-stroke masks in `resolve_mode_and_preservation`.
        faint_strokes: matches!(options.output_mode, OutputMode::Auto | OutputMode::Bw),
        // Only Auto (which may resolve to Mixed) and explicit Mixed consume `chroma_mask`.
        chroma_mask: matches!(options.output_mode, OutputMode::Auto | OutputMode::Mixed),
    };
    let recommendation = picture_mask.as_deref().map(|picture_mask| {
        let (recommendation, faint_strokes, chroma_mask) =
            recommend_output_mode_with_tone_and_masks(
                PreparedModeEvidence {
                    analysis: rotated,
                    flattened: layout_plane,
                    analysis_rgb,
                    picture_mask,
                    picture_tone_evidence,
                    text_line_count,
                    source_effectively_blank,
                },
                outside_tone,
                mode_masks,
            );
        if !measure_text_fidelity {
            return (recommendation, faint_strokes, chroma_mask);
        }
        let recommendation = veto_contradictory_mixed_ownership(
            recommendation,
            options.output_mode == OutputMode::Auto,
            &protected_text_blocks,
            independent_picture_evidence,
        );
        let edge_ratio = native_source
            .and_then(|source| {
                crate::mode_select::native_stencil_edge_ratio(source, &recommendation)
            })
            .or(text_soft_edge_ratio);
        let recommendation = protect_bilevel_text_fidelity(
            recommendation,
            calibration,
            options.source_dpi(),
            options.source_glyphs_are_bilevel(),
            median_line_height,
            edge_ratio,
        );
        (recommendation, faint_strokes, chroma_mask)
    });
    let (recommendation, faint_strokes, chroma_mask) = match recommendation {
        Some((recommendation, strokes, chroma)) => (Some(recommendation), Some(strokes), chroma),
        None => (None, None, None),
    };
    LeafEvidence {
        continuous_tone_mask,
        spatial_tone_mask,
        text_mask,
        text_vicinity_mask,
        content_picture_mask,
        picture_mask,
        tonal_protection_mask,
        tone_semantic_preservation_alpha,
        semantic_preservation_alpha,
        text_line_count,
        median_line_height,
        source_effectively_blank,
        recommendation,
        faint_strokes,
        chroma_mask,
    }
}

struct ContentTextEvidenceInput<'a, 'p> {
    half: PageHalf,
    physical_fold_x: Option<usize>,
    rotated: &'a GrayImage,
    layout_normalized: &'a GrayImage,
    layout_wolf: &'a OnceCell<BinaryImage>,
    picture_mask: Option<&'a BinaryImage>,
    trusted_mrc_tone_mask: Option<&'a BinaryImage>,
    acquisition_edge_mask: Option<&'a BinaryImage>,
    render_policy: PageRenderPolicy<'p>,
    prepare_quality_raster: bool,
    options: &'a CleanupOptions,
    effective_dpi: f64,
    calibration: PageCalibration,
}

struct ContentTextEvidenceOutput {
    text_line_count: usize,
    median_line_height: usize,
    protected_text_blocks: Vec<ContentBlockEvidence>,
    text_mask: Option<Arc<BinaryImage>>,
    text_vicinity_mask: Option<Arc<BinaryImage>>,
    trusted_mrc_owned_tone_mask: Option<Arc<BinaryImage>>,
}

fn prepare_content_text_evidence(
    input: ContentTextEvidenceInput<'_, '_>,
) -> ContentTextEvidenceOutput {
    let ContentTextEvidenceInput {
        half,
        physical_fold_x,
        rotated,
        layout_normalized,
        layout_wolf,
        picture_mask,
        trusted_mrc_tone_mask,
        acquisition_edge_mask,
        render_policy,
        prepare_quality_raster,
        options,
        effective_dpi,
        calibration,
    } = input;
    // MatchedCanvas can retain the whole sheet for placement. The automatic
    // crop still needs its text evidence during illumination normalization.
    let automatic_sheet =
        options.original_paper.is_some() && options.automatic_content_boxes.full.is_some();
    let should_analyze_content = render_policy.analyze_layout
        && (render_policy.recommend_output_mode
            || (prepare_quality_raster
                && (options.crop_content || automatic_sheet)
                && options.normalize_illumination)
            || matches!(
                options.output_mode,
                OutputMode::Grayscale | OutputMode::Mixed
            ));
    let content_evidence = should_analyze_content.then(|| {
        analyze_content_evidence_calibrated_with_wolf(
            layout_normalized,
            picture_mask,
            calibration,
            Some(resolve_wolf_25(layout_wolf, layout_normalized)),
        )
    });
    let (text_line_count, median_line_height, protected_text_blocks, text_mask, text_vicinity_mask) =
        content_evidence.map_or((0, 0, Vec::new(), None, None), |evidence| {
            (
                evidence.text_line_count,
                evidence.median_line_height,
                evidence.protected_blocks,
                Some(Arc::new(evidence.text_mask)),
                Some(Arc::new(evidence.text_vicinity_mask)),
            )
        });
    let mut trusted_mrc_owned_tone_mask = None;
    if let Some(trusted_tone) = trusted_mrc_tone_mask {
        let carved = carve_trusted_mrc_tone_owner_for_leaf(
            rotated,
            trusted_tone.clone(),
            text_vicinity_mask.as_deref(),
            effective_dpi,
            calibration,
            Some(LeafFoldContext {
                half,
                physical_fold_x,
                acquisition_edge_mask,
            }),
        );
        if carved.count_black() > 0 {
            trusted_mrc_owned_tone_mask = Some(Arc::new(carved));
        }
    }

    ContentTextEvidenceOutput {
        text_line_count,
        median_line_height,
        protected_text_blocks,
        text_mask,
        text_vicinity_mask,
        trusted_mrc_owned_tone_mask,
    }
}

struct FinalPictureOwnershipInput<'a> {
    half: PageHalf,
    physical_fold_x: Option<usize>,
    rotated: &'a GrayImage,
    rotated_wolf: &'a OnceCell<BinaryImage>,
    /// The detector's owner, already through the artifact qualifier.
    automatic_picture_mask: Option<&'a BinaryImage>,
    trusted_mrc_owned_tone_mask: Option<&'a BinaryImage>,
    text_mask: Option<&'a BinaryImage>,
    text_vicinity_mask: Option<&'a BinaryImage>,
    permissive_tone_mask: Option<&'a BinaryImage>,
    picture_mask: Option<Arc<BinaryImage>>,
    bed: &'a OnceCell<BinaryImage>,
    acquisition_edge_mask: Option<&'a BinaryImage>,
    options: &'a CleanupOptions,
    effective_dpi: f64,
    calibration: PageCalibration,
    content_evidence_complete: bool,
}

struct FinalPictureOwnershipOutput {
    picture_mask: Option<Arc<BinaryImage>>,
    content_picture_mask: Option<Arc<BinaryImage>>,
}

fn finalize_picture_ownership(
    input: FinalPictureOwnershipInput<'_>,
) -> FinalPictureOwnershipOutput {
    let FinalPictureOwnershipInput {
        half,
        physical_fold_x,
        rotated,
        rotated_wolf,
        automatic_picture_mask,
        trusted_mrc_owned_tone_mask,
        text_mask,
        text_vicinity_mask,
        permissive_tone_mask,
        mut picture_mask,
        bed,
        acquisition_edge_mask,
        options,
        effective_dpi,
        calibration,
        content_evidence_complete,
    } = input;
    // Rectangular photo ownership is inferred only from automatic,
    // corroborated evidence. Explicit painter/eraser zones stay outside
    // the inference and are applied once, last, so an operator override
    // cannot be enlarged and a final eraser cannot be silently undone.
    let automatic_picture_owner = {
        // Text geometry is now complete. Reconsider only flattened ownership;
        // producer-authored MRC tone keeps its independent qualification.
        let mut owner = automatic_picture_mask.map_or_else(
            || BinaryImage::new(rotated.width(), rotated.height()),
            |candidate| {
                qualify_picture_owner_for_leaf(
                    rotated,
                    candidate,
                    text_mask
                        .zip(text_vicinity_mask)
                        .zip(permissive_tone_mask)
                        .map(|((text, vicinity), tone)| (text, vicinity, tone)),
                    (candidate.count_black() > 0).then(|| resolve_wolf_25(rotated_wolf, rotated)),
                    Some(LeafFoldContext {
                        half,
                        physical_fold_x,
                        acquisition_edge_mask,
                    }),
                )
            },
        );
        if let Some(trusted) = trusted_mrc_owned_tone_mask {
            owner = owner.or(trusted);
        }
        // An empty verdict must replace the earlier candidate, not leave it alive.
        (automatic_picture_mask.is_some() || owner.count_black() > 0).then(|| Arc::new(owner))
    };
    if let Some(automatic) = automatic_picture_owner.as_deref() {
        let empty_text = (text_mask.is_none() || text_vicinity_mask.is_none())
            .then(|| BinaryImage::new(rotated.width(), rotated.height()));
        let rectangular = rectangularize_corroborated_photos(
            rotated,
            automatic,
            text_mask.unwrap_or_else(|| {
                empty_text
                    .as_ref()
                    .expect("fallback text mask exists when text_mask is None")
            }),
            text_vicinity_mask.unwrap_or_else(|| {
                empty_text
                    .as_ref()
                    .expect("fallback text vicinity mask exists when text_vicinity_mask is None")
            }),
            effective_dpi,
        );
        let mut final_owner = rectangular;
        if !options.manual_zones.picture.is_empty() || !options.manual_zones.fill.is_empty() {
            apply_manual_zones(&mut final_owner, options);
        }
        // This final manual-zone result is the one semantic owner. Every
        // mode, label, normalization, and composition view below derives
        // from it; rectangularization declining to grow the component
        // cannot revoke source preservation inside the vetted pixels.
        picture_mask = Some(Arc::new(final_owner));
    }
    // Crop evidence grows from the final owner only; the owner is not final
    // until the manual zones above have been applied.
    let content_picture_mask = if options.crop_content && !content_evidence_complete {
        picture_mask.as_deref().map(|mask| {
            let bed = resolve_bed_mask(bed, rotated, calibration, acquisition_edge_mask);
            Arc::new(extend_picture_mask_for_content(
                rotated,
                mask,
                bed,
                calibration,
            ))
        })
    } else {
        None
    };

    FinalPictureOwnershipOutput {
        picture_mask,
        content_picture_mask,
    }
}

struct TonalEvidenceInput<'a> {
    half: PageHalf,
    physical_fold_x: Option<usize>,
    rotated: &'a GrayImage,
    layout_normalized: &'a GrayImage,
    rotated_wolf: &'a OnceCell<BinaryImage>,
    layout_wolf: &'a OnceCell<BinaryImage>,
    text_vicinity_mask: Option<&'a BinaryImage>,
    bed: &'a OnceCell<BinaryImage>,
    acquisition_edge_mask: Option<&'a BinaryImage>,
    permissive_tone_mask: Option<BinaryImage>,
    picture_mask: Option<Arc<BinaryImage>>,
    automatic_picture_mask: Option<&'a BinaryImage>,
    trusted_mrc_owned_tone_mask: Option<Arc<BinaryImage>>,
    continuous_tone_mask: Option<Arc<BinaryImage>>,
    options: &'a CleanupOptions,
    calibration: PageCalibration,
    text_line_count: usize,
    blank_scan_candidate: bool,
    content_evidence_complete: bool,
    content_picture_mask: Option<Arc<BinaryImage>>,
    compute_picture_mask: bool,
    compute_soft_edge_ratio: bool,
}

struct TonalEvidenceOutput {
    outside_tone: OutsideTonalEvidence,
    continuous_tone_mask: Option<Arc<BinaryImage>>,
    spatial_tone_mask: Option<Arc<BinaryImage>>,
    picture_tone_evidence: bool,
    independent_picture_evidence: bool,
    tonal_protection_mask: Option<Arc<BinaryImage>>,
    tone_semantic_preservation_alpha: Option<Arc<GrayImage>>,
    semantic_preservation_alpha: Option<Arc<GrayImage>>,
    source_effectively_blank: bool,
    text_soft_edge_ratio: Option<f64>,
    picture_mask: Option<Arc<BinaryImage>>,
    content_picture_mask: Option<Arc<BinaryImage>>,
}

struct TonalCandidateInput<'a> {
    half: PageHalf,
    physical_fold_x: Option<usize>,
    rotated: &'a GrayImage,
    layout_normalized: &'a GrayImage,
    rotated_wolf: &'a OnceCell<BinaryImage>,
    layout_wolf: &'a OnceCell<BinaryImage>,
    text_vicinity_mask: Option<&'a BinaryImage>,
    bed: &'a OnceCell<BinaryImage>,
    acquisition_edge_mask: Option<&'a BinaryImage>,
    options: &'a CleanupOptions,
    calibration: PageCalibration,
    content_evidence_complete: bool,
    content_picture_mask: Option<Arc<BinaryImage>>,
    compute_picture_mask: bool,
}

struct TonalCandidateOutput {
    outside_tone: OutsideTonalEvidence,
    flat_graphic_preservation_alpha: Option<Arc<GrayImage>>,
    destructive_tone_mask: Option<Arc<BinaryImage>>,
    spatial_tone_mask: Option<Arc<BinaryImage>>,
    content_picture_mask: Option<Arc<BinaryImage>>,
}

fn prepare_tonal_candidates(input: TonalCandidateInput<'_>) -> TonalCandidateOutput {
    let TonalCandidateInput {
        half,
        physical_fold_x,
        rotated,
        layout_normalized,
        rotated_wolf,
        layout_wolf,
        text_vicinity_mask,
        bed,
        acquisition_edge_mask,
        options,
        calibration,
        content_evidence_complete,
        mut content_picture_mask,
        compute_picture_mask,
    } = input;
    if !compute_picture_mask && (!options.crop_content || content_evidence_complete) {
        return TonalCandidateOutput {
            outside_tone: OutsideTonalEvidence::default(),
            flat_graphic_preservation_alpha: None,
            destructive_tone_mask: None,
            spatial_tone_mask: None,
            content_picture_mask,
        };
    }
    let (outside_tone, tonal_seed_mask) = text_vicinity_mask
        .map(|mask| {
            outside_tonal_evidence_with_mask_excluding_and_wolf(
                layout_normalized,
                mask,
                // Discount an internal fold when a hand-set divider moved.
                // At a natural cut this can promote text to the largest
                // tonal patch and exclude it from the deskew measurement.
                acquisition_edge_mask
                    .filter(|_| half == PageHalf::Full || physical_fold_x.is_some()),
                Some(resolve_wolf_25(layout_wolf, layout_normalized)),
            )
        })
        .unwrap_or_else(|| {
            (
                OutsideTonalEvidence::default(),
                BinaryImage::new(rotated.width(), rotated.height()),
            )
        });
    // Flat, sharply bounded diagram fills are semantic tone even when
    // the halftone classifier rejects their low-spread line-art texture.
    // Keep this narrow graphic geometry as a representation channel; it
    // is not the broad tonal-protection field used by normalization.
    let flat_graphic_preservation_alpha = compute_picture_mask
        .then(|| flat_graphic_tone_preservation_alpha(layout_normalized).map(Arc::new))
        .flatten();
    let flat_graphic_picture_mask = flat_graphic_preservation_alpha
        .as_deref()
        .and_then(|alpha| {
            let mask = BinaryImage::from_fn_parallel(alpha.width(), alpha.height(), |x, y| {
                alpha.get(x, y) >= 128
            });
            (mask.count_black() > 0).then(|| Arc::new(mask))
        });
    // Any tone strong and coherent enough to veto destructive B&W must
    // also own pixels in a Mixed result. Previously the mode selector
    // could choose Mixed while the renderer kept an empty picture mask,
    // silently publishing a bilevel page and destroying the very map fill
    // or shaded region that caused the veto.
    let destructive_tone_mask = outside_tone.vetoes_destructive_mode().then(|| {
        let bed = resolve_bed_mask(bed, rotated, calibration, acquisition_edge_mask);
        Arc::new(extend_picture_mask_for_content(
            layout_normalized,
            &tonal_seed_mask,
            bed,
            calibration,
        ))
    });
    let structural_tone_mask = outside_tone
        .coherent()
        .then(|| destructive_tone_mask.as_ref().map(Arc::clone))
        .flatten();
    // A flat graphic is a separate representation channel, but its mask
    // still crosses the sole owner qualification gate before it can enter
    // a render partition. Raw outside-text tone is deliberately not
    // promoted here: without vetted geometry it must not become a Mixed
    // stencil owner or a second source of the UI's picture label.
    let acq_dilated = acquisition_edge_mask
        .filter(|mask| mask.count_black() > 0)
        .map(|mask| dilate(mask, 1, 1));
    let spatial_tone_mask = flat_graphic_picture_mask.as_deref().and_then(|candidate| {
        let mut qualified = qualify_picture_owner_for_leaf(
            rotated,
            candidate,
            None,
            (candidate.count_black() > 0).then(|| resolve_wolf_25(rotated_wolf, rotated)),
            Some(LeafFoldContext {
                half,
                physical_fold_x,
                acquisition_edge_mask,
            }),
        );
        if let Some(acq) = acq_dilated.as_ref() {
            qualified = drop_acquisition_owned_components(&qualified, rotated, acq, false);
        }
        (qualified.count_black() > 0).then(|| Arc::new(qualified))
    });
    if options.crop_content && !content_evidence_complete {
        // The crop planner needs the same vetted map/illustration geometry
        // as the tone-preservation path. Picture detection can be empty on
        // flat-shaded line art; without this union, cleanup preserves the
        // tones but trims the outer frame or labels that establish their
        // true page extent.
        //
        // "Coherent tone" alone is not that geometry. It is also what a
        // rail, a binding fold, and a soft edge shadow look like to the
        // tile detector, and the crop box is shipped page geometry, so the
        // union carries only tone that clears the same artifact gate every
        // other automatic owner crosses. A flat-shaded plate is a dense,
        // page-interior component and clears it unchanged.
        let qualified_tone_mask = structural_tone_mask.as_deref().and_then(|tone| {
            let mut qualified = qualify_picture_owner_for_leaf(
                rotated,
                tone,
                None,
                (tone.count_black() > 0).then(|| resolve_wolf_25(rotated_wolf, rotated)),
                Some(LeafFoldContext {
                    half,
                    physical_fold_x,
                    acquisition_edge_mask,
                }),
            );
            if let Some(acq) = acq_dilated.as_ref() {
                qualified = drop_acquisition_owned_components(&qualified, rotated, acq, true);
            }
            (qualified.count_black() > 0).then(|| Arc::new(qualified))
        });
        content_picture_mask =
            union_optional_masks(content_picture_mask.as_ref(), qualified_tone_mask.as_ref());
    }
    TonalCandidateOutput {
        outside_tone,
        flat_graphic_preservation_alpha,
        destructive_tone_mask,
        spatial_tone_mask,
        content_picture_mask,
    }
}

fn prepare_tonal_evidence(input: TonalEvidenceInput<'_>) -> TonalEvidenceOutput {
    let TonalEvidenceInput {
        half,
        physical_fold_x,
        rotated,
        layout_normalized,
        rotated_wolf,
        layout_wolf,
        text_vicinity_mask,
        bed,
        acquisition_edge_mask,
        permissive_tone_mask,
        picture_mask,
        automatic_picture_mask,
        trusted_mrc_owned_tone_mask,
        continuous_tone_mask,
        options,
        calibration,
        text_line_count,
        blank_scan_candidate,
        content_evidence_complete,
        content_picture_mask,
        compute_picture_mask,
        compute_soft_edge_ratio,
    } = input;
    let TonalCandidateOutput {
        outside_tone,
        flat_graphic_preservation_alpha,
        destructive_tone_mask,
        spatial_tone_mask,
        content_picture_mask,
    } = prepare_tonal_candidates(TonalCandidateInput {
        half,
        physical_fold_x,
        rotated,
        layout_normalized,
        rotated_wolf,
        layout_wolf,
        text_vicinity_mask,
        bed,
        acquisition_edge_mask,
        options,
        calibration,
        content_evidence_complete,
        content_picture_mask,
        compute_picture_mask,
    });
    let continuous_tone_mask =
        continuous_tone_mask.and_then(|mask| (mask.count_black() > 0).then_some(mask));
    let picture_tone_evidence = automatic_picture_mask.is_some_and(|mask| mask.count_black() > 0)
        || trusted_mrc_owned_tone_mask
            .as_deref()
            .is_some_and(|mask| mask.count_black() > 0)
        || spatial_tone_mask
            .as_deref()
            .is_some_and(|mask| mask.count_black() > 0)
        || !options.manual_zones.picture.is_empty();
    let independent_picture_evidence = trusted_mrc_owned_tone_mask
        .as_deref()
        .is_some_and(|mask| mask.count_black() > 0)
        || spatial_tone_mask
            .as_deref()
            .is_some_and(|mask| mask.count_black() > 0)
        || !options.manual_zones.picture.is_empty()
        || qualifies_independent_outside_tone(outside_tone);
    // These masks are protection/normalization evidence, not picture
    // ownership. The semantic owner remains `picture_mask`; keeping the
    // channels separate prevents show-through and fold tone from being
    // republished as a photograph.
    let ordinary_tonal_protection_mask = union_optional_masks(
        destructive_tone_mask.as_ref(),
        continuous_tone_mask.as_ref(),
    );
    // The trusted fallback has already passed the component-level text
    // veto and the real text-vicinity carve above. Keep those surviving
    // pixels as an exact tone owner during the final Mixed partition;
    // applying the broader text-vicinity carve a second time otherwise
    // collapses the recovered photograph back to the same sparse
    // halftone islands that A7 is intended to replace.
    let trusted_tonal_protection_mask = union_optional_masks(
        ordinary_tonal_protection_mask.as_ref(),
        trusted_mrc_owned_tone_mask.as_ref(),
    );
    // The final picture owner is the authoritative illumination exclusion
    // too. Keep broader tone evidence as a separate fallback, but always
    // derive this protection view from the same owner that mode selection
    // and composition receive.
    let tonal_protection_mask = union_optional_masks(
        trusted_tonal_protection_mask.as_ref(),
        picture_mask.as_ref(),
    );
    // A textless illustration may legitimately use smooth tone across its
    // full vetted enclosure. On document-like pages, isolate semantic tone
    // from paper on the raw-source scale: deriving this alpha from the
    // already-whitened layout raster erased the very middle-gray map fills
    // it was meant to protect. The endpoint remains illumination-corrected,
    // so this alpha does not restore the page's scanner/paper shade.
    let tone_semantic_preservation_alpha = if text_line_count == 0 {
        tonal_protection_mask
            .as_deref()
            .and_then(semantic_tone_preservation_alpha)
    } else {
        refine_tone_preservation_alpha(rotated, rotated, None, tonal_protection_mask.as_deref())
    }
    .map(Arc::new);
    // Text remains on the monotonic paper-normalization path and is
    // darkened by the dedicated text-tone curve after geometry. A
    // detector-resolution binary text alpha changed antialiased stroke
    // coverage when resampled to the quality raster and made exact glyph
    // geometry depend on source DPI. Semantic ownership is therefore for
    // real tone only; text retention is verified separately against exact
    // synthetic ink coverage.
    let semantic_preservation_alpha = union_optional_gray_fields(
        tone_semantic_preservation_alpha.as_ref(),
        flat_graphic_preservation_alpha.as_ref(),
    );
    let source_effectively_blank = blank_scan_candidate;
    let text_soft_edge_ratio = compute_soft_edge_ratio
        .then(|| {
            text_vicinity_mask
                .zip(permissive_tone_mask)
                .and_then(|(mask, tone)| {
                    // Permissive tonal evidence serves strictly as an EXCLUSION for
                    // glyph-topology measurement: a spread gutter shadow rightly
                    // earns no output zone from the halftone classifier, yet its
                    // soft tone must not read as antialiased glyph edges and veto
                    // a crisp bilevel page.
                    let exclusion = match picture_mask.as_deref() {
                        Some(zones) => zones.or(&tone),
                        None => tone,
                    };
                    text_soft_edge_to_ink_ratio(rotated, mask, Some(&exclusion))
                })
        })
        .flatten();

    TonalEvidenceOutput {
        outside_tone,
        continuous_tone_mask,
        spatial_tone_mask,
        picture_tone_evidence,
        independent_picture_evidence,
        tonal_protection_mask,
        tone_semantic_preservation_alpha,
        semantic_preservation_alpha,
        source_effectively_blank,
        text_soft_edge_ratio,
        picture_mask,
        content_picture_mask,
    }
}

struct ModePreservationInput<'a, 'p> {
    rotated: &'a GrayImage,
    layout_normalized: &'a GrayImage,
    analysis_rgb: Option<&'a RgbImage>,
    leaf: &'a mut LeafEvidence,
    calibration: PageCalibration,
    options: &'a CleanupOptions,
    render_policy: PageRenderPolicy<'p>,
    /// The page's joined recommendation, returned with this leaf's
    /// representation choices folded in.
    output_mode_recommendation: Option<OutputModeRecommendation>,
    resolved_output_mode: ResolvedOutputMode,
}

struct ModePreservationOutput {
    faint_stroke_masks: [Option<Arc<BinaryImage>>; 2],
    light_writing: Option<Arc<BinaryImage>>,
    output_mode_recommendation: Option<OutputModeRecommendation>,
    chroma_picture_mask: Option<Arc<BinaryImage>>,
    significant_picture: bool,
    output_picture_mask: Option<Arc<BinaryImage>>,
    photographic_picture_mask: Option<Arc<BinaryImage>>,
    coherent_photo_mask: Option<Arc<BinaryImage>>,
    photo_preservation_alpha: Option<Arc<GrayImage>>,
    tone_preservation_alpha: Option<Arc<GrayImage>>,
    preserve_confirmed_photo_tones: bool,
    use_soft_alpha_foreground: bool,
    tonal_semantic_alpha: Option<Arc<GrayImage>>,
}

/// The preservation half of mode resolution for one leaf, under the page's
/// resolved mode.
fn resolve_mode_and_preservation(input: ModePreservationInput<'_, '_>) -> ModePreservationOutput {
    let ModePreservationInput {
        rotated,
        layout_normalized,
        analysis_rgb,
        leaf,
        calibration,
        options,
        render_policy,
        mut output_mode_recommendation,
        resolved_output_mode,
    } = input;
    let picture_mask = leaf.picture_mask.clone();
    let (text_line_count, source_effectively_blank) =
        (leaf.text_line_count, leaf.source_effectively_blank);
    // Maps and dense line art often satisfy the generous picture detector
    // over almost the whole page. Restoring that full rectangle also
    // restores its gray paper. Use pixel-refined preservation when the
    // page-global evidence says "large, bimodal, low-midtone line art";
    // genuine continuous photographs keep their full mask so highlights
    // and smooth gradients cannot become contrast stencils.
    let picture_ownership_diagnostics = leaf
        .recommendation
        .map(|recommendation| recommendation.diagnostics);
    let [preserved, rejected] = leaf.faint_strokes.take().unwrap_or_else(|| {
        if render_policy.analyze_layout
            && resolved_output_mode == ResolvedOutputMode::Bw
            && !source_effectively_blank
        {
            let [preserved, _] = crate::mode_select::faint_stroke_masks(
                layout_normalized,
                crate::mode_select::luminance_evidence(layout_normalized),
            );
            [preserved, None]
        } else {
            [None, None]
        }
    });
    let light_writing = ((options.crop_content
        || resolved_output_mode == ResolvedOutputMode::Grayscale)
        && render_policy.analyze_layout
        && !source_effectively_blank)
        .then(|| crate::faint_core::light_writing(layout_normalized))
        .flatten()
        .map(Arc::new);
    let bw = resolved_output_mode == ResolvedOutputMode::Bw;
    let faint_stroke_masks = [
        preserved.filter(|_| bw),
        rejected.filter(|_| bw && options.output_mode == OutputMode::Auto),
    ]
    .map(|mask| mask.map(Arc::new));
    // Mixed owns the chroma the recommendation measured. Only a page that
    // skipped layout analysis, and so has no recommendation, measures it here.
    let chroma_picture_mask = (resolved_output_mode == ResolvedOutputMode::Mixed)
        .then(|| {
            leaf.chroma_mask
                .take()
                .or_else(|| independent_chroma_mask(rotated, analysis_rgb, text_line_count))
        })
        .flatten()
        .filter(|mask| mask.count_black() > 0)
        .map(Arc::new);
    let significant_picture =
        picture_ownership_diagnostics.is_some_and(|diagnostics| diagnostics.significant_picture);
    let refine_picture_ownership = picture_ownership_diagnostics
        .is_some_and(|diagnostics| should_refine_line_art_picture_ownership(&diagnostics));
    // Stencil legality is a property of the newly encoded foreground, not
    // of the semantic reason that selected Mixed. Spatial-tone pages can
    // have no detector-owned picture at all, so restricting this check to
    // photo-dominant Mixed output lets undersampled glyphs and map lines
    // bypass the same source-sampling boundary enforced for B&W.
    let mixed_foreground_fidelity_veto = resolved_output_mode == ResolvedOutputMode::Mixed
        && picture_ownership_diagnostics.is_some_and(|diagnostics| {
            !should_refine_line_art_picture_ownership(&diagnostics)
                && should_veto_bilevel_fidelity(
                    calibration,
                    leaf.median_line_height,
                    &diagnostics,
                    options.source_glyphs_are_bilevel(),
                )
        });
    let computed_soft_alpha_foreground = resolved_output_mode == ResolvedOutputMode::Mixed
        && text_line_count > 0
        && picture_ownership_diagnostics.is_some_and(|diagnostics| {
            mixed_foreground_fidelity_veto
                || diagnostics.bilevel_fidelity_veto
                || (options.output_mode == OutputMode::Auto
                    && (diagnostics.significant_color
                        || (diagnostics.significant_picture && !refine_picture_ownership)))
        });
    // A locked Auto decision describes the ink, independent of whether this
    // render returns a composite or separable PDF planes. Discarding it here
    // made the saved text jagged on pages that had a smooth preview.
    let use_soft_alpha_foreground = resolved_output_mode == ResolvedOutputMode::Mixed
        && options
            .prefer_soft_alpha_foreground
            .unwrap_or(computed_soft_alpha_foreground);
    if let Some(recommendation) = output_mode_recommendation.as_mut() {
        recommendation.prefer_soft_alpha_foreground |= use_soft_alpha_foreground;
        recommendation.diagnostics.bilevel_fidelity_veto |= mixed_foreground_fidelity_veto;
    }
    let protect_tonal_text_vicinity = significant_picture && !refine_picture_ownership;
    // Exact preservation is a direct view of the sole vetted owner. Size
    // heuristics and line-art diagnostics may choose representation
    // details, but cannot revoke ownership once this mask is nonempty.
    let preserve_confirmed_photo_tones =
        confirmed_photo_preservation_policy(picture_mask.as_deref());
    let has_manual_zones =
        !options.manual_zones.picture.is_empty() || !options.manual_zones.fill.is_empty();
    let apply_zones_to_mask = |mask: Option<Arc<BinaryImage>>| -> Option<Arc<BinaryImage>> {
        if !has_manual_zones {
            return mask;
        }
        mask.map(|mask| {
            let mut owned = (*mask).clone();
            apply_manual_zones(&mut owned, options);
            Arc::new(owned)
        })
    };
    let mut output_picture_mask = if resolved_output_mode == ResolvedOutputMode::Mixed {
        // Only the vetted owner may enter the Mixed partition. The
        // continuous-tone mask remains corroborating/protection evidence;
        // OR-ing it here recreated the non-monotonic ownership bug after
        // mode selection and let paper/show-through become "Text+pics".
        apply_zones_to_mask(union_optional_masks(
            picture_mask.as_ref(),
            chroma_picture_mask.as_ref(),
        ))
    } else {
        picture_mask.clone()
    };
    // Explicit user zones run after automatic picture and independent chroma
    // ownership are merged, so Eraser1/Painter2/Eraser3/fill precedence holds
    // for chromatic marks as well as texture-detected pictures.
    let chroma_picture_mask = if has_manual_zones {
        chroma_picture_mask
            .and_then(|chroma| output_picture_mask.as_ref().map(|owner| chroma.and(owner)))
            .filter(|mask| mask.count_black() > 0)
            .map(Arc::new)
    } else {
        chroma_picture_mask
    };
    // Layer ownership and illumination ownership are deliberately
    // different. A coherent line-art/map field must stay out of the
    // bilevel foreground, but treating that entire field as a photograph
    // also restores its gray paper after normalization. A page with direct
    // significant-picture evidence extends that photographic treatment to
    // the coherent tone mask so detector fragments cannot create seams
    // through a real photo. Without that evidence, only detector-owned
    // pictures and independent chroma bypass the paper model.
    let mut photographic_picture_mask =
        if resolved_output_mode == ResolvedOutputMode::Mixed && significant_picture {
            output_picture_mask.clone()
        } else if resolved_output_mode == ResolvedOutputMode::Mixed {
            apply_zones_to_mask(union_optional_masks(
                picture_mask.as_ref(),
                chroma_picture_mask.as_ref(),
            ))
        } else {
            picture_mask.clone()
        };
    // A confirmed owner gets an exact, immutable source-preservation
    // alpha. Line-art refinement is still useful for the rest of a map or
    // diagram, but it is computed on geometry outside that owner so its
    // paper-model estimate cannot whiten an approved photo lobe.
    let detected_photo_preservation_alpha = picture_and_line_art_preservation_alpha(
        layout_normalized,
        rotated,
        leaf.tonal_protection_mask.as_deref(),
        photographic_picture_mask.as_deref(),
        refine_picture_ownership,
    );
    // On a genuine photograph the semantic tone detector can complete
    // smooth highlights that the texture-based picture mask omits. That
    // evidence must select the source-preservation branch, not merely the
    // semantic contrast curve; otherwise the two branches meet as a hard
    // horizontal seam through the image. Line-art pages keep semantic and
    // photo alphas separate so gray paper is still driven to white.
    let expanded_photo_preservation_alpha = if significant_picture && !refine_picture_ownership {
        union_optional_gray_fields(
            detected_photo_preservation_alpha.as_ref(),
            leaf.tone_semantic_preservation_alpha.as_ref(),
        )
    } else {
        detected_photo_preservation_alpha
    };
    let coherent_photo_mask = picture_mask
        .as_ref()
        .filter(|owner| owner.count_black() > 0 && !refine_picture_ownership)
        .map(Arc::clone)
        .or_else(|| {
            (matches!(
                resolved_output_mode,
                ResolvedOutputMode::Mixed | ResolvedOutputMode::Grayscale
            ) && significant_picture
                && !refine_picture_ownership)
                .then(|| {
                    expanded_photo_preservation_alpha
                        .as_deref()
                        .and_then(|alpha| coherent_photo_field(alpha, rotated))
                })
                .flatten()
        });
    let coherent_photo_mask = apply_zones_to_mask(coherent_photo_mask);
    let photo_preservation_alpha = if let Some(field) = coherent_photo_mask.as_ref() {
        // The high-confidence continuous field is the representation
        // boundary. Detector fragments attached to a scanner shadow or a
        // page rule remain outside it, so they can be whitened as paper;
        // the whole photographic enclosure stays on one source-preserved
        // low-DPI layer.
        if resolved_output_mode == ResolvedOutputMode::Mixed {
            let field_and_chroma = apply_zones_to_mask(union_optional_masks(
                Some(field),
                chroma_picture_mask.as_ref(),
            ));
            // A coherent-field replacement must not discard the exact
            // classifier zone that selected the layered owner. Keep the
            // zone in the normalization/photo owner as well as carrying
            // it separately into the final Mixed partition.
            output_picture_mask = field_and_chroma;
            photographic_picture_mask = output_picture_mask.clone();
        } else {
            photographic_picture_mask = Some(Arc::clone(field));
        }
        photo_tone_preservation_alpha(field).map(Arc::new)
    } else {
        expanded_photo_preservation_alpha
    };
    let tonal_semantic_alpha = (!protect_tonal_text_vicinity)
        .then(|| leaf.semantic_preservation_alpha.clone())
        .flatten();
    let tone_preservation_alpha = union_optional_gray_fields(
        tonal_semantic_alpha.as_ref(),
        photo_preservation_alpha.as_ref(),
    );

    ModePreservationOutput {
        faint_stroke_masks,
        light_writing,
        output_mode_recommendation,
        chroma_picture_mask,
        significant_picture,
        output_picture_mask,
        photographic_picture_mask,
        coherent_photo_mask,
        photo_preservation_alpha,
        tone_preservation_alpha,
        preserve_confirmed_photo_tones,
        use_soft_alpha_foreground,
        tonal_semantic_alpha,
    }
}

/// Borrows a plane its domain covers, otherwise crops the domain out of it.
fn domain_plane<'a, P: Clone>(
    plane: &'a P,
    crop: Option<Rect>,
    cut: fn(&P, Rect) -> P,
) -> Cow<'a, P> {
    crop.map_or(Cow::Borrowed(plane), |domain| {
        Cow::Owned(cut(plane, domain))
    })
}

// Only veto removal. A quiet strip says nothing about whether it is printed.
fn printed_edges(image: &GrayImage, domains: &[Rect], dpi: f64) -> Option<Arc<BinaryImage>> {
    let mm = |n: f64| (n * dpi / 25.4).round().max(1.) as usize;
    let depth = mm(17.).min(image.height() / 3);
    let mut mask = None;
    for domain in domains {
        let (l, r) = (domain.x as usize, domain.right() as usize);
        if l >= r || depth <= 2 * mm(1.5) {
            continue;
        }
        for bottom in [false, true] {
            let y = |d: usize| if bottom { image.height() - 1 - d } else { d };
            let row = |d| &image.row(y(d))[l..r];
            let median = |d| {
                let mut samples: Vec<_> = row(d).iter().copied().step_by(5).collect();
                let mid = samples.len() / 2;
                *samples.select_nth_unstable(mid).1
            };
            let base = median(0);
            if median(depth).saturating_sub(base) < 20 {
                continue;
            }
            let end = (1..depth)
                .find(|&d| median(d).abs_diff(base) >= 20)
                .unwrap_or(depth);
            // Stay clear of the uneven transition to paper. Require aligned
            // strokes so independent scratches cannot vote together. Even one
            // row of backing after a stroke distinguishes it from a ramp
            // that continues into the paper.
            let span = mm(0.6);
            let inset = mm(1.5);
            let printed = (inset..end.saturating_sub(inset + span)).any(|d| {
                let (mut runs, mut width) = (0, 0);
                for (x, &v) in row(d).iter().enumerate() {
                    let aligned = (0..span).all(|i| {
                        let w = row(d + i)[x];
                        w.abs_diff(base) > 45 && (w > base) == (v > base)
                    }) && (d + span..end).any(|i| row(i)[x].abs_diff(base) <= 45);
                    width = if aligned { width + 1 } else { 0 };
                    runs += usize::from(width == mm(0.25));
                }
                runs >= 3
            });
            if printed {
                let band =
                    mask.get_or_insert_with(|| BinaryImage::new(image.width(), image.height()));
                for d in 0..end {
                    band.set_row_range(y(d), l, r - 1);
                }
            }
        }
    }
    mask.map(Arc::new)
}

/// A box is relative to its leaf, whose cut can move after the box was drawn.
pub(super) fn manual_protection_rect(
    options: &CleanupOptions,
    half: PageHalf,
    region: Rect,
    width: usize,
    height: usize,
) -> Option<Rect> {
    let manual = options.resolved_manual_content_for(half, width, height)?;
    let x = manual.x.clamp(0., region.width);
    let y = manual.y.clamp(0., region.height);
    Some(Rect::new(
        region.x + x,
        region.y + y,
        manual.right().min(region.width) - x,
        manual.bottom().min(region.height) - y,
    ))
}

/// Operator protection on the analysis grid: manual picture authority and
/// each leaf's manual content box.
fn manual_protected_mask(
    options: &CleanupOptions,
    leaf_regions: &[(Rect, PageHalf)],
    size: (usize, usize),
    (scale_x, scale_y): (f64, f64),
    (full_width, full_height): (usize, usize),
) -> Option<BinaryImage> {
    let mut protected = manual_picture_crop_authority(options, size.0, size.1);
    for &(region, half) in leaf_regions {
        if let Some(manual) = manual_protection_rect(options, half, region, full_width, full_height)
        {
            let mask = protected.get_or_insert_with(|| BinaryImage::new(size.0, size.1));
            let left = (manual.x * scale_x).floor() as usize;
            let top = (manual.y * scale_y).floor() as usize;
            let right = (manual.right() * scale_x).ceil().min(size.0 as f64) as usize;
            let bottom = (manual.bottom() * scale_y).ceil().min(size.1 as f64) as usize;
            for y in top..bottom {
                for x in left..right {
                    mask.set(x, y, true);
                }
            }
        }
    }
    protected
}

/// The options as one leaf sees them. Operator zones are page-normalized, so
/// they move onto the leaf's own raster, and zones on the other leaf go away.
/// Points past the leaf's edge stay: painting a zone clips it to the raster.
fn options_for_leaf<'a>(
    options: &'a CleanupOptions,
    leaf: Rect,
    page: Rect,
) -> Cow<'a, CleanupOptions> {
    if leaf == page
        || (options.manual_zones.picture.is_empty()
            && options.manual_zones.fill.is_empty()
            && options.annotation_rects.is_empty())
    {
        return Cow::Borrowed(options);
    }
    let on_leaf = |polygon: &mut crate::NormalizedZonePolygon| {
        let (mut left, mut top) = (f64::INFINITY, f64::INFINITY);
        let (mut right, mut bottom) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for point in &mut polygon.points {
            point.x = (point.x * page.width - leaf.x) / leaf.width;
            point.y = (point.y * page.height - leaf.y) / leaf.height;
            left = left.min(point.x);
            right = right.max(point.x);
            top = top.min(point.y);
            bottom = bottom.max(point.y);
        }
        left < 1.0 && right > 0.0 && top < 1.0 && bottom > 0.0
    };
    let mut options = options.clone();
    options
        .manual_zones
        .picture
        .retain_mut(|zone| on_leaf(&mut zone.polygon));
    options.manual_zones.fill.retain_mut(on_leaf);
    options.annotation_rects.retain_mut(|rect| {
        let left = (rect.x * page.width - leaf.x) / leaf.width;
        let top = (rect.y * page.height - leaf.y) / leaf.height;
        let right = ((rect.x + rect.width) * page.width - leaf.x) / leaf.width;
        let bottom = ((rect.y + rect.height) * page.height - leaf.y) / leaf.height;
        if right <= 0.0 || left >= 1.0 || bottom <= 0.0 || top >= 1.0 {
            return false;
        }
        let clamped_left = left.clamp(0.0, 1.0);
        let clamped_top = top.clamp(0.0, 1.0);
        let clamped_right = right.clamp(0.0, 1.0);
        let clamped_bottom = bottom.clamp(0.0, 1.0);
        rect.x = clamped_left;
        rect.y = clamped_top;
        rect.width = (clamped_right - clamped_left).max(0.0);
        rect.height = (clamped_bottom - clamped_top).max(0.0);
        rect.width > 0.0 && rect.height > 0.0
    });
    Cow::Owned(options)
}

fn build_analysis_artifact(input: ArtifactInput<'_, '_>) -> Arc<AnalysisArtifact> {
    let ArtifactInput {
        source,
        color_source,
        options,
        prepare_quality_raster,
        render_policy,
        document_prior,
        calibration_config,
        trusted_mrc_background,
        timings,
    } = input;
    let AnalysisPlaneOutput {
        effective_dpi,
        rotated,
        analysis_rgb,
        full_width,
        full_height,
        scale_x,
        scale_y,
    } = prepare_analysis_plane(AnalysisPlaneInput {
        source,
        color_source,
        options,
        timings,
    });
    // Run lightweight 512px semantic perception once per upright raw-scan page
    // (bypassed on OCR mode, producer-authored compact MRC sources, or tiny
    // synthetic rasters < 128px). When neither `tone_mask` nor spread promotion
    // is needed, resolve `outside_mask` via the exact pre-screen path that
    // skips the 512px CNN on ordinary clean/white-canvas pages.
    let need_perception = !options.ocr_mode
        && !options.trusted_mrc_source_available
        && trusted_mrc_background.is_none()
        && render_policy.analyze_layout;
    let content_evidence_complete_early =
        is_content_evidence_complete(options, full_width, full_height);
    let compute_picture_mask_early =
        needs_picture_mask(options, render_policy, content_evidence_complete_early);
    let auto_unpinned_early =
        matches!(options.layout, crate::LayoutMode::Auto) && !options.has_split_evidence();
    let is_landscape_early = rotated.width() * 100 >= rotated.height() * 108;
    let need_perception_full =
        compute_picture_mask_early || (auto_unpinned_early && is_landscape_early);
    let (perception, raw_perception_outside) = if !need_perception {
        (None, None)
    } else if need_perception_full {
        let p = crate::perception::run_page_perception(&rotated, analysis_rgb.as_ref());
        let outside = p
            .as_ref()
            .and_then(|p| (p.outside_mask.count_black() > 0).then(|| p.outside_mask.clone()));
        (p, outside)
    } else {
        let outside =
            crate::perception::run_page_perception_outside_only(&rotated, analysis_rgb.as_ref())
                .filter(|m| m.count_black() > 0);
        (None, outside)
    };
    let perception_outside_mask = raw_perception_outside.and_then(|outside| {
        let manual = manual_picture_crop_authority(options, rotated.width(), rotated.height());
        let cleaned = match manual {
            Some(ref m) => outside.subtract(m),
            None => outside,
        };
        (cleaned.count_black() > 0).then(|| Arc::new(cleaned))
    });
    let illumination_source = perception_outside_mask.as_ref().map(|outside| {
        let sheet = outside.invert();
        crate::perception::fill_outside_with_paper(&rotated, &sheet)
    });
    let normalization_started = Instant::now();
    let LayoutEvidenceOutput {
        illumination_preparation,
        layout_normalized,
        calibration,
        trusted_mrc_tone_mask,
        content_evidence_complete,
    } = prepare_layout_evidence(LayoutEvidenceInput {
        rotated: illumination_source.as_ref().unwrap_or(&rotated),
        effective_dpi,
        full_width,
        full_height,
        render_policy,
        calibration_config,
        options,
        trusted_mrc_background,
        timings,
    });
    let layout_plane = layout_normalized.as_ref().unwrap_or(&rotated);
    let analysis_threshold = render_policy
        .analyze_layout
        .then(|| otsu_threshold(layout_plane));
    let split_started = Instant::now();
    let applicable_prior =
        document_prior.filter(|prior| prior.applies_to_dimensions(full_width, full_height));
    // A quarter turn puts the authored pages above one another, where the
    // declared side-by-side geometry no longer describes the raster.
    let upright_facing_pair = options.facing_pair_geometry
        && matches!(
            options.rotation,
            OrthogonalRotation::None | OrthogonalRotation::Clockwise180
        );
    let mut split = {
        let mut split_is_full_resolution = false;
        let mut split = match analysis_threshold {
            None => crate::split::single_page(layout_plane.width(), layout_plane.height()),
            Some(threshold) => crate::split::detect_split_at_analysis_level_with_raw(
                layout_plane,
                &rotated,
                effective_dpi,
                if options.ocr_mode {
                    crate::LayoutMode::Single
                } else {
                    options.layout
                },
                (!options.ocr_mode)
                    .then(|| options.resolved_split_x(rotated.width()))
                    .flatten(),
                threshold,
                if options.ocr_mode {
                    None
                } else {
                    applicable_prior
                },
                !options.ocr_mode && upright_facing_pair,
                options.manual_split_x.is_some() || options.source_cleanup_geometry.is_none(),
            ),
        };
        let perception_spread_gutter = || -> Option<(f64, f64)> {
            let p = perception.as_ref()?;
            let is_landscape = rotated.width() * 100 >= rotated.height() * 108;
            let center_tone =
                crate::perception::center_band_tone_fraction(&p.tone_mask, &p.sheet_mask);
            let g_lo = (p.gutter_profile.len() * 32) / 100;
            let g_hi = (p.gutter_profile.len() * 68) / 100;
            let gutter_peak = p.gutter_profile[g_lo..g_hi]
                .iter()
                .copied()
                .fold(0.0f32, f32::max);
            // Promote classical SingleUncutPage misses on real physical landscape book
            // spreads (e.g. dark-bed, colored-margin, or camera-photographed spreads
            // where borders/shading confused classical splitting), while never splitting
            // portrait 2-column dictionaries, born-digital pure-white 255 sheets, or
            // AbstentionFallback sheets.
            let physical_scanned_paper = crate::bw::paper_reference(&rotated) <= 245;
            let can_promote = is_landscape
                && physical_scanned_paper
                && !is_blank_scan_candidate(&rotated, analysis_rgb.as_ref());
            if p.is_spread_prob >= 0.85 && gutter_peak >= 0.80 && can_promote && center_tone < 0.30
            {
                let threshold = analysis_threshold?;
                let gx = crate::perception::refine_gutter_from_profile(
                    layout_plane,
                    &p.sheet_mask,
                    &p.gutter_profile,
                    threshold,
                )?;
                Some((gx, f64::from(p.is_spread_prob)))
            } else {
                None
            }
        };
        let auto_unpinned =
            matches!(options.layout, crate::LayoutMode::Auto) && !options.has_split_evidence();
        if auto_unpinned {
            if split.classification == LayoutClassification::SingleUncutPage
                && split.decision_basis != crate::split::LayoutDecisionBasis::AbstentionFallback
            {
                if let Some((gx, prob)) = perception_spread_gutter() {
                    split = crate::split::observed_spread_at(
                        rotated.width(),
                        rotated.height(),
                        gx,
                        prob,
                    );
                }
            }
            if let Some(prior) = applicable_prior {
                split.apply_document_prior(
                    rotated.width(),
                    rotated.height(),
                    prior.with_cluster_dimensions(rotated.width(), rotated.height()),
                );
            }
        } else if !options.ocr_mode
            && options.manual_split_x.is_some()
            && split.physical_fold.is_none()
            && matches!(
                options.layout,
                crate::LayoutMode::Auto
                    | crate::LayoutMode::TwoPage
                    | crate::LayoutMode::KeepLeft
                    | crate::LayoutMode::KeepRight
            )
        {
            if let Some((gx, _)) = perception_spread_gutter() {
                split.diagnostics.decision_x = gx;
                split.diagnostics.whitespace_x = gx;
                split.physical_fold = Some(crate::split::PhysicalFold {
                    cutter_x: gx,
                    fold_band: crate::split::FoldBand::unmeasured(
                        crate::split::FoldBandUnmeasuredReason::NotApplicable,
                    ),
                });
            }
        }
        if auto_unpinned && (scale_x < 1.0 || scale_y < 1.0 || effective_dpi < SPLIT_ANALYSIS_DPI) {
            let resolution_limited_populated_offcut = split.classification
                == LayoutClassification::PageWithOffcut
                && !split.has_empty_offcut_evidence()
                && split.diagnostics.offcut_populated_score >= 0.80;
            split.abstain_from_resolution_limited_offcut();
            // A populated strip cannot use the empty-strip bypass above, so one
            // the bounded raster found is confirmed on the full source, neither
            // trusted nor discarded. The path is cold: ordinary single pages and
            // strongly empty offcuts never analyze the full-resolution plane.
            if resolution_limited_populated_offcut
                && split.classification == LayoutClassification::SingleUncutPage
            {
                let full_layout = match options.rotation {
                    OrthogonalRotation::None => Cow::Borrowed(source),
                    rotation => Cow::Owned(rotate_orthogonal(source, rotation)),
                };
                let full_threshold = otsu_threshold(&full_layout);
                let confirmed = detect_split_at_analysis_level_with_threshold(
                    &full_layout,
                    options.dpi,
                    options.layout,
                    None,
                    full_threshold,
                    applicable_prior,
                    upright_facing_pair,
                );
                if confirmed.classification == LayoutClassification::PageWithOffcut {
                    split = confirmed;
                    // These lines are read against the bounded analysis plane.
                    split.diagnostics.decision_x *= scale_x;
                    split.diagnostics.whitespace_x *= scale_x;
                    split.diagnostics.fold_x *= scale_x;
                    split_is_full_resolution = true;
                }
            }
        }
        if !split_is_full_resolution {
            scale_split_result(&mut split, scale_x, scale_y, full_width, full_height);
        }
        split
    };
    // Published leaf rectangles come from the raw-source fold measurement.
    // Take it before the leaves are read, so evidence and output share them.
    // The analysis level is an exact copy of the source when nothing
    // downscaled it, so its rotation is then the canonical routing source.
    let canonical_routing_source = ((rotated.width(), rotated.height())
        != (full_width, full_height))
        .then(|| Arc::new(rotate_orthogonal(source, options.rotation)));
    let size = (rotated.width(), rotated.height());
    // One acquisition and cut decision for the whole sheet, before any leaf
    // is read: the raw band, owned vertical tracks and the certified cut.
    let provisional = output_regions(full_width, full_height, &split, options.layout);
    let scale = |r| scale_analysis_region(r, scale_x, scale_y, size.0, size.1);
    let initial: Vec<_> = provisional.iter().map(|&(r, _)| scale(r)).collect();
    let bands = (!options.ocr_mode)
        .then(|| printed_edges(&rotated, &initial, effective_dpi))
        .flatten();
    let protection = |regions: &[(Rect, PageHalf)]| {
        let manual = manual_protected_mask(
            options,
            regions,
            size,
            (scale_x, scale_y),
            (full_width, full_height),
        );
        union_optional_masks(manual.map(Arc::new).as_ref(), bands.as_ref())
    };
    let protected = protection(&provisional);
    let source_cleanup::Output {
        fold_print,
        ownership_mask,
        geometry: source_cleanup_geometry,
    } = source_cleanup::resolve(
        source_cleanup::Input {
            rotated: &rotated,
            color: analysis_rgb.as_ref(),
            layout_plane,
            threshold: analysis_threshold,
            raw_color: color_source
                .filter(|im| im.width() == source.width() && im.height() == source.height()),
            raw_source: canonical_routing_source.as_deref().unwrap_or(&rotated),
            prepare_quality_raster,
            effective_dpi,
            calibration,
            scale_x,
            full_width,
            full_height,
            options,
            document_prior: applicable_prior,
            manual_protected: protected.as_deref(),
        },
        &mut split,
    );
    timings.split_ms += split_started.elapsed().as_secs_f64() * 1_000.0;
    let mode_recommendation_started = Instant::now();
    // Evidence is read from each output leaf, so a gutter, a fold shadow or a
    // discarded offcut cannot speak for the pages, and an operator zone on one
    // leaf cannot change the other.
    let page = Rect::new(0.0, 0.0, size.0 as f64, size.1 as f64);
    let leaf_regions = output_regions(full_width, full_height, &split, options.layout);
    let domain_specs: Vec<_> = if size.0 > 0 && size.1 > 0 {
        leaf_regions
            .iter()
            .map(|&(r, half)| (scale(r), half))
            .collect()
    } else {
        vec![(page, PageHalf::Full)]
    };
    let domains: Vec<_> = domain_specs.iter().map(|&(r, _)| r).collect();
    let page_manual_protected = protection(&leaf_regions);
    let measured_bars = (!options.ocr_mode && size.0 > 0 && size.1 > 0)
        .then(|| {
            let detect_leaf = |domain: Rect, half: PageHalf| -> Option<Arc<BinaryImage>> {
                let crop = (domain != page).then_some(domain);
                let leaf_rotated = domain_plane(&rotated, crop, crop_gray);
                let leaf_manual = page_manual_protected
                    .as_deref()
                    .map(|mask| domain_plane(mask, crop, crop_binary));
                let verdict = detect_acquisition_edge_bars(
                    &leaf_rotated,
                    effective_dpi,
                    allowed_acquisition_sides(half),
                    leaf_manual.as_deref(),
                );
                (!verdict.is_empty()).then(|| Arc::new(verdict.mask))
            };
            let leaf_masks = match domain_specs.as_slice() {
                &[(left, lh), (right, rh)] => {
                    let (a, b) = scan_primitives::parallel::join(
                        || detect_leaf(left, lh),
                        || detect_leaf(right, rh),
                    );
                    vec![a, b]
                }
                specs => specs.iter().map(|&(r, h)| detect_leaf(r, h)).collect(),
            };
            paste_domains(&domains, size, &leaf_masks, |mask| mask.as_ref())
        })
        .flatten();
    // Local cleanup may include isolated vertical tracks. Only a measured
    // scanner bed can explain an inset rule when discarding the whole leaf.
    let acquisition_edge_mask =
        union_optional_masks(measured_bars.as_ref(), ownership_mask.as_ref());
    let perception_outside_unprotected =
        perception_outside_mask
            .as_ref()
            .map(|outside| match page_manual_protected.as_ref() {
                Some(manual) => Arc::new(outside.subtract(manual)),
                None => Arc::clone(outside),
            });
    let acquisition_edge_mask = union_optional_masks(
        acquisition_edge_mask.as_ref(),
        perception_outside_unprotected.as_ref(),
    );
    // Replayed ribbons and leaf-local edge detections must respect the
    // same print, including the one-pixel expansion used by crop detection.
    let edge_print = union_optional_masks(fold_print.as_ref(), bands.as_ref());
    let acquisition_edge_mask = match (acquisition_edge_mask, edge_print.as_deref()) {
        (Some(mask), Some(print)) => Some(Arc::new(
            mask.subtract(&scan_primitives::morphology::dilate(print, 1, 1)),
        )),
        (mask, _) => mask,
    };
    // Respect the same print exclusions in the scanner-bed witness.
    let measured_bars = match (measured_bars, acquisition_edge_mask.as_deref()) {
        (Some(bars), Some(mask)) if edge_print.is_some() => Some(Arc::new(bars.and(mask))),
        (bars, _) => bars,
    };
    let perception_tone_mask = perception
        .as_ref()
        .filter(|p| p.tone_mask.count_black() > 0)
        .map(|p| Arc::new(p.tone_mask.clone()));
    struct LeafPlanes<'a> {
        half: PageHalf,
        physical_fold_x: Option<usize>,
        options: Cow<'a, CleanupOptions>,
        compute_picture_mask: bool,
        rotated: Cow<'a, GrayImage>,
        layout: Option<Cow<'a, GrayImage>>,
        rgb: Option<Cow<'a, RgbImage>>,
        trusted: Option<Cow<'a, BinaryImage>>,
        ptone: Option<Cow<'a, BinaryImage>>,
        acq: Option<Cow<'a, BinaryImage>>,
    }
    // An automatic cut is the fold of its halves. A hand-set cut can lie
    // elsewhere, and an undivided sheet has no cut.
    let page_physical_fold_x = split
        .physical_fold
        .map(|fold| fold.cutter_x * scale_x)
        .or_else(|| {
            (split.diagnostics.fold_score > 0.0 && split.diagnostics.fold_x > 0.0)
                .then_some(split.diagnostics.fold_x)
        });
    // A domain covering the page borrows the page planes, so a single page
    // reads the same pixels through the same code as before.
    let leaf_planes: Vec<LeafPlanes<'_>> = domain_specs
        .iter()
        .map(|&(domain, half)| {
            let crop = (domain != page).then_some(domain);
            let options = options_for_leaf(options, domain, page);
            let physical_fold_x = (half == PageHalf::Full || options.manual_split_x.is_some())
                .then(|| {
                    let local = page_physical_fold_x? - domain.x;
                    (0.0..=domain.width).contains(&local).then(|| {
                        (local.round() as usize).min((domain.width as usize).saturating_sub(1))
                    })
                })
                .flatten();
            LeafPlanes {
                half,
                physical_fold_x,
                compute_picture_mask: needs_picture_mask(
                    &options,
                    render_policy,
                    content_evidence_complete,
                ),
                options,
                rotated: domain_plane(&rotated, crop, crop_gray),
                layout: layout_normalized
                    .as_ref()
                    .map(|plane| domain_plane(plane, crop, crop_gray)),
                rgb: analysis_rgb
                    .as_ref()
                    .map(|rgb| domain_plane(rgb, crop, crop_rgb)),
                trusted: trusted_mrc_tone_mask
                    .as_ref()
                    .map(|mask| domain_plane(mask, crop, crop_binary)),
                ptone: perception_tone_mask
                    .as_deref()
                    .map(|mask| domain_plane(mask, crop, crop_binary)),
                acq: acquisition_edge_mask
                    .as_deref()
                    .map(|mask| domain_plane(mask, crop, crop_binary)),
            }
        })
        .collect();
    let mut leaves: Vec<LeafEvidence> = if let [left_plane, right_plane] = leaf_planes.as_slice() {
        let run_leaf = |planes: &LeafPlanes<'_>| {
            let mut leaf_timings = PageStageTimings::default();
            let leaf = prepare_leaf_evidence(LeafEvidenceInput {
                half: planes.half,
                physical_fold_x: planes.physical_fold_x,
                rotated: &planes.rotated,
                native_source: None,
                layout_plane: planes.layout.as_deref().unwrap_or(&planes.rotated),
                analysis_rgb: planes.rgb.as_deref(),
                trusted_mrc_tone_mask: planes.trusted.as_deref(),
                perception_tone_mask: planes.ptone.as_deref(),
                acquisition_edge_mask: planes.acq.as_deref(),
                effective_dpi,
                calibration,
                compute_picture_mask: planes.compute_picture_mask,
                content_evidence_complete,
                prepare_quality_raster,
                render_policy,
                options: &planes.options,
                timings: &mut leaf_timings,
            });
            (leaf, leaf_timings)
        };
        let ((left, left_timings), (right, right_timings)) =
            scan_primitives::parallel::join(|| run_leaf(left_plane), || run_leaf(right_plane));
        *timings += left_timings;
        *timings += right_timings;
        vec![left, right]
    } else {
        leaf_planes
            .iter()
            .map(|planes| {
                prepare_leaf_evidence(LeafEvidenceInput {
                    half: planes.half,
                    physical_fold_x: planes.physical_fold_x,
                    rotated: &planes.rotated,
                    // Only a full page can borrow the original as this
                    // leaf's tone evidence. Never count a discarded offcut
                    // or the facing leaf's ink.
                    native_source: (domains.as_slice() == [page]
                        && options.dpi > effective_dpi
                        && (options.dpi - options.source_dpi()).abs() < 0.5)
                        .then_some(source),
                    layout_plane: planes.layout.as_deref().unwrap_or(&planes.rotated),
                    analysis_rgb: planes.rgb.as_deref(),
                    trusted_mrc_tone_mask: planes.trusted.as_deref(),
                    perception_tone_mask: planes.ptone.as_deref(),
                    acquisition_edge_mask: planes.acq.as_deref(),
                    effective_dpi,
                    calibration,
                    compute_picture_mask: planes.compute_picture_mask,
                    content_evidence_complete,
                    prepare_quality_raster,
                    render_policy,
                    options: &planes.options,
                    timings,
                })
            })
            .collect()
    };
    let mut leaf_recommendations = Vec::with_capacity(leaves.len());
    let mut leaf_resolved_output_modes = Vec::with_capacity(leaves.len());
    let modes: Vec<_> = leaves
        .iter_mut()
        .zip(&leaf_planes)
        .map(|(leaf, planes)| {
            let options: &CleanupOptions = &planes.options;
            let rotated = &planes.rotated;
            let layout = &planes.layout;
            let rgb = &planes.rgb;
            let leaf_rec = leaf
                .recommendation
                .filter(|_| render_policy.recommend_output_mode);
            let leaf_resolved: ResolvedOutputMode = match options.output_mode {
                OutputMode::Auto => leaf_rec
                    .map(|recommendation| recommendation.mode)
                    .unwrap_or(OutputMode::Bw),
                OutputMode::Mixed if leaf.mixed_needs_color(options) => OutputMode::Color,
                mode => mode,
            }
            .into();
            let mode = resolve_mode_and_preservation(ModePreservationInput {
                rotated,
                layout_normalized: layout.as_deref().unwrap_or(rotated),
                analysis_rgb: rgb.as_deref(),
                leaf,
                calibration,
                options,
                render_policy,
                output_mode_recommendation: leaf_rec,
                resolved_output_mode: leaf_resolved,
            });
            leaf_recommendations.push(mode.output_mode_recommendation);
            leaf_resolved_output_modes.push(leaf_resolved);
            mode
        })
        .collect();
    let final_recommendations: Vec<_> = leaf_recommendations.iter().flatten().copied().collect();
    let output_mode_recommendation = join_leaf_recommendations(&final_recommendations)
        .filter(|_| render_policy.recommend_output_mode);
    let resolved_output_mode = match options.output_mode {
        OutputMode::Auto => output_mode_recommendation
            .map(|recommendation| recommendation.mode)
            .unwrap_or(OutputMode::Bw),
        OutputMode::Mixed if !leaf_resolved_output_modes.contains(&ResolvedOutputMode::Mixed) => {
            OutputMode::Color
        }
        mode => mode,
    }
    .into();
    drop(leaf_planes);
    timings.mode_recommendation_ms += mode_recommendation_started.elapsed().as_secs_f64() * 1_000.0;
    // The page views of the leaf evidence: each leaf's planes pasted at its
    // domain, empty outside every domain.
    let leaf = |plane: fn(&LeafEvidence) -> Option<&Arc<BinaryImage>>| {
        paste_domains(&domains, size, &leaves, plane)
    };
    let mode = |plane: fn(&ModePreservationOutput) -> Option<&Arc<BinaryImage>>| {
        paste_domains(&domains, size, &modes, plane)
    };
    let picture_mask = leaf(|leaf| leaf.picture_mask.as_ref());
    let tonal_protection_mask = leaf(|leaf| leaf.tonal_protection_mask.as_ref());
    let text_vicinity_mask = leaf(|leaf| leaf.text_vicinity_mask.as_ref());
    let text_axis_started = Instant::now();
    let text_axis = analysis_threshold
        .filter(|_| render_policy.needs_text_axis)
        .and_then(|threshold| {
            let non_text =
                union_optional_masks(picture_mask.as_ref(), tonal_protection_mask.as_ref());
            let non_text = union_optional_masks(non_text.as_ref(), acquisition_edge_mask.as_ref());
            crate::engine::text_axis::detect_text_axis_excluding(
                layout_plane,
                threshold,
                non_text.as_deref(),
            )
        });
    timings.text_axis_ms += text_axis_started.elapsed().as_secs_f64() * 1_000.0;
    let semantic_preservation_alpha = paste_domains(&domains, size, &leaves, |leaf| {
        leaf.semantic_preservation_alpha.as_ref()
    });
    let photo_preservation_alpha = paste_domains(&domains, size, &modes, |mode| {
        mode.photo_preservation_alpha.as_ref()
    });
    let band_alpha = bands
        .as_deref()
        .and_then(photo_tone_preservation_alpha)
        .map(Arc::new);
    let with_bands =
        union_optional_gray_fields(photo_preservation_alpha.as_ref(), band_alpha.as_ref());
    let photographic_picture_mask = mode(|mode| mode.photographic_picture_mask.as_ref());
    let coherent_photo_mask = mode(|mode| mode.coherent_photo_mask.as_ref());
    let faint_stroke_masks = [0, 1].map(|index| {
        paste_domains(&domains, size, &modes, |mode| {
            mode.faint_stroke_masks[index].as_ref()
        })
    });
    let significant_picture = modes.iter().any(|mode| mode.significant_picture);
    let rotated = Arc::new(rotated);
    let canonical_routing_source = canonical_routing_source.unwrap_or_else(|| Arc::clone(&rotated));
    let quality_normalization_started = Instant::now();
    // Planes with the same pixels share one allocation.
    let layout_normalized = layout_normalized.map_or_else(|| Arc::clone(&rotated), Arc::new);
    let normalized = if options.normalize_illumination && prepare_quality_raster {
        let union_exclusion = match resolved_output_mode {
            ResolvedOutputMode::Grayscale if coherent_photo_mask.is_none() => {
                union_optional_masks(picture_mask.as_ref(), tonal_protection_mask.as_ref())
            }
            ResolvedOutputMode::Color if significant_picture => {
                union_optional_masks(picture_mask.as_ref(), tonal_protection_mask.as_ref())
            }
            ResolvedOutputMode::Grayscale
            | ResolvedOutputMode::Mixed
            | ResolvedOutputMode::Color
            | ResolvedOutputMode::Bw => None,
        };
        let model_exclusion = match resolved_output_mode {
            ResolvedOutputMode::Grayscale => {
                if coherent_photo_mask.is_some() {
                    photographic_picture_mask.as_deref()
                } else {
                    union_exclusion.as_deref()
                }
            }
            ResolvedOutputMode::Mixed => photographic_picture_mask.as_deref(),
            ResolvedOutputMode::Color if significant_picture => union_exclusion.as_deref(),
            ResolvedOutputMode::Color | ResolvedOutputMode::Bw => None,
        };
        let tonal_mode = matches!(
            resolved_output_mode,
            ResolvedOutputMode::Grayscale | ResolvedOutputMode::Mixed
        );
        let color_picture =
            resolved_output_mode == ResolvedOutputMode::Color && significant_picture;
        let tonal_semantic_alpha = tonal_mode
            .then(|| paste_domains(&domains, size, &modes, |m| m.tonal_semantic_alpha.as_ref()))
            .flatten();
        let semantic_alpha = if tonal_mode {
            tonal_semantic_alpha.as_deref()
        } else if color_picture {
            semantic_preservation_alpha.as_deref()
        } else {
            None
        };

        // When manual content/picture/fill zones protect pixels overlapping the
        // perceived outside mask, apply quality normalization to a source that
        // keeps those protected pixels untouched instead of paper-filled.
        let quality_source = if page_manual_protected.is_some() {
            perception_outside_unprotected.as_ref().map(|outside| {
                let sheet = outside.invert();
                crate::perception::fill_outside_with_paper(&rotated, &sheet)
            })
        } else {
            None
        };
        let norm_input = if page_manual_protected.is_some() {
            quality_source.as_ref().unwrap_or(&rotated)
        } else {
            illumination_source.as_ref().unwrap_or(&rotated)
        };
        Arc::new(normalize_illumination_prepared_with_masks(
            norm_input,
            model_exclusion,
            semantic_alpha,
            if tonal_mode || color_picture {
                with_bands.as_deref()
            } else {
                band_alpha.as_deref()
            },
            text_vicinity_mask.as_deref(),
            illumination_preparation.expect("illumination preparation when normalizing"),
        ))
    } else if options.normalize_illumination {
        Arc::clone(&layout_normalized)
    } else {
        Arc::clone(&rotated)
    };
    timings.quality_normalization_ms +=
        quality_normalization_started.elapsed().as_secs_f64() * 1_000.0;
    let faint_core = faint_stroke_masks[0]
        .as_deref()
        .map(|mask| Arc::new(crate::faint_core::printed_core(mask, &layout_normalized)));
    // The crop keeps light writing in every mode, printed or not.
    let [printed_faint_strokes, rejected_strokes] = faint_stroke_masks;
    let kept_strokes = paste_domains(&domains, size, &modes, |mode| mode.light_writing.as_ref())
        .or(printed_faint_strokes);
    let kept_strokes = union_optional_masks(kept_strokes.as_ref(), edge_print.as_ref());
    let faint_stroke_masks = [kept_strokes, rejected_strokes];
    let photo_preservation_alpha = if resolved_output_mode == ResolvedOutputMode::Bw
        || resolved_output_mode == ResolvedOutputMode::Color
            && !output_mode_recommendation.is_some_and(|r| r.diagnostics.significant_picture)
    {
        band_alpha
    } else {
        with_bands
    };
    let output_picture = mode(|mode| mode.output_picture_mask.as_ref());
    // Decide once on the canonical leaf. A neighboring page's text or
    // photograph has no say in this leaf's crop, size vote or publication.
    let leaf_kinds = leaf_regions
        .iter()
        .zip(&leaves)
        .zip(&modes)
        .zip(&domains)
        .map(|(((&(region, half), leaf), mode), &domain)| {
            if !prepare_quality_raster
                || !render_policy.analyze_layout
                || mode.preserve_confirmed_photo_tones
                || options.has_leaf_manual_override(half, region, (full_width, full_height))
            {
                blankness_policy::LeafKind::Ordinary
            } else {
                let bars = measured_bars
                    .as_deref()
                    .filter(|_| leaf.source_effectively_blank)
                    .map(|mask| {
                        domain_plane(mask, (domain != page).then_some(domain), crop_binary)
                    });
                let kind = blankness_policy::leaf_kind(
                    &crop_gray_cow(&canonical_routing_source, region),
                    options.dpi,
                    leaf.source_effectively_blank,
                    bars.as_deref(),
                );
                // OCR preserves its own tone and polarity on kept pages.
                if options.ocr_mode && matches!(kind, blankness_policy::LeafKind::Sparse(_)) {
                    blankness_policy::LeafKind::Ordinary
                } else {
                    kind
                }
            }
        })
        .collect();
    let artifact = Arc::new(AnalysisArtifact {
        normalized,
        #[cfg(test)]
        layout_normalized,
        canonical_routing_source,
        scale_x,
        scale_y,
        full_width,
        full_height,
        calibration,
        canonical_routing_dpi: options.dpi,
        picture_mask: union_optional_masks(output_picture.as_ref(), bands.as_ref()),
        halftone_zone_mask: leaf(|leaf| leaf.continuous_tone_mask.as_ref()),
        spatial_tone_mask: leaf(|leaf| leaf.spatial_tone_mask.as_ref()),
        chroma_picture_mask: mode(|mode| mode.chroma_picture_mask.as_ref()),
        tonal_protection_mask,
        semantic_preservation_alpha,
        photo_preservation_alpha,
        tone_preservation_alpha: paste_domains(&domains, size, &modes, |mode| {
            mode.tone_preservation_alpha.as_ref()
        }),
        text_mask: leaf(|leaf| leaf.text_mask.as_ref()),
        text_vicinity_mask,
        acquisition_edge_mask,
        perception_outside_mask: perception_outside_unprotected,
        source_cleanup_geometry,
        content_picture_mask: leaf(|leaf| leaf.content_picture_mask.as_ref()),
        faint_stroke_masks,
        faint_core,
        leaf_kinds,
        output_mode_recommendation,
        preserve_confirmed_photo_tones: modes
            .iter()
            .any(|mode| mode.preserve_confirmed_photo_tones),
        use_soft_alpha_foreground: modes.iter().any(|mode| mode.use_soft_alpha_foreground),
        resolved_output_mode,
        leaf_resolved_output_modes,
        text_axis,
        split,
    });
    timings.normalization_ms += normalization_started.elapsed().as_secs_f64() * 1_000.0;
    artifact
}

#[cfg(test)]
#[path = "document_analysis_tests.rs"]
mod tests;
