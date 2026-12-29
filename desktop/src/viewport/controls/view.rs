//! The command snapshot is shared by buttons, the compact menu and the
//! keyboard. Labels and enabled states are projected on every render.
use super::super::FailedZoomReason;
use super::{Action, Command, Origin, Panel, Settings, Status, Viewer, application};
use crate::application::update;
use crate::bounded_json::shown;
use crate::engine::XfaForm;
use crate::shell::catalog::NoticeText;
use crate::shell::status::{Message as _, Voice};
use crate::shell::{
    commands::Focus,
    icons, reveal,
    theme::{KeyboardControl, Theme},
};
use crate::ui::{ControlStates as _, Held};
use crate::ui::{
    Heading as _, ToastAction, ToastItem, ToastLifetime, ToastTone, TooltipExt as _, tokens,
};
use crate::workspace::{close::JobKind, recent::Entry, session};
use gpui::{
    AnyElement, App, ClickEvent, Context, Focusable, IntoElement, MouseButton, MouseDownEvent,
    Role, SharedString, Window, anchored, canvas, deferred, div, point, prelude::*, px, svg,
};
use std::rc::Rc;
use unicode_segmentation::UnicodeSegmentation;

const RECENT_TABLE_INSET: f32 = 15.0;

fn diagnostic_id(action: Action) -> &'static str {
    match action {
        Action::Reader(Command::Zoom) => "zoom-in",
        Action::Reader(Command::FitHeight) => "fit-page",
        Action::Reader(Command::ContinuousScroll) => "mode",
        other => other.descriptor().0,
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

/// The technical reason of a failed update, closed until the user asks.
pub(super) fn update_details(id: &'static str, detail: String, cx: &App) -> crate::ui::Disclosure {
    let active = &cx.global::<Settings>().active;
    let theme = Theme::new(active.dark);
    let scale = active.scale();
    crate::ui::Disclosure::new(
        id,
        text(cx, "errors.runtime.details"),
        update::details_open(cx),
        |_, _, cx| update::toggle_details(cx),
    )
    .full_width(false)
    .child(
        div()
            .debug_selector(move || format!("{id}-text"))
            .font_family(crate::ui::mono_font(cx))
            .text_size(px(tokens::FONT_SIZE_XS * scale))
            .line_height(gpui::relative(tokens::LINE_HEIGHT_SM))
            .text_color(theme.muted)
            .whitespace_normal()
            .child(detail),
    )
}

/// "/ 100" behind the page number. Uses tabular UI figures on one line.
fn page_total(count: usize, theme: Theme, scale: f32) -> gpui::Div {
    let count = count.to_string();
    div()
        .flex_none()
        .flex()
        .items_baseline()
        .whitespace_nowrap()
        .font_family(crate::ui::FONT)
        .font_features(crate::ui::tabular_digits())
        .text_color(theme.dimmed)
        .child(div().flex_none().px(px(4.0 * scale)).child("/"))
        .child(
            div()
                .flex_none()
                .debug_selector(|| "page-total".into())
                .child(count),
        )
}

/// Cap on the printed page-label slot (e.g. `"xviii (18)"`) so unusually long
/// printed labels truncate with `"…"` while short labels never shift buttons.
const MAX_PAGE_LABEL_CHARS: usize = 14;

/// Measures `text` in the toolbar's UI font with tabular figures (`tnum`).
fn tabular_text_width(text: &str, scale: f32, window: &Window) -> f32 {
    let style = gpui::TextStyle {
        font_family: crate::ui::FONT.into(),
        font_features: crate::ui::tabular_digits(),
        ..Default::default()
    };
    let run = style.to_run(text.len());
    f32::from(
        window
            .text_system()
            .shape_line(
                text.to_owned().into(),
                px(tokens::TEXT_SIZE_BODY * scale),
                &[run],
                None,
            )
            .width
            .ceil(),
    )
}

/// A document can have a different short label on every sheet. Keep cold
/// toolbar layout bounded, reserving the full slot if we cannot finish.
fn printed_label_width(
    labels: &crate::page_labels::PageLabels,
    cap: f32,
    mut measure: impl FnMut(&str) -> f32,
) -> f32 {
    let mut width = 0.0_f32;
    for (index, (label, page)) in labels.width_candidates().enumerate() {
        if index == 64 {
            return cap;
        }
        let label = label.trim();
        if label.is_empty() || label == page.to_string() {
            continue;
        }
        width = width.max(measure(label) + measure(&format!(" ({page})")));
        if width >= cap {
            return cap;
        }
    }
    width
}

/// Reserved width of the zoom number button: fits the maximum zoom (`6400%` in
/// the active locale) so `-` and `+` sit close and never move while zooming.
fn zoom_field_width(strings: &crate::shell::catalog::Strings, scale: f32, window: &Window) -> f32 {
    let max_zoom = strings
        .text("scanCleanup.preview.zoomValue")
        .replace("{zoom}", "6400");
    let padding = 6.0 * scale;
    (tabular_text_width(&max_zoom, scale, window) + 2.0 * padding + 2.0).ceil()
}

fn recent_name(entry: &Entry, cx: &App) -> String {
    if entry.unavailable() {
        format!(
            "{}  ·  {}",
            entry.file_name,
            text(cx, "emptyState.fileUnavailable")
        )
    } else {
        entry.file_name.clone()
    }
}

/// The part of a long name that may be ellipsized, and the ending that stays
/// visible: the last 24 characters, as `StartRecentFiles.vue` splits it.
fn split_file_name(name: &str) -> (&str, &str) {
    const TAIL: usize = 24;
    let graphemes = name.graphemes(true).count();
    if graphemes <= TAIL + 8 {
        return (name, "");
    }
    let at = name
        .grapheme_indices(true)
        .nth(graphemes - TAIL)
        .map_or(name.len(), |(index, _)| index);
    name.split_at(at)
}

/// File-type visual category matching Stable's `FileTypeIcon.vue` and
/// `app/assets/icons/file-type-{pdf,djvu,image,document}.svg`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FileTypeKind {
    Pdf,
    Djvu,
    Image,
    Document,
}

impl FileTypeKind {
    pub(super) fn from_name(name: &str) -> Self {
        let extension = std::path::Path::new(name)
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match extension.as_str() {
            "pdf" => Self::Pdf,
            "djvu" | "djv" => Self::Djvu,
            "png" | "jpg" | "jpeg" | "jp2" | "tif" | "tiff" | "bmp" | "webp" | "gif" => Self::Image,
            _ => Self::Document,
        }
    }
}

/// Renders Stable's coloured document file-type icon (`32x36` aspect ratio,
/// folded page corner, coloured PDF/DjVu/IMG pill or document lines) using the
/// generated `tokens::LIGHT` / `tokens::DARK` `file_icon_*` palette.
pub(super) fn file_type_icon(kind: FileTypeKind, dark: bool, scale: f32) -> AnyElement {
    let palette = crate::ui::contrast::palette(dark);
    let (fill, stroke, fold, badge) = match kind {
        FileTypeKind::Pdf => (
            palette.file_icon_pdf_fill,
            palette.file_icon_pdf_stroke,
            palette.file_icon_pdf_fold,
            Some((palette.file_icon_pdf_badge, "PDF", 20.0_f32, 6.4_f32)),
        ),
        FileTypeKind::Djvu => (
            palette.file_icon_djvu_fill,
            palette.file_icon_djvu_stroke,
            palette.file_icon_djvu_fold,
            Some((palette.file_icon_djvu_badge, "DjVu", 22.0_f32, 5.6_f32)),
        ),
        FileTypeKind::Image => (
            palette.file_icon_image_fill,
            palette.file_icon_image_stroke,
            palette.file_icon_image_fold,
            Some((palette.file_icon_image_badge, "IMG", 20.0_f32, 5.6_f32)),
        ),
        FileTypeKind::Document => (
            palette.file_icon_doc_fill,
            palette.file_icon_doc_stroke,
            palette.file_icon_doc_fold,
            None,
        ),
    };
    let fill_color: gpui::Hsla = gpui::rgba(fill).into();
    let stroke_color: gpui::Hsla = gpui::rgba(stroke).into();
    let fold_color: gpui::Hsla = gpui::rgba(fold).into();
    let badge_fg: gpui::Hsla = gpui::rgba(palette.file_icon_badge_fg).into();
    let doc_line: gpui::Hsla = gpui::rgba(palette.file_icon_doc_line).into();

    let mut page = div()
        .relative()
        .ml(px(5.0 * scale))
        .mt(px(1.0 * scale))
        .w(px(24.0 * scale))
        .h(px(33.0 * scale))
        .rounded(px(2.0 * scale))
        .bg(fill_color)
        .border_1()
        .border_color(stroke_color)
        .overflow_hidden()
        // Folded top-right dog-ear matching `file-type-*.svg`.
        .child(
            div()
                .absolute()
                .top_0()
                .right_0()
                .w(px(8.0 * scale))
                .h(px(8.0 * scale))
                .bg(fold_color)
                .border_l_1()
                .border_b_1()
                .border_color(stroke_color)
                .rounded_bl(px(2.0 * scale)),
        );

    if badge.is_none() {
        page = page.child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.6 * scale))
                .pt(px(15.0 * scale))
                .px(px(4.0 * scale))
                .child(
                    div()
                        .w(px(14.0 * scale))
                        .h(px(1.5 * scale))
                        .rounded_full()
                        .bg(doc_line),
                )
                .child(
                    div()
                        .w(px(14.0 * scale))
                        .h(px(1.5 * scale))
                        .rounded_full()
                        .bg(doc_line),
                )
                .child(
                    div()
                        .w(px(9.0 * scale))
                        .h(px(1.5 * scale))
                        .rounded_full()
                        .bg(doc_line),
                ),
        );
    }

    let mut container = div()
        .relative()
        .flex_none()
        .w(px(tokens::DOCUMENT_ICON_WIDTH * scale))
        .h(px(tokens::DOCUMENT_ICON_HEIGHT * scale))
        .child(page);

    if let Some((badge_bg, label, width, font_size)) = badge {
        let badge_color: gpui::Hsla = gpui::rgba(badge_bg).into();
        let left = if width > 20.0 { 2.5 } else { 3.5 };
        container = container.child(
            div()
                .absolute()
                .left(px(left * scale))
                .top(px(18.0 * scale))
                .w(px(width * scale))
                .h(px(9.5 * scale))
                .rounded(px(1.5 * scale))
                .bg(badge_color)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(font_size * scale))
                .line_height(px(9.5 * scale))
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(badge_fg)
                .whitespace_nowrap()
                .child(label),
        );
    }

    container.into_any_element()
}

/// Stable's `StartRecentFiles.vue` `@container (max-width: 40rem)` compact
/// table threshold: below `640 px * scale`, Location and the table header row
/// collapse into a stacked list so column headers never wrap letter-by-letter.
pub(super) fn recent_table_is_compact(main_width: f32, scale: f32) -> bool {
    main_width <= 640.0 * scale
}

/// Responsive toolbar cluster visibility (`font-size: var(--app-toolbar-control-size)` =
/// 36 px per `em`) and `PdfPageDropdown.vue` (`max-width: 520px`) breakpoints so Page, Zoom,
/// Annotate, Scan & OCR, and More tools stay visible down to half-screen widths while lower-frequency
/// clusters fold progressively into `More tools`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ToolbarLayout {
    pub(super) page_total: bool,
    pub(super) page_edges: bool,
    pub(super) edges: bool,
    pub(super) zoom_steps: bool,
    pub(super) save: bool,
    pub(super) print: bool,
    pub(super) history: bool,
    pub(super) settings: bool,
    pub(super) fullscreen: bool,
    pub(super) tasks: bool,
    pub(super) task_labels: bool,
    pub(super) interaction: bool,
    pub(super) fit: bool,
    pub(super) continuous_scroll: bool,
    pub(super) nav_history: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskTriggers {
    /// Text-labelled Annotate / Scan & OCR dropdowns on wide windows (`>= 28.5 em`).
    Labels,
    /// Compact icon + caret triggers on half-screen windows (`13.5..28.5 em`).
    Icons,
}

/// The single owner of which controls the toolbar shows at the current width.
/// Both [`Viewer::header`] and the `…` menu read this state so they never drift apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ToolbarState {
    pub(super) layout: ToolbarLayout,
    pub(super) tasks: Option<TaskTriggers>,
    pub(super) has_document: bool,
    pub(super) assistant_enabled: bool,
}

impl ToolbarState {
    /// Whether `action` is currently shown (or offered via a toolbar dropdown
    /// arrow such as Save's split button, Annotate, or Scan & OCR).
    pub(super) fn shows(&self, action: Action) -> bool {
        use Action::*;
        use Command::*;
        if !self.has_document {
            return matches!(action, Reader(Settings))
                || (self.assistant_enabled && action == ToggleAssistant);
        }
        match action {
            Find | Reader(ToggleSidebar) => self.layout.edges,
            ToggleAssistant => self.layout.edges && self.assistant_enabled,
            Reader(Fullscreen) => self.layout.fullscreen,
            Reader(Settings) => self.layout.settings,
            Reader(Save | SaveAs) => self.layout.save,
            Reader(Print) => self.layout.print,
            Reader(Undo | Redo) => self.layout.history,
            FirstPage | LastPage => self.layout.page_edges,
            Reader(NavigateBack | NavigateForward) => self.layout.nav_history,
            Reader(Zoom) | ZoomOut => self.layout.zoom_steps,
            Reader(FitWidth | FitHeight) => self.layout.fit,
            Reader(ContinuousScroll) => self.layout.fit && self.layout.continuous_scroll,
            Reader(DragMode | TextSelect) => self.layout.interaction,
            Reader(QuickNote) => self.layout.interaction || self.tasks.is_some(),
            a if super::ANNOTATE_MENU.contains(&a) => self.tasks.is_some(),
            a if super::SCAN_OCR_MENU.contains(&a) => self.tasks.is_some(),
            _ => false,
        }
    }
}

impl ToolbarLayout {
    fn for_width(width: f32, scale: f32) -> Self {
        let em = tokens::TOOLBAR_CONTROL_SIZE * scale;
        let page_total = width > 520.0;
        let zoom_steps = width >= 19.5 * em;
        let wide = width >= 38.0 * em;
        Self {
            // `PdfPageDropdown.vue`: `@container (max-width: 520px)` hides `/ total`.
            page_total,
            // Fold lower-frequency clusters first so Annotate & Scan & OCR stay on the toolbar
            // in a half-screen window (switching from text labels to compact icons below 28.5 em).
            page_edges: width >= 27.0 * em,
            edges: width >= 16.0 * em,
            zoom_steps,
            save: width >= 17.5 * em,
            print: width >= 23.0 * em,
            history: width >= 22.0 * em,
            settings: width >= 24.0 * em,
            fullscreen: width >= 25.0 * em,
            tasks: width >= 13.5 * em,
            task_labels: width >= 28.5 * em,
            interaction: width >= 31.0 * em,
            fit: width >= 34.0 * em,
            // Owner request for N7: Continuous Scroll stays inline right after Fit Height and
            // folds away before Fit Width / Fit Height on narrow windows.
            continuous_scroll: width >= 36.0 * em,
            nav_history: wide,
        }
    }
}

// Stable's reader content box excludes its start padding and the More tools
// cell at the other edge, including that cell's end padding.
fn reader_toolbar_inner_width(row_width: f32, scale: f32) -> f32 {
    row_width - (2.0 * tokens::SPACE_7XL + tokens::TOOLBAR_CONTROL_SIZE) * scale
}

fn toolbar_button_focus(
    id: &'static str,
    enabled: bool,
    window: &mut Window,
    cx: &mut App,
) -> gpui::FocusHandle {
    window
        .use_keyed_state((id, 0usize), cx, |_, cx| cx.focus_handle())
        .read(cx)
        .clone()
        .tab_stop(enabled)
}

fn toolbar_separator(theme: Theme, scale: f32) -> gpui::Div {
    div()
        .flex_none()
        .w(px(1.0))
        .h(px(20.0 * scale))
        .bg(theme.border)
}

fn track_button(el: impl IntoElement, id: &'static str, cx: &Context<Viewer>) -> gpui::Div {
    let entity = cx.entity();
    div()
        .debug_selector(move || id.to_owned())
        .flex_none()
        .on_children_prepainted(move |bounds, _, cx| {
            if let Some(&rect) = bounds.first() {
                entity.update(cx, |viewer, _| viewer.set_button_bounds(id, rect));
            }
        })
        .child(el)
}

type Press = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

fn press_with(press: &Press) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let press = press.clone();
    move |event, window, cx| press(event, window, cx)
}

/// The group a toolbar button and the free strips above and below it light up as.
fn press_group(id: &str) -> SharedString {
    format!("toolbar-press-{id}").into()
}

/// The toolbar's whole height above and below `button` presses it. The button keeps its size and
/// place.
fn full_height_press(
    button: gpui::Div,
    id: &'static str,
    press: Option<&Press>,
    cx: &App,
) -> gpui::Div {
    let scale = cx.global::<Settings>().active.scale();
    // The bar's bottom line takes a pixel.
    let row = (crate::viewport::TOOLBAR * scale).round() - 1.0;
    let gap = (row - (tokens::TOOLBAR_CONTROL_SIZE * scale).round()) / 2.0;
    let strip = |place: &'static str| {
        div()
            .id(SharedString::from(format!("{id}-{place}")))
            .absolute()
            .left_0()
            .right_0()
            .h(px(gap))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
    };
    div()
        .group(press_group(id))
        .relative()
        .flex_none()
        .flex()
        .flex_col()
        .justify_center()
        .h(px(row))
        .child(button)
        .when_some(press, |cell, press| {
            cell.child(strip("above").top_0().on_click(press_with(press)))
                .child(strip("below").bottom_0().on_click(press_with(press)))
        })
}

/// Lets a press on a toolbar menu's button take over from another open menu.
fn menu_trigger(
    button: gpui::Div,
    id: &'static str,
    cx: &Context<Viewer>,
    open: impl Fn(&mut Viewer, &mut Window, &mut Context<Viewer>) + 'static,
) -> gpui::Div {
    let viewer = cx.entity().downgrade();
    crate::ui::menu::switch_on_press(
        button,
        move |cx| {
            viewer
                .upgrade()
                .is_some_and(|viewer| viewer.read(cx).menu_opened_by(id, cx))
        },
        cx.listener(move |viewer, _: &MouseDownEvent, window, cx| open(viewer, window, cx)),
    )
}

struct TaskTrigger {
    id: &'static str,
    label_key: &'static str,
    icon: Option<&'static str>,
    show_label: bool,
    actions: &'static [Action],
}

impl Viewer {
    fn icon_control(
        &self,
        action: Action,
        icon_override: Option<&'static str>,
        segmented: bool,
        focus: Focus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = action.state(focus);
        let active = &cx.global::<Settings>().active;
        let scale = active.scale();
        let (id, key, default_icon) = action.descriptor();
        let icon = icon_override.unwrap_or(default_icon);
        // `Action::Menu` with `Origin::Platform` (`F10`) opens the `≡` application menu,
        // whereas clicking the `…` toolbar button (`Origin::Toolbar`) opens the searchable
        // More tools menu (`Action::SearchCommands`, `Cmd/Ctrl+Shift+P`).
        let (label, shortcut) = if action == Action::Menu {
            (text(cx, "toolbar.moreTools"), Action::SearchCommands.hint())
        } else {
            (text(cx, key), action.hint())
        };
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let control_w = if segmented {
            (control_h * 0.85).round()
        } else {
            control_h
        };
        let icon_size = tokens::TOOLBAR_ICON_SIZE * scale;
        let radius = if segmented {
            tokens::TOOLBAR_SEGMENTED_INNER_RADIUS
        } else {
            tokens::TOOLBAR_BUTTON_RADIUS
        };
        let open = action == Action::Menu
            && (self.controls.dialog_kind() == Some("more-tools")
                || self.menu_opened_by("menu", cx));
        let press: Press = Rc::new(cx.listener(move |viewer, event: &ClickEvent, window, cx| {
            if !matches!(event, ClickEvent::Keyboard(_)) && viewer.document.is_some() {
                window.focus(&viewer.focus, cx);
            }
            viewer.dispatch(action, Origin::Toolbar, state.target, window, cx);
        }));
        let mut button = if icons::svg(icon).is_some() {
            crate::ui::IconButton::new(id, icon, label.clone())
        } else {
            crate::ui::IconButton::custom(id, label.clone(), label.clone())
        }
        .shortcut(shortcut)
        .selected(state.selected)
        .open(open)
        .focus_handle(toolbar_button_focus(id, state.enabled, window, cx))
        .disabled(!state.enabled)
        .width(px(control_w))
        .height(px(control_h))
        .padding_x(px(if segmented {
            3.0 * scale
        } else {
            tokens::TOOLBAR_BUTTON_PADDING * scale
        }))
        .icon_size(px(icon_size))
        .radius(px(radius))
        .hover_group(press_group(id))
        .on_click(press_with(&press));
        if matches!(
            action,
            Action::Reader(Command::NavigateBack | Command::NavigateForward)
        ) {
            button = button.navigates();
        }
        if action == Action::Reader(Command::NavigateBack)
            && let Some(page) = self.back_target(cx)
        {
            let name = self
                .document
                .as_ref()
                .and_then(|doc| doc.labels.label(page))
                .unwrap_or_else(|| page.to_string());
            let tip = text(cx, "toolbar.navigateBackTo")
                .replace("{page}", &format!("\u{2068}{name}\u{2069}"));
            button = button.aria_description(tip.clone()).tooltip_text(tip);
        }
        if state.toggles {
            button = button.pressed(state.selected);
        }
        if action == Action::Reader(Command::QuickNote) {
            let hint = if state.selected {
                format!(
                    "{}\n{}",
                    text(cx, "annotations.placeHint"),
                    text(cx, "annotations.pressAgainToStop")
                )
            } else {
                text(cx, "annotations.stickyDescription")
            };
            button = button.aria_description(hint.clone()).tooltip_text(hint);
        }
        let button = full_height_press(
            track_button(button, diagnostic_id(action), cx),
            id,
            state.enabled.then_some(&press),
            cx,
        );
        if action == Action::Menu && state.enabled {
            let viewer = cx.entity().downgrade();
            return crate::ui::menu::switch_on_press(
                button,
                move |cx| {
                    viewer
                        .upgrade()
                        .is_some_and(|viewer| viewer.read(cx).menu_opened_by("menu", cx))
                },
                cx.listener(move |viewer, _: &MouseDownEvent, window, cx| {
                    viewer.dispatch(action, Origin::Toolbar, state.target, window, cx);
                }),
            )
            .into_any_element();
        }
        button.into_any_element()
    }

    pub(in crate::viewport) fn split_view_control(
        &self,
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let scale = active.scale();
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let label = text(cx, "tabs.splitView");
        let is_split = self.tab.context.is_split;
        let open = self.tab.context.split_menu_open;
        let disabled = (!self.tab.context.can_split && !is_split) || self.tab.context.moving;
        let press: Press = Rc::new(cx.listener(|_, _: &ClickEvent, _, cx| {
            cx.emit(crate::viewport::TabEvent::ToggleSplitMenu);
        }));
        let button = crate::ui::IconButton::new(id, "ph:square-split-horizontal", label)
            .selected(is_split)
            .open(open)
            .focus_handle(toolbar_button_focus(id, !disabled, window, cx))
            .disabled(disabled)
            .width(px(control_h))
            .height(px(control_h))
            .padding_x(px(tokens::TOOLBAR_BUTTON_PADDING * scale))
            .icon_size(px(tokens::TOOLBAR_ICON_SIZE * scale))
            .radius(px(tokens::TOOLBAR_BUTTON_RADIUS))
            .hover_group(press_group(id))
            .on_click(press_with(&press));
        let button = full_height_press(
            track_button(button, id, cx),
            id,
            (!disabled).then_some(&press),
            cx,
        );
        if !disabled {
            let viewer = cx.entity().downgrade();
            return crate::ui::menu::switch_on_press(
                button,
                move |cx| {
                    viewer
                        .upgrade()
                        .is_some_and(|viewer| viewer.read(cx).tab.context.split_menu_open)
                },
                cx.listener(|_, _: &MouseDownEvent, _, cx| {
                    cx.emit(crate::viewport::TabEvent::OpenSplitMenu);
                }),
            )
            .into_any_element();
        }
        button.into_any_element()
    }

    pub(crate) fn split_menu_anchor_bounds(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        if self.scan_open() {
            return self
                .button_bounds("scan-split-view")
                .or_else(|| self.button_bounds("menu"));
        }
        let toolbar = self.toolbar_state(
            crate::ui::content_size(window).width,
            self.focus_state(window, cx),
            window,
            cx,
        );
        let on_bar = !toolbar.has_document || toolbar.layout.edges;
        if on_bar {
            self.button_bounds("split-view")
        } else {
            None
        }
        .or_else(|| self.button_bounds("menu"))
    }

    fn control(
        &self,
        action: Action,
        focus: Focus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.icon_control(action, None, false, focus, window, cx)
    }

    fn save_split_control(
        &self,
        focus: Focus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let picture = self
            .shared()
            .is_some_and(|doc| doc.read(cx).clean_picture().is_some());
        let save_as = Action::Reader(Command::SaveAs);
        let save = if picture {
            save_as
        } else {
            Action::Reader(Command::Save)
        };
        let save_state = save.state(focus);
        let save_as_state = save_as.state(focus);
        let primary_enabled = save_state.enabled && !focus.saving;
        let trigger_enabled = primary_enabled || save_as_state.enabled;

        let save_label = text(
            cx,
            if picture {
                "toolbar.saveAsPdf"
            } else {
                "toolbar.save"
            },
        );
        let save_shortcut = save.hint();
        let options_label = text(cx, "toolbar.saveOptions");
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let primary_w = (tokens::TOOLBAR_SAVE_PRIMARY_WIDTH * scale).round();
        let trigger_w = (tokens::TOOLBAR_SAVE_TRIGGER_WIDTH * scale).round();
        // Status bar owns the single Save loading mark; the toolbar button stays disabled with its floppy icon.
        let icon_name = "ph:floppy-disk";
        let primary_ink = if focus.save_failed {
            theme.error
        } else if focus.dirty {
            theme.primary
        } else {
            theme.text.opacity(0.86)
        };
        let press: Press = Rc::new(cx.listener(move |viewer, event: &ClickEvent, window, cx| {
            if !matches!(event, ClickEvent::Keyboard(_)) && viewer.document.is_some() {
                window.focus(&viewer.focus, cx);
            }
            viewer.dispatch(save, Origin::Toolbar, save_state.target, window, cx);
        }));
        let primary = track_button(
            crate::ui::IconButton::new("save", icon_name, save_label)
                .shortcut(save_shortcut)
                .focus_handle(toolbar_button_focus("save", primary_enabled, window, cx))
                .disabled(!primary_enabled)
                .width(px(primary_w))
                .height(px(control_h))
                .icon_size(px(tokens::TOOLBAR_ICON_SIZE * scale))
                .radius(px(tokens::TOOLBAR_BUTTON_RADIUS))
                .round_sides(true, false)
                .icon_color(primary_ink)
                .hover_group(press_group("save"))
                .on_click(press_with(&press)),
            "save",
            cx,
        );
        let primary = full_height_press(primary, "save", primary_enabled.then_some(&press), cx);
        let open_menu: Press = Rc::new(cx.listener(|viewer, _: &ClickEvent, window, cx| {
            viewer.open_save_menu(window, cx);
        }));

        let trigger = crate::ui::IconButton::new("save-options", "ph:caret-down", options_label)
            .focus_handle(toolbar_button_focus(
                "save-options",
                trigger_enabled,
                window,
                cx,
            ))
            .disabled(!trigger_enabled)
            .width(px(trigger_w))
            .height(px(control_h))
            .icon_size(px(tokens::TOOLBAR_SAVE_CHEVRON_SIZE * scale))
            .radius(px(tokens::TOOLBAR_BUTTON_RADIUS))
            .round_sides(!primary_enabled && trigger_enabled, true)
            .open(self.menu_opened_by("save", cx))
            .hover_group(press_group("save-options"))
            .on_click(press_with(&open_menu));
        let trigger = full_height_press(
            div().flex_none().child(trigger),
            "save-options",
            trigger_enabled.then_some(&open_menu),
            cx,
        )
        .when(trigger_enabled, |el| {
            menu_trigger(el, "save", cx, |viewer, window, cx| {
                viewer.open_save_menu(window, cx)
            })
        });

        div()
            .flex_none()
            .flex()
            .items_center()
            .rounded(px(tokens::TOOLBAR_BUTTON_RADIUS))
            .child(primary)
            .child(trigger)
            .into_any_element()
    }

