//! Engine preview wire format used by cross-client PDF comparisons.
use super::*;
/// How a preview's intrinsic cleaned raster maps onto its output canvas
/// (`resolvePreviewMetadataPlacement` + `toPreviewSourceCropStyle` in `placement.ts`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreviewPlacement {
    pub canvas_width: f64,
    pub canvas_height: f64,
    /// Size the intrinsic raster occupies on the canvas after matched-canvas normalization.
    pub content_width: f64,
    pub content_height: f64,
    /// Displayed rectangle of `output.image` on the canvas, in canvas pixels.
    pub drawn_width: f64,
    pub drawn_height: f64,
    pub left: f64,
    pub top: f64,
    /// Canvas-grid columns excluded from the left and right edges of the placed image at the fold.
    pub fold_clip_left: f64,
    pub fold_clip_right: f64,
}

impl PreviewPlacement {
    /// Resolves `metadata` against `image_size` (`(width, height)` in pixels).
    pub fn from_metadata(metadata: &Value, image_size: (u32, u32)) -> Self {
        let positive = |key: &str, fallback: f64| {
            metadata[key]
                .as_f64()
                .filter(|v| v.is_finite() && *v >= 1.0)
                .unwrap_or(fallback)
        };
        let nonneg = |key: &str| {
            metadata[key]
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(0.0)
        };
        let img_w = f64::from(image_size.0.max(1));
        let img_h = f64::from(image_size.1.max(1));
        let canvas_width = positive("canvasWidthPx", img_w);
        let canvas_height = positive("canvasHeightPx", img_h);
        let output_width = positive("outputWidthPx", img_w);
        let output_height = positive("outputHeightPx", img_h);
        let content_width = positive("matchedCanvasContentWidthPx", output_width);
        let content_height = positive("matchedCanvasContentHeightPx", output_height);
        let intrinsic_width = positive("intrinsicRasterWidthPx", output_width);
        let intrinsic_height = positive("intrinsicRasterHeightPx", output_height);
        let scale_x = content_width / intrinsic_width.max(1.0);
        let scale_y = content_height / intrinsic_height.max(1.0);
        let drawn_width = (output_width * scale_x).max(1.0);
        let drawn_height = (output_height * scale_y).max(1.0);
        let offset_x = metadata["placementOffsetXPx"]
            .as_f64()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let offset_y = metadata["placementOffsetYPx"]
            .as_f64()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let left = offset_x - nonneg("matchedCanvasIntrinsicOverflowLeftPx");
        let top = offset_y - nonneg("matchedCanvasIntrinsicOverflowTopPx");
        let fold_clip_left = nonneg("foldClipLeftPx");
        let fold_clip_right = nonneg("foldClipRightPx");
        Self {
            canvas_width,
            canvas_height,
            content_width,
            content_height,
            drawn_width,
            drawn_height,
            left,
            top,
            fold_clip_left,
            fold_clip_right,
        }
    }

    /// `(x, y, w, h)` of the placed raster in normalized canvas coordinates (`0..1`, `x`/`y` may
    /// be negative when intrinsic overflow extends beyond the canvas edge).
    pub fn normalized_content_rect(&self) -> (f64, f64, f64, f64) {
        let cw = self.canvas_width.max(1.0);
        let ch = self.canvas_height.max(1.0);
        (
            self.left / cw,
            self.top / ch,
            self.drawn_width / cw,
            self.drawn_height / ch,
        )
    }

    /// `(left_fraction, right_fraction)` of the placed raster width excluded by fold clipping.
    pub fn fold_clip_fractions(&self) -> (f64, f64) {
        let cw = self.content_width.max(1.0);
        let left = (self.fold_clip_left / cw).clamp(0.0, 1.0);
        let right = (self.fold_clip_right / cw).clamp(0.0, 1.0 - left);
        (left, right)
    }
}

/// One cleaned output of a previewed page: the engine's metadata and its image.
pub struct PreviewOutput {
    pub metadata: Value,
    pub image: image::RgbaImage,
}

impl PreviewOutput {
    /// How this output's intrinsic raster maps onto its output canvas.
    pub fn placement(&self) -> PreviewPlacement {
        PreviewPlacement::from_metadata(&self.metadata, self.image.dimensions())
    }

    /// Test helper: software-composes the cleaned raster onto its matched canvas for pixel
    /// comparison against written PDF output.
    pub fn composed(&self) -> image::RgbaImage {
        let placement = self.placement();
        let canvas_w = placement.canvas_width.round().max(1.0) as u32;
        let canvas_h = placement.canvas_height.round().max(1.0) as u32;
        let target_w = placement.drawn_width.round().max(1.0) as u32;
        let target_h = placement.drawn_height.round().max(1.0) as u32;
        let mut canvas =
            image::RgbaImage::from_pixel(canvas_w, canvas_h, image::Rgba([255, 255, 255, 255]));
        let resized;
        let source = if self.image.dimensions() == (target_w, target_h) {
            &self.image
        } else {
            resized = image::imageops::resize(
                &self.image,
                target_w,
                target_h,
                image::imageops::FilterType::Triangle,
            );
            &resized
        };
        let (clip_l_frac, clip_r_frac) = placement.fold_clip_fractions();
        let clip_l = (clip_l_frac * f64::from(target_w)).round() as u32;
        let clip_r = (clip_r_frac * f64::from(target_w))
            .round()
            .min(f64::from(target_w.saturating_sub(clip_l))) as u32;
        let visible_w = target_w.saturating_sub(clip_l + clip_r);
        if visible_w > 0 && target_h > 0 {
            let sub = image::GenericImageView::view(source, clip_l, 0, visible_w, target_h);
            image::imageops::overlay(
                &mut canvas,
                &*sub,
                placement.left.round() as i64 + i64::from(clip_l),
                placement.top.round() as i64,
            );
        }
        canvas
    }

