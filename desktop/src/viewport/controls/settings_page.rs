//! Unified Start & Settings page shell (C8, W10, W25, inventory "Settings" & "Empty / welcome"),
//! matching Stable's `PdfEmptyState.vue`, `SettingsPage.vue`, `SettingsContent.vue`, and
//! `SettingsFormField.vue`: one left navigation rail shared by Recent Files, Combine Files and
//! Settings, flat hairline-divided sections with serif display headings, two-column label/control
//! rows, and Stable's shared `ui::` controls (`SearchField`, `SegmentedControl`, `Select`,
//! `Switch`, `text_field`) persisting through the single `Settings` writer.
#[path = "settings_assistant.rs"]
mod settings_assistant;
#[path = "settings_providers.rs"]
mod settings_providers;

use super::{super::editor::SWATCHES, Viewer};
use crate::shell::status::{Message as _, Voice};
use crate::ui::ControlStates as _;
use crate::ui::markdown::TextViewState;
use crate::{
    application::update,
    crash_report::Consent,
    field::{self, Field},
    shell::{
        catalog::LANGUAGES,
        commands::shortcut_reference,
        settings::{PerformanceMode, PreferenceEdit, Settings, TabMemoryPolicy, ViewMode, ZOOMS},
        theme::{KeyboardControl, Theme},
    },
    ui::{
        self, Heading as _, SegmentOption, SelectIcon, SelectOption, SwitchSize, TooltipExt as _,
        tokens,
    },
    workspace::session,
};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, Hsla,
    KeyDownEvent, Role, ScrollHandle, SharedString, Subscription, WeakEntity, Window, div,
    prelude::*, px, relative, rgba, svg,
};
use gpui_component::scroll::ScrollableElement as _;
use icu_normalizer::DecomposingNormalizerBorrowed;
use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
};
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

const UI_SCALE_KEYS: [&str; 5] = [
    "settings.uiScaleAuto",
    "settings.uiScaleCompact",
    "settings.uiScaleDefault",
    "settings.uiScaleComfortable",
    "settings.uiScaleLarge",
];

/// Stable's `.empty-state { padding: 2rem 1rem }` (`main.css`).
const START_PANE_PADDING: (f32, f32) = (32.0, 16.0);

/// Stable's `clamp(--app-space-9xl, 2vw, --app-space-16xl)` shell side padding.
fn start_shell_padding(viewport_width: f32, scale: f32) -> f32 {
    (viewport_width * 0.02).clamp(tokens::SPACE_9XL * scale, tokens::SPACE_16XL * scale)
}

/// Minimum width of the Start/Settings side rail (`PdfEmptyState.vue:484`: `15rem`).
const START_RAIL_WIDTH: f32 = 240.0;
/// Maximum width the side rail may grow to fit long localized labels (e.g. German).
const START_RAIL_MAX_WIDTH: f32 = 360.0;
/// Stable's `--app-content-width-2xl: 80rem` (`PdfEmptyState.vue:482`).
const START_SHELL_MAX_WIDTH: f32 = 1280.0;
/// Stable's `--app-start-rail-item-height: 2.4rem` (`PdfEmptyState.vue:489`).
const START_RAIL_ITEM_HEIGHT: f32 = 38.4;
/// Stable's `@container (max-width: 880px)` rail-collapse threshold (`PdfEmptyState.vue:725`).
const START_RAIL_COLLAPSE_WIDTH: f32 = 880.0;
/// Stable's `@container (max-width: 34rem)` single-column settings-row threshold
/// (`settings-panel-shared.css:98`).
const SETTINGS_TWO_COL_MIN_WIDTH: f32 = 544.0;
/// Minimum main-column width preserved when the Settings pane is already single-column
/// beside a side rail (e.g. `1024 px @ 1.25x` or `1280 px @ 1.5x`).
const SETTINGS_SINGLE_COL_MIN_WIDTH: f32 = 360.0;

// The destinations of Stable's `about.vue`.
const PRIVACY_URL: &str = "https://evb-viewer.com/privacy";

fn is_nightly_version(version: &str) -> bool {
    evb_updater::ReleaseTag::parse_version(version)
        .is_some_and(|tag| tag.channel() == evb_updater::Channel::Nightly)
        || version.contains("-nightly")
}

fn is_nightly_build() -> bool {
    evb_updater::ReleaseTag::this_build()
        .is_some_and(|tag| tag.channel() == evb_updater::Channel::Nightly)
        || is_nightly_version(evb_updater::APP_VERSION)
}

/// Where `scripts/package.mjs` puts the generated notices beside this executable.
fn packaged_notices(executable: &Path) -> Option<PathBuf> {
    let directory = executable.parent()?;
    let resources = if cfg!(target_os = "macos") {
        directory.parent()?.join("Resources")
    } else {
        directory.join("resources")
    };
    Some(resources.join("THIRD-PARTY-NOTICES.txt"))
}

const LICENSE: &str = "about.licenseLinkLabel";
const NOTICES: &str = "about.thirdPartyNoticesLinkLabel";
const PRIVACY: &str = "about.privacyPolicyLinkLabel";

