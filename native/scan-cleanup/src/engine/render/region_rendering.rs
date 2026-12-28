use super::*;
use crate::auto_dewarp::AutoDewarpResult;
use crate::content::ContentResult;
use crate::domain::source_geometry::{rasterize_ribbons, ribbon_columns_at};
use crate::DewarpOptions;
use source_gray::render_source_gray;

pub(crate) struct DetailPageInput<'a> {
    pub sources: super::DetailRenderSources<'a>,
    pub options: &'a CleanupOptions,
    pub source_page_index: usize,
    pub plan: &'a DetailRenderGeometry,
    pub base_metadata: &'a CleanupMetadata,
    pub cancellation: Option<&'a AtomicBool>,
    pub timings: &'a mut PageStageTimings,
}

pub(crate) fn render_detail_page(
    input: DetailPageInput<'_>,
) -> Result<PageCleanupResult, super::AnalysisError> {
    let DetailPageInput {
        sources,
        options,
        source_page_index,
        plan,
        base_metadata,
        cancellation,
        timings,
    } = input;
    let DetailRenderSources {
        source_crop,
        color_source_crop,
        base_source,
        base_color_source,
        base_cleaned,
    } = sources;
    options.validate()?;
    if options.output_mode == OutputMode::Mixed {
        return Err("Mixed-mode detail rendering requires the full-page picture mask".into());
    }
    if options.output_mode == OutputMode::Auto {
        return Err("Detail rendering requires an output mode resolved from the full page".into());
    }
    if !options.manual_zones.picture.is_empty() || !options.manual_zones.fill.is_empty() {
        return Err("Detail rendering with manual zones requires the full-page source".into());
    }
    let scale = plan.scale;
    let source_crop_rect = plan.source_crop.as_rect();
    let render_region = plan.render_region.as_rect();
    let sampled_region = plan.sampled_region.as_rect();
    if source_crop_rect.width.ceil() as usize != source_crop.width()
        || source_crop_rect.height.ceil() as usize != source_crop.height()
    {
        return Err("Detail source crop dimensions do not match its raster".into());
    }
    let canonical_replay = base_cleaned.filter(|_| {
        matches!(
            options.output_mode,
            OutputMode::Grayscale | OutputMode::Color
        )
    });
    let normalized_gray;
    let normalized_color;
    let processing_source = if canonical_replay.is_some() {
        normalized_color = color_source_crop.cloned();
        source_crop
    } else if options.normalize_illumination {
        let rotated_base = rotate_orthogonal(base_source, options.rotation);
        let model = reusable_illumination_model(&rotated_base);
        let coordinate = |x, y| {
            rotated_normalized_detail_coordinate(
                source_crop_rect.x + x as f64,
                source_crop_rect.y + y as f64,
                plan.full_source_width_px,
                plan.full_source_height_px,
                options.rotation,
            )
        };
        normalized_gray = normalize_region_with_reusable_model(source_crop, &model, coordinate);
        normalized_color = color_source_crop.map(|source| {
            normalize_rgb_region_with_reusable_model(source_crop, source, &model, coordinate)
        });
        &normalized_gray
    } else {
        normalized_color = color_source_crop.cloned();
        source_crop
    };
    let owned_crop = if options.output_mode == OutputMode::Bw || canonical_replay.is_some() {
        detail_ownership_crop(base_metadata, plan, processing_source)?
    } else {
        None
    };
    let rotation = base_metadata.rotation;
    let unrotate = match rotation {
        OrthogonalRotation::Clockwise90 => OrthogonalRotation::Clockwise270,
        OrthogonalRotation::Clockwise270 => OrthogonalRotation::Clockwise90,
        other => other,
    };
    let cleaned_crop = owned_crop
        .as_ref()
        .filter(|_| options.output_mode == OutputMode::Bw)
        .map(|owned| {
            let mut upright = rotate_orthogonal(processing_source, rotation);
            super::paper_cleanup::paint_owned_as_paper(&mut upright, None, owned);
            rotate_orthogonal(&upright, unrotate)
        });
    let processing_source = cleaned_crop.as_ref().unwrap_or(processing_source);
    let processing_color = normalized_color.as_ref();
    let sampled_width = sampled_region.width.ceil().max(1.0) as usize;
    let sampled_height = sampled_region.height.ceil().max(1.0) as usize;
    let map_output = |point: Point| {
        let target_output = Point::new(sampled_region.x + point.x, sampled_region.y + point.y);
        let base_output = Point::new(target_output.x / scale, target_output.y / scale);
        let rotated_source = if let Some(inverse) = base_metadata.inverse_transform {
            inverse.apply(base_output)
        } else if let Some(grid) = &base_metadata.dewarp_mapping {
            interpolate_dewarp_output_to_source(grid, base_output)?
        } else {
            return None;
        };
        let base_source = inverse_rotate_point(
            rotated_source,
            base_metadata.input_width,
            base_metadata.input_height,
            base_metadata.rotation,
        );
        let cropped = Point::new(
            base_source.x * scale - source_crop_rect.x,
            base_source.y * scale - source_crop_rect.y,
        );
        Some(cropped)
    };
    let mut mapped_gray =
        rasterize_inverse_area_with(processing_source, sampled_width, sampled_height, map_output);
    let mut mapped_color = processing_color.map(|source| {
        rasterize_inverse_area_rgb_with(source, sampled_width, sampled_height, map_output)
    });
    let mapped_rail = |width, height| {
        owned_crop.as_ref().map(|owned| {
            let owned = rotate_binary_orthogonal(owned, unrotate);
            render_binary_mask(&owned, width, height, map_output)
        })
    };
    if let Some((base_cleaned_gray, base_cleaned_color)) = canonical_replay {
        replay_canonical_detail_transfer(
            &mut mapped_gray,
            mapped_color.as_mut(),
            base_source,
            base_color_source,
            base_cleaned_gray,
            base_cleaned_color,
            mapped_rail(sampled_width, sampled_height).as_ref(),
            sampled_region,
            scale,
            base_metadata,
        );
    }

    // Geometry is replayed from the trusted base metadata above. Reuse the
    // ordinary cleanup pipeline for tonal normalization, binarization,
    // thickness, and despeckle so detail tiles cannot grow a second processing
    // implementation, but skip the layout analysis the replayed geometry
    // already answers.
    let mut tile_options = options.clone();
    tile_options.output_mode = base_metadata.output_mode;
    tile_options.render_crop = None;
    tile_options.rotation = OrthogonalRotation::None;
    tile_options.layout = crate::LayoutMode::Single;
    tile_options.manual_split_x = None;
    tile_options.automatic_split = None;
    tile_options.source_cleanup_geometry = None;
    tile_options.manual_skew_degrees = Some(0.0);
    tile_options.manual_content_boxes = Default::default();
    tile_options.automatic_skew_degrees = Default::default();
    tile_options.automatic_content_boxes = Default::default();
    tile_options.size_voting_content_boxes = Default::default();
    tile_options.annotation_rects = Default::default();
    tile_options.manual_zones = Default::default();
    // The tile has already replayed illumination above. Preserve the base
    // leaf's optional B&W contrast decision without normalizing again or
    // classifying a detail crop whose histogram omits the rest of the page.
    tile_options.capture_detail_replay = Some(
        base_metadata
            .binarization_diagnostics
            .is_some_and(|diagnostics| diagnostics.capture_detail_applied),
    );
    tile_options.normalize_illumination = false;
    tile_options.crop_content = false;
    tile_options.match_page_size = false;
    tile_options.margins_mm = None;
    tile_options.margins_pixels = None;
    tile_options.dewarp = None;
    tile_options.experimental = Default::default();
    // The detail tile applies the canonical full-page curve below. Leaving
    // reusable page-plan tone evidence here would apply the same LUT once in
    // the ordinary pipeline and then a second time after geometry replay.
    tile_options.resolved_text_tone_diagnostics = Default::default();
    tile_options.skip_blank_pages = false;
    let render_policy = cancellation.map_or(PageRenderPolicy::DETAIL_TILE, |flag| {
        PageRenderPolicy::DETAIL_TILE.with_cancellation(flag)
    });
    let mut processed = clean_page_with_color_and_calibration_config(
        &mapped_gray,
        mapped_color.as_ref(),
        None,
        None,
        None,
        &tile_options,
        source_page_index,
        CalibrationConfig::default(),
        None,
        render_policy,
        timings,
    )?;
    let mut output = processed
        .outputs
        .pop()
        .ok_or("Detail processing produced no output")?;
    if canonical_replay.is_none() {
        if let (CleanupRaster::Gray(image), Some(diagnostics)) =
            (&mut output.image, base_metadata.text_tone_diagnostics)
        {
            apply_text_tone(image, diagnostics);
        }
    }
    if let CleanupRaster::Bilevel(binary) = &mut output.image {
        // A rejected candidate is one preservation could not prove, not one the
        // base removed: the base page keeps whatever its own threshold kept.
        // Where the base output is known, a tile removes a candidate only where
        // the base shows paper, so the tile agrees with the page it zooms.
        let base_shows_paper = |x: usize, y: usize| {
            base_cleaned.is_none_or(|(base, _)| {
                let base_x = ((sampled_region.x + x as f64) / scale).floor() as usize;
                let base_y = ((sampled_region.y + y as f64) / scale).floor() as usize;
                base_x >= base.width() || base_y >= base.height() || base.get(base_x, base_y) >= 128
            })
        };
        for (encoded, preserve) in base_metadata.faint_stroke_masks.iter().zip([true, false]) {
            let Some(encoded) = encoded else { continue };
            let mask =
                crate::io::png::decode_gray(encoded, options.max_pixels, options.max_dimension)?;
            let mapped = BinaryImage::from_fn_parallel(binary.width(), binary.height(), |x, y| {
                // Reuse the base pixel's decision throughout its zoomed footprint.
                let point = Point::new(
                    ((sampled_region.x + x as f64) / scale).floor() * scale - sampled_region.x,
                    ((sampled_region.y + y as f64) / scale).floor() * scale - sampled_region.y,
                );
                let Some(source) = map_output(point) else {
                    return false;
                };
                let (nx, ny) = rotated_normalized_detail_coordinate(
                    (source.x + source_crop_rect.x) / scale,
                    (source.y + source_crop_rect.y) / scale,
                    base_metadata.input_width,
                    base_metadata.input_height,
                    base_metadata.rotation,
                );
                (0.0..=1.0).contains(&nx)
                    && (0.0..=1.0).contains(&ny)
                    && mask.get(
                        (nx * mask.width().saturating_sub(1) as f64).round() as usize,
                        (ny * mask.height().saturating_sub(1) as f64).round() as usize,
                    ) < 128
                    && (preserve || base_shows_paper(x, y))
            });
            *binary = if preserve {
                binary.or(&mapped)
            } else {
                binary.subtract(&mapped)
            };
        }
        if let Some(mapped) = mapped_rail(binary.width(), binary.height()) {
            *binary = binary.subtract(&mapped);
        }
    }
    let payload = apply_payload_crop(PayloadCropInput {
        image: output.image,
        color_image: output.color_image,
        picture_mask: output.picture_mask,
        tone_alpha: output.tone_preservation_alpha,
        mixed_layers: output.mixed_layers,
        render_region: Some(render_region),
        sampled_region: Some(sampled_region),
    });
    output.image = payload.image;
    output.color_image = payload.color_image;
    output.picture_mask = payload.picture_mask;
    output.tone_preservation_alpha = payload.tone_alpha;
    output.mixed_layers = payload.mixed_layers;

    let mut metadata = scale_detail_metadata(base_metadata, scale);
    metadata.source_page_index = source_page_index;
    metadata.render_region = Some(render_region);
    metadata.input_width = plan.full_source_width_px;
    metadata.input_height = plan.full_source_height_px;
    metadata.output_mode = output.metadata.output_mode;
    metadata.binarization_mode = output.metadata.binarization_mode;
    metadata.binarization_diagnostics = output.metadata.binarization_diagnostics;
    metadata.despeckle_fallback = output.metadata.despeckle_fallback;
    metadata.illumination_normalized = base_metadata.illumination_normalized;
    metadata.source_dpi = options.source_dpi();
    metadata.render_dpi = options.dpi;
    metadata.requested_render_dpi = options.requested_render_dpi();
    metadata.raster_scale_limited = options.dpi + f64::EPSILON < options.requested_render_dpi();
    metadata.canvas_scope = crate::protocol::manifest_v3::CanvasScope::Page;
    metadata.warnings = output.metadata.warnings;
    metadata.warning_events = output.metadata.warning_events;
    output.metadata = metadata;
    output.effectively_blank = false;

    let classification = base_metadata.layout_classification;
    let split_seam = base_metadata.split_seam.as_ref().map(|seam| {
        let mut seam = seam.clone();
        for point in &mut seam.points {
            point.x *= scale;
            point.y *= scale;
        }
        seam
    });
    Ok(PageCleanupResult {
        outputs: vec![output],
        classification,
        layout_confidence: base_metadata.layout_confidence,
        cutter_x: base_metadata.cutter_x.map(|x| x * scale),
        split_seam,
        reconciliation: ReconciliationMetadata {
            tier1_verdict: classification,
            reconciled: false,
            cluster_agreement: 0.0,
        },
        split_diagnostics: SplitDiagnostics::default(),
        blank_outputs_skipped: 0,
        excluded: false,
        rotation: base_metadata.rotation,
        output_mode_recommendation: None,
        source_cleanup_geometry: None,
    })
}

/// Rebuilds only the rail support intersecting the source crop, on the
/// upright zoom grid. The same source crop then follows the base inverse
/// transform for both raster sampling and the final faint-stroke veto.
fn detail_ownership_crop(
    base: &CleanupMetadata,
    plan: &DetailRenderGeometry,
    source: &GrayImage,
) -> Result<Option<BinaryImage>, super::AnalysisError> {
    let Some(geometry) = base.source_cleanup_geometry.as_ref() else {
        return Ok(None);
    };
    geometry.validate(base.rotation, None)?;
    let ribbons = geometry.ribbons();
    let (width, height) = (plan.full_source_width_px, plan.full_source_height_px);
    let (w, h) = (source.width(), source.height());
    let (x, y) = (
        plan.source_crop.x_px as usize,
        plan.source_crop.y_px as usize,
    );
    let (sheet_w, sheet_h, left, top, crop_w, crop_h) = match base.rotation {
        OrthogonalRotation::None => (width, height, x, y, w, h),
        OrthogonalRotation::Clockwise90 => (height, width, height.saturating_sub(y + h), x, h, w),
        OrthogonalRotation::Clockwise180 => (
            width,
            height,
            width.saturating_sub(x + w),
            height.saturating_sub(y + h),
            w,
            h,
        ),
        OrthogonalRotation::Clockwise270 => (height, width, y, width.saturating_sub(x + w), h, w),
    };
    let mut owned = BinaryImage::new(crop_w, crop_h);
    for knots in ribbons {
        for row in 0..crop_h {
            if let Some((from, to)) = ribbon_columns_at(&knots, top + row, sheet_w, sheet_h) {
                for column in from.saturating_sub(left)..to.saturating_sub(left).min(crop_w) {
                    owned.set(column, row, true);
                }
            }
        }
    }
    Ok((owned.count_black() > 0).then_some(owned))
}

pub(crate) struct PageRenderInput<'a, 'b, 'p> {
    pub source: &'a GrayImage,
    pub color_source: Option<&'a RgbImage>,
    pub canonical_analysis: Option<CanonicalAnalysisPlane<'b>>,
    pub trusted_foreground_mask: Option<&'a BinaryImage>,
    pub trusted_mrc_background: Option<&'a GrayImage>,
    pub options: &'a CleanupOptions,
    pub source_page_index: usize,
    pub calibration_config: CalibrationConfig,
    pub document_prior: Option<DocumentPrior>,
    pub render_policy: PageRenderPolicy<'p>,
    pub timings: &'a mut PageStageTimings,
}

pub(crate) fn render_page(
    input: PageRenderInput<'_, '_, '_>,
) -> Result<PageCleanupResult, super::AnalysisError> {
    let PageRenderInput {
        source,
        color_source,
        canonical_analysis,
        trusted_foreground_mask,
        trusted_mrc_background,
        options,
        source_page_index,
        calibration_config,
        document_prior,
        render_policy,
        timings,
    } = input;
    render_policy.check_canceled()?;
    options.validate()?;
    let recertified_options = options.without_unsealed_automatic_crops();
    let options = recertified_options.as_ref().unwrap_or(options);
    if options.excluded {
        return Ok(PageCleanupResult {
            outputs: Vec::new(),
            classification: LayoutClassification::SingleUncutPage,
            layout_confidence: 1.0,
            cutter_x: None,
            split_seam: None,
            reconciliation: ReconciliationMetadata {
                tier1_verdict: LayoutClassification::SingleUncutPage,
                reconciled: false,
                cluster_agreement: 0.0,
            },
            split_diagnostics: SplitDiagnostics::default(),
            blank_outputs_skipped: 0,
            excluded: true,
            rotation: options.rotation,
            output_mode_recommendation: None,
            source_cleanup_geometry: None,
        });
    }
    let prepared = prepare_page(
        source,
        color_source,
        canonical_analysis,
        trusted_foreground_mask,
        trusted_mrc_background,
        options,
        calibration_config,
        document_prior,
        render_policy,
        timings,
    )?;
    render_policy.check_canceled()?;
    let requested_output_mode = options.output_mode;
    let requested_normalize_illumination = options.normalize_illumination;
    let resolved_output_mode = prepared.resolved_output_mode;
    let all_source_color = all_leaves_keep_source_color(
        requested_output_mode,
        resolved_output_mode,
        &prepared.leaf_resolved_output_modes,
    );
    let mut resolved_options;
    let options =
        if resolved_output_mode.as_output_mode() == options.output_mode && !all_source_color {
            options
        } else {
            resolved_options = options.clone();
            resolved_options.output_mode = resolved_output_mode.as_output_mode();
            if all_source_color {
                resolved_options.normalize_illumination = false;
            }
            &resolved_options
        };
    let PreparedPage {
        mut rotated_source,
        mut normalized,
        analysis_normalized,
        canonical_routing_source,
        canonical_routing_dpi,
        canonical_regions,
        has_canonical_analysis,
        analysis_scale_x,
        analysis_scale_y,
        calibration,
        mut rotated_color,
        mut raw_rotated_color,
        acquisition_edge_mask,
        perception_outside_mask,
        source_cleanup_geometry,
        content_picture_mask,
        faint_stroke_masks,
        faint_core,
        picture_mask,
        halftone_zone_mask,
        spatial_tone_mask,
        chroma_picture_mask,
        tone_picture_mask,
        tone_preservation_alpha,
        text_mask,
        text_vicinity_mask,
        trusted_foreground_mask,
        split,
        leaf_kinds,
        output_mode_recommendation,
        preserve_confirmed_photo_tones,
        use_soft_alpha_foreground,
        resolved_output_mode,
        leaf_resolved_output_modes,
    } = prepared;
    // Keep analysis on its canonical pixels, and clean the source taps once
    // for both leaves before deskew, dewarp, or any output resampling.
    let analysis_normalized = analysis_normalized.unwrap_or_else(|| Arc::clone(&normalized));
    // Whiten outside-sheet scanner beds, white PDF canvas margins, and clips
    // cleanly at full resolution before binarization or tonal rendering.
    if let Some(outside_analysis) = perception_outside_mask.as_deref() {
        let full_outside =
            resample_binary_mask_nearest(outside_analysis, normalized.width(), normalized.height());
        if full_outside.count_black() > 0 {
            let norm_mut = Arc::make_mut(&mut normalized);
            for y in 0..norm_mut.height() {
                let row = norm_mut.row_mut(y);
                for (x, px) in row.iter_mut().enumerate() {
                    if full_outside.get(x, y) {
                        *px = 255;
                    }
                }
            }
            for color in [rotated_color.as_mut(), raw_rotated_color.as_mut()]
                .into_iter()
                .flatten()
            {
                if color.width() == full_outside.width() && color.height() == full_outside.height()
                {
                    for y in 0..color.height() {
                        for x in 0..color.width() {
                            if full_outside.get(x, y) {
                                color.set(x, y, [255, 255, 255]);
                            }
                        }
                    }
                }
            }
            if let Some(raw) = rotated_source.as_mut() {
                if raw.as_ref().width() == full_outside.width()
                    && raw.as_ref().height() == full_outside.height()
                {
                    let sheet = full_outside.invert();
                    *raw = Cow::Owned(crate::perception::fill_outside_with_paper(
                        raw.as_ref(),
                        &sheet,
                    ));
                }
            }
        }
    }
    let vertical_geometry = source_cleanup_geometry
        .as_ref()
        .filter(|g| !g.vertical_ownership.is_empty());
    let any_non_bw_leaf = resolved_output_mode != ResolvedOutputMode::Bw
        || leaf_resolved_output_modes
            .iter()
            .any(|mode| *mode != ResolvedOutputMode::Bw);
    let any_mixed_leaf = resolved_output_mode == ResolvedOutputMode::Mixed
        || leaf_resolved_output_modes.contains(&ResolvedOutputMode::Mixed);
    let source_ownership_mask = any_non_bw_leaf
        .then(|| {
            let geometry = vertical_geometry?;
            let mask =
                rasterize_ribbons(&geometry.ribbons(), normalized.width(), normalized.height());
            super::paper_cleanup::paint_owned_as_paper_colors(
                Arc::make_mut(&mut normalized),
                [raw_rotated_color.as_mut(), rotated_color.as_mut()],
                &mask,
            );
            if any_mixed_leaf {
                if let Some(raw) = rotated_source.as_mut() {
                    super::paper_cleanup::paint_owned_as_paper(raw.to_mut(), None, &mask);
                }
            }
            Some(mask)
        })
        .flatten();
    let working_regions = output_regions(
        normalized.width(),
        normalized.height(),
        &split,
        options.layout,
    );
    debug_assert!(regions_match_in_common_coordinates(
        &canonical_regions,
        &working_regions,
        canonical_routing_source.width(),
        canonical_routing_source.height(),
        normalized.width(),
        normalized.height(),
    ));
    let canonical_width = canonical_routing_source.width().max(1) as f64;
    let canonical_height = canonical_routing_source.height().max(1) as f64;
    let working_width = normalized.width();
    let working_height = normalized.height();
    let regions = if has_canonical_analysis {
        canonical_regions
            .iter()
            .map(|(region, half)| {
                let left = (region.x * working_width as f64 / canonical_width)
                    .round()
                    .clamp(0.0, working_width.saturating_sub(1) as f64);
                let top = (region.y * working_height as f64 / canonical_height)
                    .round()
                    .clamp(0.0, working_height.saturating_sub(1) as f64);
                let right = (region.right() * working_width as f64 / canonical_width)
                    .round()
                    .clamp(left + 1.0, working_width as f64);
                let bottom = (region.bottom() * working_height as f64 / canonical_height)
                    .round()
                    .clamp(top + 1.0, working_height as f64);
                (Rect::new(left, top, right - left, bottom - top), *half)
            })
            .collect::<Vec<_>>()
    } else {
        working_regions
    };
    let canonical_regions = canonical_regions
        .into_iter()
        .map(|(region, _)| region)
        .collect::<Vec<_>>();
    let canonical_routing_inputs = canonical_regions
        .iter()
        .map(|region| {
            crop_canonical_routing_input(
                &canonical_routing_source,
                *region,
                picture_mask.as_deref(),
                canonical_routing_dpi,
            )
        })
        .collect::<Vec<_>>();
    let canonical_leaf_sources = canonical_regions
        .iter()
        .map(|region| crop_gray_cow(&canonical_routing_source, *region))
        .collect::<Vec<_>>();
    let analysis_gray = &analysis_normalized;
    // The joint keeps the base illumination-normalized evidence meaning,
    // now on the fixed canonical plane. Leaf routes remain raw-canonical;
    // full canonical leaves own intensity anchors, while established
    // working-leaf units remain authoritative for radius/faint-ink drift.
    let all_bilevel_leaves = if leaf_resolved_output_modes.is_empty() {
        matches!(options.output_mode, OutputMode::Bw | OutputMode::Mixed)
    } else {
        leaf_resolved_output_modes
            .iter()
            .all(|mode| matches!(mode, ResolvedOutputMode::Bw | ResolvedOutputMode::Mixed))
    };
    let joint_spread_routing = (split.classification == LayoutClassification::TwoPageSpread
        && regions.len() == 2
        && all_bilevel_leaves)
        .then(|| {
            let joint_input = crop_canonical_routing_input(
                analysis_gray,
                Rect::new(
                    0.0,
                    0.0,
                    analysis_gray.width() as f64,
                    analysis_gray.height() as f64,
                ),
                picture_mask.as_deref(),
                canonical_routing_dpi,
            );
            let canonical_picture_masks = if let Some(picture_mask) = picture_mask.as_deref() {
                let canonical_mask = if picture_mask.width() == canonical_routing_source.width()
                    && picture_mask.height() == canonical_routing_source.height()
                {
                    Cow::Borrowed(picture_mask)
                } else {
                    Cow::Owned(resample_binary_mask_nearest(
                        picture_mask,
                        canonical_routing_source.width(),
                        canonical_routing_source.height(),
                    ))
                };
                canonical_regions
                    .iter()
                    .map(|region| Some(crop_binary(&canonical_mask, *region)))
                    .collect::<Vec<_>>()
            } else {
                canonical_regions.iter().map(|_| None).collect::<Vec<_>>()
            };
            (joint_input, canonical_picture_masks)
        });
    let spread_plans =
        joint_spread_routing
            .as_ref()
            .map(|(joint_routing_input, canonical_picture_masks)| {
                resolve_spread_binarization_plans(
                    joint_routing_input,
                    &canonical_routing_inputs[0],
                    &canonical_routing_inputs[1],
                    &canonical_leaf_sources[0],
                    &canonical_leaf_sources[1],
                    canonical_picture_masks[0].as_ref(),
                    canonical_picture_masks[1].as_ref(),
                    canonical_routing_dpi,
                    options,
                    calibration,
                    document_prior.and_then(|prior| prior.stroke_width_median_px),
                    document_prior.and_then(|prior| prior.x_height_median_px),
                )
            });
    let mut outputs = Vec::with_capacity(regions.len());
    let encoded_faint_strokes = if render_policy.retain_detail_evidence {
        let [preserved, rejected] =
            [faint_core.as_deref(), faint_stroke_masks[1].as_deref()].map(|mask| {
                mask.map(|mask| crate::io::png::encode_gray(&binary_to_gray(mask)))
                    .transpose()
            });
        [preserved?, rejected?]
    } else {
        [None, None]
    };
    let detail_geometry = vertical_geometry
        .filter(|_| render_policy.retain_detail_evidence)
        .cloned()
        .map(|mut geometry| {
            geometry.leaf_boundaries = None;
            geometry
        });
    let routing_paper_reference = std::sync::OnceLock::new();
    let render_half = |region: Rect,
                       half: PageHalf,
                       canonical_routing_input,
                       canonical_leaf_source: &GrayImage,
                       half_timings: &mut PageStageTimings| {
        let half_resolved_output_mode = if leaf_resolved_output_modes.len() == 2 {
            leaf_resolved_output_modes[usize::from(half == PageHalf::Right)]
        } else {
            leaf_resolved_output_modes
                .first()
                .copied()
                .unwrap_or(resolved_output_mode)
        };
        let half_source_color = requested_output_mode != OutputMode::Color
            && half_resolved_output_mode == ResolvedOutputMode::Color;
        let mut half_options_owned;
        let half_options = if half_resolved_output_mode.as_output_mode() == options.output_mode
            && half_source_color == all_source_color
        {
            options
        } else {
            half_options_owned = options.clone();
            half_options_owned.output_mode = half_resolved_output_mode.as_output_mode();
            half_options_owned.normalize_illumination = if half_source_color {
                false
            } else {
                requested_normalize_illumination
            };
            &half_options_owned
        };
        let spread_plan = spread_plans.as_ref().map(|plans| plans.for_half(half));
        let spread_plan_at_dpi = |dpi: f64| spread_plan.map(|plan| plan.at_dpi(dpi, calibration));
        run(region_rendering::Input {
            source,
            routing_source: rotated_source.as_deref().unwrap_or(&normalized),
            routing_paper_reference: &routing_paper_reference,
            normalized: &normalized,
            analysis_normalized: &analysis_normalized,
            analysis_scale_x,
            analysis_scale_y,
            canonical_routing_sample: canonical_routing_input,
            canonical_leaf_source,
            canonical_routing_dpi,
            calibration,
            color_source: if half_source_color {
                raw_rotated_color.as_ref().or(rotated_color.as_ref())
            } else {
                rotated_color.as_ref()
            },
            acquisition_edge_mask: acquisition_edge_mask.as_deref(),
            source_ownership_mask: source_ownership_mask.as_ref(),
            analysis_picture_mask: content_picture_mask.as_deref(),
            faint_stroke_masks: faint_stroke_masks.each_ref().map(|mask| mask.as_deref()),
            faint_core: faint_core.as_deref(),
            source_picture_mask: picture_mask.as_deref(),
            halftone_zone_mask: halftone_zone_mask.as_deref(),
            spatial_tone_mask: spatial_tone_mask.as_deref(),
            chroma_picture_mask: chroma_picture_mask.as_deref(),
            tone_picture_mask: tone_picture_mask.as_deref(),
            preserve_confirmed_photo_tones,
            use_soft_alpha_foreground,
            tone_preservation_alpha: tone_preservation_alpha.as_deref(),
            text_mask: text_mask.as_deref(),
            text_vicinity_mask: text_vicinity_mask.as_deref(),
            trusted_foreground_mask: trusted_foreground_mask.as_ref(),
            options: half_options,
            resolved_output_mode: half_resolved_output_mode,
            source_page_index,
            split: &split,
            spread_plan: spread_plan.as_ref(),
            spread_plan_at_dpi: &spread_plan_at_dpi,
            region,
            half,
            kind: leaf_kinds[usize::from(leaf_kinds.len() == 2 && half == PageHalf::Right)],
            create_mixed_layers: render_policy.create_mixed_layers,
            create_mixed_composite: render_policy.create_mixed_composite,
            render_policy,
            timings: half_timings,
        })
        .map(map_region_semantic_output)
    };
    if regions.len() == 2 {
        let mut iter = regions.into_iter();
        let (left_region, left_half) = iter.next().expect("two-region spread has left half");
        let (right_region, right_half) = iter.next().expect("two-region spread has right half");
        let mut left_timings = PageStageTimings::default();
        let mut right_timings = PageStageTimings::default();
        let (left_result, right_result) = scan_primitives::parallel::join(
            || {
                render_half(
                    left_region,
                    left_half,
                    &canonical_routing_inputs[0],
                    &canonical_leaf_sources[0],
                    &mut left_timings,
                )
            },
            || {
                render_half(
                    right_region,
                    right_half,
                    &canonical_routing_inputs[1],
                    &canonical_leaf_sources[1],
                    &mut right_timings,
                )
            },
        );
        *timings += left_timings;
        *timings += right_timings;
        let mut left = left_result?;
        let mut right = right_result?;
        left.metadata.faint_stroke_masks = encoded_faint_strokes.clone();
        right.metadata.faint_stroke_masks = encoded_faint_strokes;
        left.metadata.source_cleanup_geometry = detail_geometry.clone();
        right.metadata.source_cleanup_geometry = detail_geometry;
        outputs.push(left);
        outputs.push(right);
        render_policy.check_canceled()?;
    } else {
        for (((region, half), canonical_routing_input), canonical_leaf_source) in regions
            .into_iter()
            .zip(canonical_routing_inputs.iter())
            .zip(canonical_leaf_sources.iter())
        {
            let mut output = render_half(
                region,
                half,
                canonical_routing_input,
                canonical_leaf_source,
                timings,
            )?;
            output.metadata.faint_stroke_masks = encoded_faint_strokes.clone();
            output.metadata.source_cleanup_geometry = detail_geometry.clone();
            outputs.push(output);
            render_policy.check_canceled()?;
        }
    }
    let before_blank_filter = outputs.len();
    if options.skip_blank_pages && options.render_crop.is_none() {
        outputs.retain(|output| !output.effectively_blank);
    }
    let blank_outputs_skipped = before_blank_filter - outputs.len();
    Ok(PageCleanupResult {
        outputs,
        classification: split.classification,
        layout_confidence: split.confidence,
        cutter_x: split.cutter_x,
        split_seam: split.split_seam.clone(),
        reconciliation: split.reconciliation,
        split_diagnostics: split.diagnostics,
        blank_outputs_skipped,
        excluded: false,
        rotation: options.rotation,
        output_mode_recommendation,
        source_cleanup_geometry,
    })
}

