//! The foot of the settings under real clicks: one button, one bar, and nothing that moves.
use super::*;
use crate::{
    scan::{
        job::{Basis, Layout, PageRecord, Records},
        review::{Ended, Review, RunEnd},
    },
    viewport::tab::tests::uneditable_tab,
};
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, size};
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
        cx.update(|_, cx| view.update(cx, |viewer, _| viewer.scan.selected = pages));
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
            assert_eq!(viewer.scan.page, 2);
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
    // Before the press checking is a line of text, with no bar and nothing to cancel.
    assert!(shown(cx, "scan-checking") && shown(cx, "scan-start-copy"));
    assert!(!shown(cx, "scan-progress") && !shown(cx, "scan-stoprun"));

    // Cancel while pages are still checked: the button is back and checking goes on.
    let serial = review(&view, cx, |review| {
        review.detecting.as_ref().unwrap().serial
    });
    click(cx, "scan-cleanup");
    assert!(shown(cx, "scan-progress") && !shown(cx, "scan-cleanup"));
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
    // A second click on the fading Cancel asks for nothing new.
    click(cx, "scan-stoprun");
    scan(&view, cx, |review, _| {
        assert!(review.end_run(run, RunEnd::Stopped));
    });
    assert!(shown(cx, "scan-ready") && shown(cx, "scan-cleanup"));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn findings_and_failures_lead_somewhere(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("foot-findings", PAGES, cx);
    checked(&view, &dir, cx, &[3, 5]);
    assert!(shown(cx, "scan-ready"));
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

    // Without edit state the press is refused, and the reason stands by the button.
    click(cx, "scan-cleanup");
    assert!(shown(cx, "scan-run-failed") && shown(cx, "scan-cleanup"));
    click(cx, "icon-button:scan-dismiss-error");
    assert!(!shown(cx, "scan-run-failed") && shown(cx, "scan-start-copy"));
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
                let foot = cx.debug_bounds("scan-foot").unwrap();
                if foot.bottom() > px(height) || foot.left() < px(0.) || foot.right() > px(width) {
                    bad.push(format!("{case}: off screen {foot:?}"));
                }
                let first = *place.get_or_insert(foot);
                if first != foot {
                    bad.push(format!("{case}: moved from {first:?} to {foot:?}"));
                }
                for id in [
                    "scan-cleanup",
                    "scan-stoprun",
                    "scan-findings",
                    "scan-checking",
                ] {
                    if let Some(at) = cx.debug_bounds(id)
                        && (at.left() < foot.left()
                            || at.right() > foot.right()
                            || at.top() < foot.top()
                            || at.bottom() > foot.bottom())
                    {
                        bad.push(format!("{case}: {id} {at:?} leaves {foot:?}"));
                    }
                }
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A finished preview of page 1, so its picture can be looked at and edited.
fn preview(view: &Entity<Viewer>, cx: &mut VisualTestContext) {
    show_sheet(view, cx, false);
}

fn show_sheet(view: &Entity<Viewer>, cx: &mut VisualTestContext, source_box_pending: bool) {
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
            let generation = viewer.shared().unwrap().read(cx).generation;
            let picture = preview::image_of(image::RgbaImage::new(200, 300), 0);
            viewer.scan.set_shown_rendered(Arc::new(Rendered {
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
                    region: whole,
                    content: Some(content),
                    canvas_content: content,
                    fold_clip: (0.0, 0.0),
                    margin_geometry: None,
                }],
                detected: !source_box_pending,
                layout_known: true,
                source_box_pending,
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
        let foot = cx.debug_bounds("scan-foot").unwrap();
        let message = cx.debug_bounds("scan-choices-not-saved").unwrap();
        assert!(foot.contains(&message.center()));
        assert!(message.top() >= cx.debug_bounds("scan-cleanup").unwrap().bottom());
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
    preview(&view, cx);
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
fn interaction_crop_waits_for_the_source_box_even_with_a_known_layout(cx: &mut TestAppContext) {
    let (dir, view, cx) = open("scan-unsettled-box", PAGES, cx);
    show_sheet(&view, cx, true);
    click(cx, "scan-preview-view-mode-0");
    let pull = |cx: &mut VisualTestContext| {
        let sheet = cx.read(|cx| view.read(cx).scan.image).unwrap();
        let at = |x: f32| gpui::point(sheet.left() + sheet.size.width * x, sheet.center().y);
        cx.simulate_mouse_down(at(0.2), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(at(0.3), MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(at(0.3), MouseButton::Left, Modifiers::none());
        draw(cx);
        review(&view, cx, |r| {
            r.options.page(1).manual_content_boxes.full.is_some()
        })
    };
    assert!(!pull(cx));
    preview(&view, cx);
    assert!(pull(cx));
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
