//! Scan cleanup preview stage: header bar, zone editor controls, matched-size banner,
//! single-stage Cleaned/Original canvas, zoom/pan, detail tiles, and loading/error states.

use super::super::{Viewer, paint_paper};
use super::{
    Area, DetailKey, DetailTile, Key, PreviewViewMode, RawKey, Rendered, ScanPreview, Shown,
    ZoneDragMode, ZoneKind, ZoneToolMode,
    controls::{half_key, short_mode_key},
    overlays::{
        BoxOverlay, CutterLine, CutterState, OverlayColors, Stage, ZoneOverlay,
        paint_cleaned_overlays, paint_original_overlays, paint_spread_cutter, zone_drag_area,
        zone_layer_key,
    },
};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::{
    jobs::{self, Stop},
    layout::{self, AxisRange, Slack},
    ocr::session::fill,
    scan::{
        findings, job,
        settings::{Half, Options, OutputMode, PageOverride, PictureZoneLayer, ReadingOrder},
    },
    shell::{
        settings::Settings,
        theme::{KeyboardControl as _, Theme},
    },
    ui::{
        Badge, BadgeSize, BadgeTone, BadgeVariant, IconButton, ProgressBar, ProgressBarVariant,
        SegmentOption, SegmentedControl, TooltipExt as _, tokens,
    },
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, FontWeight, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, Role, ScrollEvent, SharedString,
    canvas, div, font, point, prelude::*, px, relative, rgba, size, svg,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

pub(super) const NARROW_PREVIEW_HEIGHT: f32 = 256.;
/// A preview starts once the choices rest this long, so a run of steps renders once.
pub(super) const SETTLE: Duration = Duration::from_millis(200);
/// Zoomed high-DPI detail tile debounce over the retained base preview (PR-S12).
pub(super) const DETAIL_SETTLE: Duration = Duration::from_millis(250);
/// Preview zoom bounds shared with the main reader (`layout::ZOOM_MIN`..=`layout::ZOOM_MAX`).
pub(super) const PREVIEW_ZOOM_MIN: f32 = crate::layout::ZOOM_MIN as f32;
pub(super) const PREVIEW_ZOOM_FIT: f32 = 1.0;
pub(super) const PREVIEW_ZOOM_MAX: f32 = crate::layout::ZOOM_MAX as f32;
const PREVIEW_ZOOM_EPSILON: f32 = 0.001;

pub(super) fn step_preview_zoom(zoom: f32, direction: i8) -> f32 {
    clamp_preview_zoom(crate::layout::step_zoom(f64::from(zoom), direction) as f32)
}
/// Number of recent base-preview `MatchedSizeReview` entries kept per document generation.
/// Active pointer pan gesture on a zoomed preview stage.
#[derive(Clone, Copy, Debug)]
pub(super) struct PanDrag {
    pub(super) start: Point<Pixels>,
    pub(super) start_pan: (f32, f32),
    pub(super) start_slack: Slack,
}

#[derive(Clone, Copy)]
enum ZoomFocus {
    Center,
    Wheel(Point<Pixels>),
    DoubleClick(Point<Pixels>),
}

/// Complete raw identity of a held loading original: page, generation, source basis (when known),
/// user rotation, page view (`alternate_view`), and sampling policy (`high_dpi`).
#[derive(Clone, Debug)]
pub(super) struct LoadingKey {
    pub(super) page: u32,
    pub(super) generation: u64,
    pub(super) basis: Option<job::Basis>,
    pub(super) turn: u16,
    pub(super) alternate_view: bool,
    pub(super) high_dpi: bool,
}

impl LoadingKey {
    /// Whether two loading keys depict the exact same page box, rotation, and source bytes
    /// (differing at most in sampling density `high_dpi`).
    fn same_page_box(&self, other: &Self) -> bool {
        self.page == other.page
            && self.generation == other.generation
            && self.turn == other.turn
            && self.alternate_view == other.alternate_view
            && match (&self.basis, &other.basis) {
                (Some(a), Some(b)) => a.same_bytes(b),
                (None, None) => true,
                _ => false,
            }
    }

    /// Whether an incoming early raw matches the current loading target completely.
    fn matches_target(&self, target: &Self) -> bool {
        self.same_page_box(target) && self.high_dpi == target.high_dpi
    }
}

/// Sharp original stand-in held across the loading window for its complete raw identity.
pub(super) struct LoadingOriginal {
    pub(super) key: LoadingKey,
    pub(super) image: Arc<RenderImage>,
}

struct EarlyRaw {
    owner: u64,
    raw_key: RawKey,
    raw: Option<Arc<RenderImage>>,
    turned: Arc<RenderImage>,
    turn: u16,
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) struct PaintedLoading {
    pub(super) fitted: Bounds<Pixels>,
    pub(super) scale_factor: f32,
    pub(super) image: Option<((u32, u32), usize)>,
}

/// Preview-private UI state owned by `preview.rs`.
#[derive(Default)]
pub(super) struct PreviewUiState {
    pub(super) pan_drag: Option<PanDrag>,
    pub(super) stage_bounds: Option<Bounds<Pixels>>,
    zone_bottom: Pixels,
    /// The sheet at Fit, before zoom and pan.
    pub(super) fitted: Option<Bounds<Pixels>>,
    /// Logical pixels per preview pixel at Fit, before pan or detail tiles.
    fit_scale: f32,
    pub(super) stage_scale_factor: f32,
    pub(super) cleaned_cutter: Option<CutterLine>,
    pub(super) error_details_open: bool,
    pub(super) loading_original: Option<LoadingOriginal>,
    pub(super) latest_raw_basis: Option<job::Basis>,
    #[cfg(test)]
    pub(super) last_painted_loading: Option<PaintedLoading>,
}

/// Whether `image` has at least one source pixel per painted device pixel (never stretches).
pub(super) fn image_is_sharp_for(image: &RenderImage, target: Bounds<Pixels>, scale: f32) -> bool {
    let (w, h) = (
        f32::from(target.size.width) * scale,
        f32::from(target.size.height) * scale,
    );
    scale.is_finite() && scale > 0.0 && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 && {
        let sz = image.size(0);
        (sz.width.0 as f32) * 1.001 >= w && (sz.height.0 as f32) * 1.001 >= h
    }
}

fn next_picture_layer(layer: PictureZoneLayer) -> PictureZoneLayer {
    match layer {
        PictureZoneLayer::Eraser1 => PictureZoneLayer::Painter2,
        PictureZoneLayer::Painter2 => PictureZoneLayer::Eraser3,
        PictureZoneLayer::Eraser3 => PictureZoneLayer::Eraser1,
    }
}

pub(super) fn is_fit_zoom(zoom: f32) -> bool {
    (zoom - PREVIEW_ZOOM_FIT).abs() <= PREVIEW_ZOOM_EPSILON
}

pub(super) fn clamp_preview_zoom(zoom: f32) -> f32 {
    if !zoom.is_finite() {
        return PREVIEW_ZOOM_FIT;
    }
    zoom.clamp(PREVIEW_ZOOM_MIN, PREVIEW_ZOOM_MAX)
}

pub(super) fn preview_pan_limit(zoom: f32) -> f32 {
    ((zoom - PREVIEW_ZOOM_FIT) / 2.0).max(0.0)
}

pub(super) fn clamp_preview_pan(zoom: f32, pan: (f32, f32)) -> (f32, f32) {
    let limit = preview_pan_limit(zoom);
    (pan.0.clamp(-limit, limit), pan.1.clamp(-limit, limit))
}

/// Where the pan of a sheet fitted into `stage` may lie at `zoom`, in fitted widths and heights.
fn preview_pan_ranges(
    fitted: Bounds<Pixels>,
    stage: Bounds<Pixels>,
    zoom: f32,
) -> (AxisRange, AxisRange) {
    let limit = f64::from(preview_pan_limit(zoom));
    let axis = |middle: Pixels, length: Pixels, stage_middle: Pixels, stage: Pixels| {
        let length = f64::from(f32::from(length)).max(1.0);
        let kept = (layout::KEEP_VISIBLE / length).min(zoom.into());
        let middle = f64::from(f32::from(stage_middle - middle)) / length;
        let reach = (f64::from(f32::from(stage)) / length + f64::from(zoom)) / 2.0 - kept;
        AxisRange {
            min: -limit,
            max: limit,
            reach: (middle - reach, middle + reach),
        }
    };
    let (sheet, view) = (fitted.center(), stage.center());
    (
        axis(sheet.x, fitted.size.width, view.x, stage.size.width),
        axis(sheet.y, fitted.size.height, view.y, stage.size.height),
    )
}

pub(super) fn zoomed_bounds(fitted: Bounds<Pixels>, zoom: f32, pan: (f32, f32)) -> Bounds<Pixels> {
    let (fw, fh) = (f32::from(fitted.size.width), f32::from(fitted.size.height));
    let (zw, zh) = (fw * zoom, fh * zoom);
    let ox = f32::from(fitted.origin.x) + (fw - zw) * 0.5 + pan.0 * fw;
    let oy = f32::from(fitted.origin.y) + (fh - zh) * 0.5 + pan.1 * fh;
    Bounds::new(point(px(ox), px(oy)), size(px(zw), px(zh)))
}

/// Whether the engine's raw preview stage samples `page` at high DPI (2× display DPI for
/// B&W / Mixed / Auto) or display DPI (Color / Grayscale / lossless), matching
/// `native/scan-job/src/policy.rs::effective` and `convert.rs` (R24.1).
pub(super) fn raw_uses_high_dpi(
    options: &Options,
    page: u32,
    record: Option<&job::PageRecord>,
) -> bool {
    if options.preserve_original_quality {
        return false;
    }
    let own = options.page(page);
    let configured = own.output_mode_override.unwrap_or(options.output_mode);
    match configured {
        OutputMode::Color | OutputMode::Grayscale => false,
        OutputMode::Bw | OutputMode::Mixed => true,
        OutputMode::Auto => {
            let configured_spread = match own.layout_override {
                crate::scan::settings::PageLayout::Spread => true,
                crate::scan::settings::PageLayout::Auto => matches!(
                    options.layout_mode,
                    crate::scan::settings::LayoutMode::ForceTwoPage
                ),
                crate::scan::settings::PageLayout::Single
                | crate::scan::settings::PageLayout::KeepLeft
                | crate::scan::settings::PageLayout::KeepRight => false,
            };
            let observed_spread = record.is_some_and(|r| {
                r.layout == job::Layout::Spread && r.rotation == own.rotation_degrees % 360
            });
            if configured_spread || observed_spread {
                true
            } else {
                !matches!(
                    record.and_then(|r| r.recommended),
                    Some(OutputMode::Color | OutputMode::Grayscale)
                )
            }
        }
    }
}

/// Builds the raw original cache key from the exact file `basis`, page view (`alternateView`),
/// and effective sampling policy (`high_dpi`) — matching every input `preview_raw` reads
/// (R2.4, R24.1).
pub(super) fn raw_cache_key(
    basis: &job::Basis,
    options: &Options,
    records: Option<&job::Records>,
    page: u32,
) -> RawKey {
    let record = records
        .filter(|r| r.fits(basis, options))
        .and_then(|r| r.page(page));
    RawKey {
        basis: basis.clone(),
        page,
        alternate_view: record.is_some_and(|r| r.alternate_view),
        high_dpi: raw_uses_high_dpi(options, page, record),
    }
}

/// Resolves the known output mode to send with a detail tile request, matching Stable's
/// `resolveDetailOutputMode` so Mixed pages receive whole-page high-DPI detail renders.
pub(super) fn resolve_detail_output_mode(
    options: &Options,
    page: u32,
    shown: &Rendered,
    detected_mode: Option<OutputMode>,
) -> Option<OutputMode> {
    let explicit = options
        .page(page)
        .output_mode_override
        .filter(|&m| m != OutputMode::Auto)
        .or_else(|| (options.output_mode != OutputMode::Auto).then_some(options.output_mode));
    if explicit.is_some() {
        return explicit;
    }
    if shown.outputs.iter().any(|o| o.mode == OutputMode::Mixed) {
        return Some(OutputMode::Mixed);
    }
    shown
        .outputs
        .first()
        .map(|o| o.mode)
        .filter(|&m| m != OutputMode::Auto)
        .or_else(|| detected_mode.filter(|&m| m != OutputMode::Auto))
}

/// One eligible half's quantized `(x64, y64, w64, h64)` and normalized visible viewport.
pub(super) type DetailViewport = (Half, (u16, u16, u16, u16), Area);

/// Builds the engine `detail` request JSON with per-half viewports and known `outputMode`.
pub(super) fn detail_request_payload(
    shown: &Rendered,
    options: &Options,
    detected_mode: Option<OutputMode>,
    needed: &[DetailViewport],
) -> Value {
    let mut viewports = serde_json::Map::new();
    for &(half, _, area) in needed {
        viewports.insert(
            half.id().to_owned(),
            json!({
                "xNormalized": area.x,
                "yNormalized": area.y,
                "widthNormalized": area.w,
                "heightNormalized": area.h,
                "rotationDegrees": shown.rotation,
            }),
        );
    }
    let mut req = json!({"viewports": viewports});
    if let Some(mode) = resolve_detail_output_mode(options, shown.key.page, shown, detected_mode) {
        req["outputMode"] = json!(mode);
    }
    req
}

/// Determines which cleaned outputs currently display at more device pixels than their base
/// raster holds (`displayed_logical * scale_factor > intrinsic_px * 1.001`), returning each
/// eligible half's visible normalized viewport quantized outward to 1/64ths.
pub(super) fn detail_viewports_needed(
    stage: Bounds<Pixels>,
    scale_factor: f32,
    outputs: &[Shown],
    output_bounds: &[(Half, Bounds<Pixels>)],
) -> Vec<DetailViewport> {
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return Vec::new();
    }
    let full = Area {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };
    let mut needed = Vec::new();
    for output in outputs {
        let Some(&(_, fitted_half)) = output_bounds.iter().find(|(h, _)| *h == output.half) else {
            continue;
        };
        let (image_bounds, _) =
            detail_tile_geometry(fitted_half, output.canvas_content, output.fold_clip, full);
        let disp_w = f32::from(image_bounds.size.width);
        let disp_h = f32::from(image_bounds.size.height);
        if disp_w <= 0.0 || disp_h <= 0.0 {
            continue;
        }
        let raw_size = output.image.size(0);
        let img_w = raw_size.width.0.max(1) as f32;
        let img_h = raw_size.height.0.max(1) as f32;
        if disp_w * scale_factor <= img_w * 1.001 && disp_h * scale_factor <= img_h * 1.001 {
            continue;
        }
        let left =
            ((f32::from(stage.left()) - f32::from(image_bounds.left())) / disp_w).clamp(0.0, 1.0);
        let top =
            ((f32::from(stage.top()) - f32::from(image_bounds.top())) / disp_h).clamp(0.0, 1.0);
        let right =
            ((f32::from(stage.right()) - f32::from(image_bounds.left())) / disp_w).clamp(left, 1.0);
        let bottom =
            ((f32::from(stage.bottom()) - f32::from(image_bounds.top())) / disp_h).clamp(top, 1.0);
        if right <= left || bottom <= top {
            continue;
        }
        let q_down = |v: f32| ((f64::from(v) * 64.0).floor() as i32).clamp(0, 63) as u16;
        let q_up = |v: f32| ((f64::from(v) * 64.0).ceil() as i32).clamp(1, 64) as u16;
        let x64 = q_down(left);
        let y64 = q_down(top);
        let w64 = q_up(right).saturating_sub(x64).clamp(1, 64 - x64);
        let h64 = q_up(bottom).saturating_sub(y64).clamp(1, 64 - y64);
        let area = Area {
            x: f64::from(x64) / 64.0,
            y: f64::from(y64) / 64.0,
            w: f64::from(w64) / 64.0,
            h: f64::from(h64) / 64.0,
        };
        needed.push((output.half, (x64, y64, w64, h64), area));
    }
    needed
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

/// `image` turned clockwise; an unturned page is the same picture, not a copy.
fn turned_image(image: &Arc<RenderImage>, rotation: u16) -> Arc<RenderImage> {
    let size = image.size(0);
    let Some(pixels) = image.as_bytes(0).and_then(|bytes| {
        image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(
            size.width.0 as u32,
            size.height.0 as u32,
            bytes,
        )
    }) else {
        return image.clone();
    };
    let turned = match rotation {
        90 => image::imageops::rotate90(&pixels),
        180 => image::imageops::rotate180(&pixels),
        270 => image::imageops::rotate270(&pixels),
        _ => return image.clone(),
    };
    Arc::new(RenderImage::new([image::Frame::new(turned)]))
}

/// Resolves the turned original for `rotation`, reusing a cached turned copy when present and
/// otherwise rotating `raw` (called on the preview worker thread so UI never blocks on rotation).
pub(super) fn resolve_turned_original(
    cached_turned: &mut super::TurnedOriginals,
    raw: Option<&Arc<RenderImage>>,
    rotation: u16,
) -> Option<Arc<RenderImage>> {
    let rotation = rotation % 360;
    if rotation == 0 {
        return raw.cloned();
    }
    if let Some((_, existing)) = cached_turned.iter().find(|(deg, _)| *deg == rotation) {
        return Some(existing.clone());
    }
    // The early and final frames share this worker snapshot. The window's
    // cache may already hold the early frame, but cannot update the snapshot.
    let turned = turned_image(raw?, rotation);
    cached_turned.push((rotation, turned.clone()));
    Some(turned)
}

pub(super) fn image_bytes(image: &RenderImage) -> u64 {
    image.as_bytes(0).map_or(0, |bytes| bytes.len() as u64)
}

impl Rendered {
    pub(super) fn from_turned_parts(
        key: Key,
        original: Arc<RenderImage>,
        rotation: u16,
        page_metadata: &Value,
        outputs: Vec<job::PreviewOutput>,
        detected: bool,
    ) -> Self {
        let rotation = rotation % 360;
        let size = original.size(0);
        let turned = (size.width.0 as u32, size.height.0 as u32);
        let old_options =
            serde_json::from_str::<crate::scan::settings::Options>(&key.settings).ok();
        let old_margins = old_options
            .as_ref()
            .map(|o| o.page(key.page).margins_mm.unwrap_or(o.margins_mm));
        let old_matched = old_options.as_ref().is_some_and(|o| o.match_page_size);
        let layout = old_options
            .as_ref()
            .map(|o| {
                let page = o.page(key.page);
                (o.layout_mode, page.layout_override, page.manual_split)
            })
            .unwrap_or_default();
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
                    image: image_of(output.image, 0),
                    canvas_size: (
                        placement.canvas_width as f32,
                        placement.canvas_height as f32,
                    ),
                    mode,
                    region,
                    content,
                    canvas_content,
                    fold_clip,
                    margin_geometry: super::overlays::MarginGeometry::from_metadata(
                        &output.metadata,
                        placement,
                        old_margins,
                        old_matched,
                    ),
                })
            })
            .collect();
        Self {
            key,
            source: None,
            original,
            turned,
            rotation,
            outputs,
            detected,
            layout_known: detected
                || layout != Default::default()
                || job::layout_proven(page_metadata),
            layout,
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

/// Inline padding inside each half-column of a 2-sheet cleaned spread (`PreviewShell.vue`),
/// guaranteeing a clear gap between the two sheets where the divider stands.
const SPREAD_COLUMN_PAD: f32 = tokens::SPACE_3XL;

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

/// Returns Cleaned outputs in display order: physical order (`[Left, Right]`) for LTR and
/// reversed (`[Right, Left]`) for RTL spreads (`PreviewShell.vue:2172`). Original stays physical.
pub(super) fn ordered_cleaned_outputs(
    outputs: &[Shown],
    reading_order: ReadingOrder,
) -> Vec<&Shown> {
    if reading_order == ReadingOrder::Rtl && outputs.len() > 1 {
        outputs.iter().rev().collect()
    } else {
        outputs.iter().collect()
    }
}

/// Fits 1 cleaned output or a 2-half spread as separate sheets in equal half-columns separated by a
/// gap (`CleanedCanvas.vue` + `resolvePreviewOutputFitRects`), then applies `(zoom, pan)` uniformly
/// across the sheets and the gap. Returns `(fitted_union, zoomed_union, half_rects)`.
pub(super) fn fit_cleaned_spread(
    bounds: Bounds<Pixels>,
    sizes: &[(f32, f32)],
    zoom: f32,
    pan: (f32, f32),
) -> (Bounds<Pixels>, Bounds<Pixels>, Vec<Bounds<Pixels>>) {
    match sizes {
        [] => {
            let empty = Bounds::new(bounds.origin, size(px(0.), px(0.)));
            (empty, empty, Vec::new())
        }
        &[(w0, h0)] => {
            let fitted = fit(bounds, w0, h0);
            let combined = zoomed_bounds(fitted, zoom, pan);
            (fitted, combined, vec![combined])
        }
        _ => {
            let count = sizes.len();
            let bw = f32::from(bounds.size.width);
            let bh = f32::from(bounds.size.height);
            if bw <= 0.0 || bh <= 0.0 {
                let empty = Bounds::new(bounds.origin, size(px(0.), px(0.)));
                return (empty, empty, vec![empty; count]);
            }
            let col_w = bw / count as f32;
            let pad = SPREAD_COLUMN_PAD.min(col_w * 0.15);
            let slot_w = (col_w - pad * 2.0).max(0.0);
            let mut fitted_rects = Vec::with_capacity(count);
            for (i, &(wi, hi)) in sizes.iter().enumerate() {
                let slot = Bounds::new(
                    point(
                        bounds.origin.x + px(col_w * i as f32 + pad),
                        bounds.origin.y,
                    ),
                    size(px(slot_w), bounds.size.height),
                );
                fitted_rects.push(fit_with_shared_scale(slot, wi, hi, sizes));
            }
            let fitted_union = fitted_rects
                .iter()
                .copied()
                .reduce(|a, b| a.union(&b))
                .unwrap_or_else(|| Bounds::new(bounds.origin, size(px(0.), px(0.))));
            let union = zoomed_bounds(fitted_union, zoom, pan);
            let fu_w = f32::from(fitted_union.size.width);
            let fu_h = f32::from(fitted_union.size.height);
            if fu_w <= 0.0 || fu_h <= 0.0 {
                return (fitted_union, union, fitted_rects);
            }
            let sx = f32::from(union.size.width) / fu_w;
            let sy = f32::from(union.size.height) / fu_h;
            let rects = fitted_rects
                .into_iter()
                .map(|r| {
                    Bounds::new(
                        point(
                            union.origin.x
                                + px(
                                    (f32::from(r.origin.x) - f32::from(fitted_union.origin.x)) * sx
                                ),
                            union.origin.y
                                + px(
                                    (f32::from(r.origin.y) - f32::from(fitted_union.origin.y)) * sy
                                ),
                        ),
                        size(
                            px(f32::from(r.size.width) * sx),
                            px(f32::from(r.size.height) * sy),
                        ),
                    )
                })
                .collect();
            (fitted_union, union, rects)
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
    /// Whether the stage shows the source page: chosen, held for comparison, or all there is.
    pub(super) fn scan_showing_original_with(&self, preserve_original_quality: bool) -> bool {
        if let Some(drag) = &self.scan.cutter_drag {
            return drag.original;
        }
        self.scan.drag.is_some()
            || self.scan.zone_drag.is_some()
            || preserve_original_quality
            || self.scan.compare_original_held
            || self.scan.preview_view_mode == PreviewViewMode::Original
    }

    pub(super) fn scan_showing_original(&self, options: &Options) -> bool {
        self.scan_showing_original_with(options.preserve_original_quality)
    }

    /// One-shot transition from Original to Cleaned once the opened page has settled with
    /// exact current key, final layout, and (when matched size is enabled) settled common paper
    /// size, unless the user has already acted in the workspace or holds an active gesture.
    pub(super) fn scan_maybe_auto_switch_to_cleaned(&mut self, cx: &gpui::App) -> bool {
        let Some(shown) = self.scan.shown_rendered().cloned() else {
            return false;
        };
        self.scan_auto_switch_for_preview(&shown, cx)
    }

    fn scan_auto_switch_for_preview(&mut self, shown: &Rendered, cx: &gpui::App) -> bool {
        if !self.scan.auto_switch_to_cleaned || self.scan_gesture_active(cx) {
            return false;
        }
        let Some((
            preserve_original_quality,
            match_page_size,
            current_generation,
            settled_matched_size,
        )) = self.shared().map(|shared| {
            let doc = shared.read(cx);
            (
                doc.scan.options.preserve_original_quality,
                doc.scan.options.match_page_size,
                doc.generation,
                doc.scan.has_settled_matched_size(doc.generation),
            )
        })
        else {
            return false;
        };
        if preserve_original_quality {
            return false;
        }
        if self.scan.preview_view_mode != PreviewViewMode::Original
            || self.scan.zone_editing
            || self.scan.crop_focus.is_some()
        {
            self.scan_consume_auto_switch();
            return false;
        }
        let (current_records, current_settings, check_failed) = self.scan_preview_plan(cx);
        if check_failed {
            return false;
        }
        let current_records_ptr = current_records
            .as_ref()
            .map_or(0, |records| Arc::as_ptr(records) as usize);
        if shown.key.page != self.scan.page
            || shown.key.generation != current_generation
            || self
                .shared()
                .is_none_or(|d| shown.key.edits != d.read(cx).scan_edit_generation())
            || shown.key.records != current_records_ptr
            || shown.key.settings != current_settings.as_ref()
        {
            return false;
        }
        if !shown.layout_known {
            return false;
        }
        if match_page_size && (!shown.detected || !settled_matched_size) {
            return false;
        }
        self.scan.preview_view_mode = PreviewViewMode::Cleaned;
        self.scan_consume_auto_switch();
        true
    }

    /// Records that `image` was painted on the Scan Cleanup stage (or spared from reader tile
    /// retirement while held there) so its last live owner retires its GPU texture via `drop_image`.
    pub(in crate::viewport) fn scan_note_painted_original(&mut self, image: &Arc<RenderImage>) {
        self.painted_scan_originals
            .entry(image.id)
            .or_insert_with(|| image.clone());
    }

    pub(in crate::viewport) fn scan_clear_loading_original(&mut self) -> u64 {
        let Some(held) = self.scan.preview_ui.loading_original.take() else {
            return 0;
        };
        if Arc::strong_count(&held.image) == 1 {
            image_bytes(&held.image)
        } else {
            0
        }
    }

    fn scan_loading_key(&self, cx: &gpui::App) -> Option<LoadingKey> {
        if !self.scan.open || self.scan_current_preview(cx).is_some() {
            return None;
        }
        let doc = self.shared()?.read(cx);
        let generation = doc.generation;
        let page = self.scan.page;
        let basis = self
            .scan
            .preview_ui
            .latest_raw_basis
            .clone()
            .filter(|b| b.generation == generation);
        let records = self.scan_preview_records(cx);
        let record = records.as_ref().and_then(|r| r.page(page));
        Some(LoadingKey {
            page,
            generation,
            basis,
            turn: doc.scan.options.page(page).rotation_degrees % 360,
            alternate_view: record.is_some_and(|r| r.alternate_view),
            high_dpi: raw_uses_high_dpi(&doc.scan.options, page, record),
        })
    }

    fn scan_fits_sharp(&self, image: &RenderImage) -> bool {
        let scale = self.scan.preview_ui.stage_scale_factor;
        self.scan.preview_ui.stage_bounds.is_none_or(|stage| {
            scale <= 0.0 || {
                let sz = image.size(0);
                let target = fit(stage, sz.width.0.max(1) as f32, sz.height.0.max(1) as f32);
                image_is_sharp_for(image, target, scale)
            }
        })
    }

    fn scan_note_raw_basis(&mut self, basis: &job::Basis) {
        let replaced = self
            .scan
            .preview_ui
            .latest_raw_basis
            .as_ref()
            .is_some_and(|prev| !prev.same_bytes(basis));
        if replaced {
            self.scan_drop_gestures();
            let _ = self.scan.preview.take_shown();
            let _ = self.scan.clear_caches(false, |_| false);
            let _ = self.scan_clear_loading_original();
        } else if let Some(held) = self.scan.preview_ui.loading_original.as_mut() {
            if held.key.generation != basis.generation {
                let _ = self.scan_clear_loading_original();
            } else if held.key.basis.is_none() {
                let basis_rev = basis.file_revision.as_deref().or(basis.copy_of.as_deref());
                let reader_stale = self
                    .document
                    .as_ref()
                    .filter(|d| !d.revision.is_empty())
                    .zip(basis_rev)
                    .is_some_and(|(d, rev)| d.revision.as_ref() != rev);
                if reader_stale {
                    let _ = self.scan_clear_loading_original();
                } else {
                    held.key.basis = Some(basis.clone());
                }
            }
        }
        self.scan.preview_ui.latest_raw_basis = Some(basis.clone());
    }

    fn scan_raw_basis_current(&self, basis: &job::Basis) -> bool {
        self.scan
            .preview_ui
            .latest_raw_basis
            .as_ref()
            .is_some_and(|cur| cur.same_bytes(basis))
    }

    /// Stores a completed raw original under its real `RawKey`, evicting older source bytes for
    /// the same generation and enforcing the shared `cpu_bytes / 2` ceiling.
    fn scan_store_raw(
        &mut self,
        raw_key: RawKey,
        raw: Option<Arc<RenderImage>>,
        turned: &Arc<RenderImage>,
        rotation: u16,
    ) {
        let generation = raw_key.basis.generation;
        let edition_changed = self.scan.raw_cache.entries.iter().any(|((k, _), ..)| {
            k.basis.generation == generation && !k.basis.same_bytes(&raw_key.basis)
        });
        if edition_changed {
            self.scan.raw_cache.retain(|(k, _)| {
                k.basis.generation == generation && k.basis.same_bytes(&raw_key.basis)
            });
            self.scan
                .preview_cache
                .retain(|k| k.generation != generation);
        }
        // Originals and finished previews each get half of what this host may spend on page tiles
        // in main memory.
        let limit = self.ledger.policy().cpu_bytes / 2;
        self.scan
            .cache_original(raw_key, raw, turned, rotation, limit);
    }

    /// Holds a sharp whole-page original for its complete raw identity while waiting for the
    /// engine's preview, keeping a same-page-box picture on screen until a resampled raw arrives
    /// and releasing immediately whenever the page box, rotation, or source bytes change.
    pub(super) fn scan_sync_loading_original(&mut self, cx: &gpui::App) {
        let Some(key) = self.scan_loading_key(cx) else {
            let _ = self.scan_clear_loading_original();
            return;
        };
        if self
            .scan
            .preview_ui
            .loading_original
            .as_ref()
            .is_some_and(|held| held.key.matches_target(&key))
        {
            return;
        }
        if let Some(cached) = key
            .basis
            .as_ref()
            .and_then(|basis| {
                self.scan.raw_cache.get(&(
                    RawKey {
                        basis: basis.clone(),
                        page: key.page,
                        alternate_view: key.alternate_view,
                        high_dpi: key.high_dpi,
                    },
                    key.turn,
                ))
            })
            .filter(|i| self.scan_fits_sharp(i))
        {
            let _ = self.scan_clear_loading_original();
            self.scan.preview_ui.loading_original = Some(LoadingOriginal { key, image: cached });
            return;
        }
        if self
            .scan
            .preview_ui
            .loading_original
            .as_ref()
            .is_some_and(|held| held.key.same_page_box(&key))
        {
            return;
        }
        let _ = self.scan_clear_loading_original();
        if !key.alternate_view
            && let Some(img) = self
                .scan_loading_original(key.turn, cx)
                .filter(|i| self.scan_fits_sharp(i))
        {
            self.scan.preview_ui.loading_original = Some(LoadingOriginal { key, image: img });
        }
    }

    /// Caches a completed early raw original under its real `RawKey` even when the cleaned stage
    /// was superseded (so long as its document owner, generation, and source bytes remain current),
    /// and displays it only when its complete raw identity still matches the current loading target.
    pub(super) fn scan_land_raw_original(
        &mut self,
        owner: u64,
        raw_key: RawKey,
        raw: Option<Arc<RenderImage>>,
        turned: Arc<RenderImage>,
        turn: u16,
        cx: &mut Context<Self>,
    ) {
        if !self.scan.open
            || self.shared().map(|s| {
                let d = s.read(cx);
                (d.key, d.generation)
            }) != Some((owner, raw_key.basis.generation))
            || !self.scan_raw_basis_current(&raw_key.basis)
        {
            return;
        }
        let turn = turn % 360;
        let incoming = LoadingKey {
            page: raw_key.page,
            generation: raw_key.basis.generation,
            basis: Some(raw_key.basis.clone()),
            turn,
            alternate_view: raw_key.alternate_view,
            high_dpi: raw_key.high_dpi,
        };
        self.scan_store_raw(raw_key, raw, &turned, turn);
        let Some(target) = self.scan_loading_key(cx) else {
            return;
        };
        if !incoming.matches_target(&target) {
            return;
        }
        if self
            .scan
            .preview_ui
            .loading_original
            .as_ref()
            .is_some_and(|held| {
                held.key.matches_target(&incoming) && Arc::ptr_eq(&held.image, &turned)
            })
        {
            return;
        }
        if !self.scan_fits_sharp(&turned) {
            return;
        }
        let _ = self.scan_clear_loading_original();
        self.scan.preview_ui.loading_original = Some(LoadingOriginal {
            key: incoming,
            image: turned,
        });
        cx.notify();
    }

    /// Borrows an already-rendered full-page reader tile for the opened page (never a thumbnail,
    /// and never a CropBox tile when detection selected MediaBox or the source bytes changed)
    /// so frame 0 shows the real Original immediately with no blur.
    fn scan_loading_original(&self, turn: u16, cx: &gpui::App) -> Option<Arc<RenderImage>> {
        let shared = self.shared()?.read(cx);
        let shared_gen = shared.generation;
        if self.shown_generation() != shared_gen {
            return None;
        }
        let doc = self.document.as_ref()?;
        let basis = self
            .scan
            .preview_ui
            .latest_raw_basis
            .as_ref()
            .filter(|b| b.generation == shared_gen);
        if basis
            .and_then(|b| b.file_revision.as_deref().or(b.copy_of.as_deref()))
            .is_some_and(|rev| !doc.revision.is_empty() && doc.revision.as_ref() != rev)
        {
            return None;
        }
        if self
            .scan_preview_records(cx)
            .as_ref()
            .and_then(|records| records.page(self.scan.page))
            .is_some_and(|record| record.alternate_view)
        {
            return None;
        }
        let page = self.scan.page;
        let rotation = doc
            .pages
            .get(page.saturating_sub(1) as usize)
            .map_or(turn % 360, |p| (p.rotation + turn) % 360);
        let probe = crate::tiles::TileKey {
            document: doc.id,
            revision: doc.revision.clone(),
            appearance: doc.appearance_on(page),
            page,
            rotation,
            scale: 0,
            raster: (1, 1),
            rect: [0, 0, 1, 1],
        };
        doc.tiles
            .whole_page_stand_in(&probe)
            .map(|(_, img)| img.clone())
    }

    /// Aspect size of the currently shown page from document page geometry (turned by `turn`),
    /// used to paint a clean paper sheet if no stand-in tile is cached yet on frame 0.
    fn scan_loading_paper_size(&self, turn: u16) -> (f32, f32) {
        let (w, h) = self
            .pages()
            .get(self.scan.page.saturating_sub(1) as usize)
            .map_or((612.0, 792.0), |page| page.turned_size(turn));
        (w.max(1.0) as f32, h.max(1.0) as f32)
    }

    /// A finished picture and its editable geometry must describe the same page, bytes and page box.
    pub(super) fn scan_current_preview(&self, cx: &gpui::App) -> Option<&Rendered> {
        let doc = self.shared()?.read(cx);
        let shown = self.scan.shown_rendered()?.as_ref();
        if shown.key.page != self.scan.page
            || shown.key.generation != doc.generation
            || shown.key.edits != doc.scan_edit_generation()
        {
            return None;
        }
        if let Some(source) = &shown.source {
            let records = self.scan_preview_records(cx);
            if !self.scan_raw_basis_current(&source.basis)
                || source.alternate_view
                    != records
                        .as_ref()
                        .and_then(|r| r.page(self.scan.page))
                        .is_some_and(|r| r.alternate_view)
            {
                return None;
            }
        }
        Some(shown)
    }

    /// Whether only the rest of the document can tell how the shown page is cut, and that is still
    /// being found out. Its preview is then no result, and nothing on it can be edited yet.
    pub(super) fn scan_awaits_detection(&self, cx: &gpui::App) -> bool {
        let Some(shown) = self
            .scan_current_preview(cx)
            .filter(|shown| !shown.layout_known)
        else {
            return false;
        };
        self.shared().is_some_and(|shared| {
            let document = shared.read(cx);
            let (scan, generation) = (&document.scan, document.generation);
            if scan.options.page(shown.key.page).excluded {
                false
            } else if scan.current(generation).is_some() {
                // The records are here and the preview made from them is on its way.
                self.scan
                    .shown_error(
                        shown.key.page,
                        Some(generation),
                        document.scan_edit_generation(),
                    )
                    .is_none()
            } else {
                scan.ended(generation).is_none()
            }
        })
    }

    /// Effective output mode of the currently previewed page, mirroring Stable's
    /// `previewOutputMode` (`ScanCleanupWorkspace.vue`). Returns `None` while `Auto`
    /// has not yet resolved a concrete mode for this page or in lossless mode.
    pub(super) fn scan_preview_output_mode(
        &self,
        options: &Options,
        own: &PageOverride,
        cx: &gpui::App,
    ) -> Option<OutputMode> {
        if options.preserve_original_quality {
            return None;
        }
        if let Some(mode) = own
            .output_mode_override
            .filter(|&mode| mode != OutputMode::Auto)
        {
            return Some(mode);
        }
        if options.output_mode != OutputMode::Auto {
            return Some(options.output_mode);
        }
        let detected = self.shared().and_then(|shared| {
            let doc = shared.read(cx);
            doc.scan
                .current(doc.generation)
                .and_then(|records| records.page(self.scan.page))
                .and_then(|rec| rec.recommended)
        });
        detected
            .filter(|&mode| mode != OutputMode::Auto)
            .or_else(|| {
                self.scan_current_preview(cx)
                    .and_then(|shown| shown.outputs.first().map(|o| o.mode))
                    .filter(|&mode| mode != OutputMode::Auto)
            })
    }

    /// Switches the shown page to Mixed output in one undoable edit (Stable `useMixedOutput`).
    pub(super) fn scan_use_mixed_output(&mut self, cx: &mut Context<Self>) {
        let current_page = self.scan.page;
        self.scan_edit(
            |o| {
                o.preserve_original_quality = false;
                o.edit_page(current_page, |p| {
                    p.output_mode_override = Some(OutputMode::Mixed);
                });
            },
            cx,
        );
    }

    /// Resolves whether any matched-size warning exists for the document and whether the
    /// preview banner should show on the current page (Stable `sizeReviewJump`: hidden when
    /// the sole warned page is already on screen).
    pub(super) fn scan_size_review_banner_jump(
        &self,
        options: &Options,
        cx: &gpui::App,
    ) -> (bool, Option<findings::SizeReviewJump>) {
        if !options.match_page_size {
            return (false, None);
        }
        let Some(shared) = self.shared() else {
            return (false, None);
        };
        let Some(jump) = ({
            let doc = shared.read(cx);
            doc.scan.size_warnings(doc.generation).jump()
        }) else {
            return (false, None);
        };
        let shown = !(jump.count == 1 && jump.page == self.scan.page);
        (true, shown.then_some(jump))
    }

    /// Jumps from the size-warning banner to `page`, switches to the Page tab, and activates
    /// the Needs review filter in the rail (Stable `reviewSizePage`).
    pub(super) fn scan_review_size_page(&mut self, page: u32, cx: &mut Context<Self>) {
        self.scan_select_page(page, gpui::Modifiers::default(), cx);
        self.scan.settings_tab = super::SettingsTab::Page;
        // The size it is about comes from a setting in there.
        self.scan.advanced_open = true;
        if !self.scan_rail_displayed(cx).1.is_empty() {
            self.scan.rail.needs_review_only = true;
            self.scan.rail.followed_page = 0;
        }
        cx.notify();
    }

    /// The fitted sheet and the stage it lies in, as last painted.
    fn scan_fitted(&self) -> (Bounds<Pixels>, Bounds<Pixels>) {
        let ui = &self.scan.preview_ui;
        let stage = ui
            .stage_bounds
            .or(ui.fitted)
            .unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), size(px(600.), px(600.))));
        (ui.fitted.unwrap_or(stage), stage)
    }

    /// Zooms around the middle of the stage. Fit has a place of its own.
    pub(super) fn scan_set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.scan_consume_auto_switch();
        self.scan_zoom_around(zoom, ZoomFocus::Center, cx);
        if is_fit_zoom(self.scan.zoom) {
            self.scan_rest_pan();
        }
    }

    /// Zooms keeping the point of the sheet at `focus`, or the nearest one, in place.
    fn scan_zoom_around(&mut self, zoom: f32, focus: ZoomFocus, cx: &mut Context<Self>) {
        self.scan_consume_auto_switch();
        let next = clamp_preview_zoom(zoom);
        if (next - self.scan.zoom).abs() < 1e-6 {
            return;
        }
        let (fitted, stage) = self.scan_fitted();
        let position = match focus {
            ZoomFocus::Center => stage.center(),
            ZoomFocus::Wheel(at) | ZoomFocus::DoubleClick(at) => at,
        };
        let factor = f64::from(next / self.scan.zoom);
        let (x, y) = self.scan_pan_ranges(next);
        let axis = |range: AxisRange, at: f32, middle: f32, length: f32, pan: f32, slack| {
            let (at, pan) = (f64::from((at - middle) / length.max(1.0)), f64::from(pan));
            let half = f64::from(self.scan.zoom) / 2.0;
            let at = at.clamp(pan - half, pan + half);
            let keeping = at + (pan - at) * factor;
            if matches!(focus, ZoomFocus::DoubleClick(_)) {
                // Fit can enlarge a small page. Allow fresh slack even when 100% shrinks it.
                let (low, high) = range.widened(range.excess(keeping));
                let pan = keeping.clamp(low, high);
                (pan, range.excess(pan))
            } else {
                range.zoom(keeping, slack, factor)
            }
        };
        let (middle, scan) = (fitted.center(), &self.scan);
        let (pan_x, slack_x) = axis(
            x,
            f32::from(position.x),
            f32::from(middle.x),
            f32::from(fitted.size.width),
            scan.pan.0,
            scan.pan_slack.x,
        );
        let (pan_y, slack_y) = axis(
            y,
            f32::from(position.y),
            f32::from(middle.y),
            f32::from(fitted.size.height),
            scan.pan.1,
            scan.pan_slack.y,
        );
        self.scan.zoom = next;
        self.scan.pan = (pan_x as f32, pan_y as f32);
        self.scan.pan_slack = Slack {
            x: slack_x,
            y: slack_y,
        };
        if next <= PREVIEW_ZOOM_FIT + PREVIEW_ZOOM_EPSILON {
            self.scan.preview_ui.pan_drag = None;
        }
        self.record(json!({"event": "scan-zoom", "zoom": next}));
        cx.notify();
    }

    /// Back into the normal range: another page or Fit has a place of its own.
    pub(super) fn scan_rest_pan(&mut self) {
        self.scan.pan = clamp_preview_pan(self.scan.zoom, self.scan.pan);
        self.scan.pan_slack = Slack::default();
    }

    fn scan_pan_ranges(&self, zoom: f32) -> (AxisRange, AxisRange) {
        let (fitted, stage) = self.scan_fitted();
        let (x, mut y) = preview_pan_ranges(fitted, stage, zoom);
        // Toolbar clearance is legal pan, never zoom slack.
        if self.scan.zone_editing {
            let covered = self.scan.preview_ui.zone_bottom + px(8.) - fitted.top();
            let extra = f64::from(f32::from(covered) / f32::from(fitted.size.height).max(1.));
            y.max = y.widened(extra.max(0.)).1;
        }
        (x, y)
    }

    fn scan_pan_to(&mut self, pan: (f32, f32), cx: &mut Context<Self>) {
        self.scan_consume_auto_switch();
        let (x, y) = self.scan_pan_ranges(self.scan.zoom);
        let (was, slack) = (self.scan.pan, self.scan.pan_slack);
        let (pan_x, slack_x) = x.scroll(was.0.into(), pan.0.into(), slack.x);
        let (pan_y, slack_y) = y.scroll(was.1.into(), pan.1.into(), slack.y);
        self.scan.pan_slack = Slack {
            x: slack_x,
            y: slack_y,
        };
        let next = (pan_x as f32, pan_y as f32);
        if next != was {
            self.scan.pan = next;
            cx.notify();
        }
    }

    /// Pans the least that shows all of `area`, or fills the stage with it when it is larger.
    pub(super) fn scan_pan_into_view(&mut self, area: Bounds<Pixels>, cx: &mut Context<Self>) {
        let (fitted, stage) = self.scan_fitted();
        let shift = |start: Pixels, end: Pixels, length: Pixels| {
            let (start, end) = (f32::from(start), f32::from(end));
            0f32.clamp(start.min(end), start.max(end)) / f32::from(length).max(1.0)
        };
        let dx = shift(
            stage.left() - area.left(),
            stage.right() - area.right(),
            fitted.size.width,
        );
        let dy = shift(
            stage.top() - area.top(),
            stage.bottom() - area.bottom(),
            fitted.size.height,
        );
        self.scan_pan_to((self.scan.pan.0 + dx, self.scan.pan.1 + dy), cx);
    }

    fn scan_measure_fit(
        &mut self,
        stage: Bounds<Pixels>,
        fitted: Bounds<Pixels>,
        height: f32,
        cx: &mut Context<Self>,
    ) {
        let ui = &mut self.scan.preview_ui;
        ui.stage_bounds = Some(stage);
        ui.fitted = Some(fitted);
        // The spread shares one scale. Its height is the taller sheet's, without the gutter.
        let scale = if height > 0.0 {
            f32::from(fitted.size.height) / height
        } else {
            0.0
        };
        if ui.fit_scale != scale {
            ui.fit_scale = scale;
            if !is_fit_zoom(self.scan.zoom) {
                cx.notify();
            }
        }
    }

    fn scan_toggle_zoom(&mut self, pointer: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        self.scan_consume_auto_switch();
        if !is_fit_zoom(self.scan.zoom) {
            self.scan_set_zoom(PREVIEW_ZOOM_FIT, cx);
        } else if self.scan.preview_ui.fit_scale > 0.0 {
            let actual = self.scan.preview_ui.fit_scale.recip();
            if let Some(pointer) = pointer {
                self.scan_zoom_around(actual, ZoomFocus::DoubleClick(pointer), cx);
            } else {
                self.scan_set_zoom(actual, cx);
            }
        }
    }

    pub(super) fn scan_start_pan(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if self.scan.zoom <= PREVIEW_ZOOM_FIT + PREVIEW_ZOOM_EPSILON {
            return;
        }
        self.scan_consume_auto_switch();
        self.scan.preview_ui.pan_drag = Some(PanDrag {
            start: pos,
            start_pan: self.scan.pan,
            start_slack: self.scan.pan_slack,
        });
        cx.notify();
    }

    pub(super) fn scan_move_pan(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.scan.preview_ui.pan_drag else {
            return false;
        };
        let fitted = self.scan_fitted().0.size;
        let dx = f32::from(pos.x - drag.start.x) / f32::from(fitted.width).max(1.0);
        let dy = f32::from(pos.y - drag.start.y) / f32::from(fitted.height).max(1.0);
        self.scan_pan_to((drag.start_pan.0 + dx, drag.start_pan.1 + dy), cx);
        true
    }

    fn scan_finish_pan(&mut self, cx: &mut Context<Self>) {
        if self.scan.preview_ui.pan_drag.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn scan_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        self.scan_consume_auto_switch();
        let delta = super::super::wheel::pixel_delta(event.delta);
        let (dx, dy) = (f64::from(f32::from(delta.x)), f64::from(f32::from(delta.y)));
        match super::super::wheel::intent(event.modifiers, cfg!(target_os = "macos")) {
            super::super::wheel::Intent::Zoom { rate } => {
                if dy.abs() > 0.0 {
                    let factor = (dy * rate).exp() as f32;
                    self.scan_zoom_around(
                        self.scan.zoom * factor,
                        ZoomFocus::Wheel(event.position),
                        cx,
                    );
                }
                return;
            }
            super::super::wheel::Intent::Scroll => {}
        }
        let fitted = self.scan_fitted().0.size;
        self.scan_pan_to(
            (
                self.scan.pan.0 + (dx as f32) / f32::from(fitted.width).max(1.0),
                self.scan.pan.1 + (dy as f32) / f32::from(fitted.height).max(1.0),
            ),
            cx,
        );
    }

    /// Asks for the preview the workspace needs now: reuses cached previews and raw originals
    /// (PR-S13), retires any pending preview when returning to a shown/cached one (§7 B6), and
    /// schedules zoomed high-DPI detail tiles over the retained base (PR-S12).
    pub(super) fn scan_refresh_preview(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        // Detection prepares the base on the file lane. While it is being
        // copied, the original already held by the view remains available.
        let doc = shared.read(cx);
        if doc.edits.is_some()
            && !doc.scan_base_ready()
            && doc.scan.current(doc.generation).is_none()
        {
            self.scan.retire_pending();
            return;
        }
        let (records, settings, _) = self.scan_preview_plan(cx);
        let generation = shared.read(cx).generation;
        let edits = shared.read(cx).scan_edit_generation();
        let records_ptr = records.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize);
        if self.scan_dragging()
            && self.scan.shown_rendered().is_some()
            && self.scan_current_preview(cx).is_none()
        {
            self.scan_drop_gestures();
        }
        self.scan.measured = self
            .scan_preview_records(cx)
            .as_ref()
            .and_then(|records| records.page(self.scan.page))
            .map(|record| (record.rotation, record.content.clone()));
        self.scan
            .raw_cache
            .retain(|(k, _)| k.basis.generation == generation);
        self.scan
            .preview_cache
            .retain(|k| k.generation == generation && k.edits == edits);

        if self.scan.preview.shown_entry().is_some_and(|((k, _), s)| {
            k.page == self.scan.page
                && k.generation == generation
                && k.edits == edits
                && k.records == records_ptr
                && k.settings == settings.as_ref()
                && s.error.is_none()
        }) {
            self.scan.retire_pending();
            self.scan_refresh_detail(cx);
            return;
        }
        let key = Key {
            edits,
            page: self.scan.page,
            settings: settings.to_string(),
            records: records_ptr,
            generation,
        };
        if self.scan.satisfy_or_keep_preview(&key) {
            self.scan_refresh_detail(cx);
            return;
        }
        let stop = Stop::default();
        let cancel_stop = stop.clone();
        let options = shared.read(cx).scan.options.clone();
        let review_sig = job::matched_size_signature(&options);
        let owner = shared.read(cx).key;
        let kept_key = (key.clone(), self.scan.preview_retry);
        let shared_prepare = shared.clone();
        let shared_map = shared;
        let records_prepare = records.clone();
        let options_prepare = options.clone();
        let run = stop;
        let delay = (self.scan_current_preview(cx).is_some()
            || shared_map.read(cx).edits.is_none())
        .then_some(SETTLE);
        let early_turn = options.page(self.scan.page).rotation_degrees % 360;
        let (raw_tx, raw_rx) = futures::channel::oneshot::channel::<EarlyRaw>();
        // Keep this sender last in both tuples. Even when Kept discards a cancelled
        // task, its input/result images are released before the receiver wakes.
        let (finished, completion) = futures::channel::oneshot::channel::<()>();
        let started = self.scan.preview.load_staged(
            kept_key,
            delay,
            Some(Box::new(move || cancel_stop.stop())),
            cx,
            |viewer| Some(&mut viewer.scan.preview),
            move |viewer, (key, _), cx| {
                let Some((basis, lease, snapshot)) = shared_prepare
                    .read(cx)
                    .scan_preview_input(key.edits)
                    .filter(|(basis, _, _)| basis.generation == key.generation)
                else {
                    viewer.record(json!({"event": "scan-preview-failed", "page": key.page,
                        "code": "missing-source"}));
                    return crate::ui::kept::Stage::Ready(ScanPreview {
                        rendered: viewer.scan.shown_rendered().cloned(),
                        error: Some((
                            "missing-source".to_owned(),
                            "scanCleanup.preview.unavailable",
                        )),
                    });
                };
                let page = key.page;
                let raw_key =
                    raw_cache_key(&basis, &options_prepare, records_prepare.as_deref(), page);
                viewer.scan_note_raw_basis(&raw_key.basis);
                let (cached_raw, cached_turned) = viewer.scan.raw_candidates(&raw_key);
                crate::ui::kept::Stage::Read((
                    basis,
                    (lease, snapshot),
                    raw_key,
                    cached_raw,
                    cached_turned,
                    page,
                    finished,
                ))
            },
            move |(
                basis,
                (lease, snapshot),
                raw_key,
                cached_raw,
                mut cached_turned,
                page,
                finished,
            )| {
                let mut reused_raw = cached_raw.is_some() || !cached_turned.is_empty();
                let res = (|| {
                    let base = lease
                        .pin(|| !run.stopped())
                        .map_err(|error| (!run.stopped()).then_some(error))?;
                    let basis = basis.on_base(base.path());
                    let supervisor = jobs::app().map_err(|error| {
                        Some(crate::engine::Error::new("start", error.to_string()))
                    })?;
                    let request = job::PreviewRequest {
                        basis: &basis,
                        options: &options,
                        records: records.as_deref(),
                        page,
                        detail: None,
                        edited: None,
                    };
                    let mut raw = cached_raw;
                    if raw.is_none() && cached_turned.is_empty() {
                        raw = Some(image_of(
                            job::preview_raw(&supervisor, owner, &request, &run)?,
                            0,
                        ));
                    }
                    if let Some(early) =
                        resolve_turned_original(&mut cached_turned, raw.as_ref(), early_turn)
                    {
                        let _ = raw_tx.send(EarlyRaw {
                            owner,
                            raw_key: raw_key.clone(),
                            raw: raw.clone(),
                            turned: early,
                            turn: early_turn,
                        });
                    }
                    let edited = snapshot
                        .scan_copy(&base, &run)
                        .map_err(|error| (!run.stopped()).then_some(error))?;
                    let request = job::PreviewRequest {
                        edited: Some((&edited.path, &snapshot.edited_pages())),
                        ..request
                    };
                    let cleaned = job::preview_cleaned(&supervisor, owner, &request, &run)?;
                    let rotation = cleaned.page_metadata["rotationDegrees"]
                        .as_u64()
                        .unwrap_or(0) as u16
                        % 360;
                    let (raw, turned) = if let Some(turned) =
                        resolve_turned_original(&mut cached_turned, raw.as_ref(), rotation)
                    {
                        (raw, turned)
                    } else {
                        reused_raw = false;
                        let raw =
                            image_of(job::preview_raw(&supervisor, owner, &request, &run)?, 0);
                        let turned = turned_image(&raw, rotation);
                        (Some(raw), turned)
                    };
                    drop(lease);
                    Ok::<_, Option<crate::engine::Error>>((raw, turned, rotation, cleaned))
                })();
                (raw_key, reused_raw, res, finished)
            },
            move |viewer, (key, _), (raw_key, reused_raw, rendered, _finished), cx| {
                if shared_map.read(cx).generation != key.generation
                    || shared_map.read(cx).scan_edit_generation() != key.edits
                {
                    return None;
                }
                let page = key.page;
                match rendered {
                    Ok((raw, turned, rotation, cleaned)) => {
                        let _ = viewer.scan_clear_loading_original();
                        viewer.scan_store_raw(raw_key.clone(), raw, &turned, rotation);
                        let limit = viewer.ledger.policy().cpu_bytes / 2;
                        if let Some(size_review) = cleaned.matched_size_review {
                            shared_map.update(cx, |document, cx| {
                                if document.scan.record_matched_size_review(
                                    generation,
                                    review_sig,
                                    size_review,
                                ) {
                                    cx.notify();
                                }
                            });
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
                        let mut built = Rendered::from_turned_parts(
                            key.clone(),
                            turned,
                            rotation,
                            &cleaned.page_metadata,
                            cleaned.outputs,
                            cleaned.detected,
                        );
                        built.source = Some(raw_key);
                        let built = Arc::new(built);
                        viewer.scan.preview_cache.insert(
                            key.clone(),
                            built.clone(),
                            built.bytes(),
                            limit,
                        );
                        viewer.scan.clear_detail();
                        viewer.scan_auto_switch_for_preview(&built, cx);
                        Some(ScanPreview {
                            rendered: Some(built),
                            error: None,
                        })
                    }
                    Err(None) => None,
                    Err(Some(error)) => {
                        viewer.record(json!({"event": "scan-preview-failed", "page": page,
                            "code": error.code}));
                        Some(ScanPreview {
                            rendered: viewer.scan.shown_rendered().cloned(),
                            error: Some((
                                error.message.clone(),
                                crate::workspace::document::scan_failure(
                                    &error,
                                    &shared_map.read(cx).scan.options,
                                ),
                            )),
                        })
                    }
                }
            },
        );
        if started {
            Self::scan_receive_original(raw_rx, completion, cx);
        }
    }

    fn scan_receive_original(
        raw_rx: futures::channel::oneshot::Receiver<EarlyRaw>,
        completion: futures::channel::oneshot::Receiver<()>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |viewer, cx| {
            if let Ok(early) = raw_rx.await {
                let _ = viewer.update(cx, |viewer, cx| {
                    viewer.scan_land_raw_original(
                        early.owner,
                        early.raw_key,
                        early.raw,
                        early.turned,
                        early.turn,
                        cx,
                    );
                });
            }
            let _ = completion.await;
            let _ = viewer.update(cx, |viewer, cx| {
                if !viewer.pane_visible {
                    let images = viewer.drain_unused_scan_originals().collect();
                    viewer.drop_on_owner_window(images, cx);
                } else if viewer
                    .painted_scan_originals
                    .values()
                    .any(|image| Arc::strong_count(image) == 1)
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Requests sharper detail tiles over the retained base preview whenever the screen displays
    /// a cleaned picture at more device pixels than the base raster contains (scale factor counts).
    pub(super) fn scan_refresh_detail(&mut self, cx: &mut Context<Self>) {
        if self.scan.compare_original_held
            || self.scan.preview.is_waiting()
            || self.scan.preview_ui.pan_drag.is_some()
            || self.scan.drag.is_some()
            || self.scan.cutter_drag.is_some()
            || self.scan.placement_drag.is_some()
        {
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let options = shared.read(cx).scan.options.clone();
        if options.preserve_original_quality
            || self.scan.preview_view_mode == PreviewViewMode::Original
        {
            if options.preserve_original_quality {
                self.scan.clear_detail();
            }
            return;
        }
        let Some(shown) = self.scan_current_preview(cx) else {
            self.scan.clear_detail();
            return;
        };
        if shown.outputs.is_empty() {
            return;
        }
        let Some(stage) = self.scan.preview_ui.stage_bounds else {
            return;
        };
        let scale_factor = self.scan.preview_ui.stage_scale_factor;
        let needed = detail_viewports_needed(
            stage,
            scale_factor,
            &shown.outputs,
            &self.scan.output_bounds,
        );
        if needed.is_empty() {
            if self.scan.detail.is_waiting() || self.scan.detail.shown().is_some() {
                self.scan.clear_detail();
            }
            return;
        }
        let detail_key = DetailKey {
            base: shown.key.clone(),
            viewports: needed.iter().map(|&(half, q, _)| (half, q)).collect(),
        };
        if self.scan.detail.shown_key() == Some(&detail_key) {
            self.scan.retire_detail();
            return;
        }
        if self.scan.detail.wanted_key() == Some(&detail_key) {
            return;
        }
        let records = {
            let doc = shared.read(cx);
            doc.scan.current(doc.generation).cloned()
        };
        let detected_mode = records
            .as_deref()
            .and_then(|r| r.page(shown.key.page))
            .and_then(|p| p.recommended);
        let detail_req = detail_request_payload(shown, &options, detected_mode, &needed);
        let owner = shared.read(cx).key;
        let page = shown.key.page;
        let stop = Stop::default();
        let cancel_stop = stop.clone();
        let run = stop;
        self.scan.detail.load_staged(
            detail_key,
            Some(DETAIL_SETTLE),
            Some(Box::new(move || cancel_stop.stop())),
            cx,
            |viewer| Some(&mut viewer.scan.detail),
            move |_, key, cx| {
                let Some((basis, lease, snapshot)) = shared.read(cx).scan_preview_input(key.base.edits)
                    .filter(|(basis, _, _)| basis.generation == key.base.generation)
                else {
                    return crate::ui::kept::Stage::Ready(None);
                };
                crate::ui::kept::Stage::Read((basis, lease, snapshot))
            },
            move |(basis, lease, snapshot)| {
                let base = lease.pin(|| !run.stopped()).map_err(|error| {
                    (!run.stopped()).then_some(error)
                })?;
                let basis = basis.on_base(base.path());
                let supervisor = jobs::app().map_err(|error| {
                    Some(crate::engine::Error::new("start", error.to_string()))
                })?;
                let edited = snapshot.scan_copy(&base, &run).map_err(|error| (!run.stopped()).then_some(error))?;
                let request = job::PreviewRequest {
                    basis: &basis,
                    options: &options,
                    records: records.as_deref(),
                    page,
                    detail: Some(&detail_req),
                    edited: Some((&edited.path, &snapshot.edited_pages())),
                };
                let cleaned = job::preview_cleaned(&supervisor, owner, &request, &run);
                drop(lease);
                cleaned
            },
            move |viewer, _, rendered, _| match rendered {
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
                        Some(None)
                    } else {
                        viewer.record(json!({"event": "scan-detail-tile", "page": page, "tiles": tiles.len()}));
                        Some(Some(tiles))
                    }
                }
                Err(None) => None,
                Err(Some(_)) => Some(None),
            },
        );
    }

    /// Compact floating zoom and zone-editing controls anchored at the lower middle of the stage.
    /// The stage reserves bottom padding so Fit zoom never places page pixels behind this group.
    fn scan_stage_controls(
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
        let palette = crate::ui::contrast::palette(dark);
        let field_border: Hsla = rgba(palette.field_border).into();
        let entity = cx.entity();
        let control_h = (tokens::CONTROL_HEIGHT_SM * scale).round();
        let inner_h = (control_h - 4.0).max(20.0);
        let icon_sm = (tokens::CONTROL_ICON_SM * scale).round();
        let at_fit = is_fit_zoom(self.scan.zoom);
        let can_zoom_out = self.scan.zoom > PREVIEW_ZOOM_MIN + PREVIEW_ZOOM_EPSILON;
        let can_zoom_in = self.scan.zoom < PREVIEW_ZOOM_MAX - PREVIEW_ZOOM_EPSILON;
        let zoom_label = if at_fit || self.scan.preview_ui.fit_scale <= 0.0 {
            strings.text("scanCleanup.preview.zoomFit").to_owned()
        } else {
            fill(
                strings.text("scanCleanup.preview.zoomValue"),
                &[(
                    "zoom",
                    (self.scan.zoom * self.scan.preview_ui.fit_scale * 100.0)
                        .round()
                        .to_string(),
                )],
            )
        };
        let toggle_zoom_label = fill(
            strings.text("scanCleanup.preview.toggleZoom"),
            &[("zoom", zoom_label.clone())],
        );
        let theme_copy = *theme;

        let zoom_out_entity = entity.clone();
        let zoom_in_entity = entity.clone();
        let zoom_group = div()
            .id("scan-preview-zoom-group")
            .role(Role::Group)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.preview.zoomControls").to_owned(),
            ))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(tokens::SPACE_2XS * scale))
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
                        .states(theme.raised)
                        .disabled(!can_zoom_out)
                        .on_click(move |_, _, cx| {
                            zoom_out_entity.update(cx, |viewer, cx| {
                                viewer.scan_set_zoom(step_preview_zoom(viewer.scan.zoom, -1), cx);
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
                    .min_w(px(46.0 * scale))
                    .h(px(inner_h))
                    .px(px(tokens::SPACE_SM * scale))
                    .rounded(px(tokens::RADIUS_XS * scale))
                    .font(font(tokens::FONT_MONO[0]))
                    .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                    .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                    .text_color(theme.text)
                    .whitespace_nowrap()
                    .app_tooltip(toggle_zoom_label, "")
                    .keyboard_control(theme_copy)
                    .control_states(theme_copy.raised, false)
                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                        window.prevent_default();
                    })
                    .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                        viewer.scan_toggle_zoom(None, cx);
                    }))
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
                        .states(theme.raised)
                        .disabled(!can_zoom_in)
                        .on_click(move |_, _, cx| {
                            zoom_in_entity.update(cx, |viewer, cx| {
                                viewer.scan_set_zoom(step_preview_zoom(viewer.scan.zoom, 1), cx);
                            });
                        }),
                    ),
            );

        let zone_entity = entity.clone();
        let wait = self.scan_geometry_wait(cx);
        let zone_toggle = IconButton::new(
            "scan-preview-zone-toggle",
            "ph:bounding-box",
            strings.text("scanCleanup.zones.toggle").to_owned(),
        )
        .tooltip_text(strings.text("scanCleanup.zones.toggleHint").to_owned())
        .pressed(self.scan.zone_editing)
        .states(theme.raised)
        .size(px(inner_h))
        .icon_size(px(icon_sm))
        .disabled(options.preserve_original_quality || running || wait.is_some())
        .disabled_reason(wait.unwrap_or_default())
        .on_click(move |_, _, cx| {
            zone_entity.update(cx, |viewer, cx| {
                viewer.scan_consume_auto_switch();
                viewer.scan.zone_editing = !viewer.scan.zone_editing;
                if viewer.scan.zone_editing {
                    if viewer.scan.zone_mode == ZoneToolMode::Off {
                        viewer.scan.zone_mode = ZoneToolMode::Picture;
                    }
                    viewer.scan.preview_view_mode = PreviewViewMode::Original;
                    viewer.scan.crop_focus = None;
                    viewer.scan.compare_original_held = false;
                } else {
                    viewer.scan_close_zones();
                }
                cx.notify();
            });
        });

        let divider = || {
            div()
                .flex_none()
                .w(px(1.0))
                .h(px(16.0 * scale))
                .mx(px(tokens::SPACE_2XS * scale))
                .bg(theme.border)
        };

        let mut pill = div()
            .id("scan-stage-controls")
            .debug_selector(|| "scan-stage-controls".into())
            .role(Role::Toolbar)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.preview.zoomControls").to_owned(),
            ))
            .occlude()
            .flex()
            .flex_none()
            .items_center()
            .h(px(control_h))
            .px(px(tokens::SPACE_2XS * scale))
            .gap(px(tokens::SPACE_2XS * scale))
            .rounded(px(tokens::RADIUS_MD * scale))
            .border_1()
            .border_color(field_border)
            .bg(theme.chrome)
            .shadow_sm()
            .child(zoom_group)
            .child(divider())
            .child(zone_toggle);

        if self.scan.compare_original_held && !options.preserve_original_quality {
            pill = pill.child(divider()).child(
                div().px(px(tokens::SPACE_2XS * scale)).child(
                    Badge::new(strings.text("scanCleanup.preview.original").to_owned())
                        .tone(BadgeTone::Primary)
                        .variant(BadgeVariant::Soft)
                        .size(BadgeSize::Sm),
                ),
            );
        }

        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(10.0 * scale))
            .flex()
            .justify_center()
            .child(pill)
            .into_any_element()
    }

    pub(super) fn scan_close_zones(&mut self) {
        self.scan.zone_editing = false;
        self.scan.zone_mode = ZoneToolMode::Off;
        self.scan.selected_zone = None;
        self.scan.zone_drag = None;
        self.scan_rest_pan();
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
        let palette = crate::ui::contrast::palette(dark);
        let field_border: Hsla = rgba(palette.field_border).into();
        let entity = cx.entity();
        let theme_copy = *theme;
        let control_h = (tokens::CONTROL_HEIGHT_SM * scale).round();
        let icon_sm = (tokens::CONTROL_ICON_SM * scale).round();

        let active_tool = match self.scan.zone_mode {
            ZoneToolMode::Fill => ZoneToolMode::Fill,
            ZoneToolMode::Picture | ZoneToolMode::Off => ZoneToolMode::Picture,
        };
        let selected = self.scan_selected_zone(cx);
        let selected_picture_layer = match selected {
            Some((ZoneKind::Picture, idx)) => own.manual_zones.picture.get(idx).map(|z| z.layer),
            _ => None,
        };
        let preview_output = self.scan_preview_output_mode(options, own, cx);
        let needs_mixed_note = preview_output.is_some_and(|mode| mode != OutputMode::Mixed);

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

        let mut left_controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .min_w_0()
            .gap(px(tokens::SPACE_3XL * scale))
            .child(kind_control);

        if let Some(active_layer) = selected_picture_layer {
            let layer_label = strings
                .text("scanCleanup.zones.advanced.layerLabel")
                .to_owned();
            let layer_value = strings.text(zone_layer_key(active_layer)).to_owned();
            left_controls = left_controls.child(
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
                    .cursor_default()
                    .app_tooltip(layer_label, "")
                    .when(!running, |el| {
                        el.keyboard_control(theme_copy)
                            .control_states(theme_copy.raised, false)
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default();
                            })
                            .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                                let next = next_picture_layer(active_layer);
                                viewer.scan.zone_layer = next;
                                if let Some((ZoneKind::Picture, idx)) =
                                    viewer.scan_selected_zone(cx)
                                {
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
                                    viewer.scan_select_zone(ZoneKind::Picture, idx, cx);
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

        let mut right_controls = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(tokens::SPACE_SM * scale));
        if selected.is_some() {
            let del_entity = entity.clone();
            right_controls = right_controls.child(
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
                    del_entity.update(cx, |viewer, cx| viewer.scan_delete_zone(cx));
                }),
            );
        }

        let close_entity = entity.clone();
        right_controls = right_controls.child(
            IconButton::new(
                "scan-zone-close",
                "ph:x",
                strings.text("common.close").to_owned(),
            )
            .size(px(control_h))
            .icon_size(px(icon_sm))
            .on_click(move |_, _, cx| {
                close_entity.update(cx, |viewer, cx| {
                    viewer.scan_close_zones();
                    cx.notify();
                });
            }),
        );

        let top_row = div()
            .flex()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .gap(px(tokens::SPACE_3XL * scale))
            .child(left_controls)
            .child(right_controls);

        let message_row: Option<AnyElement> = if needs_mixed_note {
            Some(
                div()
                    .id("scan-zone-message")
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap_x(px(tokens::SPACE_SM * scale))
                    .gap_y(px(tokens::SPACE_3XS * scale))
                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                    .line_height(relative(tokens::LINE_HEIGHT_BODY))
                    .text_color(theme.muted)
                    .child(
                        div()
                            .id("scan-zone-use-mixed")
                            .role(Role::Button)
                            .aria_label(SharedString::from(
                                strings.text("scanCleanup.zones.switchPage").to_owned(),
                            ))
                            .min_w_0()
                            .px(px(tokens::SPACE_SM * scale))
                            .py(px(tokens::SPACE_3XS * scale))
                            .rounded(px(tokens::RADIUS_XS))
                            .text_color(theme.primary)
                            .font_weight(FontWeight::MEDIUM)
                            .whitespace_normal()
                            .cursor_default()
                            .when(!running, |el| {
                                el.keyboard_control(theme_copy)
                                    .control_states(theme_copy.raised, false)
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                        if let Some(focus) = viewer.scan.focus.clone() {
                                            window.focus(&focus, cx);
                                        }
                                        viewer.scan_use_mixed_output(cx);
                                    }))
                            })
                            .when(running, |el| el.opacity(tokens::OPACITY_DISABLED))
                            .child(strings.text("scanCleanup.zones.switchPage").to_owned()),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        div()
            .id("scan-zone-controls")
            .debug_selector(|| "scan-zone-controls".into())
            .absolute()
            .top_0()
            .left_0()
            .occlude()
            .role(Role::Group)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.zones.controlsLabel").to_owned(),
            ))
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(px(tokens::SPACE_SM * scale))
            .px(px(tokens::SPACE_9XL * scale))
            .py(px(tokens::SPACE_SM * scale))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(tokens::SPACE_SM * scale))
                    .child(
                        crate::ui::panel::title(theme, scale)
                            .child(strings.text("scanCleanup.zones.areas").to_owned()),
                    )
                    .child(
                        div()
                            .text_size(px(tokens::TEXT_SIZE_CAPTION * scale))
                            .text_color(theme.text)
                            .child(strings.text("scanCleanup.zones.drawArea").to_owned()),
                    ),
            )
            .child(top_row)
            .children(message_row)
            .into_any_element()
    }

    fn scan_size_review_banner(
        &self,
        theme: &Theme,
        jump: findings::SizeReviewJump,
        running: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let dark = active.dark;
        let scale = active.scale();
        let strings = &active.strings;
        let palette = crate::ui::contrast::palette(dark);
        let amber: Hsla = rgba(palette.warning_ink).into();
        let field_border: Hsla = rgba(palette.field_border).into();
        let (message, action_label) = findings::size_review_jump_text(&jump, strings);
        let target_page = jump.page;
        let theme_copy = *theme;

        div()
            .id("scan-size-review-banner")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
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
            .bg(theme.chrome)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(amber.opacity(if dark { 0.14 } else { 0.10 })),
            )
            .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
            .text_color(theme.text)
            .child(
                svg()
                    .path("ph:warning")
                    .size(px(tokens::ICON_SIZE_XS * scale))
                    .flex_none()
                    .text_color(amber),
            )
            .child(
                div()
                    .id("scan-size-review-message")
                    .message(Voice::Status, message.clone())
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .child(message),
            )
            .child(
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
                    .cursor_default()
                    .when(!running, |el| {
                        el.keyboard_control(theme_copy)
                            .control_states(theme_copy.raised, false)
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default();
                            })
                            .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                                viewer.scan_review_size_page(target_page, cx);
                            }))
                    })
                    .when(running, |el| el.opacity(tokens::OPACITY_DISABLED))
                    .child(action_label),
            )
            .into_any_element()
    }

    /// Show the unmasked source while detection decides how to cut it. The stage
    /// reports progress in the reserved space above the picture.
    fn scan_detecting_stage(&self, shown: &Rendered, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        let image = shown.original.clone();
        let image_note = image.clone();
        let (width, height) = (shown.turned.0 as f32, shown.turned.1 as f32);
        let (zoom, pan) = (self.scan.zoom, self.scan.pan);
        div()
            .id("scan-detecting")
            .debug_selector(|| "scan-detecting".into())
            .relative()
            .flex_1()
            .min_w_0()
            .size_full()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let unzoomed = fit(bounds, width, height);
                        let scale_factor = window.scale_factor();
                        entity.update(cx, |viewer, _| {
                            viewer.scan_note_painted_original(&image_note);
                            let ui = &mut viewer.scan.preview_ui;
                            ui.stage_bounds = Some(bounds);
                            ui.fitted = Some(unzoomed);
                            ui.stage_scale_factor = scale_factor;
                            ui.cleaned_cutter = None;
                            viewer.scan.output_bounds.clear();
                        });
                        zoomed_bounds(unzoomed, zoom, pan)
                    },
                    move |_, fitted, window, _| {
                        paint_paper(window, fitted, zoom);
                        let _ =
                            window.paint_image(fitted, fitted, Default::default(), image, 0, false);
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    pub(super) fn scan_preview(
        &self,
        theme: &Theme,
        crop_focus: Option<Half>,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        let active = &cx.global::<Settings>().active;
        let scale = active.scale();
        let strings = active.strings.clone();
        let palette = crate::ui::contrast::palette(active.dark);
        let amber: Hsla = rgba(palette.warning_ink).into();
        let field_border: Hsla = rgba(palette.field_border).into();
        let page = self.scan.page;
        let generation = self.shared().map(|shared| shared.read(cx).generation);
        let shown = self.scan_current_preview(cx);
        let options = self.scan_options(cx);
        let own = options.page(page);
        let running = self.scan_run_in_progress(cx);
        let wait = self.scan_geometry_wait(cx);
        // The view stays the reader's while the tools on the picture wait.
        let held = running || wait.is_some();
        let waiting_shown = self.scan.preview.waiting_shown();
        let edit_generation = self
            .shared()
            .map_or(0, |shared| shared.read(cx).scan_edit_generation());
        let current_error = self.scan.shown_error(page, generation, edit_generation);
        let failure_key = current_error
            .as_ref()
            .map_or("scanCleanup.preview.unavailable", |(_, label)| *label);
        let showing_original = self.scan_showing_original(&options);
        let can_pan = self.scan.zoom > PREVIEW_ZOOM_FIT + PREVIEW_ZOOM_EPSILON;
        let is_panning = self.scan.preview_ui.pan_drag.is_some();
        let overlay_colors = OverlayColors {
            primary: theme.primary,
            info: theme.info,
            warning: amber,
            chrome: theme.chrome,
            page: theme.page,
        };
        let theme_copy = *theme;
        let awaits_detection = self.scan_awaits_detection(cx);
        let detecting_text = fill(
            strings.text("scanCleanup.pages.detectionPending"),
            &[("page", page.to_string())],
        );

        let checking = awaits_detection
            || (shown.is_none()
                && current_error.is_none()
                && self.shared().is_some_and(|shared| {
                    let doc = shared.read(cx);
                    doc.scan.detecting.is_some()
                        && doc
                            .scan
                            .current(doc.generation)
                            .and_then(|r| r.page(page))
                            .is_none()
                }));
        let stage_controls = self.scan_stage_controls(theme, &options, running, cx);
        let stage_bottom_pad = (tokens::CONTROL_HEIGHT_SM + 20.0) * scale;
        let zone_bar = (self.scan.zone_editing && !options.preserve_original_quality)
            .then(|| self.scan_zone_editor_bar(theme, &options, &own, held, cx));
        let (reserve_size_banner, size_banner_jump) =
            self.scan_size_review_banner_jump(&options, cx);
        let size_banner =
            size_banner_jump.map(|jump| self.scan_size_review_banner(theme, jump, running, cx));

        let mut shaded_crop = false;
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
                    .message(Voice::Status, msg.clone())
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .p(px(tokens::SPACE_12XL * scale))
                    .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                    .text_color(theme.muted)
                    .child(msg)
                    .into_any_element()
            } else if awaits_detection && !showing_original {
                self.scan_detecting_stage(shown, cx)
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
                            focused: crop_focus == Some(output.half)
                                || self.scan_box_handle_focused(output.half, window),
                        })
                    })
                    .collect();
                let current_record = self.scan_page_record(cx);
                let rotation_matches = self.scan_geometry_matches(&own, cx);
                let cutter_paint = (rotation_matches && !awaits_detection)
                    .then(|| {
                        let state = CutterState {
                            dragging: self.scan.cutter_drag.as_ref().is_some_and(|d| d.moved),
                            focused: self.scan_cutter_handle_focused(window),
                            quiet: false,
                        };
                        self.scan_cutter_x(Some(shown), &own, current_record.as_ref())
                            .map(|x| (x, state))
                    })
                    .flatten();
                let selected = self.scan_selected_zone(cx);
                let live_zone_area = |kind: ZoneKind, idx: usize, fallback: Area| {
                    self.scan
                        .zone_drag
                        .as_ref()
                        .filter(|d| {
                            d.kind == kind
                                && matches!(
                                    d.mode,
                                    ZoneDragMode::Move { index, .. }
                                        | ZoneDragMode::Resize { index, .. }
                                        if index == idx
                                )
                        })
                        .map_or(fallback, zone_drag_area)
                };
                let mut zones_paint: Vec<ZoneOverlay> = Vec::new();
                if rotation_matches && !awaits_detection {
                    for (idx, zone) in own.manual_zones.picture.iter().enumerate() {
                        if zone.polygon.rotation_degrees != shown.rotation {
                            continue;
                        }
                        if let Some((zx, zy, zw, zh)) = zone.polygon.bounds() {
                            zones_paint.push(ZoneOverlay {
                                area: live_zone_area(
                                    ZoneKind::Picture,
                                    idx,
                                    Area {
                                        x: zx,
                                        y: zy,
                                        w: zw,
                                        h: zh,
                                    },
                                ),
                                kind: ZoneKind::Picture,
                                is_eraser: zone.layer != PictureZoneLayer::Painter2,
                                selected: selected == Some((ZoneKind::Picture, idx)),
                                draft: false,
                            });
                        }
                    }
                    for (idx, poly) in own.manual_zones.fill.iter().enumerate() {
                        if poly.rotation_degrees != shown.rotation {
                            continue;
                        }
                        if let Some((zx, zy, zw, zh)) = poly.bounds() {
                            zones_paint.push(ZoneOverlay {
                                area: live_zone_area(
                                    ZoneKind::Fill,
                                    idx,
                                    Area {
                                        x: zx,
                                        y: zy,
                                        w: zw,
                                        h: zh,
                                    },
                                ),
                                kind: ZoneKind::Fill,
                                is_eraser: false,
                                selected: selected == Some((ZoneKind::Fill, idx)),
                                draft: false,
                            });
                        }
                    }
                    if let Some(drag) = self
                        .scan
                        .zone_drag
                        .as_ref()
                        .filter(|d| matches!(d.mode, ZoneDragMode::Draw))
                    {
                        zones_paint.push(ZoneOverlay {
                            area: zone_drag_area(drag),
                            kind: drag.kind,
                            is_eraser: drag.kind == ZoneKind::Picture
                                && self.scan.zone_layer != PictureZoneLayer::Painter2,
                            selected: true,
                            draft: true,
                        });
                    }
                }
                let show_original_boxes = rotation_matches
                    && !awaits_detection
                    && self.scan_original_boxes_shown(&options);
                shaded_crop =
                    show_original_boxes && boxes.iter().any(|item| item.area != item.region);
                let (original_image, (orig_w, orig_h)) = (shown.original.clone(), shown.turned);
                let zoom = self.scan.zoom;
                let pan = self.scan.pan;
                let entity_orig = entity.clone();

                div()
                    .id("scan-original")
                    .when(
                        self.scan.zone_editing && !options.preserve_original_quality,
                        |el| {
                            el.focusable()
                                .tab_stop(true)
                                .role(Role::Group)
                                .aria_label(
                                    strings.text("scanCleanup.zones.editorLabel").to_owned(),
                                )
                                .focus_visible(move |s| {
                                    s.border_2().border_color(theme_copy.primary)
                                })
                                .on_key_down(cx.listener(
                                    |viewer, e: &gpui::KeyDownEvent, window, cx| {
                                        if e.keystroke.key == "enter"
                                            && !e.keystroke.modifiers.modified()
                                            && viewer.scan_focused_handle(window).is_none()
                                        {
                                            viewer.scan_new_zone(window, cx);
                                            cx.stop_propagation();
                                        }
                                    },
                                ))
                        },
                    )
                    .debug_selector(|| "scan-original".into())
                    .relative()
                    .when_some(wait.clone(), |el, wait| el.app_tooltip(wait, ""))
                    .flex_1()
                    .min_w_0()
                    .size_full()
                    .overflow_hidden()
                    .when(is_panning, |el| el.cursor_grabbing())
                    .when(
                        !is_panning && can_pan && (held || !self.scan.zone_editing),
                        |el| el.cursor_grab(),
                    )
                    .when(self.scan.zone_editing && !held && !is_panning, |el| {
                        el.cursor(gpui::CursorStyle::Crosshair)
                    })
                    .child(
                        div()
                            .id("scan-original-image")
                            .role(Role::Image)
                            .aria_label(SharedString::from(original_label))
                            .size_full()
                            .child(
                                canvas(
                                    move |bounds, window, cx| {
                                        let unzoomed = fit(bounds, orig_w as f32, orig_h as f32);
                                        let fitted = zoomed_bounds(unzoomed, zoom, pan);
                                        let scale_factor = window.scale_factor();
                                        entity_orig.update(cx, |viewer, cx| {
                                            viewer.scan_note_painted_original(&original_image);
                                            viewer.scan_measure_fit(
                                                bounds,
                                                unzoomed,
                                                orig_h as f32,
                                                cx,
                                            );
                                            viewer.scan_painted(Some(fitted), scale_factor, cx);
                                        });
                                        let over = window
                                            .insert_hitbox(bounds, gpui::HitboxBehavior::Normal);
                                        let over = Stage { hitbox: over, held };
                                        (fitted, original_image, over)
                                    },
                                    move |_, (fitted, image, over), window, cx| {
                                        paint_paper(window, fitted, zoom);
                                        let _ = window.paint_image(
                                            fitted,
                                            fitted,
                                            Default::default(),
                                            image,
                                            0,
                                            false,
                                        );
                                        paint_original_overlays(
                                            window,
                                            cx,
                                            &over,
                                            fitted,
                                            show_original_boxes.then_some(&boxes[..]),
                                            cutter_paint,
                                            &zones_paint,
                                            overlay_colors,
                                        );
                                    },
                                )
                                .size_full(),
                            ),
                    )
                    .child(self.scan_handle_layer(
                        theme_copy,
                        move |bounds| {
                            vec![zoomed_bounds(
                                fit(bounds, orig_w as f32, orig_h as f32),
                                zoom,
                                pan,
                            )]
                        },
                        cx,
                    ))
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
                                    viewer.scan_toggle_zoom(Some(event.position), cx);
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
                    margin_guide: Option<(Area, Area)>,
                    fold_clip: (f64, f64),
                    detail_tile: Option<(Area, Arc<RenderImage>)>,
                    show_placement_anchors: bool,
                    active_alignment: crate::scan::settings::Alignment,
                }

                let order = self.scan_display_order(options.reading_order, cx);
                let ordered_outputs = ordered_cleaned_outputs(&shown.outputs, order);
                let mut canvas_sizes: Vec<(f32, f32)> = Vec::with_capacity(ordered_outputs.len());
                let mut output_halves: Vec<Half> = Vec::with_capacity(ordered_outputs.len());
                let mut paint_outputs: Vec<CleanedOutputPaint> =
                    Vec::with_capacity(ordered_outputs.len());
                let mut labels: Vec<String> = Vec::with_capacity(ordered_outputs.len());

                let (margin_focused, live) = self
                    .scan
                    .controls_ui
                    .as_ref()
                    .map(|ui| {
                        ui.margin_feedback(
                            window,
                            cx,
                            &options,
                            page,
                            (
                                self.scan_scope_pages().contains(&page),
                                self.scan.settings_tab,
                                self.scan.margins_linked,
                            ),
                        )
                    })
                    .unwrap_or((false, None));
                let fresh = live.is_none() && {
                    let current = self
                        .scan_cached_engine_settings(cx)
                        .unwrap_or_else(|| options.engine_settings().to_string().into());
                    shown.key.settings == current.as_ref()
                };
                let resolved = live.unwrap_or(own.margins_mm.unwrap_or(options.margins_mm));
                for output in ordered_outputs {
                    let half = output.half;
                    canvas_sizes.push(output.canvas_size);
                    output_halves.push(half);
                    let half_label = strings.text(half_key(half)).to_owned();
                    labels.push(format!(
                        "{} · {}",
                        fill(
                            strings.text("scanCleanup.preview.cleanedAlt"),
                            &[("page", page.to_string()), ("half", half_label)],
                        ),
                        strings.text(short_mode_key(output.mode)),
                    ));
                    let drag_moved_this_half = self
                        .scan
                        .placement_drag
                        .as_ref()
                        .is_some_and(|d| d.half == half && d.moved);
                    let show_placement_anchors =
                        drag_moved_this_half || (self.scan.active_placement == Some(half) && !held);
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
                        .detail
                        .shown_entry()
                        .filter(|(k, _)| k.base == shown.key)
                        .and_then(|(_, tiles)| tiles.as_ref())
                        .and_then(|tiles| tiles.iter().find(|t| t.half == half))
                        .map(|t| (t.region, t.image.clone()));
                    paint_outputs.push(CleanedOutputPaint {
                        image: output.image.clone(),
                        canvas_content: output.canvas_content,
                        fold_clip: output.fold_clip,
                        margin_guide: output.margin_geometry.map(|m| {
                            m.guide(output.canvas_content, output.fold_clip, resolved, fresh)
                        }),
                        detail_tile,
                        show_placement_anchors,
                        active_alignment,
                    });
                }

                let cleaned_label = labels.join(" / ");
                let margin_guide = self.scan_geometry_matches(&own, cx)
                    && options.crop
                    && !options.preserve_original_quality
                    && !self.scan.zone_editing
                    && (self.scan.margin_boundary_visible || margin_focused);
                let cutter_dragging = self.scan.cutter_drag.as_ref().is_some_and(|d| d.moved);
                let cutter_state = CutterState {
                    dragging: cutter_dragging,
                    focused: self.scan_cutter_handle_focused(window),
                    quiet: true,
                };
                let cutter_sign = if order == ReadingOrder::Rtl && shown.outputs.len() > 1 {
                    -1.0_f32
                } else {
                    1.0_f32
                };
                let cutter_drag_offset = self
                    .scan
                    .cutter_drag
                    .as_ref()
                    .filter(|d| d.moved)
                    .map(|d| (d.now_x - d.start_x) as f32 * cutter_sign);
                let zoom = self.scan.zoom;
                let pan = self.scan.pan;
                let entity_clean = entity.clone();
                let handle_sizes = canvas_sizes.clone();

                div()
                    .id("scan-cleaned")
                    .debug_selector(|| "scan-cleaned".into())
                    .relative()
                    .when_some(wait.clone(), |el, wait| el.app_tooltip(wait, ""))
                    .flex_1()
                    .min_w_0()
                    .size_full()
                    .overflow_hidden()
                    .when(is_panning, |el| el.cursor_grabbing())
                    .when(!is_panning && !cutter_dragging && can_pan, |el| {
                        el.cursor_grab()
                    })
                    .child(
                        div()
                            .id("scan-cleaned-image")
                            .role(Role::Image)
                            .aria_label(SharedString::from(cleaned_label))
                            .size_full()
                            .child(
                                canvas(
                                    move |bounds, window, cx| {
                                        let (fitted_union, _, half_rects) =
                                            fit_cleaned_spread(bounds, &canvas_sizes, zoom, pan);
                                        let rest_cutter = (half_rects.len() == 2)
                                            .then(|| {
                                                CutterLine::for_cleaned_spread(
                                                    half_rects[0],
                                                    half_rects[1],
                                                    None,
                                                )
                                            })
                                            .flatten();
                                        let scale_factor = window.scale_factor();
                                        entity_clean.update(cx, |viewer, cx| {
                                            let height = canvas_sizes
                                                .iter()
                                                .map(|size| size.1)
                                                .fold(0.0, f32::max);
                                            viewer.scan_measure_fit(
                                                bounds,
                                                fitted_union,
                                                height,
                                                cx,
                                            );
                                            viewer.scan.preview_ui.stage_scale_factor =
                                                scale_factor;
                                            viewer.scan.preview_ui.cleaned_cutter = rest_cutter;
                                            viewer.scan.output_bounds.clear();
                                            for (&half, &rect) in
                                                output_halves.iter().zip(half_rects.iter())
                                            {
                                                viewer.scan_output_painted(half, rect);
                                            }
                                            viewer.scan_refresh_detail(cx);
                                        });
                                        let over = window
                                            .insert_hitbox(bounds, gpui::HitboxBehavior::Normal);
                                        let over = Stage { hitbox: over, held };
                                        (half_rects, over)
                                    },
                                    move |_, (half_rects, over), window, cx| {
                                        if half_rects.is_empty() {
                                            return;
                                        }
                                        let full = Area {
                                            x: 0.0,
                                            y: 0.0,
                                            w: 1.0,
                                            h: 1.0,
                                        };
                                        for (item, &fitted_half) in
                                            paint_outputs.iter().zip(half_rects.iter())
                                        {
                                            paint_paper(window, fitted_half, zoom);
                                            let (image_bounds, clip_bounds) = detail_tile_geometry(
                                                fitted_half,
                                                item.canvas_content,
                                                item.fold_clip,
                                                full,
                                            );
                                            let mask = clip_bounds
                                                .intersect(&window.content_mask().bounds);
                                            if mask.size.width > px(0.0)
                                                && mask.size.height > px(0.0)
                                            {
                                                window.with_content_mask(
                                                    Some(gpui::ContentMask { bounds: mask }),
                                                    |window| {
                                                        let _ = window.paint_image(
                                                            image_bounds,
                                                            image_bounds,
                                                            Default::default(),
                                                            item.image.clone(),
                                                            0,
                                                            false,
                                                        );
                                                        // PR-S12: paint sharper detail tile over the
                                                        // retained base, aligned to matched-canvas content
                                                        // bounds and fold-clipped.
                                                        if let Some((region, tile_image)) =
                                                            item.detail_tile.clone()
                                                        {
                                                            let (tile_bounds, _) =
                                                                detail_tile_geometry(
                                                                    fitted_half,
                                                                    item.canvas_content,
                                                                    item.fold_clip,
                                                                    region,
                                                                );
                                                            let _ = window.paint_image(
                                                                tile_bounds,
                                                                tile_bounds,
                                                                Default::default(),
                                                                tile_image,
                                                                0,
                                                                false,
                                                            );
                                                        }
                                                    },
                                                );
                                            }
                                            paint_cleaned_overlays(
                                                window,
                                                fitted_half,
                                                item.margin_guide.filter(|_| margin_guide),
                                                item.show_placement_anchors,
                                                item.active_alignment,
                                                overlay_colors,
                                            );
                                        }
                                        if half_rects.len() == 2
                                            && let Some(line) = CutterLine::for_cleaned_spread(
                                                half_rects[0],
                                                half_rects[1],
                                                cutter_drag_offset,
                                            )
                                        {
                                            paint_spread_cutter(
                                                window,
                                                cx,
                                                &over,
                                                line,
                                                cutter_state,
                                                overlay_colors,
                                            );
                                        }
                                    },
                                )
                                .size_full(),
                            ),
                    )
                    .child(self.scan_handle_layer(
                        theme_copy,
                        move |bounds| fit_cleaned_spread(bounds, &handle_sizes, zoom, pan).2,
                        cx,
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                            window.prevent_default();
                            if let Some(focus) = viewer.scan.focus.clone() {
                                window.focus(&focus, cx);
                            }
                            if viewer.scan_cleaned_cutter_press(event, cx) {
                                viewer.scan_consume_auto_switch();
                                return;
                            }
                            if event.click_count == 2 {
                                viewer.scan_toggle_zoom(Some(event.position), cx);
                            } else if viewer.scan.zoom > PREVIEW_ZOOM_FIT + PREVIEW_ZOOM_EPSILON {
                                viewer.scan_start_pan(event.position, cx);
                            } else if held {
                                // A pull at a held cut or box must not move the content instead.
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

            // Provisional matched-size notice only on Cleaned before detection settles.
            let caption_text = (!showing_original
                && !awaits_detection
                && !shown.detected
                && options.match_page_size)
                .then(|| {
                    strings
                        .text("scanCleanup.preview.matchedCanvasProvisional")
                        .to_owned()
                });
            let caption = caption_text.map(|text| {
                div()
                    .flex_none()
                    .w_full()
                    .mt(px(tokens::SPACE_SM * scale))
                    .px(px(tokens::SPACE_3XL * scale))
                    .text_center()
                    .whitespace_normal()
                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                    .line_height(relative(tokens::LINE_HEIGHT_BODY))
                    .text_color(theme.muted)
                    .child(
                        div()
                            .id("scan-preview-caption")
                            .message(Voice::Status, text.clone())
                            .child(text),
                    )
            });

            let refresh_error_bar = current_error.map(|(err, _)| {
                let details_open = self.scan.preview_ui.error_details_open;
                div()
                    .id("scan-preview-refresh-error")
                    .absolute()
                    .left(px(tokens::SPACE_9XL * scale))
                    .right(px(tokens::SPACE_9XL * scale))
                    .bottom(px(stage_bottom_pad + tokens::SPACE_SM * scale))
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
                                div()
                                    .id("scan-preview-refresh-error-text")
                                    .message(Voice::Alert, strings.text(failure_key).to_owned())
                                    .text_color(theme.error)
                                    .child(strings.text(failure_key).to_owned()),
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
                                    .keyboard_control(theme_copy)
                                    .control_states(theme_copy.raised, false)
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default();
                                    })
                                    .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                        viewer.scan.preview_retry =
                                            viewer.scan.preview_retry.wrapping_add(1);
                                        viewer.scan.preview_ui.error_details_open = false;
                                        cx.notify();
                                    }))
                                    .child(strings.text("scanCleanup.preview.retry").to_owned()),
                            )
                            .child(
                                div()
                                    .id("scan-preview-refresh-details-toggle")
                                    .role(Role::Button)
                                    .aria_expanded(details_open)
                                    .aria_label(SharedString::from(
                                        strings
                                            .text("scanCleanup.preview.technicalDetails")
                                            .to_owned(),
                                    ))
                                    .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                    .text_color(theme.muted)
                                    .keyboard_control(theme_copy)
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
                .debug_selector(|| "scan-preview-stage".into())
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .pt(px(tokens::SPACE_9XL * scale))
                .px(px(tokens::SPACE_9XL * scale))
                .pb(px(stage_bottom_pad))
                .child(main_canvas)
                .children(caption)
                // Top 2px accent progress bar while refreshing over a retained frame (after 300 ms, no layout shift).
                .when(waiting_shown, |el| {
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
        } else if let Some((err, _)) = current_error {
            let details_open = self.scan.preview_ui.error_details_open;
            let caret = if details_open {
                "ph:caret-down"
            } else {
                "ph:caret-right"
            };
            div()
                .id("scan-preview-error")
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
                                .id("scan-preview-error-text")
                                .message(Voice::Alert, strings.text(failure_key).to_owned())
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .line_height(relative(tokens::LINE_HEIGHT_BODY))
                                .text_color(theme.error)
                                .child(strings.text(failure_key).to_owned()),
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
                                .keyboard_control(theme_copy)
                                .control_states(theme_copy.raised, false)
                                .on_mouse_down(MouseButton::Left, |_, window, _| {
                                    window.prevent_default();
                                })
                                .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                    viewer.scan.preview_retry =
                                        viewer.scan.preview_retry.wrapping_add(1);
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
                                        .aria_expanded(details_open)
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
                                        .keyboard_control(theme_copy)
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
            // Hold a sharp stand-in (or paint clean paper only if none is sharp for its own
            // painted geometry) until the engine's own original or cleaned preview arrives.
            let boxes = self.scan_loading_boxes(&options, &own, cx);
            let (paper_w, paper_h) = self.scan_loading_paper_size(own.rotation_degrees);
            let original_label = fill(
                strings.text("scanCleanup.preview.originalAlt"),
                &[("page", page.to_string())],
            );
            let zoom = self.scan.zoom;
            let pan = self.scan.pan;
            let entity_orig = entity.clone();

            div()
                .debug_selector(|| "scan-preview-stage".into())
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .pt(px(tokens::SPACE_9XL * scale))
                .px(px(tokens::SPACE_9XL * scale))
                .pb(px(stage_bottom_pad))
                .child(
                    div()
                        .id("scan-original")
                        .debug_selector(|| "scan-original".into())
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .size_full()
                        .overflow_hidden()
                        .child(
                            div()
                                .id("scan-original-image")
                                .role(Role::Image)
                                .aria_label(SharedString::from(original_label))
                                .size_full()
                                .child(
                                    canvas(
                                        move |bounds, window, cx| {
                                            let over = Stage {
                                                hitbox: window.insert_hitbox(
                                                    bounds,
                                                    gpui::HitboxBehavior::Normal,
                                                ),
                                                held: true,
                                            };
                                            let scale_factor = window.scale_factor();
                                            entity_orig.update(cx, |viewer, cx| {
                                                let held = viewer
                                                    .scan
                                                    .preview_ui
                                                    .loading_original
                                                    .as_ref()
                                                    .map(|held| {
                                                        let sz = held.image.size(0);
                                                        let (w, h) = (
                                                            sz.width.0.max(1) as f32,
                                                            sz.height.0.max(1) as f32,
                                                        );
                                                        let unzoomed = fit(bounds, w, h);
                                                        let fitted =
                                                            zoomed_bounds(unzoomed, zoom, pan);
                                                        let sharp = image_is_sharp_for(
                                                            &held.image,
                                                            fitted,
                                                            scale_factor,
                                                        );
                                                        (unzoomed, fitted, h, sharp)
                                                    });
                                                let (unzoomed, fitted, fit_h, paint_image) =
                                                    match held {
                                                        Some((unzoomed, fitted, h, true)) => {
                                                            let img = viewer
                                                                .scan
                                                                .preview_ui
                                                                .loading_original
                                                                .as_ref()
                                                                .map(|held| held.image.clone());
                                                            (unzoomed, fitted, h, img)
                                                        }
                                                        Some((unzoomed, fitted, h, false))
                                                            if !is_fit_zoom(zoom) =>
                                                        {
                                                            (unzoomed, fitted, h, None)
                                                        }
                                                        _ => {
                                                            if is_fit_zoom(zoom) {
                                                                let _ = viewer
                                                                    .scan_clear_loading_original();
                                                            }
                                                            let unzoomed =
                                                                fit(bounds, paper_w, paper_h);
                                                            let fitted =
                                                                zoomed_bounds(unzoomed, zoom, pan);
                                                            (unzoomed, fitted, paper_h, None)
                                                        }
                                                    };
                                                if let Some(img) = &paint_image {
                                                    viewer.scan_note_painted_original(img);
                                                }
                                                viewer
                                                    .scan_measure_fit(bounds, unzoomed, fit_h, cx);
                                                viewer.scan.preview_ui.stage_scale_factor =
                                                    scale_factor;
                                                viewer.scan.image = None;
                                                viewer.scan.output_bounds.clear();
                                                #[cfg(test)]
                                                {
                                                    viewer.scan.preview_ui.last_painted_loading =
                                                        Some(PaintedLoading {
                                                            fitted,
                                                            scale_factor,
                                                            image: paint_image.as_ref().map(
                                                                |img| {
                                                                    let sz = img.size(0);
                                                                    (
                                                                        (
                                                                            sz.width.0 as u32,
                                                                            sz.height.0 as u32,
                                                                        ),
                                                                        Arc::as_ptr(img) as usize,
                                                                    )
                                                                },
                                                            ),
                                                        });
                                                }
                                                (fitted, paint_image, over)
                                            })
                                        },
                                        move |_, (fitted, image, over), window, cx| {
                                            paint_paper(window, fitted, zoom);
                                            if let Some(image) = image {
                                                let _ = window.paint_image(
                                                    fitted,
                                                    fitted,
                                                    Default::default(),
                                                    image,
                                                    0,
                                                    false,
                                                );
                                                paint_original_overlays(
                                                    window,
                                                    cx,
                                                    &over,
                                                    fitted,
                                                    Some(&boxes),
                                                    None,
                                                    &[],
                                                    overlay_colors,
                                                );
                                            }
                                        },
                                    )
                                    .size_full(),
                                ),
                        ),
                )
                .into_any_element()
        };

        let stage_top_pad = if reserve_size_banner {
            (tokens::CONTROL_HEIGHT_SM + tokens::SPACE_SM * 2.0) * scale
        } else {
            0.0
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
            .bg(theme.canvas)
            .on_scroll(
                cx.listener(|viewer, event: &ScrollEvent, _, cx| viewer.scan_scroll(event, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .pt(px(stage_top_pad))
                    .child(stage_body),
            )
            .children(size_banner)
            .when(checking || shown.is_none(), |el| {
                let text = if checking {
                    detecting_text
                } else {
                    page.to_string()
                };
                el.child(
                    div()
                        .id("scan-detecting-message")
                        .message(Voice::Status, text.clone())
                        .absolute()
                        .top(px(stage_top_pad))
                        .left(px(tokens::SPACE_9XL * scale))
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.muted)
                        .child(text),
                )
            })
            .when(shaded_crop, |el| {
                el.child(
                    div()
                        .id("scan-crop-legend")
                        .debug_selector(|| "scan-crop-legend".into())
                        .absolute()
                        .top(px(stage_top_pad + tokens::SPACE_SM * scale))
                        .left(px(tokens::SPACE_9XL * scale))
                        .px(px(tokens::SPACE_SM * scale))
                        .rounded(px(tokens::RADIUS_XS))
                        .bg(theme.chrome)
                        .text_size(px(tokens::TEXT_SIZE_CAPTION * scale))
                        .text_color(theme.muted)
                        .child(strings.text("scanCleanup.preview.cropLegend").to_owned()),
                )
            })
            .child(stage_controls);

        div()
            .on_children_prepainted(move |bounds, _, cx| {
                if let [_, bar] = bounds.as_slice() {
                    entity.update(cx, |v, _| v.scan.preview_ui.zone_bottom = bar.bottom());
                }
            })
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
                if self.scan_narrow() {
                    s.flex_grow(2.0).min_h(px(NARROW_PREVIEW_HEIGHT))
                } else {
                    s.min_h_0()
                }
            })
            .relative()
            .child(stage)
            .children(zone_bar)
            .into_any_element()
    }
}

