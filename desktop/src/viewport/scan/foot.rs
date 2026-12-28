//! The single top toolbar of Scan Cleanup: Back, title, honest middle state, the
//! Original / Cleaned switch, the one primary action (replaced in place by Stop while
//! running), and a hairline progress bar along the lower edge.
//!
//! Only shows what the review owns (`Review::detecting`, `queued_run`, and `run`).
//! The primary button keeps its exact width and slot across idle, checking, and running
//! so nothing shifts when cleanup starts or ends.
use super::{super::Viewer, PreviewViewMode, text};
use crate::{
    jobs::eta,
    ocr::session::fill,
    scan::{
        findings,
        job::{Layout, PageRecord, Records},
        review::Ended,
        settings::{LayoutMode, PageLayout, PageOverride},
    },
    shell::{
        catalog::Strings,
        settings::Settings,
        status::{Message as _, Voice},
        theme::{KeyboardControl as _, Theme},
    },
    ui::{
        self, ControlStates as _, Popover, PopoverAlign, PopoverSide, ProgressBar,
        ProgressBarVariant, SegmentOption, SegmentedControl, TooltipExt as _, popover, tokens,
    },
};
use gpui::{
    AnyElement, App, BoxShadow, ClickEvent, Context, EntityId, FocusHandle, Focusable as _,
    FontWeight, Hsla, KeyDownEvent, Modifiers, MouseButton, Pixels, Role, SharedString, TextStyle,
    Window, canvas, div, prelude::*, px, relative, rgba, svg,
};
use serde_json::json;
use std::sync::Arc;

/// What the primary button cleans: every included page, or the included pages chosen in the rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Scope {
    pub(super) selected: bool,
    /// The included pages among them.
    pub(super) pages: usize,
}

impl Scope {
    pub(super) fn label(self, strings: &Strings) -> String {
        let key = if self.selected {
            "scanCleanup.cleanUpSelected"
        } else {
            "scanCleanup.cleanUpAll"
        };
        strings.count(key, self.pages)
    }
}

/// Identifies one displayed failure so an older Dismiss button cannot clear a later failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FailureToken {
    Refused { serial: u64, key: &'static str },
    Run { serial: u64, key: &'static str },
}

impl FailureToken {
    fn key(self) -> &'static str {
        match self {
            Self::Refused { key, .. } | Self::Run { key, .. } => key,
        }
    }

    fn message(self, strings: &Strings, detail: Option<&str>) -> String {
        let reason = strings.text(self.key()).to_owned();
        match detail {
            Some(detail) => format!("{reason} ({detail})"),
            None => reason,
        }
    }
}

/// Focus handles owned by one pane's scan toolbar so wide <-> compact transitions keep keyboard
/// focus on the equivalent control instead of dropping it.
#[derive(Clone)]
pub(super) struct ToolbarFocus {
    pub(super) error_trigger: FocusHandle,
    pub(super) inline_retry: FocusHandle,
    pub(super) inline_dismiss: FocusHandle,
    pub(super) view_trigger: FocusHandle,
    pub(super) view_segments: [FocusHandle; 2],
    pub(super) view_menu_items: [FocusHandle; 2],
}

impl ToolbarFocus {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            error_trigger: cx.focus_handle().tab_stop(true),
            inline_retry: cx.focus_handle().tab_stop(true),
            inline_dismiss: cx.focus_handle().tab_stop(true),
            view_trigger: cx.focus_handle().tab_stop(true),
            view_segments: [
                cx.focus_handle().tab_stop(true),
                cx.focus_handle().tab_stop(true),
            ],
            view_menu_items: [
                cx.focus_handle().tab_stop(true),
                cx.focus_handle().tab_stop(true),
            ],
        }
    }
}

/// What the top toolbar reports, read from the review.
enum TopBarState {
    Idle,
    Checking {
        done: u32,
        total: u32,
    },
    Ready {
        findings: usize,
    },
    CheckFailed,
    /// A cleanup was refused or failed: the exact failure instance shown to the user and any page detail.
    Failed(FailureToken, Option<String>),
    Running {
        serial: u64,
        filled: f32,
        step: &'static str,
        counts: Option<String>,
        left: Option<u64>,
        stopping: bool,
    },
}

fn exact_page_delta(
    own: &PageOverride,
    layout_mode: LayoutMode,
    record: Option<&PageRecord>,
) -> Option<u32> {
    match own.layout_override {
        PageLayout::Single | PageLayout::KeepLeft | PageLayout::KeepRight => Some(1),
        PageLayout::Spread => Some(2),
        PageLayout::Auto => match layout_mode {
            LayoutMode::ForceSingle => Some(1),
            LayoutMode::ForceTwoPage => Some(2),
            LayoutMode::Auto => match record?.layout {
                Layout::Spread => Some(2),
                Layout::Single | Layout::Offcut => Some(1),
            },
        },
    }
}

