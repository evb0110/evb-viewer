//! Scan cleanup preview stage: header bar, zone editor controls, matched-size banner,
//! single-stage Cleaned/Original canvas, zoom/pan, and source and result PDF tiles.

use super::super::{Viewer, paint_paper};
use super::{
    Area, Key, PreviewViewMode, Rendered, Shown, ZoneDragMode, ZoneKind, ZoneToolMode,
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
        Badge, BadgeSize, BadgeTone, BadgeVariant, IconButton, SegmentOption, SegmentedControl,
        TooltipExt as _, tokens,
    },
};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, FontWeight, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, Role, ScrollEvent, SharedString,
    canvas, div, font, point, prelude::*, px, relative, rgba, size, svg,
};
use serde_json::json;
use std::sync::Arc;

pub(super) const NARROW_PREVIEW_HEIGHT: f32 = 256.;
/// Preview zoom bounds shared with the main reader (`layout::ZOOM_MIN`..=`layout::ZOOM_MAX`).
pub(super) const PREVIEW_ZOOM_MIN: f32 = crate::layout::ZOOM_MIN as f32;
pub(super) const PREVIEW_ZOOM_FIT: f32 = 1.0;
pub(super) const PREVIEW_ZOOM_MAX: f32 = crate::layout::ZOOM_MAX as f32;
const PREVIEW_ZOOM_EPSILON: f32 = 0.001;

pub(super) fn step_preview_zoom(zoom: f32, direction: i8) -> f32 {
    clamp_preview_zoom(crate::layout::step_zoom(f64::from(zoom), direction) as f32)
}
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

pub(in crate::viewport) struct ResultReader {
    pub(in crate::viewport) id: u64,
    pub(in crate::viewport) session: super::super::reader::Client,
    pub(in crate::viewport) pages: Vec<layout::PageBox>,
    revision: Arc<str>,
    mapping: job::OutputPages,
    _pump: gpui::Task<()>,
}

impl Area {
    pub(super) fn from_box(region: Area, rect: &super::Rect) -> Self {
        Self {
            x: region.x + rect.x_normalized,
            y: region.y + rect.y_normalized,
            w: rect.width_normalized,
            h: rect.height_normalized,
        }
        .clamped_to(region)
    }
}

type Picture = (Bounds<Pixels>, Arc<RenderImage>);

fn paint_sheet(pictures: &[Picture], window: &mut gpui::Window) {
    for (rect, image) in pictures {
        let _ = super::super::paint_page_picture(window, *rect, Default::default(), image.clone());
    }
}

impl Viewer {
    pub(super) fn scan_release_result(&mut self) {
        self.scan.demand.clear();
        if let Some(result) = self.scan.result.take()
            && let Some(document) = &mut self.document
        {
            document.tiles.retire_reader(result.id, &mut self.ledger);
        }
    }

