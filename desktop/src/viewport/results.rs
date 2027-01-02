//! The Search panel's results (Stable `DocumentSearchResults.vue` and
//! `DocumentSearchResultItem.vue`): a summary line, then the current window's
//! matches under page headers that fold. Visible excerpts report their line counts so
//! only the ones in view are built.
use super::{Viewer, find::Found};
use crate::shell::status::{Message as _, Voice};
use crate::ui::Button;
use crate::ui::ControlStates as _;
use crate::{
    search::{self, Hit},
    shell::{
        catalog::{Command, Strings},
        commands::{Action, Origin},
        settings::Settings,
        theme::Theme,
    },
    ui::{tokens, tooltip::TooltipExt as _},
};
use evb_ui::Look;
use gpui::{
    AnyElement, ClickEvent, Context, Div, ElementId, Entity, FontWeight, HighlightStyle, Hsla,
    IntoElement, MouseButton, MouseDownEvent, Role, ScrollHandle, SharedString, Stateful,
    StyledText, Window, canvas, div, prelude::*, px, rgba, svg,
};
use serde_json::json;
use std::{
    cell::Cell,
    collections::{BTreeSet, HashSet},
    ops::Range,
};
use unicode_bidi::{BidiClass, bidi_class};

/// `--app-search-virtual-group-row-height` and `--app-search-virtual-row-height`.
pub(super) const PAGE_ROW: f32 = 36.;
pub(super) const HIT_ROW: f32 = 100.;
/// The icon beside the text of an empty panel.
const EMPTY_ICON: f32 = 18.;
/// Rows built beyond each edge of the list.
pub(super) const OVERSCAN: f32 = 400.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Row {
    /// A page header and how many of the window's matches it holds.
    Page { page: u32, count: usize },
    /// The match at this index of the window.
    Hit(usize),
}

impl Row {
    fn height(self, lines: &[u8]) -> f32 {
        match self {
            Self::Page { .. } => PAGE_ROW,
            Self::Hit(index) => hit_height(lines, index),
        }
    }
}

/// A match takes the one to three lines of its text, or the most of them until it is drawn.
pub(super) fn hit_height(lines: &[u8], index: usize) -> f32 {
    match lines.get(index) {
        Some(lines @ 1..=3) => {
            16. + tokens::SPACE_SM + 2. * tokens::SPACE_2XL + 2. + 18. * f32::from(*lines)
        }
        _ => HIT_ROW,
    }
}

/// Folded page groups for the current results. Only pages changed individually need storage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Folds {
    pub(super) collapsed: bool,
    exceptions: BTreeSet<u32>,
}

impl Folds {
    pub(super) fn contains(&self, page: &u32) -> bool {
        self.collapsed != self.exceptions.contains(page)
    }

    pub(super) fn set(&mut self, page: u32, folded: bool) {
        if folded == self.collapsed {
            self.exceptions.remove(&page);
        } else {
            self.exceptions.insert(page);
        }
    }

    pub(super) fn new(collapsed: bool) -> Self {
        Self {
            collapsed,
            exceptions: BTreeSet::new(),
        }
    }
}

/// The rows of a list with their tops, and the height of the list, unscaled.
pub(super) type Rows<R> = (Vec<(R, f32)>, f32);

fn end<R>((rows, total): &Rows<R>, index: usize) -> f32 {
    rows.get(index + 1).map_or(*total, |(_, top)| *top)
}

/// The list's rows with their tops, unscaled: one header per page of `results`
/// (which are in page order), each followed by its matches unless folded.
pub(super) fn rows(results: &[Hit], folded: &Folds, lines: &[u8]) -> Rows<Row> {
    let mut rows = Vec::new();
    let mut top = 0.;
    let mut push = |row: Row| {
        rows.push((row, top));
        top += row.height(lines);
    };
    let mut start = 0;
    for group in results.chunk_by(|a, b| a.page_number == b.page_number) {
        let page = group[0].page_number;
        push(Row::Page {
            page,
            count: group.len(),
        });
        if !folded.contains(&page) {
            (start..start + group.len()).for_each(|index| push(Row::Hit(index)));
        }
        start += group.len();
    }
    (rows, top)
}

/// The excerpt on one line's worth of white space, and where the match is in it.
pub(super) fn preview(excerpt: &search::Excerpt) -> (String, Range<usize>) {
    let mut text = String::new();
    if excerpt.prefix {
        text.push('…');
    }
    text.push_str(&search::text::joined(&excerpt.before));
    let start = text.len();
    text.push_str(&search::text::joined(&excerpt.matched));
    let matched = start..text.len();
    text.push_str(&search::text::joined(&excerpt.after));
    if excerpt.suffix {
        text.push('…');
    }
    (text.replace(['\n', '\r', '\t'], " "), matched)
}

fn preview_element(
    block: gpui::Stateful<gpui::Div>,
    (text, matched): (String, Range<usize>),
    highlight: Hsla,
    theme: Theme,
    scale: f32,
    clipped: bool,
    record: impl FnOnce(bool, usize, &mut gpui::App) -> bool + 'static,
) -> impl IntoElement {
    let tip = clipped.then(|| text.clone());
    let block = block
        .relative()
        .when_some(tip, |block, tip| block.app_tooltip(tip, ""))
        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
        .line_height(px(18. * scale))
        .text_color(theme.text);
    // GPUI wraps a shaped line in glyph order. With right-to-left text
    // this can leave only the last letter of the match visible. Give the
    // match its own line and let each side shape independently.
    if text
        .chars()
        .any(|c| matches!(bidi_class(c), BidiClass::R | BidiClass::AL))
    {
        let before = text[..matched.start].trim_end();
        let after = text[matched.end..].trim_start();
        let hit = &text[matched.clone()];
        let parts = [before, hit, after]
            .into_iter()
            .map(|part| (SharedString::from(part.to_owned()), 0..0))
            .collect();
        return block
            .child(cut_probe(parts, 1, record))
            .when(!before.is_empty(), |d| {
                d.child(
                    div()
                        .truncate()
                        .text_ellipsis_start()
                        .child(before.to_owned()),
                )
            })
            .child(
                div().flex().min_w_0().child(
                    div()
                        .min_w_0()
                        .truncate()
                        .bg(highlight)
                        .font_weight(FontWeight::BOLD)
                        .child(text[matched].to_owned()),
                ),
            )
            .when(!after.is_empty(), |d| {
                d.child(div().truncate().child(after.to_owned()))
            });
    }
    let parts = vec![(SharedString::from(text.clone()), matched.clone())];
    block
        .child(cut_probe(parts, 3, record))
        .whitespace_normal()
        .line_clamp(3)
        .text_ellipsis()
        .child(StyledText::new(text).with_highlights([(
            matched,
            HighlightStyle {
                font_weight: Some(FontWeight::BOLD),
                background_color: Some(highlight),
                ..Default::default()
            },
        )]))
}

