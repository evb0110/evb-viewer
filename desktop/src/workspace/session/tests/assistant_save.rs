//! A Save of the Assistant asks first when the Assistant took pages out since the last one, or when
//! it would write a protected file without its protection.
use super::*;
use crate::{
    assistant::{
        bridge::{Bridge, Job},
        http::Cancel,
        scope::{Binding, Scopes, Turn},
        workspace::{Command, Failure, Guard, Outcome, Workspace},
    },
    history::pages::PageMap,
    pilot_edit::NoteDraft,
    viewport::Viewer,
};
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use gpui::{TestAppContext, VisualTestContext};
use std::{path::PathBuf, sync::mpsc, time::Duration};

const PAGE: crate::layout::PageBox = crate::layout::PageBox {
    view_box: [0., 0., 612., 792.],
    rotation: 0,
    user_unit: 1.,
};
const QUESTION: Option<&str> = Some("assistant-save");

type Answer = Result<Outcome, Failure>;

struct Case<'a> {
    root: PathBuf,
    path: PathBuf,
    handle: WorkspaceHandle,
    viewer: Entity<Viewer>,
    shared: Entity<SharedDocument>,
    cx: &'a mut VisualTestContext,
}

fn repair() -> Command {
    action("file.repair_save")
}

/// A command under way on a server thread, as a tool call runs it.
struct Call {
    jobs: UnboundedReceiver<Job>,
    answer: mpsc::Receiver<Answer>,
}

/// A window on a three-page PDF. Its Save settles without the engine.
fn open<'a>(name: &str, cx: &'a mut TestAppContext) -> Case<'a> {
    // The server thread that waits for the answer closes the question from outside this scheduler.
    cx.executor().allow_parking();
    let root = crate::store::testing::scratch(name);
    let path = root.join("book.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![PAGE; 3]);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.set_fake_publish_for_test();
        edits.import(vec![], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
        // Each new state of the bytes gets an inert reader before the tab opens it.
        let mut kept = Vec::new();
        cx.observe(&shared, move |shared, cx| {
            let shared = shared.read(cx);
            if shared.generation > kept.len() as u64 {
                let readers = &cx.global::<Session>().readers;
                kept.push(readers.inert_pdf_pages(shared.view_path(), vec![PAGE; 2]));
            }
        })
        .detach();
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = handle
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    let cx = VisualTestContext::from_window(handle.window(), cx).into_mut();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    Case {
        root,
        path,
        handle,
        viewer,
        shared,
        cx,
    }
}

impl Case<'_> {
    fn delete_pages(&mut self, by_agent: bool) {
        self.shared.update(self.cx, |document, cx| {
            let read = document.generation;
            document.commit_pages_for_test(PageMap::delete(3, &[1]).unwrap(), vec![], cx);
            if by_agent {
                document.changed_by_agent(read, cx);
            }
        });
        self.cx.run_until_parked();
    }

    fn call(&mut self, command: Command, turn: Turn) -> Call {
        let (send, jobs) = unbounded();
        let (answered, answer) = mpsc::channel();
        std::thread::spawn(move || {
            let ran = Bridge::new(send).run(None, command, None, &turn, &Cancel::default());
            let _ = answered.send(ran);
        });
        Call { jobs, answer }
    }

    fn save(&mut self) -> Call {
        self.call(Command::Save { tab_id: None }, Turn::default())
    }

    /// Runs the first UI step of `call` alone: what it began goes on later.
    fn step(&mut self, call: &mut Call) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if let Ok(job) = call.jobs.try_recv() {
                return TestAppContext::update(self.cx, |cx| job(cx));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the command did not start");
    }

    fn annotate(&mut self, text: &str) {
        self.shared.update(self.cx, |document, cx| {
            let mut edits = document.edits.clone().unwrap();
            let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
            note.text = text.into();
            edits.accept_sticky(note).unwrap();
            document.set_edits("assistant", edits, cx);
        });
    }

    /// Runs the UI steps of `call` until it answers, or until the question shows.
    fn drive(&mut self, call: &mut Call, stop_at_question: bool) -> Option<Answer> {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            while let Ok(job) = call.jobs.try_recv() {
                // Not inside an update of the window: the step updates it itself.
                TestAppContext::update(self.cx, |cx| job(cx));
            }
            self.cx.run_until_parked();
            if let Ok(answer) = call.answer.try_recv() {
                self.cx.run_until_parked();
                return Some(answer);
            }
            if stop_at_question && self.dialog() == QUESTION {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the command neither asked nor answered");
    }

    fn asked(&mut self, call: &mut Call) {
        let early = self.drive(call, true);
        assert!(early.is_none(), "saved without a question: {early:?}");
    }

    fn answer(&mut self, call: &mut Call) -> Answer {
        self.drive(call, false).unwrap()
    }

    fn dialog(&mut self) -> Option<&'static str> {
        self.cx.read(|cx| self.viewer.read(cx).dialog_kind())
    }

    fn dirty(&mut self) -> bool {
        self.cx.read(|cx| self.shared.read(cx).dirty())
    }

    /// Nothing was written, the deletion is still an open edit, and the question is gone.
    fn unsaved(&mut self, answer: Answer) {
        assert!(answer.unwrap_err().message.contains("Nothing was saved"));
        assert!(self.dirty());
        assert_eq!(std::fs::read(&self.path).unwrap(), b"%PDF-1.4\n");
        assert_eq!(
            self.cx
                .read(|cx| self.shared.read(cx).agent_removals().len()),
            1
        );
        assert_ne!(self.dialog(), QUESTION);
    }
}