    /// Only geometry lives here. Both PDFs use the open reader's queue, tile
    /// ledger, cancellation, uploads and frame retirement.
    pub(super) fn scan_refresh_preview(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (records, settings, _) = self.scan_preview_plan(cx);
        let page = self.scan.page;
        if let Some(records) = &records {
            shared.update(cx, |doc, cx| {
                doc.prepare_scan(records.clone(), self.pages(), cx)
            });
        }
        let owner = shared.read(cx);
        let generation = owner.generation;
        let proof = owner
            .scan
            .preparation
            .as_ref()
            .filter(|p| {
                owner
                    .edits
                    .as_ref()
                    .zip(records.as_ref())
                    .is_some_and(|(e, r)| {
                        p.matches(generation, e.content(), r, &owner.scan.options)
                    })
            })
            .and_then(|p| Some((p.stop.run(), p.shown.as_ref()?)));
        let result_id = proof.map(|(run, p)| !(run * 2 + u64::from(p.corrected.is_some())));
        let changed = self.scan.result.as_ref().map(|r| r.id) != result_id;
        if changed {
            let data = proof.map(|(_, proof)| {
                (
                    proof.opened.reader.clone(),
                    proof.opened.pages.clone(),
                    proof.opened.revision.clone().into(),
                    proof.pages.clone(),
                )
            });
            self.scan_release_result();
            if let (Some(id), Some((reader, pages, revision, mapping)), Some(doc)) =
                (result_id, data, &self.document)
                && let Ok((session, pump)) = self.pump(doc.id, &reader, cx)
            {
                self.scan.result = Some(ResultReader {
                    id,
                    session,
                    pages,
                    revision,
                    mapping,
                    _pump: pump,
                });
            }
        }
        let owner = shared.read(cx);
        let records_id = records.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize);
        if !changed
            && self.scan.geometry.as_ref().is_some_and(|g| {
                g.key.page == page
                    && g.key.generation == generation
                    && g.key.records == records_id
                    && g.key.settings == settings.as_ref()
            })
        {
            return;
        }
        self.scan.demand.clear();
        let options = &owner.scan.options;
        let own = options.page_ref(page);
        let record = records.as_ref().and_then(|r| r.page(page));
        if self.scan_dragging() && self.scan_current_preview(cx).is_none() {
            self.scan_drop_gestures();
        }
        self.scan.media = record
            .and_then(|r| r.alternate_view)
            .map(|view| (page, view));
        let Some(mut sheet) = self.pages().get(page.saturating_sub(1) as usize).copied() else {
            self.scan.geometry = None;
            return;
        };
        if let Some((_, view)) = self.scan.media {
            sheet.view_box = view;
        }
        let rotation = own.rotation_degrees;
        let (w, h) = sheet.turned_size(rotation);
        let size = (w.round().max(1.) as u32, h.round().max(1.) as u32);
        let mapped = self.scan.result.as_ref().and_then(|r| r.mapping.get(&page));
        let mut cut = self.scan_cutter_x(options.layout_mode, None, own, cx);
        if let Some(halves) = mapped {
            cut = halves
                .iter()
                .any(|(side, _)| *side != Half::Full)
                .then_some(cut.unwrap_or(0.5));
        }
        let mode = self
            .scan_preview_output_mode(options, own, cx)
            .unwrap_or(OutputMode::Auto);
        let outputs = Half::ALL
            .into_iter()
            .filter_map(|half| {
                if mapped.is_some_and(|halves| !halves.iter().any(|(side, _)| *side == half)) {
                    return None;
                }
                let region = match (cut, half) {
                    (None, Half::Full) => Area::PAGE,
                    (Some(x), Half::Left)
                        if own.layout_override != super::PageLayout::KeepRight =>
                    {
                        Area { w: x, ..Area::PAGE }
                    }
                    (Some(x), Half::Right)
                        if own.layout_override != super::PageLayout::KeepLeft =>
                    {
                        Area {
                            x,
                            w: 1. - x,
                            ..Area::PAGE
                        }
                    }
                    _ => return None,
                };
                let canvas_size = self
                    .scan
                    .result
                    .as_ref()
                    .and_then(|result| {
                        let (_, n) = result
                            .mapping
                            .get(&page)?
                            .iter()
                            .find(|(side, _)| *side == half)?;
                        let (a, b) = result.pages.get(*n as usize - 1)?.turned_size(0);
                        Some((a as f32, b as f32))
                    })
                    .unwrap_or(((region.w * w) as f32, h as f32));
                Some(Shown {
                    half,
                    mode,
                    region,
                    canvas_size,
                    content: record
                        .filter(|r| r.rotation == rotation)
                        .and_then(|r| r.content.get(half))
                        .map(|r| Area::from_box(region, r)),
                })
            })
            .collect();
        self.scan.geometry = Some(Arc::new(Rendered {
            key: Key {
                page,
                generation,
                settings: settings.to_string(),
                records: records_id,
            },
            turned: size,
            rotation,
            outputs,
            layout_known: record.is_some(),
            layout: (options.layout_mode, own.layout_override, own.manual_split),
        }));
    }

    pub(super) fn scan_current_preview(&self, cx: &gpui::App) -> Option<&Rendered> {
        let shown = self.scan.shown_rendered()?;
        (shown.key.page == self.scan.page
            && shown.key.generation == self.shared()?.read(cx).generation)
            .then_some(shown)
    }

    pub(super) fn scan_awaits_detection(&self, cx: &gpui::App) -> bool {
        self.scan_current_preview(cx)
            .is_some_and(|s| !s.layout_known)
            && self.shared().is_some_and(|s| {
                let review = &s.read(cx).scan;
                review.detecting.is_some() && !review.options.page_ref(self.scan.page).excluded
            })
    }

    fn scan_result_available(&self) -> bool {
        self.scan
            .result
            .as_ref()
            .is_some_and(|result| result.mapping.contains_key(&self.scan.page))
    }

    fn scan_sheet_tiles(
        &self,
        stage: Bounds<Pixels>,
        sheets: &[Bounds<Pixels>],
        scale: f32,
        halves: &[Half],
    ) -> Vec<(crate::tiles::TileKey, Bounds<Pixels>)> {
        use crate::tiles::{self, TileKey};
        let Some(doc) = &self.document else {
            return vec![];
        };
        let mut keys = vec![];
        for (index, rect) in sheets.iter().enumerate() {
            let (document, revision, appearance, page, sheet, turn) =
                if let Some(half) = halves.get(index) {
                    let Some(book) = &self.scan.result else { break };
                    let Some(&(_, n)) = book
                        .mapping
                        .get(&self.scan.page)
                        .and_then(|v| v.iter().find(|(side, _)| side == half))
                    else {
                        break;
                    };
                    let Some(sheet) = book.pages.get(n as usize - 1) else {
                        break;
                    };
                    (book.id, book.revision.clone(), 0, n, *sheet, 0)
                } else {
                    let n = self.scan.page;
                    let Some(mut sheet) = doc.pages.get(n as usize - 1).copied() else {
                        break;
                    };
                    if let Some((_, view)) = self.scan.media {
                        sheet.view_box = view;
                    }
                    (
                        if self.scan.media.is_some() {
                            super::media_id(doc.id)
                        } else {
                            doc.id
                        },
                        doc.revision.clone(),
                        doc.appearance_on(n),
                        n,
                        sheet,
                        self.scan.geometry.as_ref().map_or(0, |g| g.rotation),
                    )
                };
            let (w, h) = sheet.turned_size(turn);
            let density = f64::from(scale)
                * (f64::from(f32::from(rect.size.width)) / w)
                    .max(f64::from(f32::from(rect.size.height)) / h);
            if !density.is_finite() || density <= 0. {
                continue;
            }
            let (rw, rh) = ((w * density).ceil() as u32, (h * density).ceil() as u32);
            let x = |v: Pixels| f32::from(v - rect.left()) * scale;
            let y = |v: Pixels| f32::from(v - rect.top()) * scale;
            let visible = [
                x(stage.left()).floor() as i64,
                y(stage.top()).floor() as i64,
                x(stage.right()).ceil() as i64,
                y(stage.bottom()).ceil() as i64,
            ];
            for tile in tiles::grid(rw, rh, visible, self.options.tile) {
                let [a, b, c, d] = tile.map(|v| px(v as f32 / scale));
                keys.push((
                    TileKey {
                        document,
                        revision: revision.clone(),
                        appearance,
                        page,
                        rotation: (sheet.rotation + turn) % 360,
                        scale: density.to_bits(),
                        raster: (rw, rh),
                        rect: tile,
                    },
                    Bounds::new(rect.origin + point(a, b), size(c, d)),
                ));
            }
        }
        keys
    }

    fn scan_pictures(
        &mut self,
        stage: Bounds<Pixels>,
        sheets: &[Bounds<Pixels>],
        scale: f32,
        halves: &[Half],
        cx: &mut Context<Self>,
    ) -> (Vec<Picture>, bool) {
        let mut keys = self.scan_sheet_tiles(stage, sheets, scale, halves);
        let Some(doc) = &self.document else {
            return (vec![], false);
        };
        self.scan.demand = keys.iter().map(|(k, _)| k.clone()).collect();
        // During the switch, keep a complete source page in place until
        // the same scan in the finished file has all its visible tiles.
        let mut original = false;
        if !halves.is_empty()
            && !doc.tiles.all_ready(&self.scan.demand)
            && let Some(shown) = &self.scan.geometry
        {
            let (w, h) = shown.turned;
            let source = zoomed_bounds(
                fit(stage, w as f32, h as f32),
                self.scan.zoom,
                self.scan.pan,
            );
            let fallback = self.scan_sheet_tiles(stage, &[source], scale, &[]);
            if doc.tiles.all_ready(fallback.iter().map(|(k, _)| k)) {
                self.scan
                    .demand
                    .extend(fallback.iter().map(|(k, _)| k.clone()));
                original = true;
                keys = fallback;
            }
        }
        if halves.is_empty()
            && let ([sheet], Some((probe, _))) = (sheets, keys.first())
            && !doc.tiles.all_ready(&self.scan.demand)
            && let Some((available, _)) = doc.tiles.whole_page_stand_in(probe)
        {
            // Borrow a complete reader picture during a resize or on entry.
            // The request remains for this stage's exact device scale.
            keys = vec![(available.clone(), *sheet)];
        }
        self.plan_scan_thumbnails(cx);
        let Some(doc) = &mut self.document else {
            return (vec![], false);
        };
        let mut ready = vec![];
        for (key, rect) in keys {
            if let Some(image) = doc.tiles.image(&key).cloned() {
                doc.tiles.painted(&key, &mut self.ledger);
                ready.push((rect, image));
            }
        }
        (ready, original)
    }
    /// Whether the stage shows the source page: chosen, held for comparison, or all there is.
    pub(super) fn scan_showing_original(&self, cx: &gpui::App) -> bool {
        if let Some(drag) = &self.scan.cutter_drag {
            return drag.original;
        }
        self.scan.drag.is_some()
            || self.scan.zone_drag.is_some()
            || self.scan.zone_mode != ZoneToolMode::Off
            || self.scan.crop_focus.is_some()
            || !self.scan_result_available()
            || self.scan_current_preview(cx).is_none()
            || self.scan_awaits_detection(cx)
            || self.scan.compare_original_held
            || self.scan.preview_view_mode == PreviewViewMode::Original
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
        self.scan_preview_records(cx)
            .and_then(|records| records.page(self.scan.page).and_then(|rec| rec.recommended))
            .filter(|&mode| mode != OutputMode::Auto)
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
        self.scan_zoom_around(zoom, ZoomFocus::Center, cx);
        if is_fit_zoom(self.scan.zoom) {
            self.scan_rest_pan();
        }
    }

    /// Zooms keeping the point of the sheet at `focus`, or the nearest one, in place.
    fn scan_zoom_around(&mut self, zoom: f32, focus: ZoomFocus, cx: &mut Context<Self>) {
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
            &[("zoom", zoom_label)],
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
                    .child(strings.text("scanCleanup.preview.zoomFit").to_owned()),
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
                if viewer.scan.zone_editing {
                    viewer.scan_close_zones();
                } else {
                    viewer.scan.zone_editing = true;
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
                self.scan.zone_mode,
            )
            .disabled(running)
            .on_change(move |mode, _, cx| {
                kind_entity.update(cx, |viewer, cx| {
                    viewer.scan.crop_focus = None;
                    viewer.scan.zone_mode = mode;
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

        let message_row: Option<AnyElement> = if needs_mixed_note {
            Some(
                div()
                    .id("scan-zone-message")
                    .flex()
                    .flex_wrap()
                    .items_center()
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
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(px(tokens::SPACE_SM * scale))
            .px(px(tokens::SPACE_9XL * scale))
            .py(px(tokens::SPACE_SM * scale))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.chrome)
            .items_center()
            .justify_between()
            .child(left_controls.children(message_row))
            .child(right_controls)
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
        let page = self.scan.page;
        let shown = self.scan_current_preview(cx);
        let options = self.scan_options(cx);
        let own = options.page(page);
        let running = self.scan_run_in_progress(cx);
        let wait = self.scan_geometry_wait(cx);
        // The view stays the reader's while the tools on the picture wait.
        let held = running || wait.is_some();
        let showing_original = self.scan_showing_original(cx);
        let can_pan = self.scan.zoom > PREVIEW_ZOOM_FIT + PREVIEW_ZOOM_EPSILON;
        let is_panning = self.scan.preview_ui.pan_drag.is_some();
        let overlay_colors = OverlayColors {
            info: theme.info,
            warning: amber,
            chrome: theme.chrome,
        };
        let theme_copy = *theme;
        let awaits_detection = self.scan_awaits_detection(cx);
        let detecting_text = fill(
            strings.text("scanCleanup.pages.detectionPending"),
            &[("page", page.to_string())],
        );

        let checking = awaits_detection;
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
            let empty_message = if !showing_original && own.excluded {
                Some(strings.text("scanCleanup.preview.excluded").to_owned())
            } else if !showing_original && shown.outputs.is_empty() {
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
                let rotation_matches = self.scan_geometry_matches(&own, cx);
                let cutter_paint = (rotation_matches && !awaits_detection)
                    .then(|| {
                        let state = CutterState {
                            dragging: self.scan.cutter_drag.as_ref().is_some_and(|d| d.moved),
                            focused: self.scan_cutter_handle_focused(window),
                            quiet: false,
                        };
                        self.scan_cutter_x(options.layout_mode, Some(shown), &own, cx)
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
                    && self.scan_original_boxes_shown(&options, cx);
                shaded_crop =
                    show_original_boxes && boxes.iter().any(|item| item.area != item.region);
                let (orig_w, orig_h) = shown.turned;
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
                                        let (pictures, _) = entity_orig.update(cx, |viewer, cx| {
                                            viewer.scan_measure_fit(
                                                bounds,
                                                unzoomed,
                                                orig_h as f32,
                                                cx,
                                            );
                                            viewer.scan_painted(Some(fitted), scale_factor, cx);
                                            viewer.scan_pictures(
                                                bounds,
                                                &[fitted],
                                                scale_factor,
                                                &[],
                                                cx,
                                            )
                                        });
                                        let over = window
                                            .insert_hitbox(bounds, gpui::HitboxBehavior::Normal);
                                        let over = Stage { hitbox: over, held };
                                        (fitted, pictures, over)
                                    },
                                    move |_, (fitted, image, over), window, cx| {
                                        if image.is_empty() {
                                            return;
                                        }
                                        paint_paper(window, fitted, zoom);
                                        paint_sheet(&image, window);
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
                let order = self.scan_display_order(options.reading_order, cx);
                let ordered_outputs = ordered_cleaned_outputs(&shown.outputs, order);
                let mut canvas_sizes: Vec<(f32, f32)> = Vec::with_capacity(ordered_outputs.len());
                let mut output_halves: Vec<Half> = Vec::with_capacity(ordered_outputs.len());
                let mut paint_outputs = Vec::with_capacity(ordered_outputs.len());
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
                    paint_outputs.push(super::overlays::margin_guide(output.canvas_size, resolved));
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
                                        let (pictures, fallback) =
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
                                                viewer.scan_pictures(
                                                    bounds,
                                                    &half_rects,
                                                    scale_factor,
                                                    &output_halves,
                                                    cx,
                                                )
                                            });
                                        let over = window
                                            .insert_hitbox(bounds, gpui::HitboxBehavior::Normal);
                                        let over = Stage { hitbox: over, held };
                                        (half_rects, pictures, fallback, over)
                                    },
                                    move |_, (half_rects, pictures, fallback, over), window, cx| {
                                        if fallback || pictures.is_empty() {
                                            paint_sheet(&pictures, window);
                                            return;
                                        }
                                        if half_rects.is_empty() {
                                            return;
                                        }

                                        for &rect in &half_rects {
                                            paint_paper(window, rect, zoom);
                                        }
                                        paint_sheet(&pictures, window);
                                        for (item, &rect) in paint_outputs.iter().zip(&half_rects) {
                                            paint_cleaned_overlays(
                                                window,
                                                rect,
                                                margin_guide.then_some(*item),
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
                                return;
                            }
                            if event.click_count == 2 {
                                viewer.scan_toggle_zoom(Some(event.position), cx);
                            } else if viewer.scan.zoom > PREVIEW_ZOOM_FIT + PREVIEW_ZOOM_EPSILON {
                                viewer.scan_start_pan(event.position, cx);
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(|viewer, event: &MouseMoveEvent, _, cx| {
                        if event.dragging() && !viewer.scan_move_pan(event.position, cx) {
                            viewer.scan_cleaned_cutter_move(event, cx);
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|viewer, _: &MouseUpEvent, _, cx| {
                            viewer.scan_finish_pan(cx);
                            viewer.scan_cleaned_cutter_release(cx);
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|viewer, _: &MouseUpEvent, _, cx| {
                            viewer.scan_finish_pan(cx);
                            viewer.scan_cleaned_cutter_release(cx);
                        }),
                    )
                    .into_any_element()
            };

            div()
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
                .into_any_element()
        } else {
            div().flex_1().into_any_element()
        };
        let stage_top_pad = if reserve_size_banner {
            (tokens::CONTROL_HEIGHT_SM + tokens::SPACE_SM * 2.0) * scale
        } else {
            0.0
        };
        let stage = div()
            .id("scan-preview-stage")
            .debug_selector(|| "scan-preview-stage".into())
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
                let rotated = (300., 200.);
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
