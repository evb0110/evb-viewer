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
        self.cx.update(|_, cx| {
            self.shared.update(cx, |document, cx| {
                let read = document.generation;
                document.commit_pages_for_test(PageMap::delete(3, &[1]).unwrap(), vec![], cx);
                if by_agent {
                    document.changed_by_agent(read, cx);
                }
            });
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
        self.cx.update(|_, cx| {
            self.shared.update(cx, |document, cx| {
                let mut edits = document.edits.clone().unwrap();
                let mut note = NoteDraft::sticky(0, PAGE, [30., 150.], "#ffd400").unwrap();
                note.text = text.into();
                edits.accept_sticky(note).unwrap();
                document.set_edits("assistant", edits, cx);
            });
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
fn a_question_ends_with_its_turn(cx: &mut TestAppContext) {
    let mut case = open("assistant-save-turn", cx);
    case.delete_pages(true);
    let scopes = Scopes::default();
    let binding = Binding {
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
        drop(viewer.agent_save(window, cx));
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
        case.cx.update(|_, cx| {
            case.shared.update(cx, |document, _| {
                document.edits.as_ref().unwrap().set_unplaced()
            });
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

/// The app has written what the next start brings back, and is about to end.
#[gpui::test]
fn the_assistant_neither_saves_nor_starts_ocr_while_the_app_restarts(cx: &mut TestAppContext) {
    use crate::application::update::{StateSummary, test_support};
    let mut case = open("assistant-save-restart", cx);
    case.delete_pages(false);
    case.cx.update(|_, cx| {
        let version = "0.2.0".into();
        test_support::install_mock(StateSummary::Rechecking { version }, cx);
    });
    let ocr = Command::Action {
        tab_id: None,
        id: "ocr.start".into(),
        input: serde_json::json!({}),
        dry_run: false,
        scoped: false,
        edits: true,
    };
    for command in [Command::Save { tab_id: None }, ocr] {
        let mut call = case.call(command, Turn::default());
        let refused = case.drive(&mut call, false).unwrap().unwrap_err();
        assert!(
            refused.message.contains("restarting to install"),
            "{refused:?}"
        );
    }
    case.cx.read(|cx| {
        let shared = case.shared.read(cx);
        assert!(shared.dirty() && !shared.saving && !shared.ocr.active());
    });

    // The restart is given up: the same Save lands.
    case.cx.update(|_, cx| {
        let version = "0.2.0".into();
        test_support::set_state(StateSummary::Ready { version }, cx);
    });
    let mut call = case.save();
    assert!(case.drive(&mut call, false).unwrap().is_ok());
    assert!(!case.cx.read(|cx| case.shared.read(cx).dirty()));
}

fn show(id: &str) -> Command {
    Command::Action {
        tab_id: None,
        id: id.into(),
        input: serde_json::json!({}),
        dry_run: false,
        scoped: false,
        edits: false,
    }
}

/// The question of the restart is the user's: no client may close it, not even by showing a tab again.
#[gpui::test]
fn the_assistant_cannot_call_a_restart_off(cx: &mut TestAppContext) {
    use crate::application::update::{StateSummary, test_support};
    let mut case = open("assistant-restart-question", cx);
    case.delete_pages(false);
    let tab = TestAppContext::update(case.cx, |cx| {
        let version = "0.2.0".into();
        test_support::install_mock(StateSummary::Preserving { version }, cx);
        // Nothing keeps this document, so the restart asks about it.
        let decision = case.handle.update(cx, |workspace, window, cx| {
            let answers = Default::default();
            workspace.prepare_close(close::Scope::UpdateRestart, &answers, window, cx)
        });
        assert_eq!(decision.unwrap(), close::Decision::Prompted);
        case.handle.read(cx).unwrap().agent_tabs().1[0].0.clone()
    });
    case.cx.run_until_parked();
    let question = Some("confirm-close");
    assert_eq!(case.dialog(), question);
    for command in [
        Command::ActivateTab { tab_id: tab },
        Command::GoToPage {
            tab_id: None,
            page: 2,
        },
        show("ui.close_popups"),
        show("ocr.open_popup"),
        show("document.capture_page_image"),
    ] {
        let mut call = case.call(command.clone(), Turn::default());
        let refused = case.drive(&mut call, false).unwrap().unwrap_err();
        assert!(
            refused.message.contains("restarting to install"),
            "{command:?}: {refused:?}"
        );
        assert_eq!(case.dialog(), question, "{command:?}");
    }
    let mut read = case.call(show("annotation.list"), Turn::default());
    assert!(
        case.drive(&mut read, false).unwrap().is_ok(),
        "reading goes on"
    );
    assert_eq!(case.dialog(), question);
}

/// A client may close dialogs while a restart is postponed, but not the one that would cancel it.
#[gpui::test]
fn the_assistant_cannot_cancel_a_postponed_restart(cx: &mut TestAppContext) {
    use crate::application::update::{StateSummary, test_support};
    let mut case = open("assistant-restart-postponed", cx);
    TestAppContext::update(case.cx, |cx| {
        let version = "0.2.0".into();
        let refusal = false;
        test_support::install_mock(StateSummary::Held { version, refusal }, cx);
        assert!(open_updates_dialog(cx));
    });
    case.cx.run_until_parked();
    let shown = case.dialog();
    assert!(shown.is_some());
    let mut close = case.call(show("ui.close_popups"), Turn::default());
    let refused = case.drive(&mut close, false).unwrap().unwrap_err();
    assert!(refused.message.contains("postponed update"), "{refused:?}");
    assert_eq!(case.dialog(), shown);
}
