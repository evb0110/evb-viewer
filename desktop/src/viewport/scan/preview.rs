//! Scan cleanup preview stage: header bar, zone editor controls, matched-size banner,
//! single-stage Cleaned/Original canvas, zoom/pan, detail tiles, and loading/error states.

use super::super::Viewer;
use super::{
    Area, DetailKey, DetailTile, Key, PreviewViewMode, Rendered, Shown, ZoneKind, ZoneToolMode,
    controls::{half_key, short_mode_key},
    overlays::{
        BoxOverlay, OverlayColors, ZoneOverlay, paint_cleaned_overlays, paint_content_box,
        paint_original_overlays, paint_paper_backdrop, paint_paper_border, paint_spread_cutter,
        zone_bounds_from_drag, zone_layer_key,
    },
};
use crate::{
    jobs::{self, Stop},
    ocr::session::fill,
    scan::{
        findings, job,
        settings::{Options, OutputMode, PageOverride, PictureZoneLayer},
    },
    shell::{settings::Settings, theme::Theme},
    ui::{
        Badge, BadgeSize, BadgeTone, BadgeVariant, IconButton, ProgressBar, ProgressBarVariant,
        SegmentOption, SegmentedControl, TooltipExt as _, tokens,
    },
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, FontWeight, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, Role, ScrollDelta, ScrollEvent,
    SharedString, canvas, div, font, point, prelude::*, px, relative, rgba, size, svg,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

pub(super) const NARROW_PREVIEW_HEIGHT: f32 = 256.;
/// A preview starts once the choices rest this long, so a run of steps renders once.
pub(super) const SETTLE: Duration = Duration::from_millis(200);
/// Zoomed high-DPI detail tile debounce over the retained base preview (PR-S12).
pub(super) const DETAIL_SETTLE: Duration = Duration::from_millis(250);
/// Bounded preview cache capacities (PR-S13).
pub(super) const RAW_CACHE_LIMIT: usize = 32;
pub(super) const PREVIEW_CACHE_LIMIT: usize = 24;
/// Preview zoom bounds and step (PR-S12: 1.0 = Fit, up to 4.0 = 400%).
pub(super) const PREVIEW_ZOOM_MIN: f32 = 1.0;
pub(super) const PREVIEW_ZOOM_MAX: f32 = 4.0;
pub(super) const PREVIEW_ZOOM_STEP: f32 = 0.25;
/// Double-click zoom target when toggling out of Fit.
const PREVIEW_ZOOM_DOUBLE_CLICK: f32 = 2.0;
/// Number of recent base-preview `MatchedSizeReview` entries kept per document generation.
const MATCHED_SIZE_REVIEWS_KEPT: usize = 8;

/// Active pointer pan gesture on a zoomed preview stage.
#[derive(Clone, Copy, Debug)]
pub(super) struct PanDrag {
    pub(super) start: Point<Pixels>,
    pub(super) start_pan: (f32, f32),
}

/// Preview-private UI state owned by `preview.rs`.
#[derive(Default)]
pub(super) struct PreviewUiState {
    pub(super) pan_drag: Option<PanDrag>,
    pub(super) stage_bounds: Option<Bounds<Pixels>>,
    pub(super) cleaned_combined_bounds: Option<Bounds<Pixels>>,
    pub(super) cleaned_seam_x: Option<Pixels>,
    pub(super) cleaned_cutter_drag_start_px: Option<f32>,
    pub(super) error_details_open: bool,
    pub(super) size_review_generation: u64,
    pub(super) matched_size_reviews: Vec<(String, job::MatchedSizeReview)>,
}

impl PreviewUiState {
    pub(super) fn record_matched_size_review(
        &mut self,
        generation: u64,
        signature: String,
        review: job::MatchedSizeReview,
    ) {
        if !review.settled {
            return;
        }
        if self.size_review_generation != generation {
            self.size_review_generation = generation;
            self.matched_size_reviews.clear();
        }
        if let Some(idx) = self
            .matched_size_reviews
            .iter()
            .position(|(sig, _)| *sig == signature)
        {
            self.matched_size_reviews.remove(idx);
        }
        self.matched_size_reviews.push((signature, review));
        while self.matched_size_reviews.len() > MATCHED_SIZE_REVIEWS_KEPT {
            self.matched_size_reviews.remove(0);
        }
    }

    pub(super) fn matched_size_review(
        &self,
        generation: u64,
        signature: &str,
    ) -> Option<&job::MatchedSizeReview> {
        if self.size_review_generation != generation {
            return None;
        }
        self.matched_size_reviews
            .iter()
            .rev()
            .find(|(sig, _)| sig == signature)
            .map(|(_, review)| review)
            .filter(|review| review.settled)
    }
}

fn next_picture_layer(layer: PictureZoneLayer) -> PictureZoneLayer {
    match layer {
        PictureZoneLayer::Eraser1 => PictureZoneLayer::Painter2,
        PictureZoneLayer::Painter2 => PictureZoneLayer::Eraser3,
        PictureZoneLayer::Eraser3 => PictureZoneLayer::Eraser1,
    }
}

pub(super) fn clamp_preview_zoom(zoom: f32) -> f32 {
    if !zoom.is_finite() {
        return PREVIEW_ZOOM_MIN;
    }
    ((zoom.clamp(PREVIEW_ZOOM_MIN, PREVIEW_ZOOM_MAX)) * 100.0).round() / 100.0
}

pub(super) fn preview_pan_limit(zoom: f32) -> f32 {
    ((zoom - 1.0) / 2.0).max(0.0)
}

pub(super) fn clamp_preview_pan(zoom: f32, pan: (f32, f32)) -> (f32, f32) {
    let limit = preview_pan_limit(zoom);
    (pan.0.clamp(-limit, limit), pan.1.clamp(-limit, limit))
}

pub(super) fn zoomed_bounds(fitted: Bounds<Pixels>, zoom: f32, pan: (f32, f32)) -> Bounds<Pixels> {
    if zoom <= 1.001 {
        return fitted;
    }
    let (fw, fh) = (f32::from(fitted.size.width), f32::from(fitted.size.height));
    let (zw, zh) = (fw * zoom, fh * zoom);
    let (px_off, py_off) = clamp_preview_pan(zoom, pan);
    let ox = f32::from(fitted.origin.x) + (fw - zw) * 0.5 + px_off * fw;
    let oy = f32::from(fitted.origin.y) + (fh - zh) * 0.5 + py_off * fh;
    Bounds::new(point(px(ox), px(oy)), size(px(zw), px(zh)))
}

/// Normalized visible sub-region of a zoomed preview at `(zoom, pan)` (PR-S12).
pub(super) fn visible_detail_viewport(zoom: f32, pan: (f32, f32)) -> Area {
    let z = clamp_preview_zoom(zoom);
    if z <= 1.001 {
        return Area {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        };
    }
    let (px_off, py_off) = clamp_preview_pan(z, pan);
    let span = f64::from(1.0 / z);
    let x = (0.5 - span * 0.5 - f64::from(px_off / z)).clamp(0.0, 1.0 - span);
    let y = (0.5 - span * 0.5 - f64::from(py_off / z)).clamp(0.0, 1.0 - span);
    Area {
        x,
        y,
        w: span.min(1.0 - x),
        h: span.min(1.0 - y),
    }
}

pub(super) fn quantize_viewport(area: Area) -> (u16, u16, u16, u16) {
    let q = |v: f64| (v.clamp(0.0, 1.0) * 100.0).round() as u16;
    let x = q(area.x).min(99);
    let y = q(area.y).min(99);
    let w = q(area.w).clamp(1, 100 - x);
    let h = q(area.h).clamp(1, 100 - y);
    (x, y, w, h)
}

pub(super) fn number(value: &Value, key: &str) -> f64 {
    value[key].as_f64().unwrap_or(0.0)
}

/// Where a detail render lies on its output (`0..1`). The engine renders the
/// whole page, with no region, where it cannot crop (manual zones, mixed mode).
pub(super) fn detail_area(metadata: &Value) -> Option<Area> {
    let region = &metadata["renderRegion"];
    let out_w = metadata["outputWidthPx"].as_f64()?;
    let out_h = metadata["outputHeightPx"].as_f64()?;
    if out_w <= 0.0 || out_h <= 0.0 {
        return None;
    }
    if !region.is_object() {
        return Some(Area {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        });
    }
    Some(Area {
        x: (number(region, "xPx") / out_w).clamp(0.0, 1.0),
        y: (number(region, "yPx") / out_h).clamp(0.0, 1.0),
        w: (number(region, "widthPx") / out_w).clamp(0.0, 1.0),
        h: (number(region, "heightPx") / out_h).clamp(0.0, 1.0),
    })
}

/// The engine's description of one output, on the turned page: its source region and its box.
pub(super) fn placed(metadata: &Value, rotation: u16) -> Option<(Area, Option<Area>)> {
    let (mut w, mut h) = (
        number(metadata, "inputWidthPx"),
        number(metadata, "inputHeightPx"),
    );
    if rotation % 180 == 90 {
        std::mem::swap(&mut w, &mut h);
    }
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let region = &metadata["sourceRegion"];
    let region = Area {
        x: number(region, "xPx") / w,
        y: number(region, "yPx") / h,
        w: number(region, "widthPx") / w,
        h: number(region, "heightPx") / h,
    };
    // Relative to the region's origin, in the whole page's units (`resolveNormalizedContentBox`).
    let content = metadata["contentBox"].as_object().map(|_| {
        let content = &metadata["contentBox"];
        Area {
            x: region.x + number(content, "xPx") / w,
            y: region.y + number(content, "yPx") / h,
            w: number(content, "widthPx") / w,
            h: number(content, "heightPx") / h,
        }
    });
    Some((region, content))
}

pub(super) fn image_of(mut rgba: image::RgbaImage, rotation: u16) -> Arc<RenderImage> {
    rgba = match rotation {
        90 => image::imageops::rotate90(&rgba),
        180 => image::imageops::rotate180(&rgba),
        270 => image::imageops::rotate270(&rgba),
        _ => rgba,
    };
    super::super::rgba_to_bgra(&mut rgba);
    Arc::new(RenderImage::new([image::Frame::new(rgba)]))
}

impl Rendered {
    pub(super) fn from_parts(
        key: Key,
        original: &image::RgbaImage,
        page_metadata: &Value,
        outputs: Vec<job::PreviewOutput>,
        detected: bool,
    ) -> Self {
        let rotation = page_metadata["rotationDegrees"].as_u64().unwrap_or(0) as u16 % 360;
        let turned = if rotation % 180 == 90 {
            (original.height(), original.width())
        } else {
            (original.width(), original.height())
        };
        let outputs = outputs
            .into_iter()
            .filter_map(|output| {
                let half = output.half();
                let (region, content) = placed(&output.metadata, rotation)?;
                let mode = serde_json::from_value(output.metadata["outputMode"].clone()).ok()?;
                let placement = output.placement();
                let (cx, cy, cw, ch) = placement.normalized_content_rect();
                let canvas_content = Area {
                    x: cx,
                    y: cy,
                    w: cw,
                    h: ch,
                };
                let fold_clip = placement.fold_clip_fractions();
                Some(Shown {
                    half,
                    image: image_of(output.composed(), 0),
                    mode,
                    region,
                    content,
                    canvas_content,
                    fold_clip,
                })
            })
            .collect();
        Self {
            key,
            original: image_of(original.clone(), rotation),
            turned,
            rotation,
            outputs,
            detected,
        }
    }
}

/// `width` × `height` fitted and centred in `bounds`.
pub(super) fn fit(bounds: Bounds<Pixels>, width: f32, height: f32) -> Bounds<Pixels> {
    let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if width <= 0.0 || height <= 0.0 || bw <= 0.0 || bh <= 0.0 {
        return Bounds::new(bounds.origin, size(px(0.), px(0.)));
    }
    let scale = (bw / width).min(bh / height);
    let (w, h) = (width * scale, height * scale);
    Bounds::new(
        point(
            bounds.origin.x + px((bw - w) / 2.0),
            bounds.origin.y + px((bh - h) / 2.0),
        ),
        size(px(w), px(h)),
    )
}

/// Fits `width` × `height` inside `slot` using the single scale that fits every canvas in
/// `all_canvases` into an equal-sized slot (`resolvePreviewOutputFitSizes`), so spread halves
/// keep their true relative proportions and align vertically.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn fit_with_shared_scale(
    slot: Bounds<Pixels>,
    width: f32,
    height: f32,
    all_canvases: &[(f32, f32)],
) -> Bounds<Pixels> {
    let (bw, bh) = (f32::from(slot.size.width), f32::from(slot.size.height));
    if width <= 0.0 || height <= 0.0 || bw <= 0.0 || bh <= 0.0 {
        return Bounds::new(slot.origin, size(px(0.), px(0.)));
    }
    let scale = all_canvases
        .iter()
        .filter(|&&(cw, ch)| cw > 0.0 && ch > 0.0)
        .map(|&(cw, ch)| (bw / cw).min(bh / ch))
        .fold(f32::INFINITY, f32::min);
    let scale = if scale.is_finite() {
        scale
    } else {
        (bw / width).min(bh / height)
    };
    let (w, h) = (width * scale, height * scale);
    Bounds::new(
        point(
            slot.origin.x + px((bw - w) / 2.0),
            slot.origin.y + px((bh - h) / 2.0),
        ),
        size(px(w), px(h)),
    )
}

