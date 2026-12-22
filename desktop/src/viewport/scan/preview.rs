//! Scan cleanup preview stage: matched-canvas rendering, zoom/pan, detail tiles, and canvases.

use super::super::Viewer;
use super::{
    Area, DetailKey, DetailTile, Key, Rendered, Shown, ZoneKind,
    controls::{half_key, short_mode_key},
    overlays::{FIXED_ALIGNMENTS, alignment_anchor_point, zone_bounds_from_drag},
};
use crate::{
    jobs::{self, Stop},
    ocr::session::fill,
    scan::{job, settings::PictureZoneLayer},
    shell::{settings::Settings, theme::Theme},
};
use gpui::{
    AnyElement, Bounds, Context, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, RenderImage,
    Role, ScrollDelta, ScrollEvent, SharedString, canvas, div, fill as fill_quad, point,
    prelude::*, px, rgb, size,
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

/// Preview-private UI state owned by `preview.rs`.
#[derive(Default)]
pub(super) struct PreviewUiState {}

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
            self.scan.clear_detail();
        }
        self.record(json!({"event": "scan-zoom", "zoom": next}));
        cx.notify();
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

    pub(super) fn scan_preview(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let strings = cx.global::<Settings>().active.strings.clone();
        let page = self.scan.page;
        let shown = self.scan_current_preview();
        let options = self.scan_options(cx);
        let own = options.page(page);
        let stale = self.scan.pending.is_some();
        let original_label = fill(
            strings.text("scanCleanup.preview.originalAlt"),
            &[("page", page.to_string())],
        );
        let mut cleaned = div()
            .id("scan-cleaned")
            .flex()
            .flex_row()
            .gap_2()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(stale, |s| s.opacity(0.6));
        let mut notes = Vec::new();
        if own.excluded {
            notes.push(strings.text("scanCleanup.preview.excluded").to_owned());
        } else if options.skip_blank_pages
            && self.shared().is_some_and(|shared| {
                let document = shared.read(cx);
                document
                    .scan
                    .current(document.generation)
                    .and_then(|records| records.page(page))
                    .is_some_and(|record| record.blank())
            })
        {
            notes.push(strings.text("scanCleanup.preview.blankSkipped").to_owned());
        }
        if let Some(shown) = shown {
            if !shown.detected {
                notes.push(
                    strings
                        .text("scanCleanup.preview.matchedCanvasProvisional")
                        .to_owned(),
                );
            }
            let shared_canvas_sizes: Vec<(f32, f32)> = shown
                .outputs
                .iter()
                .map(|output| {
                    let s = output.image.size(0);
                    (s.width.0 as f32, s.height.0 as f32)
                })
                .collect();
            for (index, output) in shown.outputs.iter().enumerate() {
                let half = output.half;
                let image = output.image.clone();
                let half_label = strings.text(half_key(half)).to_owned();
                let label = format!(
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
                );
                let (w, h) = shared_canvas_sizes[index];
                let all_canvas_sizes = shared_canvas_sizes.clone();
                let is_active = self.scan.active_placement == Some(half)
                    || self
                        .scan
                        .placement_drag
                        .as_ref()
                        .is_some_and(|d| d.half == half);
                let active_alignment = self
                    .scan
                    .placement_drag
                    .as_ref()
                    .filter(|d| d.half == half && d.moved)
                    .map(|d| d.hover)
                    .or_else(|| own.placement_overrides.get(half).copied())
                    .unwrap_or(options.page_alignment);
                let primary_color = theme.primary;
                let muted_color = theme.muted;
                let entity_out = entity.clone();
                let zoom = self.scan.zoom;
                let pan = self.scan.pan;
                let canvas_content = output.canvas_content;
                let fold_clip = output.fold_clip;
                let detail_tile = self
                    .scan
                    .detail_shown
                    .as_ref()
                    .filter(|(k, _)| k.base == shown.key)
                    .and_then(|(_, tiles)| tiles.iter().find(|t| t.half == half))
                    .map(|t| (t.region, t.image.clone()));
                cleaned = cleaned.child(
                    div()
                        .id(("scan-output", index))
                        .role(Role::Image)
                        .aria_label(SharedString::from(label))
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_hidden()
                        .cursor_pointer()
                        .when(is_active, |s| s.border_1().border_color(primary_color))
                        .child(
                            canvas(
                                move |bounds, _, cx| {
                                    let fitted = zoomed_bounds(
                                        fit_with_shared_scale(bounds, w, h, &all_canvas_sizes),
                                        zoom,
                                        pan,
                                    );
                                    entity_out.update(cx, |viewer, _| {
                                        viewer.scan_output_painted(half, fitted)
                                    });
                                    fitted
                                },
                                move |_, fitted, window, _| {
                                    window.paint_quad(fill_quad(fitted, rgb(0xffffff)));
                                    let _ = window.paint_image(
                                        fitted,
                                        fitted,
                                        Default::default(),
                                        image.clone(),
                                        0,
                                        false,
                                    );
                                    // PR-S12: paint sharper detail tile over the retained base,
                                    // aligned to matched-canvas content bounds and fold-clipped.
                                    if let Some((region, tile_image)) = detail_tile.clone() {
                                        let (tile_bounds, clip_bounds) = detail_tile_geometry(
                                            fitted,
                                            canvas_content,
                                            fold_clip,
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
                                    if is_active {
                                        let (ox, oy) = (
                                            f32::from(fitted.origin.x),
                                            f32::from(fitted.origin.y),
                                        );
                                        let (fw, fh) = (
                                            f32::from(fitted.size.width),
                                            f32::from(fitted.size.height),
                                        );
                                        for anchor in FIXED_ALIGNMENTS {
                                            if let Some((ax, ay)) = alignment_anchor_point(anchor) {
                                                let nearest = anchor == active_alignment;
                                                let radius =
                                                    if nearest { 5.0_f32 } else { 3.0_f32 };
                                                let color = if nearest {
                                                    primary_color
                                                } else {
                                                    muted_color
                                                };
                                                window.paint_quad(fill_quad(
                                                    Bounds::new(
                                                        point(
                                                            px(ox + ax * fw - radius),
                                                            px(oy + ay * fh - radius),
                                                        ),
                                                        size(px(radius * 2.0), px(radius * 2.0)),
                                                    ),
                                                    color,
                                                ));
                                            }
                                        }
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
                                viewer.scan_placement_press(half, event, cx);
                            }),
                        )
                        .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                            if event.dragging() {
                                viewer.scan_placement_move(event, cx);
                            }
                        }))
                        .on_mouse_up(MouseButton::Left, cx.listener(Self::scan_placement_release))
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(Self::scan_placement_release),
                        ),
                );
            }
        }
        let boxes: Vec<(Area, bool)> = shown
            .map(|shown| {
                shown
                    .outputs
                    .iter()
                    .filter_map(|output| {
                        let manual = own.manual_content_boxes.get(output.half).is_some()
                            || self
                                .scan
                                .drag
                                .as_ref()
                                .is_some_and(|d| d.half == output.half);
                        Some((self.scan_box(shown, output, &own)?, manual))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let original = shown.map(|shown| (shown.original.clone(), shown.turned));
        let current_record = self.shared().and_then(|shared| {
            let doc = shared.read(cx);
            doc.scan
                .current(doc.generation)
                .and_then(|r| r.page(page))
                .cloned()
        });
        let cutter_paint = self
            .scan_cutter_x(shown, &own, current_record.as_ref())
            .map(|x| {
                (
                    x,
                    own.manual_split.is_some() || self.scan.cutter_drag.is_some(),
                )
            });
        let mut zones_paint: Vec<(Area, bool, bool)> = Vec::new();
        for (idx, zone) in own.manual_zones.picture.iter().enumerate() {
            if let Some((zx, zy, zw, zh)) = zone.polygon.bounds() {
                let is_eraser = zone.layer != PictureZoneLayer::Painter2;
                let selected = self.scan.selected_zone == Some((ZoneKind::Picture, idx));
                zones_paint.push((
                    Area {
                        x: zx,
                        y: zy,
                        w: zw,
                        h: zh,
                    },
                    is_eraser,
                    selected,
                ));
            }
        }
        for (idx, poly) in own.manual_zones.fill.iter().enumerate() {
            if let Some((zx, zy, zw, zh)) = poly.bounds() {
                let selected = self.scan.selected_zone == Some((ZoneKind::Fill, idx));
                zones_paint.push((
                    Area {
                        x: zx,
                        y: zy,
                        w: zw,
                        h: zh,
                    },
                    true,
                    selected,
                ));
            }
        }
        if let Some(drag) = &self.scan.zone_drag {
            let area = zone_bounds_from_drag(drag.start, drag.now);
            zones_paint.push((area, drag.kind == ZoneKind::Fill, true));
        }
        let primary = theme.primary;
        let warning = theme.warning;
        let muted = theme.muted;
        let zoom = self.scan.zoom;
        let pan = self.scan.pan;
        let original_view = div()
            .id("scan-original")
            .role(Role::Image)
            .aria_label(SharedString::from(original_label))
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .relative()
            .child(
                canvas(
                    {
                        let entity = entity.clone();
                        move |bounds, window, cx| {
                            let fitted = original.as_ref().map(|(_, (w, h))| {
                                zoomed_bounds(fit(bounds, *w as f32, *h as f32), zoom, pan)
                            });
                            let scale = window.scale_factor();
                            entity.update(cx, |viewer, cx| viewer.scan_painted(fitted, scale, cx));
                            (fitted, original)
                        }
                    },
                    move |_, (fitted, original), window, _| {
                        let (Some(fitted), Some((image, _))) = (fitted, original) else {
                            return;
                        };
                        window.paint_quad(fill_quad(fitted, rgb(0xffffff)));
                        let _ =
                            window.paint_image(fitted, fitted, Default::default(), image, 0, false);
                        let (x, y) = (f32::from(fitted.origin.x), f32::from(fitted.origin.y));
                        let (w, h) = (f32::from(fitted.size.width), f32::from(fitted.size.height));
                        for (area, manual) in &boxes {
                            let color = if *manual { primary } else { muted };
                            let b = Bounds::new(
                                point(px(x + area.x as f32 * w), px(y + area.y as f32 * h)),
                                size(px(area.w as f32 * w), px(area.h as f32 * h)),
                            );
                            let line = 2.;
                            for edge in [
                                Bounds::new(b.origin, size(b.size.width, px(line))),
                                Bounds::new(
                                    point(b.origin.x, b.origin.y + b.size.height - px(line)),
                                    size(b.size.width, px(line)),
                                ),
                                Bounds::new(b.origin, size(px(line), b.size.height)),
                                Bounds::new(
                                    point(b.origin.x + b.size.width - px(line), b.origin.y),
                                    size(px(line), b.size.height),
                                ),
                            ] {
                                window.paint_quad(fill_quad(edge, color));
                            }
                            for (cx_, cy) in [
                                (b.origin.x, b.origin.y),
                                (b.origin.x + b.size.width, b.origin.y),
                                (b.origin.x, b.origin.y + b.size.height),
                                (b.origin.x + b.size.width, b.origin.y + b.size.height),
                            ] {
                                window.paint_quad(fill_quad(
                                    Bounds::new(
                                        point(cx_ - px(4.), cy - px(4.)),
                                        size(px(8.), px(8.)),
                                    ),
                                    color,
                                ));
                            }
                        }
                        // PR-S07: paint the spread cutter line and grab handle.
                        if let Some((cut_x, manual)) = cutter_paint {
                            let color = if manual { primary } else { warning };
                            let cx_ = px(x + cut_x as f32 * w);
                            window.paint_quad(fill_quad(
                                Bounds::new(point(cx_ - px(1.5), px(y)), size(px(3.), px(h))),
                                color,
                            ));
                            window.paint_quad(fill_quad(
                                Bounds::new(
                                    point(cx_ - px(6.), px(y + h * 0.5 - 12.)),
                                    size(px(12.), px(24.)),
                                ),
                                color,
                            ));
                        }
                        // PR-S08: paint manual picture and fill zone overlays.
                        for (area, is_fill_or_eraser, selected) in &zones_paint {
                            let color = if *is_fill_or_eraser { warning } else { primary };
                            let b = Bounds::new(
                                point(px(x + area.x as f32 * w), px(y + area.y as f32 * h)),
                                size(px(area.w as f32 * w), px(area.h as f32 * h)),
                            );
                            let line = if *selected { 3. } else { 2. };
                            for edge in [
                                Bounds::new(b.origin, size(b.size.width, px(line))),
                                Bounds::new(
                                    point(b.origin.x, b.origin.y + b.size.height - px(line)),
                                    size(b.size.width, px(line)),
                                ),
                                Bounds::new(b.origin, size(px(line), b.size.height)),
                                Bounds::new(
                                    point(b.origin.x + b.size.width - px(line), b.origin.y),
                                    size(px(line), b.size.height),
                                ),
                            ] {
                                window.paint_quad(fill_quad(edge, color));
                            }
                        }
                    },
                )
                .size_full(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                    // The keyboard stays with the workspace: its undo follows a drag.
                    window.prevent_default();
                    viewer.scan.active_placement = None;
                    if let Some(focus) = viewer.scan.focus.clone() {
                        window.focus(&focus, cx);
                    }
                    viewer.scan_press(event, cx)
                }),
            )
            .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                if event.dragging() {
                    viewer.scan_move(event, cx)
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::scan_release))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::scan_release));
        let heading = |key: &'static str| {
            div()
                .text_sm()
                .text_color(theme.muted)
                .child(strings.text(key).to_owned())
        };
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
            .p_2()
            .gap_1()
            .children(notes.into_iter().enumerate().map(|(index, note)| {
                div()
                    .id(("scan-note", index))
                    .role(Role::Status)
                    .text_sm()
                    .text_color(theme.muted)
                    .child(note)
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(heading("scanCleanup.preview.original")),
                    )
                    .child(div().flex_1().child(heading("scanCleanup.preview.cleaned"))),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .flex_1()
                    .min_h_0()
                    .on_scroll(cx.listener(|viewer, event: &ScrollEvent, _, cx| {
                        viewer.scan_scroll(event, cx)
                    }))
                    .child(original_view)
                    .child(cleaned),
            )
            .into_any_element()
    }
}
