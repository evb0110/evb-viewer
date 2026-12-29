//! The text review panel (A25, `toggle-text-review`), after Electron's `WorkspaceTextReview.vue`: the
//! current page's text beside the page, one editable paragraph per paragraph of its regions and table
//! cells. Edits are a draft of the document's for copying and DOCX; word-for-word corrections can be
//! applied to the OCR layer as one undoable change. Unapplied work stays in the document draft.
//!
//! Its tools are reachable by pointer and keyboard (Left/Right across the header tools when the
//! panel owns focus, Tab/Shift+Tab between paragraphs, F6 to Direction and Escape back to the
//! paragraph). Copy and Apply feedback routes to the workspace toast stack without shifting
//! the paragraph list.
use super::Viewer;
use crate::shell::status::{Message as _, Voice};
use crate::ui::{ControlStates as _, Held};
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
    Focusable, FontWeight, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Role,
    SharedString, Subscription, Window, canvas, div, prelude::*, px, rgba, svg,
};
use gpui_component::scroll::ScrollableElement as _;
use std::{cell::Cell, path::PathBuf, rc::Rc, sync::Arc};

pub(crate) const REVIEW_WIDTH_DEFAULT: f32 = 400.0;
pub(crate) const REVIEW_WIDTH_MIN: f32 = 280.0;
pub(crate) const REVIEW_WIDTH_MAX: f32 = crate::shell::settings::PANEL_WIDTH_MAX as f32;
const REVIEW_MIN_VIEWER_WIDTH: f32 = 200.0;
const REVIEW_MIN_NARROW_WIDTH: f32 = 120.0;
/// Stable's `DocumentWorkspace.vue` vertical-stack threshold:
/// `reviewBounds.minWidth (320) + SIDEBAR.MIN_VIEWER_WIDTH (320) + SIDEBAR.RESIZER_WIDTH (8)`.
const REVIEW_STACK_BREAKPOINT: f32 = 648.0;
const REVIEW_BREAKPOINT_MEDIUM: f32 = 640.0; // Stable's 40rem
const REVIEW_BREAKPOINT_NARROW: f32 = 448.0; // Stable's 28rem
const REVIEW_BODY_PADDING_X: f32 = tokens::SPACE_12XL;
const REVIEW_PARAGRAPH_CHROME_X: f32 = 2.0 * tokens::SPACE_MD + 2.0;
const REVIEW_CELL_CHROME_X: f32 = 2.0 * tokens::SPACE_SM + 2.0 * tokens::SPACE_MD + 2.0;
const REVIEW_REGION_COL_MIN_WIDTH: f32 = 192.0; // Stable's 12rem
const REVIEW_TABLE_COL_MIN_WIDTH: f32 = 96.0; // Stable's 6rem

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