struct RegionAssemblyInput<'a> {
    image: CleanupRaster,
    color_image: Option<RgbImage>,
    picture_mask: Option<BinaryImage>,
    tone_alpha: Option<GrayImage>,
    mixed_layers: Option<MixedLayers>,
    effectively_blank: bool,
    timings: &'a mut PageStageTimings,
    output_processing_started: Instant,
    render_started: Instant,
    deskew: DeskewResult,
    effective_dewarp: Option<DewarpOptions>,
    automatic_dewarp: Option<AutoDewarpResult>,
    conservation_warnings: Vec<String>,
    options: &'a CleanupOptions,
    crop_enabled: bool,
    content: ContentResult,
    content_diagnostics: Option<ContentDiagnostics>,
    source_page_index: usize,
    half: PageHalf,
    split: &'a SplitResult,
    region: Rect,
    source_content_box: Option<Rect>,
    output_rect: Rect,
    render_region: Option<Rect>,
    text_tone_diagnostics: Option<TextToneDiagnostics>,
    binarization_mode: Option<crate::BinarizationMode>,
    binarization_diagnostics: Option<BinarizationDiagnostics>,
    ink_consistency_diagnostics: Option<InkConsistencyDiagnostics>,
    despeckle_fallback: bool,
    forward_transform: Option<Affine>,
    inverse_transform: Option<Affine>,
    dewarp_mapping: Option<DewarpMappingGrid>,
    output_width: usize,
    output_height: usize,
    source: &'a GrayImage,
    emitted_output_mode: OutputMode,
    trusted_mrc_background_preserved: bool,
    trusted_selection_applied: bool,
    /// The raster resolution the leaf was handed, before any bilevel
    /// enlargement: what a render-limit warning compares with the request.
    base_dpi: f64,
}

fn assemble_region_result(
    input: RegionAssemblyInput<'_>,
) -> Result<RegionSemanticOutput, super::AnalysisError> {
    let RegionAssemblyInput {
        image,
        color_image,
        picture_mask,
        tone_alpha,
        mixed_layers,
        effectively_blank,
        timings,
        output_processing_started,
        render_started,
        deskew,
        effective_dewarp,
        automatic_dewarp,
        mut conservation_warnings,
        options,
        crop_enabled,
        content,
        content_diagnostics,
        source_page_index,
        half,
        split,
        region,
        source_content_box,
        output_rect,
        render_region,
        text_tone_diagnostics,
        binarization_mode,
        binarization_diagnostics,
        ink_consistency_diagnostics,
        despeckle_fallback,
        forward_transform,
        inverse_transform,
        dewarp_mapping,
        output_width,
        output_height,
        source,
        emitted_output_mode,
        trusted_mrc_background_preserved,
        trusted_selection_applied,
        base_dpi,
    } = input;
    timings.output_processing_ms += output_processing_started.elapsed().as_secs_f64() * 1_000.0;
    timings.render_ms += render_started.elapsed().as_secs_f64() * 1_000.0;
    let mut warnings = if deskew.accepted || effective_dewarp.is_some() {
        Vec::new()
    } else {
        vec![format!(
            "Deskew confidence {:.3} was below the 2.0 acceptance threshold",
            deskew.confidence
        )]
    };
    warnings.append(&mut conservation_warnings);
    if options.crop_content && !crop_enabled && content.content.is_none() {
        warnings.push("Content crop was skipped because no content box was detected".into());
    }
    if let Some(auto) = &automatic_dewarp {
        if auto.fixed_depth_too_large {
            warnings.push(
                "The selected dewarp depth would stretch this page too much. Try a smaller depth or use automatic depth.".into(),
            );
        } else if auto.model.is_none() && auto.confidence < 0.6 {
            warnings.push(format!(
                "Experimental automatic dewarp confidence {:.3} was below 0.6; no dewarp was applied",
                auto.confidence
            ));
        }
    }
    let source_dpi = options.source_dpi();
    let requested_render_dpi = options.requested_render_dpi();
    let raster_scale_limited = base_dpi + f64::EPSILON < requested_render_dpi;
    let mut warning_events = Vec::new();
    if raster_scale_limited {
        warning_events.push(CleanupWarningEvent::RenderDpiLimited {
            applied_dpi_thousandths: quantize_decimal(base_dpi, 3),
            requested_dpi_thousandths: quantize_decimal(requested_render_dpi, 3),
        });
    }
    Ok(RegionSemanticOutput {
        image,
        color_image,
        picture_mask,
        tone_preservation_alpha: tone_alpha,
        mixed_layers,
        effectively_blank,
        metadata: CleanupMetadata {
            version: crate::protocol::manifest_v3::VERSION,
            source_page_index,
            half,
            detected_skew_degrees: deskew.angle_degrees,
            skew_confidence: deskew.confidence,
            skew_applied: deskew.accepted,
            manual_skew: options.manual_skew_degrees.is_some(),
            layout_classification: split.classification,
            layout_confidence: split.confidence,
            cutter_x: split.cutter_x,
            split_geometry: split.pages.clone(),
            split_seam: split.split_seam.as_ref().map(|seam| {
                crate::protocol::manifest_v3::SplitSeamPolyline {
                    points: seam.points.clone(),
                }
            }),
            source_region: region,
            content_box: source_content_box,
            crop_rect: output_rect,
            content_diagnostics,
            applied_margins: if crop_enabled {
                content.margins
            } else {
                [0.0; 4]
            }
            .into(),
            soft_margins_pixels: [0; 4],
            uniform_canvas: false,
            canvas_policy: MatchedCanvasPolicy::Intrinsic,
            canvas_overflow: false,
            matched_canvas_target_width: None,
            matched_canvas_target_height: None,
            matched_canvas_target_width_points: None,
            matched_canvas_target_height_points: None,
            matched_canvas_content_width: None,
            matched_canvas_content_height: None,
            matched_canvas_optical_placement: false,
            matched_canvas_optical_content_left: None,
            matched_canvas_optical_content_right: None,
            matched_canvas_intrinsic_overflow_left: 0,
            matched_canvas_intrinsic_overflow_right: 0,
            matched_canvas_intrinsic_overflow_top: 0,
            fold_clip_left: 0,
            fold_clip_right: 0,
            ink_landmark_intrinsic_x: None,
            pdf_image_placement: None,
            source_pdf_placement: None,
            output_mode: emitted_output_mode,
            bilevel_written: false,
            layered_written: false,
            layered_foreground_kind: None,
            layered_background_dpi: None,
            layered_foreground_dpi: None,
            trusted_mrc_background_preserved,
            trusted_selection_applied,
            illumination_normalized: options.normalize_illumination,
            text_tone_diagnostics,
            faint_stroke_masks: Default::default(),
            source_cleanup_geometry: None,
            binarization_mode,
            binarization_diagnostics,
            ink_consistency_diagnostics,
            despeckle_fallback,
            forward_transform,
            inverse_transform,
            dewarp_model: effective_dewarp,
            dewarp_mapping,
            dewarp_confidence: automatic_dewarp
                .as_ref()
                .filter(|result| !result.fixed_depth_too_large)
                .map(|result| result.confidence),
            input_width: source.width(),
            input_height: source.height(),
            output_width,
            output_height,
            intrinsic_raster_width: Some(output_width),
            intrinsic_raster_height: Some(output_height),
            render_region,
            canvas_width: output_width,
            canvas_height: output_height,
            placement_offset_x: 0,
            placement_offset_y: 0,
            rotation: options.rotation,
            canvas_scope: crate::protocol::manifest_v3::CanvasScope::Page,
            resample_passes: 1,
            source_dpi,
            render_dpi: options.dpi,
            requested_render_dpi,
            raster_scale_limited,
            warnings,
            warning_events,
        },
    })
}

struct OutputProcessingInput<'a> {
    faint_strokes: Option<BinaryImage>,
    rendered_faint_writing: Option<BinaryImage>,
    rendered_gray: GrayImage,
    rendered_source_gray: Option<GrayImage>,
    spread_source: &'a GrayImage,
    rendered_color: Option<RgbImage>,
    rendered_picture_mask: Option<BinaryImage>,
    rendered_chroma_picture_mask: Option<BinaryImage>,
    rendered_text_vicinity_mask: Option<BinaryImage>,
    rendered_text_mask: Option<BinaryImage>,
    rendered_trusted_foreground_mask: Option<BinaryImage>,
    rendered_acquisition_edge_mask: Option<BinaryImage>,
    rendered_manual_picture_mask: Option<BinaryImage>,
    rendered_manual_protected_mask: Option<BinaryImage>,
    rendered_tone_alpha: Option<GrayImage>,
    canonical_routing_sample: &'a GrayImage,
    options: &'a CleanupOptions,
    resolved_output_mode: ResolvedOutputMode,
    spread_plan: Option<&'a SpreadBinarizationPlan>,
    calibration: PageCalibration,
    source_page_index: usize,
    half: PageHalf,
    split: &'a SplitResult,
    region: Rect,
    render_plan: &'a ComposedRenderPlan,
    source_content_box: Option<Rect>,
    crop_enabled: bool,
    deskew: DeskewResult,
    effective_dewarp: Option<DewarpOptions>,
    automatic_dewarp: Option<AutoDewarpResult>,
    content: ContentResult,
    content_diagnostics: Option<ContentDiagnostics>,
    output_rect: Rect,
    render_region: Option<Rect>,
    sampled_region: Option<Rect>,
    text_tone_diagnostics: Option<TextToneDiagnostics>,
    forward_transform: Option<Affine>,
    inverse_transform: Option<Affine>,
    dewarp_mapping: Option<DewarpMappingGrid>,
    output_width: usize,
    output_height: usize,
    source: &'a GrayImage,
    render_started: Instant,
    timings: &'a mut PageStageTimings,
    create_mixed_layers: bool,
    create_mixed_composite: bool,
    preserve_confirmed_photo_tones: bool,
    use_soft_alpha_foreground: bool,
    canonical_leaf_source: &'a GrayImage,
    canonical_routing_dpi: f64,
    content_present: bool,
    kind: blankness_policy::LeafKind,
    normalized_width: usize,
    normalized_height: usize,
    base_dpi: f64,
    analyze_layout: bool,
    rendered_source_ownership: Option<&'a BinaryImage>,
}

struct OutputModeProcessingInput<'a> {
    kind: blankness_policy::LeafKind,
    rendered_gray: GrayImage,
    rendered_source_gray: Option<GrayImage>,
    spread_source: &'a GrayImage,
    rendered_color: Option<RgbImage>,
    rendered_picture_mask: Option<BinaryImage>,
    rendered_chroma_picture_mask: Option<BinaryImage>,
    rendered_text_vicinity_mask: Option<BinaryImage>,
    rendered_text_mask: Option<BinaryImage>,
    rendered_trusted_foreground_mask: Option<BinaryImage>,
    rendered_acquisition_edge_mask: Option<BinaryImage>,
    rendered_manual_picture_mask: Option<BinaryImage>,
    rendered_manual_protected_mask: Option<BinaryImage>,
    rendered_faint_writing: Option<BinaryImage>,
    canonical_routing_sample: &'a GrayImage,
    options: &'a CleanupOptions,
    resolved_output_mode: ResolvedOutputMode,
    spread_plan: Option<&'a SpreadBinarizationPlan>,
    calibration: PageCalibration,
    source_page_index: usize,
    half: PageHalf,
    split: &'a SplitResult,
    region: Rect,
    render_plan: &'a ComposedRenderPlan,
    source_content_box: Option<Rect>,
    deskew: DeskewResult,
    effective_dewarp: bool,
    fold_edge_blank_leaf: bool,
    unowned_fold_edge_blank_leaf: bool,
    suppress_bilevel_collapse: bool,
    effectively_blank: bool,
    pale_tonal_structure: bool,
    create_mixed_layers: bool,
    create_mixed_composite: bool,
    preserve_confirmed_photo_tones: bool,
    use_soft_alpha_foreground: bool,
    ink_ownership_mask: Option<BinaryImage>,
    normalized_width: usize,
    normalized_height: usize,
    output_width: usize,
    output_height: usize,
    analyze_layout: bool,
    timings: &'a mut PageStageTimings,
    rendered_source_ownership: Option<&'a BinaryImage>,
}

struct OutputModeProcessingOutput {
    image: CleanupRaster,
    color_image: Option<RgbImage>,
    rendered_picture_mask: Option<BinaryImage>,
    binarization_mode: Option<crate::BinarizationMode>,
    binarization_diagnostics: Option<BinarizationDiagnostics>,
    despeckle_fallback: bool,
    mixed_layers: Option<MixedLayers>,
    emitted_output_mode: OutputMode,
    ink_consistency_diagnostics: Option<InkConsistencyDiagnostics>,
    conservation_warnings: Vec<String>,
}

fn process_output_mode(input: OutputModeProcessingInput<'_>) -> OutputModeProcessingOutput {
    let OutputModeProcessingInput {
        kind,
        rendered_gray,
        rendered_source_gray,
        spread_source,
        rendered_color,
        rendered_picture_mask,
        rendered_chroma_picture_mask,
        rendered_text_vicinity_mask,
        rendered_text_mask,
        rendered_trusted_foreground_mask,
        rendered_acquisition_edge_mask,
        rendered_manual_picture_mask,
        rendered_manual_protected_mask,
        rendered_faint_writing,
        canonical_routing_sample,
        options,
        resolved_output_mode,
        spread_plan,
        calibration,
        source_page_index,
        half,
        split,
        region,
        render_plan,
        source_content_box,
        deskew,
        effective_dewarp,
        fold_edge_blank_leaf,
        unowned_fold_edge_blank_leaf,
        suppress_bilevel_collapse,
        effectively_blank,
        pale_tonal_structure,
        create_mixed_layers,
        create_mixed_composite,
        preserve_confirmed_photo_tones,
        use_soft_alpha_foreground,
        ink_ownership_mask,
        normalized_width,
        normalized_height,
        output_width,
        output_height,
        analyze_layout,
        timings,
        rendered_source_ownership,
    } = input;
    let mut ink_consistency_diagnostics = None;
    let mut conservation_warnings = Vec::new();
    let mut emitted_output_mode = resolved_output_mode.as_output_mode();
    let (
        image,
        color_image,
        binarization_mode,
        binarization_diagnostics,
        despeckle_fallback,
        mixed_layers,
    ) = if let (
        blankness_policy::LeafKind::Sparse(paper),
        ResolvedOutputMode::Bw | ResolvedOutputMode::Grayscale,
    ) = (kind, resolved_output_mode)
    {
        let mut gray = rendered_source_gray.unwrap_or(rendered_gray);
        if let Some(level) = paper {
            for value in gray.data_mut() {
                // Lift the paper most. Keep a little more density on pencil
                // edges, with a continuous ramp and no foreground cutoff.
                let depth = level.saturating_sub(*value);
                let lift = (255 - level).saturating_sub((depth / 4).min(4));
                *value = value.saturating_add(lift);
            }
        }
        emitted_output_mode = OutputMode::Grayscale;
        (CleanupRaster::Gray(gray), None, None, None, false, None)
    } else if effectively_blank {
        let emit_bilevel_blank = matches!(
            resolved_output_mode,
            ResolvedOutputMode::Bw | ResolvedOutputMode::Mixed
        ) || options.output_mode == OutputMode::Auto;
        if emit_bilevel_blank && options.output_mode == OutputMode::Auto {
            emitted_output_mode = OutputMode::Bw;
        }
        (
            if emit_bilevel_blank {
                CleanupRaster::Bilevel(BinaryImage::new(output_width, output_height))
            } else {
                CleanupRaster::Gray(GrayImage::new(output_width, output_height, 255))
            },
            if !emit_bilevel_blank
                && resolved_output_mode == ResolvedOutputMode::Color
                && rendered_color.is_some()
            {
                Some(RgbImage::new(output_width, output_height, [255; 3]))
            } else {
                None
            },
            None,
            None,
            false,
            None,
        )
    } else {
        match resolved_output_mode {
            ResolvedOutputMode::Bw => {
                let BilevelProcessingOutput {
                    image,
                    binarization_mode,
                    binarization_diagnostics,
                    despeckle_fallback,
                    emitted_output_mode: branch_output_mode,
                    ink_consistency_diagnostics: branch_ink_diagnostics,
                    conservation_warnings: branch_warnings,
                } = process_bilevel_output(BilevelProcessingInput {
                    rendered_gray,
                    rendered_source_gray: rendered_source_gray
                        .expect(SOURCE_GRAY_FOR_BILEVEL_MODES),
                    spread_source,
                    canonical_routing_sample,
                    options,
                    spread_plan,
                    calibration,
                    rendered_picture_mask: rendered_picture_mask.as_ref(),
                    rendered_text_mask: rendered_text_mask.as_ref(),
                    rendered_text_vicinity_mask: rendered_text_vicinity_mask.as_ref(),
                    rendered_trusted_foreground_mask: rendered_trusted_foreground_mask.as_ref(),
                    rendered_acquisition_edge_mask: rendered_acquisition_edge_mask.as_ref(),
                    rendered_manual_picture_mask: rendered_manual_picture_mask.as_ref(),
                    rendered_manual_protected_mask: rendered_manual_protected_mask.as_ref(),
                    ink_ownership_mask: ink_ownership_mask.as_ref(),
                    normalized_width,
                    normalized_height,
                    source_page_index,
                    half,
                    split,
                    region,
                    render_plan,
                    source_content_box,
                    fold_edge_blank_leaf,
                    unowned_fold_edge_blank_leaf,
                    suppress_bilevel_collapse,
                    effectively_blank,
                    pale_tonal_structure,
                    timings,
                });
                ink_consistency_diagnostics = branch_ink_diagnostics;
                conservation_warnings = branch_warnings;
                emitted_output_mode = branch_output_mode;
                (
                    image,
                    None,
                    binarization_mode,
                    binarization_diagnostics,
                    despeckle_fallback,
                    None,
                )
            }
            ResolvedOutputMode::Mixed => {
                let MixedProcessingOutput {
                    image,
                    color_image,
                    binarization_mode,
                    binarization_diagnostics,
                    despeckle_fallback,
                    mixed_layers,
                    emitted_output_mode: branch_output_mode,
                    conservation_warnings: branch_warnings,
                } = process_mixed_output(MixedProcessingInput {
                    rendered_source_ownership,
                    rendered_gray,
                    rendered_source_gray: rendered_source_gray
                        .expect(SOURCE_GRAY_FOR_BILEVEL_MODES),
                    spread_source,
                    rendered_color: &rendered_color,
                    rendered_picture_mask: &rendered_picture_mask,
                    rendered_chroma_picture_mask: &rendered_chroma_picture_mask,
                    rendered_text_vicinity_mask: &rendered_text_vicinity_mask,
                    rendered_text_mask: &rendered_text_mask,
                    rendered_trusted_foreground_mask: &rendered_trusted_foreground_mask,
                    rendered_acquisition_edge_mask: rendered_acquisition_edge_mask.as_ref(),
                    rendered_manual_picture_mask: rendered_manual_picture_mask.as_ref(),
                    rendered_manual_protected_mask: rendered_manual_protected_mask.as_ref(),
                    canonical_routing_sample,
                    options,
                    spread_plan,
                    calibration,
                    ink_ownership_mask: &ink_ownership_mask,
                    source_page_index,
                    half,
                    split,
                    region,
                    render_plan,
                    source_content_box,
                    fold_edge_blank_leaf,
                    unowned_fold_edge_blank_leaf,
                    suppress_bilevel_collapse,
                    pale_tonal_structure,
                    preserve_confirmed_photo_tones,
                    use_soft_alpha_foreground,
                    create_mixed_layers,
                    create_mixed_composite,
                    deskew,
                    effective_dewarp,
                    timings,
                });
                emitted_output_mode = branch_output_mode;
                conservation_warnings = branch_warnings;
                (
                    image,
                    color_image,
                    binarization_mode,
                    binarization_diagnostics,
                    despeckle_fallback,
                    mixed_layers,
                )
            }
            ResolvedOutputMode::Grayscale | ResolvedOutputMode::Color => {
                let mut rendered_gray = rendered_gray;
                // Detail tiles skip layout/picture detection (`analyze_layout == false`)
                // and already replay base-page whitening via `replay_canonical_detail_transfer`.
                // Running `whiten_unmarked_paper` without a picture mask punches pure-white
                // holes into bright photo highlights (sky, clouds, sunlit surfaces).
                if resolved_output_mode == ResolvedOutputMode::Grayscale && analyze_layout {
                    super::paper_cleanup::whiten_unmarked_paper_protected(
                        &mut rendered_gray,
                        rendered_picture_mask.as_ref(),
                        rendered_faint_writing.as_ref(),
                        [
                            rendered_manual_picture_mask.as_ref(),
                            rendered_manual_protected_mask.as_ref(),
                        ],
                        rendered_acquisition_edge_mask.as_ref(),
                        calibration,
                        options.dpi,
                    );
                }
                // A continuous-tone page is the image itself. An empty
                // foreground would route the entire page through the low-DPI
                // background encoder intended for separable mixed content.
                let color = (resolved_output_mode == ResolvedOutputMode::Color)
                    .then_some(rendered_color)
                    .flatten();
                (
                    CleanupRaster::Gray(rendered_gray),
                    color,
                    None,
                    None,
                    false,
                    None,
                )
            }
        }
    };
    OutputModeProcessingOutput {
        image,
        color_image,
        rendered_picture_mask,
        binarization_mode,
        binarization_diagnostics,
        despeckle_fallback,
        mixed_layers,
        emitted_output_mode,
        ink_consistency_diagnostics,
        conservation_warnings,
    }
}

fn process_region_output(
    input: OutputProcessingInput<'_>,
) -> Result<RegionSemanticOutput, super::AnalysisError> {
    let OutputProcessingInput {
        kind,
        faint_strokes,
        rendered_faint_writing,
        rendered_gray,
        rendered_source_gray,
        spread_source,
        rendered_color,
        rendered_picture_mask,
        rendered_chroma_picture_mask,
        rendered_text_vicinity_mask,
        rendered_text_mask,
        rendered_trusted_foreground_mask,
        rendered_acquisition_edge_mask,
        rendered_manual_picture_mask,
        rendered_manual_protected_mask,
        rendered_tone_alpha,
        canonical_routing_sample,
        options,
        resolved_output_mode,
        spread_plan,
        calibration,
        source_page_index,
        half,
        split,
        region,
        render_plan,
        source_content_box,
        crop_enabled,
        deskew,
        effective_dewarp,
        automatic_dewarp,
        content,
        content_diagnostics,
        output_rect,
        render_region,
        sampled_region,
        text_tone_diagnostics,
        forward_transform,
        inverse_transform,
        dewarp_mapping,
        output_width,
        output_height,
        source,
        render_started,
        timings,
        create_mixed_layers,
        create_mixed_composite,
        preserve_confirmed_photo_tones,
        use_soft_alpha_foreground,
        canonical_leaf_source,
        canonical_routing_dpi,
        content_present,
        normalized_width,
        normalized_height,
        base_dpi,
        analyze_layout,
        rendered_source_ownership,
    } = input;
    let output_processing_started = Instant::now();
    let BlanknessPolicyOutput {
        rendered_picture_mask: policy_picture_mask,
        rendered_text_mask: policy_text_mask,
        rendered_trusted_foreground_mask: policy_trusted_foreground_mask,
        ink_ownership_mask,
        pale_tonal_structure,
        effectively_blank,
        fold_edge_blank_leaf,
        unowned_fold_edge_blank_leaf,
        suppress_bilevel_collapse,
        trusted_selection_applied,
        trusted_mrc_background_preserved,
    } = resolve_blankness_policy(BlanknessPolicyInput {
        canonical_leaf_source,
        canonical_routing_dpi,
        kind,
        content_present,
        // Continuous-tone detail already carries the finished base tones,
        // including white on blank leaves. A crop cannot vote again.
        leaf_manual_override: (!analyze_layout
            && matches!(
                resolved_output_mode,
                ResolvedOutputMode::Grayscale | ResolvedOutputMode::Color
            ))
            || matches!(kind, blankness_policy::LeafKind::Sparse(_))
            || options.has_leaf_manual_override(
                half,
                region,
                (normalized_width, normalized_height),
            ),
        options,
        manual_protected_mask: rendered_manual_protected_mask.as_ref(),
        rendered_picture_mask,
        rendered_text_mask,
        rendered_trusted_foreground_mask,
        half,
    });
    let rendered_picture_mask = policy_picture_mask;
    let rendered_text_mask = policy_text_mask;
    let rendered_trusted_foreground_mask = policy_trusted_foreground_mask;
    let OutputModeProcessingOutput {
        mut image,
        color_image,
        rendered_picture_mask,
        binarization_mode,
        binarization_diagnostics,
        despeckle_fallback,
        mixed_layers,
        emitted_output_mode,
        ink_consistency_diagnostics,
        conservation_warnings,
    } = process_output_mode(OutputModeProcessingInput {
        kind,
        rendered_source_ownership,
        rendered_gray,
        rendered_source_gray,
        spread_source,
        rendered_color,
        rendered_picture_mask,
        rendered_chroma_picture_mask,
        rendered_text_vicinity_mask,
        rendered_text_mask,
        rendered_trusted_foreground_mask,
        rendered_acquisition_edge_mask,
        rendered_manual_picture_mask,
        rendered_manual_protected_mask,
        rendered_faint_writing,
        canonical_routing_sample,
        options,
        resolved_output_mode,
        spread_plan,
        calibration,
        source_page_index,
        half,
        split,
        region,
        render_plan,
        source_content_box,
        deskew,
        effective_dewarp: effective_dewarp.is_some(),
        fold_edge_blank_leaf,
        unowned_fold_edge_blank_leaf,
        suppress_bilevel_collapse,
        effectively_blank,
        pale_tonal_structure,
        create_mixed_layers,
        create_mixed_composite,
        preserve_confirmed_photo_tones,
        use_soft_alpha_foreground,
        ink_ownership_mask,
        normalized_width,
        normalized_height,
        output_width,
        output_height,
        analyze_layout,
        timings,
    });
    if let (CleanupRaster::Bilevel(binary), Some(strokes)) = (&mut image, faint_strokes) {
        *binary = binary.or(&strokes);
    }
    let PayloadCropOutput {
        image,
        color_image,
        picture_mask: rendered_picture_mask,
        tone_alpha: rendered_tone_alpha,
        mixed_layers,
    } = apply_payload_crop(PayloadCropInput {
        image,
        color_image,
        picture_mask: rendered_picture_mask,
        tone_alpha: rendered_tone_alpha,
        mixed_layers,
        render_region,
        sampled_region,
    });
    assemble_region_result(RegionAssemblyInput {
        image,
        color_image,
        picture_mask: rendered_picture_mask,
        tone_alpha: rendered_tone_alpha,
        mixed_layers,
        effectively_blank,
        timings,
        output_processing_started,
        render_started,
        deskew,
        effective_dewarp,
        automatic_dewarp,
        conservation_warnings,
        options,
        crop_enabled,
        content,
        content_diagnostics,
        source_page_index,
        half,
        split,
        region,
        source_content_box,
        output_rect,
        render_region,
        text_tone_diagnostics,
        binarization_mode,
        binarization_diagnostics,
        ink_consistency_diagnostics,
        despeckle_fallback,
        forward_transform,
        inverse_transform,
        dewarp_mapping,
        output_width,
        output_height,
        source,
        emitted_output_mode,
        trusted_mrc_background_preserved,
        trusted_selection_applied,
        base_dpi,
    })
}