    pub fn half(&self) -> Half {
        self.metadata["half"]
            .as_str()
            .and_then(Half::parse)
            .unwrap_or(Half::Full)
    }
}

/// A previewed page: the original as the engine reads it and the cleaned outputs.
pub struct Preview {
    /// The original, unturned, at the engine's analysis resolution.
    pub original: image::RgbaImage,
    pub outputs: Vec<PreviewOutput>,
    /// The detection records it used were current: its geometry is the review's, not provisional.
    pub detected: bool,
}

fn decode(bytes: &[u8]) -> Result<image::RgbaImage, engine::Error> {
    image::load_from_memory(bytes)
        .map(|image| image.into_rgba8())
        .map_err(|_| engine::Error::new("protocol", "a scan preview image does not decode"))
}

fn read_range(path: &Path, start: u64, len: u64) -> Result<Vec<u8>, engine::Error> {
    let io = |error: std::io::Error| engine::Error::new("io", error.to_string());
    let mut file = File::open(path).map_err(io)?;
    file.seek(SeekFrom::Start(start)).map_err(io)?;
    let mut data = vec![0u8; len as usize];
    file.read_exact(&mut data).map_err(io)?;
    Ok(data)
}

/// The engine job of one preview stage, as `scanSession.ts` `preview` sends it.
pub fn preview_job(options: &Options, records: Option<&Records>, page: u32, stage: &str) -> Value {
    let review = records.map_or_else(
        || json!({"layoutDetectionComplete": false}),
        |records| records.review(options),
    );
    json!({"kind": "scan-convert", "options": {
        "settings": options.engine_settings(),
        "preview": page,
        "previewStage": stage,
        "detection": records.is_some(),
        "review": review,
    }})
}

/// Parameters for a single-page preview request (`preview_raw` / `preview_cleaned`).
pub struct PreviewRequest<'a> {
    pub basis: &'a Basis,
    pub options: &'a Options,
    pub records: Option<&'a Records>,
    pub page: u32,
}

/// Renders only the raw unturned original of `page` (`previewStage = "raw"`, PR-S13).
pub fn preview_raw(
    supervisor: &Supervisor,
    owner: OwnerId,
    request: &PreviewRequest<'_>,
    stop: &Stop,
) -> Result<image::RgbaImage, Option<engine::Error>> {
    let records = request
        .records
        .filter(|records| records.fits(request.basis, request.options));
    let mut inputs = vec![request.basis.input.clone()];
    inputs.extend(records.map(|records| records.path().to_path_buf()));
    let protocol = |what: &str| {
        Some(engine::Error::new(
            "protocol",
            format!("scan preview: {what}"),
        ))
    };
    let (raw, report) = supervisor.run_short(
        Spec {
            owner,
            job: preview_job(request.options, records, request.page, "raw"),
            inputs,
            storage: crate::jobs::Storage::Scratch,
        },
        stop,
    )?;
    let raw = raw.ok_or_else(|| protocol("no original"))?;
    let length = report["preview"]["rawLength"]
        .as_u64()
        .ok_or_else(|| protocol("original length"))?;
    let original = decode(&read_range(&raw.path, 0, length).map_err(Some)?).map_err(Some)?;
    if stop.stopped() {
        return Err(None);
    }
    Ok(original)
}

fn preview_cleaned(
    supervisor: &Supervisor,
    owner: OwnerId,
    request: &PreviewRequest<'_>,
    stop: &Stop,
) -> Result<(Vec<PreviewOutput>, bool), Option<engine::Error>> {
    let records = request
        .records
        .filter(|records| records.fits(request.basis, request.options));
    let mut inputs = vec![request.basis.input.clone()];
    inputs.extend(records.map(|records| records.path().to_path_buf()));
    let protocol = |what: &str| {
        Some(engine::Error::new(
            "protocol",
            format!("scan preview: {what}"),
        ))
    };
    let (cleaned, report) = supervisor.run_short(
        Spec {
            owner,
            job: preview_job(request.options, records, request.page, "cleaned"),
            inputs,
            storage: crate::jobs::Storage::Scratch,
        },
        stop,
    )?;
    let cleaned = cleaned.ok_or_else(|| protocol("no cleaned page"))?;
    let preview = &report["preview"];
    let mut start = preview["rawLength"].as_u64().unwrap_or(0);
    let mut outputs = Vec::new();
    for output in preview["outputs"].as_array().into_iter().flatten() {
        let length = output["length"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(|| protocol("output length"))?;
        if output["metadata"]["outputMode"] == "auto" {
            return Err(protocol("unresolved output mode"));
        }
        let image =
            decode(&read_range(&cleaned.path, start, length).map_err(Some)?).map_err(Some)?;
        start += length;
        outputs.push(PreviewOutput {
            metadata: output["metadata"].clone(),
            image,
        });
    }
    if stop.stopped() {
        return Err(None);
    }
    Ok((outputs, records.is_some()))
}

/// Previews `page`: the original, then the cleaned outputs. `records` must fit `basis` and `options`.
pub fn preview(
    supervisor: &Supervisor,
    owner: OwnerId,
    basis: &Basis,
    options: &Options,
    records: Option<&Records>,
    page: u32,
    stop: &Stop,
) -> Result<Preview, Option<engine::Error>> {
    let request = PreviewRequest {
        basis,
        options,
        records,
        page,
    };
    let original = preview_raw(supervisor, owner, &request, stop)?;
    let (outputs, detected) = preview_cleaned(supervisor, owner, &request, stop)?;
    Ok(Preview {
        original,
        outputs,
        detected,
    })
}
