//! Optimize PDF (A14, Track J parity), after `PdfOptimizeDialog.vue`,
//! `PdfOptimizePreviewCompare.vue`, and `useDocumentWorkspaceOptimizeDialog.ts`.
//! Opening it inspects the document: the summary header (file name, size, pages,
//! image share, resolution, image kinds, scanned pages), the preset it recommends,
//! and whether Optimize may rewrite it at all. The reader picks a preset via
//! `ui::RadioCardGroup` or customizes settings inside `ui::Disclosure`, then
//! Optimize runs with `ui::ProgressBar` and Cancel. Unsaved edits are saved first
//! (`saveIfDirty`). A ready copy shows localized sizes, reduction badge, diagnostic
//! chips, Compare Presets strip, and an Inspect sample page preview compare toolbar
//! and fixed-height stage; Save Copy… writes it to a new file that this tab then
//! opens, leaving the source unchanged.
use super::{AfterOcr, Dialog, Panel, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::{
    engine::Error,
    jobs::{self, Stop, files},
    pilot_edit::{
        PilotEdit,
        optimize::{
            self, COLORS, Candidate, Choice, DPI_BOUNDS, DPI_CHOICES, Inspection, Optimized,
            PRESETS, QUALITY_BOUNDS, SCALE_CHOICES, Settings as Values,
        },
    },
    shell::{
        catalog::Strings,
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::{
        self, Badge, BadgeSize, BadgeTone, BadgeVariant, Checkbox, CheckboxSize, DialogButton,
        Disclosure, IconButton, Kept, NumberChanged, NumberCommitted, NumberDensity, NumberField,
        NumberFieldConfig, ProgressBar, RadioCard, RadioCardGroup, RadioCardVariant, SegmentOption,
        SegmentedControl, Select, SelectChanged, SelectOption, Slider, SliderChanged, SliderRange,
        SliderReleased, TooltipExt as _, tokens,
    },
    workspace::close::{Job, JobKind},
};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, Focusable as _, FontWeight, Hsla, KeyDownEvent,
    MouseButton, MouseDownEvent, RenderImage, Role, ScrollHandle, SharedString, Subscription,
    Toggled, Window, div, font, img, prelude::*, px, relative, rgba, svg,
};
use serde_json::json;
use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

const DEFAULT_CUSTOM_DPI: u32 = 300;
const INSPECTOR_LABEL_WIDTH: f32 = 196.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DpiChoice {
    Original,
    Preset(u32),
    Custom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PreviewLayout {
    #[default]
    SideBySide,
    BeforeAfter,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PreviewSide {
    Before,
    #[default]
    After,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PreviewZoom {
    #[default]
    Fit,
    Actual,
}

#[derive(Clone)]
enum PreviewContent {
    Ready {
        before: Arc<RenderImage>,
        after: Arc<RenderImage>,
        before_partial: bool,
        after_partial: bool,
        width: u32,
        height: u32,
    },
    Unavailable,
}

type PreviewKey = (PathBuf, PathBuf, u32);

/// Sample page comparison state (`PdfOptimizePreviewCompare.vue`).
struct Preview {
    pages: Vec<u32>,
    at: usize,
    layout: PreviewLayout,
    side: PreviewSide,
    zoom: PreviewZoom,
    content: Kept<PreviewKey, PreviewContent>,
}

impl Preview {
    fn new(pages: Vec<u32>) -> Self {
        Self {
            pages,
            at: 0,
            layout: PreviewLayout::default(),
            side: PreviewSide::default(),
            zoom: PreviewZoom::default(),
            content: Kept::new(),
        }
    }
}

enum State {
    Choosing,
    /// Unsaved edits are being saved; the run starts when Save publishes.
    Saving,
    Running(Run),
    Ready(Arc<Candidate>, u64),
    /// Why a run made no copy (or saved after document edited meanwhile).
    Notice(&'static str, String, Option<&'static str>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Preparing,
    Rendering,
    Assembling,
    CompressingImages,
    Optimizing,
    Validating,
}

struct Run {
    stop: Stop,
    done: u32,
    total: u32,
    stage_started: Instant,
}

impl Run {
    fn new(stop: Stop) -> Self {
        Self {
            stop,
            done: 0,
            total: 0,
            stage_started: Instant::now(),
        }
    }

    // The optimization engine reports two ticks per page followed by four closing ticks.
    fn stage(&self) -> Stage {
        let Some(page_ticks) = self.total.checked_sub(4) else {
            return Stage::Preparing;
        };
        match self.done.saturating_sub(page_ticks) {
            0 if self.done == 0 || !self.done.is_multiple_of(2) => Stage::Rendering,
            0 => Stage::Assembling,
            1 => Stage::CompressingImages,
            2 => Stage::Optimizing,
            _ => Stage::Validating,
        }
    }

    fn percent(&self) -> i64 {
        match self.stage() {
            Stage::Preparing => 0,
            Stage::Rendering | Stage::Assembling => {
                let done = u64::from(self.done);
                let pages = u64::from((self.total - 4) / 2);
                (20 * (3 * done.div_ceil(2) + done / 2))
                    .checked_div(pages)
                    .unwrap_or(0) as i64
            }
            Stage::CompressingImages => 80,
            Stage::Optimizing => 85,
            Stage::Validating if self.done == self.total => 99,
            Stage::Validating => 90,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AlertTone {
    Info,
    Warning,
    Success,
}

pub(in crate::viewport) struct OptimizeDialog {
    preset: usize,
    /// Set once the reader picks a preset or customizes any setting; prevents late async
    /// inspection from overwriting their choice.
    user_selected_preset: bool,
    /// The reader's own settings when custom mode is active (`None` means named `preset`).
    custom: Option<Values>,
    /// Whether the "Customize settings" disclosure is expanded.
    custom_open: bool,
    body_scroll: ScrollHandle,
    reveal_max_resolution: Rc<Cell<bool>>,
    reveal_notice: Rc<Cell<bool>>,
    notice_detail: Option<String>,
    notice_details_open: bool,
    /// Whether the "Custom" DPI segment is explicitly selected.
    custom_dpi_chosen: bool,
    /// The PDF/A level the copy would lose, and whether the reader accepted it.
    pdfa: Option<(String, bool)>,
    /// The document was opened with a password. Its working bytes no longer show it.
    protected: bool,
    /// Background inspection result (`Some(None)` when inspection failed).
    inspection: Kept<PathBuf, Option<Inspection>>,
    state: State,
    _run: Option<gpui::Task<()>>,
    edit_generation: Option<u64>,
    /// Localized reduction each named preset reached in this session (`presetResults`).
    results: [Option<String>; 5],
    /// Open sample page preview (`None` when collapsed).
    preview: Option<Preview>,
    /// True while Save Copy chooser or file write is in flight (guards against double-click).
    is_saving: bool,
    /// Error from the last Save Copy write attempt, rendered in `State::Ready` so the
    /// candidate stays ready for retry.
    save_error: Option<String>,
    /// Stateful controls owned by the dialog.
    dpi_field: Entity<NumberField>,
    quality_slider: Entity<Slider>,
    preview_page_select: Entity<Select<u32>>,
    _subscriptions: Vec<Subscription>,
}

/// The rows of the custom settings, in order (for keyboard/diagnostic stepping).
const CUSTOM_ROWS: [&str; 9] = [
    "mode",
    "dpi",
    "scale",
    "color",
    "quality",
    "scope",
    "flate",
    "lossless-images",
    "thumbnails",
];

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

pub(super) fn image_of(rgba: image::RgbaImage) -> Arc<RenderImage> {
    let mut rgba = rgba;
    super::super::rgba_to_bgra(&mut rgba);
    Arc::new(RenderImage::new([image::Frame::new(rgba)]))
}

impl Drop for OptimizeDialog {
    fn drop(&mut self) {
        self.stop();
    }
}

impl OptimizeDialog {
    fn new(window: &mut Window, cx: &mut Context<Viewer>) -> Self {
        let strings = cx.global::<Settings>().active.strings.clone();
        // `balancedScanned` until inspection recommends one.
        let initial_preset = 2;
        let initial_values = Values::of_preset(initial_preset);
        let dpi_field = NumberField::new(
            NumberFieldConfig::range(f64::from(DPI_BOUNDS.0), f64::from(DPI_BOUNDS.1), 1.0)
                .precision(0),
            Some(f64::from(
                initial_values.max_dpi.unwrap_or(DEFAULT_CUSTOM_DPI),
            )),
            strings.text("optimizePdf.custom.customDpiInput"),
            cx,
        );
        let quality_slider = Slider::new(
            SliderRange {
                min: f32::from(QUALITY_BOUNDS.0),
                max: f32::from(QUALITY_BOUNDS.1),
                step: 1.0,
            },
            f32::from(initial_values.jpeg_quality),
            cx,
        );
        let preview_page_select = Select::new(Vec::new(), None, cx);

        let subscriptions = vec![
            cx.subscribe_in(
                &dpi_field,
                window,
                |viewer, _, event: &NumberChanged, _, cx| {
                    if let Some(value) = event.0 {
                        viewer.optimize_set_custom_dpi(value, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &dpi_field,
                window,
                |viewer, _, event: &NumberCommitted, _, cx| {
                    if let Some(value) = event.0 {
                        viewer.optimize_set_custom_dpi(value, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &quality_slider,
                window,
                |viewer, slider, event: &SliderChanged, window, cx| {
                    viewer.optimize_set_quality(slider, event.0, window, cx);
                },
            ),
            cx.subscribe_in(
                &quality_slider,
                window,
                |viewer, slider, event: &SliderReleased, window, cx| {
                    viewer.optimize_set_quality(slider, event.0, window, cx);
                },
            ),
            cx.subscribe_in(
                &preview_page_select,
                window,
                |viewer, _, event: &SelectChanged<u32>, _, cx| {
                    viewer.optimize_select_preview_page(event.0, cx);
                },
            ),
        ];

        Self {
            preset: initial_preset,
            user_selected_preset: false,
            custom: None,
            custom_open: false,
            body_scroll: ScrollHandle::new(),
            reveal_max_resolution: Rc::new(Cell::new(false)),
            reveal_notice: Rc::new(Cell::new(false)),
            notice_detail: None,
            notice_details_open: false,
            custom_dpi_chosen: false,
            pdfa: None,
            protected: false,
            inspection: Kept::new(),
            state: State::Choosing,
            _run: None,
            edit_generation: None,
            results: Default::default(),
            preview: None,
            is_saving: false,
            save_error: None,
            dpi_field,
            quality_slider,
            preview_page_select,
            _subscriptions: subscriptions,
        }
    }

    pub(super) fn running(&self) -> bool {
        matches!(self.state, State::Running(..))
    }

    /// A run, the Save before it, or the writing of its copy is under way.
    pub(super) fn working(&self) -> bool {
        self.is_running() || self.is_saving
    }

    fn current(
        &self,
        generation: u64,
        shared: &crate::workspace::document::SharedDocument,
    ) -> bool {
        shared.generation == generation
            && !shared.dirty()
            && self.edit_generation == shared.edits.as_ref().map(PilotEdit::generation)
    }

    fn changed_notice(cx: &App) -> State {
        State::Notice(
            "optimizePdf.notice.documentChangedTitle",
            text(cx, "optimizePdf.notice.documentChanged"),
            None,
        )
    }

    fn stop(&self) {
        if let State::Running(run) = &self.state {
            run.stop.stop();
        }
    }

    fn choice(&self) -> Choice {
        match &self.custom {
            Some(values) => Choice::Custom(values.clone()),
            None => Choice::Preset(self.preset),
        }
    }

    fn effective_settings(&self) -> Values {
        self.custom
            .clone()
            .unwrap_or_else(|| Values::of_preset(self.preset))
    }

    fn is_running(&self) -> bool {
        matches!(self.state, State::Running(..) | State::Saving)
    }

    fn is_quality_disabled(&self) -> bool {
        let values = self.effective_settings();
        self.is_running() || !values.lossy || values.color == 2
    }

    fn ineligible(&self) -> Option<&'static str> {
        // Asked first: a failed inspection says nothing, and the bytes at hand are decrypted.
        if self.protected {
            return Some("encrypted");
        }
        self.inspection.shown()?.as_ref()?.ineligible
    }

    fn needs_pdfa_consent(&self) -> bool {
        matches!(self.pdfa, Some((_, false)))
    }

    fn can_optimize(&self) -> bool {
        self.ineligible().is_none()
            && !self.needs_pdfa_consent()
            && self.inspection.shown().is_some()
            && !self.is_running()
    }

    fn dpi_choice(&self, values: &Values) -> DpiChoice {
        match values.max_dpi {
            None => DpiChoice::Original,
            Some(_) if self.custom_dpi_chosen => DpiChoice::Custom,
            Some(dpi) if DPI_CHOICES.contains(&dpi) => DpiChoice::Preset(dpi),
            Some(_) => DpiChoice::Custom,
        }
    }

    fn inspected(&self) -> Option<&Inspection> {
        self.inspection.shown()?.as_ref()
    }

    fn sync_controls(&self, values: &Values, window: Option<&mut Window>, cx: &mut App) {
        let dpi = f64::from(values.max_dpi.unwrap_or(DEFAULT_CUSTOM_DPI));
        let quality = f32::from(values.jpeg_quality);
        match window {
            Some(window) => {
                self.dpi_field
                    .update(cx, |field, cx| field.set_value(Some(dpi), Some(window), cx));
                self.quality_slider
                    .update(cx, |slider, cx| slider.set_value(quality, window, cx));
            }
            None => {
                self.dpi_field
                    .update(cx, |field, cx| field.set_value(Some(dpi), None, cx));
            }
        }
    }

    /// A new run replaces the copy the sample page shows. Its pictures, page, layout and zoom
    /// stay for the next copy; only a picture of the old copy still being drawn is dropped.
    fn set_preview_aside(&mut self) {
        if let Some(preview) = &mut self.preview {
            preview.content.cancel_pending();
        }
    }

    /// Shows the sample page of a finished copy, the way the reader last had it.
    fn show_preview(&mut self, pages: Vec<u32>, strings: &Strings, cx: &mut App) {
        let preview = self.preview.get_or_insert_with(|| Preview::new(Vec::new()));
        preview.at = preview
            .pages
            .get(preview.at)
            .and_then(|shown| pages.iter().position(|page| page == shown))
            .unwrap_or(0);
        let current = pages[preview.at];
        preview.pages.clone_from(&pages);
        self.sync_preview_select(&pages, current, strings, cx);
    }

    fn sync_preview_select(
        &self,
        pages: &[u32],
        current_page: u32,
        strings: &Strings,
        cx: &mut App,
    ) {
        let options: Vec<SelectOption<u32>> = pages
            .iter()
            .map(|&page| {
                let label = strings
                    .text("optimizePdf.preview.pageOption")
                    .replace("{page}", &strings.format_uint(u64::from(page)));
                SelectOption::new(page, label)
            })
            .collect();
        self.preview_page_select.update(cx, |select, cx| {
            select.set_options(options, cx);
            select.set_selected(Some(current_page), cx);
        });
    }

    /// The row ids, in order: what the diagnostic log lists and `optimize_row` indexes.
    fn rows(&self) -> Vec<String> {
        if self.ineligible().is_some() {
            return vec!["close".into()];
        }
        match &self.state {
            State::Choosing | State::Saving => {
                let mut rows: Vec<String> = PRESETS
                    .iter()
                    .map(|(id, _)| format!("preset:{id}"))
                    .collect();
                rows.push(format!("customize:{}", self.custom_open));
                if self.custom_open {
                    let values = self.effective_settings();
                    rows.extend(
                        CUSTOM_ROWS
                            .iter()
                            .map(|row| format!("{row}:{}", value_id(row, &values))),
                    );
                }
                if let Some((level, accepted)) = &self.pdfa {
                    rows.push(format!("pdfa:{level}:{accepted}"));
                }
                rows.push("optimize".into());
                rows
            }
            State::Running(..) => vec!["cancel-run".into()],
            State::Ready(candidate, _) => {
                let mut rows = vec!["save-copy".to_owned()];
                rows.extend(PRESETS.iter().enumerate().map(|(index, (id, _))| {
                    format!(
                        "compare:{id}:{}",
                        self.results[index].clone().unwrap_or_default()
                    )
                }));
                rows.push(format!("inspect:{}", self.preview.is_some()));
                let active_preset = match candidate.choice {
                    Choice::Preset(index) => index,
                    Choice::Custom(_) => self.preset,
                };
                if candidate.minimal_savings()
                    && let Some(next) = optimize::stronger(active_preset, self.inspected())
                {
                    rows.push(format!("try:{}", PRESETS[next].0));
                }
                rows.push("adjust".into());
                rows.push("cancel".into());
                rows
            }
            State::Notice(_, _, suggestion) => {
                let mut rows = Vec::new();
                if let Some(suggestion) = suggestion {
                    rows.push(format!("suggest:{suggestion}"));
                }
                rows.push("adjust".into());
                rows.push("close".into());
                rows
            }
        }
    }
}

/// The log's value of a custom row.
fn value_id(row: &str, values: &Values) -> String {
    match row {
        "mode" => if values.lossy { "lossy" } else { "lossless" }.into(),
        "dpi" => values
            .max_dpi
            .map_or("original".into(), |dpi| dpi.to_string()),
        "scale" => format!("{}", (values.image_scale * 100.).round()),
        "color" => COLORS[values.color].into(),
        "quality" => values.jpeg_quality.to_string(),
        "scope" => if values.all {
            "all"
        } else {
            "embeddedImagesOnly"
        }
        .into(),
        "flate" => values.recompress_flate.to_string(),
        "lossless-images" => values.lossless_images.to_string(),
        _ => values.strip_thumbnails.to_string(),
    }
}

/// Steps a custom setting by `delta`.
fn step(row: &str, values: &mut Values, delta: i32, coarse: bool) {
    let cycle = |at: usize, len: usize| ((at as i32 + delta).rem_euclid(len as i32)) as usize;
    match row {
        "mode" => values.lossy = !values.lossy,
        "dpi" if coarse => {
            let current = values.max_dpi.unwrap_or(DEFAULT_CUSTOM_DPI) as i32;
            values.max_dpi =
                Some((current + 10 * delta).clamp(DPI_BOUNDS.0 as i32, DPI_BOUNDS.1 as i32) as u32);
        }
        "dpi" => {
            let choices: Vec<Option<u32>> = std::iter::once(None)
                .chain(DPI_CHOICES.iter().copied().map(Some))
                .collect();
            let at = choices
                .iter()
                .position(|choice| *choice == values.max_dpi)
                .unwrap_or(1);
            values.max_dpi = choices[cycle(at, choices.len())];
        }
        "scale" => {
            let at = SCALE_CHOICES
                .iter()
                .position(|scale| (scale - values.image_scale).abs() < 0.005)
                .unwrap_or(0);
            values.image_scale = SCALE_CHOICES[cycle(at, SCALE_CHOICES.len())];
        }
        "color" => values.color = cycle(values.color, if values.all { COLORS.len() } else { 2 }),
        "quality" => {
            let by = if coarse { 10 } else { 1 };
            values.jpeg_quality = (i32::from(values.jpeg_quality) + by * delta)
                .clamp(i32::from(QUALITY_BOUNDS.0), i32::from(QUALITY_BOUNDS.1))
                as u8;
        }
        "scope" => {
            if values.color != 2 {
                values.all = !values.all;
            }
        }
        "flate" => values.recompress_flate = !values.recompress_flate,
        "lossless-images" => values.lossless_images = !values.lossless_images,
        _ => values.strip_thumbnails = !values.strip_thumbnails,
    }
}

impl Viewer {
    fn optimize_dialog(&mut self) -> Option<(&mut usize, &mut OptimizeDialog)> {
        let visible = self
            .controls
            .dialog
            .as_mut()
            .filter(|dialog| matches!(dialog.panel, Panel::Optimize(_)));
        match visible.or(self.controls.parked.optimize.as_mut()) {
            Some(Dialog {
                panel: Panel::Optimize(dialog),
                selected,
                ..
            }) => Some((selected, dialog)),
            _ => None,
        }
    }

    pub(crate) fn has_parked_optimization(&self) -> bool {
        matches!(self.controls.parked.optimize.as_ref().map(|dialog| &dialog.panel),
            Some(Panel::Optimize(dialog)) if matches!(dialog.state, State::Running(_) | State::Ready(..)))
    }

    /// The Optimize run behind a hidden dialog, which ends with this view. A dialog on screen
    /// holds the close itself.
    pub(super) fn optimize_job(&self) -> Option<Job> {
        let Some(Dialog {
            panel: Panel::Optimize(dialog),
            ..
        }) = &self.controls.parked.optimize
        else {
            return None;
        };
        let State::Running(run) = &dialog.state else {
            return None;
        };
        (!run.stop.stopped()).then(|| Job {
            document: 0,
            kind: JobKind::Optimize,
            run: run.stop.run(),
        })
    }

    /// The rows for the diagnostic log.
    pub(super) fn optimize_rows(&self) -> Vec<String> {
        match &self.controls.dialog {
            Some(Dialog {
                panel: Panel::Optimize(dialog),
                ..
            }) => dialog.rows(),
            _ => Vec::new(),
        }
    }

    /// Opening the dialog inspects the document on a worker.
    pub(crate) fn optimize_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&self.controls.dialog, Some(Dialog { panel: Panel::Optimize(dialog), .. }) if dialog.running())
        {
            return;
        }
        if let Some(Dialog {
            panel: Panel::Optimize(dialog),
            ..
        }) = self.controls.parked.optimize.take()
        {
            self.show_panel(Panel::Optimize(dialog), window, cx);
            return;
        }
        let dialog = OptimizeDialog::new(window, cx);
        self.show_panel(Panel::Optimize(Box::new(dialog)), window, cx);
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (path, protected) = {
            let shared = shared.read(cx);
            (shared.view_path(), shared.protected)
        };
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        dialog.protected = protected;
        let read_path = path.clone();
        dialog.inspection.load_in(
            path,
            window,
            cx,
            |viewer| viewer.optimize_dialog().map(|(_, d)| &mut d.inspection),
            move || optimize::inspect(&read_path),
            move |viewer, _, inspected, window, cx| {
                let event = match &inspected {
                    Ok(found) => json!({"event": "optimize-inspected", "pages": found.page_count,
                        "recommended": found.recommended.map(|index| PRESETS[index].0),
                        "ineligible": found.ineligible.or(protected.then_some("encrypted")),
                        "pdfa": found.pdfa, "images": found.image_count}),
                    Err(error) => json!({"event": "optimize-inspected", "error": error.code}),
                };
                viewer.record(event);
                viewer.optimize_apply_inspection(inspected.ok(), protected, window, cx)
            },
        );
    }

    fn optimize_apply_inspection(
        &mut self,
        mut found: Option<Inspection>,
        protected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Inspection> {
        let Some((selected, dialog)) = self.optimize_dialog() else {
            return found;
        };
        let mut sync_values = None;
        if let Some(found) = &mut found {
            // A protected PDF opened decrypted is never rewritten (`OPTIMIZE_ENCRYPTED_REFUSAL_ERROR`).
            if protected {
                found.ineligible = Some("encrypted");
            }
            if let Some(level) = &found.pdfa {
                let accepted = dialog
                    .pdfa
                    .as_ref()
                    .is_some_and(|(existing, accepted)| existing == level && *accepted);
                dialog.pdfa = Some((level.clone(), accepted));
            }
            // Fault 1: apply the recommended preset only if the reader has not already chosen one
            // and the dialog is still in Choosing state.
            if let Some(index) = found.recommended
                && !dialog.user_selected_preset
                && matches!(dialog.state, State::Choosing)
            {
                dialog.preset = index;
                *selected = index;
                sync_values = Some(Values::of_preset(index));
            }
        }
        if let Some(values) = sync_values {
            dialog.sync_controls(&values, Some(window), cx);
        }
        found
    }

    fn optimize_select_preset(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((selected, dialog)) = self.optimize_dialog() else {
            return;
        };
        if dialog.is_running() {
            return;
        }
        dialog.user_selected_preset = true;
        dialog.preset = index;
        dialog.custom = None;
        dialog.custom_dpi_chosen = false;
        if matches!(dialog.state, State::Notice(..)) {
            dialog.state = State::Choosing;
        }
        *selected = index;
        let values = Values::of_preset(index);
        dialog.sync_controls(&values, Some(window), cx);
        cx.notify();
    }

    fn optimize_update_custom(
        &mut self,
        edit: impl FnOnce(&mut OptimizeDialog, &mut Values),
        cx: &mut Context<Self>,
    ) {
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        if dialog.is_running() {
            return;
        }
        dialog.user_selected_preset = true;
        if matches!(dialog.state, State::Notice(..)) {
            dialog.state = State::Choosing;
        }
        let mut values = dialog.effective_settings();
        edit(dialog, &mut values);
        dialog.custom = Some(values);
        cx.notify();
    }

    fn optimize_set_custom_dpi(&mut self, value: f64, cx: &mut Context<Self>) {
        if !value.is_finite() {
            return;
        }
        let dpi = (value.round() as u32).clamp(DPI_BOUNDS.0, DPI_BOUNDS.1);
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        let current = dialog.effective_settings();
        if dialog.is_running() || !current.lossy {
            return;
        }
        if dialog.custom.is_some() && current.max_dpi == Some(dpi) && dialog.custom_dpi_chosen {
            return;
        }
        self.optimize_update_custom(
            |dialog, values| {
                dialog.custom_dpi_chosen = true;
                values.max_dpi = Some(dpi);
            },
            cx,
        );
    }

    fn optimize_set_quality(
        &mut self,
        slider: &Entity<Slider>,
        value: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !value.is_finite() {
            return;
        }
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        let current = dialog.effective_settings();
        if dialog.is_quality_disabled() {
            let revert = f32::from(current.jpeg_quality);
            slider.update(cx, |s, cx| s.set_value(revert, window, cx));
            return;
        }
        let quality = (value.round() as u8).clamp(QUALITY_BOUNDS.0, QUALITY_BOUNDS.1);
        if dialog.custom.is_some() && current.jpeg_quality == quality {
            return;
        }
        self.optimize_update_custom(
            |_, values| {
                values.jpeg_quality = quality;
            },
            cx,
        );
    }

    fn optimize_compare_preset(
        &mut self,
        preset_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        if dialog.is_saving
            || dialog.is_running()
            || dialog.ineligible().is_some()
            || dialog.needs_pdfa_consent()
        {
            return;
        }
        // Fault 3: clicking the preset that already produced the current Ready candidate is a no-op.
        if matches!(
            &dialog.state,
            State::Ready(candidate, _) if candidate.choice == Choice::Preset(preset_index)
        ) {
            return;
        }
        dialog.user_selected_preset = true;
        dialog.preset = preset_index;
        dialog.custom = None;
        dialog.custom_dpi_chosen = false;
        dialog.set_preview_aside();
        dialog.save_error = None;
        let values = Values::of_preset(preset_index);
        dialog.sync_controls(&values, Some(window), cx);
        self.optimize_start(cx);
        cx.notify();
    }

    fn optimize_toggle_preview(&mut self, open: bool, cx: &mut Context<Self>) {
        let strings = cx.global::<Settings>().active.strings.clone();
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        if !open {
            dialog.preview = None;
            cx.notify();
            return;
        }
        let sample = dialog.inspected().and_then(|found| found.sample_page);
        let State::Ready(candidate, _) = &dialog.state else {
            return;
        };
        let pages = candidate.preview_pages(sample);
        if pages.is_empty() {
            return;
        }
        dialog.show_preview(pages, &strings, cx);
        self.optimize_preview(cx);
        cx.notify();
    }

    fn optimize_select_preview_page(&mut self, page: u32, cx: &mut Context<Self>) {
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        let Some(preview) = &mut dialog.preview else {
            return;
        };
        let Some(ix) = preview.pages.iter().position(|&p| p == page) else {
            return;
        };
        if preview.at == ix {
            return;
        }
        preview.at = ix;
        self.optimize_preview(cx);
        cx.notify();
    }

    fn optimize_step_preview_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        let Some(preview) = &mut dialog.preview else {
            return;
        };
        let next = preview.at as isize + delta;
        if next < 0 || next as usize >= preview.pages.len() {
            return;
        }
        preview.at = next as usize;
        let page = preview.pages[preview.at];
        let select = dialog.preview_page_select.clone();
        select.update(cx, |sel, cx| sel.set_selected(Some(page), cx));
        self.optimize_preview(cx);
        cx.notify();
    }

    fn optimize_apply_suggestion(
        &mut self,
        suggestion: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match suggestion {
            "switchToHighQuality" => {
                self.optimize_select_preset(1, window, cx);
                self.optimize_start(cx);
            }
            _ => {
                if let Some((selected, dialog)) = self.optimize_dialog() {
                    dialog.custom_open = true;
                    dialog.state = State::Choosing;
                    *selected = PRESETS.len() + 1;
                }
                cx.notify();
            }
        }
    }

    fn optimize_adjust(&mut self, cx: &mut Context<Self>) {
        if let Some((selected, dialog)) = self.optimize_dialog() {
            if dialog.is_saving {
                return;
            }
            dialog.state = State::Choosing;
            dialog.preview = None;
            dialog.save_error = None;
            *selected = dialog.preset;
        }
        cx.notify();
    }

    pub(super) fn optimize_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.optimize_step(index, 1, false, window, cx);
    }

    fn optimize_step(
        &mut self,
        index: usize,
        delta: i32,
        coarse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((selected, dialog)) = self.optimize_dialog() else {
            return;
        };
        *selected = index;
        let rows = dialog.rows();
        let Some(row) = rows.get(index).cloned() else {
            return;
        };
        let (kind, rest) = row.split_once(':').unwrap_or((row.as_str(), ""));
        match kind {
            "preset" => self.optimize_select_preset(index, window, cx),
            "customize" => {
                dialog.custom_open = !dialog.custom_open;
                dialog.reveal_max_resolution.set(dialog.custom_open);
            }
            "pdfa" => {
                if let Some((_, accepted)) = &mut dialog.pdfa {
                    *accepted = !*accepted;
                }
            }
            "optimize" => self.optimize_start(cx),
            "cancel-run" => dialog.stop(),
            "save-copy" => self.optimize_save_copy(cx),
            "compare" | "try" => {
                let id = rest.split(':').next().unwrap_or_default();
                if let Some(preset) = PRESETS.iter().position(|(preset, _)| *preset == id) {
                    self.optimize_compare_preset(preset, window, cx);
                }
            }
            "inspect" => {
                let open = dialog.preview.is_none();
                self.optimize_toggle_preview(open, cx);
            }
            "suggest" => self.optimize_apply_suggestion(rest, window, cx),
            "adjust" => self.optimize_adjust(cx),
            "cancel" | "close" => self.dismiss(window, cx),
            _ => {
                if CUSTOM_ROWS.contains(&kind) {
                    let mut next_values = None;
                    self.optimize_update_custom(
                        |_, values| {
                            step(kind, values, delta, coarse);
                            next_values = Some(values.clone());
                        },
                        cx,
                    );
                    if let Some(values) = next_values
                        && let Some((_, dialog)) = self.optimize_dialog()
                    {
                        dialog.sync_controls(&values, Some(window), cx);
                    }
                }
            }
        }
        cx.notify();
    }

    pub(super) fn optimize_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        let (surface_focus, dpi_focused, select_open, state_kind, is_saving, can_opt) = {
            let Some(Dialog {
                panel: Panel::Optimize(dialog),
                focus,
                ..
            }) = &self.controls.dialog
            else {
                return false;
            };
            let state_kind = match &dialog.state {
                State::Choosing => 0,
                State::Saving => 1,
                State::Running(..) => 2,
                State::Ready(..) => 3,
                State::Notice(..) => 4,
            };
            (
                focus.clone(),
                dialog.dpi_field.focus_handle(cx).is_focused(window),
                dialog.preview_page_select.read(cx).is_open(),
                state_kind,
                dialog.is_saving,
                dialog.can_optimize(),
            )
        };

        // An open select dropdown owns all keys until closed.
        if select_open {
            return true;
        }
        // Let the DPI NumberField handle typing, arrows, Home/End, Enter, and Escape revert.
        if dpi_focused {
            if key == "tab" && !m.control && !m.platform && !m.alt && !m.function {
                if m.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                return true;
            }
            return false;
        }

        match key {
            "escape" if !m.modified() => {
                if state_kind != 1 && !is_saving {
                    self.dismiss(window, cx);
                }
                true
            }
            "tab" if !m.control && !m.platform && !m.alt && !m.function => {
                if m.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                true
            }
            "enter" if !m.modified() && !event.is_held && surface_focus.is_focused(window) => {
                match state_kind {
                    0 | 4 if can_opt => self.optimize_start(cx),
                    3 if !is_saving => self.optimize_save_copy(cx),
                    _ => {}
                }
                true
            }
            _ => false,
        }
    }

    /// Optimize: unsaved edits are saved first, then the run starts on the saved bytes.
    pub(super) fn optimize_start(&mut self, cx: &mut Context<Self>) {
        if let Some((_, dialog)) = self.optimize_dialog() {
            if !dialog.can_optimize() {
                return;
            }
            // A new Optimize attempt never carries an earlier diagnostic.
            dialog.notice_detail = None;
            dialog.notice_details_open = false;
            dialog.reveal_notice.set(false);
        }
        let dirty = self.shared().is_some_and(|shared| shared.read(cx).dirty());
        if dirty {
            if self.ocr_reading(cx) {
                return self.ask_after_ocr(AfterOcr::Optimize, cx);
            }
            if let Some((_, dialog)) = self.optimize_dialog() {
                dialog.state = State::Saving;
                dialog.save_error = None;
            }
            self.record(json!({"event": "optimize-saving"}));
            self.save(cx);
            return;
        }
        self.optimize_run(cx);
    }

    /// The Save Optimize asked for has ended: the run starts when it published.
    pub(in crate::viewport) fn optimize_saved(&mut self, published: bool, cx: &mut Context<Self>) {
        let failed = text(cx, "optimizePdf.notice.failed");
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        if !matches!(dialog.state, State::Saving) {
            return;
        }
        if published {
            self.optimize_run(cx);
        } else {
            dialog.state = State::Notice("optimizePdf.notice.failedTitle", failed, None);
        }
        cx.notify();
    }

    fn optimize_run(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (input, generation, owner, lease, edit_generation) = {
            let shared = shared.read(cx);
            (
                shared.view_path(),
                shared.generation,
                shared.key,
                shared.lease(),
                shared.edits.as_ref().map(PilotEdit::generation),
            )
        };
        let Some((selected, dialog)) = self.optimize_dialog() else {
            return;
        };
        if dialog.ineligible().is_some() || dialog.needs_pdfa_consent() {
            return;
        }
        let choice = dialog.choice();
        let remove_pdfa = dialog.pdfa.as_ref().is_some_and(|(_, accepted)| *accepted);
        let stop = Stop::default();
        dialog.state = State::Running(Run::new(stop.clone()));
        dialog.edit_generation = edit_generation;
        dialog.set_preview_aside();
        dialog.save_error = None;
        *selected = 0;
        let preset = match &choice {
            Choice::Preset(index) => PRESETS[*index].0,
            Choice::Custom(_) => "custom",
        };
        self.record(
            json!({"event": "optimize-started", "preset": preset, "removePdfa": remove_pdfa,
            "settings": choice.settings().overrides()}),
        );
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let run_choice = choice.clone();
        let run_stop = stop.clone();
        crate::worker::run("evb-optimize", move |refused| {
            let _lease = lease;
            let progress = tx.clone();
            let result = refused
                .map_or_else(jobs::app, Err)
                .map_err(|error| Some(Error::from(error)))
                .and_then(|supervisor| {
                    optimize::optimize(
                        &supervisor,
                        owner,
                        &input,
                        &run_choice,
                        remove_pdfa,
                        &run_stop,
                        &mut |d, t| {
                            let _ = progress.unbounded_send(Ok((d, t)));
                        },
                    )
                    .map_err(|error| {
                        error.map(|mut error| {
                            if crate::application::online::is_online_only_engine_error(
                                &input,
                                &error.code,
                                &error.message,
                            ) {
                                error.code = "online-only".into();
                            }
                            error
                        })
                    })
                });
            let _ = tx.unbounded_send(Err(Box::new(result)));
        });
        let run = cx.spawn(async move |this, cx| {
            use futures::{FutureExt, StreamExt};
            let clock = cx.background_executor().clone();
            let mut tick = clock.timer(Duration::from_secs(1)).fuse();
            loop {
                futures::select! {
                    () = tick => {
                        let _ = this.update(cx, |viewer, cx| {
                            if viewer.controls.parked.optimize.is_none() {
                                cx.notify();
                            }
                        });
                        tick = clock.timer(Duration::from_secs(1)).fuse();
                    }
                    event = rx.next() => match event {
                        Some(Ok((done, total))) => {
                            let _ = this.update(cx, |viewer, cx| {
                                if let Some((_, dialog)) = viewer.optimize_dialog()
                                    && let State::Running(run) = &mut dialog.state
                                {
                                    let previous = run.stage();
                                    (run.done, run.total) = (done, total);
                                    if run.stage() != previous {
                                        run.stage_started = Instant::now();
                                    }
                                    cx.notify();
                                }
                            });
                        }
                        Some(Err(result)) => {
                            let _ = this.update(cx, |viewer, cx| {
                                let result = if stop.stopped() { Err(None) } else { *result };
                                viewer.optimize_ran(result, choice, generation, cx);
                            });
                            break;
                        }
                        None => break,
                    }
                }
            }
        });
        if let Some((_, dialog)) = self.optimize_dialog() {
            dialog._run = Some(run);
        }
    }

    pub(in crate::viewport) fn invalidate_optimize(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let shared = shared.read(cx);
        if let Some((_, dialog)) = self.optimize_dialog()
            && !dialog.is_saving
            && let State::Ready(_, made) = dialog.state
            && !dialog.current(made, shared)
        {
            dialog.state = OptimizeDialog::changed_notice(cx);
            dialog.preview = None;
        }
    }

    fn optimize_ran(
        &mut self,
        result: Result<Optimized, Option<Error>>,
        choice: Choice,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let strings = cx.global::<Settings>().active.strings.clone();
        let shared = self.shared().cloned();
        let Some((selected, dialog)) = self.optimize_dialog() else {
            return;
        };
        *selected = 0;
        dialog.notice_detail = None;
        dialog.notice_details_open = false;
        if result.is_ok()
            && shared.is_some_and(|shared| !dialog.current(generation, shared.read(cx)))
        {
            dialog.state = OptimizeDialog::changed_notice(cx);
            cx.notify();
            return;
        }
        let notice = |outcome: &Optimized, dialog: &OptimizeDialog| {
            let (key, suggestion) = optimize::declined(outcome, &choice, dialog.inspected());
            let mut message = strings.text(key).to_owned();
            if let Optimized::NotSmaller {
                original,
                optimized,
            } = outcome
            {
                message = message
                    .replace("{optimized}", &strings.format_bytes(*optimized))
                    .replace("{original}", &strings.format_bytes(*original));
            }
            if let Some(dpi) = choice.settings().max_dpi {
                message = message.replace("{dpi}", &strings.format_uint(u64::from(dpi)));
            }
            let title = if matches!(outcome, Optimized::Invalid) {
                "optimizePdf.notice.invalidTitle"
            } else {
                "optimizePdf.notice.notSmallerTitle"
            };
            State::Notice(title, message, suggestion)
        };
        let preset = match &choice {
            Choice::Preset(index) => Some(*index),
            Choice::Custom(_) => None,
        };
        let mut auto_preview: Option<Vec<u32>> = None;
        let (state, event) = match result {
            Ok(Optimized::Ready(candidate)) => {
                if let Some(index) = preset {
                    dialog.results[index] = Some(optimize::reduction_localized(
                        &strings,
                        candidate.original,
                        candidate.optimized,
                    ));
                }
                let sample = dialog.inspected().and_then(|found| found.sample_page);
                if candidate.lossy_changed() {
                    let pages = candidate.preview_pages(sample);
                    if !pages.is_empty() {
                        auto_preview = Some(pages);
                    }
                }
                let event = json!({"event": "optimize-ready", "original": candidate.original,
                    "optimized": candidate.optimized, "pages": candidate.pages,
                    "minimal": candidate.minimal_savings(), "changed": candidate.changed_pages});
                (State::Ready(Arc::from(candidate), generation), event)
            }
            Ok(
                outcome @ Optimized::NotSmaller {
                    original,
                    optimized,
                },
            ) => {
                if let Some(index) = preset {
                    dialog.results[index] = Some(strings.format_percent(0));
                }
                let state = notice(&outcome, dialog);
                (
                    state,
                    json!({"event": "optimize-not-smaller", "original": original, "optimized": optimized}),
                )
            }
            Ok(outcome @ Optimized::Invalid) => (
                notice(&outcome, dialog),
                json!({"event": "optimize-invalid"}),
            ),
            Ok(Optimized::Ineligible(reason)) => {
                let key = match reason {
                    "signed" => "optimizePdf.ineligible.signed",
                    "encrypted" => "optimizePdf.ineligible.encrypted",
                    _ => "optimizePdf.ineligible.xfa",
                };
                (
                    State::Notice(
                        "optimizePdf.ineligible.title",
                        strings.text(key).into(),
                        None,
                    ),
                    json!({"event": "optimize-ineligible", "reason": reason}),
                )
            }
            Ok(Optimized::Pdfa(level)) => {
                dialog.pdfa = Some((level.clone(), false));
                (
                    State::Choosing,
                    json!({"event": "optimize-pdfa", "level": level}),
                )
            }
            Err(None) => (State::Choosing, json!({"event": "optimize-cancelled"})),
            Err(Some(error)) => {
                dialog.notice_detail = Some(error.to_string());
                crate::app_log::error(&format!("optimization failed: {error}"));
                let message_key = if let Some(key) = crate::shell::catalog::disk_full_key(&error) {
                    key
                } else if error.code == "online-only"
                    || crate::application::online::is_cloud_error_message(&error.message)
                {
                    "errors.file.onlineOnly"
                } else {
                    "optimizePdf.notice.failed"
                };
                (
                    State::Notice(
                        "optimizePdf.notice.failedTitle",
                        strings.text(message_key).to_owned(),
                        None,
                    ),
                    json!({"event": "optimize-failed", "code": error.code}),
                )
            }
        };
        let retain = matches!(state, State::Ready(..) | State::Notice(..));
        dialog.reveal_notice.set(matches!(state, State::Notice(..)));
        dialog.state = state;
        dialog.save_error = None;
        if let Some(pages) = auto_preview {
            dialog.show_preview(pages, &strings, cx);
            self.optimize_preview(cx);
        } else {
            dialog.preview = None;
        }
        if !retain {
            self.controls.parked.optimize = None;
        }
        self.record(event);
        cx.notify();
    }

    pub(in crate::viewport) fn optimize_toast(
        &self,
        tab: &str,
        viewer: &Entity<Self>,
        cx: &App,
    ) -> Option<ui::ToastItem> {
        use ui::{ToastAction, ToastItem, ToastLifetime, ToastTone};
        let Dialog {
            panel: Panel::Optimize(dialog),
            ..
        } = self.controls.parked.optimize.as_ref()?
        else {
            return None;
        };
        let (tone, detail, percent, cancel) = match &dialog.state {
            State::Running(run) => {
                let percent = run.percent();
                let stopping = run.stop.stopped();
                let detail = if stopping {
                    text(cx, "optimizePdf.cancelling")
                } else {
                    cx.global::<Settings>()
                        .active
                        .strings
                        .format_percent(percent)
                };
                (ToastTone::Info, detail, Some(percent as u8), !stopping)
            }
            State::Ready(..) => (
                ToastTone::Success,
                text(cx, "optimizePdf.ready.title"),
                None,
                false,
            ),
            State::Notice(title, ..) => (ToastTone::Warning, text(cx, title), None, false),
            State::Choosing | State::Saving => return None,
        };
        let target = viewer.downgrade();
        let mut item = ToastItem::new(
            format!("optimize-{tab}"),
            tone,
            text(cx, "optimizePdf.title"),
        )
        .description(detail)
        .lifetime(ToastLifetime::Persistent)
        .dismissible(false)
        .action(ToastAction::new(
            "optimize-details",
            text(cx, "activity.details"),
            move |window, cx| {
                let _ = target.update(cx, |viewer, cx| {
                    if viewer.controls.dialog.is_none() {
                        viewer.optimize_open(window, cx);
                    }
                });
            },
        ));
        item.spinning = percent.is_some();
        item.progress_percent = percent;
        if cancel {
            let target = viewer.downgrade();
            item = item.action(ToastAction::new(
                "optimize-cancel",
                text(cx, "common.cancel"),
                move |_, cx| {
                    let _ = target.update(cx, |viewer, cx| {
                        if let Some((_, dialog)) = viewer.optimize_dialog() {
                            dialog.stop();
                            cx.notify();
                        }
                    });
                },
            ));
        }
        Some(item)
    }

    /// Renders the compared page of the source and of the copy on a worker.
    fn optimize_preview(&mut self, cx: &mut Context<Self>) {
        let source = self.shared().map(|shared| shared.read(cx).view_path());
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        let (Some(source), State::Ready(candidate, _), Some(preview)) =
            (source, &dialog.state, &mut dialog.preview)
        else {
            return;
        };
        let Some(&page) = preview.pages.get(preview.at) else {
            return;
        };
        let output_path = candidate.output.path.clone();
        let key: PreviewKey = (source.clone(), output_path.clone(), page);
        preview.content.load(
            key,
            cx,
            |viewer| {
                viewer
                    .optimize_dialog()
                    .and_then(|(_, d)| d.preview.as_mut())
                    .map(|p| &mut p.content)
            },
            move || optimize::render_pair(&source, &output_path, page),
            move |viewer, _, rendered, _| {
                let event = match &rendered {
                    Ok((before, after)) => json!({"event": "optimize-preview", "page": page,
                        "width": before.image.width(), "height": before.image.height(),
                        "difference": optimize::difference(&before.image, &after.image)}),
                    Err(error) => {
                        json!({"event": "optimize-preview", "page": page, "error": error.code})
                    }
                };
                viewer.record(event);
                match rendered {
                    Ok((before, after)) => PreviewContent::Ready {
                        width: before.image.width(),
                        height: before.image.height(),
                        before_partial: before.partial,
                        after_partial: after.partial,
                        before: image_of(before.image),
                        after: image_of(after.image),
                    },
                    Err(_) => PreviewContent::Unavailable,
                }
            },
        );
    }

    /// Save Copy…: a new file the reader names, then this tab opens it.
    fn optimize_save_copy(&mut self, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (source, generation, dirty) = {
            let shared = shared.read(cx);
            (shared.destination(), shared.generation, shared.dirty())
        };
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        if dialog.is_saving {
            return;
        }
        // The copy belongs to the bytes it was made from (`isOptimizedPdfCandidateCurrent`).
        if !matches!(&dialog.state, State::Ready(_, made) if *made == generation) || dirty {
            dialog.state = OptimizeDialog::changed_notice(cx);
            dialog.save_error = None;
            self.record(json!({"event": "optimize-stale"}));
            cx.notify();
            return;
        }
        dialog.is_saving = true;
        dialog.save_error = None;
        let directory = crate::output::folder(&source);
        let name = optimize::copy_name(&source);
        let response = cx.prompt_for_new_path(&directory, Some(&name));
        self.controls.set_picker(true);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let chosen = response.await;
            let closed = SystemTime::now();
            let _ = this.update(cx, |viewer, cx| {
                viewer.finish_optimize_save_pick(chosen, closed, source, cx);
            });
        })
        .detach();
    }

    fn finish_optimize_save_pick<E: std::fmt::Display>(
        &mut self,
        chosen: Result<Result<Option<PathBuf>, E>, futures::channel::oneshot::Canceled>,
        closed: SystemTime,
        source: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.controls.set_picker(false);
        match chosen {
            Ok(Ok(Some(path))) => self.optimize_write(path, closed, source, cx),
            Ok(Ok(None)) => {
                if let Some((_, dialog)) = self.optimize_dialog() {
                    dialog.is_saving = false;
                }
                self.record(json!({"event": "optimize-save-cancelled"}));
            }
            Ok(Err(error)) => {
                crate::app_log::error(&format!("optimize save dialog failed: {error}"));
                let err = text(cx, "errors.export.writeFailed");
                if let Some((_, dialog)) = self.optimize_dialog() {
                    dialog.is_saving = false;
                    dialog.save_error = Some(err);
                }
                self.record(json!({"event": "optimize-save-failed", "code": "dialog"}));
            }
            Err(_) => {
                let err = text(cx, "errors.export.writeFailed");
                if let Some((_, dialog)) = self.optimize_dialog() {
                    dialog.is_saving = false;
                    dialog.save_error = Some(err);
                }
                self.record(json!({"event": "optimize-save-failed", "code": "dialog"}));
            }
        }
        cx.notify();
    }

    /// `closed`: when the chooser gave `destination` to the reader.
    fn optimize_write(
        &mut self,
        destination: PathBuf,
        closed: SystemTime,
        source: PathBuf,
        cx: &mut Context<Self>,
    ) {
        // PR-X07: re-check the source revision after the destination chooser closes.
        let current = self.shared().map(|shared| {
            let shared = shared.read(cx);
            (shared.destination(), shared.generation, shared.dirty())
        });
        let Some((_, dialog)) = self.optimize_dialog() else {
            return;
        };
        let (candidate, made) = match &dialog.state {
            State::Ready(candidate, made) => (candidate.clone(), *made),
            _ => {
                dialog.is_saving = false;
                return;
            }
        };
        let is_current = current.is_some_and(|(current_source, generation, dirty)| {
            candidate_is_current(Some(made), generation, dirty, &current_source, &source)
        });
        if !is_current {
            dialog.is_saving = false;
            dialog.save_error = None;
            dialog.state = OptimizeDialog::changed_notice(cx);
            self.record(json!({"event": "optimize-stale"}));
            cx.notify();
            return;
        }
        let strings = cx.global::<Settings>().active.strings.clone();
        let output = self.copy_source(cx);
        // Fault 2: keep `State::Ready(candidate, made)` intact while writing so a failed save
        // never discards the candidate or forces re-optimization.
        if let Some((_, dialog)) = self.optimize_dialog() {
            dialog.is_saving = true;
            dialog.save_error = None;
        }
        let task = files::run(destination.clone(), cx.background_executor(), move || {
            let copy = match output {
                Some(output) => output.choose_copy(closed, destination, &strings),
                None => Err(crate::engine::Error::new(
                    "destination",
                    strings.text("errors.export.writeFailed"),
                )),
            };
            let written = copy.and_then(|copy| copy.write(&candidate.output.path, &strings));
            (
                written.map(|path| (path, candidate.original, candidate.optimized)),
                source,
            )
        });
        cx.spawn(async move |this, cx| {
            let (written, source) = task.await;
            let _ = this.update(cx, |viewer, cx| match written {
                Ok((destination, original, optimized)) => {
                    if let Some((_, dialog)) = viewer.optimize_dialog() {
                        dialog.is_saving = false;
                        dialog.save_error = None;
                    }
                    viewer.optimize_written((original, optimized), made, &source, destination, cx);
                }
                Err(error) => {
                    viewer.record(json!({"event": "optimize-save-failed", "code": error.code}));
                    if let Some((_, dialog)) = viewer.optimize_dialog() {
                        dialog.is_saving = false;
                        dialog.save_error = Some(error.message);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The copy of `source` at generation `made` is on disk.
    fn optimize_written(
        &mut self,
        sizes: (u64, u64),
        made: u64,
        source: &std::path::Path,
        destination: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let (original, optimized) = sizes;
        self.record(
            json!({"event": "optimize-saved", "original": original, "optimized": optimized,
            "name": destination.file_name().unwrap_or_default().to_string_lossy()}),
        );
        let current = self.shared().is_some_and(|shared| {
            let shared = shared.read(cx);
            candidate_is_current(
                Some(made),
                shared.generation,
                shared.dirty(),
                &shared.destination(),
                source,
            )
        });
        // Going on into the copy closes this document here, so it must not end a job or drop a note.
        if current && !self.unsaved(cx) && self.running_jobs(false, cx).is_empty() {
            self.controls.dialog = None;
            // The tab continues with the smaller file; the source stays as it was.
            self.open(destination, cx);
            return;
        }
        // Edited meanwhile, or still at work: the copy is saved, and the tab keeps its document.
        let strings = &cx.global::<Settings>().active.strings;
        let sizes = strings
            .text("optimizePdf.savedSizes")
            .replace("{original}", &strings.format_bytes(original))
            .replace("{optimized}", &strings.format_bytes(optimized))
            .replace(
                "{percent}",
                &optimize::reduction_localized(strings, original, optimized),
            );
        if let Some((_, dialog)) = self.optimize_dialog() {
            dialog.state = State::Notice("optimizePdf.successTitle", sizes, None);
            dialog.preview = None;
            dialog.save_error = None;
        }
        cx.notify();
    }

    pub(super) fn optimize_overlay(
        &self,
        shell: &Dialog,
        dialog: &OptimizeDialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let strings = active.strings.clone();
        let dark = active.dark;
        let scale = active.scale();
        let theme = Theme::new(dark);
        let palette = crate::ui::contrast::palette(dark);
        let s = |v: f32| px(v * scale);

        let dirty = self.shared().is_some_and(|shared| shared.read(cx).dirty());
        let file_name = self
            .shared()
            .map(|shared| shared.read(cx).destination())
            .or_else(|| self.document.as_ref().map(|doc| doc.grant.path.clone()))
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_default();

        let entity = cx.entity();
        let saving_locked = dialog.is_saving || matches!(dialog.state, State::Saving);
        let is_running = dialog.is_running();

        let mut body = div()
            .id("optimize-dialog-body")
            .debug_selector(|| "optimize-dialog-body".into())
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(if is_running {
                tokens::SPACE_9XL
            } else {
                tokens::SPACE_12XL
            }));

        // 1. Structured document summary header
        body = body.child(render_summary_header(
            &file_name,
            dialog.inspection.shown(),
            dialog.inspection.waiting_shown(),
            &strings,
            theme,
            scale,
        ));

        let mut footer_buttons: Vec<DialogButton> = Vec::new();

        // 2. Main state content + footer buttons
        if let Some(reason) = dialog.ineligible() {
            let msg_key = match reason {
                "signed" => "optimizePdf.ineligible.signed",
                "encrypted" => "optimizePdf.ineligible.encrypted",
                _ => "optimizePdf.ineligible.xfa",
            };
            body = body.child(render_alert(
                "optimize-ineligible",
                AlertTone::Warning,
                "ph:warning-circle",
                strings.text("optimizePdf.ineligible.title").to_owned(),
                strings.text(msg_key).to_owned(),
                None,
                None,
                dark,
                scale,
            ));
            let close_entity = entity.clone();
            footer_buttons.push(DialogButton::ghost(
                strings.text("common.close").to_owned(),
                move |window, cx| close_entity.update(cx, |v, cx| v.dismiss(window, cx)),
            ));
        } else if let State::Notice("optimizePdf.successTitle", message, _) = &dialog.state {
            body = body.child(render_alert(
                "optimize-saved-notice",
                AlertTone::Success,
                "ph:check-circle",
                strings.text("optimizePdf.successTitle").to_owned(),
                message.clone(),
                None,
                None,
                dark,
                scale,
            ));
            let close_entity = entity.clone();
            footer_buttons.push(DialogButton::ghost(
                strings.text("common.close").to_owned(),
                move |window, cx| close_entity.update(cx, |v, cx| v.dismiss(window, cx)),
            ));
        } else if let State::Ready(candidate, _) = &dialog.state {
            body = body.child(self.render_ready_section(
                dialog, candidate, &strings, dark, theme, palette, scale, window, cx,
            ));
            let adjust_entity = entity.clone();
            footer_buttons.push(
                DialogButton::secondary(
                    strings.text("optimizePdf.adjustAction").to_owned(),
                    move |_, cx| adjust_entity.update(cx, |v, cx| v.optimize_adjust(cx)),
                )
                .icon("ph:sliders-horizontal")
                .disabled(dialog.is_saving),
            );
            let save_entity = entity.clone();
            footer_buttons.push(
                DialogButton::primary(
                    strings.text("optimizePdf.saveCopyAction").to_owned(),
                    move |_, cx| save_entity.update(cx, |v, cx| v.optimize_save_copy(cx)),
                )
                .icon("ph:floppy-disk")
                .disabled(dialog.is_saving),
            );
        } else {
            // PDF/A warning with embedded consent checkbox
            if let Some((level, accepted)) = &dialog.pdfa {
                let pdfa_entity = entity.clone();
                let checkbox = Checkbox::new("optimize-pdfa-accept", *accepted)
                    .size(CheckboxSize::Sm)
                    .label(strings.text("optimizePdf.pdfa.acceptLabel").to_owned())
                    .disabled(is_running || dialog.is_saving)
                    .on_change(move |checked, _, cx| {
                        pdfa_entity.update(cx, |viewer, cx| {
                            if let Some((_, dialog)) = viewer.optimize_dialog()
                                && let Some((_, acc)) = &mut dialog.pdfa
                            {
                                *acc = checked;
                                cx.notify();
                            }
                        });
                    })
                    .into_any_element();
                body = body.child(render_alert(
                    "optimize-pdfa-warning",
                    AlertTone::Warning,
                    "ph:warning-circle",
                    strings
                        .text("optimizePdf.pdfa.title")
                        .replace("{level}", level),
                    strings
                        .text("optimizePdf.pdfa.description")
                        .replace("{level}", level),
                    Some(checkbox),
                    None,
                    dark,
                    scale,
                ));
            }

            // Unsaved changes note
            if dirty {
                body = body.child(
                    div()
                        .id("optimize-dirty-note")
                        .flex()
                        .items_center()
                        .gap(s(tokens::SPACE_SM))
                        .text_size(s(tokens::TEXT_SIZE_KICKER))
                        .line_height(relative(tokens::LINE_HEIGHT_BODY))
                        .text_color(theme.muted)
                        .child(
                            svg()
                                .path("ph:info")
                                .size(s(tokens::ICON_SIZE_XS))
                                .flex_none()
                                .text_color(theme.dimmed),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .whitespace_normal()
                                .child(strings.text("optimizePdf.dirtyNote").to_owned()),
                        ),
                );
            }

            // Preset radio cards
            let recommended = dialog.inspected().and_then(|found| found.recommended);
            let preset_cards: Vec<RadioCard<usize>> = PRESETS
                .iter()
                .enumerate()
                .map(|(index, (_, label_key))| {
                    let mut card = RadioCard::new(index, strings.text(label_key).to_owned())
                        .description(strings.text(optimize::preset_description(index)).to_owned());
                    if recommended == Some(index) {
                        card = card.badge(
                            Badge::new(strings.text("optimizePdf.recommended").to_owned())
                                .tone(BadgeTone::Primary)
                                .variant(BadgeVariant::Subtle)
                                .size(BadgeSize::Xs),
                        );
                    }
                    card
                })
                .collect();
            let selected_preset = if dialog.custom.is_some() {
                None
            } else {
                Some(dialog.preset)
            };
            let preset_entity = entity.clone();
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(s(tokens::SPACE_SM))
                    .child(
                        div()
                            .text_size(s(tokens::TEXT_SIZE_KICKER))
                            .line_height(relative(tokens::LINE_HEIGHT_SM))
                            .text_color(theme.muted)
                            .child(strings.text("optimizePdf.presetLabel").to_owned()),
                    )
                    .child(
                        RadioCardGroup::new(
                            "optimize-presets",
                            strings.text("optimizePdf.presetLabel").to_owned(),
                            preset_cards,
                            selected_preset,
                        )
                        .hide_legend(true)
                        .variant(RadioCardVariant::Table)
                        .compact(true)
                        .disabled(is_running)
                        .on_change(move |index, window, cx| {
                            preset_entity.update(cx, |viewer, cx| {
                                viewer.optimize_select_preset(index, window, cx);
                            });
                        }),
                    ),
            );

            // Guarantee note
            body = body.child(
                div()
                    .id("optimize-guarantee")
                    .flex()
                    .items_center()
                    .gap(s(tokens::SPACE_SM))
                    .text_size(s(tokens::TEXT_SIZE_KICKER))
                    .line_height(relative(tokens::LINE_HEIGHT_BODY))
                    .text_color(theme.muted)
                    .child(
                        svg()
                            .path("ph:check")
                            .size(s(tokens::ICON_SIZE_XS))
                            .flex_none()
                            .text_color(theme.dimmed),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_normal()
                            .child(strings.text("optimizePdf.guarantee").to_owned()),
                    ),
            );

            // Customize settings disclosure
            body = body.child(
                self.render_custom_disclosure(dialog, &strings, theme, scale, is_running, cx),
            );

            // Running / Saving progress section
            match &dialog.state {
                State::Running(run) => {
                    let stopping = run.stop.stopped();
                    let pct = run.percent();
                    let phase = if stopping {
                        "optimizePdf.cancelling"
                    } else {
                        match run.stage() {
                            Stage::Preparing => "optimizePdf.progress.preparing",
                            Stage::Rendering => "optimizePdf.progress.rendering",
                            Stage::Assembling => "optimizePdf.progress.assembling",
                            Stage::CompressingImages => "optimizePdf.progress.compressingImages",
                            Stage::Optimizing => "optimizePdf.progress.optimizing",
                            Stage::Validating => "optimizePdf.progress.validating",
                        }
                    };
                    let elapsed = run.stage_started.elapsed().as_secs();
                    let label = div()
                        .flex()
                        .items_center()
                        .gap(s(tokens::SPACE_3XL))
                        .child(strings.text(phase).to_owned())
                        .child(div().font(font(tokens::FONT_MONO[0])).child(format!(
                            "{}:{:02}",
                            elapsed / 60,
                            elapsed % 60
                        )));
                    body = body.child(render_progress_section(
                        label,
                        strings.format_percent(pct),
                        (run.total > 0).then_some(pct as f32 / 100.0),
                        strings.text("optimizePdf.title").to_owned(),
                        theme,
                        scale,
                    ));
                    let cancel_entity = entity.clone();
                    footer_buttons.push(
                        DialogButton::ghost(
                            strings
                                .text(if stopping {
                                    "optimizePdf.cancelling"
                                } else {
                                    "common.cancel"
                                })
                                .to_owned(),
                            move |_, cx| {
                                cancel_entity.update(cx, |viewer, cx| {
                                    if let Some((_, dialog)) = viewer.optimize_dialog() {
                                        dialog.stop();
                                        cx.notify();
                                    }
                                });
                            },
                        )
                        .disabled(stopping),
                    );
                    let hide = entity.clone();
                    footer_buttons.push(DialogButton::secondary(
                        strings.text("common.hide").to_owned(),
                        move |window, cx| {
                            hide.update(cx, |viewer, cx| viewer.dismiss(window, cx));
                        },
                    ));
                }
                State::Saving => {
                    body = body.child(render_progress_section(
                        div().child(strings.text("optimizePdf.dirtyNote").to_owned()),
                        strings.format_percent(0),
                        None,
                        strings.text("optimizePdf.title").to_owned(),
                        theme,
                        scale,
                    ));
                    footer_buttons.push(
                        DialogButton::ghost(strings.text("common.cancel").to_owned(), |_, _| {})
                            .disabled(true),
                    );
                }
                State::Choosing | State::Notice(..) => {
                    if let State::Notice(title_key, message, suggestion) = &dialog.state {
                        let is_info = *title_key == "optimizePdf.notice.notSmallerTitle";
                        let action = suggestion.map(|sug| {
                            let label = strings
                                .text(if sug == "switchToHighQuality" {
                                    "optimizePdf.notice.tryHighQuality"
                                } else {
                                    "optimizePdf.notice.customize"
                                })
                                .to_owned();
                            let sug_entity = entity.clone();
                            let sug_owned = sug.to_owned();
                            AlertAction {
                                id: "optimize-notice-action",
                                label,
                                disabled: is_running,
                                on_click: Box::new(move |window, cx| {
                                    sug_entity.update(cx, |viewer, cx| {
                                        viewer.optimize_apply_suggestion(&sug_owned, window, cx);
                                    });
                                }),
                            }
                        });
                        let details = dialog
                            .notice_detail
                            .as_ref()
                            .filter(|_| *title_key == "optimizePdf.notice.failedTitle")
                            .map(|message| {
                                let detail_entity = entity.clone();
                                Disclosure::new(
                                    "optimize-notice-details",
                                    strings.text("activity.details").to_owned(),
                                    dialog.notice_details_open,
                                    move |open, _, cx| {
                                        detail_entity.update(cx, |viewer, cx| {
                                            if let Some((_, dialog)) = viewer.optimize_dialog() {
                                                dialog.notice_details_open = open;
                                                dialog.reveal_notice.set(open);
                                                cx.notify();
                                            }
                                        });
                                    },
                                )
                                .child(
                                    div()
                                        .debug_selector(|| "optimize-detail-text".into())
                                        .whitespace_normal()
                                        .child(message.clone()),
                                )
                                .into_any_element()
                            });
                        let notice = render_alert(
                            "optimize-notice",
                            if is_info {
                                AlertTone::Info
                            } else {
                                AlertTone::Warning
                            },
                            if is_info {
                                "ph:info"
                            } else {
                                "ph:warning-circle"
                            },
                            strings.text(title_key).to_owned(),
                            message.clone(),
                            details,
                            action,
                            dark,
                            scale,
                        );
                        let reveal = dialog.reveal_notice.clone();
                        let scroll = dialog.body_scroll.clone();
                        body =
                            body.child(div().relative().child(notice).when(reveal.get(), |row| {
                                row.child(
                                    gpui::canvas(
                                        move |bounds, window, cx| {
                                            reveal.set(false);
                                            let viewport = scroll.bounds();
                                            let delta = if bounds.size.height > viewport.size.height
                                            {
                                                bounds.top() - viewport.top()
                                            } else {
                                                (bounds.bottom() - viewport.bottom()).max(px(0.))
                                            };
                                            if delta != px(0.) {
                                                window.defer(cx, move |window, _| {
                                                    let mut offset = scroll.offset();
                                                    offset.y -= delta;
                                                    scroll.set_offset(offset);
                                                    window.refresh();
                                                });
                                            }
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .inset_0(),
                                )
                            }));
                    }
                    let close_entity = entity.clone();
                    footer_buttons.push(DialogButton::ghost(
                        strings.text("common.close").to_owned(),
                        move |window, cx| close_entity.update(cx, |v, cx| v.dismiss(window, cx)),
                    ));
                    let start_entity = entity.clone();
                    footer_buttons.push(
                        DialogButton::primary(
                            strings.text("optimizePdf.optimizeAction").to_owned(),
                            move |_, cx| start_entity.update(cx, |v, cx| v.optimize_start(cx)),
                        )
                        .icon("ph:gauge")
                        .disabled(!dialog.can_optimize()),
                    );
                }
                State::Ready(..) => {}
            }
        }

        let mut modal = ui::Dialog::new(&shell.focus, strings.text("optimizePdf.title").to_owned())
            .width(tokens::OPTIMIZE_DIALOG_MAX_WIDTH)
            .close_ring(false)
            .keyboard(false)
            .child(body);
        if matches!(dialog.state, State::Choosing | State::Notice(..)) {
            modal = modal.body_scroll(&dialog.body_scroll);
        }
        if is_running {
            modal = modal.body_vertical_padding(tokens::SPACE_9XL, tokens::SPACE_9XL);
        }
        if !saving_locked {
            let dismiss_entity = entity.clone();
            modal = modal.on_dismiss(
                strings.text("common.close").to_owned(),
                move |window, cx| {
                    dismiss_entity.update(cx, |viewer, cx| viewer.dismiss(window, cx));
                },
            );
        }
        for button in footer_buttons {
            modal = modal.button(button);
        }
        modal.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_custom_disclosure(
        &self,
        dialog: &OptimizeDialog,
        strings: &Strings,
        theme: Theme,
        scale: f32,
        is_running: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let s = |v: f32| px(v * scale);
        let entity = cx.entity();
        let values = dialog.effective_settings();
        let is_lossless = !values.lossy;
        let is_quality_disabled = dialog.is_quality_disabled();
        let dpi_choice = dialog.dpi_choice(&values);
        let scale_index = SCALE_CHOICES
            .iter()
            .position(|sc| (sc - values.image_scale).abs() < 0.005)
            .unwrap_or(0);

        let toggle_entity = entity.clone();
        let mut disclosure = Disclosure::new(
            "optimize-custom-disclosure",
            strings.text("optimizePdf.custom.toggle").to_owned(),
            dialog.custom_open,
            move |next_open, _, cx| {
                toggle_entity.update(cx, |viewer, cx| {
                    if let Some((_, dialog)) = viewer.optimize_dialog() {
                        dialog.custom_open = next_open;
                        dialog.reveal_max_resolution.set(next_open);
                        cx.notify();
                    }
                });
            },
        )
        .full_width(false)
        .disabled(is_running);

        if dialog.custom.is_some() {
            disclosure = disclosure.badge(
                Badge::new(strings.text("optimizePdf.custom.badge").to_owned())
                    .tone(BadgeTone::Neutral)
                    .variant(BadgeVariant::Subtle)
                    .size(BadgeSize::Xs),
            );
        }

        if dialog.custom_open {
            // Compression
            let mode_entity = entity.clone();
            let mode_control = SegmentedControl::new(
                "optimize-mode",
                strings.text("optimizePdf.custom.compression").to_owned(),
                vec![
                    SegmentOption::new(
                        false,
                        strings.text("optimizePdf.custom.modeLossless").to_owned(),
                    ),
                    SegmentOption::new(
                        true,
                        strings.text("optimizePdf.custom.modeLossy").to_owned(),
                    ),
                ],
                values.lossy,
            )
            .disabled(is_running)
            .on_change(move |lossy, _, cx| {
                mode_entity.update(cx, |viewer, cx| {
                    viewer.optimize_update_custom(|_, v| v.lossy = lossy, cx);
                });
            });

            // Max DPI
            let dpi_entity = entity.clone();
            let mut dpi_options = vec![SegmentOption::new(
                DpiChoice::Original,
                strings.text("optimizePdf.custom.keepOriginal").to_owned(),
            )];
            for dpi in DPI_CHOICES {
                dpi_options.push(SegmentOption::new(
                    DpiChoice::Preset(dpi),
                    strings
                        .text("optimizePdf.custom.dpiOption")
                        .replace("{dpi}", &strings.format_uint(u64::from(dpi))),
                ));
            }
            dpi_options.push(SegmentOption::new(
                DpiChoice::Custom,
                strings.text("optimizePdf.custom.customDpi").to_owned(),
            ));
            let dpi_segmented = SegmentedControl::new(
                "optimize-dpi",
                strings.text("optimizePdf.custom.maxDpi").to_owned(),
                dpi_options,
                dpi_choice,
            )
            .disabled(is_running || is_lossless)
            .on_change(move |choice, window, cx| {
                dpi_entity.update(cx, |viewer, cx| {
                    let mut sync_dpi = None;
                    viewer.optimize_update_custom(
                        |dialog, v| match choice {
                            DpiChoice::Original => {
                                dialog.custom_dpi_chosen = false;
                                v.max_dpi = None;
                            }
                            DpiChoice::Preset(dpi) => {
                                dialog.custom_dpi_chosen = false;
                                v.max_dpi = Some(dpi);
                                sync_dpi = Some(dpi);
                            }
                            DpiChoice::Custom => {
                                dialog.custom_dpi_chosen = true;
                                let dpi = v.max_dpi.unwrap_or(DEFAULT_CUSTOM_DPI);
                                v.max_dpi = Some(dpi);
                                sync_dpi = Some(dpi);
                            }
                        },
                        cx,
                    );
                    if let Some(dpi) = sync_dpi
                        && let Some((_, dialog)) = viewer.optimize_dialog()
                    {
                        let field = dialog.dpi_field.clone();
                        field.update(cx, |f, cx| {
                            f.set_value(Some(f64::from(dpi)), Some(window), cx);
                        });
                    }
                });
            });
            let mut dpi_col = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(s(tokens::SPACE_SM))
                .child(dpi_segmented);
            if dpi_choice == DpiChoice::Custom {
                dpi_col = dpi_col.child(
                    ui::number_field(
                        &dialog.dpi_field,
                        "optimize-custom-dpi",
                        strings.text("optimizePdf.custom.customDpiInput").to_owned(),
                        strings.text("common.decrement").to_owned(),
                        strings.text("common.increment").to_owned(),
                        cx,
                    )
                    .density(NumberDensity::Compact)
                    .width(s(tokens::CROP_DIALOG_INPUT_WIDTH))
                    .disabled(is_running || is_lossless),
                );
            }
            dpi_col = dpi_col.child(
                div()
                    .text_size(s(tokens::TEXT_SIZE_KICKER))
                    .line_height(relative(tokens::LINE_HEIGHT_BODY))
                    .text_color(theme.muted)
                    .whitespace_normal()
                    .child(strings.text("optimizePdf.custom.dpiCaption").to_owned()),
            );

            // Image scale
            let scale_entity = entity.clone();
            let scale_options: Vec<SegmentOption<usize>> = SCALE_CHOICES
                .iter()
                .enumerate()
                .map(|(ix, &sc)| {
                    let label = if ix == 0 {
                        strings.text("optimizePdf.custom.scaleOriginal").to_owned()
                    } else {
                        let pct = (sc * 100.0).round() as u64;
                        strings
                            .text("optimizePdf.custom.scaleOption")
                            .replace("{percent}", &strings.format_uint(pct))
                    };
                    SegmentOption::new(ix, label)
                })
                .collect();
            let scale_col = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(s(tokens::SPACE_SM))
                .child(
                    SegmentedControl::new(
                        "optimize-scale",
                        strings.text("optimizePdf.custom.imageScale").to_owned(),
                        scale_options,
                        scale_index,
                    )
                    .disabled(is_running || is_lossless)
                    .on_change(move |ix, _, cx| {
                        scale_entity.update(cx, |viewer, cx| {
                            viewer.optimize_update_custom(
                                |_, v| v.image_scale = SCALE_CHOICES[ix],
                                cx,
                            );
                        });
                    }),
                )
                .child(
                    div()
                        .text_size(s(tokens::TEXT_SIZE_KICKER))
                        .line_height(relative(tokens::LINE_HEIGHT_BODY))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(strings.text("optimizePdf.custom.scaleCaption").to_owned()),
                );

            // Color
            let color_entity = entity.clone();
            let color_control = SegmentedControl::new(
                "optimize-color",
                strings.text("optimizePdf.custom.color").to_owned(),
                vec![
                    SegmentOption::new(
                        0usize,
                        strings.text("optimizePdf.custom.colorOriginal").to_owned(),
                    ),
                    SegmentOption::new(
                        1usize,
                        strings.text("optimizePdf.custom.colorGrayscale").to_owned(),
                    ),
                    SegmentOption::new(
                        2usize,
                        strings
                            .text("optimizePdf.custom.colorBlackAndWhite")
                            .to_owned(),
                    )
                    .disabled(!values.all),
                ],
                values.color,
            )
            .disabled(is_running || is_lossless)
            .on_change(move |color, _, cx| {
                color_entity.update(cx, |viewer, cx| {
                    viewer.optimize_update_custom(|_, v| v.color = color, cx);
                });
            });

            // Scope
            let scope_entity = entity.clone();
            let scope_control = SegmentedControl::new(
                "optimize-scope",
                strings.text("optimizePdf.custom.scope").to_owned(),
                vec![
                    SegmentOption::new(
                        true,
                        strings.text("optimizePdf.custom.scopeAll").to_owned(),
                    ),
                    SegmentOption::new(
                        false,
                        strings
                            .text("optimizePdf.custom.scopeEmbeddedImagesOnly")
                            .to_owned(),
                    )
                    .disabled(values.color == 2),
                ],
                values.all,
            )
            .disabled(is_running || is_lossless)
            .on_change(move |all, _, cx| {
                scope_entity.update(cx, |viewer, cx| {
                    viewer.optimize_update_custom(|_, v| v.all = all, cx);
                });
            });

            // JPEG Quality slider + fixed-width monospace value readout
            let slider_wrap = div()
                .relative()
                .flex_1()
                .min_w_0()
                .when(is_quality_disabled, |el| {
                    el.opacity(tokens::OPACITY_DISABLED)
                })
                .child(ui::slider(
                    &dialog.quality_slider,
                    strings.text("optimizePdf.custom.quality").to_owned(),
                    cx,
                ))
                .when(is_quality_disabled, |el| {
                    el.child(
                        div()
                            .absolute()
                            .inset_0()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
                    )
                });
            let quality_control = div()
                .flex()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(s(tokens::SPACE_9XL))
                .child(slider_wrap)
                .child(
                    div()
                        .id("optimize-quality-value")
                        .flex_none()
                        .w(s(tokens::SPACE_16XL))
                        .text_right()
                        .font(font(tokens::FONT_MONO[0]))
                        .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_quality_disabled {
                            theme.muted
                        } else {
                            theme.text
                        })
                        .child(strings.format_uint(u64::from(values.jpeg_quality))),
                );

            // Advanced checkboxes
            let flate_entity = entity.clone();
            let lossless_img_entity = entity.clone();
            let thumb_entity = entity.clone();
            let advanced_list = div()
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(s(tokens::SPACE_3XL))
                .pt(s(tokens::SPACE_3XS))
                .child(
                    Checkbox::new("optimize-cb-flate", values.recompress_flate)
                        .size(CheckboxSize::Sm)
                        .label(
                            strings
                                .text("optimizePdf.custom.recompressFlateImages")
                                .to_owned(),
                        )
                        .disabled(is_running || is_lossless)
                        .on_change(move |checked, _, cx| {
                            flate_entity.update(cx, |viewer, cx| {
                                viewer.optimize_update_custom(
                                    |_, v| v.recompress_flate = checked,
                                    cx,
                                );
                            });
                        }),
                )
                .child(
                    Checkbox::new("optimize-cb-lossless-images", values.lossless_images)
                        .size(CheckboxSize::Sm)
                        .label(
                            strings
                                .text("optimizePdf.custom.losslessImageOptimization")
                                .to_owned(),
                        )
                        .disabled(is_running)
                        .on_change(move |checked, _, cx| {
                            lossless_img_entity.update(cx, |viewer, cx| {
                                viewer
                                    .optimize_update_custom(|_, v| v.lossless_images = checked, cx);
                            });
                        }),
                )
                .child(
                    Checkbox::new("optimize-cb-thumbnails", values.strip_thumbnails)
                        .size(CheckboxSize::Sm)
                        .label(
                            strings
                                .text("optimizePdf.custom.stripThumbnails")
                                .to_owned(),
                        )
                        .disabled(is_running)
                        .on_change(move |checked, _, cx| {
                            thumb_entity.update(cx, |viewer, cx| {
                                viewer.optimize_update_custom(
                                    |_, v| v.strip_thumbnails = checked,
                                    cx,
                                );
                            });
                        }),
                );

            let reveal = dialog.reveal_max_resolution.clone();
            let scroll = dialog.body_scroll.clone();
            let max_resolution = inspector_row(
                strings.text("optimizePdf.custom.maxDpi"),
                dpi_col,
                false,
                theme,
                scale,
            )
            .debug_selector(|| "optimize-max-resolution-row".into())
            .relative()
            .when(reveal.get(), |row| {
                row.child(
                    gpui::canvas(
                        move |bounds, window, cx| {
                            reveal.set(false);
                            let overflow = bounds.bottom() - scroll.bounds().bottom();
                            if overflow > px(0.) {
                                window.defer(cx, move |window, _| {
                                    let mut offset = scroll.offset();
                                    offset.y -= overflow;
                                    scroll.set_offset(offset);
                                    window.refresh();
                                });
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
            });

            let custom_panel = div()
                .id("optimize-custom-settings")
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .pt(s(tokens::SPACE_9XL))
                .gap(s(tokens::SPACE_9XL))
                .border_t_1()
                .border_color(theme.border)
                .child(inspector_row(
                    strings.text("optimizePdf.custom.compression"),
                    mode_control,
                    false,
                    theme,
                    scale,
                ))
                .child(max_resolution)
                .child(inspector_row(
                    strings.text("optimizePdf.custom.imageScale"),
                    scale_col,
                    false,
                    theme,
                    scale,
                ))
                .child(inspector_row(
                    strings.text("optimizePdf.custom.color"),
                    color_control,
                    false,
                    theme,
                    scale,
                ))
                .child(inspector_row(
                    strings.text("optimizePdf.custom.scope"),
                    scope_control,
                    false,
                    theme,
                    scale,
                ))
                .child(inspector_row(
                    strings.text("optimizePdf.custom.quality"),
                    quality_control,
                    true,
                    theme,
                    scale,
                ))
                .child(inspector_row(
                    strings.text("optimizePdf.custom.advanced"),
                    advanced_list,
                    false,
                    theme,
                    scale,
                ));

            disclosure = disclosure.child(custom_panel);
        }

        disclosure.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_ready_section(
        &self,
        dialog: &OptimizeDialog,
        candidate: &Candidate,
        strings: &Strings,
        dark: bool,
        theme: Theme,
        palette: tokens::Palette,
        scale: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let s = |v: f32| px(v * scale);
        let entity = cx.entity();

        let sizes_label = strings
            .text("optimizePdf.ready.sizes")
            .replace("{original}", &strings.format_bytes(candidate.original))
            .replace("{optimized}", &strings.format_bytes(candidate.optimized));
        let reduction_pct =
            optimize::reduction_localized(strings, candidate.original, candidate.optimized);
        let reduction_label = strings
            .text("optimizePdf.ready.reduction")
            .replace("{percent}", &reduction_pct);
        let chips = candidate.diagnostic_chips(strings, dialog.pdfa.is_some());

        let mut summary = div()
            .id("optimize-ready-summary")
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_3XL))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(tokens::SPACE_SM))
                    .child(
                        svg()
                            .path("ph:check-circle")
                            .size(s(tokens::ICON_SIZE_SM))
                            .flex_none()
                            .text_color(theme.success),
                    )
                    .child(
                        div()
                            .text_size(s(tokens::TEXT_SIZE_BODY))
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_height(relative(tokens::LINE_HEIGHT_SNUG))
                            .text_color(theme.strong)
                            .child(strings.text("optimizePdf.ready.title").to_owned()),
                    ),
            )
            .child(
                div()
                    .id("optimize-ready-sizes")
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(s(tokens::SPACE_3XL))
                    .child(
                        div()
                            .text_size(s(tokens::TEXT_SIZE_TITLE_SM))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.strong)
                            .child(sizes_label),
                    )
                    .child(
                        Badge::new(reduction_label)
                            .tone(BadgeTone::Success)
                            .variant(BadgeVariant::Subtle)
                            .size(BadgeSize::Sm),
                    ),
            );

        if !chips.is_empty() {
            summary = summary.child(
                div()
                    .id("optimize-ready-chips")
                    .flex()
                    .flex_wrap()
                    .gap(s(tokens::SPACE_SM))
                    .children(chips.into_iter().map(|(_, label)| {
                        Badge::new(label)
                            .tone(BadgeTone::Neutral)
                            .variant(BadgeVariant::Subtle)
                            .size(BadgeSize::Xs)
                    })),
            );
        }

        summary = summary.child(
            div()
                .text_size(s(tokens::TEXT_SIZE_KICKER))
                .line_height(relative(tokens::LINE_HEIGHT_BODY))
                .text_color(theme.muted)
                .whitespace_normal()
                .child(strings.text("optimizePdf.ready.switchNote").to_owned()),
        );

        let mut ready = div()
            .id("optimize-ready")
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_12XL))
            .child(summary);

        // Minimal lossy savings info alert
        if candidate.minimal_savings() {
            let active_preset = match candidate.choice {
                Choice::Preset(index) => index,
                Choice::Custom(_) => dialog.preset,
            };
            let action = optimize::stronger(active_preset, dialog.inspected()).map(|next| {
                let try_entity = entity.clone();
                AlertAction {
                    id: "optimize-try-stronger",
                    label: strings
                        .text("optimizePdf.ready.tryPreset")
                        .replace("{preset}", strings.text(PRESETS[next].1)),
                    disabled: dialog.is_saving,
                    on_click: Box::new(move |window, cx| {
                        try_entity.update(cx, |viewer, cx| {
                            viewer.optimize_compare_preset(next, window, cx);
                        });
                    }),
                }
            });
            ready = ready.child(render_alert(
                "optimize-minimal-savings",
                AlertTone::Info,
                "ph:info",
                strings
                    .text("optimizePdf.ready.minimalLossyTitle")
                    .to_owned(),
                strings
                    .text("optimizePdf.ready.minimalLossyMessage")
                    .to_owned(),
                None,
                action,
                dark,
                scale,
            ));
        }

        // Fault 2: save error warning alert right inside Ready so the reader can retry Save Copy
        if let Some(error) = &dialog.save_error {
            ready = ready.child(render_alert(
                "optimize-save-error",
                AlertTone::Warning,
                "ph:warning-circle",
                strings.text("optimizePdf.notice.failedTitle").to_owned(),
                error.clone(),
                None,
                None,
                dark,
                scale,
            ));
        }

        // Compare Presets horizontal segmented strip
        let field_border: Hsla = rgba(palette.field_border).into();
        let primary_fg: Hsla = rgba(palette.primary_fg).into();
        let mut compare_strip = div()
            .id("optimize-compare-strip")
            .role(Role::Group)
            .aria_label(strings.text("optimizePdf.ready.comparePresets").to_owned())
            .flex()
            .flex_wrap()
            .w_full()
            .min_h(s(tokens::CONTROL_HEIGHT_SM))
            .overflow_hidden()
            .border_1()
            .border_color(field_border)
            .rounded(s(tokens::CONTROL_RADIUS))
            .bg(theme.chrome)
            .when(dialog.is_saving, |el| el.opacity(tokens::OPACITY_DISABLED));

        for (index, (_, label_key)) in PRESETS.iter().enumerate() {
            let is_current = candidate.choice == Choice::Preset(index);
            let label = strings.text(label_key).to_owned();
            let tag = dialog.results[index].as_ref().map(|pct| format!("-{pct}"));
            let aria_label = match &tag {
                Some(t) => format!("{label} {t}"),
                None => label.clone(),
            };
            let disabled = dialog.is_saving;
            let cmp_entity = entity.clone();
            let mut btn = div()
                .id(("optimize-compare", index))
                .debug_selector(|| format!("optimize-compare-{index}"))
                .role(Role::Button)
                .aria_label(aria_label)
                .aria_toggled(if is_current {
                    Toggled::True
                } else {
                    Toggled::False
                })
                .flex()
                .flex_grow(1.0)
                .flex_shrink_0()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(s(tokens::SPACE_SM))
                .min_h(px((tokens::CONTROL_HEIGHT_SM * scale - 2.0).max(20.0)))
                .px(s(tokens::SPACE_3XL))
                .py(s(tokens::SPACE_SM))
                .ml(px(-1.0))
                .mt(px(-1.0))
                .border_l_1()
                .border_t_1()
                .border_color(field_border)
                .text_color(theme.text)
                .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .when(disabled && is_current, |el| theme.raised.mark_on(el))
                .when(!disabled, |el| {
                    el.keyboard_control(theme)
                        .control_states(theme.raised, is_current)
                })
                .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, window, _| {
                    window.prevent_default();
                })
                .on_click(move |_: &ClickEvent, window, cx| {
                    // Fault 3: clicking the active preset is a no-op.
                    if disabled || is_current {
                        return;
                    }
                    cmp_entity.update(cx, |viewer, cx| {
                        viewer.optimize_compare_preset(index, window, cx);
                    });
                })
                .child(label);

            if let Some(tag) = tag {
                btn = btn.child(
                    div()
                        .font(font(tokens::FONT_MONO[0]))
                        .text_size(s(tokens::TEXT_SIZE_KICKER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_current { primary_fg } else { theme.muted })
                        .child(tag),
                );
            }
            compare_strip = compare_strip.child(btn);
        }

        ready = ready.child(
            div()
                .id("optimize-compare-bar")
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .gap(s(tokens::SPACE_SM))
                .child(
                    div()
                        .text_size(s(tokens::TEXT_SIZE_KICKER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted)
                        .child(strings.text("optimizePdf.ready.comparePresets").to_owned()),
                )
                .child(compare_strip),
        );

        // Inspect sample page disclosure
        let sample = dialog.inspected().and_then(|found| found.sample_page);
        let preview_pages = candidate.preview_pages(sample);
        if !preview_pages.is_empty() {
            let inspect_entity = entity.clone();
            let mut inspect_disclosure = Disclosure::new(
                "optimize-inspect-disclosure",
                strings.text("optimizePdf.ready.inspectSample").to_owned(),
                dialog.preview.is_some(),
                move |next_open, _, cx| {
                    inspect_entity.update(cx, |viewer, cx| {
                        viewer.optimize_toggle_preview(next_open, cx);
                    });
                },
            )
            .full_width(false);

            if let Some(preview) = &dialog.preview {
                inspect_disclosure = inspect_disclosure.child(self.render_preview_compare(
                    dialog, preview, strings, theme, palette, scale, window, cx,
                ));
            }
            ready = ready.child(inspect_disclosure);
        }

        ready.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_preview_compare(
        &self,
        dialog: &OptimizeDialog,
        preview: &Preview,
        strings: &Strings,
        theme: Theme,
        palette: tokens::Palette,
        scale: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let s = |v: f32| px(v * scale);
        let entity = cx.entity();
        let current_page = preview.pages.get(preview.at).copied().unwrap_or(1);

        // Left: page Select + Previous/Next IconButtons when > 1 page
        let page_control: AnyElement = if preview.pages.len() > 1 {
            let prev_entity = entity.clone();
            let next_entity = entity.clone();
            let at_start = preview.at == 0;
            let at_end = preview.at + 1 >= preview.pages.len();
            div()
                .flex()
                .items_center()
                .gap(s(tokens::SPACE_SM))
                .child(
                    IconButton::new(
                        "optimize-preview-prev",
                        "ph:caret-left",
                        strings.text("pageDropdown.previousPage").to_owned(),
                    )
                    .size(s(tokens::CONTROL_HEIGHT_SM))
                    .icon_size(s(tokens::CONTROL_ICON_SM))
                    .bg(theme.chrome)
                    .border_color(theme.strong_border)
                    .disabled(at_start)
                    .on_click(move |_, _, cx| {
                        prev_entity.update(cx, |v, cx| v.optimize_step_preview_page(-1, cx));
                    }),
                )
                .child(
                    div().min_w_0().max_w_full().child(
                        ui::select(
                            &dialog.preview_page_select,
                            "optimize-preview-page",
                            strings.text("optimizePdf.preview.page").to_owned(),
                            cx,
                        )
                        .compact(),
                    ),
                )
                .child(
                    IconButton::new(
                        "optimize-preview-next",
                        "ph:caret-right",
                        strings.text("pageDropdown.nextPage").to_owned(),
                    )
                    .size(s(tokens::CONTROL_HEIGHT_SM))
                    .icon_size(s(tokens::CONTROL_ICON_SM))
                    .bg(theme.chrome)
                    .border_color(theme.strong_border)
                    .disabled(at_end)
                    .on_click(move |_, _, cx| {
                        next_entity.update(cx, |v, cx| v.optimize_step_preview_page(1, cx));
                    }),
                )
                .into_any_element()
        } else {
            div()
                .text_size(s(tokens::TEXT_SIZE_KICKER))
                .text_color(theme.muted)
                .child(
                    strings
                        .text("optimizePdf.preview.pageOption")
                        .replace("{page}", &strings.format_uint(u64::from(current_page))),
                )
                .into_any_element()
        };

        // Right: Layout / Side / Zoom SegmentedControls
        let layout_entity = entity.clone();
        let layout_control = div().flex_none().child(
            SegmentedControl::new(
                "optimize-preview-layout",
                strings.text("optimizePdf.preview.layout").to_owned(),
                vec![
                    SegmentOption::new(
                        PreviewLayout::SideBySide,
                        strings.text("optimizePdf.preview.sideBySide").to_owned(),
                    ),
                    SegmentOption::new(
                        PreviewLayout::BeforeAfter,
                        strings.text("optimizePdf.preview.beforeAfter").to_owned(),
                    ),
                ],
                preview.layout,
            )
            .on_change(move |layout, _, cx| {
                layout_entity.update(cx, |viewer, cx| {
                    if let Some((_, dialog)) = viewer.optimize_dialog()
                        && let Some(preview) = &mut dialog.preview
                    {
                        preview.layout = layout;
                        cx.notify();
                    }
                });
            }),
        );

        let zoom_entity = entity.clone();
        let zoom_control = div().flex_none().child(
            SegmentedControl::new(
                "optimize-preview-zoom",
                strings.text("optimizePdf.preview.zoom").to_owned(),
                vec![
                    SegmentOption::new(
                        PreviewZoom::Fit,
                        strings.text("optimizePdf.preview.fit").to_owned(),
                    ),
                    SegmentOption::new(
                        PreviewZoom::Actual,
                        strings.text("optimizePdf.preview.actualSize").to_owned(),
                    ),
                ],
                preview.zoom,
            )
            .on_change(move |zoom, _, cx| {
                zoom_entity.update(cx, |viewer, cx| {
                    if let Some((_, dialog)) = viewer.optimize_dialog()
                        && let Some(preview) = &mut dialog.preview
                    {
                        preview.zoom = zoom;
                        cx.notify();
                    }
                });
            }),
        );

        let mut controls_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(s(tokens::SPACE_3XL))
            .min_w_0()
            .child(layout_control);

        if preview.layout == PreviewLayout::BeforeAfter {
            let side_entity = entity.clone();
            controls_row = controls_row.child(
                div().flex_none().child(
                    SegmentedControl::new(
                        "optimize-preview-side",
                        strings.text("optimizePdf.preview.beforeAfter").to_owned(),
                        vec![
                            SegmentOption::new(
                                PreviewSide::Before,
                                strings.text("optimizePdf.preview.before").to_owned(),
                            ),
                            SegmentOption::new(
                                PreviewSide::After,
                                strings.text("optimizePdf.preview.after").to_owned(),
                            ),
                        ],
                        preview.side,
                    )
                    .on_change(move |side, _, cx| {
                        side_entity.update(cx, |viewer, cx| {
                            if let Some((_, dialog)) = viewer.optimize_dialog()
                                && let Some(preview) = &mut dialog.preview
                            {
                                preview.side = side;
                                cx.notify();
                            }
                        });
                    }),
                ),
            );
        }

        controls_row = controls_row.child(zoom_control);

        let toolbar = div()
            .debug_selector(|| "optimize-preview-toolbar".into())
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_3XL))
            .child(page_control)
            .child(controls_row);

        // Keep the stage stable across preview states and zoom modes.
        let stage_height = (window.viewport_size().height * 0.45).clamp(s(192.), s(448.));
        let panes: Vec<PreviewSide> = match preview.layout {
            PreviewLayout::SideBySide => vec![PreviewSide::Before, PreviewSide::After],
            PreviewLayout::BeforeAfter => vec![preview.side],
        };

        let mut stage = div()
            .id("optimize-preview-stage")
            .debug_selector(|| "optimize-preview-stage".into())
            .relative()
            .flex()
            .w_full()
            .min_w_0()
            .h(stage_height)
            .p(s(tokens::SPACE_9XL))
            .gap(s(tokens::SPACE_9XL))
            .rounded(s(tokens::CONTROL_RADIUS))
            .bg(rgba(palette.bg_muted));

        // Keep both pictures the same size even if only one needs a warning.
        let mut damaged = None;
        for (pane_ix, pane) in panes.into_iter().enumerate() {
            let mut figure = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .gap(s(tokens::SPACE_SM));

            let caption_key = match pane {
                PreviewSide::Before => "optimizePdf.preview.before",
                PreviewSide::After => "optimizePdf.preview.after",
            };
            if preview.layout == PreviewLayout::SideBySide {
                figure = figure.child(
                    div()
                        .w_full()
                        .flex()
                        .justify_center()
                        .text_size(s(tokens::TEXT_SIZE_KICKER))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted)
                        .child(strings.text(caption_key).to_owned()),
                );
            }

            let viewport: AnyElement = match preview.content.shown() {
                Some(PreviewContent::Ready {
                    before,
                    after,
                    before_partial,
                    after_partial,
                    width,
                    height,
                }) => {
                    let (image, partial) = match pane {
                        PreviewSide::Before => (before.clone(), *before_partial),
                        PreviewSide::After => (after.clone(), *after_partial),
                    };
                    if partial {
                        damaged = Some(if damaged.is_some() {
                            "optimizePdf.preview.beforeAfter"
                        } else {
                            caption_key
                        });
                    }
                    let sel = match pane {
                        PreviewSide::Before => "optimize-preview-image-before",
                        PreviewSide::After => "optimize-preview-image-after",
                    };
                    match preview.zoom {
                        PreviewZoom::Fit => div()
                            .debug_selector(move || sel.into())
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .child(
                                img(image)
                                    .max_w_full()
                                    .max_h_full()
                                    .w_full()
                                    .h_full()
                                    .object_fit(gpui::ObjectFit::Contain),
                            )
                            .into_any_element(),
                        PreviewZoom::Actual => div()
                            .id(("optimize-preview-vp", pane_ix))
                            .debug_selector(move || sel.into())
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_x_scroll()
                            .overflow_y_scroll()
                            .child(
                                img(image)
                                    .flex_none()
                                    .w(px(*width as f32))
                                    .h(px(*height as f32)),
                            )
                            .into_any_element(),
                    }
                }
                None | Some(PreviewContent::Unavailable) => {
                    div().flex_1().min_h_0().w_full().into_any_element()
                }
            };

            figure = figure.child(viewport);
            stage = stage.child(figure);
        }

        let show_preview_loading = preview.content.waiting_shown();
        match preview.content.shown() {
            None if show_preview_loading => {
                stage = stage.child(
                    div()
                        .id("optimize-preview-loading")
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(s(tokens::SPACE_MD))
                        .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                        .text_color(theme.muted)
                        .child(crate::ui::motion::icon(
                            "ph:circle-notch",
                            s(tokens::ICON_SIZE_SM),
                            theme.dimmed,
                        ))
                        .child(strings.text("optimizePdf.preview.loading").to_owned()),
                );
            }
            None => {}
            Some(PreviewContent::Unavailable) => {
                stage = stage.child(
                    div()
                        .id("optimize-preview-unavailable")
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(s(tokens::SPACE_MD))
                        .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                        .text_color(theme.muted)
                        .child(
                            svg()
                                .path("ph:image")
                                .size(s(tokens::ICON_SIZE_SM))
                                .flex_none()
                                .text_color(theme.dimmed),
                        )
                        .child(strings.text("optimizePdf.preview.unavailable").to_owned()),
                );
            }
            Some(PreviewContent::Ready { .. }) if show_preview_loading => {
                stage = stage.child(
                    div()
                        .id("optimize-preview-refresh-bar")
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .child(
                            ProgressBar::new(
                                "optimize-preview-refresh-progress",
                                strings.text("optimizePdf.preview.loading").to_owned(),
                            )
                            .variant(ui::ProgressBarVariant::Edge),
                        ),
                );
            }
            Some(PreviewContent::Ready { .. }) => {}
        }

        div()
            .id("optimize-preview")
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(s(tokens::SPACE_3XL))
            .pt(s(tokens::SPACE_3XL))
            .child(toolbar)
            .when_some(damaged, |el, side| {
                let side = strings.text(side);
                let notice = strings.text("common.pageImageIncomplete");
                let message = format!("{side}: {notice}");
                el.child(
                    div()
                        .id("optimize-preview-damage")
                        .debug_selector(|| "optimize-preview-damage".into())
                        .message(Voice::Alert, message.clone())
                        .w_full()
                        .flex_none()
                        .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                        .text_color(theme.strong)
                        .whitespace_normal()
                        .child(message),
                )
            })
            .child(stage)
            .into_any_element()
    }
}

fn render_summary_header(
    file_name: &str,
    inspection: Option<&Option<Inspection>>,
    show_inspecting: bool,
    strings: &Strings,
    theme: Theme,
    scale: f32,
) -> AnyElement {
    let s = |v: f32| px(v * scale);

    let facts = inspection
        .and_then(|res| res.as_ref())
        .filter(|found| found.ineligible.is_none() || found.page_count > 0)
        .map(|found| {
            format!(
                "{} · {}",
                strings.format_bytes(found.file_bytes),
                strings.count("optimizePdf.summary.pages", found.page_count as usize),
            )
        });

    let mut header = div()
        .flex()
        .flex_wrap()
        .items_baseline()
        .justify_between()
        .w_full()
        .min_w_0()
        .gap_x(s(tokens::SPACE_9XL))
        .gap_y(s(tokens::SPACE_XS))
        .child(
            div()
                .min_w_0()
                .text_size(s(tokens::TEXT_SIZE_BODY))
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(relative(tokens::LINE_HEIGHT_SNUG))
                .text_color(theme.strong)
                .whitespace_normal()
                .child(file_name.to_owned()),
        );
    if let Some(facts) = facts {
        header = header.child(
            div()
                .flex_none()
                .text_size(s(tokens::TEXT_SIZE_KICKER))
                .line_height(relative(tokens::LINE_HEIGHT_BODY))
                .text_color(theme.muted)
                .child(facts),
        );
    }

    let composition: Option<AnyElement> = match inspection {
        None => Some(
            div()
                .id("optimize-composition")
                .flex()
                .flex_wrap()
                .items_center()
                .min_h(s(tokens::TEXT_SIZE_KICKER * tokens::LINE_HEIGHT_BODY))
                .gap(s(tokens::SPACE_SM))
                .text_size(s(tokens::TEXT_SIZE_KICKER))
                .line_height(relative(tokens::LINE_HEIGHT_BODY))
                .text_color(theme.muted)
                .when(show_inspecting, |el| {
                    el.child(crate::ui::motion::icon(
                        "ph:circle-notch",
                        s(tokens::ICON_SIZE_XS),
                        theme.dimmed,
                    ))
                    .child(strings.text("optimizePdf.summary.inspecting").to_owned())
                })
                .into_any_element(),
        ),
        Some(None) => Some(
            div()
                .id("optimize-composition")
                .text_size(s(tokens::TEXT_SIZE_KICKER))
                .line_height(relative(tokens::LINE_HEIGHT_BODY))
                .text_color(theme.muted)
                .whitespace_normal()
                .child(strings.text("optimizePdf.summary.inspectFailed").to_owned())
                .into_any_element(),
        ),
        Some(Some(found)) if found.ineligible.is_some() => None,
        Some(Some(found)) => {
            let text = if found.image_count == 0 {
                strings.text("optimizePdf.summary.noImages").to_owned()
            } else {
                let mut parts = Vec::new();
                if found.total_bytes > 0 {
                    let pct = (found.image_share() * 100.0).round() as u64;
                    parts.push(
                        strings
                            .text("optimizePdf.summary.imageShare")
                            .replace("{percent}", &strings.format_uint(pct)),
                    );
                }
                if let Some(dpi) = found.median_dpi {
                    parts.push(
                        strings
                            .text("optimizePdf.summary.dpi")
                            .replace("{dpi}", &strings.format_uint(dpi.round().max(0.0) as u64)),
                    );
                }
                let counts: Vec<String> = [
                    (found.flate_count, "optimizePdf.summary.flateImages"),
                    (found.jpeg_count, "optimizePdf.summary.jpegImages"),
                    (
                        found.monochrome_count,
                        "optimizePdf.summary.monochromeImages",
                    ),
                ]
                .into_iter()
                .filter(|(count, _)| *count > 0)
                .map(|(count, key)| {
                    strings
                        .text(key)
                        .replace("{count}", &strings.format_uint(u64::from(count)))
                })
                .collect();
                if !counts.is_empty() {
                    parts.push(counts.join(", "));
                }
                if found.scanned_pages > 0 {
                    parts.push(strings.count(
                        "optimizePdf.summary.scannedPages",
                        found.scanned_pages as usize,
                    ));
                }
                parts.join(" · ")
            };
            let mut row = div()
                .id("optimize-composition")
                .flex()
                .flex_wrap()
                .items_center()
                .gap(s(tokens::SPACE_SM))
                .text_size(s(tokens::TEXT_SIZE_KICKER))
                .line_height(relative(tokens::LINE_HEIGHT_BODY))
                .text_color(theme.muted)
                .child(div().min_w_0().whitespace_normal().child(text));
            if found.partial {
                row = row.child(
                    div()
                        .id("optimize-partial-badge")
                        .app_tooltip(
                            strings.text("optimizePdf.summary.partialHint").to_owned(),
                            "",
                        )
                        .child(
                            Badge::new(strings.text("optimizePdf.summary.partial").to_owned())
                                .tone(BadgeTone::Neutral)
                                .variant(BadgeVariant::Subtle)
                                .size(BadgeSize::Xs),
                        ),
                );
            }
            Some(row.into_any_element())
        }
    };

    let mut summary = div()
        .id("optimize-summary")
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(s(tokens::SPACE_XS))
        .pb(s(tokens::SPACE_9XL))
        .border_b_1()
        .border_color(theme.border)
        .child(header);
    if let Some(composition) = composition {
        summary = summary.child(composition);
    }
    summary.into_any_element()
}

type AlertClickHandler = Box<dyn Fn(&mut Window, &mut App)>;

struct AlertAction {
    id: &'static str,
    label: String,
    disabled: bool,
    on_click: AlertClickHandler,
}

#[allow(clippy::too_many_arguments)]
fn render_alert(
    id: &'static str,
    tone: AlertTone,
    icon: &'static str,
    title: String,
    description: String,
    extra: Option<AnyElement>,
    action: Option<AlertAction>,
    dark: bool,
    scale: f32,
) -> AnyElement {
    let theme = Theme::new(dark);
    let palette = crate::ui::contrast::palette(dark);
    let s = |v: f32| px(v * scale);

    let accent: Hsla = match tone {
        AlertTone::Info => theme.info,
        AlertTone::Warning => rgba(palette.warning_ink).into(),
        AlertTone::Success => theme.success,
    };
    let voice = match tone {
        AlertTone::Warning => Voice::Alert,
        AlertTone::Info | AlertTone::Success => Voice::Status,
    };

    let mut content = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(s(tokens::SPACE_SM))
        .child(
            div()
                .id("alert-message")
                .message(voice, format!("{title}: {description}"))
                .text_size(s(tokens::FONT_SIZE_SM))
                .font_weight(FontWeight::MEDIUM)
                .line_height(relative(tokens::LINE_HEIGHT_SM))
                .text_color(theme.strong)
                .whitespace_normal()
                .child(title),
        )
        .child(
            div()
                .text_size(s(tokens::FONT_SIZE_SM))
                .line_height(relative(tokens::LINE_HEIGHT_SM))
                .text_color(theme.text)
                .whitespace_normal()
                .child(description),
        );

    if let Some(extra) = extra {
        content = content.child(div().pt(s(tokens::SPACE_XS)).child(extra));
    }

    if let Some(action) = action {
        let on_click = action.on_click;
        let disabled = action.disabled;
        let label = SharedString::from(action.label);
        content = content.child(
            div().flex().pt(s(tokens::SPACE_SM)).child(
                div()
                    .id(action.id)
                    .debug_selector(move || action.id.into())
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(s(tokens::CONTROL_HEIGHT_XS))
                    .px(s(tokens::SPACE_3XL))
                    .rounded(s(tokens::CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.strong_border)
                    .bg(theme.overlay)
                    .text_color(theme.text)
                    .text_size(s(tokens::TEXT_SIZE_KICKER))
                    .font_weight(FontWeight::MEDIUM)
                    .when(disabled, |el| el.opacity(tokens::OPACITY_DISABLED))
                    .when(!disabled, |el| {
                        el.keyboard_control(theme)
                            .control_states(theme.raised, false)
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default();
                            })
                            .on_click(move |_, window, cx| on_click(window, cx))
                    })
                    .child(label),
            ),
        );
    }

    div()
        .id(id)
        .debug_selector(move || id.into())
        .flex()
        .items_start()
        .w_full()
        .min_w_0()
        .p(s(tokens::SPACE_12XL))
        .gap(s(tokens::SPACE_6XL))
        .rounded(s(tokens::RADIUS_2XL))
        .bg(accent.opacity(0.10))
        .border_1()
        .border_color(accent.opacity(0.25))
        .child(
            svg()
                .path(icon)
                .size(s(tokens::CONTROL_ICON_MD))
                .flex_none()
                .text_color(accent),
        )
        .child(content)
        .into_any_element()
}

fn inspector_row(
    label: &str,
    control: impl IntoElement,
    centered: bool,
    theme: Theme,
    scale: f32,
) -> gpui::Div {
    let s = |v: f32| px(v * scale);
    div()
        .flex()
        .w_full()
        .min_w_0()
        .gap(s(tokens::SPACE_9XL))
        .when_else(centered, |el| el.items_center(), |el| el.items_start())
        .child(
            div()
                .flex_none()
                .w(s(INSPECTOR_LABEL_WIDTH))
                .when(!centered, |el| el.pt(s(tokens::SPACE_SM)))
                .text_size(s(tokens::TEXT_SIZE_BODY_SM))
                .font_weight(FontWeight::MEDIUM)
                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                .text_color(theme.muted)
                .whitespace_normal()
                .child(label.to_owned()),
        )
        .child(div().flex_1().min_w_0().child(control))
}

fn render_progress_section(
    status_label: impl IntoElement,
    percent_label: String,
    fraction: Option<f32>,
    bar_label: String,
    theme: Theme,
    scale: f32,
) -> AnyElement {
    let s = |v: f32| px(v * scale);
    div()
        .id("optimize-progress")
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(s(tokens::SPACE_3XL))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(s(tokens::SPACE_9XL))
                .text_size(s(tokens::TEXT_SIZE_KICKER))
                .text_color(theme.muted)
                .child(status_label)
                .child(
                    div()
                        .flex_none()
                        .font(font(tokens::FONT_MONO[0]))
                        .child(percent_label),
                ),
        )
        .child(ProgressBar::new("optimize-progress-bar", bar_label).value(fraction))
        .into_any_element()
}

/// Whether a ready candidate at `made` generation still belongs to the unchanged `expected_source`
/// at `generation` (PR-X07: checked both before and after the destination chooser).
fn candidate_is_current(
    made: Option<u64>,
    generation: u64,
    dirty: bool,
    current_source: &std::path::Path,
    expected_source: &std::path::Path,
) -> bool {
    made == Some(generation) && !dirty && current_source == expected_source
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pilot_edit::optimize::{CandidateOutput, Diagnostics};
    use std::path::Path;

    fn test_candidate(path: PathBuf, choice: Choice, pages: u32) -> Arc<Candidate> {
        Arc::new(Candidate {
            output: CandidateOutput::for_test(path),
            original: 2_000_000,
            optimized: 800_000,
            optimized_pages: pages,
            pages,
            choice,
            diagnostics: Diagnostics {
                replaced_pages: 0,
                recompressed_images: 4,
                flate_converted_images: 0,
                lossless_jpeg_stripped: 1,
                lossless_bilevel_reencoded: 0,
                thumbnails_stripped: 0,
            },
            changed_pages: (1..=pages).collect(),
        })
    }

    #[test]
    fn custom_controls_do_not_offer_embedded_bilevel() {
        let mut values = Values::of_preset(1);
        values.all = false;
        values.color = 1;
        step("color", &mut values, 1, false);
        assert_eq!(values.color, 0);
        step("color", &mut values, -1, false);
        assert_eq!(values.color, 1);
        values.all = true;
        step("color", &mut values, 1, false);
        assert_eq!(values.color, 2);
        step("scope", &mut values, 1, false);
        assert!(values.all);
        step("color", &mut values, -1, false);
        step("scope", &mut values, 1, false);
        assert!(!values.all);
    }

    #[gpui::test]
    fn hidden_optimize_can_return_finish_cancel_and_close(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("optimize-hide", cx);
        let (source, generation) = cx.read(|cx| {
            let shared = view.read(cx).shared().unwrap().read(cx);
            (shared.destination(), shared.generation)
        });
        let original = std::fs::read(&source).unwrap();
        let copy = dir.join("candidate.pdf");
        std::fs::copy(&source, &copy).unwrap();
        let stop = Stop::default();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let edit_generation = viewer
                    .shared()
                    .unwrap()
                    .read(cx)
                    .edits
                    .as_ref()
                    .map(PilotEdit::generation);
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.edit_generation = edit_generation;
                dialog.state = State::Running(Run {
                    done: 10,
                    total: 20,
                    ..Run::new(stop.clone())
                });
                viewer.dismiss(window, cx);
            });
            let toast = view.read(cx).optimize_toast("tab", &view, cx).unwrap();
            assert_eq!(toast.description.as_deref(), Some("50%"));
            assert_eq!(toast.progress_percent, Some(50));
            assert_eq!(toast.actions.len(), 2);
            assert!(!stop.stopped());
            (toast.actions[0].on_click)(window, cx);
            assert!(view.read(cx).controls.dialog.is_some());

            view.update(cx, |viewer, cx| {
                assert!(viewer.optimize_toast("tab", &view, cx).is_none());
                viewer.dismiss(window, cx);
                let candidate = test_candidate(copy, Choice::Preset(0), 1);
                viewer.optimize_ran(
                    Ok(Optimized::Ready(Box::new(
                        Arc::try_unwrap(candidate).ok().unwrap(),
                    ))),
                    Choice::Preset(0),
                    generation,
                    cx,
                );
            });
            let ready = view.read(cx).optimize_toast("tab", &view, cx).unwrap();
            assert!(matches!(ready.tone, ui::ToastTone::Success));
            assert_eq!(ready.actions.len(), 1);
            (ready.actions[0].on_click)(window, cx);

            let stop = Stop::default();
            view.update(cx, |viewer, cx| {
                viewer.optimize_dialog().unwrap().1.state = State::Running(Run::new(stop.clone()));
                viewer.dismiss(window, cx);
            });
            let toast = view.read(cx).optimize_toast("tab", &view, cx).unwrap();
            (toast.actions[1].on_click)(window, cx);
            assert!(stop.stopped());
            view.update(cx, |viewer, cx| {
                viewer.optimize_ran(Err(None), Choice::Preset(0), generation, cx);
                assert!(viewer.optimize_toast("tab", &view, cx).is_none());

                viewer.optimize_open(window, cx);
                let stop = Stop::default();
                viewer.optimize_dialog().unwrap().1.state = State::Running(Run::new(stop.clone()));
                viewer.dismiss(window, cx);
                viewer.close_confirmed(cx);
                assert!(stop.stopped());
                assert!(viewer.optimize_toast("tab", &view, cx).is_none());
                assert_eq!(std::fs::read(&source).unwrap(), original);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn tab_move_reveals_a_hidden_optimize_without_losing_its_work(cx: &mut gpui::TestAppContext) {
        use crate::workspace::{session, window::Target};
        let dir = tempfile::tempdir().unwrap();
        let (source, _) = session::tests::three_tabs(dir.path(), cx);
        let stop = Stop::default();
        let candidate = test_candidate(dir.path().join("copy.pdf"), Choice::Preset(0), 1);
        source
            .update(cx, |w, window, cx| {
                let view = w.active_viewer().unwrap().clone();
                let tab = w.agent_tabs().0.unwrap().clone();
                view.update(cx, |v, cx| {
                    v.optimize_open(window, cx);
                    v.optimize_dialog().unwrap().1.state = State::Running(Run::new(stop.clone()));
                    v.dismiss(window, cx);
                    assert!(v.has_parked_optimization());
                    assert!(v.snapshot(cx).is_none());
                });
                w.transfer(&tab, Target::NewWindow, window, cx);
                assert!(w.active_viewer() == Some(&view));
                view.update(cx, |v, cx| {
                    assert!(!v.has_parked_optimization());
                    assert!(matches!(
                        v.optimize_dialog().unwrap().1.state,
                        State::Running(_)
                    ));
                    assert!(!stop.stopped());
                    v.dismiss(window, cx);
                    v.optimize_dialog().unwrap().1.state = State::Ready(candidate.clone(), 0);
                    assert!(v.has_parked_optimization());
                    assert!(v.snapshot(cx).is_none());
                });
                w.transfer(&tab, Target::NewWindow, window, cx);
                assert!(w.active_viewer() == Some(&view));
                view.update(cx, |v, _| {
                    assert!(!v.has_parked_optimization());
                    assert!(matches!(&v.optimize_dialog().unwrap().1.state,
                    State::Ready(found, _) if Arc::ptr_eq(found, &candidate)));
                });
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(session::workspaces).len(), 1);
    }

    #[gpui::test]
    fn closing_asks_before_it_stops_a_hidden_optimize(cx: &mut gpui::TestAppContext) {
        use crate::workspace::close::{Confirmations, Decision, Scope};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("optimize-ask", cx);
        let stop = Stop::default();
        let decision = view.update_in(cx, |viewer, window, cx| {
            viewer.optimize_open(window, cx);
            viewer.optimize_dialog().unwrap().1.state = State::Running(Run::new(stop.clone()));
            viewer.dismiss(window, cx);
            viewer.may_close(Scope::Tab, false, &Confirmations::default(), window, cx)
        });
        assert_eq!(decision, Decision::Prompted);
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).dialog_kind()),
            Some("confirm-close")
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).dialog_kind()), None);
        assert!(!stop.stopped());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn closing_keeps_a_running_optimize_and_drops_a_ready_one(cx: &mut gpui::TestAppContext) {
        use crate::workspace::close::{Confirmations, Decision, Scope};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("optimize-close", cx);
        let candidate = test_candidate(dir.join("candidate.pdf"), Choice::Preset(0), 1);
        let kept = Arc::downgrade(&candidate);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let close = |viewer: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>| {
                    viewer.may_close(Scope::Window, false, &Confirmations::default(), window, cx)
                };
                viewer.optimize_open(window, cx);
                let stop = Stop::default();
                viewer.optimize_dialog().unwrap().1.state = State::Running(Run::new(stop.clone()));
                assert_eq!(close(viewer, window, cx), Decision::Blocked);
                assert_eq!(viewer.dialog_kind(), Some("optimize"));
                assert!(!stop.stopped());

                viewer.optimize_dialog().unwrap().1.state = State::Ready(candidate, 0);
                let shared = viewer.shared().unwrap().clone();
                shared.update(cx, |shared, _| shared.saving = true);
                assert_eq!(close(viewer, window, cx), Decision::Blocked);
                assert_eq!(viewer.dialog_kind(), Some("optimize"));

                shared.update(cx, |shared, _| shared.saving = false);
                assert_eq!(close(viewer, window, cx), Decision::Ready);
                assert_eq!(viewer.dialog_kind(), None);
                assert!(kept.upgrade().is_none(), "its scratch file goes with it");
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn candidate_is_rejected_when_generation_or_dirty_changes_after_chooser() {
        let src = PathBuf::from("/tmp/book.pdf");
        assert!(candidate_is_current(Some(4), 4, false, &src, &src));
        assert!(
            !candidate_is_current(None, 4, false, &src, &src),
            "missing candidate must refuse save"
        );
        assert!(
            !candidate_is_current(Some(4), 5, false, &src, &src),
            "generation change while chooser was open must refuse save"
        );
        assert!(
            !candidate_is_current(Some(4), 4, true, &src, &src),
            "unsaved edits made while chooser was open must refuse save"
        );
        assert!(
            !candidate_is_current(Some(4), 4, false, Path::new("/tmp/other.pdf"), &src),
            "destination change while chooser was open must refuse save"
        );
    }

    #[gpui::test]
    fn a_copy_saved_after_an_edit_leaves_the_tab_on_its_document(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("optimize-stale", cx);
        let path = |cx: &App| view.read(cx).shared().unwrap().read(cx).destination();
        let source = cx.read(path);
        let copy = dir.join("sample-optimized.pdf");
        std::fs::copy(&source, &copy).unwrap();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let generation = viewer.shared().unwrap().read(cx).generation;
                // The document moved on while the copy was written.
                viewer.optimize_written((200, 100), generation + 1, &source, copy.clone(), cx);
                let (_, dialog) = viewer.optimize_dialog().expect("the report");
                assert!(matches!(
                    &dialog.state,
                    State::Notice("optimizePdf.successTitle", message, None)
                        if message.contains("50%")
                ));
            });
        });
        cx.run_until_parked();
        assert_eq!(cx.read(path), source);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_copy_saved_while_ocr_reads_leaves_the_run_and_the_tab_alone(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ocr::{run::Phase, session::Status};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("optimize-ocr", cx);
        let path = |cx: &App| view.read(cx).shared().unwrap().read(cx).destination();
        let source = cx.read(path);
        let copy = dir.join("sample-optimized.pdf");
        std::fs::copy(&source, &copy).unwrap();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let shared = viewer.shared().unwrap().clone();
                let generation = shared.update(cx, |shared, _| {
                    shared.ocr.status = Status::Running(Phase::Processing { done: 3, total: 9 });
                    shared.generation
                });
                viewer.optimize_written((200, 100), generation, &source, copy.clone(), cx);
                let (_, dialog) = viewer.optimize_dialog().expect("the report");
                assert!(matches!(
                    &dialog.state,
                    State::Notice("optimizePdf.successTitle", _, None)
                ));
            });
        });
        cx.run_until_parked();
        assert_eq!(cx.read(path), source);
        cx.read(|cx| assert!(view.read(cx).shared().unwrap().read(cx).ocr.active()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_protected_pdf_is_refused_when_its_inspection_failed(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("optimize-protected-uninspected", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let shared = viewer.shared().unwrap().clone();
                for protected in [false, true] {
                    shared.update(cx, |shared, _| shared.protected = protected);
                    viewer.optimize_open(window, cx);
                    let applied = viewer.optimize_apply_inspection(None, protected, window, cx);
                    let source = shared.read(cx).view_path();
                    let (_, dialog) = viewer.optimize_dialog().unwrap();
                    dialog.inspection.set_ready(source, applied);
                    assert_eq!(dialog.can_optimize(), !protected);
                    assert_eq!(dialog.ineligible(), protected.then_some("encrypted"));
                }
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn late_inspection_does_not_overwrite_user_selected_preset(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("optimize-late-inspect", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                // User picks Lossless (index 0) before inspection completes.
                viewer.optimize_select_preset(0, window, cx);
                let found = Inspection {
                    file_bytes: 4_096_000,
                    page_count: 12,
                    recommended: Some(3), // smallScanned
                    image_count: 12,
                    ..Inspection::default()
                };
                let applied = viewer.optimize_apply_inspection(Some(found), false, window, cx);
                let source = viewer.shared().unwrap().read(cx).view_path();
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.inspection.set_ready(source, applied);
                assert_eq!(
                    dialog.preset, 0,
                    "late inspection must not overwrite user's chosen preset"
                );
                assert!(dialog.user_selected_preset);
                assert!(dialog.inspected().is_some());
            });
        });
        // Contrast: when user has NOT selected a preset, recommendation applies.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let found = Inspection {
                    file_bytes: 4_096_000,
                    page_count: 12,
                    recommended: Some(3),
                    image_count: 12,
                    ..Inspection::default()
                };
                let applied = viewer.optimize_apply_inspection(Some(found), false, window, cx);
                let source = viewer.shared().unwrap().read(cx).view_path();
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.inspection.set_ready(source, applied);
                assert_eq!(dialog.preset, 3);
                assert!(!dialog.user_selected_preset);
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn failed_save_copy_preserves_ready_state_and_surfaces_error_notice(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("optimize-save-fail-ready", cx);
        let store = crate::store::Store::open(&dir.join("profile")).unwrap();
        cx.update(|_, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store = Some(store);
        });
        let source = cx.read(|cx| view.read(cx).shared().unwrap().read(cx).destination());
        let copy = dir.join("candidate.pdf");
        std::fs::copy(&source, &copy).unwrap();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let generation = viewer.shared().unwrap().read(cx).generation;
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.inspection.set_ready(
                    source.clone(),
                    Some(Inspection {
                        file_bytes: 2_000_000,
                        page_count: 3,
                        ..Inspection::default()
                    }),
                );
                dialog.state = State::Ready(
                    test_candidate(copy.clone(), Choice::Preset(2), 3),
                    generation,
                );
                // Writing over `source` fails with a "destination" error in `optimize::save_copy`.
                viewer.optimize_write(source.clone(), SystemTime::now(), source.clone(), cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.read(|cx| {
            let Dialog {
                panel: Panel::Optimize(dialog),
                ..
            } = view.read(cx).controls.dialog.as_ref().unwrap()
            else {
                panic!("optimize dialog closed unexpectedly");
            };
            assert!(
                matches!(&dialog.state, State::Ready(..)),
                "failed Save Copy must preserve State::Ready for retry"
            );
            assert!(!dialog.is_saving);
            assert!(
                dialog.save_error.is_some(),
                "failed Save Copy must surface a warning error message"
            );
        });
        assert!(cx.debug_bounds("optimize-save-error").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn ready_save_copy_tab<'a>(
        name: &str,
        candidate_bytes: &[u8],
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        PathBuf,
        PathBuf,
        Entity<Viewer>,
        &'a mut gpui::VisualTestContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab(name, cx);
        let store = crate::store::Store::open(&dir.join("profile")).unwrap();
        cx.update(|_, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store = Some(store);
        });
        let source = cx.read(|cx| view.read(cx).shared().unwrap().read(cx).destination());
        let candidate = dir.join("candidate.pdf");
        std::fs::write(&candidate, candidate_bytes).unwrap();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let generation = viewer.shared().unwrap().read(cx).generation;
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.inspection.set_ready(
                    source.clone(),
                    Some(Inspection {
                        file_bytes: 2_000_000,
                        page_count: 3,
                        ..Inspection::default()
                    }),
                );
                dialog.state = State::Ready(
                    test_candidate(candidate.clone(), Choice::Preset(2), 3),
                    generation,
                );
            });
        });
        (dir, source, view, cx)
    }

    fn assert_no_stage_files(dir: &Path) {
        let leftover: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(
            leftover.is_empty(),
            "unexpected leftover stage files in {}: {leftover:?}",
            dir.display()
        );
    }

    fn assert_ready_with_error(view: &Entity<Viewer>, cx: &mut gpui::VisualTestContext) {
        cx.read(|cx| {
            let Dialog {
                panel: Panel::Optimize(dialog),
                ..
            } = view.read(cx).controls.dialog.as_ref().expect("dialog open")
            else {
                panic!("optimize dialog closed unexpectedly");
            };
            assert!(
                matches!(&dialog.state, State::Ready(..)),
                "failed Save Copy must keep State::Ready for retry"
            );
            assert!(!dialog.is_saving);
            assert!(
                dialog.save_error.is_some(),
                "failed Save Copy must report an error"
            );
        });
    }

    #[gpui::test]
    fn save_copy_refuses_file_created_after_choice(cx: &mut gpui::TestAppContext) {
        let candidate_bytes = b"%PDF-1.4\noptimized-copy\n";
        let other_bytes = b"other-writer-created-after-choice";
        let (dir, source, view, cx) =
            ready_save_copy_tab("optimize-save-absent-race", candidate_bytes, cx);
        let target = dir.join("copy.pdf");
        assert!(!target.exists());

        // Chooser returns `target` while it is absent.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_write(target.clone(), SystemTime::now(), source.clone(), cx);
            });
        });
        // Controlled pause after choice: another writer creates `target` before promotion.
        // chance-ok: the clock of the file system goes in steps, and the file must be newer than the choice
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(&target, other_bytes).unwrap();
        cx.run_until_parked();

        assert_eq!(
            std::fs::read(&target).unwrap(),
            other_bytes,
            "other writer's newly created file must stay intact"
        );
        assert_no_stage_files(&dir);
        assert_ready_with_error(&view, cx);

        // Candidate stays available and retry to a free path succeeds.
        let retry = dir.join("retry.pdf");
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_write(retry.clone(), SystemTime::now(), source.clone(), cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read(&retry).unwrap(), candidate_bytes);
        assert_eq!(std::fs::read(&target).unwrap(), other_bytes);
        assert_no_stage_files(&dir);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn save_copy_refuses_file_replaced_after_choice(cx: &mut gpui::TestAppContext) {
        let candidate_bytes = b"%PDF-1.4\noptimized-copy\n";
        let approved_bytes = b"approved-earlier-version";
        let other_bytes = b"other-writer-replaced-approved-target!";
        let (dir, source, view, cx) =
            ready_save_copy_tab("optimize-save-replaced-race", candidate_bytes, cx);
        let target = dir.join("copy.pdf");
        std::fs::write(&target, approved_bytes).unwrap();

        // Chooser returns `target` while it holds `approved_bytes`.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_write(target.clone(), SystemTime::now(), source.clone(), cx);
            });
        });
        // Controlled pause after choice: another writer replaces `target`.
        // chance-ok: the clock of the file system goes in steps, and the file must be newer than the choice
        std::thread::sleep(Duration::from_millis(30));
        let replacement = dir.join("replacement-writer.pdf");
        std::fs::write(&replacement, other_bytes).unwrap();
        std::fs::rename(&replacement, &target).unwrap();
        cx.run_until_parked();

        assert_eq!(
            std::fs::read(&target).unwrap(),
            other_bytes,
            "other writer's replacement must stay intact"
        );
        assert_no_stage_files(&dir);
        assert_ready_with_error(&view, cx);

        // Candidate stays available and retry to a free path succeeds.
        let retry = dir.join("retry.pdf");
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_write(retry.clone(), SystemTime::now(), source.clone(), cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read(&retry).unwrap(), candidate_bytes);
        assert_eq!(std::fs::read(&target).unwrap(), other_bytes);
        assert_no_stage_files(&dir);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn save_copy_refuses_source_as_target(cx: &mut gpui::TestAppContext) {
        let candidate_bytes = b"%PDF-1.4\noptimized-copy\n";
        let (dir, source, view, cx) =
            ready_save_copy_tab("optimize-save-source-target", candidate_bytes, cx);
        let original = std::fs::read(&source).unwrap();

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_write(source.clone(), SystemTime::now(), source.clone(), cx);
            });
        });
        cx.run_until_parked();

        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert_no_stage_files(&dir);
        assert_ready_with_error(&view, cx);

        let retry = dir.join("retry.pdf");
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_write(retry.clone(), SystemTime::now(), source.clone(), cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read(&retry).unwrap(), candidate_bytes);
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert_no_stage_files(&dir);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[gpui::test]
    fn save_copy_unchanged_approved_target_preserves_permissions(cx: &mut gpui::TestAppContext) {
        use std::os::unix::fs::PermissionsExt;

        let candidate_bytes = b"%PDF-1.4\noptimized-copy\n";
        let (dir, source, view, cx) =
            ready_save_copy_tab("optimize-save-approved-perms", candidate_bytes, cx);
        let target = dir.join("copy.pdf");
        std::fs::write(&target, b"old-approved-version").unwrap();
        let default_mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        let expected_mode = if default_mode == 0o600 { 0o640 } else { 0o600 };
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(expected_mode)).unwrap();

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_write(target.clone(), SystemTime::now(), source.clone(), cx);
            });
        });
        cx.run_until_parked();

        assert_eq!(std::fs::read(&target).unwrap(), candidate_bytes);
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            expected_mode
        );
        assert_no_stage_files(&dir);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[gpui::test]
    fn save_copy_read_only_folder_refuses_write(cx: &mut gpui::TestAppContext) {
        use std::os::unix::fs::PermissionsExt;

        let candidate_bytes = b"%PDF-1.4\noptimized-copy\n";
        let (dir, source, view, cx) =
            ready_save_copy_tab("optimize-save-ro-folder", candidate_bytes, cx);
        let ro_dir = dir.join("readonly");
        std::fs::create_dir_all(&ro_dir).unwrap();
        let target = ro_dir.join("copy.pdf");
        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_write(target.clone(), SystemTime::now(), source.clone(), cx);
            });
        });
        cx.run_until_parked();

        assert!(!target.exists());
        assert_no_stage_files(&ro_dir);
        assert_ready_with_error(&view, cx);

        std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let retry = dir.join("retry.pdf");
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_write(retry.clone(), SystemTime::now(), source.clone(), cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read(&retry).unwrap(), candidate_bytes);
        assert_no_stage_files(&dir);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn replaced_optimize_preview_ignores_old_reply(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("optimize-late-preview", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.state = State::Ready(
                    test_candidate(dir.join("missing-a.pdf"), Choice::Preset(1), 1),
                    0,
                );
                viewer.optimize_toggle_preview(true, cx);
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.state = State::Ready(
                    test_candidate(dir.join("missing-b.pdf"), Choice::Preset(2), 1),
                    0,
                );
                dialog.preview = Some(Preview::new(vec![1]));
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                assert!(dialog.preview.as_ref().unwrap().content.shown().is_none());
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn clicking_active_compare_preset_does_not_restart_optimization(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("optimize-compare-noop", cx);
        let source = cx.read(|cx| view.read(cx).shared().unwrap().read(cx).destination());
        let copy = dir.join("candidate.pdf");
        std::fs::copy(&source, &copy).unwrap();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let generation = viewer.shared().unwrap().read(cx).generation;
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.inspection.set_ready(
                    source.clone(),
                    Some(Inspection {
                        file_bytes: 2_000_000,
                        page_count: 3,
                        ..Inspection::default()
                    }),
                );
                dialog.preset = 2;
                dialog.state = State::Ready(
                    test_candidate(copy.clone(), Choice::Preset(2), 3),
                    generation,
                );
                // Activating the already-active preset must be a complete no-op.
                viewer.optimize_compare_preset(2, window, cx);
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                assert!(
                    matches!(&dialog.state, State::Ready(c, _) if c.choice == Choice::Preset(2)),
                    "active Compare preset must not restart optimization"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn optimize_error_is_revealed_with_technical_details(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("optimize-error-reveal", cx);
        cx.simulate_resize(gpui::size(px(800.), px(480.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let generation = viewer.shared().unwrap().read(cx).generation;
                let source = viewer.shared().unwrap().read(cx).view_path();
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.inspection.set_ready(
                    source,
                    Some(Inspection {
                        file_bytes: 2_000_000,
                        page_count: 3,
                        ..Inspection::default()
                    }),
                );
                dialog.custom_open = true;
                viewer.optimize_ran(
                    Err(Some(crate::engine::Error::new(
                        "protocol",
                        "OPTIMIZE_SENTINEL",
                    ))),
                    Choice::Preset(0),
                    generation,
                    cx,
                );
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let body = cx.debug_bounds("dialog-body").unwrap();
        let notice = cx.debug_bounds("optimize-notice").unwrap();
        assert!(notice.top() >= body.top() && notice.bottom() <= body.bottom());
        let details = cx.debug_bounds("optimize-notice-details-trigger").unwrap();
        cx.simulate_click(details.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("optimize-detail-text").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn customize_reveals_max_resolution_without_scrolling_when_it_fits(
        cx: &mut gpui::TestAppContext,
    ) {
        for (width, height) in [(1280., 800.), (1920., 1080.)] {
            let (dir, view, cx) =
                crate::viewport::tab::tests::editable_tab("optimize-reveal-dpi", cx);
            cx.simulate_resize(gpui::size(px(width), px(height)));
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.optimize_open(window, cx);
                    viewer.optimize_select_preset(3, window, cx);
                });
                window.draw(cx).clear(cx);
            });
            let trigger = cx
                .debug_bounds("optimize-custom-disclosure-trigger")
                .unwrap();
            cx.simulate_click(trigger.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));

            let body = cx.debug_bounds("dialog-body").unwrap();
            let dpi = cx.debug_bounds("optimize-max-resolution-row").unwrap();
            assert!(
                dpi.top() >= body.top() && dpi.bottom() <= body.bottom(),
                "{width}x{height}: {dpi:?} lies outside {body:?}"
            );
            if height == 1080. {
                cx.update(|_, cx| {
                    view.update(cx, |viewer, _| {
                        let (_, dialog) = viewer.optimize_dialog().unwrap();
                        assert_eq!(dialog.body_scroll.offset().y, px(0.));
                    });
                });
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[gpui::test]
    fn fixed_width_stays_unchanged_when_toggling_inspect_sample_preview(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("optimize-fixed-width", cx);
        let source = cx.read(|cx| view.read(cx).shared().unwrap().read(cx).destination());
        let copy = dir.join("candidate.pdf");
        std::fs::copy(&source, &copy).unwrap();
        cx.simulate_resize(gpui::size(px(1024.), px(768.)));

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.optimize_open(window, cx));
            window.draw(cx).clear(cx);
        });
        let first = cx.debug_bounds("optimize-presets-0").unwrap();
        let second = cx.debug_bounds("optimize-presets-1").unwrap();
        assert!(
            (px(54.)..=px(56.)).contains(&first.size.height),
            "{first:?}"
        );
        assert_eq!(second.top(), first.bottom() - px(1.));

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let generation = viewer.shared().unwrap().read(cx).generation;
                let source = viewer.shared().unwrap().read(cx).view_path();
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.inspection.set_ready(
                    source,
                    Some(Inspection {
                        file_bytes: 2_000_000,
                        page_count: 4,
                        ..Inspection::default()
                    }),
                );
                dialog.state = State::Ready(
                    test_candidate(copy.clone(), Choice::Preset(2), 4),
                    generation,
                );
                dialog.preview = None;
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let header_closed = cx.debug_bounds("dialog-header").unwrap();
        assert_eq!(
            header_closed.size.width,
            px(tokens::OPTIMIZE_DIALOG_MAX_WIDTH - 2.0)
        );

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_toggle_preview(true, cx);
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let header_open = cx.debug_bounds("dialog-header").unwrap();
        let stage_loading = cx.debug_bounds("optimize-preview-stage").unwrap();
        assert_eq!(
            header_open.size.width, header_closed.size.width,
            "dialog width must never jump when Inspect sample preview opens"
        );
        assert!(
            (stage_loading.size.height - px(768. * 0.45)).abs() < px(1.),
            "preview stage should fit 45% of the window: {stage_loading:?}"
        );

        // Switching preview status to Unavailable keeps the exact same stage height and dialog width.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                if let Some((_, dialog)) = viewer.optimize_dialog()
                    && let Some(preview) = &mut dialog.preview
                {
                    preview.content.set_ready(
                        (PathBuf::new(), PathBuf::new(), 1),
                        PreviewContent::Unavailable,
                    );
                    cx.notify();
                }
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let stage_unavailable = cx.debug_bounds("optimize-preview-stage").unwrap();
        assert_eq!(stage_unavailable.size.height, stage_loading.size.height);
        assert_eq!(
            cx.debug_bounds("dialog-header").unwrap().size.width,
            header_closed.size.width
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn custom_dpi_slider_checkboxes_and_pdfa_consent_gate_optimize(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("optimize-controls-pdfa", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let found = Inspection {
                    file_bytes: 1_500_000,
                    page_count: 5,
                    recommended: Some(2),
                    pdfa: Some("PDF/A-2b".into()),
                    image_count: 5,
                    ..Inspection::default()
                };
                let applied = viewer.optimize_apply_inspection(Some(found), false, window, cx);
                let source = viewer.shared().unwrap().read(cx).view_path();
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.inspection.set_ready(source, applied);
                assert!(
                    !dialog.can_optimize(),
                    "PDF/A consent must gate Optimize until accepted"
                );
                // Calling optimize_start while PDF/A consent is unchecked must refuse to run.
                viewer.optimize_start(cx);
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                assert!(matches!(dialog.state, State::Choosing));

                // Accepting PDF/A consent unlocks Optimize.
                dialog.pdfa.as_mut().unwrap().1 = true;
                assert!(dialog.can_optimize());

                // Open custom settings, edit custom DPI via NumberField, quality via Slider, and checkboxes.
                dialog.custom_open = true;
                let dpi_field = dialog.dpi_field.clone();
                dpi_field.update(cx, |field, cx| field.jump_to(240.0, window, cx));
                let quality_slider = dialog.quality_slider.clone();
                viewer.optimize_set_quality(&quality_slider, 64.0, window, cx);
            });
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                let custom = dialog.custom.as_ref().expect("custom settings active");
                assert_eq!(custom.max_dpi, Some(240));
                assert_eq!(custom.jpeg_quality, 64);
                assert!(dialog.user_selected_preset);
                assert!(!dialog.is_quality_disabled());

                // Toggling all 3 advanced checkboxes updates custom settings.
                viewer.optimize_update_custom(
                    |_, v| {
                        v.recompress_flate = false;
                        v.lossless_images = false;
                        v.strip_thumbnails = true;
                    },
                    cx,
                );
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                let custom = dialog.custom.as_ref().unwrap();
                assert!(!custom.recompress_flate);
                assert!(!custom.lossless_images);
                assert!(custom.strip_thumbnails);

                // Switching to lossless disables quality slider and refuses quality updates.
                viewer.optimize_update_custom(|_, v| v.lossy = false, cx);
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                assert!(dialog.is_quality_disabled());
                let slider = dialog.quality_slider.clone();
                viewer.optimize_set_quality(&slider, 45.0, window, cx);
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                assert_eq!(
                    dialog.effective_settings().jpeg_quality,
                    64,
                    "quality slider must not mutate while disabled in lossless mode"
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("optimize-pdfa-warning").is_some());
        assert!(cx.debug_bounds("optimize-custom-dpi").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn optimize_save_picker_reports_errors_keeps_cancel_silent_and_guards_stale_target(
        cx: &mut gpui::TestAppContext,
    ) {
        let candidate_bytes = b"%PDF-1.4\noptimized-picker-copy\n";
        let (dir, source, view, cx) = ready_save_copy_tab("optimize-picker", candidate_bytes, cx);
        let candidate_path = dir.join("candidate.pdf");
        let dest = dir.join("optimized-copy.pdf");
        let stale_dest = dir.join("stale-copy.pdf");

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let expected_err = text(cx, "errors.export.writeFailed");

                // Explicit cancel stays silent and writes nothing.
                viewer.optimize_dialog().unwrap().1.is_saving = true;
                viewer.controls.set_picker(true);
                viewer.finish_optimize_save_pick::<&str>(
                    Ok(Ok(None)),
                    SystemTime::now(),
                    source.clone(),
                    cx,
                );
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                assert!(!dialog.is_saving);
                assert_eq!(dialog.save_error, None);
                assert!(matches!(dialog.state, State::Ready(_, _)));
                assert!(!dest.exists());

                // Portal error surfaces save_error and writes nothing.
                viewer.optimize_dialog().unwrap().1.is_saving = true;
                viewer.controls.set_picker(true);
                viewer.finish_optimize_save_pick(
                    Ok(Err("portal error")),
                    SystemTime::now(),
                    source.clone(),
                    cx,
                );
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                assert!(!dialog.is_saving);
                assert_eq!(dialog.save_error.as_deref(), Some(expected_err.as_str()));
                assert!(matches!(dialog.state, State::Ready(_, _)));
                assert!(!dest.exists());

                // Dropped sender surfaces the same error and writes nothing.
                {
                    let (_, dialog) = viewer.optimize_dialog().unwrap();
                    dialog.save_error = None;
                    dialog.is_saving = true;
                }
                viewer.controls.set_picker(true);
                viewer.finish_optimize_save_pick::<&str>(
                    Err(futures::channel::oneshot::Canceled),
                    SystemTime::now(),
                    source.clone(),
                    cx,
                );
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                assert!(!dialog.is_saving);
                assert_eq!(dialog.save_error.as_deref(), Some(expected_err.as_str()));
                assert!(matches!(dialog.state, State::Ready(_, _)));
                assert!(!dest.exists());

                // Stale target control: a generation change refuses writing.
                viewer.shared().unwrap().update(cx, |shared, _| {
                    shared.generation += 1;
                });
                let next_generation = viewer.shared().unwrap().read(cx).generation;
                viewer.optimize_dialog().unwrap().1.save_error = None;
                viewer.optimize_dialog().unwrap().1.is_saving = true;
                viewer.finish_optimize_save_pick::<&str>(
                    Ok(Ok(Some(stale_dest.clone()))),
                    SystemTime::now(),
                    source.clone(),
                    cx,
                );
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                assert!(!dialog.is_saving);
                assert!(matches!(
                    dialog.state,
                    State::Notice("optimizePdf.notice.documentChangedTitle", _, _)
                ));
                assert!(!stale_dest.exists());

                // Valid chosen path at the current generation writes the optimized copy.
                let candidate = test_candidate(candidate_path.clone(), Choice::Preset(2), 3);
                viewer.optimize_dialog().unwrap().1.state =
                    State::Ready(candidate, next_generation);
                viewer.optimize_dialog().unwrap().1.is_saving = true;
                viewer.controls.set_picker(true);
                viewer.finish_optimize_save_pick::<&str>(
                    Ok(Ok(Some(dest.clone()))),
                    SystemTime::now(),
                    source.clone(),
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert_eq!(
            std::fs::read(&dest).expect("chosen destination must be written"),
            candidate_bytes
        );

        // Closed-panel late failure does not reopen or surface an error.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.dismiss(window, cx);
                assert!(viewer.optimize_dialog().is_none());
                viewer.controls.set_picker(true);
                viewer.finish_optimize_save_pick(
                    Ok(Err("late portal failure")),
                    SystemTime::now(),
                    source.clone(),
                    cx,
                );
                assert!(viewer.optimize_dialog().is_none());
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn another_preset_keeps_the_sample_pictures_until_its_own_are_drawn(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("optimize-preset-sample", cx);
        let source = cx.read(|cx| view.read(cx).shared().unwrap().read(cx).destination());
        let copies = [dir.join("first.pdf"), dir.join("second.pdf")];
        for copy in &copies {
            std::fs::copy(&source, copy).unwrap();
        }
        let ready = |viewer: &mut Viewer, copy: &PathBuf, preset, cx: &mut Context<Viewer>| {
            let generation = viewer.shared().unwrap().read(cx).generation;
            let choice = Choice::Preset(preset);
            let made = Arc::into_inner(test_candidate(copy.clone(), choice.clone(), 3)).unwrap();
            viewer.optimize_ran(Ok(Optimized::Ready(Box::new(made))), choice, generation, cx);
        };
        let selectors = [
            "optimize-preview-image-before",
            "optimize-preview-image-after",
        ];
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let edits = viewer.shared().unwrap().read(cx).edits.as_ref();
                let edit_generation = edits.map(PilotEdit::generation);
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.edit_generation = edit_generation;
                let found = Inspection {
                    file_bytes: 2_000_000,
                    page_count: 3,
                    ..Inspection::default()
                };
                dialog.inspection.set_ready(source.clone(), Some(found));
                ready(viewer, &copies[0], 2, cx);
                viewer.optimize_step_preview_page(1, cx);
                let img = image_of(image::RgbaImage::new(4, 4));
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                let preview = dialog.preview.as_mut().unwrap();
                preview.zoom = PreviewZoom::Actual;
                preview.content.set_ready(
                    (source.clone(), copies[0].clone(), 2),
                    PreviewContent::Ready {
                        before: img.clone(),
                        after: img,
                        before_partial: false,
                        after_partial: true,
                        width: 4,
                        height: 4,
                    },
                );
                // A picture of the first copy is still being drawn when the next run starts.
                viewer.optimize_step_preview_page(1, cx);
                viewer.optimize_compare_preset(3, window, cx);
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                assert!(dialog.is_running());
                assert!(!dialog.preview.as_ref().unwrap().content.is_waiting());

                ready(viewer, &copies[1], 3, cx);
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog._run = None;
                let preview = dialog.preview.as_ref().unwrap();
                assert_eq!(preview.pages[preview.at], 3);
                assert_eq!(preview.zoom, PreviewZoom::Actual);
                assert_eq!(
                    preview.content.wanted_key(),
                    Some(&(source.clone(), copies[1].clone(), 3))
                );
            });
            window.draw(cx).clear(cx);
        });
        for selector in selectors {
            assert!(cx.debug_bounds(selector).is_some(), "{selector} went blank");
        }
        // The notice stays with the old image during the next render, and
        // follows only the damaged side when the reader switches views.
        let notice = "optimize-preview-damage";
        assert!(cx.debug_bounds(notice).is_some());
        for side in [PreviewSide::Before, PreviewSide::After] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let (_, dialog) = viewer.optimize_dialog().unwrap();
                    let preview = dialog.preview.as_mut().unwrap();
                    preview.layout = PreviewLayout::BeforeAfter;
                    preview.side = side;
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
            assert_eq!(
                cx.debug_bounds(notice).is_some(),
                side == PreviewSide::After
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn optimize_preview_controls_and_images_stay_stable_across_every_frame_on_page_turn(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("optimize-every-frame", cx);
        let source = cx.read(|cx| view.read(cx).shared().unwrap().read(cx).destination());
        let copy = dir.join("candidate.pdf");
        std::fs::copy(&source, &copy).unwrap();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_open(window, cx);
                let generation = viewer.shared().unwrap().read(cx).generation;
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.inspection.set_ready(
                    source.clone(),
                    Some(Inspection {
                        file_bytes: 2_000_000,
                        page_count: 3,
                        ..Inspection::default()
                    }),
                );
                dialog.state = State::Ready(
                    test_candidate(copy.clone(), Choice::Preset(2), 3),
                    generation,
                );
                viewer.optimize_toggle_preview(true, cx);
                let img = image_of(image::RgbaImage::from_pixel(
                    4,
                    4,
                    image::Rgba([180, 180, 180, 255]),
                ));
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                dialog.preview.as_mut().unwrap().content.set_ready(
                    (source.clone(), copy.clone(), 1),
                    PreviewContent::Ready {
                        before: img.clone(),
                        after: img,
                        before_partial: false,
                        after_partial: false,
                        width: 4,
                        height: 4,
                    },
                );
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // 1. Stepping to page 2 keeps page 1's before/after images and toolbar painted while
        // the background render for page 2 is in flight (never blanking on frame 1).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.optimize_step_preview_page(1, cx);
                let (_, dialog) = viewer.optimize_dialog().unwrap();
                assert!(dialog.preview.as_ref().unwrap().content.is_waiting());
            });
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("optimize-preview-toolbar").is_some());
        assert!(cx.debug_bounds("optimize-preview-image-before").is_some());
        assert!(cx.debug_bounds("optimize-preview-image-after").is_some());

        // 2. Across every executor step of stepping back to page 1 (retiring pending page 2)
        // and stepping forward through completion, toolbar and stage stay present on every frame.
        let selectors = [
            "optimize-preview-toolbar",
            "optimize-preview-stage",
            "optimize-preview-image-before",
            "optimize-preview-image-after",
        ];
        let frames = crate::ui::kept::assert_stable_across_frames(cx, &selectors, |cx| {
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.optimize_step_preview_page(-1, cx);
                });
            });
        });
        assert!(
            frames[0].iter().all(|&seen| seen) && frames.last().unwrap().iter().all(|&seen| seen),
            "expected Optimize preview toolbar and images present on every frame: {frames:?}"
        );
        let stage_frames = crate::ui::kept::assert_stable_across_frames(
            cx,
            &["optimize-preview-toolbar", "optimize-preview-stage"],
            |cx| {
                cx.update(|_, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.optimize_step_preview_page(1, cx);
                    });
                });
            },
        );
        assert!(
            stage_frames[0].iter().all(|&seen| seen)
                && stage_frames.last().unwrap().iter().all(|&seen| seen),
            "expected Optimize preview toolbar and stage present on every frame: {stage_frames:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
#[gpui::test]
fn optimize_failure_uses_the_active_language(cx: &mut gpui::TestAppContext) {
    use crate::shell::catalog::{Strings, language};
    crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
        let strings = Strings::new(language("de"));
        cx.global_mut::<Settings>().active.strings = strings.clone();
        viewer.optimize_open(window, cx);
        let generation = viewer.shared().unwrap().read(cx).generation;
        viewer.optimize_ran(
            Err(Some(crate::engine::Error::new(
                "protocol",
                "OPTIMIZE_SENTINEL",
            ))),
            Choice::Preset(0),
            generation,
            cx,
        );
        let state = &viewer.optimize_dialog().unwrap().1.state;
        assert!(
            matches!(state,State::Notice("optimizePdf.notice.failedTitle",message,None) if message==strings.text("optimizePdf.notice.failed"))
        );

        #[cfg(unix)]
        let enospc = std::io::Error::from_raw_os_error(28);
        #[cfg(windows)]
        let enospc = std::io::Error::from_raw_os_error(112);
        viewer.optimize_ran(
            Err(Some(crate::engine::Error::new(
                "io",
                format!("write failed: {enospc}"),
            ))),
            Choice::Preset(0),
            generation,
            cx,
        );
        let full_state = &viewer.optimize_dialog().unwrap().1.state;
        assert!(
            matches!(full_state, State::Notice("optimizePdf.notice.failedTitle", message, None) if message == strings.text("errors.disk.full"))
        );
        viewer.optimize_ran(
            Err(Some(
                crate::engine::Error::new("temporary-disk-full", "scratch full").with_reason(
                    crate::engine::UserReason::TemporaryDiskFull(std::path::PathBuf::from("/tmp")),
                ),
            )),
            Choice::Preset(0),
            generation,
            cx,
        );
        let temp_state = &viewer.optimize_dialog().unwrap().1.state;
        assert!(
            matches!(temp_state, State::Notice("optimizePdf.notice.failedTitle", message, None) if message == strings.text("errors.disk.temporaryFull"))
        );
    });
}