impl Drop for Case<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[gpui::test]
fn saving_the_assistants_deletion_asks_and_enter_keeps_the_file(cx: &mut TestAppContext) {
    let mut case = open("assistant-save-no", cx);
    case.delete_pages(true);
    let mut save = case.save();
    case.asked(&mut save);
    assert!(case.dirty(), "nothing is saved while the question is open");
    // The safe answer is the default.
    case.cx.simulate_keystrokes("enter");
    let answer = case.answer(&mut save);
    case.unsaved(answer);
}

#[gpui::test]
fn a_confirmed_save_of_the_assistants_deletion_saves_and_the_next_one_does_not_ask(
    cx: &mut TestAppContext,
) {
    let mut case = open("assistant-save-yes", cx);
    case.delete_pages(true);
    let mut save = case.save();
    case.asked(&mut save);
    case.cx.simulate_keystrokes("down enter");
    let saved = case.answer(&mut save).unwrap();
    assert_eq!(saved.result["saved"], true);
    assert!(!case.dirty());
    assert_eq!(case.dialog(), None);
    assert!(
        case.cx
            .read(|cx| case.shared.read(cx).agent_removals().is_empty())
    );
}

#[gpui::test]
fn a_repair_save_of_the_assistants_deletion_asks_too(cx: &mut TestAppContext) {
    let mut case = open("assistant-save-repair", cx);
    case.delete_pages(true);
    let mut save = case.call(repair(), Turn::default());
    case.asked(&mut save);
    case.cx.simulate_keystrokes("escape");
    let answer = case.answer(&mut save);
    case.unsaved(answer);
}

#[gpui::test]
fn an_ordinary_edit_or_the_users_own_deletion_saves_without_a_question(cx: &mut TestAppContext) {
    let mut case = open("assistant-save-plain", cx);
    case.annotate("Remark");
    case.cx.run_until_parked();
    assert!(case.dirty());
    let mut save = case.save();
    let saved = case.answer(&mut save).unwrap();
    assert_eq!(saved.result["saved"], true);
    assert!(!case.dirty());

    case.delete_pages(false);
    let mut save = case.save();
    let saved = case.answer(&mut save).unwrap();
    assert_eq!(saved.result["saved"], true);
    assert!(!case.dirty());
}

