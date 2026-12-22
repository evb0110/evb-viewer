//! The dedicated Search sidebar tab (M16, C6 Handoff 12): the search query
//! runs a document search, and the panel lists one bounded window of its matches.
//! Next and Previous walk the matches across windows the way Electron's
//! `goToResult` does: past a truncated window the next one starts after its
//! last ordinal, before the first a window ends just before it, and with
//! nothing further they wrap to the first match or to the last window.
//!
//! The current match is painted over its page and kept in view. The list is
//! virtualized; it takes the keyboard (Up, Down, Home, End, Enter) and its
//! current row is the focused list's active descendant with its ordinal and
//! the total count, so a screen reader can move among matches that are not
//! on screen (AT03).
use super::{Source, Viewer};
use crate::{
    field::Field,
    layout::{Affinity, Anchor},
    search::{self, Event, Hit, Offset, Query, Request, Search},
    selection::layer::Mark,
    shell::{
        settings::Settings,
        theme::{KeyboardControl, Theme},
    },
    ui::TooltipExt as _,
};
use futures::StreamExt;
use gpui::{
    AnyElement, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, HighlightStyle,
    KeyDownEvent, MouseButton, ParentElement, Role, ScrollStrategy, Styled, StyledText,
    UniformListScrollHandle, Window, div, prelude::*, px, svg, uniform_list,
};
use serde_json::json;
use std::time::Instant;
use unicode_bidi::{BidiClass, bidi_class};
use unicode_segmentation::UnicodeSegmentation;

/// Keep the match near the beginning of the visible excerpt even when the
/// index supplies a long lead-in. Preserve graphemes and prefer whole words.
fn preview(excerpt: &search::Excerpt) -> (String, std::ops::Range<usize>) {
    let mut before = excerpt.before.as_str();
    if let Some((offset, _)) = before.grapheme_indices(true).rev().nth(11)
        && offset > 0
    {
        let tail = &before[offset..];
        before = tail
            .split_once(char::is_whitespace)
            .map(|(_, rest)| rest.trim_start())
            .filter(|rest| !rest.is_empty())
            .unwrap_or(tail);
    }
    let mut text = String::new();
    if excerpt.prefix || before.len() < excerpt.before.len() {
        text.push('…');
    }
    text.push_str(before);
    let start = text.len();
    text.push_str(&excerpt.matched);
    let matched = start..text.len();
    text.push_str(&excerpt.after);
    if excerpt.suffix {
        text.push('…');
    }
    (text.replace(['\n', '\r', '\t'], " "), matched)
}

fn preview_element(excerpt: &search::Excerpt, theme: Theme, scale: f32) -> impl IntoElement {
    let (text, matched) = preview(excerpt);
    let block = div()
        .text_size(px(13. * scale))
        .line_height(px(18. * scale));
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
                div()
                    .truncate()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.primary)
                    .child(text[matched].to_owned()),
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
                color: Some(theme.primary),
                ..Default::default()
            },
        )]))
}

#[cfg(test)]
mod tests {
    use super::{preview, search::Excerpt};