/// Stable's warning about a search that could not see the whole document.
fn incomplete_text(coverage: &search::Coverage, strings: &Strings) -> Option<String> {
    let fill = |key: &'static str| {
        strings
            .text(key)
            .replace("{processed}", &coverage.pages_scanned.to_string())
            .replace("{total}", &coverage.page_count.to_string())
            .replace("{nextPage}", &(coverage.pages_scanned + 1).to_string())
    };
    let limit = coverage.truncated.then(|| {
        [
            fill("searchResults.incompleteCoverage"),
            fill("searchResults.incompleteCoverageHint"),
        ]
        .join(" ")
    });
    let unread = coverage
        .incomplete_text
        .then(|| fill("searchResults.incompleteText"));
    let text: Vec<String> = limit.into_iter().chain(unread).collect();
    (!text.is_empty()).then(|| text.join(" "))
}

/// What the last drawing of a list of matches found out, for the next one. Other matches start anew.
pub(super) struct Drawn<R> {
    /// The texts that are painted cut short: hovering one shows it whole.
    pub(super) cut: HashSet<String>,
    /// First visible row, its content position and the scroll offset at layout.
    top_row: Cell<Option<(R, f32, f32)>>,
    /// Offset requested by a match jump, until the destination has been measured.
    match_offset: Cell<Option<f32>>,
}

impl<R> Default for Drawn<R> {
    fn default() -> Self {
        Self {
            cut: HashSet::new(),
            top_row: Cell::new(None),
            match_offset: Cell::new(None),
        }
    }
}

/// Takes the lines the text of the match at `index` has. Says whether that is new.
pub(super) fn measure(lines: &mut Vec<u8>, index: usize, count: usize) -> bool {
    if lines.len() <= index {
        lines.resize(index + 1, 0);
    }
    let count = count.clamp(1, 3) as u8;
    std::mem::replace(&mut lines[index], count) != count
}

impl<R: Copy + PartialEq> Drawn<R> {
    /// Takes whether a text was cut short. Says whether that is new.
    pub(super) fn record(&mut self, key: String, cut: bool) -> bool {
        if cut {
            self.cut.insert(key)
        } else {
            self.cut.remove(&key)
        }
    }

    /// Scrolls the list to where it belongs and says which rows to build.
    pub(super) fn place(
        &self,
        list: &Rows<R>,
        current: Option<R>,
        scale: f32,
        handle: &ScrollHandle,
    ) -> Range<usize> {
        let (rows, total) = list;
        // The handle knows its height after the first frame.
        let height = match f32::from(handle.bounds().size.height) {
            h if h > 0. => h,
            _ => 1200.,
        };
        // Keep the first visible row at its screen position when overscan
        // measurements or folding change the space above it. An offset changed
        // by a wheel, thumb or explicit navigation belongs to that input.
        let offset = -f32::from(handle.offset().y);
        let mut scrolled = offset;
        if let Some((anchor, previous, last_offset)) = self.top_row.get()
            && last_offset == offset
            && let Some((_, top)) = rows.iter().find(|(row, _)| *row == anchor)
        {
            scrolled += top * scale - previous;
        }
        // The first layout after a jump builds the destination rows. On the
        // next layout their actual heights can push the match below the fold.
        // A wheel or thumb move cancels the correction immediately.
        if self.match_offset.take() == Some(offset) {
            if self.top_row.get().is_none() {
                self.match_offset.set(Some(offset));
            } else if let Some(at) = rows.iter().position(|(row, _)| Some(*row) == current) {
                let (top, bottom) = (rows[at].1 * scale, end(list, at) * scale);
                scrolled = scrolled.max(bottom - height).min(top);
            }
        }
        scrolled = scrolled.clamp(0., (total * scale - height).max(0.));
        if scrolled != offset {
            handle.set_offset(gpui::point(px(0.), px(-scrolled)));
        }
        let first = rows
            .partition_point(|(_, top)| top * scale <= scrolled)
            .saturating_sub(1);
        self.top_row.set(
            rows.get(first)
                .map(|&(row, top)| (row, top * scale, scrolled)),
        );
        // The row before the first one that starts in reach can still end in it.
        let from = rows
            .partition_point(|(_, top)| top * scale < scrolled - OVERSCAN)
            .saturating_sub(1);
        let to = rows.partition_point(|(_, top)| top * scale <= scrolled + height + OVERSCAN);
        from..to
    }

    /// Scrolls the list the least that shows the rows `wanted` picks, or their
    /// start when they are taller than the list.
    pub(super) fn reveal(
        &self,
        list: &Rows<R>,
        is_match: bool,
        wanted: impl Fn(R) -> bool,
        scale: f32,
        handle: &ScrollHandle,
    ) {
        let (rows, _) = list;
        let Some(first) = rows.iter().position(|(row, _)| wanted(*row)) else {
            return;
        };
        let last = rows.iter().rposition(|(row, _)| wanted(*row));
        let height = f32::from(handle.bounds().size.height);
        // A list not yet laid out starts at its top.
        if height <= 0. {
            return;
        }
        let scrolled = -f32::from(handle.offset().y);
        let start = rows[first].1 * scale;
        let end = end(list, last.unwrap_or(first)) * scale;
        let to = if start < scrolled || end - start > height {
            start
        } else if end > scrolled + height {
            end - height
        } else {
            return;
        };
        let to = to.max(0.);
        self.top_row.set(None);
        self.match_offset.set(is_match.then_some(to));
        handle.set_offset(gpui::point(px(0.), px(-to)));
    }
}

/// One row of a list in its place.
pub(super) fn slot<R>(list: &Rows<R>, index: usize, scale: f32) -> Div {
    let top = list.0[index].1;
    div()
        .absolute()
        .top(px(top * scale))
        .left_0()
        .right_0()
        .h(px((end(list, index) - top) * scale))
}

fn record_cut(
    viewer: Entity<Viewer>,
    key: String,
    index: Option<usize>,
) -> impl FnOnce(bool, usize, &mut gpui::App) -> bool {
    move |cut, count, cx| {
        viewer.update(cx, |viewer, _| {
            viewer.found_mut().is_some_and(|found| {
                found.drawn.record(key, cut)
                    | index.is_some_and(|index| measure(&mut found.lines, index, count))
            })
        })
    }
}

/// The header over a group of matches: a page of this document, or one of all open documents.
pub(super) struct Header {
    pub(super) icon: Option<&'static str>,
    pub(super) title: String,
    pub(super) count: Option<String>,
    pub(super) open: bool,
    /// The title did not fit when it was last drawn.
    pub(super) cut: bool,
}

