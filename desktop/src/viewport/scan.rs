//! The scan cleanup workspace (A22, `scan-cleanup`), after Electron's `ScanCleanupWorkspace.vue`: the
//! document's choices beside its pages, the selected page's original with its content boxes, and the
//! cleaned page as the engine previews it. The review it edits belongs to the shared document
//! (`scan::review`), so closing the workspace keeps the choices and the detection.
//!
//! Every control is one row of a list the keyboard walks with Up and Down: Left and Right change a
//! row's value (a choice, a number, an edge of a content box), Enter or Space toggles or activates it,
//! Control or Command with Z and Shift+Z undo and redo the review's edits, and Escape goes back to
//! the reader. A content box can also be dragged by an edge, a corner or its inside.
//!
//! A preview shows the choices it was rendered with; while a newer one renders the older stays,
//! marked as updating, and a preview of other choices, bytes or detection never replaces a newer one.
use super::Viewer;
use crate::{
    jobs::{self, Stop},
    ocr::session::fill,
    scan::{
        job::Summary,
        job::{self, Layout, Preview},
        review::{Ended, RunEnd},
        settings::{
            Alignment, Binarization, Despeckle, Half, LayoutMode, MARGIN_MAX_MM, Margins, Options,
            OutputMode, PageLayout, ReadingOrder, Rect,
        },
    },
    shell::{settings::Settings, theme::Theme},
};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, FocusHandle, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, Role, SharedString,
    Task, Window, canvas, div, fill as fill_quad, point, prelude::*, px, rgb, size,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

const RAIL: f32 = 320.;
const PAGE_LIST: f32 = 150.;
/// Rows of the page list around the shown page; a long book lists a window of it.
const PAGE_WINDOW: u32 = 150;
/// A preview starts once the choices rest this long, so a run of steps renders once.
const SETTLE: Duration = Duration::from_millis(200);
/// One keyboard step of a content box edge, as a share of the page.
const NUDGE: f64 = 0.005;
/// How near an edge or corner a press grips it.
const GRIP: f32 = 8.;
/// The smallest content box a drag leaves, as a share of the page.
const MIN_BOX: f64 = 0.02;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Side {
    Left,
    Top,
    Right,
    Bottom,
}

impl Side {
    const ALL: [Self; 4] = [Self::Left, Self::Top, Self::Right, Self::Bottom];

    fn direction_key(self) -> &'static str {
        match self {
            Self::Left => "scanCleanup.preview.resizeDirections.w",
            Self::Top => "scanCleanup.preview.resizeDirections.n",
            Self::Right => "scanCleanup.preview.resizeDirections.e",
            Self::Bottom => "scanCleanup.preview.resizeDirections.s",
        }
    }

    fn margin_key(self) -> &'static str {
        match self {
            Self::Left => "scanCleanup.margins.left",
            Self::Top => "scanCleanup.margins.top",
            Self::Right => "scanCleanup.margins.right",
            Self::Bottom => "scanCleanup.margins.bottom",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Back,
    Undo,
    Redo,
    Detection,
    CleanUp,
    CleanUpPage,
    StopRun,
    Output,
    Binarization,
    Layout,
    ReadingOrder,
    Crop,
    SkipBlank,
    MatchSize,
    Alignment,
    Margin(Side),
    Lossless,
    Illumination,
    Despeckle,
    Thickness,
    ResetDocument,
    Page,
    Rotation,
    PageLayout,
    PageOutput,
    Include,
    ContentBox(Half),
    Edge(Half, Side),
    ResetPage,
}

impl Act {
    fn id(self) -> SharedString {
        SharedString::from(
            format!("scan-{self:?}")
                .to_lowercase()
                .replace([' ', '(', ')', ','], "-"),
        )
    }
}

struct Row {
    act: Act,
    label: String,
    value: String,
    toggled: Option<bool>,
    enabled: bool,
    /// A heading shown above the row.
    section: Option<String>,
}

/// A rectangle in normalized coordinates of the turned page.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Area {
    fn side(&self, side: Side) -> f64 {
        match side {
            Side::Left => self.x,
            Side::Top => self.y,
            Side::Right => self.x + self.w,
            Side::Bottom => self.y + self.h,
        }
    }

    /// Moves one side to `to`, kept inside `within` and at least `MIN_BOX` from the opposite side.
    fn with_side(self, side: Side, to: f64, within: Area) -> Area {
        let (mut l, mut t, mut r, mut b) = (self.x, self.y, self.x + self.w, self.y + self.h);
        match side {
            Side::Left => l = to.clamp(within.x, r - MIN_BOX),
            Side::Top => t = to.clamp(within.y, b - MIN_BOX),
            Side::Right => r = to.clamp(l + MIN_BOX, within.x + within.w),
            Side::Bottom => b = to.clamp(t + MIN_BOX, within.y + within.h),
        }
        Area {
            x: l,
            y: t,
            w: r - l,
            h: b - t,
        }
    }

    fn moved(self, dx: f64, dy: f64, within: Area) -> Area {
        Area {
            x: (self.x + dx).clamp(within.x, within.x + within.w - self.w),
            y: (self.y + dy).clamp(within.y, within.y + within.h - self.h),
            ..self
        }
    }
}

/// One cleaned output of the shown preview.
struct Shown {
    half: Half,
    image: Arc<RenderImage>,
    mode: OutputMode,
    /// Where this output's source lies on the turned page.
    region: Area,
    /// The box the engine measured or was given, relative to the page.
    content: Option<Area>,
}

/// What a preview was rendered from: a newer key replaces it, an older never does.
#[derive(Clone, PartialEq, Debug)]
struct Key {
    page: u32,
    settings: String,
    /// The records it read, by identity: none while detection had none for these choices.
    records: usize,
    generation: u64,
}

struct Rendered {
    key: Key,
    original: Arc<RenderImage>,
    /// The turned page's size in pixels of `original`.
    turned: (u32, u32),
    rotation: u16,
    outputs: Vec<Shown>,
    detected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Grip {
    Move,
    Side(Side),
    Corner(Side, Side),
}

struct Drag {
    half: Half,
    grip: Grip,
    start: Point<Pixels>,
    from: Area,
    now: Area,
}

#[derive(Default)]
pub(super) struct Workspace {
    open: bool,
    focus: Option<FocusHandle>,
    row: usize,
    page: u32,
    shown: Option<Rendered>,
    /// The preview asked for and its stop, while it is waited for or renders.
    pending: Option<(Key, Stop)>,
    failed: Option<(Key, String)>,
    drag: Option<Drag>,
    /// Where the original was painted last.
    image: Option<Bounds<Pixels>>,
    /// The last `scan-layout` line written, so a frame that moved nothing writes none.
    logged: String,
    /// The shown page's measured boxes from the current detection records, and the turn they were
    /// measured at: the automatic box, whatever choices the shown preview was rendered with.
    measured: Option<(u16, crate::scan::settings::PerHalf<Rect>)>,
    /// Why the last Clean up was refused.
    refused: Option<&'static str>,
    _preview: Option<Task<()>>,
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

fn output_key(mode: OutputMode) -> &'static str {
    match mode {
        OutputMode::Auto => "scanCleanup.output.autoDescription",
        OutputMode::Bw => "scanCleanup.output.bw",
        OutputMode::Mixed => "scanCleanup.output.mixed",
        OutputMode::Grayscale => "scanCleanup.output.grayscale",
        OutputMode::Color => "scanCleanup.output.color",
    }
}

fn short_mode_key(mode: OutputMode) -> &'static str {
    match mode {
        OutputMode::Auto => "scanCleanup.output.autoShort",
        OutputMode::Bw => "scanCleanup.output.bwShort",
        OutputMode::Mixed => "scanCleanup.output.mixedShort",
        OutputMode::Grayscale => "scanCleanup.output.grayscaleShort",
        OutputMode::Color => "scanCleanup.output.colorShort",
    }
}