#[derive(Clone, PartialEq, Eq, Debug)]
struct ReviewToast {
    seq: u64,
    key: &'static str,
    detail: Option<String>,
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

type ReviewKey = (usize, u64, PathBuf);

enum Content {
    Ready {
        /// Shared with every paragraph's observer and `Drafts`: a page's text and layout are large.
        page: Arc<Page>,
        /// Unmodified layout and paragraphs built once when the page opens, reused across renders
        /// and resizes while the page has no stored draft edits.
        base_draft: Arc<Draft>,
        fields: Vec<Entity<Field>>,
    },
    Empty,
    Unavailable,
}

/// Draft edits change the review panels, not the underlying PDF or its annotations.
struct ReviewChanged {
    source: gpui::EntityId,
    page: u32,
}

impl gpui::EventEmitter<ReviewChanged> for crate::workspace::document::SharedDocument {}

fn field_direction(paragraph: &review::Paragraph) -> crate::text_layout::BaseDirection {
    match review::direction_of(paragraph) {
        Direction::Rtl => crate::text_layout::BaseDirection::Rtl,
        Direction::Ltr => crate::text_layout::BaseDirection::Ltr,
    }
}

pub(super) struct Review {
    open: bool,
    /// User-chosen panel width before pane-width clamping; preserved across toggle/reopen.
    width: Option<f32>,
    /// The panel width and interface scale the `Field`s are laid out for. The page is read without a
    /// window, so its fields can start with the scale of another one; drawing them corrects that.
    laid_out: (f32, f32),
    /// Background-loaded page text, keyed by `(page, document generation, view path)`.
    content: ui::Kept<ReviewKey, Content>,
    previous: Option<(std::sync::Weak<Draft>, SharedString)>,
    focus: Option<FocusHandle>,
    tool: usize,
    active: Option<usize>,
    /// Transient toast routed to `Viewer::collect_toasts` (no inline layout shift).
    toast: Option<ReviewToast>,
    toast_seq: u64,
    applying: Option<u64>,
    draft_popover: Option<Entity<ui::Popover>>,
    _draft_popover_obs: Option<Subscription>,
    direction_select: Option<Entity<ui::Select<Choice>>>,
    _direction_sub: Option<Subscription>,
    /// `(language_index, auto_direction_hint, selected_choice)` last synced into `direction_select`.
    direction_sync: Option<(usize, Option<Direction>, Choice)>,
    copy_menu: Option<(Entity<ui::Menu<CopyMode>>, Subscription)>,
    copy_button_bounds: Rc<Cell<Bounds<Pixels>>>,
    _changes: Vec<Subscription>,
}

impl Default for Review {
    fn default() -> Self {
        Self {
            open: false,
            width: None,
            laid_out: (0.0, 0.0),
            content: ui::Kept::new(),
            previous: None,
            focus: None,
            tool: 0,
            active: None,
            toast: None,
            toast_seq: 0,
            applying: None,
            draft_popover: None,
            _draft_popover_obs: None,
            direction_select: None,
            _direction_sub: None,
            direction_sync: None,
            copy_menu: None,
            copy_button_bounds: Rc::new(Cell::new(Bounds::default())),
            _changes: Vec::new(),
        }
    }
}

fn paragraph_label(cx: &App, index: usize) -> String {
    crate::ocr::session::fill(
        cx.global::<Settings>()
            .active
            .strings
            .text("textReview.paragraph"),
        &[("number", (index + 1).to_string())],
    )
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
        (pane_width - REVIEW_MIN_VIEWER_WIDTH - ui::Sash::GAP).min(REVIEW_WIDTH_MAX);
    if max_with_viewer >= REVIEW_WIDTH_MIN {
        clamped.clamp(REVIEW_WIDTH_MIN, max_with_viewer)
    } else {
        let half_pane = ((pane_width - ui::Sash::GAP) * 0.5).max(REVIEW_MIN_NARROW_WIDTH);
        let hard_max = (pane_width - ui::Sash::GAP).max(REVIEW_MIN_NARROW_WIDTH);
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

fn review_paragraph_typography(kind: Option<Kind>, scale: f32) -> (f32, f32) {
    let is_heading = kind == Some(Kind::Heading);
    let is_muted = matches!(
        kind,
        Some(Kind::Note | Kind::Footer | Kind::Header | Kind::Caption)
    );
    let font_size = if is_heading {
        tokens::TEXT_SIZE_TITLE_MD * scale
    } else if is_muted {
        tokens::TEXT_SIZE_BODY_SM * scale
    } else {
        tokens::TEXT_SIZE_CONTROL * scale
    };
    let line_height = (font_size * 1.7).round();
    (font_size, line_height)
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

    pub(super) fn review_applying(&self, cx: &App) -> bool {
        let Some(attempt) = self.review.applying else {
            return false;
        };
        attempt == 0
            || self
                .shared()
                .is_some_and(|s| s.read(cx).correction_attempt() == Some(attempt))
    }

    pub(crate) fn review_sash_id(&self) -> gpui::ElementId {
        ("review-resize-sash", self.tab.sash_key.0).into()
    }

    pub(super) fn review_stacked(&self, cx: &App) -> bool {
        let width = self.reading_width(cx);
        self.review.open
            && width > 0.0
            && width < REVIEW_STACK_BREAKPOINT * cx.global::<Settings>().active.scale()
    }

    /// The width of the pages beside a docked sidebar and text review, as the layout rounds it.
    pub(super) fn page_width(&self, window: &Window, cx: &App) -> f32 {
        let [sidebar, sidebar_sash] = self.docked_widths(cx);
        let [review, review_sash] = if self.review.open && !self.review_stacked(cx) {
            [self.review_effective_width(cx), ui::Sash::GAP]
        } else {
            [0.0; 2]
        };
        let beside = [sidebar, sidebar_sash, review, review_sash];
        let beside: Pixels = beside.iter().map(|w| window.pixel_snap(px(*w))).sum();
        f32::from(self.pane.width - beside)
    }

    pub(crate) fn review_effective_width(&self, cx: &App) -> f32 {
        let pane_width = self.reading_width(cx);
        if self.review_stacked(cx) {
            return pane_width.max(REVIEW_MIN_NARROW_WIDTH);
        }
        let width = self.review.width.unwrap_or_else(|| {
            if pane_width > 0.0 {
                ((pane_width - ui::Sash::GAP) * 0.5).round()
            } else {
                REVIEW_WIDTH_DEFAULT
            }
        });
        clamp_review_width(width, pane_width)
    }

    #[cfg(test)]
    pub(crate) fn review_width_limits(&self, cx: &App) -> (f32, f32) {
        let reading_w = self.reading_width(cx);
        let min_w = clamp_review_width(REVIEW_WIDTH_MIN, reading_w);
        let max_w = clamp_review_width(REVIEW_WIDTH_MAX, reading_w).max(min_w);
        (min_w, max_w)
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
        let toast = self.review.toast.as_ref()?;
        let title = text(cx, toast.key);
        let seq = toast.seq;
        let dismiss_viewer = viewer.downgrade();
        let expire_viewer = viewer.downgrade();
        let item = if toast.error {
            let id = format!("review-toast-{tab_id}-{seq}");
            ui::ToastItem::error(id, title, Option::<String>::None, toast.detail.clone())
        } else {
            ui::ToastItem::new(
                format!("review-toast-{tab_id}-{}", toast.key),
                ui::ToastTone::Success,
                title,
            )
            .revision(seq)
            .lifetime(ui::ToastLifetime::Default)
        }
        .on_dismiss(move |_, cx| {
            let _ = dismiss_viewer.update(cx, |viewer, cx| {
                if viewer.review.toast.as_ref().is_some_and(|t| t.seq == seq) {
                    viewer.review.toast = None;
                    cx.notify();
                }
            });
        })
        .on_expire(move |cx| {
            let _ = expire_viewer.update(cx, |viewer, cx| {
                if viewer.review.toast.as_ref().is_some_and(|t| t.seq == seq) {
                    viewer.review.toast = None;
                    cx.notify();
                }
            });
        });
        Some(item)
    }

    fn push_review_toast(&mut self, key: &'static str, error: bool) {
        self.push_review_toast_with_detail(key, error, None);
    }

    fn push_review_toast_with_detail(
        &mut self,
        key: &'static str,
        error: bool,
        detail: Option<String>,
    ) {
        self.review.toast_seq = self.review.toast_seq.wrapping_add(1).max(1);
        self.review.toast = Some(ReviewToast {
            seq: self.review.toast_seq,
            key,
            detail,
            error,
        });
    }

    pub(crate) fn toggle_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.review.open = !self.review.open;
        if self.review.open {
            let focus = self
                .review
                .focus
                .get_or_insert_with(|| cx.focus_handle())
                .clone();
            self.review.content.cancel_pending();
            self.ensure_draft_popover(cx);
            self.ensure_direction_select(cx);
            self.refresh_review(cx);
            window.focus(&focus, cx);
        } else {
            if let Some(popover) = self.review.draft_popover.take() {
                popover.update(cx, |popover, cx| popover.close(false, window, cx));
            }
            if let Some((menu, _)) = self.review.copy_menu.take() {
                menu.update(cx, |menu, cx| menu.close(window, cx));
            }
            let width = self.review.width;
            let toast = self.review.toast.take();
            let toast_seq = self.review.toast_seq;
            let applying = self.review.applying;
            self.review = Review {
                width,
                toast,
                toast_seq,
                applying,
                ..Review::default()
            };
            window.focus(&self.focus, cx);
        }
        self.record(serde_json::json!({"event": "text-review", "open": self.review.open}));
        cx.notify();
    }

    /// Whether this view's shown PDF has not yet followed the shared document's current bytes.
    fn review_view_stale(&self, cx: &App) -> bool {
        self.reopening()
            || self.shared().is_some_and(|shared| {
                let doc = shared.read(cx);
                self.shown_generation() != doc.generation || doc.paging() || doc.correcting
            })
    }

    /// Reads the page again when the page shown, the document's bytes or its file changed.
    pub(super) fn refresh_review(&mut self, cx: &mut Context<Self>) {
        if self.review.open {
            self.load_review(cx);
            self.sync_review_read_only(cx);
        }
    }

    fn load_review(&mut self, cx: &mut Context<Self>) {
        if self.review_view_stale(cx) {
            self.review.content.cancel_pending();
            self.review.active = None;
            self.sync_direction_select(cx);
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let (generation, path) = {
            let document = shared.read(cx);
            (document.generation, document.view_path())
        };
        // The first draft gives the document a directory that names its file by the resolved path, as
        // for a linked folder or a network drive. The bytes and so the text on screen stay the same.
        let path = match self.review.content.shown_entry() {
            Some(((page, shown, read_from), Content::Ready { .. } | Content::Empty))
                if (*page, *shown) == (self.page, generation) =>
            {
                read_from.clone()
            }
            _ => path,
        };
        let key = (self.page, generation, path.clone());
        let number = self.page as u32;
        let started = self.review.content.load(
            key,
            cx,
            |viewer| Some(&mut viewer.review.content),
            move || catalog::read_page(&path, number),
            |viewer, _key, read, cx| viewer.build_review_content(read, cx),
        );
        if started {
            self.review.active = None;
            self.sync_direction_select(cx);
        }
    }

    fn build_review_content(
        &mut self,
        read: Result<Read, crate::engine::Error>,
        cx: &mut Context<Self>,
    ) -> Content {
        // A paragraph chosen in the page that was still shown is not one of this page.
        self.review.active = None;
        let content = match read {
            Ok(Read::Page(page)) => {
                let page = Arc::new(page);
                let base_draft = Arc::new(Draft::new(&page));
                let fields = self.review_fields(&page, &base_draft, cx);
                Content::Ready {
                    page,
                    base_draft,
                    fields,
                }
            }
            Ok(Read::Empty) => {
                self.review._changes.clear();
                Content::Empty
            }
            Ok(Read::Unavailable) | Err(_) => {
                self.review._changes.clear();
                Content::Unavailable
            }
        };
        self.record(
            serde_json::json!({"event": "text-review-page", "page": self.page,
            "ready": matches!(content, Content::Ready { .. })}),
        );
        content
    }

    #[cfg(test)]
    fn review_read(&mut self, read: Result<Read, crate::engine::Error>, cx: &mut Context<Self>) {
        if self.review_view_stale(cx) {
            return;
        }
        let key = self
            .review
            .content
            .wanted_key()
            .cloned()
            .unwrap_or_else(|| {
                let (generation, path) = self.shared().map_or_else(
                    || (self.shown_generation(), PathBuf::new()),
                    |shared| {
                        let document = shared.read(cx);
                        (document.generation, document.view_path())
                    },
                );
                (self.page, generation, path)
            });
        let content = self.build_review_content(read, cx);
        self.review.content.set_ready(key, content);
        self.sync_direction_select(cx);
        cx.notify();
    }

    fn review_draft_shared(&self, page: &Page, base: &Arc<Draft>, cx: &App) -> Arc<Draft> {
        self.shared()
            .and_then(|shared| shared.read(cx).review.applicable_shared(page))
            .unwrap_or_else(|| Arc::clone(base))
    }

    #[cfg(test)]
    fn review_draft(&self, page: &Page, cx: &App) -> Draft {
        self.shared().map_or_else(
            || Draft::new(page),
            |shared| shared.read(cx).review.get(page),
        )
    }

    fn ensure_draft_popover(&mut self, cx: &mut Context<Self>) -> Entity<ui::Popover> {
        if let Some(popover) = &self.review.draft_popover {
            return popover.clone();
        }
        let popover = ui::Popover::new(cx);
        let obs = cx.observe(&popover, |_, _, cx| cx.notify());
        self.review.draft_popover = Some(popover.clone());
        self.review._draft_popover_obs = Some(obs);
        popover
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
        let draft = match self.review.content.shown() {
            Some(Content::Ready {
                page, base_draft, ..
            }) => Some(self.review_draft_shared(page, base_draft, cx)),
            _ => None,
        };
        self.sync_direction_select_with(draft.as_deref(), cx);
    }

    fn sync_direction_select_with(&mut self, draft: Option<&Draft>, cx: &mut Context<Self>) {
        let Some(select) = self.review.direction_select.clone() else {
            return;
        };
        let language = cx.global::<Settings>().active.strings.language;
        let (auto_dir, selected_choice) = match draft {
            Some(draft) => match self.review.active.and_then(|i| draft.paragraphs.get(i)) {
                Some(paragraph) => {
                    let auto_dir = if review::paragraph_rtl(&paragraph.text, false) {
                        Direction::Rtl
                    } else {
                        Direction::Ltr
                    };
                    (Some(auto_dir), paragraph.direction)
                }
                None => (None, Choice::Auto),
            },
            None => (None, Choice::Auto),
        };
        let key = (language, auto_dir, selected_choice);
        if self.review.direction_sync == Some(key) {
            return;
        }
        if self
            .review
            .direction_sync
            .is_some_and(|(lang, _, _)| lang != language)
            && let Some(Content::Ready { fields, .. }) = self.review.content.shown()
        {
            for (index, field) in fields.iter().enumerate() {
                field.update(cx, |field, cx| {
                    field.set_accessible_label(paragraph_label(cx, index));
                    cx.notify();
                });
            }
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
        if self.review_read_only(cx) {
            return;
        }
        let Some(Content::Ready {
            page,
            base_draft,
            fields,
        }) = self.review.content.current()
        else {
            return;
        };
        let Some(index) = self.review.active else {
            return;
        };
        let page = page.clone();
        let base_draft = base_draft.clone();
        let field = fields.get(index).cloned();
        self.review_edit_shared(&page, &base_draft, cx, |draft| {
            if let Some(paragraph) = draft.paragraphs.get(index) {
                let text = paragraph.text.clone();
                draft.edit(index, text, choice);
            }
        });
        if let Some(field) = field {
            self.sync_review_field_direction(&page, index, &field, cx);
        }
    }

    fn sync_review_field_direction(
        &self,
        page: &Page,
        index: usize,
        field: &Entity<Field>,
        cx: &mut Context<Self>,
    ) {
        let Some(direction) = self
            .shared()
            .and_then(|shared| shared.read(cx).review.applicable(page))
            .and_then(|draft| draft.paragraphs.get(index))
            .map(field_direction)
        else {
            return;
        };
        field.update(cx, |field, cx| field.set_paragraph_direction(direction, cx));
    }

    pub(super) fn clear_review_selection(
        &mut self,
        focus_panel: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.review.active.is_none() {
            return;
        }
        self.review.active = None;
        if let Some(select) = self.review.direction_select.clone() {
            select.update(cx, |select, cx| select.close(false, window, cx));
        }
        if self.review_typing(window, cx) {
            if focus_panel {
                if let Some(focus) = self.review.focus.clone() {
                    window.focus(&focus, cx);
                }
            } else {
                window.focus(&self.focus, cx);
            }
        }
        self.sync_direction_select(cx);
        cx.notify();
    }

    fn sync_review_field_widths(&mut self, cx: &mut Context<Self>) {
        let effective = self.review_effective_width(cx);
        let scale = cx.global::<Settings>().active.scale();
        let (width, laid_out_scale) = self.review.laid_out;
        if (width - effective).abs() < 0.5 && laid_out_scale == scale {
            return;
        }
        let Some(Content::Ready {
            page,
            base_draft,
            fields,
        }) = self.review.content.shown()
        else {
            return;
        };
        let fields = fields.clone();
        let draft = self.review_draft_shared(page, base_draft, cx);
        let widths = paragraph_field_widths(&draft, effective);
        self.review.laid_out = (effective, scale);
        for (idx, (field, width)) in fields.iter().zip(widths).enumerate() {
            let (font_size, line_height) =
                review_paragraph_typography(draft.paragraphs.get(idx).and_then(|p| p.kind), scale);
            field.update(cx, |f, _cx| {
                f.set_composer_width(width);
                f.set_paragraph_typography(font_size, line_height);
            });
        }
    }

    /// One field per paragraph, holding the draft's text; each edit goes to the document's draft.
    fn review_fields(
        &mut self,
        page: &Arc<Page>,
        base_draft: &Arc<Draft>,
        cx: &mut Context<Self>,
    ) -> Vec<Entity<Field>> {
        let draft = self.review_draft_shared(page, base_draft, cx);
        let effective = self.review_effective_width(cx);
        let scale = cx.global::<Settings>().active.scale();
        let widths = paragraph_field_widths(&draft, effective);
        self.review.laid_out = (effective, scale);
        let locked = self.review_correction_pending(cx)
            || self.review_view_stale(cx)
            || self.review_conflict(page, cx).is_some();
        self.review._changes.clear();
        if let Some(shared) = self.shared().cloned() {
            self.review
                ._changes
                .push(cx.observe(&shared, |viewer, _, cx| {
                    viewer.sync_review_read_only(cx);
                }));
            self.review._changes.push(cx.subscribe(
                &shared,
                |viewer, _, change: &ReviewChanged, cx| {
                    if change.source != cx.entity_id() {
                        viewer.follow_review_edit(change.page, cx);
                    }
                },
            ));
        }
        draft
            .paragraphs
            .iter()
            .enumerate()
            .map(|(idx, paragraph)| {
                let label = paragraph_label(cx, paragraph.id);
                let text = paragraph.text.clone();
                let width = widths.get(idx).copied().unwrap_or(effective - 40.0);
                let (font_size, line_height) = review_paragraph_typography(paragraph.kind, scale);
                let field = cx.new(|cx| {
                    let mut field = Field::paragraph(&text, label, width, cx);
                    field.set_paragraph_typography(font_size, line_height);
                    field.direction = field_direction(paragraph);
                    if locked {
                        field.set_read_only(true, cx);
                    }
                    field
                });
                let index = paragraph.id;
                let page = page.clone();
                let base_draft = base_draft.clone();
                let mut previous = (field.read(cx).caret(), text);
                self.review
                    ._changes
                    .push(cx.observe(&field, move |viewer, field, cx| {
                        if viewer.review_read_only(cx) {
                            return;
                        }
                        // Only a caret or text that moved chooses this paragraph. Locking and
                        // unlocking all of them, or a blinking caret, chooses none.
                        let now = (field.read(cx).caret(), field.read(cx).text().to_owned());
                        if field.read(cx).is_composing() {
                            if viewer.review.active != Some(index) {
                                viewer.review.active = Some(index);
                                cx.notify();
                            }
                            return;
                        }
                        if previous == now {
                            return;
                        }
                        let text = now.1.clone();
                        let text_changed = previous.1 != text;
                        previous = now;
                        // A linked edit moved the field, not this pane's selection.
                        if text_changed
                            && viewer
                                .shared()
                                .and_then(|shared| shared.read(cx).review.applicable(&page))
                                .and_then(|draft| draft.paragraphs.get(index))
                                .is_some_and(|paragraph| paragraph.text == text)
                        {
                            return;
                        }
                        let active_changed = viewer.review.active != Some(index);
                        viewer.review.active = Some(index);
                        if !text_changed {
                            if active_changed {
                                cx.notify();
                            }
                            return;
                        }
                        viewer.review_edit_shared(&page, &base_draft, cx, |draft| {
                            if let Some(paragraph) = draft.paragraphs.get(index)
                                && paragraph.text != text
                            {
                                draft.edit(index, text, paragraph.direction);
                            }
                        });
                        viewer.sync_review_field_direction(&page, index, &field, cx);
                    }));
                field
            })
            .collect()
    }

    fn follow_review_edit(&mut self, number: u32, cx: &mut Context<Self>) {
        let Some(Content::Ready { page, fields, .. }) = self.review.content.current() else {
            return;
        };
        if page.number != number || self.review_view_stale(cx) {
            return;
        }
        let Some(draft) = self
            .shared()
            .and_then(|shared| shared.read(cx).review.applicable(page))
        else {
            return;
        };
        let changes: Vec<_> = fields
            .iter()
            .zip(&draft.paragraphs)
            .filter_map(|(field, paragraph)| {
                let current = field.read(cx);
                let direction = field_direction(paragraph);
                let changed = current.paragraph_text() != paragraph.text;
                (changed || current.direction != direction).then(|| {
                    (
                        field.clone(),
                        changed.then(|| paragraph.text.clone()),
                        direction,
                    )
                })
            })
            .collect();
        for (field, text, direction) in changes {
            field.update(cx, |field, cx| {
                if let Some(text) = text {
                    field.sync_text(&text, false, None, cx);
                }
                field.set_paragraph_direction(direction, cx);
            });
        }
        self.sync_direction_select(cx);
        cx.notify();
    }

    fn review_correction_pending(&self, cx: &App) -> bool {
        self.review_applying(cx)
            || self
                .shared()
                .is_some_and(|shared| shared.read(cx).correcting)
    }

    fn review_conflict(&self, page: &Page, cx: &App) -> Option<Arc<Draft>> {
        self.shared()?.read(cx).review.conflict(page).cloned()
    }

    fn review_read_only(&self, cx: &App) -> bool {
        matches!(self.review.content.current(), Some(Content::Ready {page, ..}) if self.review_conflict(page, cx).is_some())
            || self.review_correction_pending(cx)
            || self.review.content.is_waiting()
            || self.review_view_stale(cx)
    }

    /// Text typed where no draft can take it would vanish, so paragraphs kept on screen
    /// while another page or other bytes are read cannot be edited.
    fn sync_review_read_only(&mut self, cx: &mut Context<Self>) {
        let read_only = self.review_read_only(cx);
        let unchanged = match self.review.content.shown() {
            Some(Content::Ready { fields, .. }) => fields
                .first()
                .is_none_or(|field| field.read(cx).is_read_only() == read_only),
            _ => true,
        };
        if unchanged {
            return;
        }
        // Returning to the retained page cancels the read without building new fields.
        // Replay the shared paragraph before accepting input on that earlier copy.
        if !read_only && let Some(Content::Ready { page, .. }) = self.review.content.current() {
            self.follow_review_edit(page.number, cx);
        }
        if let Some(Content::Ready { fields, .. }) = self.review.content.shown() {
            for field in fields {
                field.update(cx, |field, cx| field.set_read_only(read_only, cx));
            }
            cx.notify();
        }
    }

    #[cfg(test)]
    fn review_edit(
        &mut self,
        page: &Page,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Draft),
    ) {
        let (page, base_draft) = match self.review.content.shown() {
            Some(Content::Ready {
                page: shown_page,
                base_draft,
                ..
            }) if shown_page.number == page.number
                && shown_page.digest == page.digest
                && shown_page.text == page.text =>
            {
                (shown_page.clone(), base_draft.clone())
            }
            _ => {
                let page = Arc::new(page.clone());
                let base_draft = Arc::new(Draft::new(&page));
                (page, base_draft)
            }
        };
        self.review_edit_shared(&page, &base_draft, cx, change);
    }

    fn review_edit_shared(
        &mut self,
        page: &Arc<Page>,
        base_draft: &Arc<Draft>,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Draft),
    ) {
        if self.review_read_only(cx) {
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let source = cx.entity_id();
        shared.update(cx, |document, cx| {
            document.edit_review_shared(page, base_draft, change, cx);
            if document.views() > 1 {
                cx.emit(ReviewChanged {
                    source,
                    page: page.number,
                });
            }
        });
        self.sync_direction_select(cx);
        cx.notify();
    }

    /// Locked by an Apply, a Save or other job, or a view still reopening.
    pub(super) fn review_held(&self, cx: &App) -> bool {
        self.review.open
            && (crate::application::update::sealed(cx)
                || self.review_applying(cx)
                || self.review_view_stale(cx)
                || self.tab_busy_active(cx))
    }

    fn review_locked(&self, cx: &App) -> bool {
        self.review.content.is_waiting() || self.review_held(cx)
    }

    /// Controls look locked only after 300 ms, so a quick page turn or Save never flashes them;
    /// `review_activate` refuses a press at once.
    fn review_controls_dimmed(&self, cx: &App) -> bool {
        self.review.content.controls_dimmed()
            || (self.review_held(cx) && self.review_loading.is_shown())
    }

    fn review_tools(&self, cx: &App) -> Vec<(Tool, bool)> {
        let ready = match self.review.content.current() {
            Some(Content::Ready {
                page, base_draft, ..
            }) => {
                let draft = self.review_draft_shared(page, base_draft, cx);
                (!draft.paragraphs.is_empty()).then(|| {
                    let has_correction = review::correction(page, &draft.paragraphs).is_some();
                    (draft, has_correction)
                })
            }
            _ => None,
        };
        self.review_tools_with(
            ready
                .as_ref()
                .map(|(draft, has_correction)| (draft.as_ref(), *has_correction)),
            cx,
        )
    }

    fn review_tools_with(&self, ready: Option<(&Draft, bool)>, cx: &App) -> Vec<(Tool, bool)> {
        let total = self.pages().len();
        let mut tools = vec![
            (Tool::Previous, self.page > 1),
            (Tool::Next, self.page < total),
        ];
        if let Some((draft, has_correction)) = ready
            && !draft.paragraphs.is_empty()
        {
            let active = self.review.active.and_then(|i| draft.paragraphs.get(i));
            let locked = self.review_locked(cx);
            let editable = !self.review_read_only(cx);
            tools.push((Tool::Direction, editable && active.is_some()));
            tools.push((Tool::Undo, editable && !draft.undo.is_empty()));
            tools.push((Tool::Redo, editable && !draft.redo.is_empty()));
            tools.push((
                Tool::Reset,
                editable
                    && active.is_some_and(|p| p.text != p.source || p.direction != Choice::Auto),
            ));
            tools.push((Tool::Copy, true));
            if has_correction {
                tools.push((Tool::Apply, !locked));
            }
            tools.push((Tool::ExportDocx, !locked && !self.exporting()));
        } else {
            tools.push((Tool::Direction, false));
            tools.push((Tool::Undo, false));
            tools.push((Tool::Redo, false));
            tools.push((Tool::Reset, false));
            tools.push((Tool::Copy, false));
            tools.push((Tool::ExportDocx, false));
        }
        tools.push((Tool::Close, true));
        tools
    }

    fn open_review_copy_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Content::Ready {
            page, base_draft, ..
        }) = self.review.content.current()
        else {
            return;
        };
        let draft = self.review_draft_shared(page, base_draft, cx);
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
        let Some(Content::Ready {
            page, base_draft, ..
        }) = self.review.content.current()
        else {
            return;
        };
        let page = page.clone();
        let draft = self.review_draft_shared(&page, base_draft, cx);
        let Some(item) =
            clipboard_item_for_copy(&page, &draft.paragraphs, self.review.active, mode)
        else {
            return;
        };
        cx.write_to_clipboard(item);
        let warn = page.incomplete && (mode != CopyMode::Paragraph || draft.paragraphs.len() == 1);
        self.controls
            .review_copy_notice(warn.then_some(page.number));
        if warn {
            self.review.toast = None;
        } else {
            self.push_review_toast("errors.runtime.copied", false);
        }
        self.input("review", serde_json::json!({"copy": format!("{mode:?}")}));
        cx.notify();
    }

    fn review_activate(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.review_tools(cx).contains(&(tool, true)) {
            return;
        }
        self.input("review", serde_json::json!({"tool": format!("{tool:?}")}));
        match tool {
            Tool::Previous if self.page > 1 => {
                if let Some(popover) = self.review.draft_popover.as_ref() {
                    popover.update(cx, |popover, cx| popover.close(false, window, cx));
                }
                self.jump(self.page - 1);
                self.refresh_review(cx);
                cx.notify();
                return;
            }
            Tool::Next if self.page < self.pages().len() => {
                if let Some(popover) = self.review.draft_popover.as_ref() {
                    popover.update(cx, |popover, cx| popover.close(false, window, cx));
                }
                self.jump(self.page + 1);
                self.refresh_review(cx);
                cx.notify();
                return;
            }
            Tool::Close => {
                self.toggle_review(window, cx);
                return;
            }
            _ => {}
        }
        let Some((
            key,
            Content::Ready {
                page, base_draft, ..
            },
        )) = self.review.content.current_entry()
        else {
            return;
        };
        let key = key.clone();
        let page = page.clone();
        let base_draft = base_draft.clone();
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
                self.review_edit_shared(&page, &base_draft, cx, |draft| match tool {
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
                let fields = self.review_fields(&page, &base_draft, cx);
                self.review.active = active;
                self.review.content.set_ready(
                    key,
                    Content::Ready {
                        page,
                        base_draft,
                        fields,
                    },
                );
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

    fn begin_review_apply(&mut self, attempt: u64, cx: &mut Context<Self>) {
        self.review.applying = Some(attempt);
        self.sync_review_read_only(cx);
    }

    fn finish_review_apply(
        &mut self,
        attempt: u64,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        if self.review.applying != Some(attempt) {
            return;
        }
        self.review.applying = None;
        self.sync_review_read_only(cx);
        match result {
            Ok(()) => {
                self.push_review_toast("textReview.applied", false);
            }
            Err(reason) if reason == "cancelled" => {}
            Err(reason) => {
                crate::app_log::error(&format!("text review apply failed: {reason}"));
                self.push_review_toast_with_detail("textReview.failed", true, Some(reason));
            }
        }
        cx.notify();
    }

    fn review_apply(&mut self, page: Arc<Page>, cx: &mut Context<Self>) {
        if self.review_view_stale(cx) {
            return;
        }
        let Some(shared) = self.shared().cloned() else {
            return;
        };
        let correction = {
            let document = shared.read(cx);
            if self
                .review
                .content
                .current_entry()
                .is_none_or(|((_, generation, _), _)| *generation != document.generation)
            {
                return;
            }
            document.review.correction(&page)
        };
        let Some(correction) = correction else {
            return;
        };
        let Some((attempt, task)) = shared.update(cx, |document, cx| {
            let task = document.apply_correction((*page).clone(), correction, cx)?;
            Some((document.correction_attempt()?, task))
        }) else {
            return;
        };
        self.begin_review_apply(attempt, cx);
        cx.spawn(async move |viewer, cx| {
            let result = task.await;
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.finish_review_apply(attempt, result, cx);
            });
        })
        .detach();
    }

    fn review_overlay_open(&self, cx: &App) -> bool {
        self.review
            .draft_popover
            .as_ref()
            .is_some_and(|popover| popover.read(cx).is_open())
            || self
                .review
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
                    .is_some_and(|f| f.is_focused(window) || f.contains_focused(window, cx))
                || self
                    .review
                    .direction_select
                    .as_ref()
                    .is_some_and(|s| s.focus_handle(cx).is_focused(window))
                || matches!(self.review.content.shown(), Some(Content::Ready { fields, .. })
                    if fields.iter().any(|f| f.focus_handle(cx).is_focused(window))))
    }

    /// Transient PDF-space quads for the focused/selected Text Review paragraph on the active
    /// page, matching Stable's `useReviewHighlight.ts` without mutating selection or search state.
    pub(super) fn review_highlight(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<(usize, Vec<[f64; 8]>)> {
        if !self.review.open {
            return None;
        }
        if window.focused(cx).is_some() && !self.review_focused(window, cx) {
            return None;
        }
        let Some(Content::Ready {
            page, base_draft, ..
        }) = self.review.content.shown()
        else {
            return None;
        };
        if page.number as usize != self.page {
            return None;
        }
        let index = self.review.active?;
        let doc = self.document.as_ref()?;
        let target = base_draft.paragraphs.get(index)?;
        let map = page.word_map.as_ref();
        let order = review::stored_order(map, &base_draft.paragraphs)?;
        if let Some(map) = map
            && order
                .iter()
                .any(|&(i, p)| p.source == target.source && map[i].iter().all(Option::is_none))
            && order
                .iter()
                .any(|&(i, p)| i != index && p.source == target.source)
        {
            return None;
        }
        let preceding: Vec<&str> = order
            .into_iter()
            .take_while(|(i, _)| *i != index)
            .map(|(_, p)| p.source.as_str())
            .collect();
        let quads = doc
            .text
            .review_paragraph_quads(self.page, &preceding, &target.source);
        (!quads.is_empty()).then_some((self.page, quads))
    }

    /// Window-space bounding rects (`[x0, y0, x1, y1]`) for the active Text Review paragraph
    /// highlight on the placed PDF page.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn review_highlight_rects(&self, window: &Window, cx: &App) -> Vec<[f64; 4]> {
        let Some((page, quads)) = self.review_highlight(window, cx) else {
            return Vec::new();
        };
        let Some(doc) = self.document.as_ref() else {
            return Vec::new();
        };
        doc.text.review_quad_rects(page, &quads)
    }

    /// Paints the transient focused-paragraph highlight on the PDF page canvas using theme primary tint.
    pub(super) fn paint_review_highlight(&self, window: &mut Window, theme: Theme, cx: &App) {
        let Some((page, quads)) = self.review_highlight(window, cx) else {
            return;
        };
        if let Some(doc) = self.document.as_ref() {
            // Stable: `color-mix(in srgb, var(--app-primary) 24%, transparent)`.
            doc.text
                .paint_highlight(window, page, &quads, theme.primary.opacity(0.24));
        }
    }

    /// Whether a review paragraph has the keyboard: the document's own shortcuts wait.
    pub(super) fn review_typing(&self, window: &Window, cx: &App) -> bool {
        self.review.open
            && matches!(self.review.content.shown(), Some(Content::Ready { fields, .. })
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
        let fields: Vec<Entity<Field>> = match self.review.content.shown() {
            Some(Content::Ready { fields, .. }) => fields.clone(),
            _ => Vec::new(),
        };
        let in_field = fields
            .iter()
            .position(|f| f.focus_handle(cx).is_focused(window));
        let focus = self
            .review
            .focus
            .clone()
            .expect("an open panel has a focus");
        // A real button owns Enter and Space. The panel itself still handles
        // arrow navigation on pages with no paragraph to focus.
        if in_field.is_none() && !focus.is_focused(window) {
            match key {
                "escape" => {
                    let Some(field) = self.review.active.and_then(|i| fields.get(i)) else {
                        return false;
                    };
                    window.focus(&field.focus_handle(cx), cx);
                }
                "tab" if shift => window.focus_prev(cx),
                "left" => window.focus_prev(cx),
                "tab" | "right" => window.focus_next(cx),
                _ => return false,
            }
            return true;
        }
        let tools = self.review_tools(cx);
        match (key, in_field) {
            ("f6", Some(i))
                if event.keystroke.modifiers == gpui::Modifiers::none()
                    && !fields[i].read(cx).is_composing()
                    && !self.review_read_only(cx) =>
            {
                self.review.active = Some(i);
                let select = self.ensure_direction_select(cx);
                self.sync_direction_select(cx);
                window.focus(&select.focus_handle(cx), cx);
            }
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
                let current = self.review.tool.min(len - 1);
                self.review.tool = if key == "left" {
                    (current + len - 1) % len
                } else {
                    (current + 1) % len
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
                    self.clear_review_selection(true, window, cx);
                } else {
                    window.focus(&self.focus, cx);
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    fn retained_correction(&self, cx: &App) -> Option<(usize, u64, bool, Arc<Draft>)> {
        let ((number, generation, _), content) = self.review.content.current_entry()?;
        if self.review_view_stale(cx)
            || (*number, *generation) != (self.page, self.shown_generation())
        {
            return None;
        }
        let current = match content {
            Content::Ready { page, .. } => Some(page.as_ref()),
            Content::Empty | Content::Unavailable => None,
        };
        let draft = self
            .shared()?
            .read(cx)
            .review
            .retained(*number as u32, current)?;
        Some((
            *number,
            *generation,
            matches!(content, Content::Unavailable),
            draft.clone(),
        ))
    }

    fn previous_correction(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (number, generation, unavailable, expected) = self.retained_correction(cx)?;
        let cache = &mut self.review.previous;
        let key = Arc::downgrade(&expected);
        if cache.as_ref().is_some_and(|(old, _)| !old.ptr_eq(&key)) {
            *cache = None;
        }
        let (_, earlier_text) = cache.get_or_insert_with(|| {
            (
                key,
                expected
                    .paragraphs
                    .iter()
                    .map(|p| p.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n")
                    .into(),
            )
        });
        let earlier_text = earlier_text.clone();
        let copied = earlier_text.clone();
        let copy = ui::IconButton::new("previous-copy", "ph:copy", text(cx, "menu.copy")).on_click(
            cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()));
                viewer.push_review_toast("errors.runtime.copied", false);
                cx.notify();
            }),
        );
        let discard = ui::IconButton::new(
            "previous-discard",
            "ph:trash",
            text(cx, "tabs.discardChanges"),
        )
        .disabled(unavailable || self.review_locked(cx))
        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
            let Some((page, version, false, _)) = viewer.retained_correction(cx) else {
                return;
            };
            if viewer.review_locked(cx) || (page, version) != (number, generation) {
                return;
            }
            if let Some(shared) = viewer.shared() {
                shared.update(cx, |doc, cx| {
                    doc.discard_previous_review(number as u32, &expected, cx)
                });
            }
            cx.notify();
        }));
        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(px(tokens::SPACE_SM))
                .children((!unavailable).then(|| text(cx, "textReview.previousCorrection")))
                .child(div().flex().child(copy).child(discard))
                .child(earlier_text)
                .into_any_element(),
        )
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
        let stacked = self.review_stacked(cx);
        let panel_width = self.review_effective_width(cx);
        self.sync_review_field_widths(cx);
        if let Some(Content::Ready { fields, .. }) = self.review.content.shown()
            && let Some(focused_idx) = fields
                .iter()
                .position(|f| f.focus_handle(cx).is_focused(window))
            && self.review.active != Some(focused_idx)
        {
            self.review.active = Some(focused_idx);
        }
        let draft_popover = self.ensure_draft_popover(cx);
        let direction_select = self.ensure_direction_select(cx);
        let draft = match self.review.content.shown() {
            Some(Content::Ready {
                page, base_draft, ..
            }) => Some((page.clone(), self.review_draft_shared(page, base_draft, cx))),
            _ => None,
        };
        self.sync_direction_select_with(draft.as_ref().map(|(_, d)| d.as_ref()), cx);

        let dark = cx.global::<Settings>().active.dark;
        let theme = Theme::new(dark);
        let palette = crate::ui::contrast::palette(dark);
        let primary_fg: Hsla = rgba(palette.primary_fg).into();
        let primary_hover: Hsla = rgba(palette.primary_hover).into();
        let cell_bg: Hsla = rgba(palette.bg).into();

        let has_correction = draft.as_ref().is_some_and(|(page, draft)| {
            !draft.paragraphs.is_empty() && review::correction(page, &draft.paragraphs).is_some()
        });
        let current_ready = if self.review.content.is_waiting() {
            None
        } else {
            draft
                .as_ref()
                .map(|(_, draft)| (draft.as_ref(), has_correction))
        };
        let tools = self.review_tools_with(current_ready, cx);
        let focused = self
            .review
            .focus
            .as_ref()
            .is_some_and(|f| f.is_focused(window));
        let selected_tool = focused
            .then(|| {
                tools
                    .get(self.review.tool.min(tools.len().saturating_sub(1)))
                    .and_then(|(tool, enabled)| enabled.then_some(*tool))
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

        let has_paragraphs = draft
            .as_ref()
            .is_some_and(|(_, draft)| !draft.paragraphs.is_empty());
        let active_paragraph = draft
            .as_ref()
            .and_then(|(_, draft)| self.review.active.and_then(|i| draft.paragraphs.get(i)));
        let dimmed = self.review_controls_dimmed(cx);
        let scale = cx.global::<Settings>().active.scale();
        let narrow = panel_width < REVIEW_BREAKPOINT_NARROW * scale;
        let medium = panel_width < REVIEW_BREAKPOINT_MEDIUM * scale;
        let title_size = if narrow {
            tokens::TEXT_SIZE_TITLE_MD
        } else {
            tokens::TEXT_SIZE_TITLE_LG
        };
        let xs_btn = px(tokens::CONTROL_HEIGHT_XS * scale);
        let sm_btn = px(tokens::CONTROL_HEIGHT_SM);
        let icon_sm = px(tokens::CONTROL_ICON_SM);
        let highlight_tool = |el: gpui::Div, tool: Tool| {
            el.when(selected_tool == Some(tool), |el| {
                el.rounded(px(tokens::CONTROL_RADIUS))
                    .shadow(keyboard_focus_ring(theme))
            })
        };

        // Title + info button backed by Track H `ui::Popover` showing `textReview.draft`
        // inside a `tokens::REVIEW_POPOVER_MAX_WIDTH` (`256px`) body.
        let draft_text = text(cx, "textReview.draft");
        let draft_popover_click = draft_popover.clone();
        let draft_popover_open = draft_popover.read(cx).is_open();
        let draft_info_button = div()
            .debug_selector(|| "review-draft-info-trigger".into())
            .flex_none()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                ui::popover(
                    &draft_popover,
                    "review-draft-popover",
                    draft_text.clone(),
                    ui::IconButton::new("review-draft-info", "ph:info", draft_text.clone())
                        .size(xs_btn)
                        .icon_size(icon_sm)
                        .open(draft_popover_open)
                        .on_click(move |_, window, cx| {
                            draft_popover_click
                                .update(cx, |popover, cx| popover.toggle(window, cx));
                        }),
                    div()
                        .id("review-draft-popover-text")
                        .max_w(px(tokens::REVIEW_POPOVER_MAX_WIDTH))
                        .p(px(tokens::SPACE_9XL))
                        .text_size(px(tokens::FONT_SIZE_SM))
                        .line_height(px((tokens::FONT_SIZE_SM * tokens::LINE_HEIGHT_SM).round()))
                        .text_color(theme.text)
                        .child(div().min_w_0().whitespace_normal().child(draft_text)),
                    cx,
                )
                .side(ui::PopoverSide::Bottom)
                .align(ui::PopoverAlign::Start),
            );
        let title_cluster = div()
            .flex()
            .items_center()
            .gap(px(tokens::SPACE_SM))
            .min_w_0()
            .child(
                div()
                    .id("review-title")
                    .debug_selector(|| "review-title".into())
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
                    .debug_selector(|| "review-page-caption".into())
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

        // Rule 2: controls stay in place on every page (dimmed when unavailable
        // or after 300 ms while waiting for a replacement read, never removed).
        let tools_row = {
            let editable = has_paragraphs && !dimmed;
            let can_undo = editable && draft.as_ref().is_some_and(|(_, d)| !d.undo.is_empty());
            let can_redo = editable && draft.as_ref().is_some_and(|(_, d)| !d.redo.is_empty());
            let can_reset = editable
                && active_paragraph
                    .is_some_and(|p| p.text != p.source || p.direction != Choice::Auto);
            let can_copy = has_paragraphs && !dimmed;
            let can_export = has_paragraphs && !dimmed && !self.exporting();

            let direction_control = highlight_tool(
                div()
                    .debug_selector(|| "review-direction".into())
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        ui::select(
                            &direction_select,
                            "review-direction",
                            text(cx, "textReview.direction"),
                            cx,
                        )
                        .compact()
                        .fit_content()
                        .disabled(!editable || active_paragraph.is_none()),
                    ),
                Tool::Direction,
            );

            let undo_button = highlight_tool(
                div()
                    .debug_selector(|| "review-undo".into())
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        ui::IconButton::new(
                            "review-undo",
                            "ph:arrow-counter-clockwise",
                            text(cx, "toolbar.undo"),
                        )
                        .size(xs_btn)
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
                    .debug_selector(|| "review-redo".into())
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        ui::IconButton::new(
                            "review-redo",
                            "ph:arrow-clockwise",
                            text(cx, "toolbar.redo"),
                        )
                        .size(xs_btn)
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
                .debug_selector(|| "review-reset".into())
                .role(Role::Button)
                .aria_label(SharedString::from(reset_label.clone()))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .h(xs_btn)
                .px(px(tokens::SPACE_3XL))
                .rounded(px(tokens::CONTROL_RADIUS))
                .border_1()
                .border_color(gpui::transparent_black())
                .text_size(px(tokens::FONT_SIZE_XS * scale))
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
                    .control_states(theme.raised, false)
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
            let mut copy_button = div()
                .id("review-copy")
                .debug_selector(|| "review-copy".into())
                .role(Role::Button)
                .aria_label(SharedString::from(copy_label.clone()))
                .aria_expanded(copy_open)
                .relative()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(tokens::SPACE_SM))
                .h(xs_btn)
                .px(px(tokens::SPACE_6XL))
                .rounded(px(tokens::CONTROL_RADIUS))
                .bg(theme.chrome)
                .border_1()
                .border_color(if copy_open {
                    theme.primary
                } else {
                    theme.strong_border
                })
                .text_size(px(tokens::FONT_SIZE_XS * scale))
                .text_color(theme.text)
                .whitespace_nowrap()
                .when(selected_tool == Some(Tool::Copy), |el| {
                    el.shadow(keyboard_focus_ring(theme))
                        .aria_active_descendant()
                })
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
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
            copy_button = if can_copy {
                copy_button
                    .keyboard_control(theme)
                    .control_states(theme.raised, if copy_open { Held::Open } else { Held::Off })
                    .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        viewer.review_activate(Tool::Copy, window, cx);
                    }))
            } else {
                copy_button
                    .opacity(tokens::OPACITY_DISABLED)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            };

            let export_label = text(cx, "toolbar.exportDocx");
            let mut export_button = div()
                .id("review-exportdocx")
                .debug_selector(|| "review-exportdocx".into())
                .role(Role::Button)
                .aria_label(SharedString::from(export_label.clone()))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .h(xs_btn)
                .px(px(tokens::SPACE_6XL))
                .rounded(px(tokens::CONTROL_RADIUS))
                .bg(theme.primary)
                .border_1()
                .border_color(theme.primary)
                .text_size(px(tokens::FONT_SIZE_XS * scale))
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
                .debug_selector(|| "review-actions".into())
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
                    .debug_selector(|| "review-tools".into())
                    .flex()
                    .when(narrow, |el| el.flex_col())
                    .when(!narrow, |el| el.flex_row().flex_wrap().items_center())
                    .flex_1()
                    .min_w_0()
                    .gap(px(tokens::SPACE_3XL))
                    .child(edit_group)
                    .child(action_group),
            )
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

        let apply_or_note: Option<AnyElement> = if let Some((_, draft)) = &draft
            && !draft.paragraphs.is_empty()
        {
            if has_correction {
                let apply_label = text(cx, "textReview.apply");
                let mut apply_button = div()
                    .id("review-apply")
                    .debug_selector(|| "review-apply".into())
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
                apply_button = if !dimmed {
                    apply_button
                        .keyboard_control(theme)
                        .control_states(theme.raised, false)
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
                        .message(Voice::Status, text(cx, "textReview.exportOnly"))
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
            .debug_selector(|| "review-header".into())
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

        let waiting_shown = self.review.content.waiting_shown();
        let content_width = (panel_width - 2.0 * REVIEW_BODY_PADDING_X).max(120.0);
        let previous = self.previous_correction(cx);
        let body = match (self.review.content.shown(), &draft) {
            (Some(Content::Ready { fields, .. }), Some((_, draft)))
                if !draft.paragraphs.is_empty() || previous.is_some() =>
            {
                let mut list = div()
                    .id("review-paragraphs")
                    .debug_selector(|| "review-paragraphs".into())
                    .flex()
                    .flex_col()
                    .gap(px(tokens::SPACE_3XL))
                    .flex_1()
                    .min_h_0()
                    .p(px(REVIEW_BODY_PADDING_X))
                    .children(previous);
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
                list.overflow_y_scrollbar().into_any_element()
            }
            (shown, _) => {
                let key = match shown {
                    None => waiting_shown.then_some("common.loading"),
                    Some(Content::Unavailable) => Some("textReview.unavailable"),
                    Some(Content::Empty | Content::Ready { .. }) => Some("errors.ocr.noText"),
                };
                div()
                    .id("review-empty")
                    .message(Voice::Status, key.map(|k| text(cx, k)).unwrap_or_default())
                    .flex_1()
                    .min_h_0()
                    .p(px(tokens::SPACE_9XL))
                    .text_size(px(tokens::FONT_SIZE_SM))
                    .text_color(theme.muted)
                    .flex()
                    .flex_col()
                    .children(key.map(|k| text(cx, k)))
                    .children(previous)
                    .overflow_y_scrollbar()
                    .into_any_element()
            }
        };

        let reading_w = self.reading_width(cx);
        let min_w = clamp_review_width(REVIEW_WIDTH_MIN, reading_w);
        let max_w = clamp_review_width(REVIEW_WIDTH_MAX, reading_w).max(min_w);
        let default_w = if reading_w > 0.0 {
            clamp_review_width(((reading_w - ui::Sash::GAP) * 0.5).round(), reading_w)
        } else {
            REVIEW_WIDTH_DEFAULT
        };
        let entity = cx.entity();
        let sash = ui::Sash::new(
            self.review_sash_id(),
            SharedString::from(text(cx, "textReview.resize")),
            gpui::Axis::Horizontal,
            0.0,
            ui::SashPanel::After,
            [ui::SashAdjacent::Scrollbar, ui::SashAdjacent::Panel],
            panel_width,
            min_w..=max_w,
            default_w,
            move |next, change, _, cx| {
                entity.update(cx, |viewer, cx| {
                    let next = if change == ui::SashChange::Finished {
                        next.round()
                    } else {
                        next
                    };
                    viewer.review.width = Some(next);
                    viewer.sync_review_field_widths(cx);
                    cx.notify();
                });
            },
        );

        let panel = div()
            .id("text-review")
            .role(Role::Region)
            .aria_label(SharedString::from(text(cx, "textReview.title")))
            .flex()
            .flex_col()
            .when(stacked, |el| el.flex_1().w_full().min_w_0().min_h_0())
            .when(!stacked, |el| el.flex_none().w(px(panel_width)).h_full())
            .min_h_0()
            .bg(theme.overlay)
            .when_some(self.review.focus.clone(), |s, focus| s.track_focus(&focus))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, _: &MouseDownEvent, window, cx| {
                    viewer.clear_review_selection(true, window, cx);
                }),
            )
            .child(header)
            .child(body);

        if stacked {
            Some(
                div()
                    .id("text-review-host")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(panel)
                    .into_any_element(),
            )
        } else {
            Some(
                div()
                    .id("text-review-host")
                    .flex()
                    .flex_row()
                    .flex_none()
                    .h_full()
                    .min_h_0()
                    .relative()
                    .child(ui::Sash::placeholder(gpui::Axis::Horizontal))
                    .child(panel)
                    .child(sash)
                    .into_any_element(),
            )
        }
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
        let field_focus = field.focus_handle(cx);
        div()
            .id(("review-paragraph", id))
            .debug_selector(move || format!("review-paragraph-{id}"))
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
                cx.listener(move |viewer, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if !field_focus.is_focused(window) {
                        window.focus(&field_focus, cx);
                    }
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
pub(super) mod tests {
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
    use gpui::{Keystroke, Modifiers, TestAppContext, point};
    use std::fs;

    fn sequential_word_map(layout: &Layout) -> crate::ocr::layout::WordMap {
        let mut next = 0usize;
        let mut map = Vec::new();
        for region in &layout.regions {
            let mut push = |paragraphs: &[String]| {
                for paragraph in paragraphs {
                    let count = crate::ocr::layout::split_words(paragraph).len();
                    map.push((next..next + count).map(Some).collect());
                    next += count;
                }
            };
            match &region.table {
                Some(table) => {
                    for cell in &table.cells {
                        push(&cell.paragraphs);
                    }
                }
                None => {
                    for column in &region.columns {
                        push(column);
                    }
                }
            }
        }
        map
    }

    pub(in crate::viewport) fn sample_page(text: &str, layout: Option<Layout>) -> Page {
        let word_map = layout.as_ref().map(sequential_word_map);
        Page {
            incomplete: false,
            number: 1,
            text: text.to_owned(),
            layout,
            word_map,
            digest: "review-test-digest".to_owned(),
        }
    }

    pub(in crate::viewport) fn ready_review_page(
        viewer: &mut Viewer,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Viewer>,
    ) {
        if !viewer.review.open {
            viewer.toggle_review(window, cx);
        }
        viewer.review.content.cancel_pending();
        viewer.review_read(Ok(Read::Page(page)), cx);
    }

    #[test]
    fn review_width_clamping_bounds_narrow_and_wide_panes() {
        // Unknown pane width clamps to REVIEW_WIDTH_MIN..=REVIEW_WIDTH_MAX.
        assert_eq!(clamp_review_width(120.0, 0.0), REVIEW_WIDTH_MIN);
        assert_eq!(clamp_review_width(400.0, 0.0), 400.0);
        assert_eq!(clamp_review_width(1200.0, 0.0), REVIEW_WIDTH_MAX);

        // Wide pane permits the full width range.
        assert_eq!(clamp_review_width(200.0, 1600.0), REVIEW_WIDTH_MIN);
        assert_eq!(clamp_review_width(540.0, 1600.0), 540.0);
        assert_eq!(clamp_review_width(1400.0, 1600.0), REVIEW_WIDTH_MAX);

        // Medium pane caps width so the document canvas keeps REVIEW_MIN_VIEWER_WIDTH.
        let medium_max = 600.0 - REVIEW_MIN_VIEWER_WIDTH - ui::Sash::GAP;
        assert_eq!(clamp_review_width(600.0, 600.0), medium_max);
        assert_eq!(clamp_review_width(300.0, 600.0), 300.0);

        // Narrow pane shrinks below 280 so the review panel never clips past the pane.
        let narrow = clamp_review_width(400.0, 360.0);
        assert!(narrow < REVIEW_WIDTH_MIN);
        assert!(narrow + ui::Sash::GAP <= 360.0);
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
    fn text_read_while_another_window_was_drawn_has_the_size_of_its_own(cx: &mut TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("review-two-displays", cx);
        cx.update(|_, cx| {
            cx.global_mut::<Settings>().active.follow_display_for_test();
        });
        let other = cx.add_window(|_, _| gpui::Empty);
        let mut other = gpui::VisualTestContext::from_window(other.into(), cx);
        other.simulate_scale_factor_change(2.0);
        cx.simulate_scale_factor_change(1.0);
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                Settings::follow_display(window, cx);
                window.refresh();
                window.draw(cx).clear(cx);
            });
        };
        let line = |cx: &gpui::VisualTestContext| {
            cx.read(|cx| {
                let Some(Content::Ready { fields, .. }) = view.read(cx).review.content.shown()
                else {
                    panic!("expected ready review state");
                };
                fields[0].read(cx).paragraph_line_height()
            })
        };
        let page = sample_page("Intro paragraph", None);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_pane(gpui::size(px(1280.0), px(800.)));
                ready_review_page(viewer, page.clone(), window, cx);
            })
        });
        draw(cx);
        let own = line(cx);

        draw(&mut other);
        view.update(cx, |viewer, cx| {
            viewer.review_read(Ok(Read::Page(page)), cx)
        });
        draw(cx);
        assert_eq!(line(cx), own);
        let _ = fs::remove_dir_all(dir);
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
                    viewer.set_pane(gpui::size(px(1280.0), px(800.)));
                    ready_review_page(viewer, page, window, cx);
                    let Some(Content::Ready { fields, .. }) = viewer.review.content.shown() else {
                        panic!("expected ready review state");
                    };
                    (
                        viewer.review_effective_width(cx),
                        fields[0].read(cx).layout_width(),
                        fields[1].read(cx).layout_width(),
                        fields[2].read(cx).layout_width(),
                    )
                });
                window.draw(cx).clear(cx);
                res
            });
        assert_eq!(initial_w, 640.0);
        assert!(
            initial_span_w > initial_single_w * 1.5,
            "col_span=2 cell ({initial_span_w}) should be wider than col_span=1 cell ({initial_single_w})"
        );

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_pane(gpui::size(px(900.0), px(800.)));
                assert_eq!(viewer.review_effective_width(cx), 450.0);
            });
        });

        // Dragging the left sash leftward widens the right-docked review panel and reflows Fields.
        cx.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, _| {
                viewer.set_pane(gpui::size(px(1280.0), px(800.)));
            });
            window.draw(cx).clear(cx);
        });
        let sash_id = cx.read(|cx| view.read(cx).review_sash_id());
        let center = cx
            .read(|cx| crate::ui::sash::painted_sash(sash_id, cx).unwrap())
            .line
            .center();
        let to = point(center.x - px(60.0), center.y);
        cx.simulate_mouse_down(center, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        let (wider_w, wider_prose_w, wider_span_w) = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            view.read_with(cx, |viewer, cx| {
                let Some(Content::Ready { fields, .. }) = viewer.review.content.shown() else {
                    panic!("expected ready review state");
                };
                (
                    viewer.review_effective_width(cx),
                    fields[0].read(cx).layout_width(),
                    fields[1].read(cx).layout_width(),
                )
            })
        });
        assert_eq!(wider_w, 700.0);
        assert!(wider_prose_w > initial_prose_w + 50.0);
        assert!(wider_span_w > initial_span_w + 30.0);

        // Narrowing above the vertical-stack breakpoint clamps side-by-side width and reflows fields.
        let (clamped_w, clamped_prose_w, stacked_at_700) = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_pane(gpui::size(px(700.0), px(800.)));
                viewer.sync_review_field_widths(cx);
                let Some(Content::Ready { fields, .. }) = viewer.review.content.shown() else {
                    panic!("expected ready review state");
                };
                (
                    viewer.review_effective_width(cx),
                    fields[0].read(cx).layout_width(),
                    viewer.review_stacked(cx),
                )
            })
        });
        assert!(!stacked_at_700);
        assert_eq!(clamped_w, 700.0 - REVIEW_MIN_VIEWER_WIDTH - ui::Sash::GAP);
        assert!(clamped_prose_w < wider_prose_w);

        // Narrowing below Stable's vertical-stack breakpoint stacks below the page at full width.
        let (stacked_w, stacked_at_500) = cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_pane(gpui::size(px(500.0), px(800.)));
                viewer.sync_review_field_widths(cx);
                (viewer.review_effective_width(cx), viewer.review_stacked(cx))
            })
        });
        assert!(stacked_at_500);
        assert_eq!(stacked_w, 500.0);

        // Closing and reopening keeps the user's chosen width (700.0).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_pane(gpui::size(px(1280.0), px(800.)));
                viewer.toggle_review(window, cx);
                assert!(!viewer.review_open());
                viewer.toggle_review(window, cx);
                assert!(viewer.review_open());
                assert_eq!(viewer.review_effective_width(cx), 700.0);
            });
        });

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn review_paragraph_uses_frameless_body_typography_starts_at_top_and_stacks_when_narrow(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = tab::tests::editable_tab("review-long-text", cx);
        let long_text = (1..=18)
            .map(|i| format!("Line {i}: long paragraph content for scrolling and top alignment."))
            .collect::<Vec<_>>()
            .join("\n");
        let page = sample_page(&long_text, None);
        let metrics = cx.update(|window, cx| {
            let m = view.update(cx, |viewer, cx| {
                viewer.set_pane(gpui::size(px(1000.0), px(800.)));
                ready_review_page(viewer, page, window, cx);
                assert!(!viewer.review_stacked(cx));
                let Some(Content::Ready { fields, .. }) = viewer.review.content.shown() else {
                    panic!("expected ready review state");
                };
                fields[0].read(cx).paragraph_metrics()
            });
            window.draw(cx).clear(cx);
            m
        });
        assert!(metrics.0, "paragraph field must be frameless (bare)");
        assert_eq!(metrics.1, 0, "paragraph must start at offset 0 (top)");
        assert!(
            (metrics.2 - tokens::TEXT_SIZE_CONTROL).abs() < 0.01,
            "paragraph must use body control font size, got {}",
            metrics.2
        );
        assert!(
            (metrics.3 - (tokens::TEXT_SIZE_CONTROL * 1.7).round()).abs() < 0.01,
            "paragraph must use 1.7 line height, got {}",
            metrics.3
        );
        // At narrow 680x760 125% (544 logical px < 648), Text Review stacks vertically.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_pane(gpui::size(px(544.0), px(800.)));
                assert!(viewer.review_stacked(cx));
            });
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn review_header_rows_follow_interface_size(cx: &mut TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("review-header-rows", cx);
        for (width, split_actions) in [(637., false), (447., true)] {
            cx.update(|window, cx| {
                cx.update_global::<Settings, _>(|s, _| {
                    s.active.set_scale_override_for_test(Some(1.25))
                });
                view.update(cx, |viewer, cx| {
                    viewer.set_pane(gpui::size(px(1280.0), px(800.)));
                    viewer.review.width = Some(width);
                    ready_review_page(viewer, sample_page("Review text", None), window, cx);
                });
                window.draw(cx).clear(cx);
            });
            let title = cx.debug_bounds("review-title").unwrap();
            let tools = cx.debug_bounds("review-tools").unwrap();
            let actions = cx.debug_bounds("review-actions").unwrap();
            assert!(tools.origin.y >= title.bottom());
            if split_actions {
                assert_eq!(actions.origin.x, tools.origin.x);
                assert!(actions.origin.y > tools.origin.y);
            } else {
                assert_eq!(actions.origin.y, tools.origin.y);
            }
        }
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
                let Some(Content::Ready { page, fields, .. }) = viewer.review.content.shown()
                else {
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
                viewer.clear_review_selection(true, window, cx);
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
    fn review_copy_warns_about_incomplete_text(cx: &mut TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("review-copy-partial", cx);
        view.update_in(cx, |viewer, window, cx| {
            let mut page = seeded_paragraphs_page(&["Readable", "More"]);
            page.incomplete = true;
            ready_review_page(viewer, page, window, cx);
            viewer.review.active = Some(0);
            viewer.review_copy(CopyMode::Paragraph, cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("Readable")
            );
            assert_eq!(viewer.controls.copy_notice_key(), None);
            viewer.review_copy(CopyMode::Lines, cx);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("Readable\nMore")
            );
            assert_eq!(
                viewer.controls.copy_notice_key(),
                Some("errors.copy.partial")
            );
        });
        std::fs::remove_dir_all(dir).unwrap();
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
            let first_revision = copy_toast.revision;

            // Copy again while the success is visible; same animation/card key,
            // fresh revision and callback. The previous callback is stale.
            view.update(cx, |viewer, cx| viewer.review_copy(CopyMode::Paragraph, cx));
            let repeated = view.read(cx).review_toast("tab-1", &view, cx).unwrap();
            assert_eq!(repeated.id, first_id);
            assert!(repeated.revision.is_some());
            assert_ne!(repeated.revision, first_revision);
            if let Some(old_dismiss) = copy_toast.on_dismiss.clone() {
                old_dismiss(window, cx);
            }
            assert_eq!(
                view.read(cx)
                    .review_toast("tab-1", &view, cx)
                    .unwrap()
                    .revision,
                repeated.revision
            );

            // Dismissing clears it; the next copy must be a distinct event.
            if let Some(on_dismiss) = repeated.on_dismiss.clone() {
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
            assert_eq!(second_toast.id, first_id);
            assert_ne!(second_toast.revision, repeated.revision);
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
                        viewer.set_pane(gpui::size(px(1280.0), px(800.)));
                        viewer.review.width = Some(width);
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
                viewer.push_review_toast_with_detail(
                    "textReview.failed",
                    true,
                    Some("engine write failed".into()),
                );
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
            assert_eq!(failed.details.as_deref(), Some("engine write failed"));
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

    fn seeded_paragraphs_page(paragraphs: &[&str]) -> Page {
        let layout = Layout {
            regions: vec![LayoutRegion {
                columns: vec![paragraphs.iter().map(|p| (*p).to_owned()).collect()],
                direction: Direction::Ltr,
                kind: None,
                heading_level: None,
                table: None,
            }],
        };
        Page {
            incomplete: false,
            number: 1,
            text: paragraphs.join("\n"),
            word_map: Some(sequential_word_map(&layout)),
            layout: Some(layout),
            digest: "review-digest".into(),
        }
    }

    fn open_seeded_review(viewer: &mut Viewer, page: Page, cx: &mut Context<Viewer>) {
        viewer.review.open = true;
        viewer.review.focus = Some(cx.focus_handle());
        viewer.review_read(Ok(Read::Page(page)), cx);
    }

    impl Viewer {
        /// A real paragraph with the catalog read supplied by the recovery test.
        pub(crate) fn first_review_field_for_test(
            &mut self,
            page: Page,
            cx: &mut Context<Self>,
        ) -> Entity<Field> {
            open_seeded_review(self, page, cx);
            paragraph_fields(self)[0].clone()
        }
    }

    fn paragraph_fields(viewer: &Viewer) -> Vec<Entity<Field>> {
        match viewer.review.content.shown() {
            Some(Content::Ready { fields, .. }) => fields.clone(),
            _ => panic!("expected review state to be Ready"),
        }
    }

    #[gpui::test]
    fn only_the_last_view_asks_about_unapplied_text(cx: &mut TestAppContext) {
        use crate::workspace::close::{Confirmations, Decision, Scope};
        let (root, view, cx) = tab::tests::editable_tab("review-close", cx);
        let page = seeded_paragraphs_page(&["A word"]);
        view.update_in(cx, |viewer, window, cx| {
            open_seeded_review(viewer, page.clone(), cx);
            viewer.review_edit(&page, cx, |draft| {
                draft.edit(0, "A correction".into(), Choice::Rtl)
            });
            let answers = Confirmations::default();
            assert_eq!(
                viewer.may_close(Scope::Tab, true, &answers, window, cx),
                Decision::Ready
            );
            assert_eq!(
                viewer.may_close(Scope::Tab, false, &answers, window, cx),
                Decision::Prompted
            );
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        view.update_in(cx, |viewer, window, cx| {
            assert_eq!(
                viewer.review_draft(&page, cx).paragraphs[0].text,
                "A correction"
            );
            viewer.review_edit(&page, cx, |draft| draft.step(true));
            assert_eq!(
                viewer.may_close(Scope::Quit, false, &Confirmations::default(), window, cx),
                Decision::Ready
            );
        });
        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    fn replacing_review_text_reflows_auto_but_respects_explicit_direction(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::EntityInputHandler;
        let (_dir, view, cx) = tab::tests::editable_tab("review-direction-edit", cx);
        let page = seeded_paragraphs_page(&["ABC"]);
        view.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx)
        });
        cx.run_until_parked();
        let field = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[0].clone());

        for (choice, text, expected_right) in [
            (Choice::Auto, "שלום", true),
            (Choice::Auto, "Abc", false),
            (Choice::Ltr, "שלום", false),
            (Choice::Rtl, "Abc", true),
        ] {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.review.active = Some(0);
                    viewer.apply_review_direction(choice, cx);
                });
                field.update(cx, |field, cx| {
                    field.select_everything(window, cx);
                    field.replace_text_in_range(None, text, window, cx);
                });
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                field.update(cx, |field, cx| {
                    let width = field.width;
                    let bounds =
                        Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(width), px(80.)));
                    let rects = field.selection_bounds_for_range(
                        0..text.encode_utf16().count(),
                        bounds,
                        window,
                        cx,
                    );
                    assert!(!rects.is_empty());
                    let left = rects
                        .iter()
                        .map(|r| f32::from(r.left()))
                        .fold(width, f32::min);
                    assert_eq!(
                        left > width / 2.,
                        expected_right,
                        "selected glyphs: {choice:?}, left={left}, width={width}"
                    );
                });
                let draft = view.read(cx).review_draft(&page, cx);
                assert_eq!(draft.paragraphs[0].direction, choice);
                assert_eq!(draft.paragraphs[0].text, text);
            });
        }
    }

    #[gpui::test]
    fn selecting_text_in_an_older_review_field_keeps_the_shared_edit(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("review-stale-field", cx);
        let page = seeded_paragraphs_page(&["Old text"]);
        view.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx)
        });
        cx.run_until_parked();
        let field = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[0].clone());
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.review_edit(&page, cx, |draft| {
                    draft.edit(0, "Shared edit".into(), Choice::Auto)
                });
            });
            field.update(cx, |field, cx| field.select_everything(window, cx));
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert_eq!(
                viewer.review_draft(&page, cx).paragraphs[0].text,
                "Shared edit"
            );
        });
    }

    #[gpui::test]
    fn review_keyboard_middle_paragraph_round_trip(cx: &mut TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("review-middle", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                ready_review_page(
                    viewer,
                    seeded_paragraphs_page(&["One", "Two", "Three"]),
                    window,
                    cx,
                );
            });
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes("tab tab home right");
        let field = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[1].clone());
        let caret = cx.update(|window, cx| {
            assert!(field.focus_handle(cx).is_focused(window));
            field.read(cx).caret()
        });
        cx.simulate_keystrokes("f6");
        cx.update(|window, cx| {
            let review = &view.read(cx).review;
            assert_eq!(review.active, Some(1));
            assert!(
                review
                    .direction_select
                    .as_ref()
                    .unwrap()
                    .focus_handle(cx)
                    .is_focused(window)
            );
        });
        cx.simulate_keystrokes("enter end enter");
        view.read_with(cx, |viewer, cx| {
            let page = seeded_paragraphs_page(&["One", "Two", "Three"]);
            let draft = viewer.review_draft(&page, cx);
            assert_eq!(draft.paragraphs[0].direction, Choice::Auto);
            assert_eq!(draft.paragraphs[1].direction, Choice::Rtl);
            assert_eq!(draft.paragraphs[2].direction, Choice::Auto);
        });
        cx.simulate_keystrokes("escape");
        cx.update(|window, cx| {
            assert!(field.focus_handle(cx).is_focused(window));
            assert_eq!(field.read(cx).caret(), caret);
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn review_keyboard_language_change_keeps_composition(cx: &mut TestAppContext) {
        use crate::shell::catalog::{Strings, language};
        use gpui::EntityInputHandler;
        let (dir, view, cx) = tab::tests::editable_tab("review-language", cx);
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            cx.global_mut::<Settings>().active.strings = Strings::new(language("en"));
            view.update(cx, |viewer, cx| {
                ready_review_page(
                    viewer,
                    seeded_paragraphs_page(&["One", "Two", "Three"]),
                    window,
                    cx,
                );
            });
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes("tab tab");
        cx.update(|window, cx| {
            let field = paragraph_fields(view.read(cx))[1].clone();
            assert!(field.focus_handle(cx).is_focused(window));
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "に", Some(1..1), window, cx)
            });
            window.draw(cx).clear(cx);
            assert!(
                ui::a11y_nodes(window)
                    .values()
                    .any(|n| n["aria"]["label"] == "Paragraph 2")
            );
            cx.global_mut::<Settings>().active.strings = Strings::new(language("de"));
            view.update(cx, |_, cx| cx.notify());
            window.draw(cx).clear(cx);
            assert!(field.focus_handle(cx).is_focused(window));
            assert!(field.read(cx).is_composing());
            for i in 1..=3 {
                assert!(
                    ui::a11y_nodes(window)
                        .values()
                        .any(|n| n["aria"]["label"] == format!("Absatz {i}"))
                );
            }
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn both_panes_explain_and_lock_a_replaced_layer_until_page_discard(cx: &mut TestAppContext) {
        let (pair, cx) = tab::tests::linked(cx, "review-previous");
        let (left, right, dir) = pair.read_with(cx, |pair, _| {
            (pair.a.clone(), pair.b.clone(), pair.dir.clone())
        });
        let original = seeded_paragraphs_page(&["Earlier text"]);
        let new = seeded_paragraphs_page(&["Recognized again"]);
        let shared = left.read_with(cx, |viewer, _| viewer.shared().unwrap().clone());
        shared.update(cx, |doc, cx| {
            doc.edit_review_shared(
                &Arc::new(original.clone()),
                &Arc::new(Draft::new(&original)),
                |draft| {
                    draft.edit(0, "Kept text".into(), Choice::Auto);
                },
                cx,
            );
        });
        for view in [&left, &right] {
            view.update(cx, |viewer, cx| {
                open_seeded_review(viewer, new.clone(), cx);
                assert!(paragraph_fields(viewer)[0].read(cx).is_read_only());
                assert!(viewer.previous_correction(cx).is_some());
                let mut incomplete = new.clone();
                incomplete.incomplete = true;
                for read in [Read::Unavailable, Read::Empty, Read::Page(incomplete)] {
                    let unavailable = matches!(read, Read::Unavailable);
                    viewer.review_read(Ok(read), cx);
                    assert_eq!(viewer.retained_correction(cx).unwrap().2, unavailable);
                    assert!(viewer.previous_correction(cx).is_some());
                    assert_eq!(
                        viewer.review.previous.as_ref().unwrap().1.to_string(),
                        "Kept text"
                    );
                }
                viewer.review_read(Ok(Read::Page(original.clone())), cx);
                assert!(viewer.previous_correction(cx).is_none());
                viewer.review_read(Ok(Read::Page(new.clone())), cx);
            });
        }
        shared.update(cx, |doc, cx| {
            let expected = doc.review.conflict(&new).unwrap().clone();
            assert_eq!(expected.paragraphs[0].text, "Kept text");
            assert!(doc.discard_previous_review(new.number, &expected, cx));
        });
        cx.run_until_parked();
        for view in [&left, &right] {
            view.update(cx, |viewer, cx| {
                assert!(!paragraph_fields(viewer)[0].read(cx).is_read_only());
                assert!(viewer.previous_correction(cx).is_none());
            });
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn linked_review_edits_keep_both_corrections_and_share_undo(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler;

        let (pair, cx) = tab::tests::linked(cx, "review-linked-corrections");
        let page = seeded_paragraphs_page(&["Helo Wold"]);
        let (left, right, dir) = pair.read_with(cx, |pair, _| {
            (pair.a.clone(), pair.b.clone(), pair.dir.clone())
        });
        for view in [&left, &right] {
            view.update(cx, |viewer, cx| {
                open_seeded_review(viewer, page.clone(), cx)
            });
        }
        // Correct a different word of the same paragraph in each pane.
        for (view, range, word) in [(&left, 0..4, "Help"), (&right, 5..9, "Word")] {
            cx.update(|window, cx| {
                assert_eq!(
                    view.read(cx).review.active,
                    None,
                    "a peer edit does not select a paragraph"
                );
                let field = paragraph_fields(view.read(cx))[0].clone();
                field.update(cx, |field, cx| {
                    field.replace_text_in_range(Some(range), word, window, cx)
                });
            });
            cx.run_until_parked();
        }
        let check = |cx: &App, text: &str, words: usize| {
            for view in [&left, &right] {
                let viewer = view.read(cx);
                assert_eq!(paragraph_fields(viewer)[0].read(cx).text(), text);
                let document = viewer.shared().unwrap().read(cx);
                let correction = document.review.correction(&page).unwrap();
                assert_eq!(correction["words"].as_array().unwrap().len(), words);
            }
        };
        cx.read(|cx| check(cx, "Help Word", 2));
        for (tool, expected, count) in [(Tool::Undo, "Help Wold", 1), (Tool::Redo, "Help Word", 2)]
        {
            left.update_in(cx, |viewer, window, cx| {
                viewer.review_activate(tool, window, cx)
            });
            cx.run_until_parked();
            cx.read(|cx| check(cx, expected, count));
        }
        left.update(cx, |viewer, cx| {
            viewer.apply_review_direction(Choice::Rtl, cx)
        });
        cx.run_until_parked();
        right.read_with(cx, |viewer, cx| {
            assert_eq!(
                paragraph_fields(viewer)[0].read(cx).direction,
                BaseDirection::Rtl
            );
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn returning_before_a_linked_page_read_finishes_keeps_both_edits(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler;

        let (pair, cx) = tab::tests::linked(cx, "review-held-peer-edit");
        let page = seeded_paragraphs_page(&["Helo Wold"]);
        let (left, right, dir) = pair.read_with(cx, |pair, _| {
            (pair.a.clone(), pair.b.clone(), pair.dir.clone())
        });
        for view in [&left, &right] {
            view.update(cx, |viewer, cx| {
                open_seeded_review(viewer, page.clone(), cx)
            });
        }
        // Start the real kept-page transition but withhold page two until we have turned back.
        let (release, held) = futures::channel::oneshot::channel::<()>();
        let retained = right.update(cx, |viewer, cx| {
            let field = paragraph_fields(viewer)[0].clone();
            let mut key = viewer.review.content.shown_key().unwrap().clone();
            key.0 = 2;
            viewer.jump(2);
            assert!(viewer.review.content.load_async(
                key,
                cx,
                |viewer| Some(&mut viewer.review.content),
                move || async move {
                    let _ = held.await;
                },
                |viewer, _, (), cx| viewer.build_review_content(Ok(Read::Empty), cx),
            ));
            viewer.refresh_review(cx);
            assert!(field.read(cx).is_read_only());
            field
        });
        cx.update(|window, cx| {
            let first = paragraph_fields(left.read(cx))[0].clone();
            first.update(cx, |field, cx| {
                field.replace_text_in_range(Some(0..4), "Help", window, cx)
            });
        });
        cx.run_until_parked();
        left.update(cx, |viewer, cx| {
            viewer.apply_review_direction(Choice::Rtl, cx)
        });
        cx.run_until_parked();
        right.update_in(cx, |viewer, window, cx| {
            assert!(viewer.review.content.is_waiting());
            viewer.review_activate(Tool::Previous, window, cx);
            assert_eq!(paragraph_fields(viewer)[0], retained);
            let field = retained.read(cx);
            assert!(!field.is_read_only());
            assert_eq!(field.text(), "Help Wold");
            assert_eq!(field.direction, BaseDirection::Rtl);
        });
        let _ = release.send(());
        cx.run_until_parked();
        cx.update(|window, cx| {
            retained.update(cx, |field, cx| {
                field.replace_text_in_range(Some(5..9), "Word", window, cx)
            });
        });
        cx.run_until_parked();
        cx.read(|cx| {
            for view in [&left, &right] {
                let viewer = view.read(cx);
                assert_eq!(paragraph_fields(viewer)[0].read(cx).text(), "Help Word");
                let draft = viewer.review_draft(&page, cx);
                assert_eq!(draft.paragraphs[0].text, "Help Word");
                assert_eq!(draft.paragraphs[0].direction, Choice::Rtl);
                assert_eq!(draft.undo.len(), 3);
            }
        });
        fs::remove_dir_all(dir).unwrap();
    }

    // The file worker can ask the window for a handover. Draining GPUI
    // once does not establish that the worker has answered.
    fn wait_for_apply(left: &Entity<Viewer>, cx: &mut gpui::VisualTestContext) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            if cx.read(|cx| left.read(cx).review.applying.is_none()) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "Apply did not settle");
            std::thread::yield_now();
        }
    }

    #[gpui::test]
    fn applying_a_correction_locks_the_other_review_until_the_answer(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler;

        cx.executor().allow_parking();
        let (pair, cx) = tab::tests::linked(cx, "review-linked-apply");
        let page = seeded_paragraphs_page(&["Helo Wold"]);
        let (left, right, dir) = pair.read_with(cx, |pair, _| {
            (pair.a.clone(), pair.b.clone(), pair.dir.clone())
        });
        left.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx);
            viewer.review_edit(&page, cx, |draft| {
                draft.edit(0, "Help Wold".into(), Choice::Auto)
            });
        });
        right.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx)
        });
        cx.run_until_parked();

        // Admit Apply, then deliver input to the other view before the worker's answer.
        left.update(cx, |viewer, cx| {
            viewer.review_apply(Arc::new(page.clone()), cx)
        });
        cx.update(|window, cx| {
            let viewer = right.read(cx);
            let document = viewer.shared().unwrap().read(cx);
            assert!(document.correcting);
            assert!(viewer.review_tools(cx).contains(&(Tool::Undo, false)));
            let field = paragraph_fields(viewer)[0].clone();
            field.update(cx, |field, cx| {
                assert!(field.is_read_only());
                field.replace_text_in_range(Some(5..9), "Word", window, cx);
                assert_eq!(field.text(), "Help Wold");
            });
        });
        // The test document has no OCR layer. A refused correction releases both views.
        wait_for_apply(&left, cx);
        right.read_with(cx, |viewer, cx| {
            let field = paragraph_fields(viewer)[0].clone();
            assert!(!field.read(cx).is_read_only());
            assert_eq!(
                viewer.review_draft(&page, cx).paragraphs[0].text,
                "Help Wold"
            );
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn text_review_blocks_paragraph_edits_while_apply_is_in_flight(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler;

        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("review-applying-readonly", cx);
        let page = seeded_paragraphs_page(&["Helo World"]);

        view.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx)
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        let field = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[0].clone());
        let expected_page = Arc::new(page.clone());
        let expected_base = Arc::new(Draft::new(&expected_page));

        // Normal editing works before Apply starts.
        cx.update(|window, cx| {
            window.focus(&field.focus_handle(cx), cx);
            field.update(cx, |field, cx| {
                assert!(!field.is_read_only());
                assert!(field.accepts_text_input(window, cx));
                field.replace_text_in_range(Some(0..4), "Hello", window, cx);
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert_eq!(field.read(cx).text(), "Hello World");
            assert_eq!(
                viewer.review_draft(&page, cx).paragraphs[0].text,
                "Hello World"
            );
        });

        // Start Apply: fields become read-only and reject typing, IME, editing actions, and stray draft edits.
        view.update(cx, |viewer, cx| {
            viewer.begin_review_apply(0, cx);
            assert!(viewer.review.applying.is_some());
        });
        cx.run_until_parked();

        let secondary_x = if cfg!(target_os = "macos") {
            "cmd-x"
        } else {
            "ctrl-x"
        };
        let secondary_v = if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        };
        let secondary_z = if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        };
        let secondary_shift_z = if cfg!(target_os = "macos") {
            "cmd-shift-z"
        } else {
            "ctrl-shift-z"
        };

        cx.update(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("PASTED".into()));
            window.focus(&field.focus_handle(cx), cx);
            field.update(cx, |field, cx| {
                assert!(field.is_read_only());
                assert!(!field.accepts_text_input(window, cx));
                field.replace_text_in_range(None, " EXTRA", window, cx);
                field.replace_and_mark_text_in_range(None, "IME", None, window, cx);
                field.select_everything(window, cx);
            });
        });
        cx.simulate_keystrokes(&format!(
            "backspace delete enter {secondary_x} {secondary_v} {secondary_z} {secondary_shift_z}"
        ));
        view.update(cx, |viewer, cx| {
            viewer.review_edit(&page, cx, |draft| {
                draft.edit(0, "Stray edit".into(), Choice::Auto);
            });
            // Rebuilt fields while applying stay read-only too.
            let rebuilt = viewer.review_fields(&expected_page, &expected_base, cx);
            assert!(rebuilt[0].read(cx).is_read_only());
            let key = viewer
                .review
                .content
                .shown_key()
                .cloned()
                .expect("seeded key");
            viewer.review.content.set_ready(
                key,
                Content::Ready {
                    page: expected_page.clone(),
                    base_draft: expected_base.clone(),
                    fields: rebuilt,
                },
            );
        });
        cx.run_until_parked();

        let field = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[0].clone());
        view.read_with(cx, |viewer, cx| {
            assert_eq!(field.read(cx).text(), "Hello World");
            assert_eq!(
                viewer.review_draft(&page, cx).paragraphs[0].text,
                "Hello World"
            );
        });

        // Apply error clears read-only, routes the failure toast, and re-enables editing.
        view.update(cx, |viewer, cx| {
            viewer.finish_review_apply(0, Err("engine".into()), cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert!(viewer.review.applying.is_none());
            assert!(!field.read(cx).is_read_only());
            let toast = viewer
                .review
                .toast
                .as_ref()
                .expect("expected failure toast");
            assert_eq!((toast.key, toast.error), ("textReview.failed", true));
            assert_eq!(toast.detail.as_deref(), Some("engine"));
            let emitted = viewer.collect_toasts("tab-1", &view, cx);
            assert!(
                emitted.iter().any(|t| t.tone == ToastTone::Error
                    && t.title.as_ref() == text(cx, "textReview.failed"))
            );
        });
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                assert!(field.accepts_text_input(window, cx));
                field.replace_text_in_range(None, "!", window, cx);
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert_eq!(field.read(cx).text(), "!Hello World");
            assert_eq!(
                viewer.review_draft(&page, cx).paragraphs[0].text,
                "!Hello World"
            );
        });

        // Apply success also clears read-only and routes the applied toast intact.
        view.update(cx, |viewer, cx| {
            viewer.begin_review_apply(0, cx);
            viewer.finish_review_apply(0, Ok(()), cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert!(viewer.review.applying.is_none());
            assert!(!field.read(cx).is_read_only());
            let toast = viewer
                .review
                .toast
                .as_ref()
                .expect("expected applied toast");
            assert_eq!((toast.key, toast.error), ("textReview.applied", false));
            let emitted = viewer.collect_toasts("tab-1", &view, cx);
            assert!(emitted.iter().any(|t| t.tone == ToastTone::Success
                && t.title.as_ref() == text(cx, "textReview.applied")));
        });

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn review_does_not_record_uncommitted_ime_text(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler;

        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("review-ime-history", cx);
        let page = seeded_paragraphs_page(&["original text", "second paragraph"]);
        view.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx)
        });
        cx.refresh().unwrap();
        cx.run_until_parked();
        let field = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[0].clone());
        let assert_original = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |viewer, cx| {
                let draft = viewer.review_draft(&page, cx);
                assert_eq!(draft.paragraphs[0].text, "original text");
                assert!(draft.undo.is_empty());
            });
        };
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(Some(0..8), "漢字", None, window, cx);
            });
        });
        cx.run_until_parked();
        assert_original(cx);
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(None, "", None, window, cx);
            });
        });
        cx.run_until_parked();
        assert_original(cx);
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_and_mark_text_in_range(Some(0..8), "漢字", None, window, cx);
                field.unmark_text(window, cx);
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            let draft = viewer.review_draft(&page, cx);
            assert_eq!(draft.paragraphs[0].text, "漢字 text");
            assert_eq!(draft.undo.len(), 1);
        });
        view.update_in(cx, |viewer, window, cx| {
            viewer.review_activate(Tool::Undo, window, cx);
        });
        cx.run_until_parked();
        assert_original(cx);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn text_review_undo_then_caret_click_preserves_redo(cx: &mut gpui::TestAppContext) {
        use gpui::EntityInputHandler;

        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("review-undo-caret-redo", cx);
        let page = seeded_paragraphs_page(&["original text", "second paragraph"]);

        view.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx)
        });
        cx.refresh().unwrap();
        cx.run_until_parked();

        // 1. Edit paragraph 0.
        let field = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[0].clone());
        cx.update(|window, cx| {
            field.update(cx, |field, cx| {
                field.replace_text_in_range(Some(0..8), "updated", window, cx);
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert_eq!(
                viewer.review_draft(&page, cx).paragraphs[0].text,
                "updated text"
            );
        });

        // 2. Undo the edit.
        view.update_in(cx, |viewer, window, cx| {
            viewer.review_activate(Tool::Undo, window, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            let draft = viewer.review_draft(&page, cx);
            assert_eq!(draft.paragraphs[0].text, "original text");
            assert_eq!(draft.redo.len(), 1);
        });

        // 3. Move caret in paragraph 0 (simulating a click that notifies observers)
        //    and also exercise a no-op Draft::edit directly.
        let field_after_undo = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[0].clone());
        cx.update(|window, cx| {
            field_after_undo.update(cx, |field, cx| {
                field.set_selected_text_range(3..3, window, cx);
            });
        });
        cx.run_until_parked();
        view.update(cx, |viewer, cx| {
            viewer.review_edit(&page, cx, |draft| {
                draft.edit(0, "original text".into(), Choice::Auto);
            });
        });
        view.read_with(cx, |viewer, cx| {
            let draft = viewer.review_draft(&page, cx);
            assert_eq!(draft.paragraphs[0].text, "original text");
            assert_eq!(
                draft.redo.len(),
                1,
                "caret move and no-op edit must keep the redo stack intact"
            );
        });

        // 4. Moving into paragraph 1 without editing text updates `active` while preserving redo.
        let second_field = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[1].clone());
        cx.update(|window, cx| {
            second_field.update(cx, |field, cx| {
                field.set_selected_text_range(2..2, window, cx);
            });
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert_eq!(
                viewer.review.active,
                Some(1),
                "moving into another paragraph without editing must update active"
            );
            assert_eq!(
                viewer.review_draft(&page, cx).redo.len(),
                1,
                "moving into another paragraph without editing must preserve redo"
            );
        });

        // 5. Redo restores the edit on paragraph 0.
        view.update_in(cx, |viewer, window, cx| {
            viewer.review_activate(Tool::Redo, window, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            let draft = viewer.review_draft(&page, cx);
            assert_eq!(draft.paragraphs[0].text, "updated text");
            assert!(draft.redo.is_empty());
            assert_eq!(paragraph_fields(viewer)[0].read(cx).text(), "updated text");
        });

        // 6. After moving into paragraph 1 without editing, Direction applies to paragraph 1.
        let second_after_redo = view.read_with(cx, |viewer, _| paragraph_fields(viewer)[1].clone());
        cx.update(|window, cx| {
            second_after_redo.update(cx, |field, cx| {
                field.set_selected_text_range(1..1, window, cx);
            });
        });
        cx.run_until_parked();
        view.update_in(cx, |viewer, _window, cx| {
            assert_eq!(viewer.review.active, Some(1));
            viewer.apply_review_direction(Choice::Ltr, cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            let draft = viewer.review_draft(&page, cx);
            assert_eq!(draft.paragraphs[0].direction, Choice::Auto);
            assert_eq!(draft.paragraphs[1].direction, Choice::Ltr);
        });

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn review_draft_popover_opens_and_dismisses_without_layout_shift(cx: &mut TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("review-draft-popover", cx);
        let page = seeded_paragraphs_page(&["Draft paragraph"]);

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                ready_review_page(viewer, page, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        // Closed initially; trigger is rendered with stable bounds.
        assert!(cx.debug_bounds("review-draft-popover-content").is_none());
        let trigger_bounds = cx
            .debug_bounds("review-draft-info-trigger")
            .expect("draft info trigger must be mounted");

        // Clicking the info trigger opens the popover without shifting the trigger.
        cx.simulate_click(trigger_bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        assert!(view.read_with(cx, |viewer, cx| {
            viewer
                .review
                .draft_popover
                .as_ref()
                .is_some_and(|p| p.read(cx).is_open())
        }));
        let content_bounds = cx
            .debug_bounds("review-draft-popover-content")
            .expect("draft popover surface must mount when open");
        assert!(
            f32::from(content_bounds.size.width) <= tokens::REVIEW_POPOVER_MAX_WIDTH + 4.0,
            "popover width ({:?}) must stay bounded by REVIEW_POPOVER_MAX_WIDTH",
            content_bounds.size.width
        );
        assert_eq!(
            cx.debug_bounds("review-draft-info-trigger").unwrap(),
            trigger_bounds,
            "opening the popover must not shift the trigger"
        );

        // Escape dismisses the popover and leaves Text Review open.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(view.read_with(cx, |viewer, cx| {
            viewer.review_open()
                && !viewer
                    .review
                    .draft_popover
                    .as_ref()
                    .is_some_and(|p| p.read(cx).is_open())
        }));
        assert!(cx.debug_bounds("review-draft-popover-content").is_none());

        // Reopen and dismiss via outside click.
        cx.simulate_click(trigger_bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("review-draft-popover-content").is_some());

        cx.simulate_click(point(px(100.0), px(200.0)), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(view.read_with(cx, |viewer, cx| {
            !viewer
                .review
                .draft_popover
                .as_ref()
                .is_some_and(|p| p.read(cx).is_open())
        }));
        assert!(cx.debug_bounds("review-draft-popover-content").is_none());

        // Reopen and dismiss via panel close.
        cx.simulate_click(trigger_bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("review-draft-popover-content").is_some());

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.toggle_review(window, cx));
            window.draw(cx).clear(cx);
        });
        assert!(!view.read_with(cx, |viewer, _| viewer.review_open()));
        assert!(cx.debug_bounds("review-draft-popover-content").is_none());

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn review_previous_and_next_stay_functional_on_empty_unavailable_and_loading_pages(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = tab::tests::editable_tab("review-prev-next-blank", cx);
        let page_count = view.read_with(cx, |viewer, _| viewer.pages().len());
        assert!(
            page_count >= 2,
            "editable_tab fixture must have at least 2 pages"
        );

        // Open Text Review on page 1 and put it in Empty state: Next is enabled,
        // Prev disabled, and all header tools stay present in place (dimmed).
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.toggle_review(window, cx);
                viewer.review.content.cancel_pending();
                viewer.review_read(Ok(Read::Empty), cx);
                assert_eq!(
                    viewer.review_tools(cx),
                    vec![
                        (Tool::Previous, false),
                        (Tool::Next, true),
                        (Tool::Direction, false),
                        (Tool::Undo, false),
                        (Tool::Redo, false),
                        (Tool::Reset, false),
                        (Tool::Copy, false),
                        (Tool::ExportDocx, false),
                        (Tool::Close, true),
                    ]
                );
            });
            window.draw(cx).clear(cx);
        });
        // Header tools stay rendered on pages without text.
        for sel in [
            "review-direction",
            "review-undo",
            "review-redo",
            "review-reset",
            "review-copy",
            "review-exportdocx",
        ] {
            assert!(
                cx.debug_bounds(sel).is_some(),
                "tool `{sel}` must stay rendered (dimmed) on a page without text"
            );
        }

        // Stepping Next from an Empty page moves to page 2 without closing Text Review.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.review_activate(Tool::Next, window, cx);
                assert!(viewer.review_open());
                assert_eq!(viewer.page, 2);
                // While waiting for page 2, Previous and Close stay enabled and shown content stays kept.
                assert!(viewer.review.content.is_waiting());
                assert_eq!(
                    viewer.review_tools(cx),
                    vec![
                        (Tool::Previous, true),
                        (Tool::Next, 2 < page_count),
                        (Tool::Direction, false),
                        (Tool::Undo, false),
                        (Tool::Redo, false),
                        (Tool::Reset, false),
                        (Tool::Copy, false),
                        (Tool::ExportDocx, false),
                        (Tool::Close, true),
                    ]
                );
                // Unavailable state also keeps Previous/Next functional and tools in place.
                viewer.review.content.cancel_pending();
                viewer.review_read(Ok(Read::Unavailable), cx);
                assert_eq!(
                    viewer.review_tools(cx),
                    vec![
                        (Tool::Previous, true),
                        (Tool::Next, 2 < page_count),
                        (Tool::Direction, false),
                        (Tool::Undo, false),
                        (Tool::Redo, false),
                        (Tool::Reset, false),
                        (Tool::Copy, false),
                        (Tool::ExportDocx, false),
                        (Tool::Close, true),
                    ]
                );
            });
            window.draw(cx).clear(cx);
        });

        // Stepping Previous via keyboard from Unavailable page returns to page 1.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let focus = viewer.review.focus.clone().unwrap();
                window.focus(&focus, cx);
                viewer.review.tool = 9; // Simulate shrinking from a Ready page's tool index.
                let right = KeyDownEvent {
                    keystroke: Keystroke::parse("right").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                // Clamped at Close (index 2) -> right wraps cleanly to Previous (index 0).
                assert!(viewer.review_key(&right, window, cx));
                assert_eq!(viewer.review.tool, 0);
                let enter = KeyDownEvent {
                    keystroke: Keystroke::parse("enter").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                };
                assert!(viewer.review_key(&enter, window, cx));
                assert!(viewer.review_open());
                assert_eq!(viewer.page, 1);
            });
            window.draw(cx).clear(cx);
        });

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn review_highlight_follows_apply_on_an_old_left_first_layer(cx: &mut TestAppContext) {
        check_ledger_highlights(false, cx);
    }

    #[gpui::test]
    fn review_highlight_follows_apply_on_a_right_first_layer(cx: &mut TestAppContext) {
        check_ledger_highlights(true, cx);
    }

    fn check_ledger_highlights(right_first: bool, cx: &mut TestAppContext) {
        use crate::selection::{Inventory, layer::PageData};
        let (dir, view, cx) = tab::tests::editable_tab("review-ledger", cx);
        let page = review::tests::ledger(right_first, "10");
        let xs = if right_first {
            [300., 100.]
        } else {
            [100., 300.]
        };
        let items = xs.map(|x| {
            serde_json::json!({
                "str":"12", "dir":"ltr", "transform":[20.,0.,0.,20.,x,700.],
                "width":40., "height":20., "fontName":"f1", "hasEOL":true
            })
        });
        let inventory = Inventory::from_data(serde_json::json!({
            "kind":"text", "content":{"items":items, "styles":{}}
        }))
        .unwrap();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let text = &mut viewer.document.as_mut().unwrap().text;
                assert!(text.request(viewer.generation, 1).is_some());
                assert_eq!(
                    text.receive(viewer.generation, Some(PageData::Text(inventory))),
                    Some(1)
                );
                ready_review_page(viewer, page.clone(), window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        for (id, selector) in ["review-paragraph-0", "review-paragraph-1"]
            .into_iter()
            .enumerate()
        {
            let cell = cx.debug_bounds(selector).unwrap();
            cx.simulate_click(cell.center(), Modifiers::none());
            cx.run_until_parked();
            cx.update(|window, cx| {
                let viewer = view.read(cx);
                assert_eq!(viewer.review.active, Some(id));
                let mut draft = viewer.review_draft(&page, cx);
                draft.edit(id, "14".into(), Choice::Auto);
                let change = review::correction(&page, &draft.paragraphs).unwrap();
                let word = change["words"][0]["index"].as_u64().unwrap() as usize;
                let (_, boxes) = viewer.review_highlight(window, cx).unwrap();
                assert_eq!(boxes.len(), 1);
                assert_eq!(boxes[0][0], xs[word]);
            });
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn review_focused_paragraph_highlights_on_pdf_page_and_clears_cleanly(cx: &mut TestAppContext) {
        use crate::selection::{Inventory, layer::PageData};

        let (dir, view, cx) = tab::tests::editable_tab("review-pdf-highlight", cx);
        let text_data = serde_json::json!({
            "kind": "text",
            "content": {
                "items": [
                    {
                        "str": "Alpha beta",
                        "dir": "ltr",
                        "transform": [20.0, 0.0, 0.0, 20.0, 100.0, 700.0],
                        "width": 100.0,
                        "height": 20.0,
                        "fontName": "f1",
                        "hasEOL": true
                    },
                    {
                        "str": "Alpha beta",
                        "dir": "ltr",
                        "transform": [20.0, 0.0, 0.0, 20.0, 100.0, 620.0],
                        "width": 100.0,
                        "height": 20.0,
                        "fontName": "f1",
                        "hasEOL": false
                    }
                ],
                "styles": {
                    "f1": { "ascent": 0.8, "descent": -0.2 }
                }
            }
        });
        let make_inventory = || Inventory::from_data(text_data.clone()).expect("valid inventory");
        let page = seeded_paragraphs_page(&["Alpha beta", "Alpha beta"]);

        // Place page 1 and load its text inventory into document.text without touching selection.
        let bounds = Bounds::new(point(px(0.0), px(0.0)), gpui::size(px(800.0), px(900.0)));
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.prepare(bounds, 1.0, false, cx);
                let generation = viewer.generation;
                let doc = viewer.document.as_mut().expect("document");
                assert!(doc.text.request(generation, 1).is_some());
                assert_eq!(
                    doc.text
                        .receive(generation, Some(PageData::Text(make_inventory())),),
                    Some(1)
                );
                ready_review_page(viewer, page.clone(), window, cx);
                // No paragraph selected yet -> no highlight rects.
                assert!(viewer.review_highlight_rects(window, cx).is_empty());
            });
            window.draw(cx).clear(cx);
        });

        // Focusing paragraph 0 computes its highlight rect; focusing duplicate paragraph 1
        // uses the preceding-paragraph offset to highlight the second line further down the page.
        let (rect0, rect1) = cx.update(|window, cx| {
            let rects = view.update(cx, |viewer, cx| {
                let fields = paragraph_fields(viewer);
                viewer.review.active = Some(0);
                window.focus(&fields[0].focus_handle(cx), cx);
                let r0 = viewer.review_highlight_rects(window, cx);
                assert_eq!(r0.len(), 1, "paragraph 0 must produce one highlight rect");
                assert!(
                    !viewer.document.as_ref().unwrap().text.has_selection(),
                    "review highlight must not mutate user text selection"
                );

                // Editing paragraph 0's text keeps the highlight anchored to paragraph.source.
                viewer.review_edit(&page, cx, |draft| {
                    draft.edit(0, "Edited alpha".into(), Choice::Auto);
                });
                let r0_after_edit = viewer.review_highlight_rects(window, cx);
                assert_eq!(r0_after_edit, r0);

                // Select duplicate paragraph 1 -> lower on the page (larger window y).
                viewer.review.active = Some(1);
                window.focus(&fields[1].focus_handle(cx), cx);
                let r1 = viewer.review_highlight_rects(window, cx);
                assert_eq!(r1.len(), 1, "paragraph 1 must produce one highlight rect");
                (r0[0], r1[0])
            });
            window.draw(cx).clear(cx);
            rects
        });
        assert!(
            rect1[1] > rect0[1] + 10.0,
            "duplicate paragraph 1 ({rect1:?}) must highlight below paragraph 0 ({rect0:?})"
        );

        // Moving focus outside Text Review clears the highlight immediately.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                window.focus(&viewer.focus, cx);
                assert!(
                    viewer.review_highlight_rects(window, cx).is_empty(),
                    "moving focus outside Text Review must clear the PDF highlight"
                );
            });
        });

        // Restoring focus to paragraph 1 restores the highlight, then clearing selection clears it.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let fields = paragraph_fields(viewer);
                window.focus(&fields[1].focus_handle(cx), cx);
                assert_eq!(viewer.review_highlight_rects(window, cx).len(), 1);

                viewer.clear_review_selection(true, window, cx);
                assert!(
                    viewer.review_highlight_rects(window, cx).is_empty(),
                    "clearing selection must clear the PDF highlight"
                );

                // Re-select paragraph 0, then step to page 2 -> highlight clears immediately.
                viewer.review.active = Some(0);
                window.focus(&fields[0].focus_handle(cx), cx);
                assert_eq!(viewer.review_highlight_rects(window, cx).len(), 1);
                viewer.review_activate(Tool::Next, window, cx);
                assert!(
                    viewer.review_highlight_rects(window, cx).is_empty(),
                    "changing page must clear the PDF highlight"
                );
            });
        });

        // Return to page 1, re-place its text inventory, select paragraph 0, then close Text Review -> highlight clears.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.jump(1);
                viewer.prepare(bounds, 1.0, false, cx);
                let generation = viewer.generation;
                let doc = viewer.document.as_mut().expect("document");
                if doc.text.request(generation, 1).is_some() {
                    let _ = doc
                        .text
                        .receive(generation, Some(PageData::Text(make_inventory())));
                }
                ready_review_page(viewer, page, window, cx);
                let fields = paragraph_fields(viewer);
                viewer.review.active = Some(0);
                window.focus(&fields[0].focus_handle(cx), cx);
                assert_eq!(viewer.review_highlight_rects(window, cx).len(), 1);
                viewer.toggle_review(window, cx);
                assert!(
                    viewer.review_highlight_rects(window, cx).is_empty(),
                    "closing Text Review must clear the PDF highlight"
                );
            });
            window.draw(cx).clear(cx);
        });

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn stale_linked_view_waits_for_page_map_before_reading_editing_or_applying_review(
        cx: &mut TestAppContext,
    ) {
        use crate::history::pages::PageMap;

        let (dir, view, cx) = tab::tests::editable_tab("review-stale-linked-view", cx);
        let page1 = seeded_paragraphs_page(&["Original alpha"]);
        let mut page2 = seeded_paragraphs_page(&["Moved beta"]);
        page2.number = 2;

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                ready_review_page(viewer, page1.clone(), window, cx);
                assert!(matches!(
                    viewer.review.content.shown(),
                    Some(Content::Ready { .. })
                ));
                assert!(!viewer.review_locked(cx));
            });
        });

        // Another view moves pages: the shared document advances to a newer generation while this
        // linked view still shows the old PDF at its old page ordinal.
        let shared = cx.update(|_, cx| view.read(cx).shared().cloned().expect("shared document"));
        cx.update(|_, cx| {
            shared.update(cx, |doc, cx| {
                doc.commit_moved(PageMap::reorder(&[1, 0]).unwrap(), cx);
            });
            view.update(cx, |viewer, cx| {
                assert_ne!(
                    viewer.shown_generation(),
                    shared.read(cx).generation,
                    "linked view has not followed the page map yet"
                );
                viewer.refresh_review(cx);
                assert!(
                    viewer.review.content.wanted_key().is_none(),
                    "stale view must not read the new PDF at the old page position"
                );
                assert!(
                    matches!(viewer.review.content.shown(), Some(Content::Ready { .. })),
                    "stale view keeps prior content painted without blanking while waiting for page map"
                );
                assert!(
                    viewer.review_locked(cx),
                    "stale view must lock Text Review until it follows the page map"
                );

                // A late or direct read while stale must not replace the shown page.
                viewer.review_read(Ok(Read::Page(page2.clone())), cx);
                assert!(matches!(
                    viewer.review.content.shown(),
                    Some(Content::Ready { page, .. }) if page.number == 1
                ));

                // Edits and Apply while stale must be refused.
                viewer.review_edit(&page2, cx, |draft| {
                    draft.edit(0, "Wrong beta".into(), Choice::Auto);
                });
                assert_eq!(
                    shared.read(cx).review.get(&page2).paragraphs[0].text,
                    "Moved beta",
                    "stale view must not record review edits before following the page map"
                );

                // Even if another view already has a correction on the page, this stale view
                // must not Apply it before catching up.
                shared.update(cx, |doc, _| {
                    let mut draft = Draft::new(&page2);
                    draft.edit(0, "Edited beta".into(), Choice::Auto);
                    doc.review.put(&page2, draft);
                });
                viewer.review_apply(Arc::new(page2.clone()), cx);
                assert!(
                    viewer.review.applying.is_none() && !shared.read(cx).correcting,
                    "stale view must not start Apply before following the page map"
                );

                // Once the view finishes following the page map, review unlocks and edits work.
                viewer.finish_reopen_for_test(shared.read(cx).generation);
                assert!(!viewer.review_locked(cx));
                viewer.review_read(Ok(Read::Page(page2.clone())), cx);
                assert!(matches!(
                    viewer.review.content.shown(),
                    Some(Content::Ready { page, .. }) if page.number == 2
                ));
                viewer.review_edit(&page2, cx, |draft| {
                    draft.edit(0, "Fixed beta".into(), Choice::Auto);
                });
                assert_eq!(
                    shared.read(cx).review.get(&page2).paragraphs[0].text,
                    "Fixed beta"
                );
                assert!(shared.read(cx).review.correction(&page2).is_some());
            });
        });

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn kept_paragraphs_take_typing_only_when_a_draft_can_take_it(cx: &mut TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("review-kept-typing", cx);
        let page = seeded_paragraphs_page(&["First", "Second"]);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_pane(gpui::size(px(1200.0), px(800.0)));
                ready_review_page(viewer, page.clone(), window, cx);
            });
            window.draw(cx).clear(cx);
        });
        let fields = cx.read(|cx| match view.read(cx).review.content.shown() {
            Some(Content::Ready { fields, .. }) => fields.clone(),
            _ => panic!("expected a ready page"),
        });
        let locked = |cx: &App| fields.iter().all(|field| field.read(cx).is_read_only());

        // Turning away and back before the other page is read keeps the same paragraphs.
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.review_activate(Tool::Next, window, cx);
                assert!(viewer.review.content.is_waiting() && locked(cx));
                viewer.review_activate(Tool::Previous, window, cx);
                assert!(!viewer.review.content.is_waiting() && !locked(cx));
            });
        });
        // The same after the view was behind the document for a moment.
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.begin_reopen_for_test();
                viewer.refresh_review(cx);
                assert!(locked(cx));
                viewer.finish_reopen_for_test(viewer.shown_generation());
                viewer.refresh_review(cx);
                assert!(!locked(cx));
            });
        });
        cx.read(|cx| assert_eq!(view.read(cx).review.active, None));

        // Typing still reaches the draft.
        cx.update(|window, cx| {
            fields[0].update(cx, |field, cx| field.set_text("First edited", window, cx))
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let viewer = view.read(cx);
            assert_eq!(viewer.review.active, Some(0));
            assert_eq!(
                viewer.review_draft(&page, cx).paragraphs[0].text,
                "First edited"
            );
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn text_review_tools_and_content_stay_stable_across_every_frame_on_page_turn(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = tab::tests::editable_tab("review-every-frame", cx);
        let page1 = seeded_paragraphs_page(&["First page paragraph"]);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_pane(gpui::size(px(1200.0), px(800.0)));
                ready_review_page(viewer, page1.clone(), window, cx);
            });
        });

        let tool_selectors = [
            "review-tools",
            "review-direction",
            "review-undo",
            "review-redo",
            "review-reset",
            "review-copy",
            "review-exportdocx",
        ];

        // Page turn from a Ready page onto another page: every header tool must stay
        // present on EVERY single frame from the immediate post-action frame through
        // every executor step until settled (catching the 1-frame flash from .5).
        let frames = crate::ui::kept::assert_stable_across_frames(cx, &tool_selectors, |cx| {
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    viewer.review_activate(Tool::Next, window, cx);
                    assert_eq!(viewer.page, 2);
                    // While page 2 is still loading, shown() keeps page 1's text painted
                    // and current() is None so commands cannot act on page 1.
                    assert!(viewer.review.content.is_waiting());
                    assert!(viewer.review.content.current().is_none());
                    assert!(matches!(
                        viewer.review.content.shown(),
                        Some(Content::Ready { page, .. }) if page.number == 1
                    ));
                    // Controls stay undimmed during the first 300ms.
                    assert!(!viewer.review.content.controls_dimmed());
                });
            });
        });
        assert!(frames.len() >= 3);
        // Even on page 2 (which has no OCR text in this fixture -> Empty), every header
        // tool stays in place (dimmed, never removed).
        for (i, sel) in tool_selectors.iter().enumerate() {
            assert!(
                frames.last().unwrap()[i],
                "header tool `{sel}` must stay in place even when the destination page has no text"
            );
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_save_refuses_review_tools_at_once_but_dims_them_only_when_it_lasts(
        cx: &mut TestAppContext,
    ) {
        let (dir, view, cx) = tab::tests::editable_tab("review-save-dim", cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_pane(gpui::size(px(1200.0), px(800.0)));
                ready_review_page(viewer, seeded_paragraphs_page(&["Text"]), window, cx);
                assert!(!viewer.review_controls_dimmed(cx));
                let shared = viewer.shared().unwrap().clone();
                shared.update(cx, |shared, _| shared.saving = true);
                viewer.sync_loading_delays(cx);

                assert!(viewer.review_tools(cx).contains(&(Tool::ExportDocx, false)));
                assert!(!viewer.review_controls_dimmed(cx), "a short Save flashed");
                viewer.review_activate(Tool::ExportDocx, window, cx);
                assert!(viewer.dialog_kind().is_none(), "Export opened in a Save");

                viewer
                    .review_loading
                    .force_elapsed_for_test(ui::motion::LOADING_REVEAL_DELAY);
                assert!(viewer.review_controls_dimmed(cx));
                let shared = viewer.shared().unwrap().clone();
                shared.update(cx, |shared, _| shared.saving = false);
                viewer.sync_loading_delays(cx);
                assert!(!viewer.review_controls_dimmed(cx));
                viewer.review_activate(Tool::ExportDocx, window, cx);
                assert!(viewer.dialog_kind().is_some());
            });
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn review_many_notes_preserves_typography_direction_edits_and_undo(cx: &mut TestAppContext) {
        let (dir, view, cx) = tab::tests::editable_tab("review-many-notes", cx);
        let mut regions = Vec::with_capacity(508);
        let mut full_text = String::new();
        fn push_region(
            regions: &mut Vec<LayoutRegion>,
            full_text: &mut String,
            kind: Option<Kind>,
            direction: Direction,
            text: String,
        ) {
            full_text.push_str(&text);
            full_text.push_str("\n\n");
            regions.push(LayoutRegion {
                columns: vec![vec![text]],
                direction,
                kind,
                heading_level: (kind == Some(Kind::Heading)).then_some(1),
                table: None,
            });
        }
        push_region(
            &mut regions,
            &mut full_text,
            Some(Kind::Heading),
            Direction::Ltr,
            "Chapter heading".into(),
        );
        push_region(
            &mut regions,
            &mut full_text,
            Some(Kind::Header),
            Direction::Ltr,
            "Running header".into(),
        );
        push_region(
            &mut regions,
            &mut full_text,
            Some(Kind::Prose),
            Direction::Ltr,
            "Main prose body".into(),
        );
        push_region(
            &mut regions,
            &mut full_text,
            Some(Kind::Caption),
            Direction::Ltr,
            "Figure caption".into(),
        );
        push_region(
            &mut regions,
            &mut full_text,
            Some(Kind::Footer),
            Direction::Ltr,
            "Page footer".into(),
        );
        push_region(
            &mut regions,
            &mut full_text,
            Some(Kind::Note),
            Direction::Rtl,
            "שלום הערה".into(),
        );
        regions.push(LayoutRegion {
            columns: vec![],
            direction: Direction::Ltr,
            kind: Some(Kind::Table),
            heading_level: None,
            table: Some(LayoutTable {
                rows: 1,
                cols: 2,
                cells: vec![
                    LayoutCell {
                        row: 0,
                        col: 0,
                        row_span: Some(1),
                        col_span: Some(1),
                        paragraphs: vec!["Cell A".into()],
                        direction: Some(Direction::Ltr),
                    },
                    LayoutCell {
                        row: 0,
                        col: 1,
                        row_span: Some(1),
                        col_span: Some(1),
                        paragraphs: vec!["Cell B".into()],
                        direction: Some(Direction::Ltr),
                    },
                ],
            }),
        });
        full_text.push_str("Cell A\n\nCell B\n\n");
        for i in 0..500usize {
            push_region(
                &mut regions,
                &mut full_text,
                Some(Kind::Note),
                Direction::Ltr,
                format!("Footnote {i} source text"),
            );
        }
        let page = sample_page(&full_text, Some(Layout { regions }));

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.set_pane(gpui::size(px(1200.0), px(800.0)));
                ready_review_page(viewer, page.clone(), window, cx);
                viewer.review.width = Some(460.0);
                viewer.sync_review_field_widths(cx);
                assert!(viewer.review_element(window, cx).is_some());
            });
        });

        // Verify typography and direction match every region kind after open and resize.
        let (fields, base_weak) = cx.read(|cx| {
            let viewer = view.read(cx);
            let Some(Content::Ready {
                fields, base_draft, ..
            }) = viewer.review.content.shown()
            else {
                panic!("expected ready review state");
            };
            let scale = cx.global::<Settings>().active.scale();
            assert_eq!(fields.len(), 508);
            let expected = |size: f32| (size * scale, (size * scale * 1.7).round());
            let metrics = |i: usize| {
                let (_, _, fs, lh) = fields[i].read(cx).paragraph_metrics();
                (fs, lh)
            };
            assert_eq!(metrics(0), expected(tokens::TEXT_SIZE_TITLE_MD));
            assert_eq!(metrics(1), expected(tokens::TEXT_SIZE_BODY_SM));
            assert_eq!(metrics(2), expected(tokens::TEXT_SIZE_CONTROL));
            assert_eq!(metrics(3), expected(tokens::TEXT_SIZE_BODY_SM));
            assert_eq!(metrics(4), expected(tokens::TEXT_SIZE_BODY_SM));
            assert_eq!(metrics(5), expected(tokens::TEXT_SIZE_BODY_SM));
            assert_eq!(fields[5].read(cx).direction, BaseDirection::Rtl);
            assert_eq!(metrics(6), expected(tokens::TEXT_SIZE_CONTROL));
            assert_eq!(metrics(7), expected(tokens::TEXT_SIZE_CONTROL));
            assert_eq!(metrics(507), expected(tokens::TEXT_SIZE_BODY_SM));
            (fields.clone(), Arc::downgrade(base_draft))
        });

        // Type into a note field and verify draft update, Apply availability, Undo, Redo, and Reset.
        cx.update(|window, cx| {
            fields[507].update(cx, |field, cx| {
                field.set_text("Footnote 499 edited text", window, cx);
            });
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                assert_eq!(viewer.review.active, Some(507));
                assert!(viewer.review_tools(cx).contains(&(Tool::Apply, true)));
                assert!(viewer.review_element(window, cx).is_some());
                let draft = viewer.review_draft(&page, cx);
                assert_eq!(draft.paragraphs[507].text, "Footnote 499 edited text");
                assert!(review::correction(&page, &draft.paragraphs).is_some());

                viewer.review_activate(Tool::Undo, window, cx);
                assert_eq!(
                    viewer.review_draft(&page, cx).paragraphs[507].text,
                    "Footnote 499 source text"
                );
                assert!(
                    !viewer
                        .review_tools(cx)
                        .iter()
                        .any(|(t, _)| *t == Tool::Apply)
                );

                viewer.review_activate(Tool::Redo, window, cx);
                assert_eq!(
                    viewer.review_draft(&page, cx).paragraphs[507].text,
                    "Footnote 499 edited text"
                );

                viewer.review_activate(Tool::Reset, window, cx);
                assert_eq!(
                    viewer.review_draft(&page, cx).paragraphs[507].text,
                    "Footnote 499 source text"
                );

                // Closing Text Review drops `Content::Ready` and its `base_draft`.
                viewer.toggle_review(window, cx);
                assert!(viewer.review.content.shown().is_none());
            });
        });
        assert!(
            base_weak.upgrade().is_none(),
            "closing Text Review must release base_draft"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn shared_review_edit_preserves_generation_pending_checkpoint_unsaved_and_linked_pane(
        cx: &mut TestAppContext,
    ) {
        use gpui::EntityInputHandler;

        struct Pair {
            shared: Entity<crate::workspace::document::SharedDocument>,
            left: Entity<Viewer>,
            right: Entity<Viewer>,
        }
        impl Render for Pair {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
            }
        }

        let dir = crate::store::testing::scratch("review-shared-edit-contract");
        let path = dir.join("pages.pdf");
        fs::write(&path, b"%PDF-1.4\n").unwrap();
        let grant = crate::application::grant::Grant::acquire(path.clone()).unwrap();
        let store = crate::store::Store::open(&dir.join("store")).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = crate::pilot_edit::PilotEdit::new(path.clone(), Some(store.clone()));
        edits.import(Vec::new(), &revision).unwrap();
        tab::tests::install(cx, Some(dir.clone()), Some(store.clone()));
        let (pair, cx) = cx.add_window_view(|window, cx| {
            let shared = cx.new(|cx| {
                crate::workspace::document::SharedDocument::new(
                    path.clone(),
                    revision.clone(),
                    Some(edits),
                    cx,
                )
            });
            let left =
                cx.new(|cx| tab::tests::test_tab("tab-a", shared.clone(), &grant, window, cx));
            let right =
                cx.new(|cx| tab::tests::test_tab("tab-b", shared.clone(), &grant, window, cx));
            Pair {
                shared,
                left,
                right,
            }
        });
        let (shared, left, right) = pair.read_with(cx, |pair, _| {
            (pair.shared.clone(), pair.left.clone(), pair.right.clone())
        });
        let page = seeded_paragraphs_page(&["Helo Wold"]);
        for view in [&left, &right] {
            view.update(cx, |viewer, cx| {
                open_seeded_review(viewer, page.clone(), cx);
            });
        }
        cx.run_until_parked();

        cx.read(|cx| {
            let doc = shared.read(cx);
            assert_eq!(doc.review.pending(), None);
            assert!(!doc.unsaved());
            assert!(doc.directory().is_none());
        });

        // Typing into left routes through SharedDocument::edit_review_shared.
        cx.update(|window, cx| {
            let field = paragraph_fields(left.read(cx))[0].clone();
            field.update(cx, |field, cx| {
                field.replace_text_in_range(Some(0..4), "Help", window, cx);
            });
        });
        cx.run_until_parked();

        let gen1 = cx.read(|cx| {
            let doc = shared.read(cx);
            let pending = doc
                .review
                .pending()
                .expect("review edit must mark draft pending with a generation");
            assert!(pending > 0);
            assert!(
                doc.unsaved(),
                "review edit must mark SharedDocument unsaved"
            );
            let dir_id = doc
                .directory()
                .expect("SharedDocument::edit_review_shared must trigger persist_drafts");
            let directory =
                crate::store::directory::DocumentDirectory::open(&store, &dir_id).unwrap();
            let persisted = directory
                .recovery_drafts()
                .unwrap()
                .expect("recovery draft must be written to store");
            assert!(
                persisted.to_string().contains("Help Wold"),
                "persisted draft must contain the edited paragraph text"
            );
            assert_eq!(
                paragraph_fields(right.read(cx))[0].read(cx).text(),
                "Help Wold",
                "linked pane must follow the edit via ReviewChanged"
            );
            pending
        });

        // Undoing back to clean clears pending and unsaved and updates the linked pane.
        left.update_in(cx, |viewer, window, cx| {
            viewer.review_activate(Tool::Undo, window, cx);
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = shared.read(cx);
            assert_eq!(doc.review.pending(), None);
            assert!(!doc.unsaved());
            assert_eq!(
                paragraph_fields(right.read(cx))[0].read(cx).text(),
                "Helo Wold"
            );
        });

        // Redoing advances generation strictly past gen1 and restores pending + unsaved + peer sync.
        left.update_in(cx, |viewer, window, cx| {
            viewer.review_activate(Tool::Redo, window, cx);
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let doc = shared.read(cx);
            let gen2 = doc
                .review
                .pending()
                .expect("redo must restore pending with a higher generation");
            assert!(gen2 > gen1, "generation must advance monotonically");
            assert!(doc.unsaved());
            assert_eq!(
                paragraph_fields(right.read(cx))[0].read(cx).text(),
                "Help Wold"
            );
        });

        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn fields_created_during_other_panes_apply_unlock_and_replay_after_apply(
        cx: &mut TestAppContext,
    ) {
        use gpui::EntityInputHandler;

        cx.executor().allow_parking();
        let (pair, cx) = tab::tests::linked(cx, "review-created-during-other-apply");
        let page = seeded_paragraphs_page(&["Helo Wold"]);
        let (left, right, dir) = pair.read_with(cx, |pair, _| {
            (pair.a.clone(), pair.b.clone(), pair.dir.clone())
        });
        left.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx);
            viewer.review_edit(&page, cx, |draft| {
                draft.edit(0, "Help Wold".into(), Choice::Auto);
            });
        });
        cx.run_until_parked();

        // Start Apply on left: shared.correcting becomes true while right.review.applying stays false.
        left.update(cx, |viewer, cx| {
            viewer.review_apply(Arc::new(page.clone()), cx);
        });

        // While left's Apply is in flight, right finishes reading the page and builds its fields
        // through `build_review_content`, as when an in-flight read completes after another pane
        // starts Apply.
        right.update(cx, |viewer, cx| {
            let shared = viewer.shared().unwrap().clone();
            let (generation, path) = {
                let doc = shared.read(cx);
                assert!(doc.correcting);
                (doc.generation, doc.view_path())
            };
            assert!(viewer.review.applying.is_none());
            viewer.review.open = true;
            viewer.review.focus = Some(cx.focus_handle());
            let content = viewer.build_review_content(Ok(Read::Page(page.clone())), cx);
            viewer
                .review
                .content
                .set_ready((viewer.page, generation, path), content);
            viewer.sync_direction_select(cx);
        });

        // Right's fields must start read-only and refuse typing while left's Apply runs.
        cx.update(|window, cx| {
            let field = paragraph_fields(right.read(cx))[0].clone();
            field.update(cx, |field, cx| {
                assert!(
                    field.is_read_only(),
                    "fields created during another pane's Apply must start read-only"
                );
                field.replace_text_in_range(Some(5..9), "Word", window, cx);
                assert_eq!(field.text(), "Help Wold");
            });
        });

        // Record a direction change on the shared draft before Apply settles to prove unlock
        // also replays follow_review_edit on fields created during the other pane's Apply.
        right.update(cx, |viewer, cx| {
            let shared = viewer.shared().unwrap().clone();
            shared.update(cx, |doc, _| {
                let mut draft = doc.review.get(&page);
                draft.edit(0, "Help Wold".into(), Choice::Rtl);
                doc.review.put(&page, draft);
            });
        });

        // Left's Apply settles (refused on the inert PDF without an OCR layer), clearing correcting.
        wait_for_apply(&left, cx);

        // Right's fields must NOT stay permanently read-only: they unlock, replay the shared
        // direction update, and accept new typing that propagates to left.
        cx.update(|window, cx| {
            let field = paragraph_fields(right.read(cx))[0].clone();
            assert!(
                !field.read(cx).is_read_only(),
                "fields created during another pane's Apply must unlock once Apply finishes"
            );
            assert_eq!(
                field.read(cx).direction,
                BaseDirection::Rtl,
                "unlocking must replay follow_review_edit on fields created while locked"
            );
            field.update(cx, |field, cx| {
                field.replace_text_in_range(Some(5..9), "Word", window, cx);
            });
        });
        cx.run_until_parked();

        cx.read(|cx| {
            assert_eq!(
                paragraph_fields(right.read(cx))[0].read(cx).text(),
                "Help Word"
            );
            assert_eq!(
                paragraph_fields(left.read(cx))[0].read(cx).text(),
                "Help Word"
            );
            assert_eq!(
                left.read(cx).review_draft(&page, cx).paragraphs[0].text,
                "Help Word"
            );
        });
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn linked_pane_cancel_of_queued_apply_unblocks_initiating_pane_on_first_close(
        cx: &mut TestAppContext,
    ) {
        use crate::workspace::close::{Changes, Confirmations, Decision, Scope};

        cx.executor().allow_parking();
        let (pair, cx) = tab::tests::linked(cx, "review-linked-cancel-first-close");
        let page = seeded_paragraphs_page(&["Helo Wold"]);
        let (left, right, shared, dir) = pair.read_with(cx, |pair, _| {
            (
                pair.a.clone(),
                pair.b.clone(),
                pair.shared.clone(),
                pair.dir.clone(),
            )
        });
        left.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx);
            viewer.review_edit(&page, cx, |draft| {
                draft.edit(0, "Help Wold".into(), Choice::Auto);
            });
        });
        right.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx);
        });
        cx.run_until_parked();

        let folder = cx
            .read(|cx| shared.read(cx).destination())
            .parent()
            .unwrap()
            .to_path_buf();
        let mut guard =
            crate::jobs::files::testing::Guard::new(4, std::time::Duration::from_secs(3600));
        for n in 1..=3 {
            guard.hold(folder.join(format!("{n}.pdf")));
        }

        // Pane A (`right`) starts Apply and queues behind the three held folder calls.
        right.update(cx, |viewer, cx| {
            viewer.review_apply(Arc::new(page.clone()), cx);
        });
        assert!(cx.read(|cx| shared.read(cx).correcting));
        assert!(cx.read(|cx| shared.read(cx).correction_queued()));
        assert_eq!(guard.waiting_count(), 1);

        let mut answers = Confirmations::default();
        cx.read(|cx| {
            let doc = shared.read(cx);
            answers.record(&Changes {
                review: doc.review.pending().map(|gen_num| (doc.key, gen_num)),
                ..Default::default()
            });
        });

        // Confirmed Quit traverses the non-initiating pane (`left`) first, then the initiating
        // pane (`right`) synchronously before `right`'s async cancelled answer can arrive.
        cx.update(|window, cx| {
            assert_eq!(
                left.update(cx, |viewer, cx| {
                    viewer.may_close(Scope::Quit, false, &answers, window, cx)
                }),
                Decision::Ready,
                "non-initiating pane must cancel queued correction and agree to close"
            );
            assert!(
                !shared.read(cx).correcting,
                "cancelling through non-initiating pane must clear shared.correcting"
            );
            assert_eq!(guard.waiting_count(), 0);
            assert_eq!(
                right.update(cx, |viewer, cx| {
                    viewer.may_close(Scope::Quit, false, &answers, window, cx)
                }),
                Decision::Ready,
                "initiating pane visited second must agree to close on the first try"
            );
            assert!(!right.read(cx).is_close_blocked(Scope::Quit, false, cx));
            assert!(right.read(cx).can_restart(cx));
        });

        guard.release();
        cx.run_until_parked();
        drop(guard);
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn delayed_cancelled_apply_answer_after_other_panes_second_apply_leaves_first_pane_free(
        cx: &mut TestAppContext,
    ) {
        use crate::workspace::close::{Changes, Confirmations, Decision, Scope};

        cx.executor().allow_parking();
        let (pair, cx) = tab::tests::linked(cx, "review-linked-delayed-cancel");
        let page = seeded_paragraphs_page(&["Helo Wold"]);
        let (left, right, shared, dir) = pair.read_with(cx, |pair, _| {
            (
                pair.a.clone(),
                pair.b.clone(),
                pair.shared.clone(),
                pair.dir.clone(),
            )
        });
        left.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx);
            viewer.review_edit(&page, cx, |draft| {
                draft.edit(0, "Help Wold".into(), Choice::Auto);
            });
        });
        right.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx);
        });
        cx.run_until_parked();

        let folder = cx
            .read(|cx| shared.read(cx).destination())
            .parent()
            .unwrap()
            .to_path_buf();
        let mut guard =
            crate::jobs::files::testing::Guard::new(4, std::time::Duration::from_secs(3600));
        for n in 1..=3 {
            guard.hold(folder.join(format!("{n}.pdf")));
        }

        // First pane (`left`) starts Apply #1 (queued).
        left.update(cx, |viewer, cx| {
            viewer.review_apply(Arc::new(page.clone()), cx);
        });
        assert_eq!(guard.waiting_count(), 1);

        // Cancel Apply #1 and immediately begin Apply #2 in the other pane (`right`) before
        // `left`'s cancelled answer is polled.
        cx.update(|_, cx| {
            assert!(shared.update(cx, |doc, cx| doc.cancel_correction(cx)));
            assert_eq!(guard.waiting_count(), 0);
            right.update(cx, |viewer, cx| {
                viewer.review_apply(Arc::new(page.clone()), cx);
            });
            assert!(shared.read(cx).correcting);
            assert_eq!(guard.waiting_count(), 1);
        });

        // Wait explicitly for `left`'s cancelled answer to arrive and clear its attempt while
        // `right`'s Apply #2 is still queued and `shared.correcting` is true.
        let cancelled_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < cancelled_deadline {
            cx.run_until_parked();
            if cx.read(|cx| left.read(cx).review.applying.is_none()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        cx.read(|cx| {
            assert!(
                left.read(cx).review.applying.is_none(),
                "first pane's cancelled answer must settle before the second Apply's lane releases"
            );
            assert!(right.read(cx).review.applying.is_some());
            assert!(shared.read(cx).correcting);
        });
        assert_eq!(guard.waiting_count(), 1);

        // Release the folder lane so `right`'s Apply #2 runs and settles normally.
        guard.release();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            let done = cx.read(|cx| {
                !shared.read(cx).correcting
                    && right.read(cx).review.toast.is_some()
                    && guard.waiting_count() == 0
            });
            if done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let mut answers = Confirmations::default();
        cx.read(|cx| {
            let doc = shared.read(cx);
            answers.record(&Changes {
                review: doc.review.pending().map(|gen_num| (doc.key, gen_num)),
                ..Default::default()
            });
        });

        // Both panes must be free after Apply #2 settles: first pane must NOT stay stuck
        // read-only or block close/update restart, and second pane must have ended cleanly.
        cx.update(|window, cx| {
            assert!(!shared.read(cx).correcting);
            assert!(
                !paragraph_fields(left.read(cx))[0].read(cx).is_read_only(),
                "first pane must not remain permanently read-only"
            );
            assert!(
                !paragraph_fields(right.read(cx))[0].read(cx).is_read_only(),
                "second pane must unlock after Apply #2 settles"
            );
            assert!(
                left.read(cx).can_restart(cx),
                "first pane must allow update restart"
            );
            assert!(
                right.read(cx).can_restart(cx),
                "second pane must allow update restart"
            );
            assert!(!left.read(cx).is_close_blocked(Scope::Quit, false, cx));
            assert!(!right.read(cx).is_close_blocked(Scope::Quit, false, cx));
            assert_eq!(
                left.update(cx, |viewer, cx| {
                    viewer.may_close(Scope::Quit, false, &answers, window, cx)
                }),
                Decision::Ready,
                "first pane must allow closing after Apply #2 ends"
            );
            assert_eq!(
                right.update(cx, |viewer, cx| {
                    viewer.may_close(Scope::Quit, false, &answers, window, cx)
                }),
                Decision::Ready,
                "second pane must allow closing after Apply #2 ends"
            );
            assert!(
                right.read(cx).review.toast.is_some(),
                "second Apply must have completed and reported its outcome"
            );
        });

        drop(guard);
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn closing_review_panel_during_apply_still_reports_failure_and_success_notices(
        cx: &mut TestAppContext,
    ) {
        use crate::ui::ToastTone;

        cx.executor().allow_parking();
        let (dir, view, cx) =
            crate::viewport::tab::tests::editable_tab("review-close-panel-toast", cx);
        let page = seeded_paragraphs_page(&["Helo Wold"]);
        let shared = view.read_with(cx, |viewer, _| viewer.shared().unwrap().clone());

        view.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx);
            viewer.review_edit(&page, cx, |draft| {
                draft.edit(0, "Help Wold".into(), Choice::Auto);
            });
        });
        cx.run_until_parked();

        let folder = cx
            .read(|cx| shared.read(cx).destination())
            .parent()
            .unwrap()
            .to_path_buf();
        let mut guard =
            crate::jobs::files::testing::Guard::new(4, std::time::Duration::from_secs(3600));
        for n in 1..=3 {
            guard.hold(folder.join(format!("{n}.pdf")));
        }

        // 1. Failure: start a real Apply, close only the review panel while Apply is in flight,
        // then let Apply settle and fail on the inert PDF without an OCR layer.
        view.update(cx, |viewer, cx| {
            viewer.review_apply(Arc::new(page.clone()), cx);
            assert!(viewer.review.open);
            assert!(viewer.review.applying.is_some());
        });
        assert_eq!(guard.waiting_count(), 1);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.toggle_review(window, cx));
        });
        view.read_with(cx, |viewer, _| {
            assert!(!viewer.review.open);
        });

        guard.release();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            cx.run_until_parked();
            let done = cx.read(|cx| !shared.read(cx).correcting && guard.waiting_count() == 0);
            if done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert!(viewer.review.applying.is_none());
            let toast = viewer
                .review
                .toast
                .as_ref()
                .expect("failure notice must arrive even after closing the review panel");
            assert_eq!((toast.key, toast.error), ("textReview.failed", true));
            let emitted = viewer.collect_toasts("tab-1", &view, cx);
            assert!(
                emitted.iter().any(|t| t.tone == ToastTone::Error
                    && t.title.as_ref() == text(cx, "textReview.failed"))
            );
        });

        // 2. Success: start Apply, close only the review panel, then finish with Ok(()).
        view.update(cx, |viewer, cx| {
            open_seeded_review(viewer, page.clone(), cx);
            viewer.review.toast = None;
            viewer.begin_review_apply(0, cx);
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.toggle_review(window, cx));
        });
        view.update(cx, |viewer, cx| {
            assert!(!viewer.review.open);
            viewer.finish_review_apply(0, Ok(()), cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |viewer, cx| {
            assert!(viewer.review.applying.is_none());
            let toast = viewer
                .review
                .toast
                .as_ref()
                .expect("applied notice must arrive even after closing the review panel");
            assert_eq!((toast.key, toast.error), ("textReview.applied", false));
            let emitted = viewer.collect_toasts("tab-1", &view, cx);
            assert!(emitted.iter().any(|t| t.tone == ToastTone::Success
                && t.title.as_ref() == text(cx, "textReview.applied")));
        });

        drop(guard);
        let _ = fs::remove_dir_all(dir);
    }
}
