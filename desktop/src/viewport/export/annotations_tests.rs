use super::*;
use crate::{
    history::annotations::{Entity, Identity, Kind},
    viewport::tab::{Panel, tests::editable_tab},
};
use serde_json::json;

fn at(id: &str, page: u32, left: f64, top: f64) -> TakenOut {
    TakenOut {
        id: id.into(),
        page,
        start: Some(Rect {
            left,
            top,
            width: 0.1,
            height: 0.02,
        }),
        marks_text: true,
        ..Default::default()
    }
}

fn passage(text: &str, complete: bool) -> Passage {
    Passage {
        text: text.into(),
        complete,
    }
}

fn found(words: &[(&str, &str)]) -> Marked {
    let entry = |(id, words): &(&str, &str)| (id.to_string(), Some(passage(words, true)));
    words.iter().map(entry).collect()
}

#[test]
fn each_annotation_gives_its_words_note_replies_and_printed_page() {
    let mut list = vec![
        TakenOut {
            note: "First line\rsecond line".into(),
            replies: vec![
                ("Ann".into(), "Agreed".into()),
                (String::new(), "Why?".into()),
            ],
            printed: Some("xii".into()),
            ..at("quote", 12, 0.1, 0.1)
        },
        TakenOut {
            printed: Some("13".into()),
            ..at("scan", 13, 0.1, 0.1)
        },
        at("lost", 14, 0.1, 0.1),
        TakenOut {
            marks_text: false,
            note: "A sticky note".into(),
            ..at("note", 15, 0.1, 0.1)
        },
    ];
    let mut words = found(&[("quote", "the marked words"), ("scan", "")]);
    words.insert("lost".into(), None);
    assert!(
        compose(
            &mut list,
            &words,
            &Strings::default(),
            Some("Incomplete annotation list".into())
        )
        .starts_with("Incomplete annotation list\n\n")
    );
    assert_eq!(
        compose(&mut list, &words, &Strings::default(), None),
        "\"the marked words\"\nFirst line\nsecond line\nAnn: Agreed\nWhy?\np. xii (PDF page 12)\n\n\
         [no text under this mark]\np. 13\n\n\
         [the text of this page could not be read]\np. 14\n\n\
         A sticky note\np. 15"
    );
}

#[test]
fn annotations_stand_by_page_then_down_the_page_and_along_the_line() {
    let order = |mut list: Vec<TakenOut>, words: &Marked| {
        place_in_order(&mut list, words);
        list.into_iter().map(|item| item.id).collect::<Vec<_>>()
    };
    // Two marks on one line seldom have the very same top.
    let list = || {
        vec![
            at("next page", 2, 0.1, 0.1),
            at("lower", 1, 0.1, 0.5),
            at("right", 1, 0.6, 0.2),
            at("left", 1, 0.1, 0.203),
        ]
    };
    let latin = found(&[("left", "one"), ("right", "two")]);
    assert_eq!(
        order(list(), &latin),
        ["left", "right", "lower", "next page"]
    );
    let hebrew = found(&[("left", "שתיים"), ("right", "אחת")]);
    assert_eq!(
        order(list(), &hebrew),
        ["right", "left", "lower", "next page"]
    );
    // Sticky notes mark no words: the note's own text gives the direction.
    let sticky = |left: &str, right: &str| {
        let note = |note: &str, item: TakenOut| TakenOut {
            marks_text: false,
            note: note.into(),
            ..item
        };
        vec![
            note(left, at("left", 1, 0.1, 0.2)),
            note(right, at("right", 1, 0.6, 0.2)),
        ]
    };
    assert_eq!(
        order(sticky("שתיים", "אחת"), &Marked::new()),
        ["right", "left"]
    );
    assert_eq!(
        order(sticky("one", "two"), &Marked::new()),
        ["left", "right"]
    );
    // A mark on a scan has no words either.
    assert_eq!(
        order(
            sticky("שתיים", "אחת"),
            &found(&[("left", ""), ("right", "")])
        ),
        ["right", "left"]
    );
}

