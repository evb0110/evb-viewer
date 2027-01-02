use super::*;
use crate::{
    history::metadata::LabelRange,
    page_labels::PageLabels,
    pilot_edit::NoteDraft,
    shell::catalog::{LANGUAGES, Strings},
    viewport::{
        Zoom,
        review::tests::{ready_review_page, sample_page},
        tab::{
            Panel,
            tests::{PAGE, editable_tab},
        },
    },
};
use gpui::{
    Bounds, Entity, Pixels, Render, TestAppContext, TestDispatcher, VisualTestContext, size,
};
use std::collections::BTreeMap;

#[derive(Default)]
struct TextLayouts(BTreeMap<&'static str, (String, gpui::TextLayout)>);

impl gpui::Global for TextLayouts {}

pub(in crate::viewport) fn capture_text(
    id: &'static str,
    original: &str,
    value: SharedString,
    cx: &mut App,
) -> gpui::StyledText {
    let element = gpui::StyledText::new(value);
    if cx.has_global::<TextLayouts>() {
        cx.global_mut::<TextLayouts>()
            .0
            .insert(id, (original.to_owned(), element.layout().clone()));
    }
    element
}

struct Bars(Entity<Viewer>);

impl Render for Bars {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = window.viewport_size().width;
        self.0.update(cx, |viewer, cx| {
            viewer.buttons.clear();
            viewer.sidebar_bounds.clear();
            cx.global_mut::<TextLayouts>().0.clear();
            div()
                .size_full()
                .flex()
                .flex_col()
                .font_family(crate::ui::FONT)
                .child(viewer.header(width, window, cx))
                .child(viewer.status_bar(window, cx).0)
                .when(scan_sample(f32::from(width) as i32), |root| {
                    root.child(viewer.scan_toolbar_element(width, window, cx))
                })
                .child(div().w(px(240.)).child(viewer.sidebar_tabs(
                    Some(Panel::Annotations),
                    true,
                    cx,
                )))
        })
    }
}

fn scan_sample(width: i32) -> bool {
    matches!(width, 480 | 639 | 640 | 641 | 960 | 1920)
}

