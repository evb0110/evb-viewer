use super::*;

pub(crate) struct Input<'a, 'n> {
    pub analysis_normalized: &'n GrayImage,
    pub analysis_scale_x: f64,
    pub analysis_scale_y: f64,
    pub analysis_acquisition_mask: Option<&'a BinaryImage>,
    pub analysis_picture_mask: Option<&'a BinaryImage>,
    pub faint_stroke_masks: [Option<&'a BinaryImage>; 2],
    pub tone_picture_mask: Option<&'a BinaryImage>,
    pub text_mask: Option<&'a BinaryImage>,
    pub text_vicinity_mask: Option<&'a BinaryImage>,
    /// Filled columns of a page written from top to bottom.
    pub written_columns: Option<&'a BinaryImage>,
    pub options: &'a CleanupOptions,
    pub half: PageHalf,
    pub region: Rect,
    pub working_width: usize,
    pub working_height: usize,
}

pub(crate) struct Output<'n> {
    pub analysis_working: Cow<'n, GrayImage>,
    pub analysis_acquisition_working: Option<BinaryImage>,
    pub analysis_picture_working: Option<BinaryImage>,
    /// Picture/tonal exclusion mask available for deskew even when cropping is
    /// disabled or automatic content boxes are already complete.
    pub deskew_picture_working: Option<BinaryImage>,
    pub manual_picture_crop_authority: Option<BinaryImage>,
    pub faint_stroke_masks: [Option<BinaryImage>; 2],
    pub text_tone_diagnostics: Option<TextToneDiagnostics>,
    pub local_scale_x: f64,
    pub local_scale_y: f64,
}

pub(crate) fn prepare<'n>(input: Input<'_, 'n>) -> Output<'n> {
    let analysis_region = scale_analysis_region(
        input.region,
        input.analysis_scale_x,
        input.analysis_scale_y,
        input.analysis_normalized.width(),
        input.analysis_normalized.height(),
    );
    let analysis_working = crop_gray_cow(input.analysis_normalized, analysis_region);
    let analysis_acquisition_working = input
        .analysis_acquisition_mask
        .map(|mask| crop_binary(mask, analysis_region));
    let analysis_picture_working = input
        .analysis_picture_mask
        .map(|mask| crop_binary(mask, analysis_region));
    let tone_picture_working = input
        .tone_picture_mask
        .map(|mask| crop_binary(mask, analysis_region));
    let deskew_picture_working = match (
        analysis_picture_working.as_ref(),
        tone_picture_working.as_ref(),
    ) {
        (Some(content_pic), Some(tone_pic)) => Some(content_pic.or(tone_pic)),
        (Some(content_pic), None) => Some(content_pic.clone()),
        (None, Some(tone_pic)) => Some(tone_pic.clone()),
        (None, None) => None,
    };
    let manual_picture_crop_authority = manual_picture_crop_authority(
        input.options,
        input.analysis_normalized.width(),
        input.analysis_normalized.height(),
    )
    .map(|mask| crop_binary(&mask, analysis_region));
    let text_tone_diagnostics = if matches!(
        input.options.output_mode,
        OutputMode::Grayscale | OutputMode::Mixed
    ) {
        if let Some(diagnostics) = input
            .options
            .resolved_text_tone_diagnostics
            .for_half(input.half)
        {
            Some(diagnostics)
        } else {
            let text_working = input
                .text_mask
                .map(|mask| crop_binary(mask, analysis_region));
            let text_vicinity_working = input
                .text_vicinity_mask
                .map(|mask| crop_binary(mask, analysis_region));
            let written_columns = input
                .written_columns
                .map(|mask| crop_binary(mask, analysis_region));
            text_working
                .as_ref()
                .zip(text_vicinity_working.as_ref())
                .map(|(text_mask, text_vicinity_mask)| {
                    let empty_picture_mask;
                    let picture_mask = if let Some(mask) = tone_picture_working.as_ref() {
                        mask
                    } else {
                        empty_picture_mask =
                            BinaryImage::new(analysis_working.width(), analysis_working.height());
                        &empty_picture_mask
                    };
                    derive_text_tone_diagnostics(
                        &analysis_working,
                        text_mask,
                        text_vicinity_mask,
                        picture_mask,
                        written_columns.as_ref(),
                    )
                })
        }
    } else {
        None
    };
    Output {
        local_scale_x: analysis_working.width() as f64 / input.working_width.max(1) as f64,
        local_scale_y: analysis_working.height() as f64 / input.working_height.max(1) as f64,
        analysis_working,
        analysis_acquisition_working,
        analysis_picture_working,
        deskew_picture_working,
        manual_picture_crop_authority,
        faint_stroke_masks: input
            .faint_stroke_masks
            .map(|mask| mask.map(|mask| crop_binary(mask, analysis_region))),
        text_tone_diagnostics,
    }
}
