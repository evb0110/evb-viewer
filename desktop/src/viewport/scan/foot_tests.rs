//! The foot of the settings under real clicks: one button, one bar, and nothing that moves.
use super::*;
use crate::{
    scan::{
        job::{Basis, Layout, PageRecord, Records},
        review::{Ended, Review, RunEnd},
        settings::{Margins, Split},
    },
    ui::tokens,
    viewport::tab::tests::uneditable_tab,
};
use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, size};
use std::path::PathBuf;

const LOCALES: [&str; 9] = ["en", "de", "es", "fr", "it", "nl", "pt", "pt-BR", "ru"];

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// An open workspace on `pages` pages. The document has no edit state, so no engine starts.
fn open<'a>(
    name: &str,
    pages: usize,
    cx: &'a mut TestAppContext,
) -> (PathBuf, Entity<Viewer>, &'a mut VisualTestContext) {
    let (dir, view, cx) = uneditable_tab(name, cx);
    cx.simulate_resize(size(px(1280.), px(800.)));
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let document = viewer.document.as_mut().unwrap();
            let page = document.pages[0];
            document.pages = vec![page; pages];
            viewer.toggle_scan(window, cx);
        })
    });
    draw(cx);
    (dir, view, cx)
}

fn scan(view: &Entity<Viewer>, cx: &mut VisualTestContext, change: impl FnOnce(&mut Review, u64)) {
    cx.update(|_, cx| {
        let shared = view.read(cx).shared().unwrap().clone();
        shared.update(cx, |document, cx| {
            let generation = document.generation;
            change(&mut document.scan, generation);
            cx.notify();
        });
    });
    draw(cx);
}

fn basis(generation: u64) -> Basis {
    Basis {
        input: PathBuf::from("/scan.pdf"),
        file_revision: None,
        copy_of: None,
        generation,
    }
}

/// `odd` pages are ones detection is not sure about.
fn record(page: u32, odd: bool) -> PageRecord {
    PageRecord {
        page,
        layout: Layout::Single,
        confidence: if odd { 0.1 } else { 0.95 },
        recommended: None,
        reason: None,
        rotation: 0,
        content: Default::default(),
        cut: None,
        conflict: false,
        cohort_conflict: None,
        decision_basis: None,
        text_axis_sideways: false,
        suggested_keep_half: None,
        alternate_view: false,
    }
}

fn records(dir: &std::path::Path, review: &Review, generation: u64, odd: &[u32]) -> Records {
    Records::for_test(
        dir,
        basis(generation),
        review.options.detection_signature(),
        (1..=PAGES as u32)
            .map(|p| record(p, odd.contains(&p)))
            .collect(),
    )
    .with_matched_size_review(
        &review.options,
        crate::scan::job::MatchedSizeReview {
            settled: true,
            target_width_points: Some(400.0),
            target_height_points: Some(600.0),
            ..Default::default()
        },
    )
}

/// Detection starts and has checked `done` pages.
fn check(view: &Entity<Viewer>, cx: &mut VisualTestContext, done: u32) {
    scan(view, cx, |review, generation| {
        let serial = review.begin(basis(generation), PAGES as u32).serial;
        review.progress(serial, done, PAGES as u32);
    });
}

fn checked(view: &Entity<Viewer>, dir: &std::path::Path, cx: &mut VisualTestContext, odd: &[u32]) {
    check(view, cx, PAGES as u32);
    scan(view, cx, |review, generation| {
        let serial = review.detecting.as_ref().unwrap().serial;
        let records = records(dir, review, generation, odd);
        assert!(review.settle(serial, Ok(records)));
    });
}

/// Gives the document its edit state, so a pressed button is accepted. Detection already runs, so
/// the press waits for it and no engine starts.
fn editable(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let shared = view.read(cx).shared().unwrap().clone();
        let path = shared.read(cx).view_path();
        let revision = crate::engine::file_revision(&path).unwrap();
        shared.update(cx, |document, _| {
            document.edits = Some(crate::pilot_edit::PilotEdit::new(path, None));
        });
        view.update(cx, |viewer, _| {
            viewer.document.as_mut().unwrap().revision = revision.into();
        });
    });
}

fn review<T>(
    view: &Entity<Viewer>,
    cx: &mut VisualTestContext,
    read: impl FnOnce(&Review) -> T,
) -> T {
    cx.read(|cx| read(&view.read(cx).shared().unwrap().read(cx).scan))
}

fn shown(cx: &mut VisualTestContext, id: &'static str) -> bool {
    cx.debug_bounds(id).is_some()
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let at = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} missing"));
    cx.simulate_click(at.center(), Modifiers::none());
    draw(cx);
}

const PAGES: usize = 6;