/// Fits 1 cleaned output or a 2-half spread touching side-by-side (`gap = 0`) inside `bounds`.
/// Returns `(combined_rect, half_rects)`.
pub(super) fn fit_cleaned_spread(
    bounds: Bounds<Pixels>,
    sizes: &[(f32, f32)],
    zoom: f32,
    pan: (f32, f32),
) -> (Bounds<Pixels>, Vec<Bounds<Pixels>>) {
    match sizes {
        [] => (Bounds::new(bounds.origin, size(px(0.), px(0.))), Vec::new()),
        &[(w0, h0)] => {
            let combined = zoomed_bounds(fit(bounds, w0, h0), zoom, pan);
            (combined, vec![combined])
        }
        _ => {
            let total_w: f32 = sizes.iter().map(|(w, _)| *w).sum();
            let total_h: f32 = sizes.iter().map(|(_, h)| *h).fold(0.0_f32, f32::max);
            let combined = zoomed_bounds(fit(bounds, total_w, total_h), zoom, pan);
            let ox = f32::from(combined.origin.x);
            let oy = f32::from(combined.origin.y);
            let cw = f32::from(combined.size.width);
            let ch = f32::from(combined.size.height);
            if total_w <= 0.0 || total_h <= 0.0 || cw <= 0.0 || ch <= 0.0 {
                return (
                    combined,
                    vec![Bounds::new(combined.origin, size(px(0.), px(0.))); sizes.len()],
                );
            }
            let mut rects = Vec::with_capacity(sizes.len());
            let mut cur_x = ox;
            let right_edge = ox + cw;
            for (i, &(wi, hi)) in sizes.iter().enumerate() {
                let half_w = if i + 1 == sizes.len() {
                    (right_edge - cur_x).max(0.0)
                } else {
                    cw * (wi / total_w)
                };
                let half_h = ch * (hi / total_h);
                let half_y = oy + (ch - half_h) * 0.5;
                rects.push(Bounds::new(
                    point(px(cur_x), px(half_y)),
                    size(px(half_w), px(half_h)),
                ));
                cur_x += half_w;
            }
            (combined, rects)
        }
    }
}

/// Computes the screen bounds and canvas+fold clip mask for a high-DPI detail tile over `fitted`.
pub(super) fn detail_tile_geometry(
    fitted: Bounds<Pixels>,
    canvas_content: Area,
    fold_clip: (f64, f64),
    region: Area,
) -> (Bounds<Pixels>, Bounds<Pixels>) {
    let (ox, oy) = (f32::from(fitted.origin.x), f32::from(fitted.origin.y));
    let (fw, fh) = (f32::from(fitted.size.width), f32::from(fitted.size.height));
    let cx0 = ox + canvas_content.x as f32 * fw;
    let cy0 = oy + canvas_content.y as f32 * fh;
    let cw = canvas_content.w as f32 * fw;
    let ch = canvas_content.h as f32 * fh;
    let tile_bounds = Bounds::new(
        point(
            px(cx0 + region.x as f32 * cw),
            px(cy0 + region.y as f32 * ch),
        ),
        size(px(region.w as f32 * cw), px(region.h as f32 * ch)),
    );
    let clip_l = cx0 + fold_clip.0 as f32 * cw;
    let clip_r = cx0 + (1.0 - fold_clip.1 as f32) * cw;
    let fold_bounds = Bounds::new(
        point(px(clip_l), fitted.origin.y),
        size(px((clip_r - clip_l).max(0.0)), fitted.size.height),
    );
    let clip_bounds = fitted.intersect(&fold_bounds);
    (tile_bounds, clip_bounds)
}

impl Viewer {
    /// The shown preview when it is of the page and turn the workspace shows.
    pub(super) fn scan_current_preview(&self) -> Option<&Rendered> {
        self.scan
            .shown
            .as_deref()
            .filter(|shown| shown.key.page == self.scan.page)
    }