/// Single owner for the exact `(input_scans, output_pages)` calculation.
#[cfg(test)]
pub(super) fn exact_output_counts_for(
    total: u32,
    options: &crate::scan::settings::Options,
    records: Option<&crate::scan::job::Records>,
) -> Option<(u32, u32)> {
    if options.skip_blank_pages || total == 0 {
        return None;
    }
    let mut input_pages: u32 = 0;
    let mut output_pages: u32 = 0;
    for page in 1..=total {
        let own = options.page_ref(page);
        if own.excluded {
            continue;
        }
        let delta = exact_page_delta(own, options.layout_mode, records.and_then(|r| r.page(page)))?;
        input_pages += 1;
        output_pages += delta;
    }
    (input_pages > 0).then_some((input_pages, output_pages))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DocSummaryKey {
    document_id: Option<EntityId>,
    generation: u64,
    total_pages: u32,
    review_revision: u64,
    records_ptr: usize,
    size_warnings_ptr: usize,
    skip_blank_pages: bool,
    layout_mode: LayoutMode,
    match_page_size: bool,
    default_excluded: bool,
    default_layout: PageLayout,
    override_count: usize,
}

#[derive(Clone, Default)]
struct DocSummary {
    all_included_pages: usize,
    exact_counts: Option<(u32, u32)>,
    has_current_records: bool,
    check_failed: bool,
    flagged_pages: Arc<Vec<u32>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScopeSummary {
    scope: Scope,
    exact_counts: Option<(u32, u32)>,
    /// Frozen 1-based included pages when `scope.selected` is true (`None` for whole-book runs).
    selected_included_pages: Option<Arc<Vec<u32>>>,
}

/// Exact scope and document/selection identity displayed on the primary Clean up button.
#[derive(Clone)]
pub(super) struct DisplayedRunScope {
    edits: u64,
    document_id: Option<EntityId>,
    generation: u64,
    total_pages: u32,
    selected_revision: u64,
    scope: Scope,
    frozen_pages: Option<Arc<Vec<u32>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PreviewPlanKey {
    document_id: EntityId,
    generation: u64,
    review_revision: u64,
    records_ptr: usize,
}

impl PreviewPlanKey {
    fn new(document_id: EntityId, document: &crate::workspace::document::SharedDocument) -> Self {
        Self {
            document_id,
            generation: document.generation,
            review_revision: document.scan.state_revision(),
            records_ptr: document.scan.records_ptr(),
        }
    }
}

struct CachedPreviewPlan {
    key: PreviewPlanKey,
    records: Option<Arc<Records>>,
    engine_settings: SharedString,
    check_failed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ScopeKey {
    doc: DocSummaryKey,
    selected_revision: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TextStyleKey {
    language: usize,
    scale_bits: u32,
    scale_factor_bits: u32,
    display_font: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwitchFit {
    Hidden,
    Full,
    Compact,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LayoutFitKey {
    avail_w_bits: u32,
    preserve_original_quality: bool,
    has_error: bool,
    scope: Scope,
}

#[derive(Clone, Copy)]
struct ToolbarFit {
    compact_back: bool,
    switch_fit: SwitchFit,
    compact_action: bool,
    show_title: bool,
    show_middle: bool,
    show_compact_error: bool,
}

struct CachedTextWidths {
    key: TextStyleKey,
    back_label: SharedString,
    title_text: SharedString,
    orig_label: SharedString,
    cleaned_label: SharedString,
    stop_label: SharedString,
    back_full_w: f32,
    title_w: f32,
    switch_w: Option<f32>,
    stop_btn_w: f32,
    primary_scope: Scope,
    primary_label: SharedString,
    primary_btn_w: f32,
    last_fit: Option<(LayoutFitKey, ToolbarFit)>,
}

struct ToolbarMeasured {
    fit: ToolbarFit,
    back_label: SharedString,
    title_text: SharedString,
    orig_label: SharedString,
    cleaned_label: SharedString,
    primary_label: SharedString,
    stop_label: SharedString,
}

#[derive(Default)]
struct ShapeCounter {
    #[cfg(test)]
    count: usize,
}

impl ShapeCounter {
    fn record(&mut self) {
        #[cfg(test)]
        {
            self.count += 1;
        }
    }
}

/// Per-frame caches owned by `Workspace` so rendering the top toolbar, thumbnail rail, and
/// preview planner never re-walk all pages, recompute `detection_signature()`, serialize
/// `engine_settings()`, or re-shape localized labels on unchanged frames (or across resizes).
#[derive(Default)]
pub(super) struct ToolbarCache {
    preview_plan: Option<CachedPreviewPlan>,
    summary: Option<(DocSummaryKey, DocSummary)>,
    scope: Option<(ScopeKey, ScopeSummary)>,
    text: Option<CachedTextWidths>,
    shape_calls: ShapeCounter,
    #[cfg(test)]
    pub(super) doc_summary_walks: usize,
    #[cfg(test)]
    pub(super) scope_walks: usize,
    #[cfg(test)]
    pub(super) preview_plan_rebuilds: usize,
}

impl ToolbarCache {
    pub(super) fn clear(&mut self) {
        self.preview_plan = None;
        self.summary = None;
        self.scope = None;
        self.text = None;
    }

    #[cfg(test)]
    pub(super) fn shape_calls(&self) -> usize {
        self.shape_calls.count
    }

    pub(super) fn cached_engine_settings(
        &self,
        document_id: EntityId,
        generation: u64,
        review_revision: u64,
        records_ptr: usize,
    ) -> Option<SharedString> {
        let key = PreviewPlanKey {
            document_id,
            generation,
            review_revision,
            records_ptr,
        };
        self.preview_plan
            .as_ref()
            .filter(|cached| cached.key == key)
            .map(|cached| cached.engine_settings.clone())
    }
}

fn measure_text(
    window: &Window,
    text: &str,
    font_family: impl Into<SharedString>,
    font_size: Pixels,
    weight: FontWeight,
    shape_calls: &mut ShapeCounter,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    shape_calls.record();
    let style = TextStyle {
        font_family: font_family.into(),
        font_weight: weight,
        ..Default::default()
    };
    let run = style.to_run(text.len());
    f32::from(
        window
            .text_system()
            .shape_line(text.to_owned().into(), font_size, &[run], None)
            .width,
    )
}

impl Viewer {
    #[cfg(test)]
    pub(super) fn scan_scope(&self, cx: &App) -> Scope {
        let total = self.scan_page_count();
        let selected = self.scan_selected_pages();
        let selected = Some(selected).filter(|pages| (2..total as usize).contains(&pages.len()));
        let Some(shared) = self.shared() else {
            return Scope {
                selected: selected.is_some(),
                pages: match selected {
                    Some(pages) => pages.len(),
                    None => total as usize,
                },
            };
        };
        let options = &shared.read(cx).scan.options;
        let included = |page: &u32| !options.page_ref(*page).excluded;
        Scope {
            selected: selected.is_some(),
            pages: match selected {
                Some(pages) => pages.iter().filter(|page| included(page)).count(),
                None => (1..=total).filter(included).count(),
            },
        }
    }

    /// Input may arrive before the next render refreshes the plan.
    pub(super) fn scan_preview_records(&self, cx: &App) -> Option<Arc<Records>> {
        let shared = self.shared()?;
        let document = shared.read(cx);
        let key = PreviewPlanKey::new(shared.entity_id(), document);
        let records = if let Some(plan) = &self.scan.toolbar_cache.preview_plan
            && plan.key == key
        {
            plan.records.as_ref()
        } else {
            document.scan.current(key.generation)
        };
        let basis = self
            .scan
            .preview_ui
            .latest_raw_basis
            .as_ref()
            .filter(|b| b.generation == key.generation);
        records
            .filter(|r| basis.is_none_or(|b| r.basis.same_bytes(b)))
            .cloned()
    }

    /// Cached `(current_records, engine_settings_json, check_failed)` keyed by document
    /// generation, review revision, and stored records pointer so repeated frames never
    /// recompute `detection_signature()` or serialize `engine_settings()`.
    pub(super) fn scan_preview_plan(
        &mut self,
        cx: &App,
    ) -> (Option<Arc<Records>>, SharedString, bool) {
        let Some(shared) = self.shared() else {
            return (None, SharedString::default(), false);
        };
        let document = shared.read(cx);
        let key = PreviewPlanKey::new(shared.entity_id(), document);
        if let Some(cached) = &self.scan.toolbar_cache.preview_plan
            && cached.key == key
        {
            return (
                cached.records.clone(),
                cached.engine_settings.clone(),
                cached.check_failed,
            );
        }
        let records = document.scan.current(document.generation).cloned();
        let engine_settings =
            SharedString::from(document.scan.options.engine_settings().to_string());
        let check_failed = matches!(
            document.scan.ended(document.generation),
            Some(Ended::Failed(_))
        );
        #[cfg(test)]
        {
            self.scan.toolbar_cache.preview_plan_rebuilds += 1;
        }
        self.scan.toolbar_cache.preview_plan = Some(CachedPreviewPlan {
            key,
            records: records.clone(),
            engine_settings: engine_settings.clone(),
            check_failed,
        });
        (records, engine_settings, check_failed)
    }

    /// Reads cached `engine_settings` without mutating caches when `scan_refresh_preview` already
    /// populated the plan for the current frame.
    pub(super) fn scan_cached_engine_settings(&self, cx: &App) -> Option<SharedString> {
        let shared = self.shared()?;
        let document = shared.read(cx);
        self.scan.toolbar_cache.cached_engine_settings(
            shared.entity_id(),
            document.generation,
            document.scan.state_revision(),
            document.scan.records_ptr(),
        )
    }

    fn scan_doc_summary(&mut self, cx: &App) -> (DocSummaryKey, DocSummary) {
        let total = self.scan_page_count();
        let Some(shared) = self.shared().cloned() else {
            let key = DocSummaryKey {
                document_id: None,
                generation: 0,
                total_pages: total,
                review_revision: 0,
                records_ptr: 0,
                size_warnings_ptr: 0,
                skip_blank_pages: false,
                layout_mode: LayoutMode::Auto,
                match_page_size: false,
                default_excluded: false,
                default_layout: PageLayout::Auto,
                override_count: 0,
            };
            let summary = DocSummary {
                all_included_pages: total as usize,
                ..Default::default()
            };
            return (key, summary);
        };

        let key = {
            let document = shared.read(cx);
            let options = &document.scan.options;
            DocSummaryKey {
                document_id: Some(shared.entity_id()),
                generation: document.generation,
                total_pages: total,
                review_revision: document.scan.state_revision(),
                records_ptr: document.scan.records_ptr(),
                size_warnings_ptr: document.scan.size_warnings_ptr(document.generation),
                skip_blank_pages: options.skip_blank_pages,
                layout_mode: options.layout_mode,
                match_page_size: options.match_page_size,
                default_excluded: options.page_override_defaults.excluded,
                default_layout: options.page_override_defaults.layout_override,
                override_count: options.page_overrides.len(),
            }
        };
        if let Some((cached_key, cached)) = &self.scan.toolbar_cache.summary
            && *cached_key == key
        {
            return (key, cached.clone());
        }

        let (current, _, check_failed) = self.scan_preview_plan(cx);
        let document = shared.read(cx);
        let options = &document.scan.options;
        let has_current_records = current.is_some();
        let size_warnings = document.scan.size_warnings_ref(document.generation);
        let has_flag_sources =
            has_current_records || size_warnings.is_some_and(|w| !w.by_page.is_empty());
        let mut all_included_pages: usize = 0;
        let mut exact_possible = !options.skip_blank_pages && total > 0;
        let mut exact_output: u32 = 0;
        let mut flagged_pages = Vec::new();
        for page in 1..=total {
            let own = options.page_ref(page);
            let record = current.as_deref().and_then(|r| r.page(page));
            if !own.excluded {
                all_included_pages += 1;
                if exact_possible {
                    if let Some(delta) = exact_page_delta(own, options.layout_mode, record) {
                        exact_output += delta;
                    } else {
                        exact_possible = false;
                    }
                }
            }
            if has_flag_sources
                && !findings::for_page(
                    options,
                    page,
                    record,
                    size_warnings.and_then(|w| w.entry_for(page)),
                )
                .is_empty()
            {
                flagged_pages.push(page);
            }
        }
        let exact_counts = (exact_possible && all_included_pages > 0)
            .then_some((all_included_pages as u32, exact_output));
        let summary = DocSummary {
            all_included_pages,
            exact_counts,
            has_current_records,
            check_failed,
            flagged_pages: Arc::new(flagged_pages),
        };
        #[cfg(test)]
        {
            self.scan.toolbar_cache.doc_summary_walks += 1;
        }
        self.scan.toolbar_cache.summary = Some((key, summary.clone()));
        (key, summary)
    }

    /// Cached 1-based flagged page list shared across the top toolbar and thumbnail rail.
    pub(super) fn scan_flagged_pages(&mut self, cx: &App) -> Arc<Vec<u32>> {
        self.scan_doc_summary(cx).1.flagged_pages
    }

    fn scan_toolbar_summary(&mut self, cx: &App) -> (DocSummary, ScopeSummary, DisplayedRunScope) {
        let total = self.scan_page_count();
        let (doc_key, doc_summary) = self.scan_doc_summary(cx);

        // Single-page focus and whole-document selections reuse `doc_summary` in O(1),
        // avoiding any selection walk while paging through the document.
        let selected_len = self.scan.selected.len();
        let all_selected = selected_len == total as usize
            && self.scan.selected.first() == Some(&1)
            && self.scan.selected.last() == Some(&total);
        let scope_summary = if selected_len < 2 || all_selected {
            ScopeSummary {
                scope: Scope {
                    selected: false,
                    pages: doc_summary.all_included_pages,
                },
                exact_counts: doc_summary.exact_counts,
                selected_included_pages: None,
            }
        } else {
            let scope_key = ScopeKey {
                doc: doc_key,
                selected_revision: self.scan.selected.revision(),
            };
            if let Some((cached_key, cached)) = &self.scan.toolbar_cache.scope
                && *cached_key == scope_key
            {
                cached.clone()
            } else {
                let (current, _, _) = self.scan_preview_plan(cx);
                let mut valid_count: usize = 0;
                let mut included_pages = Vec::new();
                let mut exact_possible = false;
                let mut exact_output: u32 = 0;
                if let Some(shared) = self.shared() {
                    let options = &shared.read(cx).scan.options;
                    exact_possible = !options.skip_blank_pages;
                    for &page in self.scan.selected.iter() {
                        if (1..=total).contains(&page) {
                            valid_count += 1;
                            let own = options.page_ref(page);
                            if !own.excluded {
                                included_pages.push(page);
                                if exact_possible {
                                    if let Some(delta) = exact_page_delta(
                                        own,
                                        options.layout_mode,
                                        current.as_deref().and_then(|r| r.page(page)),
                                    ) {
                                        exact_output += delta;
                                    } else {
                                        exact_possible = false;
                                    }
                                }
                            }
                        }
                    }
                } else {
                    for &page in self.scan.selected.iter() {
                        if (1..=total).contains(&page) {
                            valid_count += 1;
                            included_pages.push(page);
                        }
                    }
                }
                let included_count = included_pages.len();
                let computed = if (2..total as usize).contains(&valid_count) {
                    ScopeSummary {
                        scope: Scope {
                            selected: true,
                            pages: included_count,
                        },
                        exact_counts: (exact_possible && included_count > 0)
                            .then_some((included_count as u32, exact_output)),
                        selected_included_pages: Some(Arc::new(included_pages)),
                    }
                } else {
                    ScopeSummary {
                        scope: Scope {
                            selected: false,
                            pages: doc_summary.all_included_pages,
                        },
                        exact_counts: doc_summary.exact_counts,
                        selected_included_pages: None,
                    }
                };
                #[cfg(test)]
                {
                    self.scan.toolbar_cache.scope_walks += 1;
                }
                self.scan.toolbar_cache.scope = Some((scope_key, computed.clone()));
                computed
            }
        };

        let displayed = DisplayedRunScope {
            edits: self.shared().map_or(0, |s| s.read(cx).scan_edit_generation()),
            document_id: doc_key.document_id,
            generation: doc_key.generation,
            total_pages: doc_key.total_pages,
            selected_revision: self.scan.selected.revision(),
            scope: scope_summary.scope,
            frozen_pages: scope_summary.selected_included_pages.clone(),
        };
        (doc_summary, scope_summary, displayed)
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_toolbar_layout(
        &mut self,
        avail_w: f32,
        scale: f32,
        preserve_original_quality: bool,
        has_error: bool,
        scope: Scope,
        strings: &Strings,
        display_font: &'static str,
        window: &Window,
    ) -> ToolbarMeasured {
        let style_key = TextStyleKey {
            language: strings.language,
            scale_bits: scale.to_bits(),
            scale_factor_bits: window.scale_factor().to_bits(),
            display_font,
        };
        let fit_key = LayoutFitKey {
            avail_w_bits: avail_w.to_bits(),
            preserve_original_quality,
            has_error,
            scope,
        };
        let ui_font = SharedString::from(ui::FONT);
        let body_sm = px(tokens::TEXT_SIZE_BODY_SM * scale);
        let title_sz = px(tokens::TEXT_SIZE_TITLE_LG * scale);
        let seg_pad = tokens::SPACE_3XL * scale * 2.0 + 8.0 * scale;

        let shape_primary = |label: &str, calls: &mut ShapeCounter| -> f32 {
            tokens::SPACE_6XL * scale * 2.0
                + tokens::ICON_SIZE_XS * scale
                + tokens::SPACE_SM * scale
                + measure_text(
                    window,
                    label,
                    ui_font.clone(),
                    body_sm,
                    FontWeight::MEDIUM,
                    calls,
                )
                + 8.0 * scale
        };
        let shape_switch = |orig: &str, cleaned: &str, calls: &mut ShapeCounter| -> f32 {
            measure_text(
                window,
                orig,
                ui_font.clone(),
                body_sm,
                FontWeight::SEMIBOLD,
                calls,
            ) + seg_pad
                + measure_text(
                    window,
                    cleaned,
                    ui_font.clone(),
                    body_sm,
                    FontWeight::SEMIBOLD,
                    calls,
                )
                + seg_pad
                + 4.0
        };

        let cache = &mut self.scan.toolbar_cache;
        let rebuild = cache
            .text
            .as_ref()
            .is_none_or(|cached| cached.key != style_key);
        if rebuild {
            let back_label = SharedString::from(strings.text("common.back").to_owned());
            let title_text =
                SharedString::from(strings.text("scanCleanup.workspaceTitle").to_owned());
            let orig_label =
                SharedString::from(strings.text("scanCleanup.preview.original").to_owned());
            let cleaned_label =
                SharedString::from(strings.text("scanCleanup.preview.cleaned").to_owned());
            let stop_label = SharedString::from(strings.text("scanCleanup.stop").to_owned());
            let primary_label = SharedString::from(scope.label(strings));
            let back_full_w = tokens::SPACE_3XL * scale * 2.0
                + tokens::CONTROL_ICON_SM * scale
                + tokens::SPACE_SM * scale
                + measure_text(
                    window,
                    &back_label,
                    ui_font.clone(),
                    body_sm,
                    FontWeight::MEDIUM,
                    &mut cache.shape_calls,
                )
                + 6.0 * scale;
            let title_w = measure_text(
                window,
                &title_text,
                display_font,
                title_sz,
                FontWeight::NORMAL,
                &mut cache.shape_calls,
            ) + 6.0 * scale;
            let switch_w = (!preserve_original_quality)
                .then(|| shape_switch(&orig_label, &cleaned_label, &mut cache.shape_calls));
            let primary_btn_w = shape_primary(&primary_label, &mut cache.shape_calls);
            let stop_btn_w = tokens::SPACE_6XL * scale * 2.0
                + measure_text(
                    window,
                    &stop_label,
                    ui_font.clone(),
                    body_sm,
                    FontWeight::MEDIUM,
                    &mut cache.shape_calls,
                )
                + 8.0 * scale;
            cache.text = Some(CachedTextWidths {
                key: style_key,
                back_label,
                title_text,
                orig_label,
                cleaned_label,
                stop_label,
                back_full_w,
                title_w,
                switch_w,
                stop_btn_w,
                primary_scope: scope,
                primary_label,
                primary_btn_w,
                last_fit: None,
            });
        }

        let cached = cache.text.as_mut().expect("cached text widths populated");
        if cached.primary_scope != scope {
            let primary_label = SharedString::from(scope.label(strings));
            cached.primary_btn_w = shape_primary(&primary_label, &mut cache.shape_calls);
            cached.primary_label = primary_label;
            cached.primary_scope = scope;
            cached.last_fit = None;
        }
        if !preserve_original_quality && cached.switch_w.is_none() {
            cached.switch_w = Some(shape_switch(
                &cached.orig_label,
                &cached.cleaned_label,
                &mut cache.shape_calls,
            ));
            cached.last_fit = None;
        }

        let fit = if let Some((cached_fit_key, fit)) = cached.last_fit
            && cached_fit_key == fit_key
        {
            fit
        } else {
            let switch_w = if preserve_original_quality {
                0.0
            } else {
                cached.switch_w.unwrap_or(0.0)
            };
            let action_w = cached.primary_btn_w.max(cached.stop_btn_w);
            let bar_px = tokens::SPACE_7XL * scale;
            let gap = tokens::SPACE_5XL * scale;
            let back_icon_w = tokens::CONTROL_HEIGHT_SM * scale;
            let error_slot_w = if has_error {
                gap + tokens::CONTROL_HEIGHT_SM * scale
            } else {
                0.0
            };
            let split_slot_w = (tokens::TOOLBAR_CONTROL_SIZE * scale).round() + gap;
            let right_full_w = if switch_w > 0.0 {
                switch_w + gap + action_w + split_slot_w
            } else {
                action_w + split_slot_w
            };
            let compact_switch_w = tokens::SPACE_LG * scale * 2.0
                + tokens::CONTROL_ICON_SM * scale
                + tokens::SPACE_XS * scale
                + tokens::ICON_SIZE_XS * scale
                + 2.0
                + 4.0 * scale;
            let right_compact_switch_w = if preserve_original_quality {
                action_w + split_slot_w
            } else {
                compact_switch_w + gap + action_w + split_slot_w
            };
            let full_switch = if preserve_original_quality {
                SwitchFit::Hidden
            } else {
                SwitchFit::Full
            };
            let compact_switch = if preserve_original_quality {
                SwitchFit::Hidden
            } else {
                SwitchFit::Compact
            };
            let middle_min_w = 120.0 * scale;
            let fits = |left_w: f32, middle_w: f32, right_w: f32| {
                bar_px * 2.0 + left_w + 2.0 * gap + middle_w + right_w <= avail_w
            };
            let fit = if fits(
                cached.back_full_w + gap + cached.title_w,
                middle_min_w,
                right_full_w,
            ) {
                ToolbarFit {
                    compact_back: false,
                    switch_fit: full_switch,
                    compact_action: false,
                    show_title: true,
                    show_middle: true,
                    show_compact_error: false,
                }
            } else if fits(
                cached.back_full_w + gap + cached.title_w + error_slot_w,
                0.0,
                right_full_w,
            ) {
                ToolbarFit {
                    compact_back: false,
                    switch_fit: full_switch,
                    compact_action: false,
                    show_title: true,
                    show_middle: false,
                    show_compact_error: has_error,
                }
            } else if fits(cached.back_full_w + error_slot_w, 0.0, right_full_w) {
                ToolbarFit {
                    compact_back: false,
                    switch_fit: full_switch,
                    compact_action: false,
                    show_title: false,
                    show_middle: false,
                    show_compact_error: has_error,
                }
            } else if fits(back_icon_w + error_slot_w, 0.0, right_full_w) {
                ToolbarFit {
                    compact_back: true,
                    switch_fit: full_switch,
                    compact_action: false,
                    show_title: false,
                    show_middle: false,
                    show_compact_error: has_error,
                }
            } else if fits(back_icon_w + error_slot_w, 0.0, right_compact_switch_w) {
                ToolbarFit {
                    compact_back: true,
                    switch_fit: compact_switch,
                    compact_action: false,
                    show_title: false,
                    show_middle: false,
                    show_compact_error: has_error,
                }
            } else {
                ToolbarFit {
                    compact_back: true,
                    switch_fit: compact_switch,
                    compact_action: true,
                    show_title: false,
                    show_middle: false,
                    show_compact_error: has_error,
                }
            };
            cached.last_fit = Some((fit_key, fit));
            fit
        };

        ToolbarMeasured {
            fit,
            back_label: cached.back_label.clone(),
            title_text: cached.title_text.clone(),
            orig_label: cached.orig_label.clone(),
            cleaned_label: cached.cleaned_label.clone(),
            primary_label: cached.primary_label.clone(),
            stop_label: cached.stop_label.clone(),
        }
    }

    fn scan_top_bar_state(&self, summary: &DocSummary, strings: &Strings, cx: &App) -> TopBarState {
        let Some(shared) = self.shared() else {
            return TopBarState::Idle;
        };
        let document = shared.read(cx);
        let scan = &document.scan;
        let pages = |(done, total): (u32, u32)| {
            fill(
                strings.text("scanCleanup.runCount"),
                &[
                    ("completed", strings.format_uint(done.into())),
                    ("total", strings.format_uint(total.into())),
                ],
            )
        };
        if let Some(run) = &scan.run {
            let (step, counts) = if run.stop.stopped() {
                ("scanCleanup.detectAll.canceling", None)
            } else if !run.converts() {
                let counts = if run.copying() {
                    strings.format_percent(run.done.into())
                } else {
                    pages((run.done, run.total))
                };
                ("scanCleanup.activity.detail.normalizing", Some(counts))
            } else if run.done < run.total {
                (
                    "scanCleanup.activity.detail.rendering",
                    Some(pages((run.done, run.total))),
                )
            } else {
                ("scanCleanup.activity.detail.assembling", None)
            };
            return TopBarState::Running {
                serial: run.serial,
                filled: scan.run_filled(),
                step,
                counts,
                left: Some(run)
                    .filter(|run| !run.stop.stopped())
                    .and_then(|run| run.estimate.left()),
                stopping: run.stop.stopped(),
            };
        }
        let checking = scan
            .detecting
            .as_ref()
            .filter(|detecting| !detecting.stop.stopped())
            .map(|detecting| (detecting.done, detecting.total));
        if let Some(run) = &scan.queued_run {
            return TopBarState::Running {
                serial: run.serial,
                filled: scan.run_filled(),
                step: "scanCleanup.start.step",
                counts: checking.map(pages),
                left: scan
                    .detecting
                    .as_ref()
                    .and_then(|detecting| detecting.estimate.left()),
                stopping: false,
            };
        }
        let failed = self
            .scan
            .refused
            .map(|key| {
                (
                    FailureToken::Refused {
                        serial: self.scan.refused_serial,
                        key,
                    },
                    None,
                )
            })
            .or_else(|| {
                scan.ran_failure().map(|(serial, key, detail)| {
                    (FailureToken::Run { serial, key }, detail.map(str::to_owned))
                })
            });
        if let Some((failure, detail)) = failed {
            TopBarState::Failed(failure, detail)
        } else if let Some((done, total)) = checking {
            TopBarState::Checking { done, total }
        } else if summary.check_failed || document.scan_verification_failed() {
            TopBarState::CheckFailed
        } else if summary.has_current_records {
            TopBarState::Ready {
                findings: summary.flagged_pages.len(),
            }
        } else {
            TopBarState::Idle
        }
    }

    /// Shows the pages worth a look in the page list, and one of them on the stage.
    pub(super) fn scan_filter_pages(&mut self, review: bool, cx: &mut Context<Self>) {
        if self.scan.rail.needs_review_only == review {
            return;
        }
        self.scan_consume_auto_switch();
        self.scan.rail.needs_review_only = review;
        self.scan.rail.followed_page = 0;
        self.record(json!({"event": "scan-rail-filter", "needsReviewOnly": review}));
        if review {
            self.scan_focus_findings(cx);
        }
        cx.notify();
    }

    fn scan_focus_findings(&mut self, cx: &mut Context<Self>) {
        let flagged = self.scan_flagged_pages(cx);
        let hidden = |page: &u32| flagged.binary_search(page).is_err();
        if hidden(&self.scan.page) {
            if let Some(&first) = flagged.first() {
                self.scan_select_page(first, Modifiers::none(), cx);
            }
        } else if self.scan.selected.iter().any(hidden) {
            self.scan_select_page(self.scan.page, Modifiers::none(), cx);
        }
    }

    #[cfg(test)]
    pub(super) fn scan_displayed_run_scope_for_test(&mut self, cx: &App) -> DisplayedRunScope {
        self.scan_toolbar_summary(cx).2
    }

    #[cfg(test)]
    pub(super) fn scan_displayed_failure_token_for_test(
        &mut self,
        cx: &App,
    ) -> Option<FailureToken> {
        let strings = cx.global::<Settings>().active.strings.clone();
        let (summary, _, _) = self.scan_toolbar_summary(cx);
        match self.scan_top_bar_state(&summary, &strings, cx) {
            TopBarState::Failed(token, _) => Some(token),
            _ => None,
        }
    }

    pub(super) fn scan_dismiss_failure(&mut self, target: FailureToken, cx: &mut Context<Self>) {
        match target {
            FailureToken::Refused { serial, key } => {
                if self.scan.refused_serial == serial && self.scan.refused == Some(key) {
                    self.scan_set_refused(None);
                    cx.notify();
                }
            }
            FailureToken::Run { serial, key } => {
                if let Some(shared) = self.shared().cloned() {
                    shared.update(cx, |document, cx| {
                        if document.scan.dismiss_failed_run(serial, key) {
                            cx.notify();
                        }
                    });
                }
                cx.notify();
            }
        }
    }

    /// Commits pending numeric fields, verifies that what the button promises (document,
    /// generation, total pages, selection revision, scope, and frozen page list) still matches,
    /// and admits cleanup at once with the just-committed options (or refreshes without starting
    /// if the set of pages changed).
    pub(super) fn scan_start_displayed_run(
        &mut self,
        displayed: &DisplayedRunScope,
        cx: &mut Context<Self>,
    ) -> bool {
        self.scan_consume_auto_switch();
        self.scan_commit_active_numbers(cx);
        if self.scan_run_in_progress(cx) || self.scan_loading(cx) {
            return false;
        }
        let current_doc_id = self.shared().map(gpui::Entity::entity_id);
        let current_generation = self.shared().map_or(0, |shared| shared.read(cx).generation);
        let current_total_pages = self.scan_page_count();
        let current_selected_revision = self.scan.selected.revision();
        if current_doc_id != displayed.document_id
            || current_generation != displayed.generation
            || self.shared().map_or(0, |s| s.read(cx).scan_edit_generation()) != displayed.edits
            || current_total_pages != displayed.total_pages
            || current_selected_revision != displayed.selected_revision
        {
            cx.notify();
            return false;
        }
        let (_, current_scope_summary, _) = self.scan_toolbar_summary(cx);
        if current_scope_summary.scope != displayed.scope
            || current_scope_summary.scope.pages == 0
            || current_scope_summary.selected_included_pages.as_deref()
                != displayed.frozen_pages.as_deref()
        {
            cx.notify();
            return false;
        }
        let frozen_pages = if displayed.scope.selected {
            let Some(pages) = displayed.frozen_pages.as_ref().filter(|p| !p.is_empty()) else {
                cx.notify();
                return false;
            };
            Some(pages.as_ref().clone())
        } else {
            None
        };
        self.scan_start_run(frozen_pages, cx);
        true
    }

    /// The pressed control is gone once the cleanup starts or ends, so the workspace takes the
    /// keyboard from it.
    fn scan_action_pressed(&self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(event, ClickEvent::Keyboard(_))
            && let Some(focus) = &self.scan.focus
        {
            window.focus(focus, cx);
        }
    }

    pub(super) fn scan_toolbar(
        &mut self,
        width: Pixels,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Keep the switch in the toolbar and the stage in the workspace in lockstep on the frame
        // the initial preview settles.
        self.scan_maybe_auto_switch_to_cleaned(cx);

        let settings = &cx.global::<Settings>().active;
        let (strings, scale, dark) = (settings.strings.clone(), settings.scale(), settings.dark);
        let palette = ui::contrast::palette(dark);
        let primary_fg: Hsla = rgba(palette.primary_fg).into();
        let s = |v: f32| px(v * scale);

        let preserve_original_quality = self
            .shared()
            .is_some_and(|shared| shared.read(cx).scan.options.preserve_original_quality);
        let (summary, scope_summary, displayed_scope) = self.scan_toolbar_summary(cx);
        let scope = scope_summary.scope;
        let state = self.scan_top_bar_state(&summary, &strings, cx);
        let loading = self.scan_loading(cx);
        let check_error = self.shared().map_or("scanCleanup.detectAll.failed", |doc| doc.read(cx).scan_check_error());
        let has_error = matches!(state, TopBarState::Failed(..) | TopBarState::CheckFailed);

        // Measure exact localized widths once per (language, scale, DPI, font, scope) so repeated
        // frames and window resizes never call `shape_line` again.
        let avail_w = {
            let w = f32::from(width);
            if w > 0.0 {
                w
            } else {
                let pane = f32::from(self.pane.width);
                if pane > 0.0 { pane } else { 1400.0 * scale }
            }
        };
        let display_font = ui::display_font(cx);
        let body_sm = s(tokens::TEXT_SIZE_BODY_SM);
        let title_sz = s(tokens::TEXT_SIZE_TITLE_LG);
        let ToolbarMeasured {
            fit:
                ToolbarFit {
                    compact_back,
                    switch_fit,
                    compact_action,
                    show_title,
                    show_middle,
                    show_compact_error,
                },
            back_label,
            title_text,
            orig_label,
            cleaned_label,
            primary_label,
            stop_label,
        } = self.scan_toolbar_layout(
            avail_w,
            scale,
            preserve_original_quality,
            has_error,
            scope,
            &strings,
            display_font,
            window,
        );

        let toolbar_focus = self
            .scan
            .toolbar_focus
            .get_or_insert_with(|| ToolbarFocus::new(cx))
            .clone();
        let effective_view_mode = if self.scan_showing_original_with(preserve_original_quality) {
            PreviewViewMode::Original
        } else {
            self.scan.preview_view_mode
        };
        let selected_view_ix = usize::from(effective_view_mode == PreviewViewMode::Cleaned);

        // Explicitly close disappearing popovers and move keyboard focus to the replacement
        // full control (or back to the Scan Cleanup workspace if the control disappeared).
        if !show_compact_error {
            let mut had_error_focus = toolbar_focus.error_trigger.is_focused(window);
            if let Some(pop) = self.scan.toolbar_error_popover.take() {
                had_error_focus |= pop.read(cx).focus_handle(cx).contains_focused(window, cx);
                if pop.read(cx).is_open() {
                    pop.update(cx, |pop, cx| pop.close(false, window, cx));
                }
            }
            if had_error_focus {
                if show_middle && matches!(state, TopBarState::CheckFailed) {
                    window.focus(&toolbar_focus.inline_retry, cx);
                } else if show_middle && matches!(state, TopBarState::Failed(..)) {
                    window.focus(&toolbar_focus.inline_dismiss, cx);
                } else if let Some(focus) = &self.scan.focus {
                    window.focus(focus, cx);
                }
            }
        } else if toolbar_focus.inline_retry.is_focused(window)
            || toolbar_focus.inline_dismiss.is_focused(window)
        {
            window.focus(&toolbar_focus.error_trigger, cx);
        }
        if !has_error
            && (toolbar_focus.inline_retry.is_focused(window)
                || toolbar_focus.inline_dismiss.is_focused(window))
            && let Some(focus) = &self.scan.focus
        {
            window.focus(focus, cx);
        }

        if switch_fit != SwitchFit::Compact {
            let mut had_view_focus = toolbar_focus.view_trigger.is_focused(window)
                || toolbar_focus
                    .view_menu_items
                    .iter()
                    .any(|handle| handle.is_focused(window));
            if let Some(pop) = self.scan.toolbar_view_popover.take() {
                had_view_focus |= pop.read(cx).focus_handle(cx).contains_focused(window, cx);
                if pop.read(cx).is_open() {
                    pop.update(cx, |pop, cx| pop.close(false, window, cx));
                }
            }
            if had_view_focus {
                if switch_fit == SwitchFit::Full {
                    window.focus(&toolbar_focus.view_segments[selected_view_ix], cx);
                } else if let Some(focus) = &self.scan.focus {
                    window.focus(focus, cx);
                }
            }
        } else if toolbar_focus.view_segments[0].is_focused(window)
            || toolbar_focus.view_segments[1].is_focused(window)
        {
            window.focus(&toolbar_focus.view_trigger, cx);
        }
        let field_border: Hsla = rgba(palette.field_border).into();

        // Left group: Back + title (when room allows).
        let back_btn = div()
            .id("scan-back")
            .debug_selector(|| "scan-back".into())
            .role(Role::Button)
            .aria_label(back_label.clone())
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(s(tokens::CONTROL_HEIGHT_SM))
            .when(compact_back, |el| {
                el.w(s(tokens::CONTROL_HEIGHT_SM))
                    .app_tooltip(back_label.clone(), "")
            })
            .when(!compact_back, |el| {
                el.px(s(tokens::SPACE_3XL)).gap(s(tokens::SPACE_SM))
            })
            .rounded(s(tokens::TOOLBAR_BUTTON_RADIUS))
            .border_1()
            .border_color(gpui::transparent_black())
            .text_size(body_sm)
            .line_height(relative(tokens::LINE_HEIGHT_TEXT))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text)
            .whitespace_nowrap()
            .map(ui::navigation_cursor)
            .keyboard_control(*theme)
            .control_states(theme.bar, false)
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                viewer.close_scan(window, cx);
            }))
            .child(
                svg()
                    .path("ph:caret-left")
                    .size(s(tokens::CONTROL_ICON_SM))
                    .flex_none()
                    .text_color(theme.muted),
            )
            .when(!compact_back, |el| el.child(back_label));

        // Compact error indicator + popover + assertive live region when the middle slot
        // collapses at narrow widths, so active errors and Retry/Dismiss never disappear.
        let (compact_error_trigger, compact_error_alert): (Option<AnyElement>, Option<AnyElement>) =
            if show_compact_error {
                let (alert_id, error_text, failure_token) = match &state {
                    TopBarState::Failed(token, detail) => (
                        "scan-run-failed",
                        token.message(&strings, detail.as_deref()),
                        Some(*token),
                    ),
                    TopBarState::CheckFailed => (
                        "scan-check-failed",
                        strings.text(check_error).to_owned(),
                        None,
                    ),
                    _ => unreachable!("show_compact_error implies active error state"),
                };
                let error_popover = self
                    .scan
                    .toolbar_error_popover
                    .get_or_insert_with(|| Popover::new(cx))
                    .clone();
                let is_open = error_popover.read(cx).is_open();
                let toggle_popover = error_popover.clone();
                let trigger = div()
                    .id("scan-error-trigger")
                    .debug_selector(|| "scan-error-trigger".into())
                    .role(Role::Button)
                    .aria_label(SharedString::from(error_text.clone()))
                    .aria_expanded(is_open)
                    .app_tooltip(error_text.clone(), "")
                    .track_focus(&toolbar_focus.error_trigger)
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(s(tokens::CONTROL_HEIGHT_SM))
                    .rounded(s(tokens::CONTROL_RADIUS))
                    .border_1()
                    .border_color(theme.error.opacity(0.45))
                    .bg(theme.error.opacity(0.10))
                    .map(ui::navigation_cursor)
                    .keyboard_control(*theme)
                    .control_states(theme.bar, is_open)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(move |_, window, cx| {
                        toggle_popover.update(cx, |pop, cx| pop.toggle(window, cx));
                    })
                    .child(
                        svg()
                            .path("ph:warning-circle")
                            .size(s(tokens::CONTROL_ICON_SM))
                            .flex_none()
                            .text_color(theme.error),
                    );

                let close_popover = error_popover.clone();
                let action_btn: AnyElement = if let Some(token) = failure_token {
                    let close_label = SharedString::from(strings.text("common.close").to_owned());
                    div()
                        .id("scan-dismiss-error")
                        .debug_selector(|| "scan-dismiss-error".into())
                        .role(Role::Button)
                        .aria_label(close_label.clone())
                        .flex()
                        .items_center()
                        .justify_center()
                        .h(s(tokens::CONTROL_HEIGHT_XS))
                        .px(s(tokens::SPACE_5XL))
                        .rounded(s(tokens::CONTROL_RADIUS))
                        .border_1()
                        .border_color(theme.strong_border)
                        .bg(theme.chrome)
                        .text_size(body_sm)
                        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.strong)
                        .whitespace_nowrap()
                        .map(ui::navigation_cursor)
                        .keyboard_control(*theme)
                        .control_states(theme.raised, false)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, event: &ClickEvent, window, cx| {
                            close_popover.update(cx, |pop, cx| pop.close(false, window, cx));
                            viewer.scan_action_pressed(event, window, cx);
                            viewer.scan_dismiss_failure(token, cx);
                        }))
                        .child(close_label)
                        .into_any_element()
                } else {
                    let retry_label = SharedString::from(strings.text("common.retry").to_owned());
                    div()
                        .id("scan-retry")
                        .debug_selector(|| "scan-retry".into())
                        .role(Role::Button)
                        .aria_label(retry_label.clone())
                        .flex()
                        .items_center()
                        .justify_center()
                        .h(s(tokens::CONTROL_HEIGHT_XS))
                        .px(s(tokens::SPACE_5XL))
                        .rounded(s(tokens::CONTROL_RADIUS))
                        .border_1()
                        .border_color(theme.primary)
                        .bg(theme.primary)
                        .text_size(body_sm)
                        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(primary_fg)
                        .whitespace_nowrap()
                        .map(ui::navigation_cursor)
                        .keyboard_control(*theme)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, event, window, cx| {
                            close_popover.update(cx, |pop, cx| pop.close(false, window, cx));
                            viewer.scan_action_pressed(event, window, cx);
                            viewer.scan_retry_detection(cx);
                        }))
                        .child(retry_label)
                        .into_any_element()
                };

                let popover_body = div()
                    .w(px(280.0 * scale))
                    .max_w(px(320.0 * scale))
                    .p(s(tokens::SPACE_6XL))
                    .flex()
                    .flex_col()
                    .gap(s(tokens::SPACE_5XL))
                    .child(
                        div()
                            .id("scan-error-popover-text")
                            .message(Voice::Quiet, SharedString::from(error_text.clone()))
                            .text_size(body_sm)
                            .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                            .text_color(theme.error)
                            .whitespace_normal()
                            .child(error_text.clone()),
                    )
                    .child(div().flex().justify_end().child(action_btn));

                let wrapped = popover(
                    &error_popover,
                    "scan-error-popover",
                    SharedString::from(error_text.clone()),
                    trigger,
                    popover_body,
                    cx,
                )
                .side(PopoverSide::Bottom)
                .align(PopoverAlign::Start)
                .into_any_element();

                // Assertive live region stays separate from interactive buttons (`status.rs`).
                let live_alert = div()
                    .id(alert_id)
                    .debug_selector(move || alert_id.to_owned())
                    .absolute()
                    .top_0()
                    .left_0()
                    .size(px(0.))
                    .overflow_hidden()
                    .message(Voice::Alert, SharedString::from(error_text))
                    .into_any_element();

                (Some(wrapped), Some(live_alert))
            } else {
                (None, None)
            };

        let left_group = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(s(tokens::SPACE_5XL))
            .child(back_btn)
            .when(show_title, |el| {
                el.child(
                    div()
                        .id("scan-title")
                        .debug_selector(|| "scan-title".into())
                        .flex_none()
                        .font_family(display_font)
                        .text_size(title_sz)
                        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme.text)
                        .whitespace_nowrap()
                        .child(title_text),
                )
            })
            .children(compact_error_trigger);

        // Middle status: honest progress, exact page count, findings link, or refusal/error.
        // Interactive middle actions carry `tab_index(1)` inside the toolbar's `tab_group()` so
        // Tab always visits Back -> Original | Cleaned -> primary button first.
        let quiet = |id: &'static str, voice: Voice, color: Hsla, words: String| {
            let full = words.clone();
            let words = SharedString::from(words);
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .message(voice, words.clone())
                .min_w_0()
                .text_color(color)
                .truncate()
                .app_tooltip(full, "")
                .child(words)
        };
        let middle_action = |id: &'static str, words: String| {
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .role(Role::Button)
                .aria_label(SharedString::from(words.clone()))
                .flex_none()
                .rounded(s(tokens::CONTROL_RADIUS))
                .text_color(theme.primary)
                .font_weight(FontWeight::MEDIUM)
                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                .whitespace_nowrap()
                .map(ui::navigation_cursor)
                .keyboard_control(*theme)
                .tab_index(1)
                .hover(|style| style.underline())
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .child(words)
        };

        let exact_count = (show_middle
            && matches!(state, TopBarState::Ready { .. } | TopBarState::Idle))
        .then_some(scope_summary.exact_counts)
        .flatten()
        .map(|(input, output)| {
            fill(
                strings.text("scanCleanup.estimateExact"),
                &[
                    ("input", strings.format_uint(input.into())),
                    ("output", strings.format_uint(output.into())),
                ],
            )
        });

        let middle_content: Option<AnyElement> = if !show_middle {
            None
        } else if loading && self.scan_choices_loading.is_shown() {
            Some(
                quiet(
                    "scan-start-loading",
                    Voice::Status,
                    theme.muted,
                    strings
                        .text("scanCleanup.runDisabled.loadingChoices")
                        .to_owned(),
                )
                .into_any_element(),
            )
        } else {
            match &state {
                TopBarState::Failed(token, detail) => {
                    let token = *token;
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .min_w_0()
                            .max_w_full()
                            .gap(s(tokens::SPACE_SM))
                            .child(quiet(
                                "scan-run-failed",
                                Voice::Alert,
                                theme.error,
                                token.message(&strings, detail.as_deref()),
                            ))
                            .child(
                                div()
                                    .flex_none()
                                    .tab_group()
                                    .tab_index(1)
                                    .tab_stop(false)
                                    .child(
                                        ui::IconButton::new(
                                            "scan-dismiss-error",
                                            "ph:x",
                                            text(cx, "common.close"),
                                        )
                                        .size(s(tokens::CONTROL_HEIGHT_XS))
                                        .icon_size(s(tokens::ICON_SIZE_XS))
                                        .focus_handle(toolbar_focus.inline_dismiss.clone())
                                        .on_click({
                                            let viewer = cx.entity();
                                            move |event, window, cx| {
                                                viewer.update(cx, |viewer, cx| {
                                                    viewer.scan_action_pressed(event, window, cx);
                                                    viewer.scan_dismiss_failure(token, cx);
                                                });
                                            }
                                        }),
                                    ),
                            )
                            .into_any_element(),
                    )
                }
                TopBarState::Running {
                    step, counts, left, ..
                } => {
                    let counts = counts
                        .clone()
                        .map(|counts| eta::with_time(counts, *left, &strings))
                        .or_else(|| left.map(|left| eta::phrase(left, &strings)));
                    let step_text = strings.text(step).to_owned();
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .min_w_0()
                            .max_w_full()
                            .gap(s(tokens::SPACE_SM))
                            .children(left.map(|_| crate::ui::motion::Countdown))
                            .child(quiet("scan-step", Voice::Status, theme.text, step_text))
                            .when_some(counts, |el, counts| {
                                el.child(div().flex_none().text_color(theme.dimmed).child("·"))
                                    .child(quiet("scan-counts", Voice::Quiet, theme.muted, counts))
                            })
                            .into_any_element(),
                    )
                }
                TopBarState::CheckFailed => Some(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .min_w_0()
                        .max_w_full()
                        .gap(s(tokens::SPACE_SM))
                        .child(quiet(
                            "scan-check-failed",
                            Voice::Alert,
                            theme.error,
                            strings.text(check_error).to_owned(),
                        ))
                        .child(
                            middle_action("scan-retry", strings.text("common.retry").to_owned())
                                .track_focus(&toolbar_focus.inline_retry)
                                .on_click(cx.listener(|viewer, event, window, cx| {
                                    viewer.scan_action_pressed(event, window, cx);
                                    viewer.scan_retry_detection(cx);
                                })),
                        )
                        .into_any_element(),
                ),
                _ if scope.pages == 0 => Some(
                    quiet(
                        "scan-start-empty",
                        Voice::Status,
                        theme.muted,
                        strings
                            .text("scanCleanup.runDisabled.noIncludedPages")
                            .to_owned(),
                    )
                    .into_any_element(),
                ),
                TopBarState::Checking { done, total } => {
                    let checking = fill(
                        strings.text("scanCleanup.start.checking"),
                        &[
                            ("done", strings.format_uint((*done).into())),
                            ("total", strings.format_uint((*total).into())),
                        ],
                    );
                    Some(
                        quiet("scan-checking", Voice::Quiet, theme.muted, checking)
                            .into_any_element(),
                    )
                }
                TopBarState::Ready { findings } => {
                    if exact_count.is_none() && *findings == 0 {
                        None
                    } else {
                        let has_count = exact_count.is_some();
                        Some(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .min_w_0()
                                .max_w_full()
                                .gap(s(tokens::SPACE_SM))
                                .when_some(exact_count, |el, count| {
                                    el.child(quiet("scan-status", Voice::Quiet, theme.muted, count))
                                })
                                .when(*findings > 0, |el| {
                                    el.when(has_count, |el| {
                                        el.child(
                                            div().flex_none().text_color(theme.dimmed).child("·"),
                                        )
                                    })
                                    .child(
                                        middle_action(
                                            "scan-findings",
                                            strings
                                                .count("scanCleanup.start.worthALook", *findings),
                                        )
                                        .on_click(
                                            cx.listener(|viewer, _: &ClickEvent, _, cx| {
                                                if viewer.scan.rail.needs_review_only {
                                                    viewer.scan_focus_findings(cx);
                                                } else {
                                                    viewer.scan_filter_pages(true, cx);
                                                }
                                            }),
                                        ),
                                    )
                                })
                                .into_any_element(),
                        )
                    }
                }
                TopBarState::Idle => exact_count.map(|count| {
                    quiet("scan-status", Voice::Quiet, theme.muted, count).into_any_element()
                }),
            }
        };

        let middle_slot = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .text_size(s(tokens::TEXT_SIZE_KICKER))
            .line_height(relative(tokens::LINE_HEIGHT_TEXT))
            .children(middle_content);

        // Right cluster: Original | Cleaned switch (full or compact popover) + stable-width
        // primary button / Stop slot. Never drops the Original / Cleaned switch due to width.
        let comparison_label =
            SharedString::from(strings.text("scanCleanup.preview.comparison").to_owned());
        let comparison_hint = strings
            .text("scanCleanup.preview.comparisonHint")
            .to_owned();
        let switch: Option<AnyElement> = match switch_fit {
            SwitchFit::Hidden => None,
            SwitchFit::Full => {
                let mode_entity = cx.entity();
                Some(
                    div()
                        .id("scan-preview-comparison")
                        .debug_selector(|| "scan-preview-comparison".into())
                        .flex_none()
                        .app_tooltip(comparison_hint, "")
                        .child(
                            SegmentedControl::new(
                                "scan-preview-view-mode",
                                comparison_label,
                                vec![
                                    SegmentOption::new(PreviewViewMode::Original, orig_label),
                                    SegmentOption::new(PreviewViewMode::Cleaned, cleaned_label),
                                ],
                                effective_view_mode,
                            )
                            .single_row()
                            .focus_handles(toolbar_focus.view_segments.to_vec())
                            .on_change(move |mode, _, cx| {
                                mode_entity.update(cx, |viewer, cx| {
                                    viewer.scan_set_preview_view_mode(mode, cx);
                                });
                            }),
                        )
                        .into_any_element(),
                )
            }
            SwitchFit::Compact => {
                let view_popover = self
                    .scan
                    .toolbar_view_popover
                    .get_or_insert_with(|| Popover::new(cx))
                    .clone();
                let is_open = view_popover.read(cx).is_open();
                let current_label = match effective_view_mode {
                    PreviewViewMode::Original => &orig_label,
                    PreviewViewMode::Cleaned => &cleaned_label,
                };
                let trigger_aria =
                    SharedString::from(format!("{comparison_label}: {current_label}"));
                let toggle_popover = view_popover.clone();
                let key_toggle_popover = view_popover.clone();
                let consume_viewer = cx.entity();
                let key_consume_viewer = cx.entity();
                let trigger = div()
                    .id("scan-preview-view-compact")
                    .debug_selector(|| "scan-preview-view-compact".into())
                    .role(Role::Button)
                    .aria_label(trigger_aria)
                    .aria_expanded(is_open)
                    .app_tooltip(format!("{current_label} · {comparison_hint}"), "")
                    .track_focus(&toolbar_focus.view_trigger)
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .h(s(tokens::CONTROL_HEIGHT_SM))
                    .px(s(tokens::SPACE_LG))
                    .gap(s(tokens::SPACE_XS))
                    .rounded(s(tokens::CONTROL_RADIUS))
                    .border_1()
                    .border_color(field_border)
                    .bg(theme.chrome)
                    .map(ui::navigation_cursor)
                    .keyboard_control(*theme)
                    .control_states(theme.bar, is_open)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(move |_, window, cx| {
                        let opening = !toggle_popover.read(cx).is_open();
                        if opening {
                            consume_viewer
                                .update(cx, |viewer, _| viewer.scan_consume_auto_switch());
                        }
                        toggle_popover.update(cx, |pop, cx| pop.toggle(window, cx));
                    })
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        let m = event.keystroke.modifiers;
                        if m.control || m.platform || m.alt {
                            return;
                        }
                        if matches!(event.keystroke.key.as_str(), "down" | "up")
                            && !key_toggle_popover.read(cx).is_open()
                        {
                            cx.stop_propagation();
                            window.prevent_default();
                            key_consume_viewer
                                .update(cx, |viewer, _| viewer.scan_consume_auto_switch());
                            key_toggle_popover.update(cx, |pop, cx| pop.open(window, cx));
                        }
                    })
                    .child(
                        svg()
                            .path("ph:eye")
                            .size(s(tokens::CONTROL_ICON_SM))
                            .flex_none()
                            .text_color(if effective_view_mode == PreviewViewMode::Cleaned {
                                theme.primary
                            } else {
                                theme.text
                            }),
                    )
                    .child(
                        svg()
                            .path("ph:caret-down")
                            .size(s(tokens::ICON_SIZE_XS))
                            .flex_none()
                            .text_color(theme.muted),
                    );

                let nav_handles = toolbar_focus.view_menu_items.clone();
                let mut menu_rows = div()
                    .id("scan-preview-view-menu")
                    .min_w(px(160.0 * scale))
                    .p(s(tokens::SPACE_XS))
                    .role(Role::RadioGroup)
                    .aria_label(comparison_label.clone())
                    .flex()
                    .flex_col()
                    .gap(px(2.0));
                if is_open {
                    let focus_pop = view_popover.clone();
                    let active_item = nav_handles[selected_view_ix].clone();
                    menu_rows = menu_rows.child(
                        canvas(
                            |_, _, _| {},
                            move |_, _, window, cx| {
                                if focus_pop.read(cx).is_open()
                                    && focus_pop.read(cx).focus_handle(cx).is_focused(window)
                                {
                                    let focus_pop = focus_pop.clone();
                                    let active_item = active_item.clone();
                                    window.defer(cx, move |window, cx| {
                                        if focus_pop.read(cx).is_open()
                                            && focus_pop
                                                .read(cx)
                                                .focus_handle(cx)
                                                .is_focused(window)
                                        {
                                            window.focus(&active_item, cx);
                                        }
                                    });
                                }
                            },
                        )
                        .absolute()
                        .size(px(0.)),
                    );
                }
                let focus_ring_color = theme.primary;
                for (ix, (mode, label)) in [
                    (PreviewViewMode::Original, orig_label),
                    (PreviewViewMode::Cleaned, cleaned_label),
                ]
                .into_iter()
                .enumerate()
                {
                    let is_selected = effective_view_mode == mode;
                    let item_focus = nav_handles[ix].clone().tab_stop(is_selected);
                    let row_nav = nav_handles.clone();
                    let close_pop = view_popover.clone();
                    let key_close_pop = view_popover.clone();
                    let mode_entity = cx.entity();
                    let key_mode_entity = cx.entity();
                    let row = div()
                        .id(("scan-preview-view-mode", ix))
                        .debug_selector(move || format!("scan-preview-view-mode-{ix}"))
                        .role(Role::MenuItemRadio)
                        .aria_label(label.clone())
                        .aria_selected(is_selected)
                        .aria_toggled(if is_selected {
                            gpui::Toggled::True
                        } else {
                            gpui::Toggled::False
                        })
                        .track_focus(&item_focus)
                        .focus_visible(move |style| {
                            style.shadow(vec![
                                BoxShadow::new(px(0.), px(0.), focus_ring_color)
                                    .spread_radius(px(2.))
                                    .inset(),
                            ])
                        })
                        .flex()
                        .items_center()
                        .gap(s(tokens::SPACE_SM))
                        .h(s(tokens::CONTROL_HEIGHT_SM))
                        .px(s(tokens::SPACE_LG))
                        .rounded(s(tokens::CONTROL_RADIUS))
                        .text_size(body_sm)
                        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                        .font_weight(if is_selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_selected {
                            theme.primary
                        } else {
                            theme.text
                        })
                        .whitespace_nowrap()
                        .map(ui::navigation_cursor)
                        .control_states(theme.row, is_selected)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(move |_, window, cx| {
                            close_pop.update(cx, |pop, cx| pop.close(true, window, cx));
                            mode_entity.update(cx, |viewer, cx| {
                                viewer.scan_set_preview_view_mode(mode, cx);
                            });
                        })
                        .on_key_down(move |event: &KeyDownEvent, window, cx| {
                            let m = event.keystroke.modifiers;
                            if m.control || m.platform || m.alt {
                                return;
                            }
                            match event.keystroke.key.as_str() {
                                "down" | "right" | "up" | "left" => {
                                    cx.stop_propagation();
                                    window.focus(&row_nav[(ix + 1) % 2], cx);
                                }
                                "home" => {
                                    cx.stop_propagation();
                                    window.focus(&row_nav[0], cx);
                                }
                                "end" => {
                                    cx.stop_propagation();
                                    window.focus(&row_nav[1], cx);
                                }
                                "enter" | "space" => {
                                    cx.stop_propagation();
                                    window.prevent_default();
                                    key_close_pop.update(cx, |pop, cx| pop.close(true, window, cx));
                                    key_mode_entity.update(cx, |viewer, cx| {
                                        viewer.scan_set_preview_view_mode(mode, cx);
                                    });
                                }
                                _ => {}
                            }
                        })
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .w(s(tokens::CONTROL_ICON_SM))
                                .when(is_selected, |el| {
                                    el.child(
                                        svg()
                                            .path("ph:check")
                                            .size(s(tokens::ICON_SIZE_XS))
                                            .text_color(theme.primary),
                                    )
                                }),
                        )
                        .child(label);
                    menu_rows = menu_rows.child(row);
                }

                let surface_nav = nav_handles;
                Some(
                    div()
                        .id("scan-preview-comparison")
                        .debug_selector(|| "scan-preview-comparison".into())
                        .flex_none()
                        .child(
                            popover(
                                &view_popover,
                                "scan-preview-view-popover",
                                comparison_label,
                                trigger,
                                menu_rows,
                                cx,
                            )
                            .side(PopoverSide::Bottom)
                            .align(PopoverAlign::End)
                            .role(Role::Menu)
                            .on_key_down(move |event, window, cx| {
                                let m = event.keystroke.modifiers;
                                if m.control || m.platform || m.alt {
                                    return;
                                }
                                let target = match event.keystroke.key.as_str() {
                                    "down" | "right" | "up" | "left" => {
                                        Some((selected_view_ix + 1) % 2)
                                    }
                                    "home" => Some(0),
                                    "end" => Some(1),
                                    _ => None,
                                };
                                if let Some(target_ix) = target {
                                    cx.stop_propagation();
                                    window.focus(&surface_nav[target_ix], cx);
                                }
                            }),
                        )
                        .into_any_element(),
                )
            }
        };

        let compact_primary_label = SharedString::from(strings.format_uint(scope.pages as u64));
        let action_px = if compact_action {
            s(tokens::SPACE_3XL)
        } else {
            s(tokens::SPACE_6XL)
        };
        let action_gap = if compact_action {
            s(tokens::SPACE_XS)
        } else {
            s(tokens::SPACE_SM)
        };
        let action_sizer = |icon: Option<&'static str>, label: Option<SharedString>| {
            div()
                .col_start(1)
                .row_start(1)
                .flex()
                .items_center()
                .justify_center()
                .min_w(s(tokens::CONTROL_HEIGHT_SM))
                .h(s(tokens::CONTROL_HEIGHT_SM))
                .px(action_px)
                .gap(action_gap)
                .border_1()
                .border_color(gpui::transparent_black())
                .text_size(body_sm)
                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .invisible()
                .when_some(icon, |el, icon| {
                    el.child(svg().path(icon).size(s(tokens::ICON_SIZE_XS)).flex_none())
                })
                .when_some(label, |el, label| el.child(label))
        };

        let action_button: AnyElement = if let TopBarState::Running {
            serial, stopping, ..
        } = state
        {
            let cancel = strings.text("scanCleanup.cancel").to_owned();
            div()
                .col_start(1)
                .row_start(1)
                .id("scan-stoprun")
                .debug_selector(|| "scan-stoprun".into())
                .role(Role::Button)
                .aria_label(SharedString::from(cancel.clone()))
                .when(compact_action, |el| el.app_tooltip(cancel.clone(), ""))
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .min_w(s(tokens::CONTROL_HEIGHT_SM))
                .h(s(tokens::CONTROL_HEIGHT_SM))
                .px(action_px)
                .rounded(s(tokens::CONTROL_RADIUS))
                .border_1()
                .border_color(theme.strong_border)
                .bg(theme.chrome)
                .text_size(body_sm)
                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.strong)
                .whitespace_nowrap()
                .when(!stopping, |el| {
                    el.keyboard_control(*theme)
                        .control_states(theme.raised, false)
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, event: &ClickEvent, window, cx| {
                            // A fast double-click on the primary button can land its second click
                            // on Stop in the same slot; require a fresh click (or keyboard press).
                            if event.click_count() > 1 {
                                return;
                            }
                            viewer.scan_action_pressed(event, window, cx);
                            viewer.scan_stop_run(serial, cx);
                        }))
                })
                .when(stopping, |el| {
                    el.opacity(tokens::OPACITY_DISABLED)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .when(compact_action, |el| {
                    el.child(
                        svg()
                            .path("ph:stop")
                            .size(s(tokens::ICON_SIZE_XS))
                            .flex_none()
                            .text_color(theme.strong),
                    )
                })
                .when(!compact_action, |el| el.child(stop_label.clone()))
                .into_any_element()
        } else {
            let ready = scope.pages > 0
                && !loading
                && (summary.has_current_records || self.shared().is_some_and(|d| d.read(cx).scan_base_ready()))
                && !self
                    .shared()
                    .is_some_and(|d| d.read(cx).scan_verification_failed());
            let hover = theme.primary.opacity(0.90);
            let copy_hint = strings.text("scanCleanup.start.copy").to_owned();
            let displayed = displayed_scope;
            div()
                .col_start(1)
                .row_start(1)
                .id("scan-run-button")
                .debug_selector(|| "scan-cleanup".into())
                .role(Role::Button)
                .aria_label(primary_label.clone())
                .when(compact_action, |el| {
                    el.app_tooltip_with(
                        primary_label.clone(),
                        "",
                        copy_hint.clone(),
                        ui::TOOLTIP_DELAY,
                    )
                })
                .when(!compact_action, |el| el.app_tooltip(copy_hint, ""))
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .min_w(s(tokens::CONTROL_HEIGHT_SM))
                .h(s(tokens::CONTROL_HEIGHT_SM))
                .px(action_px)
                .gap(action_gap)
                .rounded(s(tokens::CONTROL_RADIUS))
                .border_1()
                .border_color(theme.primary)
                .bg(theme.primary)
                .text_color(primary_fg)
                .text_size(body_sm)
                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .when(ready, |el| {
                    el.keyboard_control(*theme)
                        .hover(move |style| style.bg(hover))
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |viewer, event, window, cx| {
                            if viewer.scan_start_displayed_run(&displayed, cx) {
                                viewer.scan_action_pressed(event, window, cx);
                            }
                        }))
                })
                .when(!ready, |el| {
                    el.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .child(
                    svg()
                        .path("ph:play")
                        .size(s(tokens::ICON_SIZE_XS))
                        .flex_none()
                        .text_color(primary_fg),
                )
                .child(if compact_action {
                    compact_primary_label.clone()
                } else {
                    primary_label.clone()
                })
                .into_any_element()
        };

        let action_slot = div()
            .grid()
            .grid_cols(1)
            .flex_none()
            .child(if compact_action {
                action_sizer(Some("ph:play"), Some(compact_primary_label))
            } else {
                action_sizer(Some("ph:play"), Some(primary_label))
            })
            .child(if compact_action {
                action_sizer(Some("ph:stop"), None)
            } else {
                action_sizer(None, Some(stop_label))
            })
            .child(action_button);

        let right_group = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(s(tokens::SPACE_5XL))
            .children(switch)
            .child(action_slot)
            .child(self.split_view_control("scan-split-view", window, cx));

        let edge_progress: Option<AnyElement> = match state {
            TopBarState::Running { filled, .. } => Some(
                div()
                    .id("scan-progress-edge")
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .child(
                        ProgressBar::new("scan-progress", text(cx, "scanCleanup.activity.title"))
                            .value(Some(filled))
                            .variant(ProgressBarVariant::Edge),
                    )
                    .into_any_element(),
            ),
            TopBarState::Checking { done, total } => {
                let ratio = if total == 0 {
                    0.0
                } else {
                    (done as f32 / total as f32).clamp(0.0, 1.0)
                };
                Some(
                    div()
                        .id("scan-check-progress-edge")
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .child(
                            ProgressBar::new(
                                "scan-check-progress",
                                strings.text("scanCleanup.activity.step.detect").to_owned(),
                            )
                            .value(Some(ratio))
                            .variant(ProgressBarVariant::Edge),
                        )
                        .into_any_element(),
                )
            }
            _ => None,
        };

        div()
            .id("scan-toolbar")
            .debug_selector(|| "scan-toolbar".to_owned())
            .role(Role::Toolbar)
            .aria_label(SharedString::from(
                strings.text("scanCleanup.workspaceTitle").to_owned(),
            ))
            .tab_group()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(s(tokens::SPACE_5XL))
            .h(px((crate::viewport::TOOLBAR * scale).round()))
            .px(s(tokens::SPACE_7XL))
            .bg(theme.chrome)
            .border_b_1()
            .border_color(theme.border)
            .child(left_group)
            .children(compact_error_alert)
            .child(middle_slot)
            .child(right_group)
            .children(edge_progress)
            .into_any_element()
    }
}