#[gpui::test]
fn the_button_says_what_it_cleans(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-scope", PAGES, cx);
    let scope = |cx: &mut VisualTestContext| cx.read(|cx| view.read(cx).scan_scope(cx));
    let select = |cx: &mut VisualTestContext, pages: &[u32]| {
        let pages = pages.iter().copied().collect();
        cx.update(|_, cx| view.update(cx, |viewer, _| viewer.scan.selected.replace(pages)));
        draw(cx);
    };
    let whole = foot::Scope {
        selected: false,
        pages: PAGES,
    };
    assert_eq!(scope(cx), whole);
    // The page on the stage is no choice of pages, and all pages are the document.
    select(cx, &[2]);
    assert_eq!(scope(cx), whole);
    select(cx, &[1, 2, 3, 4, 5, 6]);
    assert_eq!(scope(cx), whole);
    select(cx, &[2, 3, 5]);
    assert_eq!(
        scope(cx),
        foot::Scope {
            selected: true,
            pages: 3
        }
    );
    // Excluded pages are not counted, in the choice or in the document.
    scan(&view, cx, |review, _| {
        review.edit(|options| options.edit_page(3, |page| page.excluded = true));
    });
    assert_eq!(scope(cx).pages, 2);
    select(cx, &[]);
    assert_eq!(scope(cx).pages, 5);

    // A press with a choice of pages cleans those pages.
    check(&view, cx, 2);
    editable(&view, cx);
    select(cx, &[2, 5]);
    click(cx, "scan-cleanup");
    assert!(review(&view, cx, Review::has_queued_run));
    let pages = review(&view, cx, |review| {
        review.queued_run.as_ref().unwrap().pages.clone()
    });
    assert_eq!(pages, Some(vec![2, 5]));

    // Nothing to clean: the button says so and does nothing.
    click(cx, "scan-stoprun");
    scan(&view, cx, |review, _| {
        review.edit(|options| {
            options.edit_pages(1..=PAGES as u32, |page| page.excluded = true);
        });
    });
    assert!(shown(cx, "scan-start-empty"));
    click(cx, "scan-cleanup");
    assert!(!review(&view, cx, Review::has_queued_run));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn clean_up_page_label_matches_selected_pages_after_toggling_page_twice(cx: &mut TestAppContext) {
    use crate::scan::review::LoadState;
    let (dir, view, cx) = open("scan-cleanup-label", PAGES, cx);
    // The disclosure lays out the button below its animated clip from the
    // first frame. Exercise all three clicks with Advanced fully expanded.
    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.simulate_accessibility_activation();
    cx.simulate_resize(size(px(1280.), px(3200.)));
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            let toggle = Modifiers {
                control: true,
                ..Modifiers::default()
            };
            viewer.scan_select_page(2, toggle, cx);
            viewer.scan_select_page(2, toggle, cx);
            assert_eq!(viewer.scan.page, 1);
            assert_eq!(viewer.scan_selected_pages(), vec![1]);
            assert!(!viewer.scan_scope(cx).selected);
            viewer.scan.settings_tab = SettingsTab::Page;
            viewer.scan.advanced_open = true;
            cx.notify();
        });
    });
    check(&view, cx, 2);
    editable(&view, cx);
    let click_page = |cx: &mut VisualTestContext| {
        let button = cx.debug_bounds("scan-cleanuppage").unwrap();
        if let Some(section) = cx.debug_bounds("unfolding") {
            assert!(
                section.contains(&button.center()),
                "{button:?} clipped by {section:?}"
            );
        }
        click(cx, "scan-cleanuppage");
        assert_eq!(cx.read(|cx| view.read(cx).scan.refused), None);
    };
    let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
    assert!(tree.contains("Clean up page 1"));
    assert!(!tree.contains("Clean up page 2"));

    scan(&view, cx, |review, _| {
        review.load_state = LoadState::Loading
    });
    click_page(cx);
    assert!(!review(&view, cx, Review::has_queued_run));

    scan(&view, cx, |review, _| {
        review.load_state = LoadState::Loaded;
        review.edit(|options| options.edit_page(1, |page| page.excluded = true));
    });
    click_page(cx);
    assert!(!review(&view, cx, Review::has_queued_run));

    scan(&view, cx, |review, _| {
        review.edit(|options| {
            options.edit_page(1, |page| page.excluded = false);
            options.edit_page(2, |page| page.excluded = true);
        });
    });
    click_page(cx);
    let pages = review(&view, cx, |review| {
        review
            .queued_run
            .as_ref()
            .expect("the click should queue page 1 while checking")
            .pages
            .clone()
    });
    assert_eq!(pages, Some(vec![1]));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn one_press_and_one_cancel_from_checking_to_cleaning(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-press", PAGES, cx);
    check(&view, cx, 2);
    editable(&view, cx);
    // Before the press checking shows progress in the middle and on the bar's lower edge,
    // with the primary cleanup button still in place and nothing to stop.
    assert!(shown(cx, "scan-checking") && shown(cx, "scan-check-progress"));
    assert!(shown(cx, "scan-cleanup") && !shown(cx, "scan-progress") && !shown(cx, "scan-stoprun"));

    // Cancel while pages are still checked: the button is back and checking goes on.
    let serial = review(&view, cx, |review| {
        review.detecting.as_ref().unwrap().serial
    });
    click(cx, "scan-cleanup");
    assert!(shown(cx, "scan-progress") && !shown(cx, "scan-cleanup") && shown(cx, "scan-stoprun"));
    assert_eq!(review(&view, cx, Review::run_filled), 0.0);
    scan(&view, cx, |review, _| {
        review.progress(serial, 4, PAGES as u32);
    });
    let halfway = review(&view, cx, Review::run_filled);
    assert!(halfway > 0.0 && halfway < 0.5);
    // Checking that starts again for the asked-for cleanup does not take the bar back.
    let mut again = 0;
    scan(&view, cx, |review, _| {
        let basis = review.detecting.as_ref().unwrap().basis.clone();
        again = review.begin(basis, PAGES as u32).serial;
        for done in 0..=4 {
            assert!(review.progress(again, done, PAGES as u32));
            assert!(review.run_filled() >= halfway);
        }
    });
    let serial = again;
    click(cx, "scan-stoprun");
    assert!(shown(cx, "scan-cleanup") && shown(cx, "scan-checking"));
    assert!(!shown(cx, "scan-progress") && !shown(cx, "scan-run-failed"));
    let same = review(&view, cx, |review| {
        let detecting = review.detecting.as_ref().unwrap();
        detecting.serial == serial && !detecting.stop.stopped()
    });
    assert!(same, "a cancelled cleanup keeps its detection");

    // Cancel while pages are cleaned: what was checked stays.
    scan(&view, cx, |review, generation| {
        let records = records(&dir, review, generation, &[]);
        assert!(review.settle(serial, Ok(records)));
        // Original images are measured for most of the run, with the pages counted.
        let mut options = review.options.clone();
        options.preserve_original_quality = true;
        let run = review.begin_run((1..=PAGES as u32).collect(), options);
        assert!(!run.stop.stopped() && !run.converts());
    });
    assert!(shown(cx, "scan-progress") && shown(cx, "scan-counts"));
    click(cx, "scan-stoprun");
    let run = review(&view, cx, |review| {
        let run = review.run.as_ref().unwrap();
        assert!(run.stop.stopped());
        run.serial
    });
    // A second click on the fading Stop asks for nothing new.
    click(cx, "scan-stoprun");
    scan(&view, cx, |review, _| {
        assert!(review.end_run(run, RunEnd::Stopped));
    });
    assert!(shown(cx, "scan-status") && shown(cx, "scan-cleanup"));
    assert!(!shown(cx, "scan-progress") && !shown(cx, "scan-stoprun"));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn scan_filter_starts_at_first_finding_and_omits_clean_pages(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-filter", PAGES, cx);
    checked(&view, &dir, cx, &[3, 5]);
    click(cx, "scan-page-filter-1");
    cx.read(|cx| assert_eq!(view.read(cx).scan.page, 3));
    cx.read(|cx| assert_eq!(view.read(cx).scan.rail.displayed_pages, [3, 5]));
    click(cx, "icon-button:scan-last");
    cx.read(|cx| {
        let scan = &view.read(cx).scan;
        assert_eq!(scan.page, PAGES as u32);
        assert!(!scan.rail.needs_review_only);
        assert_eq!(scan.rail.displayed_pages.len(), PAGES);
    });
    click(cx, "scan-page-filter-1");
    click(cx, "icon-button:scan-first");
    cx.read(|cx| {
        let scan = &view.read(cx).scan;
        assert_eq!(scan.page, 1);
        assert_eq!(scan.rail.displayed_pages.len(), PAGES);
    });
    click(cx, "scan-page-filter-1");
    click(cx, "scan-page-number");
    cx.simulate_keystrokes("up enter");
    draw(cx);
    cx.read(|cx| {
        let scan = &view.read(cx).scan;
        assert_eq!(scan.page, 4);
        assert!(!scan.rail.needs_review_only);
    });
    let _ = std::fs::remove_dir_all(dir);
}

fn resolve_first_warning(view: &Entity<Viewer>, dir: &std::path::Path, cx: &mut VisualTestContext) {
    checked(view, dir, cx, &[2, 4]);
    click(cx, "scan-page-filter-1");
    scan(view, cx, |review, generation| {
        review.edit(|o| o.edit_page(2, |p| p.layout_override = PageLayout::Single));
        let serial = review.begin(basis(generation), PAGES as u32).serial;
        let updated = records(dir, review, generation, &[2, 4]);
        assert!(review.settle(serial, Ok(updated)));
    });
    draw(cx);
}

#[gpui::test]
fn scan_findings_revisits_active_filter(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-findings-active", PAGES, cx);
    resolve_first_warning(&view, &dir, cx);
    click(cx, "scan-page-filter-1");
    cx.read(|cx| {
        let scan = &view.read(cx).scan;
        assert_eq!(scan.rail.displayed_pages, [2, 4]);
        assert_eq!(scan.page, 2);
        assert_eq!(scan.selected.iter().copied().collect::<Vec<_>>(), [2]);
    });
    click(cx, "scan-findings");
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.scan.page, 4);
        assert_eq!(v.scan_scope_pages(), [4]);
        assert_eq!(v.scan.rail.displayed_pages, [4]);
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn scan_row_removal_reanchors_shift_range(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-row-removal", PAGES, cx);
    cx.simulate_resize(size(px(1280.), px(2400.)));
    checked(&view, &dir, cx, &[2, 4]);
    let row = |cx: &mut VisualTestContext, id: &'static str, modifiers| {
        let label = cx.debug_bounds(id).unwrap();
        cx.simulate_click(label.center() - gpui::point(px(40.), px(0.)), modifiers);
        draw(cx);
    };
    let ctrl = Modifiers {
        control: true,
        ..Default::default()
    };
    row(cx, "scan-row-label-1", ctrl);
    cx.read(|cx| assert_eq!(view.read(cx).scan.selected.len(), 1));
    row(cx, "scan-row-label-2", ctrl);
    row(cx, "scan-row-label-4", ctrl);
    row(cx, "scan-row-label-4", ctrl);
    let anchor = cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.scan_scope_pages(), [1, 2]);
        assert_eq!(v.scan.scope, EditScope::Selected);
        assert!([1, 2].contains(&v.scan.page));
        v.scan.page
    });
    row(
        cx,
        "scan-row-label-3",
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.scan.page, 3);
        assert_eq!(v.scan_scope_pages(), (anchor..=3).collect::<Vec<_>>());
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn scan_filter_keeps_resolved_selection_until_plain_click(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-filter-resolved", PAGES, cx);
    resolve_first_warning(&view, &dir, cx);
    cx.read(|cx| {
        let scan = &view.read(cx).scan;
        assert_eq!(scan.rail.displayed_pages, [2, 4]);
        assert_eq!(scan.page, 2);
        assert_eq!(scan.selected.iter().copied().collect::<Vec<_>>(), [2]);
    });
    // The warning button inside the label handles its own click.
    let warning = cx
        .debug_bounds("icon-button:scan-page-attention-4")
        .unwrap();
    cx.simulate_click(
        warning.center(),
        Modifiers {
            control: true,
            ..Default::default()
        },
    );
    draw(cx);
    let margin = |cx: &mut VisualTestContext, mm| {
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.scan_edit_scope(|p| p.margins_mm = Some(Margins::all(mm)), cx);
            })
        });
        draw(cx);
    };
    margin(cx, 12.);
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.scan_scope_pages(), [2, 4]);
        assert_eq!(v.scan.rail.displayed_pages, [2, 4]);
        assert_eq!(v.scan.scope, EditScope::Selected);
    });
    let warning = cx
        .debug_bounds("icon-button:scan-page-attention-4")
        .unwrap();
    cx.simulate_click(
        warning.center(),
        Modifiers {
            platform: true,
            ..Default::default()
        },
    );
    draw(cx);
    margin(cx, 17.);
    cx.read(|cx| {
        let v = view.read(cx);
        let options = v.scan_options(cx);
        assert_eq!(options.page(2).margins_mm, Some(Margins::all(17.)));
        assert_eq!(options.page(4).margins_mm, Some(Margins::all(12.)));
        assert_eq!(v.scan.page, 2);
        assert_eq!(v.scan.scope, EditScope::Page);
        assert_eq!(v.scan_scope_pages(), [2]);
    });
    let row = cx.debug_bounds("scan-row-label-4").unwrap();
    cx.simulate_click(
        row.center() - gpui::point(px(40.), px(0.)),
        Modifiers::none(),
    );
    draw(cx);
    margin(cx, 19.);
    cx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.scan.rail.displayed_pages, [4]);
        assert_eq!(v.scan_scope_pages(), [4]);
        let options = v.scan_options(cx);
        assert_eq!(options.page(2).margins_mm, Some(Margins::all(17.)));
        assert_eq!(options.page(4).margins_mm, Some(Margins::all(19.)));
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn scan_filter_waits_for_current_alignment_measurement(cx: &mut TestAppContext) {
    use crate::scan::job::{
        MatchedSizeEntry, MatchedSizeReview, SizeReviewAxes, SizeReviewRole, matched_size_signature,
    };
    let (dir, view, cx) = open("scan-filter-measure", PAGES, cx);
    checked(&view, &dir, cx, &[]);
    scan(&view, cx, |r, generation| {
        r.record_matched_size_review(
            generation,
            matched_size_signature(&r.options),
            MatchedSizeReview {
                settled: true,
                total_count: 1,
                entries: vec![MatchedSizeEntry {
                    page: 2,
                    half: Half::Full,
                    role: SizeReviewRole::FittedToCanvas,
                    axes: SizeReviewAxes::Both,
                    width_points: 500.,
                    height_points: 750.,
                }],
                ..Default::default()
            },
        );
    });
    click(cx, "scan-page-filter-1");
    cx.read(|cx| assert_eq!(view.read(cx).scan.page, 2));
    scan(&view, cx, |r, generation| {
        r.edit(|o| o.page_alignment = Alignment::Center);
        assert!(!r.has_settled_matched_size(generation));
    });
    cx.read(|cx| {
        let rail = &view.read(cx).scan.rail;
        assert!(rail.needs_review_only);
        assert_eq!(rail.displayed_pages, [2]);
    });
    scan(&view, cx, |r, generation| {
        r.record_matched_size_review(
            generation,
            matched_size_signature(&r.options),
            MatchedSizeReview {
                settled: true,
                ..Default::default()
            },
        );
    });
    cx.read(|cx| assert!(!view.read(cx).scan.rail.needs_review_only));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn review_keys_preserve_later_page_and_cleanup_scope(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-filter-keys", PAGES, cx);
    checked(&view, &dir, cx, &[3, 5]);
    click(cx, "scan-page-filter-1");
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.scan_select_page(
                5,
                Modifiers {
                    control: true,
                    ..Default::default()
                },
                cx,
            );
        })
    });
    draw(cx);
    for key in ["space", "enter", "left", "right"] {
        cx.simulate_keystrokes(key);
        draw(cx);
        cx.read(|cx| {
            let v = view.read(cx);
            assert_eq!(v.scan.page, 5, "{key}");
            assert_eq!(v.scan.scope, EditScope::Selected);
            assert_eq!(v.scan_scope_pages(), [3, 5]);
            assert_eq!(v.scan.rail.needs_review_only, key != "left");
        });
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn entering_review_keeps_a_flagged_leader(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-filter-later", PAGES, cx);
    checked(&view, &dir, cx, &[3, 5]);
    cx.update(|_, cx| view.update(cx, |v, cx| v.scan_page_to(5, cx)));
    draw(cx);
    click(cx, "scan-page-filter-0");
    cx.simulate_keystrokes("right");
    draw(cx);
    cx.read(|cx| {
        let scan = &view.read(cx).scan;
        assert!(scan.rail.needs_review_only);
        assert_eq!(scan.page, 5);
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn scan_picture_areas_leave_the_stage_in_place(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-picture-areas", PAGES, cx);
    checked(&view, &dir, cx, &[]);
    preview(&view, cx);
    click(cx, "scan-preview-view-mode-0");
    let stage = cx.debug_bounds("scan-preview-stage").unwrap();
    let sheet = |cx: &mut VisualTestContext| cx.read(|cx| view.read(cx).scan.image.unwrap());
    let fit = sheet(cx);
    click(cx, "icon-button:scan-preview-zone-toggle");
    assert_eq!(cx.debug_bounds("scan-preview-stage"), Some(stage));
    assert_eq!(sheet(cx), fit);
    let bar = cx.debug_bounds("scan-zone-controls").unwrap();
    cx.simulate_event(gpui::ScrollEvent {
        position: stage.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(400.))),
        touch_phase: gpui::TouchPhase::Moved,
        ..Default::default()
    });
    draw(cx);
    assert!(sheet(cx).top() > bar.bottom());
    assert_eq!(sheet(cx).size, fit.size);
    for dy in [12., -12.] {
        cx.simulate_event(gpui::ScrollEvent {
            position: stage.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(dy))),
            modifiers: Modifiers {
                platform: true,
                ..Default::default()
            },
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        draw(cx);
        if dy > 0. {
            assert!(sheet(cx).size.height > fit.size.height);
        }
    }
    click(cx, "icon-button:scan-zone-close");
    assert!((sheet(cx).top() - fit.top()).abs() < px(0.01));
    assert!((sheet(cx).size.height - fit.size.height).abs() < px(0.01));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn findings_and_failures_lead_somewhere(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-findings", PAGES, cx);
    checked(&view, &dir, cx, &[3, 5]);
    assert!(shown(cx, "scan-status") && shown(cx, "scan-findings"));
    click(cx, "scan-findings");
    cx.read(|cx| {
        let viewer = view.read(cx);
        assert!(viewer.scan.rail.needs_review_only);
        assert_eq!(viewer.scan.page, 3);
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_failed_check_offers_retry_and_a_failed_cleanup_can_be_dismissed(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-failed", PAGES, cx);
    check(&view, cx, 1);
    scan(&view, cx, |review, _| {
        let serial = review.detecting.as_ref().unwrap().serial;
        assert!(review.settle(serial, Err(Ended::Failed("engine".into()))));
    });
    assert!(shown(cx, "scan-check-failed") && shown(cx, "scan-cleanup"));
    // The document has no edit state, so the retry forgets the failure and starts no engine.
    click(cx, "scan-retry");
    assert!(!shown(cx, "scan-check-failed"));

    cx.simulate_accessibility_activation();
    scan(&view, cx, |review, _| {
        review.set_ran(RunEnd::Failed(
            "scanCleanup.errors.io",
            Some("Page 3".into()),
        ));
    });
    let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
    assert!(tree.contains("(Page 3)"));
    click(cx, "icon-button:scan-dismiss-error");
    assert!(!shown(cx, "scan-run-failed"));

    // Without edit state the press is refused, and the reason stands in the top bar.
    click(cx, "scan-cleanup");
    assert!(shown(cx, "scan-run-failed") && shown(cx, "scan-cleanup"));
    click(cx, "icon-button:scan-dismiss-error");
    assert!(!shown(cx, "scan-run-failed") && shown(cx, "scan-cleanup"));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn leaving_without_a_press_stops_checking_and_a_queued_cleanup_goes_on(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-leave", PAGES, cx);
    check(&view, cx, 2);
    let stop = review(&view, cx, |review| {
        review.detecting.as_ref().unwrap().stop.clone()
    });
    click(cx, "scan-back");
    assert!(stop.stopped());
    assert!(review(&view, cx, |review| review.detecting.is_none()));

    cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.toggle_scan(window, cx)));
    draw(cx);
    check(&view, cx, 2);
    editable(&view, cx);
    click(cx, "scan-cleanup");
    click(cx, "scan-back");
    let kept = review(&view, cx, |review| {
        review.has_queued_run() && !review.detecting.as_ref().unwrap().stop.stopped()
    });
    assert!(kept, "an asked-for cleanup outlives its workspace");
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn the_foot_keeps_its_place_in_every_state_language_and_size(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-place", PAGES, cx);
    let mut bad = Vec::new();
    for (width, height, scale) in [(1280., 800., 1.0), (720., 700., 1.0), (1440., 900., 2.0)] {
        cx.simulate_resize(size(px(width), px(height)));
        for locale in LOCALES {
            cx.update(|window, cx| {
                let settings = &mut cx.global_mut::<Settings>().active;
                settings.strings =
                    crate::shell::catalog::Strings::new(crate::shell::catalog::language(locale));
                settings.set_scale_override_for_test(Some(scale));
                window.refresh();
            });
            let mut place = None;
            let mut primary_slot = None;
            let mut switch_place = None;
            for state in ["checking", "ready", "running"] {
                scan(&view, cx, |review, _| *review = Default::default());
                match state {
                    "checking" => check(&view, cx, 2),
                    "ready" => checked(&view, &dir, cx, &[3]),
                    _ => {
                        checked(&view, &dir, cx, &[]);
                        scan(&view, cx, |review, _| {
                            review.begin_run((1..=PAGES as u32).collect(), review.options.clone());
                        });
                    }
                }
                let case = format!("{locale} {width} x{scale} {state}");
                let bar = cx.debug_bounds("scan-toolbar").unwrap();
                if bar.bottom() > px(height) || bar.left() < px(0.) || bar.right() > px(width) {
                    bad.push(format!("{case}: off screen {bar:?}"));
                }
                let first = *place.get_or_insert(bar);
                if first != bar {
                    bad.push(format!("{case}: bar moved from {first:?} to {bar:?}"));
                }
                let action = cx
                    .debug_bounds("scan-cleanup")
                    .or_else(|| cx.debug_bounds("scan-stoprun"))
                    .unwrap_or_else(|| panic!("{case}: missing primary action"));
                let first_slot = *primary_slot.get_or_insert(action);
                if first_slot != action {
                    bad.push(format!(
                        "{case}: primary button shifted from {first_slot:?} to {action:?}"
                    ));
                }
                if let Some(switch) = cx.debug_bounds("scan-preview-comparison") {
                    let first_switch = *switch_place.get_or_insert(switch);
                    if first_switch != switch {
                        bad.push(format!(
                            "{case}: comparison switch shifted from {first_switch:?} to {switch:?}"
                        ));
                    }
                }
                for id in [
                    "scan-back",
                    "scan-cleanup",
                    "scan-stoprun",
                    "scan-findings",
                    "scan-checking",
                    "scan-preview-comparison",
                ] {
                    if let Some(at) = cx.debug_bounds(id)
                        && (at.left() < bar.left()
                            || at.right() > bar.right()
                            || at.top() < bar.top()
                            || at.bottom() > bar.bottom())
                    {
                        bad.push(format!("{case}: {id} {at:?} leaves {bar:?}"));
                    }
                }
            }
        }
    }
    cx.update(|_, cx| {
        cx.global_mut::<Settings>()
            .active
            .set_scale_override_for_test(None);
    });
    assert!(bad.is_empty(), "{bad:#?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A finished preview of page 1, so its picture can be looked at and edited.
fn preview(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
    let whole = Area {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };
    let content = Area {
        x: 0.2,
        y: 0.2,
        w: 0.6,
        h: 0.6,
    };
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            let (generation, records_ptr) = {
                let shared = viewer.shared().unwrap().read(cx);
                (
                    shared.generation,
                    shared
                        .scan
                        .current(shared.generation)
                        .map_or(0, |r| Arc::as_ptr(r) as usize),
                )
            };
            let picture = preview::image_of(image::RgbaImage::new(200, 300), 0);
            viewer.scan.set_shown_rendered(Arc::new(Rendered {
                source: None,
                key: Key {
                    page: 1,
                    settings: viewer.scan_options(cx).engine_settings().to_string(),
                    records: records_ptr,
                    generation,
                },
                original: picture.clone(),
                turned: (200, 300),
                rotation: 0,
                outputs: vec![Shown {
                    half: Half::Full,
                    image: picture,
                    canvas_size: (200.0, 300.0),
                    mode: OutputMode::Bw,
                    region: whole,
                    content: Some(content),
                    canvas_content: content,
                    fold_clip: (0.0, 0.0),
                    margin_geometry: None,
                }],
                detected: true,
                layout_known: true,
                layout: Default::default(),
            }));
            cx.notify();
        })
    });
    draw(cx);
}

#[gpui::test]
fn a_reader_looks_around_while_cleaning_and_edits_only_after_it(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-look", PAGES, cx);
    check(&view, cx, 2);
    editable(&view, cx);
    preview(&view, cx);
    let zoom = |cx: &mut VisualTestContext| cx.read(|cx| view.read(cx).scan.zoom);
    let settings = |cx: &mut VisualTestContext| {
        review(&view, cx, |review| {
            review.options.engine_settings().to_string()
        })
    };
    let before = settings(cx);
    // Pulls the left edge of the content box to the right.
    let pull = |cx: &mut VisualTestContext| {
        let sheet = cx.read(|cx| view.read(cx).scan.image).unwrap();
        let at = |x: f32| {
            gpui::point(
                sheet.left() + sheet.size.width * x,
                sheet.top() + sheet.size.height * 0.5,
            )
        };
        let none = Modifiers::none();
        cx.simulate_mouse_down(at(0.2), MouseButton::Left, none);
        cx.simulate_mouse_move(at(0.3), MouseButton::Left, none);
        cx.simulate_mouse_up(at(0.3), MouseButton::Left, none);
        draw(cx);
    };

    for state in ["queued", "running"] {
        if state == "queued" {
            click(cx, "scan-cleanup");
            assert!(review(&view, cx, Review::has_queued_run));
        } else {
            scan(&view, cx, |review, _| {
                review.cancel_queued_run();
                review.begin_run((1..=PAGES as u32).collect(), review.options.clone());
            });
        }
        click(cx, "scan-zoomin");
        let near = zoom(cx);
        assert!(near > PREVIEW_ZOOM_FIT, "{state}");
        click(cx, "scan-zoomout");
        assert!(zoom(cx) < near, "{state}");
        click(cx, "scan-zoomin");
        click(cx, "scan-zoomreset");
        assert_eq!(zoom(cx), PREVIEW_ZOOM_FIT, "{state}");
        click(cx, "scan-preview-view-mode-0");
        assert!(shown(cx, "scan-original"), "{state}");
        pull(cx);
        assert_eq!(settings(cx), before, "{state}");
        click(cx, "scan-preview-view-mode-1");
        assert!(shown(cx, "scan-cleaned"), "{state}");
    }

    // The same pull edits the box once the run is over.
    scan(&view, cx, |review, _| {
        let serial = review.run.as_ref().unwrap().serial;
        review.end_run(serial, RunEnd::Stopped);
    });
    click(cx, "scan-preview-view-mode-0");
    pull(cx);
    assert_ne!(settings(cx), before);
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn the_size_lines_stay_in_place_while_a_crop_is_measured(cx: &mut TestAppContext) {
    use crate::scan::{
        job::{MatchedSizeReview, matched_size_signature},
        settings::Rect,
    };
    let (dir, view, cx) = open("scan-size-lines", PAGES, cx);
    cx.simulate_resize(size(px(1280.), px(2400.)));
    cx.update(|_, cx| view.update(cx, |viewer, _| viewer.scan.advanced_open = true));
    let measure = |width, cx: &mut VisualTestContext| {
        scan(&view, cx, |review, generation| {
            review.record_matched_size_review(
                generation,
                matched_size_signature(&review.options),
                MatchedSizeReview {
                    settled: true,
                    target_width_points: Some(width),
                    target_height_points: Some(600.0),
                    ..Default::default()
                },
            );
        });
    };
    measure(400.0, cx);
    let before = cx.debug_bounds("scan-size-summary").unwrap();
    scan(&view, cx, |review, _| {
        review.edit(|options| {
            options.edit_page(1, |page| {
                page.manual_content_boxes.full = Some(Rect {
                    rotation_degrees: 0,
                    x_normalized: 0.1,
                    y_normalized: 0.1,
                    width_normalized: 0.8,
                    height_normalized: 0.8,
                });
            })
        });
    });
    assert_eq!(cx.debug_bounds("scan-size-summary"), Some(before));
    measure(380.0, cx);
    assert_eq!(cx.debug_bounds("scan-size-summary"), Some(before));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_failed_write_is_reported_in_the_foot_until_a_write_succeeds(cx: &mut TestAppContext) {
    use crate::scan::preferences::NotStored;
    let (dir, view, cx) = open("scan-not-stored", PAGES, cx);
    for reason in [
        NotStored::FileChanged,
        NotStored::TooManyPages,
        NotStored::Failed,
    ] {
        scan(&view, cx, |review, _| review.not_stored = Some(reason));
        let panel = cx.debug_bounds("scan-settings").unwrap();
        let tabs = cx.debug_bounds("scan-settings-tab-bar").unwrap();
        let message = cx.debug_bounds("scan-choices-not-saved").unwrap();
        assert!(panel.contains(&message.center()));
        assert!(message.top() >= tabs.bottom());
        click(cx, "scan-back");
        assert!(!shown(cx, "scan-choices-not-saved"));
        cx.read(|cx| {
            assert!(
                !view
                    .read(cx)
                    .collect_toasts("tab-1", &view, cx)
                    .iter()
                    .any(|toast| toast.id.starts_with("scan-choices-"))
            );
        });
        cx.update(|window, cx| view.update(cx, |viewer, cx| viewer.toggle_scan(window, cx)));
        scan(&view, cx, |review, _| review.not_stored = None);
        assert!(!shown(cx, "scan-choices-not-saved"));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn interaction_compare_waits_for_the_crop_release(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-compare-drag", PAGES, cx);
    checked(&view, &dir, cx, &[]);
    preview(&view, cx);
    assert!(shown(cx, "scan-cleaned"));
    cx.simulate_event(KeyDownEvent {
        keystroke: gpui::Keystroke::parse("c").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    draw(cx);
    let sheet = cx.read(|cx| view.read(cx).scan.image).unwrap();
    let at = |x: f32| gpui::point(sheet.left() + sheet.size.width * x, sheet.center().y);
    cx.simulate_mouse_down(at(0.2), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(at(0.3), MouseButton::Left, Modifiers::none());
    cx.simulate_event(KeyUpEvent {
        keystroke: gpui::Keystroke::parse("c").unwrap(),
    });
    draw(cx);
    assert!(
        shown(cx, "scan-original"),
        "the pressed surface owns release"
    );
    cx.simulate_mouse_up(at(0.3), MouseButton::Left, Modifiers::none());
    draw(cx);
    assert!(shown(cx, "scan-cleaned"));
    assert!(review(&view, cx, |r| r
        .options
        .page(1)
        .manual_content_boxes
        .full
        .is_some()));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn interaction_retained_box_cannot_edit_a_different_layout(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-retained-layout", PAGES, cx);
    preview(&view, cx);
    click(cx, "scan-preview-view-mode-0");
    let sheet = cx.read(|cx| view.read(cx).scan.image).unwrap();
    let at = |x: f32| gpui::point(sheet.left() + sheet.size.width * x, sheet.center().y);
    scan(&view, cx, |review, _| {
        review.edit(|o| o.edit_page(1, |p| p.layout_override = PageLayout::Spread));
    });
    cx.simulate_mouse_down(at(0.2), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(at(0.3), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at(0.3), MouseButton::Left, Modifiers::none());
    assert!(review(&view, cx, |r| r
        .options
        .page(1)
        .manual_content_boxes
        .is_empty()));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn interaction_zone_selection_does_not_follow_a_shifted_index(cx: &mut TestAppContext) {
    use crate::scan::settings::ZonePolygon;
    let (dir, view, cx) = open("scan-linked-zones", PAGES, cx);
    scan(&view, cx, |review, _| {
        review.edit(|o| {
            o.edit_page(1, |p| {
                p.manual_zones.fill = [0.1, 0.4, 0.7]
                    .map(|x| ZonePolygon::rectangle(x, 0.2, 0.15, 0.2, 0))
                    .to_vec();
            })
        });
    });
    cx.update(|_, cx| view.update(cx, |v, cx| v.scan_select_zone(ZoneKind::Fill, 1, cx)));
    scan(&view, cx, |review, _| {
        review.edit(|o| {
            o.edit_page(1, |p| {
                p.manual_zones.fill.remove(0);
            })
        });
    });
    let before = review(&view, cx, |r| r.options.page(1).manual_zones);
    cx.update(|_, cx| view.update(cx, |v, cx| v.scan_delete_zone(cx)));
    assert_eq!(
        review(&view, cx, |r| r.options.page(1).manual_zones),
        before
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn interaction_cancel_only_stops_the_run_that_painted_the_button(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-late-stop", PAGES, cx);
    scan(&view, cx, |review, _| {
        review.begin_run(vec![1], review.options.clone());
    });
    let button = cx.debug_bounds("scan-stoprun").unwrap();
    cx.simulate_mouse_down(button.center(), MouseButton::Left, Modifiers::none());
    // Replace the run in the shared document before the other pane has painted it.
    cx.update(|_, cx| {
        let shared = view.read(cx).shared().unwrap().clone();
        shared.update(cx, |doc, _| {
            let review = &mut doc.scan;
            let serial = review.run.as_ref().unwrap().serial;
            review.end_run(serial, RunEnd::Stopped);
            review.begin_run(vec![2], review.options.clone());
        });
    });
    cx.simulate_mouse_up(button.center(), MouseButton::Left, Modifiers::none());
    assert!(!review(&view, cx, |r| r
        .run
        .as_ref()
        .unwrap()
        .stop
        .stopped()));
    draw(cx);
    click(cx, "scan-stoprun");
    assert!(review(&view, cx, |r| r
        .run
        .as_ref()
        .unwrap()
        .stop
        .stopped()));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn one_top_row_hides_middle_then_title_and_keeps_button_visible_in_narrow_locales(
    cx: &mut TestAppContext,
) {
    let (dir, view, cx) = open("scan-narrow-toolbar", 158, cx);
    scan(&view, cx, |review, generation| {
        let serial = review.begin(basis(generation), 158).serial;
        review.progress(serial, 64, 158);
    });

    // Wide desktop: Back, title, checking status, switch, and primary button are all visible.
    assert!(shown(cx, "scan-toolbar"));
    assert!(shown(cx, "scan-back"));
    assert!(shown(cx, "scan-title"));
    assert!(shown(cx, "scan-checking"));
    assert!(shown(cx, "scan-preview-comparison"));
    assert!(shown(cx, "scan-cleanup"));
    assert!(!shown(cx, "scan-preview-header"));
    assert!(!shown(cx, "scan-foot"));

    // Narrow / split pane in the longest languages: middle gives way first, then title,
    // while the primary button and switch stay completely inside the single top bar.
    for locale in ["en", "de", "ru", "fr"] {
        cx.update(|window, cx| {
            cx.global_mut::<Settings>().active.strings =
                crate::shell::catalog::Strings::new(crate::shell::catalog::language(locale));
            window.refresh();
        });
        let mut saw_middle_hidden = false;
        let mut saw_title_hidden = false;
        for width in [960., 760., 620., 520., 460.] {
            cx.simulate_resize(size(px(width), px(720.)));
            draw(cx);
            let bar = cx.debug_bounds("scan-toolbar").unwrap();
            let btn = cx
                .debug_bounds("scan-cleanup")
                .unwrap_or_else(|| panic!("{locale} {width}: scan-cleanup missing"));
            let back = cx.debug_bounds("scan-back").unwrap();
            let switch = cx
                .debug_bounds("scan-preview-comparison")
                .unwrap_or_else(|| panic!("{locale} {width}: scan-preview-comparison missing"));
            assert!(
                btn.left() >= bar.left()
                    && btn.right() <= bar.right() + px(1.)
                    && back.left() >= bar.left()
                    && back.right() <= switch.left()
                    && switch.right() <= btn.left(),
                "{locale} {width}: bar={bar:?} back={back:?} switch={switch:?} btn={btn:?}"
            );
            let has_middle = shown(cx, "scan-checking");
            let has_title = shown(cx, "scan-title");
            if !has_middle {
                saw_middle_hidden = true;
            }
            if !has_title {
                saw_title_hidden = true;
                assert!(
                    !has_middle,
                    "{locale} {width}: middle must give way before title"
                );
            }
        }
        assert!(saw_middle_hidden, "{locale}: middle never gave way");
        assert!(saw_title_hidden, "{locale}: title never gave way");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn opening_shows_original_and_auto_switches_once_when_settled(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-open-auto-switch", PAGES, cx);
    // On open: Original is shown immediately (no grey loading card) and switch starts on Original.
    assert_eq!(
        cx.read(|cx| view.read(cx).scan.preview_view_mode),
        PreviewViewMode::Original
    );
    assert!(shown(cx, "scan-original"));
    assert!(!shown(cx, "scan-cleaned"));
    assert!(!shown(cx, "scan-preview-loading"));

    // While detection is running and match_page_size is on, an undetected preview stays on Original
    // so the page never jumps in size later.
    check(&view, cx, 2);
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            let (generation, records_ptr) = {
                let shared = viewer.shared().unwrap().read(cx);
                (
                    shared.generation,
                    shared
                        .scan
                        .current(shared.generation)
                        .map_or(0, |r| Arc::as_ptr(r) as usize),
                )
            };
            let picture = preview::image_of(image::RgbaImage::new(200, 300), 0);
            viewer.scan.set_shown_rendered(Arc::new(Rendered {
                source: None,
                key: Key {
                    page: 1,
                    settings: viewer.scan_options(cx).engine_settings().to_string(),
                    records: records_ptr,
                    generation,
                },
                original: picture.clone(),
                turned: (200, 300),
                rotation: 0,
                outputs: vec![Shown {
                    half: Half::Full,
                    image: picture,
                    canvas_size: (200.0, 300.0),
                    mode: OutputMode::Bw,
                    region: Area {
                        x: 0.0,
                        y: 0.0,
                        w: 1.0,
                        h: 1.0,
                    },
                    content: None,
                    canvas_content: Area {
                        x: 0.0,
                        y: 0.0,
                        w: 1.0,
                        h: 1.0,
                    },
                    fold_clip: (0.0, 0.0),
                    margin_geometry: None,
                }],
                detected: false,
                layout_known: true,
                layout: Default::default(),
            }));
            cx.notify();
        });
    });
    draw(cx);
    assert_eq!(
        cx.read(|cx| view.read(cx).scan.preview_view_mode),
        PreviewViewMode::Original,
        "must stay on Original while matched page size is still unsettled"
    );
    assert!(shown(cx, "scan-original"));

    // Once detection settles and the cleaned preview is ready, auto-switch moves ONCE to Cleaned.
    checked(&view, &dir, cx, &[]);
    preview(&view, cx);
    assert_eq!(
        cx.read(|cx| view.read(cx).scan.preview_view_mode),
        PreviewViewMode::Cleaned
    );
    assert!(shown(cx, "scan-cleaned"));

    // Switching back to Original clears auto-switch permanently: subsequent settled previews do not flip back.
    click(cx, "scan-preview-view-mode-0");
    assert_eq!(
        cx.read(|cx| view.read(cx).scan.preview_view_mode),
        PreviewViewMode::Original
    );
    preview(&view, cx);
    assert_eq!(
        cx.read(|cx| view.read(cx).scan.preview_view_mode),
        PreviewViewMode::Original
    );

    // If the user edits before the first settled preview arrives, auto-switch never overrides them.
    let (dir2, view2, cx2) = open("scan-open-user-edit", PAGES, cx);
    cx2.update(|_, cx| {
        view2.update(cx, |viewer, cx| {
            viewer.scan_edit(|o| o.margins_mm = Margins::all(12.0), cx);
        });
    });
    draw(cx2);
    checked(&view2, &dir2, cx2, &[]);
    preview(&view2, cx2);
    assert_eq!(
        cx2.read(|cx| view2.read(cx).scan.preview_view_mode),
        PreviewViewMode::Original,
        "manual edit suppresses one-shot auto-switch"
    );
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
}

#[gpui::test]
fn stage_controls_float_below_fitted_page_without_covering_print(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-stage-pill", PAGES, cx);
    checked(&view, &dir, cx, &[]);
    preview(&view, cx);

    let controls = cx
        .debug_bounds("scan-stage-controls")
        .expect("floating stage controls");
    let cleaned = cx.debug_bounds("scan-cleaned").expect("cleaned page");
    assert!(!shown(cx, "scan-crop-legend"));
    let stage = cx.debug_bounds("scan-preview-stage").expect("stage");
    assert!(
        controls.left() >= stage.left()
            && controls.right() <= stage.right()
            && controls.bottom() <= stage.bottom(),
        "controls {controls:?} outside stage {stage:?}"
    );
    assert!(
        cleaned.bottom() <= controls.top() + px(1.),
        "fitted cleaned page {cleaned:?} must not be covered by stage controls {controls:?}"
    );

    click(cx, "scan-preview-view-mode-0");
    let original = cx.debug_bounds("scan-original").expect("original page");
    assert!(shown(cx, "scan-crop-legend"));
    let controls = cx.debug_bounds("scan-stage-controls").unwrap();
    assert!(
        original.bottom() <= controls.top() + px(1.),
        "fitted original page {original:?} must not be covered by stage controls {controls:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn tab_order_follows_back_switch_button_rail_stage_panel(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-tab-order", PAGES, cx);
    checked(&view, &dir, cx, &[]);
    preview(&view, cx);
    cx.simulate_accessibility_activation();
    draw(cx);

    let mut order = Vec::new();
    for _ in 0..80 {
        let hit = cx.update(|window, cx| {
            window.focus_next(cx);
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
            let focus = tree["gpui_focus"].as_str()?;
            let label = tree["nodes"][focus]["aria"]["label"].as_str()?;
            Some(label.to_owned())
        });
        if let Some(label) = hit {
            if order.first().is_some_and(|first| first == &label) && order.len() > 5 {
                break;
            }
            if order.last().is_none_or(|prev| prev != &label) {
                order.push(label);
            }
        }
    }
    let back_idx = order
        .iter()
        .position(|label| label.contains("Back"))
        .unwrap_or_else(|| panic!("missing \"Back\" in tab order: {order:#?}"));
    order.rotate_left(back_idx);
    let pos = |needle: &str| {
        order
            .iter()
            .position(|label| label.contains(needle))
            .unwrap_or_else(|| panic!("missing {needle:?} in tab order: {order:#?}"))
    };
    let back = pos("Back");
    let switch = order
        .iter()
        .position(|l| l == "Original" || l == "Cleaned")
        .unwrap_or_else(|| panic!("missing comparison switch in tab order: {order:#?}"));
    let button = pos("Clean up");
    let rail = order
        .iter()
        .position(|l| {
            l.contains("Needs review")
                || l.contains("Check all pages")
                || l.contains("Include in output")
                || l.starts_with("Page 1")
        })
        .unwrap_or_else(|| panic!("missing rail control in tab order: {order:#?}"));
    let stage = order
        .iter()
        .position(|l| l.contains("Zoom in") || l.contains("Fit"))
        .unwrap_or_else(|| panic!("missing stage control in tab order: {order:#?}"));
    let filter = pos("All pages · 6");
    let panel = order
        .iter()
        .position(|label| label == "All pages")
        .expect("settings scope");
    assert!(button < filter && filter < stage, "{order:#?}");

    assert!(
        back < switch && switch < button && button < rail && rail < stage && stage < panel,
        "expected Back({back}) < switch({switch}) < button({button}) < rail({rail}) < stage({stage}) < panel({panel}); full order={order:#?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn right_panel_controls_alignment_no_dots_divider_menus_and_contrast_themes(
    cx: &mut TestAppContext,
) {
    use crate::scan::settings::PageLayout;
    use crate::ui::contrast::SystemColors;

    let (dir, view, cx) = open("scan-panel-audit", PAGES, cx);
    cx.simulate_resize(size(px(1280.), px(960.)));
    checked(&view, &dir, cx, &[]);
    preview(&view, cx);

    // 1. All pages | Page 1 segmented control has ordinary 32px height inside panel padding.
    let panel = cx.debug_bounds("scan-settings").unwrap();
    let tab0 = cx.debug_bounds("scan-settings-tabs-0").unwrap();
    let tab1 = cx.debug_bounds("scan-settings-tabs-1").unwrap();
    assert!(
        tab0.left() > panel.left() + px(8.) && tab1.right() < panel.right() - px(8.),
        "segmented tab switch must sit inside panel padding: panel={panel:?} tab0={tab0:?} tab1={tab1:?}"
    );
    assert!(
        (f32::from(tab0.size.height) - tokens::CONTROL_HEIGHT_SM).abs() <= 2.5,
        "expected ordinary 32px segmented height, got {:?}",
        tab0.size.height
    );

    // 2. Consistent left edge: Output label and Advanced trigger align at 0px within panel padding.
    let output_label = cx.debug_bounds("scan-doc-output-label").unwrap();
    let advanced_trigger = cx.debug_bounds("scan-advanced-trigger").unwrap();
    assert!(
        (output_label.left() - advanced_trigger.left()).abs() <= px(0.5),
        "Advanced trigger {:?} must align flush with sibling labels {:?}",
        advanced_trigger.left(),
        output_label.left()
    );

    // 3. Switch to Page tab: unmodified page has no changed banner, shows helper under Output,
    //    no divider row on single page even if a stale manual_split exists, and Use These Settings For aligns flush.
    click(cx, "scan-settings-tabs-1");
    assert!(!shown(cx, "scan-page-changed-banner"));
    assert!(!shown(cx, "scan-page-customized"));
    assert!(shown(cx, "scan-page-output-helper"));
    let use_for = cx.debug_bounds("scan-page-apply-scope-btn").unwrap();
    let page_adv = cx.debug_bounds("scan-advanced-trigger").unwrap();
    assert!(
        (use_for.left() - page_adv.left()).abs() <= px(0.5),
        "Use These Settings For {:?} must align flush with Advanced {:?}",
        use_for.left(),
        page_adv.left()
    );

    // Stale manual_split on a single (non-split) page must NOT show the Divider row.
    scan(&view, cx, |review, _| {
        review.edit(|o| {
            o.edit_page(1, |p| {
                p.layout_override = PageLayout::Single;
                p.manual_split = Some(Split {
                    x_normalized: 0.494,
                    rotation_degrees: 0,
                });
            });
        });
    });
    assert!(
        !shown(cx, "scan-page-split-row"),
        "Divider row must only show where a page is effectively split"
    );

    // Split page with manual divider + margins shows quiet "Changed here" card with Reset Page,
    // shows Divider / Moved by hand / Find Automatically (no %), and zero 6px dot in rail or tab.
    cx.simulate_accessibility_activation();
    scan(&view, cx, |review, _| {
        review.edit(|o| {
            o.edit_page(1, |p| {
                p.layout_override = PageLayout::Spread;
                p.manual_split = Some(Split {
                    x_normalized: 0.494,
                    rotation_degrees: 0,
                });
                p.margins_mm = Some(Margins::all(14.0));
            });
        });
    });
    assert!(shown(cx, "scan-page-changed-banner"));
    assert!(shown(cx, "scan-page-reset-overrides"));
    assert!(shown(cx, "scan-page-split-row"));
    assert!(shown(cx, "scan-page-split-clear"));
    assert!(!shown(cx, "scan-page-customized"));
    let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
    assert!(
        !tree.contains("49.4%"),
        "manual divider percentage must not appear anywhere"
    );
    assert!(
        tree.contains("Find Automatically"),
        "missing Find Automatically button"
    );
    assert!(
        tree.contains("Changed"),
        "rail summary should show Changed in words"
    );

    // Clicking Find Automatically clears manual_split and hides the Divider row.
    click(cx, "scan-page-split-clear");
    assert!(!shown(cx, "scan-page-split-row"));
    assert_eq!(
        cx.read(|cx| view.read(cx).scan_options(cx).page(1).manual_split),
        None
    );

    // Clicking inline Reset Page clears remaining page overrides and dismisses the banner.
    click(cx, "scan-page-reset-overrides");
    assert!(!shown(cx, "scan-page-changed-banner"));

    // 4. Verify all Scan Cleanup menus fit inside the viewport with zero overflow in DE, RU, FR.
    for locale in ["de", "ru", "fr"] {
        cx.update(|window, cx| {
            cx.global_mut::<Settings>().active.strings =
                crate::shell::catalog::Strings::new(crate::shell::catalog::language(locale));
            window.refresh();
        });
        draw(cx);
        // Open Use These Settings For menu: headingless, 3 rows, inside window.
        click(cx, "scan-page-apply-scope-btn");
        let menu_panel = cx
            .debug_bounds("menu-rich-panel")
            .unwrap_or_else(|| panic!("{locale}: apply-scope menu missing"));
        assert!(
            menu_panel.left() >= px(0.) && menu_panel.right() <= px(1280.),
            "{locale}: apply-scope menu overflowed {menu_panel:?}"
        );
        cx.simulate_keystrokes("escape");
        draw(cx);
    }

    // 5. High-contrast themes (light + dark) render cleanly without shifting or panicking.
    for (dark, sys) in [
        (
            false,
            SystemColors {
                window: 0xFFFF_FFFF,
                text: 0x0000_00FF,
                gray: 0x6060_60FF,
                highlight: 0x0000_80FF,
                highlight_text: 0xFFFF_FFFF,
            },
        ),
        (
            true,
            SystemColors {
                window: 0x0000_00FF,
                text: 0xFFFF_FFFF,
                gray: 0xA0A0_A0FF,
                highlight: 0xFFFF_00FF,
                highlight_text: 0x0000_00FF,
            },
        ),
    ] {
        cx.update(|window, cx| {
            cx.global_mut::<Settings>().active.dark = dark;
            crate::ui::contrast::set(Some(sys), cx);
            window.refresh();
        });
        draw(cx);
        assert!(shown(cx, "scan-toolbar") && shown(cx, "scan-cleanup"));
    }
    cx.update(|window, cx| {
        crate::ui::contrast::set(None, cx);
        cx.global_mut::<Settings>().active.dark = false;
        window.refresh();
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(all(test, target_os = "macos"))]
#[test]
#[ignore]
fn scan_one_row_screenshots() {
    use crate::{
        application::grant::Grant,
        scan::job::Summary,
        ui::{ToastHost, ToastLabels},
        viewport::{
            chrome::ChromeViewerHost,
            tab::tests::{install_app, test_tab},
        },
        workspace::document::SharedDocument,
    };
    use gpui::{AppContext as _, HeadlessAppContext, Render};

    let out_dir = PathBuf::from(
        std::env::var_os("EVB_SCAN_SCREENSHOT_DIR").expect("EVB_SCAN_SCREENSHOT_DIR must be set"),
    );
    std::fs::create_dir_all(&out_dir).unwrap();

    /// Draws a neutral synthetic scanned two-page book spread (warm aged paper, spine shadow,
    /// scanner edge, clean typographic placeholder lines — zero real text or private content).
    fn synthetic_original_spread(w: u32, h: u32, seed: u32) -> image::RgbaImage {
        let mut img = image::RgbaImage::new(w, h);
        let fill_rect =
            |img: &mut image::RgbaImage, x0: u32, y0: u32, rw: u32, rh: u32, px: [u8; 4]| {
                for y in y0.min(h)..(y0 + rh).min(h) {
                    for x in x0.min(w)..(x0 + rw).min(w) {
                        img.put_pixel(x, y, image::Rgba(px));
                    }
                }
            };
        // Outer scanner bed border + warm aged paper with spine shadow gradient.
        let margin_x = w / 28;
        let margin_y = h / 22;
        let cx = (w as f32) * 0.494;
        for y in 0..h {
            for x in 0..w {
                let in_paper =
                    x >= margin_x && x < w - margin_x && y >= margin_y && y < h - margin_y;
                if !in_paper {
                    img.put_pixel(x, y, image::Rgba([0xB4, 0xAE, 0xA2, 0xFF]));
                    continue;
                }
                let dist_spine = ((x as f32) - cx).abs();
                let gutter_shade = if dist_spine < (w as f32) * 0.065 {
                    let t = 1.0 - dist_spine / ((w as f32) * 0.065);
                    (t * t * 44.0) as u8
                } else {
                    0
                };
                let edge_x = (x - margin_x).min(w - margin_x - 1 - x);
                let edge_shade = if edge_x < 10 {
                    (10 - edge_x) as u8 * 2
                } else {
                    0
                };
                let shade = gutter_shade.saturating_add(edge_shade);
                img.put_pixel(
                    x,
                    y,
                    image::Rgba([
                        0xEEu8.saturating_sub(shade),
                        0xE8u8.saturating_sub(shade),
                        0xDAu8.saturating_sub(shade),
                        0xFF,
                    ]),
                );
            }
        }
        let ink = [0x3B, 0x39, 0x35, 0xFF];
        let faint = [0x78, 0x73, 0x69, 0xFF];
        let line_h = (h / 56).max(3);
        let line_step = (h / 26).max(6);
        for side in 0..2u32 {
            let page_l = if side == 0 {
                margin_x + w / 16
            } else {
                (cx as u32) + w / 18
            };
            let text_w = (w / 2).saturating_sub(w / 7);
            // Running header + rule
            fill_rect(
                &mut img,
                page_l + text_w / 4,
                margin_y + h / 16,
                text_w / 2,
                line_h.max(2),
                faint,
            );
            fill_rect(&mut img, page_l, margin_y + h / 11, text_w, 1, faint);
            // Chapter bar on page 1 left
            let start_row = if side == 0 && seed.is_multiple_of(3) {
                fill_rect(
                    &mut img,
                    page_l,
                    margin_y + h / 7,
                    (text_w * 3) / 5,
                    (line_h * 2).max(5),
                    ink,
                );
                3
            } else {
                0
            };
            for row in start_row..18u32 {
                let y = margin_y + h / 8 + row * line_step;
                if y + line_h >= h - margin_y - h / 11 {
                    break;
                }
                let para_break = (row + seed + side * 3) % 7 == 6;
                let indent = if (row + seed + side * 3).is_multiple_of(7) {
                    text_w / 12
                } else {
                    0
                };
                let rw = if para_break {
                    (text_w * 5) / 8
                } else {
                    let jitter = (row * 17 + seed * 13 + side * 7) % 9;
                    text_w.saturating_sub(indent + (text_w * jitter) / 90)
                };
                fill_rect(&mut img, page_l + indent, y, rw, line_h, ink);
            }
            // Page folio mark
            fill_rect(
                &mut img,
                page_l + text_w / 2 - (w / 60).max(4),
                h - margin_y - h / 14,
                (w / 30).max(8),
                line_h.max(2),
                faint,
            );
        }
        img
    }

    /// Draws one crisp cleaned B&W half-page matching the synthetic spread.
    fn synthetic_cleaned_half(w: u32, h: u32, side: u32, seed: u32) -> image::RgbaImage {
        let mut img = image::RgbaImage::from_pixel(w, h, image::Rgba([0xFF, 0xFF, 0xFF, 0xFF]));
        let fill_rect =
            |img: &mut image::RgbaImage, x0: u32, y0: u32, rw: u32, rh: u32, px: [u8; 4]| {
                for y in y0.min(h)..(y0 + rh).min(h) {
                    for x in x0.min(w)..(x0 + rw).min(w) {
                        img.put_pixel(x, y, image::Rgba(px));
                    }
                }
            };
        let pad_x = w / 8;
        let pad_y = h / 10;
        let text_w = w.saturating_sub(pad_x * 2);
        let ink = [0x14, 0x14, 0x16, 0xFF];
        let rule = [0x60, 0x60, 0x66, 0xFF];
        let line_h = (h / 54).max(3);
        let line_step = (h / 25).max(7);
        // Header + crisp rule
        fill_rect(
            &mut img,
            pad_x + text_w / 4,
            pad_y - h / 24,
            text_w / 2,
            line_h.max(2),
            rule,
        );
        fill_rect(&mut img, pad_x, pad_y - h / 48, text_w, 1, rule);
        let start_row = if side == 0 && seed.is_multiple_of(3) {
            fill_rect(
                &mut img,
                pad_x,
                pad_y + h / 32,
                (text_w * 3) / 5,
                (line_h * 2).max(6),
                ink,
            );
            3
        } else {
            0
        };
        for row in start_row..18u32 {
            let y = pad_y + h / 28 + row * line_step;
            if y + line_h >= h - pad_y {
                break;
            }
            let para_break = (row + seed + side * 3) % 7 == 6;
            let indent = if (row + seed + side * 3).is_multiple_of(7) {
                text_w / 12
            } else {
                0
            };
            let rw = if para_break {
                (text_w * 5) / 8
            } else {
                let jitter = (row * 17 + seed * 13 + side * 7) % 9;
                text_w.saturating_sub(indent + (text_w * jitter) / 90)
            };
            fill_rect(&mut img, pad_x + indent, y, rw, line_h, ink);
        }
        fill_rect(
            &mut img,
            pad_x + text_w / 2 - (w / 32).max(4),
            h - pad_y + h / 36,
            (w / 16).max(8),
            line_h.max(2),
            rule,
        );
        img
    }

    struct ScanShotHost {
        chrome: Entity<ChromeViewerHost>,
        toasts: Entity<ToastHost>,
    }

    impl Render for ScanShotHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .relative()
                .size_full()
                .child(self.chrome.clone())
                .child(self.toasts.clone())
        }
    }

    let tmp_dir = crate::store::testing::scratch("scan-one-row-shots");
    let pdf_path = tmp_dir.join("book-scans.pdf");
    std::fs::write(&pdf_path, b"%PDF-1.4\n").unwrap();
    let grant = Grant::acquire(pdf_path.clone()).unwrap();

    let total_pages: usize = 158;
    let spread_orig = synthetic_original_spread(840, 580, 0);
    let spread_left = synthetic_cleaned_half(400, 560, 0, 0);
    let spread_right = synthetic_cleaned_half(400, 560, 1, 0);

    let orig_render = preview::image_of(spread_orig.clone(), 0);
    let left_render = preview::image_of(spread_left, 0);
    let right_render = preview::image_of(spread_right, 0);

    let make_records = |options: &Options, generation: u64| {
        Records::for_test(
            &tmp_dir,
            basis(generation),
            options.detection_signature(),
            (1..=total_pages as u32)
                .map(|page| PageRecord {
                    page,
                    layout: Layout::Spread,
                    confidence: if page == 4 || page == 19 { 0.35 } else { 0.96 },
                    recommended: Some(OutputMode::Bw),
                    reason: None,
                    rotation: 0,
                    content: Default::default(),
                    cut: Some(0.5),
                    conflict: false,
                    cohort_conflict: None,
                    decision_basis: None,
                    text_axis_sideways: false,
                    suggested_keep_half: None,
                    alternate_view: false,
                })
                .collect(),
        )
        .with_matched_size_review(
            options,
            crate::scan::job::MatchedSizeReview {
                settled: true,
                target_width_points: Some(400.0),
                target_height_points: Some(560.0),
                ..Default::default()
            },
        )
    };

    let make_rendered = |options: &Options, generation: u64, records_ptr: usize| {
        Arc::new(Rendered {
            source: None,
            key: Key {
                page: 1,
                settings: options.engine_settings().to_string(),
                records: records_ptr,
                generation,
            },
            original: orig_render.clone(),
            turned: (840, 580),
            rotation: 0,
            outputs: vec![
                Shown {
                    half: Half::Left,
                    image: left_render.clone(),
                    canvas_size: (400.0, 560.0),
                    mode: OutputMode::Bw,
                    region: Area {
                        x: 0.04,
                        y: 0.04,
                        w: 0.44,
                        h: 0.92,
                    },
                    content: Some(Area {
                        x: 0.08,
                        y: 0.08,
                        w: 0.38,
                        h: 0.84,
                    }),
                    canvas_content: Area {
                        x: 0.12,
                        y: 0.10,
                        w: 0.76,
                        h: 0.80,
                    },
                    fold_clip: (0.0, 0.0),
                    margin_geometry: None,
                },
                Shown {
                    half: Half::Right,
                    image: right_render.clone(),
                    canvas_size: (400.0, 560.0),
                    mode: OutputMode::Bw,
                    region: Area {
                        x: 0.51,
                        y: 0.04,
                        w: 0.45,
                        h: 0.92,
                    },
                    content: Some(Area {
                        x: 0.54,
                        y: 0.08,
                        w: 0.38,
                        h: 0.84,
                    }),
                    canvas_content: Area {
                        x: 0.12,
                        y: 0.10,
                        w: 0.76,
                        h: 0.80,
                    },
                    fold_clip: (0.0, 0.0),
                    margin_geometry: None,
                },
            ],
            detected: true,
            layout_known: true,
            layout: (
                options.layout_mode,
                options.page(1).layout_override,
                options.page(1).manual_split,
            ),
        })
    };

    for (dark, theme_tag) in [(false, "light"), (true, "dark")] {
        let mut cx = HeadlessAppContext::with_platform(
            crate::field::test_text_system(),
            Arc::new(crate::ui::Assets),
            gpui_platform::current_headless_renderer,
        );
        cx.update(|cx| {
            install_app(None, None, cx);
            crate::field::install(cx);
            cx.update_global::<Settings, _>(|settings, _| {
                settings.active.dark = dark;
            });
            cx.set_reduce_motion(true);
        });

        let open_shot_window = |cx: &mut HeadlessAppContext, w: f32, h: f32| {
            let mut viewer_slot = None;
            let mut toasts_slot = None;
            let window = cx
                .open_window(size(px(w), px(h)), |window, cx| {
                    let shared = cx.new(|cx| {
                        SharedDocument::new(
                            PathBuf::from("book-scans.pdf"),
                            "rev-shot".into(),
                            None,
                            cx,
                        )
                    });
                    let viewer = cx.new(|cx| {
                        let mut v = test_tab("scan-shot", shared, &grant, window, cx);
                        let doc = v.document.as_mut().unwrap();
                        doc.pages = vec![
                            crate::layout::PageBox {
                                view_box: [0.0, 0.0, 840.0, 580.0],
                                rotation: 0,
                                user_unit: 1.0,
                            };
                            total_pages
                        ];
                        doc.pages_generation = doc.pages_generation.wrapping_add(1);
                        v.toggle_scan(window, cx);
                        v
                    });
                    let chrome = cx.new(|cx| ChromeViewerHost::new(viewer.clone(), window, cx));
                    let toasts = ToastHost::new(
                        ToastLabels {
                            dismiss: "Close".into(),
                            dismiss_all: "Dismiss all".into(),
                            details: "Details".into(),
                            copy: "Copy".into(),
                            copied: "Copied".into(),
                        },
                        cx,
                    );
                    viewer_slot = Some(viewer);
                    toasts_slot = Some(toasts.clone());
                    cx.new(|_| ScanShotHost { chrome, toasts })
                })
                .unwrap();
            let window: gpui::AnyWindowHandle = window.into();
            cx.simulate_window_scale_factor_change(window, 2.0);
            (window, viewer_slot.unwrap(), toasts_slot.unwrap())
        };

        let draw_and_fill_rail = |cx: &mut HeadlessAppContext,
                                  window: gpui::AnyWindowHandle,
                                  viewer: &Entity<Viewer>| {
            let mut seq = 1000u64;
            for _ in 0..3 {
                cx.update(|cx| viewer.update(cx, |_, cx| cx.notify()));
                cx.run_until_parked();
                cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
                cx.update(|cx| {
                    viewer.update(cx, |v, cx| {
                        let Some(doc) = v.document.as_mut() else {
                            return;
                        };
                        let mut uploaded_any = false;
                        while let Some(key) = doc.tiles.next_rail_request(seq, &v.ledger) {
                            let _ = doc.tiles.delivered(seq, true, &mut v.ledger);
                            seq += 1;
                            let rgba = if key.page == 1 {
                                spread_orig.clone()
                            } else {
                                synthetic_original_spread(320, 220, key.page)
                            };
                            let pic = preview::image_of(rgba, 0);
                            doc.tiles.uploaded(&key, pic, &mut v.ledger);
                            doc.tiles.painted(&key, &mut v.ledger);
                            uploaded_any = true;
                        }
                        if uploaded_any {
                            cx.notify();
                        }
                    });
                });
            }
            cx.run_until_parked();
            cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        };

        let save_shot = |cx: &mut HeadlessAppContext,
                         window: gpui::AnyWindowHandle,
                         viewer: &Entity<Viewer>,
                         name: &str| {
            draw_and_fill_rail(cx, window, viewer);
            let img = cx.capture_screenshot(window).unwrap();
            img.save(out_dir.join(format!("scan-one-row-{name}-{theme_tag}.png")))
                .unwrap();
        };

        // Main 1280x800 (@2x = 2560x1600) window
        let (window, viewer, toasts) = open_shot_window(&mut cx, 1280., 800.);

        // 1. just-opened: stand-in Original shown immediately, switch on Original, checking just started.
        cx.update(|cx| {
            let shared = viewer.read(cx).shared().unwrap().clone();
            shared.update(cx, |doc, cx| {
                let generation = doc.generation;
                let serial = doc.scan.begin(basis(generation), total_pages as u32).serial;
                doc.scan.progress(serial, 1, total_pages as u32);
                cx.notify();
            });
        });
        save_shot(&mut cx, window, &viewer, "just-opened");

        // 2. checking: 64 of 158 pages checked, edge bar filled ~40%, switch on Original.
        cx.update(|cx| {
            let shared = viewer.read(cx).shared().unwrap().clone();
            shared.update(cx, |doc, cx| {
                let serial = doc.scan.detecting.as_ref().unwrap().serial;
                doc.scan.progress(serial, 64, total_pages as u32);
                cx.notify();
            });
        });
        save_shot(&mut cx, window, &viewer, "checking");

        // 3. checked: all 158 pages checked -> "158 scans become 316 pages", auto-switched to Cleaned spread.
        cx.update(|cx| {
            let shared = viewer.read(cx).shared().unwrap().clone();
            let (options, generation, rec_ver) = shared.update(cx, |doc, cx| {
                let generation = doc.generation;
                let serial = doc.scan.detecting.as_ref().unwrap().serial;
                let recs = make_records(&doc.scan.options, generation);
                assert!(doc.scan.settle(serial, Ok(recs)));
                cx.notify();
                let rec_ptr = doc
                    .scan
                    .current(generation)
                    .map_or(0, |r| Arc::as_ptr(r) as usize);
                (doc.scan.options.clone(), generation, rec_ptr)
            });
            viewer.update(cx, |v, cx| {
                v.scan
                    .set_shown_rendered(make_rendered(&options, generation, rec_ver));
                cx.notify();
            });
        });
        save_shot(&mut cx, window, &viewer, "checked");

        let capture_only = |cx: &mut HeadlessAppContext,
                            window: gpui::AnyWindowHandle,
                            viewer: &Entity<Viewer>,
                            name: &str| {
            cx.update(|cx| viewer.update(cx, |_, cx| cx.notify()));
            cx.run_until_parked();
            cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
            let img = cx.capture_screenshot(window).unwrap();
            img.save(out_dir.join(format!("scan-one-row-{name}-{theme_tag}.png")))
                .unwrap();
        };

        // 4. all-pages: checked All pages workspace.
        save_shot(&mut cx, window, &viewer, "all-pages");

        // 4b. menu-doc-output: All pages Output dropdown open (left check mark, wrapped rows).
        cx.update_window(window, |_, window, cx| {
            let select = viewer
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .doc_output
                .clone();
            select.update(cx, |s, cx| s.open(window, cx));
        })
        .unwrap();
        capture_only(&mut cx, window, &viewer, "menu-doc-output");
        cx.update_window(window, |_, window, cx| {
            let select = viewer
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .doc_output
                .clone();
            select.update(cx, |s, cx| s.close(false, window, cx));
        })
        .unwrap();

        // 5. pressed: primary button slot holds Stop, middle shows running progress, edge progress bar active.
        cx.update(|cx| {
            let shared = viewer.read(cx).shared().unwrap().clone();
            shared.update(cx, |doc, cx| {
                let opts = doc.scan.options.clone();
                let run = doc.scan.begin_run((1..=total_pages as u32).collect(), opts);
                let serial = run.serial;
                doc.scan.run_progress(
                    serial,
                    &crate::engine::Progress {
                        completed: 52,
                        total: total_pages as u32,
                        phase: Some("converting".into()),
                        page: Some(52),
                        input: None,
                        pages: None,
                    },
                );
                cx.notify();
            });
        });
        save_shot(&mut cx, window, &viewer, "pressed");

        // 6. finished: run complete, bar returned cleanly to Clean up 158 pages + real completion toast.
        cx.update(|cx| {
            let shared = viewer.read(cx).shared().unwrap().clone();
            shared.update(cx, |doc, cx| {
                let serial = doc.scan.run.as_ref().unwrap().serial;
                let summary = Summary {
                    input_pages: total_pages as u32,
                    output_pages: (total_pages * 2) as u32,
                    spreads_split: total_pages as u32,
                    ..Summary::default()
                };
                assert!(doc.scan.end_run(serial, RunEnd::Opened(summary.clone())));
                doc.scan.made = Some(summary);
                doc.scan.made_partial = false;
                cx.notify();
            });
            let toast = viewer
                .read(cx)
                .scan_toast("scan-shot", &viewer, cx)
                .expect("completion toast");
            toasts.update(cx, |host, cx| {
                host.sync_group("viewer", vec![toast], cx);
            });
        });
        save_shot(&mut cx, window, &viewer, "finished");

        // Clear completion toast before panel & menu captures.
        cx.update(|cx| {
            toasts.update(cx, |host, cx| host.sync_group("viewer", vec![], cx));
        });

        // 7. page-tab: Page 1 tab unmodified ("Same as all pages", helper line, Advanced, Use These Settings For).
        cx.update(|cx| {
            viewer.update(cx, |v, cx| {
                v.scan.settings_tab = SettingsTab::Page;
                cx.notify();
            });
        });
        save_shot(&mut cx, window, &viewer, "page-tab");

        // 8. menu-output: Page Output dropdown open (left check mark, Same as all pages + second line).
        draw_and_fill_rail(&mut cx, window, &viewer);
        cx.update_window(window, |_, window, cx| {
            let select = viewer
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .page_output
                .clone();
            select.update(cx, |s, cx| s.open(window, cx));
        })
        .unwrap();
        capture_only(&mut cx, window, &viewer, "menu-output");
        cx.update_window(window, |_, window, cx| {
            let select = viewer
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .page_output
                .clone();
            select.update(cx, |s, cx| s.close(false, window, cx));
        })
        .unwrap();

        // 8b. menu-layout: Page Layout dropdown open (left check mark, Same as all pages).
        draw_and_fill_rail(&mut cx, window, &viewer);
        cx.update_window(window, |_, window, cx| {
            let select = viewer
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .page_layout
                .clone();
            select.update(cx, |s, cx| s.open(window, cx));
        })
        .unwrap();
        capture_only(&mut cx, window, &viewer, "menu-layout");
        cx.update_window(window, |_, window, cx| {
            let select = viewer
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .page_layout
                .clone();
            select.update(cx, |s, cx| s.close(false, window, cx));
        })
        .unwrap();

        // 9. menu-use-for: "Use These Settings For" menu open (no heading, 3 items when 1 page selected).
        draw_and_fill_rail(&mut cx, window, &viewer);
        cx.update_window(window, |_, window, cx| {
            viewer.update(cx, |v, cx| v.scan_open_apply_scope_menu(window, cx));
        })
        .unwrap();
        capture_only(&mut cx, window, &viewer, "menu-use-for");
        cx.update_window(window, |_, window, cx| {
            let menu = viewer
                .read(cx)
                .scan
                .controls_ui
                .as_ref()
                .unwrap()
                .apply_scope_menu
                .clone();
            menu.update(cx, |m, cx| m.close(window, cx));
        })
        .unwrap();

        // 10. page-changed: Page 1 changed by hand (divider + margins) -> quiet banner + Reset Page,
        //     rail says "Spread · B&W · Changed", Divider / Moved by hand + Find Automatically (no %, no dots).
        cx.update(|cx| {
            viewer.update(cx, |v, cx| {
                v.scan_edit(
                    |o| {
                        o.edit_page(1, |p| {
                            p.manual_split = Some(Split {
                                x_normalized: 0.494,
                                rotation_degrees: 0,
                            });
                            p.margins_mm = Some(Margins::all(14.0));
                        });
                    },
                    cx,
                );
            });
            let shared = viewer.read(cx).shared().unwrap().clone();
            let (opts, generation, rec_ver) = shared.update(cx, |doc, cx| {
                let generation = doc.generation;
                let serial = doc.scan.begin(basis(generation), total_pages as u32).serial;
                let recs = make_records(&doc.scan.options, generation);
                assert!(doc.scan.settle(serial, Ok(recs)));
                cx.notify();
                let rec_ptr = doc
                    .scan
                    .current(generation)
                    .map_or(0, |r| Arc::as_ptr(r) as usize);
                (doc.scan.options.clone(), generation, rec_ptr)
            });
            viewer.update(cx, |v, cx| {
                v.scan
                    .set_shown_rendered(make_rendered(&opts, generation, rec_ver));
                v.scan.preview_view_mode = PreviewViewMode::Cleaned;
                cx.notify();
            });
        });
        save_shot(&mut cx, window, &viewer, "page-changed");

        // 11. narrow: narrow / split-pane window (580x760 @2x = 1160x1520).
        let (narrow_win, narrow_viewer, _) = open_shot_window(&mut cx, 580., 760.);
        cx.update(|cx| {
            let shared = narrow_viewer.read(cx).shared().unwrap().clone();
            let (options, generation, rec_ver) = shared.update(cx, |doc, cx| {
                let generation = doc.generation;
                let serial = doc.scan.begin(basis(generation), total_pages as u32).serial;
                let recs = make_records(&doc.scan.options, generation);
                assert!(doc.scan.settle(serial, Ok(recs)));
                cx.notify();
                let rec_ptr = doc
                    .scan
                    .current(generation)
                    .map_or(0, |r| Arc::as_ptr(r) as usize);
                (doc.scan.options.clone(), generation, rec_ptr)
            });
            narrow_viewer.update(cx, |v, cx| {
                v.scan
                    .set_shown_rendered(make_rendered(&options, generation, rec_ver));
                cx.notify();
            });
        });
        save_shot(&mut cx, narrow_win, &narrow_viewer, "narrow");

        // 12. selected-scope: 2 spreads selected -> primary says "Clean up 2 selected pages",
        //     middle says "2 scans become 4 pages" (never the whole book's count).
        cx.update(|cx| {
            viewer.update(cx, |v, cx| {
                v.scan.selected.replace(BTreeSet::from([2, 4]));
                v.scan.page = 2;
                v.scan.settings_tab = SettingsTab::Document;
                cx.notify();
            });
        });
        save_shot(&mut cx, window, &viewer, "selected-scope");

        // 13. narrow-view-menu: 380px narrow bar showing compact Original/Cleaned control with
        //     popover open showing both Original and Cleaned (left check mark).
        let (tight_win, tight_viewer, _) = open_shot_window(&mut cx, 380., 760.);
        cx.update(|cx| {
            let shared = tight_viewer.read(cx).shared().unwrap().clone();
            let (options, generation, rec_ver) = shared.update(cx, |doc, cx| {
                let generation = doc.generation;
                let serial = doc.scan.begin(basis(generation), total_pages as u32).serial;
                let recs = make_records(&doc.scan.options, generation);
                assert!(doc.scan.settle(serial, Ok(recs)));
                cx.notify();
                let rec_ptr = doc
                    .scan
                    .current(generation)
                    .map_or(0, |r| Arc::as_ptr(r) as usize);
                (doc.scan.options.clone(), generation, rec_ptr)
            });
            tight_viewer.update(cx, |v, cx| {
                v.scan
                    .set_shown_rendered(make_rendered(&options, generation, rec_ver));
                cx.notify();
            });
        });
        draw_and_fill_rail(&mut cx, tight_win, &tight_viewer);
        cx.update_window(tight_win, |_, window, cx| {
            let pop = tight_viewer
                .read(cx)
                .scan
                .toolbar_view_popover
                .clone()
                .expect("compact view popover at 380px");
            pop.update(cx, |p, cx| p.open(window, cx));
        })
        .unwrap();
        capture_only(&mut cx, tight_win, &tight_viewer, "narrow-view-menu");
        cx.update_window(tight_win, |_, window, cx| {
            if let Some(pop) = tight_viewer.read(cx).scan.toolbar_view_popover.clone() {
                pop.update(cx, |p, cx| p.close(false, window, cx));
            }
        })
        .unwrap();

        // 14. narrow-error-open: 380px narrow bar with CheckFailed -> compact warning trigger
        //     and popover open with full error text + Retry button.
        cx.update(|cx| {
            let shared = tight_viewer.read(cx).shared().unwrap().clone();
            shared.update(cx, |doc, cx| {
                let generation = doc.generation;
                let serial = doc.scan.begin(basis(generation), total_pages as u32).serial;
                assert!(doc.scan.settle(serial, Err(Ended::Failed("engine".into()))));
                cx.notify();
            });
        });
        draw_and_fill_rail(&mut cx, tight_win, &tight_viewer);
        cx.update_window(tight_win, |_, window, cx| {
            let pop = tight_viewer
                .read(cx)
                .scan
                .toolbar_error_popover
                .clone()
                .expect("compact error popover at 380px");
            pop.update(cx, |p, cx| p.open(window, cx));
        })
        .unwrap();
        capture_only(&mut cx, tight_win, &tight_viewer, "narrow-error-open");
    }

    let _ = std::fs::remove_dir_all(tmp_dir);
}

#[gpui::test]
fn top_row_caches_text_shaping_across_frames_and_resizes(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-shape-cache", 12, cx);
    let shape_calls =
        |cx: &mut VisualTestContext| cx.read(|cx| view.read(cx).scan.toolbar_cache.shape_calls());
    let initial = shape_calls(cx);
    assert_eq!(initial, 6, "first frame shapes the six top-row labels once");

    // Repeated frames, Original <-> Cleaned switches, and single-page navigation must not re-shape.
    for page in 1..=6 {
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.scan_page_to(page, cx);
                v.scan.preview_view_mode = if page % 2 == 0 {
                    PreviewViewMode::Cleaned
                } else {
                    PreviewViewMode::Original
                };
                cx.notify();
            });
        });
        draw(cx);
    }
    assert_eq!(
        shape_calls(cx),
        initial,
        "repeated frames and paging must reuse cached text widths"
    );

    // Resizing the window across wide, medium, and narrow widths must not call shape_line again,
    // while still dropping and restoring the middle status and title accurately.
    for width in [960., 760., 560., 1280.] {
        cx.simulate_resize(gpui::size(px(width), px(760.)));
        draw(cx);
    }
    assert_eq!(
        shape_calls(cx),
        initial,
        "window resizes must reuse cached text widths without calling shape_line"
    );

    // Changing to a multi-page selection shapes ONLY the new primary button label (+1, not +6).
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.scan.selected.replace(BTreeSet::from([2, 3, 5]));
            cx.notify();
        });
    });
    draw(cx);
    let after_scope = shape_calls(cx);
    assert_eq!(
        after_scope,
        initial + 1,
        "scope change must re-shape only the primary button label"
    );
    draw(cx);
    assert_eq!(shape_calls(cx), after_scope);

    // Switching language invalidates and shapes once for the new locale, then caches again.
    cx.update(|window, cx| {
        cx.global_mut::<Settings>().active.strings =
            crate::shell::catalog::Strings::new(crate::shell::catalog::language("de"));
        window.refresh();
    });
    draw(cx);
    let after_lang = shape_calls(cx);
    assert_eq!(after_lang, after_scope + 6);
    for _ in 0..4 {
        draw(cx);
    }
    assert_eq!(
        shape_calls(cx),
        after_lang,
        "subsequent frames in the new language must not re-shape"
    );

    // Switching UI scale invalidates once, then caches again.
    cx.update(|window, cx| {
        cx.global_mut::<Settings>()
            .active
            .set_scale_override_for_test(Some(1.25));
        window.refresh();
    });
    draw(cx);
    let after_scale = shape_calls(cx);
    assert_eq!(after_scale, after_lang + 6);
    draw(cx);
    assert_eq!(shape_calls(cx), after_scale);
    cx.update(|_, cx| {
        cx.global_mut::<Settings>()
            .active
            .set_scale_override_for_test(None);
    });

    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn top_row_does_not_walk_pages_on_repeated_frames_or_single_page_navigation(
    cx: &mut TestAppContext,
) {
    let total_pages: usize = 500;
    let (dir, view, cx) = open("foot-walk-cache", total_pages, cx);

    // Settle detection with 250 spreads (500 outputs) + 250 singles (250 outputs) = 750 pages,
    // and 2 low-confidence pages worth a look.
    cx.update(|_, cx| {
        let shared = view.read(cx).shared().unwrap().clone();
        shared.update(cx, |doc, cx| {
            let generation = doc.generation;
            let basis = Basis {
                input: dir.join("walk.pdf"),
                generation,
                file_revision: None,
                copy_of: None,
            };
            let detection = doc.scan.options.detection_signature();
            let pages: Vec<PageRecord> = (1..=total_pages as u32)
                .map(|page| {
                    let mut rec = record(page, matches!(page, 10 | 20));
                    rec.layout = if page % 2 == 1 {
                        Layout::Spread
                    } else {
                        Layout::Single
                    };
                    rec
                })
                .collect();
            let serial = doc.scan.begin(basis.clone(), total_pages as u32).serial;
            assert!(
                doc.scan
                    .settle(serial, Ok(Records::for_test(&dir, basis, detection, pages)))
            );
            cx.notify();
        });
    });
    draw(cx);

    let counts = |cx: &mut VisualTestContext| {
        cx.read(|cx| {
            let cache = &view.read(cx).scan.toolbar_cache;
            (
                cache.doc_summary_walks,
                cache.scope_walks,
                cache.preview_plan_rebuilds,
            )
        })
    };
    let (_, scope_walks_after_settle, _) = counts(cx);
    assert_eq!(scope_walks_after_settle, 0);
    assert_eq!(
        cx.read(|cx| view.read(cx).scan_exact_output_counts(cx)),
        Some((500, 750))
    );

    // Recording the same settled matched-size review repeatedly must not raise Review::revision
    // or force another doc walk / preview plan rebuild.
    let size_review = crate::scan::job::MatchedSizeReview {
        settled: true,
        target_width_points: Some(400.0),
        target_height_points: Some(560.0),
        ..Default::default()
    };
    scan(&view, cx, |review, generation| {
        let sig = crate::scan::job::matched_size_signature(&review.options);
        assert!(review.record_matched_size_review(generation, sig, size_review.clone()));
    });
    let rev_settled = review(&view, cx, Review::state_revision);
    let after_first_size = counts(cx);
    for _ in 0..5 {
        scan(&view, cx, |review, generation| {
            let sig = crate::scan::job::matched_size_signature(&review.options);
            assert!(!review.record_matched_size_review(generation, sig, size_review.clone()));
        });
    }
    assert_eq!(
        review(&view, cx, Review::state_revision),
        rev_settled,
        "unchanged matched-size review must not bump Review::revision"
    );
    assert_eq!(
        counts(cx),
        after_first_size,
        "unchanged matched-size review must not rebuild doc summary or preview plan"
    );
    let walks_after_settle = after_first_size.0;
    let plan_rebuilds_after_settle = after_first_size.2;

    // Ten repeated frames with paging, Original <-> Cleaned toggles, zone toggles, and resizes
    // must trigger ZERO document page walks, ZERO scope walks, and ZERO preview plan rebuilds.
    for step in 0..10u32 {
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.scan_page_to(step + 1, cx);
                v.scan.preview_view_mode = if step % 2 == 0 {
                    PreviewViewMode::Cleaned
                } else {
                    PreviewViewMode::Original
                };
                cx.notify();
            });
        });
        cx.simulate_resize(gpui::size(px(1100. + (step as f32) * 15.), px(780.)));
        draw(cx);
    }
    assert_eq!(
        counts(cx),
        (walks_after_settle, 0, plan_rebuilds_after_settle),
        "repeated frames, paging, and resizes must not walk pages or rebuild preview plan"
    );

    // Multi-selecting a subset walks ONLY the selected pages once and leaves doc_summary intact.
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.scan.selected.replace(BTreeSet::from([3, 4, 5]));
            cx.notify();
        });
    });
    draw(cx);
    assert_eq!(
        counts(cx),
        (walks_after_settle, 1, plan_rebuilds_after_settle)
    );
    for _ in 0..5 {
        draw(cx);
    }
    assert_eq!(
        counts(cx),
        (walks_after_settle, 1, plan_rebuilds_after_settle),
        "repeated frames with multi-selection must not re-walk selected pages"
    );

    // Editing an option invalidates doc_summary once and updates exact counts immediately.
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.scan_edit(|o| o.edit_page(1, |p| p.excluded = true), cx);
        });
    });
    draw(cx);
    let (walks_after_edit, scope_after_edit, plan_after_edit) = counts(cx);
    assert_eq!(walks_after_edit, walks_after_settle + 1);
    assert_eq!(scope_after_edit, 2);
    assert_eq!(plan_after_edit, plan_rebuilds_after_settle + 1);
    assert_eq!(
        cx.read(|cx| view.read(cx).scan_exact_output_counts(cx)),
        Some((499, 748))
    );
    for _ in 0..5 {
        draw(cx);
    }
    assert_eq!(
        counts(cx),
        (walks_after_edit, scope_after_edit, plan_after_edit)
    );

    // Toggling skip_blank_pages invalidates once and hides exact count.
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.scan_edit(|o| o.skip_blank_pages = true, cx);
        });
    });
    draw(cx);
    assert_eq!(counts(cx).0, walks_after_edit + 1);
    assert_eq!(
        cx.read(|cx| view.read(cx).scan_exact_output_counts(cx)),
        None
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn narrow_toolbar_keeps_errors_announced_and_actions_reachable(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-narrow-error", PAGES, cx);
    cx.simulate_resize(size(px(460.), px(720.)));
    cx.simulate_accessibility_activation();
    draw(cx);

    // Detection failure at narrow width: assertive live alert stays active and compact warning
    // trigger opens a popover with Retry.
    check(&view, cx, 1);
    scan(&view, cx, |review, _| {
        let serial = review.detecting.as_ref().unwrap().serial;
        assert!(review.settle(serial, Err(Ended::Failed("engine".into()))));
    });
    assert!(shown(cx, "scan-check-failed"));
    assert!(shown(cx, "scan-error-trigger"));
    let bar = cx.debug_bounds("scan-toolbar").unwrap();
    let trigger = cx.debug_bounds("scan-error-trigger").unwrap();
    assert!(
        trigger.left() >= bar.left() && trigger.right() <= bar.right() + px(1.),
        "compact error trigger {trigger:?} must fit inside bar {bar:?}"
    );
    let nodes = cx.update(|window, _| crate::ui::a11y_nodes(window));
    let has_alert = |nodes: &serde_json::Map<String, serde_json::Value>, id: &str| {
        let needle = format!("Name(\"{id}\")");
        nodes.values().any(|node| {
            let aria = &node["aria"];
            let label = aria["label"].as_str().unwrap_or("");
            node["element_id"].as_str() == Some(needle.as_str())
                && aria["role"] == "Alert"
                && !label.is_empty()
                && aria["value"].as_str() == Some(label)
                && node.get("children").is_none()
        })
    };
    assert!(
        has_alert(&nodes, "scan-check-failed"),
        "narrow check failure must keep separate Alert node: {nodes:?}"
    );
    click(cx, "scan-error-trigger");
    assert!(shown(cx, "scan-error-popover-content"));
    assert!(shown(cx, "scan-retry"));
    click(cx, "scan-retry");
    assert!(!shown(cx, "scan-check-failed"));
    assert!(!shown(cx, "scan-error-trigger"));

    // Refused cleanup at narrow width: assertive live alert + popover with Dismiss.
    click(cx, "scan-cleanup");
    assert!(shown(cx, "scan-run-failed"));
    assert!(shown(cx, "scan-error-trigger"));
    let nodes = cx.update(|window, _| crate::ui::a11y_nodes(window));
    assert!(
        has_alert(&nodes, "scan-run-failed"),
        "narrow run failure must keep separate Alert node: {nodes:?}"
    );
    click(cx, "scan-error-trigger");
    assert!(shown(cx, "scan-error-popover-content"));
    assert!(shown(cx, "scan-dismiss-error"));
    click(cx, "scan-dismiss-error");
    assert!(!shown(cx, "scan-run-failed"));
    assert!(!shown(cx, "scan-error-trigger"));

    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn narrow_toolbar_keeps_original_cleaned_switch_reachable_and_working(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-narrow-switch", PAGES, cx);
    checked(&view, &dir, cx, &[]);
    preview(&view, cx);
    assert_eq!(
        cx.read(|cx| view.read(cx).scan.preview_view_mode),
        PreviewViewMode::Cleaned
    );

    // Resize to a tight split pane in German where the full segmented switch cannot fit beside
    // the translated primary button.
    cx.update(|window, cx| {
        cx.global_mut::<Settings>().active.strings =
            crate::shell::catalog::Strings::new(crate::shell::catalog::language("de"));
        window.refresh();
    });
    cx.simulate_resize(size(px(460.), px(720.)));
    cx.simulate_accessibility_activation();
    draw(cx);

    assert!(shown(cx, "scan-preview-comparison"));
    assert!(shown(cx, "scan-preview-view-compact"));
    let bar = cx.debug_bounds("scan-toolbar").unwrap();
    let cmp = cx.debug_bounds("scan-preview-comparison").unwrap();
    let btn = cx.debug_bounds("scan-cleanup").unwrap();
    assert!(
        cmp.left() >= bar.left()
            && cmp.right() <= btn.left()
            && btn.right() <= bar.right() + px(1.),
        "bar={bar:?} cmp={cmp:?} btn={btn:?}"
    );

    // Opening the compact switch popover exposes both Original and Cleaned with full accessible
    // names and switches back and forth without resizing.
    click(cx, "scan-preview-view-compact");
    assert!(shown(cx, "scan-preview-view-popover-content"));
    assert!(shown(cx, "scan-preview-view-mode-0"));
    assert!(shown(cx, "scan-preview-view-mode-1"));
    let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
    let orig_word = cx.read(|cx| {
        cx.global::<Settings>()
            .active
            .strings
            .text("scanCleanup.preview.original")
            .to_owned()
    });
    let cleaned_word = cx.read(|cx| {
        cx.global::<Settings>()
            .active
            .strings
            .text("scanCleanup.preview.cleaned")
            .to_owned()
    });
    assert!(tree.contains(&orig_word), "missing {orig_word} in popover");
    assert!(
        tree.contains(&cleaned_word),
        "missing {cleaned_word} in popover"
    );

    click(cx, "scan-preview-view-mode-0");
    assert_eq!(
        cx.read(|cx| view.read(cx).scan.preview_view_mode),
        PreviewViewMode::Original
    );
    assert!(!shown(cx, "scan-preview-view-popover-content"));

    click(cx, "scan-preview-view-compact");
    click(cx, "scan-preview-view-mode-1");
    assert_eq!(
        cx.read(|cx| view.read(cx).scan.preview_view_mode),
        PreviewViewMode::Cleaned
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn auto_switch_is_consumed_by_first_deliberate_act_and_blocked_during_gestures(
    cx: &mut TestAppContext,
) {
    type WorkspaceAct = fn(&Entity<Viewer>, &mut VisualTestContext);
    let cases: [(&str, WorkspaceAct); 13] = [
        ("page-turn", |view, cx| {
            cx.update(|_, cx| view.update(cx, |v, cx| v.scan_page_to(2, cx)));
            draw(cx);
        }),
        ("select-page", |view, cx| {
            cx.update(|_, cx| {
                view.update(cx, |v, cx| v.scan_select_page(2, Modifiers::none(), cx))
            });
            draw(cx);
        }),
        ("zoom", |view, cx| {
            cx.update(|_, cx| view.update(cx, |v, cx| v.scan_set_zoom(2.0, cx)));
            draw(cx);
        }),
        ("scroll-pan", |view, cx| {
            cx.update(|_, cx| {
                view.update(cx, |v, cx| {
                    v.scan_scroll(
                        &gpui::ScrollEvent {
                            position: gpui::point(px(400.), px(400.)),
                            delta: gpui::ScrollDelta::Pixels(gpui::point(px(20.), px(20.))),
                            modifiers: Modifiers::none(),
                            touch_phase: gpui::TouchPhase::Moved,
                            ..Default::default()
                        },
                        cx,
                    );
                });
            });
            draw(cx);
        }),
        ("rail-scroll", |view, cx| {
            cx.update(|_, cx| {
                view.update(cx, |v, cx| {
                    v.scroll_scan_rail_wheel(gpui::ScrollDelta::Pixels(gpui::point(
                        px(0.),
                        px(-40.),
                    )));
                    cx.notify();
                });
            });
            draw(cx);
        }),
        ("rail-scrollbar", |view, cx| {
            // Ensure the thumbnail rail overflows vertically so the scrollbar is active.
            cx.simulate_resize(size(px(1280.), px(320.)));
            draw(cx);
            let shown_rail = cx.read(|cx| view.read(cx).scan.rail.shown.unwrap());
            let bar = cx
                .read(|cx| view.read(cx).scan.rail.bar())
                .expect("rail scrollbar present when rail overflows");
            // Land cleanly inside the 8 px scrollbar strip, left of the 3 px sash reach.
            let hit = gpui::point(
                shown_rail.right() - px(6.),
                shown_rail.origin.y + px(bar.top as f32 + 4.),
            );
            cx.simulate_mouse_down(hit, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(hit, MouseButton::Left, Modifiers::none());
            draw(cx);
        }),
        ("sash-resize", |view, cx| {
            let before_w = cx.read(|cx| view.read(cx).scan.page_list_width);
            let rail = cx
                .read(|cx| view.read(cx).scan.rail.shown)
                .expect("thumbnail rail bounds");
            let start = gpui::point(rail.right() + px(2.), rail.center().y);
            let moved = gpui::point(start.x + px(24.), start.y);
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(moved, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(moved, MouseButton::Left, Modifiers::none());
            draw(cx);
            assert!(
                cx.read(|cx| view.read(cx).scan.page_list_width) > before_w,
                "sash drag must resize the page list"
            );
        }),
        ("compact-view-popover", |_, cx| {
            cx.simulate_resize(size(px(380.), px(720.)));
            draw(cx);
            click(cx, "scan-preview-view-compact");
            assert!(shown(cx, "scan-preview-view-popover-content"));
            // Close the popover before preview settles so we prove opening consumed auto-switch.
            cx.simulate_keystrokes("escape");
            draw(cx);
            assert!(!shown(cx, "scan-preview-view-popover-content"));
        }),
        ("settings-tab", |_, cx| {
            click(cx, "scan-settings-tabs-1");
        }),
        ("undo", |view, cx| {
            cx.update(|_, cx| view.update(cx, |v, cx| v.scan_step(false, cx)));
            draw(cx);
        }),
        ("hold-c", |_, cx| {
            cx.simulate_keystrokes("c");
            draw(cx);
        }),
        ("start-cleanup", |view, cx| {
            cx.update(|_, cx| view.update(cx, |v, cx| v.scan_start_run(None, cx)));
            draw(cx);
        }),
        ("redetect", |view, cx| {
            cx.update(|_, cx| view.update(cx, |v, cx| v.scan_toggle_detection(cx)));
            draw(cx);
        }),
    ];

    for (name, act) in cases {
        let (dir, view, cx) = open(&format!("foot-consume-{name}"), PAGES, cx);
        act(&view, cx);
        // Return to page 1 if the act navigated away so the settled preview matches page 1.
        cx.update(|_, cx| view.update(cx, |v, _| v.scan.page = 1));
        checked(&view, &dir, cx, &[]);
        preview(&view, cx);
        assert_eq!(
            cx.read(|cx| view.read(cx).scan.preview_view_mode),
            PreviewViewMode::Original,
            "deliberate act {name:?} must consume one-shot auto-switch"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // Active pointer gestures (pan, rail thumb drag, page-list sash, settings sash) and an open
    // compact Original/Cleaned popover block auto-switch even when one-shot permission remains.
    for gesture in [
        "pan-drag",
        "rail-thumb-drag",
        "page-list-sash",
        "settings-sash",
        "compact-view-popover",
    ] {
        let (dir, view, cx) = open(&format!("foot-gesture-{gesture}"), PAGES, cx);
        let window_id = cx.window_handle().window_id();
        if gesture == "compact-view-popover" {
            cx.simulate_resize(size(px(380.), px(720.)));
            draw(cx);
            cx.update(|window, cx| {
                let pop = view
                    .read(cx)
                    .scan
                    .toolbar_view_popover
                    .clone()
                    .expect("compact view popover created at 380 px");
                pop.update(cx, |p, cx| p.open(window, cx));
            });
            draw(cx);
        } else {
            cx.update(|_, cx| {
                let page_sash = view.read(cx).scan_page_list_sash_id();
                let settings_sash = view.read(cx).scan_settings_sash_id();
                match gesture {
                    "pan-drag" => view.update(cx, |v, _| {
                        v.scan.preview_ui.pan_drag = Some(preview::PanDrag {
                            start: gpui::point(px(300.), px(300.)),
                            start_pan: (0.0, 0.0),
                            start_slack: Default::default(),
                        });
                    }),
                    "rail-thumb-drag" => view.update(cx, |v, _| {
                        v.scan.rail.thumb_drag = Some(8.0);
                    }),
                    "page-list-sash" => {
                        crate::ui::Sash::set_dragging_for_test(
                            page_sash,
                            Some(220.0),
                            window_id,
                            cx,
                        );
                    }
                    "settings-sash" => {
                        crate::ui::Sash::set_dragging_for_test(
                            settings_sash,
                            Some(300.0),
                            window_id,
                            cx,
                        );
                    }
                    _ => unreachable!(),
                }
            });
        }
        checked(&view, &dir, cx, &[]);
        preview(&view, cx);
        assert_eq!(
            cx.read(|cx| view.read(cx).scan.preview_view_mode),
            PreviewViewMode::Original,
            "must never auto-switch while {gesture} is active"
        );
        cx.update(|_, cx| {
            let page_sash = view.read(cx).scan_page_list_sash_id();
            crate::ui::Sash::set_dragging_for_test(page_sash, None, window_id, cx);
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[gpui::test]
fn auto_switch_requires_exact_current_key_settled_matched_size_and_stays_original_on_failed_check(
    cx: &mut TestAppContext,
) {
    // 1. Stale preview (records == 0 after detection settled) must NOT auto-switch.
    let (dir1, view1, cx1) = open("foot-auto-stale-records", PAGES, cx);
    checked(&view1, &dir1, cx1, &[]);
    cx1.update(|_, cx| {
        view1.update(cx, |viewer, cx| {
            let generation = viewer.shared().unwrap().read(cx).generation;
            let picture = preview::image_of(image::RgbaImage::new(200, 300), 0);
            viewer.scan.set_shown_rendered(Arc::new(Rendered {
                source: None,
                key: Key {
                    page: 1,
                    settings: viewer.scan_options(cx).engine_settings().to_string(),
                    records: 0,
                    generation,
                },
                original: picture.clone(),
                turned: (200, 300),
                rotation: 0,
                outputs: vec![Shown {
                    half: Half::Full,
                    image: picture,
                    canvas_size: (200.0, 300.0),
                    mode: OutputMode::Bw,
                    region: Area {
                        x: 0.0,
                        y: 0.0,
                        w: 1.0,
                        h: 1.0,
                    },
                    content: None,
                    canvas_content: Area {
                        x: 0.0,
                        y: 0.0,
                        w: 1.0,
                        h: 1.0,
                    },
                    fold_clip: (0.0, 0.0),
                    margin_geometry: None,
                }],
                detected: true,
                layout_known: true,
                layout: Default::default(),
            }));
            cx.notify();
        });
    });
    draw(cx1);
    assert_eq!(
        cx1.read(|cx| view1.read(cx).scan.preview_view_mode),
        PreviewViewMode::Original,
        "preview with stale records ptr must not trigger auto-switch"
    );
    let _ = std::fs::remove_dir_all(dir1);

    // 2. Stale settings (another view changed options after preview rendered) must NOT auto-switch.
    let (dir2, view2, cx2) = open("foot-auto-stale-settings", PAGES, cx);
    let old_settings = cx2.read(|cx| {
        view2
            .read(cx)
            .scan_options(cx)
            .engine_settings()
            .to_string()
    });
    scan(&view2, cx2, |review, _| {
        review.edit(|o| o.margins_mm = Margins::all(16.0));
    });
    checked(&view2, &dir2, cx2, &[]);
    cx2.update(|_, cx| {
        view2.update(cx, |viewer, cx| {
            let shared = viewer.shared().unwrap().read(cx);
            let generation = shared.generation;
            let records_ptr = shared
                .scan
                .current(generation)
                .map_or(0, |r| Arc::as_ptr(r) as usize);
            let picture = preview::image_of(image::RgbaImage::new(200, 300), 0);
            viewer.scan.set_shown_rendered(Arc::new(Rendered {
                source: None,
                key: Key {
                    page: 1,
                    settings: old_settings.clone(),
                    records: records_ptr,
                    generation,
                },
                original: picture.clone(),
                turned: (200, 300),
                rotation: 0,
                outputs: vec![Shown {
                    half: Half::Full,
                    image: picture,
                    canvas_size: (200.0, 300.0),
                    mode: OutputMode::Bw,
                    region: Area {
                        x: 0.0,
                        y: 0.0,
                        w: 1.0,
                        h: 1.0,
                    },
                    content: None,
                    canvas_content: Area {
                        x: 0.0,
                        y: 0.0,
                        w: 1.0,
                        h: 1.0,
                    },
                    fold_clip: (0.0, 0.0),
                    margin_geometry: None,
                }],
                detected: true,
                layout_known: true,
                layout: Default::default(),
            }));
            cx.notify();
        });
    });
    draw(cx2);
    assert_eq!(
        cx2.read(|cx| view2.read(cx).scan.preview_view_mode),
        PreviewViewMode::Original,
        "preview with stale engine settings must not trigger auto-switch"
    );
    let _ = std::fs::remove_dir_all(dir2);

    // 3. match_page_size enabled WITHOUT a settled MatchedSizeReview for the current signature
    //    must stay on Original even if shown.detected == true; once settled, switches once.
    let (dir3, view3, cx3) = open("foot-auto-unsettled-size", PAGES, cx);
    check(&view3, cx3, PAGES as u32);
    scan(&view3, cx3, |review, generation| {
        let serial = review.detecting.as_ref().unwrap().serial;
        let recs_without_size = Records::for_test(
            &dir3,
            basis(generation),
            review.options.detection_signature(),
            (1..=PAGES as u32).map(|p| record(p, false)).collect(),
        );
        assert!(review.settle(serial, Ok(recs_without_size)));
    });
    preview(&view3, cx3);
    assert_eq!(
        cx3.read(|cx| view3.read(cx).scan.preview_view_mode),
        PreviewViewMode::Original,
        "must stay on Original until MatchedSizeReview settles for current signature"
    );
    scan(&view3, cx3, |review, generation| {
        let sig = crate::scan::job::matched_size_signature(&review.options);
        assert!(review.record_matched_size_review(
            generation,
            sig,
            crate::scan::job::MatchedSizeReview {
                settled: true,
                target_width_points: Some(400.0),
                target_height_points: Some(600.0),
                ..Default::default()
            },
        ));
    });
    assert_eq!(
        cx3.read(|cx| view3.read(cx).scan.preview_view_mode),
        PreviewViewMode::Cleaned,
        "once MatchedSizeReview settles, auto-switch transitions cleanly to Cleaned"
    );
    let _ = std::fs::remove_dir_all(dir3);

    // 4. After Ended::Failed, never auto-switch (even with match_page_size off and layout known).
    let (dir4, view4, cx4) = open("foot-auto-failed-check", PAGES, cx);
    scan(&view4, cx4, |review, generation| {
        review.edit(|o| {
            o.match_page_size = false;
            o.layout_mode = LayoutMode::ForceSingle;
        });
        let serial = review.begin(basis(generation), PAGES as u32).serial;
        assert!(review.settle(serial, Err(Ended::Failed("engine".into()))));
    });
    preview(&view4, cx4);
    assert_eq!(
        cx4.read(|cx| view4.read(cx).scan.preview_view_mode),
        PreviewViewMode::Original,
        "after a failed check, workspace must stay on Original"
    );
    let _ = std::fs::remove_dir_all(dir4);
}

#[gpui::test]
fn double_click_on_primary_does_not_stop_run_and_duplicate_start_is_silent(
    cx: &mut TestAppContext,
) {
    let (dir, view, cx) = open("foot-double-click-start", PAGES, cx);
    check(&view, cx, 2);
    editable(&view, cx);

    let pos = cx.debug_bounds("scan-cleanup").unwrap().center();
    // Click 1 starts/queues cleanup; Stop now occupies the exact same slot.
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: pos,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position: pos,
        modifiers: Modifiers::none(),
        click_count: 1,
    });
    draw(cx);
    assert!(review(&view, cx, Review::has_queued_run));
    assert!(shown(cx, "scan-stoprun"));

    // Click 2 (second half of a double-click) landing on Stop must NOT cancel the run.
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: pos,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position: pos,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    draw(cx);
    assert!(
        review(&view, cx, Review::has_queued_run),
        "second click of double-click must never stop the run just started"
    );

    // Duplicate start while running is a silent no-op (no refusal or error shown).
    cx.update(|_, cx| view.update(cx, |v, cx| v.scan_start_run(None, cx)));
    draw(cx);
    assert!(review(&view, cx, Review::has_queued_run));
    assert_eq!(cx.read(|cx| view.read(cx).scan.refused), None);
    assert!(!shown(cx, "scan-run-failed"));

    // A deliberate fresh single click (click_count == 1) on Stop DOES stop the run.
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: pos,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position: pos,
        modifiers: Modifiers::none(),
        click_count: 1,
    });
    draw(cx);
    assert!(!review(&view, cx, Review::has_queued_run));
    assert!(shown(cx, "scan-cleanup"));

    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn selected_pages_count_matches_chosen_scope_or_hides_when_unknown(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-selected-scope-count", PAGES, cx);
    cx.simulate_accessibility_activation();

    // Settle detection with all 6 pages as spreads (whole book: 6 scans become 12 pages).
    scan(&view, cx, |review, generation| {
        let serial = review.begin(basis(generation), PAGES as u32).serial;
        let recs = Records::for_test(
            &dir,
            basis(generation),
            review.options.detection_signature(),
            (1..=PAGES as u32)
                .map(|p| {
                    let mut r = record(p, false);
                    r.layout = Layout::Spread;
                    r
                })
                .collect(),
        )
        .with_matched_size_review(
            &review.options,
            crate::scan::job::MatchedSizeReview {
                settled: true,
                target_width_points: Some(400.0),
                target_height_points: Some(600.0),
                ..Default::default()
            },
        );
        assert!(review.settle(serial, Ok(recs)));
    });
    let tree_all = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
    assert!(
        tree_all.contains("6 scans become 12 pages"),
        "whole-book count missing: {tree_all}"
    );

    // Selecting 2 spreads must show "2 scans become 4 pages", never the whole book's count.
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.scan.selected.replace(BTreeSet::from([2, 4]));
            cx.notify();
        });
    });
    draw(cx);
    let tree_sel = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
    assert!(
        tree_sel.contains("2 scans become 4 pages"),
        "selected-scope count missing: {tree_sel}"
    );
    assert!(
        !tree_sel.contains("6 scans become 12 pages"),
        "whole-book count must not appear when subset is selected"
    );

    // Excluding one of the selected pages updates the subset count immediately.
    scan(&view, cx, |review, _| {
        review.edit(|o| o.edit_page(4, |p| p.excluded = true));
    });
    let tree_one = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
    assert!(
        tree_one.contains("1 scan becomes 2 pages") || tree_one.contains("1 scans become 2 pages"),
        "excluded selected page count missing: {tree_one}"
    );

    // Turning on skip_blank_pages hides the exact count.
    scan(&view, cx, |review, _| {
        review.edit(|o| o.skip_blank_pages = true);
    });
    assert!(!shown(cx, "scan-status"));

    // Turning skip_blank_pages back off without detection records (unknown layout) also hides it.
    scan(&view, cx, |review, _| {
        *review = Default::default();
    });
    assert!(!shown(cx, "scan-status"));

    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn retry_is_idempotent_and_dismiss_only_clears_its_own_failure(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-retry-dismiss-owner", PAGES, cx);

    // 1. Narrow popover Retry must NOT stop an active detection started before redraw.
    //    (Note: `simulate_click` calls `window.refresh()` + `run_until_parked()` on MouseDown,
    //    which would redraw before MouseUp; invoke the earlier frame's handler directly to test
    //    a genuine stale-frame press alongside the UI popover state.)
    cx.simulate_resize(size(px(460.), px(720.)));
    draw(cx);
    check(&view, cx, 1);
    scan(&view, cx, |review, _| {
        let serial = review.detecting.as_ref().unwrap().serial;
        assert!(review.settle(serial, Err(Ended::Failed("engine".into()))));
    });
    click(cx, "scan-error-trigger");
    assert!(shown(cx, "scan-retry"));

    // Linked pane starts a fresh check on the shared document before this pane redraws.
    let active_serial = cx.update(|_, cx| {
        let shared = view.read(cx).shared().unwrap().clone();
        shared.update(cx, |doc, _| {
            let generation = doc.generation;
            doc.scan.retry();
            let serial = doc.scan.begin(basis(generation), PAGES as u32).serial;
            doc.scan.progress(serial, 1, PAGES as u32);
            serial
        })
    });
    cx.update(|window, cx| {
        if let Some(pop) = view.read(cx).scan.toolbar_error_popover.clone() {
            pop.update(cx, |p, cx| p.close(false, window, cx));
        }
        view.update(cx, |v, cx| v.scan_retry_detection(cx));
    });
    draw(cx);
    assert!(
        review(&view, cx, |r| {
            r.detecting
                .as_ref()
                .is_some_and(|d| d.serial == active_serial && !d.stop.stopped())
        }),
        "stale compact Retry must never stop another pane's running check"
    );
    assert!(!shown(cx, "scan-error-popover-content"));

    // 2. Wide inline Retry is equally idempotent on an already-running check.
    cx.simulate_resize(size(px(1280.), px(800.)));
    draw(cx);
    scan(&view, cx, |review, _| {
        let serial = review.detecting.as_ref().unwrap().serial;
        assert!(review.settle(serial, Err(Ended::Failed("engine".into()))));
    });
    assert!(shown(cx, "scan-retry"));
    let second_serial = cx.update(|_, cx| {
        let shared = view.read(cx).shared().unwrap().clone();
        shared.update(cx, |doc, _| {
            let generation = doc.generation;
            doc.scan.retry();
            doc.scan.begin(basis(generation), PAGES as u32).serial
        })
    });
    cx.update(|_, cx| view.update(cx, |v, cx| v.scan_retry_detection(cx)));
    draw(cx);
    assert!(
        review(&view, cx, |r| {
            r.detecting
                .as_ref()
                .is_some_and(|d| d.serial == second_serial && !d.stop.stopped())
        }),
        "stale inline Retry must never stop another pane's running check"
    );

    // 3. Stale Dismiss from an earlier run failure cannot clear a newer run failure (even with
    //    the exact same error key).
    cx.simulate_resize(size(px(460.), px(720.)));
    draw(cx);
    scan(&view, cx, |review, _| {
        review.detecting = None;
        review.set_ran(RunEnd::Failed("scanCleanup.errors.io", None));
    });
    click(cx, "scan-error-trigger");
    assert!(shown(cx, "scan-dismiss-error"));
    let old_run_token = cx
        .update(|_, cx| view.update(cx, |v, cx| v.scan_displayed_failure_token_for_test(cx)))
        .expect("earlier frame displayed run failure token");

    // A later run fails with the same key before this popover redraws; invoke the earlier
    // frame's Dismiss token directly so no intermediate MouseDown redraw replaces it.
    cx.update(|_, cx| {
        let shared = view.read(cx).shared().unwrap().clone();
        shared.update(cx, |doc, _| {
            doc.scan
                .set_ran(RunEnd::Failed("scanCleanup.errors.io", None));
        });
    });
    cx.update(|window, cx| {
        if let Some(pop) = view.read(cx).scan.toolbar_error_popover.clone() {
            pop.update(cx, |p, cx| p.close(false, window, cx));
        }
        view.update(cx, |v, cx| v.scan_dismiss_failure(old_run_token, cx));
    });
    draw(cx);
    assert_eq!(
        review(&view, cx, |r| r.ran.clone()),
        Some(RunEnd::Failed("scanCleanup.errors.io", None)),
        "stale Dismiss must not clear a newer run's failure"
    );
    assert!(shown(cx, "scan-error-trigger"));

    // Dismissing the current failure DOES clear it.
    click(cx, "scan-error-trigger");
    click(cx, "scan-dismiss-error");
    assert_eq!(review(&view, cx, |r| r.ran.clone()), None);
    assert!(!shown(cx, "scan-error-trigger"));

    // 4. Stale Dismiss from an earlier refusal cannot clear a later refusal.
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.scan_set_refused(Some("scanCleanup.noDocument"));
            cx.notify();
        });
    });
    draw(cx);
    click(cx, "scan-error-trigger");
    assert!(shown(cx, "scan-dismiss-error"));
    let old_refused_token = cx
        .update(|_, cx| view.update(cx, |v, cx| v.scan_displayed_failure_token_for_test(cx)))
        .expect("earlier frame displayed refusal token");
    cx.update(|_, cx| {
        view.update(cx, |v, _| {
            v.scan_set_refused(Some("scanCleanup.noDocument"));
        });
    });
    cx.update(|window, cx| {
        if let Some(pop) = view.read(cx).scan.toolbar_error_popover.clone() {
            pop.update(cx, |p, cx| p.close(false, window, cx));
        }
        view.update(cx, |v, cx| v.scan_dismiss_failure(old_refused_token, cx));
    });
    draw(cx);
    assert_eq!(
        cx.read(|cx| view.read(cx).scan.refused),
        Some("scanCleanup.noDocument"),
        "stale Dismiss must not clear a later refusal"
    );
    click(cx, "scan-error-trigger");
    click(cx, "scan-dismiss-error");
    assert_eq!(cx.read(|cx| view.read(cx).scan.refused), None);

    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn clean_up_validates_displayed_scope_and_freezes_pages(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-scope-admission", PAGES, cx);
    check(&view, cx, 2);
    editable(&view, cx);

    // 1. Old whole-book button after a 2-page selection before redraw refreshes instead of
    //    starting the whole book. Capture the earlier frame's DisplayedRunScope directly because
    //    `simulate_click` redraws between MouseDown and MouseUp.
    assert!(shown(cx, "scan-cleanup"));
    let old_whole =
        cx.update(|_, cx| view.update(cx, |v, cx| v.scan_displayed_run_scope_for_test(cx)));
    cx.update(|_, cx| {
        view.update(cx, |v, _| {
            v.scan.selected.replace(BTreeSet::from([2, 4]));
        });
    });
    let started =
        cx.update(|_, cx| view.update(cx, |v, cx| v.scan_start_displayed_run(&old_whole, cx)));
    draw(cx);
    assert!(
        !started && !review(&view, cx, Review::has_queued_run),
        "stale whole-book button must refresh rather than run after selection changed"
    );
    // Clicking the refreshed selected-pages button admits the exact agreed subset.
    click(cx, "scan-cleanup");
    assert!(review(&view, cx, Review::has_queued_run));
    assert_eq!(
        review(&view, cx, |r| r.queued_run.as_ref().unwrap().pages.clone()),
        Some(vec![2, 4])
    );

    // 2. Old selected-pages button after collapsing selection to 1 page before redraw refreshes
    //    instead of running a 1-page partial cleanup.
    click(cx, "scan-stoprun");
    assert!(shown(cx, "scan-cleanup"));
    let old_selected =
        cx.update(|_, cx| view.update(cx, |v, cx| v.scan_displayed_run_scope_for_test(cx)));
    cx.update(|_, cx| {
        view.update(cx, |v, _| {
            v.scan.selected.replace(BTreeSet::from([2]));
        });
    });
    let started =
        cx.update(|_, cx| view.update(cx, |v, cx| v.scan_start_displayed_run(&old_selected, cx)));
    draw(cx);
    assert!(
        !started && !review(&view, cx, Review::has_queued_run),
        "stale selected-pages button must refresh rather than run a 1-page subset"
    );

    // 3. Excluding a selected page before redraw changes the included page set, so the click
    //    refreshes instead of admitting a stale count, and the next click freezes only the
    //    included pages.
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.scan.selected.replace(BTreeSet::from([2, 3, 5]));
            cx.notify();
        });
    });
    draw(cx);
    let old_three =
        cx.update(|_, cx| view.update(cx, |v, cx| v.scan_displayed_run_scope_for_test(cx)));
    cx.update(|_, cx| {
        let shared = view.read(cx).shared().unwrap().clone();
        shared.update(cx, |doc, _| {
            doc.scan.edit(|o| o.edit_page(3, |p| p.excluded = true));
        });
    });
    let started =
        cx.update(|_, cx| view.update(cx, |v, cx| v.scan_start_displayed_run(&old_three, cx)));
    draw(cx);
    assert!(
        !started && !review(&view, cx, Review::has_queued_run),
        "stale button must refresh after included pages changed"
    );
    click(cx, "scan-cleanup");
    assert!(review(&view, cx, Review::has_queued_run));
    assert_eq!(
        review(&view, cx, |r| r.queued_run.as_ref().unwrap().pages.clone()),
        Some(vec![2, 5]),
        "admitted run must freeze the exact included page numbers shown on the button"
    );

    // 4. Typing a margin without leaving the field and clicking Clean up ONCE commits the
    //    margin and starts immediately with 14 mm (never requiring a second click).
    click(cx, "scan-stoprun");
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.scan.selected.replace(BTreeSet::from([1]));
            cx.notify();
        });
    });
    draw(cx);
    cx.update(|window, cx| {
        let margin = view
            .read(cx)
            .scan
            .controls_ui
            .as_ref()
            .unwrap()
            .doc_margin_linked
            .clone();
        margin.update(cx, |n, cx| {
            n.field()
                .update(cx, |f, cx| f.sync_text("14", false, Some(window), cx));
        });
    });
    click(cx, "scan-cleanup");
    assert_eq!(
        cx.read(|cx| view.read(cx).scan_options(cx).margins_mm),
        Margins::all(14.0),
        "pending number field must commit before starting"
    );
    assert!(
        review(&view, cx, Review::has_queued_run),
        "one click after typing a margin must start immediately with the committed value"
    );
    assert_eq!(
        review(&view, cx, |r| r.queued_run.as_ref().unwrap().pages.clone()),
        None
    );
    assert_eq!(
        review(&view, cx, |r| r
            .queued_run
            .as_ref()
            .unwrap()
            .options
            .margins_mm),
        Margins::all(14.0)
    );

    // 5. Background detection raising review revision between frame and click still starts on
    //    one click when the set of pages promised by the button did not change.
    click(cx, "scan-stoprun");
    assert!(shown(cx, "scan-cleanup"));
    let before_detect =
        cx.update(|_, cx| view.update(cx, |v, cx| v.scan_displayed_run_scope_for_test(cx)));
    cx.update(|_, cx| {
        let shared = view.read(cx).shared().unwrap().clone();
        shared.update(cx, |doc, _| {
            let before_rev = doc.scan.state_revision();
            let generation = doc.generation;
            let serial = doc.scan.begin(basis(generation), PAGES as u32).serial;
            doc.scan.progress(serial, 3, PAGES as u32);
            assert_ne!(doc.scan.state_revision(), before_rev);
        });
    });
    let started =
        cx.update(|_, cx| view.update(cx, |v, cx| v.scan_start_displayed_run(&before_detect, cx)));
    draw(cx);
    assert!(
        started && review(&view, cx, Review::has_queued_run),
        "detection raising review revision between frame and click must still start on one click"
    );
    assert_eq!(
        review(&view, cx, |r| r.queued_run.as_ref().unwrap().pages.clone()),
        None
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn narrow_toolbar_compact_action_fits_at_min_width_large_scale_with_error_in_de_and_ru(
    cx: &mut TestAppContext,
) {
    let total_pages = 1500usize;
    let (dir, view, cx) = open("foot-narrow-compact-action", total_pages, cx);
    cx.simulate_accessibility_activation();

    // Select 1,250 pages and raise an active failure at the minimum window width and Large UI scale.
    let selected: BTreeSet<u32> = (1..=1250u32).collect();
    cx.update(|window, cx| {
        cx.global_mut::<Settings>()
            .active
            .set_scale_override_for_test(Some(1.25));
        view.update(cx, |v, cx| {
            v.scan.selected.replace(selected);
            v.scan_set_refused(Some("scanCleanup.errors.io"));
            cx.notify();
        });
        window.refresh();
    });
    let min_w = crate::shell::placement::MIN_WINDOW_SIZE.0;
    cx.simulate_resize(size(px(min_w), px(720.)));

    let tol = px(0.5);
    for locale in ["de", "ru"] {
        cx.update(|window, cx| {
            cx.global_mut::<Settings>().active.strings =
                crate::shell::catalog::Strings::new(crate::shell::catalog::language(locale));
            window.refresh();
        });
        draw(cx);

        let bar = cx.debug_bounds("scan-toolbar").unwrap();
        let back = cx.debug_bounds("scan-back").unwrap();
        let err = cx.debug_bounds("scan-error-trigger").unwrap();
        let cmp = cx.debug_bounds("scan-preview-comparison").unwrap();
        let btn = cx.debug_bounds("scan-cleanup").unwrap();
        assert!(
            shown(cx, "scan-preview-view-compact"),
            "{locale}: compact view trigger expected at min width Large scale"
        );
        assert!(
            btn.size.width < px(160.),
            "{locale}: compact icon+count primary button expected at min width Large scale, got {btn:?}"
        );
        for (name, b) in [
            ("scan-back", back),
            ("scan-error-trigger", err),
            ("scan-preview-comparison", cmp),
            ("scan-cleanup", btn),
        ] {
            assert!(
                b.left() >= bar.left() - tol
                    && b.right() <= bar.right() + tol
                    && b.top() >= bar.top() - tol
                    && b.bottom() <= bar.bottom() + tol,
                "{locale}: {name} {b:?} outside toolbar {bar:?}"
            );
        }
        assert!(
            back.right() <= err.left() + tol
                && err.right() <= cmp.left() + tol
                && cmp.right() <= btn.left() + tol,
            "{locale}: controls overlap: back={back:?} err={err:?} cmp={cmp:?} btn={btn:?}"
        );

        // Accessible name keeps the full localized action phrase (not just the compact count).
        let expected_aria = cx.read(|cx| {
            foot::Scope {
                selected: true,
                pages: 1250,
            }
            .label(&cx.global::<Settings>().active.strings)
        });
        let nodes = cx.update(|window, _| crate::ui::a11y_nodes(window));
        assert!(
            nodes.values().any(|node| {
                node["element_id"].as_str() == Some("Name(\"scan-run-button\")")
                    && node["aria"]["role"] == "Button"
                    && node["aria"]["label"].as_str() == Some(expected_aria.as_str())
            }),
            "{locale}: compact primary button must keep full accessible name {expected_aria:?}"
        );

        // While running in the same narrow Large-scale bar, Stop also fits with full aria_label.
        scan(&view, cx, |review, _| {
            let options = review.options.clone();
            review.begin_run((1..=1250).collect(), options);
        });
        let cmp_running = cx.debug_bounds("scan-preview-comparison").unwrap();
        let stop = cx.debug_bounds("scan-stoprun").unwrap();
        assert!(
            stop.left() >= cmp_running.right() - tol && stop.right() <= bar.right() + tol,
            "{locale}: compact stop {stop:?} outside toolbar {bar:?} or overlaps {cmp_running:?}"
        );
        let cancel_label = cx.read(|cx| {
            cx.global::<Settings>()
                .active
                .strings
                .text("scanCleanup.cancel")
                .to_owned()
        });
        let nodes = cx.update(|window, _| crate::ui::a11y_nodes(window));
        assert!(
            nodes.values().any(|node| {
                node["element_id"].as_str() == Some("Name(\"scan-stoprun\")")
                    && node["aria"]["role"] == "Button"
                    && node["aria"]["label"].as_str() == Some(cancel_label.as_str())
            }),
            "{locale}: compact Stop button must keep full accessible name {cancel_label:?}"
        );
        scan(&view, cx, |review, _| {
            review.run = None;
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
fn disappearing_compact_popovers_close_transfer_focus_and_view_menu_supports_arrows(
    cx: &mut TestAppContext,
) {
    let press_enter = |cx: &mut VisualTestContext| {
        let keystroke = gpui::Keystroke::parse("enter").unwrap();
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(KeyUpEvent { keystroke });
        draw(cx);
        draw(cx);
    };
    let (dir, view, cx) = open("foot-popover-focus-arrows", PAGES, cx);
    checked(&view, &dir, cx, &[]);
    preview(&view, cx);
    assert_eq!(
        cx.read(|cx| view.read(cx).scan.preview_view_mode),
        PreviewViewMode::Cleaned
    );

    // 1. Compact view popover: arrow keys move between Original and Cleaned, Enter chooses and
    //    restores trigger focus.
    cx.simulate_resize(size(px(380.), px(720.)));
    draw(cx);
    assert!(shown(cx, "scan-preview-view-compact"));

    cx.update(|window, cx| {
        let trigger = view
            .read(cx)
            .scan
            .toolbar_focus
            .as_ref()
            .unwrap()
            .view_trigger
            .clone();
        window.focus(&trigger, cx);
    });
    draw(cx);
    press_enter(cx);
    assert!(shown(cx, "scan-preview-view-popover-content"));
    assert!(
        cx.update(|window, cx| {
            view.read(cx)
                .scan
                .toolbar_focus
                .as_ref()
                .unwrap()
                .view_menu_items[1]
                .is_focused(window)
        }),
        "opening compact view popover must focus the active Cleaned choice"
    );

    cx.simulate_keystrokes("up");
    draw(cx);
    assert!(
        cx.update(|window, cx| {
            view.read(cx)
                .scan
                .toolbar_focus
                .as_ref()
                .unwrap()
                .view_menu_items[0]
                .is_focused(window)
        }),
        "Up arrow must move focus from Cleaned to Original"
    );
    assert!(shown(cx, "scan-preview-view-popover-content"));

    cx.simulate_keystrokes("down");
    draw(cx);
    assert!(
        cx.update(|window, cx| {
            view.read(cx)
                .scan
                .toolbar_focus
                .as_ref()
                .unwrap()
                .view_menu_items[1]
                .is_focused(window)
        }),
        "Down arrow must move focus from Original to Cleaned"
    );

    cx.simulate_keystrokes("home");
    draw(cx);
    assert!(cx.update(|window, cx| {
        view.read(cx)
            .scan
            .toolbar_focus
            .as_ref()
            .unwrap()
            .view_menu_items[0]
            .is_focused(window)
    }));
    cx.simulate_keystrokes("enter");
    draw(cx);
    assert_eq!(
        cx.read(|cx| view.read(cx).scan.preview_view_mode),
        PreviewViewMode::Original
    );
    assert!(!shown(cx, "scan-preview-view-popover-content"));
    assert!(
        cx.update(|window, cx| {
            view.read(cx)
                .scan
                .toolbar_focus
                .as_ref()
                .unwrap()
                .view_trigger
                .is_focused(window)
        }),
        "choosing with Enter must restore focus to compact trigger"
    );

    // 2. Widening while the compact view popover is open closes the popover cleanly and
    //    transfers focus to the matching full segmented control button.
    press_enter(cx);
    let view_pop = cx.read(|cx| view.read(cx).scan.toolbar_view_popover.clone().unwrap());
    assert!(cx.read(|cx| view_pop.read(cx).is_open()));

    cx.simulate_resize(size(px(1200.), px(720.)));
    draw(cx);
    assert!(
        !cx.read(|cx| view_pop.read(cx).is_open()),
        "disappearing compact view popover must close explicitly"
    );
    assert!(cx.read(|cx| view.read(cx).scan.toolbar_view_popover.is_none()));
    assert!(
        cx.update(|window, cx| {
            view.read(cx)
                .scan
                .toolbar_focus
                .as_ref()
                .unwrap()
                .view_segments[0]
                .is_focused(window)
        }),
        "focus must transfer from disappearing compact view popover to full Original segment"
    );
    // Full segmented control immediately responds to Right arrow.
    cx.simulate_keystrokes("right");
    draw(cx);
    assert_eq!(
        cx.read(|cx| view.read(cx).scan.preview_view_mode),
        PreviewViewMode::Cleaned
    );

    // 3. Widening while compact error popover is open closes it and transfers focus to inline
    //    Retry (for CheckFailed) and inline Dismiss (for Failed).
    cx.simulate_resize(size(px(460.), px(720.)));
    draw(cx);
    check(&view, cx, 1);
    scan(&view, cx, |review, _| {
        let serial = review.detecting.as_ref().unwrap().serial;
        assert!(review.settle(serial, Err(Ended::Failed("engine".into()))));
    });
    cx.update(|window, cx| {
        let trigger = view
            .read(cx)
            .scan
            .toolbar_focus
            .as_ref()
            .unwrap()
            .error_trigger
            .clone();
        window.focus(&trigger, cx);
    });
    draw(cx);
    press_enter(cx);
    let err_pop = cx.read(|cx| view.read(cx).scan.toolbar_error_popover.clone().unwrap());
    assert!(cx.read(|cx| err_pop.read(cx).is_open()));

    cx.simulate_resize(size(px(1280.), px(720.)));
    draw(cx);
    assert!(
        !cx.read(|cx| err_pop.read(cx).is_open()),
        "disappearing compact check-error popover must close explicitly"
    );
    assert!(
        cx.update(|window, cx| {
            view.read(cx)
                .scan
                .toolbar_focus
                .as_ref()
                .unwrap()
                .inline_retry
                .is_focused(window)
        }),
        "focus must transfer from disappearing check-error popover to inline Retry"
    );

    // Same for a Failed run -> inline Dismiss.
    cx.simulate_resize(size(px(460.), px(720.)));
    draw(cx);
    scan(&view, cx, |review, _| {
        review.set_ran(RunEnd::Failed("scanCleanup.errors.io", None));
    });
    cx.update(|window, cx| {
        let trigger = view
            .read(cx)
            .scan
            .toolbar_focus
            .as_ref()
            .unwrap()
            .error_trigger
            .clone();
        window.focus(&trigger, cx);
    });
    draw(cx);
    press_enter(cx);
    let run_err_pop = cx.read(|cx| view.read(cx).scan.toolbar_error_popover.clone().unwrap());
    assert!(cx.read(|cx| run_err_pop.read(cx).is_open()));

    cx.simulate_resize(size(px(1280.), px(720.)));
    draw(cx);
    assert!(!cx.read(|cx| run_err_pop.read(cx).is_open()));
    assert!(
        cx.update(|window, cx| {
            view.read(cx)
                .scan
                .toolbar_focus
                .as_ref()
                .unwrap()
                .inline_dismiss
                .is_focused(window)
        }),
        "focus must transfer from disappearing run-error popover to inline Dismiss"
    );

    // 4. Error disappearing while compact error popover is open closes it and returns focus to
    //    the Scan Cleanup workspace.
    cx.simulate_resize(size(px(460.), px(720.)));
    draw(cx);
    assert!(
        cx.update(|window, cx| {
            view.read(cx)
                .scan
                .toolbar_focus
                .as_ref()
                .unwrap()
                .error_trigger
                .is_focused(window)
        }),
        "narrowing while inline Dismiss is focused must transfer focus to compact error trigger"
    );
    press_enter(cx);
    let gone_pop = cx.read(|cx| view.read(cx).scan.toolbar_error_popover.clone().unwrap());
    assert!(cx.read(|cx| gone_pop.read(cx).is_open()));

    scan(&view, cx, |review, _| {
        review.ran = None;
        review.retry();
    });
    assert!(!cx.read(|cx| gone_pop.read(cx).is_open()));
    assert!(
        cx.update(|window, cx| {
            view.read(cx)
                .scan
                .focus
                .as_ref()
                .unwrap()
                .is_focused(window)
        }),
        "clearing error while compact popover is open must return focus to Scan Cleanup workspace"
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn loading_page_redraws_build_no_detection_signature(cx: &mut TestAppContext) {
    let total_pages: usize = 1_000;
    let (dir, view, cx) = open("loading-no-sig", total_pages, cx);

    // Turn all 1,000 pages by hand while detection runs with no records yet.
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.scan_edit(
                |o| {
                    for page in 1..=total_pages as u32 {
                        o.edit_page(page, |p| p.rotation_degrees = 90);
                    }
                },
                cx,
            );
        });
    });
    scan(&view, cx, |review, generation| {
        review.begin(basis(generation), total_pages as u32);
    });
    // Jump to an unvisited page so no preview is shown yet (loading state).
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.scan_page_to(2, cx);
            cx.notify();
        });
    });
    draw(cx);
    assert!(cx.read(|cx| view.read(cx).scan_current_preview(cx).is_none()));

    let before_empty = crate::scan::settings::detection_signature_calls();
    for step in 0..20u32 {
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.scan.settings_tab = if step % 2 == 0 {
                    SettingsTab::Document
                } else {
                    SettingsTab::Page
                };
                cx.notify();
            });
        });
        draw(cx);
    }
    assert_eq!(
        crate::scan::settings::detection_signature_calls() - before_empty,
        0,
        "redraws while loading with no records must not build detection_signature"
    );

    // Also cover stale records from an earlier detection while re-detection is in flight.
    scan(&view, cx, |review, generation| {
        let serial = review.begin(basis(generation), total_pages as u32).serial;
        let stale = Records::for_test(&dir, basis(generation), "stale-sig".to_owned(), Vec::new());
        assert!(review.settle(serial, Ok(stale)));
        review.begin(basis(generation), total_pages as u32);
    });
    cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.scan_page_to(3, cx);
            cx.notify();
        });
    });
    draw(cx);
    assert!(cx.read(|cx| view.read(cx).scan_current_preview(cx).is_none()));

    let before_stale = crate::scan::settings::detection_signature_calls();
    for step in 0..20u32 {
        cx.update(|_, cx| {
            view.update(cx, |v, cx| {
                v.scan.settings_tab = if step % 2 == 0 {
                    SettingsTab::Document
                } else {
                    SettingsTab::Page
                };
                cx.notify();
            });
        });
        draw(cx);
    }
    assert_eq!(
        crate::scan::settings::detection_signature_calls() - before_stale,
        0,
        "redraws while loading with stale records must not build detection_signature"
    );

    let _ = std::fs::remove_dir_all(dir);
}

