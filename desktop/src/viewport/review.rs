//! The text review panel (A25, `toggle-text-review`), after Electron's `WorkspaceTextReview.vue`: the
//! current page's text beside the page, one editable paragraph per paragraph of its regions and table
//! cells. Edits are a draft of the document's for copying and DOCX; word-for-word corrections can be
//! applied to the OCR layer, as one undoable change of the document. Closing the document discards
//! drafts that were not applied.
//!
//! Its tools are reachable by pointer and keyboard (Left/Right across the header tools when the
//! panel owns focus, Tab/Shift+Tab between paragraphs, Escape clearing active paragraph or returning
//! focus to the page). Copy and Apply feedback routes to the workspace toast stack without shifting
//! the paragraph list.
use super::Viewer;
use crate::{
    field::Field,
    ocr::{
        catalog::{self, Read},
        layout::{Direction, Kind},
        review::{self, Choice, Draft, Page, ReviewRegion},
    },
    shell::{
        settings::Settings,
        theme::{KeyboardControl as _, Theme},
    },
    ui::{self, tokens},
};
use gpui::{
    AnyElement, App, Bounds, BoxShadow, ClickEvent, ClipboardItem, Context, Entity, FocusHandle,
    Focusable, FontWeight, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels,
    Role, SharedString, Subscription, Task, Window, canvas, div, prelude::*, px, rgba, svg,
};
use std::{cell::Cell, path::PathBuf, rc::Rc};

pub(crate) const REVIEW_WIDTH_DEFAULT: f32 = 400.0;
pub(crate) const REVIEW_WIDTH_MIN: f32 = 280.0;
pub(crate) const REVIEW_WIDTH_MAX: f32 = 720.0;
const REVIEW_MIN_VIEWER_WIDTH: f32 = 200.0;
const REVIEW_MIN_NARROW_WIDTH: f32 = 120.0;
const REVIEW_SASH_WIDTH: f32 = tokens::EDITOR_SASH_WIDTH;
const REVIEW_BREAKPOINT_MEDIUM: f32 = 640.0; // Stable's 40rem
const REVIEW_BREAKPOINT_NARROW: f32 = 448.0; // Stable's 28rem
const REVIEW_BODY_PADDING_X: f32 = tokens::SPACE_12XL;
const REVIEW_PARAGRAPH_CHROME_X: f32 = 2.0 * tokens::SPACE_MD + 2.0 + 12.0;
const REVIEW_CELL_CHROME_X: f32 = 2.0 * tokens::SPACE_SM + 2.0 * tokens::SPACE_MD + 2.0 + 12.0;
const REVIEW_REGION_COL_MIN_WIDTH: f32 = 192.0; // Stable's 12rem
const REVIEW_TABLE_COL_MIN_WIDTH: f32 = 96.0; // Stable's 6rem
const REVIEW_DIRECTION_WIDTH: f32 = 124.0;
const REVIEW_KEYBOARD_STEP: f32 = 16.0;
const REVIEW_KEYBOARD_STEP_LARGE: f32 = 32.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
    Previous,
    Next,
    Direction,
    Undo,
    Redo,
    Reset,
    Copy,
    Apply,
    ExportDocx,
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum CopyMode {
    Paragraph,
    Lines,
    Paragraphs,
    Formatted,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ReviewToast {
    seq: u64,
    key: &'static str,
    error: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct TableCellPlacement {
    group_index: usize,
    /// 1-based CSS grid line bounds (visual, mirrored for RTL).
    col_start: i16,
    col_end: i16,
    row_start: i16,
    row_end: i16,
    cell_width: f32,
}

#[derive(Clone, Debug, PartialEq)]
struct TableGridGeometry {
    columns: usize,
    rows: usize,
    col_width: f32,
    total_width: f32,
    scrolls_horizontally: bool,
    cells: Vec<TableCellPlacement>,
}

enum State {
    Loading,
    Ready {
        /// Shared with every paragraph's observer: a page's text and layout are large.
        page: Rc<Page>,
        fields: Vec<Entity<Field>>,
    },
    Empty,
    Unavailable,
}

pub(super) struct Review {
    open: bool,
    /// User-chosen panel width before pane-width clamping; preserved across toggle/reopen.
    width: f32,
    /// Last measured width of the parent viewer body, for pane-bounded clamping.
    pane_width: f32,
    /// Active drag state: `(pointer_start_x, width_at_drag_start)`.
    dragging: Option<(Pixels, f32)>,
    /// Effective panel width last applied to `Field`s so resize reflow runs only on change.
    laid_out_width: f32,
    /// The page, document generation and bytes the state was read from.
    key: Option<(usize, u64, PathBuf)>,
    state: State,
    focus: Option<FocusHandle>,
    tool: usize,
    active: Option<usize>,
    /// Transient toast routed to `Viewer::collect_toasts` (no inline layout shift).
    toast: Option<ReviewToast>,
    toast_seq: u64,
    applying: bool,
    /// The page whose corrections were applied, to carry its paragraph directions to the new reading.
    applied: Option<Rc<Page>>,
    direction_select: Option<Entity<ui::Select<Choice>>>,
    _direction_sub: Option<Subscription>,
    /// `(language_index, auto_direction_hint, selected_choice)` last synced into `direction_select`.
    direction_sync: Option<(usize, Option<Direction>, Choice)>,
    copy_menu: Option<(Entity<ui::Menu<CopyMode>>, Subscription)>,
    copy_button_bounds: Rc<Cell<Bounds<Pixels>>>,
    _load: Option<Task<()>>,
    _changes: Vec<Subscription>,
}

impl Default for Review {
    fn default() -> Self {
        Self {
            open: false,
            width: REVIEW_WIDTH_DEFAULT,
            pane_width: 0.0,
            dragging: None,
            laid_out_width: 0.0,
            key: None,
            state: State::Loading,
            focus: None,
            tool: 0,
            active: None,
            toast: None,
            toast_seq: 0,
            applying: false,
            applied: None,
            direction_select: None,
            _direction_sub: None,
            direction_sync: None,
            copy_menu: None,
            copy_button_bounds: Rc::new(Cell::new(Bounds::default())),
            _load: None,
            _changes: Vec::new(),
        }
    }
}

fn text(cx: &App, key: &'static str) -> String {
    cx.global::<Settings>().active.strings.text(key).to_owned()
}

/// Clamps the text-review panel width to `REVIEW_WIDTH_MIN..=REVIEW_WIDTH_MAX` while keeping
/// enough room for the document canvas so narrow windows never clip.
pub(crate) fn clamp_review_width(requested: f32, pane_width: f32) -> f32 {
    let clamped = requested.clamp(REVIEW_WIDTH_MIN, REVIEW_WIDTH_MAX);
    if pane_width <= 0.0 {
        return clamped;
    }
    let max_with_viewer =
        (pane_width - REVIEW_MIN_VIEWER_WIDTH - REVIEW_SASH_WIDTH).min(REVIEW_WIDTH_MAX);
    if max_with_viewer >= REVIEW_WIDTH_MIN {
        clamped.clamp(REVIEW_WIDTH_MIN, max_with_viewer)
    } else {
        let half_pane = ((pane_width - REVIEW_SASH_WIDTH) * 0.5).max(REVIEW_MIN_NARROW_WIDTH);
        let hard_max = (pane_width - REVIEW_SASH_WIDTH).max(REVIEW_MIN_NARROW_WIDTH);
        clamped.min(half_pane).min(hard_max)
    }
}

fn non_table_grid_columns(group_count: usize, content_width: f32) -> usize {
    if group_count <= 1 {
        return 1;
    }
    let gap = tokens::SPACE_9XL;
    let fit = ((content_width + gap) / (REVIEW_REGION_COL_MIN_WIDTH + gap)).floor() as usize;
    fit.clamp(1, group_count)
}

fn table_grid_geometry(region: &ReviewRegion, available_width: f32) -> TableGridGeometry {
    let mut columns = region.columns.max(1);
    let mut rows = 1usize;
    for group in &region.groups {
        if let Some(cell) = &group.cell {
            let col_span = cell.col_span.max(1) as usize;
            let row_span = cell.row_span.max(1) as usize;
            columns = columns.max(cell.col as usize + col_span);
            rows = rows.max(cell.row as usize + row_span);
        }
    }
    let gap = tokens::HAIRLINE_HEIGHT;
    let inner_avail = (available_width - 2.0).max(REVIEW_TABLE_COL_MIN_WIDTH);
    let col_width = ((inner_avail - columns.saturating_sub(1) as f32 * gap) / columns as f32)
        .max(REVIEW_TABLE_COL_MIN_WIDTH);
    let total_width = columns as f32 * col_width + columns.saturating_sub(1) as f32 * gap;
    let scrolls_horizontally = total_width > inner_avail + 0.5;
    let mut cells = Vec::with_capacity(region.groups.len());
    for (group_index, group) in region.groups.iter().enumerate() {
        let (col, row, col_span, row_span) = match &group.cell {
            Some(cell) => (
                cell.col as usize,
                cell.row as usize,
                cell.col_span.max(1) as usize,
                cell.row_span.max(1) as usize,
            ),
            None => (group_index % columns, group_index / columns, 1, 1),
        };
        rows = rows.max(row + row_span);
        let visual_col = if region.direction == Direction::Rtl {
            columns.saturating_sub(col + col_span)
        } else {
            col
        };
        let cell_width = col_span as f32 * col_width + col_span.saturating_sub(1) as f32 * gap;
        cells.push(TableCellPlacement {
            group_index,
            col_start: (visual_col + 1) as i16,
            col_end: (visual_col + col_span + 1) as i16,
            row_start: (row + 1) as i16,
            row_end: (row + row_span + 1) as i16,
            cell_width,
        });
    }
    TableGridGeometry {
        columns,
        rows,
        col_width,
        total_width,
        scrolls_horizontally,
        cells,
    }
}

fn paragraph_field_widths(draft: &Draft, panel_width: f32) -> Vec<f32> {
    let content_width = (panel_width - 2.0 * REVIEW_BODY_PADDING_X).max(120.0);
    let default_width = (content_width - REVIEW_PARAGRAPH_CHROME_X).max(60.0);
    let mut widths = vec![default_width; draft.paragraphs.len()];
    for region in &draft.regions {
        if region.kind == Some(Kind::Table) {
            let grid = table_grid_geometry(region, content_width);
            for placement in &grid.cells {
                let field_w = (placement.cell_width - REVIEW_CELL_CHROME_X).max(48.0);
                for &id in &region.groups[placement.group_index].paragraphs {
                    if let Some(slot) = widths.get_mut(id) {
                        *slot = field_w;
                    }
                }
            }
        } else {
            let cols = non_table_grid_columns(region.groups.len(), content_width);
            let gap = tokens::SPACE_9XL;
            let col_w =
                ((content_width - cols.saturating_sub(1) as f32 * gap) / cols as f32).max(120.0);
            let field_w = (col_w - REVIEW_PARAGRAPH_CHROME_X).max(60.0);
            for group in &region.groups {
                for &id in &group.paragraphs {
                    if let Some(slot) = widths.get_mut(id) {
                        *slot = field_w;
                    }
                }
            }
        }
    }
    widths
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Stable's `formattedReviewText`: `<h2 dir="...">` for headings and `<p dir="...">` otherwise.
fn formatted_review_html(paragraphs: &[review::Paragraph]) -> String {
    let mut out = String::new();
    for paragraph in paragraphs {
        let tag = if paragraph.kind == Some(Kind::Heading) {
            "h2"
        } else {
            "p"
        };
        let dir = match review::direction_of(paragraph) {
            Direction::Rtl => "rtl",
            Direction::Ltr => "ltr",
        };
        let joined = review::join_lines(&paragraph.text);
        out.push('<');
        out.push_str(tag);
        out.push_str(" dir=\"");
        out.push_str(dir);
        out.push_str("\">");
        out.push_str(&escape_html(&joined));
        out.push_str("</");
        out.push_str(tag);
        out.push('>');
    }
    out
}

fn clipboard_item_for_copy(
    page: &Page,
    paragraphs: &[review::Paragraph],
    active: Option<usize>,
    mode: CopyMode,
) -> Option<ClipboardItem> {
    match mode {
        CopyMode::Paragraph => {
            let paragraph = active.and_then(|i| paragraphs.get(i))?;
            Some(ClipboardItem::new_string(review::join_lines(
                &paragraph.text,
            )))
        }
        CopyMode::Lines => Some(ClipboardItem::new_string(review::lines(page, paragraphs))),
        CopyMode::Paragraphs => {
            let joined = paragraphs
                .iter()
                .map(|p| review::join_lines(&p.text))
                .collect::<Vec<_>>()
                .join("\n\n");
            Some(ClipboardItem::new_string(joined))
        }
        CopyMode::Formatted => {
            let plain = paragraphs
                .iter()
                .map(|p| review::join_lines(&p.text))
                .collect::<Vec<_>>()
                .join("\n\n");
            let html = formatted_review_html(paragraphs);
            // GPUI's ClipboardItem carries plain text plus optional metadata (no text/html MIME
            // slot); plain text pastes cleanly everywhere and metadata preserves Stable's HTML.
            Some(ClipboardItem::new_string_with_metadata(plain, html))
        }
    }
}

fn direction_options(cx: &App, auto_direction: Option<Direction>) -> Vec<ui::SelectOption<Choice>> {
    let auto_label = match auto_direction {
        Some(Direction::Rtl) => format!("{} · RTL", text(cx, "textReview.auto")),
        Some(Direction::Ltr) => format!("{} · LTR", text(cx, "textReview.auto")),
        None => text(cx, "textReview.auto"),
    };
    vec![
        ui::SelectOption::new(Choice::Auto, auto_label),
        ui::SelectOption::new(Choice::Ltr, "LTR"),
        ui::SelectOption::new(Choice::Rtl, "RTL"),
    ]
}

fn copy_menu_entries(cx: &App, has_active: bool) -> Vec<ui::MenuEntry<CopyMode>> {
    vec![
        ui::MenuItem::new(CopyMode::Paragraph, text(cx, "textReview.copyParagraph"))
            .disabled(!has_active)
            .into(),
        ui::MenuItem::new(CopyMode::Lines, text(cx, "textReview.lines")).into(),
        ui::MenuItem::new(CopyMode::Paragraphs, text(cx, "textReview.paragraphs")).into(),
        ui::MenuItem::new(CopyMode::Formatted, text(cx, "textReview.formatted")).into(),
    ]
}

fn keyboard_focus_ring(theme: Theme) -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(0.), theme.primary)
            .spread_radius(px(2.))
            .inset(),
    ]
}