pub(crate) struct TransformPreparationInput<'a, 'b> {
    pub measure_content: bool,
    pub analysis_working: Cow<'b, GrayImage>,
    pub color_source: Option<&'a RgbImage>,
    pub analysis_acquisition_working: Option<BinaryImage>,
    pub analysis_picture_working: Option<BinaryImage>,
    pub deskew_picture_working: Option<BinaryImage>,
    pub manual_picture_crop_authority: Option<BinaryImage>,
    pub faint_stroke_masks: [Option<BinaryImage>; 2],
    pub options: &'a CleanupOptions,
    pub half: PageHalf,
    pub region: Rect,
    pub working_width: usize,
    pub working_height: usize,
    pub local_scale_x: f64,
    pub local_scale_y: f64,
    pub calibration: PageCalibration,
    pub timings: &'a mut PageStageTimings,
}

pub(crate) struct TransformPreparationOutput<'b> {
    pub deskew: DeskewResult,
    pub local_deskew_forward: Affine,
    pub local_deskew_inverse: Affine,
    pub automatic_dewarp: Option<AutoDewarpResult>,
    pub analysis: Cow<'b, GrayImage>,
    pub acquisition_mask: Option<BinaryImage>,
    pub picture_mask: Option<BinaryImage>,
    pub manual_picture_crop_authority: Option<BinaryImage>,
    pub faint_stroke_masks: [Option<BinaryImage>; 2],
    pub dewarp_model: Option<DewarpModel>,
    pub effective_dewarp: Option<DewarpOptions>,
}

fn prepare_region_transforms<'b, const FORCE_CONTENT_TRANSFORMS: bool>(
    input: TransformPreparationInput<'_, 'b>,
) -> Result<TransformPreparationOutput<'b>, super::AnalysisError> {
    let TransformPreparationInput {
        measure_content,
        analysis_working,
        color_source,
        analysis_acquisition_working,
        analysis_picture_working,
        deskew_picture_working,
        manual_picture_crop_authority,
        faint_stroke_masks,
        options,
        half,
        region,
        working_width,
        working_height,
        local_scale_x,
        local_scale_y,
        calibration,
        timings,
    } = input;
    let deskew_started = Instant::now();
    let deskew = if options.ocr_polarity_only {
        // Polarity-only OCR must not quietly become scan cleanup through
        // automatic geometry correction. Keep the source coordinate system
        // unchanged; the caller already owns the rendered-page alignment.
        DeskewResult {
            angle_degrees: 0.0,
            confidence: 1.0,
            accepted: false,
        }
    } else if let Some(angle_degrees) = options
        .manual_skew_degrees
        .or_else(|| options.automatic_skew_for(half))
    {
        DeskewResult {
            angle_degrees,
            confidence: 1.0,
            accepted: true,
        }
    } else {
        let deskew_exclusion = match (
            deskew_picture_working.as_ref(),
            analysis_acquisition_working.as_ref(),
        ) {
            (Some(pic), Some(acq)) => Some(std::borrow::Cow::Owned(pic.or(acq))),
            (Some(pic), None) => Some(std::borrow::Cow::Borrowed(pic)),
            (None, Some(acq)) => Some(std::borrow::Cow::Borrowed(acq)),
            (None, None) => None,
        };
        crate::deskew::detect_skew_excluding(
            &analysis_working,
            calibration.effective_dpi,
            deskew_exclusion.as_deref(),
        )
    };
    timings.deskew_ms += deskew_started.elapsed().as_secs_f64() * 1_000.0;
    let local_deskew_forward = deskew_transform(working_width, working_height, deskew);
    let local_deskew_inverse = local_deskew_forward
        .inverse()
        .ok_or("Deskew transform is not invertible")?;
    let analysis_deskew_forward =
        deskew_transform(analysis_working.width(), analysis_working.height(), deskew);
    let analysis_deskew_inverse = analysis_deskew_forward
        .inverse()
        .ok_or("Cleanup analysis deskew transform is not invertible")?;
    let automatic_dewarp = if !options.ocr_polarity_only
        && options.dewarp.is_none()
        && options.experimental.auto_dewarp
    {
        // Curve detection is designed for the ~200-DPI working scale; handing
        // it the full-resolution crop together with the capped analysis DPI
        // made its internal downscale a no-op and ran thresholding, labeling
        // and snake tracing on the full raster. Detect on the analysis-scale
        // crop and map the curves back into region coordinates.
        let mut detected = detect_curves_at_dpi_with_depth(
            &analysis_working,
            calibration.effective_dpi,
            options.experimental.auto_dewarp_depth,
        );
        if let Some(model) = detected.model.as_ref() {
            let covers_without_acquisition =
                |mask: &BinaryImage, min_area: usize| match analysis_acquisition_working.as_ref() {
                    Some(acq) if acq.width() == mask.width() && acq.height() == mask.height() => {
                        crate::auto_dewarp::model_covers_mask(model, &mask.subtract(acq), min_area)
                    }
                    _ => crate::auto_dewarp::model_covers_mask(model, mask, min_area),
                };
            let manual_picture_covered = manual_picture_crop_authority
                .as_ref()
                .is_none_or(|mask| crate::auto_dewarp::model_covers_mask(model, mask, 1));
            let detected_picture_covered = analysis_picture_working
                .as_ref()
                .is_none_or(|mask| covers_without_acquisition(mask, 16));
            let chroma_covered = if manual_picture_covered && detected_picture_covered {
                color_source.is_none_or(|rgb| {
                    let cropped = crop_rgb(rgb, region);
                    let analysis_color = crate::engine::output_geometry::resample_rgb_if_needed(
                        &cropped,
                        analysis_working.width(),
                        analysis_working.height(),
                    );
                    independent_chroma_mask(&analysis_working, Some(&analysis_color), 0)
                        .is_none_or(|chroma| covers_without_acquisition(&chroma, 16))
                })
            } else {
                false
            };
            if !manual_picture_covered || !detected_picture_covered || !chroma_covered {
                detected.model = None;
                detected.confidence = 0.0;
            }
        }
        detected.model = detected.model.map(|model| {
            transform_dewarp_options(
                &model,
                Affine::scaling(
                    1.0 / local_scale_x.max(f64::EPSILON),
                    1.0 / local_scale_y.max(f64::EPSILON),
                )
                .then(Affine::translation(region.x, region.y)),
            )
        });
        Some(detected)
    } else {
        None
    };
    // These analysis-space rasters serve only fresh content measurement. Keep
    // transform/model validation and deskew metadata even when a recorded box
    // or blank verdict makes the rasterization unnecessary.
    let transform_content = FORCE_CONTENT_TRANSFORMS || measure_content;
    let deskew_content = transform_content && deskew.accepted;
    let non_identity = FORCE_CONTENT_TRANSFORMS || analysis_deskew_inverse != Affine::IDENTITY;
    let deskewed_analysis = if deskew_content
        && (non_identity || analysis_working.stride() != analysis_working.width())
    {
        Cow::Owned(render_affine_gray(
            &analysis_working,
            analysis_working.width(),
            analysis_working.height(),
            analysis_deskew_inverse,
        ))
    } else {
        analysis_working
    };
    let deskew_mask = |mask: Option<BinaryImage>| {
        mask.map(|mask| {
            if deskew_content && non_identity {
                render_binary_mask(&mask, mask.width(), mask.height(), |point| {
                    Some(analysis_deskew_inverse.apply(point))
                })
            } else {
                mask
            }
        })
    };
    let deskewed_acquisition_mask = deskew_mask(analysis_acquisition_working);
    let deskewed_picture_mask = deskew_mask(analysis_picture_working);
    let deskewed_manual_picture_crop_authority = deskew_mask(manual_picture_crop_authority);
    let deskewed_faint_stroke_masks = faint_stroke_masks.map(deskew_mask);
    let source_rotated_to_deskewed =
        Affine::translation(-region.x, -region.y).then(local_deskew_forward);
    let candidate_dewarp = if options.ocr_polarity_only {
        None
    } else {
        options.dewarp.clone().or_else(|| {
            automatic_dewarp
                .as_ref()
                .and_then(|result| result.model.clone())
        })
    };
    let transformed_dewarp = candidate_dewarp
        .as_ref()
        .map(|model| transform_dewarp_options(model, source_rotated_to_deskewed));
    let dewarp_model = if options.dewarp.is_some() {
        transformed_dewarp
            .as_ref()
            .map(DewarpModel::from_options)
            .transpose()
            .map_err(|error| error.to_string())?
    } else {
        transformed_dewarp
            .as_ref()
            .and_then(|model| DewarpModel::from_options(model).ok())
    };
    let effective_dewarp = dewarp_model.as_ref().and(candidate_dewarp);
    let dewarped_analysis = dewarp_model
        .as_ref()
        .filter(|_| transform_content)
        .map(|model| {
            let width = deskewed_analysis.width();
            let height = deskewed_analysis.height();
            let width_f64 = width.max(1) as f64;
            let height_f64 = height.max(1) as f64;
            let table = model.precompute_table(
                width,
                height,
                |x| Some(x as f64 / width_f64),
                |y| Some(y as f64 / height_f64),
            );
            crate::dewarp::rasterize_inverse_area_grid_with(
                &deskewed_analysis,
                width,
                height,
                |x, y| {
                    table
                        .map_corner(x, y)
                        .map(|mapped| Point::new(mapped.x * local_scale_x, mapped.y * local_scale_y))
                },
            )
        });
    let dewarp_mask = |mask: Option<BinaryImage>| {
        dewarp_model
            .as_ref()
            .filter(|_| transform_content)
            .and_then(|model| {
                mask.as_ref().map(|mask| {
                    let (width, height) = (mask.width(), mask.height());
                    render_binary_mask(mask, width, height, |point| {
                        model
                            .map_unit_to_source(point.x / width as f64, point.y / height as f64)
                            .map(|mapped| {
                                Point::new(mapped.x * local_scale_x, mapped.y * local_scale_y)
                            })
                    })
                })
            })
            .or(mask)
    };

    Ok(TransformPreparationOutput {
        deskew,
        local_deskew_forward,
        local_deskew_inverse,
        automatic_dewarp,
        analysis: dewarped_analysis
            .map(Cow::Owned)
            .unwrap_or(deskewed_analysis),
        acquisition_mask: dewarp_mask(deskewed_acquisition_mask),
        picture_mask: dewarp_mask(deskewed_picture_mask),
        manual_picture_crop_authority: dewarp_mask(deskewed_manual_picture_crop_authority),
        faint_stroke_masks: deskewed_faint_stroke_masks.map(dewarp_mask),
        dewarp_model,
        effective_dewarp,
    })
}

struct ContentDetectionInput<'a> {
    content_analysis: &'a GrayImage,
    content_acquisition_mask: Option<&'a BinaryImage>,
    source_acquisition_mask: Option<&'a BinaryImage>,
    analysis_scale_x: f64,
    analysis_scale_y: f64,
    content_picture_mask: Option<&'a BinaryImage>,
    manual_picture_crop_authority: Option<&'a BinaryImage>,
    faint_stroke_masks: [Option<&'a BinaryImage>; 2],
    normalized: &'a GrayImage,
    options: &'a CleanupOptions,
    source_effectively_blank: bool,
    resolved_content: Option<Rect>,
    calibration: PageCalibration,
    local_scale_x: f64,
    local_scale_y: f64,
    working_width: usize,
    working_height: usize,
    routing_source: &'a GrayImage,
    region: Rect,
    local_deskew_forward: Affine,
    local_deskew_inverse: Affine,
    dewarp_model: Option<&'a DewarpModel>,
    half: PageHalf,
    timings: &'a mut PageStageTimings,
}

fn detect_region_content(
    input: ContentDetectionInput<'_>,
) -> Result<CachedContentDetection, super::AnalysisError> {
    let ContentDetectionInput {
        content_analysis,
        content_acquisition_mask,
        source_acquisition_mask,
        analysis_scale_x,
        analysis_scale_y,
        content_picture_mask,
        manual_picture_crop_authority,
        faint_stroke_masks,
        normalized,
        options,
        source_effectively_blank,
        resolved_content,
        calibration,
        local_scale_x,
        local_scale_y,
        working_width,
        working_height,
        routing_source,
        region,
        local_deskew_forward,
        local_deskew_inverse,
        dewarp_model,
        half,
        timings,
    } = input;
    let content_started = Instant::now();
    // A source-level blank verdict is deliberately independent of the
    // selected output encoding. Auto mode may already have been resolved by
    // document detection (for example to grayscale) before final rendering.
    // Letting continuous-tone modes run content detection again made the
    // 150-DPI preview white while a source-DPI final render promoted the same
    // paper texture into false content. Manual content/picture/fill zones have
    // already vetoed this verdict in prepare_analysis_page.
    let page_size = (normalized.width(), normalized.height());
    let detected = if source_effectively_blank {
        CachedContentDetection {
            detected_content: None,
            source_content_box: None,
            diagnostics: None,
        }
    } else if let Some(manual) = resolved_content {
        let left = manual.x.clamp(0.0, working_width.saturating_sub(1) as f64);
        let top = manual.y.clamp(0.0, working_height.saturating_sub(1) as f64);
        let right = manual.right().clamp(left + 1.0, working_width as f64);
        let bottom = manual.bottom().clamp(top + 1.0, working_height as f64);
        let source_content = options.content_over_annotations(
            half,
            region,
            page_size,
            Rect::new(left, top, right - left, bottom - top),
        );
        let deskewed_content = transform_rect_bounds(source_content, local_deskew_forward);
        let output_content = if let Some(model) = &dewarp_model {
            map_rect_bounds(deskewed_content, |point| {
                model.map_source_to_unit_approx(point).map(|unit| {
                    Point::new(
                        unit.x * working_width as f64,
                        unit.y * working_height as f64,
                    )
                })
            })
            .ok_or("Manual content box cannot be mapped through the dewarp model")?
        } else {
            deskewed_content
        };
        CachedContentDetection {
            detected_content: Some(output_content),
            source_content_box: Some(source_content),
            diagnostics: None,
        }
    } else {
        let detected_result = detect_content_and_margins_calibrated_with_crop_authority(
            content_analysis,
            content_picture_mask,
            manual_picture_crop_authority,
            faint_stroke_masks,
            content_acquisition_mask,
            calibration.effective_dpi,
            None,
            Some([0.0; 4]),
            calibration,
        );
        let detected_content = detected_result.content.map(|rect| {
            map_analysis_rect_to_source_support(
                rect,
                local_scale_x,
                local_scale_y,
                working_width as f64,
                working_height as f64,
                if dewarp_model.is_some() {
                    SourceContentSupport::DewarpWithoutRectilinearPlane
                } else {
                    SourceContentSupport::Rectilinear {
                        image: routing_source,
                        sample_scale: options.dpi / options.source_dpi(),
                        to_source: local_deskew_inverse
                            .then(Affine::translation(region.x, region.y)),
                        acquisition_excluded: source_acquisition_mask
                            .map(|mask| (mask, analysis_scale_x, analysis_scale_y)),
                    }
                },
            )
        });
        let source_content_box = detected_content.and_then(|rect| {
            let source = if let Some(model) = &dewarp_model {
                map_rect_bounds(rect, |point| {
                    model
                        .map_unit_to_source(
                            point.x / working_width as f64,
                            point.y / working_height as f64,
                        )
                        .map(|deskewed| local_deskew_inverse.apply(deskewed))
                })
            } else {
                Some(transform_rect_bounds(rect, local_deskew_inverse))
            }?;
            let left = source.x.clamp(0.0, working_width.saturating_sub(1) as f64);
            let top = source.y.clamp(0.0, working_height.saturating_sub(1) as f64);
            let right = source.right().clamp(left + 1.0, working_width as f64);
            let bottom = source.bottom().clamp(top + 1.0, working_height as f64);
            Some(options.content_over_annotations(
                half,
                region,
                page_size,
                Rect::new(left, top, right - left, bottom - top),
            ))
        });
        let detected_content = match (dewarp_model.as_ref(), source_content_box) {
            (None, Some(source)) => Some(transform_rect_bounds(source, local_deskew_forward)),
            _ => detected_content,
        };
        CachedContentDetection {
            detected_content,
            source_content_box,
            diagnostics: detected_result.diagnostics,
        }
    };
    timings.content_ms += content_started.elapsed().as_secs_f64() * 1_000.0;

    Ok(detected)
}

pub(crate) struct Input<'a, 'p> {
    pub source: &'a GrayImage,
    pub routing_source: &'a GrayImage,
    pub routing_paper_reference: &'a std::sync::OnceLock<u8>,
    pub normalized: &'a GrayImage,
    pub analysis_normalized: &'a GrayImage,
    pub analysis_scale_x: f64,
    pub analysis_scale_y: f64,
    pub canonical_routing_sample: &'a GrayImage,
    pub canonical_leaf_source: &'a GrayImage,
    pub canonical_routing_dpi: f64,
    pub calibration: PageCalibration,
    pub color_source: Option<&'a RgbImage>,
    pub acquisition_edge_mask: Option<&'a BinaryImage>,
    /// The page's owned vertical acquisition tracks, part of
    /// `acquisition_edge_mask`; continuous-tone planes paint them as paper.
    pub source_ownership_mask: Option<&'a BinaryImage>,
    pub analysis_picture_mask: Option<&'a BinaryImage>,
    pub faint_stroke_masks: [Option<&'a BinaryImage>; 2],
    /// The page's printed faint-mark core, computed once per page.
    pub faint_core: Option<&'a BinaryImage>,
    pub source_picture_mask: Option<&'a BinaryImage>,
    pub halftone_zone_mask: Option<&'a BinaryImage>,
    pub spatial_tone_mask: Option<&'a BinaryImage>,
    pub chroma_picture_mask: Option<&'a BinaryImage>,
    pub tone_picture_mask: Option<&'a BinaryImage>,
    pub preserve_confirmed_photo_tones: bool,
    pub use_soft_alpha_foreground: bool,
    pub tone_preservation_alpha: Option<&'a GrayImage>,
    pub text_mask: Option<&'a BinaryImage>,
    pub text_vicinity_mask: Option<&'a BinaryImage>,
    pub trusted_foreground_mask: Option<&'a BinaryImage>,
    pub options: &'a CleanupOptions,
    pub resolved_output_mode: ResolvedOutputMode,
    pub source_page_index: usize,
    pub split: &'a SplitResult,
    pub spread_plan: Option<&'a SpreadBinarizationPlan>,
    /// This leaf's spread plan resolved at another raster resolution: an
    /// enlarged leaf thresholds with windows expressed on its own grid.
    pub spread_plan_at_dpi: &'a (dyn Fn(f64) -> Option<SpreadBinarizationPlan> + Sync),
    pub region: Rect,
    pub half: PageHalf,
    pub(super) kind: blankness_policy::LeafKind,
    pub create_mixed_layers: bool,
    pub create_mixed_composite: bool,
    pub render_policy: PageRenderPolicy<'p>,
    pub timings: &'a mut PageStageTimings,
}

struct RenderGeometryInput<'a> {
    detected: CachedContentDetection,
    options: &'a CleanupOptions,
    region: Rect,
    working_width: usize,
    working_height: usize,
    local_deskew_forward: Affine,
    local_deskew_inverse: Affine,
    dewarp_model: Option<DewarpModel>,
    enlarge_bilevel: bool,
}

struct RenderGeometryOutput {
    content: ContentResult,
    source_content_box: Option<Rect>,
    content_diagnostics: Option<ContentDiagnostics>,
    crop_enabled: bool,
    output_rect: Rect,
    output_width: usize,
    output_height: usize,
    render_region: Option<Rect>,
    sampled_region: Option<Rect>,
    render_plan: ComposedRenderPlan,
    rendered_width: usize,
    rendered_height: usize,
    enlargement: Option<BilevelEnlargement>,
}

fn plan_render_geometry(
    input: RenderGeometryInput<'_>,
) -> Result<RenderGeometryOutput, super::AnalysisError> {
    let RenderGeometryInput {
        detected,
        options,
        region,
        working_width,
        working_height,
        local_deskew_forward,
        local_deskew_inverse,
        dewarp_model,
        enlarge_bilevel,
    } = input;
    if options.match_page_size {
        // See the analysis path above: placement owns matched margins, while
        // the renderer still rejects arithmetic that could not be represented.
        content_result_for_dimensions(
            working_width,
            working_height,
            options.dpi,
            detected.detected_content,
            options.margins_mm.map(crate::MarginsMm::values),
            options.margins_pixels,
        )?;
    }
    let content = content_result_for_dimensions(
        working_width,
        working_height,
        options.dpi,
        detected.detected_content,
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
    let source_content_box = detected.source_content_box;
    let content_diagnostics = detected.diagnostics;
    let crop_enabled = options.crop_content && !options.ocr_mode && content.content.is_some();
    let output_rect = if crop_enabled {
        content.output_rect
    } else {
        Rect::new(0.0, 0.0, working_width as f64, working_height as f64)
    };
    let (base_width, base_height) =
        options.validate_derived_raster_dimensions(output_rect.width, output_rect.height)?;
    // Admission reads the whole leaf, never a tile of it, so a preview tile
    // and the full export always threshold on the same lattice.
    let enlargement = if enlarge_bilevel {
        admit_bilevel_enlargement(
            options.dpi,
            base_width,
            base_height,
            options.max_pixels,
            options.max_dimension,
        )
    } else {
        None
    };
    let (output_width, output_height) =
        enlargement.map_or((base_width, base_height), |grid| (grid.width, grid.height));
    let render_region = options.resolved_render_crop(output_width, output_height);
    // Local threshold windows and connected-component cleanup need context
    // beyond the visible tile. Sample a bounded apron, process it, then trim
    // back to render_region so panning cannot change interior stroke weight.
    let sampled_region = render_region.map(|crop| {
        if enlargement.is_some() {
            // Threshold the full enlarged leaf and crop afterward so a tile
            // over blank margin shares the leaf's exact Otsu cut and mode.
            Rect::new(0.0, 0.0, output_width as f64, output_height as f64)
        } else if matches!(options.output_mode, OutputMode::Bw | OutputMode::Mixed) {
            const PROCESSING_APRON_PX: f64 = 256.0;
            let left = (crop.x - PROCESSING_APRON_PX).max(0.0);
            let top = (crop.y - PROCESSING_APRON_PX).max(0.0);
            let right = (crop.right() + PROCESSING_APRON_PX).min(output_width as f64);
            let bottom = (crop.bottom() + PROCESSING_APRON_PX).min(output_height as f64);
            Rect::new(left, top, right - left, bottom - top)
        } else {
            crop
        }
    });
    let render_plan = if let Some(grid) = enlargement {
        ComposedRenderPlan::enlarged(
            region,
            local_deskew_forward,
            local_deskew_inverse,
            output_rect,
            (grid.scale_x, grid.scale_y),
            sampled_region.unwrap_or(Rect::new(
                0.0,
                0.0,
                output_width as f64,
                output_height as f64,
            )),
        )
    } else {
        let render_rect = sampled_region.map_or(output_rect, |crop| {
            Rect::new(
                output_rect.x + crop.x,
                output_rect.y + crop.y,
                crop.width,
                crop.height,
            )
        });
        ComposedRenderPlan::new(
            region,
            local_deskew_forward,
            local_deskew_inverse,
            dewarp_model,
            working_width,
            working_height,
            render_rect,
        )
    };
    let rendered_width = render_plan.output_width();
    let rendered_height = render_plan.output_height();
    Ok(RenderGeometryOutput {
        content,
        source_content_box,
        content_diagnostics,
        crop_enabled,
        output_rect,
        output_width,
        output_height,
        render_region,
        sampled_region,
        render_plan,
        rendered_width,
        rendered_height,
        enlargement,
    })
}

struct RasterPlaneInput<'a> {
    normalized: &'a GrayImage,
    routing_source: &'a GrayImage,
    routing_paper_reference: &'a std::sync::OnceLock<u8>,
    color_source: Option<&'a RgbImage>,
    tone_preservation_alpha: Option<&'a GrayImage>,
    text_tone_diagnostics: Option<TextToneDiagnostics>,
    options: &'a CleanupOptions,
    working_width: usize,
    working_height: usize,
    render_region: Option<Rect>,
    sampled_region: Option<Rect>,
    output_rect: Rect,
    render_plan: &'a ComposedRenderPlan,
    rendered_width: usize,
    rendered_height: usize,
    region: Rect,
    local_deskew_forward: Affine,
    local_deskew_inverse: Affine,
    dewarp_model: Option<DewarpModel>,
    timings: &'a mut PageStageTimings,
}

const SOURCE_GRAY_FOR_BILEVEL_MODES: &str =
    "B&W and Mixed output render the routing source in output space";

fn output_mode_uses_source_gray(mode: OutputMode) -> bool {
    matches!(mode, OutputMode::Bw | OutputMode::Mixed)
}

struct RasterPlaneOutput {
    rendered_gray: GrayImage,
    rendered_color: Option<RgbImage>,
    rendered_source_gray: Option<GrayImage>,
    rendered_tone_alpha: Option<GrayImage>,
    forward_transform: Option<Affine>,
    inverse_transform: Option<Affine>,
    dewarp_mapping: Option<DewarpMappingGrid>,
}