fn binarization_key(method: Binarization) -> &'static str {
    match method {
        Binarization::Auto => "scanCleanup.advanced.binarization.auto",
        Binarization::Otsu => "scanCleanup.advanced.binarization.otsu",
        Binarization::Sauvola => "scanCleanup.advanced.binarization.sauvola",
        Binarization::Wolf => "scanCleanup.advanced.binarization.wolf",
    }
}

fn layout_key(mode: LayoutMode) -> &'static str {
    match mode {
        LayoutMode::Auto => "scanCleanup.layout.auto",
        LayoutMode::ForceSingle => "scanCleanup.layout.single",
        LayoutMode::ForceTwoPage => "scanCleanup.layout.twoPage",
    }
}

fn alignment_key(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::Ink => "scanCleanup.pageSize.ink",
        Alignment::TopLeft => "scanCleanup.pageSize.topLeft",
        Alignment::TopCenter => "scanCleanup.pageSize.topCenter",
        Alignment::TopRight => "scanCleanup.pageSize.topRight",
        Alignment::CenterLeft => "scanCleanup.pageSize.centerLeft",
        Alignment::Center => "scanCleanup.pageSize.center",
        Alignment::CenterRight => "scanCleanup.pageSize.centerRight",
        Alignment::BottomLeft => "scanCleanup.pageSize.bottomLeft",
        Alignment::BottomCenter => "scanCleanup.pageSize.bottomCenter",
        Alignment::BottomRight => "scanCleanup.pageSize.bottomRight",
    }
}

fn despeckle_key(level: Despeckle) -> &'static str {
    match level {
        Despeckle::Off => "scanCleanup.advanced.despeckle.off",
        Despeckle::Cautious => "scanCleanup.advanced.despeckle.cautious",
        Despeckle::Normal => "scanCleanup.advanced.despeckle.normal",
        Despeckle::Aggressive => "scanCleanup.advanced.despeckle.aggressive",
    }
}

fn page_layout_key(layout: PageLayout) -> &'static str {
    match layout {
        PageLayout::Auto => "scanCleanup.pages.override.auto",
        PageLayout::Single => "scanCleanup.pages.override.single",
        PageLayout::Spread => "scanCleanup.pages.override.spread",
        PageLayout::KeepLeft => "scanCleanup.pages.override.keepLeft",
        PageLayout::KeepRight => "scanCleanup.pages.override.keepRight",
    }
}

fn half_key(half: Half) -> &'static str {
    match half {
        Half::Full => "scanCleanup.preview.outputHalf.full",
        Half::Left => "scanCleanup.preview.outputHalf.left",
        Half::Right => "scanCleanup.preview.outputHalf.right",
    }
}

/// The value after `current` in `all`, `delta` steps on, wrapping.
fn cycle<T: Copy + PartialEq>(all: &[T], current: T, delta: i32) -> T {
    let index = all.iter().position(|v| *v == current).unwrap_or(0) as i32;
    let len = all.len() as i32;
    all[(index + delta).rem_euclid(len) as usize]
}

fn number(value: &Value, key: &str) -> f64 {
    value[key].as_f64().unwrap_or(0.0)
}