#[gpui::test]
fn assistant_stopped_during_save_cannot_add_a_deferred_bookmark(cx: &mut TestAppContext) {
    let mut case = open("assistant-stop-deferred", cx);
    case.annotate("Unpublished");
    case.shared.update(case.cx, |doc, cx| {
        let mut edits = doc.edits.clone().unwrap();
        edits.import_metadata(crate::history::metadata::Metadata {
            bookmarks: Some(vec![]),
            ..Default::default()
        });
        doc.set_edits("reader", edits, cx);
    });
    case.cx.run_until_parked();
    let scopes = Scopes::default();
    for stop in [false, true] {
        let binding = Binding {
            leave_unsaved: false,
            session: "chat".into(),
            turn: scopes.next_turn(),
            window: case.handle.window_id().as_u64(),
            guard: Guard {
                tab_id: "tab".into(),
                instance: None,
                content: None,
            },
        };
        scopes.bind(binding.clone());
        let before = case.shared.update(case.cx, |doc, _| {
            doc.saving = true;
            doc.edits.as_ref().unwrap().content()
        });
        let mut call = case.call(
            Command::Action {
                tab_id: None,
                id: "bookmarks.add".into(),
                input: serde_json::json!({"title":if stop {"Stopped"} else {"Allowed"},"page":1}),
                dry_run: false,
                scoped: true,
                edits: true,
            },
            Turn::of(&scopes, &binding),
        );
        case.step(&mut call);
        if stop {
            scopes.unbind("chat", binding.turn);
        }
        case.cx
            .update(|_, cx| case.shared.update(cx, |doc, _| doc.saving = false));
        let result = case.answer(&mut call);
        case.cx.read(|cx| {
            let edits = case.shared.read(cx).edits.as_ref().unwrap();
            let tree = edits.metadata().bookmarks.as_ref().unwrap();
            assert_eq!(tree.len(), 1, "{result:?}");
            assert_eq!(tree[0]["title"], "Allowed");
            assert_eq!(edits.content(), before + u64::from(!stop));
        });
        assert_eq!(result.is_err(), stop, "{result:?}");
    }
}

#[gpui::test]
fn a_question_ends_with_its_turn(cx: &mut TestAppContext) {
    let mut case = open("assistant-save-turn", cx);
    case.delete_pages(true);
    let scopes = Scopes::default();
    let binding = Binding {
        leave_unsaved: false,
        session: "chat".into(),
        turn: scopes.next_turn(),
        window: case.handle.window_id().as_u64(),
        guard: Guard {
            tab_id: "tab".into(),
            instance: None,
            content: None,
        },
    };
    scopes.bind(binding.clone());
    let mut save = case.call(Command::Save { tab_id: None }, Turn::of(&scopes, &binding));
    case.asked(&mut save);
    scopes.unbind("chat", binding.turn);
    let answer = case.answer(&mut save);
    case.unsaved(answer);
    assert_eq!(case.dialog(), None);
}

#[gpui::test]
fn a_question_ends_with_its_tab(cx: &mut TestAppContext) {
    let mut case = open("assistant-save-tab", cx);
    case.delete_pages(true);
    let mut save = case.save();
    case.asked(&mut save);
    // The tab strip's close button, as the shortcut waits for the dialog.
    case.handle
        .update(case.cx, |w, window, cx| {
            let tab = w.agent_tabs().1[0].0.clone();
            w.close_tab(&tab, window, cx);
        })
        .unwrap();
    case.cx.run_until_parked();
    // Closing asks its own question about the open edits, in place of this one.
    assert_eq!(case.dialog(), Some("confirm-close"));
    let answer = case.answer(&mut save);
    case.unsaved(answer);
}

/// The Assistant's Save is refused, and before it asks again another Save writes the document. That one is not
/// the Assistant's.
#[gpui::test]
fn another_save_does_not_answer_for_the_assistants(cx: &mut TestAppContext) {
    let mut case = open("assistant-save-other", cx);
    case.annotate("Remark");
    case.cx.run_until_parked();
    let mut save = case.save();
    let hold = |case: &mut Case, held: bool| {
        case.cx.update(|_, cx| {
            case.shared
                .update(cx, |document, _| document.correcting = held)
        });
    };
    hold(&mut case, true);
    case.step(&mut save);
    hold(&mut case, false);
    assert!(case.dirty(), "the Assistant's Save was refused");
    case.viewer.update_in(case.cx, |viewer, window, cx| {
        drop(viewer.agent_save(&Default::default(), window, cx));
    });
    case.cx.run_until_parked();
    assert!(!case.dirty(), "the other Save was written");
    case.answer(&mut save).unwrap_err();
}