#[cfg(test)]
mod actual_size_tests {
    use super::*;

    fn check_pointer(
        viewer: &mut Viewer,
        stage: Bounds<Pixels>,
        sizes: &[(f32, f32)],
        cx: &mut Context<Viewer>,
    ) {
        let (fitted, _, sheets) = fit_cleaned_spread(stage, sizes, 1., (0., 0.));
        let height = sizes.iter().map(|size| size.1).fold(0., f32::max);
        viewer.scan_measure_fit(stage, fitted, height, cx);
        for (index, sheet) in sheets.iter().enumerate() {
            for (x, y) in [(0.8, 0.2), (0., 0.), (1., 1.), (0., 1.), (1., 0.)] {
                let detail = |rect: Bounds<Pixels>| {
                    rect.origin + point(rect.size.width * x, rect.size.height * y)
                };
                let pointer = detail(*sheet);
                viewer.scan_toggle_zoom(Some(pointer), cx);
                let (_, _, actual) =
                    fit_cleaned_spread(stage, sizes, viewer.scan.zoom, viewer.scan.pan);
                let delta = detail(actual[index]) - pointer;
                assert!(
                    f32::from(delta.x).abs() < 0.01 && f32::from(delta.y).abs() < 0.01,
                    "{sizes:?} sheet {index} at {pointer:?} moved {delta:?}"
                );
                let (width, height) = sizes[index];
                assert!((f32::from(actual[index].size.width) - width).abs() < 0.01);
                assert!((f32::from(actual[index].size.height) - height).abs() < 0.01);

                viewer.scan_toggle_zoom(Some(pointer), cx);
                assert!(is_fit_zoom(viewer.scan.zoom));
                assert_eq!(viewer.scan.pan, (0., 0.));
                assert_eq!(viewer.scan.pan_slack, Slack::default());
            }
        }
    }