fn prepare_render_planes(
    input: RasterPlaneInput<'_>,
) -> Result<RasterPlaneOutput, super::AnalysisError> {
    let RasterPlaneInput {
        normalized,
        routing_source,
        routing_paper_reference,
        color_source,
        tone_preservation_alpha,
        text_tone_diagnostics,
        options,
        working_width,
        working_height,
        render_region,
        sampled_region,
        output_rect,
        render_plan,
        rendered_width,
        rendered_height,
        region,
        local_deskew_forward,
        local_deskew_inverse,
        dewarp_model,
        timings,
    } = input;
    let rasterization_started = Instant::now();
    let tonal_render_source = normalized;
    // Resolved B&W discards rendered RGB on both blank and non-blank paths.
    let color_source = color_source.filter(|_| options.output_mode != OutputMode::Bw);
    // A colour page publishes its RGB raster, and polarity-only B&W OCR only
    // inspects or emits `rendered_source_gray`; neither consumes `rendered_gray`.
    let skips_gray_twin_for_ocr_polarity =
        options.ocr_polarity_only && options.output_mode == OutputMode::Bw;
    let skips_gray_twin = !render_plan.has_dewarp()
        && ((options.output_mode == OutputMode::Color && color_source.is_some())
            || skips_gray_twin_for_ocr_polarity);
    let uses_source_gray = output_mode_uses_source_gray(options.output_mode);
    let (
        mut rendered_gray,
        rendered_source_gray,
        rendered_color,
        forward_transform,
        inverse_transform,
        dewarp_mapping,
    ) = if render_plan.has_dewarp() {
        let (gray, source_gray, color) = if let Some(model) =
            dewarp_model.as_ref().filter(|_| !render_plan.is_enlarged())
        {
            let render_rect = render_plan.output_rect();
            let canvas_w = working_width as f64;
            let canvas_h = working_height as f64;
            let canvas_w_denom = working_width.max(1) as f64;
            let canvas_h_denom = working_height.max(1) as f64;
            let table = model.precompute_table(
                rendered_width,
                rendered_height,
                |x| {
                    let cx = x as f64 + render_rect.x;
                    (!(cx < 0.0 || cx > canvas_w)).then(|| cx / canvas_w_denom)
                },
                |y| {
                    let cy = y as f64 + render_rect.y;
                    (!(cy < 0.0 || cy > canvas_h)).then(|| cy / canvas_h_denom)
                },
            );
            let map_corner = |x: usize, y: usize| {
                let deskewed = table.map_corner(x, y)?;
                let local = local_deskew_inverse.apply(deskewed);
                Some(Point::new(local.x + region.x, local.y + region.y))
            };
            let (gray, source_gray) = if uses_source_gray
                && tonal_render_source.width() == routing_source.width()
                && tonal_render_source.height() == routing_source.height()
            {
                let cached_paper =
                    *routing_paper_reference.get_or_init(|| paper_reference(routing_source));
                let (g, sg) = crate::dewarp::rasterize_inverse_area_grid_pair_with(
                    tonal_render_source,
                    routing_source,
                    cached_paper,
                    rendered_width,
                    rendered_height,
                    map_corner,
                );
                (g, Some(sg))
            } else {
                let g = crate::dewarp::rasterize_inverse_area_grid_with(
                    tonal_render_source,
                    rendered_width,
                    rendered_height,
                    map_corner,
                );
                let sg = uses_source_gray.then(|| {
                    let cached_paper =
                        *routing_paper_reference.get_or_init(|| paper_reference(routing_source));
                    crate::dewarp::rasterize_inverse_area_with_fill(
                        routing_source,
                        cached_paper,
                        rendered_width,
                        rendered_height,
                        |point| render_plan.output_to_source(point),
                    )
                });
                (g, sg)
            };
            let color = color_source.map(|source| {
                crate::dewarp::rasterize_inverse_area_grid_rgb_with(
                    source,
                    rendered_width,
                    rendered_height,
                    map_corner,
                )
            });
            (gray, source_gray, color)
        } else {
            let gray = rasterize_inverse_area_with(
                tonal_render_source,
                rendered_width,
                rendered_height,
                |point| render_plan.output_to_source(point),
            );
            let source_gray = uses_source_gray.then(|| {
                render_source_gray(routing_source, render_plan, rendered_width, rendered_height)
            });
            let color = color_source.map(|source| {
                rasterize_inverse_area_rgb_with(source, rendered_width, rendered_height, |point| {
                    render_plan.output_to_source(point)
                })
            });
            (gray, source_gray, color)
        };
        let metadata_plan = render_region.map_or_else(
            || render_plan.clone(),
            |crop| {
                ComposedRenderPlan::new(
                    region,
                    local_deskew_forward,
                    local_deskew_inverse,
                    dewarp_model,
                    working_width,
                    working_height,
                    Rect::new(
                        output_rect.x + crop.x,
                        output_rect.y + crop.y,
                        crop.width,
                        crop.height,
                    ),
                )
            },
        );
        let grid = sampled_dewarp_grid(&metadata_plan, region);
        (gray, source_gray, color, None, None, Some(grid))
    } else {
        let inverse = render_plan
            .affine_inverse()
            .ok_or("Cleanup affine render plan is unavailable")?;
        let forward = inverse
            .inverse()
            .ok_or("Cleanup transform is not invertible")?;
        let cubic = CubicSampler::continuous(render_plan, options.output_mode, inverse);
        let (gray, source_gray) = if skips_gray_twin_for_ocr_polarity {
            (
                GrayImage::new(0, 0, 255),
                uses_source_gray.then(|| {
                    render_source_gray(routing_source, render_plan, rendered_width, rendered_height)
                }),
            )
        } else if skips_gray_twin {
            (
                GrayImage::new(rendered_width, rendered_height, 255),
                uses_source_gray.then(|| {
                    render_source_gray(routing_source, render_plan, rendered_width, rendered_height)
                }),
            )
        } else if let Some(sampler) = &cubic {
            (sampler.gray(tonal_render_source), None)
        } else if uses_source_gray && !render_plan.is_enlarged() {
            let cached_paper =
                *routing_paper_reference.get_or_init(|| paper_reference(routing_source));
            let (gray, source_gray) = source_gray::render_affine_gray_pair(
                tonal_render_source,
                routing_source,
                render_plan,
                rendered_width,
                rendered_height,
                Some(cached_paper),
            );
            (gray, Some(source_gray))
        } else {
            (
                source_gray::render_affine_plane(
                    tonal_render_source,
                    render_plan,
                    rendered_width,
                    rendered_height,
                ),
                uses_source_gray.then(|| {
                    render_source_gray(routing_source, render_plan, rendered_width, rendered_height)
                }),
            )
        };
        let color = match cubic {
            Some(sampler) => color_source.map(|source| sampler.rgb(source)),
            None => {
                source_gray::render_rgb(color_source, render_plan, rendered_width, rendered_height)
            }
        };
        (gray, source_gray, color, Some(forward), Some(inverse), None)
    };
    timings.rasterization_ms += rasterization_started.elapsed().as_secs_f64() * 1_000.0;
    // Coarse tonal evidence is valid for deriving the global tone curve, but
    // only pixel-resolution picture geometry may form a boundary in the
    // rendered raster.
    let rendered_tone_alpha = tone_preservation_alpha.map(|alpha| {
        render_auxiliary_gray_field(
            alpha,
            normalized,
            render_plan,
            rendered_width,
            rendered_height,
        )
    });
    if !skips_gray_twin {
        if let Some(diagnostics) = text_tone_diagnostics {
            apply_text_tone_excluding(
                &mut rendered_gray,
                diagnostics,
                rendered_tone_alpha.as_ref(),
            );
        }
    }
    let (forward_transform, inverse_transform) =
        if let (Some(forward), Some(region)) = (forward_transform, sampled_region) {
            let intrinsic_forward = forward.then(Affine::translation(region.x, region.y));
            (Some(intrinsic_forward), intrinsic_forward.inverse())
        } else {
            (forward_transform, inverse_transform)
        };
    Ok(RasterPlaneOutput {
        rendered_gray,
        rendered_color,
        rendered_source_gray,
        rendered_tone_alpha,
        forward_transform,
        inverse_transform,
        dewarp_mapping,
    })
}

struct MaskPreparationInput<'a> {
    normalized: &'a GrayImage,
    render_plan: &'a ComposedRenderPlan,
    rendered_width: usize,
    rendered_height: usize,
    source_picture_mask: Option<&'a BinaryImage>,
    halftone_zone_mask: Option<&'a BinaryImage>,
    spatial_tone_mask: Option<&'a BinaryImage>,
    chroma_picture_mask: Option<&'a BinaryImage>,
    tone_picture_mask: Option<&'a BinaryImage>,
    text_vicinity_mask: Option<&'a BinaryImage>,
    text_mask: Option<&'a BinaryImage>,
    trusted_foreground_mask: Option<&'a BinaryImage>,
    acquisition_edge_mask: Option<&'a BinaryImage>,
    half: PageHalf,
    region: Rect,
    options: &'a CleanupOptions,
    preserve_confirmed_photo_tones: bool,
    text_line_count: usize,
    timings: &'a mut PageStageTimings,
}

struct MaskPreparationOutput {
    rendered_picture_mask: Option<BinaryImage>,
    rendered_chroma_picture_mask: Option<BinaryImage>,
    rendered_text_vicinity_mask: Option<BinaryImage>,
    rendered_text_mask: Option<BinaryImage>,
    rendered_trusted_foreground_mask: Option<BinaryImage>,
    rendered_acquisition_edge_mask: Option<BinaryImage>,
    rendered_manual_picture_mask: Option<BinaryImage>,
    rendered_manual_protected_mask: Option<BinaryImage>,
}

fn gray_nonzero_bounds(field: &GrayImage) -> Option<(usize, usize, usize, usize)> {
    let width = field.width();
    let height = field.height();
    if width == 0 || height == 0 {
        return None;
    }
    let mut min_x = width;
    let mut max_x = 0usize;
    let mut min_y = height;
    let mut max_y = 0usize;
    let mut any = false;
    for y in 0..height {
        let row = field.row(y);
        let Some(first) = row.iter().position(|&v| v != 0) else {
            continue;
        };
        let last = row.iter().rposition(|&v| v != 0).unwrap_or(first);
        if !any {
            min_y = y;
            any = true;
        }
        max_y = y;
        min_x = min_x.min(first);
        max_x = max_x.max(last);
    }
    any.then_some((min_x, min_y, max_x, max_y))
}

fn render_auxiliary_gray_field(
    field: &GrayImage,
    normalized: &GrayImage,
    render_plan: &ComposedRenderPlan,
    rendered_width: usize,
    rendered_height: usize,
) -> GrayImage {
    let mut output = GrayImage::new(rendered_width, rendered_height, 0);
    if rendered_width == 0 || rendered_height == 0 || field.width() == 0 || field.height() == 0 {
        return output;
    }
    let Some((min_fx, min_fy, max_fx, max_fy)) = gray_nonzero_bounds(field) else {
        return output;
    };
    let (mask_scale_x, mask_scale_y) =
        auxiliary_mask_scales(field.width(), field.height(), normalized);
    let Some((deskew_inverse, output_rect, region, lattice)) =
        render_plan.affine_output_to_source_parts()
    else {
        return render_gray_field(field, rendered_width, rendered_height, |point| {
            map_auxiliary_mask_point(render_plan, mask_scale_x, mask_scale_y, point)
        });
    };
    let leaf = render_plan.region();
    let leaf_x = leaf.x;
    let leaf_y = leaf.y;
    let leaf_right = leaf.right();
    let leaf_bottom = leaf.bottom();
    if leaf_right <= leaf_x || leaf_bottom <= leaf_y {
        return output;
    }
    let max_clamped_x = (leaf_right - 1.0).max(leaf_x);
    let max_clamped_y = (leaf_bottom - 1.0).max(leaf_y);
    let (edge_x0, edge_x1) = if mask_scale_x == 0.0 {
        if min_fx > 1 {
            return output;
        }
        (leaf_x, leaf_right)
    } else {
        let raw_x0 = (min_fx as f64 - 1.5 - 1e-6) / mask_scale_x;
        let raw_x1 = (max_fx as f64 + 1.5 + 1e-6) / mask_scale_x;
        if raw_x1 < leaf_x || raw_x0 > max_clamped_x {
            return output;
        }
        let src_x0 = raw_x0.max(leaf_x);
        let src_x1 = raw_x1.min(max_clamped_x);
        ((src_x0 - 1.0).max(leaf_x), (src_x1 + 2.0).min(leaf_right))
    };
    let (edge_y0, edge_y1) = if mask_scale_y == 0.0 {
        if min_fy > 1 {
            return output;
        }
        (leaf_y, leaf_bottom)
    } else {
        let raw_y0 = (min_fy as f64 - 1.5 - 1e-6) / mask_scale_y;
        let raw_y1 = (max_fy as f64 + 1.5 + 1e-6) / mask_scale_y;
        if raw_y1 < leaf_y || raw_y0 > max_clamped_y {
            return output;
        }
        let src_y0 = raw_y0.max(leaf_y);
        let src_y1 = raw_y1.min(max_clamped_y);
        ((src_y0 - 1.0).max(leaf_y), (src_y1 + 2.0).min(leaf_bottom))
    };
    let center_shift = if lattice.is_some() { 0.5 } else { 0.0 };
    let corners = [
        Point::new(edge_x0, edge_y0),
        Point::new(edge_x1, edge_y0),
        Point::new(edge_x0, edge_y1),
        Point::new(edge_x1, edge_y1),
    ];
    let (out_x0, out_y0, out_x1, out_y1) = {
        let mut min_ox = f64::INFINITY;
        let mut min_oy = f64::INFINITY;
        let mut max_ox = f64::NEG_INFINITY;
        let mut max_oy = f64::NEG_INFINITY;
        let mut all_valid = true;
        for corner in corners {
            if let Some(mapped) = render_plan.source_to_output(corner) {
                if mapped.x.is_finite() && mapped.y.is_finite() {
                    let ox = mapped.x - center_shift;
                    let oy = mapped.y - center_shift;
                    min_ox = min_ox.min(ox);
                    min_oy = min_oy.min(oy);
                    max_ox = max_ox.max(ox);
                    max_oy = max_oy.max(oy);
                } else {
                    all_valid = false;
                    break;
                }
            } else {
                all_valid = false;
                break;
            }
        }
        if all_valid {
            let x0 = ((min_ox.floor() - 2.0).max(0.0) as usize).min(rendered_width);
            let y0 = ((min_oy.floor() - 2.0).max(0.0) as usize).min(rendered_height);
            let x1 = ((max_ox.ceil() + 2.0).max(0.0) as usize).min(rendered_width);
            let y1 = ((max_oy.ceil() + 2.0).max(0.0) as usize).min(rendered_height);
            (x0, y0, x1, y1)
        } else {
            (0, 0, rendered_width, rendered_height)
        }
    };
    if out_x0 >= out_x1 || out_y0 >= out_y1 {
        return output;
    }

    let m00 = deskew_inverse.matrix[0][0];
    let m01 = deskew_inverse.matrix[0][1];
    let m02 = deskew_inverse.matrix[0][2];
    let m10 = deskew_inverse.matrix[1][0];
    let m11 = deskew_inverse.matrix[1][1];
    let m12 = deskew_inverse.matrix[1][2];
    let out_rx = output_rect.x;
    let out_ry = output_rect.y;
    let reg_x = region.x;
    let reg_y = region.y;
    let field_w = field.width();
    let field_h = field.height();
    let field_stride = field.stride();
    let field_data = field.data();
    let field_max_x = field_w.saturating_sub(1) as f64;
    let field_max_y = field_h.saturating_sub(1) as f64;

    // 32x32-pixel `(min, max)` summary grid of `field` lets us skip zero blocks
    // and constant-valued blocks in O(1) without touching individual pixels.
    let tile_w = field_w.div_ceil(32);
    let tile_h = field_h.div_ceil(32);
    let mut tile_minmax = vec![(u8::MAX, 0u8); tile_w * tile_h];
    for ty in 0..tile_h {
        let y0 = ty * 32;
        let y1 = (y0 + 32).min(field_h);
        let tile_row = &mut tile_minmax[ty * tile_w..(ty + 1) * tile_w];
        for y in y0..y1 {
            let row = &field_data[y * field_stride..y * field_stride + field_w];
            for (tx, cell) in tile_row.iter_mut().enumerate() {
                let x0 = tx * 32;
                let x1 = (x0 + 32).min(field_w);
                let mut lo = cell.0;
                let mut hi = cell.1;
                for &v in &row[x0..x1] {
                    if v < lo {
                        lo = v;
                    }
                    if v > hi {
                        hi = v;
                    }
                }
                *cell = (lo, hi);
            }
        }
    }

    #[inline(always)]
    fn sample_bilinear_index_raw(
        data: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        x: f64,
        y: f64,
    ) -> u8 {
        let left = x.floor() as usize;
        let top = y.floor() as usize;
        let right = left.wrapping_add(1).min(width.wrapping_sub(1));
        let bottom = top.wrapping_add(1).min(height.wrapping_sub(1));
        let top_off = top.wrapping_mul(stride);
        let bot_off = bottom.wrapping_mul(stride);
        let tl = data[top_off.wrapping_add(left)];
        let tr = data[top_off.wrapping_add(right)];
        let bl = data[bot_off.wrapping_add(left)];
        let br = data[bot_off.wrapping_add(right)];
        if ((tl ^ tr) | (tl ^ bl) | (tl ^ br)) == 0 {
            return tl;
        }
        let fx = x - left as f64;
        let fy = y - top as f64;
        let upper = f64::from(tl) * (1.0 - fx) + f64::from(tr) * fx;
        let lower = f64::from(bl) * (1.0 - fx) + f64::from(br) * fx;
        (upper * (1.0 - fy) + lower * fy).round().clamp(0.0, 255.0) as u8
    }

    const BAND_ROWS: usize = 16;
    let active_data = &mut output.data_mut()[out_y0 * rendered_width..out_y1 * rendered_width];
    active_data
        .par_chunks_mut(rendered_width * BAND_ROWS)
        .enumerate()
        .for_each(|(band_idx, band)| {
            let y_base = out_y0.wrapping_add(band_idx.wrapping_mul(BAND_ROWS));
            for (dy, row) in band.chunks_exact_mut(rendered_width).enumerate() {
                let py = y_base.wrapping_add(dy) as f64;
                let canvas_y = match lattice {
                    None => py + out_ry,
                    Some((_, wy, _, sy)) => (py + 0.5 + wy) / sy + out_ry,
                };
                let row_y_x = m01 * canvas_y;
                let row_y_y = m11 * canvas_y;
                let map_end = |px: f64| -> (f64, f64) {
                    let canvas_x = match lattice {
                        None => px + out_rx,
                        Some((wx, _, sx, _)) => (px + 0.5 + wx) / sx + out_rx,
                    };
                    (
                        ((m00 * canvas_x + row_y_x) + m02) + reg_x,
                        ((m10 * canvas_x + row_y_y) + m12) + reg_y,
                    )
                };
                let active_row = &mut row[out_x0..out_x1];
                let mut x_off = 0usize;
                while x_off < active_row.len() {
                    let chunk_len = (active_row.len() - x_off).min(32);
                    let chunk = &mut active_row[x_off..x_off + chunk_len];
                    let x_start = out_x0.wrapping_add(x_off);
                    let x_end = x_start.wrapping_add(chunk_len.wrapping_sub(1));
                    let (ex0, ey0) = map_end(x_start as f64);
                    let (ex1, ey1) = map_end(x_end as f64);
                    let (ex_min, ex_max) = if ex0 <= ex1 { (ex0, ex1) } else { (ex1, ex0) };
                    let (ey_min, ey_max) = if ey0 <= ey1 { (ey0, ey1) } else { (ey1, ey0) };
                    if ex_min.is_finite()
                        && ex_max.is_finite()
                        && ey_min.is_finite()
                        && ey_max.is_finite()
                    {
                        if ex_max < leaf_x
                            || ex_min >= leaf_right
                            || ey_max < leaf_y
                            || ey_min >= leaf_bottom
                        {
                            x_off = x_off.wrapping_add(chunk_len);
                            continue;
                        }
                        let sx_lo = (ex_min - center_shift).clamp(leaf_x, max_clamped_x);
                        let sx_hi = (ex_max - center_shift).clamp(leaf_x, max_clamped_x);
                        let sy_lo = (ey_min - center_shift).clamp(leaf_y, max_clamped_y);
                        let sy_hi = (ey_max - center_shift).clamp(leaf_y, max_clamped_y);
                        let mx_lo_f = sx_lo * mask_scale_x;
                        let mx_hi_f = sx_hi * mask_scale_x;
                        let my_lo_f = sy_lo * mask_scale_y;
                        let my_hi_f = sy_hi * mask_scale_y;
                        if mx_hi_f < 0.0
                            || my_hi_f < 0.0
                            || mx_lo_f > field_max_x
                            || my_lo_f > field_max_y
                        {
                            x_off = x_off.wrapping_add(chunk_len);
                            continue;
                        }
                        let fx_lo = (mx_lo_f.max(0.0).floor() as usize).min(field_w - 1);
                        let fx_hi =
                            ((mx_hi_f.min(field_max_x).floor() as usize) + 1).min(field_w - 1);
                        let fy_lo = (my_lo_f.max(0.0).floor() as usize).min(field_h - 1);
                        let fy_hi =
                            ((my_hi_f.min(field_max_y).floor() as usize) + 1).min(field_h - 1);
                        let mut tile_min = u8::MAX;
                        let mut tile_max = 0u8;
                        for ty in (fy_lo >> 5)..=(fy_hi >> 5) {
                            let row_off = ty * tile_w;
                            for tx in (fx_lo >> 5)..=(fx_hi >> 5) {
                                let (lo, hi) = tile_minmax[row_off + tx];
                                if lo < tile_min {
                                    tile_min = lo;
                                }
                                if hi > tile_max {
                                    tile_max = hi;
                                }
                            }
                        }
                        if tile_max == 0 {
                            x_off = x_off.wrapping_add(chunk_len);
                            continue;
                        }
                        let strictly_in = ex_min >= leaf_x
                            && ex_max < leaf_right
                            && ey_min >= leaf_y
                            && ey_max < leaf_bottom
                            && mx_lo_f >= 0.0
                            && my_lo_f >= 0.0
                            && mx_hi_f <= field_max_x
                            && my_hi_f <= field_max_y;
                        if tile_min == tile_max && strictly_in {
                            chunk.fill(tile_min);
                            x_off = x_off.wrapping_add(chunk_len);
                            continue;
                        }
                        if strictly_in
                            && ex_min - center_shift >= leaf_x
                            && ex_max - center_shift <= max_clamped_x
                            && ey_min - center_shift >= leaf_y
                            && ey_max - center_shift <= max_clamped_y
                        {
                            for (dx, target) in chunk.iter_mut().enumerate() {
                                let px = x_start.wrapping_add(dx) as f64;
                                let canvas_x = match lattice {
                                    None => px + out_rx,
                                    Some((wx, _, sx, _)) => (px + 0.5 + wx) / sx + out_rx,
                                };
                                let edge_x = ((m00 * canvas_x + row_y_x) + m02) + reg_x;
                                let edge_y = ((m10 * canvas_x + row_y_y) + m12) + reg_y;
                                let mx = (edge_x - center_shift) * mask_scale_x;
                                let my = (edge_y - center_shift) * mask_scale_y;
                                *target = sample_bilinear_index_raw(
                                    field_data,
                                    field_w,
                                    field_h,
                                    field_stride,
                                    mx,
                                    my,
                                );
                            }
                            x_off = x_off.wrapping_add(chunk_len);
                            continue;
                        }
                    }

                    for (dx, target) in chunk.iter_mut().enumerate() {
                        let px = x_start.wrapping_add(dx) as f64;
                        let canvas_x = match lattice {
                            None => px + out_rx,
                            Some((wx, _, sx, _)) => (px + 0.5 + wx) / sx + out_rx,
                        };
                        let edge_x = ((m00 * canvas_x + row_y_x) + m02) + reg_x;
                        let edge_y = ((m10 * canvas_x + row_y_y) + m12) + reg_y;
                        if edge_x < leaf_x
                            || edge_x >= leaf_right
                            || edge_y < leaf_y
                            || edge_y >= leaf_bottom
                        {
                            continue;
                        }
                        let src_x = (edge_x - center_shift).clamp(leaf_x, max_clamped_x);
                        let src_y = (edge_y - center_shift).clamp(leaf_y, max_clamped_y);
                        let mx = src_x * mask_scale_x;
                        let my = src_y * mask_scale_y;
                        if mx < 0.0 || my < 0.0 || mx > field_max_x || my > field_max_y {
                            continue;
                        }
                        *target = sample_bilinear_index_raw(
                            field_data,
                            field_w,
                            field_h,
                            field_stride,
                            mx,
                            my,
                        );
                    }
                    x_off = x_off.wrapping_add(chunk_len);
                }
            }
        });
    output
}

#[inline(always)]
fn round_mask_coord(value: f64) -> isize {
    #[cfg(target_arch = "aarch64")]
    {
        value.round() as isize
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        if value >= 0.0 {
            let fl = value.floor();
            (if value - fl >= 0.5 { fl + 1.0 } else { fl }) as isize
        } else {
            value.round() as isize
        }
    }
}

#[inline(always)]
fn row_has_any_bit(src_row: &[u32], left: usize, right: usize) -> bool {
    let w0 = left >> 5;
    let w1 = (right - 1) >> 5;
    let m0 = u32::MAX >> (left & 31);
    let rem_end = right & 31;
    let m1 = if rem_end == 0 {
        u32::MAX
    } else {
        u32::MAX << (32 - rem_end)
    };
    if w0 == w1 {
        (src_row[w0] & (m0 & m1)) != 0
    } else {
        if (src_row[w0] & m0) != 0 || (src_row[w1] & m1) != 0 {
            return true;
        }
        for &w in &src_row[w0 + 1..w1] {
            if w != 0 {
                return true;
            }
        }
        false
    }
}

/// Copies `[src_x..src_x+copy_w, src_y..src_y+copy_h)` from `mask` into
/// `[dst_x..dst_x+copy_w, dst_y..dst_y+copy_h)` of a freshly allocated
/// `rendered_width x rendered_height` `BinaryImage` using word-shifted copies.
#[allow(clippy::too_many_arguments)]
fn blit_mask_rect_parallel(
    mask: &BinaryImage,
    src_x: usize,
    src_y: usize,
    dst_x: usize,
    dst_y: usize,
    copy_w: usize,
    copy_h: usize,
    rendered_width: usize,
    rendered_height: usize,
) -> BinaryImage {
    let mut output = BinaryImage::new(rendered_width, rendered_height);
    if copy_w == 0 || copy_h == 0 {
        return output;
    }
    let src_wpl = mask.words_per_line();
    let dst_wpl = output.words_per_line();
    let src_words = mask.words();
    let dst_x1 = dst_x + copy_w;
    let first_word = dst_x >> 5;
    let last_word = dst_x1.div_ceil(32);
    let fill_row = |row_offset: usize, dst_row: &mut [u32]| {
        let sy = src_y + row_offset;
        let src_row = &src_words[sy * src_wpl..(sy + 1) * src_wpl];
        if src_x == dst_x && (dst_x & 31) == 0 && (dst_x1 & 31) == 0 {
            dst_row[first_word..last_word].copy_from_slice(&src_row[first_word..last_word]);
            return;
        }
        for (local_w, target) in dst_row[first_word..last_word].iter_mut().enumerate() {
            let dst_wi = first_word + local_w;
            let first_x = dst_wi << 5;
            let bit_start = dst_x.saturating_sub(first_x);
            let bit_end = dst_x1.saturating_sub(first_x).min(32);
            if bit_start == 0 && bit_end == 32 {
                let sx = src_x + (first_x - dst_x);
                let sw = sx >> 5;
                let sh = sx & 31;
                *target = if sh == 0 {
                    src_row[sw]
                } else {
                    (src_row[sw] << sh) | (src_row[sw + 1] >> (32 - sh))
                };
            } else {
                let count = bit_end - bit_start;
                let sx0 = src_x + (first_x + bit_start - dst_x);
                let sw = sx0 >> 5;
                let sh = sx0 & 31;
                let aligned = if sh == 0 {
                    src_row[sw]
                } else if sw + 1 < src_wpl {
                    (src_row[sw] << sh) | (src_row[sw + 1] >> (32 - sh))
                } else {
                    src_row[sw] << sh
                };
                let top_mask = u32::MAX << (32 - count);
                *target = (aligned & top_mask) >> bit_start;
            }
        }
    };
    const PARALLEL_COPY_PIXELS: usize = 262_144;
    let dst_slice = &mut output.words_mut()[dst_y * dst_wpl..(dst_y + copy_h) * dst_wpl];
    if scan_primitives::parallel::current_num_threads() > 1
        && copy_w.saturating_mul(copy_h) >= PARALLEL_COPY_PIXELS
    {
        dst_slice
            .par_chunks_mut(dst_wpl)
            .enumerate()
            .for_each(|(row_offset, dst_row)| fill_row(row_offset, dst_row));
    } else {
        for (row_offset, dst_row) in dst_slice.chunks_mut(dst_wpl).enumerate() {
            fill_row(row_offset, dst_row);
        }
    }
    output
}