fn action(id: &str) -> Command {
    Command::Action {
        tab_id: None,
        id: id.into(),
        input: serde_json::json!({}),
        dry_run: false,
        scoped: false,
        edits: false,
    }
}

/// The document has no place a Save may write to, so the reader chooses one. The Assistant's Save waits for that
/// and hears how it ended.
#[gpui::test]
fn a_save_that_needs_a_file_name_answers_after_the_choice(cx: &mut TestAppContext) {
    let mut case = open("assistant-save-unplaced", cx);
    for chosen in [None, Some(case.root.join("copy.pdf"))] {
        case.annotate("Remark");
        case.shared.update(case.cx, |document, _| {
            document.edits.as_ref().unwrap().set_unplaced()
        });
        case.cx.run_until_parked();
        let mut save = case.save();
        case.step(&mut save);
        case.cx.run_until_parked();
        assert!(case.cx.did_prompt_for_new_path());
        assert!(save.answer.try_recv().is_err(), "the reader still chooses");
        let path = chosen.clone();
        case.cx.simulate_new_path_selection(move |_| path);
        let answer = case.answer(&mut save);
        match chosen {
            None => assert!(answer.unwrap_err().message.contains("cancelled")),
            Some(path) => {
                let saved = answer.unwrap().result;
                assert_eq!(saved["saved"], true);
                assert_eq!(saved["savedPath"], *path.to_string_lossy());
            }
        }
    }
}

/// The window the action began in closes before the file is written. It is written all the same.
#[gpui::test]
fn a_save_as_answers_though_its_window_closed(cx: &mut TestAppContext) {
    answers_without_window("file.save_as", cx);
}

#[gpui::test]
fn a_repair_answers_though_its_window_closed(cx: &mut TestAppContext) {
    answers_without_window("file.repair_save", cx);
}

fn answers_without_window(id: &str, cx: &mut TestAppContext) {
    let mut case = open(&format!("assistant-window-{id}"), cx);
    case.annotate("Remark");
    case.cx.run_until_parked();
    let mut save = case.call(action(id), Turn::default());
    case.step(&mut save);
    let mut path = case.path.clone();
    if id == "file.save_as" {
        path = case.root.join("copy.pdf");
        let chosen = path.clone();
        case.cx.run_until_parked();
        case.cx.simulate_new_path_selection(move |_| Some(chosen));
    }
    case.handle
        .update(case.cx, |_, window, _| window.remove_window())
        .unwrap();
    let saved = case.answer(&mut save).unwrap().result;
    assert_eq!(saved["ok"], true);
    assert_eq!(saved["savedPath"], *path.to_string_lossy());
}

/// The user edits on while the Assistant's Save runs: it was written all the same, and says what is left.
#[gpui::test]
fn a_save_with_changes_made_meanwhile_is_no_failure(cx: &mut TestAppContext) {
    edit_on_during(Command::Save { tab_id: None }, "saved", cx);
}

#[gpui::test]
fn a_repair_with_changes_made_meanwhile_is_no_failure(cx: &mut TestAppContext) {
    edit_on_during(repair(), "repaired", cx);
}

fn edit_on_during(command: Command, written: &str, cx: &mut TestAppContext) {
    let mut case = open(&format!("assistant-{written}-meanwhile"), cx);
    case.annotate("Remark");
    case.cx.run_until_parked();
    let mut save = case.call(command, Turn::default());
    case.step(&mut save);
    assert!(case.cx.read(|cx| case.shared.read(cx).saving));
    case.annotate("Later");
    let saved = case.answer(&mut save).unwrap().result;
    assert_eq!(saved[written], true);
    assert_eq!(saved["pendingChangesAfterSave"], true);
    assert!(saved.get("recoveredChangesNotWritten").is_none());
    assert!(case.dirty());
}

