//! The Search panel's results (Stable `DocumentSearchResults.vue` and
//! `DocumentSearchResultItem.vue`): a summary line, then the current window's
//! matches under page headers that fold. Rows have one height per kind, so
//! only the ones in view are built.
use super::{Viewer, find::Found};
use crate::{
    search::{self, Hit},
    shell::{catalog::Strings, settings::Settings, theme::Theme},
    ui::tokens,
};
use gpui::{
    Animation, AnimationExt as _, AnyElement, ClickEvent, Context, FontWeight, HighlightStyle,
    Hsla, IntoElement, MouseButton, Role, StyledText, Transformation, div, percentage, prelude::*,
    px, rgba, svg,
};
use serde_json::json;
use std::{collections::BTreeSet, ops::Range, time::Duration};
use unicode_bidi::{BidiClass, bidi_class};

/// `--app-search-virtual-group-row-height` and `--app-search-virtual-row-height`.
const PAGE_ROW: f32 = 36.;
const HIT_ROW: f32 = 100.;
/// The list's inset on each side (`app-scroll-region--balanced`).
const GUTTER: f32 = 15.;
/// Rows built beyond each edge of the list.
const OVERSCAN: f32 = 400.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Row {
    /// A page header and how many of the window's matches it holds.
    Page { page: u32, count: usize },
    /// The match at this index of the window.
    Hit(usize),
}

impl Row {
    fn height(self) -> f32 {
        match self {
            Self::Page { .. } => PAGE_ROW,
            Self::Hit(_) => HIT_ROW,
        }
    }
}