fn render_auxiliary_mask(
    mask: &BinaryImage,
    normalized: &GrayImage,
    render_plan: &ComposedRenderPlan,
    rendered_width: usize,
    rendered_height: usize,
) -> BinaryImage {
    if rendered_width == 0 || rendered_height == 0 {
        return BinaryImage::new(rendered_width, rendered_height);
    }
    let Some((min_mx, min_my, max_mx, max_my)) = mask.black_bounds() else {
        return BinaryImage::new(rendered_width, rendered_height);
    };
    let (mask_scale_x, mask_scale_y) =
        auxiliary_mask_scales(mask.width(), mask.height(), normalized);
    let Some((deskew_inverse, output_rect, region, lattice)) =
        render_plan.affine_output_to_source_parts()
    else {
        return render_binary_mask(mask, rendered_width, rendered_height, |point| {
            map_auxiliary_mask_point(render_plan, mask_scale_x, mask_scale_y, point)
        });
    };
    let leaf = render_plan.region();
    let leaf_x = leaf.x;
    let leaf_y = leaf.y;
    let leaf_right = leaf.right();
    let leaf_bottom = leaf.bottom();
    if leaf_right <= leaf_x || leaf_bottom <= leaf_y {
        return BinaryImage::new(rendered_width, rendered_height);
    }
    let m00 = deskew_inverse.matrix[0][0];
    let m01 = deskew_inverse.matrix[0][1];
    let m02 = deskew_inverse.matrix[0][2];
    let m10 = deskew_inverse.matrix[1][0];
    let m11 = deskew_inverse.matrix[1][1];
    let m12 = deskew_inverse.matrix[1][2];
    let out_rx = output_rect.x;
    let out_ry = output_rect.y;
    let reg_x = region.x;
    let reg_y = region.y;

    // Exact 1:1 integer-translation fast path: avoids per-pixel floating-point math
    // and copies 32 pixels per word-shifted operation.
    if lattice.is_none()
        && m00 == 1.0
        && m01 == 0.0
        && m10 == 0.0
        && m11 == 1.0
        && mask_scale_x == 1.0
        && mask_scale_y == 1.0
        && out_rx.fract() == 0.0
        && m02.fract() == 0.0
        && reg_x.fract() == 0.0
        && out_ry.fract() == 0.0
        && m12.fract() == 0.0
        && reg_y.fract() == 0.0
        && leaf_x.fract() == 0.0
        && leaf_right.fract() == 0.0
        && leaf_y.fract() == 0.0
        && leaf_bottom.fract() == 0.0
        && out_rx.abs() < 1e9
        && m02.abs() < 1e9
        && reg_x.abs() < 1e9
        && out_ry.abs() < 1e9
        && m12.abs() < 1e9
        && reg_y.abs() < 1e9
    {
        let dx = (out_rx as isize) + (m02 as isize) + (reg_x as isize);
        let dy = (out_ry as isize) + (m12 as isize) + (reg_y as isize);
        let src_left = (leaf_x as isize).clamp(min_mx as isize, (max_mx + 1) as isize);
        let src_right = (leaf_right as isize).clamp(src_left, (max_mx + 1) as isize);
        let src_top = (leaf_y as isize).clamp(min_my as isize, (max_my + 1) as isize);
        let src_bottom = (leaf_bottom as isize).clamp(src_top, (max_my + 1) as isize);
        let dst_x0 = (src_left - dx).clamp(0, rendered_width as isize) as usize;
        let dst_x1 = (src_right - dx).clamp(dst_x0 as isize, rendered_width as isize) as usize;
        let dst_y0 = (src_top - dy).clamp(0, rendered_height as isize) as usize;
        let dst_y1 = (src_bottom - dy).clamp(dst_y0 as isize, rendered_height as isize) as usize;
        let copy_w = dst_x1 - dst_x0;
        let copy_h = dst_y1 - dst_y0;
        if copy_w == 0 || copy_h == 0 {
            return BinaryImage::new(rendered_width, rendered_height);
        }
        let src_x0 = (dst_x0 as isize + dx) as usize;
        let src_y0 = (dst_y0 as isize + dy) as usize;
        return blit_mask_rect_parallel(
            mask,
            src_x0,
            src_y0,
            dst_x0,
            dst_y0,
            copy_w,
            copy_h,
            rendered_width,
            rendered_height,
        );
    }

    let max_clamped_x = (leaf_right - 1.0).max(leaf_x);
    let max_clamped_y = (leaf_bottom - 1.0).max(leaf_y);
    let (edge_x0, edge_x1) = if mask_scale_x == 0.0 {
        if min_mx > 0 {
            return BinaryImage::new(rendered_width, rendered_height);
        }
        (leaf_x, leaf_right)
    } else {
        let raw_x0 = (min_mx as f64 - 0.5 - 1e-6) / mask_scale_x;
        let raw_x1 = (max_mx as f64 + 0.5 + 1e-6) / mask_scale_x;
        if raw_x1 < leaf_x || raw_x0 > max_clamped_x {
            return BinaryImage::new(rendered_width, rendered_height);
        }
        let src_x0 = raw_x0.max(leaf_x);
        let src_x1 = raw_x1.min(max_clamped_x);
        ((src_x0 - 1.0).max(leaf_x), (src_x1 + 2.0).min(leaf_right))
    };
    let (edge_y0, edge_y1) = if mask_scale_y == 0.0 {
        if min_my > 0 {
            return BinaryImage::new(rendered_width, rendered_height);
        }
        (leaf_y, leaf_bottom)
    } else {
        let raw_y0 = (min_my as f64 - 0.5 - 1e-6) / mask_scale_y;
        let raw_y1 = (max_my as f64 + 0.5 + 1e-6) / mask_scale_y;
        if raw_y1 < leaf_y || raw_y0 > max_clamped_y {
            return BinaryImage::new(rendered_width, rendered_height);
        }
        let src_y0 = raw_y0.max(leaf_y);
        let src_y1 = raw_y1.min(max_clamped_y);
        ((src_y0 - 1.0).max(leaf_y), (src_y1 + 2.0).min(leaf_bottom))
    };
    let center_shift = if lattice.is_some() { 0.5 } else { 0.0 };
    let corners = [
        Point::new(edge_x0, edge_y0),
        Point::new(edge_x1, edge_y0),
        Point::new(edge_x0, edge_y1),
        Point::new(edge_x1, edge_y1),
    ];
    let (out_x0, out_y0, out_x1, out_y1) = {
        let mut min_ox = f64::INFINITY;
        let mut min_oy = f64::INFINITY;
        let mut max_ox = f64::NEG_INFINITY;
        let mut max_oy = f64::NEG_INFINITY;
        let mut all_valid = true;
        for corner in corners {
            if let Some(mapped) = render_plan.source_to_output(corner) {
                if mapped.x.is_finite() && mapped.y.is_finite() {
                    let ox = mapped.x - center_shift;
                    let oy = mapped.y - center_shift;
                    min_ox = min_ox.min(ox);
                    min_oy = min_oy.min(oy);
                    max_ox = max_ox.max(ox);
                    max_oy = max_oy.max(oy);
                } else {
                    all_valid = false;
                    break;
                }
            } else {
                all_valid = false;
                break;
            }
        }
        if all_valid {
            let x0 = ((min_ox.floor() - 2.0).max(0.0) as usize).min(rendered_width);
            let y0 = ((min_oy.floor() - 2.0).max(0.0) as usize).min(rendered_height);
            let x1 = ((max_ox.ceil() + 2.0).max(0.0) as usize).min(rendered_width);
            let y1 = ((max_oy.ceil() + 2.0).max(0.0) as usize).min(rendered_height);
            (x0, y0, x1, y1)
        } else {
            (0, 0, rendered_width, rendered_height)
        }
    };
    if out_x0 >= out_x1 || out_y0 >= out_y1 {
        return BinaryImage::new(rendered_width, rendered_height);
    }

    let min_mx_i = min_mx as isize;
    let max_mx_i = max_mx as isize;
    let min_my_i = min_my as isize;
    let max_my_i = max_my as isize;
    let first_word = out_x0 / 32;
    let last_word = out_x1.div_ceil(32);
    let active_rows = out_y1 - out_y0;

    let mask_words = mask.words();
    let mask_wpl = mask.words_per_line();
    let row_has_black: Option<Vec<bool>> = (m10 == 0.0).then(|| {
        (0..mask.height())
            .map(|y| {
                let row_start = y * mask_wpl;
                mask_words[row_start..row_start + mask_wpl]
                    .iter()
                    .any(|&word| word != 0)
            })
            .collect()
    });
    // Coarse 32x32-pixel mask summary (bit 0 = any black, bit 1 = any white)
    // accelerates rotated word probes and avoids scanning empty regions.
    let tile_h = mask.height().div_ceil(32);
    let mask_tiles: Option<Vec<u8>> = (m10 != 0.0 && mask_wpl > 0 && tile_h > 0).then(|| {
        let mut tiles = vec![0u8; tile_h * mask_wpl];
        for ty in 0..tile_h {
            let y0 = ty * 32;
            let y1 = (y0 + 32).min(mask.height());
            let tile_row = &mut tiles[ty * mask_wpl..(ty + 1) * mask_wpl];
            for y in y0..y1 {
                let row_words = &mask_words[y * mask_wpl..(y + 1) * mask_wpl];
                for (slot, &w) in tile_row.iter_mut().zip(row_words) {
                    let flags = u8::from(w != 0) | (u8::from(w != u32::MAX) << 1);
                    *slot |= flags;
                }
            }
        }
        tiles
    });

    let fill_row = |y: usize, row_words: &mut [u32]| {
        let py = y as f64;
        let canvas_y = match lattice {
            None => py + out_ry,
            Some((_, wy, _, sy)) => (py + 0.5 + wy) / sy + out_ry,
        };
        let row_y_x = m01 * canvas_y;
        let row_y_y = m11 * canvas_y;

        if let Some(ref has_black) = row_has_black {
            let edge_y = (row_y_y + m12) + reg_y;
            if edge_y < leaf_y || edge_y >= leaf_bottom {
                return;
            }
            let src_y = (edge_y - center_shift).clamp(leaf_y, max_clamped_y);
            let my = round_mask_coord(src_y * mask_scale_y);
            if my < min_my_i || my > max_my_i || !has_black[my as usize] {
                return;
            }
            let src_row = &mask_words[my as usize * mask_wpl..(my as usize + 1) * mask_wpl];
            let map_x_end = |px: f64| -> f64 {
                let canvas_x = match lattice {
                    None => px + out_rx,
                    Some((wx, _, sx, _)) => (px + 0.5 + wx) / sx + out_rx,
                };
                ((m00 * canvas_x + row_y_x) + m02) + reg_x
            };
            for (local_word, target) in row_words.iter_mut().enumerate() {
                let first_x = (first_word + local_word) * 32;
                let bit_start = out_x0.saturating_sub(first_x);
                let bit_end = out_x1.saturating_sub(first_x).min(32);
                if bit_start >= bit_end {
                    continue;
                }
                let ex0 = map_x_end((first_x + bit_start) as f64);
                let ex1 = map_x_end((first_x + bit_end - 1) as f64);
                let (ex_min, ex_max) = if ex0 <= ex1 { (ex0, ex1) } else { (ex1, ex0) };
                if ex_max < leaf_x || ex_min >= leaf_right {
                    continue;
                }
                let sx_lo = (ex_min - center_shift).clamp(leaf_x, max_clamped_x);
                let sx_hi = (ex_max - center_shift).clamp(leaf_x, max_clamped_x);
                let mx_lo_raw = round_mask_coord(sx_lo * mask_scale_x) - 1;
                let mx_hi_raw = round_mask_coord(sx_hi * mask_scale_x) + 1;
                let mx_lo = mx_lo_raw.max(min_mx_i);
                let mx_hi = mx_hi_raw.min(max_mx_i);
                if mx_lo > mx_hi {
                    continue;
                }
                let wx_lo = (mx_lo as usize) >> 5;
                let wx_hi = (mx_hi as usize) >> 5;
                let strictly_in = ex_min >= leaf_x
                    && ex_max < leaf_right
                    && mx_lo_raw >= min_mx_i
                    && mx_hi_raw <= max_mx_i;
                let mut any_black = false;
                let mut all_black = strictly_in;
                for &w in &src_row[wx_lo..=wx_hi] {
                    any_black |= w != 0;
                    all_black &= w == u32::MAX;
                }
                if !any_black {
                    continue;
                }
                if all_black {
                    let count = bit_end - bit_start;
                    *target = if count == 32 {
                        u32::MAX
                    } else {
                        ((1u32 << count) - 1) << (32 - bit_end)
                    };
                    continue;
                }
                if lattice.is_none()
                    && bit_start == 0
                    && bit_end == 32
                    && strictly_in
                    && ex_max <= max_clamped_x
                {
                    let mut word = 0u32;
                    for bit in 0..32 {
                        let canvas_x = (first_x + bit) as f64 + out_rx;
                        let edge_x = ((m00 * canvas_x + row_y_x) + m02) + reg_x;
                        let mxu = round_mask_coord(edge_x * mask_scale_x) as usize;
                        let b = (src_row[mxu >> 5] >> (31 - (mxu & 31))) & 1;
                        word = (word << 1) | b;
                    }
                    *target = word;
                    continue;
                }
                let mut word = 0u32;
                for bit in bit_start..bit_end {
                    let px = (first_x + bit) as f64;
                    let canvas_x = match lattice {
                        None => px + out_rx,
                        Some((wx, _, sx, _)) => (px + 0.5 + wx) / sx + out_rx,
                    };
                    let edge_x = ((m00 * canvas_x + row_y_x) + m02) + reg_x;
                    if edge_x < leaf_x || edge_x >= leaf_right {
                        continue;
                    }
                    let src_x = (edge_x - center_shift).clamp(leaf_x, max_clamped_x);
                    let mx = round_mask_coord(src_x * mask_scale_x);
                    if mx >= min_mx_i && mx <= max_mx_i {
                        let mxu = mx as usize;
                        let b = (src_row[mxu >> 5] >> (31 - (mxu & 31))) & 1;
                        word |= b << (31 - bit);
                    }
                }
                *target = word;
            }
            return;
        }

        let map_word_end = |px: f64| -> (f64, f64) {
            let canvas_x = match lattice {
                None => px + out_rx,
                Some((wx, _, sx, _)) => (px + 0.5 + wx) / sx + out_rx,
            };
            (
                ((m00 * canvas_x + row_y_x) + m02) + reg_x,
                ((m10 * canvas_x + row_y_y) + m12) + reg_y,
            )
        };

        for (local_word, target) in row_words.iter_mut().enumerate() {
            let first_x = (first_word + local_word) * 32;
            let bit_start = out_x0.saturating_sub(first_x);
            let bit_end = out_x1.saturating_sub(first_x).min(32);
            if bit_start >= bit_end {
                continue;
            }
            // Fast word-level skip/fill: because edge_x and edge_y are affine in px,
            // their extrema over [bit_start, bit_end - 1] occur at the two endpoints.
            // If all source mask words in the padded span are 0 (or out of bounds),
            // every bit is 0; if all are u32::MAX and strictly in-bounds, every bit is 1.
            let (ex0, ey0) = map_word_end((first_x + bit_start) as f64);
            let (ex1, ey1) = map_word_end((first_x + bit_end - 1) as f64);
            let (ex_min, ex_max) = if ex0 <= ex1 { (ex0, ex1) } else { (ex1, ex0) };
            let (ey_min, ey_max) = if ey0 <= ey1 { (ey0, ey1) } else { (ey1, ey0) };
            if ex_max < leaf_x || ex_min >= leaf_right || ey_max < leaf_y || ey_min >= leaf_bottom {
                continue;
            }
            let sx_lo = (ex_min - center_shift).clamp(leaf_x, max_clamped_x);
            let sx_hi = (ex_max - center_shift).clamp(leaf_x, max_clamped_x);
            let sy_lo = (ey_min - center_shift).clamp(leaf_y, max_clamped_y);
            let sy_hi = (ey_max - center_shift).clamp(leaf_y, max_clamped_y);
            let mx_lo_raw = round_mask_coord(sx_lo * mask_scale_x) - 1;
            let mx_hi_raw = round_mask_coord(sx_hi * mask_scale_x) + 1;
            let my_lo_raw = round_mask_coord(sy_lo * mask_scale_y) - 1;
            let my_hi_raw = round_mask_coord(sy_hi * mask_scale_y) + 1;
            let mx_lo = mx_lo_raw.max(min_mx_i);
            let mx_hi = mx_hi_raw.min(max_mx_i);
            let my_lo = my_lo_raw.max(min_my_i);
            let my_hi = my_hi_raw.min(max_my_i);
            if mx_lo > mx_hi || my_lo > my_hi {
                continue;
            }
            let wx_lo = (mx_lo as usize) >> 5;
            let wx_hi = (mx_hi as usize) >> 5;
            let strictly_in = ex_min >= leaf_x
                && ex_max < leaf_right
                && ey_min >= leaf_y
                && ey_max < leaf_bottom
                && mx_lo_raw >= min_mx_i
                && mx_hi_raw <= max_mx_i
                && my_lo_raw >= min_my_i
                && my_hi_raw <= max_my_i;
            let mut any_source_black = false;
            let mut all_source_black = strictly_in;
            if let Some(ref tiles) = mask_tiles {
                let mut coarse_flags = 0u8;
                for ty in ((my_lo as usize) >> 5)..=((my_hi as usize) >> 5) {
                    let trow = &tiles[ty * mask_wpl..(ty + 1) * mask_wpl];
                    for &f in &trow[wx_lo..=wx_hi] {
                        coarse_flags |= f;
                    }
                }
                if (coarse_flags & 1) == 0 {
                    continue;
                }
                if strictly_in && (coarse_flags & 2) == 0 {
                    let count = bit_end - bit_start;
                    *target = if count == 32 {
                        u32::MAX
                    } else {
                        ((1u32 << count) - 1) << (32 - bit_end)
                    };
                    continue;
                }
            }
            'probe: for myu in my_lo as usize..=my_hi as usize {
                let row_off = myu.wrapping_mul(mask_wpl);
                for wx in wx_lo..=wx_hi {
                    let w = mask_words[row_off.wrapping_add(wx)];
                    any_source_black |= w != 0;
                    all_source_black &= w == u32::MAX;
                    if any_source_black && !all_source_black {
                        break 'probe;
                    }
                }
            }
            if !any_source_black {
                continue;
            }
            if all_source_black {
                let count = bit_end - bit_start;
                *target = if count == 32 {
                    u32::MAX
                } else {
                    ((1u32 << count) - 1) << (32 - bit_end)
                };
                continue;
            }

            if bit_start == 0
                && bit_end == 32
                && strictly_in
                && ex_min - center_shift >= leaf_x
                && ex_max - center_shift <= max_clamped_x
                && ey_min - center_shift >= leaf_y
                && ey_max - center_shift <= max_clamped_y
            {
                let mut word = 0u32;
                match lattice {
                    None => {
                        for bit in 0..32usize {
                            let canvas_x = first_x.wrapping_add(bit) as f64 + out_rx;
                            let edge_x = ((m00 * canvas_x + row_y_x) + m02) + reg_x;
                            let edge_y = ((m10 * canvas_x + row_y_y) + m12) + reg_y;
                            let mxu = round_mask_coord(edge_x * mask_scale_x) as usize;
                            let myu = round_mask_coord(edge_y * mask_scale_y) as usize;
                            let b = (mask_words[myu.wrapping_mul(mask_wpl).wrapping_add(mxu >> 5)]
                                >> (31 - (mxu & 31)))
                                & 1;
                            word = (word << 1) | b;
                        }
                    }
                    Some((wx, _, sx, _)) => {
                        for bit in 0..32usize {
                            let canvas_x =
                                (first_x.wrapping_add(bit) as f64 + 0.5 + wx) / sx + out_rx;
                            let edge_x = ((m00 * canvas_x + row_y_x) + m02) + reg_x;
                            let edge_y = ((m10 * canvas_x + row_y_y) + m12) + reg_y;
                            let mxu = round_mask_coord((edge_x - 0.5) * mask_scale_x) as usize;
                            let myu = round_mask_coord((edge_y - 0.5) * mask_scale_y) as usize;
                            let b = (mask_words[myu.wrapping_mul(mask_wpl).wrapping_add(mxu >> 5)]
                                >> (31 - (mxu & 31)))
                                & 1;
                            word = (word << 1) | b;
                        }
                    }
                }
                *target = word;
                continue;
            }

            let mut word = 0u32;
            for bit in bit_start..bit_end {
                let px = (first_x + bit) as f64;
                let canvas_x = match lattice {
                    None => px + out_rx,
                    Some((wx, _, sx, _)) => (px + 0.5 + wx) / sx + out_rx,
                };
                let edge_x = ((m00 * canvas_x + row_y_x) + m02) + reg_x;
                let edge_y = ((m10 * canvas_x + row_y_y) + m12) + reg_y;
                if edge_x < leaf_x
                    || edge_x >= leaf_right
                    || edge_y < leaf_y
                    || edge_y >= leaf_bottom
                {
                    continue;
                }
                let src_x = (edge_x - center_shift).clamp(leaf_x, max_clamped_x);
                let src_y = (edge_y - center_shift).clamp(leaf_y, max_clamped_y);
                let mx = round_mask_coord(src_x * mask_scale_x);
                let my = round_mask_coord(src_y * mask_scale_y);
                if mx >= min_mx_i && mx <= max_mx_i && my >= min_my_i && my <= max_my_i {
                    let mxu = mx as usize;
                    let myu = my as usize;
                    let b = (mask_words[myu * mask_wpl + (mxu >> 5)] >> (31 - (mxu & 31))) & 1;
                    word |= b << (31 - bit);
                }
            }
            *target = word;
        }
    };

    let mut output = BinaryImage::new(rendered_width, rendered_height);
    let out_wpl = output.words_per_line();
    let dst_slice = &mut output.words_mut()[out_y0 * out_wpl..out_y1 * out_wpl];
    const PARALLEL_ACTIVE_PIXELS: usize = 65_536;
    const BAND_ROWS: usize = 16;
    if scan_primitives::parallel::current_num_threads() > 1
        && active_rows.saturating_mul(out_x1 - out_x0) >= PARALLEL_ACTIVE_PIXELS
    {
        dst_slice
            .par_chunks_mut(out_wpl * BAND_ROWS)
            .enumerate()
            .for_each(|(band_idx, band)| {
                let y_base = out_y0.wrapping_add(band_idx.wrapping_mul(BAND_ROWS));
                for (dy, row_words) in band.chunks_exact_mut(out_wpl).enumerate() {
                    fill_row(
                        y_base.wrapping_add(dy),
                        &mut row_words[first_word..last_word],
                    );
                }
            });
    } else {
        for (row_offset, row_words) in dst_slice.chunks_mut(out_wpl).enumerate() {
            fill_row(out_y0 + row_offset, &mut row_words[first_word..last_word]);
        }
    }
    output
}