/// The password protection goes only after a Yes, which holds for this open of the document.
#[gpui::test]
fn a_save_that_drops_the_protection_asks_until_the_user_agrees(cx: &mut TestAppContext) {
    let mut case = open("assistant-save-protected", cx);
    case.cx.update(|_, cx| {
        case.shared
            .update(cx, |document, _| document.protected = true)
    });
    let mut clean = case.save();
    let clean = case.answer(&mut clean).unwrap();
    assert_eq!(clean.result["saved"], false, "nothing to write");

    case.delete_pages(false);
    let mut save = case.save();
    case.asked(&mut save);
    case.cx.simulate_keystrokes("enter");
    let refused = case.answer(&mut save).unwrap_err();
    assert!(refused.message.contains("Nothing was saved"));
    assert!(case.dirty());

    let mut save = case.save();
    case.asked(&mut save);
    case.cx.simulate_keystrokes("down enter");
    assert_eq!(case.answer(&mut save).unwrap().result["saved"], true);
    assert!(!case.dirty());
    assert!(
        !case
            .cx
            .read(|cx| case.shared.read(cx).asks_before_save(false, cx))
    );
}

#[gpui::test]
fn save_log_leaves_the_protected_save_question_and_quit_can_be_cancelled(cx: &mut TestAppContext) {
    let mut case = open("quit-protected-save-log", cx);
    case.cx.update(|_, cx| {
        case.shared
            .update(cx, |document, _| document.protected = true)
    });
    case.delete_pages(false);
    case.cx.update(|_, cx| quit(cx));
    case.cx.run_until_parked();
    assert_eq!(case.dialog(), Some("confirm-close"));
    case.cx.update(|window, cx| window.draw(cx).clear(cx));
    let save = case.cx.debug_bounds("dialog-button-1").unwrap();
    case.cx
        .simulate_click(save.center(), gpui::Modifiers::none());
    case.cx.run_until_parked();
    assert_eq!(case.dialog(), Some("unprotected"));
    case.cx
        .update(|_, cx| cx.dispatch_action(&crate::shell::commands::SaveLog));
    case.cx.run_until_parked();
    assert_eq!(case.dialog(), Some("unprotected"));
    case.cx.simulate_keystrokes("escape");
    case.cx.run_until_parked();
    assert!(!case.cx.read(is_quitting));
    assert!(case.dirty());
    case.cx.update(|_, cx| quit(cx));
    case.cx.run_until_parked();
    assert_eq!(case.dialog(), Some("confirm-close"));
    case.cx.simulate_keystrokes("escape");
    case.cx.run_until_parked();
    assert!(!case.cx.read(is_quitting));
}

/// While an update handoff seals editing, the MCP bridge refuses every mutating command and Save
/// with an honest error, keeps passive reads working, and late commit refusals never report
/// `"updated": true`.
#[gpui::test]
fn mcp_refuses_mutations_and_save_while_sealed_allows_reads_and_never_reports_updated(
    cx: &mut TestAppContext,
) {
    use crate::application::update::{StateSummary, test_support};

    let mut case = open("seal-mcp-bridge", cx);
    case.annotate("Before seal");
    case.shared.update(case.cx, |document, cx| {
        let mut edits = document.edits.clone().unwrap();
        edits.import_metadata(crate::history::metadata::Metadata {
            opening: Some(crate::history::metadata::Opening(None)),
            ..crate::history::metadata::Metadata::default()
        });
        document.set_edits("assistant", edits, cx);
    });
    case.cx.run_until_parked();

    let note_id = case.cx.read(|cx| {
        case.shared
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .live()
            .next()
            .unwrap()
            .identity
            .id
            .clone()
    });

    case.cx.update(|_, cx| {
        test_support::install_mock(
            StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
    });

    // 1. Bridge refuses Save while sealed.
    let mut save = case.save();
    let save_err = case.answer(&mut save).unwrap_err();
    assert!(
        save_err.message.contains("restarting"),
        "expected restarting refusal, got: {}",
        save_err.message
    );
    assert!(case.dirty(), "sealed Save must not write");

    // 2. Bridge refuses mutating actions while sealed.
    let mut mutate = case.call(
        Command::Action {
            tab_id: None,
            id: "annotation.update_note".into(),
            input: serde_json::json!({ "annotationId": note_id, "text": "Blocked" }),
            dry_run: false,
            scoped: false,
            edits: true,
        },
        Turn::default(),
    );
    let mutate_err = case.answer(&mut mutate).unwrap_err();
    assert!(
        mutate_err.message.contains("restarting"),
        "expected restarting refusal, got: {}",
        mutate_err.message
    );

    // 3. Bridge keeps passive reads working while sealed.
    let mut read = case.call(
        Command::Action {
            tab_id: None,
            id: "annotation.list".into(),
            input: serde_json::json!({}),
            dry_run: false,
            scoped: false,
            edits: false,
        },
        Turn::default(),
    );
    let listed = case.answer(&mut read).expect("passive read must succeed");
    assert!(listed.result.is_object());

    // 4. Late commit refusals inside agent_action never answer `"updated": true`.
    let update_args: serde_json::Map<String, serde_json::Value> = serde_json::from_value(
        serde_json::json!({ "annotationId": note_id, "text": "Late blocked" }),
    )
    .unwrap();
    let meta_args: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({ "page": 2 })).unwrap();
    let (note_res, meta_res) = case.viewer.update_in(case.cx, |viewer, window, cx| {
        (
            viewer.agent_action("annotation.update_note", &update_args, false, window, cx),
            viewer.agent_action("document.set_opening_page", &meta_args, false, window, cx),
        )
    });
    let note_err = note_res
        .err()
        .expect("late refused annotation.update_note must return Err, never updated=true");
    assert!(
        note_err.contains("restarting"),
        "expected restarting refusal from agent_edit, got: {note_err}"
    );
    let meta_err = meta_res
        .err()
        .expect("late refused document.set_opening_page must return Err, never updated=true");
    assert!(
        meta_err.contains("restarting"),
        "expected restarting refusal from agent_set_metadata, got: {meta_err}"
    );
}