    #[gpui::test]
    fn actual_size_shows_one_preview_pixel_per_logical_pixel_and_returns_to_fit(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-actual-size", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let stage = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(500.)));
                let original = image_of(image::RgbaImage::new(200, 300), 0);
                let turned = turned_image(&original, 90).size(0);
                let rotated = (turned.width.0 as f32, turned.height.0 as f32);
                assert_eq!(rotated, (300., 200.));
                for density in [1., 2.] {
                    viewer.scan.preview_ui.stage_scale_factor = density;
                    check_pointer(viewer, stage, &[(200., 300.)], cx);
                    check_pointer(viewer, stage, &[(1200., 1500.)], cx);
                    check_pointer(viewer, stage, &[rotated], cx);
                    let offset = Bounds::new(point(px(50.), px(20.)), stage.size);
                    check_pointer(viewer, offset, &[(120., 200.), (180., 300.)], cx);
                    check_pointer(viewer, offset, &[(900., 1200.), (800., 1000.)], cx);
                }

                // Toolbar zoom stays centred in either direction.
                for height in [300., 1500.] {
                    let fitted = fit(stage, 200., height);
                    viewer.scan_measure_fit(stage, fitted, height, cx);
                    viewer.scan_toggle_zoom(None, cx);
                    let actual = zoomed_bounds(fitted, viewer.scan.zoom, viewer.scan.pan);
                    let delta = actual.center() - stage.center();
                    assert!(f32::from(delta.x).abs() < 0.01 && f32::from(delta.y).abs() < 0.01);
                    assert!((f32::from(actual.size.height) - height).abs() < 0.01);
                    viewer.scan_toggle_zoom(None, cx);
                    assert!(is_fit_zoom(viewer.scan.zoom));
                    assert_eq!(viewer.scan.pan, (0., 0.));
                }
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod loading_original_tests {
    use super::*;

    impl Viewer {
        pub(crate) fn open_scan_with_loading_original_for_test(
            &mut self,
            cx: &gpui::App,
        ) -> Arc<RenderImage> {
            let image = seed_whole_page_tile(self, 1, 1600, 2000, false, u64::MAX);
            self.scan.open = true;
            self.scan.page = 1;
            self.scan_sync_loading_original(cx);
            image
        }
    }

    fn seed_whole_page_tile(
        viewer: &mut Viewer,
        page: u32,
        w: u32,
        h: u32,
        thumbnail: bool,
        seq: u64,
    ) -> Arc<RenderImage> {
        let doc = viewer.document.as_mut().unwrap();
        let key = crate::tiles::TileKey {
            document: doc.id,
            revision: doc.revision.clone(),
            appearance: doc.appearance,
            page,
            rotation: doc.pages[(page - 1) as usize].rotation % 360,
            scale: u64::from(w),
            raster: (w, h),
            rect: [0, 0, w, h],
        };
        if thumbnail {
            doc.tiles.plan_with_rail(
                Vec::new(),
                vec![key.clone()],
                Vec::new(),
                Vec::new(),
                &mut viewer.ledger,
            );
            let _ = doc.tiles.next_rail_request(seq, &viewer.ledger);
        } else {
            doc.tiles.plan_with_rail(
                vec![key.clone()],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                &mut viewer.ledger,
            );
            let _ = doc.tiles.next_request(seq, &viewer.ledger);
        }
        let _ = doc.tiles.delivered(seq, true, &mut viewer.ledger);
        let img = image_of(image::RgbaImage::new(w, h), 0);
        doc.tiles.uploaded(&key, img.clone(), &mut viewer.ledger);
        doc.tiles.painted(&key, &mut viewer.ledger);
        img
    }

    fn assert_last_frame_not_stretched(viewer: &Viewer, label: &str) -> Option<usize> {
        let PaintedLoading {
            fitted,
            scale_factor,
            image: painted,
        } = viewer
            .scan
            .preview_ui
            .last_painted_loading
            .unwrap_or_else(|| panic!("{label}: expected loading canvas to paint"));
        if let Some(((w, h), _)) = painted {
            let dst_w = f32::from(fitted.size.width) * scale_factor;
            let dst_h = f32::from(fitted.size.height) * scale_factor;
            assert!(
                (w as f32) * 1.001 >= dst_w && (h as f32) * 1.001 >= dst_h,
                "{label}: stretched small image {w}x{h} into {dst_w:.1}x{dst_h:.1} device px",
            );
        }
        painted.map(|(_, ptr)| ptr)
    }

    #[gpui::test]
    fn pending_page_turn_paints_only_the_selected_original_or_paper(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-turn-frame", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let sheet = viewer.document.as_ref().unwrap().pages[0];
                viewer.document.as_mut().unwrap().pages = vec![sheet; 300];
                viewer.toggle_scan(window, cx);
                let key = Key {
                    edits: 0,
                    page: 1,
                    generation: viewer.shared().unwrap().read(cx).generation,
                    settings: viewer.scan_options(cx).engine_settings().to_string(),
                    records: 0,
                };
                viewer
                    .scan
                    .set_shown_rendered(Arc::new(Rendered::from_turned_parts(
                        key,
                        image_of(image::RgbaImage::new(400, 500), 0),
                        0,
                        &json!({}),
                        Vec::new(),
                        true,
                    )));
            });
        });
        for mode in [PreviewViewMode::Original, PreviewViewMode::Cleaned] {
            let far = if mode == PreviewViewMode::Original {
                250
            } else {
                150
            };
            for page in [far, 2].into_iter().chain(3..=22).chain([2]) {
                let expected = cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.scan.preview_view_mode = mode;
                        viewer.scan.preview_ui.last_painted_loading = None;
                        if page == far || page == 2 {
                            viewer.scan_select_page(page, Default::default(), cx);
                        } else {
                            let down = gpui::KeyDownEvent {
                                keystroke: gpui::Keystroke::parse("pagedown").unwrap(),
                                is_held: true,
                                prefer_character_input: false,
                            };
                            assert!(viewer.scan_key(&down, window, cx));
                        }
                        (page == far)
                            .then(|| seed_whole_page_tile(viewer, page, 1600, 2000, false, 47))
                    })
                });
                cx.update(|window, cx| window.draw(cx).clear(cx));
                cx.read(|cx| {
                    let viewer = view.read(cx);
                    assert_eq!(viewer.scan.page, page);
                    assert!(viewer.scan.handles.is_empty());
                    assert!(viewer.scan.image.is_none());
                    assert_eq!(
                        assert_last_frame_not_stretched(viewer, "turn"),
                        expected.as_ref().map(|image| Arc::as_ptr(image) as usize)
                    );
                });
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn opening_scan_keeps_sharp_original_after_reader_tile_eviction_until_cleaned_and_releases_on_leave(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-opens-sharp-hold", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));

        let sharp = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page_box = viewer.document.as_ref().unwrap().pages[0];
                viewer.document.as_mut().unwrap().pages = vec![page_box; 3];
                let sharp = seed_whole_page_tile(viewer, 1, 1600, 2000, false, 1);
                let _thumb = seed_whole_page_tile(viewer, 1, 160, 200, true, 2);
                viewer.toggle_scan(window, cx);
                sharp
            })
        });

        // Frame 0: sharp full-page original is painted.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            let painted = assert_last_frame_not_stretched(viewer, "frame 0")
                .expect("frame 0 should paint the sharp reader stand-in");
            assert_eq!(painted, Arc::as_ptr(&sharp) as usize);
            assert!(viewer.holds_picture(&sharp));
        });

        // Reader tiles are let go once the scan rail plans thumbnails and drains non-rail tiles,
        // leaving only the small 160x200 thumbnail in `doc.tiles`.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let _ = viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .tiles
                    .discard_settled(&mut viewer.ledger);
                let _thumb = seed_whole_page_tile(viewer, 1, 160, 200, true, 3);
                cx.notify();
            });
        });

        // Frame 1 and Frame 2: must stay on the held sharp picture, never fall back to the 160x200 thumbnail.
        for frame in 1..=2 {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.read(|cx| {
                let viewer = view.read(cx);
                let painted = assert_last_frame_not_stretched(viewer, &format!("frame {frame}"))
                    .expect("subsequent frames must keep painting the held sharp original");
                assert_eq!(painted, Arc::as_ptr(&sharp) as usize);
            });
        }

        // Once the cleaned preview lands, the held loading original is released.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let generation = viewer.shared().unwrap().read(cx).generation;
                let settings = viewer.scan_options(cx).engine_settings().to_string();
                let cleaned_img = image_of(image::RgbaImage::new(1600, 2000), 0);
                viewer.scan.set_shown_rendered(Arc::new(Rendered {
                    source: None,
                    key: Key {
                        edits: 0,
                        page: 1,
                        settings,
                        records: 0,
                        generation,
                    },
                    original: cleaned_img.clone(),
                    turned: (1600, 2000),
                    rotation: 0,
                    outputs: vec![Shown {
                        half: Half::Full,
                        image: cleaned_img,
                        canvas_size: (1600.0, 2000.0),
                        mode: OutputMode::Bw,
                        region: Area::PAGE,
                        content: Some(Area::PAGE),
                        canvas_content: Area::PAGE,
                        fold_clip: (0.0, 0.0),
                        margin_geometry: None,
                    }],
                    detected: true,
                    layout_known: true,
                    layout: Default::default(),
                }));
                cx.notify();
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(
                !viewer.holds_picture(&sharp),
                "held stand-in must be released once cleaned preview is ready"
            );
        });

        // Re-open with a sharp stand-in, evict reader tiles, then leave Scan Cleanup:
        // held picture must be released from both loading_original and holds_picture.
        let sharp2 = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.close_scan(window, cx);
                let sharp2 = seed_whole_page_tile(viewer, 1, 1600, 2000, false, 4);
                viewer.toggle_scan(window, cx);
                let _ = viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .tiles
                    .discard_settled(&mut viewer.ledger);
                sharp2
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.scan.holds_loading_original(&sharp2));
            assert!(viewer.holds_picture(&sharp2));
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.close_scan(window, cx));
        });
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(
                !viewer.scan.holds_loading_original(&sharp2) && !viewer.holds_picture(&sharp2),
                "leaving Scan Cleanup must release held stand-in"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn small_thumbnail_is_never_stretched_and_page_change_releases_held_original(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-no-stretch-page-change", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));

        // Open with ONLY a small 160x200 thumbnail on page 1: must paint clean paper, never stretch it.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let page_box = viewer.document.as_ref().unwrap().pages[0];
                viewer.document.as_mut().unwrap().pages = vec![page_box; 3];
                let _thumb = seed_whole_page_tile(viewer, 1, 160, 200, true, 10);
                viewer.toggle_scan(window, cx);
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let painted = assert_last_frame_not_stretched(view.read(cx), "small thumbnail only");
            assert!(
                painted.is_none(),
                "a 160x200 thumbnail must not be stretched onto the preview stage"
            );
        });

        // Now seed a sharp 1600x2000 tile on page 1, open, verify held, then click page 2 in the
        // rail (which only has a small 160x200 thumbnail): page 1's stand-in must be released and
        // page 2 must show clean paper rather than stretching page 2's thumbnail.
        let sharp_p1 = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.close_scan(window, cx);
                let sharp = seed_whole_page_tile(viewer, 1, 1600, 2000, false, 11);
                let _thumb_p2 = seed_whole_page_tile(viewer, 2, 160, 200, true, 12);
                viewer.toggle_scan(window, cx);
                sharp
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            let painted = assert_last_frame_not_stretched(viewer, "page 1 sharp")
                .expect("page 1 should paint sharp stand-in");
            assert_eq!(painted, Arc::as_ptr(&sharp_p1) as usize);
            assert!(viewer.holds_picture(&sharp_p1));
        });

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_select_page(2, gpui::Modifiers::none(), cx);
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(
                !viewer.holds_picture(&sharp_p1),
                "page change must release previous page's held stand-in"
            );
            let painted = assert_last_frame_not_stretched(viewer, "page 2 small thumbnail");
            assert!(
                painted.is_none(),
                "page 2's small thumbnail must not be stretched onto the preview stage"
            );
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn zoom_past_pixels_paints_paper_and_early_raw_lands_without_stretching(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-zoom-and-early-raw", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));

        let sharp = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let sharp = seed_whole_page_tile(viewer, 1, 1400, 1800, false, 20);
                viewer.toggle_scan(window, cx);
                sharp
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let painted = assert_last_frame_not_stretched(view.read(cx), "fit sharp")
                .expect("sharp reader tile paints at Fit");
            assert_eq!(painted, Arc::as_ptr(&sharp) as usize);
        });

        // Zoom in far past 1400x1800 device pixels: must paint clean paper rather than stretch.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan.zoom = 4.0;
                cx.notify();
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let painted = assert_last_frame_not_stretched(view.read(cx), "zoomed 4x");
            assert!(
                painted.is_none(),
                "zooming past held pixels must paint clean paper instead of stretching"
            );
        });

        // Return to Fit and verify early engine raw original lands cleanly and replaces held tile.
        let engine_raw = image_of(image::RgbaImage::new(1600, 2000), 0);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan.zoom = PREVIEW_ZOOM_FIT;
                let (owner, generation) = {
                    let doc = viewer.shared().unwrap().read(cx);
                    (doc.key, doc.generation)
                };
                let raw_key = test_raw_key(&dir, generation, "rev-1", 1, false, true);
                viewer.scan_note_raw_basis(&raw_key.basis);
                viewer.scan_land_raw_original(
                    owner,
                    raw_key,
                    Some(engine_raw.clone()),
                    engine_raw.clone(),
                    0,
                    cx,
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            let painted = assert_last_frame_not_stretched(viewer, "early engine raw")
                .expect("early engine raw should paint at Fit");
            assert_eq!(painted, Arc::as_ptr(&engine_raw) as usize);
            assert!(viewer.holds_picture(&engine_raw));
            assert!(!viewer.holds_picture(&sharp));
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    fn test_raw_key(
        dir: &std::path::Path,
        generation: u64,
        rev: &str,
        page: u32,
        alternate_view: bool,
        high_dpi: bool,
    ) -> RawKey {
        RawKey {
            basis: job::Basis {
                input: dir.join("sample.pdf"),
                file_revision: Some(rev.into()),
                generation,
                copy_of: None,
            },
            page,
            alternate_view,
            high_dpi,
        }
    }

    fn settle_page1_detection(
        viewer: &mut Viewer,
        dir: &std::path::Path,
        rev: &str,
        layout: job::Layout,
        recommended: Option<OutputMode>,
        alternate_view: bool,
        cx: &mut Context<Viewer>,
    ) -> Arc<job::Records> {
        let shared = viewer.shared().unwrap().clone();
        let records = shared.update(cx, |doc, cx| {
            let basis = job::Basis {
                input: dir.join("sample.pdf"),
                generation: doc.generation,
                file_revision: Some(rev.into()),
                copy_of: None,
            };
            let detection = doc.scan.options.detection_signature();
            let serial = doc.scan.begin(basis.clone(), 1).serial;
            assert!(doc.scan.settle(
                serial,
                Ok(job::Records::for_test(
                    dir,
                    basis,
                    detection,
                    vec![job::PageRecord {
                        page: 1,
                        layout,
                        confidence: 0.96,
                        recommended,
                        reason: None,
                        rotation: 0,
                        content: Default::default(),
                        cut: (layout == job::Layout::Spread).then_some(0.5),
                        conflict: false,
                        cohort_conflict: None,
                        decision_basis: None,
                        text_axis_sideways: false,
                        suggested_keep_half: None,
                        alternate_view,
                    }],
                ))
            ));
            let settled = doc.scan.current(doc.generation).unwrap().clone();
            cx.notify();
            settled
        });
        cx.notify();
        records
    }

    #[gpui::test]
    fn a_replacement_edition_finishes_its_first_request_after_repaint(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-edition-request", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let generation = viewer.shared().unwrap().read(cx).generation;
                let (records, settings, _) = viewer.scan_preview_plan(cx);
                let key = Key {
                    edits: 0,
                    page: 1,
                    generation,
                    settings: settings.to_string(),
                    records: records.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize),
                };
                let old = test_raw_key(&dir, generation, "rev-1", 1, false, true);
                let new = test_raw_key(&dir, generation, "rev-2", 1, false, true);
                viewer.scan_note_raw_basis(&old.basis);
                let mut previous = key.clone();
                previous.settings.clear();
                let picture = |key| {
                    Arc::new(Rendered::from_turned_parts(
                        key,
                        image_of(image::RgbaImage::new(4, 4), 0),
                        0,
                        &json!({}),
                        Vec::new(),
                        true,
                    ))
                };
                viewer.scan.set_shown_rendered(picture(previous));
                let request = (key.clone(), viewer.scan.preview_retry);
                let stop = Stop::default();
                let cancel = stop.clone();
                viewer.scan.preview.load_staged(
                    request.clone(),
                    Some(SETTLE),
                    Some(Box::new(move || cancel.stop())),
                    cx,
                    |v| Some(&mut v.scan.preview),
                    |_, _, _| crate::ui::kept::Stage::Cancel,
                    |(): ()| (),
                    |_, _, _, _| None,
                );
                viewer.scan_note_raw_basis(&new.basis);
                viewer.scan_refresh_preview(cx);
                assert!(viewer.scan_current_preview(cx).is_none());
                assert!(!stop.stopped());
                let copy = job::Basis {
                    input: dir.join("working.pdf"),
                    file_revision: None,
                    copy_of: Some("rev-2".into()),
                    generation,
                };
                let mut result = picture(key);
                Arc::get_mut(&mut result).unwrap().source = Some(RawKey { basis: copy, ..new });
                assert!(viewer.scan.preview.land(
                    request,
                    ScanPreview {
                        rendered: Some(result),
                        error: None
                    }
                ));
                let own = viewer.scan_options(cx).page(1);
                // The new picture is usable on the original bytes, until detection
                // changes the page box underneath it.
                for alternate in [false, true] {
                    settle_page1_detection(
                        viewer,
                        &dir,
                        "rev-2",
                        job::Layout::Spread,
                        None,
                        alternate,
                        cx,
                    );
                    assert_eq!(viewer.scan_current_preview(cx).is_some(), !alternate);
                    assert_eq!(viewer.scan_geometry_matches(&own, cx), !alternate);
                }
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn loading_outline_uses_only_the_chosen_pages_measured_turn(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-loading-box", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                settle_page1_detection(viewer, &dir, "rev-1", job::Layout::Single, None, false, cx);
                let mut options = viewer.scan_options(cx);
                options.crop = true;
                let mut own = options.page(1);
                own.manual_content_boxes.set(
                    Half::Full,
                    Some(crate::scan::settings::Rect {
                        rotation_degrees: 0,
                        x_normalized: 0.125,
                        y_normalized: 0.25,
                        width_normalized: 0.75,
                        height_normalized: 0.5,
                    }),
                );
                let boxes = viewer.scan_loading_boxes(&options, &own, cx);
                assert_eq!(boxes.len(), 1);
                assert_eq!(boxes[0].area.x, 0.125);
                own.rotation_degrees = 90;
                assert!(viewer.scan_loading_boxes(&options, &own, cx).is_empty());
                viewer.scan_page_to(2, cx);
                own.rotation_degrees = 0;
                assert!(viewer.scan_loading_boxes(&options, &own, cx).is_empty());
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn cold_open_caches_early_raw_within_limit_and_rejects_stale_edition(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-cold-open-raw-cache", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));

        let (owner, generation) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let doc = viewer.shared().unwrap().read(cx);
                (doc.key, doc.generation)
            })
        });

        // Cold open with no reader tile paints clean paper.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let painted = assert_last_frame_not_stretched(view.read(cx), "cold open paper");
            assert!(painted.is_none());
        });

        // Early raw lands before cleaned finishes: cached under its real RawKey and shown sharp.
        let raw_key = test_raw_key(&dir, generation, "rev-1", 1, false, true);
        let early_raw = image_of(image::RgbaImage::new(1600, 2000), 0);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_note_raw_basis(&raw_key.basis);
                viewer.scan_land_raw_original(
                    owner,
                    raw_key.clone(),
                    Some(early_raw.clone()),
                    early_raw.clone(),
                    0,
                    cx,
                );
                let (cached, _) = viewer.scan.raw_candidates(&raw_key);
                assert!(
                    cached
                        .as_ref()
                        .is_some_and(|img| Arc::ptr_eq(img, &early_raw)),
                    "early raw must be cached independently before preview_cleaned finishes"
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let painted = assert_last_frame_not_stretched(view.read(cx), "cold open early raw")
                .expect("early raw should paint sharp on cold open");
            assert_eq!(painted, Arc::as_ptr(&early_raw) as usize);
        });

        // Advancing file_revision rejects a late early raw from rev-1 for both cache and display.
        let newer_key = test_raw_key(&dir, generation, "rev-2", 1, false, true);
        let stale_raw = image_of(image::RgbaImage::new(1600, 2000), 0);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_note_raw_basis(&newer_key.basis);
                assert!(viewer.scan.preview_ui.loading_original.is_none());
                viewer.scan_land_raw_original(
                    owner,
                    raw_key.clone(),
                    Some(stale_raw.clone()),
                    stale_raw.clone(),
                    0,
                    cx,
                );
                assert!(
                    viewer.scan.preview_ui.loading_original.is_none(),
                    "stale file_revision raw must not be displayed"
                );
                assert!(
                    !viewer
                        .scan
                        .raw_cache
                        .entries
                        .iter()
                        .any(|(_, img, _)| Arc::ptr_eq(img, &stale_raw)),
                    "stale file_revision raw must not enter raw_cache"
                );
            });
        });

        // Byte ceiling (cpu_bytes / 2) is enforced as additional early raw pages land.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let limit = viewer.ledger.policy().cpu_bytes / 2;
                let single_bytes = image_bytes(&early_raw);
                let count = ((limit / single_bytes).min(24) + 2) as u32;
                for page in 1..=count {
                    let key = test_raw_key(&dir, generation, "rev-2", page, false, true);
                    let img = image_of(image::RgbaImage::new(1600, 2000), 0);
                    viewer.scan_land_raw_original(owner, key, Some(img.clone()), img, 0, cx);
                }
                let held_bytes: u64 = viewer
                    .scan
                    .raw_cache
                    .entries
                    .iter()
                    .map(|(.., bytes)| *bytes)
                    .sum();
                assert!(
                    held_bytes <= limit.max(single_bytes),
                    "raw_cache held {held_bytes} bytes above limit {limit}"
                );
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn detection_replacing_cropbox_clears_and_rejects_old_raw_and_paints_mediabox_geometry(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-detection-mediabox", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));

        // Open on a portrait CropBox page with a sharp portrait reader tile (1200x1600).
        let (owner, generation, crop_tile) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let crop_tile = seed_whole_page_tile(viewer, 1, 1200, 1600, false, 30);
                viewer.toggle_scan(window, cx);
                let doc = viewer.shared().unwrap().read(cx);
                (doc.key, doc.generation, crop_tile)
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            let painted = assert_last_frame_not_stretched(viewer, "pre-detection CropBox")
                .expect("pre-detection frame should paint CropBox reader tile");
            assert_eq!(painted, Arc::as_ptr(&crop_tile) as usize);
            let fitted = viewer.scan.preview_ui.last_painted_loading.unwrap().fitted;
            assert!(
                fitted.size.width < fitted.size.height,
                "CropBox tile should paint with portrait aspect"
            );
        });

        // Detection arrives and discovers the real spread in MediaBox (`alternate_view: true`).
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let _ = settle_page1_detection(
                    viewer,
                    &dir,
                    "rev-1",
                    job::Layout::Spread,
                    Some(OutputMode::Bw),
                    true,
                    cx,
                );
            });
        });

        // Next draw must clear the old CropBox hold and NEVER re-borrow the CropBox reader tile.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(
                !viewer.holds_picture(&crop_tile),
                "detection with alternate_view must release the old CropBox stand-in"
            );
            let painted = assert_last_frame_not_stretched(viewer, "after alternate_view detection");
            assert!(
                painted.is_none(),
                "must not re-borrow a CropBox reader tile when detection chose MediaBox"
            );
        });

        // A late pre-detection early raw (alternate_view: false, CropBox) is cached under its own
        // key but MUST NOT be shown on screen.
        let old_raw_key = test_raw_key(&dir, generation, "rev-1", 1, false, true);
        let late_crop_raw = image_of(image::RgbaImage::new(1200, 1600), 0);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_note_raw_basis(&old_raw_key.basis);
                viewer.scan_land_raw_original(
                    owner,
                    old_raw_key.clone(),
                    Some(late_crop_raw.clone()),
                    late_crop_raw.clone(),
                    0,
                    cx,
                );
                assert!(
                    viewer.scan.preview_ui.loading_original.is_none(),
                    "late pre-detection CropBox early raw must never be shown after MediaBox detection"
                );
                assert!(
                    viewer.scan.raw_candidates(&old_raw_key).0.is_some(),
                    "late valid-edition raw may still stay cached under its real RawKey"
                );
            });
        });

        // The MediaBox early raw (landscape 2400x1600, alternate_view: true) IS accepted and
        // painted with its OWN 3:2 landscape geometry rather than the reader's portrait CropBox.
        let media_raw_key = test_raw_key(&dir, generation, "rev-1", 1, true, true);
        let media_raw = image_of(image::RgbaImage::new(2400, 1600), 0);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_land_raw_original(
                    owner,
                    media_raw_key,
                    Some(media_raw.clone()),
                    media_raw.clone(),
                    0,
                    cx,
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            let painted = assert_last_frame_not_stretched(viewer, "MediaBox early raw")
                .expect("MediaBox early raw should paint sharp");
            assert_eq!(painted, Arc::as_ptr(&media_raw) as usize);
            let fitted = viewer.scan.preview_ui.last_painted_loading.unwrap().fitted;
            let ratio = f32::from(fitted.size.width) / f32::from(fitted.size.height);
            assert!(
                (ratio - 1.5).abs() < 0.02,
                "MediaBox spread must paint at its own 3:2 aspect, got {ratio:.3}"
            );
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn margins_changed_twice_during_slow_clean_reuses_cached_early_raw(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-margins-twice-raw-reuse", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));

        let (owner, generation, basis) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let doc = viewer.shared().unwrap().read(cx);
                let (owner, generation) = (doc.key, doc.generation);
                let basis = job::Basis {
                    input: dir.join("sample.pdf"),
                    generation,
                    file_revision: Some("rev-1".into()),
                    copy_of: None,
                };
                (owner, generation, basis)
            })
        });

        // Request #1 finishes preview_raw (with rotation 90°) while preview_cleaned is still slow.
        let unturned_raw = image_of(image::RgbaImage::new(1600, 2000), 0);
        let turned_90 = turned_image(&unturned_raw, 90);
        let raw_key = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.shared().unwrap().update(cx, |doc, _| {
                    doc.scan.options.edit_page(1, |p| p.rotation_degrees = 90);
                });
                let options = viewer.scan_options(cx);
                let raw_key = raw_cache_key(&basis, &options, None, 1);
                viewer.scan_note_raw_basis(&raw_key.basis);
                viewer.scan_land_raw_original(
                    owner,
                    raw_key.clone(),
                    Some(unturned_raw.clone()),
                    turned_90.clone(),
                    90,
                    cx,
                );
                raw_key
            })
        });

        // Change margins twice while no cleaned preview has landed yet (simulating slow cleaning
        // superseded twice): both subsequent requests compute the same RawKey and hit raw_cache
        // without re-running preview_raw, while the sharp original stays held.
        for margin_mm in [12.0_f64, 20.0_f64] {
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.shared().unwrap().update(cx, |doc, cx| {
                        doc.scan.options.margins_mm.left_mm = margin_mm;
                        cx.notify();
                    });
                    viewer.scan_refresh_preview(cx);
                    viewer.scan_sync_loading_original(cx);
                    let options = viewer.scan_options(cx);
                    let next_key = raw_cache_key(&basis, &options, None, 1);
                    assert_eq!(next_key, raw_key);
                    let (cached_raw, cached_turned) = viewer.scan.raw_candidates(&next_key);
                    assert!(
                        cached_raw
                            .as_ref()
                            .is_some_and(|img| Arc::ptr_eq(img, &unturned_raw)),
                        "margin change ({margin_mm}mm) must hit cached unturned raw"
                    );
                    assert!(
                        cached_turned
                            .iter()
                            .any(|(deg, img)| *deg == 90 && Arc::ptr_eq(img, &turned_90)),
                        "margin change ({margin_mm}mm) must hit cached turned raw"
                    );
                    assert!(
                        viewer.scan.holds_loading_original(&turned_90),
                        "margin change ({margin_mm}mm) must keep the held loading original"
                    );
                });
            });
        }

        // Cleaned never landed during those edits, yet generation's raw_cache remained intact.
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.scan_current_preview(cx).is_none());
            assert!(
                viewer
                    .scan
                    .raw_cache
                    .entries
                    .iter()
                    .any(|((k, deg), ..)| k.basis.generation == generation && *deg == 0)
            );
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn resize_retires_unowned_held_original_texture_via_drop_image(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-resize-retire-texture", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));

        // Seed a 1600x2000 reader tile (sharp at 1280x800 @ 2x), open Scan Cleanup, then evict it
        // from doc.tiles while the loading stage still uses it.
        let (tile_ptr, tile_weak) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let tile = seed_whole_page_tile(viewer, 1, 1600, 2000, false, 40);
                let ptr = Arc::as_ptr(&tile) as usize;
                let weak = Arc::downgrade(&tile);
                viewer.toggle_scan(window, cx);
                (ptr, weak)
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            let painted = assert_last_frame_not_stretched(viewer, "frame 0 sharp")
                .expect("1600x2000 tile must paint sharp at 1280x800 @ 2x");
            assert_eq!(painted, tile_ptr);
            assert!(viewer.scan.preview_ui.loading_original.is_some());
        });

        // Fully evict reader tiles from doc.tiles (including draining slots): holds_picture
        // suppresses dropping `tile` during eviction while the original remains on screen.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let mut evicted = viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .tiles
                    .discard_settled(&mut viewer.ledger);
                for _ in 0..3 {
                    evicted.extend(
                        viewer
                            .document
                            .as_mut()
                            .unwrap()
                            .tiles
                            .frame_painted(&mut viewer.ledger),
                    );
                }
                viewer.document.as_mut().unwrap().dropped_stand_ins = evicted;
                let dropped = viewer.retire_painted_tiles(&[], cx);
                assert!(
                    !dropped
                        .iter()
                        .any(|img| Arc::as_ptr(img) as usize == tile_ptr),
                    "eviction must keep held loading original in the atlas while still shown"
                );
                viewer.dropped_image_ptrs.clear();
            });
        });
        cx.read(|cx| {
            assert!(view.read(cx).scan.preview_ui.loading_original.is_some());
        });
        assert_eq!(
            tile_weak.strong_count(),
            2,
            "only the loading hold and the atlas registry should remain"
        );

        // Resize window larger so 1600x2000 is too small at Fit @ 2x: prepaint must clear
        // loading_original and drain the registry to window.drop_image on the same frame.
        cx.simulate_resize(size(px(2400.), px(1800.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            let painted = assert_last_frame_not_stretched(viewer, "after enlarge resize");
            assert!(
                painted.is_none(),
                "resized stage larger than held pixels must paint clean paper"
            );
            assert!(
                viewer.scan.preview_ui.loading_original.is_none(),
                "loading_original must be cleared when too small at Fit"
            );
            assert!(
                viewer.retired_stand_ins.is_empty(),
                "retired_stand_ins must be drained to window.drop_image on the same frame"
            );
            assert!(
                viewer.dropped_image_ptrs.contains(&tile_ptr),
                "evicted held stand-in must be queued and passed to window.drop_image on resize"
            );
            assert_eq!(
                tile_weak.strong_count(),
                0,
                "retired stand-in must have no remaining strong references"
            );
        });

        // Also verify high-density (1x -> 2x) display scale change retires an evicted held tile.
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.simulate_scale_factor_change(1.0);
        let (hidpi_ptr, hidpi_weak) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.close_scan(window, cx);
                let tile = seed_whole_page_tile(viewer, 1, 900, 1100, false, 41);
                let ptr = Arc::as_ptr(&tile) as usize;
                let weak = Arc::downgrade(&tile);
                viewer.toggle_scan(window, cx);
                (ptr, weak)
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let painted = assert_last_frame_not_stretched(view.read(cx), "1x sharp")
                .expect("900x1100 tile must paint sharp at 1280x800 @ 1x");
            assert_eq!(painted, hidpi_ptr);
        });
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let mut evicted = viewer
                    .document
                    .as_mut()
                    .unwrap()
                    .tiles
                    .discard_settled(&mut viewer.ledger);
                for _ in 0..3 {
                    evicted.extend(
                        viewer
                            .document
                            .as_mut()
                            .unwrap()
                            .tiles
                            .frame_painted(&mut viewer.ledger),
                    );
                }
                viewer.document.as_mut().unwrap().dropped_stand_ins = evicted;
                let _ = viewer.retire_painted_tiles(&[], cx);
                viewer.dropped_image_ptrs.clear();
            });
        });
        assert_eq!(hidpi_weak.strong_count(), 2);
        cx.simulate_scale_factor_change(2.0);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(assert_last_frame_not_stretched(viewer, "after 2x scale change").is_none());
            assert!(viewer.scan.preview_ui.loading_original.is_none());
            assert!(viewer.retired_stand_ins.is_empty());
            assert!(
                viewer.dropped_image_ptrs.contains(&hidpi_ptr),
                "high-density scale change must also retire evicted held stand-in via drop_image"
            );
            assert_eq!(hidpi_weak.strong_count(), 0);
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn detection_with_same_view_keeps_original_every_frame_and_hits_raw_cache(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-detection-same-view", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));

        let (owner, generation, basis) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let doc = viewer.shared().unwrap().read(cx);
                let (owner, generation) = (doc.key, doc.generation);
                let basis = job::Basis {
                    input: dir.join("sample.pdf"),
                    generation,
                    file_revision: Some("rev-1".into()),
                    copy_of: None,
                };
                (owner, generation, basis)
            })
        });

        // Pre-detection early raw lands (`alternate_view: false, high_dpi: true`).
        let early_raw = image_of(image::RgbaImage::new(1600, 2000), 0);
        let pre_key = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let options = viewer.scan_options(cx);
                let pre_key = raw_cache_key(&basis, &options, None, 1);
                assert!(!pre_key.alternate_view && pre_key.high_dpi);
                viewer.scan_note_raw_basis(&pre_key.basis);
                viewer.scan_land_raw_original(
                    owner,
                    pre_key.clone(),
                    Some(early_raw.clone()),
                    early_raw.clone(),
                    0,
                    cx,
                );
                pre_key
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let painted = assert_last_frame_not_stretched(view.read(cx), "before same-view detect")
                .expect("early raw must paint sharp before detection");
            assert_eq!(painted, Arc::as_ptr(&early_raw) as usize);
        });

        // Detection arrives with the SAME page view (`alternate_view: false`, `high_dpi: true`).
        let post_key = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let records = settle_page1_detection(
                    viewer,
                    &dir,
                    "rev-1",
                    job::Layout::Single,
                    Some(OutputMode::Bw),
                    false,
                    cx,
                );
                viewer.scan_sync_loading_original(cx);
                assert!(
                    viewer.scan.holds_loading_original(&early_raw),
                    "same-view detection must keep the held original without dropping it"
                );
                let options = viewer.scan_options(cx);
                let post_key = raw_cache_key(&basis, &options, Some(&records), 1);
                assert_eq!(
                    post_key, pre_key,
                    "same-view detection must compute the exact same RawKey"
                );
                let (cached_raw, _) = viewer.scan.raw_candidates(&post_key);
                assert!(
                    cached_raw
                        .as_ref()
                        .is_some_and(|img| Arc::ptr_eq(img, &early_raw)),
                    "same-view detection must hit raw_cache with no second raw drawing"
                );
                post_key
            })
        });
        assert_eq!(post_key.basis.generation, generation);

        // Next frame still paints the exact same original with zero blank frames.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let painted = assert_last_frame_not_stretched(view.read(cx), "after same-view detect")
                .expect("same-view detection must never flash a frame without the original");
            assert_eq!(painted, Arc::as_ptr(&early_raw) as usize);
        });

        // Verify `raw_uses_high_dpi` matches `native/scan-job/src/policy.rs::effective` for
        // per-page layout overrides and rotation replay mismatch.
        let spread_color = job::PageRecord {
            page: 1,
            layout: job::Layout::Spread,
            confidence: 0.95,
            recommended: Some(OutputMode::Color),
            reason: None,
            rotation: 0,
            content: Default::default(),
            cut: Some(0.5),
            conflict: false,
            cohort_conflict: None,
            decision_basis: None,
            text_axis_sideways: false,
            suggested_keep_half: None,
            alternate_view: false,
        };
        let mut opts = Options::default();
        assert!(raw_uses_high_dpi(&opts, 1, Some(&spread_color)));
        // Rotating page 1 invalidates detection replay (`observedLayout`), so Auto falls back to
        // `recommendedOutputMode = Color` (`high_dpi: false`).
        opts.edit_page(1, |p| p.rotation_degrees = 90);
        assert!(!raw_uses_high_dpi(&opts, 1, Some(&spread_color)));
        // Explicit per-page `Spread` override forces per-leaf Auto (`high_dpi: true`).
        opts.edit_page(1, |p| {
            p.layout_override = crate::scan::settings::PageLayout::Spread;
        });
        assert!(raw_uses_high_dpi(&opts, 1, Some(&spread_color)));
        // Explicit per-page `Single` override over document `ForceTwoPage` keeps `Color` low DPI
        // when replay is inactive.
        opts.layout_mode = crate::scan::settings::LayoutMode::ForceTwoPage;
        opts.edit_page(1, |p| {
            p.layout_override = crate::scan::settings::PageLayout::Single;
        });
        assert!(!raw_uses_high_dpi(&opts, 1, Some(&spread_color)));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn detection_with_same_box_sampling_change_keeps_old_sharp_until_new_raw_replaces(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-detection-sampling-change", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));

        let (owner, generation, basis) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let doc = viewer.shared().unwrap().read(cx);
                let (owner, generation) = (doc.key, doc.generation);
                let basis = job::Basis {
                    input: dir.join("sample.pdf"),
                    generation,
                    file_revision: Some("rev-1".into()),
                    copy_of: None,
                };
                (owner, generation, basis)
            })
        });

        let hi_raw = image_of(image::RgbaImage::new(1600, 2000), 0);
        let hi_key = test_raw_key(&dir, generation, "rev-1", 1, false, true);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_note_raw_basis(&hi_key.basis);
                viewer.scan_land_raw_original(
                    owner,
                    hi_key.clone(),
                    Some(hi_raw.clone()),
                    hi_raw.clone(),
                    0,
                    cx,
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let painted = assert_last_frame_not_stretched(view.read(cx), "hi-dpi initial")
                .expect("hi-dpi raw must paint sharp");
            assert_eq!(painted, Arc::as_ptr(&hi_raw) as usize);
        });

        // Detection keeps the SAME page box (`alternate_view: false`) but chooses Color
        // (`high_dpi: false`). Old sharp original MUST stay on screen until the new raw arrives,
        // while `raw_cache` misses for the new `high_dpi: false` key.
        let lo_key = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let records = settle_page1_detection(
                    viewer,
                    &dir,
                    "rev-1",
                    job::Layout::Single,
                    Some(OutputMode::Color),
                    false,
                    cx,
                );
                let options = viewer.scan_options(cx);
                let lo_key = raw_cache_key(&basis, &options, Some(&records), 1);
                assert!(!lo_key.alternate_view && !lo_key.high_dpi);
                assert_ne!(lo_key, hi_key);
                assert!(
                    viewer.scan.raw_candidates(&lo_key).0.is_none(),
                    "sampling change must miss the old high_dpi raw_cache entry"
                );
                lo_key
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let painted =
                assert_last_frame_not_stretched(view.read(cx), "kept same-box while resampled")
                    .expect("same-box sampling change must keep old sharp original until new raw");
            assert_eq!(painted, Arc::as_ptr(&hi_raw) as usize);
        });

        // A late `high_dpi: true` raw must NOT replace the held picture now that target is low DPI.
        let late_hi = image_of(image::RgbaImage::new(1600, 2000), 0);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_land_raw_original(
                    owner,
                    hi_key.clone(),
                    Some(late_hi.clone()),
                    late_hi.clone(),
                    0,
                    cx,
                );
                assert!(viewer.scan.holds_loading_original(&hi_raw));
                assert!(!viewer.scan.holds_loading_original(&late_hi));
            });
        });

        // The new `high_dpi: false` raw arrives and cleanly replaces the old held original.
        let lo_raw = image_of(image::RgbaImage::new(1500, 1875), 0);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_land_raw_original(
                    owner,
                    lo_key.clone(),
                    Some(lo_raw.clone()),
                    lo_raw.clone(),
                    0,
                    cx,
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            let painted = assert_last_frame_not_stretched(viewer, "replaced by lo-dpi raw")
                .expect("new sampling raw must replace old hold");
            assert_eq!(painted, Arc::as_ptr(&lo_raw) as usize);
            assert!(viewer.holds_picture(&lo_raw));
            assert!(!viewer.holds_picture(&hi_raw));
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn sequential_detection_results_keep_same_view_replace_changed_view_and_reuse_cached_view(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-sequential-detections", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));

        let (owner, generation, basis) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let _crop_tile = seed_whole_page_tile(viewer, 1, 1200, 1600, false, 50);
                viewer.toggle_scan(window, cx);
                let doc = viewer.shared().unwrap().read(cx);
                let (owner, generation) = (doc.key, doc.generation);
                let basis = job::Basis {
                    input: dir.join("sample.pdf"),
                    generation,
                    file_revision: Some("rev-1".into()),
                    copy_of: None,
                };
                (owner, generation, basis)
            })
        });

        // Initial CropBox early raw lands (`alternate_view: false, high_dpi: true`).
        let crop_raw = image_of(image::RgbaImage::new(1200, 1600), 0);
        let crop_key = test_raw_key(&dir, generation, "rev-1", 1, false, true);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_note_raw_basis(&crop_key.basis);
                viewer.scan_land_raw_original(
                    owner,
                    crop_key.clone(),
                    Some(crop_raw.clone()),
                    crop_raw.clone(),
                    0,
                    cx,
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            assert_eq!(
                assert_last_frame_not_stretched(view.read(cx), "initial crop raw"),
                Some(Arc::as_ptr(&crop_raw) as usize)
            );
        });

        // Detection result #1: same view (`alternate_view: false, high_dpi: true`) -> kept on
        // screen with zero blank frame and hits raw_cache.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let r1 = settle_page1_detection(
                    viewer,
                    &dir,
                    "rev-1",
                    job::Layout::Single,
                    Some(OutputMode::Bw),
                    false,
                    cx,
                );
                let options = viewer.scan_options(cx);
                let k1 = raw_cache_key(&basis, &options, Some(&r1), 1);
                assert_eq!(k1, crop_key);
                assert!(
                    viewer
                        .scan
                        .raw_candidates(&k1)
                        .0
                        .as_ref()
                        .is_some_and(|img| Arc::ptr_eq(img, &crop_raw))
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            assert_eq!(
                assert_last_frame_not_stretched(view.read(cx), "result #1 same view"),
                Some(Arc::as_ptr(&crop_raw) as usize),
                "result #1 with same view must keep original on every frame"
            );
        });

        // Detection result #2: changed page box (`alternate_view: true`) -> clears CropBox to
        // paper immediately (never borrows reader CropBox tile), misses raw_cache, and accepts
        // the MediaBox raw with 3:2 landscape geometry.
        let media_key = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let r2 = settle_page1_detection(
                    viewer,
                    &dir,
                    "rev-1",
                    job::Layout::Spread,
                    Some(OutputMode::Bw),
                    true,
                    cx,
                );
                let options = viewer.scan_options(cx);
                let k2 = raw_cache_key(&basis, &options, Some(&r2), 1);
                assert!(k2.alternate_view && k2.high_dpi);
                assert!(viewer.scan.raw_candidates(&k2).0.is_none());
                k2
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            assert!(
                assert_last_frame_not_stretched(view.read(cx), "result #2 mediabox paper")
                    .is_none(),
                "result #2 changing page box must clear old CropBox to clean paper"
            );
        });

        let media_raw = image_of(image::RgbaImage::new(2400, 1600), 0);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_land_raw_original(
                    owner,
                    media_key.clone(),
                    Some(media_raw.clone()),
                    media_raw.clone(),
                    0,
                    cx,
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(
                assert_last_frame_not_stretched(viewer, "result #2 mediabox raw"),
                Some(Arc::as_ptr(&media_raw) as usize)
            );
            let fitted = viewer.scan.preview_ui.last_painted_loading.unwrap().fitted;
            assert!(fitted.size.width > fitted.size.height);
        });

        // Detection result #3: switches back to CropBox (`alternate_view: false, high_dpi: true`)
        // -> clears MediaBox immediately and reuses the cached CropBox raw from raw_cache without
        // redrawing it.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let r3 = settle_page1_detection(
                    viewer,
                    &dir,
                    "rev-1",
                    job::Layout::Single,
                    Some(OutputMode::Bw),
                    false,
                    cx,
                );
                let options = viewer.scan_options(cx);
                let k3 = raw_cache_key(&basis, &options, Some(&r3), 1);
                assert_eq!(k3, crop_key);
                assert!(
                    viewer
                        .scan
                        .raw_candidates(&k3)
                        .0
                        .as_ref()
                        .is_some_and(|img| Arc::ptr_eq(img, &crop_raw)),
                    "result #3 returning to CropBox must hit the cached raw"
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(
                assert_last_frame_not_stretched(viewer, "result #3 back to cropbox"),
                Some(Arc::as_ptr(&crop_raw) as usize),
                "result #3 returning to CropBox must drop MediaBox and show cached CropBox sharp"
            );
            let fitted = viewer.scan.preview_ui.last_painted_loading.unwrap().fitted;
            assert!(fitted.size.width < fitted.size.height);
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn first_note_on_mediabox_detected_scan_accepts_early_original_while_cleaned_is_held(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-first-note-mediabox", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));

        let (owner, generation) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_scan(window, cx);
                let doc = viewer.shared().unwrap().read(cx);
                (doc.key, doc.generation)
            })
        });

        // Detection settled on the opened file (`rev-1`) and selected MediaBox (`alternate_view`).
        let records = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                settle_page1_detection(
                    viewer,
                    &dir,
                    "rev-1",
                    job::Layout::Spread,
                    Some(OutputMode::Bw),
                    true,
                    cx,
                )
            })
        });

        // First note creates a private working copy without changing generation: `file_revision`
        // is `None` and `copy_of` preserves `"rev-1"`. Cleaned stage stays held (never finishes).
        let after_note_basis = job::Basis {
            input: dir.join("working-copy.pdf"),
            file_revision: None,
            generation,
            copy_of: Some("rev-1".into()),
        };
        let media_raw = image_of(image::RgbaImage::new(2400, 1600), 0);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let options = viewer.scan_options(cx);
                let raw_key = raw_cache_key(&after_note_basis, &options, Some(&records), 1);
                assert!(
                    raw_key.alternate_view,
                    "records must still fit the first-note private copy via copy_of"
                );
                viewer.scan_note_raw_basis(&raw_key.basis);
                viewer.scan_land_raw_original(
                    owner,
                    raw_key,
                    Some(media_raw.clone()),
                    media_raw.clone(),
                    0,
                    cx,
                );
            });
        });

        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            let painted =
                assert_last_frame_not_stretched(viewer, "after first note on MediaBox scan")
                    .expect("MediaBox early original after first note must paint, not stay paper");
            assert_eq!(painted, Arc::as_ptr(&media_raw) as usize);
            let fitted = viewer.scan.preview_ui.last_painted_loading.unwrap().fitted;
            let ratio = f32::from(fitted.size.width) / f32::from(fitted.size.height);
            assert!(
                (ratio - 1.5).abs() < 0.02,
                "MediaBox spread must paint at its 3:2 aspect, got {ratio:.3}"
            );
        });

        // RawKey uses `Basis::same_bytes`, so switching between the opened basis and the private
        // copy preserves the held original and hits `raw_cache` without redrawing.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let opened_basis = job::Basis {
                    input: dir.join("sample.pdf"),
                    file_revision: Some("rev-1".into()),
                    generation,
                    copy_of: None,
                };
                let options = viewer.scan_options(cx);
                let opened_key = raw_cache_key(&opened_basis, &options, Some(&records), 1);
                viewer.scan_note_raw_basis(&opened_key.basis);
                assert!(viewer.scan.holds_loading_original(&media_raw));
                assert!(
                    viewer
                        .scan
                        .raw_candidates(&opened_key)
                        .0
                        .as_ref()
                        .is_some_and(|img| Arc::ptr_eq(img, &media_raw)),
                    "opened file and first-note copy must share the same raw_cache entry"
                );
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn pressure_counts_a_registered_original_only_once_and_only_when_releasable(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::ReleaseScope;
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-pressure-count", cx);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_pane_visible(false);
                let _ = viewer.release_for_memory(ReleaseScope::DropAll);
                let image = image_of(image::RgbaImage::new(80, 100), 0);
                let bytes = image_bytes(&image);
                let key = test_raw_key(
                    &dir,
                    viewer.shared().unwrap().read(cx).generation,
                    "rev-1",
                    1,
                    false,
                    true,
                );
                viewer.scan_note_painted_original(&image);
                viewer
                    .scan
                    .cache_original(key, Some(image.clone()), &image, 0, bytes * 2);
                let (freed, retired) = viewer.release_for_memory(ReleaseScope::DropAll);
                assert_eq!(freed, 0, "worker still holds the original");
                assert!(retired.is_empty());
                let id = image.id;
                drop(image);
                let (freed, retired) = viewer.free_rebuildable_caches(cx);
                assert_eq!(freed, bytes);
                assert_eq!(retired.len(), 1);
                assert_eq!(retired[0].id, id);
                assert_eq!(viewer.free_rebuildable_caches(cx).0, 0);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    enum TabAction {
        Hide,
        Close,
        Transfer,
    }

    #[gpui::test]
    fn hidden_scan_original_retires_without_another_viewer_frame(cx: &mut gpui::TestAppContext) {
        hidden_scan_original(cx, TabAction::Hide);
    }

    #[gpui::test]
    fn closed_scan_original_retires_in_the_surviving_window(cx: &mut gpui::TestAppContext) {
        hidden_scan_original(cx, TabAction::Close);
    }

    #[gpui::test]
    fn transferred_scan_original_retires_in_the_source_window(cx: &mut gpui::TestAppContext) {
        hidden_scan_original(cx, TabAction::Transfer);
    }

    fn start_delayed_preview(
        dir: &std::path::Path,
        view: &gpui::Entity<Viewer>,
        image: Arc<RenderImage>,
        cx: &mut gpui::VisualTestContext,
    ) -> futures::channel::oneshot::Sender<()> {
        use futures::channel::oneshot;
        let (release, cancelled) = oneshot::channel::<()>();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.dropped_image_ptrs.clear();
                viewer.toggle_scan(window, cx);
                viewer.scan.retire_pending();
                let doc = viewer.shared().unwrap().read(cx);
                let owner = doc.key;
                let raw_key = test_raw_key(dir, doc.generation, "rev-1", 1, false, true);
                viewer.scan_note_raw_basis(&raw_key.basis);
                let (tx, rx) = oneshot::channel();
                let (finished, completion) = oneshot::channel();
                Viewer::scan_receive_original(rx, completion, cx);
                cx.background_executor()
                    .spawn(async move {
                        let _ = tx.send(EarlyRaw {
                            owner,
                            raw_key,
                            raw: Some(image.clone()),
                            turned: image.clone(),
                            turn: 0,
                        });
                        // The cancelled calculation releases its input after the closing frame.
                        let _ = cancelled.await;
                        drop((image, finished));
                    })
                    .detach();
            });
        });
        cx.run_until_parked();
        release
    }

    fn hidden_scan_original(cx: &mut gpui::TestAppContext, action: TabAction) {
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-hidden-worker", cx);
        cx.simulate_resize(size(px(1000.), px(640.)));
        cx.simulate_scale_factor_change(1.);
        let image = image_of(image::RgbaImage::new(800, 1000), 0);
        let id = image.id;
        let ptr = Arc::as_ptr(&image) as usize;
        let weak = Arc::downgrade(&image);
        let release = start_delayed_preview(&dir, &view, image, cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(
                assert_last_frame_not_stretched(view.read(cx), "early"),
                Some(ptr)
            );

            assert!(window.has_image_frame_atlas_entry(id, 0));
            view.update(cx, |viewer, cx| {
                viewer.close_scan(window, cx);
                viewer.set_pane_visible(false);
                match action {
                    TabAction::Close => viewer.close_confirmed(cx),
                    TabAction::Transfer => viewer.release(cx),
                    TabAction::Hide => {}
                }
            });
            window.replace_root(cx, |_, _| gpui::Empty);
            window.draw(cx).clear(cx);
        });
        cx.update(|window, cx| {
            let hidden = matches!(action, TabAction::Hide);
            assert_eq!(
                view.read(cx).painted_scan_originals.contains_key(&id),
                hidden
            );
            assert_eq!(window.has_image_frame_atlas_entry(id, 0), hidden);
        });
        release.send(()).unwrap();
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(view.read(cx).painted_scan_originals.is_empty());
            assert!(!window.has_image_frame_atlas_entry(id, 0));
            if matches!(action, TabAction::Hide) {
                view.update(cx, |viewer, _| {
                    let (_, retired) =
                        viewer.release_for_memory(crate::viewport::ReleaseScope::DropAll);
                    for image in retired {
                        window.drop_image(image).unwrap();
                    }
                });
            }
            assert!(view.read(cx).painted_scan_originals.is_empty());
            assert!(!window.has_image_frame_atlas_entry(id, 0));
            assert!(weak.upgrade().is_none());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn closing_before_cleaned_finishes_retires_each_original_once(cx: &mut gpui::TestAppContext) {
        use futures::{FutureExt as _, StreamExt as _};
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-cancel-after-paint", cx);
        cx.simulate_resize(size(px(1000.), px(640.)));
        cx.simulate_scale_factor_change(1.);
        for cycle in 0..20 {
            let image = image_of(image::RgbaImage::new(800, 1000), 0);
            let ptr = Arc::as_ptr(&image) as usize;
            let weak = Arc::downgrade(&image);
            let release = start_delayed_preview(&dir, &view, image, cx);
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                assert_eq!(
                    assert_last_frame_not_stretched(view.read(cx), "early"),
                    Some(ptr)
                );
                view.update(cx, |viewer, cx| {
                    if cycle % 2 == 0 {
                        assert_eq!(
                            viewer.scan.clear_caches(true, |_| false),
                            0,
                            "the painted hold survives pressure"
                        );
                    }
                    viewer.close_scan(window, cx);
                });
                window.draw(cx).clear(cx);
                assert!(!view.read(cx).dropped_image_ptrs.contains(&ptr));
            });
            cx.run_until_parked();
            let mut changes = cx.notifications(&view);
            release.send(()).unwrap();
            cx.run_until_parked();
            assert_eq!(
                changes.next().now_or_never(),
                Some(Some(())),
                "worker completion must wake the view"
            );
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                window.draw(cx).clear(cx);
                let viewer = view.read(cx);
                assert_eq!(
                    viewer
                        .dropped_image_ptrs
                        .iter()
                        .filter(|&&p| p == ptr)
                        .count(),
                    1
                );
                assert!(viewer.painted_scan_originals.is_empty());
                assert!(weak.upgrade().is_none());
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn releasing_a_borrowed_reader_tile_retires_it_only_after_the_hold_ends(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewport::ReleaseScope;
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-borrow-pressure", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.update(|window, cx| {
            let ptr = view.update(cx, |viewer, cx| {
                let tile = seed_whole_page_tile(viewer, 1, 1600, 2000, false, 42);
                viewer.toggle_scan(window, cx);
                Arc::as_ptr(&tile) as usize
            });
            window.draw(cx).clear(cx);
            assert_eq!(
                assert_last_frame_not_stretched(view.read(cx), "borrowed"),
                Some(ptr)
            );
            for scope in [ReleaseScope::KeepVisiblePage, ReleaseScope::DropAll] {
                let retired = view.update(cx, |viewer, _| viewer.release_for_memory(scope).1);
                let released = retired
                    .iter()
                    .filter(|img| Arc::as_ptr(img) as usize == ptr)
                    .count();
                for image in retired {
                    window.drop_image(image).unwrap();
                }
                window.draw(cx).clear(cx);
                let viewer = view.read(cx);
                let count = released
                    + viewer
                        .dropped_image_ptrs
                        .iter()
                        .filter(|&&p| p == ptr)
                        .count();
                if matches!(scope, ReleaseScope::KeepVisiblePage) {
                    assert_eq!(count, 0);
                    assert_eq!(
                        assert_last_frame_not_stretched(viewer, "retained"),
                        Some(ptr)
                    );
                } else {
                    assert_eq!(count, 1);
                    assert!(viewer.painted_scan_originals.is_empty());
                }
            }
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn early_original_retires_gpu_texture_after_cancel_lru_eviction_and_close(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-early-raw-lru-retire", cx);
        cx.simulate_resize(size(px(1280.), px(800.)));

        let img1 = image_of(image::RgbaImage::new(1600, 2000), 0);
        let img2 = image_of(image::RgbaImage::new(1600, 2000), 0);
        let img3 = image_of(image::RgbaImage::new(1600, 2000), 0);
        let single_bytes = image_bytes(&img1);
        let (ptr1, weak1) = (Arc::as_ptr(&img1) as usize, Arc::downgrade(&img1));
        let (ptr2, weak2) = (Arc::as_ptr(&img2) as usize, Arc::downgrade(&img2));
        let (ptr3, weak3) = (Arc::as_ptr(&img3) as usize, Arc::downgrade(&img3));

        // Constrain raw_cache budget (`cpu_bytes / 2`) to exactly 2 pages so page 3 evicts page 1.
        let (owner, generation) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                if let Some(doc) = viewer.document.as_mut() {
                    let _ = doc.tiles.release_hidden(&mut viewer.ledger);
                }
                let mut policy = viewer.ledger.policy();
                policy.cpu_bytes = single_bytes * 4;
                viewer.ledger = crate::ledger::Ledger::new(policy);
                viewer.toggle_scan(window, cx);
                let doc = viewer.shared().unwrap().read(cx);
                (doc.key, doc.generation)
            })
        });

        // Page 1: early raw lands and paints, cleaned stage is cancelled (never finishes).
        let k1 = test_raw_key(&dir, generation, "rev-1", 1, false, true);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_note_raw_basis(&k1.basis);
                viewer.scan_land_raw_original(
                    owner,
                    k1.clone(),
                    Some(img1.clone()),
                    img1.clone(),
                    0,
                    cx,
                );
                viewer.scan.retire_pending();
            });
        });
        drop(img1);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            assert_eq!(
                assert_last_frame_not_stretched(view.read(cx), "page 1 early raw"),
                Some(ptr1)
            );
        });

        // Page 2: turn page, early raw lands and paints, cleaned cancelled. Page 1 stays cached.
        let k2 = test_raw_key(&dir, generation, "rev-1", 2, false, true);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_page_to(2, cx);
                viewer.scan_land_raw_original(
                    owner,
                    k2.clone(),
                    Some(img2.clone()),
                    img2.clone(),
                    0,
                    cx,
                );
                viewer.scan.retire_pending();
            });
        });
        drop(img2);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            assert_eq!(
                assert_last_frame_not_stretched(view.read(cx), "page 2 early raw"),
                Some(ptr2)
            );
            assert_eq!(weak1.strong_count(), 2, "page 1 is cached and registered");
        });

        // Page 3: turn past the 2-page LRU limit so page 1 is evicted from raw_cache.
        let k3 = test_raw_key(&dir, generation, "rev-1", 3, false, true);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_page_to(3, cx);
                viewer.scan_land_raw_original(
                    owner,
                    k3.clone(),
                    Some(img3.clone()),
                    img3.clone(),
                    0,
                    cx,
                );
                viewer.scan.retire_pending();
            });
        });
        drop(img3);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(
                assert_last_frame_not_stretched(viewer, "page 3 early raw"),
                Some(ptr3)
            );
            assert_eq!(weak1.strong_count(), 0, "evicted page 1 must be released");
            assert!(
                viewer.dropped_image_ptrs.contains(&ptr1),
                "evicted painted page 1 original must be retired via window.drop_image"
            );
        });

        // Close Scan Cleanup and paint a reader frame: remaining painted originals (pages 2 & 3)
        // must also retire via window.drop_image.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.close_scan(window, cx);
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            assert_eq!(weak2.strong_count(), 0);
            assert_eq!(weak3.strong_count(), 0);
            let viewer = view.read(cx);
            let retired_count = [ptr1, ptr2, ptr3]
                .iter()
                .filter(|p| viewer.dropped_image_ptrs.contains(p))
                .count();
            assert_eq!(
                retired_count, 3,
                "all 3 painted early originals must reach window.drop_image"
            );
            assert!(
                viewer.painted_scan_originals.is_empty(),
                "no painted scan original pointer should remain tracked after full retirement"
            );
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn stand_in_refuses_thumbnails_and_late_raw_checks_owner_and_current_basis(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::uneditable_tab("scan-stand-in-and-owner-guard", cx);
        // Tiny stage where a 300x400 thumbnail would otherwise look "sharp".
        cx.simulate_resize(size(px(150.), px(200.)));

        let (owner, generation) = cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let _thumb = seed_whole_page_tile(viewer, 1, 300, 400, true, 60);
                viewer.toggle_scan(window, cx);
                let doc = viewer.shared().unwrap().read(cx);
                (doc.key, doc.generation)
            })
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(
                viewer.scan.preview_ui.loading_original.is_none(),
                "whole_page_stand_in must never borrow a thumbnail even on a tiny stage"
            );
        });

        // Before `prepare` records `latest_raw_basis` (e.g. after reopen), a late early raw is
        // rejected for both cache and display.
        let key = test_raw_key(&dir, generation, "rev-1", 1, false, true);
        let late_before_prepare = image_of(image::RgbaImage::new(1600, 2000), 0);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_land_raw_original(
                    owner,
                    key.clone(),
                    Some(late_before_prepare.clone()),
                    late_before_prepare.clone(),
                    0,
                    cx,
                );
                assert!(viewer.scan.preview_ui.loading_original.is_none());
                assert!(viewer.scan.raw_candidates(&key).0.is_none());
            });
        });

        // Once `latest_raw_basis` is recorded, a callback carrying a different document owner is
        // still rejected even if generation and basis match.
        let wrong_owner_raw = image_of(image::RgbaImage::new(1600, 2000), 0);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.scan_note_raw_basis(&key.basis);
                viewer.scan_land_raw_original(
                    owner.wrapping_add(1),
                    key.clone(),
                    Some(wrong_owner_raw.clone()),
                    wrong_owner_raw.clone(),
                    0,
                    cx,
                );
                assert!(viewer.scan.preview_ui.loading_original.is_none());
                assert!(viewer.scan.raw_candidates(&key).0.is_none());
            });
        });

        let _ = std::fs::remove_dir_all(dir);
    }
}