impl Viewer {
    pub(super) fn review_open(&self) -> bool {
        self.review.open
    }

    pub(super) fn review_applying(&self) -> bool {
        self.review.applying
    }

    pub(super) fn review_dragging(&self) -> bool {
        self.review.dragging.is_some()
    }

    pub(super) fn review_effective_width(&self) -> f32 {
        clamp_review_width(self.review.width, self.review.pane_width)
    }

    pub(super) fn sync_review_pane_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if width <= 0.0 || (self.review.pane_width - width).abs() < 1.0 {
            return;
        }
        let old_effective = self.review_effective_width();
        self.review.pane_width = width;
        if self.review.open {
            let new_effective = self.review_effective_width();
            if (old_effective - new_effective).abs() >= 0.5 {
                let entity = cx.entity();
                cx.defer(move |cx| {
                    entity.update(cx, |viewer, cx| {
                        viewer.sync_review_field_widths(cx);
                        cx.notify();
                    });
                });
            }
        }
    }

    pub(super) fn move_review_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((start_x, start_width)) = self.review.dragging else {
            return;
        };
        if !event.dragging() {
            self.finish_review_drag(cx);
            return;
        }
        let delta = f32::from(start_x - event.position.x);
        let next = clamp_review_width(start_width + delta, self.review.pane_width);
        if (self.review.width - next).abs() >= 0.5 {
            self.review.width = next;
            self.sync_review_field_widths(cx);
            cx.notify();
        }
    }

    pub(super) fn finish_review_drag(&mut self, cx: &mut Context<Self>) {
        if self.review.dragging.take().is_some() {
            self.review.width = self.review_effective_width().round();
            self.sync_review_field_widths(cx);
            cx.notify();
        }
    }

    pub(super) fn review_menu_layer(&self, cx: &App) -> Option<AnyElement> {
        let (menu, _) = self.review.copy_menu.as_ref()?;
        ui::menu_layer(menu, cx)
    }

    /// Emits transient Copy / Apply feedback into the workspace toast stack (no inline layout shift).
    pub(super) fn review_toast(
        &self,
        tab_id: &str,
        viewer: &Entity<Viewer>,
        cx: &App,
    ) -> Option<ui::ToastItem> {
        let toast = self.review.toast?;
        let title = text(cx, toast.key);
        let seq = toast.seq;
        let dismiss_viewer = viewer.downgrade();
        let expire_viewer = viewer.downgrade();
        let mut item = ui::ToastItem::new(
            format!("review-toast-{tab_id}-{seq}"),
            if toast.error {
                ui::ToastTone::Error
            } else {
                ui::ToastTone::Success
            },
            title.clone(),
        )
        .lifetime(if toast.error {
            ui::ToastLifetime::Failure
        } else {
            ui::ToastLifetime::Default
        })
        .on_dismiss(move |_, cx| {
            let _ = dismiss_viewer.update(cx, |viewer, cx| {
                if viewer.review.toast.is_some_and(|t| t.seq == seq) {
                    viewer.review.toast = None;
                    cx.notify();
                }
            });
        })
        .on_expire(move |cx| {
            let _ = expire_viewer.update(cx, |viewer, cx| {
                if viewer.review.toast.is_some_and(|t| t.seq == seq) {
                    viewer.review.toast = None;
                    cx.notify();
                }
            });
        });
        if toast.error {
            item = item.copy_text(title);
        }
        Some(item)
    }

    fn push_review_toast(&mut self, key: &'static str, error: bool) {
        self.review.toast_seq = self.review.toast_seq.wrapping_add(1).max(1);
        self.review.toast = Some(ReviewToast {
            seq: self.review.toast_seq,
            key,
            error,
        });
    }

    pub(super) fn toggle_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.review.open = !self.review.open;
        if self.review.open {
            let focus = self
                .review
                .focus
                .get_or_insert_with(|| cx.focus_handle())
                .clone();
            self.review.key = None;
            self.ensure_direction_select(cx);
            self.refresh_review(cx);
            window.focus(&focus, cx);
        } else {
            if let Some((menu, _)) = self.review.copy_menu.take() {
                menu.update(cx, |menu, cx| menu.close(window, cx));
            }
            let width = self.review.width;
            let pane_width = self.review.pane_width;
            let toast = self.review.toast;
            let toast_seq = self.review.toast_seq;
            self.review = Review {
                width,
                pane_width,
                toast,
                toast_seq,
                ..Review::default()
            };
            window.focus(&self.focus, cx);
        }
        self.record(serde_json::json!({"event": "text-review", "open": self.review.open}));
        cx.notify();
    }

    /// Reads the page again when the page shown, the document's bytes or its file changed.
    pub(super) fn refresh_review(&mut self, cx: &mut Context<Self>) {
        if !self.review.open {
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (generation, path) = {
            let document = shared.read(cx);
            (document.generation, document.view_path())
        };
        let key = (self.page, generation, path.clone());
        if self.review.key.as_ref() == Some(&key) {
            return;
        }
        self.review.key = Some(key);
        self.review.state = State::Loading;
        self.review.active = None;
        self.review._changes.clear();
        self.sync_direction_select(cx);
        let number = self.page as u32;
        let read = cx
            .background_executor()
            .spawn(async move { catalog::read_page(&path, number) });
        self.review._load = Some(cx.spawn(async move |viewer, cx| {
            let read = read.await;
            let _ = viewer.update(cx, |viewer, cx| viewer.review_read(read, cx));
        }));
    }

    fn review_read(&mut self, read: Result<Read, crate::engine::Error>, cx: &mut Context<Self>) {
        self.review.state = match read {
            Ok(Read::Page(page)) => {
                if let (Some(applied), Some(shared)) =
                    (self.review.applied.take(), self.shared().cloned())
                {
                    shared.update(cx, |document, _| {
                        document.review.committed(&applied, Some(&page))
                    });
                }
                let page = Rc::new(page);
                let fields = self.review_fields(&page, cx);
                State::Ready { page, fields }
            }
            Ok(Read::Empty) => State::Empty,
            Ok(Read::Unavailable) | Err(_) => State::Unavailable,
        };
        self.sync_direction_select(cx);
        self.record(
            serde_json::json!({"event": "text-review-page", "page": self.page,
            "ready": matches!(self.review.state, State::Ready { .. })}),
        );
        cx.notify();
    }

    fn review_draft(&self, page: &Page, cx: &App) -> Draft {
        self.shared().map_or_else(
            || Draft::new(page),
            |shared| shared.read(cx).review.get(page),
        )
    }

    fn ensure_direction_select(&mut self, cx: &mut Context<Self>) -> Entity<ui::Select<Choice>> {
        if let Some(select) = &self.review.direction_select {
            return select.clone();
        }
        let select = ui::Select::new(direction_options(cx, None), Some(Choice::Auto), cx);
        let sub = cx.subscribe(
            &select,
            |viewer, _, ui::SelectChanged(choice): &ui::SelectChanged<Choice>, cx| {
                viewer.apply_review_direction(*choice, cx);
            },
        );
        self.review.direction_select = Some(select.clone());
        self.review._direction_sub = Some(sub);
        self.review.direction_sync = None;
        select
    }

    fn sync_direction_select(&mut self, cx: &mut Context<Self>) {
        let Some(select) = self.review.direction_select.clone() else {
            return;
        };
        let language = cx.global::<Settings>().active.strings.language;
        let (auto_dir, selected_choice) = match &self.review.state {
            State::Ready { page, .. } => {
                let draft = self.review_draft(page, cx);
                match self.review.active.and_then(|i| draft.paragraphs.get(i)) {
                    Some(paragraph) => {
                        let auto_dir = if review::paragraph_rtl(&paragraph.text, false) {
                            Direction::Rtl
                        } else {
                            Direction::Ltr
                        };
                        (Some(auto_dir), paragraph.direction)
                    }
                    None => (None, Choice::Auto),
                }
            }
            _ => (None, Choice::Auto),
        };
        let key = (language, auto_dir, selected_choice);
        if self.review.direction_sync == Some(key) {
            return;
        }
        let options_changed = self
            .review
            .direction_sync
            .is_none_or(|(lang, dir, _)| lang != language || dir != auto_dir);
        self.review.direction_sync = Some(key);
        let options = options_changed.then(|| direction_options(cx, auto_dir));
        select.update(cx, |select, cx| {
            if let Some(options) = options {
                select.set_options(options, cx);
            }
            select.set_selected(Some(selected_choice), cx);
        });
    }

    fn apply_review_direction(&mut self, choice: Choice, cx: &mut Context<Self>) {
        let State::Ready { page, fields } = &self.review.state else {
            return;
        };
        let Some(index) = self.review.active else {
            return;
        };
        let page = page.clone();
        let field = fields.get(index).cloned();
        self.review_edit(&page, cx, |draft| {
            if let Some(paragraph) = draft.paragraphs.get(index) {
                let text = paragraph.text.clone();
                draft.edit(index, text, choice);
            }
        });
        if let Some(field) = field {
            let draft = self.review_draft(&page, cx);
            if let Some(paragraph) = draft.paragraphs.get(index) {
                let next_dir = match review::direction_of(paragraph) {
                    Direction::Rtl => crate::text_layout::BaseDirection::Rtl,
                    Direction::Ltr => crate::text_layout::BaseDirection::Ltr,
                };
                field.update(cx, |f, cx| {
                    if f.direction != next_dir {
                        f.direction = next_dir;
                        let w = f.width;
                        f.set_composer_width(w + 1.0);
                        f.set_composer_width(w);
                        cx.notify();
                    }
                });
            }
        }
        self.sync_direction_select(cx);
        cx.notify();
    }

    fn clear_review_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.review.active.is_none() {
            return;
        }
        self.review.active = None;
        if let Some(select) = self.review.direction_select.clone() {
            select.update(cx, |select, cx| select.close(false, window, cx));
        }
        if self.review_typing(window, cx)
            && let Some(focus) = self.review.focus.clone()
        {
            window.focus(&focus, cx);
        }
        self.sync_direction_select(cx);
        cx.notify();
    }

    fn sync_review_field_widths(&mut self, cx: &mut Context<Self>) {
        let effective = self.review_effective_width();
        if (self.review.laid_out_width - effective).abs() < 0.5 {
            return;
        }
        let State::Ready { page, fields } = &self.review.state else {
            return;
        };
        let page = page.clone();
        let fields = fields.clone();
        let draft = self.review_draft(&page, cx);
        let widths = paragraph_field_widths(&draft, effective);
        self.review.laid_out_width = effective;
        for (field, width) in fields.iter().zip(widths) {
            field.update(cx, |f, _cx| {
                f.set_composer_width(width);
            });
        }
    }

    /// One field per paragraph, holding the draft's text; each edit goes to the document's draft.
    fn review_fields(&mut self, page: &Rc<Page>, cx: &mut Context<Self>) -> Vec<Entity<Field>> {
        let draft = self.review_draft(page, cx);
        let effective = self.review_effective_width();
        let widths = paragraph_field_widths(&draft, effective);
        self.review.laid_out_width = effective;
        self.review._changes.clear();
        let strings = cx.global::<Settings>().active.strings.clone();
        draft
            .paragraphs
            .iter()
            .enumerate()
            .map(|(idx, paragraph)| {
                let label = crate::ocr::session::fill(
                    strings.text("textReview.paragraph"),
                    &[("number", (paragraph.id + 1).to_string())],
                );
                let text = paragraph.text.clone();
                let width = widths.get(idx).copied().unwrap_or(effective - 40.0);
                let field = cx.new(|cx| {
                    let mut field = Field::paragraph(&text, label, width, cx);
                    field.direction = match review::direction_of(paragraph) {
                        Direction::Rtl => crate::text_layout::BaseDirection::Rtl,
                        Direction::Ltr => crate::text_layout::BaseDirection::Ltr,
                    };
                    field
                });
                let index = paragraph.id;
                let page = page.clone();
                self.review
                    ._changes
                    .push(cx.observe(&field, move |viewer, field, cx| {
                        let text = field.read(cx).text().to_owned();
                        let changed = viewer
                            .review_draft(&page, cx)
                            .paragraphs
                            .get(index)
                            .is_some_and(|p| p.text != text);
                        if !changed {
                            return;
                        }
                        viewer.review.active = Some(index);
                        viewer.review_edit(&page, cx, |draft| {
                            let direction = draft.paragraphs[index].direction;
                            draft.edit(index, text, direction);
                        });
                    }));
                field
            })
            .collect()
    }

    fn review_edit(
        &mut self,
        page: &Page,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Draft),
    ) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        shared.update(cx, |document, _| {
            let mut draft = document.review.get(page);
            change(&mut draft);
            document.review.put(page, draft);
        });
        self.sync_direction_select(cx);
        cx.notify();
    }

    fn review_locked(&self, cx: &App) -> bool {
        self.review.applying
            || self.shared().is_some_and(|s| {
                let d = s.read(cx);
                d.saving || d.correcting || d.ocr.active()
            })
    }

    fn review_tools(&self, cx: &App) -> Vec<(Tool, bool)> {
        let State::Ready { page, .. } = &self.review.state else {
            return vec![
                (Tool::Previous, self.page > 1),
                (Tool::Next, self.page < self.pages().len()),
                (Tool::Close, true),
            ];
        };
        let draft = self.review_draft(page, cx);
        let active = self.review.active.and_then(|i| draft.paragraphs.get(i));
        let total = self.pages().len();
        let locked = self.review_locked(cx);
        let mut tools = vec![
            (Tool::Previous, self.page > 1),
            (Tool::Next, self.page < total),
        ];
        if !draft.paragraphs.is_empty() {
            tools.push((Tool::Direction, active.is_some()));
            tools.push((Tool::Undo, !draft.undo.is_empty()));
            tools.push((Tool::Redo, !draft.redo.is_empty()));
            tools.push((
                Tool::Reset,
                active.is_some_and(|p| p.text != p.source || p.direction != Choice::Auto),
            ));
            tools.push((Tool::Copy, true));
            if review::correction(page, &draft.paragraphs).is_some() {
                tools.push((Tool::Apply, !locked));
            }
            tools.push((Tool::ExportDocx, !locked && !self.exporting()));
        }
        tools.push((Tool::Close, true));
        tools
    }

    fn open_review_copy_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Ready { page, .. } = &self.review.state else {
            return;
        };
        let draft = self.review_draft(page, cx);
        if draft.paragraphs.is_empty() {
            return;
        }
        let has_active = self
            .review
            .active
            .and_then(|i| draft.paragraphs.get(i))
            .is_some();
        let entries = copy_menu_entries(cx, has_active);
        let bounds = self.review.copy_button_bounds.get();
        let anchor = if f32::from(bounds.size.width) > 0.0 && f32::from(bounds.size.height) > 0.0 {
            ui::MenuAnchor::BelowEnd(bounds)
        } else {
            ui::MenuAnchor::Point(window.mouse_position())
        };
        let menu = match &self.review.copy_menu {
            Some((menu, _)) => menu.clone(),
            None => {
                let menu = ui::Menu::new(cx);
                let sub = cx.subscribe(
                    &menu,
                    |viewer, _, ui::MenuChosen(mode): &ui::MenuChosen<CopyMode>, cx| {
                        viewer.review_copy(*mode, cx);
                    },
                );
                self.review.copy_menu = Some((menu.clone(), sub));
                menu
            }
        };
        let label = text(cx, "menu.copy");
        menu.update(cx, |menu, cx| {
            menu.open(
                label,
                entries,
                anchor,
                tokens::CONTEXT_MENU_PREFERRED_WIDTH,
                window,
                cx,
            );
        });
        cx.notify();
    }

    fn review_copy(&mut self, mode: CopyMode, cx: &mut Context<Self>) {
        let State::Ready { page, .. } = &self.review.state else {
            return;
        };
        let page = page.clone();
        let draft = self.review_draft(&page, cx);
        let Some(item) =
            clipboard_item_for_copy(&page, &draft.paragraphs, self.review.active, mode)
        else {
            return;
        };
        cx.write_to_clipboard(item);
        self.push_review_toast("errors.runtime.copied", false);
        self.input("review", serde_json::json!({"copy": format!("{mode:?}")}));
        cx.notify();
    }

    fn review_activate(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        self.input("review", serde_json::json!({"tool": format!("{tool:?}")}));
        match tool {
            Tool::Previous if self.page > 1 => {
                self.jump(self.page - 1);
                cx.notify();
                return;
            }
            Tool::Next if self.page < self.pages().len() => {
                self.jump(self.page + 1);
                cx.notify();
                return;
            }
            Tool::Close => {
                self.toggle_review(window, cx);
                return;
            }
            _ => {}
        }
        let State::Ready { page, .. } = &self.review.state else {
            return;
        };
        let page = page.clone();
        let active = self.review.active;
        match tool {
            Tool::Direction => {
                if active.is_some() {
                    let select = self.ensure_direction_select(cx);
                    self.sync_direction_select(cx);
                    select.update(cx, |select, cx| select.toggle(window, cx));
                }
            }
            Tool::Reset | Tool::Undo | Tool::Redo => {
                // A click can leave focus in a paragraph whose field we are
                // about to replace. Keep keyboard commands on the tool row.
                if self.review_typing(window, cx)
                    && let Some(focus) = &self.review.focus
                {
                    window.focus(focus, cx);
                }
                self.review_edit(&page, cx, |draft| match tool {
                    Tool::Reset => {
                        if let Some(i) = active
                            && let Some(paragraph) = draft.paragraphs.get(i)
                        {
                            let source = paragraph.source.clone();
                            draft.edit(i, source, Choice::Auto);
                        }
                    }
                    _ => draft.step(tool == Tool::Undo),
                });
                let fields = self.review_fields(&page, cx);
                self.review.active = active;
                self.review.state = State::Ready { page, fields };
                self.sync_direction_select(cx);
            }
            Tool::Copy => self.open_review_copy_menu(window, cx),
            Tool::Apply => self.review_apply(page, cx),
            Tool::ExportDocx => self.open_output(
                crate::shell::commands::Action::Reader(crate::shell::catalog::Command::ExportDocx),
                window,
                cx,
            ),
            _ => {}
        }
        cx.notify();
    }

    fn review_apply(&mut self, page: Rc<Page>, cx: &mut Context<Self>) {
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let draft = self.review_draft(&page, cx);
        let Some(correction) = review::correction(&page, &draft.paragraphs) else {
            return;
        };
        let Some(task) =
            shared.update(cx, |document, cx| document.apply_correction(correction, cx))
        else {
            return;
        };
        self.review.applying = true;
        cx.spawn(async move |viewer, cx| {
            let result = task.await;
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.review.applying = false;
                match result {
                    Ok(()) => {
                        viewer.review.applied = Some(page);
                        viewer.push_review_toast("textReview.applied", false);
                    }
                    Err(_) => viewer.push_review_toast("textReview.failed", true),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn review_overlay_open(&self, cx: &App) -> bool {
        self.review
            .copy_menu
            .as_ref()
            .is_some_and(|(menu, _)| menu.read(cx).is_open())
            || self
                .review
                .direction_select
                .as_ref()
                .is_some_and(|select| select.read(cx).is_open())
    }

    /// Whether the panel, its controls or one of its paragraphs has the keyboard.
    pub(super) fn review_focused(&self, window: &Window, cx: &App) -> bool {
        self.review.open
            && (self.review_overlay_open(cx)
                || self
                    .review
                    .focus
                    .as_ref()
                    .is_some_and(|f| f.is_focused(window))
                || self
                    .review
                    .direction_select
                    .as_ref()
                    .is_some_and(|s| s.focus_handle(cx).is_focused(window))
                || matches!(&self.review.state, State::Ready { fields, .. }
                    if fields.iter().any(|f| f.focus_handle(cx).is_focused(window))))
    }

    /// Whether a review paragraph has the keyboard: the document's own shortcuts wait.
    pub(super) fn review_typing(&self, window: &Window, cx: &App) -> bool {
        self.review.open
            && matches!(&self.review.state, State::Ready { fields, .. }
                if fields.iter().any(|f| f.focus_handle(cx).is_focused(window)))
    }

    /// Tab, Escape and the tool row's keys. Returns whether the panel took the key.
    pub(super) fn review_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.review_focused(window, cx) || self.review_overlay_open(cx) {
            return false;
        }
        let key = event.keystroke.key.as_str();
        let shift = event.keystroke.modifiers.shift;
        let fields: Vec<Entity<Field>> = match &self.review.state {
            State::Ready { fields, .. } => fields.clone(),
            _ => Vec::new(),
        };
        let in_field = fields
            .iter()
            .position(|f| f.focus_handle(cx).is_focused(window));
        let in_select = self
            .review
            .direction_select
            .as_ref()
            .is_some_and(|s| s.focus_handle(cx).is_focused(window));
        if in_select {
            return false;
        }
        let tools = self.review_tools(cx);
        let focus = self
            .review
            .focus
            .clone()
            .expect("an open panel has a focus");
        match (key, in_field) {
            ("tab", Some(i)) => {
                let next = if shift {
                    i.checked_sub(1)
                } else {
                    Some(i + 1).filter(|n| *n < fields.len())
                };
                match next {
                    Some(n) => {
                        self.review.active = Some(n);
                        self.sync_direction_select(cx);
                        window.focus(&fields[n].focus_handle(cx), cx);
                    }
                    None => window.focus(&focus, cx),
                }
            }
            ("escape", Some(_)) => {
                self.review.active = None;
                self.sync_direction_select(cx);
                window.focus(&focus, cx);
            }
            (_, Some(_)) => return false,
            ("tab", None) if !fields.is_empty() => {
                let n = if shift { fields.len() - 1 } else { 0 };
                self.review.active = Some(n);
                self.sync_direction_select(cx);
                window.focus(&fields[n].focus_handle(cx), cx);
            }
            ("left" | "right", None) if !tools.is_empty() => {
                let len = tools.len();
                self.review.tool = if key == "left" {
                    (self.review.tool + len - 1) % len
                } else {
                    (self.review.tool + 1) % len
                };
            }
            ("enter" | "space", None) if !event.is_held => {
                if let Some((tool, true)) =
                    tools.get(self.review.tool.min(tools.len().saturating_sub(1)))
                {
                    let tool = *tool;
                    self.review_activate(tool, window, cx);
                }
            }
            ("escape", None) => {
                if self.review.active.is_some() {
                    self.clear_review_selection(window, cx);
                } else {
                    window.focus(&self.focus, cx);
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    pub(super) fn review_element(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.review.open {
            return None;
        }
        self.refresh_review(cx);
        let pane_width = self.effective_pane_width(window);
        if pane_width > 0.0 && (self.review.pane_width - pane_width).abs() >= 1.0 {
            self.review.pane_width = pane_width;
        }
        let panel_width = self.review_effective_width();
        self.sync_review_field_widths(cx);
        let direction_select = self.ensure_direction_select(cx);
        self.sync_direction_select(cx);

        let dark = cx.global::<Settings>().active.dark;
        let theme = Theme::new(dark);
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
        let primary_fg: Hsla = rgba(palette.primary_fg).into();
        let primary_hover: Hsla = rgba(palette.primary_hover).into();
        let cell_bg: Hsla = rgba(palette.bg).into();
        let sash_bg: Hsla = rgba(palette.editor_sash_bg).into();
        let sash_hover: Hsla = rgba(palette.editor_sash_bg_hover).into();

        let tools = self.review_tools(cx);
        let focused = self
            .review
            .focus
            .as_ref()
            .is_some_and(|f| f.is_focused(window));
        let selected_tool = focused
            .then(|| {
                tools
                    .get(self.review.tool.min(tools.len().saturating_sub(1)))
                    .map(|(tool, _)| *tool)
            })
            .flatten();

        let total = self.pages().len();
        let caption = {
            let label = self.page_text();
            let physical = crate::ocr::session::fill(
                cx.global::<Settings>()
                    .active
                    .strings
                    .text("common.pdfPage"),
                &[("page", self.page.to_string())],
            );
            if label != self.page.to_string() {
                format!("{label} · {physical}")
            } else {
                physical
            }
        };

        let draft = match &self.review.state {
            State::Ready { page, .. } => Some((page.clone(), self.review_draft(page, cx))),
            _ => None,
        };
        let has_paragraphs = draft
            .as_ref()
            .is_some_and(|(_, draft)| !draft.paragraphs.is_empty());
        let active_paragraph = draft
            .as_ref()
            .and_then(|(_, draft)| self.review.active.and_then(|i| draft.paragraphs.get(i)));
        let locked = self.review_locked(cx);
        let narrow = panel_width < REVIEW_BREAKPOINT_NARROW;
        let medium = panel_width < REVIEW_BREAKPOINT_MEDIUM;
        let title_size = if narrow {
            tokens::TEXT_SIZE_TITLE_MD
        } else {
            tokens::TEXT_SIZE_TITLE_LG
        };
        let xs_btn = px(tokens::CONTROL_HEIGHT_XS);
        let sm_btn = px(tokens::CONTROL_HEIGHT_SM);
        let icon_sm = px(tokens::CONTROL_ICON_SM);
        let highlight_tool = |el: gpui::Div, tool: Tool| {
            el.when(selected_tool == Some(tool), |el| {
                el.rounded(px(tokens::CONTROL_RADIUS))
                    .shadow(keyboard_focus_ring(theme))
            })
        };

        // Title + info button (Track H Popover hook: wrap this `"review-draft-info"` trigger
        // in `ui::Popover` once Track H lands to show `textReview.draft` in a
        // `tokens::REVIEW_POPOVER_MAX_WIDTH` popover body).
        let draft_info_button = div()
            .flex_none()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                ui::IconButton::new("review-draft-info", "ph:info", text(cx, "textReview.draft"))
                    .size(xs_btn)
                    .icon_size(icon_sm)
                    .on_click(|_, _, _| {}),
            );
        let title_cluster = div()
            .flex()
            .items_center()
            .gap(px(tokens::SPACE_SM))
            .min_w_0()
            .child(
                div()
                    .id("review-title")
                    .min_w_0()
                    .truncate()
                    .font_family(ui::display_font(cx))
                    .text_size(px(title_size))
                    .line_height(px((title_size * tokens::LINE_HEIGHT_SNUG).round()))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(theme.strong)
                    .child(text(cx, "textReview.title")),
            )
            .child(draft_info_button);

        let prev_enabled = self.page > 1;
        let next_enabled = self.page < total;
        let page_cluster = div()
            .flex()
            .items_center()
            .gap(px(tokens::SPACE_SM))
            .min_w_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(highlight_tool(
                div().flex_none().child(
                    ui::IconButton::new(
                        "review-previous",
                        "ph:caret-left",
                        text(cx, "pageDropdown.previousPage"),
                    )
                    .size(xs_btn)
                    .icon_size(icon_sm)
                    .disabled(!prev_enabled)
                    .on_click(cx.listener(
                        |viewer, _: &ClickEvent, window, cx| {
                            viewer.review_activate(Tool::Previous, window, cx);
                        },
                    )),
                ),
                Tool::Previous,
            ))
            .child(
                div()
                    .id("review-page-caption")
                    .min_w_0()
                    .truncate()
                    .whitespace_nowrap()
                    .text_size(px(tokens::FONT_SIZE_XS))
                    .text_color(theme.muted)
                    .child(caption),
            )
            .child(highlight_tool(
                div().flex_none().child(
                    ui::IconButton::new(
                        "review-next",
                        "ph:caret-right",
                        text(cx, "pageDropdown.nextPage"),
                    )
                    .size(xs_btn)
                    .icon_size(icon_sm)
                    .disabled(!next_enabled)
                    .on_click(cx.listener(
                        |viewer, _: &ClickEvent, window, cx| {
                            viewer.review_activate(Tool::Next, window, cx);
                        },
                    )),
                ),
                Tool::Next,
            ));

        let title_group = div()
            .flex()
            .flex_wrap()
            .items_center()
            .when(medium, |el| el.justify_between())
            .gap_x(px(tokens::SPACE_3XL))
            .gap_y(px(tokens::SPACE_SM))
            .min_w_0()
            .when(medium, |el| el.flex_1())
            .child(title_cluster)
            .child(page_cluster);

        let close_button = highlight_tool(
            div()
                .flex_none()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    ui::IconButton::new("review-close", "ph:x", text(cx, "common.close"))
                        .size(xs_btn)
                        .icon_size(icon_sm)
                        .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                            viewer.review_activate(Tool::Close, window, cx);
                        })),
                ),
            Tool::Close,
        );

        let tools_row = if has_paragraphs {
            let (_, draft) = draft.as_ref().unwrap();
            let can_undo = !draft.undo.is_empty();
            let can_redo = !draft.redo.is_empty();
            let can_reset =
                active_paragraph.is_some_and(|p| p.text != p.source || p.direction != Choice::Auto);
            let can_export = !locked && !self.exporting();

            let direction_control = highlight_tool(
                div()
                    .w(px(REVIEW_DIRECTION_WIDTH))
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        ui::select(
                            &direction_select,
                            "review-direction",
                            text(cx, "textReview.direction"),
                            cx,
                        )
                        .disabled(active_paragraph.is_none()),
                    ),
                Tool::Direction,
            );

            let undo_button = highlight_tool(
                div()
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        ui::IconButton::new(
                            "review-undo",
                            "ph:arrow-counter-clockwise",
                            text(cx, "toolbar.undo"),
                        )
                        .size(sm_btn)
                        .icon_size(icon_sm)
                        .disabled(!can_undo)
                        .on_click(cx.listener(
                            |viewer, _: &ClickEvent, window, cx| {
                                viewer.review_activate(Tool::Undo, window, cx);
                            },
                        )),
                    ),
                Tool::Undo,
            );

            let redo_button = highlight_tool(
                div()
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        ui::IconButton::new(
                            "review-redo",
                            "ph:arrow-clockwise",
                            text(cx, "toolbar.redo"),
                        )
                        .size(sm_btn)
                        .icon_size(icon_sm)
                        .disabled(!can_redo)
                        .on_click(cx.listener(
                            |viewer, _: &ClickEvent, window, cx| {
                                viewer.review_activate(Tool::Redo, window, cx);
                            },
                        )),
                    ),
                Tool::Redo,
            );

            let reset_label = text(cx, "textReview.reset");
            let mut reset_button = div()
                .id("review-reset")
                .role(Role::Button)
                .aria_label(SharedString::from(reset_label.clone()))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .h(sm_btn)
                .px(px(tokens::SPACE_3XL))
                .rounded(px(tokens::CONTROL_RADIUS))
                .border_1()
                .border_color(gpui::transparent_black())
                .text_size(px(tokens::TEXT_SIZE_BODY_SM))
                .text_color(theme.text)
                .whitespace_nowrap()
                .when(selected_tool == Some(Tool::Reset), |el| {
                    el.shadow(keyboard_focus_ring(theme))
                        .aria_active_descendant()
                })
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .child(reset_label);
            reset_button = if can_reset {
                reset_button
                    .keyboard_control(theme)
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.hover))
                    .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        viewer.review_activate(Tool::Reset, window, cx);
                    }))
            } else {
                reset_button
                    .opacity(tokens::OPACITY_DISABLED)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            };

            let edit_group = div()
                .id("review-tool-group")
                .flex()
                .flex_wrap()
                .items_center()
                .when(narrow, |el| el.w_full().justify_between())
                .gap(px(tokens::SPACE_SM))
                .min_w_0()
                .child(direction_control)
                .child(undo_button)
                .child(redo_button)
                .child(reset_button);

            let copy_bounds = self.review.copy_button_bounds.clone();
            let copy_open = self
                .review
                .copy_menu
                .as_ref()
                .is_some_and(|(m, _)| m.read(cx).is_open());
            let copy_label = text(cx, "menu.copy");
            let copy_button = div()
                .id("review-copy")
                .role(Role::Button)
                .aria_label(SharedString::from(copy_label.clone()))
                .aria_expanded(copy_open)
                .keyboard_control(theme)
                .relative()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(tokens::SPACE_SM))
                .h(sm_btn)
                .px(px(tokens::SPACE_6XL))
                .rounded(px(tokens::CONTROL_RADIUS))
                .bg(theme.chrome)
                .border_1()
                .border_color(if copy_open {
                    theme.primary
                } else {
                    theme.strong_border
                })
                .text_size(px(tokens::TEXT_SIZE_BODY_SM))
                .text_color(theme.text)
                .whitespace_nowrap()
                .cursor_pointer()
                .hover(move |s| s.bg(theme.elevated))
                .when(selected_tool == Some(Tool::Copy), |el| {
                    el.shadow(keyboard_focus_ring(theme))
                        .aria_active_descendant()
                })
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                    viewer.review_activate(Tool::Copy, window, cx);
                }))
                .child(copy_label)
                .child(
                    svg()
                        .path("ph:caret-down")
                        .size(px(tokens::CONTROL_ICON_XS))
                        .flex_none()
                        .text_color(theme.dimmed),
                )
                .child(
                    canvas(move |bounds, _, _| copy_bounds.set(bounds), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                );

            let export_label = text(cx, "toolbar.exportDocx");
            let mut export_button = div()
                .id("review-exportdocx")
                .role(Role::Button)
                .aria_label(SharedString::from(export_label.clone()))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .h(sm_btn)
                .px(px(tokens::SPACE_6XL))
                .rounded(px(tokens::CONTROL_RADIUS))
                .bg(theme.primary)
                .border_1()
                .border_color(theme.primary)
                .text_size(px(tokens::TEXT_SIZE_BODY_SM))
                .font_weight(FontWeight::MEDIUM)
                .text_color(primary_fg)
                .whitespace_nowrap()
                .when(selected_tool == Some(Tool::ExportDocx), |el| {
                    el.shadow(keyboard_focus_ring(theme))
                        .aria_active_descendant()
                })
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .child(export_label);
            export_button = if can_export {
                export_button
                    .keyboard_control(theme)
                    .cursor_pointer()
                    .hover(move |s| s.bg(primary_hover).border_color(primary_hover))
                    .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        viewer.review_activate(Tool::ExportDocx, window, cx);
                    }))
            } else {
                export_button
                    .opacity(tokens::OPACITY_DISABLED)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            };

            let action_group = div()
                .id("review-actions")
                .flex()
                .flex_wrap()
                .items_center()
                .when(narrow, |el| el.w_full().justify_between())
                .when(!narrow, |el| el.ml_auto())
                .gap(px(tokens::SPACE_3XL))
                .min_w_0()
                .child(copy_button)
                .child(export_button);

            Some(
                div()
                    .id("review-tools")
                    .flex()
                    .when(narrow, |el| el.flex_col())
                    .when(!narrow, |el| el.flex_row().flex_wrap().items_center())
                    .flex_1()
                    .min_w_0()
                    .gap(px(tokens::SPACE_3XL))
                    .child(edit_group)
                    .child(action_group),
            )
        } else {
            None
        };

        let header_top = if medium {
            div()
                .flex()
                .flex_col()
                .gap(px(tokens::SPACE_SM))
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(tokens::SPACE_3XL))
                        .w_full()
                        .min_w_0()
                        .child(title_group)
                        .child(close_button),
                )
                .children(tools_row)
        } else {
            div()
                .flex()
                .items_start()
                .gap(px(tokens::SPACE_3XL))
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .flex_wrap()
                        .items_center()
                        .gap_x(px(tokens::SPACE_9XL))
                        .gap_y(px(tokens::SPACE_3XL))
                        .min_w_0()
                        .child(title_group)
                        .children(tools_row),
                )
                .child(close_button)
        };

        let apply_or_note: Option<AnyElement> = if let Some((page, draft)) = &draft
            && !draft.paragraphs.is_empty()
        {
            if review::correction(page, &draft.paragraphs).is_some() {
                let apply_label = text(cx, "textReview.apply");
                let mut apply_button = div()
                    .id("review-apply")
                    .role(Role::Button)
                    .aria_label(SharedString::from(apply_label.clone()))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(sm_btn)
                    .px(px(tokens::SPACE_6XL))
                    .rounded(px(tokens::CONTROL_RADIUS))
                    .bg(theme.chrome)
                    .border_1()
                    .border_color(theme.strong_border)
                    .text_size(px(tokens::TEXT_SIZE_BODY_SM))
                    .text_color(theme.text)
                    .whitespace_nowrap()
                    .when(selected_tool == Some(Tool::Apply), |el| {
                        el.shadow(keyboard_focus_ring(theme))
                            .aria_active_descendant()
                    })
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .child(apply_label);
                apply_button = if !locked {
                    apply_button
                        .keyboard_control(theme)
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.elevated))
                        .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                            viewer.review_activate(Tool::Apply, window, cx);
                        }))
                } else {
                    apply_button
                        .opacity(tokens::OPACITY_DISABLED)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                };
                Some(
                    div()
                        .flex()
                        .justify_end()
                        .w_full()
                        .child(apply_button)
                        .into_any_element(),
                )
            } else if draft.edited() {
                Some(
                    div()
                        .id("review-export-only")
                        .role(Role::Status)
                        .text_size(px(tokens::FONT_SIZE_XS))
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(text(cx, "textReview.exportOnly"))
                        .into_any_element(),
                )
            } else {
                None
            }
        } else {
            None
        };

        let header = div()
            .id("review-header")
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(tokens::SPACE_3XL))
            .py(px(tokens::SPACE_3XL))
            .px(px(tokens::SPACE_9XL))
            .bg(theme.chrome)
            .border_b_1()
            .border_color(theme.border)
            .child(header_top)
            .children(apply_or_note);

        let loading_visible = self
            .review_loading
            .active(matches!(self.review.state, State::Loading), cx);
        let content_width = (panel_width - 2.0 * REVIEW_BODY_PADDING_X).max(120.0);
        let body = match (&self.review.state, &draft) {
            (State::Ready { fields, .. }, Some((_, draft))) if !draft.paragraphs.is_empty() => {
                let mut list = div()
                    .id("review-paragraphs")
                    .flex()
                    .flex_col()
                    .gap(px(tokens::SPACE_3XL))
                    .flex_1()
                    .min_h_0()
                    .p(px(REVIEW_BODY_PADDING_X))
                    .overflow_y_scroll();
                for (index, region) in draft.regions.iter().enumerate() {
                    let is_muted_region = matches!(
                        region.kind,
                        Some(Kind::Note | Kind::Footer | Kind::Header | Kind::Caption)
                    );
                    let has_top_rule = matches!(region.kind, Some(Kind::Note | Kind::Footer));

                    if region.kind == Some(Kind::Table) {
                        let grid = table_grid_geometry(region, content_width);
                        let mut table_grid = div()
                            .id(("review-table-grid", index))
                            .grid()
                            .grid_cols(grid.columns as u16)
                            .w(px(grid.total_width))
                            .gap(px(tokens::HAIRLINE_HEIGHT))
                            .bg(theme.border);
                        for placement in &grid.cells {
                            let group = &region.groups[placement.group_index];
                            let mut cell_el = div()
                                .id(("review-table-cell", index * 1024 + placement.group_index))
                                .col_start(placement.col_start)
                                .col_end(placement.col_end)
                                .row_start(placement.row_start)
                                .row_end(placement.row_end)
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(tokens::SPACE_SM))
                                .p(px(tokens::SPACE_SM))
                                .bg(cell_bg);
                            for &id in &group.paragraphs {
                                cell_el = cell_el.child(self.review_paragraph_element(
                                    id,
                                    &draft.paragraphs[id],
                                    &fields[id],
                                    is_muted_region,
                                    theme,
                                    cx,
                                ));
                            }
                            table_grid = table_grid.child(cell_el);
                        }
                        let table_wrap = div()
                            .id(("review-region", index))
                            .w_full()
                            .min_w_0()
                            .overflow_x_scroll()
                            .border_1()
                            .border_color(theme.border)
                            .rounded(px(tokens::RADIUS_SM))
                            .child(table_grid);
                        list = list.child(table_wrap);
                    } else {
                        let cols = non_table_grid_columns(region.groups.len(), content_width);
                        let mut block = div()
                            .id(("review-region", index))
                            .grid()
                            .grid_cols(cols as u16)
                            .gap(px(tokens::SPACE_9XL))
                            .w_full()
                            .min_w_0()
                            .when(has_top_rule, |el| {
                                el.border_t_1()
                                    .border_color(theme.border)
                                    .pt(px(tokens::SPACE_3XL))
                            });
                        for (g_idx, group) in region.groups.iter().enumerate() {
                            let visual_col = if region.direction == Direction::Rtl && cols > 1 {
                                let col_in_row = g_idx % cols;
                                let row_len =
                                    (region.groups.len() - (g_idx / cols) * cols).min(cols);
                                Some((row_len - 1 - col_in_row + 1) as i16)
                            } else {
                                None
                            };
                            let row_index = (g_idx / cols + 1) as i16;
                            let mut column = div()
                                .flex()
                                .flex_col()
                                .gap(px(tokens::SPACE_SM))
                                .min_w_0()
                                .when_some(visual_col, |el, start| {
                                    el.col_start(start)
                                        .col_end(start + 1)
                                        .row_start(row_index)
                                        .row_end(row_index + 1)
                                });
                            for &id in &group.paragraphs {
                                column = column.child(self.review_paragraph_element(
                                    id,
                                    &draft.paragraphs[id],
                                    &fields[id],
                                    is_muted_region,
                                    theme,
                                    cx,
                                ));
                            }
                            block = block.child(column);
                        }
                        list = list.child(block);
                    }
                }
                list.into_any_element()
            }
            (state, _) => {
                let key = match state {
                    State::Loading => loading_visible.then_some("common.loading"),
                    State::Unavailable => Some("textReview.unavailable"),
                    _ => Some("errors.ocr.noText"),
                };
                div()
                    .id("review-empty")
                    .role(Role::Status)
                    .flex_1()
                    .min_h_0()
                    .p(px(tokens::SPACE_9XL))
                    .text_size(px(tokens::FONT_SIZE_SM))
                    .text_color(theme.muted)
                    .children(key.map(|k| text(cx, k)))
                    .into_any_element()
            }
        };

        let is_dragging = self.review.dragging.is_some();
        let sash = div()
            .id("review-resize-sash")
            .role(Role::Splitter)
            .keyboard_control(theme)
            .aria_label(SharedString::from(text(cx, "textReview.resize")))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .w(px(REVIEW_SASH_WIDTH))
            .h_full()
            .bg(theme.chrome)
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |viewer, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    let current = viewer.review_effective_width();
                    viewer.review.dragging = Some((event.position.x, current));
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(|viewer, event: &KeyDownEvent, _, cx| {
                let step = if event.keystroke.modifiers.shift {
                    REVIEW_KEYBOARD_STEP_LARGE
                } else {
                    REVIEW_KEYBOARD_STEP
                };
                let current = viewer.review_effective_width();
                let next = match event.keystroke.key.as_str() {
                    // Left widens the right-docked panel; Right narrows it.
                    "left" => Some(clamp_review_width(current + step, viewer.review.pane_width)),
                    "right" => Some(clamp_review_width(current - step, viewer.review.pane_width)),
                    "home" => Some(clamp_review_width(
                        REVIEW_WIDTH_MIN,
                        viewer.review.pane_width,
                    )),
                    "end" => Some(clamp_review_width(
                        REVIEW_WIDTH_MAX,
                        viewer.review.pane_width,
                    )),
                    _ => None,
                };
                if let Some(width) = next {
                    viewer.review.width = width;
                    viewer.sync_review_field_widths(cx);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .w(px(tokens::DIVIDER_WIDTH))
                    .h_full()
                    .bg(if is_dragging { sash_hover } else { sash_bg })
                    .hover(move |s| s.bg(sash_hover)),
            );

        let panel = div()
            .id("text-review")
            .role(Role::Region)
            .aria_label(SharedString::from(text(cx, "textReview.title")))
            .flex()
            .flex_col()
            .flex_none()
            .w(px(panel_width))
            .h_full()
            .min_h_0()
            .bg(theme.overlay)
            .when_some(self.review.focus.clone(), |s, focus| s.track_focus(&focus))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                    viewer.clear_review_selection(window, cx);
                }),
            )
            .child(header)
            .child(body);

        Some(
            div()
                .id("text-review-host")
                .flex()
                .flex_row()
                .flex_none()
                .h_full()
                .min_h_0()
                .child(sash)
                .child(panel)
                .into_any_element(),
        )
    }

    fn review_paragraph_element(
        &self,
        id: usize,
        paragraph: &review::Paragraph,
        field: &Entity<Field>,
        muted_region: bool,
        theme: Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        let active = self.review.active == Some(id);
        let is_heading = paragraph.kind == Some(Kind::Heading);
        div()
            .id(("review-paragraph", id))
            .rounded(px(tokens::RADIUS_MD))
            .border_1()
            .border_color(if active {
                theme.primary
            } else {
                gpui::transparent_black()
            })
            .bg(if active {
                theme.elevated
            } else {
                gpui::transparent_black()
            })
            .p(px(tokens::SPACE_MD))
            .hover(move |s| s.border_color(if active { theme.primary } else { theme.border }))
            .when(muted_region, |el| {
                el.text_color(theme.muted)
                    .text_size(px(tokens::TEXT_SIZE_BODY_SM))
            })
            .when(is_heading, |el| {
                el.text_size(px(tokens::TEXT_SIZE_TITLE_MD))
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .child(field.clone())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |viewer, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if viewer.review.active != Some(id) {
                        viewer.review.active = Some(id);
                        viewer.sync_direction_select(cx);
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ocr::{
            layout::{Cell as LayoutCell, Layout, Region as LayoutRegion, Table as LayoutTable},
            review::CellPlace,
        },
        shell::catalog::{LANGUAGES, Strings},
        text_layout::BaseDirection,
        ui::{ToastLifetime, ToastTone},
        viewport::tab,
    };
    use gpui::{Keystroke, Modifiers, MouseMoveEvent, TestAppContext, point};
    use std::fs;

    fn sample_page(text: &str, layout: Option<Layout>) -> Page {
        Page {
            number: 1,
            text: text.to_owned(),
            layout,
            digest: "review-test-digest".to_owned(),
        }
    }

    fn ready_review_page(
        viewer: &mut Viewer,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) {
        if !viewer.review.open {
            viewer.toggle_review(window, cx);
        }
        viewer.review._load = None;
        viewer.review_read(Ok(Read::Page(page)), cx);
    }

    #[test]
    fn review_width_clamping_bounds_narrow_and_wide_panes() {
        // Unknown pane width clamps to REVIEW_WIDTH_MIN..=REVIEW_WIDTH_MAX.
        assert_eq!(clamp_review_width(120.0, 0.0), REVIEW_WIDTH_MIN);
        assert_eq!(clamp_review_width(400.0, 0.0), 400.0);
        assert_eq!(clamp_review_width(980.0, 0.0), REVIEW_WIDTH_MAX);

        // Wide pane permits the full 280..=720 range.
        assert_eq!(clamp_review_width(200.0, 1280.0), REVIEW_WIDTH_MIN);
        assert_eq!(clamp_review_width(540.0, 1280.0), 540.0);
        assert_eq!(clamp_review_width(900.0, 1280.0), REVIEW_WIDTH_MAX);

        // Medium pane caps width so the document canvas keeps REVIEW_MIN_VIEWER_WIDTH.
        let medium_max = 600.0 - REVIEW_MIN_VIEWER_WIDTH - REVIEW_SASH_WIDTH;
        assert_eq!(clamp_review_width(600.0, 600.0), medium_max);
        assert_eq!(clamp_review_width(300.0, 600.0), 300.0);

        // Narrow pane shrinks below 280 so the review panel never clips past the pane.
        let narrow = clamp_review_width(400.0, 360.0);
        assert!(narrow < REVIEW_WIDTH_MIN);
        assert!(narrow + REVIEW_SASH_WIDTH <= 360.0);
    }

    #[test]
    fn table_grid_geometry_honors_columns_spans_rtl_and_horizontal_overflow() {
        let ltr_table = ReviewRegion {
            direction: Direction::Ltr,
            kind: Some(Kind::Table),
            columns: 3,
            groups: vec![
                review::Group {
                    paragraphs: vec![0],
                    cell: Some(CellPlace {
                        row: 0,
                        col: 0,
                        row_span: 1,
                        col_span: 2,
                    }),
                },
                review::Group {
                    paragraphs: vec![1],
                    cell: Some(CellPlace {
                        row: 0,
                        col: 2,
                        row_span: 2,
                        col_span: 1,
                    }),
                },
                review::Group {
                    paragraphs: vec![2],
                    cell: Some(CellPlace {
                        row: 1,
                        col: 0,
                        row_span: 1,
                        col_span: 1,
                    }),
                },
                review::Group {
                    paragraphs: vec![3],
                    cell: Some(CellPlace {
                        row: 1,
                        col: 1,
                        row_span: 1,
                        col_span: 1,
                    }),
                },
            ],
        };
        let geom = table_grid_geometry(&ltr_table, 400.0);
        assert_eq!((geom.columns, geom.rows), (3, 2));
        assert!(!geom.scrolls_horizontally);
        assert_eq!(
            (
                geom.cells[0].col_start,
                geom.cells[0].col_end,
                geom.cells[0].row_start,
                geom.cells[0].row_end,
            ),
            (1, 3, 1, 2)
        );
        assert_eq!(
            (
                geom.cells[1].col_start,
                geom.cells[1].col_end,
                geom.cells[1].row_start,
                geom.cells[1].row_end,
            ),
            (3, 4, 1, 3)
        );
        assert!(
            (geom.cells[0].cell_width - (2.0 * geom.col_width + tokens::HAIRLINE_HEIGHT)).abs()
                < 0.01
        );

        // RTL mirrors logical column 0..2 onto visual tracks 2..4 (rightmost) and col 2 onto 1..2.
        let mut rtl_table = ltr_table.clone();
        rtl_table.direction = Direction::Rtl;
        let rtl_geom = table_grid_geometry(&rtl_table, 400.0);
        assert_eq!(
            (rtl_geom.cells[0].col_start, rtl_geom.cells[0].col_end),
            (2, 4)
        );
        assert_eq!(
            (rtl_geom.cells[1].col_start, rtl_geom.cells[1].col_end),
            (1, 2)
        );

        // Wide 6-column table exceeds 368px panel content width and enables horizontal scrolling.
        let wide_table = ReviewRegion {
            direction: Direction::Ltr,
            kind: Some(Kind::Table),
            columns: 6,
            groups: (0..6)
                .map(|c| review::Group {
                    paragraphs: vec![c],
                    cell: Some(CellPlace {
                        row: 0,
                        col: c as u32,
                        row_span: 1,
                        col_span: 1,
                    }),
                })
                .collect(),
        };
        let wide_geom = table_grid_geometry(&wide_table, 368.0);
        assert_eq!(wide_geom.col_width, REVIEW_TABLE_COL_MIN_WIDTH);
        assert!(wide_geom.scrolls_horizontally);
        assert!(wide_geom.total_width > 368.0);
    }

    #[test]
    fn review_strings_resolve_in_all_nine_locales() {
        assert_eq!(LANGUAGES.len(), 9);
        let keys = [
            "textReview.title",
            "textReview.resize",
            "textReview.draft",
            "textReview.direction",
            "textReview.auto",
            "textReview.reset",
            "textReview.paragraph",
            "textReview.copyParagraph",
            "textReview.lines",
            "textReview.paragraphs",
            "textReview.formatted",
            "textReview.apply",
            "textReview.applied",
            "textReview.failed",
            "textReview.exportOnly",
            "textReview.unavailable",
            "pageDropdown.previousPage",
            "pageDropdown.nextPage",
            "toolbar.undo",
            "toolbar.redo",
            "toolbar.exportDocx",
            "menu.copy",
            "common.close",
            "common.loading",
            "common.pdfPage",
            "errors.ocr.noText",
            "errors.runtime.copied",
        ];
        for (lang_idx, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(lang_idx);
            for key in keys {
                let resolved = strings.text(key);
                assert!(
                    !resolved.is_empty() && resolved != key,
                    "locale {code} missing translation for {key}"
                );
            }
            assert!(
                strings.text("textReview.paragraph").contains("{number}"),
                "locale {code} textReview.paragraph must keep {{number}}"
            );
            assert!(
                strings.text("common.pdfPage").contains("{page}"),
                "locale {code} common.pdfPage must keep {{page}}"
            );
        }
    }

    #[gpui::test]
    fn review_resize_drag_clamping_and_field_reflow(cx: &mut TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("review-resize", cx);
        let page = sample_page(
            "Intro paragraph\nA\nB",
            Some(Layout {
                regions: vec![
                    LayoutRegion {
                        columns: vec![vec!["Intro paragraph".into()]],
                        direction: Direction::Ltr,
                        kind: Some(Kind::Prose),
                        heading_level: None,
                        table: None,
                    },
                    LayoutRegion {
                        columns: vec![],
                        direction: Direction::Ltr,
                        kind: Some(Kind::Table),
                        heading_level: None,
                        table: Some(LayoutTable {
                            rows: 2,
                            cols: 2,
                            cells: vec![
                                LayoutCell {
                                    row: 0,
                                    col: 0,
                                    row_span: Some(1),
                                    col_span: Some(2),
                                    paragraphs: vec!["A".into()],
                                    direction: None,
                                },
                                LayoutCell {
                                    row: 1,
                                    col: 0,
                                    row_span: Some(1),
                                    col_span: Some(1),
                                    paragraphs: vec!["B".into()],
                                    direction: None,
                                },
                            ],
                        }),
                    },
                ],
            }),
        );

        let (initial_w, initial_prose_w, initial_span_w, initial_single_w) =
            cx.update(|window, cx| {
                let res = view.update(cx, |viewer, cx| {
                    viewer.review.pane_width = 1280.0;
                    ready_review_page(viewer, page, window, cx);
                    let State::Ready { fields, .. } = &viewer.review.state else {
                        panic!("expected ready review state");
                    };
                    (
                        viewer.review_effective_width(),
                        fields[0].read(cx).layout_width(),
                        fields[1].read(cx).layout_width(),
                        fields[2].read(cx).layout_width(),
                    )
                });
                window.draw(cx).clear(cx);
                res
            });
        assert_eq!(initial_w, REVIEW_WIDTH_DEFAULT);
        assert!(
            initial_span_w > initial_single_w * 1.5,
            "col_span=2 cell ({initial_span_w}) should be wider than col_span=1 cell ({initial_single_w})"
        );

        // Dragging the left sash leftward widens the right-docked review panel and reflows Fields.
        let (wider_w, wider_prose_w, wider_span_w) = cx.update(|window, cx| {
            let res = view.update(cx, |viewer, cx| {
                viewer.review.dragging = Some((px(500.0), viewer.review_effective_width()));
                let move_event = MouseMoveEvent {
                    position: point(px(340.0), px(120.0)),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                };
                viewer.move_review_drag(&move_event, cx);
                viewer.finish_review_drag(cx);
                let State::Ready { fields, .. } = &viewer.review.state else {
                    panic!("expected ready review state");
                };
                (
                    viewer.review_effective_width(),
                    fields[0].read(cx).layout_width(),
                    fields[1].read(cx).layout_width(),
                )
            });
            window.draw(cx).clear(cx);
            res
        });
        assert_eq!(wider_w, 560.0);
        assert!(wider_prose_w > initial_prose_w + 140.0);
        assert!(wider_span_w > initial_span_w + 140.0);

        // Narrowing the host pane clamps the rendered width and reflows fields downward.
        let (clamped_w, clamped_prose_w) = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.review.pane_width = 500.0;
                viewer.sync_review_field_widths(cx);
                let State::Ready { fields, .. } = &viewer.review.state else {
                    panic!("expected ready review state");
                };
                (
                    viewer.review_effective_width(),
                    fields[0].read(cx).layout_width(),
                )
            })
        });
        assert_eq!(
            clamped_w,
            500.0 - REVIEW_MIN_VIEWER_WIDTH - REVIEW_SASH_WIDTH
        );
        assert!(clamped_prose_w < initial_prose_w);

        // Closing and reopening keeps the user's chosen width (560.0).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.review.pane_width = 1280.0;
                viewer.toggle_review(window, cx);
                assert!(!viewer.review_open());
                viewer.toggle_review(window, cx);
                assert!(viewer.review_open());
                assert_eq!(viewer.review_effective_width(), 560.0);
            });
        });

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn review_direction_select_updates_draft_and_field_direction(cx: &mut TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("review-direction", cx);
        let page = sample_page("Hello world\n\nשלום עולם", None);

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                ready_review_page(viewer, page, window, cx);
                // No active paragraph: Auto option has no detected suffix.
                assert_eq!(
                    direction_options(cx, None)[0].label.as_ref(),
                    text(cx, "textReview.auto")
                );
                let select = viewer.ensure_direction_select(cx);
                assert_eq!(select.read(cx).selected(), Some(&Choice::Auto));

                // Select English paragraph 0 -> Auto · LTR, then switch to RTL via SelectChanged.
                viewer.review.active = Some(0);
                viewer.sync_direction_select(cx);
                assert!(
                    direction_options(cx, Some(Direction::Ltr))[0]
                        .label
                        .ends_with("· LTR")
                );
            });
            window.draw(cx).clear(cx);
        });

        // Open the real ui::Select and pick RTL using SelectChanged emission.
        cx.update(|window, cx| {
            let select = view.read(cx).review.direction_select.clone().unwrap();
            select.update(cx, |s, cx| {
                s.open(window, cx);
                assert!(s.is_open());
                cx.emit(ui::SelectChanged(Choice::Rtl));
            });
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let State::Ready { page, fields } = &viewer.review.state else {
                    panic!("expected ready review state");
                };
                let draft = viewer.review_draft(page, cx);
                assert_eq!(draft.paragraphs[0].direction, Choice::Rtl);
                assert_eq!(draft.undo.len(), 1);
                assert_eq!(fields[0].read(cx).direction, BaseDirection::Rtl);
                assert_eq!(
                    viewer
                        .review
                        .direction_select
                        .as_ref()
                        .unwrap()
                        .read(cx)
                        .selected(),
                    Some(&Choice::Rtl)
                );

                // Clearing selection closes any open dropdown and returns active to None.
                viewer.clear_review_selection(window, cx);
                assert!(viewer.review.active.is_none());
                assert!(
                    !viewer
                        .review
                        .direction_select
                        .as_ref()
                        .unwrap()
                        .read(cx)
                        .is_open()
                );
            });
        });

        // Hebrew paragraph resolves Auto · RTL.
        cx.update(|_, cx| {
            assert!(
                direction_options(cx, Some(Direction::Rtl))[0]
                    .label
                    .ends_with("· RTL")
            );
        });

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn review_copy_menu_items_clipboard_and_toast_emission(cx: &mut TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("review-copy", cx);
        let page = sample_page(
            "Heading\nHello\nworld",
            Some(Layout {
                regions: vec![
                    LayoutRegion {
                        columns: vec![vec!["Heading".into()]],
                        direction: Direction::Ltr,
                        kind: Some(Kind::Heading),
                        heading_level: Some(1),
                        table: None,
                    },
                    LayoutRegion {
                        columns: vec![vec!["Hello\nworld".into()]],
                        direction: Direction::Ltr,
                        kind: Some(Kind::Prose),
                        heading_level: None,
                        table: None,
                    },
                ],
            }),
        );

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                ready_review_page(viewer, page, window, cx);
                assert!(ui::menu::validate_section_icons(&copy_menu_entries(cx, false)).is_ok());

                // With no active paragraph, CopyParagraph is disabled and omitted from enabled values.
                viewer.open_review_copy_menu(window, cx);
                let (menu, _) = viewer.review.copy_menu.as_ref().unwrap();
                assert!(menu.read(cx).is_open());
                assert_eq!(
                    menu.read(cx).values(),
                    &[CopyMode::Lines, CopyMode::Paragraphs, CopyMode::Formatted]
                );

                // With an active paragraph, all 4 Copy menu modes are enabled.
                viewer.review.active = Some(1);
                viewer.open_review_copy_menu(window, cx);
                let (menu, _) = viewer.review.copy_menu.as_ref().unwrap();
                assert_eq!(
                    menu.read(cx).values(),
                    &[
                        CopyMode::Paragraph,
                        CopyMode::Lines,
                        CopyMode::Paragraphs,
                        CopyMode::Formatted,
                    ]
                );
            });
            window.draw(cx).clear(cx);
        });

        // Choosing Formatted writes plain text + HTML metadata and emits a workspace toast.
        cx.update(|window, cx| {
            let menu = view.read(cx).review.copy_menu.as_ref().unwrap().0.clone();
            menu.update(cx, |_, cx| {
                cx.emit(ui::MenuChosen(CopyMode::Formatted));
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            let clip = cx.read_from_clipboard().expect("clipboard written");
            assert_eq!(clip.text().as_deref(), Some("Heading\n\nHello world"));
            assert_eq!(
                clip.metadata().map(String::as_str),
                Some("<h2 dir=\"ltr\">Heading</h2><p dir=\"ltr\">Hello world</p>")
            );

            let toasts = view.read(cx).collect_toasts("tab-1", &view, cx);
            let copy_toast = toasts
                .iter()
                .find(|t| t.id.starts_with("review-toast-tab-1-"))
                .expect("expected review copy toast in workspace toast stack");
            assert_eq!(copy_toast.tone, ToastTone::Success);
            assert_eq!(copy_toast.lifetime, ToastLifetime::Default);
            assert_eq!(copy_toast.title.as_ref(), text(cx, "errors.runtime.copied"));
            let first_id = copy_toast.id.clone();

            // Dismissing clears the toast; copying Paragraph emits a fresh toast with a new id.
            if let Some(on_dismiss) = copy_toast.on_dismiss.clone() {
                on_dismiss(window, cx);
            }
            assert!(
                view.read(cx)
                    .collect_toasts("tab-1", &view, cx)
                    .iter()
                    .all(|t| !t.id.starts_with("review-toast-"))
            );

            view.update(cx, |viewer, cx| viewer.review_copy(CopyMode::Paragraph, cx));
            let clip2 = cx.read_from_clipboard().expect("paragraph copied");
            assert_eq!(clip2.text().as_deref(), Some("Hello world"));
            let toasts2 = view.read(cx).collect_toasts("tab-1", &view, cx);
            let second_toast = toasts2
                .iter()
                .find(|t| t.id.starts_with("review-toast-tab-1-"))
                .expect("expected second copy toast");
            assert_ne!(second_toast.id, first_id);
        });

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn review_apply_toasts_keyboard_navigation_and_table_rendering(cx: &mut TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("review-apply-and-render", cx);
        let page = sample_page(
            "Hello world",
            Some(Layout {
                regions: vec![
                    LayoutRegion {
                        columns: vec![vec!["Hello".into()], vec!["world".into()]],
                        direction: Direction::Ltr,
                        kind: Some(Kind::Prose),
                        heading_level: None,
                        table: None,
                    },
                    LayoutRegion {
                        columns: vec![],
                        direction: Direction::Rtl,
                        kind: Some(Kind::Table),
                        heading_level: None,
                        table: Some(LayoutTable {
                            rows: 2,
                            cols: 3,
                            cells: vec![
                                LayoutCell {
                                    row: 0,
                                    col: 0,
                                    row_span: Some(1),
                                    col_span: Some(2),
                                    paragraphs: vec!["שלום".into()],
                                    direction: Some(Direction::Rtl),
                                },
                                LayoutCell {
                                    row: 0,
                                    col: 2,
                                    row_span: Some(2),
                                    col_span: Some(1),
                                    paragraphs: vec!["עולם".into()],
                                    direction: Some(Direction::Rtl),
                                },
                            ],
                        }),
                    },
                ],
            }),
        );

        // Render across narrow/medium/wide widths in both light and dark themes.
        for dark in [false, true] {
            for width in [300.0_f32, 500.0, 680.0] {
                cx.update(|window, cx| {
                    cx.update_global::<Settings, _>(|s, _| s.active.dark = dark);
                    view.update(cx, |viewer, cx| {
                        viewer.review.pane_width = 1280.0;
                        viewer.review.width = width;
                        ready_review_page(viewer, page.clone(), window, cx);
                    });
                    window.draw(cx).clear(cx);
                });
            }
        }

        // Apply success & failure route to workspace toast stack (success=Default, error=Failure).
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.push_review_toast("textReview.applied", false);
                cx.notify();
            });
            let toasts = view.read(cx).collect_toasts("tab-1", &view, cx);
            let applied = toasts
                .iter()
                .find(|t| t.id.starts_with("review-toast-tab-1-"))
                .expect("expected applied toast");
            assert_eq!(applied.tone, ToastTone::Success);
            assert_eq!(applied.lifetime, ToastLifetime::Default);
            assert_eq!(applied.title.as_ref(), text(cx, "textReview.applied"));

            view.update(cx, |viewer, cx| {
                viewer.push_review_toast("textReview.failed", true);
                cx.notify();
            });
            let toasts = view.read(cx).collect_toasts("tab-1", &view, cx);
            let failed = toasts
                .iter()
                .find(|t| t.id.starts_with("review-toast-tab-1-"))
                .expect("expected failed toast");
            assert_eq!(failed.tone, ToastTone::Error);
            assert_eq!(failed.lifetime, ToastLifetime::Failure);
            assert_eq!(failed.title.as_ref(), text(cx, "textReview.failed"));
            assert!(failed.copy_text.is_some());
        });

        // Keyboard parity: Tab moves through paragraphs, Escape clears active and returns focus.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let focus = viewer.review.focus.clone().unwrap();
                window.focus(&focus, cx);
                let tab_event = KeyDownEvent {
                    keystroke: Keystroke::parse("tab").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                assert!(viewer.review_key(&tab_event, window, cx));
                assert_eq!(viewer.review.active, Some(0));
                assert!(viewer.review_key(&tab_event, window, cx));
                assert_eq!(viewer.review.active, Some(1));

                let esc_event = KeyDownEvent {
                    keystroke: Keystroke::parse("escape").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                assert!(viewer.review_key(&esc_event, window, cx));
                assert_eq!(viewer.review.active, None);
                assert!(focus.is_focused(window));

                // Second Escape returns focus to the document viewer.
                assert!(viewer.review_key(&esc_event, window, cx));
                assert!(viewer.focus.is_focused(window));
            });
        });

        let _ = fs::remove_dir_all(dir);
    }
}