    pub(super) fn scan_set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let next = clamp_preview_zoom(zoom);
        let next_pan = if next <= PREVIEW_ZOOM_MIN + 0.001 {
            (0.0, 0.0)
        } else {
            clamp_preview_pan(next, self.scan.pan)
        };
        if (next - self.scan.zoom).abs() < 0.001 && next_pan == self.scan.pan {
            return;
        }
        self.scan.zoom = next;
        self.scan.pan = next_pan;
        if next <= PREVIEW_ZOOM_MIN + 0.001 {
            self.scan.preview_ui.pan_drag = None;
            self.scan.clear_detail();
        }
        self.record(json!({"event": "scan-zoom", "zoom": next}));
        cx.notify();
    }

    fn scan_toggle_zoom(&mut self, cx: &mut Context<Self>) {
        if self.scan.zoom <= PREVIEW_ZOOM_MIN + 0.001 {
            self.scan_set_zoom(PREVIEW_ZOOM_DOUBLE_CLICK, cx);
        } else {
            self.scan_set_zoom(PREVIEW_ZOOM_MIN, cx);
        }
    }

    fn scan_start_pan(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if self.scan.zoom <= PREVIEW_ZOOM_MIN + 0.001 {
            return;
        }
        self.scan.preview_ui.pan_drag = Some(PanDrag {
            start: pos,
            start_pan: self.scan.pan,
        });
        cx.notify();
    }

    fn scan_move_pan(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.scan.preview_ui.pan_drag else {
            return false;
        };
        let (stage_w, stage_h) = self
            .scan
            .preview_ui
            .stage_bounds
            .map(|b| {
                (
                    f32::from(b.size.width).max(1.0),
                    f32::from(b.size.height).max(1.0),
                )
            })
            .unwrap_or((600.0, 600.0));
        let dx = f32::from(pos.x - drag.start.x) / stage_w;
        let dy = f32::from(pos.y - drag.start.y) / stage_h;
        let next_pan = clamp_preview_pan(
            self.scan.zoom,
            (drag.start_pan.0 + dx, drag.start_pan.1 + dy),
        );
        if next_pan != self.scan.pan {
            self.scan.pan = next_pan;
            cx.notify();
        }
        true
    }

    fn scan_finish_pan(&mut self, cx: &mut Context<Self>) {
        if self.scan.preview_ui.pan_drag.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn scan_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let delta = match event.delta {
            ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
            ScrollDelta::Lines(l) => (l.x * 24.0, l.y * 24.0),
        };
        if event.modifiers.control || event.modifiers.platform {
            if delta.1.abs() > 0.01 {
                let dir = if delta.1 > 0.0 { 1.0 } else { -1.0 };
                self.scan_set_zoom(self.scan.zoom + dir * PREVIEW_ZOOM_STEP, cx);
            }
            return;
        }
        if self.scan.zoom <= PREVIEW_ZOOM_MIN + 0.001 {
            return;
        }
        let scale = 1.0 / 320.0;
        let next_pan = clamp_preview_pan(
            self.scan.zoom,
            (
                self.scan.pan.0 + delta.0 * scale,
                self.scan.pan.1 + delta.1 * scale,
            ),
        );
        if next_pan != self.scan.pan {
            self.scan.pan = next_pan;
            cx.notify();
        }
    }

    /// Asks for the preview the workspace needs now: reuses cached previews and raw originals
    /// (PR-S13), retires any pending preview when returning to a shown/cached one (§7 B6), and
    /// schedules zoomed high-DPI detail tiles over the retained base (PR-S12).
    pub(super) fn scan_refresh_preview(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (key, records, generation) = {
            let document = shared.read(cx);
            let records = document.scan.current(document.generation).cloned();
            self.scan.measured = records
                .as_ref()
                .and_then(|records| records.page(self.scan.page))
                .map(|record| (record.rotation, record.content.clone()));
            (
                Key {
                    page: self.scan.page,
                    settings: document.scan.options.engine_settings().to_string(),
                    records: records.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize),
                    generation: document.generation,
                },
                records,
                document.generation,
            )
        };
        self.scan.raw_cache.retain(|(gen_, _)| *gen_ == generation);
        self.scan
            .preview_cache
            .retain(|k| k.generation == generation);

        if self.scan.satisfy_or_keep_preview(&key) {
            self.scan_refresh_detail(cx);
            return;
        }
        self.scan.retire_pending();
        let stop = Stop::default();
        self.scan.pending = Some((key.clone(), stop.clone()));
        let options = shared.read(cx).scan.options.clone();
        let review_sig = job::matched_size_signature(&options);
        let owner = shared.read(cx).key;
        let cached_raw = self.scan.raw_cache.get(&(generation, key.page));
        let reused_raw = cached_raw.is_some();
        self.scan._preview = Some(cx.spawn(async move |viewer, cx| {
            cx.background_executor().timer(SETTLE).await;
            if stop.stopped() {
                return;
            }
            let Some((basis, lease)) = shared.update(cx, |document, _| document.scan_basis())
            else {
                return;
            };
            let page = key.page;
            let run = stop.clone();
            let rendered = cx
                .background_executor()
                .spawn(async move {
                    let supervisor = jobs::app().map_err(|error| {
                        Some(crate::engine::Error::new("start", error.to_string()))
                    })?;
                    let request = job::PreviewRequest {
                        basis: &basis,
                        options: &options,
                        records: records.as_deref(),
                        page,
                        detail: None,
                    };
                    let raw = match cached_raw {
                        Some(raw) => raw,
                        None => Arc::new(job::preview_raw(&supervisor, owner, &request, &run)?),
                    };
                    let cleaned = job::preview_cleaned(&supervisor, owner, &request, &run)?;
                    drop(lease);
                    Ok::<_, Option<crate::engine::Error>>((raw, cleaned))
                })
                .await;
            let _ = viewer.update(cx, |viewer, cx| {
                // Only the preview asked for last may land.
                if viewer.scan.pending.as_ref().map(|(k, _)| k) != Some(&key) {
                    return;
                }
                match rendered {
                    Ok((raw, cleaned)) => {
                        viewer
                            .scan
                            .raw_cache
                            .insert((generation, page), raw.clone());
                        if let Some(size_review) = cleaned.matched_size_review {
                            viewer.scan.preview_ui.record_matched_size_review(
                                generation,
                                review_sig,
                                size_review,
                            );
                        }
                        let outputs: Vec<Value> = cleaned
                            .outputs
                            .iter()
                            .map(|o| {
                                json!({"half": o.half().id(), "mode": o.metadata["outputMode"],
                                "binarization": o.metadata["binarizationMode"],
                                "size": [o.image.width(), o.image.height()]})
                            })
                            .collect();
                        viewer.record(json!({"event": "scan-preview", "page": page,
                            "outputs": outputs, "detected": cleaned.detected,
                            "reusedRaw": reused_raw}));
                        let built = Arc::new(Rendered::from_parts(
                            key.clone(),
                            raw.as_ref(),
                            &cleaned.page_metadata,
                            cleaned.outputs,
                            cleaned.detected,
                        ));
                        viewer.scan.settle_preview_result(&key, Ok(built));
                    }
                    Err(None) => {
                        viewer.scan.settle_preview_result(&key, Err(None));
                    }
                    Err(Some(error)) => {
                        viewer.record(json!({"event": "scan-preview-failed", "page": page,
                            "code": error.code}));
                        viewer
                            .scan
                            .settle_preview_result(&key, Err(Some(error.code)));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Requests sharper zoomed detail tiles over the retained base preview when zoomed in (PR-S12).
    pub(super) fn scan_refresh_detail(&mut self, cx: &mut Context<Self>) {
        if self.scan.zoom <= PREVIEW_ZOOM_MIN + 0.05 {
            if self.scan.detail_pending.is_some() || self.scan.detail_shown.is_some() {
                self.scan.clear_detail();
            }
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let options = shared.read(cx).scan.options.clone();
        if options.preserve_original_quality {
            self.scan.clear_detail();
            return;
        }
        let Some(shown) = self.scan_current_preview() else {
            self.scan.clear_detail();
            return;
        };
        if shown.outputs.is_empty() {
            return;
        }
        let viewport = visible_detail_viewport(self.scan.zoom, self.scan.pan);
        let detail_key = DetailKey {
            base: shown.key.clone(),
            viewport_pct: quantize_viewport(viewport),
        };
        if self
            .scan
            .detail_shown
            .as_ref()
            .is_some_and(|(k, _)| *k == detail_key)
        {
            self.scan.retire_detail();
            return;
        }
        if self
            .scan
            .detail_pending
            .as_ref()
            .is_some_and(|(k, _)| *k == detail_key)
            || self.scan.detail_failed.as_ref() == Some(&detail_key)
        {
            return;
        }
        let mut viewports = serde_json::Map::new();
        for output in &shown.outputs {
            viewports.insert(
                output.half.id().to_owned(),
                json!({
                    "xNormalized": viewport.x,
                    "yNormalized": viewport.y,
                    "widthNormalized": viewport.w,
                    "heightNormalized": viewport.h,
                    "rotationDegrees": shown.rotation,
                }),
            );
        }
        let detail_req = json!({"viewports": viewports});
        let records = {
            let doc = shared.read(cx);
            doc.scan.current(doc.generation).cloned()
        };
        let owner = shared.read(cx).key;
        let page = shown.key.page;
        self.scan.retire_detail();
        let stop = Stop::default();
        self.scan.detail_pending = Some((detail_key.clone(), stop.clone()));
        self.scan._detail = Some(cx.spawn(async move |viewer, cx| {
            cx.background_executor().timer(DETAIL_SETTLE).await;
            if stop.stopped() {
                return;
            }
            let Some((basis, lease)) = shared.update(cx, |document, _| document.scan_basis())
            else {
                return;
            };
            let run = stop.clone();
            let rendered = cx
                .background_executor()
                .spawn(async move {
                    let supervisor = jobs::app().map_err(|error| {
                        Some(crate::engine::Error::new("start", error.to_string()))
                    })?;
                    let request = job::PreviewRequest {
                        basis: &basis,
                        options: &options,
                        records: records.as_deref(),
                        page,
                        detail: Some(&detail_req),
                    };
                    let cleaned = job::preview_cleaned(&supervisor, owner, &request, &run);
                    drop(lease);
                    cleaned
                })
                .await;
            let _ = viewer.update(cx, |viewer, cx| {
                if viewer.scan.detail_pending.as_ref().map(|(k, _)| k) != Some(&detail_key) {
                    return;
                }
                viewer.scan.detail_pending = None;
                match rendered {
                    Ok(cleaned) => {
                        let tiles: Vec<DetailTile> = cleaned
                            .outputs
                            .into_iter()
                            .filter_map(|output| {
                                let area = detail_area(&output.metadata)?;
                                Some(DetailTile {
                                    half: output.half(),
                                    region: area,
                                    image: image_of(output.image, 0),
                                })
                            })
                            .collect();
                        if tiles.is_empty() {
                            // Settled: the same view does not ask again.
                            viewer.scan.detail_failed = Some(detail_key);
                        } else {
                            viewer.record(json!({"event": "scan-detail-tile", "page": page, "tiles": tiles.len()}));
                            viewer.scan.detail_shown = Some((detail_key, tiles));
                            viewer.scan.detail_failed = None;
                        }
                    }
                    Err(None) => {}
                    Err(Some(_)) => {
                        viewer.scan.detail_failed = Some(detail_key);
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(in crate::viewport) fn scan_preview_pending(&self) -> bool {
        self.scan.pending.is_some()
    }

    fn scan_preview_header(
        &self,
        theme: &Theme,
        options: &Options,
        running: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let dark = active.dark;
        let scale = active.scale();
        let strings = active.strings.clone();
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
        let field_border: Hsla = rgba(palette.field_border).into();
        let entity = cx.entity();
        let page = self.scan.page;
        let total = self.scan_page_count();
        let control_h = (tokens::CONTROL_HEIGHT_SM * scale).round();
        let inner_h = (control_h - 2.0).max(20.0);
        let icon_sm = (tokens::CONTROL_ICON_SM * scale).round();
        let zoomed = self.scan.zoom > PREVIEW_ZOOM_MIN + 0.001;
        let can_zoom_out = zoomed;
        let can_zoom_in = self.scan.zoom < PREVIEW_ZOOM_MAX - 0.001;
        let zoom_label = if !zoomed {
            strings.text("scanCleanup.preview.zoomFit").to_owned()
        } else {
            fill(
                strings.text("scanCleanup.preview.zoomValue"),
                &[("zoom", (self.scan.zoom * 100.0).round().to_string())],
            )
        };
        let toggle_zoom_label = fill(
            strings.text("scanCleanup.preview.toggleZoom"),
            &[("zoom", zoom_label.clone())],
        );
        let page_readout = fill(
            strings.text("scanCleanup.preview.page"),
            &[("page", page.to_string()), ("total", total.to_string())],
        );
        let effective_view_mode = if self.scan.compare_original_held {
            PreviewViewMode::Original
        } else {
            self.scan.preview_view_mode
        };
        let theme_copy = *theme;

        let mut left_cluster = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(tokens::SPACE_SM * scale));
        if self.scan.narrow {
            let prev_entity = entity.clone();
            left_cluster = left_cluster.child(
                IconButton::new(
                    "scan-preview-prev-page",
                    "ph:caret-left",
                    strings.text("pageDropdown.previousPage").to_owned(),
                )
                .size(px(control_h))
                .icon_size(px(icon_sm))
                .disabled(page <= 1 || running)
                .on_click(move |_, _, cx| {
                    prev_entity.update(cx, |viewer, cx| {
                        viewer.scan_page_to(viewer.scan.page.saturating_sub(1), cx);
                    });
                }),
            );
        }
        left_cluster = left_cluster.child(
            div()
                .id("scan-preview-page-label")
                .font(font(tokens::FONT_MONO[0]))
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted)
                .whitespace_nowrap()
                .child(page_readout),
        );
        if self.scan.narrow {
            let next_entity = entity.clone();
            left_cluster = left_cluster.child(
                IconButton::new(
                    "scan-preview-next-page",
                    "ph:caret-right",
                    strings.text("pageDropdown.nextPage").to_owned(),
                )
                .size(px(control_h))
                .icon_size(px(icon_sm))
                .disabled(page >= total || running)
                .on_click(move |_, _, cx| {
                    next_entity.update(cx, |viewer, cx| {
                        viewer.scan_page_to(viewer.scan.page.saturating_add(1), cx);
                    });
                }),
            );
        }

        let zone_entity = entity.clone();
        let zone_toggle = IconButton::new(
            "scan-preview-zone-toggle",
            "ph:bounding-box",
            strings.text("scanCleanup.zones.toggle").to_owned(),
        )
        .tooltip_text(strings.text("scanCleanup.zones.toggleHint").to_owned())
        .pressed(self.scan.zone_editing)
        .size(px(control_h))
        .icon_size(px(icon_sm))
        .disabled(options.preserve_original_quality || running)
        .on_click(move |_, _, cx| {
            zone_entity.update(cx, |viewer, cx| {
                viewer.scan.zone_editing = !viewer.scan.zone_editing;
                if viewer.scan.zone_editing {
                    if viewer.scan.zone_mode == ZoneToolMode::Off {
                        viewer.scan.zone_mode = ZoneToolMode::Picture;
                    }
                    viewer.scan.preview_view_mode = PreviewViewMode::Original;
                } else {
                    viewer.scan.zone_mode = ZoneToolMode::Off;
                    viewer.scan.selected_zone = None;
                    viewer.scan.zone_drag = None;
                }
                cx.notify();
            });
        });

        let zoom_out_entity = entity.clone();
        let zoom_in_entity = entity.clone();
        let zoom_cluster = div()
            .id("scan-preview-zoom-group")
            .role(Role::Group)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.preview.zoomControls").to_owned(),
            ))
            .flex()
            .flex_none()
            .items_center()
            .h(px(control_h))
            .border_1()
            .border_color(field_border)
            .rounded(px(tokens::CONTROL_RADIUS))
            .bg(theme.chrome)
            .child(
                div()
                    .debug_selector(|| "scan-zoomout".into())
                    .flex_none()
                    .child(
                        IconButton::new(
                            "scan-preview-zoomout",
                            "ph:minus",
                            strings.text("scanCleanup.preview.zoomOut").to_owned(),
                        )
                        .size(px(inner_h))
                        .icon_size(px(icon_sm))
                        .round_sides(true, false)
                        .disabled(!can_zoom_out || running)
                        .on_click(move |_, _, cx| {
                            zoom_out_entity.update(cx, |viewer, cx| {
                                viewer.scan_set_zoom(viewer.scan.zoom - PREVIEW_ZOOM_STEP, cx);
                            });
                        }),
                    ),
            )
            .child(
                div()
                    .id("scan-preview-zoomreset")
                    .debug_selector(|| "scan-zoomreset".into())
                    .role(Role::Button)
                    .aria_label(SharedString::from(toggle_zoom_label.clone()))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .min_w(px(54.0 * scale))
                    .h(px(inner_h))
                    .px(px(tokens::SPACE_LG * scale))
                    .border_l_1()
                    .border_r_1()
                    .border_color(theme.border)
                    .font(font(tokens::FONT_MONO[0]))
                    .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                    .text_color(if running { theme.muted } else { theme.text })
                    .whitespace_nowrap()
                    .app_tooltip(toggle_zoom_label, "")
                    .when(!running, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(theme_copy.hover))
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default();
                            })
                            .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                viewer.scan_toggle_zoom(cx);
                            }))
                    })
                    .when(running, |el| el.opacity(tokens::OPACITY_DISABLED))
                    .child(zoom_label),
            )
            .child(
                div()
                    .debug_selector(|| "scan-zoomin".into())
                    .flex_none()
                    .child(
                        IconButton::new(
                            "scan-preview-zoomin",
                            "ph:plus",
                            strings.text("scanCleanup.preview.zoomIn").to_owned(),
                        )
                        .size(px(inner_h))
                        .icon_size(px(icon_sm))
                        .round_sides(false, true)
                        .disabled(!can_zoom_in || running)
                        .on_click(move |_, _, cx| {
                            zoom_in_entity.update(cx, |viewer, cx| {
                                viewer.scan_set_zoom(viewer.scan.zoom + PREVIEW_ZOOM_STEP, cx);
                            });
                        }),
                    ),
            );

        let mut right_cluster = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(tokens::SPACE_3XL * scale))
            .child(zone_toggle)
            .child(zoom_cluster);

        if !options.preserve_original_quality {
            if self.scan.compare_original_held {
                right_cluster = right_cluster.child(
                    Badge::new(strings.text("scanCleanup.preview.original").to_owned())
                        .tone(BadgeTone::Primary)
                        .variant(BadgeVariant::Soft)
                        .size(BadgeSize::Sm),
                );
            }
            let mode_entity = entity.clone();
            right_cluster = right_cluster.child(
                div()
                    .id("scan-preview-comparison")
                    .flex_none()
                    .app_tooltip(
                        strings
                            .text("scanCleanup.preview.comparisonHint")
                            .to_owned(),
                        "",
                    )
                    .child(
                        SegmentedControl::new(
                            "scan-preview-view-mode",
                            strings.text("scanCleanup.preview.comparison").to_owned(),
                            vec![
                                SegmentOption::new(
                                    PreviewViewMode::Original,
                                    strings.text("scanCleanup.preview.original").to_owned(),
                                ),
                                SegmentOption::new(
                                    PreviewViewMode::Cleaned,
                                    strings.text("scanCleanup.preview.cleaned").to_owned(),
                                ),
                            ],
                            effective_view_mode,
                        )
                        .disabled(running)
                        .on_change(move |mode, _, cx| {
                            mode_entity.update(cx, |viewer, cx| {
                                viewer.scan.preview_view_mode = mode;
                                cx.notify();
                            });
                        }),
                    ),
            );
        }

        div()
            .id("scan-preview-header")
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .justify_between()
            .min_h(px((40.0 * scale).round()))
            .gap(px(tokens::SPACE_SM * scale))
            .px(px(tokens::SPACE_9XL * scale))
            .py(px(tokens::SPACE_SM * scale))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .child(left_cluster)
            .child(right_cluster)
            .into_any_element()
    }

    fn scan_zone_editor_bar(
        &self,
        theme: &Theme,
        options: &Options,
        own: &PageOverride,
        running: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let dark = active.dark;
        let scale = active.scale();
        let strings = active.strings.clone();
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
        let field_border: Hsla = rgba(palette.field_border).into();
        let entity = cx.entity();
        let theme_copy = *theme;
        let control_h = (tokens::CONTROL_HEIGHT_SM * scale).round();
        let icon_sm = (tokens::CONTROL_ICON_SM * scale).round();

        let active_tool = match self.scan.zone_mode {
            ZoneToolMode::Fill => ZoneToolMode::Fill,
            ZoneToolMode::Picture | ZoneToolMode::Off => ZoneToolMode::Picture,
        };
        let selected_picture_layer = match self.scan.selected_zone {
            Some((ZoneKind::Picture, idx)) => own.manual_zones.picture.get(idx).map(|z| z.layer),
            _ => None,
        };
        let show_layer_picker =
            active_tool == ZoneToolMode::Picture || selected_picture_layer.is_some();
        let active_layer = selected_picture_layer.unwrap_or(self.scan.zone_layer);
        let zone_count = own.manual_zones.picture.len() + own.manual_zones.fill.len();
        let effective_output = own.output_mode_override.unwrap_or(options.output_mode);
        let needs_mixed_note = !matches!(effective_output, OutputMode::Mixed | OutputMode::Auto);

        let kind_entity = entity.clone();
        let kind_control = div().flex_none().child(
            SegmentedControl::new(
                "scan-zone-kind",
                strings.text("scanCleanup.zones.kindLabel").to_owned(),
                vec![
                    SegmentOption::new(
                        ZoneToolMode::Picture,
                        strings.text("scanCleanup.zones.picture").to_owned(),
                    ),
                    SegmentOption::new(
                        ZoneToolMode::Fill,
                        strings.text("scanCleanup.zones.fill").to_owned(),
                    ),
                ],
                active_tool,
            )
            .disabled(running)
            .on_change(move |mode, _, cx| {
                kind_entity.update(cx, |viewer, cx| {
                    viewer.scan.zone_mode = mode;
                    viewer.scan.preview_view_mode = PreviewViewMode::Original;
                    cx.notify();
                });
            }),
        );

        let mut bar = div()
            .id("scan-zone-controls")
            .role(Role::Group)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.zones.controlsLabel").to_owned(),
            ))
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(tokens::SPACE_3XL * scale))
            .px(px(tokens::SPACE_9XL * scale))
            .py(px(tokens::SPACE_SM * scale))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .child(kind_control);

        if show_layer_picker {
            let layer_label = strings
                .text("scanCleanup.zones.advanced.layerLabel")
                .to_owned();
            let layer_value = strings.text(zone_layer_key(active_layer)).to_owned();
            bar = bar.child(
                div()
                    .id("scan-zone-layer")
                    .role(Role::Button)
                    .aria_label(SharedString::from(format!("{layer_label}: {layer_value}")))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(tokens::SPACE_SM * scale))
                    .h(px(control_h))
                    .px(px(tokens::SPACE_3XL * scale))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .border_1()
                    .border_color(field_border)
                    .bg(theme.chrome)
                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                    .text_color(theme.text)
                    .app_tooltip(layer_label, "")
                    .when(!running, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(theme_copy.hover))
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default();
                            })
                            .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                                let next = next_picture_layer(active_layer);
                                viewer.scan.zone_layer = next;
                                if let Some((ZoneKind::Picture, idx)) = viewer.scan.selected_zone {
                                    let current_page = viewer.scan.page;
                                    viewer.scan_edit(
                                        |o| {
                                            o.edit_page(current_page, |p| {
                                                if let Some(zone) =
                                                    p.manual_zones.picture.get_mut(idx)
                                                {
                                                    zone.layer = next;
                                                }
                                            })
                                        },
                                        cx,
                                    );
                                }
                                cx.notify();
                            }))
                    })
                    .when(running, |el| el.opacity(tokens::OPACITY_DISABLED))
                    .child(div().whitespace_nowrap().child(layer_value))
                    .child(
                        svg()
                            .path("ph:caret-down")
                            .size(px(tokens::CONTROL_ICON_XS * scale))
                            .flex_none()
                            .text_color(theme.muted),
                    ),
            );
        }

        let mut message = div()
            .flex()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap(px(tokens::SPACE_SM * scale))
            .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
            .text_color(theme.muted);
        if needs_mixed_note {
            message = message
                .child(strings.text("scanCleanup.zones.mixedNote").to_owned())
                .child(
                    div()
                        .id("scan-zone-use-mixed")
                        .role(Role::Button)
                        .aria_label(SharedString::from(
                            strings.text("scanCleanup.zones.useMixedOutput").to_owned(),
                        ))
                        .px(px(tokens::SPACE_SM * scale))
                        .py(px(tokens::SPACE_3XS * scale))
                        .rounded(px(tokens::RADIUS_XS))
                        .text_color(theme.primary)
                        .font_weight(FontWeight::MEDIUM)
                        .when(!running, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(theme_copy.hover))
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default();
                                })
                                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                    let current_page = viewer.scan.page;
                                    viewer.scan_edit(
                                        |o| {
                                            o.edit_page(current_page, |p| {
                                                p.output_mode_override = Some(OutputMode::Mixed);
                                            })
                                        },
                                        cx,
                                    );
                                }))
                        })
                        .child(strings.text("scanCleanup.zones.useMixedOutput").to_owned()),
                );
        } else if zone_count == 0 {
            message = message.child(strings.text("scanCleanup.zones.emptyHint").to_owned());
        } else {
            message = message.child(
                Badge::new(zone_count.to_string())
                    .tone(BadgeTone::Neutral)
                    .variant(BadgeVariant::Subtle)
                    .size(BadgeSize::Xs),
            );
        }
        bar = bar.child(message);

        if self.scan.selected_zone.is_some() {
            let del_entity = entity.clone();
            bar = bar.child(
                IconButton::new(
                    "scan-zone-delete",
                    "ph:trash",
                    strings.text("scanCleanup.zones.delete").to_owned(),
                )
                .size(px(control_h))
                .icon_size(px(icon_sm))
                .icon_color(theme.error)
                .disabled(running)
                .on_click(move |_, _, cx| {
                    del_entity.update(cx, |viewer, cx| {
                        if let Some(sel) = viewer.scan.selected_zone.take() {
                            let current_page = viewer.scan.page;
                            viewer.scan_edit(
                                |o| {
                                    o.edit_page(current_page, |p| match sel {
                                        (ZoneKind::Picture, idx)
                                            if idx < p.manual_zones.picture.len() =>
                                        {
                                            p.manual_zones.picture.remove(idx);
                                        }
                                        (ZoneKind::Fill, idx)
                                            if idx < p.manual_zones.fill.len() =>
                                        {
                                            p.manual_zones.fill.remove(idx);
                                        }
                                        _ => {}
                                    })
                                },
                                cx,
                            );
                        }
                    });
                }),
            );
        }

        let close_entity = entity.clone();
        bar = bar.child(
            IconButton::new(
                "scan-zone-close",
                "ph:x",
                strings.text("common.close").to_owned(),
            )
            .size(px(control_h))
            .icon_size(px(icon_sm))
            .on_click(move |_, _, cx| {
                close_entity.update(cx, |viewer, cx| {
                    viewer.scan.zone_editing = false;
                    viewer.scan.zone_mode = ZoneToolMode::Off;
                    viewer.scan.selected_zone = None;
                    viewer.scan.zone_drag = None;
                    cx.notify();
                });
            }),
        );

        bar.into_any_element()
    }

    fn scan_size_review_banner(
        &self,
        theme: &Theme,
        options: &Options,
        running: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !options.match_page_size {
            return None;
        }
        let shared = self.shared()?;
        let (generation, records, acknowledged) = {
            let doc = shared.read(cx);
            (
                doc.generation,
                doc.scan.current(doc.generation).cloned(),
                doc.scan.acknowledged_size_pages.clone(),
            )
        };
        let sig = job::matched_size_signature(options);
        // Prefer the fresh base-preview review for the current matched-size signature;
        // fall back to detection's review only while its matched-size signature still matches.
        let review = self
            .scan
            .preview_ui
            .matched_size_review(generation, &sig)
            .or_else(|| {
                records
                    .as_deref()
                    .and_then(|r| r.matched_size_review_for(options))
            })?;
        let jump = findings::resolve_size_review_jump(review, options, &acknowledged)?;
        let active = &cx.global::<Settings>().active;
        let dark = active.dark;
        let scale = active.scale();
        let strings = &active.strings;
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
        let amber: Hsla = rgba(palette.warning).into();
        let field_border: Hsla = rgba(palette.field_border).into();
        let (message, action_label) = findings::size_review_jump_text(&jump, strings);
        let show_jump_button = jump.page != self.scan.page || jump.count > 1;
        let target_page = jump.page;
        let theme_copy = *theme;

        let mut banner = div()
            .id("scan-size-review-banner")
            .role(Role::Status)
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_x(px(tokens::SPACE_5XL * scale))
            .gap_y(px(tokens::SPACE_SM * scale))
            .px(px(tokens::SPACE_9XL * scale))
            .py(px(tokens::SPACE_SM * scale))
            .border_b_1()
            .border_color(theme.border)
            .bg(amber.opacity(if dark { 0.14 } else { 0.10 }))
            .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
            .text_color(theme.text)
            .child(
                svg()
                    .path("ph:warning")
                    .size(px(tokens::ICON_SIZE_XS * scale))
                    .flex_none()
                    .text_color(amber),
            )
            .child(div().flex_1().min_w_0().child(message));

        if show_jump_button {
            banner = banner.child(
                div()
                    .id("scan-size-review-action")
                    .role(Role::Button)
                    .aria_label(SharedString::from(action_label.clone()))
                    .flex_none()
                    .px(px(tokens::SPACE_3XL * scale))
                    .py(px(tokens::SPACE_3XS * scale))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .border_1()
                    .border_color(field_border)
                    .bg(theme.chrome)
                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .whitespace_nowrap()
                    .when(!running, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(theme_copy.hover))
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default();
                            })
                            .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                                viewer.scan_page_to(target_page, cx);
                            }))
                    })
                    .when(running, |el| el.opacity(tokens::OPACITY_DISABLED))
                    .child(action_label),
            );
        }

        Some(banner.into_any_element())
    }

    pub(super) fn scan_preview(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let active = &cx.global::<Settings>().active;
        let dark = active.dark;
        let scale = active.scale();
        let strings = active.strings.clone();
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
        let amber: Hsla = rgba(palette.warning).into();
        let field_border: Hsla = rgba(palette.field_border).into();
        let page = self.scan.page;
        let shown = self.scan_current_preview();
        let options = self.scan_options(cx);
        let own = options.page(page);
        let running = self.shared().is_some_and(|shared| {
            let doc = shared.read(cx);
            doc.scan.run.is_some() || doc.scan.has_queued_run()
        });
        let pending = self.scan.pending.is_some();
        let current_error = self
            .scan
            .failed
            .as_ref()
            .filter(|(k, _)| k.page == page)
            .map(|(_, err)| err.clone());
        let showing_original = options.preserve_original_quality
            || self.scan.compare_original_held
            || self.scan.preview_view_mode == PreviewViewMode::Original;
        let can_pan = self.scan.zoom > PREVIEW_ZOOM_MIN + 0.001;
        let is_panning = self.scan.preview_ui.pan_drag.is_some();
        let overlay_colors = OverlayColors {
            primary: theme.primary,
            paper_ink: rgba(palette.color_brand_700).into(),
            info: theme.info,
            warning: amber,
            chrome: theme.chrome,
            page: theme.page,
        };
        let border_color = theme.border;
        let theme_copy = *theme;

        let header = self.scan_preview_header(theme, &options, running, cx);
        let zone_bar = (self.scan.zone_editing && !options.preserve_original_quality)
            .then(|| self.scan_zone_editor_bar(theme, &options, &own, running, cx));
        let size_banner = self.scan_size_review_banner(theme, &options, running, cx);

        let stage_body: AnyElement = if let Some(shown) = shown {
            let is_blank_skipped = !own.excluded
                && options.skip_blank_pages
                && self.shared().is_some_and(|shared| {
                    let document = shared.read(cx);
                    document
                        .scan
                        .current(document.generation)
                        .and_then(|records| records.page(page))
                        .is_some_and(|record| record.blank())
                });
            let empty_message = if !showing_original && own.excluded {
                Some(strings.text("scanCleanup.preview.excluded").to_owned())
            } else if !showing_original && is_blank_skipped && shown.outputs.is_empty() {
                Some(strings.text("scanCleanup.preview.blankSkipped").to_owned())
            } else {
                None
            };

            let main_canvas: AnyElement = if let Some(msg) = empty_message {
                div()
                    .id("scan-cleaned-empty")
                    .role(Role::Status)
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .p(px(tokens::SPACE_12XL * scale))
                    .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                    .text_color(theme.muted)
                    .child(msg)
                    .into_any_element()
            } else if showing_original {
                let original_label = fill(
                    strings.text("scanCleanup.preview.originalAlt"),
                    &[("page", page.to_string())],
                );
                let boxes: Vec<BoxOverlay> = shown
                    .outputs
                    .iter()
                    .filter_map(|output| {
                        let manual = own.manual_content_boxes.get(output.half).is_some();
                        let dragging = self
                            .scan
                            .drag
                            .as_ref()
                            .is_some_and(|d| d.half == output.half);
                        Some(BoxOverlay {
                            region: output.region,
                            area: self.scan_box(shown, output, &own)?,
                            manual,
                            dragging,
                        })
                    })
                    .collect();
                let current_record = self.shared().and_then(|shared| {
                    let doc = shared.read(cx);
                    doc.scan
                        .current(doc.generation)
                        .and_then(|r| r.page(page))
                        .cloned()
                });
                let cutter_paint = self
                    .scan_cutter_x(Some(shown), &own, current_record.as_ref())
                    .map(|x| {
                        (
                            x,
                            own.manual_split.is_some() || self.scan.cutter_drag.is_some(),
                        )
                    });
                let mut zones_paint: Vec<ZoneOverlay> = Vec::new();
                for (idx, zone) in own.manual_zones.picture.iter().enumerate() {
                    if let Some((zx, zy, zw, zh)) = zone.polygon.bounds() {
                        zones_paint.push(ZoneOverlay {
                            area: Area {
                                x: zx,
                                y: zy,
                                w: zw,
                                h: zh,
                            },
                            kind: ZoneKind::Picture,
                            is_eraser: zone.layer != PictureZoneLayer::Painter2,
                            selected: self.scan.selected_zone == Some((ZoneKind::Picture, idx)),
                            draft: false,
                        });
                    }
                }
                for (idx, poly) in own.manual_zones.fill.iter().enumerate() {
                    if let Some((zx, zy, zw, zh)) = poly.bounds() {
                        zones_paint.push(ZoneOverlay {
                            area: Area {
                                x: zx,
                                y: zy,
                                w: zw,
                                h: zh,
                            },
                            kind: ZoneKind::Fill,
                            is_eraser: false,
                            selected: self.scan.selected_zone == Some((ZoneKind::Fill, idx)),
                            draft: false,
                        });
                    }
                }
                if let Some(drag) = &self.scan.zone_drag {
                    zones_paint.push(ZoneOverlay {
                        area: zone_bounds_from_drag(drag.start, drag.now),
                        kind: drag.kind,
                        is_eraser: drag.kind == ZoneKind::Picture
                            && self.scan.zone_layer != PictureZoneLayer::Painter2,
                        selected: true,
                        draft: true,
                    });
                }
                let show_original_boxes =
                    options.preserve_original_quality || self.scan.drag.is_some();
                let (original_image, (orig_w, orig_h)) = (shown.original.clone(), shown.turned);
                let zoom = self.scan.zoom;
                let pan = self.scan.pan;
                let entity_orig = entity.clone();

                div()
                    .id("scan-original")
                    .debug_selector(|| "scan-original".into())
                    .role(Role::Image)
                    .aria_label(SharedString::from(original_label))
                    .flex_1()
                    .min_w_0()
                    .size_full()
                    .overflow_hidden()
                    .when(is_panning, |el| el.cursor_grabbing())
                    .when(!is_panning && can_pan && !self.scan.zone_editing, |el| {
                        el.cursor_grab()
                    })
                    .when(self.scan.zone_editing && !is_panning, |el| {
                        el.cursor(gpui::CursorStyle::Crosshair)
                    })
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let fitted = zoomed_bounds(
                                    fit(bounds, orig_w as f32, orig_h as f32),
                                    zoom,
                                    pan,
                                );
                                let scale_factor = window.scale_factor();
                                entity_orig.update(cx, |viewer, cx| {
                                    viewer.scan.preview_ui.stage_bounds = Some(bounds);
                                    viewer.scan_painted(Some(fitted), scale_factor, cx);
                                });
                                (fitted, original_image)
                            },
                            move |_, (fitted, image), window, _| {
                                paint_paper_backdrop(window, fitted, dark);
                                let _ = window.paint_image(
                                    fitted,
                                    fitted,
                                    Default::default(),
                                    image,
                                    0,
                                    false,
                                );
                                paint_paper_border(window, fitted, border_color);
                                paint_original_overlays(
                                    window,
                                    fitted,
                                    &boxes,
                                    show_original_boxes,
                                    cutter_paint,
                                    &zones_paint,
                                    overlay_colors,
                                );
                            },
                        )
                        .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                            window.prevent_default();
                            viewer.scan.active_placement = None;
                            if let Some(focus) = viewer.scan.focus.clone() {
                                window.focus(&focus, cx);
                            }
                            if !viewer.scan_press(event, cx) {
                                if event.click_count == 2 {
                                    viewer.scan_toggle_zoom(cx);
                                } else {
                                    viewer.scan_start_pan(event.position, cx);
                                }
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                        if event.dragging() && !viewer.scan_move_pan(event.position, cx) {
                            viewer.scan_move(event, cx);
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|viewer, event: &MouseUpEvent, window, cx| {
                            viewer.scan_finish_pan(cx);
                            viewer.scan_release(event, window, cx);
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|viewer, event: &MouseUpEvent, window, cx| {
                            viewer.scan_finish_pan(cx);
                            viewer.scan_release(event, window, cx);
                        }),
                    )
                    .into_any_element()
            } else {
                struct CleanedOutputPaint {
                    image: Arc<RenderImage>,
                    canvas_content: Area,
                    fold_clip: (f64, f64),
                    detail_tile: Option<(Area, Arc<RenderImage>)>,
                    show_placement_anchors: bool,
                    active_alignment: crate::scan::settings::Alignment,
                }

                let mut canvas_sizes: Vec<(f32, f32)> = Vec::with_capacity(shown.outputs.len());
                let mut output_halves: Vec<crate::scan::settings::Half> =
                    Vec::with_capacity(shown.outputs.len());
                let mut paint_outputs: Vec<CleanedOutputPaint> =
                    Vec::with_capacity(shown.outputs.len());
                let mut labels: Vec<String> = Vec::with_capacity(shown.outputs.len());

                for output in &shown.outputs {
                    let half = output.half;
                    let s = output.image.size(0);
                    canvas_sizes.push((s.width.0 as f32, s.height.0 as f32));
                    output_halves.push(half);
                    let half_label = strings.text(half_key(half)).to_owned();
                    labels.push(format!(
                        "{} · {} · {}",
                        fill(
                            strings.text("scanCleanup.preview.cleanedAlt"),
                            &[("page", page.to_string()), ("half", half_label.clone())],
                        ),
                        strings.text(short_mode_key(output.mode)),
                        fill(
                            strings.text("scanCleanup.preview.placement"),
                            &[("half", half_label)],
                        ),
                    ));
                    let drag_moved_this_half = self
                        .scan
                        .placement_drag
                        .as_ref()
                        .is_some_and(|d| d.half == half && d.moved);
                    let show_placement_anchors =
                        drag_moved_this_half || self.scan.active_placement == Some(half);
                    let active_alignment = self
                        .scan
                        .placement_drag
                        .as_ref()
                        .filter(|d| d.half == half && d.moved)
                        .map(|d| d.hover)
                        .or_else(|| own.placement_overrides.get(half).copied())
                        .unwrap_or(options.page_alignment);
                    let detail_tile = self
                        .scan
                        .detail_shown
                        .as_ref()
                        .filter(|(k, _)| k.base == shown.key)
                        .and_then(|(_, tiles)| tiles.iter().find(|t| t.half == half))
                        .map(|t| (t.region, t.image.clone()));
                    paint_outputs.push(CleanedOutputPaint {
                        image: output.image.clone(),
                        canvas_content: output.canvas_content,
                        fold_clip: output.fold_clip,
                        detail_tile,
                        show_placement_anchors,
                        active_alignment,
                    });
                }

                let cleaned_label = labels.join(" / ");
                let show_content_boxes =
                    options.crop && !options.preserve_original_quality && !self.scan.zone_editing;
                let margin_guide = self.scan.margin_boundary_visible;
                let cutter_dragging = self.scan.cutter_drag.is_some();
                let cutter_drag_offset = self
                    .scan
                    .cutter_drag
                    .as_ref()
                    .map(|d| (d.now_x - d.start_x) as f32);
                let zoom = self.scan.zoom;
                let pan = self.scan.pan;
                let entity_clean = entity.clone();

                div()
                    .id("scan-cleaned")
                    .debug_selector(|| "scan-cleaned".into())
                    .role(Role::Image)
                    .aria_label(SharedString::from(cleaned_label))
                    .flex_1()
                    .min_w_0()
                    .size_full()
                    .when(can_pan, |el| el.overflow_hidden())
                    .when(is_panning, |el| el.cursor_grabbing())
                    .when(!is_panning && cutter_dragging, |el| el.cursor_col_resize())
                    .when(!is_panning && !cutter_dragging && can_pan, |el| {
                        el.cursor_grab()
                    })
                    .when(!is_panning && !cutter_dragging && !can_pan, |el| {
                        el.cursor_pointer()
                    })
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                let (combined_rect, half_rects) =
                                    fit_cleaned_spread(bounds, &canvas_sizes, zoom, pan);
                                entity_clean.update(cx, |viewer, _| {
                                    viewer.scan.preview_ui.stage_bounds = Some(bounds);
                                    viewer.scan.preview_ui.cleaned_combined_bounds =
                                        Some(combined_rect);
                                    viewer.scan.preview_ui.cleaned_seam_x =
                                        (half_rects.len() == 2).then(|| half_rects[0].right());
                                    viewer.scan.output_bounds.clear();
                                    for (&half, &rect) in
                                        output_halves.iter().zip(half_rects.iter())
                                    {
                                        viewer.scan_output_painted(half, rect);
                                    }
                                });
                                (combined_rect, half_rects)
                            },
                            move |_, (combined_rect, half_rects), window, _| {
                                if half_rects.is_empty() {
                                    return;
                                }
                                // One unified paper backdrop & pure white sheet under the spread.
                                paint_paper_backdrop(window, combined_rect, dark);
                                for (item, &fitted_half) in
                                    paint_outputs.iter().zip(half_rects.iter())
                                {
                                    let _ = window.paint_image(
                                        fitted_half,
                                        fitted_half,
                                        Default::default(),
                                        item.image.clone(),
                                        0,
                                        false,
                                    );
                                    // PR-S12: paint sharper detail tile over the retained base,
                                    // aligned to matched-canvas content bounds and fold-clipped.
                                    if let Some((region, tile_image)) = item.detail_tile.clone() {
                                        let (tile_bounds, clip_bounds) = detail_tile_geometry(
                                            fitted_half,
                                            item.canvas_content,
                                            item.fold_clip,
                                            region,
                                        );
                                        let mask =
                                            clip_bounds.intersect(&window.content_mask().bounds);
                                        if mask.size.width > px(0.0) && mask.size.height > px(0.0) {
                                            window.with_content_mask(
                                                Some(gpui::ContentMask { bounds: mask }),
                                                |window| {
                                                    let _ = window.paint_image(
                                                        tile_bounds,
                                                        tile_bounds,
                                                        Default::default(),
                                                        tile_image,
                                                        0,
                                                        false,
                                                    );
                                                },
                                            );
                                        }
                                    }
                                }
                                // One outer border around the combined spread rect.
                                paint_paper_border(window, combined_rect, border_color);
                                for (item, &fitted_half) in
                                    paint_outputs.iter().zip(half_rects.iter())
                                {
                                    if show_content_boxes {
                                        paint_content_box(
                                            window,
                                            fitted_half,
                                            item.canvas_content,
                                            overlay_colors,
                                        );
                                    }
                                    paint_cleaned_overlays(
                                        window,
                                        fitted_half,
                                        item.canvas_content,
                                        margin_guide,
                                        item.show_placement_anchors,
                                        item.active_alignment,
                                        overlay_colors,
                                    );
                                }
                                if half_rects.len() == 2 {
                                    let base_seam = f32::from(half_rects[0].right());
                                    let seam_x = match cutter_drag_offset {
                                        Some(offset) => (base_seam
                                            + offset * f32::from(combined_rect.size.width))
                                        .clamp(
                                            f32::from(combined_rect.left()),
                                            f32::from(combined_rect.right()),
                                        ),
                                        None => base_seam,
                                    };
                                    paint_spread_cutter(
                                        window,
                                        combined_rect,
                                        seam_x,
                                        overlay_colors,
                                    );
                                }
                            },
                        )
                        .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                            window.prevent_default();
                            if let Some(focus) = viewer.scan.focus.clone() {
                                window.focus(&focus, cx);
                            }
                            if viewer.scan_cleaned_cutter_press(event, running, cx) {
                                return;
                            }
                            if event.click_count == 2 {
                                viewer.scan_toggle_zoom(cx);
                            } else if viewer.scan.zoom > PREVIEW_ZOOM_MIN + 0.001 {
                                viewer.scan_start_pan(event.position, cx);
                            } else if let Some(half) = viewer.scan_cleaned_half_at(event.position) {
                                viewer.scan_placement_press(half, event, cx);
                            } else if viewer.scan.active_placement.take().is_some() {
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                        if event.dragging()
                            && !viewer.scan_move_pan(event.position, cx)
                            && !viewer.scan_cleaned_cutter_move(event, cx)
                        {
                            viewer.scan_placement_move(event, cx);
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|viewer, event: &MouseUpEvent, window, cx| {
                            viewer.scan_finish_pan(cx);
                            viewer.scan_cleaned_cutter_release(cx);
                            viewer.scan_placement_release(event, window, cx);
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|viewer, event: &MouseUpEvent, window, cx| {
                            viewer.scan_finish_pan(cx);
                            viewer.scan_cleaned_cutter_release(cx);
                            viewer.scan_placement_release(event, window, cx);
                        }),
                    )
                    .into_any_element()
            };

            let caption = (!shown.detected).then(|| {
                div()
                    .id("scan-preview-caption")
                    .role(Role::Status)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .pt(px(tokens::SPACE_SM * scale))
                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                    .text_color(theme.muted)
                    .child(
                        strings
                            .text("scanCleanup.preview.matchedCanvasProvisional")
                            .to_owned(),
                    )
            });

            let refresh_error_bar = current_error.map(|err| {
                let details_open = self.scan.preview_ui.error_details_open;
                div()
                    .id("scan-preview-refresh-error")
                    .role(Role::Alert)
                    .absolute()
                    .left(px(tokens::SPACE_9XL * scale))
                    .right(px(tokens::SPACE_9XL * scale))
                    .bottom(px(tokens::SPACE_9XL * scale))
                    .flex()
                    .flex_col()
                    .gap(px(tokens::SPACE_SM * scale))
                    .px(px(tokens::SPACE_9XL * scale))
                    .py(px(tokens::SPACE_5XL * scale))
                    .rounded(px(tokens::RADIUS_MD))
                    .border_1()
                    .border_color(theme.error)
                    .bg(theme.chrome)
                    .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_center()
                            .gap(px(tokens::SPACE_5XL * scale))
                            .child(
                                div().text_color(theme.error).child(
                                    strings.text("scanCleanup.preview.unavailable").to_owned(),
                                ),
                            )
                            .child(
                                div()
                                    .id("scan-preview-refresh-retry")
                                    .role(Role::Button)
                                    .aria_label(SharedString::from(
                                        strings.text("scanCleanup.preview.retry").to_owned(),
                                    ))
                                    .px(px(tokens::SPACE_3XL * scale))
                                    .py(px(tokens::SPACE_3XS * scale))
                                    .rounded(px(tokens::CONTROL_RADIUS))
                                    .border_1()
                                    .border_color(field_border)
                                    .bg(theme.chrome)
                                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                    .text_color(theme.text)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(theme_copy.hover))
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                        viewer.scan.failed = None;
                                        viewer.scan.preview_ui.error_details_open = false;
                                        cx.notify();
                                    }))
                                    .child(strings.text("scanCleanup.preview.retry").to_owned()),
                            )
                            .child(
                                div()
                                    .id("scan-preview-refresh-details-toggle")
                                    .role(Role::Button)
                                    .aria_label(SharedString::from(
                                        strings
                                            .text("scanCleanup.preview.technicalDetails")
                                            .to_owned(),
                                    ))
                                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                    .text_color(theme.muted)
                                    .cursor_pointer()
                                    .hover(move |s| s.text_color(theme_copy.text))
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                        viewer.scan.preview_ui.error_details_open =
                                            !viewer.scan.preview_ui.error_details_open;
                                        cx.notify();
                                    }))
                                    .child(
                                        strings
                                            .text("scanCleanup.preview.technicalDetails")
                                            .to_owned(),
                                    ),
                            ),
                    )
                    .when(details_open, |el| {
                        el.child(
                            div()
                                .font(font(tokens::FONT_MONO[0]))
                                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                .text_color(theme.error)
                                .child(err),
                        )
                    })
            });

            div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .p(px(tokens::SPACE_9XL * scale))
                .child(main_canvas)
                .children(caption)
                // Top 2px accent progress bar while refreshing over a retained frame (no layout shift).
                .when(pending, |el| {
                    el.child(
                        div()
                            .id("scan-preview-refresh-bar")
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .child(
                                ProgressBar::new(
                                    "scan-preview-refresh-progress",
                                    strings.text("scanCleanup.preview.refreshing").to_owned(),
                                )
                                .variant(ProgressBarVariant::Edge),
                            ),
                    )
                })
                .children(refresh_error_bar)
                .into_any_element()
        } else if let Some(err) = current_error {
            let details_open = self.scan.preview_ui.error_details_open;
            let caret = if details_open {
                "ph:caret-down"
            } else {
                "ph:caret-right"
            };
            div()
                .id("scan-preview-error")
                .role(Role::Alert)
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .p(px(tokens::SPACE_12XL * scale))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(tokens::SPACE_5XL * scale))
                        .max_w(px(352.0 * scale))
                        .p(px(tokens::SPACE_12XL * scale))
                        .rounded(px(tokens::RADIUS_2XL))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.chrome)
                        .child(
                            svg()
                                .path("ph:warning")
                                .size(px(tokens::CONTROL_ICON_LG * scale))
                                .flex_none()
                                .text_color(theme.error),
                        )
                        .child(
                            div()
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .line_height(relative(tokens::LINE_HEIGHT_BODY))
                                .text_color(theme.error)
                                .child(strings.text("scanCleanup.preview.unavailable").to_owned()),
                        )
                        .child(
                            div()
                                .id("scan-preview-retry")
                                .role(Role::Button)
                                .aria_label(SharedString::from(
                                    strings.text("scanCleanup.preview.retry").to_owned(),
                                ))
                                .px(px(tokens::SPACE_9XL * scale))
                                .py(px(tokens::SPACE_SM * scale))
                                .rounded(px(tokens::CONTROL_RADIUS))
                                .border_1()
                                .border_color(field_border)
                                .bg(theme.chrome)
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.text)
                                .cursor_pointer()
                                .hover(move |s| s.bg(theme_copy.hover))
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default();
                                })
                                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                    viewer.scan.failed = None;
                                    viewer.scan.preview_ui.error_details_open = false;
                                    cx.notify();
                                }))
                                .child(strings.text("scanCleanup.preview.retry").to_owned()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .gap(px(tokens::SPACE_SM * scale))
                                .child(
                                    div()
                                        .id("scan-preview-error-details-toggle")
                                        .role(Role::Button)
                                        .aria_label(SharedString::from(
                                            strings
                                                .text("scanCleanup.preview.technicalDetails")
                                                .to_owned(),
                                        ))
                                        .flex()
                                        .items_center()
                                        .gap(px(tokens::SPACE_SM * scale))
                                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                        .text_color(theme.muted)
                                        .cursor_pointer()
                                        .hover(move |s| s.text_color(theme_copy.text))
                                        .on_mouse_down(MouseButton::Left, |_, window, _| {
                                            window.prevent_default();
                                        })
                                        .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                            viewer.scan.preview_ui.error_details_open =
                                                !viewer.scan.preview_ui.error_details_open;
                                            cx.notify();
                                        }))
                                        .child(
                                            svg()
                                                .path(caret)
                                                .size(px(tokens::CONTROL_ICON_XS * scale))
                                                .flex_none()
                                                .text_color(theme.muted),
                                        )
                                        .child(
                                            strings
                                                .text("scanCleanup.preview.technicalDetails")
                                                .to_owned(),
                                        ),
                                )
                                .when(details_open, |el| {
                                    el.child(
                                        div()
                                            .w_full()
                                            .p(px(tokens::SPACE_3XL * scale))
                                            .rounded(px(tokens::RADIUS_XS))
                                            .bg(theme.elevated)
                                            .font(font(tokens::FONT_MONO[0]))
                                            .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                            .text_color(theme.error)
                                            .child(err),
                                    )
                                }),
                        ),
                )
                .into_any_element()
        } else {
            let loading_text = if self.scan.shown.is_some() {
                fill(
                    strings.text("scanCleanup.preview.loadingPage"),
                    &[("page", page.to_string())],
                )
            } else {
                strings.text("scanCleanup.preview.loading").to_owned()
            };
            div()
                .id("scan-preview-loading")
                .role(Role::Status)
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(tokens::SPACE_5XL * scale))
                .p(px(tokens::SPACE_12XL * scale))
                .child(
                    svg()
                        .path("ph:circle-notch")
                        .size(px(tokens::CONTROL_ICON_LG * scale))
                        .flex_none()
                        .text_color(theme.muted),
                )
                .child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .text_color(theme.muted)
                        .child(loading_text),
                )
                .child(
                    ProgressBar::new(
                        "scan-preview-loading-progress",
                        strings.text("scanCleanup.preview.loading").to_owned(),
                    )
                    .variant(ProgressBarVariant::Inline)
                    .width(px(160.0 * scale)),
                )
                .into_any_element()
        };

        let stage = div()
            .id("scan-preview-stage")
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(theme.elevated)
            .on_scroll(
                cx.listener(|viewer, event: &ScrollEvent, _, cx| viewer.scan_scroll(event, cx)),
            )
            .child(stage_body);

        div()
            .id("scan-preview")
            .debug_selector(|| "scan-preview".into())
            .role(Role::Region)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.preview.title").to_owned(),
            ))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .map(|s| {
                if self.scan.narrow {
                    s.min_h(px(NARROW_PREVIEW_HEIGHT))
                } else {
                    s.min_h_0()
                }
            })
            .child(header)
            .children(zone_bar)
            .children(size_banner)
            .child(stage)
            .into_any_element()
    }
}