    #[test]
    fn search_preview_preserves_the_match_and_short_context() {
        let mut excerpt = Excerpt {
            prefix: false,
            suffix: true,
            before: "Hello there ".into(),
            matched: "café\nكتاب".into(),
            after: " here".into(),
        };
        let (text, matched) = preview(&excerpt);
        assert_eq!(text, "Hello there café كتاب here…");
        assert_eq!(&text[matched], "café كتاب");

        excerpt.before = "Approval condition includes prior ".into();
        let (text, matched) = preview(&excerpt);
        assert_eq!(text, "…prior café كتاب here…");
        assert_eq!(&text[matched], "café كتاب");

        // Without word boundaries keep the whole last grapheme, including its mark.
        excerpt.before = "e\u{301}".repeat(15);
        let (text, matched) = preview(&excerpt);
        assert_eq!(
            &text[..matched.start],
            format!("…{}", "e\u{301}".repeat(12))
        );
        assert_eq!(&text[matched], "café كتاب");
    }
    /// A DjVu match low on a tall page comes into view from the same page,
    /// another page and a turned one, continuous or one page at a time, and
    /// from either side of a page zoomed wider than the view.
    #[gpui::test]
    fn a_djvu_match_far_down_a_page_is_scrolled_into_view(cx: &mut gpui::TestAppContext) {
        use crate::engine::{DjvuDocument, DjvuPageSize};
        use serde_json::json;
        use std::collections::BTreeSet;
        for (continuous, rotation, wide) in [
            (true, 0, false),
            (false, 0, false),
            (true, 180, false),
            (false, 90, false),
            (true, 0, true),
            (false, 0, true),
        ] {
            let (dir, view, cx) = super::super::tab::tests::editable_tab("djvu-reveal", cx);
            // Upright 1200x3000; the raw pixels and their zones are turned.
            let raw = if rotation == 90 {
                (3000., 1200.)
            } else {
                (1200., 3000.)
            };
            // One word near the upright foot and one near its head, both
            // centred across the page.
            let (foot, head): ([f64; 4], [f64; 4]) = match rotation {
                90 => ([20., 500., 80., 700.], [2900., 500., 2960., 700.]),
                180 => ([500., 2920., 700., 2980.], [500., 40., 700., 100.]),
                // Wide: the words sit at opposite edges of the page.
                _ if wide => ([1100., 20., 1180., 80.], [20., 2900., 100., 2960.]),
                _ => ([500., 20., 700., 80.], [500., 2900., 700., 2960.]),
            };
            let zone = |r: [f64; 4]| {
                json!({"type": "word", "lineId": 0, "text": "hit",
                    "xmin": r[0], "ymin": r[1], "xmax": r[2], "ymax": r[3]})
            };
            cx.update(|window, cx| {
                view.update(cx, |viewer, cx| {
                    let size = DjvuPageSize {
                        width: 1200,
                        height: 3000,
                        dpi: 100,
                        rotation,
                    };
                    let (djvu, pages) = crate::viewport_djvu::Djvu::new(DjvuDocument {
                        epoch: 1,
                        page_count: 3,
                        doc_type: "single".into(),
                        pages: vec![Some(size); 3],
                    })
                    .unwrap();
                    let document = viewer.document.as_mut().unwrap();
                    document.source = super::Source::Djvu(djvu);
                    document.pages = pages;
                    document.pages_generation += 1;
                    viewer.continuous = continuous;
                    if wide {
                        viewer.zoom = super::super::Zoom::Manual(4.);
                    }
                    viewer.toggle_sidebar(window, cx);
                    viewer.run_search("", cx);
                    let found = viewer.found_mut().unwrap();
                    // Page 1's head word, its foot word, then page 3's foot word.
                    for (index, (page, start)) in [(1, 0), (1, 4), (3, 4)].into_iter().enumerate() {
                        found.results.push(super::Hit {
                            page_number: page,
                            page_match_index: index,
                            match_index: index,
                            start_offset: start,
                            end_offset: start + 3,
                            excerpt: Excerpt {
                                prefix: false,
                                suffix: false,
                                before: String::new(),
                                matched: "hit".into(),
                                after: String::new(),
                            },
                        });
                    }
                    cx.notify();
                })
            });
            // Next, Previous, a click on a result (Enter selects the same way).
            for (step, select) in [1, 2, 1, 0, 1].into_iter().enumerate() {
                cx.update(|_, cx| {
                    view.update(cx, |viewer, cx| {
                        let now = viewer.found().unwrap().current.unwrap_or(0);
                        match step {
                            1 => viewer.step_match(true, cx),
                            2 => viewer.step_match(false, cx),
                            _ => viewer.select_match(select, cx),
                        }
                        assert_eq!(viewer.found().unwrap().current, Some(select), "from {now}");
                    })
                });
                cx.run_until_parked();
                // The page's zones arrive, as the view session would send them.
                cx.update(|_, cx| {
                    view.update(cx, |viewer, cx| {
                        let page = viewer.found().unwrap().results[select].page_number;
                        let super::Source::Djvu(djvu) =
                            &mut viewer.document.as_mut().unwrap().source
                        else {
                            unreachable!()
                        };
                        if djvu.zone_request(1, &BTreeSet::from([page])).is_some() {
                            djvu.receive_zones(
                                1,
                                Some(&json!({"text": "hit hit",
                                    "pageWidth": raw.0, "pageHeight": raw.1,
                                    "zones": [zone(head), zone(foot)]})),
                            );
                        }
                        cx.notify();
                    })
                });
                cx.run_until_parked();
                cx.update(|_, cx| {
                    let viewer = view.read(cx);
                    let mark = viewer.current_mark_json();
                    let rect: [f64; 4] = serde_json::from_value(mark["rect"].clone()).unwrap();
                    let (left, top) = (f64::from(viewer.origin.0), f64::from(viewer.origin.1));
                    assert!(
                        rect[0] >= left && rect[2] <= left + viewer.viewport.0,
                        "wide {wide} step {step}: {rect:?} beside {left}+{}",
                        viewer.viewport.0
                    );
                    // A page that fits is never moved sideways.
                    assert!(wide || viewer.scroll.left == 0., "{}", viewer.scroll.left);
                    assert!(
                        rect[1] >= top && rect[3] <= top + viewer.viewport.1,
                        "continuous {continuous} rotation {rotation} step {step}: {rect:?} \
                         outside {top}+{}",
                        viewer.viewport.1
                    );
                });
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[gpui::test]
    fn a_command_tail_keeps_the_reveal_but_the_readers_scroll_cancels_it(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{ScrollDelta, ScrollEvent, TouchPhase, point};
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            viewer.toggle_sidebar(window, cx);
            viewer.run_search("", cx);
            viewer.found_mut().unwrap().results.push(super::Hit {
                page_number: 1,
                page_match_index: 0,
                match_index: 0,
                start_offset: 0,
                end_offset: 3,
                excerpt: Excerpt {
                    prefix: false,
                    suffix: false,
                    before: String::new(),
                    matched: "hit".into(),
                    after: String::new(),
                },
            });
            let mut event = ScrollEvent {
                delta: ScrollDelta::Lines(point(0., -1.)),
                ..Default::default()
            };
            viewer.on_wheel(&event, cx);
            viewer.select_match(0, cx);
            let landing = viewer.scroll;
            viewer.on_wheel(&event, cx);
            assert!(viewer.found().unwrap().reveal);
            assert_eq!(viewer.scroll, landing, "same-page hit fences the tail too");
            event.touch_phase = TouchPhase::Started;
            viewer.on_wheel(&event, cx);
            assert!(!viewer.found().unwrap().reveal);
            assert_eq!(viewer.found().unwrap().current, Some(0));
        });
    }

    #[gpui::test]
    fn search_refuses_bad_patterns_in_the_active_language_before_starting_a_worker(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::shell::catalog::{Strings, language};
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            let strings = Strings::new(language("de"));
            cx.global_mut::<super::Settings>().active.strings = strings.clone();
            viewer.toggle_sidebar(window, cx);
            viewer.toggle_option(2, cx);
            for (text, key) in [
                ("[", "searchResults.invalidRegex"),
                ("(a+)+", "searchResults.regexTooComplex"),
                (&"a".repeat(513), "searchResults.queryTooLong"),
            ] {
                viewer.run_search(text, cx);
                let found = viewer.found().unwrap();
                assert!(!found.searching && found.results.is_empty());
                assert_eq!(
                    found.error,
                    Some(strings.text(key).replace("{count}", "512"))
                );
                assert!(viewer.document.as_ref().unwrap().search.is_none());
            }
            viewer.run_search("", cx);
            assert!(viewer.found().unwrap().error.is_none());
            assert!(viewer.document.as_ref().unwrap().search.is_none());
        });
    }

    #[gpui::test]
    fn switching_panels_hiding_the_sidebar_and_closing_the_tab_cancel_each_job_once(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::tab::Panel;
        use std::sync::atomic::Ordering;
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            let revision = viewer.document.as_ref().unwrap().revision.clone();
            let next = viewer
                .shared()
                .unwrap()
                .update(cx, |shared, _| shared.search.observe_requests(&revision));
            viewer.focus_search(window, cx);
            let warm = next();
            assert_eq!(
                warm.is_some(),
                crate::jobs::host_tier() != crate::jobs::HostTier::Low
            );
            viewer.run_search("pending", cx);
            let first = next().expect("explicit query");
            if let Some(warm) = warm {
                assert!(warm.load(Ordering::Relaxed));
            }
            viewer.show_sidebar_panel(Panel::Search, window, cx);
            assert!(!first.load(Ordering::Relaxed) && next().is_none());
            viewer.show_sidebar_panel(Panel::Pages, window, cx);
            assert!(first.load(Ordering::Relaxed) && next().is_none());
            viewer.show_sidebar_panel(Panel::Search, window, cx);
            let second = next().expect("resume on returning to Search");
            assert!(!second.load(Ordering::Relaxed) && next().is_none());
            viewer.toggle_sidebar(window, cx);
            assert!(second.load(Ordering::Relaxed) && next().is_none());
            viewer.toggle_sidebar(window, cx);
            let third = next().expect("resume when the sidebar reopens");
            assert!(!third.load(Ordering::Relaxed) && next().is_none());
            viewer.release(cx);
            assert!(third.load(Ordering::Relaxed) && next().is_none());
        });
    }

    #[gpui::test]
    fn a_page_change_keeps_each_panes_resolved_query_flags_and_ordinal(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::{Event, Hit, Offset, Query, Viewer, search};
        use crate::history::pages::PageMap;

        // Three matches in the next window. Picking the middle one detects
        // both a return to the first and a fallback to the last.
        let answer = |view: &mut Viewer, cx: &mut gpui::Context<Viewer>| {
            let found = view.found().unwrap();
            let Offset::At(first) = found.offset else {
                unreachable!()
            };
            let results = (first..(first + search::RESULT_LIMIT).min(503))
                .map(|index| Hit {
                    page_number: 1,
                    page_match_index: index,
                    match_index: index,
                    start_offset: 6 * index,
                    end_offset: 5 + 6 * index,
                    excerpt: Excerpt {
                        matched: format!("Seek{}", index % 10),
                        before: String::new(),
                        after: String::new(),
                        prefix: false,
                        suffix: false,
                    },
                })
                .collect();
            view.search_event(
                found.document,
                Event::Results {
                    generation: found.generation,
                    window: search::Window {
                        results,
                        truncated: first == 0,
                        page_count: 4,
                    },
                    elapsed: Default::default(),
                    provisional: false,
                },
                cx,
            );
        };
        let regex = Query {
            text: "Seek[0-9]".into(),
            match_case: true,
            whole_word: true,
            use_regex: true,
        };
        let (linked, cx) = super::super::tab::tests::linked(cx, "search-rerun");
        let (shared, a, b, dir) = cx.update(|_, cx| {
            let pair = linked.read(cx);
            (
                pair.shared.clone(),
                pair.a.clone(),
                pair.b.clone(),
                pair.dir.clone(),
            )
        });
        let revision = crate::engine::file_revision(&dir.join("pages.pdf")).unwrap();
        let requests = cx.update(|window, cx| {
            let _initial = shared.update(cx, |doc, _| doc.search.observe_requests("rev-1"));
            a.update(cx, |view, cx| {
                view.focus_search(window, cx);
                view.run_search(r#"" Row ""#, cx);
                assert_eq!(view.found().unwrap().query.text, " Row ");
            });
            b.update(cx, |view, cx| {
                view.focus_search(window, cx);
                for option in 0..3 {
                    view.toggle_option(option, cx);
                }
                view.run_search(&regex.text, cx);
                answer(view, cx);
                view.select_match(499, cx);
                view.step_match(true, cx);
                answer(view, cx);
                view.step_match(true, cx);
                assert_eq!(view.current_mark_json()["ordinal"], 501);
            });
            shared.update(cx, |doc, cx| {
                let requests = doc.search.observe_requests(&revision);
                doc.commit_moved(PageMap::touch(4, &[0]).unwrap(), cx);
                requests
            })
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(a.read(cx).shown_generation(), shared.read(cx).generation);
            assert_eq!(b.read(cx).shown_generation(), shared.read(cx).generation);
            assert!(requests().is_some() && requests().is_some());
            b.update(cx, |view, cx| {
                let found = view.found().unwrap();
                assert_eq!(found.query, regex);
                assert_eq!(found.offset, Offset::At(500));
                answer(view, cx);
                assert_eq!(view.current_mark_json()["ordinal"], 501);
            });
            assert_eq!(a.read(cx).found().unwrap().query.text, " Row ");
            // The reader moved on to another page, and the tab went to sleep in the background.
            b.update(cx, |view, cx| {
                view.jump(4);
                assert!(view.release_cold(cx) && view.resume_if_cold(cx));
            });
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            b.update(cx, |view, cx| {
                assert!(requests().is_some(), "the woken tab asks again");
                for answered in [false, true] {
                    if answered {
                        answer(view, cx);
                    }
                    let found = view.found().unwrap();
                    assert_eq!(found.query, regex);
                    assert_eq!((found.searching, found.results.len()), (!answered, 3));
                    assert_eq!(view.current_mark_json()["ordinal"], 501);
                    assert_eq!(view.page, 4, "waking a search must not move the page");
                }
            });
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn a_rerun_past_the_last_window_falls_back_to_it(cx: &mut gpui::TestAppContext) {
        use super::{Event, Hit, Offset, Query, search};

        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            // Stand in for the index thread: the fixture is no real PDF.
            let revision = viewer.document.as_ref().unwrap().revision.clone();
            let shared = viewer.shared().expect("shared").clone();
            let _requests = shared.update(cx, |doc, _| doc.search.observe_requests(&revision));
            viewer.toggle_sidebar(window, cx);
            viewer.focus_search(window, cx);
            // Deleting pages left 300 hits; the reader stood on ordinal 501.
            let query = Query {
                text: "Row".into(),
                ..Default::default()
            };
            viewer.search_from(query, Some(501), cx);
            let answer = |results: Vec<Hit>, viewer: &mut super::Viewer, cx: &mut _| {
                let found = viewer.found().unwrap();
                viewer.search_event(
                    found.document,
                    Event::Results {
                        generation: found.generation,
                        window: search::Window {
                            results,
                            truncated: false,
                            page_count: 1,
                        },
                        elapsed: Default::default(),
                        provisional: false,
                    },
                    cx,
                );
            };
            answer(Vec::new(), viewer, cx);
            let found = viewer.found().unwrap();
            assert!(found.searching);
            assert_eq!(found.offset, Offset::Last);
            let hits = (0..300)
                .map(|index| Hit {
                    page_number: 1,
                    page_match_index: index,
                    match_index: index,
                    start_offset: 4 * index,
                    end_offset: 4 * index + 3,
                    excerpt: Excerpt {
                        matched: "Row".into(),
                        before: String::new(),
                        after: String::new(),
                        prefix: false,
                        suffix: false,
                    },
                })
                .collect();
            answer(hits, viewer, cx);
            assert_eq!(viewer.current_mark_json()["ordinal"], 299);

            // With nothing left at all, the last window answers once and stops.
            viewer.search_from(viewer.found().unwrap().query.clone(), Some(501), cx);
            answer(Vec::new(), viewer, cx);
            answer(Vec::new(), viewer, cx);
            assert!(!viewer.found().unwrap().searching);
        });
    }

    /// Answers the pending request with three matches on one page.
    fn three_matches(view: &gpui::Entity<super::Viewer>, cx: &mut gpui::VisualTestContext) {
        use super::{Event, Hit, search};

        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                let found = viewer.found().unwrap();
                let results = (0..3)
                    .map(|index| Hit {
                        page_number: 1,
                        page_match_index: index,
                        match_index: index,
                        start_offset: 4 * index,
                        end_offset: 4 * index + 3,
                        excerpt: Excerpt {
                            matched: "Row".into(),
                            before: String::new(),
                            after: String::new(),
                            prefix: false,
                            suffix: false,
                        },
                    })
                    .collect();
                viewer.search_event(
                    found.document,
                    Event::Results {
                        generation: found.generation,
                        window: search::Window {
                            results,
                            truncated: false,
                            page_count: 1,
                        },
                        elapsed: Default::default(),
                        provisional: false,
                    },
                    cx,
                );
            });
        });
        cx.run_until_parked();
    }

    /// The query, the current match and how many matches are held.
    fn state(
        view: &gpui::Entity<super::Viewer>,
        cx: &mut gpui::VisualTestContext,
    ) -> (String, Option<usize>, usize) {
        cx.run_until_parked();
        cx.update(|_, cx| {
            let found = view.read(cx).found().unwrap();
            (found.query.text.clone(), found.current, found.results.len())
        })
    }

    #[gpui::test]
    fn enter_steps_an_unchanged_query_and_runs_a_changed_one(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = super::super::tab::tests::editable_tab("search-enter", cx);
        // Stand in for the index thread: the fixture is no real PDF.
        let _requests = cx.update(|window, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            let revision = view.read(cx).document.as_ref().unwrap().revision.clone();
            let requests = shared.update(cx, |doc, _| doc.search.observe_requests(&revision));
            view.update(cx, |viewer, cx| viewer.focus_search(window, cx));
            requests
        });
        cx.run_until_parked();
        cx.simulate_input("Row");
        cx.simulate_keystrokes("enter");
        three_matches(&view, cx);
        for current in [1, 2, 0] {
            cx.simulate_keystrokes("enter");
            assert_eq!(state(&view, cx), ("Row".into(), Some(current), 3));
        }
        cx.simulate_keystrokes("shift-enter");
        assert_eq!(state(&view, cx), ("Row".into(), Some(2), 3));

        // Typed but not submitted: every way of stepping runs the new query.
        for (typed, keys) in [("s", "enter"), ("t", "shift-enter")] {
            cx.simulate_input(typed);
            cx.simulate_keystrokes(keys);
            let (text, current, held) = state(&view, cx);
            assert!(text.ends_with(typed), "{keys} ran {text:?}");
            assert_eq!((current, held), (None, 0));
            three_matches(&view, cx);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn emptying_the_query_clears_the_results_at_once(cx: &mut gpui::TestAppContext) {
        let (dir, view, cx) = super::super::tab::tests::editable_tab("search-empty", cx);
        // Stand in for the index thread: the fixture is no real PDF.
        let _requests = cx.update(|window, cx| {
            let shared = view.read(cx).shared().expect("shared").clone();
            let revision = view.read(cx).document.as_ref().unwrap().revision.clone();
            let requests = shared.update(cx, |doc, _| doc.search.observe_requests(&revision));
            view.update(cx, |viewer, cx| viewer.focus_search(window, cx));
            requests
        });
        cx.run_until_parked();
        cx.simulate_input("Row");
        cx.simulate_keystrokes("enter");
        three_matches(&view, cx);
        cx.simulate_keystrokes("backspace backspace backspace");
        assert_eq!(state(&view, cx), (String::new(), None, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn search_lives_in_its_own_sidebar_tab_and_focus_search_selects_it(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::tab::Panel;
        use gpui::Focusable;
        super::super::tab::tests::with_reader(cx, |viewer, window, cx| {
            // Opening the sidebar normally lands on Pages without mixing Search into it.
            viewer.toggle_sidebar(window, cx);
            assert_eq!(viewer.tab.sidebar.as_ref().unwrap().panel, Panel::Pages);

            // Ctrl+F / focus_search switches to the dedicated Search tab and focuses its query.
            viewer.focus_search(window, cx);
            let sidebar = viewer.tab.sidebar.as_ref().unwrap();
            assert!(sidebar.open);
            assert_eq!(sidebar.panel, Panel::Search);
            let query = sidebar.query.as_ref().expect("search query field exists");
            assert!(
                query.read(cx).focus_handle(cx).is_focused(window),
                "focus_search must focus the Search tab query field"
            );

            // Switching to Pages and back to Search preserves the query state.
            viewer.show_sidebar_panel(Panel::Pages, window, cx);
            assert_eq!(viewer.tab.sidebar.as_ref().unwrap().panel, Panel::Pages);
            viewer.show_sidebar_panel(Panel::Search, window, cx);
            assert_eq!(viewer.tab.sidebar.as_ref().unwrap().panel, Panel::Search);
        });
    }

    #[test]
    fn search_panel_uses_phosphor_carets_and_stable_word_symbol() {
        let source = include_str!("find.rs");
        assert!(
            source.contains("\"ph:caret-up\"") && source.contains("\"ph:caret-down\""),
            "Search Previous/Next buttons must use Phosphor caret icons matching DocumentSearchBar.vue"
        );
        assert!(
            !source.contains('\u{25b2}') && !source.contains('\u{25bc}'),
            "Search Previous/Next buttons must not use filled Unicode triangle glyphs"
        );
        assert!(
            source.contains("(\"search-word\", \"search.wholeWord\", \"W\")"),
            "Whole word toggle must use Stable's \"W\" symbol"
        );
    }

    #[gpui::test]
    fn search_panel_disables_prev_next_tab_stops_and_escape_returns_to_query(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::Focusable;
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-panel-a11y", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| {
                viewer.focus_search(window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        // Without matches, Previous/Next expose disabled in the accessibility tree and
        // are omitted from keyboard tab stops (not tracked by focus handles).
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let sidebar = view.read(cx).tab.sidebar.as_ref().unwrap();
            let prev = sidebar.focuses.previous.clone();
            let next = sidebar.focuses.next.clone();
            assert!(!prev.is_focused(window));
            assert!(!next.is_focused(window));
            if let Some(tree) = window.debug_a11y_tree_json() {
                let parsed: serde_json::Value = serde_json::from_str(&tree).unwrap();
                let mut disabled_count = 0usize;
                fn count_disabled_step(node: &serde_json::Value, out: &mut usize) {
                    if let Some(name) = node.get("name").and_then(|v| v.as_str())
                        && (name == "Previous match" || name == "Next match")
                    {
                        assert_eq!(
                            node.get("disabled").and_then(|v| v.as_bool()),
                            Some(true),
                            "empty-match search step button {name:?} must expose disabled: {node}"
                        );
                        *out += 1;
                    }
                    if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
                        for child in children {
                            count_disabled_step(child, out);
                        }
                    }
                }
                count_disabled_step(&parsed, &mut disabled_count);
                assert_eq!(
                    disabled_count, 2,
                    "expected Previous and Next match buttons"
                );
            }
        });

        // Escape while focused in the search result list returns focus to the query field.
        cx.update(|window, cx| {
            let list_focus = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .unwrap()
                .focuses
                .list
                .clone();
            view.update(cx, |viewer, cx| {
                viewer.run_search("", cx);
                if let Some(found) = viewer.found_mut() {
                    found.results.push(super::Hit {
                        page_number: 1,
                        page_match_index: 0,
                        match_index: 0,
                        start_offset: 0,
                        end_offset: 6,
                        excerpt: Excerpt {
                            prefix: false,
                            suffix: false,
                            before: String::new(),
                            matched: "sample".into(),
                            after: String::new(),
                        },
                    });
                    found.current = Some(0);
                }
                cx.notify();
            });
            window.draw(cx).clear(cx);
            window.focus(&list_focus, cx);
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| {
            let query = view
                .read(cx)
                .tab
                .sidebar
                .as_ref()
                .and_then(|s| s.query.as_ref())
                .expect("query field")
                .clone();
            assert!(
                query.focus_handle(cx).is_focused(window),
                "Escape in search results list must return keyboard focus to the query field"
            );
        });
    }

    #[gpui::test]
    fn search_panel_puts_step_carets_inside_field_and_search_button_beside_options(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("search-layout", cx);
        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| viewer.focus_search(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();

        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let bounds = &view.read(cx).sidebar_bounds;
            let prev = *bounds.get("search-previous").expect("search-previous bounds");
            let next = *bounds.get("search-next").expect("search-next bounds");
            let case = *bounds.get("search-case").expect("search-case bounds");
            let regex = *bounds.get("search-regex").expect("search-regex bounds");
            let run = *bounds.get("search-run").expect("search-run bounds");
            assert!(
                prev.bottom() <= case.top(),
                "Prev/Next carets ({prev:?}) must sit inside the search input row above the options row ({case:?})"
            );
            assert!(
                (f32::from(prev.origin.y) - f32::from(next.origin.y)).abs() <= 1.0,
                "Prev ({prev:?}) and Next ({next:?}) must share the same row inside the search field"
            );
            assert!(
                (f32::from(run.origin.y) - f32::from(case.origin.y)).abs() <= 2.0,
                "Search button ({run:?}) must align with the Aa/W/.* options row ({case:?})"
            );
            assert!(
                run.left() > regex.right(),
                "Search button ({run:?}) must sit to the right of Aa/W/.* ({regex:?})"
            );
        });
    }

    #[gpui::test]
    fn rendered_surfaces_expose_accessible_names_on_all_buttons_and_tabs(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_dir, view, cx) = crate::viewport::tab::tests::editable_tab("a11y-names-guard", cx);
        let check_tree = |surface: &str, json: &str| {
            let parsed: serde_json::Value = serde_json::from_str(json).expect("valid a11y json");
            fn walk(node: &serde_json::Value, surface: &str, missing: &mut Vec<String>) {
                let role = node.get("role").and_then(|v| v.as_str()).unwrap_or("");
                if matches!(role, "Button" | "Tab" | "ToggleButton" | "Switch") {
                    let name = node
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    if name.is_empty() {
                        missing.push(format!("{surface}: unnamed {role}: {node}"));
                    }
                }
                if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
                    for child in children {
                        walk(child, surface, missing);
                    }
                }
            }
            let mut missing = Vec::new();
            walk(&parsed, surface, &mut missing);
            assert!(
                missing.is_empty(),
                "every interactive clickable must expose a non-empty accessible name:\n{}",
                missing.join("\n")
            );
        };

        cx.update(|window, cx| {
            window.activate_window();
            view.update(cx, |viewer, cx| viewer.toggle_sidebar(window, cx));
            window.draw(cx).clear(cx);
            if let Some(json) = window.debug_a11y_tree_json() {
                check_tree("reader+pages", &json);
            }
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| viewer.focus_search(window, cx));
            window.draw(cx).clear(cx);
            if let Some(json) = window.debug_a11y_tree_json() {
                check_tree("reader+search", &json);
            }
        });
        cx.update(|window, cx| {
            view.update(cx, |viewer, cx| {
                viewer.show_sidebar_panel(crate::viewport::tab::Panel::Bookmarks, window, cx)
            });
            window.draw(cx).clear(cx);
            if let Some(json) = window.debug_a11y_tree_json() {
                check_tree("reader+bookmarks", &json);
            }
        });
    }
}