/// The list's rows with their tops, unscaled: one header per page of `results`
/// (which are in page order), each followed by its matches unless folded.
pub(super) fn rows(results: &[Hit], folded: &BTreeSet<u32>) -> (Vec<(Row, f32)>, f32) {
    let mut rows = Vec::new();
    let mut top = 0.;
    let mut push = |row: Row| {
        rows.push((row, top));
        top += row.height();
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
    text.push_str(&excerpt.before);
    let start = text.len();
    text.push_str(&excerpt.matched);
    let matched = start..text.len();
    text.push_str(&excerpt.after);
    if excerpt.suffix {
        text.push('…');
    }
    (text.replace(['\n', '\r', '\t'], " "), matched)
}

/// `--app-document-search-result-focus-ring`.
fn focus_ring(cx: &gpui::App) -> Hsla {
    let dark = cx.global::<Settings>().active.dark;
    let palette = if dark { tokens::DARK } else { tokens::LIGHT };
    rgba(palette.document_search_result_focus_ring).into()
}

fn preview_element(
    excerpt: &search::Excerpt,
    highlight: Hsla,
    theme: Theme,
    scale: f32,
) -> impl IntoElement {
    let (text, matched) = preview(excerpt);
    let block = div()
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
        return block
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
    block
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

/// `DocumentPanelEmptyState.vue`.
fn empty_state(
    icon: &'static str,
    title: &str,
    description: String,
    theme: Theme,
    scale: f32,
) -> AnyElement {
    div()
        .flex()
        .items_start()
        .gap(px(tokens::SPACE_3XL * scale))
        .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
        .py(px(tokens::SPACE_12XL * scale))
        .child(
            svg()
                .path(icon)
                .size(px(18. * scale))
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

impl Viewer {
    /// Everything below the query bar. The keyboard's row shows a ring while
    /// the list has the focus.
    pub(super) fn search_results(&self, ring: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let found = self.found().filter(|found| !found.query.text.is_empty());
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let (scale, strings) = (active.scale(), active.strings.clone());
        let status = |label: String| {
            div()
                .id("search-status")
                .role(Role::Status)
                .aria_label(label)
        };
        let empty = |icon, title: &str, description: String| {
            Some(
                status(title.to_owned())
                    .flex_1()
                    .min_h_0()
                    .child(empty_state(icon, title, description, theme, scale))
                    .into_any_element(),
            )
        };
        let Some(found) = found else {
            return empty(
                "ph:magnifying-glass",
                strings.text("searchResults.enterSearchTerm"),
                strings.text("searchResults.enterSearchHint").to_owned(),
            );
        };
        if !found.searching {
            if let Some(error) = &found.error {
                return empty(
                    "ph:warning",
                    strings.text("searchResults.error"),
                    error.clone(),
                );
            }
            if found.results.is_empty() {
                return empty(
                    "ph:magnifying-glass",
                    strings.text("searchResults.noResults"),
                    strings.text("searchResults.noResultsHint").to_owned(),
                );
            }
        }

        let summary = if found.searching && found.results.is_empty() {
            strings.text("searchResults.searching").to_owned()
        } else {
            format!(
                "{} {}",
                strings.count("searchResults.resultCount", found.results.len()),
                strings
                    .text("searchResults.forQuery")
                    .replace("{query}", &found.query.text)
            )
        };
        let progress = found.progress.filter(|_| found.searching);
        let caption = |text: String| {
            div()
                .flex_none()
                .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
                .py(px(tokens::SPACE_2XL * scale))
                .text_size(px(tokens::TEXT_SIZE_CAPTION * scale))
                .text_color(theme.dimmed)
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
        let header = status(summary.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(tokens::SPACE_MD * scale))
            .h(px(tokens::CONTROL_HEIGHT_MD * scale))
            .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
            .text_size(px(tokens::TEXT_SIZE_META * scale))
            .text_color(theme.muted)
            .child(div().flex_1().min_w_0().truncate().child(summary))
            .when(found.searching, |header| {
                header.child(
                    svg()
                        .path("ph:circle-notch")
                        .size(px(14. * scale))
                        .flex_none()
                        .text_color(theme.muted)
                        .with_animation(
                            "search-spinner",
                            Animation::new(Duration::from_secs(1)).repeat(),
                            |icon, delta| {
                                icon.with_transformation(Transformation::rotate(percentage(delta)))
                            },
                        ),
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
        let fraction = progress.map_or(0., |(scanned, total)| {
            (scanned as f32 / total.max(1) as f32).min(1.)
        });
        Some(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(header)
                .when_some(range, |panel, range| panel.child(caption(range)))
                // Kept in place when idle, so finishing does not lift the list.
                .child(
                    div()
                        .flex_none()
                        .h(px(3. * scale))
                        .when(found.searching, |bar| bar.bg(theme.border))
                        .child(div().h_full().w(gpui::relative(fraction)).bg(theme.primary)),
                )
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
        let handle = sidebar.focuses.scroll.clone();
        let list_focus = sidebar.focuses.list.clone();
        let (rows, total) = rows(&found.results, &found.folded);
        // The handle knows its height after the first frame.
        let height = match f32::from(handle.bounds().size.height) {
            h if h > 0. => h,
            _ => 1200.,
        };
        let scrolled = (-f32::from(handle.offset().y)).clamp(0., (total * scale - height).max(0.));
        let from =
            rows.partition_point(|(row, top)| (top + row.height()) * scale < scrolled - OVERSCAN);
        let to = rows.partition_point(|(_, top)| top * scale <= scrolled + height + OVERSCAN);
        let built: Vec<AnyElement> = rows[from..to]
            .iter()
            .map(|&(row, top)| {
                let content = match row {
                    Row::Page { page, count } => {
                        self.page_row(found, page, count, ring, strings, theme, scale, cx)
                    }
                    Row::Hit(index) => self.hit_row(found, index, ring, strings, theme, scale, cx),
                };
                div()
                    .absolute()
                    .top(px(top * scale))
                    .left_0()
                    .right_0()
                    .h(px(row.height() * scale))
                    .child(content)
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
            .child(
                div()
                    .id("search-results-rows")
                    .debug_selector(|| "search-results-rows".into())
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&handle)
                    .px(px(GUTTER))
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(total * scale))
                            .children(built),
                    ),
            )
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
        let printed = self
            .document
            .as_ref()
            .and_then(|d| d.labels.label(page as usize))
            .filter(|label| *label != page.to_string())
            .map_or_else(|| page.to_string(), |label| format!("{label} ({page})"));
        let title = strings
            .count("searchResults.pageWithCount", count)
            .replace("{page}", &printed);
        let palette = if cx.global::<Settings>().active.dark {
            tokens::DARK
        } else {
            tokens::LIGHT
        };
        let muted: Hsla = rgba(palette.bg_muted).into();
        let open = !found.folded.contains(&page);
        let cursor = found.header == Some(page);
        let list_focus = self
            .tab
            .sidebar
            .as_ref()
            .map(|sidebar| sidebar.focuses.list.clone());
        div()
            .id(("search-page", page as usize))
            .debug_selector(move || format!("search-page-{page}"))
            .role(Role::Button)
            .aria_label(title.clone())
            .aria_expanded(open)
            .when(cursor, |row| row.aria_active_descendant())
            .size_full()
            .flex()
            .items_center()
            .gap(px(tokens::SPACE_MD * scale))
            .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
            .border_2()
            .border_color(gpui::transparent_black())
            .when(cursor && ring, |row| row.border_color(focus_ring(cx)))
            .rounded(px(tokens::CONTROL_RADIUS))
            .bg(muted)
            .hover(move |row| row.bg(theme.hover))
            .cursor_pointer()
            .text_size(px(tokens::TEXT_SIZE_BODY_SM * scale))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.text)
            .child(
                svg()
                    .path(if open {
                        "ph:caret-down"
                    } else {
                        "ph:caret-right"
                    })
                    .size(px(tokens::ICON_SIZE_XS * scale))
                    .flex_none()
                    .text_color(theme.dimmed),
            )
            .child(div().flex_1().min_w_0().truncate().child(title))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if let Some(focus) = &list_focus {
                    window.focus(focus, cx);
                }
            })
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
        let dark = cx.global::<Settings>().active.dark;
        let palette = if dark { tokens::DARK } else { tokens::LIGHT };
        let highlight: Hsla = rgba(if current {
            palette.search_highlight_current_bg
        } else {
            palette.document_search_result_highlight_bg
        })
        .into();
        let title = strings
            .text("searchResults.match")
            .replace("{index}", &(hit.page_match_index + 1).to_string());
        let page = strings
            .text("searchResults.page")
            .replace("{page}", &hit.page_number.to_string());
        let (excerpt, _) = preview(&hit.excerpt);
        let list_focus = self
            .tab
            .sidebar
            .as_ref()
            .map(|sidebar| sidebar.focuses.list.clone());
        let focused = list_focus.clone();
        let ordinal = hit.match_index;
        div()
            .id(("search-result", ordinal))
            .debug_selector(move || format!("search-hit-{ordinal}"))
            .role(Role::ListItem)
            .aria_label(format!("{page}, {title}: {excerpt}"))
            .aria_selected(current)
            // AccessKit counts positions from 0 and reads the size from the list.
            .aria_position_in_set(ordinal)
            .when(cursor, |row| row.aria_active_descendant())
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(tokens::SPACE_SM * scale))
            .px(px(tokens::SIDEBAR_ROW_PADDING_INLINE * scale))
            .py(px(tokens::SPACE_2XL * scale))
            .rounded(px(tokens::CONTROL_RADIUS))
            // The border is always there, so selection moves nothing.
            .border_1()
            .border_l_2()
            .border_color(gpui::transparent_black())
            .when(current, |row| {
                row.bg(theme.selected).border_color(theme.primary)
            })
            .when(!current, |row| row.hover(move |row| row.bg(theme.hover)))
            .when(cursor && ring, |row| row.border_color(focus_ring(cx)))
            .cursor_pointer()
            .child(
                div()
                    .flex_none()
                    .text_size(px(tokens::TEXT_SIZE_META * scale))
                    .line_height(px(16. * scale))
                    .text_color(if current { theme.primary } else { theme.muted })
                    .child(title),
            )
            .child(preview_element(&hit.excerpt, highlight, theme, scale))
            // The list takes the keys after a click.
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if let Some(focus) = &focused {
                    window.focus(focus, cx);
                }
            })
            .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                viewer.input("search-row", json!({"index": index}));
                viewer.select_match(index, cx)
            }))
            .into_any_element()
    }

    /// Folds or unfolds a page's matches; unfolding brings them into view.
    pub(super) fn fold_page(&mut self, page: u32, fold: bool, cx: &mut Context<Self>) {
        let Some(found) = self.found_mut() else {
            return;
        };
        if fold {
            found.folded.insert(page);
        } else {
            found.folded.remove(&page);
        }
        if found.header.is_some() {
            found.header = Some(page);
        }
        if !fold {
            self.reveal_rows(cx, |row, results| match row {
                Row::Page { page: p, .. } => p == page,
                Row::Hit(index) => results[index].page_number == page,
            });
        }
        cx.notify();
    }

    /// Scrolls the list the least that shows the rows `wanted` picks, or their
    /// start when they are taller than the list.
    pub(super) fn reveal_rows(&self, cx: &gpui::App, wanted: impl Fn(Row, &[Hit]) -> bool) {
        let (Some(found), Some(sidebar)) = (self.found(), self.tab.sidebar.as_ref()) else {
            return;
        };
        let scale = cx.global::<Settings>().active.scale();
        let (rows, _) = rows(&found.results, &found.folded);
        let mut span = rows.iter().filter(|(row, _)| wanted(*row, &found.results));
        let Some(&(first, start)) = span.next() else {
            return;
        };
        let end = span
            .last()
            .map_or(start + first.height(), |&(row, top)| top + row.height());
        let handle = &sidebar.focuses.scroll;
        let height = f32::from(handle.bounds().size.height);
        // A list not yet laid out starts at its top.
        if height <= 0. {
            return;
        }
        let scrolled = -f32::from(handle.offset().y);
        let (start, end) = (start * scale, end * scale);
        let to = if start < scrolled || end - start > height {
            start
        } else if end > scrolled + height {
            end - height
        } else {
            return;
        };
        handle.set_offset(gpui::point(px(0.), px(-to.max(0.))));
    }
}