fn render_auxiliary_mask_preserve_ink(
    mask: &BinaryImage,
    normalized: &GrayImage,
    render_plan: &ComposedRenderPlan,
    rendered_width: usize,
    rendered_height: usize,
) -> BinaryImage {
    if rendered_width == 0 || rendered_height == 0 {
        return BinaryImage::new(rendered_width, rendered_height);
    }
    let (mask_scale_x, mask_scale_y) =
        auxiliary_mask_scales(mask.width(), mask.height(), normalized);
    // When both footprints are <= 1.0, `binary_coverage_bounds` samples only
    // `(mapped.x.round(), mapped.y.round())`, which is bit-identical to
    // `render_auxiliary_mask`.
    if mask_scale_x <= 1.0
        && mask_scale_y <= 1.0
        && mask_scale_x.is_finite()
        && mask_scale_y.is_finite()
    {
        return render_auxiliary_mask(
            mask,
            normalized,
            render_plan,
            rendered_width,
            rendered_height,
        );
    }
    let Some((min_mx, min_my, max_mx, max_my)) = mask.black_bounds() else {
        return BinaryImage::new(rendered_width, rendered_height);
    };
    let Some((deskew_inverse, output_rect, region, lattice)) =
        render_plan.affine_output_to_source_parts()
    else {
        return render_binary_mask_preserve_ink(
            mask,
            rendered_width,
            rendered_height,
            mask_scale_x,
            mask_scale_y,
            |point| map_auxiliary_mask_point(render_plan, mask_scale_x, mask_scale_y, point),
        );
    };
    let leaf = render_plan.region();
    let leaf_x = leaf.x;
    let leaf_y = leaf.y;
    let leaf_right = leaf.right();
    let leaf_bottom = leaf.bottom();
    if leaf_right <= leaf_x || leaf_bottom <= leaf_y {
        return BinaryImage::new(rendered_width, rendered_height);
    }
    let m00 = deskew_inverse.matrix[0][0];
    let m01 = deskew_inverse.matrix[0][1];
    let m02 = deskew_inverse.matrix[0][2];
    let m10 = deskew_inverse.matrix[1][0];
    let m11 = deskew_inverse.matrix[1][1];
    let m12 = deskew_inverse.matrix[1][2];
    let out_rx = output_rect.x;
    let out_ry = output_rect.y;
    let reg_x = region.x;
    let reg_y = region.y;
    if !mask_scale_x.is_finite()
        || !mask_scale_y.is_finite()
        || !m00.is_finite()
        || !m01.is_finite()
        || !m02.is_finite()
        || !m10.is_finite()
        || !m11.is_finite()
        || !m12.is_finite()
    {
        return render_binary_mask_preserve_ink(
            mask,
            rendered_width,
            rendered_height,
            mask_scale_x,
            mask_scale_y,
            |point| map_auxiliary_mask_point(render_plan, mask_scale_x, mask_scale_y, point),
        );
    }

    let fp_x_gt_1 = mask_scale_x > 1.0;
    let fp_y_gt_1 = mask_scale_y > 1.0;
    let half_fx = mask_scale_x * 0.5;
    let half_fy = mask_scale_y * 0.5;
    let pad_x = if fp_x_gt_1 { half_fx + 1.0 } else { 0.5 };
    let pad_y = if fp_y_gt_1 { half_fy + 1.0 } else { 0.5 };
    let pad_x_i = pad_x.ceil() as isize + 1;
    let pad_y_i = pad_y.ceil() as isize + 1;

    let max_clamped_x = (leaf_right - 1.0).max(leaf_x);
    let max_clamped_y = (leaf_bottom - 1.0).max(leaf_y);
    let (edge_x0, edge_x1) = if mask_scale_x == 0.0 {
        if min_mx > 0 {
            return BinaryImage::new(rendered_width, rendered_height);
        }
        (leaf_x, leaf_right)
    } else {
        let raw_x0 = (min_mx as f64 - pad_x - 1e-6) / mask_scale_x;
        let raw_x1 = (max_mx as f64 + pad_x + 1e-6) / mask_scale_x;
        if raw_x1 < leaf_x || raw_x0 > max_clamped_x {
            return BinaryImage::new(rendered_width, rendered_height);
        }
        let src_x0 = raw_x0.max(leaf_x);
        let src_x1 = raw_x1.min(max_clamped_x);
        ((src_x0 - 1.0).max(leaf_x), (src_x1 + 2.0).min(leaf_right))
    };
    let (edge_y0, edge_y1) = if mask_scale_y == 0.0 {
        if min_my > 0 {
            return BinaryImage::new(rendered_width, rendered_height);
        }
        (leaf_y, leaf_bottom)
    } else {
        let raw_y0 = (min_my as f64 - pad_y - 1e-6) / mask_scale_y;
        let raw_y1 = (max_my as f64 + pad_y + 1e-6) / mask_scale_y;
        if raw_y1 < leaf_y || raw_y0 > max_clamped_y {
            return BinaryImage::new(rendered_width, rendered_height);
        }
        let src_y0 = raw_y0.max(leaf_y);
        let src_y1 = raw_y1.min(max_clamped_y);
        ((src_y0 - 1.0).max(leaf_y), (src_y1 + 2.0).min(leaf_bottom))
    };

    let center_shift = if lattice.is_some() { 0.5 } else { 0.0 };
    let corners = [
        Point::new(edge_x0, edge_y0),
        Point::new(edge_x1, edge_y0),
        Point::new(edge_x0, edge_y1),
        Point::new(edge_x1, edge_y1),
    ];
    let (out_x0, out_y0, out_x1, out_y1) = {
        let mut min_ox = f64::INFINITY;
        let mut min_oy = f64::INFINITY;
        let mut max_ox = f64::NEG_INFINITY;
        let mut max_oy = f64::NEG_INFINITY;
        let mut all_valid = true;
        for corner in corners {
            if let Some(mapped) = render_plan.source_to_output(corner) {
                if mapped.x.is_finite() && mapped.y.is_finite() {
                    let ox = mapped.x - center_shift;
                    let oy = mapped.y - center_shift;
                    min_ox = min_ox.min(ox);
                    min_oy = min_oy.min(oy);
                    max_ox = max_ox.max(ox);
                    max_oy = max_oy.max(oy);
                } else {
                    all_valid = false;
                    break;
                }
            } else {
                all_valid = false;
                break;
            }
        }
        if all_valid {
            let x0 = ((min_ox.floor() - 2.0).max(0.0) as usize).min(rendered_width);
            let y0 = ((min_oy.floor() - 2.0).max(0.0) as usize).min(rendered_height);
            let x1 = ((max_ox.ceil() + 2.0).max(0.0) as usize).min(rendered_width);
            let y1 = ((max_oy.ceil() + 2.0).max(0.0) as usize).min(rendered_height);
            (x0, y0, x1, y1)
        } else {
            (0, 0, rendered_width, rendered_height)
        }
    };
    if out_x0 >= out_x1 || out_y0 >= out_y1 {
        return BinaryImage::new(rendered_width, rendered_height);
    }

    let min_mx_i = min_mx as isize;
    let max_mx_i = max_mx as isize;
    let min_my_i = min_my as isize;
    let max_my_i = max_my as isize;
    let mask_w_i = mask.width() as isize;
    let mask_h_i = mask.height() as isize;
    let first_word = out_x0 / 32;
    let last_word = out_x1.div_ceil(32);
    let active_rows = out_y1 - out_y0;
    let mask_words = mask.words();
    let mask_wpl = mask.words_per_line();

    #[inline(always)]
    fn coverage_bounds_fast(
        coord: f64,
        fp_gt_1: bool,
        half_fp: f64,
        limit: isize,
    ) -> Option<(usize, usize)> {
        let (start, end) = if fp_gt_1 {
            (
                (coord - half_fp).ceil() as isize,
                (coord + half_fp).ceil() as isize,
            )
        } else {
            let idx = round_mask_coord(coord);
            (idx, idx.saturating_add(1))
        };
        let s = start.clamp(0, limit) as usize;
        let e = end.clamp(0, limit) as usize;
        (s < e).then_some((s, e))
    }

    let fill_row = |merged_scratch: &mut Vec<u32>, y: usize, row_words: &mut [u32]| {
        let py = y as f64;
        let canvas_y = match lattice {
            None => py + out_ry,
            Some((_, wy, _, sy)) => (py + 0.5 + wy) / sy + out_ry,
        };
        let row_y_x = m01 * canvas_y;
        let row_y_y = m11 * canvas_y;

        if m10 == 0.0 {
            let edge_y = (row_y_y + m12) + reg_y;
            if edge_y < leaf_y || edge_y >= leaf_bottom {
                return;
            }
            let src_y = (edge_y - center_shift).clamp(leaf_y, max_clamped_y);
            let Some((top, bottom)) =
                coverage_bounds_fast(src_y * mask_scale_y, fp_y_gt_1, half_fy, mask_h_i)
            else {
                return;
            };
            if top > max_my || bottom <= min_my {
                return;
            }
            let src_row: &[u32] = if bottom - top == 1 {
                &mask_words[top * mask_wpl..(top + 1) * mask_wpl]
            } else {
                merged_scratch.resize(mask_wpl, 0);
                merged_scratch.copy_from_slice(&mask_words[top * mask_wpl..(top + 1) * mask_wpl]);
                for sy in (top + 1)..bottom {
                    let srow = &mask_words[sy * mask_wpl..(sy + 1) * mask_wpl];
                    for (dst, &src) in merged_scratch.iter_mut().zip(srow) {
                        *dst |= src;
                    }
                }
                merged_scratch.as_slice()
            };
            let map_x_end = |px: f64| -> f64 {
                let canvas_x = match lattice {
                    None => px + out_rx,
                    Some((wx, _, sx, _)) => (px + 0.5 + wx) / sx + out_rx,
                };
                ((m00 * canvas_x + row_y_x) + m02) + reg_x
            };
            for (local_word, target) in row_words.iter_mut().enumerate() {
                let first_x = (first_word + local_word) * 32;
                let bit_start = out_x0.saturating_sub(first_x);
                let bit_end = out_x1.saturating_sub(first_x).min(32);
                if bit_start >= bit_end {
                    continue;
                }
                let ex0 = map_x_end((first_x + bit_start) as f64);
                let ex1 = map_x_end((first_x + bit_end - 1) as f64);
                let (ex_min, ex_max) = if ex0 <= ex1 { (ex0, ex1) } else { (ex1, ex0) };
                if ex_max < leaf_x || ex_min >= leaf_right {
                    continue;
                }
                let sx_lo = (ex_min - center_shift).clamp(leaf_x, max_clamped_x);
                let sx_hi = (ex_max - center_shift).clamp(leaf_x, max_clamped_x);
                let mx_lo_raw = round_mask_coord(sx_lo * mask_scale_x) - pad_x_i;
                let mx_hi_raw = round_mask_coord(sx_hi * mask_scale_x) + pad_x_i;
                let mx_lo = mx_lo_raw.max(min_mx_i);
                let mx_hi = mx_hi_raw.min(max_mx_i);
                if mx_lo > mx_hi {
                    continue;
                }
                let wx_lo = (mx_lo as usize) >> 5;
                let wx_hi = (mx_hi as usize) >> 5;
                let mut any_black = false;
                let mut all_black = ex_min >= leaf_x
                    && ex_max < leaf_right
                    && mx_lo_raw >= min_mx_i
                    && mx_hi_raw <= max_mx_i;
                for &w in &src_row[wx_lo..=wx_hi] {
                    any_black |= w != 0;
                    all_black &= w == u32::MAX;
                }
                if !any_black {
                    continue;
                }
                if all_black {
                    let count = bit_end - bit_start;
                    *target = if count == 32 {
                        u32::MAX
                    } else {
                        ((1u32 << count) - 1) << (32 - bit_end)
                    };
                    continue;
                }
                let mut word = 0u32;
                for bit in bit_start..bit_end {
                    let px = (first_x + bit) as f64;
                    let canvas_x = match lattice {
                        None => px + out_rx,
                        Some((wx, _, sx, _)) => (px + 0.5 + wx) / sx + out_rx,
                    };
                    let edge_x = ((m00 * canvas_x + row_y_x) + m02) + reg_x;
                    if edge_x < leaf_x || edge_x >= leaf_right {
                        continue;
                    }
                    let src_x = (edge_x - center_shift).clamp(leaf_x, max_clamped_x);
                    if let Some((left, right)) =
                        coverage_bounds_fast(src_x * mask_scale_x, fp_x_gt_1, half_fx, mask_w_i)
                    {
                        if row_has_any_bit(src_row, left, right) {
                            word |= 1u32 << (31 - bit);
                        }
                    }
                }
                *target = word;
            }
            return;
        }

        let map_word_end = |px: f64| -> (f64, f64) {
            let canvas_x = match lattice {
                None => px + out_rx,
                Some((wx, _, sx, _)) => (px + 0.5 + wx) / sx + out_rx,
            };
            (
                ((m00 * canvas_x + row_y_x) + m02) + reg_x,
                ((m10 * canvas_x + row_y_y) + m12) + reg_y,
            )
        };
        for (local_word, target) in row_words.iter_mut().enumerate() {
            let first_x = (first_word + local_word) * 32;
            let bit_start = out_x0.saturating_sub(first_x);
            let bit_end = out_x1.saturating_sub(first_x).min(32);
            if bit_start >= bit_end {
                continue;
            }
            let (ex0, ey0) = map_word_end((first_x + bit_start) as f64);
            let (ex1, ey1) = map_word_end((first_x + bit_end - 1) as f64);
            let (ex_min, ex_max) = if ex0 <= ex1 { (ex0, ex1) } else { (ex1, ex0) };
            let (ey_min, ey_max) = if ey0 <= ey1 { (ey0, ey1) } else { (ey1, ey0) };
            if ex_max < leaf_x || ex_min >= leaf_right || ey_max < leaf_y || ey_min >= leaf_bottom {
                continue;
            }
            let sx_lo = (ex_min - center_shift).clamp(leaf_x, max_clamped_x);
            let sx_hi = (ex_max - center_shift).clamp(leaf_x, max_clamped_x);
            let sy_lo = (ey_min - center_shift).clamp(leaf_y, max_clamped_y);
            let sy_hi = (ey_max - center_shift).clamp(leaf_y, max_clamped_y);
            let mx_lo_raw = round_mask_coord(sx_lo * mask_scale_x) - pad_x_i;
            let mx_hi_raw = round_mask_coord(sx_hi * mask_scale_x) + pad_x_i;
            let my_lo_raw = round_mask_coord(sy_lo * mask_scale_y) - pad_y_i;
            let my_hi_raw = round_mask_coord(sy_hi * mask_scale_y) + pad_y_i;
            let mx_lo = mx_lo_raw.max(min_mx_i);
            let mx_hi = mx_hi_raw.min(max_mx_i);
            let my_lo = my_lo_raw.max(min_my_i);
            let my_hi = my_hi_raw.min(max_my_i);
            if mx_lo > mx_hi || my_lo > my_hi {
                continue;
            }
            let wx_lo = (mx_lo as usize) >> 5;
            let wx_hi = (mx_hi as usize) >> 5;
            let mut any_source_black = false;
            let mut all_source_black = ex_min >= leaf_x
                && ex_max < leaf_right
                && ey_min >= leaf_y
                && ey_max < leaf_bottom
                && mx_lo_raw >= min_mx_i
                && mx_hi_raw <= max_mx_i
                && my_lo_raw >= min_my_i
                && my_hi_raw <= max_my_i;
            'probe: for myu in my_lo as usize..=my_hi as usize {
                let row_off = myu * mask_wpl;
                for wx in wx_lo..=wx_hi {
                    let w = mask_words[row_off + wx];
                    any_source_black |= w != 0;
                    all_source_black &= w == u32::MAX;
                    if any_source_black && !all_source_black {
                        break 'probe;
                    }
                }
            }
            if !any_source_black {
                continue;
            }
            if all_source_black {
                let count = bit_end - bit_start;
                *target = if count == 32 {
                    u32::MAX
                } else {
                    ((1u32 << count) - 1) << (32 - bit_end)
                };
                continue;
            }
            let mut word = 0u32;
            for bit in bit_start..bit_end {
                let px = (first_x + bit) as f64;
                let canvas_x = match lattice {
                    None => px + out_rx,
                    Some((wx, _, sx, _)) => (px + 0.5 + wx) / sx + out_rx,
                };
                let edge_x = ((m00 * canvas_x + row_y_x) + m02) + reg_x;
                let edge_y = ((m10 * canvas_x + row_y_y) + m12) + reg_y;
                if edge_x < leaf_x
                    || edge_x >= leaf_right
                    || edge_y < leaf_y
                    || edge_y >= leaf_bottom
                {
                    continue;
                }
                let src_x = (edge_x - center_shift).clamp(leaf_x, max_clamped_x);
                let src_y = (edge_y - center_shift).clamp(leaf_y, max_clamped_y);
                let Some((left, right)) =
                    coverage_bounds_fast(src_x * mask_scale_x, fp_x_gt_1, half_fx, mask_w_i)
                else {
                    continue;
                };
                let Some((top, bottom)) =
                    coverage_bounds_fast(src_y * mask_scale_y, fp_y_gt_1, half_fy, mask_h_i)
                else {
                    continue;
                };
                if (top..bottom).any(|sy| {
                    row_has_any_bit(&mask_words[sy * mask_wpl..(sy + 1) * mask_wpl], left, right)
                }) {
                    word |= 1u32 << (31 - bit);
                }
            }
            *target = word;
        }
    };

    let mut output = BinaryImage::new(rendered_width, rendered_height);
    let out_wpl = output.words_per_line();
    let dst_slice = &mut output.words_mut()[out_y0 * out_wpl..out_y1 * out_wpl];
    const PARALLEL_ACTIVE_PIXELS: usize = 65_536;
    if scan_primitives::parallel::current_num_threads() > 1
        && active_rows.saturating_mul(out_x1 - out_x0) >= PARALLEL_ACTIVE_PIXELS
    {
        dst_slice.par_chunks_mut(out_wpl).enumerate().for_each_init(
            Vec::new,
            |scratch, (row_offset, row_words)| {
                fill_row(
                    scratch,
                    out_y0 + row_offset,
                    &mut row_words[first_word..last_word],
                );
            },
        );
    } else {
        let mut scratch = Vec::new();
        for (row_offset, row_words) in dst_slice.chunks_mut(out_wpl).enumerate() {
            fill_row(
                &mut scratch,
                out_y0 + row_offset,
                &mut row_words[first_word..last_word],
            );
        }
    }
    output
}

fn prepare_region_masks(input: MaskPreparationInput<'_>) -> MaskPreparationOutput {
    let MaskPreparationInput {
        normalized,
        render_plan,
        rendered_width,
        rendered_height,
        source_picture_mask,
        halftone_zone_mask,
        spatial_tone_mask,
        chroma_picture_mask,
        tone_picture_mask,
        text_vicinity_mask,
        text_mask,
        trusted_foreground_mask,
        acquisition_edge_mask,
        half,
        region,
        options,
        preserve_confirmed_photo_tones,
        text_line_count,
        timings,
    } = input;
    let mask_rasterization_started = Instant::now();
    let mut rendered_picture_mask = source_picture_mask.map(|mask| {
        render_auxiliary_mask(
            mask,
            normalized,
            render_plan,
            rendered_width,
            rendered_height,
        )
    });
    // Halftone, spatial-tone, tone-picture and chroma geometry only partition
    // Mixed output; text vicinity also guides B&W thresholding. Continuous
    // output consumes none of them.
    let mixed = options.output_mode == OutputMode::Mixed;
    let render_for = |consumed: bool, mask: Option<&BinaryImage>| {
        mask.filter(|_| consumed).map(|mask| {
            render_auxiliary_mask(
                mask,
                normalized,
                render_plan,
                rendered_width,
                rendered_height,
            )
        })
    };
    let rendered_halftone_zone_mask = render_for(mixed, halftone_zone_mask);
    let rendered_spatial_tone_mask = render_for(mixed, spatial_tone_mask);
    let rendered_chroma_picture_mask = render_for(mixed, chroma_picture_mask);
    // Keep calibrated tone zones as geometry in render space. The alpha field
    // is useful for semantic protection, but it is not a complete layer
    // boundary: a bimodal photo or map can have low alpha over a valid
    // midtone region. Fresh Mixed composition must still own that region from
    // the cleaned raster rather than whitening it as unclassified paper.
    let rendered_tone_picture_mask = render_for(mixed, tone_picture_mask);
    let rendered_text_vicinity_mask = render_for(
        output_mode_uses_source_gray(options.output_mode),
        text_vicinity_mask,
    );
    let rendered_text_mask = text_mask.map(|mask| {
        render_auxiliary_mask(
            mask,
            normalized,
            render_plan,
            rendered_width,
            rendered_height,
        )
    });
    let rendered_trusted_foreground_mask = trusted_foreground_mask.map(|mask| {
        render_auxiliary_mask_preserve_ink(
            mask,
            normalized,
            render_plan,
            rendered_width,
            rendered_height,
        )
    });
    let rendered_acquisition_edge_mask = (!options.ocr_mode
        && (output_mode_uses_source_gray(options.output_mode)
            || options.output_mode == OutputMode::Grayscale))
        .then(|| {
            acquisition_edge_mask
                .filter(|mask| mask.count_black() > 0)
                .map(|mask| {
                    render_auxiliary_mask(
                        mask,
                        normalized,
                        render_plan,
                        rendered_width,
                        rendered_height,
                    )
                })
        })
        .flatten()
        .filter(|mask| mask.count_black() > 0);
    let rendered_manual_picture_mask =
        manual_picture_crop_authority(options, normalized.width(), normalized.height())
            .map(|mask| {
                render_auxiliary_mask(
                    &mask,
                    normalized,
                    render_plan,
                    rendered_width,
                    rendered_height,
                )
            })
            .filter(|mask| mask.count_black() > 0);
    let rendered_manual_protected_mask = {
        let manual_content =
            options.resolved_manual_content_for(half, normalized.width(), normalized.height());
        match (rendered_manual_picture_mask.as_ref(), manual_content) {
            (None, None) => None,
            (Some(picture), None) => Some(picture.clone()),
            (picture, Some(manual)) => {
                let source_manual = Rect::new(
                    region.x + manual.x.clamp(0.0, region.width),
                    region.y + manual.y.clamp(0.0, region.height),
                    manual.width.clamp(0.0, region.width),
                    manual.height.clamp(0.0, region.height),
                );
                let manual_box_mask = render_binary_mask_from_source_rect(
                    render_plan,
                    rendered_width,
                    rendered_height,
                    source_manual,
                );
                let protected = match picture {
                    Some(pic) => pic.or(&manual_box_mask),
                    None => manual_box_mask,
                };
                (protected.count_black() > 0).then_some(protected)
            }
        }
    };
    if mixed {
        partition_mixed_picture_mask(
            &mut rendered_picture_mask,
            preserve_confirmed_photo_tones,
            rendered_spatial_tone_mask.as_ref(),
            rendered_chroma_picture_mask.as_ref(),
            rendered_tone_picture_mask.as_ref(),
            rendered_halftone_zone_mask.as_ref(),
            rendered_text_vicinity_mask.as_ref(),
            options.dpi,
            text_line_count,
        );
    }
    timings.mask_rasterization_ms += mask_rasterization_started.elapsed().as_secs_f64() * 1_000.0;
    MaskPreparationOutput {
        rendered_picture_mask,
        rendered_chroma_picture_mask,
        rendered_text_vicinity_mask,
        rendered_text_mask,
        rendered_trusted_foreground_mask,
        rendered_acquisition_edge_mask,
        rendered_manual_picture_mask,
        rendered_manual_protected_mask,
    }
}

fn render_binary_mask_from_source_rect(
    render_plan: &ComposedRenderPlan,
    rendered_width: usize,
    rendered_height: usize,
    source_rect: Rect,
) -> BinaryImage {
    BinaryImage::from_fn_parallel(rendered_width, rendered_height, |x, y| {
        render_plan
            .output_to_source(Point::new(x as f64 + 0.5, y as f64 + 0.5))
            .is_some_and(|point| {
                point.x >= source_rect.x
                    && point.x <= source_rect.right()
                    && point.y >= source_rect.y
                    && point.y <= source_rect.bottom()
            })
    })
}

struct BilevelProcessingInput<'a> {
    rendered_gray: GrayImage,
    rendered_source_gray: GrayImage,
    spread_source: &'a GrayImage,
    canonical_routing_sample: &'a GrayImage,
    options: &'a CleanupOptions,
    spread_plan: Option<&'a SpreadBinarizationPlan>,
    calibration: PageCalibration,
    rendered_picture_mask: Option<&'a BinaryImage>,
    rendered_text_mask: Option<&'a BinaryImage>,
    rendered_text_vicinity_mask: Option<&'a BinaryImage>,
    rendered_trusted_foreground_mask: Option<&'a BinaryImage>,
    rendered_acquisition_edge_mask: Option<&'a BinaryImage>,
    rendered_manual_picture_mask: Option<&'a BinaryImage>,
    rendered_manual_protected_mask: Option<&'a BinaryImage>,
    ink_ownership_mask: Option<&'a BinaryImage>,
    normalized_width: usize,
    normalized_height: usize,
    source_page_index: usize,
    half: PageHalf,
    split: &'a SplitResult,
    region: Rect,
    render_plan: &'a ComposedRenderPlan,
    source_content_box: Option<Rect>,
    fold_edge_blank_leaf: bool,
    unowned_fold_edge_blank_leaf: bool,
    suppress_bilevel_collapse: bool,
    effectively_blank: bool,
    pale_tonal_structure: bool,
    timings: &'a mut PageStageTimings,
}

struct BilevelProcessingOutput {
    image: CleanupRaster,
    binarization_mode: Option<crate::BinarizationMode>,
    binarization_diagnostics: Option<BinarizationDiagnostics>,
    despeckle_fallback: bool,
    emitted_output_mode: OutputMode,
    ink_consistency_diagnostics: Option<InkConsistencyDiagnostics>,
    conservation_warnings: Vec<String>,
}

struct CollapsedGrayscaleInput<'a> {
    fallback: GrayImage,
    removed_edge_bands: Option<&'a BinaryImage>,
    acquisition_removed: Option<&'a BinaryImage>,
    half: PageHalf,
    split: &'a SplitResult,
    unowned_fold_edge_blank_leaf: bool,
}

fn invert_gray_in_place(image: &mut GrayImage) {
    for y in 0..image.height() {
        for value in image.row_mut(y) {
            *value = 255 - *value;
        }
    }
}

fn collapsed_grayscale_output(input: CollapsedGrayscaleInput<'_>) -> GrayImage {
    let CollapsedGrayscaleInput {
        fallback,
        removed_edge_bands,
        acquisition_removed,
        half,
        split,
        unowned_fold_edge_blank_leaf,
    } = input;
    let mut image = whiten_collapsed_blank_fold_margin(
        fallback,
        removed_edge_bands,
        half,
        split,
        unowned_fold_edge_blank_leaf,
    );
    if let Some(acquisition_mask) = acquisition_removed {
        let width = image.width().min(acquisition_mask.width());
        let height = image.height().min(acquisition_mask.height());
        for y in 0..height {
            let row = image.row_mut(y);
            for (x, pixel) in row.iter_mut().take(width).enumerate() {
                if acquisition_mask.get(x, y) {
                    *pixel = 255;
                }
            }
        }
    }
    image
}

struct TrustedBilevelInput<'a> {
    trusted_foreground: &'a BinaryImage,
    rendered_source_gray: GrayImage,
    spread_source: &'a GrayImage,
    rendered_picture_mask: Option<&'a BinaryImage>,
    rendered_text_mask: Option<&'a BinaryImage>,
    rendered_text_vicinity_mask: Option<&'a BinaryImage>,
    rendered_acquisition_edge_mask: Option<&'a BinaryImage>,
    rendered_manual_protected_mask: Option<&'a BinaryImage>,
    analysis_dpi: f64,
    options: &'a CleanupOptions,
    mode: crate::BinarizationMode,
    routing_diagnostics: BinarizationDiagnostics,
    source_page_index: usize,
    half: PageHalf,
    split: &'a SplitResult,
    region: Rect,
    render_plan: &'a ComposedRenderPlan,
    source_content_box: Option<Rect>,
    fold_edge_blank_leaf: bool,
    unowned_fold_edge_blank_leaf: bool,
    effectively_blank: bool,
    pale_tonal_structure: bool,
    normalized_width: usize,
    normalized_height: usize,
}

fn process_trusted_bilevel_output(input: TrustedBilevelInput<'_>) -> BilevelProcessingOutput {
    let TrustedBilevelInput {
        trusted_foreground,
        rendered_source_gray,
        spread_source,
        rendered_picture_mask,
        rendered_text_mask,
        rendered_text_vicinity_mask,
        rendered_acquisition_edge_mask,
        rendered_manual_protected_mask,
        analysis_dpi,
        options,
        mode,
        routing_diagnostics,
        source_page_index,
        half,
        split,
        region,
        render_plan,
        source_content_box,
        fold_edge_blank_leaf,
        unowned_fold_edge_blank_leaf,
        effectively_blank,
        pale_tonal_structure,
        normalized_width,
        normalized_height,
    } = input;
    let mut conservation_warnings = Vec::new();
    let mut ink_consistency_diagnostics = None;
    let (image, emitted_output_mode) = if !effectively_blank
        && pale_tonal_structure
        && pale_bilevel_collapse(trusted_foreground, pale_tonal_structure)
    {
        let fold_output = fold_edge_filtering::run(fold_edge_filtering::Input {
            binary: Cow::Borrowed(trusted_foreground),
            picture_mask: rendered_picture_mask,
            text_mask: rendered_text_mask,
            text_vicinity_mask: rendered_text_vicinity_mask,
            acquisition_edge_mask: rendered_acquisition_edge_mask,
            manual_protected_mask: rendered_manual_protected_mask,
            spread_source: Some(spread_source),
            half,
            split,
            region,
            render_plan,
            source_content_box,
            blank_leaf: fold_edge_blank_leaf,
            dpi: options.dpi,
            canonical_dpi: analysis_dpi,
        });
        let fold_removed_edge_bands = fold_output.removed;
        conservation_warnings.push(format!(
            "Black-and-white rendering left source page {} ({}) empty although the leaf carries structure; the grayscale rendition was emitted instead",
            source_page_index + 1,
            page_half_label(half)
        ));
        let grayscale_fallback = collapsed_grayscale_output(CollapsedGrayscaleInput {
            fallback: rendered_source_gray,
            removed_edge_bands: fold_removed_edge_bands.as_ref(),
            acquisition_removed: fold_output.acquisition_removed.as_ref(),
            half,
            split,
            unowned_fold_edge_blank_leaf,
        });
        (
            CleanupRaster::Gray(grayscale_fallback),
            OutputMode::Grayscale,
        )
    } else {
        let trusted_foreground = options.page_ink_consistency.map_or_else(
            || trusted_foreground.clone(),
            |context| {
                let (stabilized, diagnostics) = stabilize_trusted_stroke_mass(
                    trusted_foreground,
                    &rendered_source_gray,
                    rendered_picture_mask,
                    context,
                    normalized_width,
                    normalized_height,
                    options.dpi,
                );
                ink_consistency_diagnostics = Some(diagnostics);
                stabilized
            },
        );
        let trusted_foreground = fold_edge_filtering::run(fold_edge_filtering::Input {
            binary: Cow::Owned(trusted_foreground),
            picture_mask: rendered_picture_mask,
            text_mask: rendered_text_mask,
            text_vicinity_mask: rendered_text_vicinity_mask,
            acquisition_edge_mask: rendered_acquisition_edge_mask,
            manual_protected_mask: rendered_manual_protected_mask,
            spread_source: Some(spread_source),
            half,
            split,
            region,
            render_plan,
            source_content_box,
            blank_leaf: fold_edge_blank_leaf,
            dpi: options.dpi,
            canonical_dpi: analysis_dpi,
        })
        .kept;
        (
            CleanupRaster::Bilevel(trusted_foreground),
            options.output_mode,
        )
    };
    BilevelProcessingOutput {
        image,
        binarization_mode: Some(mode),
        binarization_diagnostics: Some(routing_diagnostics),
        despeckle_fallback: false,
        emitted_output_mode,
        ink_consistency_diagnostics,
        conservation_warnings,
    }
}