#[gpui::test]
fn stop_save_preset_refuses_a_model_save_before_publication(cx: &mut TestAppContext) {
    let mut case = open("assistant-preset-save", cx);
    case.annotate("Review me");
    let scopes = Scopes::default();
    let binding = Binding {
        session: "chat".into(),
        leave_unsaved: true,
        turn: scopes.next_turn(),
        window: case.handle.window_id().as_u64(),
        guard: Guard {
            tab_id: "tab".into(),
            instance: None,
            content: None,
        },
    };
    scopes.bind(binding.clone());
    for command in [
        Command::Save { tab_id: None },
        repair(),
        action("file.save_as"),
    ] {
        let mut call = case.call(command, Turn::of(&scopes, &binding));
        let reason = case.answer(&mut call).unwrap_err().message;
        assert!(reason.contains("unsaved"), "{reason}");
        assert!(case.dirty());
        assert_eq!(std::fs::read(&case.path).unwrap(), b"%PDF-1.4\n");
        assert_eq!(case.dialog(), None);
    }
}

#[gpui::test]
fn hidden_scoped_text_markup_edits_bound_tab_without_changing_focus_while_visual_actions_stay_guarded(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("assistant-hidden-markup");
    let path_a = root.join("a.pdf");
    let path_b = root.join("b.pdf");
    std::fs::write(&path_a, b"%PDF-1.4\n").unwrap();
    std::fs::write(&path_b, b"%PDF-1.4\n").unwrap();
    let (shared_a, shared_b) = cx.update(|cx| {
        let options = test_session(cx);
        let make_seed = |path: &PathBuf, cx: &mut App| {
            let opened = cx
                .global::<Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![PAGE; 2]);
            let revision = crate::engine::file_revision(path).unwrap();
            let mut edits = PilotEdit::new(path.clone(), None);
            edits.set_fake_publish_for_test();
            edits.import(vec![], &revision).unwrap();
            let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
            let mut seed = Seed::opened(Ok(opened));
            seed.tab.shared = Some(shared.clone());
            (shared, seed)
        };
        let (shared_a, seed_a) = make_seed(&path_a, cx);
        let (shared_b, seed_b) = make_seed(&path_b, cx);
        window::open(options, vec![seed_a, seed_b], None, cx);
        (shared_a, shared_b)
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let tabs: Vec<(String, Entity<Viewer>)> = handle
        .update(cx, |w, _, _| {
            w.agent_tabs()
                .1
                .into_iter()
                .map(|(id, _, _, v)| (id.clone(), v.clone()))
                .collect()
        })
        .unwrap();
    let (tab_a, viewer_a) = tabs[0].clone();
    let (tab_b, _) = tabs[1].clone();
    let visual_cx = VisualTestContext::from_window(handle.window(), cx).into_mut();
    handle
        .update(visual_cx, |w, window, cx| {
            w.activate_tab(&tab_b, window, cx);
            window.activate_window();
        })
        .unwrap();
    visual_cx.run_until_parked();
    let active_tab = |vcx: &mut VisualTestContext| {
        vcx.read(|cx| handle.read(cx).unwrap().agent_tabs().0.cloned())
    };
    assert_eq!(active_tab(visual_cx).as_deref(), Some(tab_b.as_str()));
    let focused_before = visual_cx.update(|window, cx| window.focused(cx));
    assert!(focused_before.is_some());

    let state_a = visual_cx.read(|cx| viewer_a.read(cx).agent_tab(cx));
    let scopes = Scopes::default();
    let binding = Binding {
        session: "chat".into(),
        leave_unsaved: false,
        turn: scopes.next_turn(),
        window: handle.window_id().as_u64(),
        guard: Guard {
            tab_id: tab_a.clone(),
            instance: state_a.instance,
            content: state_a.content,
        },
    };
    scopes.bind(binding.clone());
    let run_scoped = |vcx: &mut VisualTestContext, command: Command, guard: Guard| -> Answer {
        let (send, mut jobs) = unbounded();
        let (answered, answer) = mpsc::channel();
        let window_id = handle.window_id().as_u64();
        let turn = Turn::of(&scopes, &binding);
        std::thread::spawn(move || {
            let ran = Bridge::new(send).run(
                Some(window_id),
                command,
                Some(guard),
                &turn,
                &Cancel::default(),
            );
            let _ = answered.send(ran);
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            while let Ok(job) = jobs.try_recv() {
                TestAppContext::update(vcx, |cx| job(cx));
            }
            vcx.run_until_parked();
            if let Ok(result) = answer.try_recv() {
                vcx.run_until_parked();
                return result;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("scoped bridge command did not answer");
    };

    let markup = run_scoped(
        visual_cx,
        Command::Action {
            tab_id: Some(tab_a.clone()),
            id: "annotation.create_text_markup".into(),
            input: serde_json::json!({
                "text": "Alpha",
                "matchedText": "Alpha",
                "page": 1,
                "markup": "highlight",
                "quads": [[72.0, 720.0, 120.0, 720.0, 72.0, 708.0, 120.0, 708.0]]
            }),
            dry_run: false,
            scoped: true,
            edits: true,
        },
        binding.guard.clone(),
    )
    .expect("hidden scoped text markup should succeed");
    assert_eq!(markup.result["created"], true);
    assert_eq!(markup.result["targetTabId"], tab_a);
    assert_eq!(active_tab(visual_cx).as_deref(), Some(tab_b.as_str()));
    assert_eq!(
        visual_cx.update(|window, cx| window.focused(cx)),
        focused_before
    );
    assert!(visual_cx.read(|cx| shared_a.read(cx).dirty()));
    assert_eq!(
        visual_cx.read(|cx| shared_a.read(cx).edits.as_ref().unwrap().live().count()),
        1
    );
    assert!(!visual_cx.read(|cx| shared_b.read(cx).dirty()));
    assert_eq!(
        visual_cx.read(|cx| shared_b.read(cx).edits.as_ref().unwrap().live().count()),
        0
    );

    let next_guard = markup.successor.expect("markup must advance guard");
    for guarded in ["annotation.create_note", "page_ops.insert_pages"] {
        let error = run_scoped(
            visual_cx,
            Command::Action {
                tab_id: Some(tab_a.clone()),
                id: guarded.into(),
                input: serde_json::json!({}),
                dry_run: false,
                scoped: true,
                edits: true,
            },
            next_guard.clone(),
        )
        .unwrap_err();
        assert!(
            error.message.contains("to be visible"),
            "{guarded} must still require a visible tab, got: {}",
            error.message
        );
    }
    assert_eq!(active_tab(visual_cx).as_deref(), Some(tab_b.as_str()));
    assert_eq!(
        visual_cx.update(|window, cx| window.focused(cx)),
        focused_before
    );
    let _ = std::fs::remove_dir_all(&root);
}