/// The engine's description of one output, on the turned page: its source region and its box.
fn placed(metadata: &Value, rotation: u16) -> Option<(Area, Option<Area>)> {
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

fn image_of(mut rgba: image::RgbaImage, rotation: u16) -> Arc<RenderImage> {
    rgba = match rotation {
        90 => image::imageops::rotate90(&rgba),
        180 => image::imageops::rotate180(&rgba),
        270 => image::imageops::rotate270(&rgba),
        _ => rgba,
    };
    super::rgba_to_bgra(&mut rgba);
    Arc::new(RenderImage::new([image::Frame::new(rgba)]))
}

impl Rendered {
    fn from(key: Key, preview: Preview) -> Self {
        let rotation = preview.page_metadata["rotationDegrees"]
            .as_u64()
            .unwrap_or(0) as u16
            % 360;
        let turned = if rotation % 180 == 90 {
            (preview.original.height(), preview.original.width())
        } else {
            (preview.original.width(), preview.original.height())
        };
        let outputs = preview
            .outputs
            .into_iter()
            .filter_map(|output| {
                let half = output.half();
                let (region, content) = placed(&output.metadata, rotation)?;
                let mode = serde_json::from_value(output.metadata["outputMode"].clone()).ok()?;
                Some(Shown {
                    half,
                    image: image_of(output.composed(), 0),
                    mode,
                    region,
                    content,
                })
            })
            .collect();
        Self {
            key,
            original: image_of(preview.original, rotation),
            turned,
            rotation,
            outputs,
            detected: preview.detected,
        }
    }
}

impl Viewer {
    pub(super) fn scan_open(&self) -> bool {
        self.scan.open
    }

    pub(super) fn toggle_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scan.open {
            self.close_scan(window, cx);
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let focus = self.scan.focus.take().unwrap_or_else(|| cx.focus_handle());
        self.scan = Workspace {
            open: true,
            focus: Some(focus.clone()),
            page: self.page.max(1) as u32,
            ..Default::default()
        };
        let pages = self.pages().len() as u32;
        shared.update(cx, |document, cx| document.open_scan(pages, cx));
        window.focus(&focus, cx);
        self.record(json!({"event": "scan-cleanup", "open": true}));
        cx.notify();
    }

    fn close_scan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, stop)) = &self.scan.pending {
            stop.stop();
        }
        if let Some(shared) = self.shared().cloned() {
            shared.update(cx, |document, cx| {
                document.scan.forget_history();
                drop(document.flush_scan_preferences(cx));
            });
        }
        let focus = self.scan.focus.take();
        self.scan = Workspace {
            focus,
            ..Default::default()
        };
        window.focus(&self.focus, cx);
        self.record(json!({"event": "scan-cleanup", "open": false}));
        cx.notify();
    }

    /// Whether the workspace has the keyboard: its own focus, or the view's, which has nothing else
    /// to do while the workspace stands in for the pages (a restored or activated tab).
    pub(super) fn scan_focused(&self, window: &Window) -> bool {
        self.scan.open
            && (self.focus.is_focused(window)
                || self
                    .scan
                    .focus
                    .as_ref()
                    .is_some_and(|focus| focus.is_focused(window)))
    }

    pub(super) fn scan_history_available(&self, cx: &App) -> (bool, bool) {
        self.shared().map_or((false, false), |shared| {
            let scan = &shared.read(cx).scan;
            (scan.can_undo(), scan.can_redo())
        })
    }

    /// Opens the workspace a checkpoint or a moved view names, without taking the keyboard.
    pub(super) fn scan_restore(&mut self, cx: &mut Context<Self>) {
        if self.scan.open {
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let focus = self.scan.focus.take().unwrap_or_else(|| cx.focus_handle());
        self.scan = Workspace {
            open: true,
            focus: Some(focus),
            page: self.page.max(1) as u32,
            ..Default::default()
        };
        let pages = self.pages().len() as u32;
        shared.update(cx, |document, cx| document.open_scan(pages, cx));
        self.record(json!({"event": "scan-cleanup", "open": true, "restored": true}));
        cx.notify();
    }

    fn scan_options(&self, cx: &App) -> Options {
        self.shared()
            .map(|shared| shared.read(cx).scan.options.clone())
            .unwrap_or_default()
    }

    fn scan_edit(&mut self, edit: impl FnOnce(&mut Options), cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let pages = self.pages().len() as u32;
        shared.update(cx, |document, cx| document.edit_scan(pages, edit, cx));
        cx.notify();
    }

    fn scan_page_count(&self) -> u32 {
        self.pages().len().max(1) as u32
    }

    /// The control rows, in keyboard order.
    fn scan_rows(&self, cx: &App) -> Vec<Row> {
        let Some(shared) = self.shared() else {
            return Vec::new();
        };
        let document = shared.read(cx);
        let review = &document.scan;
        let options = &review.options;
        let strings = &cx.global::<Settings>().active.strings;
        let t = |key: &'static str| strings.text(key).to_owned();
        let on_off = |on: bool| {
            t(if on {
                "scanCleanup.settingsBadges.values.enabled"
            } else {
                "scanCleanup.settingsBadges.values.disabled"
            })
        };
        let page = self.scan.page;
        let page_override = options.page(page);
        let row = |act, label: String, value: String| Row {
            act,
            label,
            value,
            toggled: None,
            enabled: true,
            section: None,
        };
        let toggle = |act, label: String, on: bool| Row {
            toggled: Some(on),
            value: on_off(on),
            ..row(act, label, String::new())
        };
        let mut rows = vec![
            row(Act::Back, t("common.back"), String::new()),
            Row {
                enabled: review.can_undo(),
                ..row(Act::Undo, t("toolbar.undo"), String::new())
            },
            Row {
                enabled: review.can_redo(),
                ..row(Act::Redo, t("toolbar.redo"), String::new())
            },
        ];
        let generation = document.generation;
        let detecting = review.detecting.is_some();
        if review.run.is_some() {
            rows.push(row(Act::StopRun, t("common.cancel"), String::new()));
        } else {
            let ready = review.current(generation).is_some() && !detecting;
            rows.push(Row {
                enabled: ready,
                ..row(Act::CleanUp, t("scanCleanup.cleanUp"), String::new())
            });
            rows.push(Row {
                enabled: ready,
                ..row(
                    Act::CleanUpPage,
                    fill(
                        strings.text("scanCleanup.cleanUpPage"),
                        &[("page", self.scan.page.to_string())],
                    ),
                    String::new(),
                )
            });
        }
        if detecting || review.ended(generation).is_some() {
            rows.push(row(
                Act::Detection,
                t(if detecting {
                    "scanCleanup.detectAll.cancelDetection"
                } else {
                    "scanCleanup.detectAll.action"
                }),
                String::new(),
            ));
        }
        rows.extend([
            Row {
                section: Some(t("scanCleanup.settings.tabs.document")),
                ..row(
                    Act::Output,
                    t("scanCleanup.output.label"),
                    t(output_key(options.output_mode)),
                )
            },
            row(
                Act::Binarization,
                t("scanCleanup.advanced.binarization.label"),
                t(binarization_key(options.binarization)),
            ),
            row(
                Act::Layout,
                t("scanCleanup.layout.label"),
                t(layout_key(options.layout_mode)),
            ),
            row(
                Act::ReadingOrder,
                t("scanCleanup.layout.readingOrder"),
                t(match options.reading_order {
                    ReadingOrder::Ltr => "scanCleanup.layout.leftToRight",
                    ReadingOrder::Rtl => "scanCleanup.layout.rightToLeft",
                }),
            ),
            toggle(Act::Crop, t("scanCleanup.crop.label"), options.crop),
            toggle(
                Act::SkipBlank,
                t("scanCleanup.crop.skipBlank"),
                options.skip_blank_pages,
            ),
            toggle(
                Act::MatchSize,
                t("scanCleanup.pageSize.match"),
                options.match_page_size,
            ),
            row(
                Act::Alignment,
                t("scanCleanup.settings.contentPlacement"),
                t(alignment_key(options.page_alignment)),
            ),
        ]);
        let margins = options.margins_mm;
        for side in Side::ALL {
            let mm = match side {
                Side::Left => margins.left_mm,
                Side::Top => margins.top_mm,
                Side::Right => margins.right_mm,
                Side::Bottom => margins.bottom_mm,
            };
            rows.push(row(
                Act::Margin(side),
                t(side.margin_key()),
                format!("{mm}"),
            ));
        }
        rows.extend([
            toggle(
                Act::Lossless,
                t("scanCleanup.output.preserveOriginalQuality"),
                options.preserve_original_quality,
            ),
            toggle(
                Act::Illumination,
                t("scanCleanup.advanced.normalizeIllumination"),
                options.normalize_illumination,
            ),
            row(
                Act::Despeckle,
                t("scanCleanup.advanced.despeckle.label"),
                t(despeckle_key(options.despeckle_level)),
            ),
            row(
                Act::Thickness,
                t("scanCleanup.advanced.bwThreshold.label"),
                options.thickness.to_string(),
            ),
            Row {
                enabled: *options != Options::default(),
                ..row(
                    Act::ResetDocument,
                    t("scanCleanup.settingsBadges.reset"),
                    String::new(),
                )
            },
            Row {
                section: Some(fill(
                    strings.text("scanCleanup.settings.tabs.page"),
                    &[("page", page.to_string())],
                )),
                ..row(
                    Act::Page,
                    t("scanCleanup.pages.title"),
                    fill(
                        strings.text("scanCleanup.preview.page"),
                        &[
                            ("page", page.to_string()),
                            ("total", self.scan_page_count().to_string()),
                        ],
                    ),
                )
            },
            row(
                Act::Rotation,
                t("scanCleanup.settings.rotation"),
                fill(
                    strings.text("scanCleanup.settings.rotationDegrees"),
                    &[("value", page_override.rotation_degrees.to_string())],
                ),
            ),
            row(
                Act::PageLayout,
                t("scanCleanup.layout.label"),
                t(page_layout_key(page_override.layout_override)),
            ),
            row(
                Act::PageOutput,
                t("scanCleanup.output.pageLabel"),
                page_override.output_mode_override.map_or_else(
                    || t("scanCleanup.pages.outputModeFollowDocument"),
                    |m| t(output_key(m)),
                ),
            ),
            toggle(
                Act::Include,
                t("scanCleanup.pages.includeInOutput"),
                !page_override.excluded,
            ),
        ]);
        if let Some(shown) = self.scan_current_preview() {
            for output in &shown.outputs {
                if output.content.is_none() {
                    continue;
                }
                let half = output.half;
                let half_text = t(half_key(half));
                let manual = page_override.manual_content_boxes.get(half).is_some();
                rows.push(row(
                    Act::ContentBox(half),
                    format!("{} · {half_text}", t("scanCleanup.settings.contentBox")),
                    t(if manual {
                        "scanCleanup.settings.manual"
                    } else {
                        "scanCleanup.settings.automatic"
                    }),
                ));
                let area = self.scan_box(shown, output, &page_override);
                for side in Side::ALL {
                    let label = fill(
                        strings.text("scanCleanup.preview.resizeContent"),
                        &[
                            ("half", half_text.clone()),
                            ("direction", t(side.direction_key())),
                        ],
                    );
                    let value = area.map_or_else(String::new, |area| {
                        format!("{:.1}%", area.side(side) * 100.0)
                    });
                    rows.push(Row {
                        enabled: area.is_some(),
                        ..row(Act::Edge(half, side), label, value)
                    });
                }
            }
        }
        rows.push(Row {
            enabled: page_override != Default::default(),
            ..row(
                Act::ResetPage,
                t("scanCleanup.settings.resetPage"),
                String::new(),
            )
        });
        rows
    }

    /// The shown preview when it is of the page and turn the workspace shows.
    fn scan_current_preview(&self) -> Option<&Rendered> {
        self.scan
            .shown
            .as_ref()
            .filter(|shown| shown.key.page == self.scan.page)
    }

    /// The content box of `output` as the reader sees it: the one being dragged, the manual one, or the
    /// measured one. None while the preview shows the page on another turn.
    fn scan_box(
        &self,
        shown: &Rendered,
        output: &Shown,
        page: &crate::scan::settings::PageOverride,
    ) -> Option<Area> {
        if page.rotation_degrees != shown.rotation {
            return None;
        }
        if let Some(drag) = &self.scan.drag
            && drag.half == output.half
        {
            return Some(drag.now);
        }
        let placed = |rect: &Rect| Area {
            x: output.region.x + rect.x_normalized,
            y: output.region.y + rect.y_normalized,
            w: rect.width_normalized,
            h: rect.height_normalized,
        };
        let measured = self
            .scan
            .measured
            .as_ref()
            .filter(|(rotation, _)| *rotation == shown.rotation)
            .and_then(|(_, boxes)| boxes.get(output.half));
        match page.manual_content_boxes.get(output.half) {
            Some(rect) if rect.rotation_degrees == shown.rotation => Some(placed(rect)),
            // A preview rendered with a manual box reports that box; the records keep the measured one.
            _ => measured.map(placed).or(output.content),
        }
    }

    /// Writes `area` as the manual box of `half` on the shown page.
    fn scan_commit_box(&mut self, half: Half, area: Area, cx: &mut Context<Self>) {
        let Some(shown) = self.scan_current_preview() else {
            return;
        };
        let Some(output) = shown.outputs.iter().find(|o| o.half == half) else {
            return;
        };
        let rect = Rect {
            rotation_degrees: shown.rotation,
            x_normalized: area.x - output.region.x,
            y_normalized: area.y - output.region.y,
            width_normalized: area.w,
            height_normalized: area.h,
        }
        .clamped();
        let page = self.scan.page;
        self.record(json!({"event": "scan-crop", "page": page, "half": half.id(),
            "box": [rect.x_normalized, rect.y_normalized, rect.width_normalized, rect.height_normalized]}));
        self.scan_edit(
            |options| options.edit_page(page, |p| p.manual_content_boxes.set(half, Some(rect))),
            cx,
        );
    }

    fn scan_page_to(&mut self, page: u32, cx: &mut Context<Self>) {
        let page = page.clamp(1, self.scan_page_count());
        if page != self.scan.page {
            self.scan.page = page;
            self.scan.drag = None;
            self.record(json!({"event": "scan-page", "page": page}));
            cx.notify();
        }
    }

    /// Applies a row: `delta` is -1 or 1 for Left and Right, 0 for Enter, Space or a click.
    fn scan_apply(&mut self, act: Act, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let forward = if delta == 0 { 1 } else { delta };
        let page = self.scan.page;
        match act {
            Act::Back => {
                if delta == 0 {
                    self.close_scan(window, cx)
                }
            }
            Act::Undo | Act::Redo => {
                if delta == 0 {
                    self.scan_step(act == Act::Redo, cx)
                }
            }
            Act::Detection => {
                if delta == 0
                    && let Some(shared) = self.shared().cloned()
                {
                    let pages = self.scan_page_count();
                    shared.update(cx, |document, cx| {
                        if document.scan.detecting.is_some() {
                            document.stop_scan_detection(cx);
                        } else {
                            document.scan.retry();
                            document.ensure_scan_detection(pages, cx);
                        }
                    });
                }
            }
            Act::CleanUp | Act::CleanUpPage => {
                if delta == 0
                    && let Some(shared) = self.shared().cloned()
                {
                    let pages = (act == Act::CleanUpPage).then(|| vec![page]);
                    let source = cx.weak_entity();
                    let started = shared.update(cx, |document, cx| {
                        document.start_scan_run(pages, source, cx)
                    });
                    self.record(json!({"event": "scan-run", "page": (act == Act::CleanUpPage).then_some(page),
                        "refused": started.err()}));
                    self.scan.refused = started.err();
                }
            }
            Act::StopRun => {
                if delta == 0
                    && let Some(shared) = self.shared().cloned()
                {
                    shared.update(cx, |document, cx| document.stop_scan_run(cx));
                }
            }
            Act::Output => self.scan_edit(
                |o| o.output_mode = cycle(OutputMode::ALL, o.output_mode, forward),
                cx,
            ),
            Act::Binarization => self.scan_edit(
                |o| o.binarization = cycle(Binarization::ALL, o.binarization, forward),
                cx,
            ),
            Act::Layout => self.scan_edit(
                |o| o.layout_mode = cycle(LayoutMode::ALL, o.layout_mode, forward),
                cx,
            ),
            Act::ReadingOrder => self.scan_edit(
                |o| o.reading_order = cycle(ReadingOrder::ALL, o.reading_order, forward),
                cx,
            ),
            Act::Crop => self.scan_edit(|o| o.crop = !o.crop, cx),
            Act::SkipBlank => self.scan_edit(|o| o.skip_blank_pages = !o.skip_blank_pages, cx),
            Act::MatchSize => self.scan_edit(|o| o.match_page_size = !o.match_page_size, cx),
            Act::Alignment => self.scan_edit(
                |o| o.page_alignment = cycle(Alignment::ALL, o.page_alignment, forward),
                cx,
            ),
            Act::Margin(side) => {
                if delta != 0 {
                    self.scan_edit(
                        |o| {
                            let m = &mut o.margins_mm;
                            let value = match side {
                                Side::Left => &mut m.left_mm,
                                Side::Top => &mut m.top_mm,
                                Side::Right => &mut m.right_mm,
                                Side::Bottom => &mut m.bottom_mm,
                            };
                            *value = (value.round() + f64::from(delta)).clamp(0.0, MARGIN_MAX_MM);
                            *m = Margins::clamped(*m);
                        },
                        cx,
                    )
                }
            }
            Act::Lossless => self.scan_edit(
                |o| o.preserve_original_quality = !o.preserve_original_quality,
                cx,
            ),
            Act::Illumination => {
                self.scan_edit(|o| o.normalize_illumination = !o.normalize_illumination, cx)
            }
            Act::Despeckle => self.scan_edit(
                |o| o.despeckle_level = cycle(Despeckle::ALL, o.despeckle_level, forward),
                cx,
            ),
            Act::Thickness => {
                if delta != 0 {
                    self.scan_edit(
                        |o| o.thickness = (o.thickness + delta as i8).clamp(-5, 5),
                        cx,
                    )
                }
            }
            Act::ResetDocument => {
                if delta == 0 {
                    self.scan_edit(|o| *o = Options::default(), cx)
                }
            }
            Act::Page => self.scan_page_to(page.saturating_add_signed(forward), cx),
            Act::Rotation => self.scan_edit(
                |o| {
                    o.edit_page(page, |p| {
                        let turn = (i32::from(p.rotation_degrees) + 90 * forward).rem_euclid(360);
                        p.rotate_to(turn as u16)
                    })
                },
                cx,
            ),
            Act::PageLayout => self.scan_edit(
                |o| {
                    o.edit_page(page, |p| {
                        p.layout_override = cycle(PageLayout::ALL, p.layout_override, forward)
                    })
                },
                cx,
            ),
            Act::PageOutput => self.scan_edit(
                |o| {
                    o.edit_page(page, |p| {
                        let all: Vec<Option<OutputMode>> = std::iter::once(None)
                            .chain(OutputMode::ALL[1..].iter().copied().map(Some))
                            .collect();
                        p.output_mode_override = cycle(&all, p.output_mode_override, forward)
                    })
                },
                cx,
            ),
            Act::Include => self.scan_edit(|o| o.edit_page(page, |p| p.excluded = !p.excluded), cx),
            Act::ContentBox(half) => {
                if delta == 0 {
                    self.scan_edit(
                        |o| o.edit_page(page, |p| p.manual_content_boxes.set(half, None)),
                        cx,
                    )
                }
            }
            Act::Edge(half, side) => {
                if delta == 0 {
                    return;
                }
                let Some(shown) = self.scan_current_preview() else {
                    return;
                };
                let Some(output) = shown.outputs.iter().find(|o| o.half == half) else {
                    return;
                };
                let options = self.scan_options(cx);
                let Some(area) = self.scan_box(shown, output, &options.page(page)) else {
                    return;
                };
                let moved = area.with_side(
                    side,
                    area.side(side) + NUDGE * f64::from(delta),
                    output.region,
                );
                self.scan_commit_box(half, moved, cx);
            }
            Act::ResetPage => {
                if delta == 0 {
                    self.scan_edit(|o| o.set_page(page, Default::default()), cx)
                }
            }
        }
        cx.notify();
    }

    pub(super) fn scan_step(&mut self, redo: bool, cx: &mut Context<Self>) {
        if let Some(shared) = self.shared().cloned() {
            let pages = self.scan_page_count();
            shared.update(cx, |document, cx| document.step_scan(pages, redo, cx));
            self.record(json!({"event": "scan-history", "redo": redo}));
        }
    }

    /// The workspace's keys. Returns whether it took the key.
    pub(super) fn scan_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.scan_focused(window) {
            return false;
        }
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();
        let m = keystroke.modifiers;
        let command = m.control != m.platform;
        if command && key == "z" {
            self.scan_step(m.shift, cx);
            return true;
        }
        if command && key == "y" && !cfg!(target_os = "macos") {
            self.scan_step(true, cx);
            return true;
        }
        if m.control || m.platform || m.alt {
            return false;
        }
        let rows = self.scan_rows(cx);
        if rows.is_empty() {
            return false;
        }
        let selected = self.scan.row.min(rows.len() - 1);
        let moved = |row: usize| {
            json!({"event": "scan-row", "act": format!("{:?}", rows[row].act), "enabled": rows[row].enabled,
                "value": rows[row].value})
        };
        match key {
            "down" | "up" | "home" | "end" => {
                self.scan.row = match key {
                    "down" => (selected + 1) % rows.len(),
                    "up" => (selected + rows.len() - 1) % rows.len(),
                    "home" => 0,
                    _ => rows.len() - 1,
                };
                self.record(moved(self.scan.row));
            }
            "pagedown" => self.scan_page_to(self.scan.page + 1, cx),
            "pageup" => self.scan_page_to(self.scan.page.saturating_sub(1), cx),
            "left" | "right" if rows[selected].enabled => {
                let delta = if key == "left" { -1 } else { 1 };
                self.scan_apply(rows[selected].act, delta, window, cx);
            }
            "enter" | "space" if !event.is_held && rows[selected].enabled => {
                self.scan_apply(rows[selected].act, 0, window, cx);
            }
            "escape" => self.close_scan(window, cx),
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Asks for the preview the workspace needs now: it starts once the choices rest.
    fn scan_refresh_preview(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (key, records) = {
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
            )
        };
        let asked = |k: &Key| *k == key;
        if self.scan.shown.as_ref().is_some_and(|s| asked(&s.key))
            || self.scan.pending.as_ref().is_some_and(|(k, _)| asked(k))
            || self.scan.failed.as_ref().is_some_and(|(k, _)| asked(k))
        {
            return;
        }
        if let Some((_, stop)) = self.scan.pending.take() {
            stop.stop();
        }
        let stop = Stop::default();
        self.scan.pending = Some((key.clone(), stop.clone()));
        let options = shared.read(cx).scan.options.clone();
        let owner = shared.read(cx).key;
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
                    let preview = job::preview(
                        &supervisor,
                        owner,
                        &basis,
                        &options,
                        records.as_deref(),
                        page,
                        &run,
                    );
                    drop(lease);
                    preview
                })
                .await;
            let _ = viewer.update(cx, |viewer, cx| {
                // Only the preview asked for last may land.
                if viewer.scan.pending.as_ref().map(|(k, _)| k) != Some(&key) {
                    return;
                }
                viewer.scan.pending = None;
                match rendered {
                    Ok(preview) => {
                        let outputs: Vec<Value> = preview
                            .outputs
                            .iter()
                            .map(|o| {
                                json!({"half": o.half().id(), "mode": o.metadata["outputMode"],
                                "binarization": o.metadata["binarizationMode"],
                                "size": [o.image.width(), o.image.height()]})
                            })
                            .collect();
                        viewer.record(json!({"event": "scan-preview", "page": page,
                            "outputs": outputs, "detected": preview.detected}));
                        viewer.scan.shown = Some(Rendered::from(key, preview));
                        viewer.scan.failed = None;
                    }
                    Err(None) => {}
                    Err(Some(error)) => {
                        viewer.record(json!({"event": "scan-preview-failed", "page": page,
                            "code": error.code}));
                        viewer.scan.failed = Some((key, error.code));
                    }
                }
                cx.notify();
            });
        }));
    }

    fn scan_status(&self, cx: &App) -> Option<(String, bool)> {
        let shared = self.shared()?;
        let document = shared.read(cx);
        let strings = &cx.global::<Settings>().active.strings;
        if let Some(run) = &document.scan.run {
            return Some((
                format!(
                    "{} · {}/{}",
                    strings.text("scanCleanup.cleanUp"),
                    run.done,
                    run.total
                ),
                false,
            ));
        }
        if let Some(key) = self.scan.refused {
            return Some((strings.text(key).to_owned(), true));
        }
        match &document.scan.ran {
            Some(RunEnd::Failed(key)) => return Some((strings.text(key).to_owned(), true)),
            Some(RunEnd::Stopped) => {
                return Some((
                    strings.text("scanCleanup.errors.canceled").to_owned(),
                    false,
                ));
            }
            Some(RunEnd::Opened(summary)) => {
                return Some((
                    summary_text(summary, strings),
                    summary.lost_source_content(),
                ));
            }
            None => {}
        }
        if let Some(detecting) = &document.scan.detecting {
            return Some((
                format!(
                    "{} · {}/{}",
                    strings.text("scanCleanup.pages.detecting"),
                    detecting.done,
                    detecting.total
                ),
                false,
            ));
        }
        match document.scan.ended(document.generation) {
            Some(Ended::Failed(_)) => {
                return Some((
                    strings.text("scanCleanup.detectAll.failed").to_owned(),
                    true,
                ));
            }
            Some(Ended::Stopped) => {
                return Some((
                    strings
                        .text("scanCleanup.detectAll.cancelDetection")
                        .to_owned(),
                    false,
                ));
            }
            None => {}
        }
        if self.scan.failed.is_some() {
            return Some((
                strings.text("scanCleanup.preview.unavailable").to_owned(),
                true,
            ));
        }
        if self.scan.pending.is_some() {
            return Some((
                strings
                    .text(if self.scan.shown.is_some() {
                        "scanCleanup.preview.refreshing"
                    } else {
                        "scanCleanup.preview.loading"
                    })
                    .to_owned(),
                false,
            ));
        }
        None
    }

    /// Screen bounds of `area` on the painted original.
    fn scan_screen(&self, area: Area) -> Option<Bounds<Pixels>> {
        let image = self.scan.image?;
        let (x, y) = (f32::from(image.origin.x), f32::from(image.origin.y));
        let (w, h) = (f32::from(image.size.width), f32::from(image.size.height));
        Some(Bounds::new(
            point(px(x + area.x as f32 * w), px(y + area.y as f32 * h)),
            size(px(area.w as f32 * w), px(area.h as f32 * h)),
        ))
    }

    /// Notes where the original and its boxes were painted, for the pointer and for the log.
    fn scan_painted(&mut self, image: Option<Bounds<Pixels>>, scale: f32, cx: &mut Context<Self>) {
        self.scan.image = image;
        let rect = |b: Bounds<Pixels>| {
            [b.origin.x, b.origin.y, b.size.width, b.size.height].map(|v| f64::from(f32::from(v)))
        };
        let options = self.scan_options(cx);
        let page = options.page(self.scan.page);
        let boxes: Vec<Value> = self
            .scan_current_preview()
            .map(|shown| {
                shown
                    .outputs
                    .iter()
                    .filter_map(|output| {
                        let area = self.scan_box(shown, output, &page)?;
                        Some(json!({"half": output.half.id(),
                            "manual": page.manual_content_boxes.get(output.half).is_some(),
                            "rect": rect(self.scan_screen(area)?),
                            "normalized": [area.x, area.y, area.w, area.h]}))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let line = json!({"event": "scan-layout", "page": self.scan.page,
            "image": image.map(rect), "boxes": boxes, "scaleFactor": scale,
            "dragging": self.scan.drag.is_some()});
        let text = line.to_string();
        if text != self.scan.logged {
            self.scan.logged = text;
            self.record(line);
        }
    }

    fn scan_press(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let options = self.scan_options(cx);
        let page = options.page(self.scan.page);
        let p = event.position;
        let mut hit = None;
        for output in self
            .scan_current_preview()
            .map_or(&[][..], |s| &s.outputs[..])
        {
            let shown = self.scan_current_preview().expect("iterating its outputs");
            let Some(area) = self.scan_box(shown, output, &page) else {
                continue;
            };
            let Some(b) = self.scan_screen(area) else {
                continue;
            };
            let near = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs() <= GRIP;
            let (l, t, r, bt) = (
                b.origin.x,
                b.origin.y,
                b.origin.x + b.size.width,
                b.origin.y + b.size.height,
            );
            let inside_x = p.x >= l - px(GRIP) && p.x <= r + px(GRIP);
            let inside_y = p.y >= t - px(GRIP) && p.y <= bt + px(GRIP);
            if !inside_x || !inside_y {
                continue;
            }
            let horizontal = if near(p.x, l) {
                Some(Side::Left)
            } else if near(p.x, r) {
                Some(Side::Right)
            } else {
                None
            };
            let vertical = if near(p.y, t) {
                Some(Side::Top)
            } else if near(p.y, bt) {
                Some(Side::Bottom)
            } else {
                None
            };
            let grip = match (horizontal, vertical) {
                (Some(h), Some(v)) => Grip::Corner(h, v),
                (Some(side), None) | (None, Some(side)) => Grip::Side(side),
                (None, None) => Grip::Move,
            };
            hit = Some((output.half, grip, area));
            break;
        }
        let Some((half, grip, area)) = hit else {
            return;
        };
        self.scan.drag = Some(Drag {
            half,
            grip,
            start: p,
            from: area,
            now: area,
        });
        self.record(json!({"event": "scan-crop-start", "half": half.id(),
            "grip": format!("{grip:?}")}));
        cx.notify();
    }

    fn scan_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let (Some(image), Some(drag)) = (self.scan.image, &self.scan.drag) else {
            return;
        };
        let Some(region) = self.scan_current_preview().and_then(|shown| {
            shown
                .outputs
                .iter()
                .find(|o| o.half == drag.half)
                .map(|o| o.region)
        }) else {
            return;
        };
        let dx =
            f64::from(f32::from(event.position.x - drag.start.x) / f32::from(image.size.width));
        let dy =
            f64::from(f32::from(event.position.y - drag.start.y) / f32::from(image.size.height));
        let from = drag.from;
        let now = match drag.grip {
            Grip::Move => from.moved(dx, dy, region),
            Grip::Side(side) => {
                let d = if matches!(side, Side::Left | Side::Right) {
                    dx
                } else {
                    dy
                };
                from.with_side(side, from.side(side) + d, region)
            }
            Grip::Corner(h, v) => {
                from.with_side(h, from.side(h) + dx, region)
                    .with_side(v, from.side(v) + dy, region)
            }
        };
        if let Some(drag) = &mut self.scan.drag {
            drag.now = now;
        }
        cx.notify();
    }

    fn scan_release(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.scan.drag.take() else {
            return;
        };
        if drag.now != drag.from {
            self.scan_commit_box(drag.half, drag.now, cx);
        }
        cx.notify();
    }

    fn scan_page_list(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let strings = cx.global::<Settings>().active.strings.clone();
        let (records, options) = self
            .shared()
            .map(|shared| {
                let document = shared.read(cx);
                (
                    document.scan.current(document.generation).cloned(),
                    document.scan.options.clone(),
                )
            })
            .unwrap_or_default();
        let total = self.scan_page_count();
        let first = self.scan.page.saturating_sub(PAGE_WINDOW / 2).max(1);
        let last = (first + PAGE_WINDOW).min(total);
        let mut list = div()
            .id("scan-pages")
            .role(Role::List)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.pages.title").to_owned(),
            ))
            .aria_size_of_set(total as usize)
            .flex()
            .flex_col()
            .flex_none()
            .w(px(PAGE_LIST))
            .h_full()
            .min_h_0()
            .gap_1()
            .p_1()
            .border_r_1()
            .border_color(theme.border)
            .overflow_y_scroll();
        for page in first..=last {
            let record = records.as_ref().and_then(|r| r.page(page));
            let own = options.page(page);
            let mut facts = vec![page.to_string()];
            if let Some(record) = record {
                facts.push(
                    strings
                        .text(match record.layout {
                            Layout::Single => "scanCleanup.pages.classification.single",
                            Layout::Spread => "scanCleanup.pages.classification.spread",
                            Layout::Offcut => "scanCleanup.pages.classification.offcut",
                        })
                        .to_owned(),
                );
                if let Some(mode) = record.recommended {
                    facts.push(strings.text(short_mode_key(mode)).to_owned());
                }
            }
            if own.excluded {
                facts.push(strings.text("scanCleanup.pages.excludedBadge").to_owned());
            }
            let customized = own != Default::default();
            let label = facts.join(" · ");
            let selected = page == self.scan.page;
            list = list.child(
                div()
                    .id(("scan-page", page as usize))
                    .role(Role::ListItem)
                    .aria_label(SharedString::from(if customized {
                        format!(
                            "{label} · {}",
                            strings.text("scanCleanup.settings.scope.pageCustomized")
                        )
                    } else {
                        label.clone()
                    }))
                    .aria_selected(selected)
                    .aria_position_in_set(page as usize - 1)
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_sm()
                    .cursor_pointer()
                    .when(selected, |s| s.bg(theme.selected))
                    .when(record.is_some_and(|r| r.conflict), |s| {
                        s.border_1().border_color(theme.warning)
                    })
                    .hover(move |s| s.bg(theme.selected))
                    .child(if customized {
                        format!("● {label}")
                    } else {
                        label
                    })
                    .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                        window.prevent_default()
                    })
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                        viewer.scan_page_to(page, cx)
                    })),
            );
        }
        list.into_any_element()
    }

    fn scan_rail(
        &self,
        rows: Vec<Row>,
        focused: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.scan.row.min(rows.len().saturating_sub(1));
        let mut rail = div()
            .id("scan-settings")
            .role(Role::List)
            .aria_label(SharedString::from(text(cx, "scanCleanup.settings.title")))
            .flex()
            .flex_col()
            .flex_none()
            .w(px(RAIL))
            .h_full()
            .min_h_0()
            .gap_1()
            .p_2()
            .border_r_1()
            .border_color(theme.border)
            .overflow_y_scroll();
        for (index, row) in rows.into_iter().enumerate() {
            if matches!(
                row.act,
                Act::Back
                    | Act::Undo
                    | Act::Redo
                    | Act::Detection
                    | Act::CleanUp
                    | Act::CleanUpPage
                    | Act::StopRun
            ) {
                continue;
            }
            if let Some(section) = row.section.clone() {
                rail = rail.child(
                    div()
                        .id(("scan-section", index))
                        .role(Role::Heading)
                        .pt_2()
                        .text_sm()
                        .text_color(theme.muted)
                        .child(section),
                );
            }
            rail = rail.child(self.scan_row(index, row, focused && index == selected, theme, cx));
        }
        rail.into_any_element()
    }

    fn scan_row(
        &self,
        index: usize,
        row: Row,
        current: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let act = row.act;
        let steps = !matches!(
            act,
            Act::Back
                | Act::Undo
                | Act::Redo
                | Act::Detection
                | Act::CleanUp
                | Act::CleanUpPage
                | Act::StopRun
                | Act::ResetDocument
                | Act::ResetPage
                | Act::ContentBox(_)
        ) && row.toggled.is_none();
        let aria = if row.value.is_empty() {
            row.label.clone()
        } else {
            format!("{} {}", row.label, row.value)
        };
        let role = if row.toggled.is_some() {
            Role::CheckBox
        } else if steps {
            Role::SpinButton
        } else {
            Role::Button
        };
        let arrow = |id: &'static str, glyph: &'static str, delta: i32| {
            div()
                .id(SharedString::from(format!("{}-{id}", act.id())))
                .role(Role::Button)
                .aria_label(SharedString::from(text(
                    cx,
                    if delta < 0 {
                        "common.decrement"
                    } else {
                        "common.increment"
                    },
                )))
                .px_1()
                .rounded_sm()
                .cursor_pointer()
                .hover(move |s| s.bg(theme.selected))
                .child(glyph)
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default()
                })
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.scan.row = index;
                    viewer.scan_apply(act, delta, window, cx);
                    cx.stop_propagation();
                }))
        };
        let mut value = div()
            .flex()
            .items_center()
            .gap_1()
            .text_color(theme.primary);
        if steps && row.enabled {
            value = value.child(arrow("less", "‹", -1));
        }
        value = value.child(div().min_w_0().whitespace_normal().child(row.value));
        if steps && row.enabled {
            value = value.child(arrow("more", "›", 1));
        }
        div()
            .id(act.id())
            .role(role)
            .aria_label(SharedString::from(aria))
            .aria_selected(current)
            .when_some(row.toggled, |s, on| {
                s.aria_toggled(if on {
                    accesskit::Toggled::True
                } else {
                    accesskit::Toggled::False
                })
            })
            .when(current, |s| s.bg(theme.selected).aria_active_descendant())
            .flex()
            .justify_between()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .text_sm()
            .when(!row.enabled, |s| s.opacity(0.45))
            .child(div().min_w_0().whitespace_normal().child(row.label))
            .child(value)
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                window.prevent_default()
            })
            .when(row.enabled, |s| {
                s.cursor_pointer()
                    .hover(move |s| s.bg(theme.selected))
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.scan.row = index;
                        if !steps
                            || matches!(
                                act,
                                Act::Output
                                    | Act::Binarization
                                    | Act::Layout
                                    | Act::ReadingOrder
                                    | Act::Alignment
                                    | Act::Despeckle
                                    | Act::Rotation
                                    | Act::PageLayout
                                    | Act::PageOutput
                            )
                        {
                            viewer.scan_apply(act, 0, window, cx);
                        }
                    }))
            })
            .into_any_element()
    }

    fn scan_toolbar(
        &self,
        rows: &[Row],
        focused: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.scan.row.min(rows.len().saturating_sub(1));
        let mut bar = div()
            .id("scan-toolbar")
            .role(Role::Toolbar)
            .aria_label(SharedString::from(text(cx, "scanCleanup.workspaceTitle")))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_lg()
                    .child(text(cx, "scanCleanup.workspaceTitle")),
            );
        for (index, row) in rows.iter().enumerate() {
            if !matches!(
                row.act,
                Act::Back
                    | Act::Undo
                    | Act::Redo
                    | Act::Detection
                    | Act::CleanUp
                    | Act::CleanUpPage
                    | Act::StopRun
            ) {
                continue;
            }
            let act = row.act;
            let current = focused && index == selected;
            let mut button = div()
                .id(act.id())
                .role(Role::Button)
                .aria_label(SharedString::from(row.label.clone()))
                .aria_selected(current)
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .text_sm()
                .when(current, |s| s.bg(theme.selected).aria_active_descendant())
                .child(row.label.clone())
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default()
                });
            button = if row.enabled {
                button
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.selected))
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.scan.row = index;
                        viewer.scan_apply(act, 0, window, cx)
                    }))
            } else {
                button.opacity(0.45)
            };
            bar = bar.child(button);
        }
        if let Some((message, error)) = self.scan_status(cx) {
            bar = bar.child(
                div()
                    .id("scan-status")
                    .role(if error { Role::Alert } else { Role::Status })
                    .aria_label(SharedString::from(message.clone()))
                    .text_sm()
                    .text_color(if error { theme.warning } else { theme.muted })
                    .child(message),
            );
        }
        bar.into_any_element()
    }

    fn scan_preview(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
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
            for (index, output) in shown.outputs.iter().enumerate() {
                let image = output.image.clone();
                let label = format!(
                    "{} · {}",
                    fill(
                        strings.text("scanCleanup.preview.cleanedAlt"),
                        &[
                            ("page", page.to_string()),
                            ("half", strings.text(half_key(output.half)).to_owned()),
                        ],
                    ),
                    strings.text(short_mode_key(output.mode))
                );
                let (w, h) = {
                    let s = image.size(0);
                    (s.width.0 as f32, s.height.0 as f32)
                };
                cleaned = cleaned.child(
                    div()
                        .id(("scan-output", index))
                        .role(Role::Image)
                        .aria_label(SharedString::from(label))
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(
                            canvas(
                                |_, _, _| {},
                                move |bounds, (), window, _| {
                                    let fitted = fit(bounds, w, h);
                                    window.paint_quad(fill_quad(fitted, rgb(0xffffff)));
                                    let _ = window.paint_image(
                                        fitted,
                                        fitted,
                                        Default::default(),
                                        image.clone(),
                                        0,
                                        false,
                                    );
                                },
                            )
                            .size_full(),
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
        let primary = theme.primary;
        let muted = theme.muted;
        let original_view = div()
            .id("scan-original")
            .role(Role::Image)
            .aria_label(SharedString::from(original_label))
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .child(
                canvas(
                    {
                        let entity = entity.clone();
                        move |bounds, window, cx| {
                            let fitted = original
                                .as_ref()
                                .map(|(_, (w, h))| fit(bounds, *w as f32, *h as f32));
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
                    },
                )
                .size_full(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                    // The keyboard stays with the workspace: its undo follows a drag.
                    window.prevent_default();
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
            .role(Role::Region)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.preview.title").to_owned(),
            ))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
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
                    .child(original_view)
                    .child(cleaned),
            )
            .into_any_element()
    }

    /// Hand the finished cleanup to one window, even with several views of the source.
    pub(super) fn scan_take_output(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        // Linked views observe the same completion. The initiating view gets first claim.
        // If it closed or left this document, another view keeps the result in the background.
        let here = cx.weak_entity();
        let Some(output) = shared.update(cx, |document, cx| {
            document.scan.output.take_if(|pending| {
                pending.source == here
                    || pending
                        .source
                        .upgrade()
                        .is_none_or(|source| source.read(cx).shared() != Some(&shared))
            })
        }) else {
            return;
        };
        self.record(json!({"event": "scan-output", "name": output.document.read(cx).name()}));
        cx.emit(super::TabEvent::ScanOutput {
            document: output.document,
            requested_here: output.source == here,
        });
    }

    /// The summary a cleanup's output shows until the reader dismisses it.
    pub(super) fn scan_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let document = self.shared()?.read(cx);
        let summary = document.scan.made.as_ref()?;
        let strings = &cx.global::<Settings>().active.strings;
        let line = summary_text(summary, strings);
        let warning = summary.lost_source_content();
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        Some(
            div()
                .flex()
                .flex_none()
                .px_3()
                .py_1()
                .gap_3()
                .items_center()
                .bg(theme.overlay)
                .text_sm()
                .text_color(if warning { theme.warning } else { theme.muted })
                .child(
                    div()
                        .id("scan-summary")
                        .role(if warning { Role::Alert } else { Role::Status })
                        .aria_label(SharedString::from(line.clone()))
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .child(line),
                )
                .child(
                    div()
                        .id("scan-summary-dismiss")
                        .role(Role::Button)
                        .cursor_pointer()
                        .text_color(theme.primary)
                        .child(text(cx, "common.dismiss"))
                        .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                            if let Some(shared) = viewer.shared().cloned() {
                                shared.update(cx, |document, cx| {
                                    document.scan.made = None;
                                    cx.notify();
                                });
                            }
                        })),
                )
                .into_any_element(),
        )
    }

    pub(super) fn scan_element(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.scan.open {
            return None;
        }
        self.shared()?;
        self.scan_refresh_preview(cx);
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        let rows = self.scan_rows(cx);
        if self.scan.row >= rows.len() {
            self.scan.row = rows.len().saturating_sub(1);
        }
        let focused = self.scan_focused(window);
        let toolbar = self.scan_toolbar(&rows, focused, &theme, cx);
        let rail = self.scan_rail(rows, focused, &theme, cx);
        let pages = self.scan_page_list(&theme, cx);
        let preview = self.scan_preview(&theme, cx);
        Some(
            div()
                .id("scan-cleanup")
                .role(Role::Region)
                .aria_label(SharedString::from(text(cx, "scanCleanup.workspaceTitle")))
                .when_some(self.scan.focus.clone(), |s, focus| s.track_focus(&focus))
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .bg(theme.chrome)
                .child(toolbar)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_1()
                        .min_h_0()
                        .child(rail)
                        .child(pages)
                        .child(preview),
                )
                .into_any_element(),
        )
    }
}