fn process_fresh_bilevel_output(
    input: BilevelProcessingInput<'_>,
    routing: Option<BinarizationDiagnostics>,
) -> BilevelProcessingOutput {
    let BilevelProcessingInput {
        rendered_gray,
        mut rendered_source_gray,
        spread_source,
        canonical_routing_sample,
        options,
        spread_plan,
        calibration,
        rendered_picture_mask,
        rendered_text_mask,
        rendered_text_vicinity_mask,
        rendered_trusted_foreground_mask,
        rendered_acquisition_edge_mask,
        rendered_manual_picture_mask,
        rendered_manual_protected_mask,
        ink_ownership_mask,
        source_page_index,
        half,
        split,
        region,
        render_plan,
        source_content_box,
        fold_edge_blank_leaf,
        unowned_fold_edge_blank_leaf,
        suppress_bilevel_collapse,
        effectively_blank,
        pale_tonal_structure,
        timings,
        ..
    } = input;
    let mut conservation_warnings = Vec::new();
    let mut emitted_output_mode = options.output_mode;
    let detected_dark_background_mask = options
        .ocr_mode
        .then(|| {
            if options.ocr_polarity_only {
                crate::bw::dark_background_ocr_polarity_mask(&rendered_source_gray, options.dpi)
            } else {
                dark_background_ocr_mask(&rendered_source_gray)
            }
        })
        .flatten();
    if options.ocr_polarity_only {
        // `preprocessing=off` still needs a raster Tesseract can read. This
        // is intentionally the only operation allowed in that mode: preserve
        // ordinary pages byte-for-byte and emit only the polarity-correct
        // light-on-dark stencil for detected covers.
        return match detected_dark_background_mask {
            Some(mask) if mask.count_black() > 0 => BilevelProcessingOutput {
                image: CleanupRaster::Bilevel(mask),
                binarization_mode: None,
                binarization_diagnostics: None,
                despeckle_fallback: false,
                emitted_output_mode: OutputMode::Bw,
                ink_consistency_diagnostics: None,
                conservation_warnings: Vec::new(),
            },
            _ => BilevelProcessingOutput {
                image: CleanupRaster::Gray(rendered_source_gray),
                binarization_mode: None,
                binarization_diagnostics: None,
                despeckle_fallback: false,
                emitted_output_mode: OutputMode::Grayscale,
                ink_consistency_diagnostics: None,
                conservation_warnings: Vec::new(),
            },
        };
    }
    let dark_background_binary = detected_dark_background_mask.and_then(|mask| {
        if let Some(picture_mask) = rendered_picture_mask {
            let subtracted = mask.subtract(picture_mask);
            (subtracted.count_black() > 0).then_some(subtracted)
        } else {
            // `dark_background_ocr_mask` returns `Some` only when nonempty.
            Some(mask)
        }
    });
    let is_dark_background_ocr = dark_background_binary.is_some();
    // The shared cleanup guards are deliberately written for dark ink on a
    // light page. Feed them the polarity-correct source when the OCR detector
    // has selected a light-on-dark cover, while keeping the same guard order
    // and picture/fold/ownership filtering as every other B&W page.
    if is_dark_background_ocr {
        invert_gray_in_place(&mut rendered_source_gray);
    }
    let mut protected_picture: Option<BinaryImage> = None;
    let mut raw_gradient_bounds: Option<RawGradientBounds> = None;
    let mut raw_paper_reference: Option<u8> = None;
    let (binary, despeckle_fallback, binarization_mode, binarization_diagnostics) =
        if let Some(binary) = dark_background_binary {
            // The dark-cover detector has already produced the polarity-correct
            // OCR stencil. Do not spend time running the ordinary light-on-dark
            // threshold and postprocess stages just to discard their output.
            (binary, false, None, None)
        } else {
            let routing_diagnostics = routing.unwrap_or_else(|| {
                spread_plan.map_or_else(
                    || resolve_binarization_diagnostics(canonical_routing_sample, options),
                    |plan| plan.diagnostics(),
                )
            });
            let mode = routing_diagnostics.route;
            let global_threshold_source =
                (mode == crate::BinarizationMode::Otsu).then_some(&rendered_source_gray);
            let binarization_started = Instant::now();
            let (binary, diagnostics, despeckle_fallback, stage_timings) =
                binarize_normalized_with_diagnostics_shared(
                    BinarizationInput {
                        normalized: &rendered_gray,
                        raw_source: &rendered_source_gray,
                        routing_diagnostics,
                        global_threshold_source,
                        options,
                        calibration,
                        picture_mask: rendered_picture_mask,
                        text_vicinity: rendered_text_vicinity_mask,
                        spread_plan,
                        detect_dark_background: false,
                    },
                    Some(&mut protected_picture),
                    Some(&mut raw_gradient_bounds),
                    Some(&mut raw_paper_reference),
                );
            timings.threshold_preparation_ms += stage_timings.preparation_ms;
            timings.thresholding_ms += stage_timings.thresholding_ms;
            timings.binary_postprocess_ms += stage_timings.postprocess_ms;
            timings.binarization_ms += binarization_started.elapsed().as_secs_f64() * 1_000.0;
            (binary, despeckle_fallback, Some(mode), Some(diagnostics))
        };
    let filter_source = &rendered_source_gray;
    if !is_dark_background_ocr && protected_picture.is_none() {
        protected_picture =
            rendered_picture_mask.map(|mask| protected_picture_mask(mask, options.dpi));
    }
    // This fallback reconstructs horizontal rules from the ordinary dark-ink
    // polarity. A dark cover already has a polarity-correct global mask, and
    // running the rule rescue against its inverted texture would turn cover
    // grain into connected marks that split otherwise valid title words.
    let binary = if !is_dark_background_ocr {
        restore_genuine_horizontal_rules_with_protected(
            binary,
            filter_source,
            rendered_picture_mask,
            protected_picture.as_ref(),
            Some(&mut raw_paper_reference),
            rendered_text_mask,
            rendered_text_vicinity_mask,
            options.dpi,
        )
    } else {
        binary
    };
    let conservative = binary;
    let cleaned = filter_soft_shallow_bleed_components_with_shared(
        &conservative,
        filter_source,
        rendered_picture_mask,
        protected_picture.as_ref(),
        raw_gradient_bounds.as_ref(),
        Some(&mut raw_paper_reference),
        rendered_text_mask,
        rendered_text_vicinity_mask,
        rendered_manual_picture_mask,
        options.dpi,
        matches!(
            binarization_mode,
            Some(crate::BinarizationMode::Wolf | crate::BinarizationMode::Sauvola)
        ),
    );
    drop(raw_gradient_bounds);
    drop(protected_picture);
    let conservative = ink_ownership_mask.is_some().then_some(conservative);
    let cleaned = enforce_source_ink_support(
        cleaned,
        filter_source,
        rendered_trusted_foreground_mask,
        options.source_has_bilevel_layer && !options.trusted_selection_incomplete,
        options.dpi,
    );
    let (binary, _) = conserve_page_ink(
        conservative,
        cleaned,
        ink_ownership_mask,
        source_page_index,
        half,
        &mut conservation_warnings,
    );
    let fold_output = fold_edge_filtering::run(fold_edge_filtering::Input {
        binary: Cow::Owned(binary),
        picture_mask: rendered_picture_mask,
        text_mask: rendered_text_mask,
        text_vicinity_mask: rendered_text_vicinity_mask,
        acquisition_edge_mask: rendered_acquisition_edge_mask,
        manual_protected_mask: rendered_manual_protected_mask,
        spread_source: Some(spread_source),
        half,
        split,
        region,
        render_plan,
        source_content_box,
        blank_leaf: fold_edge_blank_leaf,
        dpi: options.dpi,
        canonical_dpi: calibration.effective_dpi,
    });
    let binary = fold_output.kept;
    let fold_removed_edge_bands = fold_output.removed;
    let image = if should_fallback_bilevel_collapse(
        &binary,
        suppress_bilevel_collapse,
        pale_tonal_structure,
    ) {
        conservation_warnings.push(format!(
            "Black-and-white rendering left source page {} ({}) empty although the leaf carries structure; the grayscale rendition was emitted instead",
            source_page_index + 1,
            page_half_label(half)
        ));
        emitted_output_mode = OutputMode::Grayscale;
        let grayscale_fallback = if pale_tonal_structure {
            if is_dark_background_ocr {
                invert_gray_in_place(&mut rendered_source_gray);
            }
            rendered_source_gray
        } else {
            rendered_gray
        };
        let grayscale_fallback = collapsed_grayscale_output(CollapsedGrayscaleInput {
            fallback: grayscale_fallback,
            removed_edge_bands: fold_removed_edge_bands.as_ref(),
            acquisition_removed: fold_output.acquisition_removed.as_ref(),
            half,
            split,
            unowned_fold_edge_blank_leaf,
        });
        CleanupRaster::Gray(grayscale_fallback)
    } else {
        finalize_bilevel_or_clear_specks(
            binary,
            effectively_blank,
            suppress_bilevel_collapse,
            options,
        )
    };
    BilevelProcessingOutput {
        image,
        binarization_mode,
        binarization_diagnostics,
        despeckle_fallback,
        emitted_output_mode,
        ink_consistency_diagnostics: None,
        conservation_warnings,
    }
}

fn process_fresh_bilevel_with_capture_conservation<const RECOMPUTE_ROUTING: bool>(
    input: BilevelProcessingInput<'_>,
) -> BilevelProcessingOutput {
    if input.options.ocr_mode
        || !input
            .options
            .capture_detail_replay
            .unwrap_or(input.options.explicitly_requested_bw)
        || input.spread_plan.is_some()
    {
        return process_fresh_bilevel_output(input, None);
    }
    let routing = resolve_binarization_diagnostics(input.canonical_routing_sample, input.options);
    if !crate::bw::soft_capture_detail_enabled(
        input.options,
        &routing,
        &input.rendered_source_gray,
        input.spread_plan,
    ) {
        return process_fresh_bilevel_output(input, (!RECOMPUTE_ROUTING).then_some(routing));
    }
    let shared_routing = (!RECOMPUTE_ROUTING).then_some(routing);
    // Evaluate both tonal cuts on this same rendered leaf. Placement, paper
    // ownership and the source raster stay fixed; there is no second PDF
    // render or any additional lossy encoding. The reference still passes
    // through all final noise/fold/marginalia guards before supplying pixels.
    let mut reference_options = input.options.clone();
    reference_options.capture_detail_replay = Some(false);
    let reference = process_fresh_bilevel_output(
        BilevelProcessingInput {
            rendered_gray: input.rendered_gray.clone(),
            rendered_source_gray: input.rendered_source_gray.clone(),
            options: &reference_options,
            timings: &mut *input.timings,
            ..input
        },
        shared_routing,
    );
    let Some(reference_ink) = reference.image.bilevel() else {
        return reference;
    };
    let mut candidate = process_fresh_bilevel_output(input, shared_routing);
    let CleanupRaster::Bilevel(candidate_ink) = candidate.image else {
        return reference;
    };
    candidate.image = CleanupRaster::Bilevel(crate::bw::conserve_soft_capture_marks(
        &candidate_ink,
        reference_ink,
    ));
    candidate
}

fn process_bilevel_output(input: BilevelProcessingInput<'_>) -> BilevelProcessingOutput {
    if let Some(trusted_foreground) = input.rendered_trusted_foreground_mask.filter(|_| {
        input.options.source_has_bilevel_layer && !input.options.trusted_selection_incomplete
    }) {
        let BilevelProcessingInput {
            rendered_source_gray,
            spread_source,
            canonical_routing_sample,
            options,
            spread_plan,
            rendered_picture_mask,
            rendered_text_mask,
            rendered_text_vicinity_mask,
            rendered_acquisition_edge_mask,
            rendered_manual_protected_mask,
            normalized_width,
            normalized_height,
            source_page_index,
            half,
            split,
            region,
            render_plan,
            source_content_box,
            fold_edge_blank_leaf,
            unowned_fold_edge_blank_leaf,
            effectively_blank,
            pale_tonal_structure,
            ..
        } = input;
        let routing_diagnostics = spread_plan.map_or_else(
            || resolve_binarization_diagnostics(canonical_routing_sample, options),
            |plan| plan.diagnostics(),
        );
        let mode = routing_diagnostics.route;
        process_trusted_bilevel_output(TrustedBilevelInput {
            trusted_foreground,
            rendered_source_gray,
            spread_source,
            rendered_picture_mask,
            rendered_text_mask,
            rendered_text_vicinity_mask,
            rendered_acquisition_edge_mask,
            rendered_manual_protected_mask,
            analysis_dpi: input.calibration.effective_dpi,
            options,
            mode,
            routing_diagnostics,
            source_page_index,
            half,
            split,
            region,
            render_plan,
            source_content_box,
            fold_edge_blank_leaf,
            unowned_fold_edge_blank_leaf,
            effectively_blank,
            pale_tonal_structure,
            normalized_width,
            normalized_height,
        })
    } else {
        process_fresh_bilevel_with_capture_conservation::<false>(input)
    }
}

struct MixedProcessingInput<'a> {
    rendered_gray: GrayImage,
    rendered_source_gray: GrayImage,
    spread_source: &'a GrayImage,
    rendered_color: &'a Option<RgbImage>,
    rendered_picture_mask: &'a Option<BinaryImage>,
    rendered_chroma_picture_mask: &'a Option<BinaryImage>,
    rendered_text_vicinity_mask: &'a Option<BinaryImage>,
    rendered_text_mask: &'a Option<BinaryImage>,
    rendered_trusted_foreground_mask: &'a Option<BinaryImage>,
    rendered_acquisition_edge_mask: Option<&'a BinaryImage>,
    rendered_manual_picture_mask: Option<&'a BinaryImage>,
    rendered_manual_protected_mask: Option<&'a BinaryImage>,
    canonical_routing_sample: &'a GrayImage,
    options: &'a CleanupOptions,
    spread_plan: Option<&'a SpreadBinarizationPlan>,
    calibration: PageCalibration,
    ink_ownership_mask: &'a Option<BinaryImage>,
    source_page_index: usize,
    half: PageHalf,
    split: &'a SplitResult,
    region: Rect,
    render_plan: &'a ComposedRenderPlan,
    source_content_box: Option<Rect>,
    fold_edge_blank_leaf: bool,
    unowned_fold_edge_blank_leaf: bool,
    suppress_bilevel_collapse: bool,
    pale_tonal_structure: bool,
    preserve_confirmed_photo_tones: bool,
    use_soft_alpha_foreground: bool,
    create_mixed_layers: bool,
    create_mixed_composite: bool,
    deskew: DeskewResult,
    effective_dewarp: bool,
    timings: &'a mut PageStageTimings,
    rendered_source_ownership: Option<&'a BinaryImage>,
}

struct MixedProcessingOutput {
    image: CleanupRaster,
    color_image: Option<RgbImage>,
    binarization_mode: Option<crate::BinarizationMode>,
    binarization_diagnostics: Option<BinarizationDiagnostics>,
    despeckle_fallback: bool,
    mixed_layers: Option<MixedLayers>,
    emitted_output_mode: OutputMode,
    conservation_warnings: Vec<String>,
}

fn process_mixed_without_picture(input: MixedProcessingInput<'_>) -> MixedProcessingOutput {
    let MixedProcessingInput {
        rendered_gray,
        rendered_source_gray,
        spread_source,
        rendered_picture_mask,
        rendered_text_vicinity_mask,
        rendered_text_mask,
        rendered_trusted_foreground_mask,
        rendered_acquisition_edge_mask,
        rendered_manual_picture_mask,
        rendered_manual_protected_mask,
        canonical_routing_sample,
        options,
        spread_plan,
        calibration,
        ink_ownership_mask,
        source_page_index,
        half,
        split,
        region,
        render_plan,
        source_content_box,
        fold_edge_blank_leaf,
        unowned_fold_edge_blank_leaf,
        suppress_bilevel_collapse,
        pale_tonal_structure,
        timings,
        rendered_source_ownership,
        ..
    } = input;
    let mut conservation_warnings = Vec::new();
    let routing_diagnostics = spread_plan.map_or_else(
        || resolve_binarization_diagnostics(canonical_routing_sample, options),
        |plan| plan.diagnostics(),
    );
    let route = routing_diagnostics.route;
    let global_threshold_source =
        (route == crate::BinarizationMode::Otsu).then_some(&rendered_source_gray);
    let mut raw_gradient_bounds: Option<RawGradientBounds> = None;
    let mut raw_paper_reference: Option<u8> = None;
    let binarization_started = Instant::now();
    let (binary, diagnostics, despeckle_fallback, stage_timings) =
        binarize_normalized_with_diagnostics_shared(
            BinarizationInput {
                normalized: &rendered_gray,
                raw_source: &rendered_source_gray,
                routing_diagnostics,
                global_threshold_source,
                options,
                calibration,
                picture_mask: rendered_picture_mask.as_ref(),
                text_vicinity: rendered_text_vicinity_mask.as_ref(),
                spread_plan,
                detect_dark_background: true,
            },
            None,
            Some(&mut raw_gradient_bounds),
            Some(&mut raw_paper_reference),
        );
    timings.threshold_preparation_ms += stage_timings.preparation_ms;
    timings.thresholding_ms += stage_timings.thresholding_ms;
    timings.binary_postprocess_ms += stage_timings.postprocess_ms;
    timings.binarization_ms += binarization_started.elapsed().as_secs_f64() * 1_000.0;
    let mode = diagnostics.route;
    let binary = restore_genuine_horizontal_rules_with_protected(
        binary,
        &rendered_source_gray,
        None,
        None,
        Some(&mut raw_paper_reference),
        rendered_text_mask.as_ref(),
        rendered_text_vicinity_mask.as_ref(),
        options.dpi,
    );
    let conservative = binary;
    let cleaned = filter_soft_shallow_bleed_components_with_shared(
        &conservative,
        &rendered_source_gray,
        None,
        None,
        raw_gradient_bounds.as_ref(),
        Some(&mut raw_paper_reference),
        rendered_text_mask.as_ref(),
        rendered_text_vicinity_mask.as_ref(),
        rendered_manual_picture_mask,
        options.dpi,
        matches!(
            mode,
            crate::BinarizationMode::Wolf | crate::BinarizationMode::Sauvola
        ),
    );
    drop(raw_gradient_bounds);
    let conservative = ink_ownership_mask.is_some().then_some(conservative);
    let cleaned = enforce_source_ink_support(
        cleaned,
        &rendered_source_gray,
        rendered_trusted_foreground_mask.as_ref(),
        options.source_has_bilevel_layer && !options.trusted_selection_incomplete,
        options.dpi,
    );
    let (binary, _) = conserve_page_ink(
        conservative,
        cleaned,
        ink_ownership_mask.as_ref(),
        source_page_index,
        half,
        &mut conservation_warnings,
    );
    let fold_output = fold_edge_filtering::run(fold_edge_filtering::Input {
        binary: Cow::Owned(binary),
        picture_mask: rendered_picture_mask.as_ref(),
        text_mask: rendered_text_mask.as_ref(),
        text_vicinity_mask: rendered_text_vicinity_mask.as_ref(),
        acquisition_edge_mask: rendered_acquisition_edge_mask,
        manual_protected_mask: rendered_manual_protected_mask,
        spread_source: Some(spread_source),
        half,
        split,
        region,
        render_plan,
        source_content_box,
        blank_leaf: fold_edge_blank_leaf,
        dpi: options.dpi,
        canonical_dpi: calibration.effective_dpi,
    });
    let binary = match rendered_source_ownership {
        Some(owned) => fold_output.kept.subtract(owned),
        None => fold_output.kept,
    };
    let fold_removed_edge_bands = fold_output.removed;
    let (image, emitted_output_mode) = if should_fallback_bilevel_collapse(
        &binary,
        suppress_bilevel_collapse,
        pale_tonal_structure,
    ) {
        conservation_warnings.push(format!(
                "Black-and-white rendering left source page {} ({}) empty although the leaf carries structure; the grayscale rendition was emitted instead",
                source_page_index + 1,
                page_half_label(half)
            ));
        let fallback = if pale_tonal_structure {
            rendered_source_gray
        } else {
            rendered_gray
        };
        let image = collapsed_grayscale_output(CollapsedGrayscaleInput {
            fallback,
            removed_edge_bands: fold_removed_edge_bands.as_ref(),
            acquisition_removed: fold_output.acquisition_removed.as_ref(),
            half,
            split,
            unowned_fold_edge_blank_leaf,
        });
        (CleanupRaster::Gray(image), OutputMode::Grayscale)
    } else {
        (CleanupRaster::Bilevel(binary), OutputMode::Mixed)
    };
    MixedProcessingOutput {
        image,
        color_image: None,
        binarization_mode: Some(mode),
        binarization_diagnostics: Some(diagnostics),
        despeckle_fallback,
        mixed_layers: None,
        emitted_output_mode,
        conservation_warnings,
    }
}

fn process_mixed_output(input: MixedProcessingInput<'_>) -> MixedProcessingOutput {
    if input
        .rendered_picture_mask
        .as_ref()
        .is_none_or(|picture_mask| picture_mask.count_black() == 0)
    {
        return process_mixed_without_picture(input);
    }
    let MixedProcessingInput {
        rendered_gray,
        rendered_source_gray,
        spread_source,
        rendered_color,
        rendered_picture_mask,
        rendered_chroma_picture_mask,
        rendered_text_vicinity_mask,
        rendered_text_mask,
        rendered_trusted_foreground_mask,
        rendered_acquisition_edge_mask,
        rendered_manual_picture_mask,
        rendered_manual_protected_mask,
        canonical_routing_sample,
        options,
        spread_plan,
        calibration,
        ink_ownership_mask,
        source_page_index,
        half,
        split,
        region,
        render_plan,
        source_content_box,
        fold_edge_blank_leaf,
        preserve_confirmed_photo_tones,
        use_soft_alpha_foreground,
        create_mixed_layers,
        create_mixed_composite,
        deskew,
        effective_dewarp,
        timings,
        rendered_source_ownership,
        ..
    } = input;
    let mut conservation_warnings = Vec::new();
    let emitted_output_mode = OutputMode::Mixed;
    let picture_mask = rendered_picture_mask
        .as_ref()
        .expect("mixed output prepares a picture mask");
    let (
        image,
        color_image,
        binarization_mode,
        binarization_diagnostics,
        despeckle_fallback,
        mixed_layers,
    ) = {
        // Mixed pages are uncommon and their picture-excluding route is
        // resolved inside the binarizer. Keep a geometry-matched raw
        // tone field available so a global route preserves the scan's
        // original glyph boundary. Adaptive routes ignore this field.
        let global_threshold_source = &rendered_source_gray;
        let routing_diagnostics = spread_plan.map_or_else(
            || resolve_binarization_diagnostics(canonical_routing_sample, options),
            |plan| plan.diagnostics(),
        );
        let binarization_started = Instant::now();
        let protected_picture = protected_picture_mask(picture_mask, options.dpi);
        timings.threshold_preparation_ms += binarization_started.elapsed().as_secs_f64() * 1_000.0;
        let mut raw_gradient_bounds: Option<RawGradientBounds> = None;
        let mut raw_paper_reference: Option<u8> = None;
        let (binary, diagnostics, despeckle_fallback, stage_timings) =
            binarize_normalized_with_diagnostics_excluding_shared(
                &rendered_gray,
                &rendered_source_gray,
                routing_diagnostics,
                Some(global_threshold_source),
                options,
                calibration,
                picture_mask,
                Some(&protected_picture),
                rendered_text_vicinity_mask.as_ref(),
                spread_plan,
                Some(&mut raw_gradient_bounds),
                Some(&mut raw_paper_reference),
            );
        timings.threshold_preparation_ms += stage_timings.preparation_ms;
        timings.thresholding_ms += stage_timings.thresholding_ms;
        timings.binary_postprocess_ms += stage_timings.postprocess_ms;
        timings.binarization_ms += binarization_started.elapsed().as_secs_f64() * 1_000.0;
        let mode = diagnostics.route;
        let composition_started = Instant::now();
        // Semantic text recall may not reclaim pixels that the
        // representation has already assigned to a picture or an
        // independent-chroma plate. Red seals and map fills can
        // look text-like; OR-ing the raw text mask here painted
        // them into the black stencil and then whitened them out
        // of the continuous-tone background.
        // One recall mask serves both representations. The stencil
        // unions it below; soft-alpha composition takes its text
        // ownership and per-pixel trust from the same mask. Handing
        // the raw evidence to either one puts the coarse-grid halo
        // back on the page by a different route.
        let text_recall = rendered_text_mask
            .as_ref()
            .map(|text_mask| unowned_text_recall(&text_mask.subtract(picture_mask), &binary));
        let mut binary = match text_recall.as_ref() {
            Some(recall) => binary.or(recall),
            None => binary,
        };
        if matches!(
            options.binarization,
            crate::BinarizationMode::Auto | crate::BinarizationMode::Otsu
        ) {
            binary = binary.or(&rescue_isolated_raw_ink(
                &rendered_source_gray,
                picture_mask,
                options.dpi,
            ));
        }
        let conservative = ink_ownership_mask.is_some().then(|| binary.clone());
        let protected = rendered_manual_protected_mask.map(|mask| picture_mask.or(mask));
        let (binary, removed_edge_bands) = suppress_scanner_edge_bands(
            &binary,
            &rendered_source_gray,
            protected.as_ref().unwrap_or(picture_mask),
            rendered_text_mask.as_ref(),
            options.dpi,
        );
        let binary = restore_genuine_horizontal_rules_with_protected(
            binary,
            &rendered_source_gray,
            Some(picture_mask),
            Some(&protected_picture),
            Some(&mut raw_paper_reference),
            rendered_text_mask.as_ref(),
            rendered_text_vicinity_mask.as_ref(),
            options.dpi,
        );
        let binary = filter_soft_shallow_bleed_components_with_shared(
            &binary,
            &rendered_source_gray,
            Some(picture_mask),
            Some(&protected_picture),
            raw_gradient_bounds.as_ref(),
            Some(&mut raw_paper_reference),
            rendered_text_mask.as_ref(),
            rendered_text_vicinity_mask.as_ref(),
            rendered_manual_picture_mask,
            options.dpi,
            matches!(
                diagnostics.route,
                crate::BinarizationMode::Wolf | crate::BinarizationMode::Sauvola
            ),
        );
        drop(raw_gradient_bounds);
        // Producer MRC selections are excellent glyph evidence,
        // but they can also contain dark samples from photographs
        // and reliefs. The Mixed partition is authoritative: a
        // trusted selection may restore text only outside the
        // calibrated continuous-tone ownership mask.
        let trusted_text_foreground =
            trusted_mixed_foreground(rendered_trusted_foreground_mask.as_ref(), picture_mask);
        let binary = enforce_source_ink_support(
            binary,
            &rendered_source_gray,
            trusted_text_foreground.as_ref(),
            options.source_has_bilevel_layer && !options.trusted_selection_incomplete,
            options.dpi,
        );
        // Restoring the pre-suppression stencil also has to restore
        // the bands it removed: composition whitens them out of the
        // background layer, which would delete the very ink the
        // guard just decided to keep.
        let (binary, conserved) = conserve_page_ink(
            conservative,
            binary,
            ink_ownership_mask.as_ref(),
            source_page_index,
            half,
            &mut conservation_warnings,
        );
        let fold_output = fold_edge_filtering::run(fold_edge_filtering::Input {
            binary: Cow::Owned(binary),
            picture_mask: Some(picture_mask),
            text_mask: rendered_text_mask.as_ref(),
            text_vicinity_mask: rendered_text_vicinity_mask.as_ref(),
            acquisition_edge_mask: rendered_acquisition_edge_mask,
            manual_protected_mask: rendered_manual_protected_mask,
            spread_source: Some(spread_source),
            half,
            split,
            region,
            render_plan,
            source_content_box,
            blank_leaf: fold_edge_blank_leaf,
            dpi: options.dpi,
            canonical_dpi: calibration.effective_dpi,
        });
        let binary = fold_output.kept;
        let fold_and_acq_removed = match (
            fold_output.removed,
            fold_output.acquisition_removed.as_ref(),
        ) {
            (Some(removed), Some(acq)) => Some(removed.or(acq)),
            (Some(removed), None) => Some(removed),
            (None, Some(acq)) => Some(acq.clone()),
            (None, None) => None,
        };
        let removed_edge_bands = if !conserved {
            Some(match fold_and_acq_removed.as_ref() {
                Some(removed) => removed_edge_bands.or(removed),
                None => removed_edge_bands,
            })
        } else {
            fold_and_acq_removed.filter(|mask| mask.count_black() > 0)
        };
        let acquisition_trimmed_trusted = fold_output
            .acquisition_removed
            .as_ref()
            .zip(rendered_trusted_foreground_mask.as_ref())
            .is_some_and(|(acq, fg)| fg.and(acq).count_black() > 0);
        let reuse_source_mrc_foreground = !acquisition_trimmed_trusted
            && can_reuse_source_mrc_foreground(
                options,
                rendered_trusted_foreground_mask.as_ref(),
                picture_mask,
                split,
                half,
                deskew.accepted && deskew.angle_degrees.abs() > f64::EPSILON,
                effective_dewarp,
                create_mixed_layers,
            );
        let final_output = final_composition::run_with_protected_picture(
            final_composition::Input {
                gray: &rendered_gray,
                raw_gray: Some(&rendered_source_gray),
                color: rendered_color.as_ref(),
                binary: &binary,
                picture_mask,
                chroma_picture_mask: rendered_chroma_picture_mask.as_ref(),
                removed_edge_bands: removed_edge_bands.as_ref(),
                source_ownership: rendered_source_ownership,
                text_mask: text_recall.as_ref(),
                text_vicinity_mask: rendered_text_vicinity_mask.as_ref(),
                dpi: options.dpi,
                preserve_confirmed_photo_tones,
                use_soft_alpha_foreground,
                create_layers: create_mixed_layers,
                create_composite: create_mixed_composite,
            },
            Some(&protected_picture),
        );
        drop(protected_picture);
        let mixed_gray = final_output.gray;
        let mixed_color = final_output.color;
        let layers = final_output.mixed_layers;
        let layers = layers.map(|mut layers| {
            layers.source_mrc = reuse_source_mrc_foreground;
            layers
        });
        timings.mixed_composition_ms += composition_started.elapsed().as_secs_f64() * 1_000.0;
        (
            CleanupRaster::Gray(mixed_gray),
            mixed_color,
            Some(mode),
            Some(diagnostics),
            despeckle_fallback,
            layers,
        )
    };
    MixedProcessingOutput {
        image,
        color_image,
        binarization_mode,
        binarization_diagnostics,
        despeckle_fallback,
        mixed_layers,
        emitted_output_mode,
        conservation_warnings,
    }
}

struct PayloadCropInput {
    image: CleanupRaster,
    color_image: Option<RgbImage>,
    picture_mask: Option<BinaryImage>,
    tone_alpha: Option<GrayImage>,
    mixed_layers: Option<MixedLayers>,
    render_region: Option<Rect>,
    sampled_region: Option<Rect>,
}

struct PayloadCropOutput {
    image: CleanupRaster,
    color_image: Option<RgbImage>,
    picture_mask: Option<BinaryImage>,
    tone_alpha: Option<GrayImage>,
    mixed_layers: Option<MixedLayers>,
}

fn apply_payload_crop(input: PayloadCropInput) -> PayloadCropOutput {
    let PayloadCropInput {
        mut image,
        mut color_image,
        mut picture_mask,
        mut tone_alpha,
        mut mixed_layers,
        render_region,
        sampled_region,
    } = input;
    if let (Some(requested), Some(sampled)) = (render_region, sampled_region) {
        let payload_rect = Rect::new(
            requested.x - sampled.x,
            requested.y - sampled.y,
            requested.width,
            requested.height,
        );
        image = image.cropped(payload_rect);
        color_image = color_image.map(|source| crop_rgb(&source, payload_rect));
        picture_mask = picture_mask.map(|mask| crop_binary(&mask, payload_rect));
        tone_alpha = tone_alpha.map(|alpha| crop_gray(&alpha, payload_rect));
        mixed_layers = mixed_layers.map(|layers| MixedLayers {
            foreground_mask: crop_binary(&layers.foreground_mask, payload_rect),
            foreground_alpha: layers
                .foreground_alpha
                .map(|alpha| crop_gray(&alpha, payload_rect)),
            background: crop_gray(&layers.background, payload_rect),
            color_background: layers
                .color_background
                .map(|source| crop_rgb(&source, payload_rect)),
            source_mrc: layers.source_mrc,
        });
    }
    PayloadCropOutput {
        image,
        color_image,
        picture_mask,
        tone_alpha,
        mixed_layers,
    }
}

pub(crate) struct RegionSemanticOutput {
    pub(crate) image: CleanupRaster,
    pub(crate) color_image: Option<RgbImage>,
    pub(crate) picture_mask: Option<BinaryImage>,
    pub(crate) tone_preservation_alpha: Option<GrayImage>,
    pub(crate) mixed_layers: Option<MixedLayers>,
    pub(crate) effectively_blank: bool,
    pub(crate) metadata: CleanupMetadata,
}