/// `uses_halves` is the one app owner for whether a page uses split halves across settings
/// controls (`scan-page-split-row`), original cutter overlay (`scan_cutter_x`), and raw preview
/// DPI (`raw_uses_high_dpi`).
#[gpui::test]
fn uses_halves_single_owner_across_controls_cutter_and_preview(cx: &mut TestAppContext) {
    use crate::scan::{
        findings::uses_halves,
        settings::{LayoutMode, OutputMode, PageLayout},
    };

    let (dir, view, cx) = open("uses-halves-one-owner", 3, cx);
    cx.simulate_accessibility_activation();

    // Detection records page 1 as Single (color recommendation, no automatic cut).
    let mut single_color = record(1, false);
    single_color.recommended = Some(OutputMode::Color);
    scan(&view, cx, |review, generation| {
        let serial = review.begin(basis(generation), 3).serial;
        let recs = Records::for_test(
            &dir,
            basis(generation),
            review.options.detection_signature(),
            vec![single_color.clone(), record(2, false), record(3, false)],
        );
        review.settle(serial, Ok(recs));
    });

    // Switch to the Page tab.
    click(cx, "scan-settings-tabs-1");

    // 1. Auto page recorded as Single, cut by hand: uses_halves = true ->
    //    settings panel shows "Moved by hand" and "Find Automatically", cutter is shown at
    //    manual_split, and Auto raw preview uses high DPI.
    scan(&view, cx, |review, _| {
        review.edit(|o| {
            o.layout_mode = LayoutMode::Auto;
            o.edit_page(1, |p| {
                p.layout_override = PageLayout::Auto;
                p.manual_split = Some(Split {
                    x_normalized: 0.48,
                    rotation_degrees: 0,
                });
            });
        });
    });
    assert!(
        shown(cx, "scan-page-split-row"),
        "Auto page recorded as single with hand cut must show Divider row"
    );
    assert!(
        shown(cx, "scan-page-split-clear"),
        "Auto page recorded as single with hand cut must show Find Automatically"
    );
    let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
    assert!(
        tree.contains("Find Automatically"),
        "missing Find Automatically button"
    );
    cx.read(|cx| {
        let viewer = view.read(cx);
        let opts = viewer.scan_options(cx);
        let own = opts.page(1);
        assert!(uses_halves(
            opts.layout_mode,
            &own,
            Some(&single_color),
            false
        ));
        assert_eq!(
            viewer.scan_cutter_x(opts.layout_mode, None, &own, cx),
            Some(0.48)
        );
        assert!(super::preview::raw_uses_high_dpi(
            &opts,
            1,
            Some(&single_color)
        ));
    });

    // 2. Single page override (or ForceSingle) with a stale manual_split: uses_halves = false ->
    //    settings panel hides Divider row, cutter returns None (no phantom divider line), and
    //    Auto raw preview respects the Color recommendation (low DPI).
    for (doc_mode, page_layout) in [
        (LayoutMode::Auto, PageLayout::Single),
        (LayoutMode::ForceSingle, PageLayout::Auto),
    ] {
        scan(&view, cx, |review, _| {
            review.edit(|o| {
                o.layout_mode = doc_mode;
                o.edit_page(1, |p| {
                    p.layout_override = page_layout;
                });
            });
        });
        assert!(
            !shown(cx, "scan-page-split-row"),
            "{doc_mode:?}/{page_layout:?} must hide Divider row even with stale manual_split"
        );
        cx.read(|cx| {
            let viewer = view.read(cx);
            let opts = viewer.scan_options(cx);
            let own = opts.page(1);
            assert!(!uses_halves(
                opts.layout_mode,
                &own,
                Some(&single_color),
                true
            ));
            assert_eq!(viewer.scan_cutter_x(opts.layout_mode, None, &own, cx), None);
            assert!(!super::preview::raw_uses_high_dpi(
                &opts,
                1,
                Some(&single_color)
            ));
        });
    }

    // 3. Returning to Auto brings "Moved by hand" + "Find Automatically" back; clicking
    //    "Find Automatically" clears manual_split and hides the row.
    scan(&view, cx, |review, _| {
        review.edit(|o| {
            o.layout_mode = LayoutMode::Auto;
            o.edit_page(1, |p| p.layout_override = PageLayout::Auto);
        });
    });
    assert!(shown(cx, "scan-page-split-row"));
    click(cx, "scan-page-split-clear");
    assert!(!shown(cx, "scan-page-split-row"));
    cx.read(|cx| {
        let own = view.read(cx).scan_options(cx).page(1);
        assert_eq!(own.manual_split, None);
        // Without a record yet, a split preview falls back to true; once recorded Single, false.
        assert!(uses_halves(LayoutMode::Auto, &own, None, true));
        assert!(!uses_halves(
            LayoutMode::Auto,
            &own,
            Some(&single_color),
            true
        ));
    });

    let _ = std::fs::remove_dir_all(dir);
}