    fn open_save_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_command_menu(
            &[
                Action::Reader(Command::Save),
                Action::Reader(Command::SaveAs),
            ],
            "save",
            "toolbar.saveOptions",
            window,
            cx,
        );
    }

    fn edge_page_button(
        &self,
        last: bool,
        focus: Focus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let action = if last {
            Action::LastPage
        } else {
            Action::FirstPage
        };
        let state = action.state(focus);
        let (id, key, icon) = action.descriptor();
        let scale = cx.global::<Settings>().active.scale();
        let label = text(cx, key);
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let press: Press = Rc::new(cx.listener(move |viewer, event: &ClickEvent, window, cx| {
            if !matches!(event, ClickEvent::Keyboard(_)) && viewer.document.is_some() {
                window.focus(&viewer.focus, cx);
            }
            viewer.dispatch(action, Origin::Toolbar, state.target, window, cx);
        }));
        let button = track_button(
            crate::ui::IconButton::new(id, icon, label)
                .shortcut(action.hint())
                .focus_handle(toolbar_button_focus(id, state.enabled, window, cx))
                .disabled(!state.enabled)
                .width(px((control_h * 0.85).round()))
                .height(px(control_h))
                .icon_size(px(15.0 * scale))
                .radius(px(tokens::TOOLBAR_SEGMENTED_INNER_RADIUS))
                .hover_group(press_group(id))
                .on_click(press_with(&press)),
            id,
            cx,
        );
        full_height_press(button, id, state.enabled.then_some(&press), cx).into_any_element()
    }

    /// Computes stable `(minimum, preferred, group_minimum, group_preferred, current_w)`
    /// for the page control from document metadata only (page count and printed labels),
    /// never from the current page, so navigation buttons never shift while turning pages.
    fn page_control_widths(
        &self,
        layout: ToolbarLayout,
        scale: f32,
        window: &Window,
    ) -> (gpui::Pixels, gpui::Pixels, gpui::Pixels, gpui::Pixels, f32) {
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let count = self.pages().len();
        let show_edges = layout.page_edges;
        let show_total = layout.page_total;
        let count_str = count.to_string();
        let digit_slot = "0".repeat(count_str.len().max(2));
        let digit_w = tabular_text_width(&digit_slot, scale, window);
        let cap_w = tabular_text_width(&"0".repeat(MAX_PAGE_LABEL_CHARS), scale, window);
        let labels = self.document.as_ref().map(|doc| &doc.labels);
        let labels_present = labels.is_some_and(crate::page_labels::PageLabels::present);
        let ordinal_min_w = if show_total && labels_present {
            tabular_text_width(&format!("… ({count_str})"), scale, window)
        } else {
            digit_w
        };
        let current_w = if show_total && labels_present {
            let labels = labels.unwrap();
            let scale_factor_bits = window.scale_factor().to_bits();
            let mut cache = self.controls.label_width.borrow_mut();
            let widest = if let Some((ranges, at_scale, at_dpi, width)) = cache.as_ref()
                && *at_scale == scale
                && *at_dpi == scale_factor_bits
                && ranges.same_as(labels)
            {
                *width
            } else {
                let width =
                    printed_label_width(labels, cap_w, |s| tabular_text_width(s, scale, window));
                *cache = Some((labels.clone(), scale, scale_factor_bits, width));
                width
            };
            widest.max(ordinal_min_w).max(digit_w)
        } else {
            digit_w
        };
        let min_current_w = if show_total && labels_present {
            ordinal_min_w.min(current_w)
        } else {
            current_w
        };
        let padding = 6.0 * scale;
        let total_part_w = if show_total {
            tabular_text_width("/", scale, window)
                + 2.0 * (4.0 * scale)
                + tabular_text_width(&count_str, scale, window)
        } else {
            0.0
        };
        let fixed_w = 2.0 + 2.0 * padding + total_part_w;
        let minimum = px((min_current_w + fixed_w).ceil());
        let preferred = px((current_w + fixed_w).ceil()).max(minimum);
        let arrows = if show_edges { 4. } else { 2. };
        let arrows_w =
            px(arrows * ((control_h * 0.85).round() + tokens::TOOLBAR_GROUP_GAP * scale));
        let group_minimum = minimum + arrows_w;
        let group_preferred = preferred + arrows_w;
        (
            minimum,
            preferred,
            group_minimum,
            group_preferred,
            current_w,
        )
    }

    pub(super) fn toolbar_state(
        &self,
        toolbar_width: gpui::Pixels,
        focus: Focus,
        window: &Window,
        cx: &App,
    ) -> ToolbarState {
        let active = &cx.global::<Settings>().active;
        let scale = active.scale();
        let width = reader_toolbar_inner_width(f32::from(toolbar_width), scale);
        let layout = ToolbarLayout::for_width(width, scale);
        let has_document = focus.document.is_some();
        let tasks = if !has_document || !layout.tasks {
            None
        } else if !layout.task_labels {
            Some(TaskTriggers::Icons)
        } else {
            let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
            let (_, _, _, page_preferred, _) = self.page_control_widths(layout, scale, window);
            let section_gap = tokens::TOOLBAR_SECTION_GAP * scale;
            let group_gap = tokens::TOOLBAR_GROUP_GAP * scale;
            let segmented = (control_h * 0.85).round();
            // The task_labels breakpoint (>= 28.5 em) includes Edges, Save, Print,
            // History, Settings, Fullscreen, page edges, and zoom steppers.
            let left = 5. * control_h
                + 3. * group_gap
                + 2. * section_gap
                + (tokens::TOOLBAR_SAVE_PRIMARY_WIDTH * scale).round()
                + (tokens::TOOLBAR_SAVE_TRIGGER_WIDTH * scale).round();
            let center = f32::from(page_preferred)
                + zoom_field_width(&active.strings, scale, window)
                + 2. * (segmented + group_gap)
                + 1.
                + 8. * scale
                + if layout.nav_history {
                    2. * segmented + group_gap + section_gap
                } else {
                    0.
                }
                + if layout.fit {
                    let buttons = if layout.continuous_scroll { 3. } else { 2. };
                    buttons * control_h + (buttons - 1.) * group_gap + section_gap
                } else {
                    0.
                };
            let edge_count = if focus.assistant_enabled { 5. } else { 4. };
            let right = edge_count * control_h
                + (edge_count - 1.) * group_gap
                + if layout.interaction {
                    3. * control_h + 2. * group_gap + 1. + 2. * section_gap
                } else {
                    0.
                };
            let task_chrome =
                (42. + 2. * tokens::TOOLBAR_SAVE_CHEVRON_SIZE + if layout.fit { 21. } else { 0. })
                    * scale
                    + group_gap
                    + 1.
                    + 2. * section_gap;
            let available = f32::from(toolbar_width)
                - 2. * tokens::SPACE_7XL * scale
                - left
                - center
                - right
                - task_chrome
                - 2. * section_gap;
            let language = cx.global::<Settings>().active.strings.language;
            let scale_bits = scale.to_bits();
            let scale_factor_bits = window.scale_factor().to_bits();
            let widths = match self.controls.task_label_widths.get() {
                Some(cached)
                    if cached.language == language
                        && cached.scale_bits == scale_bits
                        && cached.scale_factor_bits == scale_factor_bits =>
                {
                    cached.widths
                }
                _ => {
                    let style = gpui::TextStyle {
                        font_family: crate::ui::FONT.into(),
                        font_weight: gpui::FontWeight::MEDIUM,
                        ..Default::default()
                    };
                    let measured = ["mobile.annotate", "toolbar.scanAndOcr"].map(|key| {
                        let label = text(cx, key);
                        let run = style.to_run(label.len());
                        f32::from(
                            window
                                .text_system()
                                .shape_line(label.into(), px(13. * scale), &[run], None)
                                .width
                                .ceil(),
                        )
                    });
                    self.controls
                        .task_label_widths
                        .set(Some(super::TaskLabelWidths {
                            language,
                            scale_bits,
                            scale_factor_bits,
                            widths: measured,
                        }));
                    measured
                }
            };
            if widths.iter().sum::<f32>() <= available {
                Some(TaskTriggers::Labels)
            } else {
                Some(TaskTriggers::Icons)
            }
        };
        ToolbarState {
            layout,
            tasks,
            has_document,
            assistant_enabled: focus.assistant_enabled,
        }
    }

    /// The page field with the number of pages behind it. The toolbar and
    /// fullscreen draw the same one.
    fn page_editor(
        &self,
        field: gpui::Entity<crate::field::Field>,
        show_total: bool,
        input_width: Option<gpui::Pixels>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let count = self.pages().len();
        let padding = 6.0 * scale;
        let focus_field = field.clone();
        let editor = div()
            .id("page-navigation")
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .h(px(control_h))
            .w_full()
            .px(px(padding))
            .rounded(px(tokens::TOOLBAR_SEGMENTED_INNER_RADIUS))
            .border_1()
            .border_color(theme.primary)
            .font_family(crate::ui::FONT)
            .font_features(crate::ui::tabular_digits())
            .text_size(px(tokens::TEXT_SIZE_BODY * scale))
            .text_color(theme.text)
            .cursor_text()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                crate::ui::focus_on_press(&focus_field.focus_handle(cx), window, cx);
            })
            .on_mouse_down_out(cx.listener(|viewer, _, window, cx| {
                viewer.blur_page_editor(window, cx);
            }));
        #[cfg(target_os = "linux")]
        let editor = {
            let paste_field = field.clone();
            editor.on_mouse_down(MouseButton::Middle, move |event, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                paste_field.update(cx, |field, cx| {
                    field.paste_primary_at(event.position, window, cx);
                });
            })
        };
        editor
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when_some(input_width, |input, width| input.max_w(width))
                    .h_full()
                    .flex()
                    .items_center()
                    .child(field),
            )
            .when(show_total && count > 0, |row| {
                row.child(page_total(count, theme, scale))
            })
    }

    /// Fullscreen hides the toolbar, so Go to Page draws its field over the pages.
    pub(in crate::viewport) fn fullscreen_page_editor(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let field = self.controls.page_editor_field()?.clone();
        if !crate::shell::fullscreen(window) {
            return None;
        }
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let layout = ToolbarLayout::for_width(f32::MAX, scale);
        let (_, width, _, _, _) = self.page_control_widths(layout, scale, window);
        let editor = self.page_editor(field, true, None, cx);
        Some(
            div()
                .absolute()
                .bottom(px(24.0 * scale))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .on_action(
                    cx.listener(|viewer, _: &crate::field::CommitPage, window, cx| {
                        viewer.commit_page_editor(super::FocusReturn::Page, window, cx);
                    }),
                )
                .on_action(
                    cx.listener(|viewer, _: &crate::field::CancelPage, window, cx| {
                        viewer.cancel_page_editor(super::FocusReturn::Page, window, cx);
                    }),
                )
                .child(
                    div()
                        .occlude()
                        .w(width)
                        .rounded(px(tokens::TOOLBAR_SEGMENTED_INNER_RADIUS))
                        .bg(theme.overlay)
                        .shadow_sm()
                        .child(track_button(editor, "page-navigation", cx).w_full()),
                )
                .into_any_element(),
        )
    }

    fn page_control_group(
        &self,
        layout: ToolbarLayout,
        focus: Focus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (AnyElement, gpui::Pixels) {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();

        let page_action = Action::Reader(Command::PageNavigation);
        let page_state = page_action.state(focus);
        let count = self.pages().len();
        let page = self.page_text();
        let ordinal = if page != self.page.to_string() {
            format!(" ({})", self.page)
        } else {
            String::new()
        };
        let description = self
            .document
            .as_ref()
            .and_then(|doc| doc.labels.description(self.page))
            .unwrap_or_else(|| page.clone());
        let value = format!("{description}{ordinal} / {count}");
        let show_edges = layout.page_edges;
        let show_total = layout.page_total;
        let padding = 6.0 * scale;
        let (minimum, preferred, group_minimum, _, current_w) =
            self.page_control_widths(layout, scale, window);
        let label = text(cx, page_action.descriptor().1);
        let shortcut = page_action.hint();
        let tip = if shortcut.is_empty() {
            format!("{label}\n{value}")
        } else {
            format!("{label}  {shortcut}\n{value}")
        };
        #[cfg(test)]
        let label_text =
            chrome_layout_tests::capture_text("page-label-text", &page, page.clone().into(), cx);
        #[cfg(not(test))]
        let label_text = page.clone();
        let display = if let Some(field) = self.controls.page_editor_field().cloned() {
            let input_width = show_total.then(|| px(current_w));
            let editor = self.page_editor(field, show_total, input_width, cx);
            track_button(editor, "page-navigation", cx)
        } else {
            let mut display = div()
                .id("page-navigation")
                .role(Role::Button)
                .aria_label(label)
                .aria_keyshortcuts(shortcut.clone())
                .aria_description(value.clone())
                .track_focus(&self.controls.page_button_focus)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .h(px(control_h))
                .w_full()
                .px(px(padding))
                .rounded(px(tokens::TOOLBAR_SEGMENTED_INNER_RADIUS))
                .border_1()
                .border_color(gpui::transparent_black())
                .font_family(crate::ui::FONT)
                .font_features(crate::ui::tabular_digits())
                .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                .text_color(theme.text)
                .when(!page_state.enabled, |item| {
                    item.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .when(show_total, |btn| {
                    btn.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .max_w(px(current_w))
                            .flex()
                            .items_baseline()
                            .debug_selector(|| "page-current-slot".into())
                            .justify_end()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(
                                div()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .debug_selector(|| "page-label-text".into())
                                    .text_color(theme.text)
                                    .child(label_text),
                            )
                            .when(!ordinal.is_empty(), |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .debug_selector(|| "page-ordinal-text".into())
                                        .text_color(theme.dimmed)
                                        .child(ordinal.clone()),
                                )
                            }),
                    )
                    .child(page_total(count, theme, scale))
                })
                .when(!show_total, |btn| {
                    btn.child(
                        div()
                            .text_color(theme.text)
                            .min_w_0()
                            .truncate()
                            .child(page),
                    )
                });
            let press: Press = Rc::new(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                viewer.dispatch(page_action, Origin::Toolbar, page_state.target, window, cx);
            }));
            if page_state.enabled {
                display = display
                    .keyboard_control_fill(theme, theme.bar.hover)
                    .control_states_in_group(theme.bar, false, Some(press_group("page-navigation")))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(press_with(&press));
            }
            full_height_press(
                track_button(display.app_tooltip(tip, ""), "page-navigation", cx),
                "page-navigation",
                page_state.enabled.then_some(&press),
                cx,
            )
        };

        let group = div()
            .min_w(group_minimum)
            .flex()
            .items_center()
            .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
            .when(show_edges, |group| {
                group.child(self.edge_page_button(false, focus, window, cx))
            })
            .child(self.icon_control(
                Action::PreviousPage,
                Some("ph:caret-left"),
                true,
                focus,
                window,
                cx,
            ))
            .child(display.flex_shrink_1().min_w(minimum).w(preferred))
            .child(self.icon_control(
                Action::NextPage,
                Some("ph:caret-right"),
                true,
                focus,
                window,
                cx,
            ))
            .when(show_edges, |group| {
                group.child(self.edge_page_button(true, focus, window, cx))
            })
            .into_any_element();
        (group, group_minimum)
    }

    fn zoom_control_group(
        &self,
        layout: ToolbarLayout,
        focus: Focus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let enabled = focus.document.is_some();
        let label = text(cx, "optimizePdf.preview.zoom");
        let zoom = self.zoom_text(&active.strings);
        let tip = format!("{label}  {zoom}");
        let ink = theme.text;
        let open = self.controls.zoom_popover.is_some();
        let held = if open { Held::Open } else { Held::Off };
        let zoom_w = zoom_field_width(&active.strings, scale, window);
        // Stable's `PdfZoomDropdown.vue` displays a bare percentage (`113%`, `113 %` in German)
        // with no chevron; clicking it still opens the zoom/view-mode popover.
        let mut display = div()
            .id("zoom-label")
            .role(Role::Button)
            .aria_label(label)
            .aria_description(zoom.clone())
            .aria_expanded(open)
            .track_focus(&self.controls.zoom_button_focus)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .h(px(control_h))
            .px(px(6.0 * scale))
            .rounded(px(tokens::TOOLBAR_SEGMENTED_INNER_RADIUS))
            .font_family(crate::ui::FONT)
            .font_features(crate::ui::tabular_digits())
            .text_size(px(tokens::TEXT_SIZE_BODY * scale))
            .text_color(ink)
            .whitespace_nowrap()
            .w(px(zoom_w))
            .child(zoom)
            .when(!enabled, |item| {
                item.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            });
        let press: Press = Rc::new(cx.listener(|viewer, _: &ClickEvent, window, cx| {
            viewer.toggle_zoom_popover(window, cx);
        }));
        if enabled {
            display = if open {
                display.keyboard_control(theme)
            } else {
                display.keyboard_control_fill(theme, theme.bar.hover)
            }
            .control_states_in_group(theme.bar, held, Some(press_group("actual-size")))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(press_with(&press));
        }
        let display = full_height_press(
            track_button(display.app_tooltip(tip, ""), "actual-size", cx),
            "actual-size",
            enabled.then_some(&press),
            cx,
        )
        .when(enabled, |button| {
            crate::ui::menu::switch_on_press(
                button,
                move |_| open,
                cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                    viewer.open_zoom_popover(window, cx);
                }),
            )
        });

        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
            .when(layout.zoom_steps, |group| {
                group.child(self.icon_control(
                    Action::ZoomOut,
                    Some("ph:minus"),
                    true,
                    focus,
                    window,
                    cx,
                ))
            })
            .child(display)
            .when(layout.zoom_steps, |group| {
                group.child(self.icon_control(
                    Action::Reader(Command::Zoom),
                    Some("ph:plus"),
                    true,
                    focus,
                    window,
                    cx,
                ))
            })
            .into_any_element()
    }

    /// Stable's `PdfZoomDropdown.vue` popover: 7 preset chips + inline custom
    /// zoom `%` input, fit modes, Zoom to Area, Equalize Page Widths, and view modes.
    pub(crate) fn zoom_popover_layer(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let popover = self.controls.zoom_popover.as_ref()?;
        let field = popover.field.clone();
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let effective = self.scale(self.viewport);
        let trigger_bounds = self
            .buttons
            .iter()
            .find(|(id, _)| *id == "actual-size")
            .map(|(_, bounds)| *bounds);
        let popover_w = (tokens::PDF_ZOOM_MENU_WIDTH * scale)
            .min((f32::from(window.viewport_size().width) - 16.0).max(240.0));
        let anchor_pos = match trigger_bounds {
            Some(bounds) => point(
                (bounds.center().x - px(popover_w / 2.0)).max(px(8.0)),
                // Clears the toolbar's bottom line, like the menus beside it.
                bounds.bottom() + px(tokens::SPACE_3XL * scale),
            ),
            None => point(px(120.0), px(tokens::TOOLBAR_ROW_HEIGHT + 8.0)),
        };

        let chip_h = (tokens::ZOOM_CONTROL_MIN_HEIGHT * scale).round();
        let icon_sz = tokens::ZOOM_ICON_SIZE * scale;
        let text_sm = tokens::TEXT_SIZE_BODY_SM * scale;

        let make_preset = |preset: f64, label: &'static str, cx: &mut Context<Self>| {
            let is_active = (effective - preset).abs() < 0.01;
            div()
                .id(SharedString::from(format!("zoom-preset-{label}")))
                .role(Role::Button)
                .aria_label(label)
                .aria_toggled(gpui::Toggled::from(is_active))
                .keyboard_control(theme)
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_center()
                .h(px(chip_h))
                .rounded(px(tokens::RADIUS_MD))
                .border_1()
                .border_color(gpui::transparent_black())
                .text_size(px(text_sm))
                .text_color(theme.muted)
                .when(is_active, |chip| {
                    chip.font_weight(gpui::FontWeight::SEMIBOLD)
                })
                .cursor_default()
                .control_states(theme.raised.lifting(theme.text), is_active)
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.apply_zoom_preset(preset, window, cx);
                }))
                .child(label)
        };

        let field_focused = field.focus_handle(cx).is_focused(window);
        let focus_field = field.clone();
        let custom_cell = div()
            .id("zoom-custom-chip")
            .flex_1()
            .min_w_0()
            .relative()
            .flex()
            .items_center()
            .h(px(chip_h))
            .pl(px(4.0 * scale))
            .pr(px(18.0 * scale))
            .rounded(px(tokens::RADIUS_MD))
            .border_1()
            .border_color(if field_focused {
                theme.primary
            } else {
                theme.border
            })
            .bg(theme.chrome)
            .cursor_text()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                crate::ui::focus_on_press(&focus_field.focus_handle(cx), window, cx);
            })
            .child(field)
            .child(
                div()
                    .absolute()
                    .right(px(6.0 * scale))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .text_size(px(tokens::TEXT_SIZE_MICRO * scale))
                    .text_color(theme.dimmed)
                    .child("%"),
            );

        let toggle_button = |id: &'static str,
                             icon_name: &'static str,
                             badge: Option<&'static str>,
                             label: String,
                             aria_name: String,
                             is_active: bool,
                             action: Action,
                             cx: &mut Context<Self>| {
            let ink = if is_active {
                theme.primary
            } else {
                theme.muted
            };
            let icon_el = icons::svg(icon_name).map(|data| {
                let glyph = svg()
                    .data(data)
                    .size(px(icon_sz))
                    .flex_none()
                    .text_color(ink);
                if let Some(badge) = badge {
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(icon_sz))
                        .flex_none()
                        .child(glyph)
                        .child(
                            div()
                                .absolute()
                                .top(px(-2.0))
                                .right(px(-5.0))
                                .px(px(2.0))
                                .rounded_full()
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.elevated)
                                .text_size(px(9.0))
                                .line_height(px(10.0))
                                .text_color(ink)
                                .child(badge),
                        )
                        .into_any_element()
                } else {
                    glyph.into_any_element()
                }
            });
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(aria_name)
                .aria_toggled(gpui::Toggled::from(is_active))
                .keyboard_control(theme)
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.0 * scale))
                .h(px(chip_h))
                .px(px(8.0 * scale))
                .rounded(px(tokens::RADIUS_MD))
                .border_1()
                .border_color(gpui::transparent_black())
                .text_size(px(text_sm))
                .text_color(theme.muted)
                .when(is_active, |chip| {
                    chip.font_weight(gpui::FontWeight::SEMIBOLD)
                })
                .cursor_default()
                .control_states(theme.raised.lifting(theme.text), is_active)
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                    viewer.close_zoom_popover(super::FocusReturn::Page, window, cx);
                    viewer.run_action(action, Origin::Toolbar, window, cx);
                }))
                .children(icon_el)
                .child(div().whitespace_nowrap().child(label))
        };

        let fit_width = matches!(self.zoom, super::Zoom::FitWidth);
        let fit_height = matches!(self.zoom, super::Zoom::FitHeight);
        let single = self.view_mode == crate::layout::ViewMode::Single;
        let facing = self.view_mode == crate::layout::ViewMode::Facing;
        let facing_first = self.view_mode == crate::layout::ViewMode::FacingFirstSingle;

        let divider = || {
            div()
                .w_full()
                .h(px(tokens::ZOOM_MENU_SEPARATOR_HEIGHT))
                .flex_none()
                .bg(theme.border)
                .my(px(8.0 * scale))
        };

        let body = div()
            .id("zoom-popover-body")
            .flex()
            .flex_col()
            .p(px(8.0 * scale))
            .when_some(
                crate::ui::menu::toolbar_menu_max_height(window, anchor_pos.y),
                |panel, height| {
                    panel
                        .max_h((height - px(2.)).max(px(0.)))
                        .overflow_y_scroll()
                },
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(4.0 * scale))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0 * scale))
                            .child(make_preset(0.5, "50%", cx))
                            .child(make_preset(0.75, "75%", cx))
                            .child(make_preset(1.0, "100%", cx))
                            .child(make_preset(1.25, "125%", cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0 * scale))
                            .child(make_preset(1.5, "150%", cx))
                            .child(make_preset(2.0, "200%", cx))
                            .child(make_preset(3.0, "300%", cx))
                            .child(custom_cell),
                    ),
            )
            .child(divider())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.0 * scale))
                    .child(toggle_button(
                        "zoom-fit-width",
                        "ph:arrows-out-line-horizontal",
                        None,
                        text(cx, "zoom.fitWidth"),
                        text(cx, "zoom.fitWidth"),
                        fit_width,
                        Action::Reader(Command::FitWidth),
                        cx,
                    ))
                    .child(toggle_button(
                        "zoom-fit-height",
                        "ph:arrows-out-line-vertical",
                        None,
                        text(cx, "zoom.fitHeight"),
                        text(cx, "zoom.fitHeight"),
                        fit_height,
                        Action::Reader(Command::FitHeight),
                        cx,
                    )),
            )
            .child(
                div()
                    .mt(px(4.0 * scale))
                    .flex_none()
                    .flex()
                    .child(toggle_button(
                        "zoom-to-area-item",
                        "ph:selection-plus",
                        None,
                        text(cx, "zoom.zoomToArea"),
                        text(cx, "zoom.zoomToArea"),
                        self.area_armed,
                        Action::ZoomToArea,
                        cx,
                    )),
            )
            .child(
                div()
                    .mt(px(4.0 * scale))
                    .flex_none()
                    .flex()
                    .child(toggle_button(
                        "zoom-equalize-widths",
                        "ph:arrows-out-line-horizontal",
                        None,
                        text(cx, "zoom.equalizePageWidths"),
                        text(cx, "zoom.equalizePageWidths"),
                        self.equalize_widths,
                        Action::EqualizePageWidths,
                        cx,
                    )),
            )
            .child(divider())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(4.0 * scale))
                    .child(toggle_button(
                        "zoom-view-single",
                        "ph:file",
                        None,
                        text(cx, "zoom.singleShort"),
                        text(cx, "zoom.singlePage"),
                        single,
                        Action::ViewModeSingle,
                        cx,
                    ))
                    .child(toggle_button(
                        "zoom-view-facing",
                        "ph:book-open",
                        None,
                        text(cx, "zoom.facingShort"),
                        text(cx, "zoom.facingPages"),
                        facing,
                        Action::ViewModeFacing,
                        cx,
                    ))
                    .child(toggle_button(
                        "zoom-view-facing-first",
                        "ph:book-open",
                        Some("1"),
                        text(cx, "zoom.facingFirstShort"),
                        text(cx, "zoom.facingWithFirstSingle"),
                        facing_first,
                        Action::ViewModeFacingFirstSingle,
                        cx,
                    )),
            )
            .when(!single, |panel| {
                panel.child(
                    div()
                        .mt(px(4.0 * scale))
                        .flex_none()
                        .flex()
                        .child(toggle_button(
                            "zoom-right-to-left",
                            "ph:book-open",
                            None,
                            text(cx, "zoom.rightToLeftPages"),
                            text(cx, "zoom.rightToLeftPages"),
                            self.right_to_left(),
                            Action::RightToLeftPages,
                            cx,
                        )),
                )
            });

        let content = div()
            .id("zoom-popover")
            .debug_selector(|| "zoom-popover".to_owned())
            .role(Role::Dialog)
            .track_focus(&popover.focus)
            .aria_label(text(cx, "zoom.actualSize"))
            .w(px(popover_w))
            .rounded(px(tokens::RADIUS_LG))
            .border_1()
            .border_color(theme.border)
            .bg(theme.elevated)
            .shadow_md()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(
                cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                    if trigger_bounds.is_some_and(|b| b.contains(&event.position)) {
                        return;
                    }
                    let return_focus = if viewer
                        .controls
                        .zoom_popover
                        .as_ref()
                        .is_some_and(|popover| popover.focus.contains_focused(window, cx))
                    {
                        super::FocusReturn::Page
                    } else {
                        super::FocusReturn::None
                    };
                    viewer.commit_zoom_popover(return_focus, window, cx);
                }),
            )
            .child(body);

        Some(
            deferred(
                anchored()
                    .position(anchor_pos)
                    .snap_to_window_with_margin(px(crate::ui::menu::MENU_MARGIN))
                    .child(crate::ui::motion::menu_in(content, "zoom-popover-in")),
            )
            .with_priority(100)
            .into_any_element(),
        )
    }

    fn task_menu_trigger(
        &self,
        trigger: TaskTrigger,
        active_state: bool,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let label = text(cx, trigger.label_key);
        let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
        let open = self.menu_opened_by(trigger.id, cx);
        let held = if open {
            Held::Open
        } else {
            active_state.into()
        };
        let ink = if active_state {
            theme.primary
        } else {
            theme.text.opacity(0.86)
        };
        let has_label = trigger.show_label;
        let focus_handle = toolbar_button_focus(trigger.id, enabled, window, cx);
        let mut btn = div()
            .id(trigger.id)
            .role(Role::Button)
            .aria_label(label.clone())
            .aria_expanded(open)
            .track_focus(&focus_handle)
            .flex_none()
            .flex()
            .items_center()
            .gap(px((if has_label { 5.0 } else { 4.0 }) * scale))
            .h(px(control_h))
            .px(px((if has_label { 8.0 } else { 7.0 }) * scale))
            .rounded(px(tokens::TOOLBAR_BUTTON_RADIUS))
            .text_color(ink)
            .font_weight(gpui::FontWeight::MEDIUM)
            .when(active_state && !enabled, |item| theme.bar.mark_on(item))
            .when(!enabled, |item| {
                item.opacity(tokens::TOOLBAR_CONTROL_DISABLED_OPACITY)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            });
        if let Some(icon) = trigger.icon
            && let Some(data) = icons::svg(icon)
        {
            btn = btn.child(
                svg()
                    .data(data)
                    .size(px(16.0 * scale))
                    .flex_none()
                    .text_color(ink),
            );
        }
        if has_label {
            let rendered_label = SharedString::from(label.clone());
            #[cfg(test)]
            let rendered_label =
                chrome_layout_tests::capture_text(trigger.id, &label, rendered_label, cx);
            btn = btn.child(div().whitespace_nowrap().child(rendered_label));
        }
        if let Some(data) = icons::svg("ph:caret-down") {
            btn = btn.child(
                svg()
                    .data(data)
                    .size(px(tokens::TOOLBAR_SAVE_CHEVRON_SIZE * scale))
                    .flex_none()
                    .text_color(theme.muted),
            );
        }
        let (actions, id, key) = (trigger.actions, trigger.id, trigger.label_key);
        let press: Press = Rc::new(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
            viewer.open_command_menu(actions, id, key, window, cx);
        }));
        if enabled {
            btn = btn
                .keyboard_control(theme)
                .control_states_in_group(theme.bar, held, Some(press_group(id)))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(press_with(&press));
        }
        let btn = full_height_press(
            track_button(btn.app_tooltip(label, ""), id, cx),
            id,
            enabled.then_some(&press),
            cx,
        );
        if !enabled {
            return btn.into_any_element();
        }
        menu_trigger(btn, id, cx, move |viewer, window, cx| {
            viewer.open_command_menu(actions, id, key, window, cx);
        })
        .into_any_element()
    }

    fn set_button_bounds(&mut self, id: &'static str, rect: gpui::Bounds<gpui::Pixels>) {
        if let Some((_, existing)) = self.buttons.iter_mut().find(|(k, _)| *k == id) {
            *existing = rect;
        } else {
            self.buttons.push((id, rect));
        }
    }

    pub(in crate::viewport) fn header(
        &self,
        toolbar_width: gpui::Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use Action::*;
        use Command::*;

        let focus = self.visual_focus_state(window, cx);
        let active = &cx.global::<super::Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let toolbar = self.toolbar_state(toolbar_width, focus, window, cx);
        let layout = toolbar.layout;
        let has_document = toolbar.has_document;

        let bar = div()
            .id("reader-toolbar")
            .debug_selector(|| "reader-toolbar".to_owned())
            .role(Role::Toolbar)
            .aria_label(text(cx, "toolbar.readerToolbar"))
            .track_focus(&self.controls.toolbar_focus)
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(tokens::TOOLBAR_SECTION_GAP * scale))
            .px(px(tokens::SPACE_7XL * scale))
            .bg(theme.chrome)
            .border_b_1()
            .border_color(theme.border)
            .h(px((crate::viewport::TOOLBAR * scale).round()))
            .font_family(crate::ui::FONT)
            .text_size(px(13.0 * scale));

        let bar = if !has_document {
            // Stable (`PdfToolbar.vue` when `hasPdf == false`): serif `EVB Viewer`
            // title on the left, Settings + overflow menu (and Assistant if enabled)
            // on the right, with no Open Folder button.
            bar.child(
                div()
                    .id("title")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .pl(px(tokens::SPACE_SM * scale))
                    .font_family(crate::ui::display_font(cx))
                    .text_size(px(tokens::TEXT_SIZE_TITLE_LG * scale))
                    .text_color(theme.text)
                    .font_weight(gpui::FontWeight::NORMAL)
                    .child(text(cx, "app.title")),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                    .child(self.split_view_control("split-view", window, cx))
                    .when(focus.assistant_enabled, |row| {
                        row.child(self.control(ToggleAssistant, focus, window, cx))
                    })
                    .child(self.control(Reader(Settings), focus, window, cx))
                    .child(self.icon_control(
                        Menu,
                        Some("ph:dots-three"),
                        false,
                        focus,
                        window,
                        cx,
                    )),
            )
        } else {
            let control_h = (tokens::TOOLBAR_CONTROL_SIZE * scale).round();
            let mut left = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(tokens::TOOLBAR_SECTION_GAP * scale));

            if layout.edges {
                left = left.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                        .child(self.control(Reader(ToggleSidebar), focus, window, cx))
                        .child(self.control(Find, focus, window, cx)),
                );
            }
            if layout.save || layout.print {
                let mut file = div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(tokens::TOOLBAR_GROUP_GAP * scale));
                if layout.save {
                    file = file.child(self.save_split_control(focus, window, cx));
                }
                if layout.print {
                    file = file.child(self.control(Reader(Print), focus, window, cx));
                }
                left = left.child(file);
            }
            // Keep Undo/Redo mounted as long as edit history exists so a
            // temporary block (Save, dialog, label commit) or DjVu view never shifts controls.
            if layout.history {
                let has_edit_history =
                    Reader(Undo).state(focus).visible && (focus.undo || focus.redo);
                if has_edit_history {
                    left = left.child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                            .child(self.control(Reader(Undo), focus, window, cx))
                            .child(self.control(Reader(Redo), focus, window, cx)),
                    );
                } else {
                    left = left.child(
                        div()
                            .flex_none()
                            .w(px(control_h * 2.0 + tokens::TOOLBAR_GROUP_GAP * scale))
                            .h(px(control_h)),
                    );
                }
            }

            let mut center = div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(tokens::TOOLBAR_SECTION_GAP * scale));

            if layout.nav_history {
                let has_nav_history = focus.back || focus.forward;
                if has_nav_history {
                    center = center.child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                            .child(self.icon_control(
                                Reader(NavigateBack),
                                None,
                                true,
                                focus,
                                window,
                                cx,
                            ))
                            .child(self.icon_control(
                                Reader(NavigateForward),
                                None,
                                true,
                                focus,
                                window,
                                cx,
                            )),
                    );
                } else {
                    let seg_w = (control_h * 0.85).round();
                    center = center.child(
                        div()
                            .flex_none()
                            .w(px(seg_w * 2.0 + tokens::TOOLBAR_GROUP_GAP * scale))
                            .h(px(control_h)),
                    );
                }
            }

            let (page_group, _) = self.page_control_group(layout, focus, window, cx);
            center = center.child(
                div()
                    .flex_shrink_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(4.0 * scale))
                    .child(page_group)
                    .child(
                        toolbar_separator(theme, scale)
                            .debug_selector(|| "page-zoom-separator".to_owned()),
                    )
                    .child(self.zoom_control_group(layout, focus, window, cx)),
            );

            if layout.fit {
                center = center.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                        .child(self.control(Reader(FitWidth), focus, window, cx))
                        .child(self.control(Reader(FitHeight), focus, window, cx))
                        .when(layout.continuous_scroll, |group| {
                            group.child(self.control(Reader(ContinuousScroll), focus, window, cx))
                        }),
                );
            }

            let mut right = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(tokens::TOOLBAR_SECTION_GAP * scale));

            // The Hand and Text selection are one choice of two. A note is an action that ends, so
            // it stands behind the divider, before the other annotation tools.
            let mut note = layout
                .interaction
                .then(|| self.icon_control(Reader(QuickNote), None, false, focus, window, cx));
            if layout.interaction {
                right = right
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                            .child(self.control(Reader(DragMode), focus, window, cx))
                            .child(self.icon_control(
                                Reader(TextSelect),
                                Some("ph:cursor-text"),
                                false,
                                focus,
                                window,
                                cx,
                            )),
                    )
                    .child(toolbar_separator(theme, scale));
            }

            if let Some(tasks) = toolbar.tasks {
                let show_label = tasks == TaskTriggers::Labels;
                right = right
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                            .children(note.take())
                            .child(self.task_menu_trigger(
                                TaskTrigger {
                                    id: "toolbar-annotate",
                                    label_key: "mobile.annotate",
                                    icon: (!show_label || layout.fit).then_some("ph:pen-nib"),
                                    show_label,
                                    actions: super::ANNOTATE_MENU,
                                },
                                focus.tool.is_some_and(|tool| {
                                    tool != Reader(QuickNote) || !layout.interaction
                                }),
                                focus.document.is_some(),
                                window,
                                cx,
                            ))
                            .child(self.task_menu_trigger(
                                TaskTrigger {
                                    id: "toolbar-scan-ocr",
                                    label_key: "toolbar.scanAndOcr",
                                    icon: (!show_label).then_some(icons::SCAN_TEXT),
                                    show_label,
                                    actions: super::SCAN_OCR_MENU,
                                },
                                focus.scan || focus.review,
                                focus.document.is_some(),
                                window,
                                cx,
                            )),
                    )
                    .child(toolbar_separator(theme, scale));
            }

            let fullscreen_icon = if focus.fullscreen {
                Some("ph:corners-in")
            } else {
                Some("ph:corners-out")
            };
            let mut edges = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(tokens::TOOLBAR_GROUP_GAP * scale))
                .children(note.take());
            if layout.edges {
                edges = edges.child(self.split_view_control("split-view", window, cx));
            }
            if layout.fullscreen {
                edges = edges.child(self.icon_control(
                    Reader(Fullscreen),
                    fullscreen_icon,
                    false,
                    focus,
                    window,
                    cx,
                ));
            }
            if layout.edges && focus.assistant_enabled {
                edges = edges.child(self.control(ToggleAssistant, focus, window, cx));
            }
            if layout.settings {
                edges = edges.child(self.control(Reader(Settings), focus, window, cx));
            }
            edges = edges.child(self.icon_control(
                Menu,
                Some("ph:dots-three"),
                false,
                focus,
                window,
                cx,
            ));
            right = right.child(edges);

            bar.child(left).child(center).child(right)
        };

        let viewer_entity = cx.entity();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .on_children_prepainted(move |_, window, cx| {
                let viewer_entity = viewer_entity.clone();
                window.defer(cx, move |window, cx| {
                    let page_focus = viewer_entity.update(cx, |viewer, cx| {
                        if viewer.controls.toolbar_focus.contains_focused(window, cx) {
                            viewer.controls.toolbar_focused = window.focused(cx);
                            None
                        } else if let Some(prev) = viewer.controls.toolbar_focused.take()
                            && window.focused(cx).as_ref() == Some(&prev)
                            && viewer.document.is_some()
                        {
                            Some(viewer.focus.clone())
                        } else {
                            None
                        }
                    });
                    if let Some(page_focus) = page_focus {
                        window.focus(&page_focus, cx);
                    }
                });
            })
            .child(bar)
            .into_any_element()
    }

    /// What the opening mark says, on the pill and on the Start page's line.
    fn opening_label(&self, cx: &App) -> Option<String> {
        let pending = application::pending(cx);
        if pending > 1 {
            let strings = &cx.global::<Settings>().active.strings;
            return Some(strings.count("emptyState.itemsCount", pending));
        }
        let file = if pending == 1 {
            application::pending_file(cx).map(|name| name.to_string_lossy())
        } else if matches!(self.status, Status::Opening) {
            self.options
                .file
                .as_deref()
                .and_then(|p| p.file_name())
                .map(|name| name.to_string_lossy())
        } else if self.presenting_first_picture() {
            Some(self.title(cx).into())
        } else {
            return None;
        };
        let message = text(cx, "emptyState.openingDocument");
        Some(match file {
            Some(name) => format!("{message}  \u{2068}{name}\u{2069}"),
            None => message,
        })
    }

    /// On the Start page the mark takes the place of the hint beside Open File,
    /// in the hint's own bounds, so nothing moves.
    fn start_hint(&self, hint: String, cx: &App) -> gpui::Div {
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let label = self
            .opening_label(cx)
            .filter(|_| self.opening_delay.is_shown());
        div()
            .relative()
            .flex_1()
            .min_w(px(180.0 * scale))
            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
            .text_color(theme.muted)
            .child(
                div()
                    .when(cfg!(test), |el| el.debug_selector(|| "start-hint".into()))
                    .w_full()
                    .whitespace_normal()
                    .when(label.is_some(), |el| el.invisible())
                    .child(hint),
            )
            .when_some(label, |el, label| {
                el.child(
                    opening_status(label, application::pending(cx) != 0, theme, scale, cx)
                        .absolute()
                        .inset_0(),
                )
            })
    }

    /// A queued path has no tab yet. Matches Stable's `DocumentOpeningOverlay.vue`:
    /// revealed only after `LOADING_REVEAL_DELAY` (300 ms), rendered as a plain
    /// spinner and muted label with no card or static progress bar, and never
    /// shown on the same frame the page paints.
    pub(in crate::viewport) fn opening_indicator(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // Combine can cover the Start hint while another picture is still opening.
        let in_start = !self.is_combine_page() && self.keeping_start_while_opening(cx);
        if !self.opening_delay.is_shown() || in_start {
            return None;
        }
        let label = self.opening_label(cx)?;
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let scale = active.scale();
        let over_page_surface = self.controls.settings_page.is_some()
            || self.controls.combine_page.is_some()
            || self.controls.task_manager_page.is_some();
        let status = opening_status(label, application::pending(cx) != 0, theme, scale, cx)
            .max_w_full()
            .when(over_page_surface, |el| {
                el.px_3()
                    .py_1p5()
                    .rounded_full()
                    .bg(theme.overlay)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_sm()
            });
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .px_6()
                .child(crate::ui::motion::overlay_in(status, "opening-in"))
                .into_any_element(),
        )
    }

    #[cfg(test)]
    pub(crate) fn notice(&self, cx: &mut Context<Self>) -> Option<ToastItem> {
        let entity = cx.entity();
        self.notice_toasts("test", &entity, cx).into_iter().next()
    }

    fn current_undo_notice(&self, notice: super::UndoNotice, cx: &App) -> bool {
        self.controls
            .undo_notice
            .is_some_and(|now| now.seq == notice.seq)
            && self
                .shared()
                .and_then(|shared| shared.read(cx).edits.as_ref())
                .is_some_and(|edits| edits.content() == notice.content && edits.can_undo())
    }

    fn page_undo_available(&self, notice: super::UndoNotice, cx: &App) -> bool {
        let Some(shared) = self.shared().map(|doc| doc.read(cx)) else {
            return false;
        };
        let Some(edits) = self.document.as_ref().and_then(|doc| doc.edits.as_ref()) else {
            return false;
        };
        !self.reopening()
            && !self.editor.busy()
            && !self.editor.composing()
            && self.editor.image.is_none()
            && !self.review_open()
            && !self.scan_open()
            && !self.modal_open(cx)
            && !self.controls.picking()
            && !self.converting()
            && application::update::accepting(cx)
            && shared.pages_blocked().is_none()
            && !shared.has_open_note()
            && !shared.has_open_picture()
            && shared.current(self.shown_generation()).is_ok()
            && edits.content() == notice.content
            && edits.can_undo()
            && edits.editable()
            && shared.edits.as_ref().is_some_and(|live| {
                live.shares_store(edits) && live.generation() == edits.generation()
            })
    }

    pub(in crate::viewport) fn notice_toasts(
        &self,
        tab_id: &str,
        viewer: &gpui::Entity<Viewer>,
        cx: &App,
    ) -> Vec<ToastItem> {
        let mut items = Vec::new();
        let weak = viewer.downgrade();

        if let Some(silent) = self.silent() {
            let key = match (silent.arrives, silent.unsaved) {
                (true, true) => "errors.workspace.fileArrivesDescription",
                (true, false) => "errors.workspace.fileArrivesFileDescription",
                (false, true) => "errors.workspace.driveSilentDescription",
                (false, false) => "errors.workspace.driveSilentFileDescription",
            };
            let tone = if silent.arrives {
                ToastTone::Info
            } else {
                ToastTone::Warning
            };
            let notice = text(cx, key).replace("{fileName}", &self.title(cx));
            let mut item = ToastItem::new(format!("viewer-drive-{tab_id}"), tone, notice)
                .lifetime(ToastLifetime::Persistent)
                .dismissible(false);
            if !silent.asking && !silent.arrives {
                let retry_viewer = weak.clone();
                let retry = move |_: &mut Window, cx: &mut App| {
                    // The search for tabs sharing this draft must also read the clicked window.
                    let weak = retry_viewer.clone();
                    cx.defer(move |cx| {
                        if let Some(viewer) = weak.upgrade() {
                            crate::workspace::session::ask_drive_again(&viewer, cx);
                        }
                    });
                };
                let label = text(cx, "common.retry");
                item = item.action(ToastAction::new("retry-drive", label, retry).primary());
            }
            items.push(item);
        }

        if self.save_hangs(cx) {
            let kept = self
                .shared()
                .is_some_and(|shared| shared.read(cx).is_kept_beside_save());
            let key = if kept {
                "errors.save.takesLongKept"
            } else {
                "errors.save.takesLong"
            };
            let notice = text(cx, key).replace("{fileName}", &self.title(cx));
            let id = format!("viewer-long-save-{tab_id}");
            let item = ToastItem::new(id, ToastTone::Warning, notice);
            items.push(item.lifetime(ToastLifetime::Persistent).dismissible(false));
        }

        // Stable's XFA notice: it stays until closed or the document goes.
        if let Some(document) = &self.document
            && let Some(form) = document.xfa_form()
            && self.controls.xfa_dismissed.as_ref() != Some(&document.path)
        {
            let path = document.path.clone();
            let dismiss_viewer = weak.clone();
            let description = match form {
                XfaForm::Pure => "errors.file.xfaFormUnsupportedDescription",
                XfaForm::Hybrid => "errors.file.xfaHybridFormUnsupportedDescription",
            };
            items.push(
                ToastItem::new(
                    format!("viewer-xfa-{tab_id}"),
                    ToastTone::Warning,
                    text(cx, "errors.file.xfaFormUnsupportedTitle"),
                )
                .description(text(cx, description))
                .lifetime(ToastLifetime::Persistent)
                .on_dismiss(move |_, cx| {
                    let _ = dismiss_viewer.update(cx, |viewer, cx| {
                        viewer.controls.xfa_dismissed = Some(path.clone());
                        cx.notify();
                    });
                }),
            );
        }

        if let Some(notice) = self.controls.undo_notice
            && (notice.pages.is_none() || !self.keeping_start_while_opening(cx))
            && self.current_undo_notice(notice, cx)
        {
            let clear = move |viewer: &mut Viewer, cx: &mut Context<Viewer>| {
                if viewer
                    .controls
                    .undo_notice
                    .is_some_and(|now| now.seq == notice.seq)
                {
                    viewer.controls.undo_notice = None;
                    cx.notify();
                }
            };
            let (id, title) = match notice.pages {
                Some((key, count)) => (
                    "page-op",
                    cx.global::<Settings>().active.strings.count(key, count),
                ),
                None => ("annotation-removed", text(cx, "annotations.removed")),
            };
            let dismiss = weak.clone();
            let expire = weak.clone();
            let mut toast = ToastItem::new(format!("viewer-{id}-{tab_id}"), ToastTone::Info, title)
                .revision(notice.seq)
                .lifetime(ToastLifetime::SavedFile)
                .on_dismiss(move |_, cx| {
                    let _ = dismiss.update(cx, clear);
                })
                .on_expire(move |cx| {
                    let _ = expire.update(cx, clear);
                });
            if notice.pages.is_none() || self.page_undo_available(notice, cx) {
                let undo = weak.clone();
                toast = toast.action(
                    ToastAction::new("undo", text(cx, "menu.undo"), move |window, cx| {
                        let _ = undo.update(cx, |viewer, cx| {
                            if !viewer.current_undo_notice(notice, cx) {
                                clear(viewer, cx);
                                return;
                            }
                            if notice.pages.is_some() {
                                if !viewer.page_undo_available(notice, cx) {
                                    return;
                                }
                                viewer.commit_inline_editors(window, cx);
                                if !viewer.current_undo_notice(notice, cx)
                                    || !viewer.page_undo_available(notice, cx)
                                    || !Action::Reader(Command::Undo)
                                        .state(viewer.focus_state(window, cx))
                                        .enabled
                                {
                                    return;
                                }
                            }
                            viewer.history(false, cx);
                            if !viewer.current_undo_notice(notice, cx) {
                                clear(viewer, cx);
                            }
                        });
                    })
                    .primary(),
                );
            }
            items.push(toast);
        }

        if let Some(id) = self.controls.form_notice
            && self.document.as_ref().is_some_and(|doc| doc.id == id)
        {
            let close = move |viewer: &gpui::WeakEntity<Viewer>, cx: &mut App| {
                let _ = viewer.update(cx, |viewer, cx| {
                    if viewer.controls.form_notice == Some(id) {
                        viewer.controls.form_notice = None;
                        cx.notify();
                    }
                });
            };
            let (dismissed, expired) = (weak.clone(), weak.clone());
            let mut item = ToastItem::new(
                format!("viewer-form-{tab_id}-{id}"),
                ToastTone::Info,
                text(cx, "annotations.formFieldTitle"),
            )
            // Long enough to reach the button.
            .lifetime(ToastLifetime::Failure)
            .on_dismiss(move |_, cx| close(&dismissed, cx))
            .on_expire(move |cx| close(&expired, cx));
            if self.can_annotate() {
                let place = weak.clone();
                item = item
                    .description(text(cx, "annotations.formFieldDescription"))
                    .action(ToastAction::new(
                        "form-text-box",
                        text(cx, "annotations.formFieldAction"),
                        move |window, cx| {
                            let _ = place.update(cx, |viewer, cx| {
                                if viewer.controls.form_notice != Some(id)
                                    || viewer.document.as_ref().is_none_or(|doc| doc.id != id)
                                {
                                    return;
                                }
                                viewer.controls.form_notice = None;
                                cx.notify();
                                if viewer.can_annotate()
                                    && viewer.tool_in_hand(cx)
                                        != Some(crate::viewport::editor::Tool::Text)
                                {
                                    viewer.platform(Action::TextBox, window, cx);
                                }
                            });
                        },
                    ));
            }
            items.push(item);
        }

        if let Some((reason, detail)) = self.controls.copy_notice.clone() {
            let dismiss_viewer = weak.clone();
            let expire_viewer = weak.clone();
            items.push(
                {
                    let mut item = ToastItem::error(
                        format!("viewer-copy-{tab_id}"),
                        text(
                            cx,
                            match reason.key() {
                                "errors.copy.partial"
                                | "errors.copy.partialTotal"
                                | "errors.copy.truncated"
                                | "annotations.partlyReadMarks" => "errors.runtime.copied",
                                _ => "assistant.copyFailed",
                            },
                        ),
                        Some(reason.render(&cx.global::<Settings>().active.strings)),
                        detail,
                    );
                    item.tone = ToastTone::Warning;
                    item
                }
                .lifetime(ToastLifetime::Failure)
                .on_dismiss(move |_, cx| {
                    let _ = dismiss_viewer.update(cx, |viewer, cx| {
                        viewer.controls.copy_notice = None;
                        cx.notify();
                    });
                })
                .on_expire(move |cx| {
                    let _ = expire_viewer.update(cx, |viewer, cx| {
                        viewer.controls.copy_notice = None;
                        cx.notify();
                    });
                }),
            );
        }

        if let Some((key, path, reason)) = &self.controls.error {
            let retry = if !key.starts_with("errors.recent.") {
                path.clone().filter(|p| p.is_absolute())
            } else {
                None
            };
            let file = path
                .as_ref()
                .and_then(|p| p.file_name())
                .unwrap_or_default()
                .to_string_lossy();
            let message = text(cx, key);
            let title = if message.contains("{name}") {
                message.replace("{name}", &format!("\u{2068}{file}\u{2069}"))
            } else if file.is_empty() {
                message
            } else {
                format!("{message}  \u{2068}{file}\u{2069}")
            };
            let details = match (
                path.as_ref().map(|p| p.display().to_string()),
                reason.as_deref().filter(|r| !r.trim().is_empty()),
            ) {
                (Some(path), Some(reason)) => Some(format!("{path}\n{reason}")),
                (Some(path), None) => Some(path),
                (None, Some(reason)) => Some(reason.to_owned()),
                (None, None) => None,
            };
            let id = format!("viewer-error-{tab_id}");
            // Stable tells a gone Recent file as a titled warning, not as a failure.
            let mut item = if *key == "errors.recent.notFoundDescription" {
                let heading = text(cx, "errors.recent.notFoundTitle");
                ToastItem::new(id, ToastTone::Warning, heading).description(title)
            } else {
                ToastItem::error(id, title, Option::<String>::None, details)
            };
            if let Some(path) = retry {
                let picture = self.tab.picture_open.as_ref().map(|_| self.next_document);
                let retry_viewer = weak.clone();
                item = item.action(
                    ToastAction::new("retry-open", text(cx, "common.retry"), move |_, cx| {
                        let _ = retry_viewer.update(cx, |viewer, cx| {
                            if let Some(id) = picture {
                                if viewer.next_document == id && viewer.tab.picture_open.is_some() {
                                    viewer.controls.error = None;
                                    viewer.start_open(path.clone(), cx);
                                }
                                return;
                            }
                            viewer.controls.error = None;
                            if viewer.document.is_none() {
                                viewer.status = Status::Empty;
                            }
                            application::submit(vec![path.clone()], cx);
                        });
                    })
                    .primary(),
                );
            }
            let dismiss_viewer = weak.clone();
            let expire_viewer = weak.clone();
            item = item
                .on_dismiss(move |_, cx| {
                    let _ = dismiss_viewer.update(cx, |viewer, cx| viewer.clear_error(cx));
                })
                .on_expire(move |cx| {
                    let _ = expire_viewer.update(cx, |viewer, cx| viewer.clear_error(cx));
                });
            items.push(item);
        }

        if let Status::Failed(error) = &self.status {
            let title = text(cx, "errors.file.open");
            let reason = error.to_string();
            let details = Some(self.options.file.as_ref().map_or_else(
                || reason.clone(),
                |path| format!("{}\n{reason}", path.display()),
            ));
            let keep_unsaved =
                self.controls.error.is_none() && self.retained_output() && self.unsaved(cx);
            let mut item = ToastItem::error(
                format!("viewer-open-{tab_id}"),
                title,
                Some(text(cx, "errors.file.openDescription")),
                details,
            )
            .lifetime(if keep_unsaved {
                ToastLifetime::Persistent
            } else {
                ToastLifetime::Failure
            });
            if keep_unsaved {
                let action = Action::Reader(Command::SaveAs);
                let label = text(cx, action.descriptor().1);
                let save_viewer = weak.clone();
                item = item.action(
                    ToastAction::new("save-output", label, move |window, cx| {
                        let _ = save_viewer.update(cx, |viewer, cx| {
                            viewer.dispatch(action, Origin::Toolbar, None, window, cx);
                        });
                    })
                    .primary(),
                );
            }
            if let Some(path) = self.options.file.clone() {
                let retry_viewer = weak.clone();
                let mut retry =
                    ToastAction::new("retry-open", text(cx, "common.retry"), move |_, cx| {
                        let _ = retry_viewer.update(cx, |viewer, cx| {
                            if viewer.controls.error.is_none() && viewer.retained_output() {
                                if viewer.accepts_input()
                                    && let Some(shared) = viewer.shared()
                                {
                                    let path = shared.read(cx).view_path();
                                    viewer.editor.reset_tools();
                                    viewer.start_open(path, cx);
                                }
                                return;
                            }
                            viewer.controls.error = None;
                            if viewer.document.is_none() {
                                viewer.status = Status::Empty;
                            }
                            application::submit(vec![path.clone()], cx);
                        });
                    });
                if !keep_unsaved {
                    retry = retry.primary();
                }
                item = item.action(retry);
            }
            let dismiss_viewer = weak.clone();
            let expire_viewer = weak.clone();
            item = item
                .on_dismiss(move |_, cx| {
                    let _ = dismiss_viewer.update(cx, |viewer, cx| viewer.clear_error(cx));
                })
                .on_expire(move |cx| {
                    let _ = expire_viewer.update(cx, |viewer, cx| viewer.clear_error(cx));
                });
            items.push(item);
        }

        if let Some(problem) = &self.health.problem {
            // G08: the page could not be displayed, with why and Retry.
            let title = format!(
                "{}  {}  ·  {}",
                text(cx, "annotations.page"),
                problem.page,
                text(cx, "common.pageRenderFailed"),
            );
            let detail = problem
                .notice
                .render(&cx.global::<Settings>().active.strings);
            let technical = format!(
                "Page {} ({}): {}",
                problem.page, problem.reason, problem.detail
            );
            let dismiss_viewer = weak.clone();
            let expire_viewer = weak.clone();
            let retry_viewer = weak.clone();
            items.push(
                ToastItem::error(
                    format!("viewer-render-{tab_id}"),
                    title,
                    Some(detail),
                    Some(technical),
                )
                .action(
                    ToastAction::new("retry-render", text(cx, "common.retry"), move |_, cx| {
                        let _ = retry_viewer.update(cx, |viewer, cx| viewer.retry_render(cx));
                    })
                    .primary(),
                )
                .on_dismiss(move |_, cx| {
                    let _ = dismiss_viewer.update(cx, |viewer, cx| viewer.clear_error(cx));
                })
                .on_expire(move |cx| {
                    let _ = expire_viewer.update(cx, |viewer, cx| viewer.clear_error(cx));
                }),
            );
        }

        if let Some(doc) = self.shared()
            && let Some(error) = doc.read(cx).recovery_failure()
        {
            // W08: recovery protection failures stay until explicitly dismissed.
            let title = text(cx, "errors.workspace.recoveryProtectionTitle");
            let strings = &cx.global::<Settings>().active.strings;
            let description = strings.unprotected_edits(error, self.title(cx).to_string());
            items.push(
                ToastItem::error(
                    format!("viewer-recovery-{}", doc.entity_id()),
                    title,
                    Some(description),
                    Some(format!("[{}] {}", error.code, error.message)),
                )
                .lifetime(ToastLifetime::Persistent),
            );
        }

        if self.health.problem.is_none()
            && let Some(document) = &self.document
            && document.source.unavailable(self.page)
        {
            let title = format!(
                "{}  {}  ·  {}",
                text(cx, "annotations.page"),
                self.page,
                text(cx, "common.pageRenderFailed")
            );
            items.push(ToastItem::error(
                format!("viewer-unavailable-{tab_id}"),
                title,
                Option::<String>::None,
                Option::<String>::None,
            ));
        }

        // Beside the editor's own notice: a Save can have both to tell.
        if self.editor.recovered_left
            && self
                .shared()
                .is_some_and(|shared| shared.read(cx).saved_without_waiting())
        {
            let dismiss_viewer = weak.clone();
            items.push(
                ToastItem::new(
                    format!("viewer-recovered-{tab_id}"),
                    ToastTone::Warning,
                    text(cx, "errors.save.savedWithoutRecovered"),
                )
                .lifetime(ToastLifetime::Persistent)
                .on_dismiss(move |_, cx| {
                    let _ = dismiss_viewer.update(cx, |viewer, cx| {
                        viewer.editor.recovered_left = false;
                        cx.notify();
                    });
                }),
            );
        }

        if let Some(shared) = self.shared().filter(|s| s.read(cx).disk_change.is_some()) {
            let doc = shared.read(cx);
            let busy = self.busy_for_reopen(cx) || doc.runs_a_job();
            let (tone, key) = if busy {
                (ToastTone::Warning, "errors.file.changedWhileBusy")
            } else if self.shows_unsaved(cx) || doc.unsaved() {
                (ToastTone::Error, "errors.save.originalChanged")
            } else {
                (ToastTone::Error, "errors.save.fileChanged")
            };
            let mut item =
                ToastItem::new(format!("viewer-disk-change-{tab_id}"), tone, text(cx, key))
                    .lifetime(ToastLifetime::Persistent);
            if !busy {
                if !self.editor.busy() {
                    item = item.action(self.save_as_toast_action(&weak, cx));
                }
                let clear = shared.clone();
                item = item
                    .on_dismiss(move |_, cx| clear.update(cx, |d, cx| d.set_disk_change(None, cx)));
            }
            items.push(item);
        }

        if let Some(toast) = self.editor_toast(tab_id, &weak, cx) {
            items.push(toast);
        }

        items
    }

    fn save_as_toast_action(&self, weak: &gpui::WeakEntity<Viewer>, cx: &App) -> ToastAction {
        let save_viewer = weak.clone();
        let target = self.document.as_ref().map(|doc| doc.id);
        ToastAction::new(
            "save-refusal-as",
            text(cx, "toolbar.saveAs"),
            move |window, cx| {
                let _ = save_viewer.update(cx, |viewer, cx| {
                    viewer.dispatch(
                        Action::Reader(Command::SaveAs),
                        Origin::Toolbar,
                        target,
                        window,
                        cx,
                    );
                });
            },
        )
        .primary()
    }

    fn editor_toast(
        &self,
        tab_id: &str,
        weak: &gpui::WeakEntity<Viewer>,
        cx: &App,
    ) -> Option<ToastItem> {
        let notice = self.editor.feedback_state()?;
        let notice_key = Some(notice.key());
        let sticky_draft = self.editor.composing_sticky_note();
        if notice_key == Some("annotations.placeHint")
            || (sticky_draft
                && matches!(
                    notice_key,
                    Some("noteWindow.writeNote" | "noteWindow.saving")
                ))
        {
            return None;
        }
        let title = notice.render(&cx.global::<Settings>().active.strings);
        if title.is_empty() {
            return None;
        }
        let id = format!("viewer-editor-{tab_id}");
        if notice_key == Some("noteWindow.saving") && !self.visual_busy_shown(cx) {
            return None;
        }
        if matches!(
            notice_key,
            Some("pageOps.operationInProgress" | "noteWindow.saving")
        ) {
            return Some(
                ToastItem::new(id, ToastTone::Info, title)
                    .lifetime(ToastLifetime::Persistent)
                    .dismissible(false),
            );
        }
        let mut item = if matches!(
            notice_key,
            Some("noteWindow.writeNote" | "pageOps.canceled")
        ) {
            ToastItem::new(id, ToastTone::Info, title)
        } else {
            let kept_original = self.editor.feedback_persistent_warning();
            if kept_original {
                {
                    let mut item = ToastItem::error(
                        id,
                        title,
                        Option::<String>::None,
                        self.editor.feedback_detail().map(str::to_owned),
                    )
                    .lifetime(ToastLifetime::Persistent);
                    item.tone = ToastTone::Warning;
                    item
                }
            } else {
                ToastItem::error(
                    id,
                    title,
                    Option::<String>::None,
                    self.editor.feedback_detail().map(str::to_owned),
                )
            }
        };
        // Page failures use Unchanged and never offer a save action. A failed Save
        // always asks for a fresh choice, even if a linked view has since saved.
        let is_refused = matches!(
            notice,
            NoticeText::Key(key) | NoticeText::EditsOpen(key) if matches!(
                *key,
                "errors.file.onlineOnly"
                    | "errors.save.originalChanged"
                    | "errors.save.fileChanged"
                    | "errors.save.fileReadOnly"
                    | "errors.save.permissionDenied"
                    | "errors.save.fileBusy"
                    | "errors.save.driveSilent"
                    | "errors.save.choiceTimedOut"
                    | "errors.save.writeFailed"
                    | "errors.save.otherFailure"
            )
        );
        // A copy that failed is asked for once more, not a Save As.
        let failed_copy = is_refused && self.editor.is_copy_refused();
        if is_refused && !failed_copy && !self.editor.busy() && self.shared().is_some() {
            item = item.action(self.save_as_toast_action(weak, cx));
        }
        if (failed_copy || notice_key == Some("errors.save.otherUnknown")) && !self.editor.busy() {
            let (copy, again) = (weak.clone(), weak.clone());
            // The notice can outlast its document and the attempt it tells of.
            let told = self.told_failure();
            item = item
                .lifetime(ToastLifetime::Persistent)
                .action(
                    ToastAction::new(
                        "save-new-copy",
                        text(cx, "localPdf.saveCopy"),
                        move |window, cx| {
                            let _ = copy.update(cx, |viewer, cx| {
                                if viewer.told_failure() == told {
                                    viewer.ask_new_copy(window, cx);
                                }
                            });
                        },
                    )
                    .primary(),
                )
                .action(ToastAction::new(
                    "save-again",
                    text(cx, "common.retry"),
                    move |window, cx| {
                        let _ = again.update(cx, |viewer, cx| {
                            if viewer.told_failure() == told {
                                viewer.save_again(window, cx);
                            }
                        });
                    },
                ));
        }
        if notice_key == Some("zoom.memoryLimited")
            && self
                .failed_zoom
                .is_some_and(|f| f.reason == FailedZoomReason::Memory)
        {
            let retry_viewer = weak.clone();
            item = item.lifetime(ToastLifetime::Persistent).action(
                ToastAction::new("zoom-retry", text(cx, "common.retry"), move |_, cx| {
                    let _ = retry_viewer.update(cx, |viewer, cx| viewer.retry_failed_zoom(cx));
                })
                .primary(),
            );
        }
        if item.tone == ToastTone::Error && self.missed_reopen(cx) {
            let retry_viewer = weak.clone();
            item = item.lifetime(ToastLifetime::Persistent).action(
                ToastAction::new("reopen-retry", text(cx, "common.retry"), move |_, cx| {
                    let _ = retry_viewer.update(cx, |viewer, cx| viewer.retry_reopen(cx));
                })
                .primary(),
            );
        }
        let dismiss_viewer = weak.clone();
        let expire_viewer = weak.clone();
        Some(
            item.on_dismiss(move |_, cx| {
                let _ = dismiss_viewer.update(cx, |viewer, cx| {
                    let _ = viewer.take_failed_zoom(Some(FailedZoomReason::Memory));
                    viewer.editor.feedback_key("");
                    cx.notify();
                });
            })
            .on_expire(move |cx| {
                let _ = expire_viewer.update(cx, |viewer, cx| {
                    let _ = viewer.take_failed_zoom(Some(FailedZoomReason::Memory));
                    viewer.editor.feedback_key("");
                    cx.notify();
                });
            }),
        )
    }

    pub(crate) fn update_toast(dialog_open: bool, cx: &App) -> Option<ToastItem> {
        // Never sit an update toast above the Updates modal.
        if dialog_open {
            return None;
        }
        let toast = update::toast(cx)?;
        let seq = toast.seq;
        let click = |command| {
            let shown = update::offer_frame(cx);
            move |_: &mut Window, cx: &mut App| {
                if update::toast(cx).is_some_and(|t| t.seq == seq) {
                    update::perform_shown(command, &shown, cx);
                }
            }
        };
        let id = match &toast.kind {
            update::UpdateToastKind::UpToDate(update::UpToDateStatus::Current { .. }) => {
                "app-update-current".to_owned()
            }
            update::UpdateToastKind::Applied { .. } => "app-update-applied".to_owned(),
            _ => format!("app-update-{seq}"),
        };
        let strings = &cx.global::<Settings>().active.strings;
        let mut item = match toast.kind {
            update::UpdateToastKind::OfferAvailable { version } => {
                let command = update::offer(cx);
                ToastItem::new(
                    id,
                    ToastTone::Info,
                    update::offer_text("updates.availableTitle", &version, strings),
                )
                .description(update::offer_description(&version, cx))
                .lifetime(ToastLifetime::Persistent)
                .action(
                    ToastAction::new(
                        "download-update",
                        strings.text(command.label(cx)).to_owned(),
                        click(command),
                    )
                    .primary(),
                )
            }
            update::UpdateToastKind::ReadyToInstall { version } => {
                let other = update::second_offer(cx);
                let item = ToastItem::new(
                    id,
                    ToastTone::Info,
                    strings.text(update::ready_title(cx)).to_owned(),
                )
                .description(update::ready_description(&version, cx))
                .lifetime(if other.is_some() {
                    ToastLifetime::Persistent
                } else {
                    ToastLifetime::Default
                })
                .action(
                    ToastAction::new(
                        "install-update",
                        strings.text(update::Command::Install.label(cx)).to_owned(),
                        click(update::Command::Install),
                    )
                    .primary(),
                );
                match other {
                    Some(other) => item.action(ToastAction::new(
                        "other-update",
                        strings.text(other.label(cx)).to_owned(),
                        click(other),
                    )),
                    None => item,
                }
            }
            update::UpdateToastKind::UpToDate(status) => {
                let tone = match status {
                    update::UpToDateStatus::Current { .. } => ToastTone::Success,
                    update::UpToDateStatus::OlderPublished { .. }
                    | update::UpToDateStatus::NoPublished => ToastTone::Info,
                };
                ToastItem::new(id, tone, update::format_up_to_date_title(&status, strings))
                    .description(update::format_up_to_date_description(&status, strings))
                    .lifetime(ToastLifetime::Default)
            }
            update::UpdateToastKind::Applied { version } => ToastItem::new(
                id,
                ToastTone::Success,
                strings
                    .text("updates.appliedTitle")
                    .replace("{version}", &version),
            )
            .description(strings.text("updates.appliedDescription").to_owned())
            .lifetime(ToastLifetime::Default),
            update::UpdateToastKind::RestartHeld { key, .. } => ToastItem::new(
                id,
                ToastTone::Warning,
                strings.text("updates.restartHeldTitle").to_owned(),
            )
            .description(strings.text(key).to_owned())
            .lifetime(ToastLifetime::Persistent),
            update::UpdateToastKind::Error {
                key,
                version,
                reason,
                step,
                occurred_at,
                retry,
            } => {
                let description =
                    update::format_error_text(key, version.as_deref(), Some(&reason), strings);
                let details =
                    update::format_error_details(&reason, version.as_deref(), step, &occurred_at);
                let mut err = ToastItem::error(
                    id,
                    strings.text("updates.errorTitle").to_owned(),
                    Some(description),
                    Some(details),
                );
                if let Some(command) = retry
                    && (command != update::Command::Install
                        || matches!(update::offer_frame(cx), Some(update::StateSummary::Ready { version: ready }) if Some(&ready) == version.as_ref()))
                {
                    let label = match command {
                        update::Command::DownloadPage => command.label(cx),
                        _ => "common.retry",
                    };
                    err = err.action(ToastAction::new(
                        "retry-update",
                        strings.text(label).to_owned(),
                        click(command),
                    ));
                }
                // The app may have been away for minutes, so the reader need not be there.
                if step == update::UpdateStep::Install {
                    err = err.lifetime(ToastLifetime::Persistent);
                }
                err
            }
        };
        item = item
            .revision(seq)
            .on_dismiss(move |_, cx| update::dismiss_toast(seq, cx))
            .on_expire(move |cx| update::expire_toast(seq, cx));
        Some(item)
    }

    fn start_recent(
        &mut self,
        theme: Theme,
        scale: f32,
        main_width: f32,
        page_scrolls: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dark = cx.global::<Settings>().active.dark;
        let search_label = text(cx, "emptyState.searchRecentFiles");
        let search_placeholder = text(cx, "search.placeholder");
        let clear_label = text(cx, "search.clearSearchLabel");
        let search = self
            .controls
            .recent_search
            .get_or_insert_with(|| {
                let entity = crate::ui::SearchField::new("", search_label.clone(), cx);
                let sub = cx.subscribe(&entity, |viewer, _, _: &crate::ui::SearchChanged, cx| {
                    viewer
                        .controls
                        .recent_scroll
                        .set_offset(gpui::point(px(0.), px(0.)));
                    cx.notify();
                });
                (entity, sub)
            })
            .0
            .clone();
        let query = search.read(cx).text(cx).to_owned();
        let entries = session::recent_entries(cx);
        let load_failed = session::recent_load_failed(cx);
        let filtered = crate::workspace::recent::filter_entries(entries, &query);
        let strings = &cx.global::<Settings>().active.strings;
        let now_ms = crate::workspace::recent::current_time_ms();
        let compact_table = recent_table_is_compact(main_width, scale);
        let title = text(cx, "emptyState.recentFiles");
        let clear = text(cx, "emptyState.clearHistory");
        let clear_aria = text(cx, "emptyState.clearRecentFiles");
        let remove_gone = text(cx, "emptyState.removeUnavailable");
        let remove_gone_hint = text(cx, "emptyState.removeUnavailableHint");

        let shape_width = |label: &str, font: SharedString, size: f32| -> f32 {
            let style = gpui::TextStyle {
                font_family: font,
                ..Default::default()
            };
            let run = style.to_run(label.len());
            f32::from(
                window
                    .text_system()
                    .shape_line(label.to_owned().into(), px(size), &[run], None)
                    .width
                    .ceil(),
            )
        };
        let rem = f32::from(window.rem_size());
        // Horizontal padding (`px_2`), icon-label gap (`gap_1p5`), and icon width.
        let button_chrome = rem * 1.375 + tokens::CONTROL_ICON_MD * scale;
        let controls_gap = tokens::START_RECENT_CONTROLS_GAP * scale;
        let header_gap = tokens::START_RECENT_HEADER_GAP * scale;
        let search_min = tokens::START_SEARCH_MIN_WIDTH * scale;
        let slack = 8.0 * scale;
        let title_w = shape_width(
            &title,
            crate::ui::display_font(cx).into(),
            tokens::TEXT_SIZE_DISPLAY * scale,
        );
        let remove_w = button_chrome
            + shape_width(
                &remove_gone,
                crate::ui::FONT.into(),
                tokens::TEXT_SIZE_UI * scale,
            );
        let clear_w = button_chrome
            + shape_width(&clear, crate::ui::FONT.into(), tokens::TEXT_SIZE_UI * scale);
        let text_buttons_w = remove_w + controls_gap + clear_w;

        // Layout regimes depend only on available width and the active locale's measured label
        // widths (never on `any_gone`), so Clear History stays in the exact same position when
        // "Remove unavailable" appears or disappears, and buttons never overlap or overflow.
        let icon_only_actions = main_width < text_buttons_w + slack;
        let stacked_actions =
            main_width < (search_min + controls_gap + text_buttons_w + slack).max(560.0 * scale);
        let one_row_header = main_width
            >= (title_w + header_gap + search_min + controls_gap + text_buttons_w + slack)
                .max(800.0 * scale);
        let any_gone = session::has_gone_recent(cx);
        let search_box = crate::ui::search_field(
            &search,
            "recent-search",
            search_placeholder,
            clear_label,
            cx,
        )
        .neutral_small();
        let search_wrapper = (!entries.is_empty()).then(|| {
            div()
                .debug_selector(|| "recent-search-box".into())
                .when(stacked_actions, |d| d.w_full())
                .when(!stacked_actions, |d| {
                    d.flex_1()
                        .min_w(px(tokens::START_SEARCH_MIN_WIDTH * scale))
                        .max_w(px(tokens::START_SEARCH_WIDTH * scale))
                })
                .child(search_box)
        });

        let action_buttons = |row: gpui::Div| {
            row.when(any_gone, |row| {
                let tooltip = if icon_only_actions {
                    remove_gone.clone()
                } else {
                    remove_gone_hint.clone()
                };
                row.child(
                    div()
                        .id("recent-remove-unavailable")
                        .debug_selector(|| "recent-remove-unavailable".into())
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(remove_gone.clone())
                        .aria_description(remove_gone_hint.clone())
                        .app_tooltip(tooltip, "")
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1p5()
                        .h(px(tokens::CONTROL_HEIGHT_SM * scale))
                        .px_2()
                        .rounded_md()
                        .text_size(px(tokens::TEXT_SIZE_UI * scale))
                        .text_color(theme.muted)
                        .whitespace_nowrap()
                        .control_states(theme.bar.lifting(theme.text), false)
                        .child(
                            svg()
                                .path("ph:x-circle")
                                .size(px(tokens::CONTROL_ICON_MD * scale))
                                .flex_none()
                                .text_color(theme.muted),
                        )
                        .when(!icon_only_actions, |b| b.child(remove_gone))
                        .on_click(cx.listener(|viewer, _: &ClickEvent, _, cx| {
                            viewer.view_event("remove-unavailable-recent");
                            session::remove_gone_recent(cx);
                        })),
                )
            })
            .when(!entries.is_empty(), |row| {
                row.child(
                    div()
                        .id("clear-history")
                        .debug_selector(|| "clear-history".into())
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(clear_aria.clone())
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1p5()
                        .h(px(tokens::CONTROL_HEIGHT_SM * scale))
                        .px_2()
                        .rounded_md()
                        .text_size(px(tokens::TEXT_SIZE_UI * scale))
                        .text_color(theme.text)
                        .whitespace_nowrap()
                        .control_states(theme.bar, false)
                        .child(
                            svg()
                                .path("ph:trash")
                                .size(px(tokens::CONTROL_ICON_MD * scale))
                                .flex_none()
                                .text_color(theme.muted),
                        )
                        .when(!icon_only_actions, |b| b.child(clear))
                        .when(icon_only_actions, |b| b.app_tooltip(clear_aria.clone(), ""))
                        .on_click(cx.listener(|viewer, click: &ClickEvent, window, cx| {
                            // Ignore a rapid double click that could otherwise land on Clear.
                            if click.click_count() > 1 {
                                viewer.command_event(
                                    Action::ClearRecent,
                                    Origin::Toolbar,
                                    "ignored-double-click",
                                );
                                return;
                            }
                            viewer.dispatch(Action::ClearRecent, Origin::Toolbar, None, window, cx);
                        })),
                )
            })
        };

        let title_el = div()
            .id("recent-title")
            .debug_selector(|| "recent-title".into())
            .heading(2)
            .aria_label(title.clone())
            .flex_none()
            .font_family(crate::ui::display_font(cx))
            .text_size(px(tokens::TEXT_SIZE_DISPLAY * scale))
            .font_weight(gpui::FontWeight::NORMAL)
            .text_color(theme.strong)
            .child(title);

        let header = if one_row_header {
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap(px(tokens::START_RECENT_HEADER_GAP * scale))
                .pb(px(tokens::SPACE_MD * scale))
                .child(title_el)
                .child(action_buttons(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .justify_end()
                        .gap(px(tokens::START_RECENT_CONTROLS_GAP * scale))
                        .children(search_wrapper),
                ))
        } else if !stacked_actions {
            div()
                .flex()
                .flex_none()
                .flex_col()
                .gap(px(tokens::SPACE_MD * scale))
                .pb(px(tokens::SPACE_MD * scale))
                .child(title_el)
                .child(
                    div()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap(px(tokens::START_RECENT_CONTROLS_GAP * scale))
                        .children(search_wrapper)
                        .child(action_buttons(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(tokens::START_RECENT_CONTROLS_GAP * scale)),
                        )),
                )
        } else {
            div()
                .flex()
                .flex_none()
                .flex_col()
                .gap(px(tokens::SPACE_MD * scale))
                .pb(px(tokens::SPACE_MD * scale))
                .child(title_el)
                .children(search_wrapper)
                .when(!entries.is_empty(), |col| {
                    col.child(action_buttons(
                        div()
                            .flex()
                            .w_full()
                            .items_center()
                            .justify_end()
                            .gap(px(tokens::START_RECENT_CONTROLS_GAP * scale)),
                    ))
                })
        };

        let body: AnyElement = if load_failed && entries.is_empty() {
            let err_text = text(cx, "errors.recent.load");
            let retry_text = text(cx, "common.retry");
            div()
                .id("recent-load-error")
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .flex_1()
                .gap_2()
                .p_4()
                .border_t_1()
                .border_color(theme.border)
                .text_sm()
                .text_color(theme.warning)
                .child(
                    div()
                        .id("recent-load-error-text")
                        .message(Voice::Alert, err_text.clone())
                        .child(err_text),
                )
                .child(
                    div()
                        .id("recent-retry")
                        .role(Role::Button)
                        .keyboard_control(theme)
                        .aria_label(retry_text.clone())
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .text_color(theme.text)
                        .control_states(theme.bar, false)
                        .child(retry_text)
                        .on_click(|_: &ClickEvent, _, cx| session::retry_recent(cx)),
                )
                .into_any_element()
        } else if filtered.is_empty() {
            let hint = entries
                .is_empty()
                .then(|| text(cx, "emptyState.noRecentFilesHint"));
            let (icon, empty_key) = if entries.is_empty() {
                ("ph:folder-open", "emptyState.noRecentFiles")
            } else {
                ("ph:magnifying-glass", "emptyState.noSearchResults")
            };
            div()
                .id("recent-empty")
                .message(Voice::Status, text(cx, empty_key))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .flex_1()
                .gap(px(10.4 * scale))
                .p_4()
                .border_t_1()
                .border_color(theme.border.opacity(0.6))
                .text_size(px(14.0 * scale))
                .text_color(theme.muted)
                .child(
                    svg()
                        .path(icon)
                        .size(px(36.0 * scale))
                        .text_color(theme.dimmed.opacity(0.7)),
                )
                .child(text(cx, empty_key))
                .when_some(hint, |body, hint| {
                    body.child(
                        div()
                            .debug_selector(|| "recent-empty-hint".into())
                            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                            .text_center()
                            .child(hint),
                    )
                })
                .into_any_element()
        } else {
            let loc_width = (main_width * 0.28).clamp(112.0 * scale, 260.0 * scale);
            let time_width = tokens::START_TABLE_TIME_WIDTH * scale;
            let actions_width = (tokens::ACTION_SIZE_SM + tokens::SPACE_8XL) * scale;
            let table_inset = RECENT_TABLE_INSET * scale;
            let row_pl = table_inset + tokens::SPACE_13XL * scale;
            let col_gap = tokens::SPACE_12XL * scale;

            let divider = theme.border.opacity(0.6);
            let scroll = &self.controls.recent_scroll;
            let mut list = div()
                .id("recent-files")
                .flex()
                .flex_col()
                .when(page_scrolls, |d| d.flex_none())
                .when(!page_scrolls, |d| {
                    d.flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(scroll)
                });

            // Above the list, not in it: the headings stay while the rows scroll.
            let col_head = (!compact_table).then(|| {
                div()
                    .id("recent-table-head")
                    .debug_selector(|| "recent-table-head".into())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(col_gap))
                    .pl(px(row_pl))
                    .pr(px(table_inset))
                    .py(px(tokens::SPACE_2XL * scale))
                    .bg(theme.elevated)
                    .border_b_1()
                    .border_color(divider)
                    .text_size(px(tokens::TEXT_SIZE_CAPTION * scale))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.dimmed)
                    .child(
                        div()
                            .id("recent-col-head-name")
                            .debug_selector(|| "recent-col-head-name".into())
                            .flex_1()
                            .min_w(px(140. * scale))
                            .whitespace_nowrap()
                            .truncate()
                            .child(text(cx, "emptyState.columnName")),
                    )
                    .child(
                        div()
                            .id("recent-col-head-location")
                            .w(px(loc_width))
                            .flex_none()
                            .whitespace_nowrap()
                            .truncate()
                            .child(text(cx, "emptyState.columnLocation")),
                    )
                    .child(
                        div()
                            .id("recent-col-head-opened")
                            .w(px(time_width))
                            .flex_none()
                            .text_right()
                            .whitespace_nowrap()
                            .truncate()
                            .child(text(cx, "emptyState.columnOpened")),
                    )
                    .child(div().w(px(actions_width)).flex_none())
            });

            let remove_label = text(cx, "emptyState.removeFromRecent");
            let reveal_label = text(cx, "status.showInFolder");
            let unavailable_label = text(cx, "emptyState.fileUnavailable");

            for (index, entry) in filtered.iter().enumerate() {
                let location = entry.location(entries);
                let name = recent_name(entry, cx);
                let opened = crate::workspace::recent::format_relative_time(
                    entry.timestamp(),
                    now_ms,
                    strings,
                );
                let tip = entry.original_path.clone();
                let shown_path = shown(&tip).into_owned();
                let open_path = std::path::PathBuf::from(&tip);
                let remove_path = open_path.clone();
                let reveal_target = recent_reveal_target(&tip, entry.unavailable());
                let file_icon =
                    file_type_icon(FileTypeKind::from_name(&entry.file_name), dark, scale);

                let (head, tail) = split_file_name(&entry.file_name);
                let file_name_el = div()
                    .flex()
                    .min_w_0()
                    .w_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(format!("\u{2068}{head}\u{2069}")),
                    )
                    .children(
                        (!tail.is_empty())
                            .then(|| div().flex_none().child(format!("\u{2068}{tail}\u{2069}"))),
                    );

                let mut name_details = div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(file_name_el);
                if entry.unavailable() {
                    name_details = name_details.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(tokens::TEXT_SIZE_META * scale))
                            .text_color(theme.warning)
                            .child(
                                svg()
                                    .path("ph:warning")
                                    .size(px(12. * scale))
                                    .flex_none()
                                    .text_color(theme.warning),
                            )
                            .child(text(cx, "emptyState.fileUnavailable")),
                    );
                }
                if compact_table {
                    name_details = name_details.child(
                        div()
                            .text_size(px(tokens::TEXT_SIZE_META * scale))
                            .text_color(theme.muted)
                            .truncate()
                            .child(opened.clone()),
                    );
                }

                let name_cell = div()
                    .debug_selector(|| format!("recent-name-{index}"))
                    .flex()
                    .items_center()
                    .gap(px(tokens::START_RECENT_HEADER_GAP * scale))
                    .flex_1()
                    .min_w(if compact_table {
                        px(0.)
                    } else {
                        px(140. * scale)
                    })
                    .child(file_icon)
                    .child(name_details);

                let remove_btn = div()
                    .debug_selector(move || format!("recent-remove-{index}"))
                    .w(px(actions_width))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_end()
                    .pr(px(tokens::SPACE_8XL * scale))
                    .child(
                        crate::ui::IconButton::new(
                            SharedString::from(format!("recent-remove:{tip}")),
                            "ph:x",
                            format!("{remove_label}: {}", entry.file_name),
                        )
                        .tooltip_text(remove_label.clone())
                        .width(px(tokens::ACTION_SIZE_SM * scale))
                        .height(px(tokens::ACTION_SIZE_SM * scale))
                        .icon_size(px(tokens::ICON_SIZE_MD * scale))
                        .radius(px(tokens::RADIUS_SM))
                        .icon_color(theme.dimmed)
                        .states(theme.row)
                        .hover_fg(theme.text)
                        .on_click(move |_: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            session::remove_recent(remove_path.clone(), cx);
                        }),
                    );

                let mut row = div()
                    .id(SharedString::from(format!("recent-file:{tip}")))
                    .debug_selector(|| format!("recent-row-{index}"))
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .aria_label(format!("{name}  ·  {location}  ·  {opened}"))
                    .aria_description(shown_path.clone())
                    .app_tooltip(shown_path.clone(), "")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(if compact_table {
                        tokens::SPACE_8XL * scale
                    } else {
                        col_gap
                    }))
                    .pl(px(row_pl))
                    .pr(px(table_inset))
                    .py(px(tokens::SPACE_8XL * scale))
                    .border_b_1()
                    .border_color(if index + 1 == filtered.len() {
                        gpui::transparent_black()
                    } else {
                        divider
                    })
                    .map(crate::ui::navigation_cursor)
                    .control_states(theme.bar, false)
                    .child(name_cell);

                if !compact_table {
                    let location_cell = {
                        let (loc_aria, loc_tip, loc_detail) = recent_reveal_presentation(
                            &tip,
                            entry.unavailable(),
                            &reveal_label,
                            &unavailable_label,
                        );
                        let mut loc_btn = div()
                            .id(SharedString::from(format!("recent-reveal:{tip}")))
                            .debug_selector(move || format!("recent-reveal-{index}"))
                            .cursor_default()
                            .role(Role::Button)
                            .aria_label(loc_aria)
                            .app_tooltip_with(loc_tip, "", loc_detail, crate::ui::TOOLTIP_DELAY)
                            .flex()
                            .items_center()
                            .gap(px(tokens::SPACE_2XL * scale))
                            .min_w_0()
                            .max_w_full()
                            .px(px(tokens::SPACE_2XL * scale))
                            .py(px(tokens::SPACE_XS * scale))
                            .rounded(px(tokens::CONTROL_RADIUS))
                            .text_size(px(tokens::TEXT_SIZE_SECONDARY * scale))
                            .text_color(theme.muted)
                            .child(
                                svg()
                                    .path("ph:folder")
                                    .size(px(tokens::ICON_SIZE_MD * scale))
                                    .flex_none()
                                    .text_color(theme.muted),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(format!("\u{2068}{location}\u{2069}")),
                            );
                        if let Some(reveal_path) = reveal_target {
                            loc_btn = loc_btn
                                .control_states(theme.row.lifting(theme.text), false)
                                .on_click(move |_: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    let _ = reveal::reveal_in_folder(&reveal_path, cx);
                                });
                        } else {
                            loc_btn = loc_btn
                                .opacity(tokens::OPACITY_DISABLED)
                                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
                        }
                        div()
                            .w(px(loc_width))
                            .flex_none()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .child(loc_btn)
                    };
                    row = row.child(location_cell).child(
                        div()
                            .w(px(time_width))
                            .flex_none()
                            .text_right()
                            .truncate()
                            .text_size(px(tokens::TEXT_SIZE_META * scale))
                            .text_color(theme.muted)
                            .child(opened),
                    );
                }

                if !entry.unavailable() {
                    let (hover, press, key) =
                        (open_path.clone(), open_path.clone(), open_path.clone());
                    row = row
                        .on_hover(cx.listener(move |viewer, entered: &bool, _, cx| {
                            if !entered {
                                application::ahead::left(&hover, cx);
                            } else if !viewer.opening_in_progress(cx) {
                                application::ahead::pointed_at(&hover, cx);
                            }
                        }))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |viewer, _, _, cx| {
                                if !viewer.opening_in_progress(cx) {
                                    application::ahead::pressed(&press, cx);
                                }
                            }),
                        )
                        .on_key_down(cx.listener(
                            move |viewer, event: &gpui::KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                    && !viewer.opening_in_progress(cx)
                                {
                                    application::ahead::pressed(&key, cx);
                                }
                            },
                        ));
                }
                row =
                    row.child(remove_btn)
                        .on_click(cx.listener({
                            let path = open_path.clone();
                            move |viewer, event: &ClickEvent, _, cx| {
                                if viewer.opening_in_progress(cx)
                                    || viewer.controls.recent_click.as_ref().is_some_and(
                                        |(p, at)| {
                                            *p == path
                                                && at.elapsed()
                                                    < std::time::Duration::from_millis(500)
                                        },
                                    )
                                {
                                    return;
                                }
                                viewer.controls.recent_click =
                                    Some((path.clone(), std::time::Instant::now()));
                                application::ahead::chosen(&path, cx);
                                if event.modifiers().secondary(cx) {
                                    cx.emit(super::super::TabEvent::OpenInNewTab(path.clone()));
                                } else {
                                    session::open_recent(path.clone(), cx);
                                }
                            }
                        }))
                        .on_aux_click(cx.listener(move |viewer, event: &ClickEvent, _, cx| {
                            if event.is_middle_click() && !viewer.opening_in_progress(cx) {
                                cx.emit(super::super::TabEvent::OpenInNewTab(open_path.clone()));
                            }
                        }));
                list = list.child(row);
            }

            let count_label = strings.count("emptyState.itemsCount", filtered.len());
            div()
                .flex()
                .flex_col()
                .when(page_scrolls, |d| d.flex_none())
                .when(!page_scrolls, |d| d.flex_1().min_h_0())
                .child({
                    let frame = div()
                        .debug_selector(|| "recent-table-frame".into())
                        .relative()
                        .flex()
                        .flex_col()
                        .when(page_scrolls, |d| d.flex_none())
                        .when(!page_scrolls, |d| d.flex_1().min_h_0().overflow_hidden())
                        .border_t_1()
                        .border_color(divider)
                        .children(col_head);
                    if page_scrolls {
                        frame.child(list).into_any_element()
                    } else {
                        let rows = div()
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .child(list);
                        frame
                            .child(crate::ui::vertical_scrollbar(rows, scroll))
                            .into_any_element()
                    }
                })
                .when(!compact_table, |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(theme.border)
                            .text_size(px(tokens::TEXT_SIZE_SECONDARY * scale))
                            .text_color(theme.muted)
                            .child(count_label),
                    )
                })
                .into_any_element()
        };

        div()
            .id("start-recent-card")
            .flex()
            .flex_col()
            .when(page_scrolls, |d| d.flex_none())
            .when(!page_scrolls, |d| d.flex_1())
            .w_full()
            .min_h_0()
            .child(header)
            .child(body)
            .into_any_element()
    }

    /// Full-page surface shown in place of a document (Settings, Combine, Task Manager, or Start).
    /// Rendered beneath modal dialogs so opening a dialog never blanks the page behind its scrim.
    pub(in crate::viewport) fn page_surface(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let scale = settings.active.scale();
        if let Some(page) = &self.controls.settings_page {
            return Some(self.settings_page_element(page, theme, scale, window, cx));
        }
        if let Some(page) = &self.controls.combine_page {
            return Some(self.combine_page_element(page, theme, scale, window, cx));
        }
        if self.controls.task_manager_page.is_some() {
            return Some(self.task_manager_page_element(theme, scale, window, cx));
        }
        let idle_empty = matches!(self.status, Status::Empty) && application::pending(cx) == 0;
        let opening_in_start = self.keeping_start_while_opening(cx);
        if !opening_in_start && (self.document.is_some() || !idle_empty) {
            return None;
        }
        if idle_empty {
            self.controls.start_page_shown = true;
        }
        let action = Action::Reader(Command::OpenFile);
        let open_label = text(cx, "emptyState.openFileEllipsis");
        let open_aria = text(cx, action.descriptor().1);
        let subtitle = text(cx, "emptyState.openSubtitle");
        let start_layout = self.start_layout(scale, window, cx);
        let page_scrolls = self.recent_page_scrolls(window, cx);
        let recent = self.start_recent(
            theme,
            scale,
            start_layout.main_width,
            page_scrolls,
            window,
            cx,
        );
        let open_panel = div()
            .id("start-open-panel")
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(tokens::START_PANEL_GAP * scale))
            .w_full()
            .pb(px(tokens::SPACE_15XL * scale))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("open-document")
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .aria_label(open_aria)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(tokens::SPACE_3XL * scale))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .px(px(tokens::SPACE_12XL * scale))
                    .py(px(tokens::SPACE_3XL * scale))
                    .bg(theme.primary)
                    .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.chrome)
                    .hover(|s| s.opacity(0.9))
                    .child(
                        svg()
                            .path("ph:folder-open")
                            .size(px(tokens::ICON_SIZE_LG * scale))
                            .text_color(theme.chrome),
                    )
                    .child(open_label)
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        if viewer.opening_in_progress(cx) {
                            return;
                        }
                        viewer.dispatch(action, Origin::Toolbar, None, window, cx)
                    })),
            )
            .child(self.start_hint(subtitle, cx));
        let start_main = div()
            .relative()
            .when(idle_empty, |el| {
                el.child(
                    canvas(
                        |_, _, _| (),
                        |bounds, (), _, cx| {
                            if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                                update::empty_start_painted(cx);
                            }
                        },
                    )
                    .absolute()
                    .size_full(),
                )
            })
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(px(tokens::SPACE_9XL * scale))
            .child(open_panel)
            .child(recent)
            .into_any_element();
        Some(self.start_shell(
            super::settings_page::StartRailSection::Recent,
            start_main,
            window,
            cx,
        ))
    }

    #[cfg(test)]
    pub(in crate::viewport) fn overlay(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.dialog_overlay(window, cx)
            .or_else(|| self.page_surface(window, cx))
    }

    pub(in crate::viewport) fn dialog_overlay(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let settings = cx.global::<Settings>();
        let theme = Theme::new(settings.active.dark);
        let scale = settings.active.scale();
        let dialog = self.controls.dialog.as_ref()?;
        if matches!(dialog.panel, Panel::Ocr(_)) {
            return Some(self.ocr_overlay(dialog, window, cx));
        }
        if let Panel::Output(output) = &dialog.panel {
            return Some(self.output_overlay(dialog, output, window, cx));
        }
        if matches!(dialog.panel, Panel::Crop(_)) {
            return Some(self.crop_overlay(window, cx));
        }
        if let Panel::Extract(extract) = &dialog.panel {
            return Some(self.extract_overlay(dialog, extract, window, cx));
        }
        if matches!(dialog.panel, Panel::Equalize(_)) {
            return Some(self.equalize_overlay(cx));
        }
        if matches!(dialog.panel, Panel::Password(_) | Panel::Unprotected(_)) {
            return Some(self.protected_overlay(dialog, window, cx));
        }
        if let Panel::Optimize(optimize) = &dialog.panel {
            return Some(self.optimize_overlay(dialog, optimize, window, cx));
        }
        if matches!(dialog.panel, Panel::MoreTools(_)) {
            return Some(self.more_tools_overlay(dialog, window, cx));
        }
        if let Panel::SaveLog(save_log) = &dialog.panel {
            return Some(self.save_log_overlay(dialog, save_log, window, cx));
        }
        let entity = cx.entity();
        let dismiss = {
            let entity = entity.clone();
            move |window: &mut Window, cx: &mut App| {
                entity.update(cx, |viewer, cx| viewer.dismiss(window, cx))
            }
        };
        let track_bounds = {
            let entity = entity.clone();
            // The diagnostic log names the open dialog's bounds (M24 fit checks).
            move |bounds, cx: &mut App| {
                entity.update(cx, |viewer, _| {
                    viewer.sidebar_bounds.insert("reader-dialog", bounds);
                })
            }
        };
        match &dialog.panel {
            Panel::Updates { selected } => {
                self.controls.shown_update = update::offer_frame(cx);
                let presentation = update::dialog_presentation(cx);
                let selected_index = (*selected).and_then(|action| {
                    presentation
                        .actions
                        .iter()
                        .position(|item| item.action == action && !item.disabled)
                });
                let mut body = div()
                    .id("update-dialog-body")
                    .debug_selector(|| "update-dialog-body".into())
                    .flex()
                    .flex_col()
                    .gap(px(tokens::SPACE_9XL * scale))
                    // Reserve space for two lines of text plus the progress bar so phase
                    // transitions never shift dialog geometry.
                    .min_h(px(56. * scale))
                    .child(
                        div()
                            .id("update-dialog-status")
                            .debug_selector(|| "update-dialog-status".into())
                            .message(
                                if presentation.error {
                                    Voice::Alert
                                } else if update::status_presentation(cx)
                                    .is_some_and(|status| status.announcement.is_some())
                                {
                                    // The status bar speaks this stage, without each percent.
                                    Voice::Quiet
                                } else {
                                    Voice::Status
                                },
                                presentation.description.clone(),
                            )
                            .text_size(px(tokens::FONT_SIZE_SM * scale))
                            .line_height(gpui::relative(tokens::LINE_HEIGHT_SM))
                            .text_color(if presentation.error {
                                theme.warning
                            } else {
                                theme.muted
                            })
                            .whitespace_normal()
                            .child(presentation.description.clone()),
                    );
                if let Some(detail) = presentation.detail.clone() {
                    let selected = matches!(selected, Some(update::DialogAction::Details));
                    body = body.child(
                        update_details("update-dialog-details", detail, cx).selected(selected),
                    );
                }
                if let Some(progress) = presentation.progress {
                    let fraction = progress.map(|p| f32::from(p) / 100.0);
                    body = body.child(
                        crate::ui::ProgressBar::new(
                            "update-dialog-progress",
                            presentation.title.clone(),
                        )
                        .value(fraction),
                    );
                }
                let mut modal = crate::ui::Dialog::new(&dialog.focus, presentation.title)
                    .keyboard(false)
                    .selected(selected_index)
                    .on_dismiss(text(cx, "common.close"), dismiss)
                    .on_bounds(track_bounds)
                    .child(body);
                for item in presentation.actions {
                    let action = item.action;
                    let shown = self.controls.shown_update.clone();
                    let on_press = {
                        let entity = entity.clone();
                        move |window: &mut Window, cx: &mut App| {
                            if shown != update::offer_frame(cx) {
                                return;
                            }
                            entity.update(cx, |viewer, cx| {
                                viewer.perform_updates_action(action, window, cx)
                            });
                        }
                    };
                    let button = match item.role {
                        update::DialogButtonRole::Disclosure => continue,
                        update::DialogButtonRole::Primary => {
                            crate::ui::DialogButton::primary(item.label, on_press)
                        }
                        update::DialogButtonRole::Secondary => {
                            crate::ui::DialogButton::secondary(item.label, on_press)
                        }
                        update::DialogButtonRole::Ghost => {
                            crate::ui::DialogButton::ghost(item.label, on_press)
                        }
                    }
                    .disabled(item.disabled);
                    modal = modal.button(button);
                }
                Some(modal.into_any_element())
            }
            Panel::PrintConfirm {
                prepared,
                queues,
                chosen,
                footer_selected,
            } => {
                let dismiss_footer = dismiss.clone();
                let submit_print = {
                    let entity = entity.clone();
                    move |window: &mut Window, cx: &mut App| {
                        entity.update(cx, |viewer, cx| viewer.submit_print_confirm(window, cx))
                    }
                };
                let mut modal = crate::ui::Dialog::new(&dialog.focus, text(cx, "print.title"))
                    .keyboard(false)
                    .close_ring(queues.is_empty())
                    .selected(*footer_selected)
                    .on_dismiss(text(cx, "common.close"), dismiss)
                    .on_bounds(track_bounds);
                if prepared.omitted > 0 || !prepared.warnings.is_empty() {
                    let (title_text, warning) =
                        super::super::export::print_warning_copy(prepared, cx);
                    modal = modal.child(
                        div()
                            .id("print-warning")
                            .debug_selector(|| "print-warning".into())
                            .message(Voice::Alert, format!("{title_text}: {warning}"))
                            .flex()
                            .flex_none()
                            .flex_col()
                            .gap(px(tokens::SPACE_SM * scale))
                            .p(px(tokens::SPACE_6XL * scale))
                            .rounded(px(tokens::CONTROL_RADIUS * scale))
                            .border_1()
                            .border_color(theme.warning.opacity(0.4))
                            .bg(theme.warning.opacity(0.08))
                            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                            .line_height(gpui::relative(tokens::LINE_HEIGHT_SM))
                            .text_color(theme.warning)
                            .whitespace_normal()
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(title_text),
                            )
                            .child(warning),
                    );
                }
                if !queues.is_empty() {
                    let chosen = (*chosen).min(queues.len() - 1);
                    let active = footer_selected.is_none().then_some(chosen);
                    let mut group = crate::ui::RadioGroup::new(
                        "print-queue-group",
                        text(cx, "print.printerLabel"),
                        active,
                    );
                    for (index, queue) in queues.iter().enumerate() {
                        let entity = entity.clone();
                        group = group.option(crate::ui::ChoiceRow::new(
                            ("print-queue", index),
                            queue.clone(),
                            index == chosen,
                            move |_, cx| {
                                entity.update(cx, |viewer, cx| viewer.select_print_queue(index, cx))
                            },
                        ));
                    }
                    modal = modal.child(group);
                }
                modal = modal
                    .button(crate::ui::DialogButton::ghost(
                        text(cx, "common.cancel"),
                        dismiss_footer,
                    ))
                    .button(
                        crate::ui::DialogButton::primary(text(cx, "print.title"), submit_print)
                            .icon("ph:printer"),
                    );
                Some(modal.into_any_element())
            }
            Panel::ConfirmClose { .. }
            | Panel::ClearRecent
            | Panel::AgentSave(_)
            | Panel::StopOcr(_) => {
                // Cancel and one answer that cannot be taken back.
                let clear = matches!(dialog.panel, Panel::ClearRecent | Panel::AgentSave(_));
                let without_save = match &dialog.panel {
                    Panel::StopOcr(_) => true,
                    Panel::ConfirmClose { changes, .. } => changes.without_save(),
                    _ => false,
                };
                let (title, description, rows) = match &dialog.panel {
                    Panel::StopOcr(question) => {
                        let (t, d) = self.stop_ocr_copy(question, cx);
                        (
                            t,
                            d,
                            vec![
                                text(cx, "ocr.stillRunning.wait"),
                                text(cx, "ocr.stillRunning.stop"),
                            ],
                        )
                    }
                    Panel::ConfirmClose {
                        scope,
                        changes,
                        save,
                        ..
                    } => {
                        let (title, mut description, rows) = if !without_save {
                            let (title, description) = self.confirm_close_copy(*scope, cx);
                            let mut rows = vec![text(cx, "common.cancel")];
                            match save {
                                super::CloseSave::Current => {
                                    rows.push(text(cx, "status.saveChanges"))
                                }
                                super::CloseSave::Copy { original } => {
                                    rows.push(text(cx, "status.retryCopy"));
                                    if let Some(path) = original {
                                        let name =
                                            path.file_name().unwrap_or_default().to_string_lossy();
                                        rows.push(
                                            text(cx, "status.saveOriginal").replace(
                                                "{name}",
                                                &format!("\u{2068}{name}\u{2069}"),
                                            ),
                                        );
                                    }
                                }
                            }
                            rows.push(text(cx, "tabs.discardChanges"));
                            (title, description, rows)
                        } else if !changes.jobs.is_empty() {
                            let (title, description) = self.confirm_stop_copy(changes, cx);
                            (
                                title,
                                description,
                                vec![
                                    text(cx, "tabs.keepJobRunning"),
                                    text(cx, "tabs.closeAndStopJob"),
                                ],
                            )
                        } else if changes.review.is_some() {
                            (
                                text(cx, "textReview.title"),
                                String::new(),
                                vec![text(cx, "common.cancel"), text(cx, "tabs.discardChanges")],
                            )
                        } else {
                            (
                                text(cx, "scanCleanup.choicesNotStored.title"),
                                String::new(),
                                vec![text(cx, "common.cancel"), text(cx, "common.close")],
                            )
                        };
                        if !without_save && !changes.jobs.is_empty() {
                            description =
                                format!("{description} {}", self.confirm_stop_copy(changes, cx).1);
                        }
                        if changes.review.is_some() {
                            if !description.is_empty() {
                                description.push(' ');
                            }
                            description.push_str(&text(cx, "textReview.draft"));
                        }
                        if changes.scan.is_some() {
                            if !description.is_empty() {
                                description.push(' ');
                            }
                            description.push_str(
                                &text(cx, "scanCleanup.choicesNotStored.close").replace(
                                    "{name}",
                                    &format!("\u{2068}{}\u{2069}", self.title(cx)),
                                ),
                            );
                        }
                        (title, description, rows)
                    }
                    Panel::ClearRecent => (
                        text(cx, "emptyState.clearHistoryConfirmTitle"),
                        text(cx, "emptyState.clearHistoryConfirmDescription"),
                        vec![
                            text(cx, "common.cancel"),
                            text(cx, "emptyState.clearHistoryConfirmAction"),
                        ],
                    ),
                    Panel::AgentSave(question) => question.copy(cx),
                    _ => unreachable!(),
                };
                let row = |index: usize| {
                    let entity = entity.clone();
                    move |window: &mut Window, cx: &mut App| {
                        entity.update(cx, |viewer, cx| viewer.activate_row(index, 1, window, cx))
                    }
                };
                let mut modal = crate::ui::Dialog::new(&dialog.focus, title)
                    .keyboard(false)
                    .selected(
                        (clear || window.last_input_was_keyboard()).then_some(dialog.selected),
                    )
                    .on_dismiss(text(cx, "common.close"), dismiss)
                    .on_bounds(track_bounds);
                modal = if clear {
                    modal.description(description)
                } else {
                    modal.body_description(description).close_ring(false)
                };
                let last = rows.len() - 1;
                for (index, label) in rows.into_iter().enumerate() {
                    let button = match (clear || without_save, index) {
                        (true, 0) => crate::ui::DialogButton::secondary(label, row(index)),
                        (true, _) => crate::ui::DialogButton::danger(label, row(index)),
                        (false, 0) => crate::ui::DialogButton::ghost(label, row(index)),
                        (false, i) if i == last => crate::ui::DialogButton::new(
                            crate::ui::dialog::ButtonKind::DangerGhost,
                            label,
                            row(index),
                        )
                        .leading(),
                        (false, 2) => crate::ui::DialogButton::secondary(label, row(index)),
                        _ => crate::ui::DialogButton::primary(label, row(index)),
                    };
                    modal = modal.button(button);
                }
                Some(modal.into_any_element())
            }
            Panel::Ocr(_)
            | Panel::Crop(_)
            | Panel::Extract(_)
            | Panel::Equalize(_)
            | Panel::Output(_)
            | Panel::Password(_)
            | Panel::Unprotected(_)
            | Panel::Optimize(_)
            | Panel::MoreTools(_)
            | Panel::SaveLog(_) => {
                unreachable!("rendered above")
            }
        }
    }
    /// The question about the jobs that closing stops: its title names the first, and its text
    /// says of each how far it is.
    pub(super) fn confirm_stop_copy(
        &self,
        changes: &crate::workspace::close::Changes,
        cx: &App,
    ) -> (String, String) {
        let words = |kind| match kind {
            JobKind::Ocr => ("tabs.stopOcrTitle", "tabs.closeStopsOcr"),
            JobKind::Cleanup => ("tabs.stopCleanupTitle", "tabs.closeStopsCleanup"),
            JobKind::Export => ("tabs.stopExportTitle", "tabs.closeStopsExport"),
            JobKind::Print => ("tabs.stopPrintTitle", "tabs.closeStopsPrint"),
            JobKind::Optimize => ("tabs.stopOptimizeTitle", "tabs.closeStopsOptimize"),
            JobKind::Combine => ("tabs.stopCombineTitle", "tabs.closeStopsCombine"),
        };
        let title = changes.jobs.first().map_or_else(String::new, |job| {
            // Extracted pages can come from a document whose tab is closed.
            let name = crate::workspace::session::extracted_from(job, cx);
            let name = name.unwrap_or_else(|| self.title(cx));
            text(cx, words(job.kind).0).replace("{name}", &format!("\u{2068}{name}\u{2069}"))
        });
        let running = self.running_jobs(false, cx);
        let body: Vec<String> = changes
            .jobs
            .iter()
            .flat_map(|job| {
                let pages = running
                    .iter()
                    .find(|(now, _)| now == job)
                    .and_then(|(_, pages)| *pages);
                let mut description = text(cx, words(job.kind).1);
                if let Some(name) = crate::workspace::session::extracted_from(job, cx) {
                    description = format!("\u{2068}{name}\u{2069} · {description}");
                }
                [pages.map(|pages| pages_done(pages, cx)), Some(description)]
            })
            .flatten()
            .collect();
        (title, body.join(" "))
    }

    /// What the running OCR has done, once it counts pages.
    pub(super) fn ocr_pages_done(&self, cx: &App) -> Option<String> {
        let jobs = self.shared()?.read(cx).running_jobs();
        let (_, pages) = jobs.into_iter().find(|(job, _)| job.kind == JobKind::Ocr)?;
        Some(pages_done(pages?, cx))
    }

    pub(super) fn confirm_close_copy(
        &self,
        scope: crate::workspace::close::Scope,
        cx: &App,
    ) -> (String, String) {
        let title_key = match scope {
            crate::workspace::close::Scope::Tab => "tabs.confirmCloseDirtyTitle",
            crate::workspace::close::Scope::Window
            | crate::workspace::close::Scope::Quit
            | crate::workspace::close::Scope::UpdateRestart => "tabs.confirmCloseWindowDirtyTitle",
        };
        let mut name = self.title(cx);
        if name.trim().is_empty() {
            name = text(cx, "emptyState.start");
        }
        let description = text(cx, "tabs.confirmCloseDirtyDescription")
            .replace("{name}", &format!("\u{2068}{name}\u{2069}"));
        (text(cx, title_key), description)
    }
}