/// Which match of an arriving window becomes current.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Want {
    First,
    Last,
    Ordinal(usize),
}

/// One search of one document, as this tab shows it.
pub(super) struct Found {
    document: u64,
    query: Query,
    generation: u64,
    results: Vec<Hit>,
    visuals: search::visual::Visuals,
    truncated: bool,
    /// Known once a non-provisional window reaches the end. Keep the count
    /// when navigating back to earlier windows of the same query.
    total: Option<usize>,
    current: Option<usize>,
    want: Want,
    offset: Offset,
    pub(super) searching: bool,
    progress: Option<(u32, u32)>,
    error: Option<String>,
    started: Instant,
    /// The current match still has to be scrolled into view.
    reveal: bool,
    /// The shown results are provisional matches of this generation.
    provisional: bool,
}

impl Found {
    pub(super) fn rerun(&self) -> (Query, Option<usize>) {
        let ordinal = self
            .current
            .and_then(|i| self.results.get(i))
            .map(|hit| hit.match_index);
        (self.query.clone(), ordinal)
    }

    fn request(&self) -> Request {
        Request {
            generation: self.generation,
            query: self.query.clone(),
            offset: self.offset,
        }
    }

    fn mark(&self, index: usize) -> Option<Mark<'_>> {
        let hit = self.results.get(index)?;
        Some(Mark {
            page: hit.page_number as usize,
            hit,
            query: &self.query,
            results: &self.results,
            visuals: &self.visuals,
            current: self.current == Some(index),
        })
    }
}