/// What a finished cleanup says (`scanCleanupRunCoordinator.ts` `handleTerminalState`): pages in and out,
/// what was split, discarded, skipped or left out, and the source pages whose text was not kept.
fn summary_text(summary: &Summary, strings: &crate::shell::catalog::Strings) -> String {
    let mut lines = vec![fill(
        strings.text("scanCleanup.summary"),
        &[
            ("input", summary.input_pages.to_string()),
            ("output", summary.output_pages.to_string()),
        ],
    )];
    for (key, count) in [
        ("scanCleanup.summaryDetails.spreads", summary.spreads_split),
        (
            "scanCleanup.summaryDetails.offcuts",
            summary.offcuts_discarded,
        ),
        (
            "scanCleanup.summaryDetails.blank",
            summary.blank_pages_skipped,
        ),
        (
            "scanCleanup.summaryDetails.excluded",
            summary.excluded_pages,
        ),
    ] {
        if count > 0 {
            lines.push(strings.count(key, count as usize));
        }
    }
    if let Some(omission) = summary
        .source_text_omission
        .as_ref()
        .filter(|o| o.count > 0)
    {
        let listed = omission
            .pages
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let pages = if omission.count as usize > omission.pages.len() {
            fill(
                strings.text("scanCleanup.sourceTextOmittedMorePages"),
                &[
                    ("pages", listed),
                    (
                        "remaining",
                        (omission.count as usize - omission.pages.len()).to_string(),
                    ),
                ],
            )
        } else {
            listed
        };
        lines.push(fill(
            strings.text("scanCleanup.sourceTextOmitted"),
            &[("count", omission.count.to_string()), ("pages", pages)],
        ));
    }
    if summary.accessibility_tags_removed == Some(true) {
        lines.push(
            strings
                .text("scanCleanup.accessibilityTagsRemoved")
                .to_owned(),
        );
    }
    if summary.source_layers_reconstructed == Some(true) {
        lines.push(
            strings
                .text("scanCleanup.sourceLayersReconstructed")
                .to_owned(),
        );
    }
    lines.join(" ")
}