/// "120 of 500 pages are done."
fn pages_done((done, total): (u32, u32), cx: &App) -> String {
    let strings = &cx.global::<Settings>().active.strings;
    crate::ocr::session::fill(
        strings.text("tabs.jobPagesDone"),
        &[
            ("done", strings.format_uint(u64::from(done))),
            ("total", strings.format_uint(u64::from(total))),
        ],
    )
}

/// Spinner, label and, while files are queued, Cancel.
fn opening_status(
    label: String,
    queued: bool,
    theme: Theme,
    scale: f32,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let spinner = crate::ui::motion::icon("ph:circle-notch", px(16. * scale), theme.muted);
    div()
        .id("opening-document")
        .when(cfg!(test), |el| {
            el.debug_selector(|| "opening-document".into())
        })
        .flex()
        .items_center()
        .gap_2()
        .text_sm()
        .text_color(theme.muted)
        .child(spinner)
        .child(
            div()
                .id("opening-document-text")
                .message(Voice::Status, label.clone())
                .min_w_0()
                .truncate()
                .text_ellipsis_middle()
                .child(label),
        )
        .when(queued, |el| {
            let cancel = text(cx, "common.cancel");
            el.child(
                div()
                    .id("dismiss-open")
                    .debug_selector(|| "dismiss-open".into())
                    .role(Role::Button)
                    .keyboard_control(theme)
                    .aria_label(cancel.clone())
                    .flex_none()
                    .text_color(theme.primary)
                    .child(cancel)
                    .on_click(|_, _, cx| application::cancel(cx)),
            )
        })
}