pub(crate) fn run(input: Input<'_, '_>) -> Result<RegionSemanticOutput, super::AnalysisError> {
    run_with_content_transforms::<false>(input)
}

fn run_with_content_transforms<const FORCE_CONTENT_TRANSFORMS: bool>(
    input: Input<'_, '_>,
) -> Result<RegionSemanticOutput, super::AnalysisError> {
    let Input {
        source,
        routing_source,
        routing_paper_reference,
        normalized,
        analysis_normalized,
        analysis_scale_x,
        analysis_scale_y,
        canonical_routing_sample,
        canonical_leaf_source,
        canonical_routing_dpi,
        calibration,
        color_source,
        analysis_picture_mask,
        faint_stroke_masks,
        faint_core,
        source_picture_mask,
        halftone_zone_mask,
        spatial_tone_mask,
        chroma_picture_mask,
        tone_picture_mask,
        preserve_confirmed_photo_tones,
        use_soft_alpha_foreground,
        tone_preservation_alpha,
        text_mask,
        text_vicinity_mask,
        trusted_foreground_mask,
        acquisition_edge_mask,
        source_ownership_mask,
        options,
        resolved_output_mode,
        source_page_index,
        split,
        spread_plan,
        spread_plan_at_dpi,
        region,
        half,
        kind,
        create_mixed_layers,
        create_mixed_composite,
        render_policy,
        timings,
    } = input;
    render_policy.check_canceled()?;
    let source_faint_writing = faint_stroke_masks[0];
    let working_width = region.width.round().max(1.0) as usize;
    let working_height = region.height.round().max(1.0) as usize;
    let region_preparation = region_preparation::prepare(region_preparation::Input {
        analysis_normalized,
        analysis_scale_x,
        analysis_scale_y,
        analysis_acquisition_mask: acquisition_edge_mask,
        analysis_picture_mask,
        faint_stroke_masks,
        tone_picture_mask,
        text_mask,
        text_vicinity_mask,
        options,
        half,
        region,
        working_width,
        working_height,
    });
    render_policy.check_canceled()?;
    let region_preparation::Output {
        analysis_working,
        analysis_acquisition_working,
        analysis_picture_working,
        deskew_picture_working,
        manual_picture_crop_authority,
        faint_stroke_masks,
        text_tone_diagnostics,
        local_scale_x,
        local_scale_y,
    } = region_preparation;
    use blankness_policy::LeafKind;
    let source_effectively_blank = matches!(kind, LeafKind::Blank);
    let resolved_content = if source_effectively_blank {
        None
    } else {
        options.resolved_content_for(half, normalized.width(), normalized.height())
    };
    let TransformPreparationOutput {
        deskew,
        local_deskew_forward,
        local_deskew_inverse,
        automatic_dewarp,
        analysis: content_analysis,
        acquisition_mask: content_acquisition_mask,
        picture_mask,
        manual_picture_crop_authority,
        faint_stroke_masks,
        dewarp_model,
        effective_dewarp,
    } = prepare_region_transforms::<FORCE_CONTENT_TRANSFORMS>(TransformPreparationInput {
        measure_content: !source_effectively_blank && resolved_content.is_none(),
        analysis_working,
        color_source,
        analysis_acquisition_working,
        analysis_picture_working,
        deskew_picture_working,
        manual_picture_crop_authority,
        faint_stroke_masks,
        options,
        half,
        region,
        working_width,
        working_height,
        local_scale_x,
        local_scale_y,
        calibration,
        timings,
    })?;
    render_policy.check_canceled()?;
    let mut detected = detect_region_content(ContentDetectionInput {
        content_analysis: &content_analysis,
        content_acquisition_mask: content_acquisition_mask.as_ref(),
        source_acquisition_mask: acquisition_edge_mask,
        analysis_scale_x,
        analysis_scale_y,
        content_picture_mask: picture_mask.as_ref(),
        manual_picture_crop_authority: manual_picture_crop_authority.as_ref(),
        faint_stroke_masks: faint_stroke_masks.each_ref().map(Option::as_ref),
        normalized,
        options,
        source_effectively_blank,
        resolved_content,
        calibration,
        local_scale_x,
        local_scale_y,
        working_width,
        working_height,
        routing_source,
        region,
        local_deskew_forward,
        local_deskew_inverse,
        dewarp_model: dewarp_model.as_ref(),
        half,
        timings,
    })?;
    render_policy.check_canceled()?;
    // Preserve the measured source bounds for diagnostics. They must
    // neither crop a sparse leaf nor establish a matched content size.
    if matches!(kind, LeafKind::Sparse(_)) {
        detected.detected_content = None;
    }
    let enlarge_bilevel = render_policy.enlarge_bilevel
        && !matches!(kind, LeafKind::Sparse(_))
        && resolved_output_mode == ResolvedOutputMode::Bw
        && dewarp_model.is_none()
        && !options.ocr_polarity_only
        && !options.trusted_mrc_source_available
        && bilevel_enlargement_route(
            options.binarization,
            options.match_page_size,
            options.ocr_mode,
            options.source_has_bilevel_layer,
            options.dewarp.is_some(),
        )
        // A pale tonal leaf may fall back to its grayscale rendition, which
        // the enlargement does not serve; it keeps its own grid.
        && (source_effectively_blank || !has_pale_tonal_structure(canonical_leaf_source));
    let mut render_leaf = |enlarge_bilevel: bool| {
        render_leaf_output(LeafRenderInput {
            kind,
            detected: detected.clone(),
            source,
            routing_source,
            routing_paper_reference,
            normalized,
            canonical_routing_sample,
            canonical_leaf_source,
            canonical_routing_dpi,
            calibration,
            color_source,
            faint_core,
            faint_writing: source_faint_writing,
            source_picture_mask,
            halftone_zone_mask,
            spatial_tone_mask,
            chroma_picture_mask,
            tone_picture_mask,
            preserve_confirmed_photo_tones,
            use_soft_alpha_foreground,
            tone_preservation_alpha,
            text_mask,
            text_vicinity_mask,
            trusted_foreground_mask,
            acquisition_edge_mask,
            source_ownership_mask,
            options,
            resolved_output_mode,
            source_page_index,
            split,
            spread_plan,
            spread_plan_at_dpi,
            region,
            half,
            create_mixed_layers,
            create_mixed_composite,
            render_policy,
            text_tone_diagnostics,
            working_width,
            working_height,
            local_deskew_forward,
            local_deskew_inverse,
            dewarp_model: dewarp_model.clone(),
            deskew,
            effective_dewarp: effective_dewarp.clone(),
            automatic_dewarp: automatic_dewarp.clone(),
            enlarge_bilevel,
            timings: &mut *timings,
        })
    };
    let (output, enlarged) = render_leaf(enlarge_bilevel)?;
    // An enlarged leaf that collapses to its grayscale rendition is emitted on
    // its own grid: the enlargement only serves a one-bit contour.
    if enlarged && output.metadata.output_mode != OutputMode::Bw {
        return render_leaf(false).map(|(output, _)| output);
    }
    Ok(output)
}

struct LeafRenderInput<'a, 'p> {
    kind: blankness_policy::LeafKind,
    detected: CachedContentDetection,
    source: &'a GrayImage,
    routing_source: &'a GrayImage,
    routing_paper_reference: &'a std::sync::OnceLock<u8>,
    normalized: &'a GrayImage,
    canonical_routing_sample: &'a GrayImage,
    canonical_leaf_source: &'a GrayImage,
    canonical_routing_dpi: f64,
    calibration: PageCalibration,
    color_source: Option<&'a RgbImage>,
    faint_core: Option<&'a BinaryImage>,
    faint_writing: Option<&'a BinaryImage>,
    source_picture_mask: Option<&'a BinaryImage>,
    halftone_zone_mask: Option<&'a BinaryImage>,
    spatial_tone_mask: Option<&'a BinaryImage>,
    chroma_picture_mask: Option<&'a BinaryImage>,
    tone_picture_mask: Option<&'a BinaryImage>,
    preserve_confirmed_photo_tones: bool,
    use_soft_alpha_foreground: bool,
    tone_preservation_alpha: Option<&'a GrayImage>,
    text_mask: Option<&'a BinaryImage>,
    text_vicinity_mask: Option<&'a BinaryImage>,
    trusted_foreground_mask: Option<&'a BinaryImage>,
    acquisition_edge_mask: Option<&'a BinaryImage>,
    source_ownership_mask: Option<&'a BinaryImage>,
    options: &'a CleanupOptions,
    resolved_output_mode: ResolvedOutputMode,
    source_page_index: usize,
    split: &'a SplitResult,
    spread_plan: Option<&'a SpreadBinarizationPlan>,
    spread_plan_at_dpi: &'a (dyn Fn(f64) -> Option<SpreadBinarizationPlan> + Sync),
    region: Rect,
    half: PageHalf,
    create_mixed_layers: bool,
    create_mixed_composite: bool,
    render_policy: PageRenderPolicy<'p>,
    text_tone_diagnostics: Option<TextToneDiagnostics>,
    working_width: usize,
    working_height: usize,
    local_deskew_forward: Affine,
    local_deskew_inverse: Affine,
    dewarp_model: Option<DewarpModel>,
    deskew: DeskewResult,
    effective_dewarp: Option<DewarpOptions>,
    automatic_dewarp: Option<AutoDewarpResult>,
    enlarge_bilevel: bool,
    timings: &'a mut PageStageTimings,
}

/// The leaf's geometry, rasters and output on its admitted grid, and whether
/// that grid was enlarged.
fn render_leaf_output(
    input: LeafRenderInput<'_, '_>,
) -> Result<(RegionSemanticOutput, bool), super::AnalysisError> {
    let LeafRenderInput {
        kind,
        detected,
        source,
        routing_source,
        routing_paper_reference,
        normalized,
        canonical_routing_sample,
        canonical_leaf_source,
        canonical_routing_dpi,
        calibration,
        color_source,
        faint_core,
        faint_writing,
        source_picture_mask,
        halftone_zone_mask,
        spatial_tone_mask,
        chroma_picture_mask,
        tone_picture_mask,
        preserve_confirmed_photo_tones,
        use_soft_alpha_foreground,
        tone_preservation_alpha,
        text_mask,
        text_vicinity_mask,
        trusted_foreground_mask,
        acquisition_edge_mask,
        source_ownership_mask,
        options,
        resolved_output_mode,
        source_page_index,
        split,
        spread_plan,
        spread_plan_at_dpi,
        region,
        half,
        create_mixed_layers,
        create_mixed_composite,
        render_policy,
        text_tone_diagnostics,
        working_width,
        working_height,
        local_deskew_forward,
        local_deskew_inverse,
        dewarp_model,
        deskew,
        effective_dewarp,
        automatic_dewarp,
        enlarge_bilevel,
        timings,
    } = input;
    let RenderGeometryOutput {
        content,
        source_content_box,
        content_diagnostics,
        crop_enabled,
        output_rect,
        output_width,
        output_height,
        render_region,
        sampled_region,
        render_plan,
        rendered_width,
        rendered_height,
        enlargement,
    } = plan_render_geometry(RenderGeometryInput {
        detected,
        options,
        region,
        working_width,
        working_height,
        local_deskew_forward,
        local_deskew_inverse,
        dewarp_model: dewarp_model.clone(),
        enlarge_bilevel,
    })?;
    render_policy.check_canceled()?;
    // Every stage after geometry measures in output pixels, so an enlarged
    // leaf runs them at its own resolution: windows and the spread plan's
    // threshold radius follow the final grid. The page calibration already
    // scales its strokes by raster resolution over its own measuring one; the
    // windows tuned in pixels of the leaf's own grid span its lattice scale.
    // Reported source and requested resolutions stay the caller's.
    let base_dpi = options.dpi;
    let enlarged_options;
    let enlarged_spread_plan;
    let (options, spread_plan) = if let Some(grid) = enlargement {
        let mut at_grid = options.clone();
        at_grid.dpi = grid.render_dpi(options.dpi);
        at_grid.source_dpi = Some(options.source_dpi());
        at_grid.requested_render_dpi = Some(options.requested_render_dpi());
        enlarged_options = at_grid;
        enlarged_spread_plan = spread_plan.and_then(|_| spread_plan_at_dpi(enlarged_options.dpi));
        (&enlarged_options, enlarged_spread_plan.as_ref())
    } else {
        (options, spread_plan)
    };
    let calibration = enlargement.map_or(calibration, |grid| PageCalibration {
        config: CalibrationConfig {
            lattice_scale: crate::calibration::LatticeScale(grid.scale_x),
            ..calibration.config
        },
        ..calibration
    });

    let render_started = Instant::now();
    let RasterPlaneOutput {
        rendered_gray,
        rendered_color,
        rendered_source_gray,
        rendered_tone_alpha,
        forward_transform,
        inverse_transform,
        dewarp_mapping,
    } = prepare_render_planes(RasterPlaneInput {
        normalized: if matches!(kind, blankness_policy::LeafKind::Sparse(None))
            && resolved_output_mode == ResolvedOutputMode::Grayscale
        {
            routing_source
        } else {
            normalized
        },
        routing_source,
        routing_paper_reference,
        color_source,
        tone_preservation_alpha: tone_preservation_alpha.filter(|_| {
            resolved_output_mode != ResolvedOutputMode::Bw || render_policy.render_bw_tone_alpha
        }),
        text_tone_diagnostics,
        options,
        working_width,
        working_height,
        render_region,
        sampled_region,
        output_rect,
        render_plan: &render_plan,
        rendered_width,
        rendered_height,
        region,
        local_deskew_forward,
        local_deskew_inverse,
        dewarp_model,
        timings,
    })?;
    let rendered_source_ownership = source_ownership_mask
        .filter(|_| resolved_output_mode == ResolvedOutputMode::Mixed)
        .map(|mask| {
            render_auxiliary_mask(
                mask,
                normalized,
                &render_plan,
                rendered_width,
                rendered_height,
            )
        });
    render_policy.check_canceled()?;
    let MaskPreparationOutput {
        rendered_picture_mask,
        rendered_chroma_picture_mask,
        rendered_text_vicinity_mask,
        rendered_text_mask,
        rendered_trusted_foreground_mask,
        rendered_acquisition_edge_mask,
        rendered_manual_picture_mask,
        rendered_manual_protected_mask,
    } = prepare_region_masks(MaskPreparationInput {
        normalized,
        render_plan: &render_plan,
        rendered_width,
        rendered_height,
        source_picture_mask,
        halftone_zone_mask,
        spatial_tone_mask,
        chroma_picture_mask,
        tone_picture_mask,
        text_vicinity_mask,
        text_mask,
        trusted_foreground_mask,
        acquisition_edge_mask,
        half,
        region,
        options,
        preserve_confirmed_photo_tones,
        text_line_count: text_tone_diagnostics.map_or(0, |diagnostics| diagnostics.text_line_count),
        timings,
    });
    render_policy.check_canceled()?;
    let faint_strokes = faint_core.map(|mask| {
        let rendered = render_auxiliary_mask(
            mask,
            normalized,
            &render_plan,
            rendered_width,
            rendered_height,
        );
        if let Some(acquisition_mask) = rendered_acquisition_edge_mask.as_ref() {
            let (removed, _) = remove_acquisition_edge_bars(
                &rendered,
                acquisition_mask,
                rendered_manual_protected_mask.as_ref(),
                options.dpi,
                calibration.effective_dpi,
            );
            rendered.subtract(&removed)
        } else {
            rendered
        }
    });
    // A horizontal Ink landmark rides the same composed plan as the pixels:
    // the uncropped source point through deskew, dewarp, crop and any
    // enlargement, onto the intrinsic raster the canvas fit places.
    let ink_landmark_intrinsic_x = options
        .placement_anchor_for(half)
        .and_then(|anchor| anchor.x)
        .filter(|_| {
            options.placement_for(half) == crate::PageAlignment::Ink
                && options.render_crop.is_none()
        })
        .and_then(|anchor| {
            let (sheet_width, sheet_height) = match options.rotation {
                OrthogonalRotation::None | OrthogonalRotation::Clockwise180 => {
                    (source.width(), source.height())
                }
                OrthogonalRotation::Clockwise90 | OrthogonalRotation::Clockwise270 => {
                    (source.height(), source.width())
                }
            };
            render_plan.source_to_output(Point::new(
                anchor.source.x_normalized * sheet_width as f64,
                anchor.source.y_normalized * sheet_height as f64,
            ))
        })
        .map(|point| point.x)
        .filter(|x| x.is_finite());
    let rendered_faint_writing = (resolved_output_mode == ResolvedOutputMode::Grayscale
        && render_policy.analyze_layout)
        .then(|| {
            faint_writing.map(|mask| {
                render_auxiliary_mask(
                    mask,
                    normalized,
                    &render_plan,
                    rendered_width,
                    rendered_height,
                )
            })
        })
        .flatten()
        .filter(|mask| mask.count_black() > 0);
    let output = process_region_output(OutputProcessingInput {
        kind,
        rendered_source_ownership: rendered_source_ownership.as_ref(),
        content_present: content.content.is_some(),
        faint_strokes,
        rendered_faint_writing,
        rendered_gray,
        rendered_source_gray,
        spread_source: routing_source,
        rendered_color,
        rendered_picture_mask,
        rendered_chroma_picture_mask,
        rendered_text_vicinity_mask,
        rendered_text_mask,
        rendered_trusted_foreground_mask,
        rendered_acquisition_edge_mask,
        rendered_manual_picture_mask,
        rendered_manual_protected_mask,
        rendered_tone_alpha,
        canonical_routing_sample,
        options,
        resolved_output_mode,
        spread_plan,
        calibration,
        source_page_index,
        half,
        split,
        region,
        render_plan: &render_plan,
        source_content_box,
        crop_enabled,
        deskew,
        effective_dewarp,
        automatic_dewarp,
        content,
        content_diagnostics,
        output_rect,
        render_region,
        sampled_region,
        text_tone_diagnostics,
        forward_transform,
        inverse_transform,
        dewarp_mapping,
        output_width,
        output_height,
        source,
        render_started,
        timings,
        create_mixed_layers,
        create_mixed_composite,
        preserve_confirmed_photo_tones,
        use_soft_alpha_foreground,
        canonical_leaf_source,
        canonical_routing_dpi,
        normalized_width: normalized.width(),
        normalized_height: normalized.height(),
        base_dpi,
        analyze_layout: render_policy.analyze_layout,
    });
    render_policy.check_canceled()?;
    output.map(|mut output| {
        output.metadata.ink_landmark_intrinsic_x = ink_landmark_intrinsic_x;
        (output, enlargement.is_some())
    })
}

#[cfg(test)]
#[path = "region_rendering_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "bilevel_enlargement_tests.rs"]
mod bilevel_enlargement_tests;

#[cfg(test)]
mod auxiliary_mask_tests {
    use super::*;

    fn render_auxiliary_mask_reference(
        mask: &BinaryImage,
        normalized: &GrayImage,
        render_plan: &ComposedRenderPlan,
        rendered_width: usize,
        rendered_height: usize,
    ) -> BinaryImage {
        let (mask_scale_x, mask_scale_y) =
            auxiliary_mask_scales(mask.width(), mask.height(), normalized);
        BinaryImage::from_fn_parallel(rendered_width, rendered_height, |x, y| {
            let Some(mapped) = map_auxiliary_mask_point(
                render_plan,
                mask_scale_x,
                mask_scale_y,
                Point::new(x as f64, y as f64),
            ) else {
                return false;
            };
            let source_x = mapped.x.round() as isize;
            let source_y = mapped.y.round() as isize;
            source_x >= 0
                && source_y >= 0
                && source_x < mask.width() as isize
                && source_y < mask.height() as isize
                && mask.get(source_x as usize, source_y as usize)
        })
    }

    fn patterned_mask(
        width: usize,
        height: usize,
        x0: usize,
        y0: usize,
        x1: usize,
        y1: usize,
    ) -> BinaryImage {
        let mut mask = BinaryImage::new(width, height);
        for y in y0..y1 {
            for x in x0..x1 {
                if (x * 7 + y * 13) % 5 < 2 || x == x0 || x + 1 == x1 || y == y0 || y + 1 == y1 {
                    mask.set(x, y, true);
                }
            }
        }
        mask
    }

    #[test]
    fn render_auxiliary_mask_is_bit_identical_to_reference_across_affine_plans() {
        let normalized = GrayImage::new(240, 200, 255);
        let full_mask = patterned_mask(240, 200, 25, 31, 145, 162);
        let scaled_mask = patterned_mask(120, 100, 13, 17, 79, 83);
        let empty_mask = BinaryImage::new(120, 100);

        // 1. Identity plan
        let identity_plan = ComposedRenderPlan::new(
            Rect::new(0.0, 0.0, 240.0, 200.0),
            Affine::IDENTITY,
            Affine::IDENTITY,
            None,
            240,
            200,
            Rect::new(0.0, 0.0, 240.0, 200.0),
        );
        assert_eq!(
            render_auxiliary_mask(&full_mask, &normalized, &identity_plan, 240, 200),
            render_auxiliary_mask_reference(&full_mask, &normalized, &identity_plan, 240, 200),
        );

        // 2. Empty mask
        assert_eq!(
            render_auxiliary_mask(&empty_mask, &normalized, &identity_plan, 240, 200),
            render_auxiliary_mask_reference(&empty_mask, &normalized, &identity_plan, 240, 200),
        );

        // 3. Rotated (deskewed) + cropped leaf + scaled 150->300 mask
        let leaf = Rect::new(35.0, 12.0, 180.0, 170.0);
        let deskew_fwd = Affine::translation(-90.0, -85.0)
            .then(Affine::rotation_radians(0.047))
            .then(Affine::translation(90.0, 85.0));
        let deskew_inv = deskew_fwd.inverse().unwrap();
        let rotated_plan = ComposedRenderPlan::new(
            leaf,
            deskew_fwd,
            deskew_inv,
            None,
            180,
            170,
            Rect::new(11.0, 7.0, 157.0, 149.0),
        );
        assert_eq!(
            render_auxiliary_mask(&scaled_mask, &normalized, &rotated_plan, 157, 149),
            render_auxiliary_mask_reference(&scaled_mask, &normalized, &rotated_plan, 157, 149),
        );

        // 4. Enlarged plan (2x and 3x, plus large active bbox exercising parallel path)
        let enlarged_2x = ComposedRenderPlan::enlarged(
            leaf,
            deskew_fwd,
            deskew_inv,
            Rect::new(8.0, 5.0, 160.0, 150.0),
            (2.0, 2.0),
            Rect::new(0.0, 0.0, 320.0, 300.0),
        );
        assert_eq!(
            render_auxiliary_mask(&scaled_mask, &normalized, &enlarged_2x, 320, 300),
            render_auxiliary_mask_reference(&scaled_mask, &normalized, &enlarged_2x, 320, 300),
        );

        let enlarged_3x = ComposedRenderPlan::enlarged(
            Rect::new(0.0, 0.0, 120.0, 100.0),
            Affine::IDENTITY,
            Affine::IDENTITY,
            Rect::new(0.0, 0.0, 120.0, 100.0),
            (3.0, 3.0),
            Rect::new(0.0, 0.0, 360.0, 300.0),
        );
        assert_eq!(
            render_auxiliary_mask(&scaled_mask, &normalized, &enlarged_3x, 360, 300),
            render_auxiliary_mask_reference(&scaled_mask, &normalized, &enlarged_3x, 360, 300),
        );

        // 5. Mask with black pixels strictly outside the leaf region
        let sibling_only = patterned_mask(240, 200, 0, 0, 30, 100);
        assert_eq!(
            render_auxiliary_mask(&sibling_only, &normalized, &rotated_plan, 157, 149),
            render_auxiliary_mask_reference(&sibling_only, &normalized, &rotated_plan, 157, 149),
        );

        // 6. Unaligned integer translation + cropped leaf (exercises word-shifted blit)
        let translated_plan = ComposedRenderPlan::new(
            Rect::new(19.0, 13.0, 173.0, 151.0),
            Affine::IDENTITY,
            Affine::IDENTITY,
            None,
            173,
            151,
            Rect::new(-7.0, 5.0, 185.0, 141.0),
        );
        assert_eq!(
            render_auxiliary_mask(&full_mask, &normalized, &translated_plan, 185, 141),
            render_auxiliary_mask_reference(&full_mask, &normalized, &translated_plan, 185, 141),
        );
    }

    #[test]
    fn render_auxiliary_mask_preserve_ink_is_bit_identical_to_reference() {
        let normalized = GrayImage::new(160, 120, 255);
        let hires_mask = patterned_mask(320, 240, 23, 19, 271, 211);
        let same_res_mask = patterned_mask(160, 120, 17, 13, 139, 107);
        let reference = |mask: &BinaryImage, plan: &ComposedRenderPlan, w: usize, h: usize| {
            let (sx, sy) = auxiliary_mask_scales(mask.width(), mask.height(), &normalized);
            render_binary_mask_preserve_ink(mask, w, h, sx, sy, |point| {
                map_auxiliary_mask_point(plan, sx, sy, point)
            })
        };

        let identity = ComposedRenderPlan::new(
            Rect::new(0.0, 0.0, 160.0, 120.0),
            Affine::IDENTITY,
            Affine::IDENTITY,
            None,
            160,
            120,
            Rect::new(0.0, 0.0, 160.0, 120.0),
        );
        assert_eq!(
            render_auxiliary_mask_preserve_ink(&same_res_mask, &normalized, &identity, 160, 120),
            reference(&same_res_mask, &identity, 160, 120),
        );
        assert_eq!(
            render_auxiliary_mask_preserve_ink(&hires_mask, &normalized, &identity, 160, 120),
            reference(&hires_mask, &identity, 160, 120),
        );

        let translated = ComposedRenderPlan::new(
            Rect::new(13.0, 9.0, 131.0, 97.0),
            Affine::IDENTITY,
            Affine::IDENTITY,
            None,
            131,
            97,
            Rect::new(-5.0, 3.0, 140.0, 91.0),
        );
        assert_eq!(
            render_auxiliary_mask_preserve_ink(&hires_mask, &normalized, &translated, 140, 91),
            reference(&hires_mask, &translated, 140, 91),
        );

        let leaf = Rect::new(17.0, 11.0, 126.0, 98.0);
        let deskew_fwd = Affine::translation(-63.0, -49.0)
            .then(Affine::rotation_radians(0.052))
            .then(Affine::translation(63.0, 49.0));
        let deskew_inv = deskew_fwd.inverse().unwrap();
        let rotated = ComposedRenderPlan::new(
            leaf,
            deskew_fwd,
            deskew_inv,
            None,
            126,
            98,
            Rect::new(5.0, 4.0, 117.0, 89.0),
        );
        assert_eq!(
            render_auxiliary_mask_preserve_ink(&hires_mask, &normalized, &rotated, 117, 89),
            reference(&hires_mask, &rotated, 117, 89),
        );
        assert_eq!(
            render_auxiliary_mask_preserve_ink(&same_res_mask, &normalized, &rotated, 117, 89),
            reference(&same_res_mask, &rotated, 117, 89),
        );
    }

    #[test]
    fn render_auxiliary_gray_field_is_bit_identical_to_reference_across_affine_plans() {
        let normalized = GrayImage::new(160, 120, 240);
        let mut field = GrayImage::new(160, 120, 0);
        for y in 20..95 {
            for x in 15..135 {
                let v = if (35..75).contains(&y) && (40..105).contains(&x) {
                    255
                } else {
                    ((x * 13 + y * 29) & 0xFF) as u8
                };
                field.set(x, y, v);
            }
        }
        let reference = |plan: &ComposedRenderPlan, rw: usize, rh: usize| {
            let (sx, sy) = auxiliary_mask_scales(field.width(), field.height(), &normalized);
            render_gray_field(&field, rw, rh, |point| {
                map_auxiliary_mask_point(plan, sx, sy, point)
            })
        };
        let leaf = Rect::new(11.0, 9.0, 138.0, 102.0);
        let deskew_fwd = Affine::translation(-69.0, -51.0)
            .then(Affine::rotation_radians(0.041))
            .then(Affine::translation(69.0, 51.0));
        let deskew_inv = deskew_fwd.inverse().unwrap();
        let rotated = ComposedRenderPlan::new(
            leaf,
            deskew_fwd,
            deskew_inv,
            None,
            138,
            102,
            Rect::new(4.0, 3.0, 130.0, 95.0),
        );
        assert_eq!(
            render_auxiliary_gray_field(&field, &normalized, &rotated, 130, 95).data(),
            reference(&rotated, 130, 95).data(),
        );
        let enlarged = ComposedRenderPlan::enlarged(
            leaf,
            deskew_fwd,
            deskew_inv,
            Rect::new(4.0, 3.0, 130.0, 95.0),
            (2.0, 2.0),
            Rect::new(0.0, 0.0, 260.0, 190.0),
        );
        assert_eq!(
            render_auxiliary_gray_field(&field, &normalized, &enlarged, 260, 190).data(),
            reference(&enlarged, 260, 190).data(),
        );
    }
}

#[path = "source_gray.rs"]
pub(super) mod source_gray;