fn mark(id: &str, contents: &str, left: f64) -> Entity {
    let quad = json!({"left": left, "top": 0.08, "width": 0.1, "height": 0.05});
    let fields = json!({"subtype": "Highlight", "contents": contents, "color": "#ffd400",
        "opacity": 0.5, "quadPoints": [quad]});
    Entity {
        kind: Kind::TextMarkup,
        identity: Identity {
            id: id.into(),
            pdf_ref: Some(format!("{} 0 R", id.len())),
        },
        page_index: 0,
        revision: 0,
        persisted_revision: 0,
        deleted: false,
        author: None,
        materialized: false,
        image_data: None,
        fields: fields.as_object().unwrap().clone(),
    }
}

/// The annotations list over two highlights of a page that reads "A😀".
fn show_two_highlights(viewer: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>) {
    let (_, mut edits) = viewer.edit_snapshot().unwrap();
    let marks = vec![mark("noted", "Check", 0.15), mark("bare", "", 0.18)];
    edits.import(marks, "rev-1").unwrap();
    viewer.commit_edits(edits, cx);
    viewer.document.as_mut().unwrap().text = crate::selection::tests::linked_page(json!([]));
    viewer.toggle_sidebar(window, cx);
    viewer.show_sidebar_panel(Panel::Annotations, window, cx);
    viewer.read_marked_words(cx);
}

fn press(selector: &'static str, cx: &mut gpui::VisualTestContext) {
    cx.refresh().unwrap();
    cx.run_until_parked();
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
}