/// Returns the on-disk path a recent-file row can reveal in the host file manager.
fn recent_reveal_target(original_path: &str, unavailable: bool) -> Option<std::path::PathBuf> {
    if unavailable {
        return None;
    }
    let path = std::path::PathBuf::from(original_path);
    path.is_absolute().then_some(path)
}

/// Returns `(aria_label, tooltip_label, tooltip_detail)` for a recent-file
/// row's location/reveal button so disabled rows never present an actionable
/// `"Reveal in Folder"` label and instead explain that the file is unavailable.
fn recent_reveal_presentation(
    original_path: &str,
    unavailable: bool,
    reveal_label: &str,
    unavailable_label: &str,
) -> (String, String, String) {
    let path = shown(original_path);
    if recent_reveal_target(original_path, unavailable).is_some() {
        (
            format!("{reveal_label}: {path}"),
            path.clone().into_owned(),
            String::new(),
        )
    } else {
        (
            format!("{unavailable_label}: {path}"),
            path.clone().into_owned(),
            unavailable_label.to_owned(),
        )
    }
}

#[cfg(test)]
#[path = "chrome_layout_tests.rs"]
mod chrome_layout_tests;
#[cfg(test)]
pub(in crate::viewport) use chrome_layout_tests::capture_text;

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn stalled_picture_can_be_cancelled_over_combine_after_start(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready.png");
        std::fs::write(&ready, b"\x89PNG\r\n\x1a\n").unwrap();
        let options = cx.update(session::tests::test_session);
        let (view, cx) =
            cx.add_window_view(|window, cx| Viewer::new(options, "start".into(), window, cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("start-page").is_some());
        cx.update(|window, cx| {
            application::submit(vec![dir.path().join("slow.png")], cx);
            view.update(cx, |viewer, cx| {
                viewer.open_combine_page(window, cx);
                viewer.queue_combine_for_test(vec![ready], cx);
                viewer
                    .opening_delay
                    .force_elapsed_for_test(crate::viewport::LOADING_REVEAL_DELAY);
                assert!(viewer.opening_label(cx).unwrap().contains("slow.png"));
            });
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds("combine-row-0").is_some());
        let cancel = cx
            .debug_bounds("dismiss-open")
            .expect("Cancel over Combine");
        cx.simulate_click(cancel.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(cx.read(application::pending), 0);
        assert!(cx.debug_bounds("combine-row-0").is_some());
    }

    #[gpui::test]
    fn recent_rows_span_the_divider_and_keep_the_name_inset(cx: &mut gpui::TestAppContext) {
        use crate::viewport::{chrome::ChromeViewerHost, tab::tests::test_options};
        use crate::workspace::recent::Recent;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.pdf");
        std::fs::write(&file, b"%PDF-1.4\n").unwrap();
        let mut recent = Recent::load(None, false).unwrap();
        assert!(recent.opened(&file).unwrap());
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::field::install(cx);
            application::install_test_workspace(cx);
            session::install(None, None, recent, test_options(), (1280., 800.), cx);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let viewer = cx.new(|cx| Viewer::new(test_options(), "start".into(), window, cx));
            ChromeViewerHost::new(viewer, window, cx)
        });
        let handle = cx.update(|window, _| window.window_handle());
        let scale = cx.read(|cx| cx.global::<Settings>().active.scale());
        for (width, compact) in [(1920., false), (1280., false), (900., false), (600., true)] {
            cx.simulate_window_resize(handle, gpui::size(px(width), px(800.)));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let frame = cx.debug_bounds("recent-table-frame").unwrap();
            let row = cx.debug_bounds("recent-row-0").unwrap();
            let name_left = (frame.left() + px((15. + tokens::SPACE_13XL) * scale)).round();
            assert_eq!((row.left(), row.right()), (frame.left(), frame.right()));
            assert_eq!(cx.debug_bounds("recent-name-0").unwrap().left(), name_left);
            let header = cx.debug_bounds("recent-table-head");
            assert_eq!(header.is_none(), compact);
            if let Some(header) = header {
                assert_eq!(
                    (header.left(), header.right()),
                    (frame.left(), frame.right())
                );
                assert_eq!(
                    cx.debug_bounds("recent-col-head-name").unwrap().left(),
                    name_left
                );
            }
        }
    }

    /// The column headings keep their place while the rows move under them, with the rail beside the
    /// table and above it, and the wheel over the headings moves the rows too.
    #[gpui::test]
    fn recent_headings_stay_while_the_rows_scroll(cx: &mut gpui::TestAppContext) {
        use crate::viewport::{chrome::ChromeViewerHost, tab::tests::test_options};
        use crate::workspace::recent::Recent;

        let dir = tempfile::tempdir().unwrap();
        let mut recent = Recent::load(None, false).unwrap();
        for index in 0..40 {
            let file = dir.path().join(format!("sample-{index}.pdf"));
            std::fs::write(&file, b"%PDF-1.4\n").unwrap();
            assert!(recent.opened(&file).unwrap());
        }
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::field::install(cx);
            application::install_test_workspace(cx);
            session::install(None, None, recent, test_options(), (1280., 800.), cx);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let viewer = cx.new(|cx| Viewer::new(test_options(), "start".into(), window, cx));
            ChromeViewerHost::new(viewer, window, cx)
        });
        let handle = cx.update(|window, _| window.window_handle());
        for (width, side_rail) in [(1280., true), (900., false)] {
            assert_eq!(
                super::super::settings_page::start_layout(width, 1.).side_rail,
                side_rail
            );
            cx.simulate_window_resize(handle, gpui::size(px(width), px(800.)));
            // The page learns its new width in the first frame, then starts from the first row.
            for _ in 0..3 {
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
            }
            let head = cx.debug_bounds("recent-table-head").unwrap();
            cx.simulate_event(gpui::ScrollEvent {
                position: point(head.center().x, head.bottom() + px(90.)),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(5000.))),
                ..Default::default()
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let row = cx.debug_bounds("recent-row-0").unwrap();
            assert_eq!(row.top(), head.bottom(), "{width}");
            for (at, moved) in [
                (point(row.center().x, row.top() + px(90.)), 60.),
                (head.center(), 120.),
            ] {
                cx.simulate_event(gpui::ScrollEvent {
                    position: at,
                    delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-60.))),
                    ..Default::default()
                });
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                assert_eq!(cx.debug_bounds("recent-table-head"), Some(head), "{width}");
                let now = cx.debug_bounds("recent-row-0").unwrap();
                assert_eq!(now.top(), row.top() - px(moved), "{width}");
            }
        }
    }

    #[gpui::test]
    fn a_control_in_a_hovered_recent_row_shows_its_own_hover(cx: &mut gpui::TestAppContext) {
        use crate::viewport::{chrome::ChromeViewerHost, tab::tests::test_options};
        use crate::workspace::recent::Recent;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.pdf");
        std::fs::write(&file, b"%PDF-1.4\n").unwrap();
        let mut recent = Recent::load(None, false).unwrap();
        assert!(recent.opened(&file).unwrap());
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::field::install(cx);
            application::install_test_workspace(cx);
            session::install(None, None, recent, test_options(), (1280., 800.), cx);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let viewer = cx.new(|cx| Viewer::new(test_options(), "start".into(), window, cx));
            ChromeViewerHost::new(viewer, window, cx)
        });
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_window_resize(handle, gpui::size(px(1280.), px(800.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        for dark in [false, true] {
            cx.update(|window, cx| {
                cx.global_mut::<Settings>().active.dark = dark;
                window.draw(cx).clear(cx);
            });
            let theme = crate::shell::theme::Theme::new(dark);
            assert_ne!(theme.row.hover, theme.bar.hover);
            let expected_row: gpui::Background = theme.bar.hover.into();
            let expected_action: gpui::Background = theme.row.hover.into();

            // Hovering the folder reveal control inside a hovered row must paint
            // both the row highlight and the distinct row hover fill.
            let reveal_center = cx.debug_bounds("recent-reveal-0").unwrap().center();
            cx.simulate_mouse_move(reveal_center, None, Default::default());
            cx.update(|window, cx| {
                let _ = window.draw(cx);
                let quads = window.painted_quads();
                assert!(
                    quads.iter().any(|q| q.background == expected_row),
                    "row highlight must paint when hovering reveal (dark={dark})"
                );
                assert!(
                    quads.iter().any(|q| q.background == expected_action),
                    "reveal control inside row must paint row hover (dark={dark})"
                );
            });

            // Hovering the remove `x` button inside the row must also paint row hover.
            let remove_box = cx.debug_bounds("recent-remove-0").unwrap();
            let remove_pt = point(remove_box.right() - px(24.), remove_box.center().y);
            cx.simulate_mouse_move(remove_pt, None, Default::default());
            cx.update(|window, cx| {
                let _ = window.draw(cx);
                let quads = window.painted_quads();
                assert!(
                    quads.iter().any(|q| q.background == expected_action),
                    "remove button inside row must paint row hover (dark={dark})"
                );
            });
        }
    }

    #[gpui::test]
    fn a_press_on_another_menu_button_switches_menus_at_once(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("menu-switch", cx);
        cx.update(|window, _| window.resize(gpui::size(px(1440.), px(900.))));
        cx.run_until_parked();
        let button = |cx: &mut gpui::VisualTestContext, id: &str| {
            cx.read(|cx| {
                let buttons = &view.read(cx).buttons;
                buttons
                    .iter()
                    .find(|(key, _)| *key == id)
                    .unwrap()
                    .1
                    .center()
            })
        };
        let opened_by = |cx: &mut gpui::VisualTestContext, id: &str| {
            cx.read(|cx| view.read(cx).menu_opened_by(id, cx))
        };
        let zoom_open = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| view.read(cx).controls.zoom_popover.is_some())
        };
        let none = gpui::Modifiers::none();
        let (annotate, scan, zoom) = (
            button(cx, "toolbar-annotate"),
            button(cx, "toolbar-scan-ocr"),
            button(cx, "actual-size"),
        );

        // The first menu opens on the click, as Stable's does.
        cx.simulate_mouse_down(annotate, MouseButton::Left, none);
        assert!(!cx.read(|cx| view.read(cx).menu_open(cx)));
        cx.simulate_mouse_up(annotate, MouseButton::Left, none);
        assert!(opened_by(cx, "toolbar-annotate"));

        cx.simulate_mouse_down(scan, MouseButton::Left, none);
        assert!(opened_by(cx, "toolbar-scan-ocr"), "the press switches");
        cx.simulate_mouse_up(scan, MouseButton::Left, none);
        assert!(
            opened_by(cx, "toolbar-scan-ocr"),
            "the release changes nothing"
        );

        cx.simulate_mouse_down(zoom, MouseButton::Left, none);
        assert!(zoom_open(cx) && !cx.read(|cx| view.read(cx).menu_open(cx)));
        cx.simulate_mouse_up(zoom, MouseButton::Left, none);
        assert!(zoom_open(cx));

        cx.simulate_mouse_down(annotate, MouseButton::Left, none);
        assert!(!zoom_open(cx) && opened_by(cx, "toolbar-annotate"));
        cx.simulate_mouse_up(annotate, MouseButton::Left, none);

        // A second press on the open menu's own button closes it for good.
        cx.simulate_click(annotate, none);
        assert!(!cx.read(|cx| view.read(cx).menu_open(cx)));
        assert!(cx.update(|window, cx| view.read(cx).focus.is_focused(window)));
        cx.simulate_click(annotate, none);
        assert!(opened_by(cx, "toolbar-annotate"));

        // In a wide window "..." opens an ordinary anchored menu; a press switches to it
        // immediately, and a second press on "..." closes it without reopening.
        let more = button(cx, "menu");
        cx.simulate_mouse_down(more, MouseButton::Left, none);
        assert!(
            opened_by(cx, "menu") && cx.read(|cx| view.read(cx).controls.dialog_kind().is_none())
        );
        cx.simulate_mouse_up(more, MouseButton::Left, none);
        assert!(opened_by(cx, "menu"), "the release changes nothing");
        cx.simulate_click(more, none);
        cx.run_until_parked();
        assert!(!cx.read(|cx| view.read(cx).menu_open(cx)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn djvu_task_menus_open_with_no_actions_available(cx: &mut gpui::TestAppContext) {
        use crate::engine::{DjvuDocument, DjvuPageSize};

        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("djvu-task-menus", cx);
        cx.update(|window, cx| {
            let size = DjvuPageSize {
                width: 600,
                height: 800,
                dpi: 96,
                rotation: 0,
            };
            let (source, pages) = crate::viewport_djvu::Djvu::new(DjvuDocument {
                epoch: 1,
                page_count: 4,
                doc_type: "single".into(),
                pages: vec![Some(size); 4],
            })
            .unwrap();
            view.update(cx, |viewer, cx| {
                let document = viewer.document.as_mut().unwrap();
                document.source = crate::viewport::Source::Djvu(source);
                document.pages = pages;
                cx.notify();
            });
            window.resize(gpui::size(px(1440.), px(900.)));
        });
        cx.run_until_parked();
        for id in ["toolbar-annotate", "toolbar-scan-ocr"] {
            let position = cx.read(|cx| {
                view.read(cx)
                    .buttons
                    .iter()
                    .find(|(key, _)| *key == id)
                    .unwrap()
                    .1
                    .center()
            });
            cx.simulate_click(position, gpui::Modifiers::none());
            assert!(
                cx.read(|cx| view.read(cx).menu_open(cx)),
                "{id} should open"
            );
            cx.simulate_keystrokes("down enter");
            assert!(
                cx.read(|cx| view.read(cx).menu_open(cx)),
                "{id} should have no keyboard choice"
            );
            cx.simulate_keystrokes("escape");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn fit_buttons_and_annotate_icon_use_the_inner_reader_width(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("fit-width-breakpoint", cx);
        let handle = cx.update(|window, _| window.window_handle());
        for sidebar_open in [false, true] {
            if sidebar_open {
                cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| viewer.toggle_sidebar(window, cx));
                });
            }
            let mut annotate_widths = Vec::new();
            for (width, inline) in [(1280., false), (1282., true)] {
                cx.simulate_window_resize(handle, gpui::size(px(width), px(820.)));
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));
                cx.update(|window, cx| window.draw(cx).clear(cx));
                annotate_widths.push(cx.debug_bounds("toolbar-annotate").unwrap().size.width);
                for id in ["fit-width", "fit-page"] {
                    assert_eq!(
                        cx.debug_bounds(id).is_some(),
                        inline,
                        "{id} at {width}px, sidebar open={sidebar_open}",
                    );
                }
            }
            assert_eq!(annotate_widths[1] - annotate_widths[0], px(21.));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn first_and_last_page_show_the_whole_page(cx: &mut gpui::TestAppContext) {
        use crate::{layout::ViewMode, viewport::Zoom};
        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.continuous = true;
            viewer.view_mode = ViewMode::Single;
            let bounds =
                gpui::Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(1200.), px(800.)));
            let last = viewer.page_count();
            for zoom in [Zoom::FitHeight, Zoom::FitWidth] {
                viewer.zoom = zoom;
                viewer.prepare(bounds, 2.0, false, cx);
                for (action, from, page) in
                    [(Action::LastPage, 1, last), (Action::FirstPage, last, 1)]
                {
                    viewer.jump(page);
                    let typed = viewer.scroll;
                    viewer.jump(from);
                    viewer.prepare(bounds, 2.0, false, cx);
                    viewer.run_action(action, Origin::Toolbar, window, cx);
                    let frame = viewer.prepare(bounds, 2.0, false, cx);
                    assert_eq!(viewer.scroll, typed, "{action:?} lands like its number");
                    assert_eq!(viewer.page, page);
                    let whole = (frame.pages.iter())
                        .any(|sheet| sheet.top() >= px(0.) && sheet.bottom() <= px(800.));
                    assert_eq!(whole, zoom == Zoom::FitHeight, "{action:?}");
                }
            }
        });
    }

    #[gpui::test]
    fn back_names_its_destination_and_returns_to_that_page(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("back-target", cx);
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_accessibility_activation();
        cx.simulate_window_resize(handle, gpui::size(px(1600.), px(820.)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("navigate-back").is_none());
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.jump_edge(true, cx)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let back = cx.debug_bounds("navigate-back").expect("Back after a jump");
        let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
        assert!(tree.contains("Back to page \u{2068}1\u{2069}"));
        cx.simulate_click(back.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).page), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn back_returns_to_the_start_of_the_sheet_when_the_indicator_advances(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::workspace::navigation;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("back-anchor", cx);
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_accessibility_activation();
        cx.simulate_window_resize(handle, gpui::size(px(1600.), px(820.)));
        let settle = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.executor().advance_clock(navigation::SETTLE);
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        settle(cx);
        for earlier in [false, true] {
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.continuous = true;
                    viewer.set_view_mode(crate::layout::ViewMode::Single);
                    viewer.zoom_to(super::super::Zoom::Manual(2.), viewer.centre());
                    viewer.tab.history = navigation::History::default();
                    viewer.jump(if earlier { 1 } else { 2 });
                    cx.notify();
                })
            });
            settle(cx);
            if earlier {
                cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.sidebar_jump(2, cx)));
                settle(cx);
            }
            cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.sidebar_jump(3, cx)));
            settle(cx);
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    // Leave just the bottom of page two above the visible part of page three.
                    let rect = viewer.geometry.as_ref().unwrap().page_rects[1];
                    viewer.scroll.top = rect.top + rect.height - 8.;
                    cx.notify();
                })
            });
            settle(cx);
            cx.update(|window, cx| {
                let viewer = view.read(cx);
                assert_eq!((viewer.page, viewer.live_anchor().page), (3, 2));
                let back = Action::Reader(Command::NavigateBack);
                assert!(back.state(viewer.focus_state(window, cx)).enabled);
            });
            let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
            assert!(tree.contains("Back to page \u{2068}2\u{2069}"));
            let back = cx.debug_bounds("navigate-back").unwrap();
            cx.simulate_click(back.center(), gpui::Modifiers::default());
            settle(cx);
            cx.read(|cx| {
                let viewer = view.read(cx);
                assert_eq!(viewer.page, 2);
                let rect = viewer.geometry.as_ref().unwrap().page_rects[1];
                assert!(viewer.scroll.top <= rect.top + 1.);
            });
            if earlier {
                let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
                assert!(tree.contains("Back to page \u{2068}1\u{2069}"));
                let back = cx.debug_bounds("navigate-back").unwrap();
                cx.simulate_click(back.center(), gpui::Modifiers::default());
                cx.run_until_parked();
                assert_eq!(cx.read(|cx| view.read(cx).page), 1);
            } else {
                // Forward is possible now, so both buttons stay and Back is only disabled.
                cx.update(|window, cx| {
                    let back = Action::Reader(Command::NavigateBack);
                    let focus = view.read(cx).focus_state(window, cx);
                    assert!(!back.state(focus).enabled);
                });
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn an_empty_recent_list_says_what_to_do_and_has_no_search(cx: &mut gpui::TestAppContext) {
        use crate::viewport::{chrome::ChromeViewerHost, tab::tests::test_options};
        use crate::workspace::recent::Recent;

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            crate::ui::install(cx);
            crate::field::install(cx);
            application::install_test_workspace(cx);
            let recent = Recent::load(None, false).unwrap();
            session::install(None, None, recent, test_options(), (1280., 800.), cx);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let viewer = cx.new(|cx| Viewer::new(test_options(), "start".into(), window, cx));
            ChromeViewerHost::new(viewer, window, cx)
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("recent-search").is_none());
        assert!(cx.debug_bounds("recent-search-box").is_none());
        assert!(cx.debug_bounds("recent-empty-hint").is_some());
    }

    #[gpui::test]
    fn zoom_popover_buttons_work_from_the_keyboard(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("zoom-keyboard", cx);
        cx.update(|window, cx| {
            window.activate_window();
            let trigger = view.read(cx).controls.zoom_button_focus.clone();
            window.focus(&trigger, cx);
            window.draw(cx).clear(cx);
        });
        let press = |cx: &mut gpui::VisualTestContext, key| {
            let keystroke = gpui::Keystroke::parse(key).unwrap();
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
        };
        press(cx, "enter");
        assert!(cx.read(|cx| view.read(cx).controls.zoom_popover_field().is_some()));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let toolbar = cx.debug_bounds("reader-toolbar").unwrap();
        let popover = cx.debug_bounds("zoom-popover").unwrap();
        assert!(
            popover.top() > toolbar.bottom(),
            "the popover {popover:?} clears the toolbar's line {toolbar:?}",
        );
        cx.update(|window, cx| {
            window.focus_prev(cx);
            window.draw(cx).clear(cx);
        });
        press(cx, "enter");
        assert!(cx.read(|cx| matches!(view.read(cx).zoom, super::super::Zoom::Manual(3.0))));

        cx.update(|window, cx| {
            let trigger = view.read(cx).controls.zoom_button_focus.clone();
            window.focus(&trigger, cx);
        });
        press(cx, "space");
        assert!(cx.read(|cx| view.read(cx).controls.zoom_popover_field().is_some()));
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            window.draw(cx).clear(cx);
        });
        press(cx, "escape");
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.controls.zoom_popover_field().is_none());
            assert!(viewer.controls.zoom_button_focus.is_focused(window));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn toolbar_icon_tooltip_paints_on_tab_focus(cx: &mut gpui::TestAppContext) {
        // Judges the finished surface, not its fade.
        cx.update(|cx| cx.set_reduce_motion(true));
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("toolbar-focus-tip", cx);
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_window_resize(handle, gpui::size(px(1000.), px(820.)));
        cx.update(|window, cx| {
            window.activate_window();
            let trigger = view.read(cx).controls.zoom_button_focus.clone();
            window.focus(&trigger, cx);
            window.draw(cx).clear(cx);
        });
        let tooltip_is_painted = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let zoom_out = view
                    .read(cx)
                    .buttons
                    .iter()
                    .find(|(id, _)| *id == "zoom-out")
                    .unwrap()
                    .1
                    .scale(window.scale_factor());
                window.painted_quads().iter().any(|quad| {
                    quad.bounds.top() >= zoom_out.bottom()
                        && quad.bounds.top() < zoom_out.bottom() + zoom_out.size.height
                        && quad.bounds.left() <= zoom_out.right()
                        && quad.bounds.right() > zoom_out.left()
                        && quad.background
                            == gpui::solid_background(
                                Theme::new(cx.global::<Settings>().active.dark).overlay,
                            )
                })
            })
        };
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("shift-tab").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.update(|window, cx| window.focus_prev(cx));
        assert!(
            tooltip_is_painted(cx),
            "Zoom Out should show its tooltip on Tab"
        );
        cx.simulate_keystrokes("escape");
        assert!(!tooltip_is_painted(cx), "Escape should dismiss the tooltip");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_long_recent_name_keeps_its_ending_apart() {
        let long = format!("{}revision-A-approved.pdf", "Engineering_Review_".repeat(3));
        let (head, tail) = split_file_name(&long);
        assert_eq!(tail.chars().count(), 24);
        assert!(tail.ends_with("revision-A-approved.pdf"));
        assert_eq!(format!("{head}{tail}"), long);
        assert_eq!(split_file_name("short.pdf"), ("short.pdf", ""));
        assert_eq!(FileTypeKind::from_name("Scan.DJVU"), FileTypeKind::Djvu);
        assert_eq!(FileTypeKind::from_name("a.pdf"), FileTypeKind::Pdf);
        assert_eq!(FileTypeKind::from_name("photo.png"), FileTypeKind::Image);
        assert_eq!(FileTypeKind::from_name("scan.JP2"), FileTypeKind::Image);
        assert_eq!(FileTypeKind::from_name("notes.txt"), FileTypeKind::Document);
        // Compact breakpoint matches Stable's `@container (max-width: 40rem)`:
        // a ~500 px split pane at Large interface size (1.125x) collapses to the
        // stacked list so column headers never wrap letter-by-letter.
        let split_large = super::super::settings_page::start_layout(500.0, 1.125);
        assert!(!split_large.side_rail);
        assert!(recent_table_is_compact(split_large.main_width, 1.125));
        let top_row = super::super::settings_page::start_layout(900.0, 1.0);
        assert!(!recent_table_is_compact(top_row.main_width, 1.0));
        let wide = super::super::settings_page::start_layout(1440.0, 1.0);
        assert!(wide.side_rail);
        assert!(!recent_table_is_compact(wide.main_width, 1.0));
    }

    #[test]
    fn toolbar_clusters_collapse_cleanly_from_1920_to_minimum_width() {
        let wide = ToolbarLayout::for_width(1920.0, 1.0);
        assert!(
            wide.edges
                && wide.save
                && wide.print
                && wide.history
                && wide.settings
                && wide.fullscreen
                && wide.nav_history
        );
        assert!(
            wide.tasks
                && wide.task_labels
                && wide.interaction
                && wide.fit
                && wide.continuous_scroll
                && wide.page_total
                && wide.page_edges
                && wide.zoom_steps
        );

        let w1440 = ToolbarLayout::for_width(1440.0, 1.0);
        assert!(w1440.nav_history && w1440.continuous_scroll && w1440.fit);

        // Continuous Scroll (36em = 1296 px) folds away before Fit Width / Fit Height (34em = 1224 px).
        let w1280 = ToolbarLayout::for_width(1280.0, 1.0);
        assert!(w1280.edges && w1280.save && w1280.print && w1280.history && w1280.task_labels);
        assert!(w1280.interaction && w1280.fit && w1280.page_edges && w1280.zoom_steps);
        assert!(!w1280.continuous_scroll && !w1280.nav_history);

        // At half-screen widths (900 px inner = 960 px window @ 1x; 740 px inner = 800 px window @ 1x),
        // Annotate & Scan & OCR stay on the toolbar as compact icons while lower-frequency buttons fold first.
        let w900 = ToolbarLayout::for_width(900.0, 1.0);
        assert!(w900.tasks && !w900.task_labels && !w900.page_edges);
        assert!(w900.fullscreen && w900.settings && w900.print && w900.history && w900.save);

        let w740 = ToolbarLayout::for_width(740.0, 1.0);
        assert!(w740.tasks && !w740.task_labels && w740.save && w740.zoom_steps && w740.edges);
        assert!(
            !w740.page_edges && !w740.fullscreen && !w740.settings && !w740.print && !w740.history
        );

        // At minimum width (~480 px), secondary clusters collapse while Page, Zoom display and More stay.
        let min = ToolbarLayout::for_width(480.0, 1.0);
        assert!(!min.page_total && !min.page_edges && !min.edges && !min.zoom_steps && !min.save);
        assert!(
            !min.print
                && !min.history
                && !min.settings
                && !min.fullscreen
                && !min.tasks
                && !min.task_labels
                && !min.interaction
                && !min.fit
                && !min.continuous_scroll
                && !min.nav_history
        );

        // Collapse order: nav_history (38em) -> continuous_scroll (36em) -> fit (34em)
        // -> interaction (31em) -> task_labels (28.5em) -> page_edges (27em) -> fullscreen (25em)
        // -> settings (24em) -> print (23em) -> history (22em) -> zoom_steps (19.5em)
        // -> save (17.5em) -> edges (16em) -> tasks (13.5em) -> page_total (520 px).
        let w1180 = ToolbarLayout::for_width(1180.0, 1.0);
        assert!(!w1180.continuous_scroll && !w1180.fit && w1180.interaction && w1180.task_labels);
        let w1060 = ToolbarLayout::for_width(1060.0, 1.0);
        assert!(!w1060.interaction && w1060.task_labels && w1060.page_edges);
        let w600 = ToolbarLayout::for_width(600.0, 1.0);
        assert!(!w600.save && w600.edges && w600.tasks && w600.page_total);
        let w530 = ToolbarLayout::for_width(530.0, 1.0);
        assert!(!w530.edges && w530.tasks && w530.page_total);

        // Ensure toolbar dropdown labels resolve in the English catalog (never literal keys).
        let strings = crate::shell::catalog::Strings::default();
        assert_eq!(strings.text("mobile.annotate"), "Annotate");
        assert_eq!(strings.text("toolbar.scanAndOcr"), "Scan & OCR");
        assert_eq!(strings.text("zoom.continuousScroll"), "Continuous Scroll");
    }

    #[gpui::test]
    fn half_screen_toolbar_keeps_annotate_and_scan_ocr_clickable(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("half-screen-bar", cx);
        for (width, scale) in [(960., 1.0), (960., 1.25), (720., 1.0), (720., 1.25)] {
            cx.update(|_, cx| {
                cx.global_mut::<Settings>()
                    .active
                    .set_scale_override_for_test(Some(scale));
            });
            cx.simulate_resize(gpui::size(px(width), px(900.)));
            cx.refresh().unwrap();
            cx.run_until_parked();

            let annotate = cx
                .debug_bounds("toolbar-annotate")
                .unwrap_or_else(|| panic!("Annotate missing at {width}x900 @{scale}x"));
            let scan = cx
                .debug_bounds("toolbar-scan-ocr")
                .unwrap_or_else(|| panic!("Scan & OCR missing at {width}x900 @{scale}x"));
            assert!(
                annotate.right() <= scan.left() + px(0.5) && scan.right() <= px(width + 1.0),
                "task triggers must not overlap or overflow at {width} @{scale}x: {annotate:?} {scan:?}"
            );

            // Both triggers open their real command menus on pointer click.
            cx.simulate_click(annotate.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            assert!(
                cx.read(|cx| view.read(cx).menu_opened_by("toolbar-annotate", cx)),
                "Annotate must open its menu at {width} @{scale}x"
            );
            cx.simulate_click(scan.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            assert!(
                cx.read(|cx| view.read(cx).menu_opened_by("toolbar-scan-ocr", cx)),
                "Scan & OCR must open its menu at {width} @{scale}x"
            );
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
        cx.update(|_, cx| {
            cx.global_mut::<Settings>()
                .active
                .set_scale_override_for_test(None);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn recent_reveal_target_requires_available_absolute_path() {
        let abs = std::env::temp_dir().join("evb-recent-reveal-sample.pdf");
        let abs_str = abs.to_string_lossy().into_owned();
        assert_eq!(recent_reveal_target(&abs_str, false), Some(abs));
        assert_eq!(recent_reveal_target(&abs_str, true), None);
        assert_eq!(recent_reveal_target("relative/sample.pdf", false), None);
        assert_eq!(recent_reveal_target("", false), None);

        let strings = crate::shell::catalog::Strings::default();
        let reveal = strings.text("status.showInFolder");
        let unavailable = strings.text("emptyState.fileUnavailable");
        assert_eq!(
            recent_reveal_presentation(&abs_str, false, reveal, unavailable),
            (
                format!("{reveal}: {abs_str}"),
                abs_str.clone(),
                String::new()
            )
        );
        assert_eq!(
            recent_reveal_presentation(&abs_str, true, reveal, unavailable),
            (
                format!("{unavailable}: {abs_str}"),
                abs_str,
                unavailable.to_owned()
            )
        );
        assert_eq!(
            recent_reveal_presentation("relative/sample.pdf", false, reveal, unavailable),
            (
                format!("{unavailable}: relative/sample.pdf"),
                "relative/sample.pdf".to_owned(),
                unavailable.to_owned()
            )
        );
    }

    #[gpui::test]
    fn inline_page_editor_commits_cancels_blurs_and_returns_focus(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler as _;
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("inline-page-basic", cx);
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        let width_before = cx.read(|cx| {
            view.read(cx)
                .buttons
                .iter()
                .find(|(id, _)| *id == "page-navigation")
                .map(|(_, b)| f32::from(b.size.width))
        });

        // Open via PageNavigation command: inline field opens with zero modal dialog.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.run_action(
                    Action::Reader(Command::PageNavigation),
                    Origin::Keyboard,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let (field, width_editing) = cx.update(|window, cx| {
            let (field, width_editing) = {
                let viewer = view.read(cx);
                assert_eq!(
                    viewer.controls.dialog_kind(),
                    None,
                    "PageNavigation must not open a modal dialog"
                );
                let field = viewer
                    .controls
                    .page_editor_field()
                    .expect("inline page editor should be open")
                    .clone();
                assert_eq!(field.read(cx).text(), "1");
                let width_editing = viewer
                    .buttons
                    .iter()
                    .find(|(id, _)| *id == "page-navigation")
                    .map(|(_, b)| f32::from(b.size.width));
                (field, width_editing)
            };
            let selected = field.update(cx, |f, cx| f.selected_text_range(false, window, cx));
            assert_eq!(
                selected.map(|s| s.range),
                Some(0..1),
                "current page text must be selected on open"
            );
            (field, width_editing)
        });
        assert_eq!(
            width_before, width_editing,
            "inline page editor must not shift toolbar width"
        );

        // Enter commits valid page and returns keyboard focus to the reading surface.
        cx.update(|window, cx| {
            field.update(cx, |f, cx| f.replace_text_in_range(None, "2", window, cx));
            window.dispatch_action(Box::new(crate::field::CommitPage), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.can_navigate(crate::workspace::navigation::Step::Back, cx));
            assert_eq!(viewer.page, 2);
            assert!(viewer.controls.page_editor_field().is_none());
            assert!(
                viewer.focus.is_focused(window),
                "Enter commit must return keyboard focus to the reading surface"
            );
        });

        // Escape cancels without jumping and returns keyboard focus to the page button.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.open_page_editor(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).controls.page_editor_field().unwrap().clone();
            field.update(cx, |f, cx| f.replace_text_in_range(None, "1", window, cx));
            window.dispatch_action(Box::new(crate::field::CancelPage), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.page, 2, "Escape must not change page");
            assert!(viewer.controls.page_editor_field().is_none());
            assert!(
                viewer.controls.page_button_focus.is_focused(window),
                "Escape cancel must return keyboard focus to the page button"
            );
        });

        // Blur commits valid page without stealing focus back to the page button.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.open_page_editor(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| {
            let field = view.read(cx).controls.page_editor_field().unwrap().clone();
            field.update(cx, |f, cx| f.replace_text_in_range(None, "1", window, cx));
            let reader_focus = view.read(cx).focus.clone();
            window.focus(&reader_focus, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.page, 1, "blur must commit valid page");
            assert!(viewer.controls.page_editor_field().is_none());
            assert!(
                viewer.focus.is_focused(window),
                "blur commit must keep focus on the newly focused target"
            );
        });

        // Invalid values (non-numeric and out-of-range) go nowhere and close cleanly.
        for invalid in ["abc", "999", ""] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| viewer.open_page_editor(window, cx));
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                let field = view.read(cx).controls.page_editor_field().unwrap().clone();
                field.update(cx, |f, cx| {
                    f.replace_text_in_range(None, invalid, window, cx)
                });
                window.dispatch_action(Box::new(crate::field::CommitPage), cx);
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                let viewer = view.read(cx);
                assert_eq!(viewer.page, 1, "invalid {invalid:?} must not change page");
                assert!(
                    viewer.controls.page_editor_field().is_none(),
                    "invalid {invalid:?} must still close the inline editor"
                );
                assert!(viewer.focus.is_focused(window));
            });
        }
    }

    #[gpui::test]
    fn inline_page_editor_keeps_an_unchanged_duplicate_label(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("same-folio", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, _| {
                let total = viewer.pages().len();
                viewer.document.as_mut().unwrap().labels =
                    crate::page_labels::PageLabels::from_report(
                        serde_json::json!([{"pageIndex": 0, "prefix": "Plate"}]),
                        total,
                    );
                viewer.jump(2);
                assert_eq!(viewer.page_text(), "Plate");
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        let button = cx.debug_bounds("page-navigation").unwrap();
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).controls.page_editor_field().is_some()));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).controls.page_editor_field().is_none()));
        assert_eq!(cx.read(|cx| view.read(cx).page), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn inline_page_editor_supports_printed_labels_first_last_resync_and_ime(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler as _;
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("inline-page-labels", cx);
        cx.run_until_parked();

        // Install printed Roman labels ("i", "ii", ...) across all pages.
        let total_pages = cx.read(|cx| view.read(cx).pages().len());
        assert!(total_pages >= 2);
        cx.update(|_, cx| {
            view.update(cx, |viewer, _| {
                if let Some(doc) = &mut viewer.document {
                    doc.labels = crate::page_labels::PageLabels::from_report(
                        serde_json::json!([{"pageIndex": 0, "style": "r", "start": 1}]),
                        total_pages,
                    );
                }
            });
        });

        // Open on page 1 -> prefilled with "i"; typing "ii" + Enter jumps to page 2.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.open_page_editor(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).controls.page_editor_field().unwrap().clone();
            assert_eq!(field.read(cx).text(), "i");
            field.update(cx, |f, cx| f.replace_text_in_range(None, "ii", window, cx));
            window.dispatch_action(Box::new(crate::field::CommitPage), cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).page), 2);

        // First / Last close the inline editor.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.open_page_editor(window, cx);
                assert!(viewer.controls.page_editor_field().is_some());
                viewer.jump_edge(false, cx);
                assert_eq!(viewer.page, 1);
                assert!(
                    viewer.controls.page_editor_field().is_none(),
                    "First must close the inline editor"
                );
                viewer.open_page_editor(window, cx);
                viewer.jump_edge(true, cx);
                assert_eq!(viewer.page, total_pages);
                assert!(
                    viewer.controls.page_editor_field().is_none(),
                    "Last must close the inline editor"
                );
            });
        });

        // External page change while editing resyncs the input text.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.jump(2);
                viewer.open_page_editor(window, cx);
                assert_eq!(
                    viewer.controls.page_editor_field().unwrap().read(cx).text(),
                    "ii"
                );
                viewer.run_action(Action::PreviousPage, Origin::Toolbar, window, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| {
                view.read(cx)
                    .controls
                    .page_editor_field()
                    .unwrap()
                    .read(cx)
                    .text()
                    .to_owned()
            }),
            "i",
            "page change while editing must resync input value"
        );

        // Active IME composition is never broken by a blur commit.
        cx.update(|window, cx| {
            let field = view.read(cx).controls.page_editor_field().unwrap().clone();
            field.update(cx, |f, cx| {
                f.replace_and_mark_text_in_range(None, "あ", None, window, cx);
            });
            assert!(field.read(cx).is_composing());
            view.update(cx, |viewer, cx| viewer.blur_page_editor(window, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let field = view
                .read(cx)
                .controls
                .page_editor_field()
                .expect("blur during IME composition must not close the editor");
            assert!(
                field.read(cx).is_composing(),
                "IME composition must survive blur without premature commit"
            );
        });
    }

    /// Fullscreen has no toolbar, so its zoom field does not open there.
    #[gpui::test]
    fn fullscreen_opens_no_zoom_field(cx: &mut gpui::TestAppContext) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("zen-fields", cx);
        cx.run_until_parked();
        for fullscreen in [true, false] {
            cx.update(|window, _| window.toggle_fullscreen());
            cx.run_until_parked();
            cx.update(|window, cx| {
                assert_eq!(window.is_fullscreen(), fullscreen);
                view.update(cx, |viewer, cx| {
                    viewer.open_zoom_popover(window, cx);
                    assert_eq!(viewer.controls.zoom_popover_field().is_none(), fullscreen);
                });
            });
        }
    }

    /// Fullscreen draws the page field over the pages: Enter goes to the page,
    /// Escape leaves fullscreen and goes nowhere.
    #[gpui::test]
    fn fullscreen_page_field_goes_to_a_page(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("zen-page", cx);
        cx.update(|window, _| {
            window.activate_window();
            window.toggle_fullscreen();
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("page-navigation").is_none());
        let open_and_type = |cx: &mut gpui::VisualTestContext, page: &str| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let go = Action::Reader(Command::PageNavigation);
                    viewer.run_action(go, Origin::Keyboard, window, cx);
                });
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let field = cx
                .debug_bounds("page-navigation")
                .expect("the page field must be drawn in fullscreen");
            let area = cx.read(|cx| view.read(cx).page_hitbox.as_ref().unwrap().bounds);
            assert!(area.contains(&field.origin) && area.contains(&field.bottom_right()));
            cx.simulate_input(page);
        };

        open_and_type(cx, "3");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewer = view.read(cx);
            assert!(window.is_fullscreen());
            assert_eq!(viewer.page, 3);
            assert!(viewer.focus.is_focused(window));
        });
        assert!(cx.debug_bounds("page-navigation").is_none());

        // Leaving fullscreen with a half-typed page keeps the page.
        open_and_type(cx, "1");
        cx.update(|window, _| window.toggle_fullscreen());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(!window.is_fullscreen());
            assert_eq!(viewer.page, 3);
            assert!(viewer.controls.page_editor_field().is_none());
            assert!(viewer.focus.is_focused(window));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Space reads on by one screen, as in Stable, and never skips the rest of
    /// a page. A page shown whole gives way to the next. Page Down turns pages.
    #[gpui::test]
    fn space_moves_one_screen_and_page_down_one_page(cx: &mut gpui::TestAppContext) {
        use crate::viewport::Zoom;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("space-screen", cx);
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_window_resize(handle, gpui::size(px(1440.), px(820.)));
        cx.update(|window, _| window.activate_window());
        let show = |cx: &mut gpui::VisualTestContext, continuous: bool, zoom: Zoom| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.continuous = continuous;
                    viewer.zoom = zoom;
                    window.focus(&viewer.focus, cx);
                    cx.notify();
                });
                window.draw(cx).clear(cx);
                view.update(cx, |viewer, cx| {
                    viewer.jump(1);
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
        };
        let press = |cx: &mut gpui::VisualTestContext, key: &str| {
            cx.simulate_keystrokes(key);
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.read(|cx| {
                let viewer = view.read(cx);
                (viewer.page, viewer.scroll.top)
            })
        };
        for continuous in [true, false] {
            // A page about two screens high.
            show(cx, continuous, Zoom::Manual(2.0));
            let (height, start) = cx.read(|cx| {
                let viewer = view.read(cx);
                (viewer.viewport.1, viewer.scroll.top)
            });
            let (page, top) = press(cx, "space");
            assert_eq!(page, 1, "continuous: {continuous}");
            let step = top - start;
            assert!(
                step > height * 0.8 && step < height - 20.0,
                "a screen of {height} moved {step}, continuous: {continuous}"
            );
            let (page, top) = press(cx, "shift-space");
            assert_eq!(page, 1);
            assert!((top - start).abs() < 1.0, "{top} is not {start}");
            assert_eq!(press(cx, "pagedown").0, 2);

            show(cx, continuous, Zoom::FitHeight);
            assert_eq!(press(cx, "space").0, 2, "continuous: {continuous}");
            assert_eq!(press(cx, "shift-space").0, 1, "continuous: {continuous}");
        }
        show(cx, true, Zoom::FitHeight);
        for (key, direction) in [("space", 1.), ("shift-space", -1.)] {
            let (before, height) = view.update(cx, |v, _| {
                v.jump(2);
                v.scroll_by(0., -direction * v.viewport.1 / 4.);
                (v.scroll.top, v.viewport.1)
            });
            let distance = (press(cx, key).1 - before) * direction;
            assert!(distance > 0. && distance < height);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn zoom_popover_custom_input_applies_clamps_resets_and_escapes(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler as _;
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("zoom-popover-custom", cx);
        cx.run_until_parked();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.toggle_zoom_popover(window, cx));
        });
        cx.run_until_parked();

        // Opens with current zoom % selected.
        let field = cx.update(|window, cx| {
            let viewer = view.read(cx);
            let field = viewer
                .controls
                .zoom_popover_field()
                .expect("zoom popover should be open")
                .clone();
            let expected = viewer.zoom_percent().to_string();
            assert_eq!(field.read(cx).text(), expected);
            let selected = field.update(cx, |f, cx| f.selected_text_range(false, window, cx));
            assert_eq!(selected.map(|s| s.range), Some(0..expected.len()));
            field
        });

        // Valid custom percentage applies manual zoom, closes popover, and returns focus to page.
        cx.update(|window, cx| {
            field.update(cx, |f, cx| f.replace_text_in_range(None, "175", window, cx));
            window.dispatch_action(Box::new(crate::field::CommitZoom), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.controls.zoom_popover_field().is_none());
            assert!((viewer.scale(viewer.viewport) - 1.75).abs() < 0.01);
            assert!(
                viewer.focus.is_focused(window),
                "Enter commit in zoom field must return keyboard focus to the reading surface"
            );
        });

        // 5000% is accepted, and out-of-range percentage clamps cleanly to ZOOM_MAX (6400%).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.toggle_zoom_popover(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).controls.zoom_popover_field().unwrap().clone();
            field.update(cx, |f, cx| {
                f.replace_text_in_range(None, "5000", window, cx)
            });
            window.dispatch_action(Box::new(crate::field::CommitZoom), cx);
        });
        cx.run_until_parked();
        assert!((cx.read(|cx| view.read(cx).scale(view.read(cx).viewport)) - 50.0).abs() < 0.01);

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.toggle_zoom_popover(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).controls.zoom_popover_field().unwrap().clone();
            field.update(cx, |f, cx| {
                f.replace_text_in_range(None, "9000", window, cx)
            });
            window.dispatch_action(Box::new(crate::field::CommitZoom), cx);
        });
        cx.run_until_parked();
        assert!((cx.read(|cx| view.read(cx).scale(view.read(cx).viewport)) - 64.0).abs() < 0.01);
        assert_eq!(cx.read(|cx| view.read(cx).zoom_percent()), 6400);

        // Invalid custom zoom resets text to current effective zoom and stays open; Escape closes.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.toggle_zoom_popover(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).controls.zoom_popover_field().unwrap().clone();
            field.update(cx, |f, cx| f.replace_text_in_range(None, "abc", window, cx));
            window.dispatch_action(Box::new(crate::field::CommitZoom), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            let field = viewer
                .controls
                .zoom_popover_field()
                .expect("invalid custom zoom keeps popover open with reset value");
            assert_eq!(field.read(cx).text(), "6400");
            window.dispatch_action(Box::new(crate::field::CancelZoom), cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.controls.zoom_popover_field().is_none());
            assert!(viewer.controls.zoom_button_focus.is_focused(window));
        });
    }

    #[gpui::test]
    fn the_custom_zoom_takes_a_decimal_comma(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler as _;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("zoom-comma", cx);
        for typed in ["125,5", "125.5 %"] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| viewer.open_zoom_popover(window, cx));
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                let field = view.read(cx).controls.zoom_popover_field().unwrap().clone();
                field.update(cx, |f, cx| f.replace_text_in_range(None, typed, window, cx));
                window.dispatch_action(Box::new(crate::field::CommitZoom), cx);
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let viewer = view.read(cx);
                assert!(viewer.controls.zoom_popover_field().is_none(), "{typed}");
                assert!((viewer.scale(viewer.viewport) - 1.255).abs() < 1e-9);
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn zoom_popover_commits_valid_edited_zoom_on_blur_and_toggle_keeps_old_on_empty_or_escape(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler as _;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("zoom-blur-commit", cx);

        // 1. Typing valid zoom and blurring commits it instead of dropping it.
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| viewer.open_zoom_popover(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).controls.zoom_popover_field().unwrap().clone();
            field.update(cx, |f, cx| f.replace_text_in_range(None, "180", window, cx));
            window.draw(cx).clear(cx);
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.controls.zoom_popover_field().is_none());
            assert!((viewer.scale(viewer.viewport) - 1.8).abs() < 0.01);
        });

        // 2. Typing valid zoom and clicking the zoom toggle button commits it.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.open_zoom_popover(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).controls.zoom_popover_field().unwrap().clone();
            field.update(cx, |f, cx| f.replace_text_in_range(None, "210", window, cx));
            view.update(cx, |viewer, cx| viewer.toggle_zoom_popover(window, cx));
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.controls.zoom_popover_field().is_none());
            assert!((viewer.scale(viewer.viewport) - 2.1).abs() < 0.01);
        });

        // 3. A press on the page commits it too.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.open_zoom_popover(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.simulate_input("240");
        let popover = cx.debug_bounds("zoom-popover").unwrap();
        let beside = popover.bottom_right() + gpui::point(px(30.), px(-10.));
        cx.simulate_mouse_down(beside, MouseButton::Left, gpui::Modifiers::none());
        cx.simulate_mouse_up(beside, MouseButton::Left, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, _| {
                assert!(viewer.controls.zoom_popover_field().is_none());
                assert!((viewer.scale(viewer.viewport) - 2.4).abs() < 0.01);
                let centre = viewer.centre();
                viewer.zoom_to(crate::viewport::Zoom::Manual(2.1), centre);
            });
            window.draw(cx).clear(cx);
        });

        // 4. Empty or invalid text keeps previous zoom on blur.
        for bad in ["", "not-a-zoom"] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| viewer.open_zoom_popover(window, cx));
                window.draw(cx).clear(cx);
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                let field = view.read(cx).controls.zoom_popover_field().unwrap().clone();
                field.update(cx, |f, cx| f.replace_text_in_range(None, bad, window, cx));
                window.draw(cx).clear(cx);
                let focus = view.read(cx).focus.clone();
                window.focus(&focus, cx);
            });
            cx.run_until_parked();
            cx.read(|cx| {
                let viewer = view.read(cx);
                assert!(viewer.controls.zoom_popover_field().is_none());
                assert!((viewer.scale(viewer.viewport) - 2.1).abs() < 0.01);
            });
        }

        // 5. Escape cancels without committing.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.open_zoom_popover(window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let field = view.read(cx).controls.zoom_popover_field().unwrap().clone();
            field.update(cx, |f, cx| f.replace_text_in_range(None, "350", window, cx));
            window.dispatch_action(Box::new(crate::field::CancelZoom), cx);
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert!(viewer.controls.zoom_popover_field().is_none());
            assert!((viewer.scale(viewer.viewport) - 2.1).abs() < 0.01);
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn only_the_last_view_asks_once_about_unstored_cleanup_choices(cx: &mut gpui::TestAppContext) {
        use crate::workspace::close::{Confirmations, Decision, Scope};
        let (dir, view, cx) = crate::viewport::tab::tests::uneditable_tab("scan-close", cx);
        let answers = std::rc::Rc::new(std::cell::RefCell::new(Confirmations::default()));
        let _subscription = cx.update(|_, cx| {
            let answers = answers.clone();
            cx.subscribe(&view, move |_, event: &crate::viewport::TabEvent, _| {
                if let crate::viewport::TabEvent::Discarded { changes, .. } = event {
                    answers.borrow_mut().record(changes);
                }
            })
        });
        let close = |survives, cx: &mut gpui::VisualTestContext| {
            view.update_in(cx, |viewer, window, cx| {
                viewer.may_close(Scope::Tab, survives, &answers.borrow(), window, cx)
            })
        };
        let shared = cx.read(|cx| view.read(cx).shared().unwrap().clone());
        cx.update(|_, cx| {
            shared.update(cx, |doc, _| {
                doc.scan
                    .edit(|o| o.edit_page(1, |page| page.excluded = true));
                doc.scan.not_stored = Some(crate::scan::preferences::NotStored::Failed);
            })
        });
        assert_eq!(close(true, cx), Decision::Ready);
        assert_eq!(close(false, cx), Decision::Prompted);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("dialog-button-2").is_none());
        cx.simulate_keystrokes("enter");
        assert!(answers.borrow().is_empty());
        assert_eq!(close(false, cx), Decision::Prompted);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let button = cx.debug_bounds("dialog-button-1").unwrap();
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(!answers.borrow().is_empty());
        assert_eq!(close(false, cx), Decision::Ready);
        cx.update(|_, cx| {
            shared.update(cx, |doc, _| {
                doc.scan
                    .edit(|o| o.edit_page(2, |page| page.excluded = true));
            })
        });
        assert_eq!(close(false, cx), Decision::Prompted);
        cx.simulate_keystrokes("escape");
        cx.update(|_, cx| shared.update(cx, |doc, _| doc.scan.not_stored = None));
        assert_eq!(close(false, cx), Decision::Ready);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn confirm_close_places_discard_first_visually_but_cancel_has_initial_focus(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("confirm-close-actions", cx);
        let answer = std::rc::Rc::new(std::cell::Cell::new(None));
        let _subscription = cx.update(|_, cx| {
            let answer = answer.clone();
            cx.subscribe(
                &view,
                move |_, event: &crate::viewport::TabEvent, _| match event {
                    crate::viewport::TabEvent::Cancelled(scope) => {
                        answer.set(Some((*scope, false)))
                    }
                    crate::viewport::TabEvent::Discarded { scope, .. } => {
                        answer.set(Some((*scope, true)))
                    }
                    _ => {}
                },
            )
        });
        for scope in [
            crate::workspace::close::Scope::Tab,
            crate::workspace::close::Scope::Window,
        ] {
            let open = |cx: &mut gpui::VisualTestContext| {
                cx.update(|window, cx| {
                    view.update(cx, |viewer, cx| {
                        viewer.show_panel(
                            Panel::ConfirmClose {
                                save: crate::viewport::controls::CloseSave::Current,
                                target: viewer.next_document,
                                scope,
                                changes: Default::default(),
                            },
                            window,
                            cx,
                        );
                    });
                    window.draw(cx).clear(cx);
                });
            };
            open(cx);
            let cancel = cx.debug_bounds("dialog-button-0").unwrap();
            let save = cx.debug_bounds("dialog-button-1").unwrap();
            let discard = cx.debug_bounds("dialog-button-2").unwrap();
            assert!(discard.right() < cancel.left() && cancel.right() < save.left());
            assert!(cx.debug_bounds("dialog-body").is_some());
            cx.simulate_keystrokes("enter");
            assert!(cx.read(|cx| view.read(cx).controls.dialog.is_none()));

            assert_eq!(answer.get(), Some((scope, false)));

            open(cx);
            cx.simulate_keystrokes("shift-tab enter");
            assert_eq!(answer.get(), Some((scope, true)));
            assert!(cx.read(|cx| view.read(cx).controls.dialog.is_none()));
        }
    }

    #[gpui::test]
    fn confirm_close_names_the_document_across_tab_window_and_quit_scopes(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::workspace::close::Scope;
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("confirm-close-name", cx);
        let expected_name = cx.read(|cx| view.read(cx).title(cx));
        assert!(!expected_name.is_empty());

        cx.read(|cx| {
            let viewer = view.read(cx);
            let (tab_title, tab_desc) = viewer.confirm_close_copy(Scope::Tab, cx);
            assert_eq!(
                tab_title,
                cx.global::<Settings>()
                    .active
                    .strings
                    .text("tabs.confirmCloseDirtyTitle"),
                "single-tab close must ask about closing the tab, not the window"
            );
            assert!(
                tab_desc.contains(&expected_name),
                "tab close prompt must name {expected_name:?}: {tab_desc:?}"
            );

            for scope in [Scope::Window, Scope::Quit, Scope::UpdateRestart] {
                let (win_title, win_desc) = viewer.confirm_close_copy(scope, cx);
                assert_eq!(
                    win_title,
                    cx.global::<Settings>()
                        .active
                        .strings
                        .text("tabs.confirmCloseWindowDirtyTitle"),
                );
                assert!(
                    win_desc.contains(&expected_name),
                    "scope {scope:?} close prompt must name {expected_name:?} so multi-file quit prompts are distinguishable: {win_desc:?}"
                );
            }
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_second_windows_old_download_button_cannot_accept_a_new_offer(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::application::update::{Command, StateSummary, UpdateToastKind, test_support};

        struct Surface;
        impl gpui::Render for Surface {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }
        let offer = |v: &str, cx: &mut App| {
            test_support::set_state(StateSummary::Available { version: v.into() }, cx);
            test_support::emit_toast(UpdateToastKind::OfferAvailable { version: v.into() }, cx);
        };
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(StateSummary::Idle, cx);
            offer("0.2.1", cx);
        });
        let (_first, first) = cx.add_window_view(|_, _| Surface);
        let first = first.update(|window, _| window.window_handle());
        let (_second, second) = cx.add_window_view(|_, _| Surface);
        let old = second.update(|_, cx| Viewer::update_toast(false, cx).unwrap());
        second.update(|_, cx| first.update(cx, |_, _, cx| offer("0.2.2", cx)).unwrap());
        second.update(|window, cx| {
            (old.actions[0].on_click)(window, cx);
            assert!(test_support::performed(cx).is_empty());
            let current = Viewer::update_toast(false, cx).unwrap();
            (current.actions[0].on_click)(window, cx);
            assert_eq!(test_support::performed(cx), [Command::Download]);
        });
    }

    #[gpui::test]
    fn a_failed_update_image_opener_still_reports_the_error_when_idle(
        cx: &mut gpui::TestAppContext,
    ) {
        use update::{Origin, StateSummary, test_support};
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(
                StateSummary::Rechecking {
                    version: "0.2.1".into(),
                },
                cx,
            );
            test_support::set_way(evb_desktop::updates::Way::Administrator, cx);
            test_support::simulate_event(
                evb_desktop::updates::Event::InstallBlocked(
                    evb_updater::Problem::NotOpened,
                    "cannot launch opener".into(),
                ),
                StateSummary::Idle,
                Origin::Manual,
                false,
                true,
                false,
                cx,
            );
            let error =
                Viewer::update_toast(false, cx).expect("the reader needs the failure reason");
            assert_eq!(error.tone, ToastTone::Error);
            assert_eq!(error.lifetime, ToastLifetime::Persistent);
            assert!(
                error
                    .description
                    .as_deref()
                    .is_some_and(|text| !text.is_empty())
            );
            assert!(error.actions.is_empty());
        });
    }

    #[gpui::test]
    fn a_failed_update_preference_retry_is_bound_to_the_original_ready_version(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::application::update::{Command, StateSummary, test_support};
        let (dir, _view, cx) = crate::viewport::tab::tests::editable_tab("update-retry", cx);
        let profile = tempfile::tempdir().unwrap();
        let file = profile.path().join("settings.json");
        cx.update(|_, cx| {
            cx.set_global(Settings::load(Some(profile.path())));
            test_support::install_mock(
                StateSummary::Ready {
                    version: "0.2.1".into(),
                },
                cx,
            );
            test_support::native_build(true, cx);
            std::fs::write(&file, b"external edit").unwrap();
            update::perform(Command::Install, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let retry = Viewer::update_toast(false, cx).unwrap();
            std::fs::remove_file(&file).unwrap();
            test_support::set_state(
                StateSummary::Ready {
                    version: "0.2.2".into(),
                },
                cx,
            );
            (retry.actions[0].on_click)(window, cx);
            assert!(Viewer::update_toast(false, cx).unwrap().actions.is_empty());
        });
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(test_support::performed(cx).is_empty());
            assert_eq!(cx.global::<Settings>().native_nightly(), None);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn update_toasts_match_stable_actions_tones_and_never_overlap_modal(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::application::update::{
            Command as UpdateCommand, Origin as UpdateOrigin, StateSummary, UpToDateStatus,
            UpdateToastKind, test_support,
        };

        crate::viewport::tab::tests::with_reader(cx, |viewer, window, cx| {
            test_support::install_mock(StateSummary::Idle, cx);

            // 1. UpToDate (Current): Success tone, Default lifetime, ZERO actions (never "show-updates").
            test_support::emit_toast(
                UpdateToastKind::UpToDate(UpToDateStatus::Current {
                    version: evb_updater::APP_VERSION.to_owned(),
                }),
                cx,
            );
            let up_to_date = Viewer::update_toast(false, cx).expect("up-to-date toast");
            assert_eq!(up_to_date.tone, ToastTone::Success);
            assert_eq!(up_to_date.lifetime, ToastLifetime::Default);
            assert!(
                up_to_date.actions.is_empty(),
                "up-to-date toast must carry no action buttons"
            );
            assert!(
                Viewer::update_toast(true, cx).is_none(),
                "toast must never sit above an open Updates modal"
            );

            // A second Current receipt while the first is visible preserves the
            // card key but refreshes lifetime through a new revision.
            test_support::emit_toast(
                UpdateToastKind::UpToDate(UpToDateStatus::Current {
                    version: evb_updater::APP_VERSION.to_owned(),
                }),
                cx,
            );
            let repeated = Viewer::update_toast(false, cx).unwrap();
            assert_eq!(repeated.id, up_to_date.id);
            assert!(repeated.revision.is_some());
            assert_ne!(repeated.revision, up_to_date.revision);
            (up_to_date.on_dismiss.unwrap())(window, cx);
            assert_eq!(
                Viewer::update_toast(false, cx).unwrap().revision,
                repeated.revision
            );

            // 1b. UpToDate (OlderPublished after withdrawal): Info tone, names latest published, not running.
            test_support::emit_toast(
                UpdateToastKind::UpToDate(UpToDateStatus::OlderPublished {
                    latest: "0.1.631-nightly.20261220.1".to_owned(),
                }),
                cx,
            );
            let fallback_toast =
                Viewer::update_toast(false, cx).expect("fallback up-to-date toast");
            assert_eq!(fallback_toast.tone, ToastTone::Info);
            assert!(
                fallback_toast
                    .description
                    .as_deref()
                    .is_some_and(|d| d.contains("0.1.631-nightly.20261220.1")
                        && !d.contains(evb_updater::APP_VERSION)),
                "fallback toast must name the lower published release, not the withdrawn running build"
            );

            // 2. OfferAvailable: Persistent Info toast with primary Download action only.
            test_support::set_state(
                StateSummary::Available {
                    version: "0.1.638".into(),
                },
                cx,
            );
            test_support::emit_toast(
                UpdateToastKind::OfferAvailable {
                    version: "0.1.638".into(),
                },
                cx,
            );
            let offer = Viewer::update_toast(false, cx).expect("offer toast");
            assert_eq!(offer.tone, ToastTone::Info);
            assert_eq!(offer.lifetime, ToastLifetime::Persistent);
            assert_eq!(offer.actions.len(), 1);
            assert_eq!(offer.actions[0].id.as_ref(), "download-update");
            assert!(offer.actions[0].is_primary());
            assert!(Viewer::update_toast(true, cx).is_none());

            // Opening Panel::Updates retires the offer toast so closing it does not revive it.
            assert!(viewer.open_updates_dialog(window, cx));
            assert!(viewer.updates_dialog_open());
            assert_eq!(update::toast(cx), None);
            viewer.close_updates_dialog(window, cx);
            assert!(!viewer.updates_dialog_open());
            assert!(Viewer::update_toast(false, cx).is_none());

            // Clicking Download action triggers Command::Download.
            test_support::emit_toast(
                UpdateToastKind::OfferAvailable {
                    version: "0.1.638".into(),
                },
                cx,
            );
            let offer = Viewer::update_toast(false, cx).expect("offer toast");
            (offer.actions[0].on_click)(window, cx);
            assert_eq!(test_support::performed(cx), vec![UpdateCommand::Download]);

            // 3. ReadyToInstall: Info toast with primary Install action only.
            test_support::set_state(
                StateSummary::Ready {
                    version: "0.1.638".into(),
                },
                cx,
            );
            test_support::emit_toast(
                UpdateToastKind::ReadyToInstall {
                    version: "0.1.638".into(),
                },
                cx,
            );
            let ready = Viewer::update_toast(false, cx).expect("ready toast");
            assert_eq!(ready.tone, ToastTone::Info);
            assert_eq!(ready.lifetime, ToastLifetime::Default);
            assert_eq!(ready.actions.len(), 1);
            assert_eq!(ready.actions[0].id.as_ref(), "install-update");
            assert!(ready.actions[0].is_primary());
            (ready.actions[0].on_click)(window, cx);
            assert_eq!(
                test_support::performed(cx),
                vec![UpdateCommand::Download, UpdateCommand::Install]
            );

            // 4. Applied: Success toast, ZERO actions.
            test_support::emit_toast(
                UpdateToastKind::Applied {
                    version: evb_updater::APP_VERSION.to_owned(),
                },
                cx,
            );
            let applied = Viewer::update_toast(false, cx).expect("applied toast");
            assert_eq!(applied.tone, ToastTone::Success);
            assert!(applied.actions.is_empty());

            // 5. RestartHeld: Persistent Warning toast, ZERO actions; dismiss cancels hold.
            test_support::set_state(
                StateSummary::Held {
                    version: "0.1.638".into(),
                    key: "updates.draftOff",
                },
                cx,
            );
            test_support::emit_toast(
                UpdateToastKind::RestartHeld {
                    version: "0.1.638".into(),
                    key: "updates.draftOff",
                },
                cx,
            );
            let held_toast = Viewer::update_toast(false, cx).expect("held toast");
            assert_eq!(held_toast.tone, ToastTone::Warning);
            assert_eq!(
                held_toast.description.as_deref(),
                Some(
                    cx.global::<Settings>()
                        .active
                        .strings
                        .text("updates.draftOff")
                )
            );
            assert_eq!(held_toast.lifetime, ToastLifetime::Persistent);
            assert!(held_toast.actions.is_empty());
            (held_toast.on_dismiss.expect("on_dismiss"))(window, cx);
            assert!(!update::held(cx));
            assert_eq!(
                test_support::summary(cx),
                StateSummary::Ready {
                    version: "0.1.638".into(),
                }
            );

            // 6. Errors: Failure lifetime, real reason in details + copy, Try again runs the failed step.
            test_support::emit_toast(
                UpdateToastKind::Error {
                    key: "updates.checkFailed",
                    version: Some("0.1.639".into()),
                    reason: "release metadata refused: bad checksum".into(),
                    step: crate::application::update::UpdateStep::Check,
                    occurred_at: "2026-12-23 11:05:00".into(),
                    retry: Some(crate::application::update::Command::Check),
                },
                cx,
            );
            let check_err = Viewer::update_toast(false, cx).expect("check error toast");
            assert_eq!(check_err.tone, ToastTone::Error);
            assert_eq!(check_err.lifetime, ToastLifetime::Failure);
            let check_details = check_err.details.as_deref().expect("check error details");
            assert!(check_details.contains("release metadata refused: bad checksum"));
            assert!(check_details.contains("Step: check"));
            assert!(check_details.contains("0.1.639"));
            assert!(check_details.contains("2026-12-23 11:05:00"));
            assert_ne!(
                check_err.details.as_deref(),
                check_err.description.as_deref(),
                "details must not repeat description"
            );
            let check_copy = check_err.copy_text.as_deref().expect("check error copy");
            assert!(check_copy.contains("release metadata refused: bad checksum"));
            assert_eq!(check_err.actions.len(), 1);

            // An update that was not installed says so until the reader closes it.
            test_support::emit_toast(
                UpdateToastKind::Error {
                    key: "updates.installStillRunning",
                    version: Some("0.1.639".into()),
                    reason: "worker.dll is still in use".into(),
                    step: crate::application::update::UpdateStep::Install,
                    occurred_at: "2026-12-23 11:05:00".into(),
                    retry: Some(crate::application::update::Command::Check),
                },
                cx,
            );
            let blocked = Viewer::update_toast(false, cx).expect("blocked update toast");
            assert_eq!(blocked.lifetime, ToastLifetime::Persistent);
            assert_eq!(blocked.actions.len(), 1);

            test_support::set_state(
                StateSummary::Available {
                    version: "0.1.638".into(),
                },
                cx,
            );
            test_support::simulate_event(
                evb_desktop::updates::Event::Refused(evb_updater::Refusal::Unavailable(
                    "drop".into(),
                )),
                StateSummary::Available {
                    version: "0.1.638".into(),
                },
                UpdateOrigin::Manual,
                true,
                false,
                false,
                cx,
            );
            let dl_err = Viewer::update_toast(false, cx).expect("download error toast");
            assert_eq!(dl_err.tone, ToastTone::Error);
            let dl_details = dl_err.details.as_deref().expect("download error details");
            assert!(dl_details.contains("update service unavailable: drop"));
            assert!(dl_details.contains("Step: download"));
            assert!(dl_details.contains("0.1.638"));
            let dl_copy = dl_err.copy_text.as_deref().expect("download error copy");
            assert!(dl_copy.contains("update service unavailable: drop"));
            assert_eq!(dl_err.actions.len(), 1);
            assert_eq!(dl_err.actions[0].id.as_ref(), "retry-update");
            assert!(!dl_err.actions[0].is_primary());
            // Updates dialog and Settings show the same refusal reason.
            let dialog_pres = crate::application::update::dialog_presentation(cx);
            assert_eq!(
                dialog_pres.detail.as_deref(),
                Some("update service unavailable: drop")
            );
            let settings_status = crate::application::update::panel_status(cx).unwrap();
            assert_eq!(
                settings_status.detail.as_deref(),
                Some("update service unavailable: drop")
            );

            // 7. Settings Updates section renders cleanly across states with inline controls.
            viewer.open_settings_page(window, cx);
            assert!(viewer.overlay(window, cx).is_some());
            test_support::set_state(StateSummary::Checking, cx);
            assert!(viewer.overlay(window, cx).is_some());
            test_support::set_state(
                StateSummary::Downloading {
                    version: "0.1.638".into(),
                    percent: 55,
                },
                cx,
            );
            assert!(viewer.overlay(window, cx).is_some());
            test_support::set_state(
                StateSummary::Ready {
                    version: "0.1.638".into(),
                },
                cx,
            );
            assert!(viewer.overlay(window, cx).is_some());
        });
    }

    #[gpui::test]
    fn failed_open_toast_with_retained_unsaved_output_has_only_one_primary_button(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("one-primary", cx);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let (doc, mut edits) = viewer.edit_snapshot().unwrap();
                edits
                    .highlight(
                        0,
                        doc.pages[0],
                        &[[20., 180., 100., 180., 20., 166., 100., 166.]],
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.options.file = Some(dir.join("editable.pdf"));
                viewer.document = None;
                viewer.status = Status::Failed("failed to open".into());
                let toasts = viewer.notice_toasts("tab-1", &cx.entity(), cx);
                let toast = toasts
                    .iter()
                    .find(|t| t.id.as_ref() == "viewer-open-tab-1")
                    .expect("failed open toast present");
                let ids: Vec<&str> = toast.actions.iter().map(|a| a.id.as_ref()).collect();
                assert_eq!(ids, vec!["save-output", "retry-open"]);
                let primaries: Vec<&str> = toast
                    .actions
                    .iter()
                    .filter(|a| a.is_primary())
                    .map(|a| a.id.as_ref())
                    .collect();
                assert_eq!(
                    primaries,
                    vec!["save-output"],
                    "retained unsaved output toast must have only Save As as primary button"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn continuous_scroll_toolbar_button_toggles_preserves_place_and_never_overlaps(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::layout::{PageBox, ViewMode};
        use crate::shell::{
            catalog::{Command, language},
            commands::Action,
            menu_icons,
            settings::{PreferenceEdit, Settings},
        };
        use gpui::{Bounds, Pixels, point, px, size};

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("continuous-toolbar", cx);
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_accessibility_activation();

        // Give the test document 6 pages so Single, Facing, FacingFirstSingle and Fit Height
        // scrolling/anchoring are genuinely exercised.
        cx.simulate_window_resize(handle, size(px(1440.0), px(820.0)));
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                let page = PageBox {
                    view_box: [0.0, 0.0, 612.0, 792.0],
                    rotation: 0,
                    user_unit: 1.0,
                };
                if let Some(doc) = &mut viewer.document {
                    doc.pages = vec![page; 6];
                }
                viewer.viewport = (900.0, 650.0);
                viewer.scale_factor = 1.0;
                viewer.continuous = true;
                viewer.jump(3);
                cx.notify();
            });
            window.refresh();
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });

        // 1. Icon parity with menu entry + accessible name + pressed (`toggled`) state.
        let action = Action::Reader(Command::ContinuousScroll);
        assert_eq!(action.descriptor().2, menu_icons::icon(action));
        assert_eq!(action.descriptor().1, "zoom.continuousScroll");
        assert_eq!(menu_icons::icon(action), "ph:scroll");

        cx.update(|window, cx| {
            let tree = window
                .debug_a11y_tree_json()
                .expect("a11y tree available after draw");
            let parsed: serde_json::Value = serde_json::from_str(&tree).unwrap();
            let find_btn = |val: &serde_json::Value, name: &str| -> Option<serde_json::Value> {
                val.get("nodes")?
                    .as_object()?
                    .values()
                    .find(|node| {
                        let Some(aria) = node.get("aria") else {
                            return false;
                        };
                        let role_ok = aria
                            .get("role")
                            .and_then(|v| v.as_str())
                            .is_some_and(|r| r.eq_ignore_ascii_case("button"));
                        aria.get("label").and_then(|v| v.as_str()) == Some(name) && role_ok
                    })
                    .cloned()
            };
            let btn = find_btn(&parsed, "Continuous Scroll").unwrap_or_else(|| {
                panic!("Continuous Scroll toggle button must be in toolbar at 1440 px; tree={tree}")
            });
            let toggled_str = |node: &serde_json::Value| {
                node.get("aria")
                    .and_then(|a| a.get("toggled"))
                    .and_then(|v| v.as_str())
                    .map(str::to_ascii_lowercase)
            };
            assert_eq!(
                toggled_str(&btn).as_deref(),
                Some("true"),
                "Continuous Scroll button must expose pressed=true when active: {btn}"
            );

            // Toggle off through command dispatch -> pressed flips to false, disabled matches menu.
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|d| d.id);
                viewer.dispatch(action, Origin::Toolbar, target, window, cx);
                assert!(!viewer.continuous);
                let focus = viewer.focus_state(window, cx);
                assert_eq!(
                    action.state(focus).enabled,
                    !viewer.editor.composing(),
                    "toolbar button enablement must match menu entry condition"
                );
            });
            window.refresh();
            window.draw(cx).clear(cx);
            let tree_off = window.debug_a11y_tree_json().unwrap();
            let parsed_off: serde_json::Value = serde_json::from_str(&tree_off).unwrap();
            let btn_off = find_btn(&parsed_off, "Continuous Scroll").unwrap();
            assert_eq!(
                toggled_str(&btn_off).as_deref(),
                Some("false"),
                "Continuous Scroll button must expose pressed=false when inactive: {btn_off}"
            );
            // Toggle back on.
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|d| d.id);
                viewer.dispatch(action, Origin::Toolbar, target, window, cx);
                assert!(viewer.continuous);
            });
        });

        // 2. Toggling preserves current page and place across Single, Facing, FacingFirstSingle,
        // and Fit Height.
        for &(mode, zoom) in &[
            (ViewMode::Single, super::super::Zoom::Manual(1.25)),
            (ViewMode::Facing, super::super::Zoom::Manual(1.0)),
            (ViewMode::FacingFirstSingle, super::super::Zoom::Manual(1.0)),
            (ViewMode::Single, super::super::Zoom::FitHeight),
            (ViewMode::Facing, super::super::Zoom::FitHeight),
        ] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.continuous = true;
                    viewer.set_view_mode(mode);
                    viewer.zoom_to(zoom, viewer.centre());
                    viewer.jump(3);
                    // Scroll partway down page 3 when manual zoom makes the page taller than viewport.
                    if let Some(geom) = viewer.geometry.clone() {
                        let page_rect = geom.page_rects[2];
                        let extra = (page_rect.height - geom.viewport_height * 0.5).max(0.0);
                        let max_top = (geom.content_height - geom.viewport_height).max(0.0);
                        viewer.scroll.top = (page_rect.top + extra * 0.3).min(max_top);
                    }
                    let anchor_before = viewer.geometry.as_ref().map(|g| {
                        g.anchor_from_scroll(viewer.scroll, (0.5, 0.5))
                    });
                    let page_before = viewer.page;
                    let target = viewer.document.as_ref().map(|d| d.id);

                    // Continuous -> Paged
                    viewer.dispatch(action, Origin::Toolbar, target, window, cx);
                    assert!(!viewer.continuous, "mode={mode:?} zoom={zoom:?}");
                    assert_eq!(
                        viewer.page, page_before,
                        "page must hold continuous->paged ({mode:?}, {zoom:?})"
                    );
                    if let (Some(a0), Some(g1)) = (anchor_before, viewer.geometry.as_ref()) {
                        let a1 = g1.anchor_from_scroll(viewer.scroll, (0.5, 0.5));
                        if g1.content_height > g1.viewport_height + 1.0 {
                            assert!(
                                (a1.page_y_fraction - a0.page_y_fraction).abs() < 0.08,
                                "place must hold continuous->paged ({mode:?}, {zoom:?}): {a0:?} -> {a1:?}"
                            );
                        }
                    }

                    // Paged -> Continuous
                    viewer.dispatch(action, Origin::Toolbar, target, window, cx);
                    assert!(viewer.continuous, "mode={mode:?} zoom={zoom:?}");
                    assert_eq!(
                        viewer.page, page_before,
                        "page must hold paged->continuous ({mode:?}, {zoom:?})"
                    );
                    if let (Some(a0), Some(g2)) = (anchor_before, viewer.geometry.as_ref())
                        && !matches!(zoom, super::super::Zoom::FitHeight)
                    {
                        let a2 = g2.anchor_from_scroll(viewer.scroll, (0.5, 0.5));
                        assert!(
                            (a2.page_y_fraction - a0.page_y_fraction).abs() < 0.08,
                            "place must hold paged->continuous ({mode:?}, {zoom:?}): {a0:?} -> {a2:?}"
                        );
                    }
                });
            });
        }

        // 3. Painted layout matrix: check non-overlap, fold order (Continuous Scroll folds before
        // Fit Width / Fit Height), and centre alignment across 1000/1180/1250/1440/1920 + split
        // pane (720/960), 100% and 125% interface size, and English, German, Russian.
        let locales = ["en", "de", "ru"];
        let scales = [(2usize, 1.0f32), (4usize, 1.25f32)];
        let widths = [
            480.0f32, 560.0, 720.0, 900.0, 960.0, 1000.0, 1180.0, 1200.0, 1250.0, 1440.0, 1600.0,
            1920.0,
        ];

        for loc in locales {
            for &(scale_ix, scale_factor) in &scales {
                cx.update(|_, cx| {
                    Settings::set_preference(PreferenceEdit::Locale(language(loc)), cx);
                    Settings::set_preference(PreferenceEdit::UiScale(scale_ix), cx);
                });
                for &w in &widths {
                    cx.simulate_window_resize(handle, size(px(w), px(820.0)));
                    cx.update(|window, cx| {
                        view.update(cx, |viewer, _| viewer.buttons.clear());
                        window.refresh();
                        window.draw(cx).clear(cx);
                        let mut btns: Vec<(&'static str, Bounds<Pixels>)> =
                            view.read(cx).buttons.clone();
                        btns.sort_by(|a, b| {
                            f32::from(a.1.origin.x)
                                .partial_cmp(&f32::from(b.1.origin.x))
                                .unwrap()
                        });
                        assert!(
                            !btns.is_empty(),
                            "toolbar buttons must paint for locale={loc} scale={scale_factor} w={w}"
                        );
                        for pair in btns.windows(2) {
                            let (id_a, a) = pair[0];
                            let (id_b, b) = pair[1];
                            let right_a = f32::from(a.right());
                            let left_b = f32::from(b.left());
                            assert!(
                                right_a <= left_b + 0.5,
                                "toolbar overlap at locale={loc} scale={scale_factor} w={w}: \
                                 {id_a} right={right_a:.1} > {id_b} left={left_b:.1}"
                            );
                        }
                        let rightmost = btns
                            .iter()
                            .map(|(_, b)| f32::from(b.right()))
                            .fold(0.0f32, f32::max);
                        assert!(
                            rightmost <= w + 1.0,
                            "toolbar overflows viewport at locale={loc} scale={scale_factor} w={w}: rightmost={rightmost:.1}"
                        );

                        let eff = reader_toolbar_inner_width(w, scale_factor) / scale_factor;
                        let pos = |id: &str| btns.iter().find(|(k, _)| *k == id).map(|(_, b)| *b);
                        let page_nav = pos("page-navigation").expect("page-navigation present");
                        let zoom_btn = pos("actual-size").expect("actual-size present");
                        assert!(
                            f32::from(page_nav.size.width) < 120.0 * scale_factor,
                            "4-page doc must not reserve oversized arbitrary page width ({loc}, {scale_factor}, {w}): {:?}",
                            page_nav.size.width
                        );
                        assert!(
                            f32::from(zoom_btn.size.width) < 96.0 * scale_factor,
                            "zoom button must fit 6400% tightly ({loc}, {scale_factor}, {w}): {:?}",
                            zoom_btn.size.width
                        );
                        if let Some(zoom_out) = pos("zoom-out") {
                            let page_right = pos("last-page")
                                .or_else(|| pos("next-page"))
                                .unwrap_or(page_nav)
                                .right();
                            assert!(
                                page_right < zoom_out.left(),
                                "page and zoom groups must stay visually separated ({loc}, {scale_factor}, {w})"
                            );
                        }
                        if eff >= 36.0 * crate::ui::tokens::TOOLBAR_CONTROL_SIZE {
                            let fit_h = pos("fit-page").expect("fit-page present");
                            let mode = pos("mode").expect("continuous-scroll present");
                            assert!(
                                f32::from(mode.left()) >= f32::from(fit_h.right()),
                                "continuous-scroll must sit right after fit-height ({loc}, {scale_factor}, {w})"
                            );
                        } else if eff >= 34.0 * crate::ui::tokens::TOOLBAR_CONTROL_SIZE {
                            assert!(
                                pos("fit-page").is_some() && pos("mode").is_none(),
                                "continuous-scroll must fold before fit-width/fit-height ({loc}, {scale_factor}, {w})"
                            );
                        } else {
                            assert!(
                                pos("mode").is_none(),
                                "continuous-scroll must be folded at narrow eff={eff:.1} ({loc}, {scale_factor}, {w})"
                            );
                        }

                        // At wide widths (1440 / 1920 at 100%), verify the centre group stays near
                        // the horizontal centre of the toolbar.
                        if (scale_factor - 1.0).abs() < 0.01 && (w == 1440.0 || w == 1920.0) {
                            let page_nav = pos("page-navigation").unwrap();
                            let mode = pos("mode").unwrap();
                            let center_mid =
                                (f32::from(page_nav.left()) + f32::from(mode.right())) * 0.5;
                            let bar_mid = w * 0.5;
                            assert!(
                                (center_mid - bar_mid).abs() < 220.0,
                                "centre group drifted far from centre at locale={loc} w={w}: \
                                 center_mid={center_mid:.1}, bar_mid={bar_mid:.1}"
                            );
                        }
                    });
                }
            }
        }

        // Restore English / 100% scale and confirm point(0,0) unused warning avoided.
        let _ = point(px(0.0), px(0.0));
        cx.update(|_, cx| {
            Settings::set_preference(PreferenceEdit::Locale(language("en")), cx);
            Settings::set_preference(PreferenceEdit::UiScale(2), cx);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn mark_selection_distinguishes_two_page_vs_empty_and_hides_redundant_toast_details(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::selection::{
            Inventory,
            layer::{PageData, Placement},
        };

        let make_text = |items: serde_json::Value| {
            Inventory::from_data(serde_json::json!({
                "kind": "text",
                "content": {
                    "items": items,
                    "styles": { "f1": { "ascent": 0.8, "descent": -0.2 } }
                }
            }))
            .unwrap()
        };
        let placement_for = |number: usize, view: [f64; 4]| Placement {
            number,
            bounds: gpui::Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(200.), px(300.))),
            matrix: [1., 0., 0., -1., 0., 300.],
            view,
        };

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("markup-errors", cx);
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                // 1. A selection over a page break marks each page, as one Undo step.
                {
                    let doc = viewer.document.as_mut().unwrap();
                    let p0 = doc.pages[0];
                    doc.pages.push(p0);
                    doc.text.place(
                        [
                            placement_for(1, p0.view_box),
                            placement_for(2, p0.view_box),
                        ]
                        .into_iter(),
                    );
                    assert!(doc.text.request(1, 1).is_some());
                    assert_eq!(
                        doc.text.receive(
                            1,
                            Some(PageData::Text(make_text(serde_json::json!([{
                                "str": "Page one",
                                "dir": "ltr",
                                "transform": [12., 0., 0., 12., 20., 150.],
                                "width": 60.,
                                "height": 12.,
                                "fontName": "f1",
                                "hasEOL": false
                            }])))),
                        ),
                        Some(1)
                    );
                    assert!(doc.text.request(2, 1).is_some());
                    assert_eq!(
                        doc.text.receive(
                            2,
                            Some(PageData::Text(make_text(serde_json::json!([{
                                "str": "Page two",
                                "dir": "ltr",
                                "transform": [12., 0., 0., 12., 20., 150.],
                                "width": 60.,
                                "height": 12.,
                                "fontName": "f1",
                                "hasEOL": false
                            }])))),
                        ),
                        Some(2)
                    );
                    assert!(doc.text.select_all());
                    assert_eq!(doc.text.selected().len(), 2);
                }
                assert!(viewer.mark_selection(Action::Underline, cx).is_some());
                let underlined = |viewer: &Viewer| -> Vec<u32> {
                    let edits = viewer.document.as_ref().unwrap().edits.as_ref().unwrap();
                    let mut pages: Vec<_> = edits.live().map(|entry| entry.page_index).collect();
                    pages.sort_unstable();
                    pages
                };
                assert_eq!(underlined(viewer), [0, 1], "one mark on each page");
                viewer.history(false, cx);
                assert!(underlined(viewer).is_empty(), "one Undo takes both");
                viewer.history(true, cx);
                assert_eq!(underlined(viewer), [0, 1]);
                viewer.history(false, cx);

                // 2. Single-page selection whose only glyph sits fully outside the crop box ->
                //    errors.annotation.create message and no
                //    redundant Technical details / Copy details.
                {
                    let doc = viewer.document.as_mut().unwrap();
                    let p0 = doc.pages[0];
                    doc.text = crate::viewport::Layer::default();
                    doc.text
                        .place(std::iter::once(placement_for(1, p0.view_box)));
                    assert!(doc.text.request(1, 1).is_some());
                    assert_eq!(
                        doc.text.receive(
                            1,
                            Some(PageData::Text(make_text(serde_json::json!([{
                                "str": "Outside",
                                "dir": "ltr",
                                "transform": [12., 0., 0., 12., 900., 900.],
                                "width": 60.,
                                "height": 12.,
                                "fontName": "f1",
                                "hasEOL": false
                            }])))),
                        ),
                        Some(1)
                    );
                    assert!(doc.text.select_all());
                    assert_eq!(doc.text.selected().len(), 1);
                }
                assert!(viewer.mark_selection(Action::Underline, cx).is_none());
                let toasts = viewer.notice_toasts("tab-1", &cx.entity(), cx);
                let empty_toast = toasts
                    .iter()
                    .find(|t| t.id.as_ref() == "viewer-editor-tab-1")
                    .expect("unusable selection error toast");
                assert_eq!(
                    empty_toast.title.as_ref(),
                    text(cx, "errors.annotation.create")
                );
                assert!(empty_toast.details.is_none());
                assert!(empty_toast.copy_text.is_none());

                // 3. Single-page tilted (2°) + mirrored RTL OCR selection -> succeeds for Underline
                //    with no error toast.
                {
                    let doc = viewer.document.as_mut().unwrap();
                    let p0 = doc.pages[0];
                    doc.text = crate::viewport::Layer::default();
                    doc.text
                        .place(std::iter::once(placement_for(1, p0.view_box)));
                    assert!(doc.text.request(1, 1).is_some());
                    let rad = 2.0_f64.to_radians();
                    let (cos, sin) = (rad.cos(), rad.sin());
                    assert_eq!(
                        doc.text.receive(
                            1,
                            Some(PageData::Text(make_text(serde_json::json!([
                                {
                                    "str": "Tilted OCR",
                                    "dir": "ltr",
                                    "transform": [12. * cos, 12. * sin, -12. * sin, 12. * cos, 20., 140.],
                                    "width": 70.,
                                    "height": 12.,
                                    "fontName": "f1",
                                    "hasEOL": false
                                },
                                {
                                    "str": "ܫܠܳܡܳܐ",
                                    "dir": "rtl",
                                    "transform": [-12., 0., 0., 12., 160., 120.],
                                    "width": 50.,
                                    "height": 12.,
                                    "fontName": "f1",
                                    "hasEOL": false
                                }
                            ])))),
                        ),
                        Some(1)
                    );
                    assert!(doc.text.select_all());
                }
                assert!(
                    viewer.mark_selection(Action::Underline, cx).is_some(),
                    "tilted + RTL OCR selection on one page must create Underline"
                );
                assert!(
                    viewer
                        .notice_toasts("tab-1", &cx.entity(), cx)
                        .iter()
                        .all(|t| t.id.as_ref() != "viewer-editor-tab-1"),
                    "successful markup must clear error toast"
                );
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn updates_dialog_uses_progress_bar_footer_buttons_and_preserves_geometry(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::application::update::{Command as UpdateCommand, StateSummary, test_support};
        use gpui::Modifiers;

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("updates-modal", cx);
        cx.update(|window, cx| {
            test_support::install_mock(StateSummary::Checking, cx);
            view.update(cx, |viewer, cx| {
                assert!(viewer.open_updates_dialog(window, cx));
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // 1. Checking: ProgressBar present, reader-dialog bounds tracked, Cancel + Close buttons.
        let checking_body = cx
            .debug_bounds("update-dialog-body")
            .expect("body rendered");
        let checking_bar = cx
            .debug_bounds("update-dialog-progress")
            .expect("indeterminate progress bar rendered");
        assert_eq!(checking_bar.size.height, px(tokens::RANGE_TRACK_HEIGHT));
        assert!(cx.debug_bounds("dialog-button-0").is_some()); // Cancel
        assert!(cx.debug_bounds("dialog-button-1").is_some()); // Close
        assert!(cx.debug_bounds("dialog-button-2").is_none());
        cx.read(|cx| {
            assert!(
                view.read(cx).sidebar_bounds.contains_key("reader-dialog"),
                "reader-dialog bounds must be tracked"
            );
        });

        // Clicking Close during Checking closes the dialog WITHOUT cancelling the check.
        let close_btn = cx.debug_bounds("dialog-button-1").unwrap();
        cx.simulate_click(close_btn.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(!view.read(cx).updates_dialog_open());
            assert_eq!(test_support::summary(cx), StateSummary::Checking);
            assert!(test_support::performed(cx).is_empty());
        });

        // 2. Reopen during Downloading: indeterminate -> determinate keeps body height constant.
        cx.update(|window, cx| {
            test_support::set_state(
                StateSummary::Downloading {
                    version: "0.1.638".into(),
                    percent: 0,
                },
                cx,
            );
            test_support::set_download_progress_seen(false, cx);
            view.update(cx, |viewer, cx| {
                assert!(viewer.open_updates_dialog(window, cx));
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let dl_prep_body = cx.debug_bounds("update-dialog-body").unwrap();
        assert_eq!(
            dl_prep_body.size.height, checking_body.size.height,
            "switching from Checking to Downloading (preparing) must not shift dialog height"
        );
        assert!(cx.debug_bounds("update-dialog-progress").is_some());

        cx.update(|_, cx| {
            test_support::set_download_progress_seen(true, cx);
            test_support::set_state(
                StateSummary::Downloading {
                    version: "0.1.638".into(),
                    percent: 50,
                },
                cx,
            );
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let dl_half_body = cx.debug_bounds("update-dialog-body").unwrap();
        let dl_bar = cx.debug_bounds("update-dialog-progress").unwrap();
        let dl_fill = cx.debug_bounds("update-dialog-progress-fill").unwrap();
        assert_eq!(
            dl_half_body.size.height, dl_prep_body.size.height,
            "switching from indeterminate to determinate must not shift dialog height"
        );
        assert!(
            (f32::from(dl_fill.size.width) - f32::from(dl_bar.size.width) * 0.5).abs() < 1.0,
            "determinate fill must reflect 50%"
        );

        // Clicking Cancel during Downloading invokes Command::Cancel.
        let cancel_btn = cx.debug_bounds("dialog-button-0").unwrap();
        cx.simulate_click(cancel_btn.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(test_support::performed(cx), vec![UpdateCommand::Cancel]);
            assert_eq!(test_support::summary(cx), StateSummary::Idle);
        });

        // 3. Available: 3 footer buttons (Defer, Skip, Download), no progress bar; Tab+Enter works.
        cx.update(|_, cx| {
            test_support::set_state(
                StateSummary::Available {
                    version: "0.1.638".into(),
                },
                cx,
            );
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("update-dialog-progress").is_none());
        assert!(cx.debug_bounds("dialog-button-0").is_some());
        assert!(cx.debug_bounds("dialog-button-1").is_some());
        assert!(cx.debug_bounds("dialog-button-2").is_some());
        assert!(cx.debug_bounds("dialog-button-3").is_none());
        // Tab selects button 0 (Defer), Enter invokes Defer and closes dialog.
        cx.simulate_keystrokes("tab");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(
                test_support::performed(cx),
                vec![UpdateCommand::Cancel, UpdateCommand::Defer]
            );
            assert!(!view.read(cx).updates_dialog_open());
        });

        // 4. Ready: Enter directly triggers primary Install button.
        cx.update(|window, cx| {
            test_support::set_state(
                StateSummary::Ready {
                    version: "0.1.638".into(),
                },
                cx,
            );
            view.update(cx, |viewer, cx| {
                assert!(viewer.open_updates_dialog(window, cx));
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        // Another window changes the offer before this one repaints.
        cx.update(|window, cx| {
            test_support::set_state(
                StateSummary::Ready {
                    version: "0.1.639".into(),
                },
                cx,
            );
            view.update(cx, |viewer, cx| {
                for key in ["enter", "shift-tab", "space", "escape"] {
                    assert!(viewer.shell_key(
                        &gpui::KeyDownEvent {
                            keystroke: gpui::Keystroke::parse(key).unwrap(),
                            is_held: false,
                            prefer_character_input: false,
                        },
                        window,
                        cx
                    ));
                    if key == "shift-tab" {
                        assert!(matches!(
                            viewer.controls.dialog.as_ref().unwrap().panel,
                            Panel::Updates { selected: Some(_) }
                        ));
                    }
                }
                assert!(!viewer.updates_dialog_open());
                assert_eq!(
                    test_support::performed(cx),
                    [UpdateCommand::Cancel, UpdateCommand::Defer]
                );
                assert!(viewer.open_updates_dialog(window, cx));
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.read(|cx| {
            assert_eq!(
                test_support::performed(cx),
                vec![
                    UpdateCommand::Cancel,
                    UpdateCommand::Defer,
                    UpdateCommand::Install
                ]
            );
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn print_confirm_selects_radio_queues_with_pointer_and_keys_before_submitting(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::Modifiers;

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("print-confirm-ui", cx);
        let queues = vec![
            "Office Laser".to_owned(),
            "PDF Printer".to_owned(),
            "Color Inkjet".to_owned(),
        ];

        // Open PrintConfirm with a warning and 3 CUPS queues.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let prepared = crate::output::Prepared::for_test(
                    1,
                    vec![crate::output::Warning {
                        page: 1,
                        code: "annotation-appearance-omitted".into(),
                        reason: None,
                    }],
                );
                viewer.confirm_print(prepared, queues.clone(), window, cx);
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Warning alert renders above the radio queue list, footer has Cancel + Print.
        let warning_bounds = cx.debug_bounds("print-warning").expect("warning rendered");
        let q0_before = cx.debug_bounds("print-queue-0").expect("queue 0 rendered");
        let q1_before = cx.debug_bounds("print-queue-1").expect("queue 1 rendered");
        let q2_before = cx.debug_bounds("print-queue-2").expect("queue 2 rendered");
        assert!(
            warning_bounds.bottom() <= q0_before.top(),
            "warning must sit above the queue list"
        );
        let cancel_btn = cx.debug_bounds("dialog-button-0").expect("Cancel button");
        let print_btn = cx.debug_bounds("dialog-button-1").expect("Print button");
        assert!(cx.debug_bounds("dialog-button-2").is_none());
        assert!(q2_before.bottom() <= print_btn.top());

        // Single-clicking queue 1 selects it WITHOUT closing or printing, and without layout shift.
        cx.simulate_click(q1_before.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.read(|cx| {
            assert!(
                view.read(cx).controls.dialog_kind().is_some(),
                "clicking a printer radio must not immediately print or close the dialog"
            );
            assert!(view.read(cx).controls.submitted_print_queue.is_none());
        });
        assert_eq!(cx.debug_bounds("print-queue-0").unwrap(), q0_before);
        assert_eq!(cx.debug_bounds("print-queue-1").unwrap(), q1_before);
        assert_eq!(cx.debug_bounds("print-queue-2").unwrap(), q2_before);

        // Arrow Down moves chosen from 1 -> 2 without layout shift; Enter submits queue 2.
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.debug_bounds("print-queue-0").unwrap(), q0_before);
        assert_eq!(cx.debug_bounds("print-queue-1").unwrap(), q1_before);
        assert_eq!(cx.debug_bounds("print-queue-2").unwrap(), q2_before);

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(view.read(cx).controls.dialog_kind().is_none());
            assert_eq!(
                view.read(cx).controls.submitted_print_queue.as_ref(),
                Some(&Some("Color Inkjet".to_owned()))
            );
        });

        // Reopen, select queue 1, click Cancel -> cancels print without submitting.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.controls.submitted_print_queue = None;
                let prepared = crate::output::Prepared::for_test(0, Vec::new());
                viewer.confirm_print(prepared, queues.clone(), window, cx);
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("print-warning").is_none());
        let cancel_btn = cx.debug_bounds("dialog-button-0").unwrap_or(cancel_btn);
        cx.simulate_click(cancel_btn.center(), Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(view.read(cx).controls.dialog_kind().is_none());
            assert!(view.read(cx).controls.submitted_print_queue.is_none());
            let toast = view
                .read(cx)
                .export_toast("tab-1", &view, cx)
                .expect("cancelled print toast");
            assert_eq!(toast.title.as_ref(), text(cx, "print.cancelled"));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    fn refusals(
        view: &gpui::Entity<Viewer>,
        cx: &mut gpui::VisualTestContext,
    ) -> std::rc::Rc<std::cell::RefCell<Vec<&'static str>>> {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let events = seen.clone();
        cx.update(|_, cx| {
            cx.subscribe(view, move |_, event: &crate::viewport::TabEvent, _| {
                if let crate::viewport::TabEvent::CommandRefused(key) = event {
                    events.borrow_mut().push(*key);
                }
            })
            .detach()
        });
        seen
    }

    #[gpui::test]
    fn paste_image_menu_answers_a_text_clipboard(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("paste-image-empty", cx);
        let seen = refusals(&view, cx);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("just text".into()));
        let button = cx.read(|cx| {
            view.read(cx)
                .buttons
                .iter()
                .find(|(id, _)| *id == "toolbar-annotate")
                .unwrap()
                .1
                .center()
        });
        cx.simulate_click(button, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("up up enter");
        cx.run_until_parked();
        assert_eq!(&*seen.borrow(), &["annotations.noClipboardImage"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn zoom_buttons_offer_only_steps_that_change_scale(cx: &mut gpui::TestAppContext) {
        use crate::layout::{ZOOM_MAX, ZOOM_MIN};
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("zoom-limits", cx);
        cx.simulate_accessibility_activation();
        cx.simulate_resize(gpui::size(px(1440.), px(900.)));
        for scale in [ZOOM_MIN, 1., ZOOM_MAX] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.zoom = crate::viewport::Zoom::Manual(scale);
                    cx.notify();
                });
                window.refresh();
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let nodes = crate::ui::a11y_nodes(window);
                for (action, enabled) in [
                    (Action::ZoomOut, scale > ZOOM_MIN),
                    (Action::Reader(Command::Zoom), scale < ZOOM_MAX),
                ] {
                    let label = text(cx, action.descriptor().1);
                    let button = nodes
                        .values()
                        .find(|n| n["aria"]["label"] == label)
                        .expect("zoom button");
                    assert_eq!(
                        button["aria"]["on_action"]
                            .as_array()
                            .is_some_and(|a| a.iter().any(|v| v == "Click")),
                        enabled,
                        "{scale} {button}"
                    );
                }
                let focus = view.read(cx).focus_state(window, cx);
                for command in [Command::ActualSize, Command::FitWidth, Command::FitHeight] {
                    assert!(Action::Reader(command).state(focus).enabled);
                }
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn short_and_long_save_never_blink_toolbar_or_drop_history_groups(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::pilot_edit::NoteDraft;
        use std::collections::BTreeMap;
        use std::time::Duration;

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("save-no-blink", cx);
        cx.update(|window, cx| {
            window.activate_window();
            window.resize(gpui::size(px(1440.), px(900.)));
            // Seed edit history (undo + dirty) and navigation history (back).
            view.update(cx, |viewer, cx| {
                let mut edits = viewer.edit_snapshot().unwrap().1;
                let page = viewer.pages()[0];
                let mut note = NoteDraft::sticky(0, page, [50., 50.], "#ffd400").unwrap();
                note.text = "Dirty edit".into();
                edits.accept_sticky(note).unwrap();
                viewer.commit_edits(edits, cx);
                viewer.jump_edge(true, cx);
                viewer.status = crate::viewport::Status::Open;
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let snapshot_bounds = |cx: &mut gpui::VisualTestContext| -> BTreeMap<&'static str, gpui::Bounds<gpui::Pixels>> {
            cx.read(|cx| {
                view.read(cx)
                    .buttons
                    .iter()
                    .copied()
                    .collect()
            })
        };
        let snapshot_visual =
            |cx: &mut gpui::VisualTestContext| -> (Focus, Focus, (Focus, bool, bool)) {
                cx.update(|window, cx| {
                    let viewer = view.read(cx);
                    (
                        viewer.focus_state(window, cx),
                        viewer.visual_focus_state(window, cx),
                        viewer.menu_focus(window, cx),
                    )
                })
            };

        let bounds_before = snapshot_bounds(cx);
        for required in [
            "save",
            "undo",
            "redo",
            "navigate-back",
            "navigate-forward",
            "print",
            "next-page",
            "zoom-in",
            "zoom-out",
            "toolbar-annotate",
            "toolbar-scan-ocr",
        ] {
            assert!(
                bounds_before.contains_key(required),
                "expected toolbar button {required:?} in baseline: {:?}",
                bounds_before.keys().collect::<Vec<_>>()
            );
        }
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let a11y_disabled = |cx: &mut gpui::VisualTestContext| -> BTreeMap<String, bool> {
            let raw = cx.update(|window, _| {
                window
                    .debug_a11y_tree_json()
                    .expect("a11y tree available after draw")
            });
            let tree: serde_json::Value = serde_json::from_str(&raw).unwrap();
            let mut out = BTreeMap::new();
            if let Some(nodes) = tree.get("nodes").and_then(|v| v.as_object()) {
                for node in nodes.values() {
                    if let Some(label) = node
                        .get("aria")
                        .and_then(|a| a.get("label"))
                        .and_then(|l| l.as_str())
                        && !label.is_empty()
                    {
                        let disabled = node
                            .get("disabled")
                            .and_then(|d| d.as_bool())
                            .unwrap_or(false);
                        out.insert(label.to_owned(), disabled);
                    }
                }
            }
            out
        };
        let a11y_before = a11y_disabled(cx);
        let (_, visual_before, menu_before) = snapshot_visual(cx);
        assert!(visual_before.dirty);
        assert!(visual_before.undo);
        assert!(visual_before.back);
        assert!(!visual_before.saving);

        // 1. Save held for 100 ms (< 300 ms grace): toolbar bounds, colours/enabled state,
        //    status bar and menu bar must NOT blink, while execution dispatch still refuses
        //    conflicting actions immediately and allows reading navigation.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                if let Some(shared) = viewer.shared().cloned() {
                    shared.update(cx, |doc, cx| {
                        doc.saving = true;
                        cx.notify();
                    });
                }
                viewer.sync_loading_delays(cx);
                viewer.force_busy_elapsed_for_test(Duration::from_millis(100));
            });
            window.draw(cx).clear(cx);
        });

        let bounds_100ms = snapshot_bounds(cx);
        let a11y_100ms = a11y_disabled(cx);
        let (exec_100ms, visual_100ms, menu_100ms) = snapshot_visual(cx);
        assert_eq!(
            bounds_100ms, bounds_before,
            "100 ms save must not move or drop any toolbar button"
        );
        assert_eq!(
            a11y_100ms, a11y_before,
            "100 ms save must not disable or grey out any rendered toolbar button"
        );
        assert!(
            visual_100ms == visual_before,
            "100 ms save must not change any visual toolbar/status state"
        );
        assert!(
            menu_100ms == menu_before,
            "100 ms save must not rebuild or disable menu bar"
        );
        assert!(
            exec_100ms.saving,
            "execution truth must report saving immediately"
        );
        assert!(
            !Action::Reader(Command::Save).state(exec_100ms).enabled,
            "second Save must be refused immediately during 100 ms save"
        );
        assert!(
            !Action::Draw.state(exec_100ms).enabled,
            "annotation tools must be refused immediately during 100 ms save"
        );
        assert!(
            Action::PreviousPage.state(exec_100ms).enabled
                && Action::Reader(Command::Zoom).state(exec_100ms).enabled
                && Action::Reader(Command::ToggleSidebar)
                    .state(exec_100ms)
                    .enabled
                && Action::Find.state(exec_100ms).enabled
                && Action::Reader(Command::Fullscreen)
                    .state(exec_100ms)
                    .enabled,
            "non-conflicting reading actions must stay enabled during a save"
        );

        let seen = refusals(&view, cx);
        cx.simulate_click(bounds_100ms["print"].center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(&*seen.borrow(), &["errors.annotation.historyBusy"]);

        // 2. Save held for 1 second (>= 300 ms): Undo/Redo and Back/Forward stay mounted at exact
        //    bounds, and ONLY conflicting controls turn disabled while reading controls stay enabled.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.force_busy_elapsed_for_test(Duration::from_secs(1));
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });

        let bounds_1s = snapshot_bounds(cx);
        let (_, visual_1s, _) = snapshot_visual(cx);
        assert_eq!(
            bounds_1s, bounds_before,
            "1 s save must keep every toolbar button (including Undo/Redo and Back/Forward) at identical bounds"
        );
        assert!(visual_1s.saving, "1 s save must reveal visual saving state");
        for conflicting in [
            Action::Reader(Command::Save),
            Action::Reader(Command::SaveAs),
            Action::Reader(Command::Print),
            Action::Reader(Command::Undo),
            Action::Reader(Command::Redo),
            Action::Reader(Command::QuickNote),
            Action::Draw,
            Action::Reader(Command::Ocr),
        ] {
            assert!(
                !conflicting.state(visual_1s).enabled,
                "{conflicting:?} must grey out after 300 ms of saving"
            );
        }
        for reading in [
            Action::PreviousPage,
            Action::Reader(Command::NavigateBack),
            Action::Reader(Command::Zoom),
            Action::ZoomOut,
            Action::Reader(Command::FitWidth),
            Action::Reader(Command::FitHeight),
            Action::Reader(Command::ContinuousScroll),
            Action::Reader(Command::ToggleSidebar),
            Action::Find,
            Action::Reader(Command::Fullscreen),
        ] {
            assert!(
                reading.state(visual_1s).enabled,
                "{reading:?} must stay enabled and un-greyed even during a 1 s save"
            );
        }

        // 3. Finish save and check label-commit busy (< 300 ms suppresses toast and chrome blink,
        //    >= 300 ms reveals toast without dropping history groups).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                if let Some(shared) = viewer.shared().cloned() {
                    shared.update(cx, |doc, cx| {
                        doc.saving = false;
                        cx.notify();
                    });
                }
                viewer.sync_loading_delays(cx);
            });
            window.draw(cx).clear(cx);
        });
        assert_eq!(snapshot_bounds(cx), bounds_before);

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.editor.set_busy_for_test(true);
                viewer.editor.feedback_key("noteWindow.saving");
                viewer.sync_loading_delays(cx);
                viewer.force_busy_elapsed_for_test(Duration::from_millis(100));
            });
            window.draw(cx).clear(cx);
        });
        cx.read(|cx| {
            let toasts = view.read(cx).notice_toasts("tab-1", &view, cx);
            assert!(
                toasts
                    .iter()
                    .all(|t| t.id.as_ref() != "viewer-editor-tab-1"),
                "short (< 300 ms) label commit must not flash noteWindow.saving toast"
            );
        });
        assert_eq!(snapshot_bounds(cx), bounds_before);

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.force_busy_elapsed_for_test(Duration::from_secs(1));
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });
        cx.read(|cx| {
            let toasts = view.read(cx).notice_toasts("tab-1", &view, cx);
            assert!(
                toasts
                    .iter()
                    .any(|t| t.id.as_ref() == "viewer-editor-tab-1"),
                "long (>= 300 ms) label commit must show noteWindow.saving toast"
            );
        });
        assert_eq!(
            snapshot_bounds(cx),
            bounds_before,
            "long label commit must still keep Undo/Redo and Back/Forward at identical bounds"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    /// Regression: after Enter in the page or zoom field, or choosing a zoom preset,
    /// fit mode, Annotate / Scan & OCR menu item, or dismissing Search, focus returns
    /// to the reading surface so PageDown, Space, Home, and arrows work immediately.
    #[gpui::test]
    fn toolbar_fields_popovers_menus_and_search_restore_reading_keys(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler as _;
        cx.executor().allow_parking();
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("toolbar-focus-return", cx);
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_window_resize(handle, gpui::size(px(1440.), px(820.)));
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        let total = cx.read(|cx| view.read(cx).pages().len());
        assert!(total >= 3, "test fixture needs at least 3 pages");

        // Helper: verify PageDown, Space, Home, and Down arrow all work right away.
        let assert_reading_keys_live = |cx: &mut gpui::VisualTestContext, label: &str| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let viewer = view.read(cx);
                assert!(
                    viewer.focus.is_focused(window),
                    "{label}: reading surface must be focused"
                );
            });
            cx.update(|_, cx| view.update(cx, |v, _| v.jump(1)));
            cx.simulate_keystrokes("pagedown");
            assert_eq!(
                cx.read(|cx| view.read(cx).page),
                2,
                "{label}: PageDown must advance from page 1 to 2"
            );
            let place = |cx: &mut gpui::VisualTestContext| {
                cx.read(|cx| (view.read(cx).page, view.read(cx).scroll.top))
            };
            let before = place(cx);
            cx.simulate_keystrokes("space");
            assert!(place(cx) > before, "{label}: Space must read on");
            cx.simulate_keystrokes("home");
            assert_eq!(
                cx.read(|cx| view.read(cx).page),
                1,
                "{label}: Home must jump back to page 1"
            );
            let before_scroll = cx.read(|cx| view.read(cx).scroll.top);
            cx.simulate_keystrokes("down");
            assert!(
                cx.read(|cx| view.read(cx).scroll.top) > before_scroll,
                "{label}: Down arrow must scroll the document"
            );
        };

        // 1. Page field Enter -> returns focus to page, reading keys work immediately.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_page_editor(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.update(|window, cx| {
            let field = view.read(cx).controls.page_editor_field().unwrap().clone();
            field.update(cx, |f, cx| f.replace_text_in_range(None, "2", window, cx));
            window.dispatch_action(Box::new(crate::field::CommitPage), cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).page), 2);
        assert_reading_keys_live(cx, "page field Enter");

        // 2. Zoom custom input Enter -> returns focus to page, reading keys work immediately.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_zoom_popover(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.update(|window, cx| {
            let field = view.read(cx).controls.zoom_popover_field().unwrap().clone();
            field.update(cx, |f, cx| f.replace_text_in_range(None, "150", window, cx));
            window.dispatch_action(Box::new(crate::field::CommitZoom), cx);
        });
        cx.run_until_parked();
        assert!((cx.read(|cx| view.read(cx).scale(view.read(cx).viewport)) - 1.5).abs() < 0.01);
        assert_reading_keys_live(cx, "zoom custom input Enter");

        // 3. Zoom popover preset button (`125%`) -> returns focus to page.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_zoom_popover(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.apply_zoom_preset(1.25, window, cx));
        });
        cx.run_until_parked();
        assert!((cx.read(|cx| view.read(cx).scale(view.read(cx).viewport)) - 1.25).abs() < 0.01);
        assert_reading_keys_live(cx, "zoom popover preset");

        // 4. Zoom popover Fit Height button click -> returns focus to page.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_zoom_popover(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.close_zoom_popover(crate::viewport::controls::FocusReturn::Page, window, cx);
                v.run_action(
                    Action::Reader(Command::FitHeight),
                    Origin::Toolbar,
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).zoom),
            super::super::Zoom::FitHeight
        );
        assert_reading_keys_live(cx, "zoom popover Fit Height");

        // 5. Toolbar Fit Width button mouse click (starting from page_button_focus) -> returns focus to page.
        cx.update(|window, cx| {
            let btn_focus = view.read(cx).controls.page_button_focus.clone();
            window.focus(&btn_focus, cx);
            window.draw(cx).clear(cx);
        });
        let fit_width_pos = cx.read(|cx| {
            view.read(cx)
                .buttons
                .iter()
                .find(|(id, _)| *id == "fit-width")
                .expect("fit-width toolbar button bounds")
                .1
                .center()
        });
        cx.simulate_click(fit_width_pos, gpui::Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).zoom),
            super::super::Zoom::FitWidth
        );
        assert_reading_keys_live(cx, "toolbar Fit Width click");

        // 6. Annotate menu choice (`Draw`) -> returns focus to page; Escape disarms Draw.
        let annotate_pos = cx.read(|cx| {
            view.read(cx)
                .buttons
                .iter()
                .find(|(id, _)| *id == "toolbar-annotate")
                .expect("toolbar-annotate bounds")
                .1
                .center()
        });
        cx.simulate_click(annotate_pos, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).menu_open(cx)));
        cx.update(|window, cx| {
            let target = view.read(cx).document.as_ref().map(|d| d.id);
            view.update(cx, |v, cx| {
                v.chosen(
                    crate::viewport::controls::Choice::Command {
                        action: Action::Draw,
                        target,
                        origin: crate::shell::commands::Origin::Menu,
                        pages: None,
                    },
                    window,
                    cx,
                );
                v.close_menu(window, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).editor.tool),
            Some(crate::viewport::editor::Tool::Draw)
        );
        assert_reading_keys_live(cx, "Annotate menu Draw");
        cx.simulate_keystrokes("escape");
        assert_eq!(
            cx.read(|cx| view.read(cx).editor.tool),
            None,
            "Escape must disarm Draw when focus is back on the reading surface"
        );

        // 7. Scan & OCR menu Escape restores focus to page; picking OCR + dismissing returns to page.
        let scan_pos = cx.read(|cx| {
            view.read(cx)
                .buttons
                .iter()
                .find(|(id, _)| *id == "toolbar-scan-ocr")
                .expect("toolbar-scan-ocr bounds")
                .1
                .center()
        });
        cx.simulate_click(scan_pos, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.read(|cx| view.read(cx).menu_open(cx)));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.read(|cx| view.read(cx).menu_open(cx)));
        assert_reading_keys_live(cx, "Scan & OCR menu Escape");

        cx.simulate_click(scan_pos, gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| {
            let target = view.read(cx).document.as_ref().map(|d| d.id);
            view.update(cx, |v, cx| {
                v.chosen(
                    crate::viewport::controls::Choice::Command {
                        action: Action::Reader(Command::Ocr),
                        target,
                        origin: crate::shell::commands::Origin::Menu,
                        pages: None,
                    },
                    window,
                    cx,
                );
                v.close_menu(window, cx);
            });
        });
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).dialog_kind()), Some("ocr"));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).dialog_kind()), None);
        assert_reading_keys_live(cx, "Scan & OCR menu OCR dismiss");

        // 8. Search box Escape (from query and from search panel option button) -> returns focus to page.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.focus_search(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_reading_keys_live(cx, "Search box query Escape");

        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.focus_search(window, cx));
            window.draw(cx).clear(cx);
            let opt = view.read(cx).tab.sidebar.as_ref().unwrap().focuses.options[0].clone();
            window.focus(&opt, cx);
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_reading_keys_live(cx, "Search panel option Escape");

        let _ = std::fs::remove_dir_all(dir);
    }

    /// Regression: when a toolbar button has the keyboard focus ring from Tab (or Escape
    /// returning from the page/zoom field), PageDown, PageUp, Home, and End still turn pages
    /// as in Stable while Space and Enter press the focused button.
    #[gpui::test]
    fn tabbed_toolbar_button_turns_pages_on_paging_keys_and_activates_on_space_enter(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("toolbar-tab-paging", cx);
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        let total = cx.read(|cx| view.read(cx).pages().len());
        assert!(total >= 3);

        // 1. Escape from page box puts focus on page_button_focus (inside toolbar_focus).
        //    PageDown/PageUp/End/Home turn pages; Enter re-opens the page editor.
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_page_editor(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewer = view.read(cx);
            assert!(viewer.controls.page_button_focus.is_focused(window));
            assert!(viewer.controls.toolbar_focus.contains_focused(window, cx));
            assert!(!viewer.focus.is_focused(window));
        });

        cx.simulate_keystrokes("pagedown");
        assert_eq!(
            cx.read(|cx| view.read(cx).page),
            2,
            "PageDown on page button"
        );
        cx.simulate_keystrokes("end");
        assert_eq!(
            cx.read(|cx| view.read(cx).page),
            total,
            "End on page button"
        );
        cx.simulate_keystrokes("pageup");
        assert_eq!(
            cx.read(|cx| view.read(cx).page),
            total - 1,
            "PageUp on page button"
        );
        cx.simulate_keystrokes("home");
        assert_eq!(cx.read(|cx| view.read(cx).page), 1, "Home on page button");

        let activate_key = |cx: &mut gpui::VisualTestContext, key: &str| {
            let keystroke = cx.update(|_, cx| {
                gpui::Keystroke::parse_with_os(key, cx.platform_info().os).unwrap()
            });
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
        };

        // Enter presses the focused page button (opens the inline page editor) instead of paging.
        activate_key(cx, "enter");
        cx.run_until_parked();
        assert!(
            cx.read(|cx| view.read(cx).controls.page_editor_field().is_some()),
            "Enter on focused page button must open the page editor"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        // 2. Tab (`Workspace` -> `window.focus_next`) from page_button_focus lands on the next
        //    toolbar button (`NextPage` IconButton). PageDown/PageUp/Home/End turn pages; Space
        //    and Enter press the focused NextPage button.
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewer = view.read(cx);
            assert!(
                !viewer.controls.page_button_focus.is_focused(window),
                "Tab must move focus off page_button_focus onto the next toolbar button"
            );
            assert!(
                viewer.controls.toolbar_focus.contains_focused(window, cx),
                "Tabbed IconButton must be contained in toolbar_focus"
            );
            assert!(!viewer.focus.is_focused(window));
        });

        cx.simulate_keystrokes("pagedown");
        assert_eq!(
            cx.read(|cx| view.read(cx).page),
            2,
            "PageDown on Tab-focused IconButton"
        );
        cx.simulate_keystrokes("pageup");
        assert_eq!(
            cx.read(|cx| view.read(cx).page),
            1,
            "PageUp on Tab-focused IconButton"
        );
        activate_key(cx, "space");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).page),
            2,
            "Space on Tab-focused NextPage button must activate NextPage"
        );
        activate_key(cx, "enter");
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).page),
            3,
            "Enter on Tab-focused NextPage button must activate NextPage"
        );
        // Reaching the last page disables NextPage; focus must be rescued to the
        // reading surface instead of becoming orphaned, so Home works immediately.
        cx.simulate_keystrokes("end");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| view.read(cx).page),
            total,
            "End on Tab-focused IconButton"
        );
        cx.simulate_keystrokes("home");
        assert_eq!(
            cx.read(|cx| view.read(cx).page),
            1,
            "Home after End disables focused NextPage button must still jump to page 1"
        );

        // 3. Focus on `zoom-label` -> PageDown turns pages; Space opens zoom popover!
        cx.update(|window, cx| {
            let z = view.read(cx).controls.zoom_button_focus.clone();
            window.focus(&z, cx);
            window.draw(cx).clear(cx);
        });
        cx.update(|_, cx| view.update(cx, |v, _| v.jump(1)));
        cx.simulate_keystrokes("pagedown");
        assert_eq!(
            cx.read(|cx| view.read(cx).page),
            2,
            "PageDown on zoom button"
        );
        activate_key(cx, "space");
        cx.run_until_parked();
        assert!(
            cx.read(|cx| view.read(cx).controls.zoom_popover_field().is_some()),
            "Space on focused zoom button must press the button and open the zoom popover"
        );
        assert_eq!(
            cx.read(|cx| view.read(cx).page),
            2,
            "Space on focused zoom button must press the button without turning the page"
        );
        // While zoom popover is open, Escape returns to zoom_button_focus.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let viewer = view.read(cx);
            assert!(viewer.controls.zoom_popover_field().is_none());
            assert!(viewer.controls.zoom_button_focus.is_focused(window));
        });

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_system_file_dialog_changes_no_look_behind_it(cx: &mut gpui::TestAppContext) {
        use crate::{
            shell::{
                catalog::Command,
                commands::{Action, Origin},
            },
            viewport::tab::tests::editable_tab,
        };

        let (dir, view, cx) = editable_tab("picker-look", cx);
        // Extract writes through the store.
        let store = crate::store::Store::open(&dir.join("store")).unwrap();
        cx.update(|window, cx| {
            cx.global_mut::<crate::workspace::session::Session>().store = Some(store);
            window.resize(gpui::size(px(1440.), px(900.)));
            view.update(cx, |viewer, cx| {
                viewer.status = crate::viewport::Status::Open;
                // A known plain catalog takes Extract straight to the system picker.
                let doc = viewer.document.as_mut().unwrap();
                doc.reader = crate::viewport::reader::Readers::default()
                    .inert_pdf_catalog(doc.path.clone(), doc.pages[0], serde_json::json!({}))
                    .reader;
                viewer
                    .rail
                    .selection
                    .click(1, gpui::Modifiers::secondary_key(cx));
                viewer.sync_loading_delays(cx);
            });
        });
        cx.simulate_accessibility_activation();
        let look = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            // As if the dialog had been open longer than the 300 ms grace.
            cx.update(|_, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.sync_loading_delays(cx);
                    viewer.force_busy_elapsed_for_test(std::time::Duration::from_secs(1));
                });
            });
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let tree: serde_json::Value =
                    serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
                let disabled: std::collections::BTreeMap<String, bool> = tree["nodes"]
                    .as_object()
                    .unwrap()
                    .values()
                    .filter_map(|node| {
                        let label = node["aria"]["label"].as_str()?;
                        Some((label.to_owned(), node["disabled"] == true))
                    })
                    .collect();
                let viewer = view.read(cx);
                let buttons: std::collections::BTreeMap<_, _> =
                    viewer.buttons.iter().copied().collect();
                (viewer.visual_focus_state(window, cx), buttons, disabled)
            })
        };
        let before = look(cx);
        for action in [
            Action::Reader(Command::OpenFile),
            Action::Reader(Command::SaveAs),
            Action::InsertPagesAfter,
            Action::ExtractPages,
            Action::Image,
        ] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let target = viewer.document.as_ref().map(|doc| doc.id);
                    viewer.dispatch(action, Origin::Menu, target, window, cx);
                });
            });
            let during = look(cx);
            assert!(during == before, "{action:?} changed the window behind it");
            if cx.did_prompt_for_new_path() {
                cx.simulate_new_path_selection(|_| None);
            } else {
                assert!(cx.did_prompt_for_paths(), "{action:?} asked for no file");
                cx.simulate_path_prompt_response(|_| None);
            }
            assert!(look(cx) == before, "{action:?} left the window changed");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn opening_modal_dialog_keeps_toolbar_status_bar_and_sidebar_ungreyed_while_refusing_commands(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            pilot_edit::NoteDraft,
            shell::commands::{Action, Focus},
            viewport::tab::{Panel as SidebarPanel, tests::editable_tab},
        };
        use std::collections::BTreeMap;

        let (dir, view, cx) = editable_tab("modal-no-chrome-dim", cx);
        cx.update(|window, cx| {
            window.resize(gpui::size(px(1440.), px(900.)));
            view.update(cx, |viewer, cx| {
                // Seed dirty edit (enables Save + status-save-state + Undo), navigation Back,
                // and open the Annotations sidebar so toolbar, status bar, and sidebar are all live.
                let mut edits = viewer.edit_snapshot().unwrap().1;
                let page = viewer.pages()[0];
                let mut note = NoteDraft::sticky(0, page, [50., 50.], "#ffd400").unwrap();
                note.text = "Modal check".into();
                edits.accept_sticky(note).unwrap();
                viewer.commit_edits(edits, cx);
                viewer.jump_edge(true, cx);
                viewer.status = crate::viewport::Status::Open;
                viewer.show_sidebar_panel(SidebarPanel::Annotations, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let snapshot_bounds = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                view.read(cx)
                    .buttons
                    .iter()
                    .copied()
                    .collect::<BTreeMap<&'static str, gpui::Bounds<gpui::Pixels>>>()
            })
        };
        let snapshot_a11y_disabled = |cx: &mut gpui::VisualTestContext| -> BTreeMap<String, bool> {
            let raw = cx.update(|window, _| {
                window
                    .debug_a11y_tree_json()
                    .expect("a11y tree available after draw")
            });
            let tree: serde_json::Value = serde_json::from_str(&raw).unwrap();
            let mut out = BTreeMap::new();
            if let Some(nodes) = tree.get("nodes").and_then(|v| v.as_object()) {
                for node in nodes.values() {
                    if let Some(label) = node
                        .get("aria")
                        .and_then(|a| a.get("label"))
                        .and_then(|l| l.as_str())
                        && !label.is_empty()
                    {
                        let disabled = node
                            .get("disabled")
                            .and_then(|d| d.as_bool())
                            .unwrap_or(false);
                        out.insert(label.to_owned(), disabled);
                    }
                }
            }
            out
        };
        let snapshot_states =
            |cx: &mut gpui::VisualTestContext| -> (Focus, Focus, (Focus, bool, bool)) {
                cx.update(|window, cx| {
                    let viewer = view.read(cx);
                    (
                        viewer.focus_state(window, cx),
                        viewer.visual_focus_state(window, cx),
                        viewer.menu_focus(window, cx),
                    )
                })
            };

        let bounds_before = snapshot_bounds(cx);
        let a11y_before = snapshot_a11y_disabled(cx);
        let (exec_before, visual_before, menu_before) = snapshot_states(cx);
        assert!(!exec_before.modal && !visual_before.modal && !menu_before.0.modal);
        assert!(visual_before.dirty && visual_before.undo && visual_before.back);

        // Open a real modal dialog (Export Images scope dialog).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let target = viewer.document.as_ref().map(|doc| doc.id);
                viewer.dispatch(Action::ExportImages, Origin::Toolbar, target, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        assert!(
            cx.read(|cx| view.read(cx).controls.dialog_kind().is_some()),
            "ExportImages must open a modal dialog on a multi-page PDF"
        );

        let bounds_modal = snapshot_bounds(cx);
        let a11y_modal = snapshot_a11y_disabled(cx);
        let (exec_modal, visual_modal, menu_modal) = snapshot_states(cx);

        // Toolbar bounds must not shift, and no pre-existing toolbar/status-bar/sidebar
        // control may flip to disabled/greyed behind the modal scrim.
        assert_eq!(
            bounds_modal, bounds_before,
            "opening a modal dialog must not move or drop any toolbar button"
        );
        assert!(
            visual_modal == visual_before,
            "visual_focus_state must omit modal so toolbar and status bar keep their normal look"
        );
        for (label, was_disabled) in &a11y_before {
            if let Some(now_disabled) = a11y_modal.get(label) {
                assert_eq!(
                    now_disabled, was_disabled,
                    "control {label:?} changed disabled state behind modal overlay ({was_disabled} -> {now_disabled})"
                );
            }
        }

        // Meanwhile, execution truth and native menu bar still know a modal is open
        // and refuse document commands until the dialog closes.
        assert!(exec_modal.modal, "focus_state must still report modal");
        assert!(
            menu_modal.0.modal,
            "menu_focus must still report modal so the native menu bar refuses commands"
        );
        let page_before = cx.read(|cx| view.read(cx).page);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.dispatch(Action::PreviousPage, Origin::Keyboard, None, window, cx);
                viewer.dispatch(Action::ZoomOut, Origin::Keyboard, None, window, cx);
                viewer.dispatch(Action::Draw, Origin::Toolbar, None, window, cx);
            });
        });
        assert_eq!(
            cx.read(|cx| view.read(cx).page),
            page_before,
            "PreviousPage must be refused while modal dialog is open"
        );
        assert!(
            cx.read(|cx| view.read(cx).editor.tool.is_none()),
            "Draw must be refused while modal dialog is open"
        );

        // Dismiss the dialog with Escape: modal clears and commands work again.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.read(|cx| view.read(cx).controls.dialog_kind().is_none()));
        let (exec_after, visual_after, menu_after) = snapshot_states(cx);
        assert!(!exec_after.modal && !visual_after.modal && !menu_after.0.modal);
        assert_eq!(snapshot_bounds(cx), bounds_before);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn task_triggers_switch_between_icons_and_labels_and_keep_keyboard_focus(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("task-trigger-focus", cx);
        // Without zoom steppers, Tab from the zoom field reaches Annotate.
        cx.simulate_resize(gpui::size(px(720.), px(820.)));
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
            let zoom = view.read(cx).controls.zoom_button_focus.clone();
            window.focus(&zoom, cx);
            window.focus_next(cx);
        });
        cx.run_until_parked();
        let focused = cx.update(|window, cx| window.focused(cx).unwrap());
        for width in [1600., 720.] {
            cx.simulate_resize(gpui::size(px(width), px(820.)));
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                assert!(focused.is_focused(window), "lost focus at {width}px");
            });
            let keystroke = gpui::Keystroke::parse("enter").unwrap();
            cx.simulate_event(gpui::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            cx.simulate_event(gpui::KeyUpEvent { keystroke });
            cx.run_until_parked();
            assert!(
                cx.read(|cx| view.read(cx).menu_opened_by("toolbar-annotate", cx)),
                "Enter must open Annotate at {width}px"
            );
            cx.simulate_keystrokes("escape");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
#[gpui::test]
fn damaged_open_notice_is_localized_and_keeps_technical_reason(cx: &mut gpui::TestAppContext) {
    use crate::shell::{
        catalog::{Strings, language},
        settings::Settings,
    };
    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("localized-open-failure", cx);
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            cx.global_mut::<Settings>().active.strings = Strings::new(language("de"));
            viewer.status = super::super::Status::Failed("DAMAGED_XREF_SENTINEL".into());
            let toast = viewer
                .collect_toasts("t", &cx.entity(), cx)
                .into_iter()
                .find(|t| t.id.as_ref() == "viewer-open-t")
                .unwrap();
            let s = &cx.global::<Settings>().active.strings;
            assert_eq!(toast.title.as_ref(), s.text("errors.file.open"));
            assert_ne!(
                toast.title.as_ref(),
                Strings::new(language("en")).text("errors.file.open")
            );
            assert_eq!(
                toast.description.as_ref().unwrap().as_ref(),
                s.text("errors.file.openDescription")
            );
            assert!(
                toast
                    .details
                    .as_ref()
                    .is_some_and(|d| d.contains("DAMAGED_XREF_SENTINEL"))
            );
        })
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(test)]
fn with_toolbar_labels(
    name: &str,
    count: usize,
    ranges: &[crate::history::metadata::LabelRange],
    check: impl FnOnce(&mut Viewer, &mut Window),
) {
    let mut app = gpui::TestAppContext::build_with_text_system(
        gpui::TestDispatcher::new(0),
        None,
        crate::field::test_text_system(),
    );
    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab(name, &mut app);
    cx.update(|window, cx| {
        view.update(cx, |v, _| {
            let doc = v.document.as_mut().unwrap();
            doc.pages = vec![doc.pages[0]; count];
            doc.labels = crate::page_labels::PageLabels::from_ranges(ranges, count);
            check(v, window);
        });
    });
    app.quit();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn distinct_short_labels_bound_text_measurements_at_each_toolbar_scale() {
    let ranges: Vec<_> = (1..=2000)
        .map(|start_page| crate::history::metadata::LabelRange {
            start_page,
            prefix: (3000 + start_page).to_string(),
            style: None,
            start_number: 1,
        })
        .collect();
    with_toolbar_labels("many-short-labels", 2000, &ranges, |v, window| {
        for scale in [1., 1.5] {
            let layout = ToolbarLayout::for_width(1920., scale);
            let cap = tabular_text_width(&"0".repeat(MAX_PAGE_LABEL_CHARS), scale, window);
            let mut shapes = 0;
            let width = printed_label_width(&v.document.as_ref().unwrap().labels, cap, |text| {
                shapes += 1;
                tabular_text_width(text, scale, window)
            });
            assert!(shapes <= 128, "{shapes} calls at scale {scale}");
            assert_eq!(width, cap);
            v.jump(1);
            let first = v.page_control_widths(layout, scale, window);
            assert_eq!(first.4, cap);
            v.jump(2000);
            assert_eq!(v.page_control_widths(layout, scale, window), first);
        }
    });
}

#[test]
fn a_repeated_number_fits_beside_the_ordinal_before_the_matching_page() {
    let last = crate::history::metadata::LabelRange {
        start_page: 1998,
        prefix: "1999".into(),
        style: None,
        start_number: 1,
    };
    with_toolbar_labels("repeated-number", 1999, &[last], |v, window| {
        let layout = ToolbarLayout::for_width(1920., 1.);
        v.jump(1998);
        let widths = v.page_control_widths(layout, 1., window);
        let full =
            tabular_text_width("1999", 1., window) + tabular_text_width(" (1998)", 1., window);
        assert!(
            widths.4 >= full,
            "1999 (1998) needs {full}, got {}",
            widths.4
        );
        v.jump(1999);
        assert_eq!(v.page_control_widths(layout, 1., window), widths);
    });
}

#[cfg(test)]
#[gpui::test]
fn design4_page_and_zoom_buttons_stay_fixed_and_separated_across_preface_body_and_zoom(
    cx: &mut gpui::TestAppContext,
) {
    use crate::history::metadata::LabelRange;
    use crate::page_labels::PageLabels;
    use crate::viewport::Zoom;
    use gpui::{Bounds, Pixels, size};

    let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("design4-stable", cx);
    let handle = cx.update(|window, _| window.window_handle());
    cx.simulate_window_resize(handle, size(px(1440.), px(820.)));
    let preface_labels = PageLabels::from_ranges(
        &[
            LabelRange {
                start_page: 1,
                style: Some("r".into()),
                prefix: String::new(),
                start_number: 1,
            },
            LabelRange {
                start_page: 19,
                style: Some("D".into()),
                prefix: String::new(),
                start_number: 1,
            },
        ],
        134,
    );
    let page_box = crate::layout::PageBox {
        view_box: [0., 0., 595., 842.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages = vec![page_box; 134];
            doc.labels = preface_labels;
            viewer.zoom_to(Zoom::Manual(1.0), viewer.centre());
            viewer.jump(18);
            cx.notify();
        });
    });

    let snapshot = |cx: &mut gpui::VisualTestContext| -> Vec<(&'static str, Bounds<Pixels>)> {
        cx.update(|window, cx| {
            view.update(cx, |viewer, _| viewer.buttons.clear());
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let ids = [
            "icon-button:first-page",
            "previous-page",
            "page-navigation",
            "next-page",
            "icon-button:last-page",
            "page-zoom-separator",
            "zoom-out",
            "actual-size",
            "zoom-in",
        ];
        ids.into_iter()
            .map(|id| {
                (
                    id,
                    cx.debug_bounds(id)
                        .unwrap_or_else(|| panic!("missing {id}")),
                )
            })
            .collect()
    };

    let at_preface = snapshot(cx);
    let find = |list: &[(&'static str, Bounds<Pixels>)], id: &str| {
        list.iter().find(|(k, _)| *k == id).unwrap().1
    };
    let sep = find(&at_preface, "page-zoom-separator");
    assert!(
        find(&at_preface, "icon-button:last-page").right() <= sep.left() + px(0.5)
            && sep.right() <= find(&at_preface, "zoom-out").left() + px(0.5),
        "thin vertical separator must sit between page group and zoom group"
    );

    // Turning from Roman preface ("xviii (18)") to body ("1 (19)") to last ("116 (134)")
    // and zooming from 50% to 6400% must leave every button in the exact same position.
    for (page, zoom) in [
        (19usize, Zoom::Manual(1.0)),
        (134, Zoom::Manual(1.0)),
        (1, Zoom::Manual(0.5)),
        (18, Zoom::Manual(64.0)),
    ] {
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.zoom_to(zoom, viewer.centre());
                viewer.jump(page);
                cx.notify();
            });
        });
        let now = snapshot(cx);
        assert_eq!(
            now, at_preface,
            "page and zoom buttons must not move at page={page} zoom={zoom:?}"
        );
    }

    // Opening the inline page editor must also keep navigation buttons stationary.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let target = viewer.document.as_ref().map(|d| d.id);
            viewer.dispatch(
                Action::Reader(Command::PageNavigation),
                Origin::Toolbar,
                target,
                window,
                cx,
            );
        });
    });
    let while_editing = snapshot(cx);
    assert_eq!(
        while_editing, at_preface,
        "editing the page number must not shift adjacent buttons"
    );

    // Cancel editing and verify an overlong printed label caps its width around 14 chars
    // rather than expanding indefinitely.
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.cancel_page_editor(super::FocusReturn::Page, window, cx);
            let doc = viewer.document.as_mut().unwrap();
            doc.labels = PageLabels::from_ranges(
                &[LabelRange {
                    start_page: 1,
                    style: Some("D".into()),
                    prefix: "Appendix Section Folio ".into(),
                    start_number: 1,
                }],
                134,
            );
            viewer.jump(18);
            cx.notify();
        });
    });
    let long_snap = snapshot(cx);
    let long_width = f32::from(find(&long_snap, "page-navigation").size.width);
    let uncapped = cx.update(|window, _| {
        tabular_text_width("Appendix Section Folio 18 (18) / 134", 1.0, window)
    });
    assert!(
        long_width < uncapped,
        "very long printed label must cap width instead of growing to {uncapped}: got {long_width}"
    );
    let _ = std::fs::remove_dir_all(dir);
}