impl Header {
    pub(super) fn row(
        self,
        id: impl Into<ElementId>,
        keys: bool,
        theme: Theme,
        scale: f32,
        record: impl FnOnce(bool, usize, &mut gpui::App) -> bool + 'static,
    ) -> Stateful<Div> {
        let Self { title, open, .. } = self;
        let icon = |color| {
            svg()
                .size(px(tokens::ICON_SIZE_MD * scale))
                .flex_none()
                .text_color(color)
        };
        div()
            .id(id)
            .role(Role::Button)
            .aria_expanded(open)
            .size_full()
            .flex()
            .items_center()
            .gap(px(tokens::SPACE_MD * scale))
            .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
            .border_2()
            .border_color(if keys { theme.primary } else { theme.border })
            .rounded(px(tokens::CONTROL_RADIUS))
            .bg(theme.bg_muted)
            .control_states(theme.bar, false)
            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.text)
            .child(crate::ui::motion::caret(icon(theme.text), open))
            .children(self.icon.map(|path| icon(theme.muted).path(path)))
            .child(
                div()
                    .id("title")
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(self.cut, |d| d.app_tooltip(title.clone(), ""))
                    .child(cut_probe(vec![(title.clone().into(), 0..0)], 1, record))
                    .child(title),
            )
            .children(self.count.map(|count| {
                div()
                    .flex_none()
                    .text_size(px(tokens::TEXT_SIZE_META * scale))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted)
                    .child(count)
            }))
    }
}

/// A match in either list: where it is, and the text around it.
pub(super) struct Match {
    pub(super) title: String,
    pub(super) excerpt: (String, Range<usize>),
    pub(super) current: bool,
    /// The text did not fit when it was last drawn.
    pub(super) cut: bool,
}

impl Match {
    pub(super) fn row(
        self,
        id: (&'static str, usize),
        keys: bool,
        theme: Theme,
        scale: f32,
        record: impl FnOnce(bool, usize, &mut gpui::App) -> bool + 'static,
        cx: &gpui::App,
    ) -> Stateful<Div> {
        let current = self.current;
        let palette = crate::ui::contrast::palette(cx.global::<Settings>().active.dark);
        #[expect(clippy::disallowed_methods, reason = "to move: colour")]
        let highlight: Hsla = rgba(if current {
            palette.search_highlight_current_bg
        } else {
            palette.document_search_result_highlight_bg
        })
        .into();
        crate::ui::panel::row(id, &theme, current, keys)
            .role(Role::ListItem)
            .aria_selected(current)
            // AccessKit counts positions from 0 and reads the size from the list.
            .aria_position_in_set(id.1)
            .flex_col()
            .gap(px(tokens::SPACE_SM * scale))
            .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
            .py(px(tokens::SPACE_2XL * scale))
            .map(crate::ui::navigation_cursor)
            .child(
                div()
                    .flex_none()
                    .text_size(px(tokens::TEXT_SIZE_META * scale))
                    .line_height(px(16. * scale))
                    .font_weight(hit_title_weight(current))
                    .text_color(if current { theme.primary } else { theme.muted })
                    .child(self.title),
            )
            .child(preview_element(
                div()
                    .id("excerpt")
                    .debug_selector(move || format!("search-excerpt-{}", id.1)),
                self.excerpt,
                highlight,
                theme,
                scale,
                self.cut,
                record,
            ))
    }
}

/// Measure with the parent's font and width. The owner records clipping and, for
/// variable-height rows, the number of visible lines. Redraw only on a change.
pub(super) fn cut_probe(
    parts: Vec<(SharedString, Range<usize>)>,
    lines: usize,
    record: impl FnOnce(bool, usize, &mut gpui::App) -> bool + 'static,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let style = window.text_style();
            let size = style.font_size.to_pixels(window.rem_size());
            let mut count = parts.iter().filter(|(text, _)| !text.is_empty()).count();
            let cut = parts.iter().any(|(text, bold)| {
                let plain = style.to_run(text.len());
                let mut runs = Vec::with_capacity(3);
                for (len, heavy) in [
                    (bold.start, false),
                    (bold.len(), true),
                    (text.len() - bold.end, false),
                ] {
                    let mut run = plain.clone();
                    run.len = len;
                    if heavy {
                        run.font.weight = FontWeight::BOLD;
                    }
                    if len > 0 {
                        runs.push(run);
                    }
                }
                let text_system = window.text_system();
                if lines == 1 {
                    let line = text_system.shape_line(text.clone(), size, &runs, None);
                    return line.width > bounds.size.width + px(0.5);
                }
                text_system
                    .shape_text(text.clone(), size, &runs, Some(bounds.size.width), None)
                    .is_ok_and(|wrapped| {
                        let painted: usize = wrapped
                            .iter()
                            .map(|line| line.wrap_boundaries().len() + 1)
                            .sum();
                        count = painted.min(lines);
                        painted > lines
                    })
            });
            if record(cut, count, cx) {
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

/// `DocumentPanelEmptyState.vue`.
pub(super) fn empty_panel(
    theme: Theme,
    scale: f32,
    column: crate::ui::panel::Column,
) -> impl Fn(Voice, &'static str, &str, String, Option<Button>) -> Option<AnyElement> {
    move |voice, icon, title, description, way_on| {
        Some(
            div()
                .id("search-empty")
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("search-status")
                        .message(voice, format!("{title}. {description}"))
                        .debug_selector(|| "search-status".into())
                        .child(empty_state(icon, title, description, theme, scale, column)),
                )
                .children(way_on.map(|button| {
                    div()
                        .flex()
                        .pl(px((tokens::SIDEBAR_ROW_PADDING_INLINE
                            + EMPTY_ICON
                            + tokens::SPACE_3XL)
                            * scale))
                        .pr(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                        .pb(px(tokens::SPACE_12XL * scale))
                        .child(button)
                }))
                .map(crate::ui::scroll_y)
                .into_any_element(),
        )
    }
}

fn empty_state(
    icon: &'static str,
    title: &str,
    description: String,
    theme: Theme,
    scale: f32,
    column: crate::ui::panel::Column,
) -> AnyElement {
    column
        .element()
        .debug_selector(|| "search-explanation".into())
        .flex()
        .items_start()
        .gap(px(tokens::SPACE_3XL * scale))
        .py(px(tokens::SPACE_12XL * scale))
        .child(
            svg()
                .path(icon)
                .size(px(EMPTY_ICON * scale))
                .flex_none()
                .text_color(theme.primary),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(tokens::SPACE_3XL * scale))
                .whitespace_normal()
                .child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_BODY * scale))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text)
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
                        .text_color(theme.muted)
                        .child(description),
                ),
        )
        .into_any_element()
}

/// The query at the end of a summary. Isolated, so that its direction leaves the count alone.
pub(super) fn for_query(strings: &Strings, query: &str) -> String {
    strings
        .text("searchResults.forQuery")
        .replace("{query}", &format!("\u{2068}{query}\u{2069}"))
}

/// How far a running search has come. Kept in place when idle, so finishing does not lift the list.
pub(super) fn progress_line(
    strings: &Strings,
    fraction: Option<f32>,
    shown: bool,
    scale: f32,
) -> Div {
    div().flex_none().h(px(3. * scale)).when(shown, |slot| {
        slot.child(
            crate::ui::ProgressBar::new(
                "search-progress",
                strings.text("searchResults.searching").to_owned(),
            )
            .variant(crate::ui::ProgressBarVariant::Edge)
            .value(fraction),
        )
    })
}