fn notices_markdown() -> String {
    let Some(source) = std::env::current_exe()
        .ok()
        .and_then(|exe| packaged_notices(&exe))
        .and_then(|path| std::fs::read_to_string(path).ok())
    else {
        return include_str!("../../../../THIRD_PARTY_NOTICES.md").to_owned();
    };
    // The generated file concatenates arbitrary plain text licenses. Preserve
    // line breaks and keep punctuation literal, including HTML and image links.
    let mut out = String::with_capacity(source.len());
    for line in source.lines() {
        let heading = line
            .strip_prefix("=== ")
            .and_then(|s| s.strip_suffix(" ==="));
        if heading.is_some() {
            out.push_str("\n## ");
        }
        let raw = heading.unwrap_or(line);
        let body = raw.trim_start();
        // Literal indentation would turn the paragraph into a code block.
        for space in raw[..raw.len() - body.len()].chars() {
            out.push_str(if space == '\t' { "&#9;" } else { "&#32;" });
        }
        for ch in body.chars() {
            if ch.is_ascii_punctuation() {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push_str(if body.is_empty() || heading.is_some() {
            "\n"
        } else {
            "  \n"
        });
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartRailSection {
    Recent,
    Combine,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct StartLayout {
    /// True when the rail sits on the left; false when it collapses into a top row.
    pub side_rail: bool,
    /// True when Settings form rows split into 34% label + control columns.
    pub two_column_rows: bool,
    /// Available logical width inside `start-main` after shell padding and side rail.
    pub main_width: f32,
    /// Logical width of the side rail when `side_rail` is true.
    pub rail_width: f32,
}

/// The shortest pane, beside the side rail, in which the settings list keeps about three rows
/// below the search box.
const SETTINGS_LIST_MIN_PANE_HEIGHT: f32 = 320.0;

/// The shortest pane, under the row of the rail, in which the table of recent files keeps about five
/// rows below its headings.
const RECENT_TABLE_MIN_PANE_HEIGHT: f32 = 520.0;

/// Responsive layout breakpoints matching `PdfEmptyState.vue`
/// (`@container (max-width: 880px)` in CSS px, inclusive and independent of UI scale)
/// and `settings-panel-shared.css` (`34rem` = `544px`).
pub(super) fn start_layout(viewport_width: f32, scale: f32) -> StartLayout {
    start_layout_with_rail(viewport_width, scale, START_RAIL_WIDTH * scale)
}

pub(super) fn start_layout_with_rail(
    viewport_width: f32,
    scale: f32,
    desired_rail: f32,
) -> StartLayout {
    let pane_padding = 2.0 * START_PANE_PADDING.1 * scale;
    let side_rail = viewport_width - pane_padding > START_RAIL_COLLAPSE_WIDTH;
    let padding = pane_padding + 2.0 * start_shell_padding(viewport_width, scale);
    let shell_width = viewport_width.min(START_SHELL_MAX_WIDTH * scale);
    let min_rail = START_RAIL_WIDTH * scale;
    let max_rail = START_RAIL_MAX_WIDTH * scale;
    let rail_width = if side_rail {
        // Grow for long localized labels while keeping two-column Settings rows whenever
        // the base rail would fit them. Once the pane is already single-column at `min_rail`
        // (for instance `1024 px @ 1.25x` or `1280 px @ 1.5x`), allow rail growth while
        // preserving a comfortable single-column main area.
        let room_for_two_col =
            shell_width - padding - (tokens::SPACE_16XL + SETTINGS_TWO_COL_MIN_WIDTH) * scale;
        let room = if room_for_two_col >= min_rail {
            room_for_two_col
        } else {
            (shell_width - padding - (tokens::SPACE_16XL + SETTINGS_SINGLE_COL_MIN_WIDTH) * scale)
                .max(min_rail)
        };
        let cap = max_rail.min(room);
        desired_rail.clamp(min_rail, cap)
    } else {
        min_rail
    };
    let rail_overhead = if side_rail {
        padding + rail_width + tokens::SPACE_16XL * scale
    } else {
        padding
    };
    let main_width = (shell_width - rail_overhead).max(0.0);
    StartLayout {
        side_rail,
        two_column_rows: main_width >= SETTINGS_TWO_COL_MIN_WIDTH * scale,
        main_width,
        rail_width,
    }
}

/// Stable's `--app-start-bg` surface colour in light and dark modes.
pub(super) fn start_bg(dark: bool) -> Hsla {
    let palette = crate::ui::contrast::palette(dark);
    rgba(palette.start_bg).into()
}

fn can_edit_settings(cx: &App) -> bool {
    cx.global::<Settings>().error.is_none() && update::accepting(cx)
}

fn scale_index(scale_id: &str) -> usize {
    match scale_id {
        "auto" => 0,
        "compact" => 1,
        "default" => 2,
        "comfortable" => 3,
        _ => 4,
    }
}

fn language_options() -> Vec<SelectOption<usize>> {
    LANGUAGES
        .iter()
        .enumerate()
        .map(|(idx, (code, name))| SelectOption::new(idx, *name).icon(SelectIcon::LocaleFlag(code)))
        .collect()
}

fn zoom_options(cx: &App) -> Vec<SelectOption<usize>> {
    ZOOMS
        .iter()
        .enumerate()
        .map(|(idx, preset)| {
            let label = match *preset {
                "fit-width" => text(cx, "zoom.fitWidth"),
                "fit-height" => text(cx, "zoom.fitHeight"),
                other => cx
                    .global::<Settings>()
                    .active
                    .strings
                    .format_percent(other.parse().unwrap_or_default()),
            };
            SelectOption::new(idx, label)
        })
        .collect()
}

fn view_mode_options(cx: &App) -> Vec<SelectOption<ViewMode>> {
    ViewMode::ALL
        .into_iter()
        .map(|mode| {
            let label = match mode {
                ViewMode::Single => text(cx, "zoom.singlePage"),
                ViewMode::Facing => text(cx, "zoom.facingPages"),
                ViewMode::FacingFirstSingle => text(cx, "zoom.facingWithFirstSingle"),
            };
            SelectOption::new(mode, label)
        })
        .collect()
}

fn scroll_mode_options(cx: &App) -> Vec<SelectOption<bool>> {
    vec![
        SelectOption::new(true, text(cx, "settings.scrollContinuous")),
        SelectOption::new(false, text(cx, "settings.scrollPageByPage")),
    ]
}

fn tab_memory_options(cx: &App) -> Vec<SelectOption<TabMemoryPolicy>> {
    TabMemoryPolicy::ALL
        .into_iter()
        .map(|policy| {
            let label = match policy {
                TabMemoryPolicy::Conservative => text(cx, "settings.tabMemoryConservative"),
                TabMemoryPolicy::Aggressive => text(cx, "settings.tabMemoryAggressive"),
            };
            SelectOption::new(policy, label)
        })
        .collect()
}

fn performance_mode_options(cx: &App) -> Vec<SelectOption<PerformanceMode>> {
    PerformanceMode::ALL
        .into_iter()
        .map(|mode| {
            let label = match mode {
                PerformanceMode::Auto => text(cx, "settings.performanceModeAuto"),
                PerformanceMode::Low => text(cx, "settings.performanceModeLow"),
                PerformanceMode::Medium => text(cx, "settings.performanceModeMedium"),
                PerformanceMode::High => text(cx, "settings.performanceModeHigh"),
            };
            SelectOption::new(mode, label).icon(SelectIcon::Icon("ph:gauge"))
        })
        .collect()
}

/// The page About and Acknowledgements was opened from, where its Back button leads.
#[derive(Clone)]
pub(crate) enum AboutFrom {
    Settings,
    /// The Start page of this same tab.
    Start,
    /// The tab in front at the time, which may move to another window since.
    Tab {
        tab: String,
        viewer: WeakEntity<Viewer>,
        /// The settings tab was opened for this page alone and goes with it.
        opened: bool,
    },
}

pub(super) struct SettingsPage {
    pub search: Entity<ui::SearchField>,
    pub author: Entity<Field>,
    pub language: Entity<ui::Select<usize>>,
    pub zoom: Entity<ui::Select<usize>>,
    pub view_mode: Entity<ui::Select<ViewMode>>,
    pub scroll_mode: Entity<ui::Select<bool>>,
    pub tab_memory: Entity<ui::Select<TabMemoryPolicy>>,
    pub performance_mode: Entity<ui::Select<PerformanceMode>>,
    assistant: Entity<settings_providers::AssistantSettingsState>,
    /// One focus handle per annotation colour, for the radio group's arrow keys.
    swatches: [FocusHandle; SWATCHES.len()],
    pub scroll: ScrollHandle,
    observed_scroll: Cell<Option<(u8, Option<u8>, bool)>>,
    pub(super) shortcuts_open: bool,
    /// About and Acknowledgements is open in place of the settings, from here.
    pub(super) about: Option<AboutFrom>,
    document: Option<(&'static str, Entity<TextViewState>)>,
    /// The next frame scrolls to Keyboard Shortcuts, once its place is known.
    show_shortcuts: Cell<bool>,
    /// The next frame scrolls to EVB Assistant, once its place is known.
    show_assistant: Cell<bool>,
    synced_language: usize,
    last_author: String,
    #[cfg(test)]
    pub(super) nightly_override: Option<bool>,
    #[cfg(test)]
    pub(super) product_override: Option<&'static str>,
    #[cfg(test)]
    pub(super) reports_override: bool,
    _subscriptions: Vec<Subscription>,
}

impl SettingsPage {
    pub(super) fn provider_modal_open(&self, cx: &App) -> bool {
        self.assistant.read(cx).modal.is_some()
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<Viewer>) -> Self {
        let active = &cx.global::<Settings>().active;
        let author_text = active.author_name.clone();
        let lang_idx = active.strings.language;
        let zoom_idx = active.zoom;
        let view_mode_val = active.default_view_mode;
        let scroll_mode_val = active.continuous;
        let tab_memory_val = active.tab_memory_policy;
        let performance_mode_val = active.performance_mode;

        let search_label = text(cx, "settings.search");
        let author_label = text(cx, "settings.author");

        let search = ui::SearchField::new("", search_label, cx);
        let author = cx.new(|cx| {
            let mut field = Field::range(author_label, cx).with_inline_style();
            field.set_text(&author_text, window, cx);
            field
        });

        let language = ui::Select::new(language_options(), Some(lang_idx), cx);
        let zoom = ui::Select::new(zoom_options(cx), Some(zoom_idx), cx);
        let view_mode = ui::Select::new(view_mode_options(cx), Some(view_mode_val), cx);
        let scroll_mode = ui::Select::new(scroll_mode_options(cx), Some(scroll_mode_val), cx);
        let tab_memory = ui::Select::new(tab_memory_options(cx), Some(tab_memory_val), cx);
        let performance_mode =
            ui::Select::new(performance_mode_options(cx), Some(performance_mode_val), cx);
        settings_assistant::prepare_on_open(cx);
        let scroll = ScrollHandle::new();
        let assistant = settings_providers::AssistantSettingsState::new(scroll.clone(), window, cx);

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe(&assistant, |_, _, cx| {
            cx.notify();
        }));
        subscriptions.push(cx.subscribe(&search, |_, _, _: &ui::SearchChanged, cx| {
            cx.notify();
        }));
        subscriptions.push(cx.observe(&author, |viewer, _, cx| {
            viewer.sync_author_name(cx);
        }));
        subscriptions.push(cx.subscribe(
            &language,
            |_, _, event: &ui::SelectChanged<usize>, cx| {
                if can_edit_settings(cx) {
                    Settings::set_preference(PreferenceEdit::Locale(event.0), cx);
                }
            },
        ));
        subscriptions.push(
            cx.subscribe(&zoom, |_, _, event: &ui::SelectChanged<usize>, cx| {
                if can_edit_settings(cx) {
                    Settings::set_preference(PreferenceEdit::DefaultZoomPreset(event.0), cx);
                }
            }),
        );
        subscriptions.push(cx.subscribe(
            &view_mode,
            |_, _, event: &ui::SelectChanged<ViewMode>, cx| {
                if can_edit_settings(cx) {
                    Settings::set_preference(PreferenceEdit::DefaultViewMode(event.0), cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &scroll_mode,
            |_, _, event: &ui::SelectChanged<bool>, cx| {
                if can_edit_settings(cx) {
                    Settings::set_preference(PreferenceEdit::DefaultContinuousScroll(event.0), cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &tab_memory,
            |_, _, event: &ui::SelectChanged<TabMemoryPolicy>, cx| {
                if can_edit_settings(cx) {
                    Settings::set_preference(PreferenceEdit::TabMemoryPolicy(event.0), cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &performance_mode,
            |_, _, event: &ui::SelectChanged<PerformanceMode>, cx| {
                if can_edit_settings(cx) {
                    Settings::set_preference(PreferenceEdit::PerformanceMode(event.0), cx);
                }
            },
        ));
        subscriptions.push(cx.observe_global::<Settings>(|viewer, cx| {
            if let Some(page) = viewer.controls.settings_page.as_mut() {
                page.sync_from_settings(cx);
            }
            cx.notify();
        }));

        if cx.global::<Settings>().error.is_none() {
            window.focus(&search.focus_handle(cx), cx);
        }
        Self {
            search,
            author,
            language,
            zoom,
            view_mode,
            scroll_mode,
            tab_memory,
            performance_mode,
            assistant,
            swatches: std::array::from_fn(|_| cx.focus_handle()),
            scroll,
            observed_scroll: Cell::new(None),
            shortcuts_open: false,
            about: None,
            document: None,
            show_shortcuts: Cell::new(false),
            show_assistant: Cell::new(false),
            synced_language: lang_idx,
            last_author: author_text,
            #[cfg(test)]
            nightly_override: None,
            #[cfg(test)]
            product_override: None,
            #[cfg(test)]
            reports_override: false,
            _subscriptions: subscriptions,
        }
    }

    /// Syncs the author text field from `Settings` after a profile reload.
    fn sync_author_from_settings(&mut self, window: &mut Window, cx: &mut Context<Viewer>) {
        let author_text = cx.global::<Settings>().active.author_name.clone();
        if author_text != self.last_author {
            self.last_author = author_text.clone();
            self.author
                .update(cx, |field, cx| field.set_text(&author_text, window, cx));
        }
    }

    /// Projects external `Settings` changes (locale switches, profile reload, etc.) into the
    /// select entities without emitting `SelectChanged`.
    fn sync_from_settings(&mut self, cx: &mut Context<Viewer>) {
        let active = &cx.global::<Settings>().active;
        let lang_idx = active.strings.language;
        let zoom_idx = active.zoom;
        let view_mode_val = active.default_view_mode;
        let scroll_mode_val = active.continuous;
        let tab_memory_val = active.tab_memory_policy;
        let performance_mode_val = active.performance_mode;

        if lang_idx != self.synced_language {
            self.synced_language = lang_idx;
            let next_zoom = zoom_options(cx);
            let next_view = view_mode_options(cx);
            let next_scroll = scroll_mode_options(cx);
            let next_mem = tab_memory_options(cx);
            let next_perf = performance_mode_options(cx);
            self.zoom.update(cx, |s, cx| s.set_options(next_zoom, cx));
            self.view_mode
                .update(cx, |s, cx| s.set_options(next_view, cx));
            self.scroll_mode
                .update(cx, |s, cx| s.set_options(next_scroll, cx));
            self.tab_memory
                .update(cx, |s, cx| s.set_options(next_mem, cx));
            self.performance_mode
                .update(cx, |s, cx| s.set_options(next_perf, cx));
        }

        self.language
            .update(cx, |s, cx| s.set_selected(Some(lang_idx), cx));
        self.zoom
            .update(cx, |s, cx| s.set_selected(Some(zoom_idx), cx));
        self.view_mode
            .update(cx, |s, cx| s.set_selected(Some(view_mode_val), cx));
        self.scroll_mode
            .update(cx, |s, cx| s.set_selected(Some(scroll_mode_val), cx));
        self.tab_memory
            .update(cx, |s, cx| s.set_selected(Some(tab_memory_val), cx));
        self.performance_mode
            .update(cx, |s, cx| s.set_selected(Some(performance_mode_val), cx));
    }
}

/// Lowercase without accents, as Stable's `matchUiLabels` folds both sides.
fn fold_label(text: &str) -> String {
    DecomposingNormalizerBorrowed::new_nfd()
        .normalize(&text.to_lowercase())
        .chars()
        .filter(|c| c.general_category_group() != GeneralCategoryGroup::Mark)
        .collect()
}

/// Every query word appears somewhere in the section or shortcut labels.
pub(super) fn matches_query(query: &str, haystacks: &[&str]) -> bool {
    let text = fold_label(&haystacks.join(" "));
    fold_label(query)
        .split_whitespace()
        .all(|word| text.contains(word))
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

/// Builds the shortcuts body (`SettingsShortcutsPanel.vue`) with hairline row
/// dividers and monospace `AppKbd`-styled keycaps. Kept self-contained so
/// Track H's `ui::Disclosure` can wrap the heading and this content directly.
fn shortcuts_content(
    keys_desc: String,
    matched_shortcuts: Vec<(&'static str, String, Vec<String>)>,
    mono_font: &'static str,
    theme: Theme,
    palette: tokens::Palette,
    scale: f32,
) -> AnyElement {
    let list =
        div()
            .id("settings-shortcut-list")
            .flex()
            .flex_col()
            .children(matched_shortcuts.into_iter().enumerate().map(
                |(index, (key, label, keys))| {
                    div()
                        .id(SharedString::from(format!("settings-shortcut-{key}")))
                        .role(Role::Group)
                        .aria_label(format!("{label}: {}", keys.join(" ")))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_y(px(tokens::SPACE_SM * scale))
                        .gap_x(px(tokens::SPACE_9XL * scale))
                        .py(px(tokens::SPACE_LG * scale))
                        .when(index > 0, |row| {
                            row.border_t_1().border_color(theme.border.opacity(0.55))
                        })
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                .line_height(relative(tokens::LINE_HEIGHT_BASE))
                                .text_color(theme.text)
                                .whitespace_normal()
                                .child(label),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(tokens::SPACE_2XS * scale))
                                .children(keys.into_iter().map(|part| {
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .h(px(tokens::CONTROL_ICON_SM * scale))
                                        .min_w(px(tokens::KBD_MIN_WIDTH_SM * scale))
                                        .px(px(tokens::SPACE_SM * scale))
                                        .rounded(px(tokens::RADIUS_XS))
                                        .bg(rgba(palette.bg))
                                        .border_1()
                                        .border_color(theme.strong_border)
                                        .font_family(mono_font)
                                        .text_size(px(tokens::FONT_SIZE_2XS * scale))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.text)
                                        .whitespace_nowrap()
                                        .child(part)
                                })),
                        )
                },
            ));
    div()
        .id("settings-shortcuts-content")
        .debug_selector(|| "settings-shortcuts-content".into())
        .flex()
        .flex_col()
        .gap(px(tokens::SPACE_6XL * scale))
        .child(
            div()
                .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                .text_color(theme.muted)
                .whitespace_normal()
                .child(keys_desc),
        )
        .child(list)
        .into_any_element()
}

/// Secondary action button styled for the Settings page (32 px tall, `strong_border`).
fn settings_button(
    id: &'static str,
    label: impl Into<SharedString>,
    enabled: bool,
    theme: Theme,
    palette: &tokens::Palette,
    scale: f32,
) -> gpui::Stateful<gpui::Div> {
    let label: SharedString = label.into();
    let btn = div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::Button)
        .aria_label(label)
        .flex()
        .items_center()
        .gap(px(tokens::SPACE_LG * scale))
        .min_h(px(tokens::CONTROL_HEIGHT_SM * scale))
        .px(px(tokens::SPACE_9XL * scale))
        .py(px(tokens::SPACE_XS * scale))
        .rounded(px(tokens::CONTROL_RADIUS))
        .bg(rgba(palette.bg))
        .border_1()
        .border_color(theme.strong_border)
        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text);
    if enabled {
        btn.keyboard_control(theme)
            .control_states(theme.raised, false)
            .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                window.prevent_default()
            })
    } else {
        btn.opacity(tokens::OPACITY_DISABLED)
            .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
    }
}

impl Viewer {
    pub(crate) fn is_settings_page(&self) -> bool {
        self.controls.settings_page.is_some()
    }

    pub(crate) fn open_settings_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.combine_busy() {
            return;
        }
        self.close_menu(window, cx);
        self.controls.dialog = None;
        self.controls.combine_page = None;
        self.controls.task_manager_page = None;
        if self.controls.settings_page.is_none() {
            self.controls.settings_page = Some(SettingsPage::new(window, cx));
            crate::default_app::settings_page_opened(cx);
        } else if let Some(page) = &mut self.controls.settings_page {
            page.document = None;
            page.about = None;
            window.focus(&page.search.focus_handle(cx), cx);
        }
        self.record(serde_json::json!({"event": "settings-page", "open": true}));
        cx.notify();
    }

    /// Brings the open Settings page to About, its last section.
    #[cfg(test)]
    pub(crate) fn show_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.controls.settings_page {
            page.document = None;
            page.about = None;
            page.search.update(cx, |s, cx| s.clear(window, cx));
            page.scroll.scroll_to_bottom();
            cx.notify();
        }
    }

    /// Opens About and Acknowledgements on the open Settings page.
    pub(crate) fn show_acknowledgements(&mut self, from: AboutFrom, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.controls.settings_page {
            page.document = None;
            page.about = Some(from);
            cx.notify();
        }
    }

    /// Unfolds Keyboard Shortcuts on the open Settings page and brings it to the top.
    pub(crate) fn show_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.controls.settings_page {
            page.document = None;
            page.about = None;
            page.shortcuts_open = true;
            page.search.update(cx, |s, cx| s.clear(window, cx));
            page.show_shortcuts.set(true);
            cx.notify();
        }
    }

    /// Brings the open Settings page to EVB Assistant.
    pub(crate) fn show_assistant_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = &mut self.controls.settings_page {
            page.document = None;
            page.about = None;
            page.search.update(cx, |s, cx| s.clear(window, cx));
            page.show_assistant.set(true);
            cx.notify();
        }
    }

    pub(crate) fn about_shown(&self) -> bool {
        let page = self.controls.settings_page.as_ref();
        page.is_some_and(|page| page.about.is_some())
    }

    /// The name of the page Back leads to.
    fn about_back_name(&self, from: &AboutFrom, cx: &App) -> String {
        match from {
            AboutFrom::Start => text(cx, "emptyState.start"),
            // A window cannot be looked up while it draws, so its own tab is kept at hand.
            AboutFrom::Tab { tab, viewer, .. } => match viewer
                .upgrade()
                .or_else(|| Some(session::find_tab(tab, cx)?.1))
            {
                Some(viewer) => {
                    let title = viewer.read(cx).shown_title(cx);
                    if title.is_empty() {
                        text(cx, "emptyState.start")
                    } else {
                        format!("\u{2068}{title}\u{2069}")
                    }
                }
                None => text(cx, "toolbar.settings"),
            },
            AboutFrom::Settings => text(cx, "toolbar.settings"),
        }
    }

    fn open_document(&mut self, label: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &mut self.controls.settings_page else {
            return;
        };
        let body = match label {
            LICENSE => include_str!("../../../../LICENSE").to_owned(),
            PRIVACY => text(cx, "about.privacyDocument"),
            _ => text(cx, "common.loading"),
        };
        let state = cx.new(|cx| TextViewState::markdown(&body, cx));
        if label == NOTICES {
            let target = state.downgrade();
            let read = cx.background_spawn(async { notices_markdown() });
            cx.spawn(async move |_, cx| {
                let markdown = read.await;
                let _ = target.update(cx, |state, cx| state.set_text(&markdown, cx));
            })
            .detach();
        }
        window.focus(state.read(cx).focus_handle(), cx);
        page.document = Some((label, state));
        cx.notify();
    }

    /// Back, or Escape, on About and Acknowledgements. False when it is not open.
    pub(super) fn leave_about(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(page) = &mut self.controls.settings_page
            && page.document.take().is_some()
        {
            window.focus(&self.focus, cx);
            cx.notify();
            return true;
        }
        let Some(from) = self
            .controls
            .settings_page
            .as_mut()
            .and_then(|page| page.about.take())
        else {
            return false;
        };
        match from {
            AboutFrom::Settings => {}
            AboutFrom::Start => self.close_settings_page(window, cx),
            // The settings below stay when that tab is closed.
            AboutFrom::Tab { tab, opened, .. } => {
                cx.emit(crate::viewport::TabEvent::LeaveAbout { to: tab, opened });
            }
        }
        cx.notify();
        true
    }

    pub(super) fn commit_settings_inline_editors(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_author_name(cx);
        if let Some(assistant) = self
            .controls
            .settings_page
            .as_ref()
            .map(|page| page.assistant.clone())
        {
            assistant.update(cx, |assistant, cx| assistant.commit_all(window, cx));
        }
    }

    pub(super) fn close_settings_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_settings_inline_editors(window, cx);
        if self.controls.settings_page.take().is_some() {
            crate::assistant::runtime::recheck_on_return(cx);
            window.focus(&self.focus, cx);
            self.record(serde_json::json!({"event": "settings-page", "open": false}));
            cx.notify();
        }
    }

    fn sync_author_name(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.controls.settings_page.as_mut() else {
            return;
        };
        let author = page.author.read(cx);
        // An IME preedit is provisional; only committed text is saved.
        if author.is_composing() {
            return;
        }
        let value = author.text().to_owned();
        if value == page.last_author {
            return;
        }
        page.last_author = value.clone();
        if can_edit_settings(cx) {
            Settings::set_preference(PreferenceEdit::AuthorName(value), cx);
        }
    }

    /// Unified Start / Settings shell matching Stable's `PdfEmptyState.vue`: one left navigation
    /// rail (`Recent Files`, `Combine Files`, `Settings`) wrapping whichever section is active.
    pub(super) fn start_shell(
        &self,
        active: StartRailSection,
        main_content: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let root_id = match active {
            StartRailSection::Recent => "start-page",
            StartRailSection::Combine => "combine-page-shell",
            StartRailSection::Settings => "settings-page",
        };
        let settings = &cx.global::<Settings>().active;
        let dark = settings.dark;
        let theme = Theme::new(dark);
        let scale = settings.scale();
        let viewport_width = self.effective_pane_width(window);
        let layout = self.start_layout(scale, window, cx);
        let page_scrolls = !layout.side_rail
            && match active {
                StartRailSection::Recent => self.recent_page_scrolls(window, cx),
                StartRailSection::Combine => {
                    layout.main_width <= super::combine::COMBINE_NARROW_WIDTH
                }
                StartRailSection::Settings => false,
            };
        let stacked = !layout.side_rail && viewport_width <= 448.0 * scale;
        let page_scrolls = page_scrolls
            || active == StartRailSection::Settings
                && self
                    .controls
                    .settings_page
                    .as_ref()
                    .is_none_or(|page| page.document.is_none())
                && self.settings_page_scrolls(window, scale);
        let max_vertical_padding = START_PANE_PADDING.0 + tokens::SPACE_12XL;
        let queued = active == StartRailSection::Combine
            && self
                .controls
                .combine_page
                .as_ref()
                .is_some_and(|page| page.has_files());
        let vertical_padding = if active == StartRailSection::Combine
            && !page_scrolls
            && (queued || !layout.side_rail)
        {
            let height = window.inner_window_bounds().get_bounds().size.height;
            let content_height = if queued { 600.0 } else { 512.0 };
            ((f32::from(height) / scale - content_height) / 2.0 + tokens::SPACE_SM)
                .clamp(tokens::SPACE_SM, max_vertical_padding)
        } else {
            max_vertical_padding
        };
        let pane_vertical_padding = (vertical_padding - tokens::SPACE_12XL).max(0.0);
        let shell_padding_limit = vertical_padding - pane_vertical_padding;
        let pane_py = if page_scrolls {
            0.0
        } else {
            pane_vertical_padding
        };
        let pane_px = if page_scrolls {
            0.0
        } else {
            START_PANE_PADDING.1 * scale
        };
        let recent_count = session::recent_entries(cx).len();

        let recent_label = text(cx, "emptyState.recentFiles");
        let combine_label = text(cx, "dialogs.combineFiles");
        let settings_label = text(cx, "toolbar.settings");
        let rail_item_fg = theme.text.opacity(0.84);

        let rail_item = |id: &'static str,
                         icon: &'static str,
                         label: String,
                         disabled_reason: Option<String>,
                         badge: Option<usize>,
                         is_active: bool| {
            let icon_color = if is_active {
                theme.primary
            } else {
                rail_item_fg
            };
            let label: SharedString = label.into();
            let clipped = Rc::new(Cell::new(false));
            let measure = {
                let label = label.clone();
                let clipped = clipped.clone();
                gpui::canvas(
                    move |bounds, window, _| {
                        let style = window.text_style();
                        let run = style.to_run(label.len());
                        let width = window
                            .text_system()
                            .shape_line(label, px(tokens::TEXT_SIZE_UI * scale), &[run], None)
                            .width;
                        clipped.set(width > bounds.size.width);
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .inset_0()
            };
            let disabled = disabled_reason.is_some();
            let tip = disabled_reason.map_or_else(|| label.clone(), SharedString::from);
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label.clone())
                .aria_toggled(gpui::Toggled::from(is_active))
                .keyboard_control(theme)
                .flex()
                .items_center()
                .gap(px(tokens::SPACE_8XL * scale))
                .when(layout.side_rail || stacked, |d| d.w_full())
                .h(px(START_RAIL_ITEM_HEIGHT * scale))
                .px(px(tokens::SPACE_5XL * scale))
                .rounded(px(tokens::CONTROL_RADIUS))
                .text_size(px(tokens::TEXT_SIZE_UI * scale))
                .font_weight(FontWeight::MEDIUM)
                .when(
                    !disabled && id != "start-rail-combine",
                    crate::ui::navigation_cursor,
                )
                .text_color(rail_item_fg)
                .when(is_active, |d| d.font_weight(FontWeight::SEMIBOLD))
                .control_states(theme.bar.lifting(theme.text), is_active)
                .child(
                    svg()
                        .path(icon)
                        .size(px(tokens::ICON_SIZE_LG * scale))
                        .flex_none()
                        .text_color(icon_color),
                )
                .child(
                    div()
                        .debug_selector(move || format!("{id}-label"))
                        .relative()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .child(label)
                        .child(measure),
                )
                .children(badge.filter(|&count| count > 0).map(|count| {
                    div()
                        .flex_none()
                        .px(px(tokens::SPACE_MD * scale))
                        .text_size(px(tokens::TEXT_SIZE_BADGE * scale))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted)
                        .child(count.to_string())
                }))
                .app_tooltip_when(tip, "", "", ui::TOOLTIP_DELAY, move || {
                    disabled || clipped.get()
                })
        };

        let combine_busy = self.combine_busy();
        let leave_tip = text(cx, "combinePdf.leaveWhileRunning");
        let recent_btn = rail_item(
            "start-rail-recent",
            "ph:clock",
            recent_label,
            combine_busy.then(|| leave_tip.clone()),
            Some(recent_count),
            active == StartRailSection::Recent,
        )
        .when(combine_busy, |b| {
            b.opacity(tokens::OPACITY_DISABLED)
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        })
        .when(!combine_busy, |b| {
            b.on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                viewer.close_settings_page(window, cx);
                viewer.close_combine_page(window, cx);
            }))
        });

        let combine_btn = rail_item(
            "start-rail-combine",
            "ph:stack-plus",
            combine_label,
            None,
            None,
            active == StartRailSection::Combine,
        )
        .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
            viewer.open_combine_page(window, cx);
        }));

        let settings_btn = rail_item(
            "start-rail-settings",
            "ph:gear",
            settings_label,
            combine_busy.then_some(leave_tip),
            None,
            active == StartRailSection::Settings,
        )
        .when(combine_busy, |b| {
            b.opacity(tokens::OPACITY_DISABLED)
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        })
        .when(!combine_busy, |b| {
            b.on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                viewer.close_combine_page(window, cx);
                viewer.open_settings_page(window, cx);
            }))
        });

        let rail = div()
            .id("start-rail")
            .debug_selector(|| "start-rail".into())
            .role(Role::Navigation)
            .aria_label(text(cx, "emptyState.start"))
            .flex()
            .flex_none()
            .when(layout.side_rail, |d| {
                d.flex_col()
                    .w(px(layout.rail_width))
                    .gap(px(tokens::SPACE_SM * scale))
                    .pr(px(tokens::SPACE_12XL * scale))
                    .border_r_1()
                    .border_color(theme.border)
            })
            .when(!layout.side_rail, |d| {
                d.flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(tokens::SPACE_XL * scale))
            })
            .when(
                !layout.side_rail && active == StartRailSection::Settings,
                |d| {
                    d.pb(px(tokens::SPACE_3XL * scale))
                        .border_b_1()
                        .border_color(theme.border)
                },
            )
            .when(stacked, |d| d.flex_col().flex_nowrap().items_stretch())
            .child(recent_btn)
            .child(combine_btn)
            .child(settings_btn);

        let shell = div()
            .id("start-shell")
            .flex()
            .when(layout.side_rail, |d| {
                d.flex_row().gap(px(tokens::SPACE_16XL * scale))
            })
            .when(!layout.side_rail, |d| {
                d.flex_col().gap(px(tokens::SPACE_9XL * scale))
            })
            .px(px(start_shell_padding(viewport_width, scale)
                + START_PANE_PADDING.1 * scale
                - pane_px))
            .w_full()
            .max_w(px(START_SHELL_MAX_WIDTH * scale))
            .h_full()
            .min_h_0()
            .mx_auto()
            .pt(px((pane_vertical_padding - pane_py
                + tokens::SPACE_10XL.min(shell_padding_limit))
                * scale))
            .pb(px((pane_vertical_padding - pane_py
                + tokens::SPACE_12XL.min(shell_padding_limit))
                * scale))
            .child(rail)
            .child(
                div()
                    .id("start-main")
                    .flex()
                    .flex_col()
                    .min_w_0()
                    // Combine's content minimum includes its measured rows and all fixed parts.
                    // Keep that intrinsic minimum in both rail arrangements.
                    .when(active == StartRailSection::Combine, |d| d.flex_auto())
                    .when(active != StartRailSection::Combine && page_scrolls, |d| {
                        d.flex_none()
                    })
                    .when(active != StartRailSection::Combine && !page_scrolls, |d| {
                        d.flex_1().min_h_0()
                    })
                    .when(
                        layout.side_rail && !page_scrolls && active != StartRailSection::Combine,
                        |d| d.h_full(),
                    )
                    .child(main_content),
            );

        let settings_scroll = self
            .controls
            .settings_page
            .as_ref()
            .filter(|_| page_scrolls && active == StartRailSection::Settings)
            .map(|page| page.scroll.clone());
        let shell = if let Some(scroll) = settings_scroll {
            // The bar sits beside the scroll area: as its child it would scroll away.
            let area = div()
                .id("settings-scroll")
                .debug_selector(|| "settings-scroll".into())
                .size_full()
                .flex()
                .items_start()
                .justify_center()
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .child(shell.h_auto().flex_none());
            ui::vertical_scrollbar(div().relative().size_full().child(area), &scroll)
                .into_any_element()
        } else if page_scrolls || active == StartRailSection::Combine {
            // The scroll area spans the pane: wrapping the shell itself would drop
            // its auto margins and pin the page to the left edge.
            div()
                .flex()
                .justify_center()
                .w_full()
                .child(shell.h_auto())
                .overflow_y_scrollbar()
                .into_any_element()
        } else {
            shell.into_any_element()
        };
        div()
            .id(root_id)
            .debug_selector(move || root_id.to_owned())
            .absolute()
            .inset_0()
            .overflow_hidden()
            .py(px(pane_py * scale))
            .px(px(pane_px))
            .bg(start_bg(dark))
            // The list is only as wide as its column. Beside it, over the rail, the heading or the
            // margins, no scroll area lies under the pointer, so the page hands the wheel on.
            .when_some(
                self.start_scroll(active).filter(|_| !page_scrolls),
                |el, scroll| {
                    el.on_scroll(
                        cx.listener(move |_, event: &gpui::ScrollEvent, window, cx| {
                            if scroll.bounds().contains(&event.position) {
                                return;
                            }
                            let before = scroll.offset();
                            let dy = event.delta.pixel_delta(window.line_height()).y;
                            let y = (before.y + dy).clamp(-scroll.max_offset().y, px(0.));
                            if y != before.y {
                                scroll.set_offset(gpui::point(before.x, y));
                                cx.notify();
                            }
                        }),
                    )
                },
            )
            .child(shell)
            .into_any_element()
    }

    /// Measures the width the side rail needs so long localized section names
    /// (such as German) fit without clipping. Uses the active Semibold weight for
    /// all three entries so switching sections never shifts the rail sideways.
    fn start_rail_desired_width(&self, scale: f32, window: &Window, cx: &App) -> f32 {
        let style = gpui::TextStyle {
            font_family: crate::ui::FONT.into(),
            font_weight: FontWeight::SEMIBOLD,
            ..Default::default()
        };
        let measure = |label: &str, size: f32| -> f32 {
            let run = style.to_run(label.len());
            f32::from(
                window
                    .text_system()
                    .shape_line(SharedString::from(label.to_owned()), px(size), &[run], None)
                    .width
                    .ceil(),
            )
        };
        // Reserve a fixed two-digit badge slot regardless of whether recent files are
        // currently empty or populated, so adding or clearing recents never shifts the rail.
        let badge_w = tokens::SPACE_8XL * scale
            + 2.0 * tokens::SPACE_MD * scale
            + measure("99", tokens::TEXT_SIZE_BADGE * scale);
        let item_chrome = tokens::SPACE_12XL * scale
            + 1.0
            + 2.0 * tokens::SPACE_5XL * scale
            + tokens::ICON_SIZE_LG * scale
            + tokens::SPACE_8XL * scale
            + 2.0;
        let recent_w = measure(
            &text(cx, "emptyState.recentFiles"),
            tokens::TEXT_SIZE_UI * scale,
        ) + badge_w;
        let combine_w = measure(
            &text(cx, "dialogs.combineFiles"),
            tokens::TEXT_SIZE_UI * scale,
        );
        let settings_w = measure(&text(cx, "toolbar.settings"), tokens::TEXT_SIZE_UI * scale);
        item_chrome + recent_w.max(combine_w).max(settings_w)
    }

    pub(super) fn start_layout(&self, scale: f32, window: &Window, cx: &App) -> StartLayout {
        let viewport_width = self.effective_pane_width(window);
        let desired = self.start_rail_desired_width(scale, window, cx);
        start_layout_with_rail(viewport_width, scale, desired)
    }

    /// Without the side rail the recent files scroll with the page when they are a plain stacked
    /// list or the pane is short. A table with columns scrolls on its own, under its headings.
    pub(super) fn recent_page_scrolls(&self, window: &Window, cx: &App) -> bool {
        let scale = cx.global::<Settings>().active.scale();
        let layout = start_layout(self.effective_pane_width(window), scale);
        !layout.side_rail
            && (super::view::recent_table_is_compact(layout.main_width, scale)
                || self.pane_height(window) < RECENT_TABLE_MIN_PANE_HEIGHT * scale)
    }

    fn pane_height(&self, window: &Window) -> f32 {
        match f32::from(self.pane.height) {
            height if height > 0.0 => height,
            _ => f32::from(window.viewport_size().height),
        }
    }

    /// On a short pane the rail and the search box leave the settings list no height, so the page
    /// scrolls as a whole instead of the list below them.
    fn settings_page_scrolls(&self, window: &Window, scale: f32) -> bool {
        let width = self.effective_pane_width(window);
        let height = self.pane_height(window);
        let needed = if start_layout(width, scale).side_rail {
            SETTINGS_LIST_MIN_PANE_HEIGHT
        } else if width <= 448.0 * scale {
            SETTINGS_LIST_MIN_PANE_HEIGHT + 4.0 * START_RAIL_ITEM_HEIGHT
        } else {
            SETTINGS_LIST_MIN_PANE_HEIGHT + 2.0 * START_RAIL_ITEM_HEIGHT
        };
        height < needed * scale
    }

    /// What the wheel moves on this page: the list of settings, or the list of recent files.
    fn start_scroll(&self, active: StartRailSection) -> Option<ScrollHandle> {
        match active {
            StartRailSection::Settings => self
                .controls
                .settings_page
                .as_ref()
                .filter(|page| page.about.is_none())
                .map(|page| page.scroll.clone()),
            StartRailSection::Recent => Some(self.controls.recent_scroll.clone()),
            StartRailSection::Combine => None,
        }
    }

    pub(super) fn settings_page_element(
        &self,
        page: &SettingsPage,
        theme: Theme,
        scale: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let settings = cx.global::<Settings>();
        let active = &settings.active;
        let palette = crate::ui::contrast::palette(active.dark);
        let t = |key: &'static str| text(cx, key);

        if let Some(error_key) = settings.error {
            let error_message = t(match error_key {
                "errors.settings.storageUnavailable" | "errors.settings.fileUnusable" => {
                    "errors.settings.load"
                }
                key => key,
            });
            let retry_label = t("common.retry");
            let main = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                    viewer.close_settings_page(window, cx);
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .id("settings-page-error")
                        .debug_selector(|| "settings-page-error".into())
                        .flex()
                        .flex_col()
                        .items_center()
                        .w_full()
                        .gap(px(tokens::SPACE_9XL * scale))
                        .child(
                            svg()
                                .path("ph:warning-circle")
                                .size(px(tokens::SPACE_16XL * scale))
                                .flex_none()
                                .text_color(theme.dimmed),
                        )
                        .child(
                            div()
                                .id("settings-page-error-text")
                                .message(Voice::Alert, error_message.clone())
                                .max_w(px(tokens::CONTENT_WIDTH_SM * scale))
                                .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                                .text_color(theme.muted)
                                .whitespace_normal()
                                .text_center()
                                .child(error_message),
                        )
                        .child(
                            settings_button(
                                "settings-page-retry",
                                retry_label.clone(),
                                true,
                                theme,
                                &palette,
                                scale,
                            )
                            .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                Settings::reload(cx);
                                if let Some(page) = viewer.controls.settings_page.as_mut() {
                                    page.sync_author_from_settings(window, cx);
                                    if cx.global::<Settings>().error.is_none() {
                                        window.focus(&page.search.focus_handle(cx), cx);
                                    }
                                }
                            }))
                            .child(retry_label),
                        ),
                )
                .into_any_element();
            return self.start_shell(StartRailSection::Settings, main, window, cx);
        }

        let is_nightly = {
            #[cfg(test)]
            {
                page.nightly_override.unwrap_or_else(is_nightly_build)
            }
            #[cfg(not(test))]
            {
                is_nightly_build()
            }
        };

        let primary_hover: Hsla = rgba(palette.primary_hover).into();
        let link = |id: &'static str, label: String| {
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .role(Role::Link)
                .aria_label(label.clone())
                .keyboard_control(theme)
                .rounded(px(tokens::RADIUS_XS))
                .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                .text_color(theme.primary)
                .underline()
                .map(crate::ui::navigation_cursor)
                .hover(move |s| s.text_color(primary_hover))
                .child(label)
        };

        if let Some((label, state)) = &page.document {
            let title = t(label);
            let back = t("about.backTo").replace("{name}", &t("about.title"));
            let main = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .gap(px(tokens::SPACE_9XL * scale))
                .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                    viewer.leave_about(window, cx);
                    cx.stop_propagation();
                }))
                .on_key_down(cx.listener(move |viewer, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.modifiers != gpui::Modifiers::default() {
                        return;
                    }
                    let Some((_, state)) = viewer
                        .controls
                        .settings_page
                        .as_ref()
                        .and_then(|page| page.document.as_ref())
                    else {
                        return;
                    };
                    let state = state.read(cx);
                    let list = state.list_state();
                    let line = px(tokens::TEXT_SIZE_BODY * scale * tokens::LINE_HEIGHT_BODY);
                    let page = (state.bounds().size.height - line).max(line);
                    match event.keystroke.key.as_str() {
                        "up" | "left" => list.scroll_by(-line),
                        "down" | "right" => list.scroll_by(line),
                        "pageup" => list.scroll_by(-page),
                        "pagedown" => list.scroll_by(page),
                        "home" => list.scroll_to(Default::default()),
                        "end" => list.scroll_to_end(),
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(tokens::SPACE_9XL * scale))
                        .child(
                            settings_button(
                                "settings-document-back",
                                back.clone(),
                                true,
                                theme,
                                &palette,
                                scale,
                            )
                            .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                viewer.leave_about(window, cx);
                            }))
                            .child(back),
                        )
                        .child(
                            div()
                                .id("settings-document-title")
                                .heading(1)
                                .aria_label(title.clone())
                                .text_size(px(tokens::TEXT_SIZE_TITLE_MD * scale))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.strong)
                                .child(title),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .child(ui::markdown::document(state, scale, cx)),
                )
                .into_any_element();
            return self.start_shell(StartRailSection::Settings, main, window, cx);
        }

        let open = |label| {
            cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                viewer.open_document(label, window, cx)
            })
        };
        // Dedicated About & Acknowledgements view matching Stable's `/about` page
        // (`app/pages/about.vue`).
        if let Some(from) = &page.about {
            let display_font = ui::display_font(cx);
            let nightly_label = t("updates.nightly");
            let version_row = div()
                .id("settings-about-version")
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::SPACE_SM * scale))
                .child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted)
                        .child(t("about.version").replace("{version}", evb_updater::APP_VERSION)),
                )
                .when(is_nightly, |row| {
                    row.child(
                        div()
                            .id("settings-about-nightly-badge")
                            .debug_selector(|| "settings-about-nightly-badge".into())
                            .child(
                                ui::Badge::new(nightly_label)
                                    .tone(ui::BadgeTone::Primary)
                                    .variant(ui::BadgeVariant::Subtle)
                                    .size(ui::BadgeSize::Xs),
                            ),
                    )
                });
            let back_label = t("about.backTo").replace("{name}", &self.about_back_name(from, cx));
            let bleed = ui::focus_ring_bleed(scale);
            let main = div()
                .id("settings-about-page")
                .debug_selector(|| "settings-about-page".into())
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .mx(-bleed)
                .px(bleed)
                .py(bleed)
                .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                    viewer.leave_about(window, cx);
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(tokens::SPACE_12XL * scale))
                        .w_full()
                        .max_w(px(tokens::CONTENT_WIDTH_LG * scale))
                        .pb(px(tokens::SPACE_15XL * scale))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(tokens::SPACE_MD * scale))
                                .pb(px(tokens::SPACE_12XL * scale))
                                .border_b_1()
                                .border_color(theme.border)
                                .child(
                                    div()
                                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.muted)
                                        .child(t("about.eyebrow")),
                                )
                                .child(
                                    div()
                                        .id("settings-about-title")
                                        .heading(2)
                                        .aria_label(t("about.title"))
                                        .font_family(display_font)
                                        .text_size(px(tokens::TEXT_SIZE_TITLE_LG * scale))
                                        .font_weight(FontWeight::NORMAL)
                                        .text_color(theme.strong)
                                        .child(t("about.title")),
                                )
                                .child(version_row),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(tokens::SPACE_MD * scale))
                                .child(
                                    div()
                                        .id("settings-about-legal-heading")
                                        .heading(3)
                                        .aria_label(t("about.legalHeading"))
                                        .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.strong)
                                        .child(t("about.legalHeading")),
                                )
                                .child(
                                    div().flex().child(
                                        link("settings-about-license", t(LICENSE))
                                            .on_click(open(LICENSE)),
                                    ),
                                )
                                .child(
                                    div().flex().child(
                                        link("settings-about-notices", t(NOTICES))
                                            .on_click(open(NOTICES)),
                                    ),
                                )
                                .child(
                                    div().flex().child(
                                        link("settings-about-privacy", t(PRIVACY))
                                            .on_click(open(PRIVACY)),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .pt(px(tokens::SPACE_9XL * scale))
                                .border_t_1()
                                .border_color(theme.border)
                                .flex()
                                .child(
                                    settings_button(
                                        "settings-about-back",
                                        back_label.clone(),
                                        true,
                                        theme,
                                        &palette,
                                        scale,
                                    )
                                    .map(crate::ui::navigation_cursor)
                                    .max_w_full()
                                    .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                                        viewer.leave_about(window, cx);
                                    }))
                                    .child(
                                        svg()
                                            .path("ph:arrow-left")
                                            .size(px(tokens::CONTROL_ICON_SM * scale))
                                            .flex_none()
                                            .text_color(theme.text),
                                    )
                                    .child(div().min_w_0().truncate().child(back_label)),
                                ),
                        ),
                )
                .overflow_y_scrollbar()
                .into_any_element();
            return self.start_shell(StartRailSection::Settings, main, window, cx);
        }

        let query = page.search.read(cx).text(cx).trim().to_owned();
        let editable = can_edit_settings(cx);
        let layout = self.start_layout(scale, window, cx);
        let two_col = layout.two_column_rows;
        let display_font = ui::display_font(cx);

        // Two-column row matching Stable's `SettingsFormField.vue` & `.app-inspector-row`:
        // 34% label column on the left, full-width control + optional help text on the right.
        let form_row = |label: String, control: AnyElement, help: Option<String>| {
            let label_el = div()
                .when(two_col, |d| {
                    d.w(relative(0.34))
                        .flex_none()
                        .min_h(px(tokens::CONTROL_HEIGHT_SM * scale))
                        .flex()
                        .items_center()
                })
                .min_w_0()
                .overflow_hidden()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .whitespace_normal()
                        .child(label),
                );
            let control_col = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(tokens::SPACE_SM * scale))
                .child(control)
                .children(help.map(|desc| {
                    div()
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(desc)
                }));
            div()
                .flex()
                .when(two_col, |d| {
                    d.flex_row()
                        .items_start()
                        .gap(px(tokens::SPACE_9XL * scale))
                })
                .when(!two_col, |d| d.flex_col().gap(px(tokens::SPACE_SM * scale)))
                .w_full()
                .min_w_0()
                .child(label_el)
                .child(control_col)
                .into_any_element()
        };

        // Switch row matching Stable's `AppSwitch size="sm"` rows (`ui::Switch`):
        // `offset = true` aligns into the right control column (General / Viewer Defaults);
        // `offset = false` sits flush-left.
        let switch_row = |control: ui::Switch, offset: bool| -> AnyElement {
            let control = div().flex_1().min_w_0().child(control);
            if offset && two_col {
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(tokens::SPACE_9XL * scale))
                    .w_full()
                    .min_w_0()
                    .child(div().w(relative(0.34)).flex_none())
                    .child(control)
                    .into_any_element()
            } else {
                control.into_any_element()
            }
        };

        let switch_with_help = |control: ui::Switch, help: String| {
            div()
                .flex()
                .flex_col()
                .gap(px(tokens::SPACE_XS * scale))
                .child(control)
                .child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(help),
                )
                .into_any_element()
        };

        // Flat hairline-divided section matching `.app-inspector-section.settings-band`
        // (`settings-panel-shared.css` & `main.css:1154`).
        let section_band = |id: &'static str, title: String, rows: Vec<AnyElement>| {
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .flex()
                .flex_col()
                .gap(px(if id == "settings-section-about" {
                    tokens::SPACE_SM * scale
                } else {
                    tokens::SPACE_9XL * scale
                }))
                .w_full()
                .max_w(px(tokens::CONTENT_WIDTH_LG * scale))
                .py(px(tokens::SPACE_15XL * scale))
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-heading")))
                        .heading(2)
                        .aria_label(title.clone())
                        .font_family(display_font)
                        .text_size(px(tokens::TEXT_SIZE_TITLE_LG * scale))
                        .line_height(relative(tokens::LINE_HEIGHT_SNUG))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme.strong)
                        .child(title),
                )
                .children(rows)
                .into_any_element()
        };

        let mut sections: Vec<AnyElement> = Vec::new();

        // 1. General
        let general_title = t("settings.general");
        let theme_label = t("settings.theme");
        let light_label = t("settings.themeLight");
        let dark_label = t("settings.themeDark");
        let lang_label = t("settings.language");
        let scale_label = t("settings.uiScale");
        let title_bar_label = t("settings.systemTitleBar");
        let author_label = t("settings.author");
        let author_desc = t("settings.authorDescription");
        let default_app_status = crate::default_app::status(cx);
        let default_app_label = t("settings.defaultViewer");
        let default_app_desc = t("settings.defaultViewerDescription");
        let default_app_already = t("settings.defaultViewerAlreadyDefault");
        let default_app_set = t("dialogs.defaultViewer.setDefault");
        let scale_choices = UI_SCALE_KEYS.map(&t);
        let locales = language_options();
        let mut general_labels = vec![
            general_title.as_str(),
            &theme_label,
            &light_label,
            &dark_label,
            &lang_label,
            &scale_label,
            &title_bar_label,
            &author_label,
            &author_desc,
        ];
        if default_app_status != crate::default_app::Status::Unknown {
            general_labels.push(&default_app_label);
            general_labels.push(&default_app_desc);
            general_labels.push(match default_app_status {
                crate::default_app::Status::Default => &default_app_already,
                crate::default_app::Status::NotDefault | crate::default_app::Status::Unknown => {
                    &default_app_set
                }
            });
        }
        general_labels.extend(scale_choices.iter().map(String::as_str));
        general_labels.extend(locales.iter().map(|option| option.label.as_ref()));
        if matches_query(&query, &general_labels) {
            let mut general_rows: Vec<AnyElement> = Vec::new();
            let control = ui::SegmentedControl::new(
                "settings-theme",
                theme_label.clone(),
                vec![
                    SegmentOption::new(false, light_label).icon("ph:sun"),
                    SegmentOption::new(true, dark_label).icon("ph:moon"),
                ],
                active.dark,
            )
            .equal_widths(true)
            .disabled(!editable)
            .on_change(move |dark, _, cx| {
                if can_edit_settings(cx) {
                    Settings::set_preference(PreferenceEdit::Dark(dark), cx);
                }
            })
            .into_any_element();
            general_rows.push(form_row(theme_label, control, None));

            let control = ui::select(&page.language, "settings-language", lang_label.clone(), cx)
                .disabled(!editable)
                .into_any_element();
            general_rows.push(form_row(lang_label, control, None));

            let current_scale_idx = scale_index(active.scale_id());
            let options = UI_SCALE_KEYS
                .iter()
                .enumerate()
                .map(|(idx, key)| SegmentOption::new(idx, t(key)))
                .collect();
            let control = ui::SegmentedControl::new(
                "settings-ui-scale",
                scale_label.clone(),
                options,
                current_scale_idx,
            )
            .disabled(!editable)
            .on_change(move |idx, _, cx| {
                if can_edit_settings(cx) {
                    Settings::set_preference(PreferenceEdit::UiScale(idx), cx);
                }
            })
            .into_any_element();
            general_rows.push(form_row(scale_label, control, None));

            general_rows.push(switch_row(
                ui::Switch::new("settings-system-title-bar", active.system_title_bar)
                    .size(SwitchSize::Sm)
                    .label(title_bar_label)
                    .disabled(!editable)
                    .on_change(move |checked, _, cx| {
                        if can_edit_settings(cx) {
                            Settings::set_preference(PreferenceEdit::SystemTitleBar(checked), cx);
                        }
                    }),
                true,
            ));

            let author_control = div()
                .w_full()
                .min_w_0()
                .on_action(cx.listener(|viewer, _: &field::CommitSearch, _, cx| {
                    viewer.sync_author_name(cx);
                    cx.stop_propagation();
                }))
                .child(
                    ui::text_field(
                        &page.author,
                        "settings-author",
                        t("settings.authorPlaceholder"),
                        cx,
                    )
                    .icon(Some("ph:user"))
                    .disabled(!editable),
                )
                .into_any_element();
            general_rows.push(form_row(author_label, author_control, Some(author_desc)));

            match default_app_status {
                crate::default_app::Status::Unknown => {}
                crate::default_app::Status::Default => {
                    let status_control = div()
                        .id("settings-default-app-status")
                        .debug_selector(|| "settings-default-app-status".to_owned())
                        .message(Voice::Status, default_app_already.clone())
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .text_color(theme.strong)
                        .whitespace_normal()
                        .child(default_app_already)
                        .into_any_element();
                    general_rows.push(form_row(
                        default_app_label,
                        status_control,
                        Some(default_app_desc),
                    ));
                }
                crate::default_app::Status::NotDefault => {
                    let busy = crate::default_app::is_setting(cx);
                    let btn = settings_button(
                        "settings-default-app-set",
                        default_app_set.clone(),
                        !busy,
                        theme,
                        &palette,
                        scale,
                    )
                    .when(!busy, |btn| {
                        btn.on_click(|_: &ClickEvent, _, cx| {
                            crate::default_app::request_make_default(cx);
                        })
                    })
                    .child(default_app_set);
                    let button_control = div().flex().items_center().child(btn).into_any_element();
                    general_rows.push(form_row(
                        default_app_label,
                        button_control,
                        Some(default_app_desc),
                    ));
                }
            }

            sections.push(section_band(
                "settings-section-general",
                general_title,
                general_rows,
            ));
        }

        // 2. Viewer Defaults
        let viewer_title = t("settings.viewerDefaults");
        let zoom_label = t("settings.defaultZoom");
        let view_mode_label = t("settings.defaultViewMode");
        let scroll_label = t("settings.defaultScrollMode");
        let remember_label = t("settings.rememberDocumentView");
        let color_label = t("settings.defaultAnnotationColor");
        let viewer_options = zoom_options(cx)
            .into_iter()
            .map(|option| option.label)
            .chain(view_mode_options(cx).into_iter().map(|option| option.label))
            .chain(
                scroll_mode_options(cx)
                    .into_iter()
                    .map(|option| option.label),
            )
            .collect::<Vec<_>>();
        let mut viewer_labels = vec![
            viewer_title.as_str(),
            &zoom_label,
            &view_mode_label,
            &scroll_label,
            &remember_label,
            &color_label,
        ];
        viewer_labels.extend(viewer_options.iter().map(AsRef::as_ref));
        if matches_query(&query, &viewer_labels) {
            let mut viewer_rows: Vec<AnyElement> = Vec::new();

            let control = ui::select(&page.zoom, "settings-default-zoom", zoom_label.clone(), cx)
                .disabled(!editable)
                .into_any_element();
            viewer_rows.push(form_row(zoom_label, control, None));

            let control = ui::select(
                &page.view_mode,
                "settings-default-view-mode",
                view_mode_label.clone(),
                cx,
            )
            .disabled(!editable)
            .into_any_element();
            viewer_rows.push(form_row(view_mode_label, control, None));

            let control = ui::select(
                &page.scroll_mode,
                "settings-default-scroll-mode",
                scroll_label.clone(),
                cx,
            )
            .disabled(!editable)
            .into_any_element();
            viewer_rows.push(form_row(scroll_label, control, None));

            viewer_rows.push(switch_row(
                ui::Switch::new("settings-remember-view", active.remember_view)
                    .size(SwitchSize::Sm)
                    .label(remember_label)
                    .disabled(!editable)
                    .on_change(move |checked, _, cx| {
                        if can_edit_settings(cx) {
                            Settings::set_preference(
                                PreferenceEdit::RememberDocumentView(checked),
                                cx,
                            );
                        }
                    }),
                true,
            ));

            let selected_ix = SWATCHES
                .iter()
                .position(|swatch| active.default_annotation_color.eq_ignore_ascii_case(swatch));
            let mut row = div()
                .id("settings-colors")
                .role(Role::RadioGroup)
                .aria_label(color_label.clone())
                .flex()
                .flex_wrap()
                .items_center()
                .min_h(px(tokens::CONTROL_HEIGHT_SM * scale))
                .gap(px(tokens::SPACE_3XL * scale))
                // Room for the focus ring, which the scroller would clip.
                .p(px(4.));
            for (ix, swatch) in SWATCHES.into_iter().enumerate() {
                let selected = selected_ix == Some(ix);
                let handle = page.swatches[ix]
                    .clone()
                    .tab_stop(ix == selected_ix.unwrap_or(0));
                let handles = page.swatches.clone();
                let hex_val = crate::shell::settings::parse_hex_rrggbb(swatch).unwrap_or(0);
                let name =
                    super::super::editor::color_name(swatch).map_or_else(|| swatch.to_owned(), t);
                let aria = t("settings.annotationColorLabel").replace("{color}", &name);
                let choose = move |ix: usize, cx: &mut App| {
                    if can_edit_settings(cx) {
                        Settings::set_preference(
                            PreferenceEdit::DefaultAnnotationColor(SWATCHES[ix].to_owned()),
                            cx,
                        );
                    }
                };
                let id = SharedString::from(format!("settings-color-{}", &swatch[1..]));
                let fill = Some(gpui::rgb(hex_val).into());
                let size = px(tokens::SPACE_16XL * scale);
                let theme = crate::shell::theme::Theme::new(settings.active.dark);
                row = row.child(
                    crate::ui::swatch::swatch(id, fill, selected, size, theme)
                        .role(Role::RadioButton)
                        .aria_label(aria)
                        .app_tooltip(name, "")
                        .aria_selected(selected)
                        .aria_toggled(if selected {
                            gpui::Toggled::True
                        } else {
                            gpui::Toggled::False
                        })
                        .track_focus(&handle)
                        .on_click(move |_: &ClickEvent, _, cx| choose(ix, cx))
                        .on_key_down(move |event: &KeyDownEvent, window, cx| {
                            let len = SWATCHES.len();
                            let next = match event.keystroke.key.as_str() {
                                "right" | "down" => (ix + 1) % len,
                                "left" | "up" => (ix + len - 1) % len,
                                "home" => 0,
                                "end" => len - 1,
                                _ => return,
                            };
                            cx.stop_propagation();
                            window.focus(&handles[next], cx);
                            choose(next, cx);
                        }),
                );
            }
            viewer_rows.push(form_row(color_label, row.into_any_element(), None));

            sections.push(section_band(
                "settings-section-viewer",
                viewer_title,
                viewer_rows,
            ));
        }

        // 3. Saving
        let save_title = t("settings.pdfSaveAs");
        let opt_label = t("settings.optimizePdfOnSaveAs");
        let opt_desc = t("settings.optimizePdfOnSaveAsDescription");
        let unenc_label = t("settings.warnBeforeUnprotectedSave");
        let unenc_desc = t("settings.warnBeforeUnprotectedSaveDescription");
        if matches_query(
            &query,
            &[
                &save_title,
                &opt_label,
                &opt_desc,
                &unenc_label,
                &unenc_desc,
            ],
        ) {
            let optimize = switch_with_help(
                ui::Switch::new("settings-optimize-save-as", active.optimize_pdf_on_save_as)
                    .size(SwitchSize::Sm)
                    .label(opt_label)
                    .disabled(!editable)
                    .on_change(move |checked, _, cx| {
                        if can_edit_settings(cx) {
                            Settings::set_preference(
                                PreferenceEdit::OptimizePdfOnSaveAs(checked),
                                cx,
                            );
                        }
                    }),
                opt_desc,
            );
            let unencrypted = switch_with_help(
                ui::Switch::new(
                    "settings-warn-unprotected-save",
                    !active.unprotected_silenced.original,
                )
                .size(SwitchSize::Sm)
                .label(unenc_label)
                .disabled(!editable)
                .on_change(move |checked, _, cx| {
                    if can_edit_settings(cx) {
                        Settings::set_preference(
                            PreferenceEdit::SuppressUnencryptedSaveNotice(!checked),
                            cx,
                        );
                    }
                }),
                unenc_desc,
            );
            sections.push(section_band(
                "settings-section-save",
                save_title,
                vec![optimize, unencrypted],
            ));
        }

        // 4. Pen Tablet
        let pen_title = t("settings.penTablet");
        let pen_mode_label = t("annotations.penTabletMode");
        let pen_mode_desc = t("annotations.penTabletModeHelp");
        if matches_query(&query, &[&pen_title, &pen_mode_label, &pen_mode_desc]) {
            let mode_row = switch_with_help(
                ui::Switch::new("settings-pen-tablet-mode", active.pen_tablet_mode)
                    .size(SwitchSize::Sm)
                    .label(pen_mode_label)
                    .disabled(!editable)
                    .on_change(move |checked, _, cx| {
                        if can_edit_settings(cx) {
                            Settings::set_preference(PreferenceEdit::PenTabletMode(checked), cx);
                        }
                    }),
                pen_mode_desc,
            );
            sections.push(section_band(
                "settings-section-pen",
                pen_title,
                vec![mode_row],
            ));
        }

        // 5. Performance
        let perf_title = t("settings.performance");
        let perf_intro = t("settings.performanceDescription");
        let perf_label = t("settings.performanceMode");
        let perf_desc = t("settings.performanceModeDescription");
        let mem_label = t("settings.tabMemoryPolicy");
        let mem_desc = t("settings.tabMemoryPolicyDescription");
        let mem_options = tab_memory_options(cx);
        let mut perf_labels = vec![
            perf_title.as_str(),
            &perf_intro,
            &perf_label,
            &perf_desc,
            &mem_label,
            &mem_desc,
        ];
        perf_labels.extend(mem_options.iter().map(|option| option.label.as_ref()));
        if matches_query(&query, &perf_labels) {
            let memory = ui::select(
                &page.tab_memory,
                "settings-tab-memory",
                mem_label.clone(),
                cx,
            )
            .disabled(!editable)
            .into_any_element();
            let control = ui::select(
                &page.performance_mode,
                "settings-performance-mode",
                perf_label.clone(),
                cx,
            )
            .disabled(!editable)
            .into_any_element();
            sections.push(section_band(
                "settings-section-performance",
                perf_title,
                vec![
                    div()
                        .text_size(px(tokens::TEXT_SIZE_KICKER * scale))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(perf_intro)
                        .into_any_element(),
                    form_row(perf_label, control, Some(perf_desc)),
                    form_row(mem_label, memory, Some(mem_desc)),
                ],
            ));
        }

        // Privacy (Stable's Settings privacy section). Each switch shows where its data is sent.
        #[cfg(test)]
        let (product, reports) = (
            page.product_override
                .unwrap_or_else(crate::version::product_name),
            page.reports_override,
        );
        #[cfg(not(test))]
        let (product, reports) = (crate::version::product_name(), crate::crash_report::sends());
        let counts = crate::assistant::usage::counts(product);
        let privacy_title = t("settings.privacy");
        let reports_label = t("settings.clientDiagnostics");
        let reports_desc = t("settings.clientDiagnosticsDescription");
        let usage_label = t("settings.usageCount");
        let usage_desc = t("settings.usageCountDescription");
        let policy_label = t("settings.clientDiagnosticsPrivacyNotice");
        let mut privacy_text = vec![privacy_title.as_str(), policy_label.as_str()];
        if reports {
            privacy_text.extend([reports_label.as_str(), reports_desc.as_str()]);
        }
        if counts {
            privacy_text.extend([usage_label.as_str(), usage_desc.as_str()]);
        }
        if (reports || counts) && matches_query(&query, &privacy_text) {
            let mut rows = Vec::new();
            if reports {
                rows.push(switch_with_help(
                    ui::Switch::new(
                        "settings-error-reports",
                        active.error_reports == Consent::Granted,
                    )
                    .size(SwitchSize::Sm)
                    .label(reports_label)
                    .disabled(!editable)
                    .on_change(move |checked, _, cx| {
                        if can_edit_settings(cx) {
                            let consent = if checked {
                                Consent::Granted
                            } else {
                                Consent::Denied
                            };
                            Settings::set_preference(PreferenceEdit::ErrorReports(consent), cx);
                        }
                    }),
                    reports_desc,
                ));
            }
            if counts {
                rows.push(switch_with_help(
                    ui::Switch::new("settings-usage-count", active.usage_count)
                        .size(SwitchSize::Sm)
                        .label(usage_label)
                        .disabled(!editable)
                        .on_change(move |checked, _, cx| {
                            if can_edit_settings(cx) {
                                Settings::set_preference(PreferenceEdit::UsageCount(checked), cx);
                            }
                        }),
                    usage_desc,
                ));
            }
            rows.push(
                div()
                    .flex()
                    .child(
                        link("settings-privacy-policy", policy_label)
                            .on_click(|_, _, cx| cx.open_url(PRIVACY_URL)),
                    )
                    .into_any_element(),
            );
            sections.push(section_band(
                "settings-section-privacy",
                privacy_title,
                rows,
            ));
        }

        // Keyboard Shortcuts (Stable's `SettingsShortcutsPanel.vue`): collapsed
        // by default behind Track H's `ui::Disclosure`, auto-expanded when the
        // user filters Settings by query.
        let keys_title = t("settings.shortcuts");
        let keys_desc = t("settings.shortcutsDescription");
        let matched_shortcuts: Vec<(&'static str, String, Vec<String>)> = shortcut_reference(cx)
            .into_iter()
            .filter_map(|(key, keys)| {
                let label = t(key);
                let mut haystacks = vec![keys_title.as_str(), &keys_desc, &label];
                haystacks.extend(keys.iter().map(String::as_str));
                matches_query(&query, &haystacks).then_some((key, label, keys))
            })
            .collect();
        if !matched_shortcuts.is_empty() {
            let expanded = page.shortcuts_open || !query.is_empty();
            let viewer_handle = cx.entity();
            let disclosure = ui::Disclosure::new(
                "settings-shortcuts-disclosure",
                keys_title,
                expanded,
                move |next, _, cx| {
                    viewer_handle.update(cx, |viewer, cx| {
                        if let Some(page) = viewer.controls.settings_page.as_mut() {
                            page.shortcuts_open = next;
                            cx.notify();
                        }
                    });
                },
            )
            .full_width(false)
            .heading_font(display_font)
            .child(shortcuts_content(
                keys_desc,
                matched_shortcuts,
                ui::mono_font(cx),
                theme,
                palette,
                scale,
            ));
            // Each section is one child of the scrolled column.
            if page.show_shortcuts.take() {
                page.scroll.scroll_to_top_of_item(sections.len());
            }
            sections.push(
                div()
                    .id("settings-section-shortcuts")
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(tokens::CONTENT_WIDTH_LG * scale))
                    .py(px(tokens::SPACE_15XL * scale))
                    .child(disclosure)
                    .into_any_element(),
            );
        }

        // 6. Updates (direct distribution builds only; matches SettingsUpdatesPanel.vue)
        let updates_title = t("settings.updates");
        let check_updates_label = t("settings.checkForUpdates");
        let nightly = update::nightly_choice(cx);
        if update::supported(cx)
            && matches_query(
                &query,
                &[
                    &updates_title,
                    &check_updates_label,
                    &t("updates.channel"),
                    &nightly.map(|_| t("updates.getNightly")).unwrap_or_default(),
                ],
            )
        {
            let offer = update::offer(cx);
            let checking = update::is_checking(cx);
            let downloading = update::is_downloading(cx);
            let panel_status = update::panel_status(cx);
            let mut update_rows: Vec<AnyElement> = Vec::new();
            update_rows.push(
                div()
                    .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                    .text_color(theme.muted)
                    .child(t("about.version").replace("{version}", evb_updater::APP_VERSION))
                    .into_any_element(),
            );
            // Stable two-row rhythm: a status line (min 1 line tall), then actions or progress.
            let status_color = if panel_status.as_ref().is_some_and(|s| s.error) {
                theme.warning
            } else {
                theme.muted
            };
            let mut status_row = div()
                .id("settings-updates-status")
                .min_h(px(18. * scale))
                .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                .text_color(status_color)
                .whitespace_normal();
            let mut status_detail = None;
            if let Some(status) = panel_status {
                // The status bar and the update toast speak this.
                status_row = status_row
                    .message(Voice::Quiet, status.text.clone())
                    .child(status.text);
                status_detail = status.detail;
            }
            update_rows.push(status_row.into_any_element());
            if let Some(detail) = status_detail {
                update_rows.push(
                    super::view::update_details("settings-updates-details", detail, cx)
                        .into_any_element(),
                );
            }

            let palette = crate::ui::contrast::palette(active.dark);
            let primary_fg: gpui::Hsla = gpui::rgba(palette.primary_fg).into();
            let primary_hover: gpui::Hsla = gpui::rgba(palette.primary_hover).into();
            let action_btn = |id: &'static str,
                              label: String,
                              primary: bool,
                              enabled: bool,
                              command: update::Command| {
                let mut btn = if primary {
                    let b = div()
                        .id(id)
                        .debug_selector(move || id.to_owned())
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .flex()
                        .items_center()
                        .min_h(px(tokens::CONTROL_HEIGHT_SM * scale))
                        .px(px(tokens::SPACE_9XL * scale))
                        .py(px(tokens::SPACE_XS * scale))
                        .rounded(px(tokens::CONTROL_RADIUS))
                        .bg(theme.primary)
                        .border_1()
                        .border_color(theme.primary)
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(primary_fg);
                    if enabled {
                        b.keyboard_control(theme)
                            .hover(move |s| s.bg(primary_hover).border_color(primary_hover))
                            .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                    } else {
                        b.opacity(tokens::OPACITY_DISABLED)
                            .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                    }
                } else {
                    settings_button(id, label.clone(), enabled, theme, &palette, scale)
                }
                .child(label);
                if enabled {
                    let shown = update::offer_frame(cx);
                    btn = btn.on_click(move |_: &ClickEvent, _, cx| {
                        update::perform_shown(command, &shown, cx);
                    });
                }
                btn.into_any_element()
            };

            let mut actions = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::SPACE_MD * scale));
            if downloading {
                let fraction = update::progress(cx)
                    .flatten()
                    .map(|p| (f32::from(p) / 100.0).clamp(0.0, 1.0));
                actions = actions.child(
                    div().w_full().max_w(px(320. * scale)).child(
                        ui::ProgressBar::new("settings-updates-progress", updates_title.clone())
                            .value(fraction),
                    ),
                );
                if update::Command::Cancel.enabled(cx) {
                    actions = actions.child(action_btn(
                        "settings-updates-cancel",
                        t("common.cancel"),
                        false,
                        true,
                        update::Command::Cancel,
                    ));
                }
            } else if update::Command::Install.enabled(cx) {
                actions = actions
                    .child(action_btn(
                        "settings-updates-install",
                        t(update::Command::Install.label(cx)),
                        true,
                        true,
                        update::Command::Install,
                    ))
                    .children(update::second_offer(cx).map(|other| {
                        action_btn(
                            "settings-updates-other-way",
                            t(other.label(cx)),
                            false,
                            other.enabled(cx),
                            other,
                        )
                    }))
                    .child(action_btn(
                        "settings-updates-skip",
                        t("updates.skipAction"),
                        false,
                        update::Command::Skip.enabled(cx),
                        update::Command::Skip,
                    ))
                    .child(action_btn(
                        "settings-updates-defer",
                        t("updates.deferAction"),
                        false,
                        update::Command::Defer.enabled(cx),
                        update::Command::Defer,
                    ));
            } else if offer.enabled(cx) {
                actions = actions
                    .child(action_btn(
                        "settings-updates-download",
                        t(offer.label(cx)),
                        true,
                        true,
                        offer,
                    ))
                    .children(update::second_offer(cx).map(|other| {
                        action_btn(
                            "settings-updates-other-way",
                            t(other.label(cx)),
                            false,
                            other.enabled(cx),
                            other,
                        )
                    }))
                    .child(action_btn(
                        "settings-updates-skip",
                        t("updates.skipAction"),
                        false,
                        update::Command::Skip.enabled(cx),
                        update::Command::Skip,
                    ))
                    .child(action_btn(
                        "settings-updates-defer",
                        t("updates.deferAction"),
                        false,
                        update::Command::Defer.enabled(cx),
                        update::Command::Defer,
                    ));
            } else if update::held(cx) {
                actions = actions.child(action_btn(
                    "settings-updates-cancel",
                    t("common.cancel"),
                    false,
                    update::Command::Cancel.enabled(cx),
                    update::Command::Cancel,
                ));
            } else {
                // A click during an automatic check turns it into the user's.
                let enabled = update::Command::Check.enabled(cx);
                let label = if checking && !enabled {
                    t("updates.checkingAction")
                } else {
                    check_updates_label
                };
                actions = actions.child(action_btn(
                    "settings-check-updates",
                    label,
                    false,
                    enabled,
                    update::Command::Check,
                ));
            }
            update_rows.push(actions.into_any_element());
            if let Some(on) = nightly {
                update_rows.push(switch_row(
                    ui::Switch::new("settings-get-nightly", on)
                        .size(SwitchSize::Sm)
                        .label(t("updates.getNightly"))
                        .description(t("updates.channelHelp"))
                        .disabled(!update::can_choose(cx))
                        .on_change(|on, _, cx| update::choose_nightly(on, cx)),
                    false,
                ));
            }

            sections.push(section_band(
                "settings-section-updates",
                updates_title,
                update_rows,
            ));
        }

        // 7. EVB Assistant & External MCP
        let assistant_layout = settings_assistant::AssistantSectionLayout {
            theme,
            scale,
            editable,
            main_width: layout.main_width,
            two_col,
            display_font,
        };
        let assistant_sections =
            settings_assistant::render_sections(&page.assistant, &query, assistant_layout, cx);
        if !assistant_sections.is_empty() && page.show_assistant.take() {
            page.scroll.scroll_to_top_of_item(sections.len());
        }
        sections.extend(assistant_sections);

        // 8. About (Stable `SettingsContent.vue`: version + Nightly badge +
        // description and "Open About and Acknowledgements →" button).
        let about_title = t("settings.aboutTitle");
        let about_desc = t("settings.aboutDescription");
        let open_about_label = t("settings.openAbout");
        let nightly_label = t("updates.nightly");
        let legal_title = t("about.legalHeading");
        let license_label = t("about.licenseLinkLabel");
        let notices_label = t("about.thirdPartyNoticesLinkLabel");
        let policy_label = t("about.privacyPolicyLinkLabel");
        let mut about_haystacks = vec![
            about_title.as_str(),
            &about_desc,
            &open_about_label,
            evb_updater::APP_VERSION,
            &legal_title,
            &license_label,
            &notices_label,
            &policy_label,
        ];
        if is_nightly {
            about_haystacks.push(&nightly_label);
        }
        if matches_query(&query, &about_haystacks) {
            let version_row = div()
                .id("settings-about-version")
                .debug_selector(|| "settings-about-version".into())
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::SPACE_SM * scale))
                .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                .child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(t("about.version").replace("{version}", evb_updater::APP_VERSION)),
                )
                .when(is_nightly, |row| {
                    row.child(
                        div()
                            .id("settings-about-nightly-badge")
                            .debug_selector(|| "settings-about-nightly-badge".into())
                            .child(
                                ui::Badge::new(nightly_label)
                                    .tone(ui::BadgeTone::Primary)
                                    .variant(ui::BadgeVariant::Subtle)
                                    .size(ui::BadgeSize::Xs),
                            ),
                    )
                });
            let open_about_btn = settings_button(
                "settings-open-about",
                open_about_label.clone(),
                true,
                theme,
                &palette,
                scale,
            )
            .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                viewer.show_acknowledgements(AboutFrom::Settings, cx);
            }))
            .child(open_about_label)
            .child(
                svg()
                    .path("ph:arrow-right")
                    .size(px(tokens::CONTROL_ICON_SM * scale))
                    .flex_none()
                    .text_color(theme.text),
            );
            sections.push(section_band(
                "settings-section-about",
                about_title,
                vec![
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(tokens::SPACE_9XL * scale))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(tokens::SPACE_SM * scale))
                                .child(version_row)
                                .child(
                                    div()
                                        .id("settings-about-description")
                                        .debug_selector(|| "settings-about-description".into())
                                        .line_height(relative(tokens::LINE_HEIGHT_TEXT))
                                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                                        .text_color(theme.muted)
                                        .child(about_desc),
                                ),
                        )
                        .child(div().flex().child(open_about_btn))
                        .into_any_element(),
                ],
            ));
        }

        let search_band = div()
            .id("settings-filter")
            .debug_selector(|| "settings-filter".into())
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .pt(px(tokens::SPACE_SM * scale))
            .pb(px(tokens::SPACE_9XL * scale))
            .bg(start_bg(active.dark))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .w_full()
                    .max_w(px(tokens::CONTENT_WIDTH_SM * scale))
                    .child(
                        ui::search_field(
                            &page.search,
                            "settings-search",
                            t("settings.search"),
                            t("search.clearSearchLabel"),
                            cx,
                        )
                        .icon_size(tokens::TOOLBAR_ICON_SIZE),
                    ),
            );

        let page_scrolls = self.settings_page_scrolls(window, scale);
        if crate::app_log::interactions_enabled() {
            // Compare the thumb's logical travel with motion along its track.
            let range = page.scroll.max_offset().y;
            let bounds = page.scroll.bounds();
            let mouse = window.mouse_position();
            let bucket = |share: f32| (share.clamp(0., 1.) * 20.).round() as u8 * 5;
            if range > px(0.) && bounds.size.height > px(0.) {
                let offset = bucket(-page.scroll.offset().y / range);
                let pointer = (bounds.contains(&mouse)
                    && mouse.x >= bounds.right() - px(20. * scale))
                .then(|| bucket((mouse.y - bounds.top()) / bounds.size.height));
                let now = Some((offset, pointer, page_scrolls));
                if page.observed_scroll.replace(now) != now {
                    crate::app_log::interaction(|| crate::app_log::Event::SettingsScroll {
                        view: cx.entity_id().as_u64(),
                        whole_page: page_scrolls,
                        offset_pct: offset,
                        pointer_on_rail_pct: pointer,
                        range_px: f32::from(range) as u32,
                    });
                }
            }
        }
        let mut bands = if page_scrolls {
            div().id("settings-grid").flex().flex_col().flex_none()
        } else {
            ui::focus_ring_scroll_y("settings-grid", scale)
                .flex_1()
                .track_scroll(&page.scroll)
        }
        .debug_selector(|| "settings-grid".into());

        if sections.is_empty() {
            bands = bands.child(
                div()
                    .id("settings-no-results")
                    .message(Voice::Status, t("searchResults.noResults"))
                    .pt(px(tokens::SPACE_12XL * scale))
                    .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                    .text_color(theme.muted)
                    .child(t("searchResults.noResults")),
            );
        } else {
            for (index, section) in sections.into_iter().enumerate() {
                bands = bands.child(
                    div()
                        .w_full()
                        .when(index > 0, |d| d.border_t_1().border_color(theme.border))
                        .child(section),
                );
            }
        }

        let main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .on_action(cx.listener(|viewer, _: &field::CancelSearch, window, cx| {
                let had_text = viewer
                    .controls
                    .settings_page
                    .as_ref()
                    .is_some_and(|p| !p.search.read(cx).text(cx).is_empty());
                if had_text {
                    if let Some(page) = &viewer.controls.settings_page {
                        page.search.update(cx, |s, cx| s.clear(window, cx));
                    }
                    cx.notify();
                } else {
                    viewer.close_settings_page(window, cx);
                }
                cx.stop_propagation();
            }))
            .child(search_band)
            .map(|main| {
                if page_scrolls {
                    main.child(bands)
                } else {
                    // The bar sits beside the scroll area: as its child it would scroll away. The
                    // frame takes over the bleed, so the bar keeps the area's right edge.
                    let bleed = ui::focus_ring_bleed(scale);
                    let frame = div().relative().flex().flex_col().flex_1().min_h_0();
                    main.child(ui::vertical_scrollbar(
                        frame.mx(-bleed).child(bands.mx_0()),
                        &page.scroll,
                    ))
                }
            })
            .into_any_element();

        let modal = settings_assistant::render_modal(&page.assistant, assistant_layout, cx);
        let shell = self.start_shell(StartRailSection::Settings, main, window, cx);
        match modal {
            Some(modal) => div()
                .absolute()
                .inset_0()
                .child(shell)
                .child(modal)
                .into_any_element(),
            None => shell,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::catalog::Strings;

    #[test]
    fn settings_query_filter_matches_case_insensitively() {
        assert!(matches_query("", &["Theme"]));
        assert!(matches_query("   ", &["Theme"]));
        assert!(matches_query("dark", &["Theme", "Dark", "Light"]));
        assert!(matches_query("TABS", &["Background Tabs"]));
        assert!(!matches_query("whiteboard", &["Theme", "Language"]));
    }

    #[test]
    fn settings_query_ignores_accents_and_matches_words_in_any_order() {
        assert!(matches_query("theme", &["Thème"]));
        assert!(matches_query("francais", &["Langue", "Français"]));
        assert!(matches_query("Thème", &["theme"]));
        assert!(matches_query(
            "size comfortable",
            &["Interface Size", "Comfortable"]
        ));
        assert!(!matches_query(
            "size dark",
            &["Interface Size", "Comfortable"]
        ));
    }

    #[gpui::test]
    fn shortcut_reference_lists_the_bound_keys(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::field::install(cx);
            crate::shell::commands::bind_keys(cx);
            let rows = shortcut_reference(cx);
            let keys = |label: &str| {
                rows.iter()
                    .find(|(key, _)| *key == label)
                    .map(|(_, keys)| keys.join("+"))
            };
            let primary = if cfg!(target_os = "macos") {
                "⌘"
            } else {
                "Ctrl"
            };
            assert_eq!(keys("menu.paste"), Some(format!("{primary}+V")));
            let open =
                crate::shell::commands::Action::Reader(crate::shell::catalog::Command::OpenFile)
                    .descriptor()
                    .1;
            assert_eq!(keys(open), Some(format!("{primary}+O")));
            let mut labels: Vec<_> = rows.iter().map(|(label, _)| *label).collect();
            labels.sort_unstable();
            labels.dedup();
            assert_eq!(labels.len(), rows.len(), "one row per command");
            let order: Vec<&str> = rows.iter().take(4).map(|(label, _)| *label).collect();
            assert_eq!(
                order,
                vec![
                    "toolbar.openPdf",
                    "toolbar.save",
                    "toolbar.saveAs",
                    "documentSourceSidebar.searchPlaceholder",
                ],
                "shortcuts must start in Stable's document-first order"
            );
        });
    }

    #[test]
    fn packaged_notices_sit_in_the_installation_resources() {
        let (executable, expected) = if cfg!(target_os = "macos") {
            (
                "/a/App.app/Contents/MacOS/viewer",
                "/a/App.app/Contents/Resources/THIRD-PARTY-NOTICES.txt",
            )
        } else {
            ("/a/app/viewer", "/a/app/resources/THIRD-PARTY-NOTICES.txt")
        };
        assert_eq!(
            packaged_notices(Path::new(executable)),
            Some(PathBuf::from(expected))
        );
    }

    #[test]
    fn start_layout_matches_stable_rail_and_column_breakpoints() {
        // 1024px macOS reference window: side rail + two-column settings rows.
        let mac = start_layout(1024.0, 1.0);
        assert!(mac.side_rail);
        assert!(mac.two_column_rows);

        // The 880 px breakpoint is inclusive and measured inside the pane padding.
        assert!(!start_layout(800.0, 0.90).side_rail);
        let narrow = start_layout(900.0, 1.0);
        assert!(!narrow.side_rail);
        assert!(narrow.two_column_rows);
        assert!(!start_layout(912.0, 1.0).side_rail);
        assert!(start_layout(913.0, 1.0).side_rail);
        assert!(start_layout(1280.0, 1.0).side_rail);
        assert!(start_layout(1024.0, 1.25).side_rail);

        // At 800 px the top row leaves room for two settings columns.
        let medium = start_layout(800.0, 1.0);
        assert!(!medium.side_rail);
        assert!(medium.two_column_rows);

        // 500px narrow window: rail collapsed and settings rows stack to 1 column.
        let narrow = start_layout(500.0, 1.0);
        assert!(!narrow.side_rail);
        assert!(!narrow.two_column_rows);
    }

    #[gpui::test]
    fn settings_page_opens_renders_and_closes_back_to_start_page(cx: &mut gpui::TestAppContext) {
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            // Reset to an empty tab so the unified Start page shell renders.
            viewer.document = None;
            viewer.status = crate::viewport::Status::Empty;
            assert!(!viewer.is_settings_page());
            assert!(viewer.overlay(window, cx).is_some());

            // Opening Settings renders the settings shell and focuses search.
            viewer.open_settings_page(window, cx);
            assert!(viewer.is_settings_page());
            assert!(viewer.overlay(window, cx).is_some());

            // SearchField updates and clears cleanly; Escape closes back to Start page.
            let search = viewer
                .controls
                .settings_page
                .as_ref()
                .unwrap()
                .search
                .clone();
            search.update(cx, |s, cx| s.set_text("dark", window, cx));
            assert_eq!(search.read(cx).text(cx), "dark");
            search.update(cx, |s, cx| s.clear(window, cx));
            assert_eq!(search.read(cx).text(cx), "");

            // Select entities sync when Settings changes externally.
            let language = viewer
                .controls
                .settings_page
                .as_ref()
                .unwrap()
                .language
                .clone();
            let view_mode = viewer
                .controls
                .settings_page
                .as_ref()
                .unwrap()
                .view_mode
                .clone();
            Settings::set_preference(PreferenceEdit::Locale(3), cx);
            Settings::set_preference(PreferenceEdit::DefaultViewMode(ViewMode::Facing), cx);
            if let Some(page) = viewer.controls.settings_page.as_mut() {
                page.sync_from_settings(cx);
            }
            assert_eq!(language.read(cx).selected(), Some(&3));
            assert_eq!(view_mode.read(cx).selected(), Some(&ViewMode::Facing));

            let esc = gpui::KeyDownEvent {
                keystroke: gpui::Keystroke::parse("escape").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            viewer.on_key(&esc, window, cx);
            assert!(
                !viewer.is_settings_page(),
                "Escape on Settings closes back to Start page"
            );
            assert!(
                viewer.overlay(window, cx).is_some(),
                "closing Settings returns to the unified Start page shell"
            );
        });
    }

    fn open_on_empty_tab(view: &Entity<Viewer>, cx: &mut gpui::VisualTestContext) {
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.document = None;
                viewer.status = crate::viewport::Status::Empty;
                viewer.open_settings_page(window, cx);
            })
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn an_ime_preedit_is_not_saved_as_the_author_name(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler as _;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("author-ime", cx);
        open_on_empty_tab(&view, cx);
        let author = cx.update(|_, cx| {
            let page = view.read(cx).controls.settings_page.as_ref();
            page.unwrap().author.clone()
        });
        cx.update(|window, cx| {
            author.update(cx, |field, cx| {
                field.select_everything(window, cx);
                field.replace_text_in_range(None, "Ada", window, cx);
            })
        });
        let saved = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| cx.global::<Settings>().active.author_name.clone())
        };
        assert_eq!(saved(cx), "Ada");
        cx.update(|window, cx| {
            author.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "ni", None, window, cx);
            })
        });
        assert_eq!(saved(cx), "Ada", "a preedit is provisional");
        cx.update(|window, cx| {
            author.update(cx, |field, cx| {
                field.replace_text_in_range(None, "\u{4f60}", window, cx);
            })
        });
        assert_eq!(saved(cx), "Ada\u{4f60}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn save_log_respects_the_provider_confirmation(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("provider-save-log", cx);
        let profile = tempfile::tempdir().unwrap();
        cx.update(|_, cx| {
            crate::assistant::runtime::install_with(
                Some(profile.path().to_owned()),
                false,
                Vec::new(),
                cx,
            )
        });
        open_on_empty_tab(&view, cx);
        cx.simulate_input("codex");
        cx.run_until_parked();
        view.update_in(cx, |viewer, window, cx| {
            let assistant = viewer
                .controls
                .settings_page
                .as_ref()
                .unwrap()
                .assistant
                .clone();
            assistant.update(cx, |state, cx| state.confirm_remove(window, cx));
            assert!(assistant.read(cx).modal.is_some());
            viewer.open_save_log_dialog(window, cx);
            assert_eq!(viewer.dialog_kind(), None);
            assert!(viewer.menu_focus(window, cx).0.modal);
            assistant.update(cx, |state, cx| state.close_modal(window, cx));
            assert!(!viewer.menu_focus(window, cx).0.modal);
            viewer.open_save_log_dialog(window, cx);
            assert_eq!(viewer.dialog_kind(), Some("save-log"));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_click_on_a_provider_setting_keeps_the_keyboard_there(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("provider-focus", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(800.)));
        let profile = tempfile::tempdir().unwrap();
        cx.update(|_, cx| {
            crate::assistant::runtime::install_with(
                Some(profile.path().to_owned()),
                false,
                Vec::new(),
                cx,
            )
        });
        open_on_empty_tab(&view, cx);
        cx.simulate_input("codex");
        cx.run_until_parked();
        let bounds = cx.debug_bounds("settings-display-name").unwrap();
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.simulate_input("X");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let names: Vec<String> = cx.update(|_, cx| {
            let assistant = cx.global::<crate::assistant::runtime::Assistant>();
            let list = assistant.instances.as_ref().unwrap();
            list.iter().map(|i| i.label()).collect()
        });
        assert!(names[0].contains('X'), "{names:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn start_shell_keeps_stables_outer_padding(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("start-padding", cx);
        cx.simulate_resize(gpui::size(px(1024.), px(684.)));
        open_on_empty_tab(&view, cx);
        let rail = cx.debug_bounds("start-rail").unwrap();
        let top = tokens::TOOLBAR_ROW_HEIGHT.round();
        // `.empty-state` adds 32px 16px, then `.start-shell` pads by 2vw.
        assert!(
            (f32::from(rail.left()) - (16. + 20.48)).abs() < 1.,
            "{rail:?}"
        );
        assert!(
            (f32::from(rail.top()) - (top + 32. + tokens::SPACE_10XL)).abs() < 1.,
            "{rail:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// In the smallest window at the largest size the rail and the search box fill the pane. The
    /// interface size, which would mend that, has to stay in reach.
    #[gpui::test]
    fn a_short_window_scrolls_to_every_setting(cx: &mut gpui::TestAppContext) {
        use crate::shell::settings::PreferenceEdit;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("settings-short", cx);
        cx.update(|_, cx| Settings::set_preference(PreferenceEdit::UiScale(4), cx));
        cx.simulate_resize(gpui::size(px(480.), px(320.)));
        open_on_empty_tab(&view, cx);
        let page = cx.debug_bounds("settings-page").unwrap();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.controls.settings_page.as_ref().unwrap();
                assert!(page.scroll.max_offset().y > px(320.));
                page.scroll.set_offset(gpui::point(px(0.), px(-300.)));
                cx.notify();
            });
        });
        cx.run_until_parked();
        let general = cx.debug_bounds("settings-section-general").unwrap();
        let seen = general.intersect(&page).size.height;
        assert!(seen > px(100.), "{general:?} in {page:?}");
        // Given room again, the search box stands still above a scrolling list.
        cx.simulate_resize(gpui::size(px(1024.), px(760.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-scroll").is_none());
        let grid = cx.debug_bounds("settings-grid").unwrap();
        assert!(grid.bottom() <= px(760.), "{grid:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The scrollbar stays beside the settings while its thumb is dragged, in a tall window (the
    /// list scrolls) and in a short one (the whole page does).
    #[gpui::test]
    fn the_thumb_follows_the_pointer_through_the_settings(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("settings-thumb", cx);
        let none = gpui::Modifiers::none();
        for (window_size, area) in [
            (gpui::size(px(1024.), px(760.)), "settings-grid"),
            (gpui::size(px(480.), px(320.)), "settings-scroll"),
        ] {
            cx.simulate_resize(window_size);
            open_on_empty_tab(&view, cx);
            let scroll = cx.read(|cx| {
                let page = view.read(cx).controls.settings_page.as_ref().unwrap();
                page.scroll.clone()
            });
            scroll.set_offset(gpui::point(px(0.), px(0.)));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let bounds = cx.debug_bounds(area).unwrap();
            let end = scroll.max_offset().y;
            assert!(end > px(100.), "{area}: {end:?}");
            let shown = f32::from(bounds.size.height);
            // The library's thumb is never shorter than 48 px.
            let free = shown - (shown * shown / (shown + f32::from(end))).max(48.0);
            // Inside the thumb, whether or not the area bleeds out for a focus ring.
            let x = bounds.right() - px(9.);
            let at = |share: f32| gpui::point(x, bounds.top() + px(12.0 + free * share));
            cx.simulate_mouse_move(at(0.0), None::<gpui::MouseButton>, none);
            cx.simulate_mouse_down(at(0.0), gpui::MouseButton::Left, none);
            for share in [0.05, 0.25, 0.5, 0.75, 1.0, 0.6, 0.3, 0.0, 0.4] {
                cx.simulate_mouse_move(at(share), gpui::MouseButton::Left, none);
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(20));
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                let moved = -scroll.offset().y / end;
                assert!((moved - share).abs() < 0.06, "{area}: {moved} at {share}");
            }
            cx.simulate_mouse_up(at(0.4), gpui::MouseButton::Left, none);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Switching between the start pages must not move the page sideways, whichever of them scrolls.
    #[gpui::test]
    fn wide_start_pages_share_one_centered_column(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("start-center", cx);
        let file = dir.join("one.pdf");
        std::fs::write(&file, b"%PDF-1.4\n").unwrap();
        cx.simulate_scale_factor_change(2.0);
        cx.simulate_resize(gpui::size(px(1800.), px(1000.)));
        open_on_empty_tab(&view, cx);
        let settings = cx.debug_bounds("start-rail").unwrap();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![file], cx);
            });
        });
        cx.run_until_parked();
        let combine = cx.debug_bounds("start-rail").unwrap();
        assert_eq!(combine.left(), settings.left());
        assert!(
            combine.left() > px((1800. - START_SHELL_MAX_WIDTH) / 2.),
            "{combine:?}"
        );
        let workbench = cx.debug_bounds("combine-workbench").unwrap();
        let (left, right) = (combine.left(), px(1800.) - workbench.right());
        assert!((left - right).abs() < px(1.), "{left:?} {right:?}");
        // One file fits, so its list has nothing to scroll.
        view.read_with(cx, |viewer, _| {
            let page = viewer.controls.combine_page.as_ref().unwrap();
            assert_eq!(page.list_overflow(), px(0.));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn one_combined_file_never_scrolls_in_a_small_window(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("combine-small", cx);
        let file = dir.join("one.pdf");
        std::fs::write(&file, b"%PDF-1.4\n").unwrap();
        cx.simulate_resize(gpui::size(px(760.), px(460.)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_combine_page(window, cx);
                viewer.combine_add_paths(vec![file], cx);
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, _| {
            let page = viewer.controls.combine_page.as_ref().unwrap();
            assert_eq!(page.list_overflow(), px(0.));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn settings_side_rail_grows_for_long_localized_labels(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("rail-width", cx);
        cx.simulate_resize(gpui::size(px(1200.), px(900.)));
        open_on_empty_tab(&view, cx);

        let de = LANGUAGES
            .iter()
            .position(|(code, _)| *code == "de")
            .expect("German locale");
        cx.update(|window, cx| {
            Settings::set_preference(PreferenceEdit::Locale(de), cx);
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        let rail = cx.debug_bounds("start-rail").expect("start-rail");
        assert!(
            rail.size.width > px(START_RAIL_WIDTH),
            "German side rail must grow beyond {START_RAIL_WIDTH} px so long names fit: {rail:?}"
        );
        assert!(
            rail.size.width <= px(START_RAIL_MAX_WIDTH + 1.0),
            "side rail must stay within its max width: {rail:?}"
        );
        for (id, key) in [
            ("start-rail-recent-label", "emptyState.recentFiles"),
            ("start-rail-combine-label", "dialogs.combineFiles"),
            ("start-rail-settings-label", "toolbar.settings"),
        ] {
            let box_w = cx
                .debug_bounds(id)
                .unwrap_or_else(|| panic!("{id} missing"))
                .size
                .width;
            cx.update(|window, cx| {
                let scale = cx.global::<Settings>().active.scale();
                let style = gpui::TextStyle {
                    font_family: crate::ui::FONT.into(),
                    font_weight: FontWeight::SEMIBOLD,
                    ..Default::default()
                };
                let label = text(cx, key);
                let run = style.to_run(label.len());
                let needed = window
                    .text_system()
                    .shape_line(
                        SharedString::from(label.clone()),
                        px(tokens::TEXT_SIZE_UI * scale),
                        &[run],
                        None,
                    )
                    .width;
                assert!(
                    box_w + px(0.5) >= needed,
                    "rail item {id} ({label:?}) clipped: box={box_w:?} < needed={needed:?}"
                );
            });
        }

        // Switching between Settings and Combine keeps the exact same rail width.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.open_combine_page(window, cx));
        });
        cx.run_until_parked();
        let combine_rail = cx.debug_bounds("start-rail").expect("combine start-rail");
        assert_eq!(combine_rail.size.width, rail.size.width);

        // Two-column Settings layout still holds at 1024 px with a wider rail.
        let layout_1024 = start_layout_with_rail(1024.0, 1.0, 320.0);
        assert!(layout_1024.side_rail && layout_1024.two_column_rows);
        assert_eq!(layout_1024.rail_width, 320.0);

        // Single-column high-DPI side-rail viewports must allow rail growth instead of
        // freezing at `240 * scale`.
        let hidpi_1024 = start_layout_with_rail(1024.0, 1.25, 420.0);
        assert!(hidpi_1024.side_rail && !hidpi_1024.two_column_rows);
        assert!(
            hidpi_1024.rail_width > START_RAIL_WIDTH * 1.25,
            "1024 @ 1.25x must allow rail growth: {hidpi_1024:?}"
        );
        assert!(hidpi_1024.main_width >= SETTINGS_SINGLE_COL_MIN_WIDTH * 1.25 - 0.5);

        let hidpi_1280 = start_layout_with_rail(1280.0, 1.5, 500.0);
        assert!(hidpi_1280.side_rail && !hidpi_1280.two_column_rows);
        assert!(
            hidpi_1280.rail_width > START_RAIL_WIDTH * 1.5,
            "1280 @ 1.5x must allow rail growth: {hidpi_1280:?}"
        );
        assert!(hidpi_1280.main_width >= SETTINGS_SINGLE_COL_MIN_WIDTH * 1.5 - 0.5);

        // Painted German labels at 1024 @ 1.25x and 1280 @ 1.5x must grow and not clip.
        for (width, scale) in [(1024.0f32, 1.25f32), (1280.0f32, 1.5f32)] {
            cx.simulate_resize(gpui::size(px(width), px(900.)));
            cx.update(|window, cx| {
                cx.global_mut::<Settings>()
                    .active
                    .set_scale_override_for_test(Some(scale));
                window.draw(cx).clear(cx);
                window.draw(cx).clear(cx);
            });
            cx.run_until_parked();
            let rail = cx.debug_bounds("start-rail").expect("hidpi start-rail");
            assert!(
                rail.size.width > px(START_RAIL_WIDTH * scale),
                "German rail at {width} @ {scale}x must grow beyond base width: {rail:?}"
            );
            let box_w = cx
                .debug_bounds("start-rail-recent-label")
                .expect("start-rail-recent-label")
                .size
                .width;
            cx.update(|window, cx| {
                let style = gpui::TextStyle {
                    font_family: crate::ui::FONT.into(),
                    font_weight: FontWeight::SEMIBOLD,
                    ..Default::default()
                };
                let label = text(cx, "emptyState.recentFiles");
                let run = style.to_run(label.len());
                let needed = window
                    .text_system()
                    .shape_line(
                        SharedString::from(label.clone()),
                        px(tokens::TEXT_SIZE_UI * scale),
                        &[run],
                        None,
                    )
                    .width;
                assert!(
                    box_w + px(0.5) >= needed,
                    "German rail label clipped at {width} @ {scale}x: box={box_w:?} < needed={needed:?}"
                );
            });
        }
        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(None);
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn settings_side_rail_stays_stable_with_populated_recent_badge_in_german(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let options = crate::viewport::tab::tests::test_options();
        let mut recent = crate::workspace::recent::Recent::load(None, false).unwrap();
        for i in 0..20 {
            let file = dir.path().join(format!("doc-{i}.pdf"));
            std::fs::write(&file, b"%PDF-1.4\n").unwrap();
            recent.opened(&file).unwrap();
        }
        assert_eq!(recent.entries().len(), 20);
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            let de = LANGUAGES
                .iter()
                .position(|(code, _)| *code == "de")
                .expect("German locale");
            Settings::set_preference(PreferenceEdit::Locale(de), cx);
            crate::field::install(cx);
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            crate::workspace::session::install(
                Some(dir.path().to_path_buf()),
                None,
                recent,
                options.clone(),
                (1200.0, 900.0),
                cx,
            );
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut viewer = Viewer::new(options.clone(), "tab-rail-badge".into(), window, cx);
            viewer.open_settings_page(window, cx);
            viewer
        });
        cx.simulate_resize(gpui::size(px(1200.), px(900.)));
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        let rail_with_20 = cx.debug_bounds("start-rail").expect("rail with 20 recents");
        let label_box = cx
            .debug_bounds("start-rail-recent-label")
            .expect("recent label with 20 badge")
            .size
            .width;
        cx.update(|window, cx| {
            let scale = cx.global::<Settings>().active.scale();
            let style = gpui::TextStyle {
                font_family: crate::ui::FONT.into(),
                font_weight: FontWeight::SEMIBOLD,
                ..Default::default()
            };
            let label = text(cx, "emptyState.recentFiles");
            let run = style.to_run(label.len());
            let needed = window
                .text_system()
                .shape_line(
                    SharedString::from(label.clone()),
                    px(tokens::TEXT_SIZE_UI * scale),
                    &[run],
                    None,
                )
                .width;
            assert!(
                label_box + px(0.5) >= needed,
                "German Recent Files label clipped beside 2-digit badge: box={label_box:?} < needed={needed:?}"
            );
        });

        // Clearing recent files must keep the exact same rail width (no sideways shift).
        cx.update(|window, cx| {
            session::clear_recent(cx);
            window.draw(cx).clear(cx);
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        let rail_with_0 = cx.debug_bounds("start-rail").expect("rail with 0 recents");
        assert_eq!(
            rail_with_0.size.width, rail_with_20.size.width,
            "clearing recent files must not shift the side rail width"
        );
        let _ = view;
    }

    #[gpui::test]
    fn recent_and_settings_share_the_stacked_rail(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("start-rail", cx);
        cx.simulate_resize(gpui::size(px(420.), px(760.)));
        open_on_empty_tab(&view, cx);
        for root in ["settings-page", "start-page"] {
            assert!(cx.debug_bounds(root).is_some());
            let rail = cx.debug_bounds("start-rail").unwrap();
            assert!(rail.size.height >= px(3. * START_RAIL_ITEM_HEIGHT));
            cx.simulate_resize(gpui::size(px(1024.), px(760.)));
            cx.run_until_parked();
            assert!(cx.debug_bounds("start-rail").unwrap().size.width < rail.size.width);
            cx.simulate_resize(gpui::size(px(420.), px(760.)));
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| viewer.close_settings_page(window, cx))
            });
            cx.run_until_parked();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn annotation_colours_are_one_radio_group_with_a_visible_choice(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("swatches", cx);
        cx.simulate_resize(gpui::size(px(1024.), px(900.)));
        open_on_empty_tab(&view, cx);
        cx.update(|_, cx| {
            Settings::set_preference(PreferenceEdit::DefaultAnnotationColor("#3b82f6".into()), cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("swatch-check-3b82f6").is_some());
        let handles = cx.update(|_, cx| {
            let page = view.read(cx).controls.settings_page.as_ref();
            page.unwrap().swatches.clone()
        });
        cx.update(|window, cx| window.focus(&handles[6], cx));
        cx.run_until_parked();
        let saved = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                cx.global::<Settings>()
                    .active
                    .default_annotation_color
                    .clone()
            })
        };
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert_eq!(saved(cx), "#8b5cf6");
        assert!(cx.update(|window, _| handles[7].is_focused(window)));
        cx.simulate_keystrokes("end right");
        cx.run_until_parked();
        assert_eq!(saved(cx), "#111827");
        // Tab leaves the group instead of stepping through its colours.
        cx.update(|window, cx| {
            window.focus_next(cx);
            assert!(!handles.iter().any(|handle| handle.is_focused(window)));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nightly_version_detection_handles_release_tags_and_fallback() {
        assert!(is_nightly_version("0.1.637-nightly.20261221.6"));
        assert!(is_nightly_version("0.1.637-nightly"));
        assert!(!is_nightly_version("0.1.637"));
        assert!(!is_nightly_version("0.1.0"));
    }

    #[gpui::test]
    fn nightly_switch_checks_once_and_is_shared_by_both_settings_windows(
        cx: &mut gpui::TestAppContext,
    ) {
        use update::{Command, StateSummary, test_support};
        let dir = tempfile::tempdir().unwrap();
        let options = crate::viewport::tab::tests::test_options();
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            crate::field::install(cx);
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            crate::workspace::session::install(
                Some(dir.path().to_path_buf()),
                None,
                crate::workspace::recent::Recent::load(None, false).unwrap(),
                options.clone(),
                (1200., 900.),
                cx,
            );
            test_support::install_mock(StateSummary::Idle, cx);
        });
        let mut other = cx.clone();
        let open = |window: &mut Window, cx: &mut Context<Viewer>| {
            let mut viewer = Viewer::new(options.clone(), "updates".into(), window, cx);
            viewer.open_settings_page(window, cx);
            viewer
        };
        let (_, first) = cx.add_window_view(open);
        let (_, second) = other.add_window_view(open);
        first.simulate_resize(gpui::size(px(1200.), px(3000.)));
        second.simulate_resize(gpui::size(px(1200.), px(3000.)));
        first.run_until_parked();
        let id = "settings-get-nightly";
        assert!(first.debug_bounds(id).is_none());
        first.update(|_, cx| {
            test_support::native_build(false, cx);
            assert_eq!(update::nightly_choice(cx), Some(false));
            cx.refresh_windows();
        });
        first.run_until_parked();
        for (window, on) in [(&mut *first, true), (&mut *second, false)] {
            let toggle = window.debug_bounds(id).unwrap();
            window.simulate_click(toggle.center(), gpui::Modifiers::default());
            window.run_until_parked();
            window.update(|_, cx| {
                assert_eq!(Settings::load(Some(dir.path())).native_nightly(), Some(on));
                assert_eq!(
                    test_support::performed(cx),
                    vec![Command::Check; if on { 1 } else { 2 }]
                );
                test_support::set_state(StateSummary::Idle, cx);
            });
            window.run_until_parked();
        }

        let shown = first.update(|_, cx| {
            test_support::set_state(
                StateSummary::Ready {
                    version: "0.2.2".into(),
                },
                cx,
            );
            let shown = update::offer_frame(cx);
            Settings::reload(cx);
            assert_eq!(update::offer_frame(cx), shown);
            shown
        });
        first.run_until_parked();
        let restart = "settings-updates-install";
        assert!(first.debug_bounds(restart).is_some());
        assert!(second.debug_bounds(restart).is_some());
        std::fs::write(
            dir.path().join("settings.json"),
            br#"{"version":2,"updateChannel":"nightly"}"#,
        )
        .unwrap();
        first.update(|_, cx| Settings::reload(cx));
        second.update(|_, cx| {
            update::perform_shown(Command::Install, &shown, cx);
            assert_eq!(update::nightly_choice(cx), Some(true));
            assert_eq!(test_support::summary(cx), StateSummary::Checking);
            assert_eq!(
                test_support::performed(cx),
                [
                    Command::Check,
                    Command::Check,
                    Command::Defer,
                    Command::Check
                ]
            );
        });
        first.run_until_parked();
        assert!(first.debug_bounds(restart).is_none());
        assert!(second.debug_bounds(restart).is_none());
    }

    #[gpui::test]
    fn settings_search_preserves_all_rows_in_matching_sections(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("settings-section-search", cx);
        cx.simulate_resize(gpui::size(px(1280.), px(900.)));
        open_on_empty_tab(&view, cx);
        for (query, section) in [
            ("zoom", "settings-section-viewer"),
            ("dark", "settings-section-general"),
            ("password", "settings-section-save"),
            ("background", "settings-section-performance"),
        ] {
            let full_height = cx.debug_bounds(section).unwrap().size.height;
            cx.simulate_input(query);
            cx.run_until_parked();
            let result = cx
                .debug_bounds(section)
                .unwrap_or_else(|| panic!("{query} should show {section}"));
            assert_eq!(
                result.size.height, full_height,
                "{query} should show every row"
            );
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn settings_load_failure_shows_top_retry_and_recovers_ui(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("settings-retry-ui", cx);
        let profile = tempfile::tempdir().unwrap();
        let file = profile.path().join("settings.json");
        std::fs::create_dir(&file).unwrap();
        cx.update(|_, cx| cx.set_global(Settings::load(Some(profile.path()))));
        cx.simulate_resize(gpui::size(px(1024.), px(900.)));
        open_on_empty_tab(&view, cx);

        let error = cx.debug_bounds("settings-page-error").unwrap();
        let content = cx.debug_bounds("settings-page").unwrap();
        assert!(error.top() - content.top() < px(100.));
        cx.update(|_, cx| assert!(!cx.global::<Settings>().active.dark));
        let retry_bounds = cx
            .debug_bounds("settings-page-retry")
            .expect("load failure must render the Retry button");
        assert!(
            cx.debug_bounds("settings-filter").is_none(),
            "search filter and disabled sections stay hidden while settings failed to load"
        );

        // Repair the profile directory and click Retry.
        std::fs::remove_dir(&file).unwrap();
        std::fs::write(
            &file,
            br#"{"version":2,"theme":"dark","authorName":"Grace","defaultZoomPreset":"150"}"#,
        )
        .unwrap();
        cx.simulate_click(retry_bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();

        assert!(
            cx.debug_bounds("settings-page-error").is_none(),
            "successful reload clears the error state"
        );
        assert!(
            cx.debug_bounds("settings-filter").is_some(),
            "successful reload renders the Settings page controls"
        );
        cx.update(|_, cx| {
            let store = cx.global::<Settings>();
            assert_eq!(store.error, None);
            assert!(store.active.dark);
            assert_eq!(store.active.author_name, "Grace");
            let page = view.read(cx).controls.settings_page.as_ref().unwrap();
            assert_eq!(page.author.read(cx).text(), "Grace");
            assert_eq!(page.zoom.read(cx).selected(), Some(&4));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_daily_count_can_be_turned_off_where_it_is_sent(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("usage-switch", cx);
        cx.simulate_resize(gpui::size(px(1024.), px(3000.)));
        open_on_empty_tab(&view, cx);
        cx.run_until_parked();
        for (product, shown) in [(crate::version::NEXT_NAME, false), ("EVB Viewer", true)] {
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    let page = viewer.controls.settings_page.as_mut().unwrap();
                    page.product_override = Some(product);
                    cx.notify();
                });
            });
            cx.run_until_parked();
            assert_eq!(
                cx.debug_bounds("settings-section-privacy").is_some(),
                shown,
                "{product}"
            );
        }
        let count = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| cx.global::<Settings>().active.usage_count)
        };
        assert!(count(cx));
        let switch = cx.debug_bounds("settings-usage-count").unwrap();
        cx.simulate_click(switch.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(!count(cx));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_password_warning_is_on_until_it_is_turned_off(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("password-warning", cx);
        cx.simulate_resize(gpui::size(px(1024.), px(3000.)));
        open_on_empty_tab(&view, cx);
        for suppressed in [false, true, false] {
            assert_eq!(
                cx.update(|_, cx| cx.global::<Settings>().suppresses_unencrypted_notice(false)),
                suppressed
            );
            let switch = cx.debug_bounds("settings-warn-unprotected-save").unwrap();
            cx.simulate_click(switch.center(), gpui::Modifiers::default());
            cx.run_until_parked();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn crash_reports_are_chosen_where_they_are_sent(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("report-switch", cx);
        cx.simulate_resize(gpui::size(px(1024.), px(3000.)));
        open_on_empty_tab(&view, cx);
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-section-privacy").is_none());
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let page = viewer.controls.settings_page.as_mut().unwrap();
                page.reports_override = true;
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-privacy-policy").is_some());
        let consent = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| cx.global::<Settings>().active.error_reports)
        };
        assert_eq!(consent(cx), Consent::Unknown);
        for expected in [Consent::Granted, Consent::Denied] {
            let switch = cx.debug_bounds("settings-error-reports").unwrap();
            cx.simulate_click(switch.center(), gpui::Modifiers::default());
            cx.run_until_parked();
            assert_eq!(consent(cx), expected);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn about_section_shows_nightly_badge_and_omits_sentry(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("about-nightly", cx);
        cx.simulate_resize(gpui::size(px(1024.), px(900.)));
        open_on_empty_tab(&view, cx);

        // Scroll to About and verify stable build shows Open About button and omits Nightly badge/Sentry.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                if let Some(page) = viewer.controls.settings_page.as_mut() {
                    page.nightly_override = Some(false);
                }
                viewer.show_about(window, cx);
            });
        });
        cx.run_until_parked();
        let open_about = cx
            .debug_bounds("settings-open-about")
            .expect("About section must show Open About and Acknowledgements button");
        let version = cx.debug_bounds("settings-about-version").unwrap();
        let description = cx.debug_bounds("settings-about-description").unwrap();
        assert_eq!(open_about.size.height, px(32.));
        assert_eq!(description.top() - version.bottom(), px(4.));
        assert_eq!(open_about.top() - description.bottom(), px(12.));
        assert!(cx.debug_bounds("settings-about-nightly-badge").is_none());
        assert!(cx.debug_bounds("settings-about-sentry").is_none());

        // Clicking Open About opens the truthful About sub-view with License and Third-party notices.
        cx.simulate_click(open_about.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-about-page").is_some());
        assert!(cx.debug_bounds("settings-about-license").is_some());
        assert!(cx.debug_bounds("settings-about-notices").is_some());
        assert!(cx.debug_bounds("settings-about-privacy").is_some());
        assert!(cx.debug_bounds("settings-about-sentry").is_none());
        for link in [
            "settings-about-license",
            "settings-about-notices",
            "settings-about-privacy",
        ] {
            let bounds = cx.debug_bounds(link).unwrap();
            cx.simulate_click(bounds.center(), gpui::Modifiers::default());
            cx.run_until_parked();
            cx.update(|_, cx| {
                let page = view.read(cx).controls.settings_page.as_ref().unwrap();
                let (label, state) = page.document.clone().unwrap();
                let selected = state.update(cx, |state, cx| {
                    state.select_all(cx);
                    state.selected_text()
                });
                match label {
                    LICENSE => assert!(selected.contains("OTHER DEALINGS IN THE")),
                    NOTICES => assert!(selected.contains("EVB Viewer")),
                    PRIVACY => assert!(
                        selected
                            .contains(text(cx, "about.privacyDocument").lines().last().unwrap())
                    ),
                    _ => unreachable!(),
                }
            });
            let back = cx.debug_bounds("settings-document-back").unwrap();
            if link == "settings-about-license" {
                cx.simulate_click(back.center(), gpui::Modifiers::default());
            } else {
                cx.simulate_keystrokes("end home escape");
            }
            cx.run_until_parked();
            assert!(cx.debug_bounds("settings-about-page").is_some());
        }
        let back = cx
            .debug_bounds("settings-about-back")
            .expect("About view must render Back to Viewer button");
        cx.simulate_click(back.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-about-page").is_none());
        assert!(cx.debug_bounds("settings-open-about").is_some());

        // Nightly build shows the subtle Nightly pill badge beside the version line.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                if let Some(page) = viewer.controls.settings_page.as_mut() {
                    page.nightly_override = Some(true);
                }
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("settings-about-nightly-badge").is_some(),
            "nightly builds must show the Nightly badge beside the version line"
        );
        assert!(cx.debug_bounds("settings-about-sentry").is_none());

        // Verify narrow 680x760 layout keeps the search header strictly above the scroll grid.
        cx.simulate_resize(gpui::size(px(680.), px(760.)));
        cx.run_until_parked();
        let filter_bounds = cx
            .debug_bounds("settings-filter")
            .expect("settings-filter bounds");
        let grid_bounds = cx
            .debug_bounds("settings-grid")
            .expect("settings-grid bounds");
        assert!(
            grid_bounds.top() >= filter_bounds.bottom(),
            "settings scroll grid ({:?}) must sit below search header ({:?})",
            grid_bounds.top(),
            filter_bounds.bottom()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    fn wheel(at: gpui::Point<gpui::Pixels>, dy: f32, cx: &mut gpui::VisualTestContext) {
        cx.simulate_event(gpui::ScrollEvent {
            position: at,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(dy))),
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    /// The settings fill one column of a wide window. The wheel works all over the page, and moves
    /// the page only once where the list itself takes it.
    #[gpui::test]
    fn the_wheel_beside_the_settings_scrolls_them(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("settings-wheel", cx);
        cx.simulate_resize(gpui::size(px(1700.), px(700.)));
        open_on_empty_tab(&view, cx);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let scroll = cx.read(|cx| {
            let page = view.read(cx).controls.settings_page.as_ref().unwrap();
            page.scroll.clone()
        });
        let grid = cx.debug_bounds("settings-grid").unwrap();
        let rail = cx.debug_bounds("start-rail").unwrap();
        let filter = cx.debug_bounds("settings-filter").unwrap();
        assert!(grid.right() < px(1690.), "{grid:?}");
        for (place, at) in [
            ("list", grid.center()),
            ("right margin", gpui::point(px(1690.), grid.center().y)),
            (
                "rail",
                gpui::point(rail.center().x, grid.bottom() - px(40.)),
            ),
            ("search band", filter.center()),
        ] {
            scroll.set_offset(gpui::point(px(0.), px(0.)));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            wheel(at, -60., cx);
            assert_eq!(scroll.offset().y, px(-60.), "{place}");
        }
        // It stops at the ends like the list does.
        wheel(gpui::point(px(1690.), grid.center().y), 500., cx);
        assert_eq!(scroll.offset().y, px(0.));
        wheel(gpui::point(px(1690.), grid.center().y), -90000., cx);
        assert_eq!(scroll.offset().y, -scroll.max_offset().y);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn shortcuts_disclosure_starts_collapsed_toggles_and_expands_on_search(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("shortcuts-disclosure", cx);
        cx.update(|_, cx| {
            crate::field::install(cx);
            crate::shell::commands::bind_keys(cx);
        });
        cx.simulate_resize(gpui::size(px(1024.), px(900.)));
        open_on_empty_tab(&view, cx);

        // Scroll Keyboard Shortcuts into view; long sections follow it.
        let trigger = cx
            .debug_bounds("settings-shortcuts-disclosure-trigger")
            .unwrap();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                if let Some(page) = viewer.controls.settings_page.as_ref() {
                    let mut offset = page.scroll.offset();
                    offset.y -= trigger.top() - px(300.);
                    page.scroll.set_offset(offset);
                }
                cx.notify();
            });
        });
        cx.run_until_parked();

        // Collapsed by default: trigger exists, body is hidden.
        assert!(
            cx.debug_bounds("settings-shortcuts-disclosure-trigger")
                .is_some()
        );
        assert!(cx.debug_bounds("settings-shortcuts-content").is_none());

        // Clicking the disclosure trigger expands the shortcut list.
        let trigger = cx
            .debug_bounds("settings-shortcuts-disclosure-trigger")
            .unwrap();
        cx.simulate_click(trigger.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("settings-shortcuts-content").is_some(),
            "clicking Keyboard Shortcuts disclosure must reveal the shortcut list"
        );

        // Clicking again collapses it.
        let trigger = cx
            .debug_bounds("settings-shortcuts-disclosure-trigger")
            .unwrap();
        cx.simulate_click(trigger.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-shortcuts-content").is_none());

        // Filtering Settings by a shortcut label auto-expands the disclosure.
        cx.update(|window, cx| {
            let search = view
                .read(cx)
                .controls
                .settings_page
                .as_ref()
                .unwrap()
                .search
                .clone();
            search.update(cx, |s, cx| s.set_text("Zoom", window, cx));
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("settings-shortcuts-content").is_some(),
            "searching Settings must expand matching keyboard shortcuts"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn every_settings_and_start_page_key_exists_in_all_nine_locales() {
        let keys = [
            "settings.title",
            "settings.search",
            "settings.close",
            "settings.general",
            "settings.theme",
            "settings.themeLight",
            "settings.themeDark",
            "settings.language",
            "settings.uiScale",
            "settings.uiScaleAuto",
            "settings.uiScaleCompact",
            "settings.uiScaleDefault",
            "settings.uiScaleComfortable",
            "settings.uiScaleLarge",
            "settings.systemTitleBar",
            "settings.author",
            "settings.authorDescription",
            "settings.authorPlaceholder",
            "settings.viewerDefaults",
            "settings.defaultZoom",
            "settings.defaultViewMode",
            "settings.defaultScrollMode",
            "settings.scrollContinuous",
            "settings.scrollPageByPage",
            "settings.rememberDocumentView",
            "settings.tabMemoryPolicy",
            "settings.tabMemoryPolicyDescription",
            "settings.tabMemoryConservative",
            "settings.tabMemoryAggressive",
            "settings.defaultAnnotationColor",
            "settings.annotationColorLabel",
            "settings.pdfSaveAs",
            "settings.optimizePdfOnSaveAs",
            "settings.optimizePdfOnSaveAsDescription",
            "settings.warnBeforeUnprotectedSave",
            "settings.warnBeforeUnprotectedSaveDescription",
            "settings.privacy",
            "settings.clientDiagnostics",
            "settings.clientDiagnosticsDescription",
            "settings.clientDiagnosticsPrivacyNotice",
            "errors.runtime.diagnosticsConsentTitle",
            "errors.runtime.diagnosticsConsentDescription",
            "errors.runtime.diagnosticsConsentGrant",
            "errors.runtime.diagnosticsConsentDeny",
            "settings.usageCount",
            "settings.usageCountDescription",
            "settings.penTablet",
            "settings.performance",
            "settings.performanceDescription",
            "settings.performanceMode",
            "settings.performanceModeDescription",
            "settings.performanceModeAuto",
            "settings.performanceModeLow",
            "settings.performanceModeMedium",
            "settings.performanceModeHigh",
            "settings.assistantPanel",
            "settings.assistantPanelDescription",
            "settings.assistantPanelToggle",
            "settings.agentMcp",
            "settings.agentMcpDescription",
            "settings.agentMcpSetupGuide",
            "settings.updates",
            "settings.checkForUpdates",
            "updates.nightly",
            "updates.getNightly",
            "settings.aboutTitle",
            "settings.openAbout",
            "settings.aboutDescription",
            "settings.defaultViewer",
            "settings.defaultViewerDescription",
            "settings.defaultViewerAlreadyDefault",
            "dialogs.defaultViewer.title",
            "dialogs.defaultViewer.messageNext",
            "dialogs.defaultViewer.setDefault",
            "dialogs.defaultViewer.dontAskAgain",
            "dialogs.defaultViewer.setFailed",
            "settings.shortcuts",
            "settings.shortcutsDescription",
            "about.eyebrow",
            "about.title",
            "about.backTo",
            "about.privacyDocument",
            "about.privacyPolicyLinkLabel",
            "about.legalHeading",
            "about.licenseLinkLabel",
            "about.thirdPartyNoticesLinkLabel",
            "errors.settings.load",
            "errors.settings.storageUnavailable",
            "errors.settings.fileUnusable",
            "errors.settings.save",
            "djvu.bannerHint",
            "djvu.convertToPdf",
            "common.close",
            "menu.cut",
            "menu.copy",
            "menu.paste",
            "menu.selectAll",
            "annotations.penTabletMode",
            "annotations.penTabletModeHelp",
            "zoom.fitWidth",
            "zoom.fitHeight",
            "zoom.singlePage",
            "zoom.facingPages",
            "zoom.facingWithFirstSingle",
            "toolbar.save",
            "toolbar.settings",
            "dialogs.combineFiles",
            "menu.combineFiles",
            "about.version",
            "search.clearSearchLabel",
            "searchResults.noResults",
            "emptyState.start",
            "emptyState.openFileEllipsis",
            "emptyState.openSubtitle",
            "emptyState.recentFiles",
            "emptyState.clearHistory",
            "emptyState.searchRecentFiles",
            "emptyState.removeFromRecent",
            "emptyState.removeUnavailable",
            "emptyState.removeUnavailableHint",
            "emptyState.unavailableRemoved",
            "menu.removeUnavailableRecentFiles",
            "errors.recent.restore",
            "emptyState.noRecentFiles",
            "emptyState.noRecentFilesHint",
            "emptyState.noSearchResults",
            "emptyState.columnName",
            "emptyState.columnLocation",
            "emptyState.columnOpened",
            "errors.recent.load",
            "common.retry",
            "relativeTime.justNow",
            "relativeTime.oneMinuteAgo",
            "relativeTime.oneHourAgo",
            "relativeTime.yesterday",
        ];
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            assert!(
                !strings.text("settings.aboutDescription").contains("Sentry"),
                "{code}"
            );
            for next_key in [
                "dialogs.defaultViewer.messageNext",
                "dialogs.defaultViewer.setFailed",
                "settings.defaultViewerDescription",
                "settings.defaultViewerAlreadyDefault",
            ] {
                assert!(
                    strings
                        .text(next_key)
                        .contains(crate::version::product_name()),
                    "{code} {next_key} must name the app: {}",
                    strings.text(next_key)
                );
            }
            for key in keys {
                let text = strings.text(key);
                assert!(
                    text != key && !text.trim().is_empty(),
                    "{code} missing {key}"
                );
            }
        }
    }

    #[gpui::test]
    fn settings_search_focus_ring_is_unclipped_and_aligned_with_sections(
        cx: &mut gpui::TestAppContext,
    ) {
        let options = crate::viewport::tab::tests::test_options();
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::field::install(cx);
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            crate::workspace::session::install(
                None,
                None,
                crate::workspace::recent::Recent::load(None, false).unwrap(),
                options.clone(),
                (1280.0, 800.0),
                cx,
            );
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut viewer = Viewer::new(options.clone(), "tab-settings-ring".into(), window, cx);
            viewer.open_settings_page(window, cx);
            viewer
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.draw(cx).clear(cx);
        });
        let page = cx.debug_bounds("settings-page").expect("settings-page");
        let search = cx.debug_bounds("settings-search").expect("settings-search");
        let general = cx
            .debug_bounds("settings-section-general")
            .expect("settings-section-general");
        let ring = px(tokens::FOCUS_RING_WIDTH);
        assert!(
            search.left() - page.left() >= ring,
            "settings-search left ({:?}) needs >= {ring:?} room inside settings-page ({:?})",
            search.left(),
            page.left()
        );
        assert!(
            search.top() - page.top() >= ring,
            "settings-search top ({:?}) needs >= {ring:?} room inside settings-page ({:?})",
            search.top(),
            page.top()
        );
        assert!(
            (f32::from(search.left()) - f32::from(general.left())).abs() <= 0.75,
            "settings-search ({:?}) must stay aligned with settings-section-general ({:?})",
            search.left(),
            general.left()
        );
        let grid = cx.debug_bounds("settings-grid").expect("settings-grid");
        assert!(
            general.left() - grid.left() >= ring,
            "scrolling settings-grid ({:?}) must leave >= {ring:?} left bleed for focused fields inside ({:?})",
            grid.left(),
            general.left()
        );
        let _ = view;
    }

    #[gpui::test]
    fn settings_general_default_app_row_renders_all_three_states(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let options = crate::viewport::tab::tests::test_options();
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            crate::field::install(cx);
            crate::ui::install(cx);
            crate::application::install_test_workspace(cx);
            crate::default_app::install_for_test(true, crate::default_app::Status::Unknown, cx);
            crate::workspace::session::install(
                Some(dir.path().to_path_buf()),
                None,
                crate::workspace::recent::Recent::load(None, false).unwrap(),
                options.clone(),
                (1280.0, 900.0),
                cx,
            );
            // Suppressing the toast must never hide or disable the Settings row.
            Settings::set_preference(PreferenceEdit::SuppressDefaultViewerPrompt(true), cx);
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut viewer =
                Viewer::new(options.clone(), "tab-settings-default".into(), window, cx);
            viewer.open_settings_page(window, cx);
            viewer
        });

        // 1. Unknown: row is hidden.
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("settings-default-app-set").is_none(),
            "Unknown must hide the Set as Default button"
        );
        assert!(
            cx.debug_bounds("settings-default-app-status").is_none(),
            "Unknown must hide the already-default status text"
        );

        // 2. NotDefault: Set as Default button is shown even when the toast was suppressed.
        cx.update(|_, cx| {
            crate::default_app::set_status_for_test(crate::default_app::Status::NotDefault, cx);
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("settings-default-app-set").is_some(),
            "NotDefault must render the Set as Default button"
        );
        let set_btn_bounds = cx
            .debug_bounds("settings-default-app-set")
            .expect("Set as Default button bounds");
        let about_btn_bounds = cx
            .debug_bounds("settings-open-about")
            .expect("Open About button bounds");
        assert!(
            (f32::from(set_btn_bounds.size.height) - f32::from(about_btn_bounds.size.height)).abs()
                < 0.5,
            "Set as Default and Open About must share the same 32 px button height: set={} about={}",
            f32::from(set_btn_bounds.size.height),
            f32::from(about_btn_bounds.size.height),
        );
        assert!(
            cx.debug_bounds("settings-default-app-status").is_none(),
            "NotDefault must not render the already-default status text"
        );

        // 3. Default: already-default text is shown and button disappears.
        cx.update(|_, cx| {
            crate::default_app::set_status_for_test(crate::default_app::Status::Default, cx);
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.draw(cx).clear(cx);
        });
        assert!(
            cx.debug_bounds("settings-default-app-set").is_none(),
            "Default must hide the Set as Default button"
        );
        assert!(
            cx.debug_bounds("settings-default-app-status").is_some(),
            "Default must render the already-default status text"
        );

        let _ = view;
    }
}