#[gpui::test]
fn the_list_button_copies_all_annotations_or_only_those_found(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("copy-annotations", cx);
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| show_two_highlights(viewer, window, cx));
    });
    let copied =
        |cx: &mut gpui::VisualTestContext| cx.read_from_clipboard().and_then(|item| item.text());
    press("icon-button:annotations-more", cx);
    press("menu-row-Copy all annotations", cx);
    let all = "\"A😀\"\nCheck\np. 1\n\n\"😀\"\np. 1";
    assert_eq!(copied(cx).as_deref(), Some(all));
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            let toast = viewer.export_toast("t", &cx.entity(), cx).unwrap();
            assert_eq!(toast.title.to_string(), "2 annotations copied");
        })
    });
    cx.update(|window, cx| {
        let filter = view.update(cx, |viewer, cx| {
            viewer.tab.sidebar.as_mut().unwrap().notes_filter(cx)
        });
        filter.update(cx, |filter, cx| filter.set_text("check", window, cx));
    });
    press("icon-button:annotations-more", cx);
    press("menu-row-Copy 1 shown annotation", cx);
    assert_eq!(copied(cx).as_deref(), Some("\"A😀\"\nCheck\np. 1"));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn the_list_is_saved_as_text_and_as_a_word_file(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("save-annotations", cx);
    cx.executor().allow_parking();
    let dir = dir.canonicalize().unwrap();
    cx.update(|window, cx| {
        cx.global_mut::<crate::workspace::session::Session>().store =
            Some(crate::store::Store::open(&dir.join("store")).unwrap());
        view.update(cx, |viewer, cx| show_two_highlights(viewer, window, cx));
    });
    for (how, name) in [(TakeOut::Text, "notes.txt"), (TakeOut::Word, "notes.docx")] {
        let path = dir.join(name);
        cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.take_out_annotations(how, cx)));
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.run_until_parked();
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                assert!(!viewer.exporting());
                let outcome = viewer.export.outcome.as_ref().unwrap();
                assert_eq!(outcome.line, "Annotations saved", "{:?}", outcome.detail);
                assert_eq!(outcome.description.as_deref(), Some(name));
                assert_eq!(outcome.reveal.as_ref(), Some(&path));
                cx.notify();
            })
        });
    }
    let text = std::fs::read_to_string(dir.join("notes.txt")).unwrap();
    assert_eq!(text, "\"A😀\"\nCheck\np. 1\n\n\"😀\"\np. 1");
    assert!(
        std::fs::read(dir.join("notes.docx"))
            .unwrap()
            .starts_with(b"PK")
    );
    // The files are new, so the document is as it was.
    assert_eq!(
        std::fs::read(dir.join("sample.pdf")).unwrap(),
        b"%PDF-1.4\n"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn a_file_that_appears_or_changes_after_the_choice_is_not_replaced(cx: &mut gpui::TestAppContext) {
    use crate::store::drill::testing;
    let (dir, view, cx) = editable_tab("save-annotations-late", cx);
    cx.executor().allow_parking();
    let dir = dir.canonicalize().unwrap();
    cx.update(|window, cx| {
        cx.global_mut::<crate::workspace::session::Session>().store =
            Some(crate::store::Store::open(&dir.join("store")).unwrap());
        view.update(cx, |viewer, cx| show_two_highlights(viewer, window, cx));
    });
    let path = dir.join("notes.txt");
    let save = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| {
            view.update(cx, |viewer, cx| {
                viewer.take_out_annotations(TakeOut::Text, cx)
            })
        });
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let viewer = view.read(cx);
            assert!(!viewer.exporting());
            viewer.export.outcome.as_ref().unwrap().warn
        })
    };
    // First the file appears, then the file there changes.
    for late in ["appeared", "changed by another app"] {
        let file = path.clone();
        testing::on("annotations:chosen", move || std::fs::write(&file, late));
        assert!(save(cx), "{late}");
        testing::clear();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), late);
    }
    // The reader chose this file as it is.
    assert!(!save(cx));
    assert!(std::fs::read_to_string(&path).unwrap().contains("Check"));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn the_button_waits_for_an_annotation_that_says_something(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("no-annotations", cx);
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            viewer.toggle_sidebar(window, cx);
            viewer.show_sidebar_panel(Panel::Annotations, window, cx);
        })
    });
    press("icon-button:annotations-more", cx);
    cx.update(|_, cx| {
        assert!(
            view.read(cx).controls.menu_open(cx),
            "more menu stays open for settings when there are no annotations to export"
        );
    });
    press("menu-row-Copy all annotations", cx);
    assert!(
        cx.read_from_clipboard().is_none(),
        "disabled Copy all annotations row must do nothing when there are no annotations"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn marks_on_a_partly_readable_page_say_that_words_may_be_missing(cx: &mut gpui::TestAppContext) {
    use crate::viewport::agent::Run;
    let (dir, view, cx) = editable_tab("partial-marked-words", cx);
    cx.executor().allow_parking();
    let mut wait = cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            // The second mark stands on nothing that could be read.
            let marks = vec![mark("bare", "", 0.18), mark("nothing", "", 0.7)];
            edits.import(marks, "rev-1").unwrap();
            viewer.commit_edits(edits, cx);
            viewer.document.as_mut().unwrap().text =
                crate::selection::tests::page_with_unreadable_text();
            viewer.toggle_sidebar(window, cx);
            viewer.show_sidebar_panel(Panel::Annotations, window, cx);
            let run = viewer.agent_action(
                "annotation.list",
                &serde_json::Map::new(),
                false,
                window,
                cx,
            );
            let Ok(Run::Wait(wait)) = run else {
                panic!("uncached resident marks must run in the worker, not on the window thread");
            };
            viewer.take_out_annotations(TakeOut::Copy, cx);
            assert!(
                viewer.export.outcome.is_none() && viewer.export._task.is_some(),
                "Copy/Export must extract uncached resident words in the export worker"
            );
            wait
        })
    });
    cx.run_until_parked();
    let reply = cx.update(|_, cx| (wait.poll)(cx)).unwrap().unwrap();
    assert_eq!(reply["previewTextComplete"], false);
    let items = reply["annotations"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for item in items {
        let words = if item["id"] == "bare" { "😀" } else { "" };
        assert_eq!(item["previewText"], words);
        assert_eq!(item["previewTextComplete"], false);
    }
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            assert!(viewer.filter_gaps(true).unwrap().partial);
            let copied = viewer.annotation_copy_text(&mark("bare", "", 0.18));
            assert_eq!(copied, ("😀".to_owned(), true));
            viewer.controls.say_marked_words_copied(copied.1);
            assert_eq!(
                viewer.controls.copy_notice_key(),
                Some("annotations.partlyReadMarks")
            );
            let toast = viewer.export_toast("t", &cx.entity(), cx).unwrap();
            let warning = "Some text under the marks could not be read, so words may be missing.";
            assert_eq!(toast.description.as_deref(), Some(warning));
        })
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn the_assistant_and_the_copy_of_a_mark_get_the_marked_words(cx: &mut gpui::TestAppContext) {
    use crate::viewport::agent::Run;
    let (dir, view, cx) = editable_tab("assistant-marked-words", cx);
    cx.executor().allow_parking();
    let words = |reply: &serde_json::Value, key: &str| {
        let mut words: Vec<_> = reply[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                (
                    item["id"].as_str().unwrap().to_owned(),
                    item["previewText"].as_str().map(str::to_owned),
                )
            })
            .collect();
        words.sort();
        words
    };
    let row = |id: &str, words: Option<&str>| (id.to_owned(), words.map(str::to_owned));
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| show_two_highlights(viewer, window, cx));
    });
    cx.run_until_parked();
    let mut wait = cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let input = serde_json::Map::new();
            let mut list = |viewer: &mut Viewer, action: &str, cx: &mut Context<Viewer>| {
                viewer
                    .agent_action(action, &input, false, window, cx)
                    .unwrap()
            };
            let Run::Done(reply) = list(viewer, "annotation.list", cx) else {
                panic!("the page's accepted marked words are already settled");
            };
            let both = [row("bare", Some("😀")), row("noted", Some("A😀"))];
            assert_eq!(words(&reply, "annotations"), both);
            assert_eq!(reply["previewTextComplete"], true);
            let Run::Done(reply) = list(viewer, "annotation.list_notes", cx) else {
                panic!("the page is on the screen");
            };
            assert_eq!(words(&reply, "notes"), [row("noted", Some("A😀"))]);

            let copy = |viewer: &Viewer, id: &str, note: &str| {
                viewer.annotation_copy_text(&mark(id, note, 0.18))
            };
            // The page's menu copies the note, or the words of a mark without one.
            assert_eq!(copy(viewer, "noted", "Check"), ("Check".into(), false));
            assert_eq!(copy(viewer, "bare", ""), ("😀".into(), false));

            // A page away from the screen that cannot be read.
            let (_, mut edits) = viewer.edit_snapshot().unwrap();
            let mut far = mark("far away", "", 0.15);
            far.page_index = 1;
            edits
                .import(vec![mark("bare", "", 0.18), far], "rev-1")
                .unwrap();
            viewer.commit_edits(edits, cx);
            let Run::Wait(wait) = list(viewer, "annotation.list", cx) else {
                panic!("the other page must be read first");
            };
            wait
        })
    });
    cx.run_until_parked();
    let reply = cx.update(|_, cx| (wait.poll)(cx)).unwrap().unwrap();
    let list = words(&reply, "annotations");
    assert!(list.contains(&row("bare", Some("😀"))), "{list:?}");
    assert!(list.contains(&row("far away", None)), "{list:?}");
    assert_eq!(reply["previewTextComplete"], false);
    assert_eq!(reply["previewTextError"], json!(null));

    // Another program replaces the file. The words from the screen stay, and the answers say why
    // the others are missing.
    std::fs::write(dir.join("sample.pdf"), b"%PDF-1.4 another book").unwrap();
    let mut wait = cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            let input = serde_json::Map::new();
            let run = viewer.agent_action("annotation.list", &input, false, window, cx);
            let Ok(Run::Wait(wait)) = run else {
                panic!("the other page is still unread");
            };
            wait
        })
    });
    cx.run_until_parked();
    let reply = cx.update(|_, cx| (wait.poll)(cx)).unwrap().unwrap();
    let list = words(&reply, "annotations");
    assert!(list.contains(&row("bare", Some("😀"))), "{list:?}");
    assert!(list.contains(&row("far away", None)), "{list:?}");
    assert_eq!(reply["previewTextComplete"], false);
    let error = reply["previewTextError"].as_str().unwrap();
    assert!(error.starts_with("The file changed"), "{error}");
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.take_out_annotations(TakeOut::Copy, cx)
        })
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let outcome = view.read(cx).export.outcome.as_ref().unwrap();
        let warning = "The file changed while the marked text was being read. Open it again.";
        assert_eq!(outcome.description.as_deref(), Some(warning));
        assert!(outcome.warn);
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn page_worker_superseded_highlights_never_match_the_filter(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("moving-mark", cx);
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            show_two_highlights(viewer, window, cx);
            let filter = viewer.tab.sidebar.as_mut().unwrap().notes_filter(cx);
            filter.update(cx, |filter, cx| filter.set_text("A😀", window, cx));
            assert!(viewer.filter_gaps(true).is_none());
            viewer.take_out_annotations(TakeOut::Copy, cx);
            assert!(viewer.export._task.is_none());
            viewer.open_annotations_more_menu(Default::default(), window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            assert_eq!(viewer.annotations_to_take_out(cx).len(), 1);
            use crate::viewport::controls::Choice;
            let copy = |c: &Choice| matches!(c, Choice::TakeOut(TakeOut::Copy));
            assert!(viewer.controls.menu_choice_matching(copy, cx).is_some());
            for left in [0.6, 0.18] {
                let (_, mut edits) = viewer.edit_snapshot().unwrap();
                let quad = mark("noted", "Check", left).fields["quadPoints"].clone();
                edits
                    .update(
                        "noted",
                        json!({"quadPoints":quad}).as_object().unwrap().clone(),
                    )
                    .unwrap();
                viewer.commit_edits(edits, cx);
                viewer.read_marked_words(cx);
                assert!(viewer.annotations_to_take_out(cx).is_empty());
            }
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            assert!(viewer.filter_gaps(true).is_some());
            assert!(viewer.annotations_to_take_out(cx).is_empty());
            let filter = viewer.tab.sidebar.as_mut().unwrap().notes_filter(cx);
            filter.update(cx, |filter, cx| filter.set_text("😀", window, cx));
            assert_eq!(viewer.annotations_to_take_out(cx).len(), 2);
            viewer.document.as_mut().unwrap().id += 1;
            assert!(viewer.annotations_to_take_out(cx).is_empty());
            viewer.read_marked_words(cx);
            assert!(viewer.filter_gaps(true).is_none());
        });
        window.remove_window();
    });
    drop(view);
    cx.run_until_parked();
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn page_worker_copy_never_waits_for_a_held_folder(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let (dir, view, cx) = editable_tab("held-copy", cx);
    let mut lane = files::testing::Guard::new(2, std::time::Duration::from_secs(3600));
    lane.hold(dir.join("held.pdf"));
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            show_two_highlights(viewer, window, cx);
            viewer.take_out_annotations(TakeOut::Copy, cx);
        })
    });
    cx.run_until_parked();
    assert_eq!(lane.waiting_count(), 0);
    let copied = cx.read_from_clipboard().unwrap().text().unwrap();
    assert!(copied.contains("A😀"));
    cx.update(|_, cx| {
        view.update(cx, |viewer, cx| {
            viewer.tab.sidebar.as_mut().unwrap().marked_words.forget();
            viewer.document.as_mut().unwrap().text = Default::default();
            viewer.take_out_annotations(TakeOut::Copy, cx);
        })
    });
    cx.run_until_parked();
    assert_eq!(lane.waiting_count(), 1);
    cx.update(|_, cx| view.update(cx, |viewer, cx| viewer.cancel_export(cx)));
    cx.run_until_parked();
    assert_eq!(lane.waiting_count(), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui::test]
fn page_worker_changed_copy_warns(cx: &mut gpui::TestAppContext) {
    let (dir, view, cx) = editable_tab("changed-copy", cx);
    cx.update(|window, cx| {
        view.update(cx, |viewer, cx| {
            show_two_highlights(viewer, window, cx);
            viewer.take_out_annotations(TakeOut::Copy, cx);
            viewer.document.as_mut().unwrap().id += 1;
        })
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| view.read(cx).export.outcome.as_ref().unwrap().warn));
    let _ = std::fs::remove_dir_all(dir);
}