/// `width` × `height` fitted and centred in `bounds`.
fn fit(bounds: Bounds<Pixels>, width: f32, height: f32) -> Bounds<Pixels> {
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

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: Area = Area {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };

    #[test]
    fn an_edge_stays_inside_its_region_and_apart_from_its_opposite() {
        let area = Area {
            x: 0.2,
            y: 0.2,
            w: 0.5,
            h: 0.5,
        };
        let left = area.with_side(Side::Left, -0.3, PAGE);
        assert_eq!(left.x, 0.0);
        assert!((left.w - 0.7).abs() < 1e-9);
        let squeezed = area.with_side(Side::Right, 0.0, PAGE);
        assert!((squeezed.w - MIN_BOX).abs() < 1e-9);
        let half = Area {
            x: 0.5,
            y: 0.0,
            w: 0.5,
            h: 1.0,
        };
        let moved = Area {
            x: 0.6,
            y: 0.1,
            w: 0.3,
            h: 0.3,
        }
        .moved(-0.5, 2.0, half);
        assert_eq!((moved.x, moved.y), (0.5, 0.7));
    }

    #[test]
    fn the_engine_box_lands_on_the_turned_page() {
        let metadata = json!({"inputWidthPx": 1000.0, "inputHeightPx": 2000.0,
            "sourceRegion": {"xPx": 1000.0, "yPx": 0.0, "widthPx": 1000.0, "heightPx": 1000.0},
            "contentBox": {"xPx": 100.0, "yPx": 50.0, "widthPx": 800.0, "heightPx": 900.0}});
        // Turned a quarter: the 1000 × 2000 input is a 2000 × 1000 page, this output its right half.
        let (region, content) = placed(&metadata, 90).unwrap();
        assert_eq!(
            region,
            Area {
                x: 0.5,
                y: 0.0,
                w: 0.5,
                h: 1.0
            }
        );
        let content = content.unwrap();
        assert!((content.x - 0.55).abs() < 1e-9 && (content.y - 0.05).abs() < 1e-9);
        assert!((content.w - 0.4).abs() < 1e-9 && (content.h - 0.9).abs() < 1e-9);
    }

    #[test]
    fn choices_cycle_both_ways() {
        assert_eq!(
            cycle(OutputMode::ALL, OutputMode::Auto, -1),
            OutputMode::Color
        );
        assert_eq!(
            cycle(OutputMode::ALL, OutputMode::Color, 1),
            OutputMode::Auto
        );
        assert_eq!(
            cycle(Binarization::ALL, Binarization::Auto, 3),
            Binarization::Wolf
        );
    }

    #[test]
    fn summary_text_reports_removed_accessibility_tags() {
        let strings = crate::shell::catalog::Strings::new(0);
        let summary = Summary {
            input_pages: 4,
            output_pages: 4,
            accessibility_tags_removed: Some(true),
            ..Default::default()
        };
        let line = summary_text(&summary, &strings);
        assert!(
            line.contains(strings.text("scanCleanup.accessibilityTagsRemoved")),
            "expected accessibility tags notice in: {line}"
        );
        assert!(summary.lost_source_content());
    }
}