#[cfg(test)]
mod tests {
    use super::{Hit, Row, preview, rows};
    use crate::{search::Excerpt, viewport::Viewer};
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
        let (open, total) = rows(&results, &BTreeSet::new());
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
        let (folded, total) = rows(&results, &BTreeSet::from([1]));
        assert_eq!(folded.len(), 3);
        assert_eq!(total, 36. * 2. + 100.);

        let (text, matched) = preview(&results[0].excerpt);
        assert_eq!(text, "…a long lead-in before the word hit and more");
        assert_eq!(&text[matched], "hit");
    }

    /// Two matches on each of 2,000 pages, shown in the panel.
    fn panel(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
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
                found.results = (0..4000).map(|i| hit(i as u32 / 2 + 1, i)).collect();
                // As the first matches arrive, before the list was ever drawn.
                viewer.select_match(0, cx);
                let list = viewer.tab.sidebar.as_ref().unwrap().focuses.list.clone();
                window.focus(&list, cx);
                cx.notify();
            })
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn only_rows_in_view_are_built_and_selection_moves_none(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-rows", cx);
        panel(&view, cx);
        let first = cx.debug_bounds("search-hit-0").expect("the first match");
        let second = cx.debug_bounds("search-hit-1").expect("the second match");
        let header = cx.debug_bounds("search-page-1").expect("a page header");
        assert_eq!((header.size.height, first.size.height), (px(36.), px(100.)));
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
        assert!(cx.debug_bounds("search-hit-3999").is_some());
        assert!(cx.debug_bounds("search-hit-0").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn the_keyboard_folds_pages_and_moves_over_what_shows(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-folds", cx);
        panel(&view, cx);
        let state = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let found = view.read(cx).found().unwrap();
                (found.current, found.header, found.folded.clone())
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
}