#[cfg(test)]
#[gpui::test]
fn optimize_failure_distinguishes_app_disk_full_and_online_only(cx: &mut gpui::TestAppContext) {
    use crate::shell::catalog::{Strings, language};
    crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
        let strings = Strings::new(language("de"));
        cx.global_mut::<Settings>().active.strings = strings.clone();
        viewer.optimize_open(window, cx);
        let generation = viewer.shared().unwrap().read(cx).generation;

        #[cfg(unix)]
        let enospc = std::io::Error::from_raw_os_error(28);
        #[cfg(windows)]
        let enospc = std::io::Error::from_raw_os_error(112);
        viewer.optimize_ran(
            Err(Some(
                crate::engine::Error::new("app-disk-full", format!("store full: {enospc}"))
                    .with_reason(crate::engine::UserReason::AppDiskFull(
                        std::path::PathBuf::from("/app/data"),
                    )),
            )),
            Choice::Preset(0),
            generation,
            cx,
        );
        let app_state = &viewer.optimize_dialog().unwrap().1.state;
        assert!(
            matches!(app_state, State::Notice("optimizePdf.notice.failedTitle", message, None) if message == strings.text("errors.disk.appFull")),
            "app-disk-full must not be misreported as temporaryFull"
        );

        viewer.optimize_ran(
            Err(Some(crate::engine::Error::new("online-only", "remote.pdf"))),
            Choice::Preset(0),
            generation,
            cx,
        );
        let cloud_state = &viewer.optimize_dialog().unwrap().1.state;
        assert!(
            matches!(cloud_state, State::Notice("optimizePdf.notice.failedTitle", message, None) if message == strings.text("errors.file.onlineOnly")),
            "online-only must report errors.file.onlineOnly"
        );
    });
}