/// A DjVu match's quads in its page's upright pixels.
fn djvu_quads(
    view: &crate::viewport_djvu::Djvu,
    pages: &[crate::layout::PageBox],
    hit: &Hit,
) -> Option<crate::viewport_djvu::Quads> {
    let [.., width, height] = pages
        .get((hit.page_number as usize).checked_sub(1)?)?
        .view_box;
    view.mark_quads(
        hit.page_number,
        (hit.start_offset, hit.end_offset),
        &hit.excerpt.matched,
        (width, height),
    )
}

/// Focus targets of the panel, kept across renders.
pub(super) struct Focuses {
    pub list: FocusHandle,
    /// The thumbnail rail (AT03).
    pub rail: FocusHandle,
    /// The Bookmarks tab's outline (M18).
    pub outline: FocusHandle,
    pub previous: FocusHandle,
    pub next: FocusHandle,
    pub options: [FocusHandle; 3],
    pub scroll: UniformListScrollHandle,
}

impl Focuses {
    pub fn new(cx: &mut gpui::App) -> Self {
        Self {
            list: cx.focus_handle().tab_stop(true),
            rail: cx.focus_handle().tab_stop(true),
            outline: cx.focus_handle().tab_stop(true),
            previous: cx.focus_handle().tab_stop(true),
            next: cx.focus_handle().tab_stop(true),
            options: [(); 3].map(|()| cx.focus_handle().tab_stop(true)),
            scroll: UniformListScrollHandle::new(),
        }
    }
}