/// Where the current match stands in the whole document: its number, the
/// matches known so far, and whether there can be more. None while searching.
fn position(found: &Found) -> Option<(usize, usize, bool)> {
    let hit = found
        .current
        .and_then(|index| found.results.get(index))
        .filter(|_| !found.searching)?;
    let known = found.results.last()?.match_index + 1;
    Some(match found.total {
        Some(total) => (hit.match_index + 1, total, false),
        None => (
            hit.match_index + 1,
            known,
            found.truncated || found.cancelled,
        ),
    })
}

impl Viewer {
    /// The same action on the active PDF in either search scope.
    pub(super) fn recognize_text_button(
        &self,
        coverage: Option<&search::Coverage>,
        window: &gpui::Window,
        cx: &Context<Self>,
    ) -> Option<Button> {
        coverage.filter(|c| c.fully_searched())?;
        let action = Action::Reader(Command::Ocr).state(self.focus_state(window, cx));
        if !action.visible {
            return None;
        }
        let active = &cx.global::<Settings>().active;
        let label = active.strings.text("toolbar.recognizeText").to_owned();
        let scale = Look::of(cx).scale(window);
        let button = Button::outline(
            "search-recognize-text",
            label,
            Theme::new(active.dark),
            scale,
        );
        let button = if action.enabled {
            button.on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                viewer.run_action(Action::Reader(Command::Ocr), Origin::Toolbar, window, cx);
            }))
        } else {
            button
        };
        Some(button)
    }

    /// Everything below the query bar. The keyboard's row shows a ring while
    /// the list has the focus.
    pub(super) fn search_results(
        &self,
        ring: bool,
        column: crate::ui::panel::Column,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let found = self.found().filter(|found| !found.query.text.is_empty());
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let (scale, strings) = (Look::of(cx).scale(window), active.strings.clone());
        let empty = empty_panel(theme, scale, column);
        let Some(found) = found else {
            return empty(
                Voice::Quiet,
                "ph:magnifying-glass",
                strings.text("searchResults.enterSearchTerm"),
                strings.text("searchResults.enterSearchHint").to_owned(),
                None,
            );
        };
        if !found.searching
            && let Some(error) = &found.error
        {
            return empty(
                Voice::Alert,
                "ph:warning",
                strings.text("searchResults.error"),
                error.clone(),
                None,
            );
        }
        // Stable says this only once the search is over.
        let incomplete = found
            .coverage
            .as_ref()
            .filter(|_| !found.searching)
            .and_then(|coverage| incomplete_text(coverage, &strings));
        if !found.searching && !found.cancelled && found.results.is_empty() {
            let offer = self.recognize_text_button(found.coverage.as_ref(), window, cx);
            let hint = if offer.is_some() && found.coverage.as_ref().is_some_and(|c| c.wordless) {
                "searchResults.noTextHint"
            } else {
                "searchResults.noResultsHint"
            };
            let title = if incomplete.is_some() {
                "searchResults.noResultsInCoverage"
            } else {
                "searchResults.noResults"
            };
            return empty(
                Voice::Status,
                "ph:magnifying-glass",
                strings.text(title),
                incomplete.unwrap_or_else(|| strings.text(hint).to_owned()),
                offer,
            );
        }

        // The number never shortens in a narrow panel, only the query after it.
        let (count, query) = if found.searching && found.results.is_empty() {
            (strings.text("searchResults.searching").to_owned(), None)
        } else if found.cancelled && found.results.is_empty() {
            let text = strings.text("searchResults.noResultsInCoverage");
            (text.to_owned(), None)
        } else {
            let count = match position(found) {
                Some((current, total, partial)) => strings
                    .text(if partial {
                        "searchResults.positionPartial"
                    } else {
                        "searchResults.position"
                    })
                    .replace("{current}", &current.to_string())
                    .replace("{total}", &total.to_string()),
                None => strings.count("searchResults.resultCount", found.results.len()),
            };
            (count, Some(for_query(&strings, &found.query.text)))
        };
        let summary = match &query {
            Some(query) => format!("{count} {query}"),
            None => count.clone(),
        };
        let wrapped = found.wrapped.filter(|_| !found.searching).map(|forward| {
            strings
                .text(if forward {
                    "searchResults.wrappedToFirst"
                } else {
                    "searchResults.wrappedToLast"
                })
                .to_owned()
        });
        let spoken = match &wrapped {
            Some(wrapped) => format!("{summary}. {wrapped}"),
            None => summary.clone(),
        };
        let progress = found
            .progress
            .filter(|_| found.searching || found.cancelled);
        let caption = |text: String, color: Hsla| {
            div()
                .flex_none()
                .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                .py(px(tokens::SPACE_2XL * scale))
                .text_size(px(tokens::TEXT_SIZE_CAPTION * scale))
                .text_color(color)
                .whitespace_normal()
                .child(text)
        };
        // Known with the first matches, so it never pushes the list down later.
        let range = found
            .results
            .first()
            .zip(found.results.last())
            .filter(|(first, _)| found.truncated || first.match_index > 0)
            .map(|(first, last)| {
                strings
                    .text("searchResults.showingRange")
                    .replace("{start}", &(first.match_index + 1).to_string())
                    .replace("{end}", &(last.match_index + 1).to_string())
            });
        // The count grows while the search runs. Only the final one is spoken, and its own
        // id makes it a new message on every system.
        let (id, voice) = if found.searching {
            ("search-status-running", Voice::Quiet)
        } else {
            ("search-status", Voice::Status)
        };
        let header = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap_x(px(tokens::SPACE_MD * scale))
            .min_h(px(tokens::CONTROL_HEIGHT_MD * scale))
            .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
            .text_size(px(tokens::TEXT_SIZE_META * scale))
            .text_color(theme.muted)
            .child(
                div()
                    .id(id)
                    .message(voice, spoken)
                    .debug_selector(|| "search-summary".into())
                    .relative()
                    // Without a query to shorten, the page count takes a second line instead.
                    .flex_auto()
                    .when(query.is_some(), |d| d.flex_1())
                    .min_w_0()
                    .flex()
                    .gap(px(tokens::SPACE_XS * scale))
                    .when(found.drawn.cut.contains("summary"), |d| {
                        d.app_tooltip(summary, "")
                    })
                    .child(
                        div()
                            .debug_selector(|| "search-position".into())
                            .when(query.is_some(), |d| d.flex_none().whitespace_nowrap())
                            .child(count),
                    )
                    .when_some(query, |d, query| {
                        d.child(
                            div()
                                .relative()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(cut_probe(
                                    vec![(query.clone().into(), 0..0)],
                                    1,
                                    record_cut(cx.entity(), "summary".into(), None),
                                ))
                                .child(query),
                        )
                    }),
            )
            .when(!found.results.is_empty(), |header| {
                let expand = found.folded.collapsed;
                let (icon, key) = if expand {
                    ("ph:tree-view", "searchResults.expandAll")
                } else {
                    ("ph:rows", "searchResults.collapseAll")
                };
                header.child(
                    crate::ui::IconButton::new(
                        "search-fold-all",
                        icon,
                        strings.text(key).to_owned(),
                    )
                    .size(px(tokens::CONTROL_HEIGHT_SM * scale))
                    .on_click(cx.listener(
                        move |viewer, _: &ClickEvent, _, cx| {
                            let Some(found) = viewer.found_mut() else {
                                return;
                            };
                            found.folded = Folds::new(!expand);
                            let current = found.current;
                            if !expand && found.header.is_none() {
                                found.header = current
                                    .and_then(|i| found.results.get(i))
                                    .map(|hit| hit.page_number);
                            }
                            let cursor = found.header;
                            viewer.reveal_rows(cursor.is_none(), |row, _| match row {
                                Row::Page { page, .. } => cursor == Some(page),
                                Row::Hit(i) => cursor.is_none() && Some(i) == current,
                            });
                            cx.notify();
                        },
                    )),
                )
            })
            .when_some(progress, |header, (scanned, total)| {
                header.child(
                    div().flex_none().child(
                        strings
                            .text("searchResults.pagesProgress")
                            .replace("{processed}", &scanned.min(total).to_string())
                            .replace("{total}", &total.to_string()),
                    ),
                )
            });
        let progress = progress_line(
            &strings,
            progress.map(|(scanned, total)| scanned as f32 / total.max(1) as f32),
            found.searching && self.search_loading.is_shown(),
            scale,
        );
        Some(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(header)
                .when_some(wrapped, |panel, text| {
                    panel.child(
                        caption(text, theme.muted).debug_selector(|| "search-wrapped".into()),
                    )
                })
                .when_some(range, |panel, range| {
                    panel.child(caption(range, theme.dimmed))
                })
                .when_some(incomplete, |panel, text| {
                    panel.child(
                        div()
                            .id("search-incomplete")
                            .message(Voice::Status, text.clone())
                            .debug_selector(|| "search-incomplete".into())
                            .child(caption(text, theme.muted)),
                    )
                })
                .child(progress)
                .when(!found.results.is_empty(), |panel| {
                    panel.child(self.result_rows(found, ring, &strings, theme, scale, cx))
                })
                .into_any_element(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn result_rows(
        &self,
        found: &Found,
        ring: bool,
        strings: &Strings,
        theme: Theme,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(sidebar) = self.tab.sidebar.as_ref() else {
            return div().into_any_element();
        };
        sidebar.focuses.rows_scale.set(scale);
        let handle = sidebar.focuses.scroll.clone();
        let list_focus = sidebar.focuses.list.clone();
        let list = rows(&found.results, &found.folded, &found.lines);
        let current = found.current.map(Row::Hit);
        let shown = found.drawn.place(&list, current, scale, &handle);
        let total = list.1;
        let built: Vec<AnyElement> = shown
            .map(|at| {
                let (row, top) = list.0[at];
                let content = match row {
                    Row::Page { page, count } => {
                        self.page_row(found, page, count, ring, strings, theme, scale, cx)
                    }
                    Row::Hit(index) => self.hit_row(found, index, ring, strings, theme, scale, cx),
                };
                let end = match row {
                    Row::Page { .. } => false,
                    Row::Hit(i) => found
                        .results
                        .get(i + 1)
                        .is_none_or(|next| next.page_number != found.results[i].page_number),
                };
                slot(&list, at, scale)
                    .when(top > 0. && matches!(row, Row::Page { .. }), |slot| {
                        slot.pt(px(tokens::SPACE_SM * scale))
                    })
                    .child(content)
                    .when(end, |slot| {
                        slot.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left_0()
                                .right_0()
                                .h(px(1.))
                                .bg(theme.border),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        let entity = cx.entity();
        div()
            .on_children_prepainted(move |bounds, _, cx| {
                entity.update(cx, |viewer, _| {
                    if let Some(list) = bounds.first() {
                        viewer.sidebar_bounds.insert("search-results", *list);
                    }
                });
            })
            .id("search-results")
            .role(Role::List)
            .aria_label(
                strings
                    .text("documentSourceSidebar.searchPlaceholder")
                    .to_owned(),
            )
            .when_some(found.total, |list, size| list.aria_size_of_set(size))
            .track_focus(&list_focus)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .on_key_down(cx.listener(Self::list_key))
            .child(crate::ui::panel::list(
                "search-results-rows",
                &handle,
                div()
                    .relative()
                    .w_full()
                    .h(px(total * scale))
                    .children(built),
            ))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn page_row(
        &self,
        found: &Found,
        page: u32,
        count: usize,
        ring: bool,
        strings: &Strings,
        theme: Theme,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let printed = self.page_labels().printed_page(page as usize);
        let title = strings
            .count("searchResults.pageWithCount", count)
            .replace("{page}", &printed);
        let open = !found.folded.contains(&page);
        let cursor = found.header == Some(page);
        let key = format!("page-{page}");
        let header = Header {
            icon: None,
            title: title.clone(),
            count: None,
            open,
            cut: found.drawn.cut.contains(&key),
        };
        header
            .row(
                ("search-page", page as usize),
                cursor && ring,
                theme,
                scale,
                record_cut(cx.entity(), key, None),
            )
            .debug_selector(move || format!("search-page-{page}"))
            .aria_label(title)
            .when(cursor, |row| row.aria_active_descendant())
            .on_mouse_down(MouseButton::Left, self.focus_results())
            .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                viewer.input("search-page", json!({"page": page}));
                viewer.fold_page(page, open, cx);
            }))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn hit_row(
        &self,
        found: &Found,
        index: usize,
        ring: bool,
        strings: &Strings,
        theme: Theme,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hit = &found.results[index];
        let current = found.current == Some(index);
        let cursor = current && found.header.is_none();
        let title = strings
            .text("searchResults.match")
            .replace("{index}", &(hit.page_match_index + 1).to_string());
        let page = strings.text("searchResults.page").replace(
            "{page}",
            &self.page_labels().printed_page(hit.page_number as usize),
        );
        let excerpt = preview(&hit.excerpt);
        let label = format!("{page}, {title}: {}", excerpt.0);
        let ordinal = hit.match_index;
        let key = format!("hit-{ordinal}");
        let row = Match {
            title,
            excerpt,
            current,
            cut: found.drawn.cut.contains(&key),
        };
        row.row(
            ("search-result", ordinal),
            cursor && ring,
            theme,
            scale,
            record_cut(cx.entity(), key, Some(index)),
            cx,
        )
        .debug_selector(move || format!("search-hit-{ordinal}"))
        .aria_label(label)
        .when(cursor, |row| row.aria_active_descendant())
        .on_mouse_down(MouseButton::Left, self.focus_results())
        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
            viewer.input("search-row", json!({"index": index}));
            viewer.select_match(index, cx)
        }))
        .into_any_element()
    }

    /// The list of results takes the keys after a press on one of its rows.
    pub(super) fn focus_results(
        &self,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + use<> {
        let sidebar = self.tab.sidebar.as_ref();
        let list = sidebar.map(|sidebar| sidebar.focuses.list.clone());
        move |_, window, cx| {
            if let Some(list) = &list {
                window.focus(list, cx);
            }
        }
    }

    /// Folds or unfolds a page's matches; unfolding brings them into view.
    pub(super) fn fold_page(&mut self, page: u32, fold: bool, cx: &mut Context<Self>) {
        let Some(found) = self.found_mut() else {
            return;
        };
        found.folded.set(page, fold);
        if found.header.is_some() {
            found.header = Some(page);
        }
        if !fold {
            self.reveal_rows(false, |row, results| match row {
                Row::Page { page: p, .. } => p == page,
                Row::Hit(index) => results[index].page_number == page,
            });
        }
        cx.notify();
    }

    /// Brings the rows `wanted` picks into view.
    pub(super) fn reveal_rows(&self, is_match: bool, wanted: impl Fn(Row, &[Hit]) -> bool) {
        let (Some(found), Some(sidebar)) = (self.found(), self.tab.sidebar.as_ref()) else {
            return;
        };
        let list = rows(&found.results, &found.folded, &found.lines);
        let (scale, handle) = (sidebar.focuses.rows_scale.get(), &sidebar.focuses.scroll);
        let wanted = |row| wanted(row, &found.results);
        found.drawn.reveal(&list, is_match, wanted, scale, handle);
    }
}

fn hit_title_weight(current: bool) -> FontWeight {
    if current {
        FontWeight::SEMIBOLD
    } else {
        FontWeight::NORMAL
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Folds, FontWeight, Hit, Row, Theme, hit_title_weight, incomplete_text, preview, rows,
    };
    use crate::{search::Excerpt, shell::settings::Settings, viewport::Viewer};
    use gpui::{Entity, VisualTestContext, px};
    use std::collections::BTreeSet;

    fn hit(page: u32, index: usize) -> Hit {
        Hit {
            page_number: page,
            page_match_index: 0,
            match_index: index,
            start_offset: 0,
            end_offset: 3,
            excerpt: Excerpt {
                prefix: true,
                suffix: false,
                before: "a long lead-in before the\nword ".into(),
                matched: "hit".into(),
                after: " and more".into(),
            },
        }
    }

    #[test]
    fn matches_group_under_their_pages_and_folding_takes_them_out() {
        let results = [hit(1, 0), hit(1, 1), hit(4, 2)];
        let (open, total) = rows(&results, &Folds::default(), &[]);
        let kinds: Vec<Row> = open.iter().map(|(row, _)| *row).collect();
        assert_eq!(
            kinds,
            [
                Row::Page { page: 1, count: 2 },
                Row::Hit(0),
                Row::Hit(1),
                Row::Page { page: 4, count: 1 },
                Row::Hit(2),
            ]
        );
        assert_eq!(total, 36. * 2. + 100. * 3.);
        let (folded, total) = rows(
            &results,
            &Folds {
                collapsed: false,
                exceptions: BTreeSet::from([1]),
            },
            &[],
        );
        assert_eq!(folded.len(), 3);
        assert_eq!(total, 36. * 2. + 100.);

        let (text, matched) = preview(&results[0].excerpt);
        assert_eq!(text, "…a long lead-in before the word hit and more");
        assert_eq!(&text[matched], "hit");
    }

    /// Two matches on each of 5,000 pages, shown in the panel.
    fn panel(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
        cx.executor().allow_parking();
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| viewer.focus_search(window, cx));
        });
        cx.run_until_parked();
        cx.simulate_input("hit");
        cx.run_until_parked();
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.run_search("", cx);
                let found = viewer.found_mut().unwrap();
                found.query.text = "hit".into();
                found.results = (0..10_000).map(|i| hit(i as u32 / 2 + 1, i)).collect();
                // As the first matches arrive, before the list was ever drawn.
                viewer.select_match(0, cx);
                let list = viewer.tab.sidebar.as_ref().unwrap().focuses.list.clone();
                window.focus(&list, cx);
                cx.notify();
            })
        });
        cx.run_until_parked();
        // Lay out the measured excerpts before comparing selection geometry.
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx)
        });
    }

    #[gpui::test]
    fn wide_search_keeps_scope_with_options_when_it_fits(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-width", cx);
        cx.simulate_resize(gpui::size(px(1960.), px(900.)));
        cx.update(|window, cx| {
            cx.global_mut::<Settings>().active.sidebar_width = 1000.;
            view.update(cx, |viewer, cx| viewer.focus_search(window, cx));
        });
        cx.run_until_parked();
        let query = cx.debug_bounds("search-query-column").unwrap();
        let scope = cx.debug_bounds("search-scope-0").unwrap();
        let option = cx.read(|cx| view.read(cx).sidebar_bounds["search-case"]);
        assert!(query.size.width <= px(400.));
        let help = cx.debug_bounds("search-explanation").unwrap();
        assert_eq!((help.left(), help.right()), (query.left(), query.right()));
        let action = cx.read(|cx| view.read(cx).sidebar_bounds["search-run"]);
        let last = cx.debug_bounds("search-scope-1").unwrap();
        assert_eq!(option.center().y, action.center().y);
        // The test font has wider glyphs than the desktop font.
        let available = query.right() - option.left() - action.right();
        if last.right() - scope.left() + px(crate::ui::tokens::SPACE_3XL) <= available {
            assert!((scope.center().y - option.center().y).abs() <= px(2.));
        } else {
            assert_eq!(scope.left(), option.left());
            assert!(scope.top() >= action.bottom());
        }
        assert!(last.right() <= query.right());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn only_rows_in_view_are_built_and_selection_moves_none(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-rows", cx);
        panel(&view, cx);
        cx.refresh().unwrap();
        cx.run_until_parked();
        let first = cx.debug_bounds("search-hit-0").expect("the first match");
        let second = cx.debug_bounds("search-hit-1").expect("the second match");
        let header = cx.debug_bounds("search-page-1").expect("a page header");
        assert_eq!(header.size.height, px(36.));
        assert!(first.size.height < px(100.));
        assert!((second.top() - first.bottom()).abs() <= px(1.));
        assert!(cx.debug_bounds("search-hit-400").is_none());
        let list = cx.debug_bounds("search-results-rows").unwrap();
        assert_eq!(header.top(), list.top(), "the first page's header shows");
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("search-hit-0"), Some(first));
        assert_eq!(cx.debug_bounds("search-hit-1"), Some(second));

        // The last row is reached and built without the ones between.
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        cx.refresh().unwrap();
        cx.run_until_parked();
        assert!(cx.debug_bounds("search-hit-9999").is_some());
        assert!(cx.debug_bounds("search-hit-0").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn measuring_overscan_keeps_the_visible_match_still(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-anchor", cx);
        cx.simulate_resize(gpui::size(px(1600.), px(850.)));
        panel(&view, cx);
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx)
            });
        };
        view.update(cx, |viewer, cx| {
            let found = viewer.found_mut().unwrap();
            found.results = (0..200)
                .map(|i| {
                    let mut item = hit(i as u32 / 2 + 1, i);
                    item.excerpt.before = "word ".repeat((i % 3) * 7);
                    item.excerpt.after.clear();
                    item
                })
                .collect();
            viewer.select_match(120, cx);
        });
        draw(cx);
        draw(cx);
        let list = cx.debug_bounds("search-results-rows").unwrap();
        let y = |cx: &mut VisualTestContext| {
            cx.debug_bounds("search-hit-120").unwrap().top()
                - cx.debug_bounds("search-results-rows").unwrap().top()
        };
        let wheel = |dy, cx: &mut VisualTestContext| {
            cx.simulate_event(gpui::ScrollEvent {
                position: list.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), dy)),
                ..Default::default()
            });
            draw(cx);
            draw(cx);
        };
        wheel(-y(cx) - px(4.), cx);
        let start = y(cx);
        assert!((start + px(4.)).abs() <= px(1.));
        view.update(cx, |v, cx| v.fold_page(1, true, cx));
        draw(cx);
        assert!((y(cx) - start).abs() <= px(1.));
        cx.update(|window, cx| {
            cx.global_mut::<Settings>().active.sidebar_width = 900.;
            window.refresh();
        });
        draw(cx);
        draw(cx);
        assert!((y(cx) - start).abs() <= px(1.));
        for _ in 0..12 {
            let before = y(cx);
            wheel(px(25.), cx);
            assert!((y(cx) - before - px(25.)).abs() <= px(1.));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_distant_match_stays_visible_when_narrower_rows_grow(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-narrow", cx);
        cx.simulate_resize(gpui::size(px(2000.), px(850.)));
        cx.update(|_, cx| cx.global_mut::<Settings>().active.sidebar_width = 1000.);
        panel(&view, cx);
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx)
            });
        };
        view.update(cx, |viewer, cx| {
            for hit in &mut viewer.found_mut().unwrap().results {
                hit.excerpt.before = "the river runs along the edge of the valley ".into();
            }
            viewer.select_match(120, cx);
        });
        for _ in 0..4 {
            draw(cx);
        }
        let wide = cx.debug_bounds("search-hit-120").unwrap();
        view.update(cx, |viewer, cx| viewer.select_match(0, cx));
        draw(cx);
        cx.update(|window, cx| {
            cx.global_mut::<Settings>().active.sidebar_width = 260.;
            window.refresh();
        });
        draw(cx);
        view.update(cx, |viewer, cx| viewer.select_match(120, cx));
        for _ in 0..4 {
            draw(cx);
        }
        let list = cx.debug_bounds("search-results-rows").unwrap();
        let hit = cx.debug_bounds("search-hit-120").expect("selected match");
        assert!(hit.size.height > wide.size.height, "{hit:?} vs {wide:?}");
        assert!(
            hit.top() >= list.top() - px(1.) && hit.bottom() <= list.bottom() + px(1.),
            "{hit:?} outside {list:?}"
        );

        // Scroll back by hand while the jump is still settling.
        view.update(cx, |viewer, cx| viewer.select_match(0, cx));
        draw(cx);
        view.update(cx, |viewer, cx| viewer.select_match(120, cx));
        cx.simulate_event(gpui::ScrollEvent {
            position: list.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(140.))),
            ..Default::default()
        });
        draw(cx);
        draw(cx);
        assert!(
            cx.debug_bounds("search-hit-120")
                .is_none_or(|h| h.top() > list.bottom())
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn page_keys_turn_pages_from_the_results(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-page-keys", cx);
        panel(&view, cx);
        view.update(cx, |viewer, cx| {
            viewer.jump(1);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("pagedown");
        assert_eq!(cx.read(|cx| view.read(cx).page), 2);
        cx.simulate_keystrokes("pageup");
        assert_eq!(cx.read(|cx| view.read(cx).page), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn collapse_all_applies_to_current_results_and_a_new_search_opens_all_pages(
        cx: &mut gpui::TestAppContext,
    ) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-collapse", cx);
        panel(&view, cx);
        let toggle = |cx: &mut VisualTestContext| {
            let bounds = cx.debug_bounds("icon-button:search-fold-all").unwrap();
            cx.simulate_click(bounds.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        toggle(cx);
        assert!(cx.debug_bounds("search-hit-0").is_none());
        let first = cx.debug_bounds("search-page-1").unwrap();
        let second = cx.debug_bounds("search-page-2").unwrap();
        assert!(first.bottom() < second.top());
        view.update(cx, |viewer, cx| {
            viewer.run_search("", cx);
            let found = viewer.found_mut().unwrap();
            found.query.text = "new".into();
            found.results = vec![hit(1, 0), hit(2, 1)];
            viewer.select_match(1, cx);
        });
        cx.run_until_parked();
        assert!(cx.read(|cx| !view.read(cx).found().unwrap().folded.collapsed));
        assert!(cx.debug_bounds("search-hit-0").is_some());
        assert!(cx.debug_bounds("search-hit-1").is_some());
        toggle(cx);
        assert!(cx.debug_bounds("search-hit-0").is_none());
        assert!(cx.debug_bounds("search-hit-1").is_none());
        toggle(cx);
        assert!(cx.debug_bounds("search-hit-0").is_some());
        assert!(cx.debug_bounds("search-hit-1").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_keyboard_folds_pages_and_moves_over_what_shows(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-folds", cx);
        panel(&view, cx);
        let state = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let found = view.read(cx).found().unwrap();
                (found.current, found.header, found.folded.exceptions.clone())
            })
        };
        let keys = |cx: &mut VisualTestContext, keys: &str| {
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
        };
        keys(cx, "left");
        assert_eq!(state(cx), (Some(0), Some(1), BTreeSet::from([1])));
        assert!(cx.debug_bounds("search-hit-0").is_none());
        // Down skips the folded matches to the next header, then its match.
        keys(cx, "down");
        assert_eq!(state(cx).1, Some(2));
        keys(cx, "down");
        assert_eq!((state(cx).0, state(cx).1), (Some(2), None));
        let hit = cx.debug_bounds("search-hit-2").unwrap();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            assert!(
                window.painted_quads().iter().any(|q| {
                    q.bounds == hit.scale(window.scale_factor())
                        && q.border_widths != gpui::Edges::default()
                        && q.border_color == theme.primary
                }),
                "the keyboard cursor needs an opaque ring over the selected hit"
            );
        });
        keys(cx, "up up enter");
        assert_eq!(state(cx).2, BTreeSet::new());
        assert!(cx.debug_bounds("search-hit-0").is_some());
        // A step to a match on a folded page opens the page.
        keys(cx, "left");
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.select_match(1, cx)));
        cx.run_until_parked();
        assert_eq!(state(cx), (Some(1), None, BTreeSet::new()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_partial_index_is_said_with_and_without_matches(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-partial", cx);
        panel(&view, cx);
        assert!(cx.debug_bounds("search-incomplete").is_none());
        let coverage = crate::search::Coverage {
            page_count: 2000,
            pages_scanned: 1200,
            truncated: true,
            incomplete_text: true,
            ..Default::default()
        };
        let strings = cx.update(|_, cx| cx.global::<Settings>().active.strings.clone());
        assert_eq!(
            incomplete_text(&coverage, &strings).unwrap(),
            "Only 1200 of 2000 pages were searched because the text index reached its size \
             limit. To continue, extract pages 1201\u{2013}2000 into a new PDF and search it. \
             Some text could not be read. Search results may be incomplete."
        );
        let show =
            |cx: &mut VisualTestContext, coverage: &crate::search::Coverage, searching: bool| {
                let coverage = coverage.clone();
                view.update(cx, |viewer, cx| {
                    let found = viewer.found_mut().unwrap();
                    found.coverage = Some(coverage);
                    found.searching = searching;
                    cx.notify();
                });
                cx.run_until_parked();
            };
        let status = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let nodes = cx.update(|window, _| crate::ui::a11y_nodes(window));
            let ids: Vec<_> = nodes
                .values()
                .filter(|node| node["aria"]["role"] == "Status")
                .map(|node| node["element_id"].to_string())
                .filter(|id| id.contains("search-status"))
                .collect();
            ids.concat()
        };
        cx.simulate_accessibility_activation();
        // Not while the search still runs.
        show(cx, &coverage, true);
        assert!(cx.debug_bounds("search-incomplete").is_none());
        assert!(status(cx).contains("search-status-running"));
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(tree.contains("ProgressIndicator"), "{tree}");
        });
        show(cx, &coverage, false);
        // The final count is a new message, so Linux speaks it too.
        let settled = status(cx);
        assert!(settled.contains("search-status") && !settled.contains("running"));
        let warning = cx.debug_bounds("search-incomplete").expect("the warning");
        let list = cx.debug_bounds("search-results-rows").unwrap();
        assert!(warning.bottom() <= list.top());
        let skipped = crate::search::Coverage {
            pages_scanned: coverage.page_count,
            truncated: false,
            ..coverage
        };
        show(cx, &skipped, false);
        assert_eq!(
            incomplete_text(&skipped, &strings).unwrap(),
            "Some text could not be read. Search results may be incomplete."
        );
        assert!(cx.debug_bounds("search-incomplete").is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_search_in_pages_without_text_offers_ocr(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-wordless", cx);
        panel(&view, cx);
        let button = |cx: &mut VisualTestContext, scanned, wordless, incomplete_text, cancelled| {
            view.update(cx, |viewer, cx| {
                let found = viewer.found_mut().unwrap();
                found.results.clear();
                found.current = None;
                found.cancelled = cancelled;
                found.coverage = Some(crate::search::Coverage {
                    page_count: 4,
                    pages_scanned: scanned,
                    truncated: false,
                    incomplete_text,
                    wordless,
                    ..Default::default()
                });
                cx.notify();
            });
            cx.run_until_parked();
            cx.refresh().unwrap();
            cx.run_until_parked();
            cx.debug_bounds("search-recognize-text")
        };
        assert!(
            button(cx, 4, true, false, false).is_some(),
            "a scan without text offers recognition"
        );
        assert!(
            button(cx, 4, true, true, false).is_none(),
            "a page was not read"
        );
        assert!(
            button(cx, 4, true, false, true).is_none(),
            "the search was stopped"
        );
        assert!(
            button(cx, 3, true, false, false).is_none(),
            "a blank prefix does not establish that the whole document lacks text"
        );
        view.update(cx, |viewer, _| viewer.set_editor_busy_for_test(true));
        let disabled = button(cx, 4, false, false, false).expect("keeps the place of OCR");
        cx.simulate_click(disabled.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| assert!(!view.read(cx).ocr_dialog_open()));
        view.update(cx, |viewer, _| viewer.set_editor_busy_for_test(false));
        let shown = button(cx, 4, false, false, false).expect("a cover with text still offers OCR");
        assert!(shown.top() >= cx.debug_bounds("search-status").unwrap().bottom());
        cx.simulate_click(shown.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(view.read(cx).controls.dialog_kind(), Some("ocr")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn only_cut_off_texts_are_offered_whole(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-cut", cx);
        panel(&view, cx);
        view.update(cx, |viewer, cx| {
            let found = viewer.found_mut().unwrap();
            found.results[1].excerpt.after = " and much more".repeat(60);
            cx.notify();
        });
        cx.run_until_parked();
        cx.refresh().unwrap();
        cx.run_until_parked();
        let cut = cx.update(|_, cx| view.read(cx).found().unwrap().drawn.cut.clone());
        assert!(cut.contains("hit-1"), "{cut:?}");
        assert!(!cut.contains("hit-0") && !cut.contains("page-1"), "{cut:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn current_search_hit_header_uses_semibold_without_row_shift(cx: &mut gpui::TestAppContext) {
        assert_eq!(hit_title_weight(true), FontWeight::SEMIBOLD);
        assert_eq!(hit_title_weight(false), FontWeight::NORMAL);

        cx.executor().allow_parking();
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-weight", cx);
        panel(&view, cx);
        let before_0 = cx.debug_bounds("search-hit-0").unwrap();
        let before_1 = cx.debug_bounds("search-hit-1").unwrap();
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.select_match(1, cx)));
        cx.run_until_parked();
        cx.refresh().unwrap();
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("search-hit-0").unwrap(), before_0);
        assert_eq!(cx.debug_bounds("search-hit-1").unwrap(), before_1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn spoken_search_hit_names_printed_and_pdf_page_and_typed_jump_lands_there(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-printed", cx);
        cx.simulate_accessibility_activation();
        let a4 = crate::layout::PageBox {
            view_box: [0.0, 0.0, 595.0, 842.0],
            rotation: 0,
            user_unit: 1.0,
        };
        panel(&view, cx);
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                let doc = viewer.document.as_mut().unwrap();
                doc.pages = vec![a4; 25];
                doc.pages_generation = doc.pages_generation.wrapping_add(1);
                doc.labels = crate::page_labels::PageLabels::from_report(
                    serde_json::json!([
                        {"pageIndex": 0, "style": "r"},
                        {"pageIndex": 12, "style": "D"}
                    ]),
                    25,
                );
                let found = viewer.found_mut().unwrap();
                found.results = vec![hit(13, 0)];
                viewer.select_match(0, cx);
                cx.notify();
            });
            window.refresh();
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        let spoken = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let nodes = crate::ui::a11y_nodes(window);
            nodes
                .values()
                .filter_map(|node| node["aria"]["label"].as_str())
                .find(|label| label.starts_with("Page 1 (13), "))
                .map(str::to_owned)
        });
        let spoken = spoken.expect("spoken search hit should name printed and PDF page");
        let printed = spoken
            .strip_prefix("Page ")
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();
        assert_eq!(printed, "1");
        cx.update(|window, cx| window.focus(&view.read(cx).focus.clone(), cx));
        cx.simulate_keystrokes("home");
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).page), 1);
        cx.simulate_keystrokes(&format!("{printed} enter"));
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| view.read(cx).page), 13);
        let _ = std::fs::remove_dir_all(dir);
    }
}