type Failures = BTreeMap<(&'static str, &'static str, &'static str), String>;

fn check_bar(
    row: &'static str,
    bounds: Bounds<Pixels>,
    controls: &[(&'static str, Bounds<Pixels>)],
    case: &str,
    failures: &mut Failures,
) {
    let tolerance = px(0.5);
    for (index, &(id, control)) in controls.iter().enumerate() {
        if control.left() < bounds.left() - tolerance
            || control.right() > bounds.right() + tolerance
            || control.top() < bounds.top() - tolerance
            || control.bottom() > bounds.bottom() + tolerance
        {
            failures
                .entry((row, id, "outside row"))
                .or_insert_with(|| format!("{case}: {control:?} outside {bounds:?}"));
        }
        for &(other, next) in &controls[index + 1..] {
            if control.right().min(next.right()) - control.left().max(next.left()) > tolerance
                && control.bottom().min(next.bottom()) - control.top().max(next.top()) > tolerance
            {
                failures
                    .entry((row, id, other))
                    .or_insert_with(|| format!("{case}: {control:?} overlaps {next:?}"));
            }
        }
    }
}

fn check_selected(
    cx: &mut VisualTestContext,
    row: &'static str,
    ids: &[&'static str],
    case: &str,
    failures: &mut Failures,
) {
    let bounds = cx.debug_bounds(row).expect(row);
    let controls: Vec<_> = ids
        .iter()
        .filter_map(|&id| cx.debug_bounds(id).map(|bounds| (id, bounds)))
        .collect();
    assert!(!controls.is_empty(), "{row} {case}");
    check_bar(row, bounds, &controls, case, failures);
}

#[test]
fn dragging_both_ways_shapes_the_same_page_as_the_toolbar_in_each_frame() {
    use gpui::{Modifiers, MouseButton};

    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::field::test_text_system(),
    );
    app.executor().allow_parking();
    let (dir, view, cx) = editable_tab("scroll-number", &mut app);
    let handle = cx.update(|window, cx| {
        cx.set_global(TextLayouts::default());
        cx.set_reduce_motion(true);
        window.window_handle()
    });
    cx.simulate_window_resize(handle, size(px(1600.), px(850.)));
    view.update(cx, |viewer, cx| {
        let doc = viewer.document.as_mut().unwrap();
        doc.pages.resize(514, PAGE);
        doc.pages_generation += 1;
        doc.labels = PageLabels::from_report(
            serde_json::json!([
                {"pageIndex": 0, "prefix": "f. 227v"},
                {"pageIndex": 1, "prefix": "folio ", "style": "D"},
                {"pageIndex": 150, "prefix": "ورقة ", "style": "D"},
                {"pageIndex": 350, "prefix": "folio ", "style": "D"},
                {"pageIndex": 513, "prefix": "Back cover"}
            ]),
            514,
        );
        doc.edits
            .as_mut()
            .unwrap()
            .import_metadata(crate::history::metadata::Metadata {
                bookmarks: Some(vec![
                    serde_json::json!({"title": "Chapter one", "pageIndex": 100}),
                    serde_json::json!({"title": "Delta ".repeat(80), "pageIndex": 350}),
                ]),
                ..Default::default()
            });
        viewer.prepare_chapter(cx);
        viewer.continuous = true;
        viewer.zoom = Zoom::Manual(1.);
        viewer.jump(1);
        cx.notify();
    });
    cx.run_until_parked();
    let area = cx.read(|cx| view.read(cx).page_hitbox.as_ref().unwrap().bounds);
    let at = |fraction: f32| {
        gpui::point(
            area.right() - px(5.),
            area.top() + px(2.) + (area.size.height - px(4.)) * fraction,
        )
    };
    cx.simulate_mouse_down(at(0.), MouseButton::Left, Modifiers::none());
    let mut printed = Vec::new();
    let mut cards: Vec<(Bounds<Pixels>, gpui::Point<Pixels>)> = Vec::new();
    // Under a short title, a long one, the short one again, and before the first.
    for fraction in [0.12, 0.27, 0.53, 0.82, 1., 0.79, 0.48, 0.24, 0.] {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        // Don't mistake the previous frame's strip for this frame's. The toolbar can
        // be cached: in that case its most recently drawn label is still on screen.
        cx.update(|_, cx| {
            cx.global_mut::<TextLayouts>().0.remove("scroll-number");
        });
        cx.simulate_mouse_move(at(fraction), MouseButton::Left, Modifiers::none());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let (expected, number, bounds) = cx.read(|cx| {
            let layouts = &cx.global::<TextLayouts>().0;
            let Some((number, shaped)) = layouts.get("scroll-number") else {
                assert!(
                    printed.is_empty() && fraction < 0.53,
                    "no strip at {fraction}"
                );
                return (String::new(), String::new(), None);
            };
            let page = &layouts["page-label-text"].0;
            assert_eq!(number, &format!("{page} / 514"));
            assert_eq!(shaped.text(), number.as_str());
            assert!(shaped.line_layouts()[0].unwrapped_layout.width > px(0.));
            (page.clone(), number.clone(), Some(shaped.bounds()))
        });
        if let Some(bounds) = bounds {
            let pill = cx.debug_bounds("quick-scroll-pill").unwrap();
            let left = bounds.left() - pill.left();
            let right = pill.right() - bounds.right();
            assert!(
                left > px(5.) && f32::from(left - right).abs() <= 1.,
                "{number}: {left:?} / {right:?}"
            );
            if fraction == 1. {
                assert_eq!(expected, "Back cover");
            }
            if fraction == 0. {
                assert_eq!(expected, "f. 227v");
            }
            if let Some((last, row)) = cards.last() {
                let moved = bounds.center() - *row;
                assert!(moved.x.abs() <= px(1.) && moved.y == px(0.), "{number}");
                assert!(pill.size.width >= last.size.width, "{number}");
                assert!(pill.size.height >= last.size.height, "{number}");
            }
            cards.push((pill, bounds.center()));
            printed.push(number);
        }
    }
    let (first, largest) = (cards[0].0.size, cards.last().unwrap().0.size);
    assert!(
        first.height < px(3. * tokens::CONTROL_LINE_HEIGHT_SM),
        "short multi-word title stays one line: {first:?}"
    );
    assert!(
        largest.height >= px(3. * tokens::CONTROL_LINE_HEIGHT_SM)
            && largest.height < px(4. * tokens::CONTROL_LINE_HEIGHT_SM),
        "number and two lines of title: {largest:?}"
    );
    let (short, widest) = (first.width, largest.width);
    assert!(
        short < px(200.) && widest > short * 2. && widest <= px(612. * 0.8 + 0.5),
        "{short:?} {widest:?}"
    );
    cx.simulate_mouse_up(at(0.), MouseButton::Left, Modifiers::none());
    // The card stays for its second after the drag, then gives its room back.
    for _ in 0..90 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.update(|window, cx| {
            view.update(cx, |_, cx| cx.notify());
            window.draw(cx).clear(cx);
        });
    }
    assert_eq!(cx.read(|cx| view.read(cx).quiet.room), Default::default());
    assert!(printed.iter().any(|s| s == "Back cover / 514"));
    assert!(printed.iter().any(|s| s == "f. 227v / 514"));
    assert!(printed.iter().any(|s| s.starts_with("ورقة ")));
    assert!(printed.len() >= 7);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn page_card_holds_162_char_title_uncut_and_clamps_longer_titles_at_720() {
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::field::test_text_system(),
    );
    app.executor().allow_parking();
    let (dir, view, cx) = editable_tab("card-title-width", &mut app);
    let handle = cx.update(|window, cx| {
        cx.set_global(TextLayouts::default());
        cx.set_reduce_motion(true);
        window.toggle_fullscreen();
        window.window_handle()
    });
    cx.simulate_window_resize(handle, size(px(1600.), px(900.)));

    let short = "Chapter one";
    let exact_162 = "Chapter 2: A comprehensive methodological survey of typographic layout, margins, pagination, kerning, leading, and viewport navigation across technical monographs";
    assert_eq!(exact_162.chars().count(), 162);
    let very_long = "Delta ".repeat(80);
    let very_long = very_long.trim();

    view.update(cx, |viewer, cx| {
        let doc = viewer.document.as_mut().unwrap();
        doc.pages.resize(6, PAGE);
        doc.pages_generation += 1;
        doc.edits
            .as_mut()
            .unwrap()
            .import_metadata(crate::history::metadata::Metadata {
                bookmarks: Some(vec![
                    serde_json::json!({"title": short, "pageIndex": 1}),
                    serde_json::json!({"title": exact_162, "pageIndex": 2}),
                    serde_json::json!({"title": very_long, "pageIndex": 3}),
                ]),
                ..Default::default()
            });
        viewer.prepare_chapter(cx);
        viewer.continuous = true;
        viewer.zoom = Zoom::FitWidth;
        viewer.jump(1);
        cx.notify();
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let draw_turn = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            cx.global_mut::<TextLayouts>().0.remove("scroll-title");
        });
        view.update(cx, |viewer, cx| {
            viewer.turn(true);
            cx.notify();
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let pill = cx.debug_bounds("quick-scroll-pill").unwrap().size;
        let (displayed, wraps) = cx.read(|cx| {
            let layout = &cx.global::<TextLayouts>().0["scroll-title"].1;
            let lines = layout.line_layouts();
            let wraps = lines
                .iter()
                .map(|line| line.wrap_boundaries.len())
                .sum::<usize>();
            (layout.text().to_owned(), wraps)
        });
        (pill, displayed, wraps)
    };
    let line = tokens::CONTROL_LINE_HEIGHT_SM;

    // Page 2: short multi-word title stays on 1 line and narrow.
    let (short_pill, short_text, short_wraps) = draw_turn(cx);
    assert_eq!(short_text, short);
    assert_eq!(short_wraps, 0, "short title stays on one line");
    assert!(
        short_pill.width < px(200.) && short_pill.height < px(3. * line),
        "short card: {short_pill:?}"
    );

    // Page 3: 162-letter title stands uncut on two lines within the 720 px cap.
    let (mid_pill, mid_text, mid_wraps) = draw_turn(cx);
    assert_eq!(mid_text, exact_162, "162-letter title must not be cut");
    assert_eq!(mid_wraps, 1, "162-letter title spans two lines");
    assert!(
        mid_pill.width <= px(720.5)
            && mid_pill.height >= px(3. * line)
            && mid_pill.height < px(4. * line),
        "162-letter card: {mid_pill:?}"
    );

    // Page 4: much longer title ends with an ellipsis on the second line, capped at 720 px.
    let (long_pill, long_text, long_wraps) = draw_turn(cx);
    assert!(
        long_text.ends_with('…'),
        "very long title must end with ellipsis: {long_text:?}"
    );
    assert_eq!(long_wraps, 1, "clamped long title stays on two lines");
    assert!(
        long_pill.width <= px(720.5)
            && long_pill.height >= px(3. * line)
            && long_pill.height < px(4. * line),
        "very long card: {long_pill:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn settled_chrome_controls_fit() {
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::field::test_text_system(),
    );
    app.executor().allow_parking();
    let (dir, view, cx) = editable_tab("chrome-fit", &mut app);
    let handle = cx.update(|window, cx| {
        crate::application::update::test_support::install_mock(
            crate::application::update::StateSummary::Idle,
            cx,
        );
        cx.set_global(TextLayouts::default());
        window.replace_root(cx, |_, _| Bars(view.clone()));
        window.window_handle()
    });
    // The default GPUI test platform uses NoopTextSystem. Check that this
    // window actually has the embedded font and proportional glyph advances.
    cx.update(|window, cx| {
        let style = gpui::TextStyle {
            font_family: crate::ui::FONT.into(),
            ..Default::default()
        };
        assert!(
            cx.text_system()
                .all_font_names()
                .iter()
                .any(|font| font == crate::ui::FONT)
        );
        let measure = |value: &'static str| {
            window
                .text_system()
                .shape_line(value.into(), px(13.), &[style.to_run(value.len())], None)
                .width
        };
        assert!(measure("WWWW") > measure("iiii"));
    });
    // The last label ZZ is narrower than WW. Measure the rendered glyphs
    // with the embedded font, including the separately painted ordinal.
    cx.simulate_window_resize(handle, size(px(1600.), px(800.)));
    cx.update(|window, cx| {
        view.update(cx, |viewer, _| {
            let doc = viewer.document.as_mut().unwrap();
            doc.pages.resize(52, PAGE);
            doc.labels = PageLabels::from_ranges(
                &[LabelRange {
                    start_page: 1,
                    style: Some("A".into()),
                    prefix: String::new(),
                    start_number: 1,
                }],
                52,
            );
            viewer.page = 49;
        });
        window.draw(cx).clear(cx);
        let layout = &cx.global::<TextLayouts>().0["page-label-text"].1;
        assert_eq!(layout.text(), "WW");
        assert!(
            layout.line_layouts()[0].unwrapped_layout.width <= layout.bounds().size.width + px(0.5)
        );
    });
    let ww_slot = cx.debug_bounds("page-current-slot").unwrap();
    cx.update(|window, cx| {
        view.update(cx, |viewer, _| viewer.page = 52);
        window.draw(cx).clear(cx);
        assert_eq!(
            cx.global::<TextLayouts>().0["page-label-text"].1.text(),
            "ZZ"
        );
    });
    assert_eq!(ww_slot, cx.debug_bounds("page-current-slot").unwrap());
    let original = cx.read(|cx| view.read(cx).edit_snapshot().unwrap().1);
    let mut dirty = original.clone();
    let mut note = NoteDraft::sticky(0, PAGE, [50., 50.], "#ffd400").unwrap();
    note.text = "Synthetic edit".into();
    dirty.accept_sticky(note).unwrap();
    let labels = PageLabels::from_ranges(
        &[LabelRange {
            start_page: 1,
            style: Some("D".into()),
            prefix: "Very long printed folio ".repeat(8),
            start_number: 1,
        }],
        12345,
    );
    let mut failures = Failures::new();
    for (language, &(locale, _)) in LANGUAGES.iter().enumerate() {
        let strings = Strings::new(language);
        for scale in [0.9, 1.0, 1.1, 1.25] {
            // Sweep every width at each scale in English. In other locales,
            // exercise every transition at 100% and the constrained side of
            // every transition at the other scales.
            let english = locale == "en";
            let mut widths: Vec<_> = if english {
                (480..=1920)
                    .step_by(40)
                    .chain([639, 641, 799, 801])
                    .collect()
            } else {
                vec![480, 1920]
            };
            let inset = -reader_toolbar_inner_width(0., scale);
            for breakpoint in [
                13.5, 16., 17.5, 19.5, 22., 23., 24., 25., 27., 28.5, 31., 34., 36., 38.,
            ]
            .map(|em| em * tokens::TOOLBAR_CONTROL_SIZE * scale)
            .into_iter()
            .chain([520.])
            {
                let width = (breakpoint + inset).ceil() as i32;
                let around = if english || scale == 1.0 {
                    width - 1..=width + 1
                } else {
                    width..=width
                };
                widths.extend(around.filter(|w| (480..=1920).contains(w)));
            }
            widths.sort_unstable();
            widths.dedup();
            cx.update(|_, cx| {
                let active = &mut cx.global_mut::<Settings>().active;
                active.strings = strings.clone();
                active.set_scale_override_for_test(Some(scale));
            });
            let cases = widths.into_iter().map(|width| (width, true)).chain(
                [480, 600, 660, 960, 1120, 1200, 1360, 1440, 1513, 1600, 1920]
                    .into_iter()
                    .map(|width| (width, false)),
            );
            for (width, stress) in cases {
                let page = if stress { 12344 } else { 1 };
                cx.simulate_window_resize(handle, size(px(width as f32), px(800.)));
                let (mut buttons, sidebar) = cx.update(|window, cx| {
                    cx.global_mut::<Settings>().active.assistant = stress;
                    view.update(cx, |viewer, cx| {
                        let edits = if stress { &dirty } else { &original };
                        viewer.shared().unwrap().update(cx, |shared, _| {
                            shared.edits = Some(edits.clone());
                        });
                        let doc = viewer.document.as_mut().unwrap();
                        doc.pages.resize(if stress { 12345 } else { 4 }, PAGE);
                        doc.labels = if stress {
                            labels.clone()
                        } else {
                            PageLabels::default()
                        };
                        doc.edits = Some(edits.clone());
                        viewer.page = page;
                        viewer.zoom = Zoom::Manual(64.);
                    });
                    window.draw(cx).clear(cx);
                    let viewer = view.read(cx);
                    (viewer.buttons.clone(), viewer.sidebar_bounds.clone())
                });
                buttons.extend(
                    cx.debug_bounds("icon-button:save-options")
                        .map(|bounds| ("save-options", bounds)),
                );
                let case = format!("{locale} at {width}px / {scale}× / page {page}");
                assert!(buttons.iter().any(|(id, _)| *id == "page-navigation"));
                if english && scale == 1.0 && !stress && width >= 1440 {
                    let ordered = [
                        "drag-mode",
                        "text-select",
                        "quick-note",
                        "toolbar-pages",
                        "toolbar-annotate",
                        "toolbar-scan-ocr",
                    ]
                    .map(|wanted| {
                        buttons
                            .iter()
                            .find(|(id, _)| *id == wanted)
                            .unwrap_or_else(|| panic!("{case}: missing {wanted}"))
                            .1
                    });
                    assert!(
                        ordered
                            .windows(2)
                            .all(|pair| pair[0].right() <= pair[1].left())
                            && ordered[2].left() - ordered[1].right()
                                > ordered[1].left() - ordered[0].right(),
                        "{case}: QuickNote sits apart before Pages, Annotate, Scan & OCR"
                    );
                }
                check_bar(
                    "reader-toolbar",
                    cx.debug_bounds("reader-toolbar").unwrap(),
                    &buttons,
                    &case,
                    &mut failures,
                );
                let zoom = buttons
                    .iter()
                    .find(|(id, _)| *id == "actual-size")
                    .unwrap()
                    .1;
                if let Some(sep) = cx.debug_bounds("page-zoom-separator") {
                    let page_end = buttons
                        .iter()
                        .filter(|(id, _)| {
                            matches!(*id, "page-navigation" | "next-page" | "last-page")
                        })
                        .map(|(_, rect)| rect.right())
                        .max()
                        .unwrap();
                    let zoom_start = buttons
                        .iter()
                        .filter(|(id, _)| matches!(*id, "zoom-out" | "actual-size"))
                        .map(|(_, rect)| rect.left())
                        .min()
                        .unwrap();
                    assert!(
                        page_end <= sep.left() + px(0.5) && sep.right() <= zoom_start + px(0.5),
                        "{case}: page-zoom-separator must sit between page and zoom groups"
                    );
                }
                let ordinal = cx.debug_bounds("page-ordinal-text");
                let label = cx.debug_bounds("page-label-text");
                let current = cx.debug_bounds("page-current-slot");
                let max_zoom = strings
                    .text("scanCleanup.preview.zoomValue")
                    .replace("{zoom}", "6400");
                let (zoom_width, ordinal_width) = cx.update(|window, _| {
                    let style = gpui::TextStyle {
                        font_family: crate::ui::FONT.into(),
                        font_features: crate::ui::tabular_digits(),
                        ..Default::default()
                    };
                    let measure = |value: &str| {
                        window
                            .text_system()
                            .shape_line(
                                value.to_owned().into(),
                                px(tokens::TEXT_SIZE_BODY * scale),
                                &[style.to_run(value.len())],
                                None,
                            )
                            .width
                    };
                    (measure(&max_zoom), measure(&format!(" ({page})")))
                });
                assert!(
                    zoom_width <= zoom.size.width - px(12. * scale),
                    "{case}: zoom"
                );
                if let (Some(ordinal), Some(label), Some(current)) = (ordinal, label, current) {
                    assert!(
                        ordinal.size.width >= ordinal_width - px(0.5),
                        "{case}: page ordinal"
                    );
                    check_bar(
                        "page-current-slot",
                        current,
                        &[("page-label-text", label), ("page-ordinal-text", ordinal)],
                        &case,
                        &mut failures,
                    );
                }
                cx.read(|cx| {
                    for id in ["toolbar-pages", "toolbar-annotate", "toolbar-scan-ocr"] {
                        if let Some((full, layout)) = cx.global::<TextLayouts>().0.get(id) {
                            assert_eq!(
                                layout.text(),
                                *full,
                                "{case}: {id} must show its full label or an icon"
                            );
                        }
                    }
                });
                cx.read(|cx| {
                    for (&id, (full, layout)) in &cx.global::<TextLayouts>().0 {
                        if id == "page-label-text" && current.is_none() {
                            continue;
                        }
                        let displayed = layout.text();
                        assert!(
                            displayed == *full || displayed.ends_with('…'),
                            "{case}: {id} displays {displayed:?}"
                        );
                        let lines = layout.line_layouts();
                        assert_eq!(lines.len(), 1, "{case}: {id}");
                        assert!(
                            lines[0].unwrapped_layout.width <= layout.bounds().size.width + px(0.5),
                            "{case}: {id} clips {displayed:?}"
                        );
                    }
                });
                check_selected(
                    cx,
                    "status-bar",
                    &[
                        "status-show-in-folder",
                        "status-file-path",
                        "status-file-size",
                        "status-zoom",
                        "status-save-state",
                        "status-update",
                    ],
                    &case,
                    &mut failures,
                );
                if scan_sample(width) {
                    check_selected(
                        cx,
                        "scan-toolbar",
                        &[
                            "scan-back",
                            "scan-title",
                            "scan-status",
                            "scan-advanced",
                            "scan-run-button",
                        ],
                        &case,
                        &mut failures,
                    );
                }
                let sidebar: Vec<_> = sidebar.into_iter().collect();
                assert_eq!(sidebar.len(), 4);
                check_bar(
                    "sidebar-tabs",
                    cx.debug_bounds("sidebar-tabs").unwrap(),
                    &sidebar,
                    &case,
                    &mut failures,
                );
            }
        }
    }
    cx.update(|_, cx| {
        cx.remove_global::<TextLayouts>();
    });
    check_detail_bars(&view, cx, &mut failures);
    assert!(failures.is_empty(), "{failures:#?}");
    check_tab_strip(&mut app, &dir);
    std::fs::remove_dir_all(dir).unwrap();
}

struct DetailBars(Entity<Viewer>, Panel);

impl Render for DetailBars {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.0.update(cx, |viewer, cx| {
            viewer.sidebar_bounds.clear();
            viewer.set_pane(window.viewport_size());
            let sidebar = viewer.tab.sidebar.as_mut().unwrap();
            sidebar.panel = self.1;
            let size = window.viewport_size();
            let place = viewer.sidebar_place(size, 1, window, cx);
            let sidebar = div()
                .relative()
                .flex_none()
                .h(px(400.))
                .w(place.width)
                .child(viewer.sidebar_element(place, window, cx));
            div()
                .size_full()
                .flex()
                .flex_col()
                .font_family(crate::ui::FONT)
                .child(sidebar)
                .when(self.1 == Panel::Annotations, |root| {
                    root.children(viewer.review_element(window, cx))
                })
        })
    }
}

fn check_detail_bars(view: &Entity<Viewer>, cx: &mut VisualTestContext, failures: &mut Failures) {
    cx.executor().allow_parking();
    for panel in [Panel::Search, Panel::Annotations] {
        let handle = cx.update(|window, cx| {
            window.replace_root(cx, |_, _| DetailBars(view.clone(), panel));
            view.update(cx, |viewer, cx| {
                viewer.show_sidebar_panel(panel, window, cx);
                if panel == Panel::Search {
                    viewer.focus_search(window, cx);
                    let query = viewer.tab.sidebar.as_ref().unwrap().query.clone().unwrap();
                    query.update(cx, |field, cx| {
                        field.set_text("a long search query ".repeat(8).trim_end(), window, cx);
                    });
                } else {
                    ready_review_page(viewer, sample_page("Sample OCR text", None), window, cx);
                }
            });
            window.window_handle()
        });
        for (language, &(locale, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(language);
            for (width, scale, sidebar_width) in
                [(480., 1.25, 200.), (640., 0.9, 240.), (1920., 1.1, 490.)]
            {
                cx.simulate_window_resize(handle, size(px(width), px(800.)));
                cx.update(|_, cx| {
                    let active = &mut cx.global_mut::<Settings>().active;
                    active.strings = strings.clone();
                    active.set_scale_override_for_test(Some(scale));
                    active.sidebar_width = sidebar_width;
                });
                let sidebar = cx.update(|window, cx| {
                    window.draw(cx).clear(cx);
                    view.read(cx).sidebar_bounds.clone()
                });
                let case = format!("{locale} at {width}px / {scale}×");
                if panel == Panel::Search {
                    let controls = [
                        "search-previous",
                        "search-next",
                        "search-case",
                        "search-word",
                        "search-regex",
                        "search-run",
                    ]
                    .map(|id| (id, sidebar[id]));
                    let tabs = cx.debug_bounds("sidebar-tabs").unwrap();
                    let bottom = sidebar["search-run"].bottom();
                    let row = Bounds::from_corners(
                        gpui::point(tabs.left(), tabs.bottom()),
                        gpui::point(tabs.right(), bottom),
                    );
                    check_bar("sidebar-search", row, &controls, &case, failures);
                } else {
                    check_selected(
                        cx,
                        "annotations-tools",
                        &[
                            "icon-button:annotation-tool-select",
                            "icon-button:annotation-tool-draw",
                            "icon-button:annotation-tool-text",
                            "icon-button:annotation-tool-note",
                            "icon-button:annotation-tool-highlight",
                            "icon-button:annotation-tool-underline",
                            "icon-button:annotation-tool-strikethrough",
                            "icon-button:annotation-tool-squiggly",
                            "icon-button:annotation-tool-rectangle",
                            "icon-button:annotation-tool-circle",
                            "icon-button:annotation-tool-line",
                            "icon-button:annotation-tool-arrow",
                            "icon-button:annotation-select-drawings",
                            "icon-button:annotation-delete-selected",
                        ],
                        &case,
                        failures,
                    );
                    check_selected(
                        cx,
                        "review-header",
                        &[
                            "review-title",
                            "review-draft-info-trigger",
                            "icon-button:review-close",
                            "review-direction",
                            "icon-button:review-undo",
                            "icon-button:review-redo",
                            "review-reset",
                            "review-copy",
                            "review-exportdocx",
                            "review-apply",
                        ],
                        &case,
                        failures,
                    );
                }
                let tabs: Vec<_> = sidebar
                    .into_iter()
                    .filter(|(id, _)| id.starts_with("sidebar-"))
                    .collect();
                assert_eq!(tabs.len(), 4);
                check_bar(
                    "sidebar-tabs",
                    cx.debug_bounds("sidebar-tabs").unwrap(),
                    &tabs,
                    &case,
                    failures,
                );
            }
        }
    }
}

fn check_tab_strip(app: &mut TestAppContext, dir: &std::path::Path) {
    use crate::workspace::window::{self, Seed};

    for count in [1, 5, 30] {
        app.update(|cx| {
            cx.global_mut::<Settings>().active.system_title_bar = false;
            let seeds = (0..count)
                .map(|index| {
                    let path = dir.join(format!("{index}-{}.pdf", "Long chapter title ".repeat(9)));
                    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
                    Seed::opened(Ok(cx
                        .global::<session::Session>()
                        .readers
                        .inert_pdf(path, PAGE)))
                })
                .collect();
            window::open(crate::viewport::tab::tests::test_options(), seeds, None, cx);
        });
        app.run_until_parked();
        let workspace = app.read(|cx| session::workspaces(cx).last().copied().unwrap());
        let mut cx = VisualTestContext::from_window(workspace.window(), app);
        #[cfg(target_os = "linux")]
        cx.simulate_window_decorations_change(
            workspace.window(),
            gpui::Decorations::Client {
                tiling: gpui::Tiling::default(),
            },
        );
        let (pane, tabs, active) = cx.read(|cx| {
            let (active, tabs) = workspace.read(cx).unwrap().agent_tabs();
            (
                tabs[0].1.clone(),
                tabs.iter().map(|tab| tab.0.clone()).collect::<Vec<_>>(),
                active.unwrap().clone(),
            )
        });
        assert_eq!(tabs.len(), count);
        let selector = |name: String| -> &'static str { Box::leak(name.into_boxed_str()) };
        let row = selector(format!("tabs-{pane}"));
        let list = selector(format!("tab-list-{pane}"));
        let add = selector(format!("new-tab-{pane}"));
        let active_selector = selector(format!("tab-{active}"));
        let split = selector(format!("pane-split-{pane}"));
        let tab_selectors: Vec<_> = tabs
            .iter()
            .map(|id| selector(format!("tab-{id}")))
            .collect();
        for (width, scale) in [(480., 1.25), (640., 1.0), (1024., 0.9), (1920., 1.1)] {
            cx.simulate_window_resize(workspace.window(), size(px(width), px(800.)));
            cx.update(|window, cx| {
                cx.global_mut::<Settings>()
                    .active
                    .set_scale_override_for_test(Some(scale));
                window.draw(cx).clear(cx);
                window.draw(cx).clear(cx);
            });
            let strip = cx.debug_bounds(row).unwrap();
            let list = cx.debug_bounds(list).unwrap();
            let add = cx.debug_bounds(add).unwrap();
            assert!(
                cx.debug_bounds(split).is_none(),
                "split button moved out of the pane tab strip"
            );
            assert!(strip.left() <= list.left() && list.right() <= add.left());
            assert!(add.right() <= strip.right());
            if let Some(captions) = cx.debug_bounds("caption-controls") {
                assert!(add.right() <= captions.left());
            }
            if let Some(toolbar) = cx.debug_bounds("reader-toolbar")
                && let Some(split_btn) = cx.debug_bounds("split-view")
            {
                assert!(
                    toolbar.left() <= split_btn.left() && split_btn.right() <= toolbar.right(),
                    "split-view button must live inside the shared toolbar"
                );
            }
            if let Some(menu) = cx.debug_bounds("window-menu") {
                assert!(menu.right() <= list.left());
            }
            let tab_bounds: Vec<_> = tab_selectors
                .iter()
                .filter_map(|id| cx.debug_bounds(id))
                .collect();
            assert_eq!(tab_bounds.len(), count);
            for pair in tab_bounds.windows(2) {
                assert!(pair[0].right() <= pair[1].left() + px(0.5));
            }
            // Offscreen siblings live in a horizontally scrollable list.
            // The active tab must be fully visible after the strip settles.
            let active = cx.debug_bounds(active_selector).unwrap();
            assert!(active.left() >= list.left() - px(0.5));
            assert!(active.right() <= list.right() + px(0.5));
            assert!(active.top() >= strip.top() && active.bottom() <= strip.bottom() + px(0.5));
        }
        cx.update(|window, _| window.remove_window());
        app.run_until_parked();
    }
}

/// The count behind the page number, in letters wider than the width it reserves.
struct WideTotal(usize);

impl Render for WideTotal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::new(cx.global::<Settings>().active.dark);
        div()
            .flex()
            .items_center()
            .font_family(crate::ui::FONT)
            .text_size(px(tokens::TEXT_SIZE_BODY * 1.5))
            .child(page_total(self.0, theme, 1.))
    }
}

#[test]
fn a_page_count_wider_than_its_slot_stays_on_one_line() {
    let mut app = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        crate::field::test_text_system(),
    );
    app.executor().allow_parking();
    let (dir, _, cx) = editable_tab("page-total", &mut app);
    let mut height = |count| {
        cx.update(|window, cx| {
            window.replace_root(cx, |_, _| WideTotal(count));
            window.draw(cx).clear(cx);
        });
        cx.debug_bounds("page-total").unwrap().size.height
    };
    let line = height(4);
    for count in [100, 2280, 12345] {
        assert_eq!(height(count), line, "{count} pages");
    }
    std::fs::remove_dir_all(dir).unwrap();
}