/// `resolveDocumentSearchQuery`: trimmed, and a quoted query keeps its spaces.
fn resolve(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// `goToResult`: where a step past the window goes.
fn step_beyond(found: &Found, forward: bool) -> Option<(Offset, Want)> {
    let first = found.results.first()?.match_index;
    let last = found.results.last()?.match_index;
    if !found.truncated && first == 0 {
        return None;
    }
    Some(if forward {
        if found.truncated {
            (Offset::At(last + 1), Want::First)
        } else {
            (Offset::At(0), Want::First)
        }
    } else if first > 0 {
        (
            Offset::At(first.saturating_sub(search::RESULT_LIMIT)),
            Want::Ordinal(first - 1),
        )
    } else {
        (Offset::Last, Want::Last)
    })
}

impl Viewer {
    pub(super) fn found(&self) -> Option<&Found> {
        self.tab.sidebar.as_ref()?.found.as_ref()
    }

    fn found_mut(&mut self) -> Option<&mut Found> {
        self.tab.sidebar.as_mut()?.found.as_mut()
    }

    pub(super) fn cancel_reveal(&mut self) {
        if let Some(found) = self.found_mut() {
            found.reveal = false;
        }
    }

    fn search_visible(&self) -> bool {
        self.tab
            .sidebar
            .as_ref()
            .is_some_and(|sidebar| sidebar.open && sidebar.panel == super::tab::Panel::Search)
    }

    /// Only a visible Search tab keeps a subscription. A pending window
    /// resumes at its own offset when the reader returns to this pane.
    pub(super) fn search_visibility_changed(&mut self, cx: &mut Context<Self>) {
        let visible = self.search_visible();
        let Some(document) = &mut self.document else {
            return;
        };
        if !visible {
            document.search = None;
            return;
        }
        if document.search.is_some() {
            return;
        }
        let id = document.id;
        let pdf = matches!(document.source, Source::Pdf(_));
        if let Some(found) = self.found().filter(|f| f.document == id && f.searching) {
            let request = found.request();
            if let Some(worker) = self.search_worker(cx) {
                worker.query(request);
            }
        } else if pdf
            && crate::jobs::host_tier() != crate::jobs::HostTier::Low
            && let Some(worker) = self.search_worker(cx)
        {
            worker.warm();
        }
    }

    /// A tab that woke up keeps the results, options and current match it went to sleep with while
    /// the same window is asked for again, so the page on screen does not move.
    pub(super) fn resume_search(&mut self, cx: &mut Context<Self>) {
        let Some(document) = self.document.as_ref().map(|document| document.id) else {
            return;
        };
        if let Some(found) = self.found_mut() {
            found.document = document;
            if !found.searching && !found.query.text.is_empty() && found.error.is_none() {
                found.searching = true;
                found.provisional = true;
                found.want = Want::First;
            }
        }
        self.search_visibility_changed(cx);
    }

    /// The pane owns its requests and event stream. Linked panes share
    /// the working revision's index, even when one of them hides Search.
    fn search_worker(&mut self, cx: &mut Context<Self>) -> Option<&Search> {
        let shared = self.shared().cloned();
        let document = self.document.as_mut()?;
        if document.search.is_none() {
            let source = match &document.source {
                Source::Pdf(_) => search::Source::Pdf {
                    path: document.path.clone(),
                    pages: document.pages.len() as u32,
                },
                Source::Djvu(_) => search::Source::Djvu {
                    path: document.path.clone(),
                    revision: document.revision.to_string(),
                },
            };
            let (worker, mut events) = if let Some(shared) = shared {
                shared.update(cx, |shared, _| {
                    shared.search.subscribe(source, &document.revision)
                })
            } else {
                Search::start(source, &document.revision)
            }
            .ok()?;
            let id = document.id;
            let task = cx.spawn(async move |this, cx| {
                while let Some(event) = events.next().await {
                    if this
                        .update(cx, |viewer, cx| viewer.search_event(id, event, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            });
            document.search = Some((worker, task));
        }
        document.search.as_ref().map(|(worker, _)| worker)
    }

    /// Enter in the query field: a new search from the first match.
    pub(super) fn run_search(&mut self, query: &str, cx: &mut Context<Self>) {
        let options = self
            .found()
            .map(|found| found.query.clone())
            .unwrap_or_default();
        self.search_from(
            Query {
                text: resolve(query),
                ..options
            },
            None,
            cx,
        );
    }

    /// The query field of the panel. An emptied one clears the results at once; other
    /// edits wait for Enter or a step.
    pub(super) fn new_query_field(
        text: &str,
        label: String,
        cx: &mut Context<Self>,
    ) -> Entity<Field> {
        let field = cx.new(|cx| Field::inline_search(text, label, cx));
        cx.observe(&field, |viewer, field, cx| {
            let text = field.read(cx).text().to_owned();
            let Some(sidebar) = &mut viewer.tab.sidebar else {
                return;
            };
            let previous = std::mem::replace(&mut sidebar.text, text);
            if resolve(&sidebar.text).is_empty() && !resolve(&previous).is_empty() {
                viewer.run_search("", cx);
            }
        })
        .detach();
        field
    }

    /// Enter, Next and Previous: step through the results of the query as it stands,
    /// or run it when it changed or failed.
    pub(super) fn submit_search(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(sidebar) = &mut self.tab.sidebar else {
            return;
        };
        if let Some(query) = &sidebar.query {
            sidebar.text = query.read(cx).text().to_owned();
        }
        let text = sidebar.text.clone();
        let resolved = resolve(&text);
        if self
            .found()
            .is_none_or(|found| found.query.text != resolved || found.error.is_some())
        {
            self.run_search(&text, cx);
        } else {
            self.step_match(forward, cx);
        }
    }

    /// The stored query is already resolved. Resolving it again would strip
    /// literal whitespace that the reader preserved with quotes.
    pub(super) fn search_from(
        &mut self,
        query: Query,
        ordinal: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(document) = self.document.as_ref().map(|d| d.id) else {
            return;
        };
        let offset = Offset::At(ordinal.unwrap_or(0) / search::RESULT_LIMIT * search::RESULT_LIMIT);
        let generation = self.found().map_or(1, |found| found.generation + 1);
        let error = if query.text.is_empty() {
            None
        } else {
            query.admissible().err().map(|key| {
                cx.global::<Settings>()
                    .active
                    .strings
                    .count(key, query.limit())
            })
        };
        let found = Found {
            document,
            query: query.clone(),
            generation,
            results: Vec::new(),
            visuals: Default::default(),
            truncated: false,
            total: None,
            current: None,
            want: ordinal.map_or(Want::First, Want::Ordinal),
            offset,
            searching: !query.text.is_empty() && error.is_none(),
            progress: None,
            error,
            started: Instant::now(),
            reveal: false,
            provisional: false,
        };
        let searching = found.searching;
        if let Some(sidebar) = &mut self.tab.sidebar {
            sidebar.found = Some(found);
        }
        self.input(
            "search",
            json!({"query": query.text, "generation": generation}),
        );
        if searching && self.search_visible() {
            if let Some(worker) = self.search_worker(cx) {
                worker.query(Request {
                    generation,
                    query,
                    offset,
                });
            }
        } else if let Some((worker, _)) = self.document.as_ref().and_then(|d| d.search.as_ref()) {
            worker.cancel();
        }
        cx.notify();
    }

    fn search_event(&mut self, document: u64, event: Event, cx: &mut Context<Self>) {
        let Some(found) = self.found_mut().filter(|found| found.document == document) else {
            return;
        };
        match event {
            Event::Progress { scanned, total } => found.progress = Some((scanned, total)),
            Event::Failed {
                generation,
                message,
            } if generation == found.generation => {
                found.searching = false;
                found.error = Some(message);
            }
            Event::Results {
                generation,
                window,
                elapsed,
                provisional,
            } if generation == found.generation => {
                // The pages may have lost so many hits that this window is gone.
                if !provisional
                    && window.results.is_empty()
                    && matches!(found.offset, Offset::At(at) if at > 0)
                {
                    let want = found.want;
                    found.searching = false;
                    return self.request_match_window(Offset::Last, want, cx);
                }
                found.searching = provisional;
                found.truncated = window.truncated;
                found.results = window.results;
                found.visuals = Default::default();
                if !provisional && !found.truncated {
                    found.total = Some(found.results.last().map_or(0, |hit| hit.match_index + 1));
                }
                // Matches shown while the index was built stay current when
                // the indexed answer replaces them.
                let kept = found.current.filter(|&i| {
                    found.provisional && found.want == Want::First && i < found.results.len()
                });
                found.provisional = provisional;
                let current = match found.want {
                    Want::First => (!found.results.is_empty()).then_some(0),
                    Want::Last => found.results.len().checked_sub(1),
                    Want::Ordinal(ordinal) => found
                        .results
                        .iter()
                        .position(|hit| hit.match_index == ordinal)
                        .or(found.results.len().checked_sub(1)),
                };
                let current = if kept.is_some() || (provisional && found.current.is_some()) {
                    None
                } else {
                    current
                };
                let event = if provisional {
                    "search-provisional"
                } else {
                    "search-results"
                };
                let line = json!({"event": event, "query": found.query.text,
                    "generation": generation, "results": found.results.len(),
                    "truncated": found.truncated, "firstOrdinal":
                    found.results.first().map(|hit| hit.match_index),
                    "ms": elapsed.as_secs_f64() * 1000.0,
                    "sinceQueryMs": found.started.elapsed().as_secs_f64() * 1000.0});
                self.record(line);
                if let Some(index) = current {
                    self.select_match(index, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// Makes one match of the window current and goes to it.
    pub(super) fn select_match(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(found) = self.found_mut() else {
            return;
        };
        let Some(hit) = found.results.get(index) else {
            return;
        };
        let page = hit.page_number as usize;
        let ordinal = hit.match_index;
        found.current = Some(index);
        found.reveal = true;
        self.wheel.fence();
        // The painted match moved: the next rest reports it.
        self.rested = false;
        if let Some(sidebar) = &mut self.tab.sidebar {
            sidebar
                .focuses
                .scroll
                .scroll_to_item(index, ScrollStrategy::Center);
        }
        self.record(
            json!({"event": "search-current", "index": index, "ordinal": ordinal,
            "page": page}),
        );
        if page != self.page || !self.continuous {
            self.jump_from_sidebar(page, crate::workspace::navigation::History::search_jump, cx);
        }
        cx.notify();
    }

    /// Next or Previous match, across result windows.
    pub(super) fn step_match(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(found) = self.found() else {
            return;
        };
        if found.searching || found.results.is_empty() {
            return;
        }
        let index = found.current.unwrap_or(0);
        let next = if forward {
            index.checked_add(1)
        } else {
            index.checked_sub(1)
        };
        if let Some(next) = next.filter(|&n| n < found.results.len()) {
            return self.select_match(next, cx);
        }
        let Some((offset, want)) = step_beyond(found, forward) else {
            let wrap = if forward { 0 } else { found.results.len() - 1 };
            return self.select_match(wrap, cx);
        };
        self.request_match_window(offset, want, cx);
    }

    fn request_match_window(&mut self, offset: Offset, want: Want, cx: &mut Context<Self>) {
        let Some(found) = self.found_mut().filter(|f| !f.searching) else {
            return;
        };
        found.generation += 1;
        found.offset = offset;
        found.want = want;
        found.searching = true;
        found.error = None;
        found.provisional = false;
        let request = found.request();
        if let Some(worker) = self.search_worker(cx) {
            worker.query(request);
        }
        cx.notify();
    }

    pub(super) fn toggle_option(&mut self, option: usize, cx: &mut Context<Self>) {
        let document = self.document.as_ref().map_or(0, |d| d.id);
        let Some(sidebar) = &mut self.tab.sidebar else {
            return;
        };
        let found = sidebar.found.get_or_insert_with(|| Found {
            document,
            query: Query::default(),
            generation: 0,
            results: Vec::new(),
            visuals: Default::default(),
            truncated: false,
            total: None,
            current: None,
            want: Want::First,
            offset: Offset::At(0),
            searching: false,
            progress: None,
            error: None,
            started: Instant::now(),
            reveal: false,
            provisional: false,
        });
        let flag = match option {
            0 => &mut found.query.match_case,
            1 => &mut found.query.whole_word,
            _ => &mut found.query.use_regex,
        };
        *flag = !*flag;
        let text = sidebar.text.clone();
        if !resolve(&text).is_empty() {
            self.run_search(&text, cx);
        }
        cx.notify();
    }

    /// The matches of the current window on the pages in view, to paint.
    pub(super) fn search_marks(&self) -> Vec<Mark<'_>> {
        let Some(found) = self.found() else {
            return Vec::new();
        };
        if self.document.as_ref().map(|d| d.id) != Some(found.document) {
            return Vec::new();
        }
        (0..found.results.len())
            .filter_map(|index| found.mark(index))
            .collect()
    }

    /// Placed DjVu pages with a match in the result window: their zones
    /// are read for painting.
    pub(super) fn djvu_mark_pages(&self) -> std::collections::BTreeSet<u32> {
        let (Some(found), Some(document)) = (self.found(), self.document.as_ref()) else {
            return Default::default();
        };
        let Source::Djvu(view) = &document.source else {
            return Default::default();
        };
        if found.document != document.id {
            return Default::default();
        }
        found
            .results
            .iter()
            .map(|hit| hit.page_number)
            .filter(|page| view.places.contains_key(page))
            .collect()
    }

    /// The DjVu matches to paint: page, page-space quads, current.
    pub(super) fn djvu_marks(
        &self,
        view: &crate::viewport_djvu::Djvu,
    ) -> Vec<(u32, crate::viewport_djvu::Quads, bool)> {
        let (Some(found), Some(document)) = (self.found(), self.document.as_ref()) else {
            return Vec::new();
        };
        if found.document != document.id {
            return Vec::new();
        }
        found
            .results
            .iter()
            .enumerate()
            .filter(|(_, hit)| view.places.contains_key(&hit.page_number))
            .filter_map(|(index, hit)| {
                let quads = djvu_quads(view, &document.pages, hit)?;
                Some((hit.page_number, quads, found.current == Some(index)))
            })
            .collect()
    }

    /// The current match and its window rectangle, for the lanes' log.
    pub(super) fn current_mark_json(&self) -> serde_json::Value {
        let Some(found) = self.found() else {
            return serde_json::Value::Null;
        };
        let Some(mark) = found.current.and_then(|i| found.mark(i)) else {
            return serde_json::Value::Null;
        };
        let hit = mark.hit;
        let rect = self.document.as_ref().and_then(|d| match &d.source {
            Source::Pdf(_) => d.text.mark_rect(&mark),
            Source::Djvu(view) => self
                .djvu_marks(view)
                .into_iter()
                .find(|(page, _, current)| *current && *page == hit.page_number)
                .and_then(|(page, quads, _)| {
                    crate::selection::layer::window_rect(view.places[&page], &quads)
                }),
        });
        json!({"ordinal": hit.match_index, "page": hit.page_number, "matched": hit.excerpt.matched,
            "rect": rect, "index": found.current, "windowFirst": found.results[0].match_index,
            "windowLen": found.results.len()})
    }

    /// Scrolls the current match into view once its page's text is here.
    /// Returns whether the view moved.
    pub(super) fn reveal_match(&mut self) -> bool {
        let Some(found) = self.found().filter(|found| found.reveal) else {
            return false;
        };
        let Some(mark) = found.current.and_then(|i| found.mark(i)) else {
            return false;
        };
        let page = mark.page;
        let Some(document) = &self.document else {
            return false;
        };
        // Either source waits for the page's text before it can be located.
        let located = match &document.source {
            Source::Pdf(_) if document.text.settled(page) => document.text.mark_fraction(&mark),
            Source::Djvu(view) if view.settled(mark.hit.page_number) => {
                let Some(&place) = view.places.get(&mark.hit.page_number) else {
                    return false;
                };
                djvu_quads(view, &document.pages, mark.hit)
                    .and_then(|quads| crate::selection::layer::quads_fraction(place, &quads))
            }
            _ => return false,
        };
        let mut moved = false;
        if let Some((fraction, [x0, top, x1, bottom])) = located {
            let (area_left, area_top) = (f64::from(self.origin.0), f64::from(self.origin.1));
            let number = self.geometry_page(page);
            let geometry = self.layout(self.viewport, self.scale_factor);
            let mut scroll = self.scroll;
            if top < area_top || bottom > area_top + self.viewport.1 {
                let anchor = Anchor {
                    page: number,
                    page_x_fraction: 0.5,
                    page_y_fraction: fraction,
                    viewport_x_fraction: 0.5,
                    viewport_y_fraction: 0.4,
                    affinity: Affinity::Center,
                    row_gap_fraction: None,
                    pointer_y: None,
                };
                scroll.top = geometry.scroll_for_anchor(&anchor, None).top;
            }
            // The match's place in the content, which scrolling leaves alone.
            let across = [x0, x1].map(|x| x - area_left + self.scroll.left);
            scroll.left = geometry.reveal_left(scroll, number, across);
            if scroll != self.scroll {
                moved = true;
                self.scroll = scroll;
                self.geometry = Some(geometry);
                self.rested = false;
            }
        }
        self.record(json!({"event": "search-revealed", "page": page,
            "located": located.is_some()}));
        if let Some(found) = self.found_mut() {
            found.reveal = false;
        }
        // The match is now located on its page: the next rest reports it.
        self.rested = false;
        moved
    }

    fn list_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !event.keystroke.modifiers.modified() && event.keystroke.key.as_str() == "escape" {
            self.focus_search(window, cx);
            cx.stop_propagation();
            return;
        }
        let Some(found) = self.found() else {
            return;
        };
        let count = found.results.len();
        if count == 0 || event.keystroke.modifiers.modified() {
            return;
        }
        let index = found.current.unwrap_or(0);
        // The list has document-wide ends. Unlike Next/Previous, arrows
        // stop there, but the engine's window boundary is not an end.
        let earlier = found.results[0].match_index > 0;
        match event.keystroke.key.as_str() {
            "down" if index + 1 < count => self.select_match(index + 1, cx),
            "up" if index > 0 => self.select_match(index - 1, cx),
            "down" if found.truncated => self.step_match(true, cx),
            "up" if earlier => self.step_match(false, cx),
            "down" | "up" => {}
            "home" if earlier => self.request_match_window(Offset::At(0), Want::First, cx),
            "end" if found.truncated => self.request_match_window(Offset::Last, Want::Last, cx),
            "home" => self.select_match(0, cx),
            "end" => self.select_match(count - 1, cx),
            "enter" => self.select_match(index, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Previous (`^`) and Next (`v`) match buttons rendered inside the trailing
    /// action cluster of the search input field, matching Stable's
    /// `DocumentSearchBar.vue` `#actions` slot.
    pub(super) fn search_step_buttons(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let sidebar = self.tab.sidebar.as_ref()?;
        let found = sidebar.found.as_ref();
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let strings = active.strings.clone();
        let focuses = &sidebar.focuses;
        let has_matches = found.is_some_and(|f| !f.results.is_empty());
        let step = |forward: bool, cx: &mut Context<Self>| {
            let (id, key, icon, handle) = if forward {
                (
                    "search-next",
                    "search.nextMatchLabel",
                    "ph:caret-down",
                    &focuses.next,
                )
            } else {
                (
                    "search-previous",
                    "search.previousMatchLabel",
                    "ph:caret-up",
                    &focuses.previous,
                )
            };
            let handle = handle.clone();
            let label = strings.text(key).to_owned();
            let hover_bg = theme.hover;
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label.clone())
                .when(has_matches, |el| el.track_focus(&handle))
                .app_tooltip(label, "")
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .size(px(crate::ui::tokens::CONTROL_HEIGHT_XS))
                .rounded(px(crate::ui::tokens::SPACE_SM))
                .child(svg().path(icon).size(px(14.)).text_color(theme.dimmed))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    // Stop the parent FieldFrame from stealing mouse-down before
                    // on_click finishes, while keeping disabled clicks inert.
                    cx.stop_propagation();
                    if has_matches {
                        window.focus(&handle, cx);
                    }
                })
                .when(!has_matches, |b| {
                    b.opacity(0.45)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .when(has_matches, |b| {
                    b.keyboard_control(theme)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(move |viewer, _: &ClickEvent, _, cx| {
                            viewer.input("search-step", json!({"forward": forward}));
                            viewer.submit_search(forward, cx)
                        }))
                })
        };
        let entity = cx.entity();
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(crate::ui::tokens::SPACE_3XS))
                .child(step(false, cx))
                .child(step(true, cx))
                .on_children_prepainted(move |bounds, _, cx| {
                    let ids = ["search-previous", "search-next"];
                    entity.update(cx, |viewer, _| {
                        for (id, bounds) in ids.into_iter().zip(bounds) {
                            viewer.sidebar_bounds.insert(id, bounds);
                        }
                    });
                })
                .into_any_element(),
        )
    }

    /// The panel below the query: borderless match options (`Aa`, `W`, `.*`),
    /// solid primary `Search` button on the right, a status line, and the
    /// window of matches.
    pub(super) fn results_element(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let sidebar = self.tab.sidebar.as_ref()?;
        let found = sidebar.found.as_ref();
        let active = &cx.global::<Settings>().active;
        let theme = Theme::new(active.dark);
        let strings = active.strings.clone();
        let scale = active.scale();
        let focuses = &sidebar.focuses;
        let has_query = !sidebar.text.trim().is_empty();
        let options = [
            ("search-case", "search.caseSensitive", "Aa"),
            ("search-word", "search.wholeWord", "W"),
            ("search-regex", "search.regex", ".*"),
        ];
        let flags = found.map_or([false; 3], |f| {
            [f.query.match_case, f.query.whole_word, f.query.use_regex]
        });
        let action_size = px(crate::ui::tokens::CONTROL_HEIGHT_SM * scale);
        let hover_bg = theme.hover;
        let mut controls = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(crate::ui::tokens::SPACE_3XS * scale))
            .pb(px(crate::ui::tokens::SPACE_9XL * scale))
            .border_b_1()
            .border_color(theme.border);
        for (index, (id, key, glyph)) in options.into_iter().enumerate() {
            let on = flags[index];
            let label = strings.text(key).to_owned();
            controls = controls.child(
                div()
                    .id(id)
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .aria_toggled(if on {
                        accesskit::Toggled::True
                    } else {
                        accesskit::Toggled::False
                    })
                    .track_focus(&focuses.options[index])
                    .app_tooltip(label, "")
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .min_w(action_size)
                    .h(action_size)
                    .px(px(crate::ui::tokens::SPACE_SM * scale))
                    .rounded(px(crate::ui::tokens::CONTROL_RADIUS))
                    .text_size(px(crate::ui::tokens::SIDEBAR_ROW_FONT_SIZE * scale))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if on { theme.primary } else { theme.text })
                    .when(on, |b| b.bg(theme.selected))
                    .when(!on, |b| b.hover(move |s| s.bg(hover_bg)))
                    .keyboard_control(theme)
                    .cursor_pointer()
                    .child(glyph)
                    .on_click(cx.listener(move |viewer, _: &ClickEvent, window, cx| {
                        viewer.toggle_option(index, cx);
                        if let Some(query) =
                            viewer.tab.sidebar.as_ref().and_then(|s| s.query.clone())
                        {
                            window.focus(&query.focus_handle(cx), cx);
                        }
                    })),
            );
        }
        let run_label = strings.text("search.runSearch").to_owned();
        let run_hint = strings.text("search.runSearchHint").to_owned();
        let run_button = div()
            .id("search-run")
            .role(Role::Button)
            .aria_label(run_label.clone())
            .app_tooltip(run_hint, "")
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .h(action_size)
            .px(px(crate::ui::tokens::SPACE_8XL * scale))
            .rounded(px(crate::ui::tokens::CONTROL_RADIUS))
            .bg(theme.primary)
            .text_size(px(crate::ui::tokens::SIDEBAR_ROW_FONT_SIZE * scale))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.chrome)
            .child(run_label)
            .when(!has_query, |b| {
                b.opacity(crate::ui::tokens::OPACITY_DISABLED)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .when(has_query, |b| {
                b.cursor_pointer()
                    .hover(|s| s.opacity(0.9))
                    .on_click(cx.listener(|viewer, _: &ClickEvent, window, cx| {
                        viewer.submit_search(true, cx);
                        if let Some(query) =
                            viewer.tab.sidebar.as_ref().and_then(|s| s.query.clone())
                        {
                            window.focus(&query.focus_handle(cx), cx);
                        }
                    }))
            });
        let entity = cx.entity();
        controls = controls
            .child(div().flex_1())
            .child(run_button)
            .on_children_prepainted(move |bounds, _, cx| {
                let ids = [
                    "search-case",
                    "search-word",
                    "search-regex",
                    "",
                    "search-run",
                ];
                entity.update(cx, |viewer, _| {
                    for (id, bounds) in ids.into_iter().zip(bounds) {
                        viewer.sidebar_bounds.insert(id, bounds);
                    }
                });
            });
        // The status line a screen reader hears when it changes.
        let status = match found {
            None => strings.text("searchResults.enterSearchTerm").to_owned(),
            Some(f) if f.query.text.is_empty() => {
                strings.text("searchResults.enterSearchTerm").to_owned()
            }
            Some(f) if f.error.is_some() => {
                format!(
                    "{}: {}",
                    strings.text("searchResults.error"),
                    f.error.as_ref().unwrap()
                )
            }
            Some(f) if f.searching => {
                if !self.search_loading.is_shown() {
                    String::new()
                } else {
                    match f.progress {
                        Some((scanned, total)) => format!(
                            "{} {}",
                            strings.text("searchResults.searching"),
                            strings
                                .text("searchResults.pagesProgress")
                                .replace("{processed}", &scanned.to_string())
                                .replace("{total}", &total.to_string())
                        ),
                        None => strings.text("searchResults.searching").to_owned(),
                    }
                }
            }
            Some(f) if f.results.is_empty() => strings.text("searchResults.noResults").to_owned(),
            Some(f) => {
                let current = f.current.and_then(|i| f.results.get(i));
                let position = current.map_or(0, |hit| hit.match_index + 1);
                let last = f.results.last().map_or(0, |hit| hit.match_index + 1);
                let key = if f.total.is_some() {
                    "search.matchPosition"
                } else {
                    "search.matchPositionTruncated"
                };
                let summary = if f.total == Some(f.results.len()) {
                    strings.count("searchResults.resultCount", f.results.len())
                } else {
                    strings
                        .text("searchResults.showingRange")
                        .replace("{start}", &(f.results[0].match_index + 1).to_string())
                        .replace("{end}", &last.to_string())
                };
                format!(
                    "{} · {summary}",
                    strings
                        .text(key)
                        .replace("{current}", &position.to_string())
                        .replace("{total}", &f.total.unwrap_or(last).to_string())
                )
            }
        };
        let empty_hint: Option<(&'static str, String)> = match found {
            None => Some((
                "ph:magnifying-glass",
                strings.text("searchResults.enterSearchHint").to_owned(),
            )),
            Some(f) if f.query.text.is_empty() => Some((
                "ph:magnifying-glass",
                strings.text("searchResults.enterSearchHint").to_owned(),
            )),
            Some(f) if f.error.is_none() && !f.searching && f.results.is_empty() => Some((
                "ph:magnifying-glass",
                strings.text("searchResults.noResultsHint").to_owned(),
            )),
            _ => None,
        };
        let status_view = if let Some((icon, hint)) = empty_hint {
            div()
                .id("search-status")
                .role(Role::Status)
                .aria_label(status.clone())
                .flex()
                .flex_col()
                .gap_1p5()
                .pt_2()
                .border_t_1()
                .border_color(theme.border)
                .flex_none()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.strong)
                        .child(
                            svg()
                                .path(icon)
                                .size(px(14. * scale))
                                .flex_none()
                                .text_color(theme.muted),
                        )
                        .child(status),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted)
                        .whitespace_normal()
                        .child(hint),
                )
        } else {
            div()
                .id("search-status")
                .role(Role::Status)
                .aria_label(status.clone())
                .text_sm()
                .text_color(theme.muted)
                .flex_none()
                .whitespace_normal()
                .line_clamp(6)
                .text_ellipsis()
                .child(status)
        };
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_1()
            .min_h_0()
            .child(controls)
            .child(status_view);
        let shown = found.is_some_and(|f| !f.results.is_empty());
        let entity = cx.entity();
        panel = panel.on_children_prepainted(move |bounds, _, cx| {
            entity.update(cx, |viewer, _| {
                viewer.sidebar_bounds.remove("search-results");
                if shown && let Some(list) = bounds.get(2) {
                    viewer.sidebar_bounds.insert("search-results", *list);
                }
            });
        });
        if let Some(found) = found.filter(|f| !f.results.is_empty()) {
            let entity = cx.entity();
            let count = found.results.len();
            // One title, three lines of context and padding. Uniform height
            // keeps scrolling and keyboard navigation independent of content.
            let row_height = px(80. * scale);
            let list_focus = focuses.list.clone();
            let page_word = strings.text("annotations.page").to_owned();
            let match_word = strings.text("searchResults.match").to_owned();
            let list = uniform_list("search-results-rows", count, {
                move |range, _window, cx| {
                    let viewer = entity.read(cx);
                    let Some(found) = viewer.found() else {
                        return Vec::new();
                    };
                    let labels = viewer.document.as_ref().map(|d| &d.labels);
                    range
                        .filter_map(|index| {
                            let hit = found.results.get(index)?;
                            let page = hit.page_number as usize;
                            let printed = labels
                                .and_then(|labels| labels.label(page))
                                .unwrap_or_else(|| page.to_string());
                            let current = found.current == Some(index);
                            let ordinal = hit.page_match_index + 1;
                            let title = format!(
                                "{page_word} {printed} · {}",
                                match_word.replace("{index}", &ordinal.to_string())
                            );
                            let excerpt = format!(
                                "{}{}{}{}{}",
                                if hit.excerpt.prefix { "…" } else { "" },
                                hit.excerpt.before,
                                hit.excerpt.matched,
                                hit.excerpt.after,
                                if hit.excerpt.suffix { "…" } else { "" }
                            )
                            .replace('\n', " ");
                            let entity = entity.clone();
                            let list_focus = list_focus.clone();
                            Some(
                                div()
                                    .id(("search-result", hit.match_index))
                                    .role(Role::ListItem)
                                    .aria_label(format!("{title}: {excerpt}"))
                                    .aria_selected(current)
                                    // AccessKit counts positions from 0 and
                                    // reads the size from the list.
                                    .aria_position_in_set(hit.match_index)
                                    .when(current, |row| row.aria_active_descendant())
                                    .h(row_height)
                                    .px_2()
                                    .py(px(5. * scale))
                                    .rounded_md()
                                    .overflow_hidden()
                                    .cursor_pointer()
                                    .when(current, |row| row.bg(theme.selected))
                                    .hover(move |row| row.bg(theme.selected))
                                    .child(
                                        div()
                                            .text_size(px(12. * scale))
                                            .line_height(px(16. * scale))
                                            .text_color(theme.muted)
                                            .truncate()
                                            .child(title),
                                    )
                                    .child(preview_element(&hit.excerpt, theme, scale))
                                    // The list takes the keys after a click.
                                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                        window.focus(&list_focus, cx)
                                    })
                                    .on_click(move |_: &ClickEvent, _, cx| {
                                        entity.update(cx, |viewer, cx| {
                                            viewer.input("search-row", json!({"index": index}));
                                            viewer.select_match(index, cx)
                                        })
                                    }),
                            )
                        })
                        .collect()
                }
            })
            .track_scroll(&focuses.scroll)
            .flex_1()
            .min_h_0();
            panel = panel.child(
                div()
                    .id("search-results")
                    .role(Role::List)
                    .aria_label(
                        strings
                            .text("documentSourceSidebar.searchPlaceholder")
                            .to_owned(),
                    )
                    .when_some(found.total, |list, size| list.aria_size_of_set(size))
                    .track_focus(&focuses.list)
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .border_1()
                    .rounded_md()
                    .border_color(theme.border)
                    .focus(move |s| s.border_color(theme.primary))
                    .on_key_down(cx.listener(Self::list_key))
                    .child(list),
            );
        }
        Some(panel.into_any_element())
    }
}
