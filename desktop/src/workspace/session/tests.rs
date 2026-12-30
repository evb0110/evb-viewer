use super::*;
use crate::{
    field,
    shell::settings::Settings,
    store::kept_notices::{KeptCause, KeptOriginal},
};
use gpui::AppContext;

mod ahead;
mod assistant_save;
mod channel_switch_quiet;
mod pictures;
mod quit_in_front;
mod recovery;
mod scan_results;
mod unknown_place;
mod update_restart;

/// Deletes the folder of a session whose windows are still open. The checkpoint thread would
/// otherwise write into it while it goes.
fn delete_profile(root: &Path, cx: &mut gpui::TestAppContext) {
    let written = cx.update(|cx| checkpoints_written(cx));
    // Whether the writes succeeded does not matter: one test makes them fail.
    futures::executor::block_on(written).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

/// Sets the session's profile folder. Without one, new whiteboards go to a shared temporary folder.
pub(in crate::workspace) fn use_profile(root: Option<PathBuf>, cx: &mut App) {
    cx.global_mut::<Session>().profile = root;
}

pub(crate) fn test_session(cx: &mut App) -> Options {
    crate::field::install(cx);
    cx.set_global(Settings::load(None));
    crate::ui::install(cx);
    crate::application::install_test_workspace(cx);
    crate::assistant::runtime::install_with(None, true, vec![], cx);
    let options = Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
        // Keep inactive tabs warm. An evicted inert reader cannot reopen without the engine.
        memory: Some(16 << 30),
    };
    install(
        None,
        None,
        Recent::load(None, false).unwrap(),
        options.clone(),
        (900., 672.),
        cx,
    );
    crate::shell::install(cx);
    options
}

#[gpui::test]
fn assistant_provider_notice_never_covers_input_or_send_at_minimum_window(
    cx: &mut gpui::TestAppContext,
) {
    use crate::assistant::{
        panel,
        providers::{Driver, Instance},
        runtime::{self, Assistant, Catalog},
    };
    use crate::shell::settings::PreferenceEdit;
    use gpui::EntityInputHandler;

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("document.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        runtime::install_with(Some(root.path().to_path_buf()), true, vec![], cx);
        assert!(runtime::enabled(cx));
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut visual = gpui::VisualTestContext::from_window(handle.window(), cx);
    visual.simulate_resize(gpui::size(gpui::px(480.), gpui::px(320.)));
    handle
        .update(&mut visual, |workspace, window, cx| {
            let tab = workspace.agent_tabs().0.unwrap().clone();
            let viewer = workspace.active_viewer().cloned().unwrap();
            panel::toggle(Some(tab), Some(viewer), window, cx);
            let assistant = cx.global_mut::<Assistant>();
            assistant.instances = Some(Vec::new());
            assistant.selected = None;
            assistant.instances_error = Some(
                "The selected provider could not connect. Check its configuration and try again. "
                    .repeat(6),
            );
            cx.refresh_windows();
        })
        .unwrap();
    visual.simulate_accessibility_activation();
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let status = visual.debug_bounds("status-bar").expect("status bar");
    let input = visual
        .debug_bounds("assistant-composer-input")
        .expect("input");
    let send = visual.debug_bounds("assistant-send").expect("Send");
    assert!(
        input.bottom() <= status.top() + gpui::px(1.),
        "input {input:?} overlaps status {status:?}"
    );
    assert!(
        send.bottom() <= status.top() + gpui::px(1.),
        "Send {send:?} overlaps status {status:?}"
    );
    assert!(input.size.height > gpui::px(0.) && send.size.height > gpui::px(0.));
    let check_button = |window: &gpui::Window, cx: &App, key: &'static str, disabled: bool| {
        let label = cx.global::<Settings>().active.strings.text(key);
        let nodes = crate::ui::a11y_nodes(window);
        let node = nodes
            .values()
            .find(|n| n["aria"]["role"] == "Button" && n["aria"]["label"] == label)
            .expect("Send accessibility node");
        // The debug tree leaves out the disabled mark, but a disabled button has no Click action.
        let clickable = node["aria"]["on_action"].to_string().contains("Click");
        assert_eq!(!clickable, disabled, "{node:?}");
    };
    visual.update(|window, cx| check_button(window, cx, "assistant.instanceMissing", true));

    // Same real view, now a ready synthetic provider: empty input is disabled;
    // a draft is enabled, not just an aria label change. No provider is launched.
    visual.update(|window, cx| {
        let assistant = cx.global_mut::<Assistant>();
        assistant.instances = Some(vec![Instance {
            id: "test-provider".into(),
            driver: Driver::Codex,
            display_name: "Test provider".into(),
            accent_color: None,
            enabled: true,
            binary_path: None,
            home_path: None,
            shadow_home_path: None,
            launch_args: None,
            launch_args_secret: false,
            launch_args_blob: false,
            environment: vec![],
            custom_models: vec![],
            hidden_models: vec![],
            customized: true,
        }]);
        assistant.selected = Some("test-provider".into());
        assistant
            .catalogs
            .insert("test-provider".into(), Catalog::Ready(Vec::new()));
        for panel in assistant.panels.values_mut() {
            panel.instance = None;
        }
        cx.refresh_windows();
        window.draw(cx).clear(cx);
        check_button(window, cx, "assistant.emptyDraft", true);
        let field = cx
            .global::<Assistant>()
            .panels
            .values()
            .find(|p| p.open)
            .unwrap()
            .field
            .clone();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "a draft", window, cx)
        });
        window.draw(cx).clear(cx);
        check_button(window, cx, "assistant.send", false);
    });
}

fn assistant_with_attachment(
    cx: &mut gpui::TestAppContext,
) -> (
    tempfile::TempDir,
    gpui::VisualTestContext,
    crate::assistant::chat::DocumentTab,
    gpui::Entity<field::Field>,
) {
    use crate::assistant::{
        panel,
        providers::{Driver, Instance},
        runtime::{self, Assistant, Catalog},
    };
    use crate::shell::settings::PreferenceEdit;

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("document.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        runtime::install_with(Some(root.path().to_path_buf()), true, vec![], cx);
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut visual = gpui::VisualTestContext::from_window(handle.window(), cx);
    handle
        .update(&mut visual, |workspace, window, cx| {
            let tab = workspace.agent_tabs().0.unwrap().clone();
            let viewer = workspace.active_viewer().cloned().unwrap();
            panel::toggle(Some(tab), Some(viewer), window, cx);
            let assistant = cx.global_mut::<Assistant>();
            assistant.instances = Some(vec![Instance {
                id: "test-provider".into(),
                driver: Driver::Codex,
                display_name: "Test provider".into(),
                accent_color: None,
                enabled: true,
                binary_path: Some(root.path().join("provider-does-not-exist")),
                home_path: None,
                shadow_home_path: None,
                launch_args: None,
                launch_args_secret: false,
                launch_args_blob: false,
                environment: vec![],
                custom_models: vec![],
                hidden_models: vec![],
                customized: true,
            }]);
            assistant.selected = Some("test-provider".into());
            assistant
                .catalogs
                .insert("test-provider".into(), Catalog::Ready(Vec::new()));
            for panel in assistant.panels.values_mut() {
                panel.instance = None;
            }
            cx.refresh_windows();
        })
        .unwrap();
    visual.simulate_accessibility_activation();
    visual.run_until_parked();
    let (owner, field) = visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(runtime::chats(cx).is_some());
        let owner = cx
            .global::<Assistant>()
            .panels
            .iter()
            .find(|(_, p)| p.open)
            .unwrap()
            .0
            .clone();
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        let mut png = Vec::new();
        image::RgbImage::new(2, 2)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            png,
        )));
        window.focus(&gpui::Focusable::focus_handle(field.read(cx), cx), cx);
        window.draw(cx).clear(cx);
        (owner, field)
    });
    visual.dispatch_action(crate::field::Paste);
    (root, visual, owner, field)
}

#[gpui::test]
fn assistant_does_not_send_an_image_while_composing_text(cx: &mut gpui::TestAppContext) {
    use crate::assistant::{panel, runtime::Assistant};
    use gpui::EntityInputHandler;
    let (_root, mut visual, owner, field) = assistant_with_attachment(cx);
    visual.update(|window, cx| {
        assert_eq!(cx.global::<Assistant>().panels[&owner].images.len(), 1);
        field.update(cx, |f, cx| {
            f.replace_and_mark_text_in_range(None, "あ", None, window, cx)
        });
        assert!(field.read(cx).entry().is_none());
        window.draw(cx).clear(cx);
        // The action must also refuse an accessibility/keyboard send that arrived
        // from a frame before the control was disabled.
    });
    visual.dispatch_action(panel::SendMessage);
    visual.update(|window, cx| {
        assert!(
            field.read(cx).entry().is_none(),
            "unfinished composition was cleared"
        );
        assert_eq!(cx.global::<Assistant>().panels[&owner].images.len(), 1);
        window.draw(cx).clear(cx);
        let label = cx
            .global::<Settings>()
            .active
            .strings
            .text("assistant.emptyDraft");
        let nodes = crate::ui::a11y_nodes(window);
        // The debug tree leaves out the disabled mark, but a disabled button has no Click action.
        assert!(nodes.values().any(|node| {
            node["aria"]["role"] == "Button"
                && node["aria"]["label"] == label
                && !node["aria"]["on_action"].to_string().contains("Click")
        }));
    });
}

#[gpui::test]
fn assistant_keeps_the_message_and_image_until_restart_is_cancelled(cx: &mut gpui::TestAppContext) {
    use crate::application::update::{self, StateSummary, test_support};
    use crate::assistant::{
        chat::{Key, Status},
        providers::Driver,
        runtime::{self, Assistant},
    };
    use gpui::EntityInputHandler;
    let (_root, mut visual, owner, field) = assistant_with_attachment(cx);
    let key = visual.update(|window, cx| {
        let key = Key {
            instance: runtime::selected_for(&owner, cx).unwrap(),
            owner: owner.clone(),
        };
        field.update(cx, |f, cx| {
            f.replace_text_in_range(None, "Keep this", window, cx)
        });
        test_support::install_mock(
            StateSummary::Rechecking {
                version: "0.2.1".into(),
            },
            cx,
        );
        window.draw(cx).clear(cx);
        key
    });
    let untouched = |cx: &App| {
        let assistant = cx.global::<Assistant>();
        assert!(
            assistant
                .chats
                .as_ref()
                .and_then(|c| c.get(&key))
                .is_none_or(|c| c.queued().is_empty())
        );
        assert_eq!(field.read(cx).text(), "Keep this");
        assert_eq!(assistant.panels[&owner].images.len(), 1);
    };
    let preset_at = visual
        .debug_bounds("add-bookmarks")
        .expect("missing add-bookmarks")
        .center();
    visual.simulate_click(preset_at, gpui::Modifiers::none());
    visual.read(untouched);
    visual.update(|window, cx| {
        runtime::chats(cx)
            .unwrap()
            .open_for_test(&key, Driver::Codex)
            .status = Status::Streaming;
        window.draw(cx).clear(cx);
    });
    visual.simulate_keystrokes("enter");
    visual.read(untouched);
    let send_at = visual
        .debug_bounds("assistant-send")
        .expect("missing assistant-send")
        .center();
    visual.simulate_click(send_at, gpui::Modifiers::none());
    visual.read(untouched);
    visual.update(|window, cx| {
        let label = cx
            .global::<Settings>()
            .active
            .strings
            .text("updates.restartingStatus");
        assert!(
            crate::ui::a11y_nodes(window)
                .values()
                .any(|node| node["aria"]["role"] == "Button"
                    && node["aria"]["label"] == label
                    && !node["aria"]["on_action"].to_string().contains("Click"))
        );
        test_support::set_state(
            StateSummary::Held {
                version: "0.2.1".into(),
                key: "updates.restartHeldDescription",
            },
            cx,
        );
        update::perform(update::Command::Cancel, cx);
        window.focus(&gpui::Focusable::focus_handle(field.read(cx), cx), cx);
        window.draw(cx).clear(cx);
    });
    visual.simulate_keystrokes("enter");
    visual.read(|cx| {
        let assistant = cx.global::<Assistant>();
        assert_eq!(
            assistant
                .chats
                .as_ref()
                .unwrap()
                .get(&key)
                .unwrap()
                .queued(),
            vec!["Keep this"]
        );
        assert!(field.read(cx).text().is_empty());
        assert!(assistant.panels[&owner].images.is_empty());
    });
}

#[gpui::test]
fn update_health_waits_for_a_painted_start_without_a_document_request(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::update::{self, StateSummary, test_support};

    cx.update(|cx| {
        let options = test_session(cx);
        test_support::install_mock(StateSummary::Idle, cx);
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, cx| {
        update::set_empty_start(false, cx);
        update::set_empty_start(true, cx);
        window.refresh();
        window.draw(cx).clear(cx);
        assert!(!test_support::launched(cx));
        test_support::install_mock(StateSummary::Idle, cx);
        update::set_empty_start(true, cx);
        assert!(!test_support::launched(cx));
        window.refresh();
        window.draw(cx).clear(cx);
        assert!(test_support::launched(cx));
    });
}

#[gpui::test]
fn an_update_can_launch_from_a_preserved_start_tab(cx: &mut gpui::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, writes) = mpsc::channel();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    cx.update(write_checkpoints);
    write_queued(&writes, &checkpoints);
    assert_eq!(checkpoints.plan_claim().unwrap().windows.len(), 1);

    let restarted = cx.new_app();
    let (sender, _writes) = mpsc::channel();
    let options = restarted.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints),
        });
        options
    });
    let eligible = std::rc::Rc::new(std::cell::Cell::new(None));
    let result = eligible.clone();
    restarted
        .spawn(async move |mut cx| result.set(Some(start(options, None, &mut cx).await)))
        .detach();
    restarted.run_until_parked();
    assert_eq!(eligible.get(), Some(true));
}

#[gpui::test]
fn partial_restore_warns_and_keeps_the_unmapped_window(cx: &mut gpui::TestAppContext) {
    use crate::store::drill::testing as hooks;
    let root = tempfile::tempdir().unwrap();
    let checkpoints = Checkpoints::new(Store::open(root.path()).unwrap());
    let (sender, writes) = mpsc::channel();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        for _ in 0..2 {
            window::open(options.clone(), vec![Seed::blank()], None, cx);
        }
    });
    cx.run_until_parked();
    cx.update(write_checkpoints);
    write_queued(&writes, &checkpoints);
    assert_eq!(checkpoints.plan_claim().unwrap().windows.len(), 2);

    let restarted = cx.new_app();
    let (sender, _writes) = mpsc::channel();
    let options = restarted.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        options
    });
    let mut opened = false;
    hooks::on("open-workspace-window", move || {
        if std::mem::replace(&mut opened, true) {
            return Err(std::io::Error::other("no more windows"));
        }
        Ok(())
    });
    restarted
        .spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    restarted.run_until_parked();
    hooks::clear();
    assert_eq!(checkpoints.plan_claim().unwrap().windows.len(), 2);
    restarted.read(|cx| {
        let windows = workspaces(cx);
        assert_eq!(windows.len(), 1);
        let strings = &cx.global::<Settings>().active.strings;
        let warning = strings.text("errors.workspace.sessionRestoreDescription");
        assert_eq!(windows[0].read(cx).unwrap().notice_texts(), [warning]);
    });
}

/// Starts again after a session whose one file has gone since. The rest must outlive the test.
fn start_without_its_file(
    cx: &mut gpui::TestAppContext,
) -> (gpui::TestAppContext, impl Sized + use<>) {
    cx.executor().allow_parking();
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let checkpoints = Checkpoints::new(store);
    let path = root.path().join("gone.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let (sender, writes) = mpsc::channel();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        let page = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        let readers = &cx.global::<Session>().readers;
        let opened = readers.inert_pdf(path.clone(), page);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();
    cx.update(write_checkpoints);
    write_queued(&writes, &checkpoints);
    std::fs::remove_file(&path).unwrap();

    let restarted = cx.new_app();
    let (sender, later_writes) = mpsc::channel();
    let options = restarted.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints),
        });
        options
    });
    restarted
        .spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    restarted.run_until_parked();
    (restarted, (root, later_writes))
}

/// The update does not depend on last time's files: one that is gone holds no work back.
#[gpui::test]
fn an_update_can_restart_after_a_restored_file_is_gone(cx: &mut gpui::TestAppContext) {
    let (restarted, _kept) = start_without_its_file(cx);
    let viewer = restarted.read(|cx| {
        let window = workspaces(cx)[0].read(cx).unwrap();
        window.agent_tabs().1[0].3.clone()
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !restarted.read(|cx| viewer.read(cx).settled()) {
        assert!(!restarted.read(can_restart), "the tab is still opening");
        assert!(
            std::time::Instant::now() < deadline,
            "the missing file was never reported"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
        restarted.run_until_parked();
    }
    restarted.run_until_parked();
    restarted.read(|cx| {
        assert!(!viewer.read(cx).opened_ok());
        assert!(can_restart(cx));
        assert!(
            cx.global::<Session>().inspected.is_none(),
            "a start with a missing file is no evidence for the update"
        );
    });
}

#[gpui::test]
fn recovered_export_is_named_until_its_notice_is_dismissed(cx: &mut gpui::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    let out = root.path().join("out");
    crate::output::Cut::new(out.clone(), &profile, "export-installed");
    std::fs::remove_file(out.join("old.tif")).unwrap();
    std::fs::write(out.join("old.tif"), b"other program").unwrap();
    // This second journal has a kept original but no missing output. Dismissing
    // the partial batch must leave that separate receipt alone.
    let other = root.path().join("other");
    crate::output::Cut::new(other.clone(), &profile, "export-installed#2");
    for launch in 0..4 {
        let app = cx.new_app();
        let options = app.update(|cx| {
            let options = test_session(cx);
            use_profile(Some(profile.clone()), cx);
            options
        });
        app.spawn(async move |mut cx| start(options, None, &mut cx).await)
            .detach();
        app.run_until_parked();
        app.update(|cx| {
            let window = workspaces(cx)[0];
            let texts = window.read(cx).unwrap().notice_texts();
            let index = texts.iter().position(|text| text.contains("new.tif"));
            assert_eq!(index.is_some(), launch < 2, "launch {launch}: {texts:?}");
            if let Some(i) = index {
                assert!(texts[i].contains("old (original).tif"));
            }
            let other = texts
                .iter()
                .position(|text| text.contains("old (original).tif") && !text.contains("new.tif"));
            assert_eq!(other.is_some(), launch < 3, "launch {launch}: {texts:?}");
            if launch == 1 || launch == 2 {
                let index = if launch == 1 { index } else { other };
                window
                    .update(cx, |w, _, cx| w.dismiss_notice(index.unwrap(), cx))
                    .unwrap();
            }
        });
        app.run_until_parked();
    }
    assert_eq!(
        std::fs::read(other.join("old (original).tif")).unwrap(),
        b"old"
    );
    assert_eq!(
        std::fs::read(out.join("old (original).tif")).unwrap(),
        b"old"
    );
    assert_eq!(
        std::fs::read(out.join("old.tif")).unwrap(),
        b"other program"
    );
}

/// The drive answers as soon as the reader sees the window. The original must
/// then come back in this session, without asking the reader to restart.
#[gpui::test]
fn an_export_drive_that_answers_after_the_window_opens_recovers_in_this_session(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::reach::drills;
    let export = crate::output::Interrupted::new();
    std::fs::remove_file(&export.target).unwrap();
    let drive = drills::Dead::in_reads(&export.target);
    let options = cx.update(|cx| {
        let options = test_session(cx);
        use_profile(Some(export.root.clone()), cx);
        options
    });
    cx.spawn(async move |mut cx| {
        start(options, None, &mut cx).await;
        assert_eq!(cx.update(|cx| workspaces(cx).len()), 1);
        drive.answer();
    })
    .detach();
    cx.run_until_parked();
    drills::next_start(&export.target);
    let notices = cx.read(|cx| workspaces(cx)[0].read(cx).unwrap().notice_texts());
    assert_eq!(
        std::fs::read(&export.target).ok(),
        Some(b"old one.png".to_vec()),
        "{notices:?}"
    );
}

/// A diagnostic run can have the store of the real profile, but does not own it. The records of
/// interrupted exports wait for the app that does.
#[gpui::test]
fn only_a_session_with_a_profile_settles_interrupted_exports(cx: &mut gpui::TestAppContext) {
    let in_store = crate::output::Interrupted::new();
    let in_profile = crate::output::Interrupted::new();
    for owner in [false, true] {
        let app = cx.new_app();
        let options = app.update(|cx| {
            let options = test_session(cx);
            let session = cx.global_mut::<Session>();
            session.store = Some(Store::open(&in_store.root).unwrap());
            session.profile = owner.then(|| in_profile.root.clone());
            options
        });
        app.spawn(async move |mut cx| start(options, None, &mut cx).await)
            .detach();
        app.run_until_parked();
        assert_eq!(app.read(|cx| workspaces(cx).len()), 1);
        assert_eq!(in_store.settled(), owner);
        assert_eq!(in_profile.settled(), owner);
    }
}

#[gpui::test]
fn settings_load_failure_toast_has_a_title_and_says_what_to_do(cx: &mut gpui::TestAppContext) {
    let profile = tempfile::tempdir().unwrap();
    std::fs::create_dir(profile.path().join("settings.json")).unwrap();
    let options = cx.update(|cx| {
        let options = test_session(cx);
        cx.set_global(Settings::load(Some(profile.path())));
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();

    cx.read(|cx| {
        let handle = workspaces(cx)[0];
        let toasts = handle.read(cx).unwrap().toasts();
        let host = toasts.read(cx);
        let item = host.item_for_test("settings-load-error").unwrap();
        assert_eq!(item.title.as_ref(), "Could not load the settings");
        assert_eq!(
            item.description.as_deref(),
            Some(
                "The settings file could not be used. It was left unchanged, and the default settings apply for now. Check the file, then restart EVB Viewer."
            ),
        );
    });
}

#[gpui::test]
fn a_failed_image_conversion_at_launch_shows_one_window_with_no_document_to_restore(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        test_session(cx);
        cx.global_mut::<Session>().store = Some(Store::open(dir.path()).unwrap());
        open_image(dir.path().join("missing.png"), cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let windows = workspaces(cx);
        assert_eq!(windows.len(), 1);
        let tabs = windows[0].read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 1);
        let (id, pane, _, tab) = tabs[0];
        let viewer = tab.read(cx);
        assert!(viewer.settled() && !viewer.opened_ok());
        assert!(!viewer.checkpoint_tab(id, pane, cx).has_document());
        assert!(recent_files(cx).is_empty());
    });
}

#[gpui::test]
fn a_long_image_opened_at_launch_shows_its_pages_and_cancels(cx: &mut gpui::TestAppContext) {
    let (reporter, events) = combine_progress::reports(cx.executor());
    let stop = Stop::default();
    cx.update(|cx| {
        test_session(cx);
        follow_image(
            PathBuf::from("scan.tif"),
            None,
            false,
            stop.clone(),
            events,
            None,
            cx,
        );
    });
    cx.run_until_parked();
    assert!(
        cx.read(workspaces).is_empty(),
        "a quick image needs no notice"
    );
    let tick = |cx: &mut gpui::TestAppContext| {
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
    };
    tick(cx);
    let window = cx.read(|cx| {
        let windows = workspaces(cx);
        assert_eq!(windows.len(), 1);
        windows[0]
    });
    let notice = |cx: &gpui::TestAppContext| {
        cx.read(|cx| {
            let toasts = toasts_of(window, cx).unwrap();
            let host = toasts.read(cx);
            let id = host
                .ids()
                .into_iter()
                .find(|id| id.starts_with("open-image-"))?;
            let item = host.item_for_test(&id)?;
            assert_eq!(item.title, "Opening scan.tif...");
            Some((
                item.description.clone().unwrap().to_string(),
                item.progress_percent,
                item.actions[0].on_click.clone(),
            ))
        })
    };
    let (line, percent, _) = notice(cx).unwrap();
    assert_eq!((line.as_str(), percent), ("Reading pages…", None));

    let mut counter = combine_progress::Counter::new(1);
    let mut say = |phase: &str, page: Option<u32>, pages: Option<u32>| {
        let event = crate::engine::Progress {
            completed: 0,
            total: 1,
            phase: Some(phase.into()),
            page,
            input: Some(0),
            pages,
        };
        reporter.progress(counter.engine(&event, Instant::now()));
    };
    say("reading-pages", None, Some(2280));
    say("pages", Some(570), None);
    tick(cx);
    let (line, percent, _) = notice(cx).unwrap();
    assert_eq!((line.as_str(), percent), ("Page 570 of 2,280", Some(25)));
    say("pages", Some(1140), None);
    tick(cx);
    let (line, percent, cancel) = notice(cx).unwrap();
    assert_eq!((line.as_str(), percent), ("Page 1,140 of 2,280", Some(50)));

    window
        .update(cx, |_, window, cx| cancel(window, cx))
        .unwrap();
    assert!(stop.stopped() && notice(cx).is_none(), "gone at once");
    say("pages", Some(1141), None);
    tick(cx);
    assert!(notice(cx).is_none(), "late progress does not bring it back");
    reporter.done(Err(None));
    tick(cx);
    cx.read(|cx| {
        let tabs = window.read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 1);
        assert!(!tabs[0].3.read(cx).opened_ok());
    });
}

/// The reader opens another window while a picture is converted: the picture stays in the window
/// that was opened for it.
#[gpui::test]
fn a_picture_opens_in_the_window_that_was_opened_for_it(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("picture-window");
    cx.executor().allow_parking();
    let source = root.join("scan.tif");
    std::fs::write(&source, b"original").unwrap();
    let (reporter, events) = combine_progress::reports(cx.executor());
    let stop = Stop::default();
    let options = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().profile = Some(root.join("profile"));
        cx.global_mut::<Session>().store = Some(Store::open(&root).unwrap());
        follow_image(source.clone(), None, false, stop.clone(), events, None, cx);
        options
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    cx.update(|cx| window::open(options, vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    let with_notice = |cx: &gpui::TestAppContext| {
        cx.read(|cx| {
            workspaces(cx)
                .into_iter()
                .filter(|window| {
                    let toasts = toasts_of(*window, cx).unwrap();
                    let ids = toasts.read(cx).ids();
                    ids.iter().any(|id| id.starts_with("open-image-"))
                })
                .collect::<Vec<_>>()
        })
    };
    let shown = with_notice(cx);
    assert_eq!(shown.len(), 1);
    let picture = shown[0];
    let other = cx.read(|cx| {
        workspaces(cx)
            .into_iter()
            .find(|window| *window != picture)
            .unwrap()
    });
    other
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();

    let made = root.join("made.pdf");
    std::fs::write(&made, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let store = Store::open(&root).unwrap();
    let name = PathBuf::from("scan.pdf");
    let edits = PilotEdit::viewed_picture(&store, &source, &made).unwrap();
    // A live reader answers from its own thread, which the test scheduler refuses.
    let _reader = cx.read(|cx| {
        let page = crate::layout::PageBox {
            view_box: [0.0, 0.0, 595.0, 842.0],
            rotation: 0,
            user_unit: 1.0,
        };
        let readers = &cx.global::<Session>().readers;
        readers.inert_pdf(edits.working().unwrap().path.clone(), page)
    });
    reporter.done(Ok((edits, name)));
    cx.run_until_parked();
    cx.read(|cx| {
        for window in workspaces(cx) {
            let tabs = window.read(cx).unwrap().agent_tabs().1;
            assert_eq!(tabs.len(), 1, "the empty tab gave way");
            let opened = tabs[0].3.read(cx).shared().is_some();
            assert_eq!(opened, window == picture);
            if opened {
                let viewer = tabs[0].3.read(cx);
                assert_eq!(viewer.title(cx), "scan.tif");
                assert_eq!(viewer.agent_tab(cx).file_name.as_deref(), Some("scan.tif"));
                let export = viewer.output_source_for_test(cx).unwrap();
                assert_eq!(export.destination, source);
                assert_eq!(export.originals.len(), 1);
                let original = &export.originals[0];
                assert_eq!(original.path, source);
                assert_eq!(
                    original.version,
                    crate::store::witness::path_fact(&source).unwrap()
                );
                assert_eq!(
                    export.snapshot_bytes_for_test().unwrap(),
                    crate::whiteboard::build_blank_pdf(1)
                );
                assert!(!viewer.unsaved(cx));
                let state = viewer.checkpoint_tab("tab", "pane", cx);
                assert_eq!(state.source_ref.as_deref(), source.to_str());
                assert_ne!(state.requires_save_as_on_first_save, Some(true));
                assert_eq!(
                    viewer.shared().unwrap().read(cx).save_as_name().as_deref(),
                    Some("scan.pdf")
                );
            }
        }
    });
    history::drain_recent_for_test(cx);
    assert_eq!(cx.read(recent_files)[0].1, source);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn an_oversized_batch_opens_nothing_and_reports_one_counted_notice(cx: &mut gpui::TestAppContext) {
    let options = cx.update(test_session);
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| workspaces(cx).len()), 1);
    submit_oversized_batch(cx);
}

#[gpui::test]
fn an_oversized_batch_after_last_window_close_reopens_once_with_the_notice(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        let options = test_session(cx);
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let window = cx.read(|cx| workspaces(cx)[0]);
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| workspaces(cx).is_empty()));
    submit_oversized_batch(cx);
}

fn submit_oversized_batch(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let paths = (0..261)
            .map(|i| PathBuf::from(format!("synthetic-{i}.pdf")))
            .chain([PathBuf::from("synthetic-0.pdf")])
            .collect();
        crate::application::submit(paths, cx);
        assert_eq!(crate::application::pending(cx), 0);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let expected = cx
            .global::<Settings>()
            .active
            .strings
            .count("errors.file.openLimit", 261)
            .replace("{limit}", "256");
        let windows = workspaces(cx);
        assert_eq!(windows.len(), 1);
        let window = windows[0].read(cx).unwrap();
        assert_eq!(window.notice_texts(), [expected]);
        let tabs = window.agent_tabs().1;
        assert_eq!(tabs.len(), 1);
        let (id, pane, _, tab) = tabs[0];
        assert!(!tab.read(cx).checkpoint_tab(id, pane, cx).has_document());
        assert!(recent_files(cx).is_empty());
    });
}

/// Hold the destination's durable write open. During that interval the two
/// windows refer to one tab, so neither may dispatch edits to its own view.
#[gpui::test]
fn moving_tab_rejects_edits_until_the_checkpoint_decides_ownership(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("moving-tab");
    let (sender, writes) = mpsc::channel();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(Checkpoints::new(Store::open(&root).unwrap())),
        });
        let page = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        let path = root.join("moving.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
        let mut note =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        note.text = "Captured edit".into();
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        seed.tab.notes.push(note);
        window::open(options, vec![Seed::blank(), seed], None, cx);
    });
    cx.run_until_parked();
    let source = cx.read(|cx| workspaces(cx)[0]);
    let editor = |handle: WorkspaceHandle, cx: &mut gpui::TestAppContext| {
        handle
            .update(cx, |w, window, cx| {
                let (active, tabs) = w.agent_tabs();
                let viewer = tabs
                    .into_iter()
                    .find(|(id, ..)| Some(*id) == active)
                    .unwrap()
                    .3;
                let text = viewer.read(cx).note_draft(cx).unwrap().text;
                (window.is_action_available(&field::CommitNote, cx), text)
            })
            .unwrap()
    };
    assert_eq!(editor(source, cx), (true, "Captured edit".into()));
    for (success, draft) in [(false, "Captured edit"), (true, "Captured edity")] {
        source
            .update(cx, |workspace, window, cx| {
                let tab = workspace.agent_tabs().0.unwrap().clone();
                workspace.transfer(&tab, window::Target::NewWindow, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        let destination = cx.read(|cx| {
            workspaces(cx)
                .into_iter()
                .find(|w| w.window_id() != source.window_id())
                .unwrap()
        });
        let receipt = writes
            .try_iter()
            .find_map(|job| match job {
                Job::Write { written, .. } => written,
                Job::Remove { .. } | Job::Barrier(_) => None,
            })
            .expect("destination checkpoint");
        for handle in [source, destination] {
            cx.simulate_keystrokes(handle.window(), "x");
            assert_eq!(
                editor(handle, cx),
                (false, draft.into()),
                "edit accepted during transfer"
            );
        }
        receipt.send(success).unwrap();
        cx.run_until_parked();
        let owner = if success { destination } else { source };
        assert_eq!(editor(owner, cx), (true, draft.into()));
        cx.simulate_keystrokes(owner.window(), "y");
        assert_eq!(editor(owner, cx), (true, format!("{draft}y")));
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// A blank Start page is a real tab; a failed transfer must not close an existing window.
#[gpui::test]
fn moving_a_start_tab_to_an_existing_start_window(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("move-start");
    let options = cx.update(|cx| {
        let options = test_session(cx);
        window::open(options.clone(), vec![Seed::blank()], None, cx);
        options
    });
    cx.run_until_parked();
    let source = cx.read(|cx| workspaces(cx)[0]);
    cx.update(|cx| window::open(options, vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    let destination = cx.read(|cx| {
        workspaces(cx)
            .into_iter()
            .find(|w| w.window_id() != source.window_id())
            .unwrap()
    });
    let (sender, writes) = mpsc::channel();
    cx.update(|cx| {
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(Checkpoints::new(Store::open(&root).unwrap())),
        });
    });
    let id = cx.read(|cx| source.read(cx).unwrap().agent_tabs().0.unwrap().clone());
    for success in [false, true] {
        source
            .update(cx, |workspace, window, cx| {
                workspace.transfer(&id, window::Target::Window(destination), window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        let receipt = writes
            .try_iter()
            .find_map(|job| match job {
                Job::Write { written, .. } => written,
                Job::Remove { .. } | Job::Barrier(_) => None,
            })
            .expect("destination checkpoint");
        receipt.send(success).unwrap();
        cx.run_until_parked();
        cx.read(|cx| {
            let windows = workspaces(cx);
            assert!(
                windows
                    .iter()
                    .any(|w| w.window_id() == destination.window_id())
            );
            if success {
                assert_eq!(destination.read(cx).unwrap().agent_tabs().0, Some(&id));
                assert!(!windows.iter().any(|w| w.window_id() == source.window_id()));
            } else {
                assert_eq!(source.read(cx).unwrap().agent_tabs().0, Some(&id));
                assert_eq!(destination.read(cx).unwrap().agent_tabs().1.len(), 1);
            }
        });
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// The move carries a text label as it was when it began. The source must not write it too.
#[gpui::test]
fn moving_tab_leaves_its_focused_label_to_the_destination(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("moving-label");
    let (sender, _writes) = mpsc::channel();
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(Checkpoints::new(Store::open(&root).unwrap())),
        });
        let (seed, shared) = noted_tab(&root.join("moving.pdf"), "Label text", true, cx);
        window::open(options, vec![Seed::blank(), seed], None, cx);
        shared
    });
    cx.run_until_parked();
    let source = cx.read(|cx| workspaces(cx)[0]);
    let viewer = source
        .update(cx, |w, window, _| {
            // Only the window in front hears that its focus is gone.
            window.activate_window();
            w.active_viewer().unwrap().clone()
        })
        .unwrap();
    cx.run_until_parked();
    source
        .update(cx, |workspace, window, cx| {
            let focused = window.is_action_available(&field::CommitNote, cx);
            assert!(focused, "the label is being typed in");
            let tab = workspace.agent_tabs().0.unwrap().clone();
            workspace.transfer(&tab, window::Target::NewWindow, window, cx);
        })
        .unwrap();
    let writing = cx.read(|cx| !viewer.read(cx).accepts_input());
    assert!(!writing, "the source writes the label it is giving away");
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(workspaces(cx).len(), 2);
        let viewer = viewer.read(cx);
        assert_eq!(viewer.note_draft(cx).unwrap().text, "Label text");
        assert_eq!(shared.read(cx).edits.as_ref().unwrap().live().count(), 0);
    });
    std::fs::remove_dir_all(root).unwrap();
}

/// The view being moved owns its export: letting the tab go would end it without a word.
#[gpui::test]
fn a_tab_with_a_running_export_stays_in_its_window(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("moving-export");
    let (sender, _writes) = mpsc::channel();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(Checkpoints::new(Store::open(&root).unwrap())),
        });
        let (seed, _) = noted_tab(&root.join("moving.pdf"), "Label text", true, cx);
        window::open(options, vec![Seed::blank(), seed], None, cx);
    });
    cx.run_until_parked();
    let source = cx.read(|cx| workspaces(cx)[0]);
    for (exporting, windows) in [(true, 1), (false, 2)] {
        source
            .update(cx, |workspace, window, cx| {
                let viewer = workspace.active_viewer().unwrap().clone();
                viewer.update(cx, |viewer, _| viewer.set_exporting_for_test(exporting));
                let tab = workspace.agent_tabs().0.unwrap().clone();
                workspace.transfer(&tab, window::Target::NewWindow, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| workspaces(cx).len()), windows);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn closing_a_window_keeps_a_discarded_note_from_linked_views(cx: &mut gpui::TestAppContext) {
    discarded_note_stays_private(false, false, true, cx);
}

#[gpui::test]
fn closing_a_window_keeps_a_discarded_text_box_from_linked_views(cx: &mut gpui::TestAppContext) {
    discarded_note_stays_private(false, true, true, cx);
}

#[gpui::test]
fn quitting_keeps_a_discarded_note_from_linked_views(cx: &mut gpui::TestAppContext) {
    discarded_note_stays_private(true, false, true, cx);
}

#[gpui::test]
fn quitting_keeps_a_discarded_text_box_from_linked_views(cx: &mut gpui::TestAppContext) {
    discarded_note_stays_private(true, true, true, cx);
}

#[gpui::test]
fn a_second_close_request_keeps_the_answers(cx: &mut gpui::TestAppContext) {
    discarded_note_stays_private(false, false, false, cx);
}

/// A quit asks window after window. A press on a page in another window goes back to work there.
#[gpui::test]
fn a_press_in_another_window_calls_a_quit_off(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("quit-called-off");
    cx.update(|cx| {
        let options = test_session(cx);
        for name in ["first", "second"] {
            let (tab, _) = noted_tab(&root.join(name).with_extension("pdf"), name, false, cx);
            window::open(options.clone(), vec![tab], None, cx);
        }
    });
    cx.run_until_parked();
    let handles = cx.read(workspaces);
    let asking = |cx: &gpui::TestAppContext| -> Vec<bool> {
        cx.read(|cx| {
            let asks = |handle: &WorkspaceHandle| {
                let tabs = handle.read(cx).unwrap().agent_tabs().1;
                tabs[0].3.read(cx).dialog_kind() == Some("confirm-close")
            };
            handles.iter().map(asks).collect()
        })
    };
    cx.update(quit);
    cx.run_until_parked();
    let first = asking(cx).iter().position(|asks| *asks).unwrap();
    let mut view = gpui::VisualTestContext::from_window(handles[first].window(), cx);
    view.update(|window, cx| window.draw(cx).clear(cx));
    let discard = view.debug_bounds("dialog-button-2").unwrap();
    view.simulate_click(discard.center(), gpui::Modifiers::default());
    view.run_until_parked();
    assert!(asking(&view)[1 - first], "the other window is asked next");
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    view.simulate_click(
        gpui::point(gpui::px(500.), gpui::px(500.)),
        Default::default(),
    );
    view.run_until_parked();
    assert_eq!(asking(&view), [false, false]);
    assert!(!view.read(is_quitting));
    // Back in the window that asked, the keyboard is in its note again.
    let asked = handles[1 - first];
    let note = view.read(|cx| asked.read(cx).unwrap().agent_tabs().1[0].3.clone());
    asked
        .update(&mut view, |_, window, cx| {
            assert!(!window.is_window_active());
            assert!(note.read(cx).focus_handle(cx).is_focused(window));
        })
        .unwrap();
    // The close of one window is no business of the other.
    let mut other = gpui::VisualTestContext::from_window(asked.window(), cx);
    assert!(!other.simulate_close());
    other.run_until_parked();
    view.simulate_click(
        gpui::point(gpui::px(500.), gpui::px(500.)),
        Default::default(),
    );
    view.run_until_parked();
    assert!(asking(&view)[1 - first]);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_new_tab_calls_the_close_of_its_window_off(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("close-new-tab");
    cx.update(|cx| {
        let options = test_session(cx);
        let (tab, _) = noted_tab(&root.join("only.pdf"), "Unsaved", false, cx);
        window::open(options, vec![tab], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    assert!(!view.simulate_close());
    view.run_until_parked();
    view.read(|cx| assert_eq!(viewer.read(cx).dialog_kind(), Some("confirm-close")));
    view.update(|window, cx| window.draw(cx).clear(cx));
    let pane = view.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].1.clone());
    let button = view.debug_bounds(format!("new-tab-{pane}").leak()).unwrap();
    view.simulate_click(button.center(), gpui::Modifiers::default());
    view.run_until_parked();
    view.read(|cx| assert_eq!(viewer.read(cx).dialog_kind(), None));
    std::fs::remove_dir_all(root).unwrap();
}

/// The toast of a running OCR opens its dialog over the question. The quit may not wait for good.
#[gpui::test]
fn a_dialog_over_the_close_question_calls_the_quit_off(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("quit-covered");
    cx.update(|cx| {
        let options = test_session(cx);
        let (tab, _) = noted_tab(&root.join("only.pdf"), "Unsaved", false, cx);
        window::open(options, vec![tab], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[0].3.clone());
    cx.update(quit);
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(viewer.read(cx).dialog_kind(), Some("confirm-close")));
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, cx| viewer.update(cx, |viewer, cx| viewer.open_ocr(window, cx)));
    view.run_until_parked();
    view.read(|cx| {
        assert_eq!(viewer.read(cx).dialog_kind(), Some("ocr"));
        assert!(!is_quitting(cx));
    });
    std::fs::remove_dir_all(root).unwrap();
}

/// Closing asks about one tab after the other. Meanwhile nothing hands a note the reader just
/// discarded to another view of its document. With `stay` they go back to work, else they close.
fn discarded_note_stays_private(
    quitting: bool,
    label: bool,
    stay: bool,
    cx: &mut gpui::TestAppContext,
) {
    let root =
        crate::store::testing::scratch(&format!("close-discarded-{quitting}-{label}-{stay}"));
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let (first, shared) = noted_tab(&root.join("first.pdf"), "Throw me away", label, cx);
        let (second, _) = noted_tab(&root.join("second.pdf"), "Asked next", false, cx);
        window::open(options, vec![first, second], None, cx);
        shared
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let (tabs, viewers): (Vec<_>, Vec<_>) = handle
        .update(cx, |w, window, cx| {
            let tabs = w.agent_tabs().1.into_iter();
            let tabs: (Vec<_>, Vec<_>) = tabs.map(|tab| (tab.0.clone(), tab.3.clone())).unzip();
            assert!(w.activate_tab(&tabs.0[0], window, cx));
            tabs
        })
        .unwrap();
    cx.run_until_parked();
    // A view in another window shows this document too.
    cx.update(|cx| shared.update(cx, |shared, _| shared.attach()));
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    // Writing a text box needs the engine. Without one here, the refusal shows that it was tried.
    let written = |view: &gpui::VisualTestContext| {
        view.read(|cx| {
            let written = shared.read(cx).edits.as_ref().unwrap().live().count();
            written + usize::from(viewers[0].read(cx).has_editor_feedback_for_test())
        })
    };
    let asked = |view: &gpui::VisualTestContext, tab: usize| {
        view.read(|cx| viewers[tab].read(cx).dialog_kind() == Some("confirm-close"))
    };
    let look_at_both = |view: &mut gpui::VisualTestContext| {
        for tab in &tabs {
            handle
                .update(view, |w, window, cx| {
                    assert!(w.activate_tab(tab, window, cx))
                })
                .unwrap();
            view.run_until_parked();
        }
    };
    let close = |view: &mut gpui::VisualTestContext| {
        if quitting {
            view.update(|_, cx| quit(cx));
        } else {
            assert!(!view.simulate_close());
        }
        view.run_until_parked();
    };
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    close(&mut view);
    assert!(asked(&view, 0));
    // The window loses the focus while the question is open.
    view.update(|window, cx| {
        viewers[0].update(cx, |viewer, cx| viewer.share_open_note(window, cx));
    });
    view.run_until_parked();
    assert_eq!(written(&view), 0, "shared while the question was open");
    view.update(|window, cx| window.draw(cx).clear(cx));
    let discard = view.debug_bounds("dialog-button-2").unwrap();
    view.simulate_click(discard.center(), gpui::Modifiers::default());
    view.run_until_parked();
    assert!(asked(&view, 1), "the next tab is asked about");
    assert_eq!(
        written(&view),
        0,
        "the discarded note reached the other view"
    );
    close(&mut view);
    assert!(asked(&view, 1), "the open question stays");
    // The window loses the focus again.
    view.update(|window, cx| {
        viewers[0].update(cx, |viewer, cx| viewer.share_open_note(window, cx));
    });
    view.run_until_parked();
    assert_eq!(written(&view), 0, "a second request forgot the answer");
    if !stay {
        view.update(|window, cx| window.draw(cx).clear(cx));
        let discard = view.debug_bounds("dialog-button-2").unwrap();
        view.simulate_click(discard.center(), gpui::Modifiers::default());
        view.run_until_parked();
        assert!(view.read(|cx| workspaces(cx).is_empty()), "asked again");
        std::fs::remove_dir_all(root).unwrap();
        return;
    }
    // Work in another tab calls the close off. The note is an ordinary open note again.
    look_at_both(&mut view);
    assert!(!asked(&view, 0) && !asked(&view, 1));
    assert!(!view.read(is_quitting));
    assert_eq!(written(&view), 1, "the kept note was not shared");
    std::fs::remove_dir_all(root).unwrap();
}

/// A tab of `path` with an unfinished sticky note, or a text label, holding `text`.
fn noted_tab(
    path: &std::path::Path,
    text: &str,
    label: bool,
    cx: &mut gpui::App,
) -> (Seed, gpui::Entity<SharedDocument>) {
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    std::fs::write(path, b"%PDF-1.4\n").unwrap();
    let opened = cx
        .global::<Session>()
        .readers
        .inert_pdf(path.to_owned(), page);
    let revision = crate::engine::file_revision(path).unwrap();
    let mut edits = PilotEdit::new(path.to_owned(), None);
    edits.import(vec![], &revision).unwrap();
    let shared = cx.new(|cx| SharedDocument::new(path.to_owned(), revision, Some(edits), cx));
    let mut note = if label {
        crate::pilot_edit::NoteDraft::new(0, page, [60., 600., 260., 660.], 14.)
    } else {
        crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400")
    }
    .unwrap();
    note.text = text.into();
    let mut seed = Seed::opened(Ok(opened));
    seed.tab.shared = Some(shared.clone());
    seed.tab.notes.push(note);
    (seed, shared)
}

/// The combined output reached the store, but the reader could not acquire its first grant.
#[gpui::test]
fn held_combined_pdf_keeps_its_name_save_as_and_close_prompt(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("combine-access");
    let output = root.join("engine.pdf");
    let held = root.join("held.pdf");
    std::fs::write(&output, b"%PDF-1.4\n").unwrap();
    let working = cx.update(|cx| {
        let options = test_session(cx);
        let name = root.join("Combined.pdf");
        let edits =
            PilotEdit::generated_in(&Store::open(&root).unwrap(), name.clone(), &output).unwrap();
        let shared = document::recovered(name, edits, Default::default(), cx);
        let working = shared.read(cx).view_path();
        std::fs::rename(&working, &held).unwrap();
        let seed = Seed::of(crate::viewport::TabSeed {
            shared: Some(shared),
            ..Default::default()
        });
        window::open(options, vec![Seed::blank(), seed], None, cx);
        working
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let tab = handle
        .update(cx, |w, _, cx| {
            let (active, tabs) = w.agent_tabs();
            let viewer = tabs
                .into_iter()
                .find(|(id, ..)| Some(*id) == active)
                .unwrap()
                .3;
            let tab = viewer.read(cx);
            assert!(tab.settled() && !tab.opened_ok());
            assert_eq!(tab.title(cx), "Combined.pdf");
            assert!(tab.unsaved(cx) && !tab.vacant());
            viewer.clone()
        })
        .unwrap();

    let save_as = if cfg!(target_os = "macos") {
        "cmd-shift-s"
    } else {
        "ctrl-shift-s"
    };
    cx.simulate_keystrokes(handle.window(), save_as);
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();

    // Dismiss and choose Save in the regular close prompt. Cancelling the
    // picker keeps the same tab until the reader explicitly discards it.
    cx.simulate_keystrokes(handle.window(), "escape down enter");
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert!(cx.read(|cx| tab.read(cx).unsaved(cx)));
    std::fs::rename(&held, &working).unwrap();
    cx.simulate_keystrokes(handle.window(), "escape up enter");
    assert_eq!(
        handle.update(cx, |w, _, _| w.agent_tabs().1.len()).unwrap(),
        1
    );
    assert!(!working.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_completed_log_name_collision_is_in_the_notice_title(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let taken = root.join("log.txt");
    std::fs::write(&taken, b"original").unwrap();
    cx.executor().allow_parking();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().store = Some(Store::open(&root.join("store")).unwrap());
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        save_log_for_period(
            crate::app_log::Period::All,
            jiff::Timestamp::now(),
            None,
            cx,
        )
    });
    cx.run_until_parked();
    cx.simulate_new_path_selection(|_| Some(root.join("log")));
    cx.run_until_parked();
    assert_eq!(std::fs::read(taken).unwrap(), b"original");
    cx.read(|cx| {
        let toasts = workspaces(cx)[0].read(cx).unwrap().toasts();
        let host = toasts.read(cx);
        let expected = cx
            .global::<Settings>()
            .active
            .strings
            .text("errors.export.nameTaken");
        assert!(
            host.ids()
                .iter()
                .any(|id| host.item_for_test(id).unwrap().title.as_ref() == expected)
        );
    });
}

#[gpui::test]
fn a_file_that_appears_or_changes_after_the_choice_is_not_replaced_by_the_log(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::drill::testing;
    let root = crate::store::testing::scratch("save-log-late")
        .canonicalize()
        .unwrap();
    cx.executor().allow_parking();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().store = Some(Store::open(&root.join("store")).unwrap());
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let path = root.join("log.txt");
    let save = |cx: &mut gpui::TestAppContext| {
        cx.update(|cx| {
            save_log_for_period(
                crate::app_log::Period::All,
                jiff::Timestamp::now(),
                None,
                cx,
            )
        });
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.run_until_parked();
        std::fs::read_to_string(&path).unwrap()
    };
    // First the file appears, then the file there changes.
    for late in ["appeared", "changed by another app"] {
        let file = path.clone();
        testing::on("export:chosen", move || std::fs::write(&file, late));
        assert_eq!(save(cx), late);
        testing::clear();
    }
    // The reader chose this file as it is.
    assert!(
        save(cx).contains("This log may contain document names, file paths and account names.")
    );
    let _ = std::fs::remove_dir_all(root);
}

/// Plays the checkpoint writer on the test thread: the test scheduler admits no other thread.
fn write_queued(writes: &mpsc::Receiver<Job>, checkpoints: &Checkpoints) {
    for job in writes.try_iter() {
        match job {
            Job::Write { window, stored, .. } => checkpoints.write(&window, &stored).unwrap(),
            Job::Remove {
                window,
                transfer,
                done,
            } => {
                match transfer {
                    Some((heir, _)) => checkpoints.hand_over(&window, &[heir]).unwrap(),
                    None => checkpoints.remove(&window).unwrap(),
                }
                let _ = done.send(());
            }
            Job::Barrier(done) => {
                let _ = done.send(true);
            }
        }
    }
}

#[gpui::test]
fn closing_during_a_checkpoint_keeps_the_other_window_editable(cx: &mut gpui::TestAppContext) {
    use crate::store::drill::testing as hooks;
    use std::time::Duration;

    let root = crate::store::testing::scratch("close-during-write");
    let ledger = Ledger::new(Checkpoints::new(Store::open(&root).unwrap()));
    let (sender, writes) = mpsc::channel();
    let options = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: ledger.clone(),
        });
        let (mut seed, _) = noted_tab(&root.join("closing.pdf"), "", false, cx);
        seed.tab.notes.clear();
        window::open(options.clone(), vec![seed], None, cx);
        options
    });
    cx.run_until_parked();
    let closing = cx.read(|cx| workspaces(cx)[0]);
    cx.update(write_checkpoints);
    let first = writes.try_recv().unwrap();
    let Job::Write { window, stored, .. } = &first else {
        panic!("expected a checkpoint")
    };
    let stale = (window.clone(), stored.clone());
    let book = root.join("remaining.pdf");
    cx.update(|cx| {
        let (seed, _) = noted_tab(&book, "Typ", false, cx);
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let other = cx.read(|cx| {
        workspaces(cx)
            .into_iter()
            .find(|w| w.window_id() != closing.window_id())
            .unwrap()
    });
    cx.update(write_checkpoints);

    let (entered, held) = mpsc::channel();
    let (release, input) = mpsc::sync_channel(0);
    let writer = std::thread::spawn(move || {
        hooks::on("manifest-temp-written", move || {
            entered.send(()).unwrap();
            // Break the deadlock on a regression so the input assertion can fail.
            let _ = input.recv_timeout(Duration::from_secs(5));
            Ok(())
        });
        ledger.perform(first);
        hooks::clear();
        ledger
    });
    held.recv_timeout(Duration::from_secs(30)).unwrap();
    closing
        .update(cx, |workspace, window, cx| {
            workspace.finish_close(cx);
            window.remove_window();
        })
        .unwrap();
    cx.simulate_keystrokes(other.window(), "e");
    cx.read(|cx| {
        let viewer = other.read(cx).unwrap().agent_tabs().1[0].3;
        assert_eq!(viewer.read(cx).note_draft(cx).unwrap().text, "Type");
    });
    release
        .send(())
        .expect("input must arrive before the held write finishes");
    let ledger = writer.join().unwrap();

    let (failed, failure) = mpsc::channel();
    hooks::on("workspace-remove", move || {
        hooks::on("workspace-remove", || Ok(()));
        failed.send(()).unwrap();
        Err(std::io::ErrorKind::PermissionDenied.into())
    });
    cx.read(|cx| checkpoint(&stale.0, *stale.1, None, None, cx));
    let drained = cx.update(|cx| checkpoints_written(cx));
    for job in writes.try_iter() {
        ledger.perform(job);
    }
    hooks::clear();
    failure.try_recv().expect("the first removal failed");
    assert!(futures::executor::block_on(drained).unwrap());
    let restarted = Checkpoints::new(Store::open(&root).unwrap());
    let mut found = restarted.read_all().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found.pop().unwrap().1.unwrap().unwrap().sources(), [book]);
    std::fs::remove_dir_all(root).unwrap();
}

/// A write that failed is not on disk, however often a quit asks, until it was written again.
#[gpui::test]
fn a_failed_checkpoint_stays_unwritten_until_it_is_written_again(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("checkpoint-retry");
    let store = Store::open(&root).unwrap();
    let checkpoints = Checkpoints::new(store);
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("book.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    // A file where the checkpoints' folder belongs fails every write.
    let folder = root.join(crate::workspace::checkpoint::WORKSPACES_DIR);
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::write(&folder, b"").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer::start(checkpoints.clone()));
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();
    let written = |cx: &mut gpui::TestAppContext| {
        let answer = cx.update(|cx| {
            write_checkpoints(cx);
            checkpoints_written(cx)
        });
        futures::executor::block_on(answer).unwrap()
    };
    assert!(!written(cx));
    assert!(!written(cx), "nothing changed, and nothing is on disk");

    std::fs::remove_file(&folder).unwrap();
    std::fs::create_dir(&folder).unwrap();
    assert!(written(cx));
    assert_eq!(checkpoints.read_all().unwrap().len(), 1);

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn placement_ignores_hidden_resizes_and_survives_closing_the_last_window(
    cx: &mut gpui::TestAppContext,
) {
    let profile = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.set_global(Settings::load(Some(profile.path())));
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let normal = gpui::size(gpui::px(813.), gpui::px(527.));
    cx.simulate_window_resize(handle.window(), normal);
    cx.simulate_window_visibility_change(handle.window(), gpui::WindowVisibility::Hidden);
    cx.run_until_parked();
    cx.simulate_window_resize(handle.window(), gpui::size(gpui::px(1.), gpui::px(1.)));
    cx.update(|cx| {
        handle
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(workspaces(cx).is_empty());
        cx.global_mut::<Session>().size = None;
        reopen(cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        workspaces(cx)[0]
            .update(cx, |_, window, _| {
                assert_eq!(window.window_bounds().get_bounds().size, normal);
            })
            .unwrap();
    });
}

/// W42: a shutdown does not wait for the 400 ms checkpoint delay. Preservation writes the window's
/// pending checkpoint and the open note's latest drafts now, and the next start finds the note.
#[gpui::test]
fn preservation_writes_the_pending_checkpoint_and_note_at_once(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("shutdown-preserve");
    let store = Store::open(&root).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("note.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.set_global(Settings::load(Some(&root)));
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
        let mut note =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        note.text = "Unsaved at shutdow".into();
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        seed.tab.notes.push(note);
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    cx.simulate_keystrokes(handle.window(), "n");
    cx.simulate_window_resize(handle.window(), gpui::size(gpui::px(840.), gpui::px(600.)));
    // The final size is already native, but its notification has not arrived.
    cx.update(|cx| {
        handle
            .update(cx, |_, window, _| {
                window.resize(gpui::size(gpui::px(875.), gpui::px(619.)));
            })
            .unwrap()
    });
    write_queued(&writes, &checkpoints);
    // The window's checkpoint waits for its delay; the test clock does not advance.
    assert!(checkpoints.read_all().unwrap().is_empty());

    let result = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let preserved = preserve(cx);
        let result = result.clone();
        cx.spawn(async move |_| result.set(Some(preserved.await)))
            .detach();
    });
    for _ in 0..10 {
        cx.run_until_parked();
        write_queued(&writes, &checkpoints);
    }
    assert_eq!(
        result.get(),
        Some(true),
        "preservation settled with every write"
    );
    let found = checkpoints.read_all().unwrap();
    assert_eq!(found.len(), 1, "one window checkpoint");
    let stored = found[0].1.clone().unwrap().unwrap();
    let placement = stored.workspace.native_placement.as_ref().unwrap();
    assert_eq!(
        serde_json::json!(placement)["bounds"]["size"],
        serde_json::json!({"width":875.0,"height":619.0})
    );
    assert_eq!(
        Settings::load(Some(&root)).placement().as_ref(),
        Some(placement)
    );
    let tab = &stored.workspace.tabs[0];
    let directory = stored
        .directories
        .get(&tab.tab_id)
        .expect("the tab names its drafts");
    assert!(checkpoint::holds_unsaved_work(store.root(), directory));
    let (_, notes) = PilotEdit::recover(
        path,
        &store,
        DocumentDirectory::open(&store, directory).unwrap(),
        &tab.tab_id,
        |_| Some(page),
    )
    .unwrap();
    let recovered = notes
        .values()
        .map(|note| note.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(recovered, ["Unsaved at shutdown"]);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn startup_reports_a_previous_panic_once_even_without_a_checkpoint(cx: &mut gpui::TestAppContext) {
    let profile = crate::store::testing::scratch("panic-notice");
    let marker = profile.join(".last-panic");
    std::fs::write(&marker, []).unwrap();
    let options = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().profile = Some(profile.clone());
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    cx.read(|cx| {
        let expected = cx
            .global::<Settings>()
            .active
            .strings
            .count("errors.workspace.panicRecovery", 0);
        let notices = workspaces(cx)[0].read(cx).unwrap().notice_texts();
        assert_eq!(notices, [expected]);
    });
    assert!(!marker.exists());
    std::fs::remove_dir_all(profile).unwrap();
}

/// W08: unreadable recovery data (a corrupt workspace checkpoint) is reported at startup instead
/// of opening a silent empty window.
#[gpui::test]
fn unreadable_checkpoint_surfaces_session_restore_notice(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("w08-unreadable");
    let store_dir = root.join("document-store");
    let workspaces_dir = store_dir.join(checkpoint::WORKSPACES_DIR);
    std::fs::create_dir_all(&workspaces_dir).unwrap();
    std::fs::write(workspaces_dir.join("window-corrupt.json"), b"{ not json").unwrap();

    let store = Store::open(&store_dir).unwrap();
    let options = cx.update(|cx| {
        cx.set_global(Settings::load(Some(&root)));
        crate::application::install_test_workspace(cx);
        crate::assistant::runtime::install_with(None, true, vec![], cx);
        let options = Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: std::time::Duration::ZERO,
            edits: None,
            memory: None,
        };
        install(
            Some(root.clone()),
            Some(store),
            Recent::load(Some(&root), false).unwrap(),
            options.clone(),
            (900., 672.),
            cx,
        );
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();

    let expected = cx.read(|cx| {
        cx.global::<Settings>()
            .active
            .strings
            .text("errors.workspace.sessionRestoreDescription")
            .to_owned()
    });
    let notices = cx.read(|cx| {
        workspaces(cx)
            .into_iter()
            .flat_map(|handle| handle.read(cx).unwrap().notice_texts())
            .collect::<Vec<_>>()
    });
    assert!(
        notices.contains(&expected),
        "expected session restore notice in {notices:?}"
    );
    delete_profile(&root, cx);
}

/// A disk that was full at the start can have room a minute later.
#[gpui::test]
fn work_the_start_could_not_keep_from_electron_is_kept_during_the_session(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::drill::testing as hooks;
    let root = crate::store::testing::scratch("left-out-later");
    let store_dir = root.join("document-store");
    let work = store_dir.join("documents").join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("r2.pdf"), b"private bytes").unwrap();
    std::fs::create_dir(store_dir.join("left-out")).unwrap();
    let list = br#"{"documents":{"work":"settled"}}"#;
    std::fs::write(store_dir.join("left-out/left-out.json"), list).unwrap();
    let options = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().store = Some(Store::open(&store_dir).unwrap());
        options
    });
    hooks::on("left-out-mark", || {
        Err(std::io::ErrorKind::StorageFull.into())
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    let warning = cx.read(|cx| {
        let strings = &cx.global::<Settings>().active.strings;
        left_out::unproved_notice(strings, &work)
    });
    let notices = cx.read(|cx| workspaces(cx)[0].read(cx).unwrap().notice_texts());
    assert_eq!(notices, [warning]);
    let marker = work.join(crate::store::manifest::MANIFEST_NAME);
    let wait = |cx: &mut gpui::TestAppContext, seconds| {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(seconds));
        cx.run_until_parked();
    };
    wait(cx, 61);
    assert!(!marker.exists());
    hooks::clear();
    wait(cx, 121);
    assert_eq!(std::fs::read(&marker).unwrap(), b"");
    assert!(work.join("r2.pdf").exists());
    std::fs::remove_dir_all(root).unwrap();
}

/// A recovery copy that exists on disk but cannot be checked at start is named without claiming
/// it is usable, dismissing that warning does not silence it, and a background retry upgrades
/// it once the file can be checked.
#[gpui::test]
fn an_unreadable_recovery_copy_is_named_at_start_and_verified_later(cx: &mut gpui::TestAppContext) {
    use crate::store::drill::testing as hooks;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    let root = crate::store::testing::scratch("left-out-unchecked-copy");
    let store_dir = root.join("document-store");
    let book = store_dir.join("documents").join("book");
    std::fs::create_dir_all(&book).unwrap();
    let drafts = book.join("drafts-1.json");
    std::fs::write(&drafts, b"unsaved text").unwrap();
    let kept = left_out::keep_changes(&store_dir, "book", "drafts-1.json", &drafts).unwrap();
    let drafts_open = book.join("drafts-2.json");
    std::fs::write(&drafts_open, b"more unsaved text").unwrap();
    let kept_open =
        left_out::keep_changes(&store_dir, "book", "drafts-2.json", &drafts_open).unwrap();

    #[cfg(unix)]
    let using_chmod = {
        std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&kept).is_ok() {
            std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o600)).unwrap();
            false
        } else {
            std::fs::set_permissions(&kept_open, std::fs::Permissions::from_mode(0o000)).unwrap();
            true
        }
    };
    #[cfg(not(unix))]
    let using_chmod = false;
    if !using_chmod {
        hooks::on("full-sync", || Err(std::io::ErrorKind::StorageFull.into()));
    }

    let options = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().store = Some(Store::open(&store_dir).unwrap());
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();

    let (unchecked_kept, checked_kept, unchecked_open, checked_open) = cx.read(|cx| {
        let strings = &cx.global::<Settings>().active.strings;
        (
            left_out::notice(strings, "errors.workspace.changesLeftOutUnchecked", &kept),
            left_out::notice(strings, "errors.workspace.changesLeftOut", &kept),
            left_out::notice(
                strings,
                "errors.workspace.changesLeftOutUnchecked",
                &kept_open,
            ),
            left_out::notice(strings, "errors.workspace.changesLeftOut", &kept_open),
        )
    });
    let notices = cx.read(|cx| workspaces(cx)[0].read(cx).unwrap().notice_texts());
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(notices.contains(&unchecked_kept), "{notices:?}");
    assert!(notices.contains(&unchecked_open), "{notices:?}");

    // Dismissing one unchecked notice does not mark its copy as seen; the other stays open.
    let dismissed_index = notices.iter().position(|n| n == &unchecked_kept).unwrap();
    cx.update(|cx| {
        workspaces(cx)[0]
            .update(cx, |workspace, _, cx| {
                workspace.dismiss_notice(dismissed_index, cx)
            })
            .unwrap();
    });
    assert_eq!(
        left_out::untold(&store_dir)
            .take_unchecked_copies(&store_dir)
            .len(),
        2
    );

    // Retry while still blocked keeps both unchecked; once readable/flushable, retry replaces
    // the open unchecked notice in place and re-shows the dismissed one as checked.
    let wait = |cx: &mut gpui::TestAppContext, seconds| {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(seconds));
        cx.run_until_parked();
    };
    wait(cx, 61);
    assert_eq!(
        cx.read(|cx| workspaces(cx)[0].read(cx).unwrap().notice_texts()),
        [unchecked_open]
    );

    if using_chmod {
        #[cfg(unix)]
        {
            std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::set_permissions(&kept_open, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    } else {
        hooks::clear();
    }
    wait(cx, 121);
    let notices = cx.read(|cx| workspaces(cx)[0].read(cx).unwrap().notice_texts());
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(notices.contains(&checked_kept), "{notices:?}");
    assert!(notices.contains(&checked_open), "{notices:?}");

    for _ in 0..2 {
        cx.update(|cx| {
            workspaces(cx)[0]
                .update(cx, |workspace, _, cx| workspace.dismiss_notice(0, cx))
                .unwrap();
        });
    }
    assert!(left_out::untold(&store_dir).is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

/// A draft that is there but cannot be read is not lost, and the reader learns where it is.
#[gpui::test]
fn an_unreadable_draft_is_reported_as_kept_with_its_folder(cx: &mut gpui::TestAppContext) {
    start_with_refused_drafts("unreadable-draft", b"{ not json", cx);
}

/// The same for a damaged record of a Save. The start goes on, and the PDF opens as saved.
#[gpui::test]
fn a_damaged_record_of_a_save_is_reported_as_kept_with_its_folder(cx: &mut gpui::TestAppContext) {
    let manifest = crate::store::manifest::Manifest::new("pdf".into(), None);
    let bytes = crate::store::manifest::encode_bytes(&manifest);
    start_with_refused_drafts("damaged-save-record", &bytes, cx);
}

fn start_with_refused_drafts(name: &str, record: &[u8], cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch(name);
    let store_dir = root.join("document-store");
    let draft = store_dir.join("documents").join("draft");
    std::fs::create_dir_all(&draft).unwrap();
    let manifest = draft.join(crate::store::manifest::MANIFEST_NAME);
    std::fs::write(&manifest, record).unwrap();

    // A second one belongs to a tab with a file.
    let named = store_dir.join("documents").join("named");
    std::fs::create_dir_all(&named).unwrap();
    std::fs::write(named.join(crate::store::manifest::MANIFEST_NAME), record).unwrap();
    for folder in [&draft, &named] {
        std::fs::write(folder.join("drafts-meanwhile-1.json"), b"{}").unwrap();
    }

    let store = Store::open(&store_dir).unwrap();
    let tab = checkpoint::TabState {
        tab_id: "tab".into(),
        pane_id: Some("pane".into()),
        file_name: Some("report.pdf".into()),
        source_ref: Some(root.join("report.pdf").to_string_lossy().into_owned()),
        ..Default::default()
    };
    let window = Stored {
        partial: false,
        directories: [("tab".to_owned(), "named".to_owned())].into(),
        workspace: checkpoint::Workspace {
            native_placement: None,
            version: 1,
            captured_at: 1,
            active_pane_id: Some("pane".into()),
            active_tab_id: Some("tab".into()),
            layout: Some(
                serde_json::from_value(json!({"type": "leaf", "paneId": "pane"})).unwrap(),
            ),
            panes: vec![checkpoint::PaneState {
                pane_id: "pane".into(),
                tab_ids: vec!["tab".into()],
                active_tab_id: Some("tab".into()),
            }],
            tabs: vec![tab],
            not_reopened: None,
            restoring: false,
        },
    };
    Checkpoints::new(store.clone())
        .write("window-one", &window)
        .unwrap();
    let options = cx.update(|cx| {
        cx.set_global(Settings::load(Some(&root)));
        crate::application::install_test_workspace(cx);
        crate::assistant::runtime::install_with(None, true, vec![], cx);
        let options = Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: std::time::Duration::ZERO,
            edits: None,
            memory: None,
        };
        install(
            Some(root.clone()),
            Some(store),
            Recent::load(Some(&root), false).unwrap(),
            options.clone(),
            (900., 672.),
            cx,
        );
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();

    let notices = cx.read(|cx| {
        workspaces(cx)
            .into_iter()
            .flat_map(|handle| handle.read(cx).unwrap().notice_texts())
            .collect::<Vec<_>>()
    });
    for (folder, name, saved) in [
        (&draft, "Recovered document.pdf", false),
        (&named, "report.pdf", true),
    ] {
        let folder = folder.display().to_string();
        let text = notices
            .iter()
            .find(|text| text.contains(&folder))
            .unwrap_or_else(|| panic!("no notice names {folder}: {notices:?}"));
        assert!(text.contains(name), "{text}");
        assert_eq!(text.contains("as last saved"), saved, "{text}");
    }
    assert_eq!(std::fs::read(manifest).unwrap(), record);
    for folder in [&draft, &named] {
        assert!(folder.join("drafts-meanwhile-1.json").exists());
    }
    let shown: Vec<_> = cx.read(|cx| {
        let window = workspaces(cx)[0].read(cx).unwrap();
        let tabs = window.agent_tabs().1;
        let names = tabs
            .iter()
            .map(|tab| tab.3.read(cx).agent_tab(cx).file_name);
        names.flatten().collect()
    });
    assert_eq!(shown, ["report.pdf"], "its file still has a tab");
    delete_profile(&root, cx);
}

/// A document whose manifest is not there is named at every start, also after its notice was closed, until
/// the reader wants to hear no more of it. Its folder stays.
#[gpui::test]
fn the_reader_ends_the_notice_of_a_document_that_cannot_open(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("unproved-notice");
    let store_dir = root.join("document-store");
    let folder = store_dir.join("documents").join("book");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("r1.pdf"), b"work").unwrap();
    std::fs::create_dir(store_dir.join("left-out")).unwrap();
    let list = store_dir.join("left-out/left-out.json");
    std::fs::write(&list, br#"{"documents":{"book":"due"}}"#).unwrap();
    let store = Store::open(&store_dir).unwrap();
    let options = cx.update(|cx| {
        cx.set_global(Settings::load(Some(&root)));
        crate::application::install_test_workspace(cx);
        crate::assistant::runtime::install_with(None, true, vec![], cx);
        let options = Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: std::time::Duration::ZERO,
            edits: None,
            memory: None,
        };
        install(
            Some(root.clone()),
            Some(store),
            Recent::load(Some(&root), false).unwrap(),
            options.clone(),
            (900., 672.),
            cx,
        );
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();

    let due = || {
        !left_out::untold(&store_dir)
            .take_unproved(&store_dir)
            .is_empty()
    };
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let place = folder.to_string_lossy().into_owned();
    let shown = |cx: &gpui::TestAppContext| {
        let notices = cx.read(|cx| handle.read(cx).unwrap().notice_texts());
        notices.iter().position(|text| text.contains(&place))
    };
    let index = shown(cx).expect("the folder is named");
    assert!(due());
    handle
        .update(cx, |workspace, _, cx| workspace.dismiss_notice(index, cx))
        .unwrap();
    assert!(shown(cx).is_none() && due(), "closed for this session only");

    let settle = handle
        .update(cx, |workspace, _, cx| {
            workspace.add_unproved_notice(folder.clone(), cx);
            let toasts = workspace.toasts();
            let host = toasts.read(cx);
            let item = host
                .ids()
                .iter()
                .filter_map(|id| host.item_for_test(id))
                .find(|item| item.title.contains(&place))
                .unwrap();
            let labels: Vec<_> = item.actions.iter().map(|a| a.label.to_string()).collect();
            assert_eq!(labels, ["Reveal in Folder", "Do not tell me again"]);
            item.actions[1].on_click.clone()
        })
        .unwrap();
    cx.update_window(handle.window(), |_, window, cx| settle(window, cx))
        .unwrap();
    cx.run_until_parked();
    assert!(shown(cx).is_none() && !due());
    assert_eq!(std::fs::read(folder.join("r1.pdf")).unwrap(), b"work");
    delete_profile(&root, cx);
}

/// W08: a failed session claim (e.g., unreadable workspaces path) is reported at startup instead
/// of silently opening an empty window.
#[gpui::test]
fn failed_session_claim_surfaces_session_restore_notice(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("w08-claim-fail");
    let store_dir = root.join("document-store");
    std::fs::create_dir_all(&store_dir).unwrap();
    // A regular file where the `workspaces` directory belongs causes `plan_claim` to fail.
    std::fs::write(store_dir.join(checkpoint::WORKSPACES_DIR), b"not a dir").unwrap();

    let store = Store::open(&store_dir).unwrap();
    let options = cx.update(|cx| {
        cx.set_global(Settings::load(Some(&root)));
        crate::application::install_test_workspace(cx);
        crate::assistant::runtime::install_with(None, true, vec![], cx);
        let options = Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: std::time::Duration::ZERO,
            edits: None,
            memory: None,
        };
        install(
            Some(root.clone()),
            Some(store),
            Recent::load(Some(&root), false).unwrap(),
            options.clone(),
            (900., 672.),
            cx,
        );
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();

    let expected = cx.read(|cx| {
        cx.global::<Settings>()
            .active
            .strings
            .text("errors.workspace.sessionRestoreDescription")
            .to_owned()
    });
    let notices = cx.read(|cx| {
        workspaces(cx)
            .into_iter()
            .flat_map(|handle| handle.read(cx).unwrap().notice_texts())
            .collect::<Vec<_>>()
    });
    assert!(
        notices.contains(&expected),
        "expected session restore notice in {notices:?}"
    );
    delete_profile(&root, cx);
}

/// What the window says after a start with `profile` and the store of an installed app, which lies elsewhere.
fn told_at_start(cx: &gpui::TestAppContext, profile: &Path, store: &Store) -> Vec<String> {
    let cx = cx.new_app();
    let options = cx.update(|cx| {
        let options = test_session(cx);
        install(
            Some(profile.to_owned()),
            Some(store.clone()),
            Recent::load(Some(profile), false).unwrap(),
            options.clone(),
            (900., 672.),
            cx,
        );
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    let told = cx.read(|cx| workspaces(cx)[0].read(cx).unwrap().notice_texts());
    cx.quit();
    told
}

/// A damaged list of kept originals is set aside at the start, or by a Save during the session. A start
/// names the place of each once.
#[gpui::test]
fn each_damaged_list_of_kept_originals_is_named_once(cx: &mut gpui::TestAppContext) {
    use crate::store::{fsio, kept_notices};
    let root = crate::store::testing::scratch("kept-notices-told");
    let profile = root.join("profile");
    std::fs::create_dir(&profile).unwrap();
    let store = Store::open(&root.join("state/namespace/document-store")).unwrap();
    let list = kept_notices::path(&profile);
    let mut known = Vec::new();
    for damage in ["{ at a start", "{ at a later start", "{ found by a Save"] {
        std::fs::write(&list, damage).unwrap();
        if damage.contains("Save") {
            let (book, kept) = ("book.pdf", "book (original).pdf");
            let (book, kept) = (root.join(book), root.join(kept));
            let kept = KeptOriginal::new(&book, kept, KeptCause::FailedSave);
            kept_notices::remember(&profile, &kept).unwrap();
        }
        let told = told_at_start(cx, &profile, &store);
        let mut aside = fsio::list(&profile).unwrap();
        aside.retain(|name| name.ends_with(".corrupt") && !known.contains(name));
        assert_eq!(aside.len(), 1, "{damage}: {aside:?}");
        let place = profile.join(&aside[0]);
        assert_eq!(std::fs::read_to_string(&place).unwrap(), damage);
        assert_eq!(told.len(), 1, "{damage}: {told:?}");
        assert!(told[0].contains(place.to_str().unwrap()), "{told:?}");
        known.append(&mut aside);
        let told = told_at_start(cx, &profile, &store);
        assert_eq!(told, Vec::<String>::new(), "{damage}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// ED-24: a persisted kept-original notice reappears when the document opens and is forgotten on
/// dismissal.
#[gpui::test]
fn kept_original_notice_shows_on_open_until_dismissed(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("ed24-open-notice");
    let pdf = root.join("book.pdf");
    let kept = root.join("book (original).pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    std::fs::write(&kept, b"%PDF-1.4 earlier\n").unwrap();
    let kept = KeptOriginal::new(&pdf, kept, KeptCause::OtherProgram);
    crate::store::kept_notices::remember(&root, &kept).unwrap();
    let copy = root.join("book (original 2).pdf");
    std::fs::write(&copy, b"%PDF-1.4 between\n").unwrap();
    let failed = KeptOriginal::new(&pdf, copy, KeptCause::FailedSave);
    crate::store::kept_notices::remember(&root, &failed).unwrap();

    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(&root)));
        crate::ui::install(cx);
        crate::application::install_test_workspace(cx);
        crate::assistant::runtime::install_with(None, true, vec![], cx);
        let options = Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: std::time::Duration::ZERO,
            edits: None,
            memory: None,
        };
        install(
            Some(root.clone()),
            None,
            Recent::load(Some(&root), false).unwrap(),
            options.clone(),
            (900., 672.),
            cx,
        );
        let opened = cx.global::<Session>().readers.inert_pdf(pdf.clone(), page);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();

    let [expected, of_failed] = cx.read(|cx| {
        let strings = &cx.global::<Settings>().active.strings;
        [&kept, &failed].map(|notice| crate::store::kept_notices::format_notice(notice, strings))
    });
    let notices = cx.read(|cx| workspaces(cx)[0].read(cx).unwrap().notice_texts());
    assert!(
        notices.contains(&expected) && notices.contains(&of_failed),
        "expected both kept-original notices in {notices:?}"
    );
    // Dismissing a notice forgets it from kept-original-notices.json, and only it.
    let index = notices.iter().position(|n| n == &expected).unwrap();
    cx.update(|cx| {
        let handle = workspaces(cx)[0];
        handle
            .update(cx, |workspace, _, cx| workspace.dismiss_notice(index, cx))
            .unwrap();
    });
    cx.run_until_parked();
    assert_eq!(crate::store::kept_notices::find(&root, &pdf), [failed]);

    // The Save names all the copies, each until its own notice is closed.
    let store = root.join("document-store");
    std::fs::create_dir_all(store.join("documents/book")).unwrap();
    let mut places = Vec::new();
    for name in ["drafts-1.json", "drafts-meanwhile-1.json"] {
        let drafts = root.join(name);
        std::fs::write(&drafts, name).unwrap();
        let copy = left_out::keep_changes(&store, "book", name, &drafts).unwrap();
        left_out::seen(&copy).unwrap();
        places.push(copy.to_string_lossy().into_owned());
    }
    let copies = left_out::name_again(&store, "book").unwrap();
    cx.update(|cx| add_unsaved_copy_notices(copies, cx));
    cx.run_until_parked();
    for place in places {
        let notices = cx.read(|cx| workspaces(cx)[0].read(cx).unwrap().notice_texts());
        let index = notices.iter().position(|n| n.contains(&place)).unwrap();
        assert!(!left_out::untold(&store).is_empty());
        cx.update(|cx| {
            workspaces(cx)[0]
                .update(cx, |workspace, _, cx| workspace.dismiss_notice(index, cx))
                .unwrap();
        });
    }
    assert!(left_out::untold(&store).is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

/// Dismissing a kept-original notice before its initial note worker writes keeps it absent from disk,
/// and a late lookup result that ran before dismissal never revives it in the window.
#[gpui::test]
fn dismissed_kept_notice_stays_gone_before_write_and_after_late_lookup(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("ed24-dismiss-race");
    let pdf = root.join("book.pdf");
    let first_kept = root.join("book (original).pdf");
    let second_kept = root.join("book (original 2).pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    std::fs::write(&first_kept, b"%PDF-1.4 first\n").unwrap();
    std::fs::write(&second_kept, b"%PDF-1.4 second\n").unwrap();

    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(&root)));
        crate::ui::install(cx);
        crate::application::install_test_workspace(cx);
        crate::assistant::runtime::install_with(None, true, vec![], cx);
        let options = Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: std::time::Duration::ZERO,
            edits: None,
            memory: None,
        };
        install(
            Some(root.clone()),
            None,
            Recent::load(Some(&root), false).unwrap(),
            options.clone(),
            (900., 672.),
            cx,
        );
        let opened = cx.global::<Session>().readers.inert_pdf(pdf.clone(), page);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();

    // Order 1: dismissal arrives immediately on the window before `write_kept_note` runs its `note` worker.
    let first = KeptOriginal::new(&pdf, first_kept.clone(), KeptCause::FailedSave);
    cx.update(|cx| {
        remember_kept_originals(vec![first.clone()], cx);
        let handle = workspaces(cx)[0];
        handle
            .update(cx, |workspace, _, cx| {
                assert_eq!(workspace.notice_texts().len(), 1);
                workspace.dismiss_notice(0, cx);
            })
            .unwrap();
    });
    cx.run_until_parked();
    assert!(
        cx.read(|cx| workspaces(cx)[0]
            .read(cx)
            .unwrap()
            .notice_texts()
            .is_empty()),
        "dismissed notice must stay gone from the window"
    );
    assert_eq!(
        crate::store::kept_notices::find(&root, &pdf),
        [],
        "dismissed notice must not be inserted by the later write_kept_note worker"
    );

    // Order 2: an earlier lookup result arriving after dismissal never revives the dismissed receipt,
    // while a brand-new receipt at the same path still shows.
    let second = KeptOriginal::new(&pdf, second_kept.clone(), KeptCause::OtherProgram);
    crate::store::kept_notices::remember(&root, &second).unwrap();
    let stale_lookup = crate::store::kept_notices::find(&root, &pdf);
    assert_eq!(stale_lookup.len(), 1);
    cx.update(|cx| {
        let handle = workspaces(cx)[0];
        handle
            .update(cx, |workspace, _, cx| {
                workspace.add_kept_notice(stale_lookup[0].clone(), cx);
                assert_eq!(workspace.notice_texts().len(), 1);
                workspace.dismiss_notice(0, cx);
                // Late lookup result for the same receipt arrives after dismissal.
                workspace.add_kept_notice(stale_lookup[0].clone(), cx);
            })
            .unwrap();
    });
    cx.run_until_parked();
    assert!(
        cx.read(|cx| workspaces(cx)[0]
            .read(cx)
            .unwrap()
            .notice_texts()
            .is_empty()),
        "late lookup result must not revive a dismissed receipt"
    );
    assert_eq!(crate::store::kept_notices::find(&root, &pdf), []);

    // A fresh receipt at the same path is unaffected by the earlier receipt's dismissal.
    let newer = KeptOriginal::new(&pdf, second_kept.clone(), KeptCause::FailedSave);
    cx.update(|cx| {
        remember_kept_originals(vec![newer.clone()], cx);
    });
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| workspaces(cx)[0].read(cx).unwrap().notice_texts().len()),
        1
    );
    assert_eq!(crate::store::kept_notices::find(&root, &pdf), [newer]);

    // Legacy receipt-less notice: a stale lookup captured before dismissal also never revives it.
    let legacy_kept = root.join("book (original 3).pdf");
    std::fs::write(&legacy_kept, b"%PDF-1.4 legacy\n").unwrap();
    let legacy_map = serde_json::json!({
        crate::store::kept_notices::normalize_key(&pdf): legacy_kept.to_string_lossy()
    });
    std::fs::write(
        crate::store::kept_notices::path(&root),
        legacy_map.to_string(),
    )
    .unwrap();
    let stale_legacy = crate::store::kept_notices::find(&root, &pdf);
    assert_eq!(stale_legacy.len(), 1);
    cx.update(|cx| {
        let handle = workspaces(cx)[0];
        handle
            .update(cx, |workspace, _, cx| {
                workspace.dismiss_notice(0, cx);
                workspace.add_kept_notice(stale_legacy[0].clone(), cx);
                assert_eq!(workspace.notice_texts().len(), 1);
                workspace.dismiss_notice(0, cx);
                workspace.add_kept_notice(stale_legacy[0].clone(), cx);
            })
            .unwrap();
    });
    cx.run_until_parked();
    assert!(
        cx.read(|cx| workspaces(cx)[0]
            .read(cx)
            .unwrap()
            .notice_texts()
            .is_empty()),
        "late lookup result must not revive a dismissed legacy notice"
    );
    assert_eq!(crate::store::kept_notices::find(&root, &pdf), []);
    std::fs::remove_dir_all(root).unwrap();
}

/// Replacing a kept-original notice with a different receipt assigns a new notice and toast ID so a
/// click captured on the earlier toast never dismisses the replacement; updating the same receipt
/// keeps its ID, and a fresher lookup still replaces an earlier lookup after removals.
#[gpui::test]
fn captured_dismiss_action_of_earlier_receipt_keeps_replacement(cx: &mut gpui::TestAppContext) {
    let root =
        std::fs::canonicalize(crate::store::testing::scratch("ed24-toast-id-per-receipt")).unwrap();
    let pdf = root.join("book.pdf");
    let kept = root.join("book (original).pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    std::fs::write(&kept, b"%PDF-1.4 version-a\n").unwrap();

    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(&root)));
        crate::ui::install(cx);
        crate::application::install_test_workspace(cx);
        crate::assistant::runtime::install_with(None, true, vec![], cx);
        let options = Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: std::time::Duration::ZERO,
            edits: None,
            memory: None,
        };
        install(
            Some(root.clone()),
            None,
            Recent::load(Some(&root), false).unwrap(),
            options.clone(),
            (900., 672.),
            cx,
        );
        let opened = cx.global::<Session>().readers.inert_pdf(pdf.clone(), page);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();

    let toast_ids = |cx: &mut gpui::TestAppContext| -> Vec<String> {
        cx.read(|cx| {
            workspaces(cx)[0]
                .read(cx)
                .unwrap()
                .toasts()
                .read(cx)
                .ids()
                .into_iter()
                .map(|id| id.to_string())
                .collect()
        })
    };

    // 1. Show receipt A, capture A's toast dismiss action, let receipt B arrive, then run A's action.
    crate::store::kept_notices::begin(&root);
    let first = KeptOriginal::new(&pdf, kept.clone(), KeptCause::OtherProgram);
    crate::store::kept_notices::remember(&root, &first).unwrap();
    let shown_a = crate::store::kept_notices::find(&root, &pdf).remove(0);
    cx.update(|cx| {
        workspaces(cx)[0]
            .update(cx, |workspace, _, cx| {
                workspace.add_kept_notice(shown_a.clone(), cx);
            })
            .unwrap();
    });
    let ids_a = toast_ids(cx);
    assert_eq!(ids_a.len(), 1, "{ids_a:?}");
    let captured_a_id = ids_a[0].clone();

    std::fs::remove_file(&kept).unwrap();
    let hidden = crate::store::publication::displaced_path(&pdf);
    std::fs::write(&hidden, b"%PDF-1.4 version-b-longer\n").unwrap();
    let second =
        crate::store::publication::keep_original_beside(&hidden, &pdf, Some(KeptCause::FailedSave))
            .unwrap();
    assert_eq!(second.kept, kept);
    cx.update(|cx| {
        remember_kept_originals(vec![second.clone()], cx);
    });
    cx.run_until_parked();

    let ids_b = toast_ids(cx);
    assert_eq!(ids_b.len(), 1, "{ids_b:?}");
    assert_ne!(
        ids_b[0], captured_a_id,
        "a different receipt must get a distinct toast ID"
    );

    // Run the dismiss action captured from A's toast button before repaint.
    let dismissed_old = cx.update(|cx| {
        let handle = workspaces(cx)[0];
        let toasts = handle.read(cx).unwrap().toasts();
        handle
            .update(cx, |_, window, cx| {
                toasts.update(cx, |host, cx| host.dismiss(&captured_a_id, window, cx))
            })
            .unwrap()
    });
    cx.run_until_parked();
    assert!(!dismissed_old, "captured action for A must be a no-op");
    assert_eq!(toast_ids(cx), ids_b, "B's toast must stay");
    assert_eq!(
        cx.read(|cx| workspaces(cx)[0].read(cx).unwrap().notice_texts().len()),
        1,
        "B's window notice must stay"
    );
    assert_eq!(
        crate::store::kept_notices::find(&root, &pdf),
        std::slice::from_ref(&second),
        "B must remain persisted on disk"
    );

    // Dismiss B cleanly before testing same-receipt update and lookup freshness.
    cx.update(|cx| {
        workspaces(cx)[0]
            .update(cx, |workspace, _, cx| workspace.dismiss_notice(0, cx))
            .unwrap();
    });
    cx.run_until_parked();
    assert_eq!(crate::store::kept_notices::find(&root, &pdf), []);

    // 2. Updating the SAME receipt (Unverified -> FailedSave) keeps its toast ID.
    crate::store::kept_notices::begin(&root);
    let third = KeptOriginal::new(&pdf, kept.clone(), KeptCause::FailedSave);
    let noted = crate::store::kept_notices::note(&root, &third).unwrap();
    let unverified = crate::store::kept_notices::find(&root, &pdf).remove(0);
    assert_eq!(unverified.cause, KeptCause::Unverified);
    cx.update(|cx| {
        workspaces(cx)[0]
            .update(cx, |workspace, _, cx| {
                workspace.add_kept_notice(unverified.clone(), cx);
            })
            .unwrap();
    });
    let ids_c = toast_ids(cx);
    assert_eq!(ids_c.len(), 1, "{ids_c:?}");

    crate::store::kept_notices::remember_noted(&root, &third, &noted).unwrap();
    let verified = crate::store::kept_notices::find(&root, &pdf).remove(0);
    assert_eq!(verified.cause, KeptCause::FailedSave);
    cx.update(|cx| {
        workspaces(cx)[0]
            .update(cx, |workspace, _, cx| {
                workspace.add_kept_notice(verified.clone(), cx);
            })
            .unwrap();
    });
    assert_eq!(
        toast_ids(cx),
        ids_c,
        "updating the same receipt should reuse its toast ID"
    );

    // 3. A fresher lookup for a new receipt replaces an older lookup even after the earlier entry was removed,
    // while a stale lookup does not overwrite the fresher one.
    crate::store::kept_notices::forget(&root, &verified).unwrap();
    std::fs::write(&kept, b"%PDF-1.4 version-d-even-longer\n").unwrap();
    let fourth = KeptOriginal::new(&pdf, kept.clone(), KeptCause::OtherProgram);
    crate::store::kept_notices::remember(&root, &fourth).unwrap();
    let fresher_lookup = crate::store::kept_notices::find(&root, &pdf).remove(0);
    assert_eq!(fresher_lookup.cause, KeptCause::OtherProgram);

    cx.update(|cx| {
        workspaces(cx)[0]
            .update(cx, |workspace, _, cx| {
                workspace.add_kept_notice(fresher_lookup.clone(), cx);
            })
            .unwrap();
    });
    let ids_d = toast_ids(cx);
    assert_eq!(ids_d.len(), 1, "{ids_d:?}");
    assert_ne!(ids_d[0], ids_c[0]);

    // Replaying the older lookup does not replace the fresher one.
    cx.update(|cx| {
        workspaces(cx)[0]
            .update(cx, |workspace, _, cx| {
                workspace.add_kept_notice(verified.clone(), cx);
            })
            .unwrap();
    });
    assert_eq!(toast_ids(cx), ids_d);

    std::fs::remove_dir_all(root).unwrap();
}

/// W20: a window is named by its active tab's document, on the platform and
/// in the other windows' Window menu, and by the product with no document.
#[gpui::test]
fn windows_are_named_by_their_active_document(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("window-title");
    let path = root.join("Synthetic title.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        let page = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        window::open(options.clone(), vec![Seed::opened(Ok(opened))], None, cx);
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let handles = cx.read(workspaces);
    let title = |handle: WorkspaceHandle, cx: &mut gpui::TestAppContext| {
        gpui::VisualTestContext::from_window(handle.window(), cx).window_title()
    };
    assert_eq!(
        title(handles[0], cx).as_deref(),
        Some("Synthetic title.pdf")
    );
    let product = crate::version::product_name();
    assert_eq!(title(handles[1], cx).as_deref(), Some(product));

    // The blank window's Window menu names the other window by its document.
    handles[1]
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    let names = cx.update(|cx| {
        assert_eq!(
            cx.active_window().map(|w| w.window_id()),
            Some(handles[1].window_id())
        );
        let ctx = crate::workspace::actions::context(cx, |key| key.to_owned());
        [ctx.move_targets, ctx.merge_targets]
            .into_iter()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| match item {
                        gpui::MenuItem::Action { name, .. } => Some(name.to_string()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(names.len(), 2, "{names:?}");
    for submenu in names {
        assert!(
            submenu.contains(&"Synthetic title.pdf".to_owned()),
            "{submenu:?}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// Three synthetic PDFs in one window's pane, the last in front.
pub(crate) fn three_tabs(
    root: &std::path::Path,
    cx: &mut gpui::TestAppContext,
) -> (WorkspaceHandle, Vec<String>) {
    cx.update(|cx| {
        let options = test_session(cx);
        let page = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        let seeds = ["One.pdf", "Two.pdf", "Three.pdf"]
            .into_iter()
            .map(|name| {
                let path = root.join(name);
                std::fs::write(&path, b"%PDF-1.4\n").unwrap();
                Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path, page)))
            })
            .collect();
        window::open(options, seeds, None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let tabs = handle
        .update(cx, |w, _, _| {
            w.agent_tabs().1.into_iter().map(|t| t.0.clone()).collect()
        })
        .unwrap();
    (handle, tabs)
}

fn shown(handle: WorkspaceHandle, cx: &mut impl AppContext) -> (Option<String>, usize) {
    handle
        .update(cx, |w, _, _| {
            let (active, tabs) = w.agent_tabs();
            (active.cloned(), tabs.len())
        })
        .unwrap()
}

/// W17: opening an inactive tab's menu changes nothing; the chosen command brings that tab to the
/// front and acts on it. The keys walk Stable's rows: New Tab, Close Tab, Close Others.
#[gpui::test]
fn a_tab_menu_acts_on_its_tab_only_when_a_command_is_chosen(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("tab-menu");
    let (handle, tabs) = three_tabs(&root, cx);
    assert_eq!(shown(handle, cx), (Some(tabs[2].clone()), 3));
    let open_menu = |cx: &mut gpui::TestAppContext| {
        handle
            .update(cx, |w, window, cx| w.tab_menu(&tabs[1], None, window, cx))
            .unwrap();
        cx.run_until_parked();
    };
    open_menu(cx);
    assert_eq!(
        shown(handle, cx),
        (Some(tabs[2].clone()), 3),
        "opening activated"
    );
    cx.simulate_keystrokes(handle.window(), "escape");
    assert_eq!(
        shown(handle, cx),
        (Some(tabs[2].clone()), 3),
        "dismissing acted"
    );
    open_menu(cx);
    // The first Down selects New Tab, as in Stable's menu opened by the pointer.
    cx.simulate_keystrokes(handle.window(), "down down down enter");
    cx.run_until_parked();
    assert_eq!(shown(handle, cx), (Some(tabs[1].clone()), 1));
    std::fs::remove_dir_all(root).unwrap();
}

/// W17: Close Tabs to the Right keeps the tab and those before it, and a tab's menu names the other
/// windows by title; choosing one moves the tab there.
#[gpui::test]
fn a_tab_menu_closes_to_the_right_and_moves_to_a_named_window(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("tab-menu-move");
    let checkpoints = Checkpoints::new(Store::open(&root).unwrap());
    let (sender, writes) = mpsc::channel();
    let (handle, tabs) = three_tabs(&root, cx);
    cx.update(|cx| {
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
    });
    // New Tab, Close Tab, Close Others, Close Tabs to the Right.
    handle
        .update(cx, |w, window, cx| w.tab_menu(&tabs[0], None, window, cx))
        .unwrap();
    cx.simulate_keystrokes(handle.window(), "down down down down enter");
    cx.run_until_parked();
    assert_eq!(shown(handle, cx), (Some(tabs[0].clone()), 1));

    let options = cx.read(|cx| cx.global::<Session>().options.clone());
    cx.update(|cx| window::open(options, vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    let other = cx.read(|cx| {
        workspaces(cx)
            .into_iter()
            .find(|w| w.window_id() != handle.window_id())
            .unwrap()
    });
    // One tab: New Tab, Close Tab, Split Right, Split Down, Show in Folder, Copy Path, then the
    // other window by its title.
    handle
        .update(cx, |w, window, cx| w.tab_menu(&tabs[0], None, window, cx))
        .unwrap();
    cx.simulate_keystrokes(handle.window(), "up enter");
    // Every checkpoint write succeeds.
    for _ in 0..4 {
        cx.run_until_parked();
        for job in writes.try_iter() {
            match job {
                Job::Write {
                    written: Some(written),
                    ..
                } => {
                    let _ = written.send(true);
                }
                Job::Barrier(done) => {
                    let _ = done.send(true);
                }
                _ => {}
            }
        }
    }
    cx.run_until_parked();
    assert!(
        !cx.read(workspaces).contains(&handle),
        "the emptied window closed"
    );
    assert_eq!(shown(other, cx).0, Some(tabs[0].clone()));
    std::fs::remove_dir_all(root).unwrap();
}

/// The BGK lane's finding: Move Tab to New Window in a session with no checkpoint store (a
/// diagnostic `--log` run) rolled back, because the destination waited for a checkpoint write
/// that never came. With nothing to write, the move completes.
#[gpui::test]
fn a_tab_moves_to_a_new_window_without_a_checkpoint_store(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("tab-menu-new-window");
    let (handle, tabs) = three_tabs(&root, cx);
    assert!(cx.read(|cx| cx.global::<Session>().writer.is_none()));
    handle
        .update(cx, |w, window, cx| w.tab_menu(&tabs[1], None, window, cx))
        .unwrap();
    // Move Tab to New Window is the last row.
    cx.simulate_keystrokes(handle.window(), "up enter");
    cx.run_until_parked();
    let windows = cx.read(workspaces);
    assert_eq!(windows.len(), 2, "the tab opened in a second window");
    let destination = windows.into_iter().find(|w| *w != handle).unwrap();
    assert_eq!(shown(destination, cx), (Some(tabs[1].clone()), 1));
    assert_eq!(shown(handle, cx).1, 2);
    std::fs::remove_dir_all(root).unwrap();
}

/// C4 second review: Save As is enabled on a clean PDF and prompts for a destination.
#[gpui::test]
fn clean_pdf_save_as_opens_new_path_prompt(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("c4-clean-save-as");
    let pdf = root.join("clean.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx.global::<Session>().readers.inert_pdf(pdf.clone(), page);
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let mut edits = PilotEdit::new(pdf.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(pdf.clone(), revision, Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let save_as = if cfg!(target_os = "macos") {
        "cmd-shift-s"
    } else {
        "ctrl-shift-s"
    };
    cx.simulate_keystrokes(handle.window(), save_as);
    assert!(
        cx.did_prompt_for_new_path(),
        "Save As on a clean PDF must prompt for a destination"
    );
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    std::fs::remove_dir_all(root).unwrap();
}

/// C4 second review: Edit > Undo and Redo act on a focused text field before the document.
#[gpui::test]
fn edit_undo_redo_acts_on_focused_text_field_before_document(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("c4-undo-field-first");
    let pdf = root.join("book.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx.global::<Session>().readers.inert_pdf(pdf.clone(), page);
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let mut edits = PilotEdit::new(pdf.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let mut draft =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        draft.text = "Saved doc note".into();
        edits.accept_sticky(draft).unwrap();
        assert!(edits.can_undo(), "document has one undoable edit");
        let shared = cx.new(|cx| SharedDocument::new(pdf.clone(), revision, Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);

    // Open the page-navigation text field and type into it so it holds focus and its own undo history.
    let go_to_page = if cfg!(target_os = "macos") {
        "cmd-alt-g"
    } else {
        "ctrl-g"
    };
    cx.simulate_keystrokes(handle.window(), go_to_page);
    cx.run_until_parked();
    cx.simulate_keystrokes(handle.window(), "9");
    cx.run_until_parked();

    // Dispatch Edit > Undo (field::Undo): it must undo the text field, leaving the document edit intact.
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(field::Undo), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().can_undo()),
        "Edit > Undo while a text field is focused must not undo the document"
    );

    // Dismiss the page field so focus returns to the viewer; Edit > Undo now undoes the document.
    cx.simulate_keystrokes(handle.window(), "escape");
    cx.run_until_parked();
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(field::Undo), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        !cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().can_undo()),
        "Edit > Undo with no focused text field must undo the document"
    );
    assert!(
        cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().can_redo()),
        "document must now be redoable"
    );
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(field::Redo), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().can_undo()),
        "Edit > Redo with no focused text field must redo the document"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// W21: reopening when zero windows exist creates a fresh workspace window.
#[gpui::test]
fn reopen_opens_a_window_when_none_remain(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let _ = test_session(cx);
        assert!(workspaces(cx).is_empty());
        reopen(cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| workspaces(cx).len()), 1);
}

fn panes(handle: WorkspaceHandle, cx: &mut impl AppContext) -> Vec<Vec<String>> {
    handle
        .update(cx, |w, _, _| {
            let (_, tabs) = w.agent_tabs();
            let mut panes: Vec<(String, Vec<String>)> = Vec::new();
            for (tab, pane, ..) in tabs {
                match panes.iter_mut().find(|(id, _)| id == pane) {
                    Some((_, list)) => list.push(tab.clone()),
                    None => panes.push((pane.clone(), vec![tab.clone()])),
                }
            }
            panes.into_iter().map(|(_, tabs)| tabs).collect()
        })
        .unwrap()
}

/// Presses on `from`, moves in steps to `to` and releases there, as a hand drags.
fn drag(
    cx: &mut gpui::VisualTestContext,
    from: gpui::Point<gpui::Pixels>,
    to: gpui::Point<gpui::Pixels>,
) {
    use gpui::{Modifiers, MouseButton};
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    for step in 1..=8 {
        let t = step as f32 / 8.;
        let at = gpui::point(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
        cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::default());
        cx.run_until_parked();
    }
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
}

/// W16: a tab drags across panes and onto pane edges. An inactive tab dropped on its own pane's
/// edge moves into a new pane there; a tab dropped on another pane's tab joins that pane before it;
/// the shown PDF dropped on its own pane's edge opens a second view of itself there.
#[gpui::test]
fn tabs_drag_onto_pane_edges_and_across_panes(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("tab-drag");
    let (handle, tabs) = three_tabs(&root, cx);
    let (alpha, beta, gamma) = (&tabs[0], &tabs[1], &tabs[2]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();
    let bounds = |view: &mut gpui::VisualTestContext, selector: String| {
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.debug_bounds(Box::leak(selector.into_boxed_str()))
            .unwrap_or_else(|| panic!("drawn"))
    };
    let pane_of = |view: &mut gpui::VisualTestContext, tab: &str| {
        handle
            .update(view, |w, _, _| {
                w.agent_tabs()
                    .1
                    .into_iter()
                    .find(|(id, ..)| *id == tab)
                    .map(|(_, pane, ..)| pane.clone())
            })
            .unwrap()
            .unwrap()
    };

    // A release after switching away cannot accept the split preview.
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    let pane = pane_of(&mut view, gamma);
    let content = bounds(&mut view, format!("content-{pane}"));
    let from = bounds(&mut view, format!("tab-{gamma}")).center();
    let edge = gpui::point(content.right() - gpui::px(10.), content.center().y);
    view.simulate_mouse_down(from, gpui::MouseButton::Left, gpui::Modifiers::none());
    view.simulate_mouse_move(
        content.center(),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.simulate_mouse_move(edge, gpui::MouseButton::Left, gpui::Modifiers::none());
    let preview: &'static str = Box::leak(format!("drop-preview-{pane}").into_boxed_str());
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.debug_bounds(preview).is_some());
    view.deactivate_window();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.debug_bounds(preview).is_none());
    assert!(!view.read(|cx| cx.has_active_drag()));
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    view.simulate_mouse_up(edge, gpui::MouseButton::Left, gpui::Modifiers::none());
    assert_eq!(panes(handle, &mut view), std::slice::from_ref(&tabs));

    // Beta is not shown: on its own pane's right edge it moves into a new pane there.
    let first = pane_of(&mut view, beta);
    let content = bounds(&mut view, format!("content-{first}"));
    let from = bounds(&mut view, format!("tab-{beta}")).center();
    drag(
        &mut view,
        from,
        gpui::point(content.right() - gpui::px(10.), content.center().y),
    );
    assert_eq!(
        panes(handle, &mut view),
        [vec![alpha.clone(), gamma.clone()], vec![beta.clone()]]
    );
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(beta));

    // Gamma onto Beta's left half in the other pane: it goes before Beta.
    let from = bounds(&mut view, format!("tab-{gamma}")).center();
    let beta_bounds = bounds(&mut view, format!("tab-{beta}"));
    let to = gpui::point(
        beta_bounds.center().x - gpui::px(4.),
        beta_bounds.center().y,
    );
    drag(&mut view, from, to);
    assert_eq!(
        panes(handle, &mut view),
        [vec![alpha.clone()], vec![gamma.clone(), beta.clone()]]
    );

    // Gamma, shown in its pane, onto that pane's bottom edge: a second view of Gamma below.
    let second = pane_of(&mut view, gamma);
    let content = bounds(&mut view, format!("content-{second}"));
    let from = bounds(&mut view, format!("tab-{gamma}")).center();
    drag(
        &mut view,
        from,
        gpui::point(content.center().x, content.bottom() - gpui::px(8.)),
    );
    let after = panes(handle, &mut view);
    assert_eq!(after.len(), 3, "{after:?}");
    assert_eq!(after[1], [gamma.clone(), beta.clone()]);
    assert_eq!(after[2].len(), 1, "the new view is in the pane below");
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_cancelled_preservation_receipt_cannot_settle_a_new_restart(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    assert!(cx.read(can_restart));
    let first = std::rc::Rc::new(std::cell::Cell::new(None));
    let second = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let old = first.clone();
        begin_update_restart(move |written, _| old.set(Some(written.is_ok())), cx);
        clear_update_restart(cx);
        let new = second.clone();
        begin_update_restart(move |written, _| new.set(Some(written.is_ok())), cx);
    });
    cx.run_until_parked();
    assert_eq!(first.get(), None);
    assert_eq!(second.get(), Some(true));
}

/// W45: one clean open PDF tab (alongside Settings) does not block an update
/// restart, writes a durable checkpoint recording its exact page and zoom, and
/// restores through the normal W12 session claim.
#[gpui::test]
fn w45_clean_open_tab_allows_update_restart_and_checkpoint_lists_it(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("w45-clean-restart");
    let store = Store::open(&root).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("clean.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![page; 5]);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.view = Some(crate::viewport::ViewState::from_checkpoint(
            &checkpoint::TabState {
                current_page: Some(3),
                zoom: Some(1.5),
                zoom_mode: Some("custom".into()),
                ..Default::default()
            },
        ));
        window::open(options, vec![seed, Seed::blank()], None, cx);
    });
    cx.run_until_parked();

    // Open Settings in the blank tab, mirroring Settings -> Updates -> Install and Restart.
    let handle = cx.read(|cx| workspaces(cx)[0]);
    handle
        .update(cx, |workspace, window, cx| {
            let (active, tabs) = workspace.agent_tabs();
            let active = active.unwrap();
            let viewer = tabs.into_iter().find(|(id, ..)| *id == active).unwrap().3;
            viewer.update(cx, |viewer, cx| viewer.open_settings_page(window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    assert!(
        cx.read(can_restart),
        "a clean open PDF tab alongside Settings must allow update restart"
    );

    let ready = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let ready = ready.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    for _ in 0..10 {
        cx.run_until_parked();
        write_queued(&writes, &checkpoints);
    }
    assert_eq!(ready.get(), Some(true), "clean tab update restart proceeds");

    let found = checkpoints.read_all().unwrap();
    assert_eq!(found.len(), 1, "one window checkpoint written");
    let stored = found[0].1.clone().unwrap().unwrap();
    assert!(!stored.workspace.restoring);
    let expected = path.to_string_lossy().into_owned();
    let pdf_tab = stored
        .workspace
        .tabs
        .iter()
        .find(|tab| tab.source_ref.as_deref() == Some(expected.as_str()))
        .expect("checkpoint lists the open clean PDF");
    assert_eq!(pdf_tab.current_page, Some(3));
    assert_eq!(pdf_tab.zoom_mode.as_deref(), Some("custom"));
    assert_eq!(pdf_tab.zoom, Some(1.5));

    // Normal W12 session restore claims the same tab at the same page and zoom.
    let claimed = claim(&checkpoints).unwrap();
    assert_eq!(claimed.claim.windows.len(), 1);
    let restored = claimed.claim.windows[0]
        .workspace
        .tabs
        .iter()
        .find(|tab| tab.source_ref.as_deref() == Some(expected.as_str()))
        .expect("W12 claim keeps the clean PDF tab");
    assert_eq!(restored.current_page, Some(3));
    assert_eq!(restored.zoom, Some(1.5));
    std::fs::remove_dir_all(root).unwrap();
}

/// Electron keeps `wasEncrypted` in the tab: the recovered copy still asks before a Save removes the
/// protection, and the checkpoint written here says so again.
#[gpui::test]
fn a_recovered_copy_electron_decrypted_stays_protected(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let _options = test_session(cx);
        let decode = |tab: serde_json::Value| -> Stored {
            Stored {
                partial: false,
                directories: [("tab".to_owned(), "book".to_owned())].into(),
                workspace: checkpoint::Workspace {
                    native_placement: None,
                    version: 1,
                    captured_at: 0,
                    active_pane_id: None,
                    active_tab_id: None,
                    layout: None,
                    panes: vec![],
                    tabs: vec![serde_json::from_value(tab).unwrap()],
                    not_reopened: None,
                    restoring: false,
                },
            }
        };
        let tab = json!({"tabId": "tab", "paneId": null, "fileName": "book.pdf",
            "sourceRef": "/book.pdf", "workingCopyRef": null, "isDjvu": false,
            "currentPage": null, "zoom": null, "zoomMode": null});
        for was in [None, Some(false), Some(true)] {
            let mut tab = tab.clone();
            if let Some(was) = was {
                tab["wasEncrypted"] = json!(was);
            }
            let stored = decode(tab);
            assert_eq!(
                serde_json::to_value(&stored.workspace.tabs[0])
                    .unwrap()
                    .get("wasEncrypted"),
                was.map(|was| json!(was)).as_ref()
            );
            let document =
                cx.new(|cx| SharedDocument::new("/book.pdf".into(), String::new(), None, cx));
            let shared = BTreeMap::from([("book".to_owned(), document.clone())]);
            restore_protection(&[stored], &shared, cx);
            assert_eq!(document.read(cx).protected, was == Some(true));
        }
    });
}

#[gpui::test]
fn constrained_restore_defers_hidden_clean_tab_until_selected(cx: &mut gpui::TestAppContext) {
    deferred_restore(false, cx);
}

#[gpui::test]
fn viewed_picture_restores_only_on_activation_even_with_plenty_of_memory(
    cx: &mut gpui::TestAppContext,
) {
    // The picture was replaced by a PDF while the viewer was closed.
    deferred_restore(true, cx);
}

fn deferred_restore(picture: bool, cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hidden.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let grant = crate::application::grant::Grant::acquire(path.clone()).unwrap();
    let _reader = cx.update(|cx| {
        let mut options = test_session(cx);
        if !picture {
            options.memory = Some(1 << 30);
        }
        let stored = Stored {
            partial: false,
            directories: BTreeMap::new(),
            workspace: checkpoint::Workspace {
                native_placement: None,
                version: 1,
                captured_at: 0,
                active_pane_id: Some("pane".into()),
                active_tab_id: Some("blank".into()),
                layout: None,
                panes: vec![checkpoint::PaneState {
                    pane_id: "pane".into(),
                    tab_ids: vec!["blank".into(), "hidden".into()],
                    active_tab_id: Some("blank".into()),
                }],
                tabs: vec![
                    checkpoint::TabState::blank("blank".into(), Some("pane".into())),
                    checkpoint::TabState {
                        picture,
                        tab_id: "hidden".into(),
                        pane_id: Some("pane".into()),
                        source_ref: Some(path.to_string_lossy().into_owned()),
                        current_page: Some(3),
                        zoom: Some(1.25),
                        zoom_mode: Some("custom".into()),
                        continuous_scroll: Some(false),
                        ..Default::default()
                    },
                ],
                not_reopened: None,
                restoring: false,
            },
        };
        let page = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        let reader = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path, vec![page; 4]);
        let seeds = window::seeds(
            &stored,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Path::new(""),
            cx,
        );
        let _mapped = window::open_restored(options, "window".into(), stored, seeds, cx);
        reader
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let hidden = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().1[1].3.clone());
    cx.read(|cx| {
        let viewer = hidden.read(cx);
        assert!(viewer.is_cold() && viewer.owner().is_none());
        assert!(!viewer.vacant() && !viewer.can_reuse_for_open());
        assert!(viewer.shows(&grant, cx));
    });

    handle
        .update(cx, |workspace, window, cx| {
            assert!(workspace.activate_tab("hidden", window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let viewer = hidden.read(cx);
        assert!(viewer.opened_ok());
        let state = viewer.checkpoint_tab("hidden", "pane", cx);
        assert_eq!((state.current_page, state.zoom), (Some(3), Some(1.25)));
    });
}

/// W45: a dirty tab whose drafts cannot be written goes through the existing close-prompt
/// flow (`prepare_close`) for Cancel, Don't Save and Save instead of silently discarding edits.
#[gpui::test]
fn w45_dirty_tab_prompts_on_update_restart(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("w45-dirty-restart");
    let store = Store::open(&root).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("dirty.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![page; 3]);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        let mut draft =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        draft.text = "Unsaved edit".into();
        edits.accept_sticky(draft).unwrap();
        assert!(edits.dirty());
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
        register(&shared, cx);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        seed.tab.view = Some(crate::viewport::ViewState::from_checkpoint(
            &checkpoint::TabState {
                current_page: Some(2),
                zoom: Some(1.25),
                zoom_mode: Some("custom".into()),
                ..Default::default()
            },
        ));
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = handle
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    crate::store::drill::testing::on("commit", || Err(std::io::ErrorKind::StorageFull.into()));
    let settle = |cx: &mut gpui::TestAppContext| {
        for _ in 0..10 {
            cx.run_until_parked();
            write_queued(&writes, &checkpoints);
        }
    };

    // 1. Update restart prompts with ConfirmClose; Cancel keeps the edits and aborts restart.
    let ready = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let ready = ready.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    settle(cx);
    assert_eq!(ready.get(), None, "dirty tab must wait on ConfirmClose");
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(handle.window(), "escape");
    cx.run_until_parked();
    assert_eq!(ready.get(), None, "Cancel must not proceed with restart");
    assert!(
        cx.read(|cx| cx.global::<Session>().restarting.is_none()),
        "Cancel clears restart state"
    );
    assert!(
        cx.read(|cx| shared.read(cx).dirty()),
        "Cancel must keep unsaved edits intact"
    );

    // 2. Don't Save proceeds, and finish_update_restart retires the discarded dirty working copy
    //    while keeping the disk-backed tab clean at page 2 / zoom 1.25.
    cx.update(|cx| {
        let ready = ready.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    settle(cx);
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(handle.window(), "down down enter");
    settle(cx);
    assert_eq!(ready.get(), Some(true), "Don't Save completes preservation");
    // Before Event::Exit, edits are still untouched in case recheck fails.
    assert!(cx.read(|cx| shared.read(cx).dirty()));

    cx.update(finish_update_restart);
    settle(cx);
    assert!(
        !cx.read(|cx| shared.read(cx).dirty()),
        "finish_update_restart retires confirmed Don't Save edits"
    );
    let claimed = claim(&checkpoints).unwrap();
    assert!(
        claimed.recovered.is_empty(),
        "discarded edits must not be recovered after update restart"
    );
    let expected = path.to_string_lossy().into_owned();
    let restored = claimed.claim.windows[0]
        .workspace
        .tabs
        .iter()
        .find(|tab| tab.source_ref.as_deref() == Some(expected.as_str()))
        .expect("disk-backed tab still reopens clean");
    assert_eq!(restored.current_page, Some(2));
    assert_eq!(restored.zoom, Some(1.25));

    crate::store::drill::testing::clear();
    // 3. Save on a newly generated (requires_save_as) dirty tab opens the Save As picker;
    //    cancelling the picker cancels the update restart without discarding the document.
    //    Without a store nothing is on disk, so it asks.
    cx.update(|cx| cx.global_mut::<Session>().writer = None);
    let gen_source = root.join("generated-src.pdf");
    std::fs::write(&gen_source, b"%PDF-1.4\n").unwrap();
    let generated = cx.update(|cx| {
        let name = root.join("Combined.pdf");
        let edits = PilotEdit::generated_in(&store, name.clone(), &gen_source).unwrap();
        let doc = document::recovered(name, edits, Default::default(), cx);
        let working = doc.read(cx).view_path();
        let opened = cx.global::<Session>().readers.inert_pdf(working, page);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(doc.clone());
        let options = cx.global::<Session>().options.clone();
        window::open(options, vec![seed], None, cx);
        doc
    });
    cx.run_until_parked();
    let gen_handle = cx.read(|cx| workspaces(cx)[1]);
    let save_ready = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let save_ready = save_ready.clone();
        begin_update_restart(move |written, _| save_ready.set(Some(written.is_ok())), cx);
    });
    settle(cx);
    let gen_viewer = gen_handle
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    assert_eq!(
        cx.read(|cx| gen_viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(gen_handle.window(), "down enter");
    assert!(
        cx.did_prompt_for_new_path(),
        "Save on requires_save_as tab opens Save As picker"
    );
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert_eq!(
        save_ready.get(),
        None,
        "cancelled Save As must cancel restart"
    );
    assert!(cx.read(|cx| generated.read(cx).dirty()));

    std::fs::remove_dir_all(root).unwrap();
}

/// W45: busy states that cannot be checkpointed (composing text, open dialog,
/// editor busy, running export, running OCR) are refused without prompting.
#[gpui::test]
fn w45_busy_tab_refuses_update_restart(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("w45-busy-restart");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("busy.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let mut draft =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        draft.text = "Dirty edit".into();
        edits.accept_sticky(draft).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
        register(&shared, cx);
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

    let assert_refused = |label: &str, cx: &mut gpui::TestAppContext| {
        assert!(!cx.read(can_restart), "{label}: can_restart must be false");
        let ready = std::rc::Rc::new(std::cell::Cell::new(None));
        cx.update(|cx| {
            let ready = ready.clone();
            begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
        });
        cx.run_until_parked();
        assert_eq!(ready.get(), Some(false), "{label}: restart must be refused");
        assert_ne!(
            cx.read(|cx| viewer.read(cx).dialog_kind()),
            Some("confirm-close"),
            "{label}: busy tab must refuse without prompting ConfirmClose"
        );
    };

    // 1. Running OCR refuses even on a dirty tab without showing ConfirmClose.
    cx.update(|cx| {
        shared.update(cx, |doc, _| {
            doc.ocr.status =
                crate::ocr::session::Status::Running(crate::ocr::run::Phase::Preparing);
        });
    });
    assert_refused("running OCR", cx);
    assert!(cx.read(unsaved));
    assert_eq!(cx.read(restart_hold_key), "updates.restartHeldDescription");
    cx.update(|cx| {
        shared.update(cx, |doc, _| {
            doc.ocr.status = crate::ocr::session::Status::Idle;
        });
    });
    assert!(cx.read(can_restart));

    // 2. Running export refuses.
    cx.update(|cx| viewer.update(cx, |v, _| v.set_exporting_for_test(true)));
    assert_refused("running export", cx);
    cx.update(|cx| viewer.update(cx, |v, _| v.set_exporting_for_test(false)));
    assert!(cx.read(can_restart));

    // 3. Editor busy refuses.
    cx.update(|cx| viewer.update(cx, |v, _| v.set_editor_busy_for_test(true)));
    assert_refused("editor busy", cx);
    cx.update(|cx| viewer.update(cx, |v, _| v.set_editor_busy_for_test(false)));
    assert!(cx.read(can_restart));

    // 4. Open non-Updates modal dialog (Print) refuses.
    let print = if cfg!(target_os = "macos") {
        "cmd-p"
    } else {
        "ctrl-p"
    };
    cx.simulate_keystrokes(handle.window(), print);
    cx.run_until_parked();
    assert_refused("open dialog", cx);
    cx.simulate_keystrokes(handle.window(), "escape");
    cx.run_until_parked();
    assert!(cx.read(can_restart));

    // 5. Composing text (open sticky note draft) refuses.
    let note_root = root.join("composing.pdf");
    std::fs::write(&note_root, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf(note_root.clone(), page);
        let mut note =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        note.text = "Composing".into();
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.notes.push(note);
        let options = cx.global::<Session>().options.clone();
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    assert_refused("composing text", cx);

    std::fs::remove_dir_all(root).unwrap();
}

fn click_split(view: &mut gpui::VisualTestContext) {
    view.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    let button = view.debug_bounds("split-view").unwrap();
    view.simulate_click(button.center(), gpui::Modifiers::none());
    view.run_until_parked();
}

/// Design 5: the shared-toolbar split-view menu uses plain words, flips split
/// orientation in place, opens/moves tabs on the other side, and closes only
/// the active side while keeping unique tabs open.
#[gpui::test]
fn c2_title_row_split_menu_splits_moves_and_joins_panes(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("c2-split-menu");
    let (handle, tabs) = three_tabs(&root, cx);
    let (alpha, _beta, gamma) = (&tabs[0], &tabs[1], &tabs[2]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();

    view.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    click_split(&mut view);
    assert!(
        handle
            .update(&mut view, |w, _, cx| w.split_menu_open(cx))
            .unwrap(),
        "split-view menu must open"
    );
    let unsplit_labels = handle
        .update(&mut view, |w, _, cx| w.split_menu_labels_for_test(cx))
        .unwrap();
    assert_eq!(unsplit_labels[0], "Side by side");
    assert_eq!(unsplit_labels[1], "One above the other");
    assert!(unsplit_labels.iter().any(|l| l == "Open File..."));
    assert!(unsplit_labels.iter().any(|l| l == "New Whiteboard"));
    assert!(!unsplit_labels.iter().any(|l| l == "Close this side"));
    assert!(!unsplit_labels.iter().any(|l| l == "Join all panes"));

    // Keyboard Down + Enter activates "Side by side": splits into 2 horizontal panes.
    view.simulate_keystrokes("down enter");
    view.run_until_parked();
    let after_link = panes(handle, &mut view);
    assert_eq!(after_link.len(), 2, "Side by side must split into 2 panes");
    assert!(
        !handle
            .update(&mut view, |w, _, cx| w.split_menu_open(cx))
            .unwrap()
    );
    assert_eq!(after_link[0].len(), 3);
    assert_eq!(after_link[1].len(), 1);

    // Reopen while split: first option switches orientation in place, bottom closes this side.
    handle
        .update(&mut view, |w, window, cx| w.activate_tab(gamma, window, cx))
        .unwrap();
    click_split(&mut view);
    let split_labels = handle
        .update(&mut view, |w, _, cx| w.split_menu_labels_for_test(cx))
        .unwrap();
    assert_eq!(split_labels[0], "Switch to one above the other");
    assert_eq!(
        split_labels
            .iter()
            .rev()
            .take(2)
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["Join all panes", "Close this side"]
    );

    // Switching orientation flips horizontal -> vertical without adding panes.
    view.simulate_keystrokes("down enter");
    view.run_until_parked();
    click_split(&mut view);
    assert_eq!(panes(handle, &mut view).len(), 2);
    let flipped_labels = handle
        .update(&mut view, |w, _, cx| w.split_menu_labels_for_test(cx))
        .unwrap();
    assert_eq!(flipped_labels[0], "Switch to side by side");

    // Moving inactive tab `alpha` while already split puts it on the existing other side.
    view.simulate_keystrokes("down down down down enter");
    view.run_until_parked();
    let after_move = panes(handle, &mut view);
    assert_eq!(
        after_move.len(),
        2,
        "Open on the other side reuses the existing other pane when already split"
    );
    assert!(after_move[1].contains(alpha));

    // Create a 3rd pane and verify "Close this side" closes only the active side
    // while keeping its unique tabs open in a surviving side.
    view.update(|window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::SplitRight), cx)
    });
    view.run_until_parked();
    assert_eq!(panes(handle, &mut view).len(), 3);
    click_split(&mut view);
    view.simulate_keystrokes("up up enter");
    view.run_until_parked();
    assert_eq!(panes(handle, &mut view).len(), 2);
    handle
        .update(&mut view, |w, window, cx| w.activate_tab(alpha, window, cx))
        .unwrap();
    click_split(&mut view);
    view.simulate_keystrokes("up up enter");
    view.run_until_parked();
    let joined = panes(handle, &mut view);
    assert_eq!(
        joined.len(),
        1,
        "Closing the remaining split side collapses to 1 pane"
    );
    assert_eq!(
        joined[0].len(),
        3,
        "Close this side keeps all 3 distinct tabs open and drops redundant linked views"
    );
    assert!(joined[0].contains(gamma));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn join_all_panes_collapses_three_panes_keeping_active_pane_and_unique_tabs(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("join-all-panes-three");
    let (handle, tabs) = three_tabs(&root, cx);
    let (alpha, beta, gamma) = (&tabs[0], &tabs[1], &tabs[2]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    view.run_until_parked();

    // Split into 3 panes, with `alpha` moved into pane 2 and a linked split creating pane 3.
    click_split(&mut view);
    view.simulate_keystrokes("down enter");
    view.run_until_parked();
    handle
        .update(&mut view, |w, window, cx| w.activate_tab(gamma, window, cx))
        .unwrap();
    click_split(&mut view);
    view.simulate_keystrokes("down down down down enter");
    view.run_until_parked();
    view.update(|window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::SplitDown), cx)
    });
    view.run_until_parked();
    assert_eq!(panes(handle, &mut view).len(), 3);

    // Activate `beta` in pane 1 and pick "Join all panes" (bottom item of the Split menu).
    handle
        .update(&mut view, |w, window, cx| w.activate_tab(beta, window, cx))
        .unwrap();
    click_split(&mut view);
    let labels = handle
        .update(&mut view, |w, _, cx| w.split_menu_labels_for_test(cx))
        .unwrap();
    assert_eq!(labels.last().map(String::as_str), Some("Join all panes"));
    view.simulate_keystrokes("up enter");
    view.run_until_parked();

    let joined = panes(handle, &mut view);
    assert_eq!(joined.len(), 1, "Join all panes collapses all 3 panes to 1");
    assert_eq!(
        joined[0].len(),
        3,
        "Join all panes keeps all 3 distinct tabs and closes redundant linked views"
    );
    assert!(joined[0].contains(alpha));
    assert!(joined[0].contains(beta));
    assert!(joined[0].contains(gamma));
    assert_eq!(
        handle
            .update(&mut view, |w, _, _| w.agent_tabs().0.cloned())
            .unwrap()
            .as_deref(),
        Some(beta.as_str()),
        "Join all panes keeps the active pane's shown tab in front"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn double_clicking_split_divider_resets_only_that_split_to_equal_halves(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("split-divider-dblclick");
    let (handle, _tabs) = three_tabs(&root, cx);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();

    let first_pane = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[0].1.clone())
        .unwrap();
    // Create a horizontal split, then a nested split so we can prove double-clicking
    // one divider resets only that split to 0.5 without touching its sibling.
    handle
        .update(&mut view, |w, window, cx| {
            w.open_split_menu(&first_pane, window, cx);
            w.choose_split_for_test(super::super::layout::Direction::Right, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    handle
        .update(&mut view, |w, window, cx| {
            w.open_split_menu(&first_pane, window, cx);
            w.choose_split_for_test(super::super::layout::Direction::Down, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    let _ = view.update(|window, cx| {
        window.refresh();
        window.draw(cx)
    });
    view.run_until_parked();

    let split_ids = handle
        .update(&mut view, |w, _, _| w.split_ids_for_test())
        .unwrap();
    assert_eq!(split_ids.len(), 2, "expected 2 splits, got {split_ids:?}");
    let outer = split_ids[0].clone();
    let inner = split_ids[1].clone();

    handle
        .update(&mut view, |w, _, cx| {
            w.set_split_ratio_for_test(&outer, 0.35);
            w.set_split_ratio_for_test(&inner, 0.68);
            cx.notify();
        })
        .unwrap();
    view.run_until_parked();
    let _ = view.update(|window, cx| {
        window.refresh();
        window.draw(cx)
    });
    view.run_until_parked();

    handle
        .update(&mut view, |_, window, _| {
            for length in [640., 700.] {
                let (_, first, second) = super::super::window::split_lengths(
                    0.5,
                    gpui::px(length),
                    [gpui::px(0.); 2],
                    window,
                );
                assert_eq!(first, second);
            }
        })
        .unwrap();

    let outer_center = handle
        .update(&mut view, |w, window, _| {
            w.split_divider_center_for_test(&outer, window)
        })
        .unwrap()
        .expect("outer divider bounds");

    // First single click starts a drag and releases without resetting the ratio.
    view.simulate_mouse_down(
        outer_center,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    assert!(
        handle
            .update(&mut view, |w, _, cx| w.is_split_dragging_for_test(cx))
            .unwrap(),
        "single click on divider should arm drag"
    );
    // A motion report can repeat the press position anywhere on the sash.
    view.simulate_mouse_move(
        outer_center,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    assert!(
        (handle
            .update(&mut view, |w, _, _| w.split_ratio_for_test(&outer))
            .unwrap()
            .unwrap()
            - 0.35)
            .abs()
            < 1e-6
    );
    view.simulate_mouse_up(
        outer_center,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    assert!(
        (handle
            .update(&mut view, |w, _, _| w.split_ratio_for_test(&outer))
            .unwrap()
            .unwrap()
            - 0.35)
            .abs()
            < 1e-6,
        "single click must preserve existing ratio"
    );

    // Second click in the double-click sequence resets ONLY `outer` to 0.5 and does not drag.
    view.simulate_event(gpui::MouseDownEvent {
        button: gpui::MouseButton::Left,
        position: outer_center,
        modifiers: gpui::Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    assert!(
        !handle
            .update(&mut view, |w, _, cx| w.is_split_dragging_for_test(cx))
            .unwrap(),
        "double-click reset must not leave drag active"
    );
    view.simulate_event(gpui::MouseUpEvent {
        button: gpui::MouseButton::Left,
        position: outer_center,
        modifiers: gpui::Modifiers::default(),
        click_count: 2,
    });
    view.run_until_parked();

    let outer_after = handle
        .update(&mut view, |w, _, _| w.split_ratio_for_test(&outer))
        .unwrap()
        .unwrap();
    let inner_after = handle
        .update(&mut view, |w, _, _| w.split_ratio_for_test(&inner))
        .unwrap()
        .unwrap();
    assert!(
        (outer_after - 0.5).abs() < 1e-6,
        "double-clicking outer divider should reset ratio to 0.5, got {outer_after}"
    );
    assert!(
        (inner_after - 0.68).abs() < 1e-6,
        "double-clicking outer divider must leave inner split untouched, got {inner_after}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn join_panes_prompts_instead_of_dropping_redundant_views_unfinished_note(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("join-panes-unfinished-note");
    let pdf = root.join("book.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        let opened_a = cx.global::<Session>().readers.inert_pdf(pdf.clone(), page);
        let opened_b = cx.global::<Session>().readers.inert_pdf(pdf.clone(), page);
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let mut edits = PilotEdit::new(pdf.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(pdf.clone(), revision, Some(edits), cx));
        let mut seed_a = Seed::opened(Ok(opened_a));
        seed_a.tab.shared = Some(shared.clone());
        let mut note =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        note.text = "a first line".into();
        let mut seed_b = Seed::opened(Ok(opened_b));
        seed_b.tab.shared = Some(shared);
        seed_b.tab.notes.push(note);
        window::open(options, vec![seed_a, seed_b], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();

    let (first_pane, tab_a, tab_b, viewer_b) = handle
        .update(&mut view, |w, _, _| {
            let tabs = w.agent_tabs().1;
            (
                tabs[0].1.clone(),
                tabs[0].0.clone(),
                tabs[1].0.clone(),
                tabs[1].3.clone(),
            )
        })
        .unwrap();
    // Move B (holding the unfinished note) into a second pane, then focus A in pane 1.
    handle
        .update(&mut view, |w, window, cx| {
            assert!(w.activate_tab(&tab_a, window, cx));
            // A clean duplicate precedes the draft. Cancelling must preserve both.
            w.open_split_menu(&first_pane, window, cx);
            w.choose_split_for_test(super::super::layout::Direction::Right, window, cx);
            w.activate_tab(&tab_a, window, cx);
            w.open_split_menu(&first_pane, window, cx);
            w.choose_split_move_tab_for_test(&tab_b, window, cx);
            assert!(w.activate_tab(&tab_a, window, cx));
        })
        .unwrap();
    view.run_until_parked();
    // A separate document on the side must survive both decisions.
    let unique = handle
        .update(&mut view, |w, window, cx| {
            let pane = w.agent_tabs().1[1].1.clone();
            let path = root.join("other.pdf");
            std::fs::write(&path, b"%PDF-1.4").unwrap();
            let other = cx.global::<Session>().readers.inert_pdf(path, page);
            w.open_document(other, false, true, Some(&pane), window, cx);
            let unique = w.agent_tabs().0.unwrap().clone();
            w.activate_tab(&tab_b, window, cx);
            unique
        })
        .unwrap();
    view.run_until_parked();
    // Leaving B shared its text with the document. A note can still be unfinished there: the
    // engine may refuse it.
    view.update(|_, cx| {
        viewer_b.update(cx, |viewer, cx| {
            assert!(!viewer.has_unsaved_note(cx), "leaving B shared its note");
            let mut note = viewer.note_draft(cx).unwrap();
            note.text = "keep this uncommitted line".into();
            viewer.restore_note_for_test(note, cx);
        });
    });
    assert_eq!(panes(handle, &mut view).len(), 2);
    assert_eq!(
        view.read(|cx| viewer_b.read(cx).note_draft(cx).map(|d| d.text)),
        Some("keep this uncommitted line".to_owned())
    );

    let before = panes(handle, &mut view);
    click_split(&mut view);
    view.simulate_keystrokes("up up enter");
    view.run_until_parked();
    let remaining_tabs: usize = panes(handle, &mut view).iter().map(Vec::len).sum();
    assert_eq!(
        remaining_tabs, 4,
        "Join Panes must not drop a redundant view with an unfinished note without confirmation"
    );
    assert_eq!(
        view.read(|cx| viewer_b.read(cx).dialog_kind()),
        Some("confirm-close"),
        "Join Panes must show the normal close question on the view with the unfinished note"
    );
    assert_eq!(
        view.read(|cx| viewer_b.read(cx).note_draft(cx).map(|d| d.text)),
        Some("keep this uncommitted line".to_owned()),
        "unfinished note text must stay intact while awaiting confirmation"
    );
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert_eq!(panes(handle, &mut view), before);
    assert_eq!(
        view.read(|cx| viewer_b.read(cx).note_draft(cx).unwrap().text),
        "keep this uncommitted line"
    );
    click_split(&mut view);
    view.simulate_keystrokes("up up enter");
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let discard = view.debug_bounds("dialog-button-2").unwrap();
    view.simulate_click(discard.center(), gpui::Modifiers::none());
    view.run_until_parked();
    assert_eq!(panes(handle, &mut view), vec![vec![tab_a, unique]]);
    std::fs::remove_dir_all(root).unwrap();
}

/// A maximized lower pane takes the title row's edges, and fullscreen shows the
/// page alone until Escape or the menu command leaves it.
#[gpui::test]
fn shown_panes_own_the_title_row_and_fullscreen_hides_the_chrome(cx: &mut gpui::TestAppContext) {
    use gpui::px;
    let root = crate::store::testing::scratch("window-chrome");
    let (handle, tabs) = three_tabs(&root, cx);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();
    let bounds = |view: &mut gpui::VisualTestContext, selector: String| {
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.debug_bounds(Box::leak(selector.into_boxed_str()))
    };
    let act = |view: &mut gpui::VisualTestContext, action: Box<dyn gpui::Action>| {
        view.update(|window, cx| window.dispatch_action(action, cx));
        view.run_until_parked();
    };
    let shown_tab = shown(handle, &mut view).0.unwrap();
    let tab = format!("tab-{shown_tab}");

    act(&mut view, Box::new(crate::shell::commands::SplitDown));
    let lower = shown(handle, &mut view).0.unwrap();
    let lower = format!("tab-{lower}");
    let before = bounds(&mut view, lower.clone()).unwrap();
    act(&mut view, Box::new(crate::shell::commands::MaximizePane));
    let maximized = bounds(&mut view, lower.clone()).unwrap();
    assert!(maximized.origin.y < before.origin.y);
    if cfg!(target_os = "macos") {
        assert!(
            maximized.origin.x >= px(80.),
            "{maximized:?} is under the window buttons"
        );
    }
    act(&mut view, Box::new(crate::shell::commands::MaximizePane));
    assert_eq!(bounds(&mut view, lower.clone()), Some(before));

    assert!(tabs.contains(&shown_tab));
    // Escape belongs to the window in front.
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    for leave_by_escape in [true, false] {
        assert!(bounds(&mut view, "reader-toolbar".into()).is_some());
        // As the system's own control enters it.
        view.update(|window, _| window.toggle_fullscreen());
        view.run_until_parked();
        for gone in ["reader-toolbar", "document-status", &tab, &lower] {
            assert!(bounds(&mut view, gone.into()).is_none(), "{gone} is shown");
        }
        if leave_by_escape {
            // The first Escape drops a page number being typed.
            view.simulate_keystrokes("1");
            view.run_until_parked();
            assert!(bounds(&mut view, "page-entry".into()).is_some());
            view.simulate_keystrokes("escape");
            view.run_until_parked();
            assert!(bounds(&mut view, "page-entry".into()).is_none());
            assert!(view.update(|window, _| window.is_fullscreen()));
            view.simulate_keystrokes("escape");
        } else {
            act(&mut view, Box::new(crate::shell::commands::Fullscreen));
        }
        view.run_until_parked();
        assert!(
            !view.update(|window, _| window.is_fullscreen()),
            "still fullscreen, escape: {leave_by_escape}"
        );
        assert!(bounds(&mut view, lower.clone()).is_some());
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// On Windows and Linux drawn title rows, Next follows Stable: only the `≡`
/// menu button sits at the start (no inline `File Edit ...` menu bar words),
/// and split pane controls stop cleanly before the caption buttons.
#[cfg(not(target_os = "macos"))]
#[gpui::test]
fn the_drawn_title_row_keeps_window_menu_and_captions_clear_of_split_panes(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::px;
    let root = crate::store::testing::scratch("menu-room");
    let (handle, _) = three_tabs(&root, cx);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_window_decorations_change(
        handle.window(),
        gpui::Decorations::Client {
            tiling: gpui::Tiling::default(),
        },
    );
    view.update(|window, cx| {
        cx.global_mut::<Settings>().active.strings =
            crate::shell::catalog::Strings::new(crate::shell::catalog::language("de"));
        crate::shell::menus(cx);
        window.dispatch_action(Box::new(crate::shell::commands::SplitRight), cx);
    });
    view.run_until_parked();
    let pane = handle
        .update(&mut view, |w, _, _| {
            w.agent_tabs().1.last().unwrap().1.clone()
        })
        .unwrap();
    let tab = shown(handle, &mut view).0.unwrap();
    for width in [960., 1100., 1440.] {
        view.simulate_resize(gpui::size(px(width), px(720.)));
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            view.debug_bounds("window-menu-bar-slot").is_none(),
            "drawn title row must not show an inline menu bar at {width}"
        );
        assert!(
            view.debug_bounds(Box::leak(format!("pane-split-{pane}").into_boxed_str()))
                .is_none(),
            "split button must live in the shared toolbar, not the pane tab strip"
        );
        let mut bounds = |selector: String| {
            view.debug_bounds(Box::leak(selector.into_boxed_str()))
                .expect("drawn")
        };
        let window_menu = bounds("window-menu".into());
        assert!(window_menu.size.width > px(0.));
        let captions = bounds("caption-controls".into());
        for control in [
            bounds(format!("tab-{tab}")),
            bounds(format!("new-tab-{pane}")),
        ] {
            assert!(
                control.right() <= captions.left(),
                "{control:?} under caption buttons {captions:?} at {width}"
            );
        }
        // The shared-toolbar split button gets its own click.
        let split = bounds("split-view".into());
        view.simulate_click(split.center(), gpui::Modifiers::default());
        view.run_until_parked();
        assert!(
            handle
                .update(&mut view, |w, _, cx| w.split_menu_open(cx))
                .unwrap(),
            "at {width}"
        );
        view.simulate_keystrokes("escape");
        view.run_until_parked();
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// F10, bare Alt, and Alt+<letter> open the `≡` application menu (or matching
/// top-level section) on Windows/Linux, arrows work, and Escape closes the
/// menu and returns focus — across both drawn and system title bars.
#[gpui::test]
fn f10_bare_alt_and_alt_letter_open_application_menu_and_restore_focus(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("app-menu-keys");
    let (handle, _) = three_tabs(&root, cx);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, cx| {
        window.activate_window();
        window.draw(cx).clear(cx);
    });
    view.run_until_parked();

    let before_focus = view.update(|window, cx| window.focused(cx));
    assert!(before_focus.is_some(), "workspace must have initial focus");

    view.simulate_accessibility_activation();
    // 1. Plain F10 opens the application menu; arrows navigate; Escape closes and returns focus.
    let f10 = gpui::Keystroke::parse("f10").unwrap();
    let handled = handle
        .update(&mut view, |w, window, cx| {
            w.handle_menu_key(&f10, window, cx)
        })
        .unwrap();
    assert!(handled, "F10 must open the application menu");
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let is_open = handle
        .update(&mut view, |w, _, cx| {
            w.active_viewer().is_some_and(|v| v.read(cx).menu_open(cx))
        })
        .unwrap();
    assert!(is_open, "application menu must be open after F10");

    // F10 marks the first row ("File"), so Right opens its submenu without pressing Down first.
    view.simulate_keystrokes("right");
    view.run_until_parked();
    view.update(|window, cx| {
        window.draw(cx).clear(cx);
        let tree = window.debug_a11y_tree_json().unwrap();
        // macOS puts the application's own menu before File.
        let first = if cfg!(target_os = "macos") {
            "Quit"
        } else {
            "Open File"
        };
        assert!(
            tree.contains(first),
            "Right right after F10 must open the first submenu: {tree}"
        );
    });
    view.simulate_keystrokes("left");
    view.run_until_parked();
    view.simulate_keystrokes("down");
    view.run_until_parked();
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    let is_open_after_esc = handle
        .update(&mut view, |w, _, cx| {
            w.active_viewer().is_some_and(|v| v.read(cx).menu_open(cx))
        })
        .unwrap();
    assert!(!is_open_after_esc, "Escape must close the application menu");
    assert_eq!(
        view.update(|window, cx| window.focused(cx)),
        before_focus,
        "Escape must return focus to the previously focused control"
    );

    // 2. Bare Alt toggles the application menu open and closed.
    let alt = gpui::Keystroke::parse("alt").unwrap();
    let handled = handle
        .update(&mut view, |w, window, cx| {
            w.handle_menu_key(&alt, window, cx)
        })
        .unwrap();
    assert!(handled, "bare Alt must open the application menu");
    view.run_until_parked();
    assert!(
        handle
            .update(&mut view, |w, _, cx| {
                w.active_viewer().is_some_and(|v| v.read(cx).menu_open(cx))
            })
            .unwrap()
    );
    let handled = handle
        .update(&mut view, |w, window, cx| {
            w.handle_menu_key(&alt, window, cx)
        })
        .unwrap();
    assert!(handled, "second bare Alt must close the application menu");
    view.run_until_parked();
    assert!(
        !handle
            .update(&mut view, |w, _, cx| {
                w.active_viewer().is_some_and(|v| v.read(cx).menu_open(cx))
            })
            .unwrap()
    );

    // 3. Alt+F opens the File section directly; Escape closes and returns focus;
    //    Alt+Left (navigation) is NOT intercepted.
    let alt_left = gpui::Keystroke::parse("alt-left").unwrap();
    assert!(
        !handle
            .update(&mut view, |w, window, cx| {
                w.handle_menu_key(&alt_left, window, cx)
            })
            .unwrap(),
        "Alt+Left must stay free for navigation history"
    );
    let alt_f = gpui::Keystroke::parse("alt-f").unwrap();
    assert!(
        handle
            .update(&mut view, |w, window, cx| {
                w.handle_menu_key(&alt_f, window, cx)
            })
            .unwrap(),
        "Alt+F must open the File menu section"
    );
    view.run_until_parked();
    assert!(
        handle
            .update(&mut view, |w, _, cx| {
                w.active_viewer().is_some_and(|v| v.read(cx).menu_open(cx))
            })
            .unwrap()
    );
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(
        !handle
            .update(&mut view, |w, _, cx| {
                w.active_viewer().is_some_and(|v| v.read(cx).menu_open(cx))
            })
            .unwrap()
    );
    assert_eq!(
        view.update(|window, cx| window.focused(cx)),
        before_focus,
        "Escape from Alt+F menu must return focus"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// W15 + ED-24: dismissing all toasts through the window's toast host forgets
/// persisted kept-original notices and clears viewer error notices.
#[gpui::test]
fn toast_dismiss_all_forgets_kept_original_notice_and_clears_errors(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("toast-dismiss-all-ed24");
    let pdf = root.join("sample.pdf");
    let kept = root.join("sample (original).pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    std::fs::write(&kept, b"%PDF-1.4\n").unwrap();
    let kept = KeptOriginal::new(&pdf, kept, KeptCause::OtherProgram);
    crate::store::kept_notices::remember(&root, &kept).unwrap();

    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(&root)));
        crate::ui::install(cx);
        crate::application::install_test_workspace(cx);
        crate::assistant::runtime::install_with(None, true, vec![], cx);
        let options = Options {
            pilot: false,
            file: None,
            tile: 512,
            log: None,
            cycles: None,
            script: Vec::new(),
            pause: std::time::Duration::ZERO,
            edits: None,
            memory: None,
        };
        install(
            Some(root.clone()),
            None,
            Recent::load(Some(&root), false).unwrap(),
            options.clone(),
            (900., 672.),
            cx,
        );
        let opened = cx.global::<Session>().readers.inert_pdf(pdf.clone(), page);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();

    let handle = cx.read(|cx| workspaces(cx)[0]);
    cx.update(|cx| {
        handle
            .update(cx, |workspace, _, cx| {
                workspace.open_error("assistant.copyFailed", None, None, cx);
            })
            .unwrap();
    });
    cx.run_until_parked();

    let toasts = cx.read(|cx| handle.read(cx).unwrap().toasts());
    cx.read(|cx| {
        let host = toasts.read(cx);
        assert!(
            host.dismissible_count() >= 2,
            "expected both kept-original and copy-failed toasts: {:?}",
            host.ids()
        );
    });

    cx.update(|cx| {
        handle
            .window()
            .update(cx, |_, window, cx| {
                toasts.update(cx, |host, cx| host.dismiss_all(window, cx));
            })
            .unwrap();
    });
    cx.run_until_parked();

    assert!(crate::store::kept_notices::find(&root, &pdf).is_empty());
    assert!(cx.read(|cx| handle.read(cx).unwrap().notice_texts().is_empty()));
    assert!(cx.read(|cx| toasts.read(cx).is_empty()));
    std::fs::remove_dir_all(root).unwrap();
}

/// Owner-reported C4 macOS menu bug: opening a PDF into a blank or new tab,
/// finishing load, switching tabs, restoring a session, and activating a
/// window must rebuild the live menu set immediately without requiring a
/// toolbar click or other interaction.
#[gpui::test]
fn live_menu_bar_rebuilds_on_document_open_load_tab_switch_restore_and_activation(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("c4-live-menu-sync");
    let pdf_a = root.join("alpha.pdf");
    let pdf_b = root.join("beta.pdf");
    std::fs::write(&pdf_a, b"%PDF-1.4\n").unwrap();
    std::fs::write(&pdf_b, b"%PDF-1.4\n").unwrap();

    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let options = Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
        memory: None,
    };
    // The menus for PDFs stay in the bar. Text review works on every PDF, so it tells whether the
    // menus are those of one.
    let pdf_menus = |cx: &gpui::App| -> bool {
        let menus = cx.get_menus().unwrap_or_default();
        let items = |name: &str| {
            let menu = menus.iter().find(|menu| menu.name.as_ref() == name);
            &menu.unwrap_or_else(|| panic!("no {name} menu")).items
        };
        assert!(!items("Pages").is_empty() && !items("Annotate").is_empty());
        items("Scan & OCR").iter().any(|item| {
            matches!(
                item,
                gpui::OwnedMenuItem::Action {
                    disabled: false,
                    ..
                }
            )
        })
    };

    // 1. Open a window via async TabSeed { path } (the session-restore & open_prepared path):
    //    Viewer starts as Status::Opening (document: None), renders frame 1 with grey PDF
    //    menus, then finishes loading asynchronously and emits TabEvent::Ready.
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(&root)));
        crate::ui::install(cx);
        crate::application::install_test_workspace(cx);
        crate::assistant::runtime::install_with(None, true, vec![], cx);
        install(
            Some(root.clone()),
            None,
            Recent::load(Some(&root), false).unwrap(),
            options.clone(),
            (900., 672.),
            cx,
        );
        // Register an inert reader so `Opened::open(path)` resolves asynchronously on the
        // background executor just like a real PDF file load.
        let _keep_a = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(pdf_a.clone(), vec![page; 2]);
        std::mem::forget(_keep_a);
        let mut seed = Seed::of(crate::viewport::TabSeed {
            path: Some(pdf_a.clone()),
            ..Default::default()
        });
        seed.tab.tab_id = Some("tab-async".into());
        window::open(options.clone(), vec![seed], None, cx);
    });
    cx.run_until_parked();

    assert!(
        cx.read(pdf_menus),
        "async document load finishing after tab open must immediately make the PDF menus work"
    );

    // 2. Also verify opening a document into a vacant tab, tab switches, and window activation.
    let win_a = cx.read(|cx| workspaces(cx)[0]);
    let pdf_tab = cx.read(|cx| win_a.read(cx).unwrap().agent_tabs().0.unwrap().clone());

    // 3. Switch to a new blank tab -> the PDF menus turn grey; switch back -> they work.
    cx.update(|cx| {
        win_a
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(crate::shell::commands::NewTab), cx);
            })
            .unwrap();
    });
    cx.run_until_parked();
    assert!(
        !cx.read(pdf_menus),
        "switching to a blank tab must grey the PDF menus immediately"
    );

    // Open a PDF into that vacant blank tab via open_prepared (async path) -> they work.
    cx.update(|cx| {
        let _keep_b = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(pdf_b.clone(), vec![page; 2]);
        std::mem::forget(_keep_b);
        win_a
            .update(cx, |workspace, window, cx| {
                workspace.open_prepared(pdf_b.clone(), false, None, window, cx);
            })
            .unwrap();
    });
    cx.run_until_parked();
    // The tab showed Start, so the menus wait for the first page.
    cx.update(|cx| {
        win_a
            .update(cx, |workspace, _, cx| {
                let viewer = workspace.active_viewer().unwrap();
                viewer.update(cx, |viewer, cx| viewer.commit_open_for_test(cx));
            })
            .unwrap();
    });
    cx.run_until_parked();
    assert!(
        cx.read(pdf_menus),
        "opening a PDF into a vacant tab via open_prepared must make the PDF menus work immediately"
    );

    // Switch back to first PDF tab -> the PDF menus still work.
    cx.update(|cx| {
        win_a
            .update(cx, |workspace, window, cx| {
                assert!(workspace.activate_tab(&pdf_tab, window, cx));
            })
            .unwrap();
    });
    cx.run_until_parked();
    assert!(
        cx.read(pdf_menus),
        "switching back to PDF tab must keep the PDF menus working"
    );

    // 4. Open a second blank window (takes front -> they turn grey), then activate win_a
    //    again -> they work immediately.
    cx.update(|cx| {
        window::open(options.clone(), vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    assert!(
        !cx.read(pdf_menus),
        "front blank window must grey the PDF menus"
    );
    cx.update(|cx| {
        win_a
            .window()
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
    });
    cx.run_until_parked();
    assert!(
        cx.read(pdf_menus),
        "activating a PDF window must rebuild menus immediately"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn left_app_menu_edit_paste_undo_redo_targets_focused_field(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("left-menu-edit-field");
    let pdf = root.join("sample.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx.global::<Session>().readers.inert_pdf(pdf.clone(), page);
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let mut edits = PilotEdit::new(pdf.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let mut draft =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        draft.text = "Saved doc note".into();
        edits.accept_sticky(draft).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(pdf.clone(), revision, Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);

    // Open and focus the sidebar Search field, type text, and select all of it.
    let find_key = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    };
    let select_all_key = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    cx.simulate_keystrokes(handle.window(), find_key);
    cx.run_until_parked();
    cx.simulate_keystrokes(handle.window(), "old");
    cx.run_until_parked();
    cx.simulate_keystrokes(handle.window(), select_all_key);
    cx.run_until_parked();
    cx.update(|cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("needle".into()));
    });

    // Open the left application menu (the menu takes the focus) and choose Edit > Paste.
    let paste_shortcut = handle
        .update(cx, |workspace, window, cx| {
            let viewer = workspace.active_viewer().unwrap().clone();
            viewer.update(cx, |viewer, cx| {
                viewer.choose_app_menu_label("Edit", "Paste", window, cx)
            })
        })
        .unwrap()
        .expect("Edit > Paste must be enabled");
    cx.run_until_parked();
    let expected_paste_shortcut = if cfg!(target_os = "macos") {
        "⌘V"
    } else {
        "Ctrl+V"
    };
    assert_eq!(paste_shortcut, expected_paste_shortcut);
    let field_text = handle
        .update(cx, |workspace, _, cx| {
            workspace
                .active_viewer()
                .unwrap()
                .read(cx)
                .search_field_text(cx)
        })
        .unwrap();
    assert_eq!(
        field_text.as_deref(),
        Some("needle"),
        "Edit > Paste from the left menu button must paste into the focused text field"
    );

    // Edit > Undo from the left menu button must undo the text field, leaving the document edit intact.
    handle
        .update(cx, |workspace, window, cx| {
            let viewer = workspace.active_viewer().unwrap().clone();
            viewer.update(cx, |viewer, cx| {
                viewer
                    .choose_app_menu_label("Edit", "Undo", window, cx)
                    .expect("Edit > Undo must be enabled");
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().can_undo()),
        "Edit > Undo from the left menu button must not undo the document while a field is focused"
    );
    let field_after_undo = handle
        .update(cx, |workspace, _, cx| {
            workspace
                .active_viewer()
                .unwrap()
                .read(cx)
                .search_field_text(cx)
        })
        .unwrap();
    assert_eq!(
        field_after_undo.as_deref(),
        Some("old"),
        "Edit > Undo must revert the field paste"
    );

    // Edit > Redo from the left menu button must redo the text field paste.
    handle
        .update(cx, |workspace, window, cx| {
            let viewer = workspace.active_viewer().unwrap().clone();
            viewer.update(cx, |viewer, cx| {
                viewer
                    .choose_app_menu_label("Edit", "Redo", window, cx)
                    .expect("Edit > Redo must be enabled");
            });
        })
        .unwrap();
    cx.run_until_parked();
    let field_after_redo = handle
        .update(cx, |workspace, _, cx| {
            workspace
                .active_viewer()
                .unwrap()
                .read(cx)
                .search_field_text(cx)
        })
        .unwrap();
    assert_eq!(
        field_after_redo.as_deref(),
        Some("needle"),
        "Edit > Redo must restore the field paste"
    );
    assert!(
        cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().can_undo()),
        "document edit must remain intact after field Redo"
    );

    // Focus the viewer instead of the search field; Edit > Undo from the left menu button now undoes the document.
    handle
        .update(cx, |workspace, window, cx| {
            let viewer = workspace.active_viewer().unwrap().clone();
            viewer.update(cx, |viewer, cx| {
                viewer.focus_handle(cx).focus(window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    handle
        .update(cx, |workspace, window, cx| {
            let viewer = workspace.active_viewer().unwrap().clone();
            viewer.update(cx, |viewer, cx| {
                viewer
                    .choose_app_menu_label("Edit", "Undo", window, cx)
                    .expect("Edit > Undo must be enabled for dirty document");
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        !cx.read(|cx| shared.read(cx).edits.as_ref().unwrap().can_undo()),
        "Edit > Undo with no focused field must undo the document"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// Every way of closing a finished run's dialog acknowledges it, so the next open shows the options.
#[gpui::test]
fn escape_on_a_finished_ocr_run_acknowledges_it(cx: &mut gpui::TestAppContext) {
    use crate::ocr::session::{Outcome, Status};

    let root = crate::store::testing::scratch("ocr-escape");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("scan.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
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

    let finished = Status::Finished(Outcome::NothingToDo {
        outline: Default::default(),
    });
    let running = Status::Running(crate::ocr::run::Phase::Preparing);
    for (before, after) in [(finished, Status::Idle), (running.clone(), running)] {
        cx.update(|cx| shared.update(cx, |doc, _| doc.ocr.status = before));
        handle
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(crate::shell::commands::Ocr), cx)
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| viewer.read(cx).dialog_kind()), Some("ocr"));
        cx.simulate_keystrokes(handle.window(), "escape");
        cx.run_until_parked();
        assert_eq!(cx.read(|cx| viewer.read(cx).dialog_kind()), None);
        assert_eq!(cx.read(|cx| shared.read(cx).ocr.status.clone()), after);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn tab_middle_click_closes_inactive_tab_without_activating_and_ignores_drags_or_off_tab_release(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("tab-middle-click");
    let (handle, tabs) = three_tabs(&root, cx);
    let (alpha, beta, gamma) = (&tabs[0], &tabs[1], &tabs[2]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();
    let bounds = |view: &mut gpui::VisualTestContext, selector: String| {
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.debug_bounds(Box::leak(selector.into_boxed_str()))
            .unwrap_or_else(|| panic!("drawn"))
    };

    // Three tabs start with the last opened tab (`gamma`) active.
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(gamma));

    // 1. Middle-press on alpha, release on beta -> must do nothing, keep gamma active.
    let alpha_pt = bounds(&mut view, format!("tab-{alpha}")).center();
    let beta_pt = bounds(&mut view, format!("tab-{beta}")).center();
    view.simulate_mouse_down(
        alpha_pt,
        gpui::MouseButton::Middle,
        gpui::Modifiers::default(),
    );
    view.simulate_mouse_move(
        beta_pt,
        Some(gpui::MouseButton::Middle),
        gpui::Modifiers::default(),
    );
    view.simulate_mouse_up(
        beta_pt,
        gpui::MouseButton::Middle,
        gpui::Modifiers::default(),
    );
    view.run_until_parked();
    assert_eq!(
        panes(handle, &mut view),
        [vec![alpha.clone(), beta.clone(), gamma.clone()]]
    );
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(gamma));
    assert!(!view.read(|cx| cx.has_active_drag()));

    // 2. Middle-press on alpha, drag horizontally > 12 px within alpha, release -> must do nothing.
    let alpha_rect = bounds(&mut view, format!("tab-{alpha}"));
    let drag_start = gpui::point(alpha_rect.left() + gpui::px(8.), alpha_rect.center().y);
    let drag_end = gpui::point(alpha_rect.left() + gpui::px(28.), alpha_rect.center().y);
    view.simulate_mouse_down(
        drag_start,
        gpui::MouseButton::Middle,
        gpui::Modifiers::default(),
    );
    view.simulate_mouse_move(
        drag_end,
        Some(gpui::MouseButton::Middle),
        gpui::Modifiers::default(),
    );
    view.simulate_mouse_up(
        drag_end,
        gpui::MouseButton::Middle,
        gpui::Modifiers::default(),
    );
    view.run_until_parked();
    assert_eq!(
        panes(handle, &mut view),
        [vec![alpha.clone(), beta.clone(), gamma.clone()]]
    );
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(gamma));

    // 3. Clean middle-click on inactive tab `beta` -> closes `beta` without activating it (`gamma` stays active).
    let beta_pt = bounds(&mut view, format!("tab-{beta}")).center();
    view.simulate_mouse_down(
        beta_pt,
        gpui::MouseButton::Middle,
        gpui::Modifiers::default(),
    );
    view.simulate_mouse_up(
        beta_pt,
        gpui::MouseButton::Middle,
        gpui::Modifiers::default(),
    );
    view.run_until_parked();
    assert_eq!(
        panes(handle, &mut view),
        [vec![alpha.clone(), gamma.clone()]]
    );
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(gamma));

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn tab_middle_click_on_dirty_tab_prompts_before_closing(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("tab-middle-dirty");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let dirty_path = root.join("Dirty.pdf");
    let clean_path = root.join("Clean.pdf");
    std::fs::write(&dirty_path, b"%PDF-1.4\n").unwrap();
    std::fs::write(&clean_path, b"%PDF-1.4\n").unwrap();

    cx.update(|cx| {
        let options = test_session(cx);
        let opened_dirty = cx
            .global::<Session>()
            .readers
            .inert_pdf(dirty_path.clone(), page);
        let opened_clean = cx
            .global::<Session>()
            .readers
            .inert_pdf(clean_path.clone(), page);
        let revision = crate::engine::file_revision(&dirty_path).unwrap();
        let mut edits = PilotEdit::new(dirty_path.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let mut draft =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        draft.text = "Unsaved edit".into();
        edits.accept_sticky(draft).unwrap();
        let shared =
            cx.new(|cx| SharedDocument::new(dirty_path.clone(), revision, Some(edits), cx));
        let mut seed_dirty = Seed::opened(Ok(opened_dirty));
        seed_dirty.tab.shared = Some(shared);
        let seed_clean = Seed::opened(Ok(opened_clean));
        window::open(options, vec![seed_dirty, seed_clean], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let tabs: Vec<String> = handle
        .update(cx, |w, _, _| {
            w.agent_tabs()
                .1
                .into_iter()
                .map(|(id, ..)| id.clone())
                .collect()
        })
        .unwrap();
    let (dirty_tab, clean_tab) = (&tabs[0], &tabs[1]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(clean_tab));

    view.update(|window, cx| window.draw(cx).clear(cx));
    let dirty_pt = view
        .debug_bounds(Box::leak(format!("tab-{dirty_tab}").into_boxed_str()))
        .unwrap()
        .center();
    view.simulate_mouse_down(
        dirty_pt,
        gpui::MouseButton::Middle,
        gpui::Modifiers::default(),
    );
    view.simulate_mouse_up(
        dirty_pt,
        gpui::MouseButton::Middle,
        gpui::Modifiers::default(),
    );
    view.run_until_parked();

    assert_eq!(
        panes(handle, &mut view),
        [vec![dirty_tab.clone(), clean_tab.clone()]],
        "dirty tab must stay open while confirm-close dialog is active"
    );
    assert_eq!(
        shown(handle, &mut view).0.as_ref(),
        Some(dirty_tab),
        "dirty tab activates to show confirm-close dialog"
    );
    let dialog_kind = handle
        .update(&mut view, |w, _, cx| {
            w.agent_tabs()
                .1
                .into_iter()
                .find(|(id, ..)| *id == dirty_tab)
                .unwrap()
                .3
                .read(cx)
                .dialog_kind()
        })
        .unwrap();
    assert_eq!(dialog_kind, Some("confirm-close"));

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn tab_double_click_maximizes_and_restores_in_split_view_only(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("tab-double-click");
    let (handle, tabs) = three_tabs(&root, cx);
    let (alpha, beta) = (&tabs[0], &tabs[1]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();
    let double_click = |view: &mut gpui::VisualTestContext, at: gpui::Point<gpui::Pixels>| {
        for click_count in [1, 2] {
            view.simulate_event(gpui::MouseDownEvent {
                button: gpui::MouseButton::Left,
                position: at,
                modifiers: gpui::Modifiers::default(),
                click_count,
                first_mouse: false,
            });
            view.simulate_event(gpui::MouseUpEvent {
                button: gpui::MouseButton::Left,
                position: at,
                modifiers: gpui::Modifiers::default(),
                click_count,
            });
            view.run_until_parked();
        }
    };

    // Single pane: double-clicking a tab activates it and does not maximize.
    let is_maximized = |view: &gpui::VisualTestContext| {
        view.read(|cx| {
            handle
                .read(cx)
                .unwrap()
                .menu_snapshot()
                .focus
                .pane_maximized
        })
    };
    view.update(|window, cx| window.draw(cx).clear(cx));
    let alpha_pt = view
        .debug_bounds(Box::leak(format!("tab-{alpha}").into_boxed_str()))
        .unwrap()
        .center();
    double_click(&mut view, alpha_pt);
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(alpha));
    assert!(!is_maximized(&view));

    // Split into two panes by moving `beta` right.
    handle
        .update(&mut view, |w, window, cx| {
            let pane_id = w.agent_tabs().1[0].1.clone();
            w.open_split_menu(&pane_id, window, cx);
            w.choose_split_move_tab_for_test(beta, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    assert_eq!(panes(handle, &mut view).len(), 2);

    // Split view: double-clicking `beta` activates it and maximizes its pane.
    view.update(|window, cx| window.draw(cx).clear(cx));
    let beta_pt = view
        .debug_bounds(Box::leak(format!("tab-{beta}").into_boxed_str()))
        .unwrap()
        .center();
    double_click(&mut view, beta_pt);
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(beta));
    assert!(
        is_maximized(&view),
        "double-clicking a tab in split view must maximize its pane"
    );

    // Double-clicking again restores the split.
    view.update(|window, cx| window.draw(cx).clear(cx));
    let beta_pt = view
        .debug_bounds(Box::leak(format!("tab-{beta}").into_boxed_str()))
        .unwrap()
        .center();
    double_click(&mut view, beta_pt);
    assert!(
        !is_maximized(&view),
        "double-clicking a tab in a maximized split must restore it"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn tab_strip_keyboard_navigation_moves_focus_and_enter_activates(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("tab-keyboard-nav");
    let (handle, tabs) = three_tabs(&root, cx);
    let (alpha, beta, gamma) = (&tabs[0], &tabs[1], &tabs[2]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(gamma));

    // Focus tab `gamma` via keyboard focus handle, press Home -> focuses `alpha` without activating; Enter activates `alpha`.
    view.update(|window, cx| window.draw(cx).clear(cx));
    handle
        .update(&mut view, |w, window, cx| {
            w.focus_tab_for_test(gamma, window, cx);
        })
        .unwrap();
    view.run_until_parked();

    view.simulate_keystrokes("home");
    view.run_until_parked();
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(gamma));
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(alpha));

    // Re-focus `alpha` in the strip; ArrowRight moves focus to `beta`, Space activates `beta`.
    handle
        .update(&mut view, |w, window, cx| {
            w.focus_tab_for_test(alpha, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.simulate_keystrokes("right");
    view.run_until_parked();
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(alpha));
    view.simulate_keystrokes("space");
    view.run_until_parked();
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(beta));

    // Re-focus `beta`; End moves focus to `gamma`, ArrowRight wraps to `alpha`, Enter activates `alpha`.
    handle
        .update(&mut view, |w, window, cx| {
            w.focus_tab_for_test(beta, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.simulate_keystrokes("end");
    view.simulate_keystrokes("right");
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    assert_eq!(shown(handle, &mut view).0.as_ref(), Some(alpha));

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn tab_strip_empty_double_click_opens_new_tab_only_outside_drawn_title_row(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("tab-strip-empty-dblclick");
    let (handle, tabs) = three_tabs(&root, cx);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();
    let double_click = |view: &mut gpui::VisualTestContext, at: gpui::Point<gpui::Pixels>| {
        for click_count in [1, 2] {
            view.simulate_event(gpui::MouseDownEvent {
                button: gpui::MouseButton::Left,
                position: at,
                modifiers: gpui::Modifiers::default(),
                click_count,
                first_mouse: false,
            });
            view.simulate_event(gpui::MouseUpEvent {
                button: gpui::MouseButton::Left,
                position: at,
                modifiers: gpui::Modifiers::default(),
                click_count,
            });
            view.run_until_parked();
        }
    };

    let pane_id = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[0].1.clone())
        .unwrap();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let strip = view
        .debug_bounds(Box::leak(format!("tabs-{pane_id}").into_boxed_str()))
        .unwrap();
    // Free space to the right of the tabs and `+` button, left of the split button.
    let empty_pt = gpui::point(strip.right() - gpui::px(110.), strip.center().y);

    // 1. Drawn title row (with Client decorations so Linux Frame::drawn() is true):
    //    OS uses empty-strip double-click for window zoom -> must NOT open a new tab.
    view.simulate_window_decorations_change(
        handle.window(),
        gpui::Decorations::Client {
            tiling: gpui::Tiling::default(),
        },
    );
    handle
        .update(&mut view, |w, _, cx| {
            w.set_frame_for_test(crate::ui::chrome::Frame::Drawn, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    double_click(&mut view, empty_pt);
    assert_eq!(
        panes(handle, &mut view)[0].len(),
        tabs.len(),
        "drawn title row must reserve empty-strip double-click for OS window zoom"
    );

    // 2. System title bar: empty-strip double-click opens a new tab.
    view.simulate_window_decorations_change(handle.window(), gpui::Decorations::Server);
    handle
        .update(&mut view, |w, _, cx| {
            w.set_frame_for_test(crate::ui::chrome::Frame::System, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    double_click(&mut view, empty_pt);
    assert_eq!(
        panes(handle, &mut view)[0].len(),
        tabs.len() + 1,
        "system title bar empty strip double-click must open a new tab"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// A window of inert PDFs with these names, drawn.
fn window_of(
    scratch: &str,
    names: &[&str],
    cx: &mut gpui::TestAppContext,
) -> (PathBuf, WorkspaceHandle, gpui::VisualTestContext) {
    let root = crate::store::testing::scratch(scratch);
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        let seeds = names
            .iter()
            .map(|name| {
                let path = root.join(name);
                std::fs::write(&path, b"%PDF-1.4\n").unwrap();
                Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path, page)))
            })
            .collect();
        window::open(options, seeds, None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    for _ in 0..3 {
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.run_until_parked();
    }
    (root, handle, view)
}

#[gpui::test]
fn opening_a_replacement_uses_a_new_document(cx: &mut gpui::TestAppContext) {
    crate::store::drill::testing::let_time_pass();
    let (root, handle, mut view) = window_of("open-replaced-file", &["document.pdf"], cx);
    let path = root.join("document.pdf");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let show = |pages, view: &mut gpui::VisualTestContext| {
        gpui::TestAppContext::update(view, |cx| {
            let opened = cx
                .global::<Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![page; pages]);
            present(opened, false, cx);
        });
        view.run_until_parked();
        handle
            .update(view, |workspace, _, cx| {
                let (active, tabs) = workspace.agent_tabs();
                let active = tabs.iter().find(|tab| Some(tab.0) == active).unwrap();
                (tabs.len(), active.3.read(cx).agent_tab(cx).page_count)
            })
            .unwrap()
    };
    assert_eq!(show(1, &mut view), (1, Some(1)));

    std::fs::write(&path, b"%PDF-1.4\n% rewritten in place\n").unwrap();
    assert_eq!(show(3, &mut view), (1, Some(3)), "reload in the same tab");
    assert_eq!(show(3, &mut view), (1, Some(3)));

    let viewer = handle
        .update(&mut view, |w, _, _| w.active_viewer().unwrap().clone())
        .unwrap();
    view.update(|_, cx| {
        viewer.update(cx, |v, _| {
            v.set_view_for_test(1, crate::viewport::Zoom::Manual(1.5))
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.run_action(
                crate::shell::commands::Action::NextPage,
                crate::shell::commands::Origin::Toolbar,
                window,
                cx,
            );
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let before = view.read(|cx| viewer.read(cx).checkpoint_tab("active", "pane", cx));
    assert_eq!((before.current_page, before.zoom), (Some(2), Some(1.5)));
    assert_eq!(before.anchor.map(|anchor| anchor.page), Some(2));
    std::fs::write(&path, b"%PDF-1.4\n% rewritten again, four pages\n").unwrap();
    assert_eq!(show(4, &mut view), (1, Some(4)));
    let state = view.read(|cx| viewer.read(cx).checkpoint_tab("active", "pane", cx));
    assert_eq!((state.current_page, state.zoom), (Some(2), Some(1.5)));

    let replacement = root.join("replacement.pdf");
    std::fs::write(&replacement, b"%PDF-1.5\n").unwrap();
    std::fs::rename(&path, root.join("displaced.pdf")).unwrap();
    std::fs::rename(&replacement, &path).unwrap();
    assert_eq!(
        show(2, &mut view),
        (2, Some(2)),
        "open the replacement's pages"
    );
    crate::store::drill::testing::clear();
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn opening_a_retimestamped_file_preserves_the_editing_owner(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("open-touched", &["book.pdf"], cx);
    let path = root.join("book.pdf");
    let owner = front_document(handle, &mut view).1;
    let edits = view.read(|cx| owner.read(cx).edits.clone().unwrap());
    edits.remember_content(1024);
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
        .unwrap();
    drop(file);
    let readers = view.read(|cx| cx.global::<Session>().readers.clone());
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let opened = readers.inert_pdf(path.clone(), page);
    #[cfg(target_os = "linux")]
    crate::store::testing::mark_used(&path);
    crate::store::drill::testing::take_read();
    gpui::TestAppContext::update(&view, |cx| present(opened, false, cx));
    view.run_until_parked();
    assert_eq!(front_document(handle, &mut view).1, owner);
    assert_eq!(
        crate::store::drill::testing::take_read(),
        path.metadata().unwrap().len()
    );
    let grant = crate::application::grant::Grant::acquire(path).unwrap();
    assert!(view.read(|cx| crate::store::witness::same_version(
        owner.read(cx).version(),
        Some(grant.version())
    )));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn explicit_reopen_rechecks_a_second_write_during_comparison(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("open-changed-twice", &["book.pdf"], cx);
    let path = root.join("book.pdf");
    let owner = front_document(handle, &mut view).1;
    let edits = view.read(|cx| owner.read(cx).edits.clone().unwrap());
    edits.remember_content(1024);
    let readers = view.read(|cx| cx.global::<Session>().readers.clone());
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    std::fs::write(&path, b"%PDF-1.5\n").unwrap();
    let candidate = readers.inert_pdf_pages(path.clone(), vec![page; 2]);
    std::fs::write(&path, b"%PDF-1.6\n% final revision\n").unwrap();
    let _latest = readers.inert_pdf_pages(path, vec![page; 3]);
    gpui::TestAppContext::update(&view, |cx| present(candidate, false, cx));
    view.run_until_parked();
    let count = handle
        .update(&mut view, |w, _, cx| {
            w.active_viewer().unwrap().read(cx).page_count()
        })
        .unwrap();
    assert_eq!(count, 3);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn reopen_proof_belongs_only_to_the_owner_that_read_those_bytes(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("reopen-two-owners");
    let path = root.join("book.pdf");
    let dirty = cx.update(|cx| {
        let options = test_session(cx);
        let (dirty, first) = seed_dirty_for_restart(&root, "book.pdf", false, cx);
        register(&dirty, cx);
        window::open(options.clone(), vec![first], None, cx);
        std::fs::write(&path, b"%PDF-1.4\n% newer edition\n").unwrap();
        let page = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.from_disk = true;
        window::open(options, vec![seed], None, cx);
        dirty
    });
    cx.run_until_parked();
    let clean = cx.read(|cx| documents(cx).find(|owner| *owner != dirty).unwrap());
    cx.read(|cx| {
        clean
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .remember_content(1024)
    });
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
        .unwrap();
    present_path(&path, None, cx);
    let grant = Grant::acquire(path).unwrap();
    cx.read(|cx| {
        assert!(dirty.read(cx).dirty());
        assert!(dirty.read(cx).changed_on_disk(&grant));
        assert!(crate::store::witness::same_version(
            clean.read(cx).version(),
            Some(grant.version())
        ));
    });
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn reopen_proof_cold_split_keeps_its_owner_on_a_weak_clock(cx: &mut gpui::TestAppContext) {
    crate::store::drill::testing::no_file_ids();
    let (root, handle, mut view) = window_of("cold-weak", &["book.pdf"], cx);
    let owner = front_document(handle, &mut view).1;
    view.update(|window, cx| {
        owner
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .remember_content(1024);
        window.dispatch_action(Box::new(crate::shell::commands::SplitRight), cx)
    });
    view.run_until_parked();
    let viewer = view.read(|cx| {
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 2);
        assert!(
            tabs.iter()
                .all(|tab| tab.3.read(cx).shared() == Some(&owner))
        );
        tabs[0].3.clone()
    });
    view.update(|_, cx| {
        viewer.update(cx, |v, cx| {
            assert!(v.release_cold(cx));
            assert!(v.resume_if_cold(cx));
        })
    });
    view.run_until_parked();
    view.read(|cx| {
        assert!(viewer.read(cx).opened_ok());
        assert_eq!(viewer.read(cx).shared(), Some(&owner));
    });
    crate::store::drill::testing::clear();
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn reopen_proof_implicit_open_joins_the_saved_bytes_on_a_weak_clock(cx: &mut gpui::TestAppContext) {
    crate::store::drill::testing::no_file_ids();
    let root = crate::store::testing::scratch("implicit-saved");
    let (handle, saved) = saved_as(&root, cx);
    cx.update(|cx| {
        saved.update(cx, |doc, _| doc.saved_for_test());
        let session = cx.global::<Session>();
        let page = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        let opened = session.readers.inert_pdf(root.join("b.pdf"), page);
        window::open(
            session.options.clone(),
            vec![Seed::opened(Ok(opened))],
            None,
            cx,
        );
    });
    cx.run_until_parked();
    let other = cx.read(|cx| workspaces(cx).into_iter().find(|w| *w != handle).unwrap());
    assert_eq!(front_document(other, cx).1, saved);
    crate::store::drill::testing::clear();
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn reopen_proof_first_open_does_not_join_the_old_clean_revision(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("open-clean-revision", &["book.pdf"], cx);
    let old = front_document(handle, &mut view).1;
    let path = root.join("book.pdf");
    std::fs::write(&path, b"%PDF-1.5\n% new revision\n").unwrap();
    gpui::TestAppContext::update(&view, |cx| {
        let session = cx.global::<Session>();
        let page = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        let next = session.readers.inert_pdf_pages(path, vec![page; 2]);
        window::open(
            session.options.clone(),
            vec![Seed::opened(Ok(next))],
            None,
            cx,
        );
    });
    view.run_until_parked();
    let other = view.read(|cx| workspaces(cx).into_iter().find(|w| *w != handle).unwrap());
    assert_ne!(front_document(other, &mut view).1, old);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn reopen_proof_checks_an_owner_arriving_after_the_queue_started(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("reopen-late-owner");
    let path = root.join("book.pdf");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let (options, readers) =
        cx.update(|cx| (test_session(cx), cx.global::<Session>().readers.clone()));
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let time = std::fs::metadata(&path).unwrap().modified().unwrap();
    let first = readers.inert_pdf(path.clone(), page);
    // Both writes can fall into one tick of the file system's clock. Then nothing tells them apart.
    let before = crate::store::witness::approval(&path).unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < end {
        std::fs::write(&path, b"%PDF-1.5\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time)
            .unwrap();
        let after = crate::store::witness::approval(&path).unwrap();
        if after != before {
            break;
        }
    }
    let next = readers.inert_pdf_pages(path, vec![page; 2]);
    cx.update(|cx| window::open(options, vec![Seed::opened(Ok(first))], None, cx));
    cx.run_until_parked();
    cx.update(|cx| present(next, false, cx));
    cx.run_until_parked();
    cx.read(|cx| {
        let w = workspaces(cx)[0].read(cx).unwrap();
        assert_eq!(w.active_viewer().unwrap().read(cx).page_count(), 2);
    });
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn reopen_proof_checks_a_saved_owner_without_a_grant(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("reopen-saved", &["book.pdf"], cx);
    let path = root.join("book.pdf");
    let owner = front_document(handle, &mut view).1;
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    view.update(|_, cx| owner.update(cx, |doc, _| doc.saved_for_test()));
    std::fs::write(&path, b"%PDF-1.5\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let grant = Grant::acquire(path).unwrap();
    assert!(view.read(|cx| owner.read(cx).changed_on_disk(&grant)));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn reopen_sampled_file_reloads_when_bytes_between_samples_change(cx: &mut gpui::TestAppContext) {
    use crate::store::witness;
    use std::io::{Seek, SeekFrom, Write};

    let root = crate::store::testing::scratch("reopen-sampled-gap");
    let path = root.join("book.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    // 12 MiB sparse file: sample block 0 is [0, 64 KiB) and block 1 starts near 194 KiB,
    // leaving 128 KiB strictly between sampled blocks.
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(12 << 20)
        .unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        let seed = Seed::opened(Ok(cx
            .global::<Session>()
            .readers
            .inert_pdf(path.clone(), page)));
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    for _ in 0..3 {
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.run_until_parked();
    }
    let owner = front_document(handle, &mut view).1;
    // Read the same sample across a filesystem clock tick so the rewrite gets a new change time.
    let (sample_before, approval) =
        witness::read_approved(&path, |file, _| crate::pilot_edit::sample_file(file))
            .unwrap()
            .unwrap();
    view.update(|_, cx| {
        owner.update(cx, |doc, _| {
            let edits = crate::pilot_edit::PilotEdit::new(path.clone(), None);
            edits.remember_sample(0);
            doc.edits = Some(edits);
        });
    });

    // Modify one byte between sampled blocks, restore mtime so fact matches while ctime moves.
    let fact = witness::path_fact(&path).unwrap();
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    let mut file = std::fs::File::options().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start(128 * 1024)).unwrap();
    file.write_all(&[0x5a]).unwrap();
    file.set_modified(modified).unwrap();
    drop(file);

    assert_eq!(witness::path_fact(&path).unwrap(), fact);
    assert_ne!(witness::approval(&path).unwrap().unwrap(), approval);
    assert_eq!(
        crate::pilot_edit::sample_file(&mut std::fs::File::open(&path).unwrap()).unwrap(),
        sample_before
    );

    // Sample-only openings must stay out of reopen_check and reload instead of reusing old pages.
    let probe_grant = Grant::acquire(path.clone()).unwrap();
    assert!(view.read(|cx| owner.read(cx).reopen_check(&probe_grant).is_none()));
    present_path(&path, None, &mut view);
    assert_ne!(front_document(handle, &mut view).1, owner);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn opening_a_rewritten_busy_file_does_not_fail_a_save(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("open-busy", &["book.pdf"], cx);
    let owner = front_document(handle, &mut view).1;
    view.update(|_, cx| owner.update(cx, |doc, _| doc.saving = true));
    let path = root.join("book.pdf");
    std::fs::write(&path, b"%PDF-1.4\n% revised\n").unwrap();
    present_path(&path, None, &mut view);
    assert_eq!(front_document(handle, &mut view).1, owner);
    assert!(view.read(|cx| owner.read(cx).saving));
    assert!(!view.read(|cx| owner.read(cx).save_failed()));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn opening_a_rewritten_file_raises_the_requested_linked_pane(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("open-linked", &["book.pdf"], cx);
    view.dispatch_action(crate::shell::commands::SplitRight);
    view.run_until_parked();
    let pane = handle
        .update(&mut view, |w, _, cx| {
            let tabs = w.agent_tabs().1;
            assert_eq!(tabs.len(), 2);
            assert_eq!(tabs[0].3.read(cx).shared(), tabs[1].3.read(cx).shared());
            tabs[1].1.clone()
        })
        .unwrap();
    let path = root.join("book.pdf");
    std::fs::write(&path, b"%PDF-1.4\n% revised\n").unwrap();
    present_path(
        &path,
        Some(crate::application::OpenTarget {
            window: handle,
            pane: pane.clone(),
        }),
        &mut view,
    );
    assert_eq!(front_document(handle, &mut view).0, pane);
    handle
        .update(&mut view, |w, _, cx| {
            let tabs = w.agent_tabs().1;
            assert_eq!(tabs.len(), 2);
            assert_eq!(tabs[0].3.read(cx).shared(), tabs[1].3.read(cx).shared());
        })
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn opening_a_rewritten_dirty_file_keeps_the_note_and_offers_save_as(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("open-rewritten-dirty");
    let (handle, mut view) = unsaved_tabs(&root, cx);
    let path = root.join("a.pdf");
    let owner = handle
        .update(&mut view, |w, _, cx| {
            w.agent_tabs().1[1].3.read(cx).shared().unwrap().clone()
        })
        .unwrap();
    std::fs::write(&path, b"%PDF-1.4\n% another revision\n").unwrap();
    gpui::TestAppContext::update(&view, |cx| {
        let page = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path, vec![page; 2]);
        present(opened, false, cx);
    });
    view.run_until_parked();
    handle
        .update(&mut view, |w, _, cx| {
            let viewer = w.active_viewer().unwrap();
            let v = viewer.read(cx);
            assert_eq!(w.agent_tabs().1.len(), 4);
            assert_eq!(v.shared(), Some(&owner));
            assert!(!owner.read(cx).save_failed());
            assert!(v.unsaved(cx));
            assert_eq!(v.page_count(), 1);
            assert!(
                v.collect_toasts("active", viewer, cx)
                    .iter()
                    .flat_map(|t| &t.actions)
                    .any(|a| a.id.as_ref() == "save-refusal-as")
            );
        })
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn files_dropped_on_a_tab_strip_open_in_its_pane(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("strip-drop", &["one.pdf", "two.pdf"], cx);
    view.dispatch_action(crate::shell::commands::NewPaneRight);
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tab, pane) = handle
        .update(&mut view, |w, _, _| {
            let first = &w.agent_tabs().1[0];
            (first.0.clone(), first.1.clone())
        })
        .unwrap();
    let tab = view
        .debug_bounds(Box::leak(format!("tab-{tab}").into_boxed_str()))
        .unwrap();
    let list = view
        .debug_bounds(Box::leak(format!("tab-list-{pane}").into_boxed_str()))
        .unwrap();
    // On a tab, and on the strip's padding before the tabs.
    let spots = [
        tab.center(),
        gpui::point(list.left() + gpui::px(2.), list.center().y),
    ];
    for (index, position) in spots.into_iter().enumerate() {
        let path = root.join(format!("dropped-{index}.pdf"));
        let mut paths = gpui::ExternalPaths(Default::default());
        paths.0.push(path.clone());
        // The key press before the drag must not hide the drop target.
        view.simulate_keystrokes("down");
        assert!(view.update(|window, _| window.last_input_was_keyboard()));
        view.simulate_event(gpui::FileDropEvent::Entered { position, paths });
        view.simulate_event(gpui::FileDropEvent::Submit { position });
        let queued = view.update(|_, cx| crate::application::queued_for_test(cx));
        assert!(
            queued.contains(&path),
            "drop {index} at {position:?}: {queued:?}"
        );
    }
    let active = handle
        .update(&mut view, |w, _, _| {
            let (active, tabs) = w.agent_tabs();
            tabs.iter()
                .find(|tab| Some(tab.0) == active)
                .map(|tab| tab.1.clone())
        })
        .unwrap();
    assert_eq!(
        active.as_ref(),
        Some(&pane),
        "the dropped-on pane takes the files"
    );

    // The page takes them as the strip does, also while the keys are in the other pane.
    let active_pane = |view: &mut gpui::VisualTestContext| {
        handle
            .update(view, |w, _, _| {
                let (active, tabs) = w.agent_tabs();
                let tab = tabs.iter().find(|tab| Some(tab.0) == active);
                tab.map(|tab| tab.1.clone())
            })
            .unwrap()
    };
    let other = handle
        .update(&mut view, |w, window, cx| {
            let tabs = w.agent_tabs().1;
            let other = tabs.iter().find(|tab| *tab.1 != pane).unwrap().1.clone();
            w.select_pane(&other, window, cx);
            other
        })
        .unwrap();
    view.run_until_parked();
    assert_eq!(active_pane(&mut view), Some(other));
    let position = gpui::point(list.center().x, list.bottom() + gpui::px(200.));
    let path = root.join("dropped-page.pdf");
    let mut paths = gpui::ExternalPaths(Default::default());
    paths.0.push(path.clone());
    view.simulate_event(gpui::FileDropEvent::Entered { position, paths });
    view.simulate_event(gpui::FileDropEvent::Submit { position });
    view.run_until_parked();
    let queued = view.update(|_, cx| crate::application::queued_for_test(cx));
    assert!(queued.contains(&path), "{queued:?}");
    assert_eq!(active_pane(&mut view), Some(pane));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn only_a_shortened_tab_title_offers_its_full_name(cx: &mut gpui::TestAppContext) {
    let long = format!("{}.pdf", "A very long synthetic document name ".repeat(4));
    let (root, handle, mut view) = window_of("tab-title", &["a.pdf", "b.pdf"], cx);
    let shortened = |view: &mut gpui::VisualTestContext| {
        handle
            .update(view, |w, _, _| {
                let tabs: Vec<_> = w.agent_tabs().1.iter().map(|tab| tab.0.clone()).collect();
                tabs.iter()
                    .map(|tab| w.shortened_tab_for_test(tab))
                    .collect::<Vec<_>>()
            })
            .unwrap()
    };
    assert_eq!(shortened(&mut view), [false, false]);
    handle
        .update(&mut view, |w, window, cx| {
            let path = root.join(&long);
            std::fs::write(&path, b"%PDF-1.4\n").unwrap();
            let page = crate::layout::PageBox {
                view_box: [0., 0., 612., 792.],
                rotation: 0,
                user_unit: 1.,
            };
            let opened = cx.global::<Session>().readers.inert_pdf(path, page);
            w.open_document(opened, false, false, None, window, cx);
        })
        .unwrap();
    for _ in 0..3 {
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.run_until_parked();
    }
    assert_eq!(shortened(&mut view).last(), Some(&true));
    std::fs::remove_dir_all(root).unwrap();
}

/// The front tab extracted its pages to `written`, and the queue presents that file.
fn present_extracted(
    handle: WorkspaceHandle,
    written: crate::output::pdf_copy::Written,
    view: &mut gpui::VisualTestContext,
) {
    let viewer = handle
        .update(view, |w, _, _| w.active_viewer().unwrap().clone())
        .unwrap();
    view.update(|_, cx| {
        viewer.update(cx, |viewer, cx| {
            viewer.pages_extracted_for_test(written, cx)
        });
    });
    // The probe runs on its own thread.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    view.run_until_parked();
    while view.update(|_, cx| crate::application::pending(cx)) > 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the extracted file was never presented"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
        view.run_until_parked();
    }
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.run_until_parked();
}

/// Extracts to `chapter.pdf`, whose bytes are `found` by the time it opens. Answers the number of tabs,
/// whether the source tab is still in front, and the words and buttons of each notice on screen.
fn open_extracted(
    scratch: &str,
    found: &[u8],
    cx: &mut gpui::TestAppContext,
) -> (usize, bool, Vec<(String, Vec<String>)>) {
    let (root, handle, mut view) = window_of(scratch, &["book.pdf"], cx);
    cx.executor().allow_parking();
    view.update(|_, cx| crate::application::present_for_test(cx));
    let path = root.join("chapter.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let written = crate::output::pdf_copy::Written {
        losses: vec![crate::pilot_edit::combine::FileLoss {
            file: "chapter.pdf".into(),
            lost: crate::pilot_edit::combine::Lost::Reset,
        }],
        signature_warning: false,
        content: crate::store::witness::content_of_path(&path, 9).unwrap(),
        path: path.clone(),
    };
    std::fs::write(&path, found).unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let _reader = view.update(|_, cx| {
        let readers = &cx.global::<Session>().readers;
        readers.inert_written(path, page)
    });
    let source = handle
        .update(&mut view, |w, _, _| w.agent_tabs().0.unwrap().to_owned())
        .unwrap();
    present_extracted(handle, written, &mut view);
    let (tabs, active, toasts) = handle
        .update(&mut view, |w, _, _| {
            let (active, tabs) = w.agent_tabs();
            (tabs.len(), active.unwrap().to_owned(), w.toasts())
        })
        .unwrap();
    let notices = view.read(|cx| {
        let host = toasts.read(cx);
        let ids = host.visible_ids();
        ids.iter()
            .filter_map(|id| host.item_for_test(id))
            .map(|item| {
                let more = item.description.as_deref().unwrap_or_default();
                let actions = item.actions.iter().map(|action| action.id.to_string());
                (format!("{}\n{more}", item.title), actions.collect())
            })
            .collect()
    });
    std::fs::remove_dir_all(root).unwrap();
    (tabs, active == source, notices)
}

/// As in 0.1.637, Extract to New PDF shows the new file. The saved notice belongs to the source tab
/// and must stay on screen when that tab is no longer in front.
#[gpui::test]
fn an_extracted_pdf_opens_in_front_and_its_notice_stays(cx: &mut gpui::TestAppContext) {
    let (tabs, is_source, notices) = open_extracted("extract-opens", b"%PDF-1.4\n", cx);
    assert_eq!(tabs, 2);
    assert!(!is_source, "the extracted PDF comes to the front");
    assert!(
        notices
            .iter()
            .any(|(words, _)| words.contains("Some form reset actions were disabled."))
    );
    let (_, actions) = notices
        .iter()
        .find(|(words, actions)| words.contains("chapter.pdf") && !actions.is_empty())
        .expect("the notice went away with its tab");
    assert!(actions.contains(&"export-reveal-in-folder".to_owned()));
}

/// A sync service can put another version under the name before the tab opens. Same length, so only
/// the bytes tell.
#[gpui::test]
fn a_file_that_replaced_the_extracted_one_is_not_opened(cx: &mut gpui::TestAppContext) {
    let (tabs, is_source, notices) = open_extracted("extract-replaced", b"%PDF-1.7\n", cx);
    assert_eq!(tabs, 1, "another file opened as the extracted one");
    assert!(is_source);
    let told = "Another file has taken the name of the extracted PDF. It was not opened.";
    assert!(
        notices.iter().any(|(words, _)| words.contains(told)),
        "nothing says that the file was replaced: {notices:?}"
    );
}

/// Extract may write over a PDF that is open in a tab, which goes on showing the bytes it read.
#[gpui::test]
fn an_extracted_pdf_never_opens_as_an_older_version_of_its_name(cx: &mut gpui::TestAppContext) {
    let names = ["chapter.pdf", "book.pdf"];
    let (root, handle, mut view) = window_of("extract-over-open", &names, cx);
    cx.executor().allow_parking();
    view.update(|_, cx| crate::application::present_for_test(cx));
    let path = root.join("chapter.pdf");
    let shown = |view: &mut gpui::VisualTestContext| {
        handle
            .update(view, |w, _, cx| {
                let (active, tabs) = w.agent_tabs();
                let documents: Vec<_> = tabs
                    .iter()
                    .map(|tab| (tab.0.clone(), tab.3.read(cx).owner().unwrap().clone()))
                    .collect();
                (active.unwrap().to_owned(), documents)
            })
            .unwrap()
    };
    let (_, before) = shown(&mut view);
    let (old, book) = (before[0].clone(), before[1].0.clone());
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    for saved in [false, true] {
        if saved {
            view.update(|_, cx| old.1.update(cx, |document, _| document.saved_for_test()));
        }
        let tabs = shown(&mut view).1.len();
        handle
            .update(&mut view, |w, window, cx| w.activate_tab(&book, window, cx))
            .unwrap();
        view.run_until_parked();
        let staged = root.join("staged.pdf");
        std::fs::write(&staged, format!("%PDF-1.4\n% saved: {saved}\n")).unwrap();
        let length = std::fs::metadata(&staged).unwrap().len();
        let written = crate::output::pdf_copy::Written {
            losses: Vec::new(),
            signature_warning: false,
            content: crate::store::witness::content_of_path(&staged, length).unwrap(),
            path: path.clone(),
        };
        std::fs::rename(&staged, &path).unwrap();
        let _reader = view.update(|_, cx| {
            let readers = &cx.global::<Session>().readers;
            readers.inert_written(path.clone(), page)
        });
        present_extracted(handle, written, &mut view);

        let (active, now) = shown(&mut view);
        assert_eq!(now.len(), tabs + 1, "after a Save: {saved}");
        let front = now.iter().find(|tab| tab.0 == active).unwrap();
        assert_ne!(front.0, old.0, "the old version came to the front");
        assert_ne!(front.1, old.1, "the new tab shows the old document");
        assert_eq!(now[0], old, "the old tab keeps its document");
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// Some shares give their files no id. Two files of one size and time then look like one.
#[gpui::test]
fn an_extracted_pdf_opens_beside_one_that_looks_the_same_on_a_share_without_ids(
    cx: &mut gpui::TestAppContext,
) {
    crate::store::drill::testing::no_file_ids();
    let (root, handle, mut view) = window_of("extract-no-ids", &["chapter.pdf", "book.pdf"], cx);
    cx.executor().allow_parking();
    view.update(|_, cx| crate::application::present_for_test(cx));
    let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let write = |name: &str| {
        let path = root.join(name);
        std::fs::write(&path, b"%PDF-1.7\n").unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(time).unwrap();
        path
    };
    let tabs = |view: &mut gpui::VisualTestContext| {
        handle
            .update(view, |w, _, cx| {
                let (active, tabs) = w.agent_tabs();
                let documents = tabs.iter().map(|tab| {
                    let shared = tab.3.read(cx).owner().unwrap().clone();
                    (tab.0.clone(), shared)
                });
                (active.unwrap().to_owned(), documents.collect::<Vec<_>>())
            })
            .unwrap()
    };
    let (_, before) = tabs(&mut view);
    let (chapter, book) = (before[0].clone(), before[1].0.clone());
    let same = write("chapter.pdf");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    // As a Save leaves the open document: by its version alone.
    view.update(|_, cx| {
        chapter
            .1
            .update(cx, |document, _| document.saved_for_test())
    });
    let path = write("pages.pdf");
    let fact = crate::store::witness::path_fact;
    assert_eq!(fact(&same).unwrap(), fact(&path).unwrap());
    let written = crate::output::pdf_copy::Written {
        losses: Vec::new(),
        signature_warning: false,
        content: crate::store::witness::content_of_path(&path, 9).unwrap(),
        path: path.clone(),
    };
    let _reader = view.update(|_, cx| {
        let readers = &cx.global::<Session>().readers;
        readers.inert_written(path, page)
    });
    handle
        .update(&mut view, |w, window, cx| w.activate_tab(&book, window, cx))
        .unwrap();
    present_extracted(handle, written, &mut view);
    let (active, now) = tabs(&mut view);
    crate::store::drill::testing::clear();
    assert_eq!(now.len(), 3, "another file came to the front");
    let front = now.iter().find(|tab| tab.0 == active).unwrap();
    assert_ne!(front.1, chapter.1, "the new tab shows another file");
    std::fs::remove_dir_all(root).unwrap();
}

/// The worker goes on when the reader closes the tab or its window, and the Assistant hears how it ended.
#[gpui::test]
fn the_assistant_hears_of_an_extraction_whose_tab_was_closed(cx: &mut gpui::TestAppContext) {
    use crate::{assistant::bridge, engine::Error, output::pdf_copy::Written};
    for (closes_window, is_written) in [(false, true), (false, false), (true, true)] {
        let name = format!("extract-closed-{closes_window}-{is_written}");
        let (root, handle, mut view) = window_of(&name, &["book.pdf", "other.pdf"], cx);
        let (worker, held) = futures::channel::oneshot::channel::<Result<Written, Error>>();
        let (window, tab, source, mut wait) = handle
            .update(&mut view, |w, _, cx| {
                let (tab, _, _, viewer) = w.agent_tabs().1.remove(0);
                let (tab, viewer) = (tab.clone(), viewer.clone());
                let task = cx.background_spawn(async move { held.await.unwrap() });
                let wait =
                    viewer.update(cx, |viewer, cx| viewer.agent_extraction_for_test(task, cx));
                let window = handle.window_id().as_u64();
                (window, tab, viewer.downgrade(), wait)
            })
            .unwrap();
        handle
            .update(&mut view, |w, window, cx| {
                if closes_window {
                    window.remove_window();
                } else {
                    w.close_tab(&tab, window, cx);
                }
            })
            .unwrap();
        cx.run_until_parked();
        assert!(source.upgrade().is_none(), "the source tab is still there");
        assert!(
            cx.update(|cx| (wait.poll)(cx)).is_none(),
            "the worker is held"
        );
        let written = is_written.then(|| Written {
            losses: Vec::new(),
            signature_warning: false,
            path: root.join("pages.pdf"),
            content: String::new(),
        });
        let _ = worker.send(written.ok_or_else(|| Error::new("io", "disk full")));
        cx.run_until_parked();
        let answer = cx.update(|cx| {
            let result = (wait.poll)(cx).expect("the worker has ended");
            result.and_then(|value| {
                bridge::ended(window, "page_ops.extract_selected", &tab, value, cx)
            })
        });
        assert_eq!(answer.is_ok(), is_written, "{answer:?}");
        if let Ok(answer) = answer {
            assert_eq!(answer["ok"], true);
            assert_eq!(answer["selectedPages"], serde_json::json!([1]));
        }
        let _ = handle.update(&mut view, |_, window, _| window.remove_window());
        cx.run_until_parked();
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[gpui::test]
fn a_recent_file_that_cannot_open_leaves_no_empty_tab(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("recent-new-tab-fails", &[], cx);
    cx.executor().allow_parking();
    let unsupported = root.join("notes.txt");
    std::fs::write(&unsupported, b"not a document").unwrap();
    view.update(|_, cx| crate::application::present_for_test(cx));
    for path in [root.join("missing.pdf"), unsupported] {
        let mut seen = view.update(|_, cx| crate::application::probe_seq_for_test(cx));
        view.update(|_, cx| crate::application::submit_recent(path.clone(), true, cx));
        // The probe runs on its own thread.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            view.run_until_parked();
            if view.update(|_, cx| crate::application::pending(cx)) == 0 {
                break;
            }
            assert!(
                view.update(|_, cx| {
                    crate::application::wait_probe_for_test(cx, &mut seen, deadline)
                }),
                "{path:?} was never presented"
            );
        }
        view.run_until_parked();
        let (tabs, error) = handle
            .update(&mut view, |w, _, cx| {
                let toasts = w.toasts();
                let host = toasts.read(cx);
                let error = host.ids().iter().any(|id| {
                    host.item_for_test(id).is_some_and(|item| {
                        // The path first, then what went wrong.
                        item.details.as_ref().is_some_and(|details| {
                            details.lines().next() == Some(&*path.to_string_lossy())
                        })
                    })
                });
                (w.agent_tabs().1.len(), error)
            })
            .unwrap();
        assert_eq!(tabs, 1, "{path:?} must not leave a tab");
        assert!(error, "{path:?} reports where the user is");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn an_open_failure_at_launch_reaches_the_window(cx: &mut gpui::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        let mut options = test_session(cx);
        options.file = Some(root.path().join("missing.pdf"));
        let error = crate::engine::Error::new("not-found", "Missing fixture");
        window::open(options, vec![Seed::opened(Err(error))], None, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let workspace = workspaces(cx)[0].read(cx).unwrap();
        let toasts = workspace.toasts();
        let host = toasts.read(cx);
        assert_eq!(host.dismissible_count(), 1);
        let item = host.item_for_test(&host.ids()[0]).unwrap();
        assert!(item.description.as_ref().unwrap().contains("missing.pdf"));
        let tabs = workspace.agent_tabs().1;
        assert_eq!(tabs.len(), 1);
        let viewer = tabs[0].3.read(cx);
        assert!(viewer.settled());
        assert!(viewer.title(cx).is_empty());
        assert!(viewer.file(cx).is_none());
    });
}

/// After an update the restored file can be gone or locked. The app works all the
/// same, so the update stays. An engine that does not start is another matter.
#[gpui::test]
fn a_painted_card_about_the_file_is_a_usable_start(cx: &mut gpui::TestAppContext) {
    use crate::application::update::{StateSummary, test_support};
    let root = tempfile::tempdir().unwrap();
    for (code, usable) in [
        ("not-found", true),
        ("permission-denied", true),
        // A PDF that cannot be read.
        ("validation", true),
        ("exited", false),
        ("timeout", false),
    ] {
        cx.update(|cx| {
            test_support::install_mock(StateSummary::Idle, cx);
            let mut options = test_session(cx);
            options.file = Some(root.path().join("restored.pdf"));
            let error = crate::engine::Error::new(code, "fixture");
            window::open(options, vec![Seed::opened(Err(error))], None, cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.read(test_support::launched), usable, "{code}");
    }
}

#[gpui::test]
fn a_painted_combine_page_is_a_usable_start(cx: &mut gpui::TestAppContext) {
    use crate::application::update::{StateSummary, file_card_shown, test_support};
    for engine_failed in [false, true] {
        let (_root, _handle, view) = window_of("combine-start", &[], cx);
        cx.update(|cx| {
            test_support::install_mock(StateSummary::Idle, cx);
            if engine_failed {
                file_card_shown("errors.file.open", cx);
            }
            combine(Vec::new(), cx);
        });
        view.run_until_parked();
        assert_eq!(cx.read(test_support::launched), !engine_failed);
    }
}

/// A file can still be opening, and a restored window can be minimised. The user
/// who quits then has seen an app that works. No other end shows that.
#[gpui::test]
fn only_the_readers_quit_stands_in_for_a_usable_page(cx: &mut gpui::TestAppContext) {
    use crate::{
        application::{
            shutdown,
            update::{StateSummary, test_support},
        },
        jobs::shutdown::Reason,
    };
    // The last window closed, or `Some`: a quit with open windows.
    let launched = |finish_quit, reason, cx: &mut gpui::TestAppContext| {
        cx.update(|cx| {
            assert!(!test_support::launched(cx));
            let until = std::time::Instant::now() + Duration::from_secs(60);
            shutdown::leave(finish_quit, move || reason, until, || {}, cx);
        });
        cx.run_until_parked();
        cx.read(test_support::launched)
    };
    // Before any window there is nothing to judge by.
    crate::engine::ANSWERED_HERE.set(true);
    cx.update(|cx| {
        test_support::install_mock(StateSummary::Idle, cx);
        test_support::confirm_by_quit(cx);
        assert!(!test_support::launched(cx));
    });
    let (root, _handle, mut view) = window_of("quit-start", &[], cx);
    let paint = |view: &mut gpui::VisualTestContext| {
        view.update(|window, cx| {
            test_support::install_mock(StateSummary::Idle, cx);
            window.refresh();
            window.draw(cx).clear(cx);
        });
    };

    for reason in [
        Reason::SystemShutdown,
        Reason::RecoveryRelaunch,
        Reason::Fatal,
    ] {
        paint(&mut view);
        assert!(!launched(None, reason, cx), "{reason:?}");
    }
    // The system ends the session while a quit still waits for its last write.
    paint(&mut view);
    let now = std::rc::Rc::new(std::cell::Cell::new(Reason::Graceful));
    let reason = now.clone();
    let until = std::time::Instant::now() + Duration::from_secs(60);
    cx.update(|cx| shutdown::leave(None, move || reason.get(), until, || {}, cx));
    now.set(Reason::SystemShutdown);
    cx.run_until_parked();
    assert!(
        !cx.read(test_support::launched),
        "system end after the exit"
    );
    // A log-off on the Mac takes the reader's way, unless a prompt called it off.
    paint(&mut view);
    shutdown::test_support::log_off();
    assert!(!launched(None, Reason::Graceful, cx), "log-off");
    shutdown::quit_cancelled();

    crate::engine::ANSWERED_HERE.set(false);
    paint(&mut view);
    assert!(!launched(None, Reason::Graceful, cx), "no engine");
    crate::engine::ANSWERED_HERE.set(true);

    // The work did not reach the disk: the reader quits anyway, or the last write fails.
    paint(&mut view);
    assert!(
        !launched(Some(false), Reason::Graceful, cx),
        "accepted loss"
    );
    paint(&mut view);
    let checkpoints = Checkpoints::new(Store::open(&root.join("failing-store")).unwrap());
    let writer = Writer {
        sender: mpsc::channel().0,
        ledger: Ledger::new(checkpoints),
    };
    let before = cx.update(|cx| cx.global_mut::<Session>().writer.replace(writer));
    assert!(!launched(None, Reason::Graceful, cx), "failed write");
    cx.update(|cx| cx.global_mut::<Session>().writer = before);

    // Traces that hang use up the time of the end. The start was confirmed before.
    for finish_quit in [None, Some(true)] {
        paint(&mut view);
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (confirmed, at_traces) = (asked.clone(), asked);
        let (saw, seen) = std::sync::mpsc::channel();
        let (go_on, hanging) = std::sync::mpsc::channel::<()>();
        let reason = move || {
            confirmed.store(true, std::sync::atomic::Ordering::SeqCst);
            Reason::Graceful
        };
        let traces = move || {
            let _ = saw.send(at_traces.load(std::sync::atomic::Ordering::SeqCst));
            let _ = hanging.recv();
        };
        // The end waits a moment for them, so they surely look before it goes on.
        let until = std::time::Instant::now() + Duration::from_secs(60);
        cx.update(|cx| shutdown::leave(finish_quit, reason, until, traces, cx));
        cx.run_until_parked();
        assert!(
            seen.recv_timeout(Duration::from_secs(20)).unwrap(),
            "{finish_quit:?}: the traces came first"
        );
        assert!(cx.read(test_support::launched), "{finish_quit:?}");
        drop(go_on);
    }

    paint(&mut view);
    assert!(launched(None, Reason::Graceful, cx), "last window closed");
    paint(&mut view);
    assert!(launched(Some(true), Reason::Graceful, cx), "quit");
}

#[gpui::test]
fn a_painted_password_question_is_a_usable_start(cx: &mut gpui::TestAppContext) {
    use crate::application::update::{StateSummary, test_support};
    let (root, handle, mut view) = window_of("password-start", &[], cx);
    let viewer = gpui::TestAppContext::read(&view, |cx| {
        handle.read(cx).unwrap().agent_tabs().1[0].3.clone()
    });
    view.update(|window, cx| {
        test_support::install_mock(StateSummary::Idle, cx);
        viewer.update(cx, |viewer, cx| {
            viewer.show_password_for_test(root.join("locked.pdf"), false, window, cx);
        });
        assert!(!test_support::launched(cx));
    });
    view.run_until_parked();
    assert!(cx.read(test_support::launched));
}

fn wait_for_open(view: &mut gpui::VisualTestContext, seen: &mut u64) {
    // The probe runs on its own thread.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        view.run_until_parked();
        if view.update(|_, cx| crate::application::pending(cx)) == 0 {
            return;
        }
        assert!(
            view.update(|_, cx| { crate::application::wait_probe_for_test(cx, seen, deadline) }),
            "open results were never presented"
        );
    }
}

#[gpui::test]
fn open_failure_messages_follow_each_file_across_retry_and_tab_reuse(
    cx: &mut gpui::TestAppContext,
) {
    let (root, handle, mut view) = window_of("open-failure-messages", &[], cx);
    cx.executor().allow_parking();
    let first = root.join("first.pdf");
    let second = root.join("second.pdf");
    let good = root.join("good.pdf");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let seed_pdf = |path: &std::path::Path, cx: &mut App| {
        std::fs::write(path, b"%PDF-1.4\n").unwrap();
        cx.global::<Session>()
            .readers
            .inert_pdf(path.to_owned(), page)
    };
    let good_reader = view.update(|_, cx| seed_pdf(&good, cx));
    let toasts = cx.read(|cx| handle.read(cx).unwrap().toasts());
    let mut seen = view.update(|_, cx| crate::application::probe_seq_for_test(cx));
    view.update(|_, cx| {
        crate::application::present_for_test(cx);
        crate::application::submit(vec![first.clone(), second.clone()], cx);
    });
    wait_for_open(&mut view, &mut seen);
    let retry = view.update(|_, cx| {
        let host = toasts.read(cx);
        assert_eq!(host.dismissible_count(), 2);
        let ids = host.ids();
        for (id, name) in ids.iter().zip(["first.pdf", "second.pdf"]) {
            let item = host.item_for_test(id).unwrap();
            assert_eq!(item.title.as_ref(), "Could not open the file");
            assert!(item.description.as_ref().unwrap().contains(name));
            assert!(item.details.is_some());
        }
        host.item_for_test(&ids[0]).unwrap().actions[0]
            .on_click
            .clone()
    });

    // A repeat failure updates its card. A good file reuses the only tab.
    view.update(|_, cx| crate::application::submit(vec![second.clone(), good.clone()], cx));
    wait_for_open(&mut view, &mut seen);
    cx.read(|cx| {
        assert_eq!(toasts.read(cx).dismissible_count(), 2);
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 1);
        assert!(tabs[0].3.read(cx).opened_ok());
    });

    // Make only the first file readable, then use its original Retry action.
    let first_reader = view.update(|window, cx| {
        let reader = seed_pdf(&first, cx);
        retry(window, cx);
        reader
    });
    wait_for_open(&mut view, &mut seen);
    cx.read(|cx| {
        let host = toasts.read(cx);
        assert_eq!(host.dismissible_count(), 1);
        let ids = host.ids();
        let item = host.item_for_test(&ids[0]).unwrap();
        assert!(item.description.as_ref().unwrap().contains("second.pdf"));
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 2);
    });
    view.update(|window, cx| {
        toasts.update(cx, |host, cx| assert_eq!(host.dismiss_all(window, cx), 1));
        assert!(toasts.read(cx).is_empty());
    });
    drop((good_reader, first_reader));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn opening_in_a_new_tab_keeps_the_view_it_came_from(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("new-tab-open", &["one.pdf"], cx);
    let viewer = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    view.dispatch_action(crate::shell::commands::NewTab);
    view.run_until_parked();
    let start = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[1].0.clone())
        .unwrap();
    // A second view of this document.
    view.update(|_, cx| {
        viewer.update(cx, |viewer, cx| {
            let seed = viewer.linked_seed(cx).unwrap();
            cx.emit(crate::viewport::TabEvent::OpenView {
                document: seed.shared,
                path: None,
                view: Box::new(seed.view.unwrap()),
            });
        })
    });
    view.run_until_parked();
    // A document asked into a new tab leaves an empty tab in front as it is, whether it opens
    // directly or through a working copy (a password question, a repair).
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&start, window, cx)
        })
        .unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    gpui::TestAppContext::update(&view, |cx| {
        let path = root.join("two.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let opened = cx.global::<Session>().readers.inert_pdf(path, page);
        crate::workspace::session::present(opened, true, cx);
    });
    view.run_until_parked();
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&start, window, cx)
        })
        .unwrap();
    gpui::TestAppContext::update(&view, |cx| {
        let path = root.join("locked.pdf");
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        crate::workspace::session::open_prepared(path, None, true, cx);
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 5, "a prepared open starts in a separate tab");
        assert!(tabs.iter().any(|tab| tab.0 == &start));
    });
    view.run_until_parked();
    handle
        .update(&mut view, |w, _, cx| {
            let tabs = w.agent_tabs().1;
            assert_eq!(tabs.len(), 4, "a failed prepared open leaves no tab");
            assert!(tabs.iter().any(|tab| tab.0 == &start));
            assert!(tabs.iter().all(|tab| tab.1 == tabs[0].1));
            assert_eq!(w.toasts().read(cx).dismissible_count(), 1);
        })
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn the_shown_tab_stays_in_view_when_cycled_to_or_the_window_narrows(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("tab-strip-into-view");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        let seeds: Vec<_> = (1..=8)
            .map(|i| {
                let path = root.join(format!("Document-{i:02}.pdf"));
                std::fs::write(&path, b"%PDF-1.4\n").unwrap();
                Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path, page)))
            })
            .collect();
        window::open(options, seeds, None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();

    let settle = |view: &mut gpui::VisualTestContext| {
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.run_until_parked();
    };
    let assert_shown_in_view = |view: &mut gpui::VisualTestContext, step: &str| {
        let (tab, pane) = handle
            .update(view, |w, _, _| {
                let (active, tabs) = w.agent_tabs();
                let active = active.unwrap().clone();
                let pane = tabs.iter().find(|tab| *tab.0 == active).unwrap().1.clone();
                (active, pane)
            })
            .unwrap();
        let tab = view
            .debug_bounds(Box::leak(format!("tab-{tab}").into_boxed_str()))
            .unwrap();
        let list = view
            .debug_bounds(Box::leak(format!("tab-list-{pane}").into_boxed_str()))
            .unwrap();
        assert!(
            tab.left() >= list.left() - gpui::px(1.) && tab.right() <= list.right() + gpui::px(1.),
            "{step}: shown tab {tab:?} is outside the strip {list:?}"
        );
    };

    let last = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[7].0.clone())
        .unwrap();
    handle
        .update(&mut view, |w, window, cx| w.activate_tab(&last, window, cx))
        .unwrap();
    settle(&mut view);
    view.simulate_resize(gpui::size(gpui::px(480.), gpui::px(600.)));
    settle(&mut view);
    assert_shown_in_view(&mut view, "narrowed");

    for step in 0..8 {
        view.dispatch_action(crate::shell::commands::NextTab);
        settle(&mut view);
        assert_shown_in_view(&mut view, &format!("ctrl-tab {step}"));
    }

    // A wheel over the strip stays where the user put it, fractions of a pixel included, and
    // choosing the shown tab again brings it back.
    let (shown, pane) = handle
        .update(&mut view, |w, _, _| {
            let (active, tabs) = w.agent_tabs();
            (active.unwrap().clone(), tabs[0].1.clone())
        })
        .unwrap();
    let shown_name: &'static str = Box::leak(format!("tab-{shown}").into_boxed_str());
    let position = view.debug_bounds(shown_name).unwrap().center();
    for delta in [2000., -0.3, -0.3, -0.3] {
        view.simulate_event(gpui::ScrollEvent {
            position: if delta > 0. {
                position
            } else {
                gpui::point(gpui::px(100.), position.y)
            },
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(delta), gpui::px(0.))),
            ..Default::default()
        });
        settle(&mut view);
    }
    let tab = view.debug_bounds(shown_name).unwrap();
    let list = view
        .debug_bounds(Box::leak(format!("tab-list-{pane}").into_boxed_str()))
        .unwrap();
    assert!(
        tab.left() >= list.right(),
        "a hand scroll must stay where it was put: {tab:?}"
    );
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&shown, window, cx)
        })
        .unwrap();
    settle(&mut view);
    assert_shown_in_view(&mut view, "chosen again");

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn tab_strip_wheel_scrolls_overflowing_tabs(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("tab-strip-wheel");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        let seeds: Vec<_> = (1..=16)
            .map(|i| {
                let path = root.join(format!("Document-{i:02}.pdf"));
                std::fs::write(&path, b"%PDF-1.4\n").unwrap();
                Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path, page)))
            })
            .collect();
        window::open(options, seeds, None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();

    // The shown tab is the last one, so the strip opens scrolled to its end.
    let (pane_id, shown_tab) = handle
        .update(&mut view, |w, _, _| {
            let last = &w.agent_tabs().1[15];
            (last.1.clone(), last.0.clone())
        })
        .unwrap();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (before_x, max_x) = view.read(|cx| {
        handle
            .read(cx)
            .unwrap()
            .tab_scroll_offset_for_test(&pane_id)
            .unwrap()
    });
    assert!(
        max_x > gpui::px(0.),
        "16 tabs must overflow a 900 px strip (max_x={max_x:?})"
    );
    let tab_pt = view
        .debug_bounds(Box::leak(format!("tab-{shown_tab}").into_boxed_str()))
        .unwrap()
        .center();
    view.simulate_event(gpui::ScrollEvent {
        position: tab_pt,
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(120.))),
        modifiers: gpui::Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::default(),
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (after_x, _) = view.read(|cx| {
        handle
            .read(cx)
            .unwrap()
            .tab_scroll_offset_for_test(&pane_id)
            .unwrap()
    });
    assert!(
        after_x > before_x,
        "vertical wheel over overflowing tab must scroll the strip back (before={before_x:?}, after={after_x:?})"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// A window with an unsaved board that a whiteboard root of `root` created.
fn open_unsaved_board(
    root: &Path,
    cx: &mut gpui::TestAppContext,
) -> (Entity<SharedDocument>, Entity<crate::viewport::Viewer>) {
    let path = crate::whiteboard::create_whiteboard_file(root).unwrap();
    let page = crate::layout::PageBox {
        view_box: [
            0.,
            0.,
            crate::whiteboard::A4_PORTRAIT_WIDTH as f64,
            crate::whiteboard::A4_PORTRAIT_HEIGHT as f64,
        ],
        rotation: 0,
        user_unit: 1.,
    };
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![page]);
        let revision = crate::engine::file_revision(&path).unwrap();
        // Keep the store unbound (`None`) so SaveTicket deterministically fails
        // in part 1 without invoking any prebuilt `evb-engine` on the host.
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let mut draft =
            crate::pilot_edit::NoteDraft::sticky(0, page, [100., 200.], "#ffd400").unwrap();
        draft.text = "Whiteboard quit note".into();
        edits.accept_sticky(draft).unwrap();
        assert!(edits.dirty());
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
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
    (shared, viewer)
}

/// A36.01: a file with a board's folder and name that the app did not make closes like any other.
#[gpui::test]
fn a_file_that_only_looks_like_a_whiteboard_asks_before_it_is_saved(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("whiteboard-lookalike");
    let (shared, viewer) = open_unsaved_board(&root.join("elsewhere"), cx);
    cx.update(|cx| cx.global_mut::<Session>().profile = Some(root.join("profile")));
    cx.update(quit);
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(viewer.read(cx).dialog_kind(), Some("confirm-close"));
        assert!(shared.read(cx).dirty());
    });
    std::fs::remove_dir_all(root).unwrap();
}

/// R02.3 / ED-34: Quitting with an unsaved whiteboard auto-saves it without a
/// close prompt and finishes quitting (closing all workspace windows) once the
/// save completes, rather than staying open.
#[gpui::test]
fn r02_3_quit_with_unsaved_whiteboard_saves_and_finishes_quitting(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("r02-3-whiteboard-quit");
    let (shared, viewer) = open_unsaved_board(&root, cx);
    cx.update(|cx| cx.global_mut::<Session>().profile = Some(root.clone()));

    // A running OCR ends with the document, so the whiteboard asks like any other one.
    use crate::ocr::{run::Phase, session::Status};
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    let read_text = |status, cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| {
            shared.update(cx, |doc, cx| {
                doc.ocr.status = status;
                cx.notify();
            });
        });
        cx.run_until_parked();
    };
    let reading = Phase::Processing { done: 1, total: 5 };
    read_text(Status::Running(reading), &mut view);
    view.update(|_, cx| quit(cx));
    view.run_until_parked();
    assert_eq!(
        view.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close"),
        "a whiteboard with a running job must ask"
    );
    assert!(!view.read(|cx| shared.read(cx).saving));
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    assert!(!view.read(is_quitting));
    assert!(view.read(|cx| shared.read(cx).dirty()));
    read_text(Status::Idle, &mut view);

    // Merely opening and cancelling a picker is not a failed copy.
    view.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-shift-s"
    } else {
        "ctrl-shift-s"
    });
    view.run_until_parked();
    assert!(view.did_prompt_for_new_path());
    view.simulate_new_path_selection(|_| None);
    view.run_until_parked();

    // Start Quit while the whiteboard has unsaved edits: must auto-save without
    // showing ConfirmClose and keep Session.quitting armed until save settles.
    cx.update(quit);
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        None,
        "whiteboard auto-save on quit must not show ConfirmClose"
    );
    assert!(
        cx.read(is_quitting),
        "R02.3: Session.quitting must stay armed while whiteboard save is in flight"
    );

    // 1. Let the unbound-store SaveTicket fail naturally: quit cancels cleanly,
    //    the window stays open, and the edits stay dirty.
    cx.run_until_parked();
    assert!(
        !cx.read(is_quitting),
        "failed whiteboard save must cancel quit"
    );
    assert_eq!(
        cx.read(|cx| workspaces(cx).len()),
        1,
        "window must remain open after failed save"
    );
    assert!(cx.read(|cx| shared.read(cx).dirty()));

    // 2. Retry Quit with a controlled successful publish: quit finishes and closes the workspace.
    cx.update(|cx| {
        shared.update(cx, |doc, _| {
            doc.edits
                .as_mut()
                .expect("whiteboard edits")
                .set_fake_publish_for_test();
        });
    });
    cx.update(quit);
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        None,
        "whiteboard retry auto-save on quit must not show ConfirmClose"
    );
    assert!(
        cx.read(is_quitting),
        "R02.3: Session.quitting must stay armed on retry while whiteboard save runs"
    );
    cx.run_until_parked();
    assert!(
        !cx.read(|cx| shared.read(cx).dirty()),
        "R02.3: whiteboard save must clear dirty state before finishing quit"
    );
    assert!(
        cx.read(|cx| workspaces(cx).is_empty()),
        "R02.3: quitting with an unsaved whiteboard must close the workspace after saving"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn hidden_tab_does_not_report_stall_when_settings_opens_or_tab_is_backgrounded(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("hidden-tab-stall");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("sample.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        let seed = Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path, page)));
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();

    let (pdf_tab, pdf_viewer) = handle
        .update(&mut view, |w, _, _| {
            let first = &w.agent_tabs().1[0];
            (first.0.clone(), first.3.clone())
        })
        .unwrap();

    // The PDF tab starts visible and at rest.
    view.update(|_, cx| {
        pdf_viewer.update(cx, |v, _| v.set_rested_for_test(true));
    });

    // Opening Settings from the active PDF tab (as AppKit Cmd+, / menu bar does)
    // opens a separate Settings tab and backgrounds the PDF tab.
    view.update(|window, cx| {
        pdf_viewer.update(cx, |v, cx| {
            v.run_action(
                crate::shell::commands::Action::Reader(crate::shell::catalog::Command::Settings),
                crate::shell::commands::Origin::Platform,
                window,
                cx,
            );
        });
    });
    view.run_until_parked();

    let (active_tab, settings_viewer, tab_count) = handle
        .update(&mut view, |w, _, _| {
            let (active, tabs) = w.agent_tabs();
            let active_id = active.cloned();
            let settings_v = active_id
                .as_deref()
                .and_then(|id| tabs.iter().find(|t| t.0 == id).map(|t| t.3.clone()));
            (active_id, settings_v, tabs.len())
        })
        .unwrap();
    assert_eq!(tab_count, 2, "Settings must open in a separate tab");
    assert_ne!(
        active_tab.as_deref(),
        Some(pdf_tab.as_str()),
        "Settings tab must become active, hiding the PDF tab"
    );

    // 1. Opening Settings must not clear `rested` on the untouched PDF tab.
    let rested_after_settings = view.read(|cx| pdf_viewer.read(cx).rested_for_test());
    assert!(
        rested_after_settings,
        "workspace-forwarded Settings command must not mark the PDF tab unrested"
    );

    // 2. Even if a hidden tab IS unrested (e.g. switched away before rest or
    //    `release_if_hidden` cleared `rested`), it must never report a stall
    //    after >4 seconds in the background.
    view.update(|_, cx| {
        pdf_viewer.update(cx, |v, _| {
            v.set_rested_for_test(false);
            v.backdate_last_input_for_test(std::time::Duration::from_secs(6));
        });
    });
    let hidden_stall = view.read(|cx| {
        pdf_viewer
            .read(cx)
            .should_log_stall(std::time::Instant::now())
    });
    assert!(
        !hidden_stall,
        "a hidden background tab cannot render and must never emit a stall event"
    );

    // 3. Returning to the PDF tab resets its stall budget; after >4s visible and
    //    still unrested, a genuinely stuck visible tab DOES still report a stall.
    let settings_viewer = settings_viewer.expect("settings viewer");
    view.update(|window, cx| {
        settings_viewer.update(cx, |v, cx| {
            v.run_action(
                crate::shell::commands::Action::Close,
                crate::shell::commands::Origin::Platform,
                window,
                cx,
            );
        });
    });
    view.run_until_parked();
    let immediate_stall = view.read(|cx| {
        pdf_viewer
            .read(cx)
            .should_log_stall(std::time::Instant::now())
    });
    assert!(
        !immediate_stall,
        "returning from a hidden tab must start a fresh stall window instead of stalling immediately"
    );
    view.update(|_, cx| {
        pdf_viewer.update(cx, |v, _| {
            v.backdate_last_input_for_test(std::time::Duration::from_secs(6));
        });
    });
    let visible_stall = view.read(|cx| {
        pdf_viewer
            .read(cx)
            .should_log_stall(std::time::Instant::now())
    });
    assert!(
        visible_stall,
        "a genuinely stuck visible document tab must still emit a stall event after 4 seconds"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn about_opens_settings_at_about_beside_a_document(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("help-about");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("open.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![page; 2]);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();

    let handle = cx.read(|cx| workspaces(cx)[0]);
    // A menu entry's action arrives while its window is being updated.
    handle.update(cx, |_, _, cx| show_about(cx)).unwrap();
    cx.run_until_parked();

    handle
        .update(cx, |workspace, _, cx| {
            let (active, tabs) = workspace.agent_tabs();
            assert_eq!(tabs.len(), 2, "the document tab stays");
            let active = active.unwrap();
            let viewer = tabs.into_iter().find(|(id, ..)| *id == active).unwrap().3;
            assert!(viewer.read(cx).is_settings_page());
        })
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

/// The tab Back leads to may have moved to another window, or be closed, while the page was open.
#[gpui::test]
fn back_from_acknowledgements_finds_a_tab_that_moved_or_stays_in_settings(
    cx: &mut gpui::TestAppContext,
) {
    let names = ["alpha.pdf", "beta.pdf", "gamma.pdf"];
    let (root, handle, mut view) = window_of("acknowledgements-moved", &names, cx);
    view.simulate_accessibility_activation();
    let tabs: Vec<String> = handle
        .update(&mut view, |w, _, _| {
            w.agent_tabs().1.iter().map(|tab| tab.0.clone()).collect()
        })
        .unwrap();
    let open_from = |tab: &String, view: &mut gpui::VisualTestContext| {
        handle
            .update(view, |w, window, cx| {
                w.activate_tab(tab, window, cx);
                w.show_acknowledgements(window, cx);
            })
            .unwrap();
        view.run_until_parked();
    };
    let back = |view: &mut gpui::VisualTestContext| {
        view.update(|window, cx| window.draw(cx).clear(cx));
        let label = view.update(|window, _| {
            let tree: Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            let nodes = tree["nodes"].as_object().unwrap().clone();
            nodes
                .values()
                .filter_map(|node| node["aria"]["label"].as_str())
                .find(|label| label.starts_with("Back to"))
                .map(str::to_owned)
        });
        let button = view.debug_bounds("settings-about-back").expect("Back");
        view.simulate_click(button.center(), gpui::Modifiers::none());
        view.run_until_parked();
        label.expect("a label")
    };
    let transfer = |tab: &String, target: window::Target, view: &mut gpui::VisualTestContext| {
        handle
            .update(view, |w, window, cx| w.transfer(tab, target, window, cx))
            .unwrap();
        view.run_until_parked();
    };

    // Beta moves to a window of its own, then alpha joins it and covers it.
    open_from(&tabs[1], &mut view);
    transfer(&tabs[1], window::Target::NewWindow, &mut view);
    let other = view
        .read(workspaces)
        .into_iter()
        .find(|window| *window != handle)
        .expect("a second window");
    transfer(&tabs[0], window::Target::Window(other), &mut view);
    assert_eq!(shown(other, &mut view).0.as_ref(), Some(&tabs[0]));
    assert_eq!(shown(handle, &mut view).1, 2, "gamma and the page");
    let label = back(&mut view);
    assert!(label.contains("beta.pdf"), "{label}");
    assert_eq!(shown(other, &mut view).0.as_ref(), Some(&tabs[1]));
    assert_eq!(shown(handle, &mut view), (Some(tabs[2].clone()), 1));

    // Gamma closes: the button says Settings, and those are what it leads to.
    open_from(&tabs[2], &mut view);
    handle
        .update(&mut view, |w, window, cx| {
            w.close_tab(&tabs[2], window, cx);
        })
        .unwrap();
    view.run_until_parked();
    assert_eq!(back(&mut view), "Back to Settings");
    let (settings, about) = handle
        .update(&mut view, |w, _, cx| {
            let viewer = w.active_viewer().unwrap().read(cx);
            (viewer.is_settings_page(), viewer.about_shown())
        })
        .unwrap();
    assert_eq!((settings, about), (true, false));
    std::fs::remove_dir_all(root).unwrap();
}

/// Help > Acknowledgements opens that page itself, and its Back button names the page the user came
/// from and leads there.
#[gpui::test]
fn acknowledgements_open_directly_and_back_leads_where_the_user_was(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("acknowledgements", &["alpha.pdf", "beta.pdf"], cx);
    let state = |view: &mut gpui::VisualTestContext| {
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        let (title, tabs, settings, about) = handle
            .update(view, |workspace, _, cx| {
                let viewer = workspace.active_viewer().unwrap().read(cx);
                (
                    viewer.shown_title(cx),
                    workspace.agent_tabs().1.len(),
                    viewer.is_settings_page(),
                    viewer.about_shown(),
                )
            })
            .unwrap();
        (title, tabs, settings, about)
    };
    let back_label = |view: &mut gpui::VisualTestContext| {
        view.update(|window, _| {
            let tree: Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            let nodes = tree["nodes"].as_object().unwrap().clone();
            nodes
                .values()
                .filter_map(|node| node["aria"]["label"].as_str())
                .find(|label| label.starts_with("Back to"))
                .map(str::to_owned)
        })
    };
    let press_back = |view: &mut gpui::VisualTestContext| {
        let back = view.debug_bounds("settings-about-back").expect("Back");
        view.simulate_click(back.center(), gpui::Modifiers::none());
    };
    view.simulate_accessibility_activation();
    let (before, ..) = state(&mut view);

    // From a document: the settings tab opened for the page goes with it.
    view.update(|_, cx| cx.dispatch_action(&crate::shell::commands::Acknowledgements));
    let (_, tabs, _, about) = state(&mut view);
    assert_eq!((tabs, about), (3, true));
    let label = back_label(&mut view).expect("a label");
    assert!(label.contains(&before), "{label}");
    // Asked again, it still knows where the user was.
    view.update(|_, cx| super::show_acknowledgements(cx));
    assert_eq!(back_label(&mut view), Some(label));
    press_back(&mut view);
    assert_eq!(state(&mut view), (before.clone(), 2, false, false));

    // Escape takes the same route as Back.
    view.update(|_, cx| super::show_acknowledgements(cx));
    assert!(state(&mut view).3);
    view.simulate_keystrokes("escape");
    assert_eq!(state(&mut view), (before.clone(), 2, false, false));

    // From the settings: back to them.
    view.update(|_, cx| {
        run_in_window(
            crate::shell::commands::Action::Reader(crate::shell::catalog::Command::Settings),
            cx,
        )
    });
    let (_, tabs, settings, _) = state(&mut view);
    assert_eq!((tabs, settings), (3, true));
    view.update(|_, cx| super::show_acknowledgements(cx));
    assert!(state(&mut view).3);
    assert_eq!(back_label(&mut view).as_deref(), Some("Back to Settings"));
    press_back(&mut view);
    let (_, tabs, settings, about) = state(&mut view);
    assert_eq!((tabs, settings, about), (3, true, false));

    // Keyboard Shortcuts replaces Acknowledgements in the same settings tab.
    view.update(|_, cx| super::show_acknowledgements(cx));
    assert!(state(&mut view).3);
    view.update(|_, cx| super::show_shortcuts(cx));
    let (_, tabs, settings, about) = state(&mut view);
    assert_eq!((tabs, settings, about), (3, true, false));
    assert!(view.debug_bounds("settings-shortcuts-content").is_some());

    // From a document while a settings tab is open elsewhere: that tab stays.
    handle
        .update(&mut view, |workspace, window, cx| {
            let tab = workspace.agent_tabs().1[0].0.clone();
            workspace.activate_tab(&tab, window, cx);
        })
        .unwrap();
    let (first, ..) = state(&mut view);
    view.update(|_, cx| super::show_acknowledgements(cx));
    assert!(state(&mut view).3);
    press_back(&mut view);
    assert_eq!(state(&mut view), (first, 3, false, false));

    // From the Start page: back to it, in the same tab.
    view.update(|_, cx| run_in_window(crate::shell::commands::Action::NewTab, cx));
    let (_, tabs, ..) = state(&mut view);
    handle
        .update(&mut view, |workspace, window, cx| {
            // Without another settings tab the page opens in this one.
            let viewer = workspace.agent_tabs().1;
            let settings = viewer.iter().find(|(.., v)| v.read(cx).is_settings_page());
            let id = settings.unwrap().0.clone();
            workspace.close_tab(&id, window, cx);
        })
        .unwrap();
    assert_eq!(state(&mut view).1, tabs - 1);
    view.update(|_, cx| super::show_acknowledgements(cx));
    let (_, now, _, about) = state(&mut view);
    assert_eq!((now, about), (tabs - 1, true));
    assert_eq!(back_label(&mut view).as_deref(), Some("Back to Start"));
    press_back(&mut view);
    let (title, now, settings, _) = state(&mut view);
    assert_eq!((title.as_str(), now, settings), ("", tabs - 1, false));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn help_opens_the_guide_the_report_form_and_the_shortcut_list(cx: &mut gpui::TestAppContext) {
    use crate::shell::commands::{Guide, KeyboardShortcuts, ReportProblem};

    cx.update(|cx| {
        let options = test_session(cx);
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_resize(gpui::size(gpui::px(1024.), gpui::px(700.)));
    view.update(|window, _| window.activate_window());
    view.run_until_parked();

    for (index, url) in [
        (0, "https://evb-viewer.com/docs".to_owned()),
        (
            1,
            format!(
                "https://evb-viewer.com/{}/docs",
                crate::shell::catalog::LANGUAGES[1].0
            ),
        ),
    ] {
        view.update(|window, cx| {
            cx.global_mut::<Settings>().active.strings = crate::shell::catalog::Strings::new(index);
            window.dispatch_action(Box::new(Guide), cx);
        });
        view.run_until_parked();
        assert_eq!(view.opened_url(), Some(url));
    }
    view.update(|window, cx| window.dispatch_action(Box::new(ReportProblem), cx));
    view.run_until_parked();
    assert_eq!(
        view.opened_url().as_deref(),
        Some("https://github.com/evb0110/evb-viewer/issues/new?template=bug_report.yml")
    );

    view.update(|window, cx| window.dispatch_action(Box::new(KeyboardShortcuts), cx));
    for _ in 0..2 {
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
    }
    let grid = view.debug_bounds("settings-grid").unwrap();
    let heading = view
        .debug_bounds("settings-shortcuts-disclosure-trigger")
        .expect("Keyboard Shortcuts heading");
    assert!(
        heading.top() >= grid.top() && heading.top() < grid.top() + gpui::px(80.),
        "{heading:?} starts {grid:?}"
    );
    assert!(view.debug_bounds("settings-shortcuts-content").is_some());
}

#[gpui::test]
fn every_app_menu_item_and_app_level_action_leaves_no_menu_open(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("app-menu-close-all");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("doc.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![page; 2]);
        window::open(
            options,
            vec![Seed::blank(), Seed::opened(Ok(opened))],
            None,
            cx,
        );
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, cx| {
        window.activate_window();
        window.draw(cx).clear(cx);
    });
    view.run_until_parked();

    let assert_no_menu_open = |context: &str, view: &mut gpui::VisualTestContext| {
        let (any_tab_open, global_open) = handle
            .update(view, |workspace, _, cx| {
                let any_tab = workspace
                    .agent_tabs()
                    .1
                    .iter()
                    .any(|(_, _, _, v)| v.read(cx).menu_open(cx));
                (any_tab, crate::ui::menu::any_open(cx))
            })
            .unwrap();
        assert!(
            !any_tab_open && !global_open,
            "after {context}, no menu may remain open (tab_open={any_tab_open}, global_open={global_open})"
        );
    };

    // Real pointer clicks on Help > Acknowledgements (and About on non-macOS),
    // File > Settings, File > Combine Files, File > New Tab, Help > Keyboard Shortcuts,
    // plus View commands from an open PDF tab.
    let (start_tab, doc_tab) = handle
        .update(&mut view, |workspace, _, _| {
            let tabs = workspace.agent_tabs().1;
            (tabs[0].0.clone(), tabs[1].0.clone())
        })
        .unwrap();

    // 1. From Start, choose Acknowledgements on macOS or About on other platforms.
    handle
        .update(&mut view, |workspace, window, cx| {
            workspace.activate_tab(&start_tab, window, cx);
            let viewer = workspace.active_viewer().cloned().unwrap();
            viewer.update(cx, |v, cx| {
                v.app_menu_from(gpui::Bounds::default(), window, cx)
            });
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        view.read(crate::ui::menu::any_open),
        "app menu must be open before choosing an item"
    );
    view.simulate_keystrokes("up"); // Help (last top-level submenu)
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.simulate_keystrokes("right"); // enter Help submenu
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let about_label = if cfg!(target_os = "macos") {
        "menu-row-Acknowledgements"
    } else {
        "menu-row-About EVB Viewer"
    };
    let row = view
        .debug_bounds(about_label)
        .unwrap_or_else(|| panic!("{about_label} must exist in Help submenu"));
    view.simulate_click(row.center(), gpui::Modifiers::none());
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    if cfg!(target_os = "macos") {
        assert!(
            handle
                .update(&mut view, |w, _, cx| {
                    w.active_viewer().unwrap().read(cx).is_settings_page()
                })
                .unwrap(),
            "Help > Acknowledgements must open Settings on macOS"
        );
    } else {
        assert!(
            view.read(about_window).is_some(),
            "Help > About must open the small About window on Windows and Linux"
        );
        assert!(
            !handle
                .update(&mut view, |w, _, cx| {
                    w.active_viewer().unwrap().read(cx).is_settings_page()
                })
                .unwrap(),
            "Help > About must not switch the Start tab to Settings on Windows and Linux"
        );
        view.update(|_, cx| close_about_window(cx));
        view.run_until_parked();
    }
    assert_no_menu_open("Start > Help > About/Acknowledgements", &mut view);

    // 2. From PDF tab: test submenu items across File, View, Pages, Annotate, Scan & OCR, Help.
    let cases: &[(&str, usize, &str)] = &[
        ("Help > Acknowledgements", 1, "menu-row-Acknowledgements"),
        (
            "Help > Keyboard Shortcuts",
            1,
            "menu-row-Keyboard Shortcuts",
        ),
    ];
    for &(label, ups, selector) in cases {
        handle
            .update(&mut view, |workspace, window, cx| {
                workspace.activate_tab(&doc_tab, window, cx);
                let viewer = workspace.active_viewer().cloned().unwrap();
                viewer.update(cx, |v, cx| {
                    v.app_menu_from(gpui::Bounds::default(), window, cx)
                });
            })
            .unwrap();
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        for _ in 0..ups {
            view.simulate_keystrokes("up");
            view.run_until_parked();
            view.update(|window, cx| window.draw(cx).clear(cx));
        }
        view.simulate_keystrokes("right");
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = view
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} must be visible for {label}"));
        view.simulate_click(bounds.center(), gpui::Modifiers::none());
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        assert_no_menu_open(label, &mut view);
    }

    // 3. File (and macOS App) submenu items from PDF tab.
    let file_downs = if cfg!(target_os = "macos") { 2 } else { 1 };
    let settings_downs = 1; // App menu on macOS, File menu on Windows/Linux.
    for &(label, downs, selector) in &[
        (
            "File > Combine Files",
            file_downs,
            "menu-row-Combine Files to PDF...",
        ),
        ("File > New Tab", file_downs, "menu-row-New Tab"),
        ("Settings", settings_downs, "menu-row-Settings"),
    ] {
        handle
            .update(&mut view, |workspace, window, cx| {
                workspace.activate_tab(&doc_tab, window, cx);
                let viewer = workspace.active_viewer().cloned().unwrap();
                viewer.update(cx, |v, cx| {
                    v.app_menu_from(gpui::Bounds::default(), window, cx)
                });
            })
            .unwrap();
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        for _ in 0..downs {
            view.simulate_keystrokes("down");
            view.run_until_parked();
            view.update(|window, cx| window.draw(cx).clear(cx));
        }
        view.simulate_keystrokes("right");
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = view
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} must be visible for {label}"));
        view.simulate_click(bounds.center(), gpui::Modifiers::none());
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        assert_no_menu_open(label, &mut view);
    }

    // 4. App-level actions dispatched while an app menu is open (Preferences, CombineFiles,
    //    NewTab, About/show_about) must leave no menu open.
    for (name, run) in [
        (
            "app-level show_about",
            Box::new(|cx: &mut gpui::App| show_about(cx)) as Box<dyn FnOnce(&mut gpui::App)>,
        ),
        (
            "app-level Preferences",
            Box::new(|cx: &mut gpui::App| {
                run_in_window(
                    crate::shell::commands::Action::Reader(
                        crate::shell::catalog::Command::Settings,
                    ),
                    cx,
                )
            }),
        ),
        (
            "app-level CombineFiles",
            Box::new(|cx: &mut gpui::App| {
                run_in_window(crate::shell::commands::Action::CombineFiles, cx)
            }),
        ),
    ] {
        handle
            .update(&mut view, |workspace, window, cx| {
                workspace.activate_tab(&doc_tab, window, cx);
                let viewer = workspace.active_viewer().cloned().unwrap();
                viewer.update(cx, |v, cx| {
                    v.app_menu_from(gpui::Bounds::default(), window, cx)
                });
            })
            .unwrap();
        view.run_until_parked();
        view.update(|_, cx| run(cx));
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        assert_no_menu_open(name, &mut view);
    }

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn search_commands_opens_from_shortcut_and_help_menu_and_filters(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("search-commands");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("doc.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        crate::field::install(cx);
        crate::shell::commands::bind_keys(cx);
        let options = test_session(cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![page; 2]);
        window::open(
            options,
            vec![Seed::blank(), Seed::opened(Ok(opened))],
            None,
            cx,
        );
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, cx| {
        window.activate_window();
        window.draw(cx).clear(cx);
    });
    view.run_until_parked();

    let (start_tab, doc_tab) = handle
        .update(&mut view, |workspace, _, _| {
            let tabs = workspace.agent_tabs().1;
            (tabs[0].0.clone(), tabs[1].0.clone())
        })
        .unwrap();

    let shortcut = if cfg!(target_os = "macos") {
        "cmd-shift-p"
    } else {
        "ctrl-shift-p"
    };

    // 1. Shortcut opens command search on a PDF tab, focuses search, and runs a filtered command.
    handle
        .update(&mut view, |workspace, window, cx| {
            workspace.activate_tab(&doc_tab, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let before_continuous = handle
        .update(&mut view, |w, window, cx| {
            w.active_viewer()
                .unwrap()
                .read(cx)
                .menu_focus(window, cx)
                .0
                .continuous
        })
        .unwrap();
    view.simulate_keystrokes(shortcut);
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        handle
            .update(&mut view, |w, _, cx| {
                w.active_viewer()
                    .unwrap()
                    .read(cx)
                    .menu_opened_by("menu", cx)
            })
            .unwrap(),
        "{shortcut} must open command search on a PDF tab"
    );
    view.simulate_input("Continuous Scroll");
    view.run_until_parked();
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert_ne!(
        handle
            .update(&mut view, |w, window, cx| {
                w.active_viewer()
                    .unwrap()
                    .read(cx)
                    .menu_focus(window, cx)
                    .0
                    .continuous
            })
            .unwrap(),
        before_continuous,
        "typing and pressing Enter in command search must run the matched command"
    );

    // 2. Shortcut also works on the Start tab and toggles closed on a second press.
    handle
        .update(&mut view, |workspace, window, cx| {
            workspace.activate_tab(&start_tab, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.simulate_keystrokes(shortcut);
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        handle
            .update(&mut view, |w, _, cx| {
                w.active_viewer()
                    .unwrap()
                    .read(cx)
                    .menu_opened_by("menu", cx)
            })
            .unwrap(),
        "{shortcut} must open command search on the Start tab"
    );
    view.simulate_keystrokes(shortcut);
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        !handle
            .update(&mut view, |w, _, cx| {
                w.active_viewer().unwrap().read(cx).menu_open(cx)
            })
            .unwrap(),
        "pressing {shortcut} again must close command search"
    );

    // 3. Help > Search Commands… in the app menu opens command search cleanly without re-entrancy.
    handle
        .update(&mut view, |workspace, window, cx| {
            workspace.activate_tab(&doc_tab, window, cx);
            let viewer = workspace.active_viewer().cloned().unwrap();
            viewer.update(cx, |v, cx| {
                v.app_menu_from(gpui::Bounds::default(), window, cx)
            });
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.simulate_keystrokes("up"); // Help submenu
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.simulate_keystrokes("right"); // enter Help submenu
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let row = view
        .debug_bounds("menu-row-Search Commands…")
        .expect("Search Commands… must appear in Help submenu");
    view.simulate_click(row.center(), gpui::Modifiers::none());
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        handle
            .update(&mut view, |w, _, cx| {
                w.active_viewer()
                    .unwrap()
                    .read(cx)
                    .menu_opened_by("menu", cx)
            })
            .unwrap(),
        "clicking Help > Search Commands… must open command search"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn fullscreen_command_search_paints_filters_and_escape_closes_before_exiting_fullscreen(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("fullscreen-search-commands");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("doc.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        crate::shell::commands::bind_keys(cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![page; 3]);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, cx| {
        window.activate_window();
        window.draw(cx).clear(cx);
    });
    view.run_until_parked();

    let shortcut = if cfg!(target_os = "macos") {
        "cmd-shift-p"
    } else {
        "ctrl-shift-p"
    };

    // Enter fullscreen: toolbar hides completely.
    view.update(|window, _| window.toggle_fullscreen());
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.update(|window, _| window.is_fullscreen()));
    assert!(view.debug_bounds("reader-toolbar").is_none());

    // Open command search in fullscreen: panel paints inside the window while toolbar stays hidden.
    let before_continuous = handle
        .update(&mut view, |w, window, cx| {
            w.active_viewer()
                .unwrap()
                .read(cx)
                .menu_focus(window, cx)
                .0
                .continuous
        })
        .unwrap();
    view.simulate_keystrokes(shortcut);
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        view.debug_bounds("reader-toolbar").is_none(),
        "fullscreen must not paint a toolbar bar when command search opens"
    );
    let panel = view
        .debug_bounds("menu-rich-panel")
        .expect("command search panel must actually paint in fullscreen");
    assert!(
        view.debug_bounds("menu-search-header").is_some(),
        "command search input must paint in fullscreen"
    );
    let viewport = view.update(|window, _| window.viewport_size());
    assert!(
        panel.top() >= gpui::px(0.)
            && panel.left() >= gpui::px(0.)
            && panel.right() <= viewport.width + gpui::px(1.),
        "fullscreen command search panel ({panel:?}) must stay within viewport ({viewport:?})"
    );

    // Filter and run a command from fullscreen command search.
    view.simulate_input("Continuous Scroll");
    view.run_until_parked();
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.debug_bounds("menu-rich-panel").is_none());
    assert!(view.update(|window, _| window.is_fullscreen()));
    assert_ne!(
        handle
            .update(&mut view, |w, window, cx| {
                w.active_viewer()
                    .unwrap()
                    .read(cx)
                    .menu_focus(window, cx)
                    .0
                    .continuous
            })
            .unwrap(),
        before_continuous
    );

    // Re-open command search in fullscreen: first Escape closes the menu without leaving
    // fullscreen and returns keyboard focus to the reader (not trapped).
    view.simulate_keystrokes(shortcut);
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.debug_bounds("menu-rich-panel").is_some());

    view.simulate_keystrokes("escape");
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        view.debug_bounds("menu-rich-panel").is_none(),
        "Escape must close fullscreen command search"
    );
    assert!(
        view.update(|window, _| window.is_fullscreen()),
        "first Escape must close command search before exiting fullscreen"
    );

    // Reading keys work immediately (keyboard focus is NOT trapped in an unmounted field).
    let had_prev_before = handle
        .update(&mut view, |w, window, cx| {
            w.active_viewer()
                .unwrap()
                .read(cx)
                .menu_focus(window, cx)
                .0
                .has_previous_page
        })
        .unwrap();
    assert!(!had_prev_before, "document must start on page 1");
    view.simulate_keystrokes("pagedown");
    view.run_until_parked();
    let has_prev_after = handle
        .update(&mut view, |w, window, cx| {
            w.active_viewer()
                .unwrap()
                .read(cx)
                .menu_focus(window, cx)
                .0
                .has_previous_page
        })
        .unwrap();
    assert!(
        has_prev_after,
        "reader PageDown key must advance past page 1 after closing fullscreen command search"
    );

    // Second Escape (with menu closed) exits fullscreen as expected.
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(
        !view.update(|window, _| window.is_fullscreen()),
        "second Escape with no open menu must leave fullscreen"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// A menu's Settings, Combine Files and Task Manager open beside the document, never over it.
#[gpui::test]
fn a_tool_page_opens_beside_the_document(cx: &mut gpui::TestAppContext) {
    use crate::shell::{catalog::Command, commands::Action};

    let root = crate::store::testing::scratch("tool-pages");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("open.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![page; 2]);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let shown = |cx: &mut gpui::TestAppContext| {
        cx.read(|cx| handle.read(cx).unwrap().agent_tabs().0.unwrap().clone())
    };
    let document = shown(cx);

    for action in [
        Action::Reader(Command::Settings),
        Action::CombineFiles,
        Action::TaskManager,
    ] {
        handle
            .update(cx, |workspace, window, cx| {
                workspace.activate(&document, window, cx);
                workspace.dispatch_viewer_action(
                    action,
                    crate::shell::commands::Origin::Platform,
                    window,
                    cx,
                );
            })
            .unwrap();
        cx.run_until_parked();
        assert_ne!(shown(cx), document, "{action:?} took the document's tab");
        cx.read(|cx| {
            let tabs = handle.read(cx).unwrap().agent_tabs().1;
            let viewer = tabs
                .into_iter()
                .find(|(id, ..)| **id == document)
                .unwrap()
                .3;
            let viewer = viewer.read(cx);
            assert!(
                !viewer.is_settings_page()
                    && !viewer.is_combine_page()
                    && !viewer.is_task_manager_page(),
                "{action:?} lies over the document"
            );
        });
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn rehearsal_settings_updates_action_reaches_primary_button_across_states(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::update::{Command as UpdateCommand, StateSummary, test_support};

    let root = crate::store::testing::scratch("rehearsal-settings-updates");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("sample.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        crate::field::install(cx);
        crate::shell::commands::bind_keys(cx);
        test_support::install_mock(StateSummary::Idle, cx);
        let seed = Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path, page)));
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    let settings_key = if cfg!(target_os = "macos") {
        "cmd-,"
    } else {
        "ctrl-,"
    };
    let select_all_key = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };

    let run_sequence = |view: &mut gpui::VisualTestContext| {
        view.simulate_keystrokes(settings_key);
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.simulate_keystrokes(select_all_key);
        view.run_until_parked();
        view.simulate_input("updates");
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.simulate_keystrokes("tab");
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        let keystroke = view.update(|_, cx| {
            gpui::Keystroke::parse_with_os("enter", cx.platform_info().os).unwrap()
        });
        view.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        view.simulate_event(gpui::KeyUpEvent { keystroke });
        view.run_until_parked();
    };

    // 1. Idle -> Check
    run_sequence(&mut view);
    assert_eq!(
        view.read(test_support::performed),
        vec![UpdateCommand::Check],
        "Idle: SETTINGS_UPDATES_ACTION must trigger Check"
    );

    // 2. Available (Settings tab ALREADY open!) -> Download
    view.update(|_, cx| {
        test_support::set_state(
            StateSummary::Available {
                version: "0.0.1-nightly.20261222.3".into(),
            },
            cx,
        );
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    run_sequence(&mut view);
    assert_eq!(
        view.read(test_support::performed),
        vec![UpdateCommand::Check, UpdateCommand::Download],
        "Available (Settings tab open): SETTINGS_UPDATES_ACTION must trigger Download"
    );

    // 3. Ready (switch back to PDF tab first, Settings tab exists in background!) -> Install
    let pdf_tab = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[0].0.clone())
        .unwrap();
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&pdf_tab, window, cx);
        })
        .unwrap();
    view.update(|_, cx| {
        test_support::set_state(
            StateSummary::Ready {
                version: "0.0.1-nightly.20261222.3".into(),
            },
            cx,
        );
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    run_sequence(&mut view);
    assert_eq!(
        view.read(test_support::performed),
        vec![
            UpdateCommand::Check,
            UpdateCommand::Download,
            UpdateCommand::Install
        ],
        "Ready (Settings tab backgrounded): SETTINGS_UPDATES_ACTION must focus search and trigger Install"
    );

    // 4. Held (update::accepting(cx) == false!) -> Cancel
    view.update(|_, cx| {
        test_support::set_state(
            StateSummary::Held {
                version: "0.0.1-nightly.20261222.3".into(),
                key: "updates.restartHeldDescription",
            },
            cx,
        );
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    run_sequence(&mut view);
    assert_eq!(
        view.read(test_support::performed),
        vec![
            UpdateCommand::Check,
            UpdateCommand::Download,
            UpdateCommand::Install,
            UpdateCommand::Cancel
        ],
        "Held (!update::accepting): SETTINGS_UPDATES_ACTION must trigger Cancel"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// Flow 8: closing a tab, closing a window, or quitting across two windows with
/// a half-typed note draft must never silently cancel or lose the user's text:
/// - Cancel keeps the window/tab open and preserves the open draft text.
/// - Save changes commits the note text into the document edits, starts Save,
///   and finishes closing/quitting once Save publishes; if Save or commit fails,
///   the app stays open with a visible error toast and the text preserved.
/// - Don't save explicitly discards and closes.
#[gpui::test]
fn confirm_close_save_commits_half_typed_note_across_tab_window_and_two_window_quit(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("confirm-close-half-note");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let make_doc_with_note = |name: &str,
                              text: &str,
                              committed: bool,
                              cx: &mut gpui::App|
     -> (Entity<SharedDocument>, String, Seed) {
        let path = root.join(name);
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let mut note =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        note.text = text.into();
        let note_id = note.id().to_owned();
        if committed {
            edits.accept_sticky(note.clone()).unwrap();
        }
        let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        if !committed {
            seed.tab.notes.push(note);
        }
        (shared, note_id, seed)
    };

    // 1. Two windows: Window 1 has a committed unsaved edit; Window 2 has a half-typed note.
    let (shared1, shared2, note2_id) = cx.update(|cx| {
        let options = test_session(cx);
        let (shared1, _, seed1) = make_doc_with_note("win1.pdf", "Committed edit", true, cx);
        let (shared2, note2_id, seed2) =
            make_doc_with_note("win2.pdf", "Half-typed note", false, cx);
        window::open(options.clone(), vec![seed1], None, cx);
        window::open(options, vec![seed2], None, cx);
        (shared1, shared2, note2_id)
    });
    cx.run_until_parked();
    let handles = cx.read(workspaces);
    assert_eq!(handles.len(), 2);
    let win1 = handles[0];
    let win2 = handles[1];
    let viewer1 = win1
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    let viewer2 = win2
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();

    // Cancel during Quit keeps both windows and preserves Window 2's half-typed draft.
    cx.update(quit);
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer1.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(win1.window(), "escape");
    cx.run_until_parked();
    assert_eq!(cx.read(workspaces).len(), 2);
    assert_eq!(
        cx.read(|cx| viewer2.read(cx).note_draft(cx).map(|d| d.text)),
        Some("Half-typed note".into()),
        "Cancel must preserve the half-typed note text"
    );

    // Quit -> Save changes on Window 1 -> publish -> prompts Window 2 -> Save changes on Window 2.
    // Quit -> Don't save on Window 1 -> Quit advances to prompt Window 2's half-typed note.
    cx.update(quit);
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer1.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(win1.window(), "down down enter");
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer2.read(cx).dialog_kind()),
        Some("confirm-close"),
        "Quit must advance to prompt Window 2's half-typed note"
    );
    // Choose "Save changes" on Window 2 -> commits note text and starts Save.
    // On this inert PDF (no evb-engine), Save fails asynchronously; verify the
    // app stays open, keeps the committed note text, and shows a visible error toast.
    cx.simulate_keystrokes(win2.window(), "down enter");
    cx.run_until_parked();

    assert_eq!(
        cx.read(|cx| viewer2.read(cx).note_draft(cx).unwrap().text),
        "Half-typed note",
        "a failed Save must keep the card open"
    );
    let committed = cx.read(|cx| {
        shared2
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .get(&note2_id)
            .and_then(crate::pilot_edit::NoteDraft::editing)
            .map(|n| n.text)
    });
    assert_eq!(
        committed,
        Some("Half-typed note".to_owned()),
        "committed note text must be present in Window 2's edits for Save"
    );
    assert_eq!(
        cx.read(workspaces).len(),
        2,
        "failed Save must keep both windows open instead of quitting or losing edits"
    );
    let has_error_toast = cx.read(|cx| {
        viewer2
            .read(cx)
            .collect_toasts("tab-2", &viewer2, cx)
            .iter()
            .any(|t| t.tone == crate::ui::ToastTone::Error)
    });
    assert!(
        has_error_toast,
        "failed Save must surface a visible error toast"
    );
    let _ = shared1;
    std::fs::remove_dir_all(root).unwrap();
}

/// Flow 8 (tab close): closing a tab with a half-typed note commits the draft on
/// Save changes and preserves it on Cancel.
#[gpui::test]
fn confirm_close_save_commits_half_typed_note_on_tab_close(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("confirm-close-tab-note");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("tab-close.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let (tab_shared, tab_note_id) = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let mut note =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        note.text = "Tab close note".into();
        let note_id = note.id().to_owned();
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        seed.tab.notes.push(note);
        let mut sibling =
            crate::pilot_edit::NoteDraft::sticky(0, page, [200., 400.], "#ffd400").unwrap();
        sibling.text = "Same tab".into();
        seed.tab.notes.push(sibling);
        window::open(options, vec![Seed::blank(), seed], None, cx);
        (shared, note_id)
    });
    cx.run_until_parked();
    let tab_win = cx.read(|cx| workspaces(cx)[0]);
    let tab_viewer = tab_win
        .update(cx, |w, _, _| {
            let (active, tabs) = w.agent_tabs();
            tabs.into_iter()
                .find(|(id, ..)| Some(*id) == active)
                .unwrap()
                .3
                .clone()
        })
        .unwrap();
    tab_win
        .update(cx, |_, window, cx| {
            tab_viewer.update(cx, |v, cx| {
                v.run_action(
                    crate::shell::commands::Action::Close,
                    crate::shell::commands::Origin::Platform,
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| tab_viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(tab_win.window(), "down enter");
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| tab_viewer.read(cx).open_note_texts(cx)),
        ["Tab close note", "Same tab"],
        "a failed Save must keep both cards open"
    );
    assert!(cx.read(|cx| {
        tab_shared
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .live()
            .any(|e| e.fields["contents"] == "Same tab")
    }));
    assert_eq!(
        cx.read(|cx| {
            tab_shared
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .get(&tab_note_id)
                .and_then(crate::pilot_edit::NoteDraft::editing)
                .map(|n| n.text)
        }),
        Some("Tab close note".to_owned()),
        "closing a tab with Save changes must commit the half-typed note"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// Flow 8 (window close, Don't save, and composing commit error toast):
/// closing a window commits a half-typed note on Save changes, explicitly
/// discards on Don't save, and a commit error while composing surfaces a toast.
#[gpui::test]
fn confirm_close_window_save_discard_and_composing_error_toast(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("confirm-close-window-note");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let make_seed = |name: &str, text: &str, cx: &mut gpui::App| {
        let path = root.join(name);
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let mut note =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        note.text = text.into();
        let note_id = note.id().to_owned();
        let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        seed.tab.notes.push(note);
        (shared, note_id, seed)
    };
    let (win_save_shared, win_save_note_id) = cx.update(|cx| {
        let options = test_session(cx);
        let (shared, note_id, seed_save) = make_seed("win-close.pdf", "Window close note", cx);
        let (_, _, seed_discard) = make_seed("discard.pdf", "Discard me", cx);
        let (_, _, seed_err) = make_seed("err-note.pdf", "Draft text", cx);
        window::open(options.clone(), vec![seed_save], None, cx);
        window::open(options.clone(), vec![seed_discard], None, cx);
        window::open(options, vec![seed_err], None, cx);
        (shared, note_id)
    });
    cx.run_until_parked();
    let handles = cx.read(workspaces);
    assert_eq!(handles.len(), 3);
    let (win_save, discard_win, err_win) = (handles[0], handles[1], handles[2]);
    let win_save_viewer = win_save
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    let discard_viewer = discard_win
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    let err_viewer = err_win
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();

    // 1. Window close -> Save changes commits the half-typed note.
    win_save
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::CloseWindow), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| win_save_viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(win_save.window(), "down enter");
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| {
            win_save_shared
                .read(cx)
                .edits
                .as_ref()
                .unwrap()
                .get(&win_save_note_id)
                .and_then(crate::pilot_edit::NoteDraft::editing)
                .map(|n| n.text)
        }),
        Some("Window close note".to_owned()),
        "closing a window with Save changes must commit the half-typed note"
    );

    // 2. Window close -> Don't save explicitly discards and closes.
    let windows_before = cx.read(workspaces).len();
    discard_win
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::CloseWindow), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| discard_viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(discard_win.window(), "down down enter");
    cx.run_until_parked();
    assert_eq!(
        cx.read(workspaces).len(),
        windows_before - 1,
        "Don't save on window close must explicitly discard the half-typed note and close"
    );

    // 3. A commit error while composing still surfaces as a visible error toast.
    cx.update(|cx| {
        err_viewer.update(cx, |v, _| {
            v.set_editor_feedback_for_test("Could not save note");
        });
    });
    let composing_toast = cx.read(|cx| {
        err_viewer
            .read(cx)
            .collect_toasts("tab-err", &err_viewer, cx)
            .iter()
            .any(|t| {
                t.tone == crate::ui::ToastTone::Error
                    && t.title.as_ref()
                        == cx
                            .global::<Settings>()
                            .active
                            .strings
                            .text("errors.annotation.updateNote")
                    && t.details
                        .as_ref()
                        .is_some_and(|d| d.contains("Could not save note"))
            })
    });
    assert!(
        composing_toast,
        "note commit error while composing must surface a visible error toast"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// The close button puts an idle dialog away, then closes or asks as it would without it.
#[gpui::test]
fn closing_a_window_puts_its_idle_dialog_away_and_still_asks(cx: &mut gpui::TestAppContext) {
    use crate::shell::commands::{Action, Origin};
    let root = crate::store::testing::scratch("close-with-dialog");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let clean = |name: &str, cx: &App| {
            let path = root.join(name);
            std::fs::write(&path, b"%PDF-1.4\n").unwrap();
            Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path, page)))
        };
        let (shared, edited) = seed_dirty_for_restart(&root, "edited.pdf", false, cx);
        let (alone, beside) = (clean("alone.pdf", cx), clean("beside.pdf", cx));
        window::open(options.clone(), vec![alone], None, cx);
        window::open(options, vec![edited, beside], None, cx);
        shared
    });
    cx.run_until_parked();
    let handles = cx.read(workspaces);
    let open = |window: usize, tab: usize, cx: &mut gpui::TestAppContext| {
        // Use compact width so "..." opens the full MoreTools modal sheet.
        {
            let visual = gpui::VisualTestContext::from_window(handles[window].window(), cx);
            visual.simulate_resize(gpui::size(gpui::px(600.), gpui::px(700.)));
        }
        let viewer = handles[window]
            .update(cx, |w, window, cx| {
                let viewer = w.agent_tabs().1[tab].3.clone();
                viewer.update(cx, |viewer, cx| {
                    viewer.run_action(Action::Menu, Origin::Toolbar, window, cx)
                });
                viewer
            })
            .unwrap();
        cx.run_until_parked();
        viewer
    };
    let kind = |viewer: &gpui::Entity<crate::viewport::Viewer>, cx: &gpui::TestAppContext| {
        cx.read(|cx| viewer.read(cx).dialog_kind())
    };

    let alone = open(0, 0, cx);
    assert_eq!(kind(&alone, cx), Some("more-tools"));
    let mut window = gpui::VisualTestContext::from_window(handles[0].window(), cx);
    assert!(window.simulate_close(), "a clean window closes");
    assert_eq!(kind(&alone, cx), None);

    let beside = open(1, 1, cx);
    let edited = open(1, 0, cx);
    assert_eq!(kind(&edited, cx), Some("more-tools"));
    let mut window = gpui::VisualTestContext::from_window(handles[1].window(), cx);
    assert!(!window.simulate_close(), "unsaved work asks first");
    assert_eq!(kind(&edited, cx), Some("confirm-close"));
    assert_eq!(kind(&beside, cx), Some("more-tools"), "not reached yet");
    cx.run_until_parked();
    cx.simulate_keystrokes(handles[1].window(), "escape");
    cx.run_until_parked();
    assert_eq!(kind(&edited, cx), None);
    assert!(
        cx.read(|cx| shared.read(cx).dirty()),
        "Cancel keeps the edits"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// An empty untouched note popup on a clean document is no change to save, so
/// the tab closes without a question.
#[gpui::test]
fn empty_note_on_clean_doc_closes_tab_without_asking(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("confirm-close-empty-note");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("empty-note.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
        let note = crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        seed.tab.notes.push(note);
        window::open(options, vec![Seed::blank(), seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = handle
        .update(cx, |w, _, _| {
            let (active, tabs) = w.agent_tabs();
            tabs.into_iter()
                .find(|(id, ..)| Some(*id) == active)
                .unwrap()
                .3
                .clone()
        })
        .unwrap();

    handle
        .update(cx, |_, window, cx| {
            viewer.update(cx, |v, cx| {
                v.run_action(
                    crate::shell::commands::Action::Close,
                    crate::shell::commands::Origin::Platform,
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| viewer.read(cx).dialog_kind()), None);

    let remaining = handle.update(cx, |w, _, _| w.agent_tabs().1.len()).unwrap();
    assert_eq!(
        remaining, 1,
        "clean document with empty note draft must close"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn an_xfa_form_is_announced_once_until_its_notice_is_closed(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("xfa-notice");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("form.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx.global::<Session>().readers.inert_pdf_catalog(
            path.clone(),
            page,
            serde_json::json!({"xfaForm": "pure"}),
        );
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = handle
        .update(cx, |workspace, _, _| {
            workspace.agent_tabs().1.remove(0).3.clone()
        })
        .unwrap();
    let notice = |cx: &mut gpui::TestAppContext| {
        cx.update(|cx| {
            viewer
                .read(cx)
                .collect_toasts("tab-1", &viewer, cx)
                .into_iter()
                .find(|item| item.id == "viewer-xfa-tab-1")
        })
    };
    let item = notice(cx).expect("a pure XFA form is announced");
    assert_eq!(item.lifetime, crate::ui::ToastLifetime::Persistent);
    let description = cx.update(|cx| {
        cx.global::<Settings>()
            .active
            .strings
            .text("errors.file.xfaFormUnsupportedDescription")
            .to_owned()
    });
    assert_eq!(item.description.as_deref(), Some(description.as_str()));

    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_window_decorations_change(
        handle.window(),
        gpui::Decorations::Client {
            tiling: gpui::Tiling::default(),
        },
    );
    view.update(|window, cx| {
        Settings::set_preference(crate::shell::settings::PreferenceEdit::UiScale(4), cx);
        window.draw(cx).clear(cx);
    });
    let toast = view.debug_bounds("toast-stack").unwrap();
    let status = view.debug_bounds("status-bar").unwrap();
    let toolbar = view.debug_bounds("reader-toolbar").unwrap();
    assert!(
        toast.bottom() < status.top(),
        "{toast:?} overlaps {status:?}"
    );
    assert!(
        toast.top() > toolbar.bottom(),
        "{toast:?} overlaps {toolbar:?}"
    );

    let dismiss = item.on_dismiss.expect("the notice can be closed");
    handle
        .update(&mut view, |_, window, cx| dismiss(window, cx))
        .unwrap();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.debug_bounds("toast-stack").is_none());
    assert_eq!(view.debug_bounds("status-bar"), Some(status));
    assert_eq!(view.debug_bounds("reader-toolbar"), Some(toolbar));
    assert!(notice(cx).is_none(), "a closed notice stays closed");
}

#[gpui::test]
fn cross_pane_tab_drop_inserts_before_on_left_half_and_after_on_right_half(
    cx: &mut gpui::TestAppContext,
) {
    let (root, handle, mut view) =
        window_of("tab-drop-side", &["a.pdf", "b.pdf", "c.pdf", "d.pdf"], cx);
    let ids = |view: &mut gpui::VisualTestContext| {
        handle
            .update(view, |w, _, _| {
                w.agent_tabs()
                    .1
                    .into_iter()
                    .map(|tab| (tab.0.clone(), tab.1.clone()))
                    .collect::<Vec<_>>()
            })
            .unwrap()
    };
    let initial = ids(&mut view);
    let (tab_a, tab_b, tab_c, tab_d) = (
        initial[0].0.clone(),
        initial[1].0.clone(),
        initial[2].0.clone(),
        initial[3].0.clone(),
    );

    // Move tab_c into a new right pane, then move tab_d into that right pane too.
    handle
        .update(&mut view, |w, window, cx| {
            w.choose_split_move_tab_for_test(&tab_c, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    let right_pane = ids(&mut view)
        .into_iter()
        .find(|(id, _)| *id == tab_c)
        .unwrap()
        .1;
    handle
        .update(&mut view, |w, window, cx| {
            w.drop_on_tab(
                &tab_d,
                &tab_c,
                gpui::point(gpui::px(0.), gpui::px(0.)),
                window,
                cx,
            );
        })
        .unwrap();
    view.run_until_parked();
    // Draw so tab_bounds is populated for the right pane's tabs.
    view.update(|window, cx| window.draw(cx).clear(cx));
    let c_bounds = view
        .debug_bounds(Box::leak(format!("tab-{tab_c}").into_boxed_str()))
        .expect("tab_c bounds painted");

    // Drop tab_a onto the right half of tab_c -> inserted AFTER tab_c.
    let right_half = gpui::point(c_bounds.center().x + gpui::px(4.), c_bounds.center().y);
    handle
        .update(&mut view, |w, window, cx| {
            w.drop_on_tab(&tab_a, &tab_c, right_half, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    let right_tabs = |view: &mut gpui::VisualTestContext| {
        ids(view)
            .into_iter()
            .filter(|(_, pane)| *pane == right_pane)
            .map(|(tab, _)| tab)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        right_tabs(&mut view),
        vec![tab_d.clone(), tab_c.clone(), tab_a.clone()]
    );

    // Drop tab_b onto the left half of tab_c -> inserted BEFORE tab_c.
    view.update(|window, cx| window.draw(cx).clear(cx));
    let c_bounds = view
        .debug_bounds(Box::leak(format!("tab-{tab_c}").into_boxed_str()))
        .expect("tab_c bounds repainted");
    let left_half = gpui::point(c_bounds.center().x - gpui::px(4.), c_bounds.center().y);
    handle
        .update(&mut view, |w, window, cx| {
            w.drop_on_tab(&tab_b, &tab_c, left_half, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    assert_eq!(right_tabs(&mut view), vec![tab_d, tab_b, tab_c, tab_a]);

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn split_open_file_preserves_destination_pane_after_focus_switches(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("split-open-pane", &["alpha.pdf"], cx);
    let beta = root.join("beta.pdf");
    std::fs::write(&beta, b"%PDF-1.4\n").unwrap();
    let (left_pane, alpha_tab) = handle
        .update(&mut view, |w, _, _| {
            let tab = &w.agent_tabs().1[0];
            (tab.1.clone(), tab.0.clone())
        })
        .unwrap();

    // Split left_pane to the right with Open File; queue holds probes so we can switch focus first.
    let right_pane = handle
        .update(&mut view, |w, window, cx| {
            w.split_open_files_for_test(
                &left_pane,
                super::super::layout::Direction::Right,
                vec![beta.clone()],
                window,
                cx,
            )
            .expect("split pane created")
        })
        .unwrap();
    view.run_until_parked();

    // User switches focus back to the original left pane before the opened document is presented.
    handle
        .update(&mut view, |w, window, cx| {
            w.activate(&alpha_tab, window, cx);
        })
        .unwrap();
    view.run_until_parked();

    // Now present beta.pdf targeting the split pane (using the app context directly so the window is not borrowed).
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let app: &mut gpui::TestAppContext = &mut view;
    app.update(|cx| {
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(beta.clone(), vec![page]);
        present_in(
            opened,
            false,
            Some(crate::application::OpenTarget {
                window: handle,
                pane: right_pane.clone(),
            }),
            cx,
        );
    });
    view.run_until_parked();

    let placement = handle
        .update(&mut view, |w, _, cx| {
            w.agent_tabs()
                .1
                .into_iter()
                .map(|tab| (tab.1.clone(), tab.3.read(cx).title(cx)))
                .collect::<Vec<_>>()
        })
        .unwrap();
    assert!(
        placement
            .iter()
            .any(|(pane, title)| *pane == right_pane && title == "beta.pdf"),
        "beta.pdf must open in the split destination pane, got {placement:?}"
    );
    assert!(
        !placement
            .iter()
            .any(|(pane, title)| *pane == left_pane && title == "beta.pdf"),
        "beta.pdf must not open in the refocused left pane, got {placement:?}"
    );

    // If the source pane is gone (or cannot split) when the picker returns, fall back to normal submit.
    let fallback = root.join("fallback.pdf");
    std::fs::write(&fallback, b"%PDF-1.4\n").unwrap();
    let created = handle
        .update(&mut view, |w, window, cx| {
            w.split_open_files_for_test(
                "missing-pane",
                super::super::layout::Direction::Right,
                vec![fallback.clone()],
                window,
                cx,
            )
        })
        .unwrap();
    assert!(created.is_none());
    let queued = view.update(|_, cx| crate::application::queued_for_test(cx));
    assert!(
        queued.contains(&fallback),
        "chosen files must fall back to application::submit when split_pane returns None: {queued:?}"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn split_open_file_on_dirty_open_document_shares_unsaved_edits_and_one_save(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("split-open-dirty-shared");
    let pdf = root.join("shared.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx.global::<Session>().readers.inert_pdf(pdf.clone(), page);
        let revision = crate::engine::file_revision(&pdf).unwrap();
        let mut edits = PilotEdit::new(pdf.clone(), None);
        edits.import(vec![], &revision).unwrap();
        let mut draft =
            crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
        draft.text = "Unsaved shared note".into();
        edits.accept_sticky(draft).unwrap();
        assert!(edits.dirty());
        let shared = cx.new(|cx| SharedDocument::new(pdf.clone(), revision, Some(edits), cx));
        register(&shared, cx);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);

    let left_pane = handle
        .update(cx, |w, _, _| w.agent_tabs().1[0].1.clone())
        .unwrap();
    let right_pane = handle
        .update(cx, |w, window, cx| {
            w.split_open_files_for_test(
                &left_pane,
                super::super::layout::Direction::Right,
                vec![pdf.clone()],
                window,
                cx,
            )
            .expect("split pane created")
        })
        .unwrap();
    cx.run_until_parked();

    // Present the already-open dirty file into the newly split pane.
    cx.update(|cx| {
        let opened = cx.global::<Session>().readers.inert_pdf(pdf.clone(), page);
        present_in(
            opened,
            false,
            Some(crate::application::OpenTarget {
                window: handle,
                pane: right_pane.clone(),
            }),
            cx,
        );
    });
    cx.run_until_parked();

    // Both panes show the same dirty SharedDocument and unsaved edits.
    let (left_viewer, right_viewer) = handle
        .update(cx, |w, _, _| {
            let tabs = w.agent_tabs().1;
            let left = tabs
                .iter()
                .find(|t| *t.1 == left_pane)
                .expect("left tab")
                .3
                .clone();
            let right = tabs
                .iter()
                .find(|t| *t.1 == right_pane)
                .expect("right tab")
                .3
                .clone();
            (left, right)
        })
        .unwrap();
    cx.read(|cx| {
        assert_eq!(left_viewer.read(cx).shared(), Some(&shared));
        assert_eq!(right_viewer.read(cx).shared(), Some(&shared));
        assert_eq!(shared.read(cx).views(), 2);
        assert!(left_viewer.read(cx).unsaved(cx));
        assert!(right_viewer.read(cx).unsaved(cx));
        let notes: Vec<_> = shared
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .live()
            .filter_map(|e| e.fields.get("contents").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(notes, ["Unsaved shared note"]);
    });

    // Both views share one Save lock: a second begin_save while one is in flight is refused,
    // and settling the shared edits clears unsaved state on both views at once.
    let revision = crate::engine::file_revision(&pdf).unwrap();
    let pages: std::sync::Arc<[crate::layout::PageBox]> = std::sync::Arc::from([page]);
    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let mut clean = doc.edits.as_ref().unwrap().clone();
            clean.undo();
            let first = doc.begin_save(document::SaveIntent::Save, &revision, pages.clone(), cx);
            assert!(
                matches!(first, Some(Ok(_))),
                "first Save on shared document starts"
            );
            assert!(
                doc.begin_save(document::SaveIntent::Save, &revision, pages.clone(), cx)
                    .is_none(),
                "second view cannot start a concurrent Save on the same SharedDocument"
            );
            assert!(!clean.dirty());
            doc.set_edits("tab-1", clean, cx);
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(!left_viewer.read(cx).unsaved(cx));
        assert!(!right_viewer.read(cx).unsaved(cx));
    });

    std::fs::remove_dir_all(root).unwrap();
}

/// Tabs of one window in order: name, and whether it asks about unsaved work.
fn questions(handle: WorkspaceHandle, cx: &mut gpui::VisualTestContext) -> Vec<(String, bool)> {
    handle
        .update(cx, |w, _, cx| {
            let tabs = w.agent_tabs().1;
            tabs.into_iter()
                .map(|(.., viewer)| {
                    let viewer = viewer.read(cx);
                    let asks = viewer.dialog_kind() == Some("confirm-close");
                    (viewer.title(cx), asks)
                })
                .collect()
        })
        .unwrap()
}

fn front_title(handle: WorkspaceHandle, cx: &mut gpui::VisualTestContext) -> String {
    handle
        .update(cx, |w, _, cx| w.active_viewer().unwrap().read(cx).title(cx))
        .unwrap()
}

/// `keep.pdf`, unsaved `a.pdf`, clean `b.pdf`, unsaved `c.pdf`, with `keep.pdf` in front.
fn unsaved_tabs(
    root: &std::path::Path,
    cx: &mut gpui::TestAppContext,
) -> (WorkspaceHandle, gpui::VisualTestContext) {
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        let mut seeds = Vec::new();
        for (name, unsaved) in [
            ("keep.pdf", false),
            ("a.pdf", true),
            ("b.pdf", false),
            ("c.pdf", true),
        ] {
            seeds.push(if unsaved {
                seed_dirty_for_restart(root, name, false, cx).1
            } else {
                let path = root.join(name);
                std::fs::write(&path, b"%PDF-1.4\n").unwrap();
                Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path, page)))
            });
        }
        window::open(options, seeds, None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    handle
        .update(&mut view, |w, window, cx| {
            let keep = w.agent_tabs().1[0].0.clone();
            w.activate(&keep, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    (handle, view)
}

#[gpui::test]
fn close_others_and_close_to_the_right_ask_about_one_tab_at_a_time(cx: &mut gpui::TestAppContext) {
    use crate::shell::commands::{CloseOtherTabs, CloseTabsToRight};
    for right in [false, true] {
        let root = crate::store::testing::scratch("close-others-questions");
        let (handle, mut view) = unsaved_tabs(&root, cx);
        if right {
            view.dispatch_action(CloseTabsToRight);
        } else {
            view.dispatch_action(CloseOtherTabs);
        }
        view.run_until_parked();
        let tabs = |tabs: &[(&str, bool)]| -> Vec<(String, bool)> {
            tabs.iter()
                .map(|(name, asks)| ((*name).into(), *asks))
                .collect()
        };
        assert_eq!(
            questions(handle, &mut view),
            tabs(&[
                ("keep.pdf", false),
                ("a.pdf", true),
                ("b.pdf", false),
                ("c.pdf", false)
            ]),
            "the later tabs wait for the first answer"
        );
        assert_eq!(front_title(handle, &mut view), "a.pdf");
        // Cancel keeps this tab and goes on.
        view.simulate_keystrokes("escape");
        view.run_until_parked();
        assert_eq!(
            questions(handle, &mut view),
            tabs(&[("keep.pdf", false), ("a.pdf", false), ("c.pdf", true)])
        );
        assert_eq!(front_title(handle, &mut view), "c.pdf");
        view.simulate_keystrokes("escape");
        view.run_until_parked();
        assert_eq!(front_title(handle, &mut view), "c.pdf");
        // The keyboard belongs to the tab now in front.
        let front = handle
            .update(&mut view, |w, _, _| w.active_viewer().unwrap().clone())
            .unwrap();
        view.update(|window, cx| {
            window.draw(cx).clear(cx);
            let focus = front.read(cx).focus_handle(cx);
            assert!(focus.contains_focused(window, cx));
        });
        // Don't save closes the tab. A question asked on its own closes no other tab.
        view.dispatch_action(crate::shell::commands::Close);
        view.run_until_parked();
        view.simulate_keystrokes("down down enter");
        view.run_until_parked();
        assert_eq!(
            questions(handle, &mut view),
            tabs(&[("keep.pdf", false), ("a.pdf", false)])
        );
        handle
            .update(&mut view, |_, window, _| window.remove_window())
            .unwrap();
        view.run_until_parked();
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[gpui::test]
fn closing_the_window_or_quitting_asks_about_one_tab_at_a_time(cx: &mut gpui::TestAppContext) {
    for quitting in [false, true] {
        let root = crate::store::testing::scratch("close-window-questions");
        let (handle, mut view) = unsaved_tabs(&root, cx);
        let ask = |view: &mut gpui::VisualTestContext| {
            if quitting {
                view.update(|_, cx| quit(cx));
            } else {
                assert!(!view.simulate_close());
            }
            view.run_until_parked();
        };
        let asking = |view: &mut gpui::VisualTestContext| -> Vec<String> {
            let tabs = questions(handle, view);
            assert_eq!(tabs.len(), 4, "no tab closes before the last answer");
            tabs.into_iter()
                .filter_map(|(name, asks)| asks.then_some(name))
                .collect()
        };
        ask(&mut view);
        assert_eq!(asking(&mut view), ["a.pdf"]);
        view.simulate_keystrokes("down down enter");
        view.run_until_parked();
        assert_eq!(asking(&mut view), ["c.pdf"]);
        assert_eq!(front_title(handle, &mut view), "c.pdf");
        // Cancel stops the whole close and forgets the first answer.
        view.simulate_keystrokes("escape");
        view.run_until_parked();
        assert!(asking(&mut view).is_empty());
        ask(&mut view);
        assert_eq!(asking(&mut view), ["a.pdf"]);
        view.simulate_keystrokes("escape");
        view.run_until_parked();
        handle
            .update(&mut view, |_, window, _| window.remove_window())
            .unwrap();
        view.run_until_parked();
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// Pages of a document whose tab is closed are being extracted, until the test ends it.
fn extracts_from_closed(cx: &mut App) -> (close::Job, crate::jobs::Stop) {
    let stop = crate::jobs::Stop::default();
    let job = close::Job {
        document: 99,
        kind: close::JobKind::Export,
        run: stop.run(),
    };
    extraction_started(job, "closed.pdf".into(), stop.clone(), cx);
    (job, stop)
}

#[gpui::test]
fn quit_names_both_extractions_alongside_unsaved_changes(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let root = tempfile::tempdir().unwrap();
    let stops = cx.update(|cx| {
        let options = test_session(cx);
        let (_, seed) = seed_dirty_for_restart(root.path(), "edited.pdf", false, cx);
        window::open(options, vec![seed], None, cx);
        let (_, first) = extracts_from_closed(cx);
        let second = Stop::default();
        let job = close::Job {
            document: 100,
            kind: close::JobKind::Export,
            run: second.run(),
        };
        extraction_started(job, "other.pdf".into(), second.clone(), cx);
        [first, second]
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_accessibility_activation();
    cx.update(quit);
    view.run_until_parked();
    view.update(|window, cx| {
        window.draw(cx).clear(cx);
        let nodes = crate::ui::a11y_nodes(window);
        let body = nodes
            .values()
            .filter_map(|node| node["aria"]["label"].as_str())
            .find(|label| label.contains("edited.pdf") && label.contains("unsaved changes"))
            .expect("the unsaved changes question");
        assert!(
            body.contains("closed.pdf") && body.contains("other.pdf"),
            "{body}"
        );
    });
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert!(!cx.read(is_quitting));
    assert!(stops.iter().all(|stop| !stop.stopped()));
}

/// The tab the pages came from is closed: any other view asks, once, and names their document.
#[gpui::test]
fn quitting_asks_about_pages_still_being_extracted(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("quit-extract", &["a.pdf", "b.pdf"], cx);
    let (job, _) = view.update(|_, cx| extracts_from_closed(cx));
    view.update(|_, cx| quit(cx));
    view.run_until_parked();
    let asks = |view: &mut gpui::VisualTestContext| {
        let tabs = questions(handle, view);
        tabs.iter().filter(|(_, asks)| *asks).count()
    };
    assert_eq!(asks(&mut view), 1);
    assert_eq!(
        view.read(|cx| extracted_from(&job, cx)).as_deref(),
        Some("closed.pdf")
    );
    // Enter keeps it running and the app open.
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    assert_eq!(asks(&mut view), 0);
    assert!(view.read(|cx| cx.global::<Session>().quitting.is_none()));
    // Without a window nobody can answer: the quit waits for the extraction.
    handle
        .update(&mut view, |_, window, _| window.remove_window())
        .unwrap();
    view.run_until_parked();
    cx.update(quit);
    cx.run_until_parked();
    assert!(cx.read(|cx| cx.global::<Session>().quitting.is_some()));
    cx.update(|cx| extraction_ended(job, cx));
    cx.run_until_parked();
    assert!(cx.read(quit_ended));
    // The Dock is clicked while the app shuts down: a new window would close with it.
    cx.update(reopen);
    cx.run_until_parked();
    assert!(cx.read(quit_ended));
    assert!(cx.read(workspaces).is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

/// Without a window nobody can end a hung extraction, so the quit ends it, and does not wait for ever
/// for one that does not answer.
#[gpui::test]
fn a_quit_without_windows_ends_an_extraction_that_hangs(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("quit-hung", &["a.pdf"], cx);
    let (_, stop) = view.update(|_, cx| extracts_from_closed(cx));
    handle
        .update(&mut view, |_, window, _| window.remove_window())
        .unwrap();
    view.run_until_parked();
    cx.update(quit);
    cx.run_until_parked();
    assert!(!stop.stopped(), "it gets time to end by itself");
    // Another Quit changes nothing.
    cx.update(quit);
    cx.executor().advance_clock(EXTRACTION_GRACE);
    cx.run_until_parked();
    assert!(stop.stopped());
    assert!(cx.read(|cx| cx.global::<Session>().quitting.is_some()));
    cx.executor().advance_clock(EXTRACTION_STOP);
    cx.run_until_parked();
    assert!(cx.read(quit_ended));
    assert!(cx.read(|cx| cx.global::<Session>().extracting.is_empty()));
    std::fs::remove_dir_all(root).unwrap();
}

/// A window opened from the Dock while the quit waits calls it off, whether the extraction ends after
/// or just before it. The next close and the next Quit work.
#[gpui::test]
fn a_window_that_opens_calls_off_a_quit_that_waited_without_one(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("quit-reopened", &["a.pdf"], cx);
    handle
        .update(&mut view, |_, window, _| window.remove_window())
        .unwrap();
    view.run_until_parked();
    for window_first in [true, false] {
        let (job, stop) = cx.update(extracts_from_closed);
        cx.update(quit);
        cx.run_until_parked();
        assert!(cx.read(is_quitting));
        cx.update(|cx| {
            if window_first {
                reopen(cx);
            } else {
                extraction_ended(job, cx);
                reopen(cx);
            }
        });
        cx.run_until_parked();
        assert!(!cx.read(is_quitting), "window first: {window_first}");
        // The time that quit gave the extraction is over too.
        cx.executor()
            .advance_clock(EXTRACTION_GRACE + EXTRACTION_STOP);
        cx.run_until_parked();
        assert!(!stop.stopped());
        cx.update(|cx| extraction_ended(job, cx));
        cx.run_until_parked();
        assert!(!cx.read(is_quitting));
        let open = cx.read(workspaces);
        assert_eq!(open.len(), 1, "window first: {window_first}");
        if window_first {
            let mut view = gpui::VisualTestContext::from_window(open[0].window(), cx);
            assert!(view.simulate_close(), "the new window closes");
            open[0]
                .update(&mut view, |_, window, _| window.remove_window())
                .unwrap();
            view.run_until_parked();
        } else {
            cx.update(quit);
            cx.run_until_parked();
        }
        assert!(cx.read(workspaces).is_empty());
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// Each window says twice that it opens: when it is asked for and when the system made it, as a Quit
/// can come in between. A quit that has a window to ask in goes on.
#[gpui::test]
fn an_opening_window_calls_off_only_a_quit_without_windows(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("quit-opening", &["a.pdf"], cx);
    handle
        .update(&mut view, |_, window, _| window.remove_window())
        .unwrap();
    view.run_until_parked();
    let (job, _) = cx.update(extracts_from_closed);
    cx.update(quit);
    cx.run_until_parked();
    cx.update(window_opens);
    assert!(!cx.read(is_quitting));
    cx.update(reopen);
    cx.run_until_parked();
    cx.update(quit);
    cx.run_until_parked();
    assert!(cx.read(is_quitting), "it asks about the extraction");
    cx.update(window_opens);
    assert!(cx.read(is_quitting));
    cx.update(|cx| extraction_ended(job, cx));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn show_in_folder_says_once_that_a_moved_file_could_not_be_shown(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("reveal-moved", &["moved.pdf"], cx);
    std::fs::rename(root.join("moved.pdf"), root.join("elsewhere.pdf")).unwrap();
    for _ in 0..2 {
        view.dispatch_action(crate::shell::commands::RevealInFolder);
        view.run_until_parked();
    }
    let expected = view.update(|_, cx| {
        let strings = &cx.global::<Settings>().active.strings;
        strings
            .text("errors.workspace.revealInFolderFailed")
            .to_owned()
    });
    let notices = handle
        .update(&mut view, |w, _, _| w.notice_texts())
        .unwrap();
    assert_eq!(notices, [expected]);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn opening_a_moved_export_shows_its_filename_in_a_notice(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("open-moved", &["moved.pdf"], cx);
    let path = root.join("moved.pdf");
    std::fs::rename(&path, root.join("elsewhere.pdf")).unwrap();
    view.update(|_, cx| {
        let _ = crate::shell::reveal::open_saved_file(&path, cx);
    });
    view.run_until_parked();
    let notices = handle
        .update(&mut view, |w, _, _| w.notice_texts())
        .unwrap();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].ends_with("moved.pdf"));
    std::fs::remove_dir_all(root).unwrap();
}

/// Clean PDF `a.pdf` with a real store, saved as `b.pdf`. Returns its document, now `b.pdf`.
fn saved_as(
    root: &std::path::Path,
    cx: &mut gpui::TestAppContext,
) -> (WorkspaceHandle, Entity<SharedDocument>) {
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let (a, b) = (root.join("a.pdf"), root.join("b.pdf"));
    std::fs::write(&a, b"%PDF-1.4\n").unwrap();
    let revision = crate::engine::file_revision(&a).unwrap();
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx.global::<Session>().readers.inert_pdf(a.clone(), page);
        // Recent files are kept for a profile only; this one's list stays in memory.
        cx.global_mut::<Session>().profile = Some(root.to_owned());
        let store = Store::open(&root.join("store")).unwrap();
        let mut edits = PilotEdit::new(a.clone(), Some(store));
        edits.import(vec![], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(a, revision.clone(), Some(edits), cx));
        register(&shared, cx);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let ticket = shared
            .update(cx, |doc, cx| {
                doc.begin_save(
                    document::SaveIntent::SaveAs {
                        path: b.clone(),
                        fact: None,
                    },
                    &revision,
                    [page].into(),
                    cx,
                )
            })
            .unwrap()
            .unwrap();
        let done = ticket.run();
        // The tab reopens this reader instead of starting the engine.
        let _reader = cx.global::<Session>().readers.inert_pdf(b.clone(), page);
        shared.update(cx, |doc, cx| doc.finish_save(done, cx).unwrap());
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    (handle, shared)
}

fn present_path(
    path: &std::path::Path,
    target: Option<crate::application::OpenTarget>,
    cx: &mut gpui::TestAppContext,
) {
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf(path.to_owned(), page);
        present_in(opened, false, target, cx);
    });
    cx.run_until_parked();
}

/// The active tab: its pane and its document.
fn front_document(
    handle: WorkspaceHandle,
    cx: &mut gpui::TestAppContext,
) -> (String, Entity<SharedDocument>) {
    handle
        .update(cx, |w, _, cx| {
            let (active, tabs) = w.agent_tabs();
            let tab = tabs
                .into_iter()
                .find(|(id, ..)| Some(*id) == active)
                .unwrap();
            (tab.1.clone(), tab.3.read(cx).shared().unwrap().clone())
        })
        .unwrap()
}

#[gpui::test]
fn reopen_proof_uses_the_published_bytes_after_save(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("reopen-published");
    let (handle, saved) = saved_as(&root, cx);
    let path = root.join("b.pdf");
    cx.update(|cx| {
        saved.update(cx, |doc, _| {
            let page = crate::layout::PageBox {
                view_box: [0., 0., 612., 792.],
                rotation: 0,
                user_unit: 1.,
            };
            let mut note =
                crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
            note.text = "Added after Save".into();
            doc.edits.as_mut().unwrap().accept_sticky(note).unwrap();
            assert!(doc.dirty());
        })
    });
    // Force the same ambiguous comparison as an immediate Open on a coarse clock.
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
        .unwrap();
    present_path(&path, None, cx);
    assert_eq!(front_document(handle, cx).1, saved);
    handle
        .update(cx, |w, _, cx| {
            let viewer = w.active_viewer().unwrap();
            assert!(saved.read(cx).edits.as_ref().unwrap().can_undo());
            assert!(
                !viewer
                    .read(cx)
                    .collect_toasts("active", viewer, cx)
                    .iter()
                    .flat_map(|t| &t.actions)
                    .any(|a| a.id.as_ref() == "save-refusal-as")
            );
        })
        .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn after_save_as_the_original_opens_as_its_own_document(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("save-as-identity");
    let (handle, saved) = saved_as(&root, cx);
    present_path(&root.join("a.pdf"), None, cx);
    let (_, original) = front_document(handle, cx);
    assert_ne!(original, saved);
    cx.read(|cx| {
        assert_eq!(original.read(cx).name(), "a.pdf");
        assert_eq!(saved.read(cx).name(), "b.pdf");
        assert!(
            recent_files(cx)
                .iter()
                .any(|(_, path)| path.ends_with("b.pdf"))
        );
    });
    // Each file still comes back to the tab that holds it.
    for (name, document) in [("b.pdf", &saved), ("a.pdf", &original)] {
        present_path(&root.join(name), None, cx);
        assert_eq!(&front_document(handle, cx).1, document);
    }
    assert_eq!(
        handle.update(cx, |w, _, _| w.agent_tabs().1.len()).unwrap(),
        2
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn after_save_as_the_original_in_a_second_pane_does_not_join_the_copy(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("save-as-identity-split");
    let (handle, saved) = saved_as(&root, cx);
    let (left, _) = front_document(handle, cx);
    let original = root.join("a.pdf");
    let right = handle
        .update(cx, |w, window, cx| {
            w.split_open_files_for_test(
                &left,
                super::super::layout::Direction::Right,
                vec![original.clone()],
                window,
                cx,
            )
            .unwrap()
        })
        .unwrap();
    let target = crate::application::OpenTarget {
        window: handle,
        pane: right.clone(),
    };
    present_path(&original, Some(target), cx);
    let (pane, document) = front_document(handle, cx);
    assert_eq!(pane, right);
    assert_ne!(document, saved, "edits of a.pdf would be saved into b.pdf");
    cx.read(|cx| {
        assert_eq!(document.read(cx).name(), "a.pdf");
        assert_eq!(saved.read(cx).views(), 1);
    });
    std::fs::remove_dir_all(root).unwrap();
}

/// Helper: opens a dirty inert PDF with fake-publish enabled so `ConfirmClose -> Save changes`
/// exercises the real `begin_save -> SaveTicket::run -> finish_save -> Viewer::reopen ->
/// settle_close -> confirm_update_restart` pipeline without spawning `evb-engine`.
fn seed_dirty_for_restart(
    root: &std::path::Path,
    name: &str,
    fake_publish: bool,
    cx: &mut gpui::App,
) -> (Entity<SharedDocument>, Seed) {
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join(name);
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
    let revision = crate::engine::file_revision(&path).unwrap();
    let mut edits = PilotEdit::new(path.clone(), None);
    if fake_publish {
        edits.set_fake_publish_for_test();
    }
    edits.import(vec![], &revision).unwrap();
    let mut note = crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
    note.text = format!("Unsaved note for {name}");
    edits.accept_sticky(note).unwrap();
    assert!(edits.dirty());
    let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
    let mut seed = Seed::opened(Ok(opened));
    seed.tab.shared = Some(shared.clone());
    (shared, seed)
}

#[gpui::test]
fn workspace_controls_stay_accessible_after_redraw(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("workspace-a11y");
    cx.update(|cx| {
        let options = test_session(cx);
        Settings::set_preference(crate::shell::settings::PreferenceEdit::UiScale(4), cx);
        let (_, seed) = seed_dirty_for_restart(&root, "scan.pdf", false, cx);
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(800.)));
    view.run_until_parked();
    view.update(|window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::SplitRight), cx);
        window.dispatch_action(Box::new(crate::shell::commands::Find), cx);
    });
    view.run_until_parked();
    let focus = view.update(|window, cx| window.focused(cx)).unwrap();
    let panes = handle
        .update(&mut view, |w, _, _| {
            w.agent_tabs()
                .1
                .iter()
                .map(|tab| tab.1.clone())
                .collect::<Vec<_>>()
        })
        .unwrap();
    assert_eq!(panes.len(), 2);
    assert_ne!(panes[0], panes[1]);
    let selectors = panes
        .into_iter()
        .map(|pane| &*Box::leak(format!("content-{pane}").into_boxed_str()))
        .chain(["reader-toolbar", "status-bar"])
        .collect::<Vec<_>>();
    let bounds = |view: &mut gpui::VisualTestContext| {
        selectors
            .iter()
            .map(|&selector| view.debug_bounds(selector).unwrap())
            .collect::<Vec<_>>()
    };
    view.update(|window, cx| window.draw(cx).clear(cx));
    let before = bounds(&mut view);
    view.simulate_accessibility_activation();
    view.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert_eq!(window.focused(cx), Some(focus));
    });
    assert_eq!(bounds(&mut view), before);
    view.simulate_keystrokes("escape");
    view.update(|window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::CloseWindow), cx);
        window.draw(cx).clear(cx);
    });
    handle.update(&mut view, |_, _, cx| cx.notify()).unwrap();
    view.update(|window, cx| {
        window.draw(cx).clear(cx);
        let nodes = crate::ui::a11y_nodes(window);
        for label in ["Save changes", "Document toolbar", "Reveal in Folder"] {
            assert!(
                nodes.values().any(|node| node["aria"]["label"] == label),
                "{label}"
            );
        }
        assert!(nodes.values().any(|node| node["aria"]["role"] == "Dialog"));
    });
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn w45_update_restart_waits_for_post_save_reopen_one_dirty_tab(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("w45-save-reopen-one");
    let store = Store::open(&root).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, writes) = mpsc::channel();
    let (shared, gate) = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        let (shared, seed) = seed_dirty_for_restart(&root, "one.pdf", true, cx);
        window::open(options, vec![seed], None, cx);
        let gate = cx.global::<Session>().readers.push_open_gate();
        (shared, gate)
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = handle
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();

    let ready = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let ready = ready.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    for _ in 0..10 {
        cx.run_until_parked();
        write_queued(&writes, &checkpoints);
    }
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );

    // Choose "Save changes": save succeeds, bumps document generation, and starts reopen().
    cx.simulate_keystrokes(handle.window(), "down enter");
    cx.run_until_parked();

    assert!(
        !cx.read(|cx| shared.read(cx).dirty()),
        "Save changes must publish the dirty document"
    );
    assert_eq!(
        cx.read(|cx| viewer.read(cx).restart_state(cx)),
        crate::viewport::RestartState::Reopening,
        "viewer must be reopening the saved bytes while gated"
    );
    assert_eq!(
        ready.get(),
        None,
        "update restart must wait for post-save reopen instead of treating reopening() as unsaved work"
    );
    assert!(
        cx.read(|cx| cx.global::<Session>().restarting.is_some()),
        "restarting state must stay armed while waiting on post-save reopen"
    );

    // Release the reopen gate -> reopen finishes -> preservation flushes -> restart proceeds.
    gate.send(Ok(())).unwrap();
    for _ in 0..10 {
        cx.run_until_parked();
        write_queued(&writes, &checkpoints);
    }
    assert_eq!(
        ready.get(),
        Some(true),
        "update restart must complete cleanly once post-save reopen finishes"
    );
    assert_eq!(
        cx.read(|cx| viewer.read(cx).restart_state(cx)),
        crate::viewport::RestartState::Ready
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn w45_update_restart_waits_for_two_dirty_tabs_in_two_windows(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("w45-save-reopen-two-windows");
    let store = Store::open(&root).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, writes) = mpsc::channel();
    let (shared1, shared2, gate1, gate2) = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        let (shared1, seed1) = seed_dirty_for_restart(&root, "w1.pdf", true, cx);
        let (shared2, seed2) = seed_dirty_for_restart(&root, "w2.pdf", true, cx);
        window::open(options.clone(), vec![seed1], None, cx);
        window::open(options, vec![seed2], None, cx);
        let gate1 = cx.global::<Session>().readers.push_open_gate();
        let gate2 = cx.global::<Session>().readers.push_open_gate();
        (shared1, shared2, gate1, gate2)
    });
    cx.run_until_parked();
    let handles = cx.read(workspaces);
    assert_eq!(handles.len(), 2);
    let (win1, win2) = (handles[0], handles[1]);
    let viewer1 = win1
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    let viewer2 = win2
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();

    let ready = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let ready = ready.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    for _ in 0..10 {
        cx.run_until_parked();
        write_queued(&writes, &checkpoints);
    }
    assert_eq!(
        cx.read(|cx| viewer1.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    assert_eq!(cx.read(|cx| viewer2.read(cx).dialog_kind()), None);

    // Save Window 1; Window 2 must wait until Window 1's post-save reopen finishes.
    cx.simulate_keystrokes(win1.window(), "down enter");
    cx.run_until_parked();
    assert!(!cx.read(|cx| shared1.read(cx).dirty()));
    assert_eq!(ready.get(), None);
    assert_eq!(
        cx.read(|cx| viewer2.read(cx).dialog_kind()),
        None,
        "Window 2 must not be prompted until Window 1 settles"
    );

    // Finish Window 1 reopen -> Window 2 ConfirmClose opens.
    gate1.send(Ok(())).unwrap();
    for _ in 0..10 {
        cx.run_until_parked();
        write_queued(&writes, &checkpoints);
    }
    assert_eq!(ready.get(), None);
    assert_eq!(
        cx.read(|cx| viewer2.read(cx).dialog_kind()),
        Some("confirm-close"),
        "Window 2 ConfirmClose must open once Window 1 finishes reopening"
    );

    // Save Window 2; restart waits on Window 2's reopen, then completes once it finishes.
    cx.simulate_keystrokes(win2.window(), "down enter");
    cx.run_until_parked();
    assert!(!cx.read(|cx| shared2.read(cx).dirty()));
    assert_eq!(ready.get(), None);

    gate2.send(Ok(())).unwrap();
    for _ in 0..10 {
        cx.run_until_parked();
        write_queued(&writes, &checkpoints);
    }
    assert_eq!(
        ready.get(),
        Some(true),
        "both windows must settle before update restart completes"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn w45_update_restart_holds_on_edit_or_draft_during_reopen_wait(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("w45-save-reopen-edit-during-wait");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };

    // Subcase A: a new committed edit arrives during the post-save reopen wait -> stays open (false).
    let (shared_a, gate_a) = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        let (shared, seed) = seed_dirty_for_restart(&root, "edit-wait.pdf", true, cx);
        window::open(options, vec![seed], None, cx);
        let gate = cx.global::<Session>().readers.push_open_gate();
        (shared, gate)
    });
    cx.run_until_parked();
    let handle_a = cx.read(|cx| workspaces(cx)[0]);
    let ready_a = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let ready = ready_a.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes(handle_a.window(), "down enter");
    cx.run_until_parked();
    assert_eq!(ready_a.get(), None);

    // Apply a new edit while the reopen wait is in flight.
    cx.update(|cx| {
        shared_a.update(cx, |doc, cx| {
            let mut note =
                crate::pilot_edit::NoteDraft::sticky(0, page, [90., 220.], "#38bdf8").unwrap();
            note.text = "New edit during wait".into();
            doc.edits.as_mut().unwrap().accept_sticky(note).unwrap();
            cx.notify();
        });
    });
    gate_a.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert_eq!(
        ready_a.get(),
        Some(false),
        "new edit during reopen wait must hold restart so the app stays open"
    );
    assert!(
        cx.read(|cx| shared_a.read(cx).dirty()),
        "new edit made during wait must remain intact"
    );

    // Subcase B: a new half-typed note draft appears during the wait -> stays open (false).
    let gate_b = cx.update(|cx| cx.global::<Session>().readers.push_open_gate());
    let viewer_a = handle_a
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    let ready_b = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let ready = ready_b.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes(handle_a.window(), "down enter");
    cx.run_until_parked();
    assert_eq!(ready_b.get(), None);

    cx.update(|cx| {
        viewer_a.update(cx, |viewer, cx| {
            let mut draft =
                crate::pilot_edit::NoteDraft::sticky(0, page, [120., 260.], "#ffd400").unwrap();
            draft.text = "Half-typed draft during wait".into();
            viewer.restore_note_for_test(draft, cx);
        });
    });
    gate_b.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert_eq!(
        ready_b.get(),
        Some(false),
        "new note draft during reopen wait must hold restart so the app stays open"
    );
    assert_eq!(
        cx.read(|cx| viewer_a.read(cx).note_draft(cx).map(|d| d.text)),
        Some("Half-typed draft during wait".into()),
        "draft opened during wait must stay preserved"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn w45_update_restart_holds_on_reopen_failure(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("w45-save-reopen-fail");
    let gate_fail = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        let (_shared, seed) = seed_dirty_for_restart(&root, "reopen-fail.pdf", true, cx);
        window::open(options, vec![seed], None, cx);
        cx.global::<Session>().readers.push_open_gate()
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);

    let ready_fail = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let ready = ready_fail.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes(handle.window(), "down enter");
    cx.run_until_parked();
    assert_eq!(ready_fail.get(), None);

    gate_fail
        .send(Err(crate::engine::Error::new(
            "open-failed",
            "simulated reopen failure",
        )))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        ready_fail.get(),
        Some(false),
        "reopen failure must hold update restart instead of restarting"
    );
    assert!(cx.read(|cx| cx.global::<Session>().restarting.is_none()));

    // The view still shows the bytes before the Save. Its notice offers to read the new ones.
    let viewer = handle
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    let toast = viewer
        .update(cx, |viewer, cx| viewer.notice(cx))
        .expect("the failed reopen is reported");
    let retry = toast
        .actions
        .iter()
        .find(|action| action.id.as_ref() == "reopen-retry")
        .expect("the notice offers Retry");
    handle
        .update(cx, |_, window, cx| (retry.on_click)(window, cx))
        .unwrap();
    cx.run_until_parked();
    let (behind, notice) = viewer.update(cx, |viewer, cx| {
        let shared = viewer.shared().unwrap().read(cx).generation;
        (shared != viewer.shown_generation(), viewer.notice(cx))
    });
    assert!(!behind, "Retry reads the saved bytes");
    assert!(notice.is_none());

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn w45_update_restart_holds_on_reopen_timeout(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("w45-save-reopen-timeout");
    let gate_hang = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        let (_shared, seed) = seed_dirty_for_restart(&root, "reopen-timeout.pdf", true, cx);
        window::open(options, vec![seed], None, cx);
        cx.global::<Session>().readers.push_open_gate()
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);

    let ready_timeout = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let ready = ready_timeout.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes(handle.window(), "down enter");
    cx.run_until_parked();
    assert_eq!(ready_timeout.get(), None);

    cx.background_executor
        .advance_clock(UPDATE_RESTART_REOPEN_TIMEOUT);
    cx.run_until_parked();
    assert_eq!(
        ready_timeout.get(),
        Some(false),
        "exceeding the bounded reopen wait must hold update restart"
    );
    assert!(cx.read(|cx| cx.global::<Session>().restarting.is_none()));

    // Releasing the hung reopen later must not restart.
    gate_hang.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert_eq!(ready_timeout.get(), Some(false));

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn w45_update_restart_save_failure_cancels_restart_and_keeps_edits(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("w45-save-failure");
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        // fake_publish=false + store=None makes SaveTicket::run fail cleanly with "store" error.
        let (shared, seed) = seed_dirty_for_restart(&root, "save-fail.pdf", false, cx);
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = handle
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();

    let ready = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let ready = ready.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );

    cx.simulate_keystrokes(handle.window(), "down enter");
    cx.run_until_parked();

    assert_eq!(
        ready.get(),
        None,
        "Save failure cancels update restart via cancel_update_restart instead of proceeding"
    );
    assert!(
        cx.read(|cx| cx.global::<Session>().restarting.is_none()),
        "Save failure must clear pending restart state"
    );
    assert!(
        cx.read(|cx| shared.read(cx).dirty()),
        "Save failure must keep the user's unsaved edits"
    );
    let has_error_toast = cx.read(|cx| {
        viewer
            .read(cx)
            .collect_toasts("tab-1", &viewer, cx)
            .iter()
            .any(|t| t.tone == crate::ui::ToastTone::Error)
    });
    assert!(
        has_error_toast,
        "Save failure during UpdateRestart must surface a visible error toast"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn quit_and_close_window_save_succeed_even_while_reopen_is_gated(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("quit-close-window-save-reopen");
    let (shared1, shared2, _gate1, _gate2) = cx.update(|cx| {
        let options = test_session(cx);
        let (shared1, seed1) = seed_dirty_for_restart(&root, "close-win.pdf", true, cx);
        let (shared2, seed2) = seed_dirty_for_restart(&root, "quit-win.pdf", true, cx);
        window::open(options.clone(), vec![seed1], None, cx);
        window::open(options, vec![seed2], None, cx);
        // Keep both reopen gates held to prove Close Window and Quit do not block on reopening().
        let gate1 = cx.global::<Session>().readers.push_open_gate();
        let gate2 = cx.global::<Session>().readers.push_open_gate();
        (shared1, shared2, gate1, gate2)
    });
    cx.run_until_parked();
    let handles = cx.read(workspaces);
    assert_eq!(handles.len(), 2);
    let (win1, win2) = (handles[0], handles[1]);

    // 1. Close Window on Window 1 -> ConfirmClose -> Save changes -> closes cleanly.
    win1.update(cx, |_, window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::CloseWindow), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.simulate_keystrokes(win1.window(), "down enter");
    cx.run_until_parked();
    assert!(!cx.read(|cx| shared1.read(cx).dirty()));
    assert_eq!(
        cx.read(workspaces).len(),
        1,
        "Close Window with Save changes must close Window 1 cleanly without blocking on reopening()"
    );

    // 2. Quit with Window 2 dirty -> ConfirmClose -> Save changes -> closes Window 2 and finishes quit.
    cx.update(quit);
    cx.run_until_parked();
    cx.simulate_keystrokes(win2.window(), "down enter");
    cx.run_until_parked();
    assert!(!cx.read(|cx| shared2.read(cx).dirty()));
    assert_eq!(
        cx.read(workspaces).len(),
        0,
        "Quit with Save changes must close remaining window cleanly without blocking on reopening()"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn unchanged_open_note_closes_quits_and_restarts_without_prompt_while_half_typed_catches_all(
    cx: &mut gpui::TestAppContext,
) {
    use crate::history::annotations::{Entity, Identity, Kind};
    use serde_json::json;

    let root = crate::store::testing::scratch("unchanged-open-note-lifecycle");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let saved_note = Entity {
        identity: Identity {
            id: "note-read-1".into(),
            pdf_ref: Some("pdf-note-read-1".into()),
        },
        kind: Kind::Note,
        page_index: 0,
        revision: 0,
        persisted_revision: 0,
        deleted: false,
        author: Some("Reviewer".into()),
        materialized: false,
        image_data: None,
        fields: json!({
            "contents": "Read only text",
            "position": { "left": 0.1, "top": 0.15, "width": 0.04, "height": 0.04 },
            "color": "#ffd400",
            "open": false,
        })
        .as_object()
        .unwrap()
        .clone(),
    };
    let make_seed = |name: &str, cx: &mut gpui::App| {
        let path = root.join(name);
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![saved_note.clone()], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        seed
    };
    let open_saved_note = |handle: WorkspaceHandle, cx: &mut gpui::TestAppContext| {
        let viewer = handle
            .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
            .unwrap();
        let draft = crate::pilot_edit::NoteDraft::editing(&saved_note).unwrap();
        handle
            .update(cx, |_, window, cx| {
                window.activate_window();
                viewer.update(cx, |v, cx| {
                    v.restore_note_for_test(draft, cx);
                    let focus = v.focus_handle(cx);
                    window.focus(&focus, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
        viewer
    };
    let undo_key = if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    };

    let options = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        options
    });

    // 1. Tab close: unchanged open note closes without prompting; half-typed prompts; undo back closes without prompting.
    cx.update(|cx| {
        let s1 = make_seed("tab-clean.pdf", cx);
        let s2 = make_seed("tab-dirty.pdf", cx);
        window::open(options.clone(), vec![s1, s2], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = open_saved_note(handle, cx);
    assert!(!cx.read(|cx| viewer.read(cx).unsaved(cx)));
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::Close), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        handle.update(cx, |w, _, _| w.agent_tabs().1.len()).unwrap(),
        1,
        "closing tab with unchanged open note must not prompt"
    );

    let viewer = open_saved_note(handle, cx);
    cx.simulate_keystrokes(handle.window(), "space d r a f t");
    cx.run_until_parked();
    assert!(cx.read(|cx| viewer.read(cx).unsaved(cx)));
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::Close), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close"),
        "closing tab with half-typed note must prompt"
    );
    // Cancel dialog, undo back to original text, then close tab without prompting.
    cx.simulate_keystrokes(handle.window(), "escape");
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| viewer.read(cx).dialog_kind()), None);
    handle
        .update(cx, |_, window, cx| {
            let focus = viewer.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        })
        .unwrap();
    cx.simulate_keystrokes(handle.window(), undo_key);
    cx.run_until_parked();
    assert!(!cx.read(|cx| viewer.read(cx).unsaved(cx)));
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::Close), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        handle
            .update(cx, |w, _, cx| {
                w.agent_tabs()
                    .1
                    .iter()
                    .all(|t| t.3.read(cx).vacant() && t.3.read(cx).dialog_kind().is_none())
            })
            .unwrap(),
        "closing last tab after undoing note back to saved text must close without prompting"
    );
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::CloseWindow), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.read(workspaces).len(), 0);

    // 2. Window close: unchanged closes without asking; half-typed asks; undo closes without asking.
    cx.update(|cx| {
        let s = make_seed("win-clean.pdf", cx);
        window::open(options.clone(), vec![s], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let _viewer = open_saved_note(handle, cx);
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::CloseWindow), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(workspaces).len(),
        0,
        "closing window with unchanged open note must not prompt"
    );

    cx.update(|cx| {
        let s = make_seed("win-dirty.pdf", cx);
        window::open(options.clone(), vec![s], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = open_saved_note(handle, cx);
    cx.simulate_keystrokes(handle.window(), "space d r a f t");
    cx.run_until_parked();
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::CloseWindow), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close"),
        "closing window with half-typed note must prompt"
    );
    cx.simulate_keystrokes(handle.window(), "escape");
    cx.run_until_parked();
    handle
        .update(cx, |_, window, cx| {
            let focus = viewer.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        })
        .unwrap();
    cx.simulate_keystrokes(handle.window(), undo_key);
    cx.run_until_parked();
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::CloseWindow), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(workspaces).len(),
        0,
        "closing window after undoing note back to saved text must not prompt"
    );

    // 3. Quit: unchanged quits without asking; half-typed asks; undo quits without asking.
    cx.update(|cx| {
        let s = make_seed("quit-clean.pdf", cx);
        window::open(options.clone(), vec![s], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let _viewer = open_saved_note(handle, cx);
    cx.update(quit);
    cx.run_until_parked();
    assert_eq!(
        cx.read(workspaces).len(),
        0,
        "quitting with unchanged open note must not prompt"
    );

    cx.update(|cx| {
        let s = make_seed("quit-dirty.pdf", cx);
        window::open(options.clone(), vec![s], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = open_saved_note(handle, cx);
    cx.simulate_keystrokes(handle.window(), "space d r a f t");
    cx.run_until_parked();
    cx.update(quit);
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close"),
        "quitting with half-typed note must prompt"
    );
    cx.simulate_keystrokes(handle.window(), "escape");
    cx.run_until_parked();
    handle
        .update(cx, |_, window, cx| {
            let focus = viewer.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        })
        .unwrap();
    cx.simulate_keystrokes(handle.window(), undo_key);
    cx.run_until_parked();
    cx.update(quit);
    cx.run_until_parked();
    assert_eq!(
        cx.read(workspaces).len(),
        0,
        "quitting after undoing note back to saved text must not prompt"
    );

    // 4. Update restart: unchanged allows restart; half-typed blocks & keeps text; undo allows restart.
    cx.update(|cx| {
        let s = make_seed("restart-note.pdf", cx);
        window::open(options, vec![s], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = open_saved_note(handle, cx);
    assert!(
        cx.read(can_restart),
        "unchanged open note must allow update restart"
    );
    let ready_clean = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let ready = ready_clean.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    cx.run_until_parked();
    assert_eq!(ready_clean.get(), Some(true));
    assert_ne!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );

    cx.simulate_keystrokes(handle.window(), "space d r a f t");
    cx.run_until_parked();
    assert!(
        !cx.read(can_restart),
        "half-typed note must hold update restart"
    );
    let ready_dirty = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let ready = ready_dirty.clone();
        begin_update_restart(move |written, _| ready.set(Some(written.is_ok())), cx);
    });
    cx.run_until_parked();
    assert_eq!(ready_dirty.get(), Some(false));
    assert_eq!(
        cx.read(|cx| viewer.read(cx).note_draft(cx).map(|d| d.text)),
        Some("Read only text draft".into())
    );

    cx.simulate_keystrokes(handle.window(), undo_key);
    cx.run_until_parked();
    assert!(
        cx.read(can_restart),
        "undoing half-typed text back to original must allow update restart again"
    );

    // 5. Emptying an existing note counts as unsaved on Close, Quit, and Update Restart.
    let select_all = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    cx.simulate_keystrokes(handle.window(), &format!("{select_all} backspace"));
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer.read(cx).note_draft(cx).map(|d| d.text)),
        Some(String::new())
    );
    assert!(
        cx.read(|cx| viewer.read(cx).unsaved(cx)),
        "emptying an existing note must mark the tab unsaved"
    );
    assert!(
        !cx.read(can_restart),
        "emptied existing note must hold update restart"
    );
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::CloseWindow), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close"),
        "closing window with emptied existing note must prompt"
    );
    cx.simulate_keystrokes(handle.window(), "escape");
    cx.run_until_parked();
    handle
        .update(cx, |_, window, cx| {
            let focus = viewer.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        })
        .unwrap();
    cx.simulate_keystrokes(handle.window(), undo_key);
    cx.run_until_parked();
    assert!(!cx.read(|cx| viewer.read(cx).unsaved(cx)));
    assert!(cx.read(can_restart));

    std::fs::remove_dir_all(root).unwrap();
}

fn start_with_old_folder(cx: &mut gpui::TestAppContext, path: PathBuf) -> oneshot::Receiver<()> {
    let (options, read) = cx.update(|cx| {
        let options = test_session(cx);
        let read = set_next_import(crate::store::installed::next::Notice::Moved(vec![path]), cx);
        (options, read.unwrap())
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    read
}

#[gpui::test]
fn next_folder_notice_requires_dismissal(cx: &mut gpui::TestAppContext) {
    let mut read = start_with_old_folder(cx, PathBuf::from("/kept/EVB Viewer Next moved 1"));
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let toasts = cx.read(|cx| handle.read(cx).unwrap().toasts());
    cx.read(|cx| {
        let host = toasts.read(cx);
        assert_eq!(host.ids().len(), 1);
        let item = host.item_for_test("next-import-notice").unwrap();
        assert_eq!(item.title.as_ref(), "EVB Viewer Next is now EVB Viewer");
        assert!(
            item.description
                .as_ref()
                .unwrap()
                .contains("EVB Viewer Next moved 1")
        );
        assert_eq!(item.actions[0].label.as_ref(), "Show old folder");
    });
    assert_eq!(read.try_recv().unwrap(), None);
    handle
        .window()
        .update(cx, |_, window, cx| {
            toasts.update(cx, |host, cx| {
                assert!(host.dismiss("next-import-notice", window, cx))
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(read.try_recv().unwrap(), Some(()));
}

#[gpui::test]
fn next_folder_notice_survives_window_close(cx: &mut gpui::TestAppContext) {
    let mut read = start_with_old_folder(cx, PathBuf::from("/kept/EVB Viewer Next moved 1"));
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let open = |cx: &mut App| {
        window::open(
            cx.global::<Session>().options.clone(),
            vec![Seed::blank()],
            None,
            cx,
        )
    };
    cx.update(open);
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| workspaces(cx).len()), 2);
    handle
        .window()
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    let other = cx.read(|cx| workspaces(cx)[0]);
    assert!(cx.read(|cx| {
        other
            .read(cx)
            .unwrap()
            .toasts()
            .read(cx)
            .contains("next-import-notice")
    }));
    other
        .window()
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert_eq!(read.try_recv().unwrap(), None);
    cx.update(open);
    cx.run_until_parked();
    let reopened = cx.read(|cx| workspaces(cx)[0]);
    let toasts = cx.read(|cx| reopened.read(cx).unwrap().toasts());
    assert!(cx.read(|cx| toasts.read(cx).contains("next-import-notice")));
    reopened
        .window()
        .update(cx, |_, window, cx| {
            toasts.update(cx, |host, cx| host.dismiss_all(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(read.try_recv().unwrap(), Some(()));
    reopened
        .window()
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.update(open);
    cx.run_until_parked();
    assert!(!cx.read(|cx| {
        workspaces(cx)[0]
            .read(cx)
            .unwrap()
            .toasts()
            .read(cx)
            .contains("next-import-notice")
    }));
}

#[gpui::test]
fn next_folder_notice_releases_completion_on_reveal(cx: &mut gpui::TestAppContext) {
    let old = tempfile::tempdir().unwrap();
    let mut read = start_with_old_folder(cx, old.path().to_owned());
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let toasts = cx.read(|cx| handle.read(cx).unwrap().toasts());
    let show = cx.read(|cx| {
        toasts
            .read(cx)
            .item_for_test("next-import-notice")
            .unwrap()
            .actions[0]
            .on_click
            .clone()
    });
    handle
        .window()
        .update(cx, |_, window, cx| show(window, cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(read.try_recv().unwrap(), Some(()));
    assert!(!cx.read(|cx| toasts.read(cx).contains("next-import-notice")));
}

#[gpui::test]
fn next_completion_is_recorded_at_paint_and_only_offers_an_installed_app(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::installed::next::Notice;
    let dir = tempfile::tempdir().unwrap();
    use evb_updater::successor::NextApp;
    let record = dir.path().join("native-migration/next-1.told");
    std::fs::create_dir(record.parent().unwrap()).unwrap();
    let options = cx.update(test_session);
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let toasts = cx.read(|cx| handle.read(cx).unwrap().toasts());
    cx.update(|cx| {
        tell_about_next_app(
            Notice::Complete {
                advice: None,
                marks: vec![record.clone()],
            },
            cx,
        );
        assert!(!record.exists());
    });
    cx.run_until_parked();
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert!(record.exists());
    cx.read(|cx| {
        let item = toasts.read(cx).item_for_test("next-moved-notice").unwrap();
        assert_eq!(
            item.title.as_ref(),
            "Your work from EVB Viewer Next is now in EVB Viewer."
        );
        assert!(item.description.is_none());
        assert!(item.actions.is_empty() && item.copy_text.is_none());
    });
    cx.update(|cx| {
        tell_about_next_app(
            Notice::Complete {
                advice: Some(NextApp::Installed(dir.path().to_owned())),
                marks: vec![],
            },
            cx,
        );
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let item = toasts.read(cx).item_for_test("next-app-notice").unwrap();
        assert_eq!(
            item.actions.len() + usize::from(item.copy_text.is_some()),
            1
        );
        #[cfg(target_os = "macos")]
        {
            assert_eq!(item.actions[0].label.as_ref(), "Show in Finder");
            assert!(
                item.description
                    .as_deref()
                    .unwrap()
                    .contains("Check for your own files")
            );
        }
        #[cfg(windows)]
        assert_eq!(item.actions[0].label.as_ref(), "Installed apps");
        #[cfg(target_os = "linux")]
        assert_eq!(
            item.copy_text.as_deref(),
            Some("sudo apt remove evb-viewer-next")
        );
    });
    for (advice, action, reason) in [
        (
            NextApp::CheckFolder(dir.path().to_owned()),
            "Open folder",
            "items the app didn’t install",
        ),
        (
            NextApp::Unreadable(dir.path().to_owned()),
            "Open folder",
            "could not check",
        ),
        (
            NextApp::Hidden(dir.path().to_owned()),
            "Show in Finder",
            "hidden copy",
        ),
    ] {
        cx.update(|cx| {
            tell_about_next_app(
                Notice::Complete {
                    advice: Some(advice),
                    marks: vec![],
                },
                cx,
            )
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let item = toasts.read(cx).item_for_test("next-app-notice").unwrap();
            assert_eq!(item.actions.len(), 1);
            assert_eq!(item.actions[0].label.as_ref(), action);
            let message = item.description.as_deref().unwrap();
            assert!(message.contains(dir.path().to_str().unwrap()));
            assert!(message.contains(reason));
            assert!(!message.contains("You can delete"));
            assert!(item.copy_text.is_none());
        });
    }
    // Advice has its own slot and cannot replace a queued move confirmation.
    cx.read(|cx| {
        let item = toasts.read(cx).item_for_test("next-moved-notice").unwrap();
        assert!(item.description.is_none() && item.actions.is_empty() && item.copy_text.is_none());
    });
}

#[gpui::test]
fn next_removal_advice_adds_default_hint_and_settings_action_when_not_default(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::installed::next::Notice;
    use evb_updater::successor::NextApp;

    let dir = tempfile::tempdir().unwrap();
    let options = cx.update(|cx| {
        let options = test_session(cx);
        crate::default_app::install_for_test(true, crate::default_app::Status::NotDefault, cx);
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();

    let handle = cx.read(|cx| workspaces(cx)[0]);
    cx.update(|cx| {
        tell_about_next_app(
            Notice::Complete {
                advice: None,
                marks: vec![],
            },
            cx,
        );
        tell_about_next_app(
            Notice::Complete {
                advice: Some(NextApp::Installed(dir.path().to_owned())),
                marks: vec![],
            },
            cx,
        );
    });
    cx.run_until_parked();

    // No OS query is issued when rendering the advice notice.
    assert_eq!(
        cx.read(crate::default_app::refresh_requests_for_test),
        0,
        "removal advice must reuse cached default-app status without querying the OS"
    );

    let open_settings = cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts();
        let host = toasts.read(cx);
        let moved = host.item_for_test("next-moved-notice").unwrap();
        assert!(moved.description.is_none() && moved.actions.is_empty());

        let item = host.item_for_test("next-app-notice").unwrap();
        let message = item.description.as_deref().unwrap();
        assert!(
            message.contains(
                "Before removing it, choose EVB Viewer for PDF files in Settings > General."
            ),
            "unexpected removal notice message: {message}"
        );
        #[cfg(target_os = "linux")]
        {
            assert!(message.ends_with("\nsudo apt remove evb-viewer-next"));
            assert_eq!(
                item.copy_text.as_deref(),
                Some("sudo apt remove evb-viewer-next")
            );
        }
        let action = item
            .actions
            .iter()
            .find(|action| action.id.as_ref() == "open-settings")
            .expect("NotDefault removal notice must include Open Settings action");
        assert_eq!(action.label.as_ref(), "Open Settings");
        action.on_click.clone()
    });

    // Clicking Open Settings opens the existing Settings page and keeps the removal advice visible.
    handle
        .window()
        .update(cx, |_, window, cx| {
            open_settings(window, cx);
        })
        .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let workspace = handle.read(cx).unwrap();
        assert!(
            workspace.toasts().read(cx).contains("next-app-notice"),
            "removal advice stays visible after opening Settings"
        );
        assert!(
            workspace
                .agent_tabs()
                .1
                .iter()
                .any(|(_, _, _, viewer)| viewer.read(cx).is_settings_page()),
            "Open Settings action must open the Settings page"
        );
    });

    // Every shipped language translates the extra sentence with EVB Viewer and PDF.
    for (index, (code, _)) in crate::shell::catalog::LANGUAGES.iter().enumerate() {
        let strings = crate::shell::catalog::Strings::new(index);
        let text = strings.text("nextImport.chooseDefaultBeforeRemoving");
        assert!(
            text.contains("EVB Viewer") && text.contains("PDF"),
            "{code}: unexpected translation {text:?}"
        );
    }
}

#[gpui::test]
fn next_removal_advice_omits_default_hint_when_already_default(cx: &mut gpui::TestAppContext) {
    use crate::store::installed::next::Notice;
    use evb_updater::successor::NextApp;

    let dir = tempfile::tempdir().unwrap();
    let options = cx.update(|cx| {
        let options = test_session(cx);
        crate::default_app::install_for_test(true, crate::default_app::Status::Default, cx);
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();

    let handle = cx.read(|cx| workspaces(cx)[0]);
    cx.update(|cx| {
        tell_about_next_app(
            Notice::Complete {
                advice: Some(NextApp::Installed(dir.path().to_owned())),
                marks: vec![],
            },
            cx,
        );
    });
    cx.run_until_parked();

    assert_eq!(cx.read(crate::default_app::refresh_requests_for_test), 0);
    cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts();
        let item = toasts.read(cx).item_for_test("next-app-notice").unwrap();
        let message = item.description.as_deref().unwrap();
        assert!(!message.contains("Settings > General"));
        assert!(
            item.actions
                .iter()
                .all(|action| action.id.as_ref() != "open-settings")
        );
    });
}

#[gpui::test]
fn next_removal_advice_omits_default_hint_when_status_unknown(cx: &mut gpui::TestAppContext) {
    use crate::store::installed::next::Notice;
    use evb_updater::successor::NextApp;

    let dir = tempfile::tempdir().unwrap();
    let options = cx.update(|cx| {
        let options = test_session(cx);
        crate::default_app::install_for_test(true, crate::default_app::Status::Unknown, cx);
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();

    let handle = cx.read(|cx| workspaces(cx)[0]);
    cx.update(|cx| {
        tell_about_next_app(
            Notice::Complete {
                advice: Some(NextApp::Installed(dir.path().to_owned())),
                marks: vec![],
            },
            cx,
        );
    });
    cx.run_until_parked();

    assert_eq!(cx.read(crate::default_app::refresh_requests_for_test), 0);
    cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts();
        let item = toasts.read(cx).item_for_test("next-app-notice").unwrap();
        let message = item.description.as_deref().unwrap();
        assert!(!message.contains("Settings > General"));
        assert!(
            item.actions
                .iter()
                .all(|action| action.id.as_ref() != "open-settings")
        );
    });
}

/// The same words as for an export of this app.
#[gpui::test]
fn a_start_says_what_became_of_the_exports_of_next(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("export-recovery"), b"not a directory").unwrap();
    let mut exports = Exports::default();
    exports.roots.push(dir.path().to_owned());
    let options = cx.update(|cx| {
        let options = test_session(cx);
        set_next_exports(exports, cx);
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    let notices = cx.read(|cx| workspaces(cx)[0].read(cx).unwrap().notice_texts());
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("could not finish checking the files"));
}

#[gpui::test]
fn stable_import_startup_shows_single_toast_and_open_settings_button_opens_settings(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let stable = dir.path().join("EVB Viewer");
    let next = dir.path().join("EVB Viewer Next");
    let docs = dir.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::create_dir_all(stable.join("tessdata")).unwrap();
    let pdf = docs.join("guide.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    std::fs::write(
        stable.join("settings.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "version": 2,
            "theme": "dark",
            "authorName": "Grace Hopper"
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        stable.join("recentFiles.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "version": 1,
            "files": [{
                "originalPath": pdf.to_string_lossy(),
                "backend": "electron",
                "fileName": "guide.pdf",
                "timestamp": 1_700_000_000_000i64,
                "fileSize": 9
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    // First start: sync copies settings + recentFiles and sees tessdata/ -> ocr_pending = true.
    let first_outcome = crate::stable_import::run_sync(&stable, &next);
    assert_eq!(
        first_outcome.copied,
        vec![
            crate::stable_import::Part::Settings,
            crate::stable_import::Part::RecentFiles,
        ]
    );
    assert!(first_outcome.ocr_pending);

    let next_for_session = next.clone();
    let options = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().profile = Some(next_for_session);
        set_stable_import(first_outcome, cx);
        options
    });
    let start_options = options.clone();
    cx.spawn(async move |mut cx| start(start_options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();

    // Exactly one import toast, naming only what was actually copied (no OCR models copied).
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let open_action = cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts();
        let host = toasts.read(cx);
        let ids = host.ids();
        assert_eq!(
            ids.iter()
                .filter(|id| id.as_ref() == "stable-import-notice")
                .count(),
            1,
            "must show exactly one import toast"
        );
        let item = host
            .item_for_test("stable-import-notice")
            .expect("import toast present");
        assert_eq!(item.title.as_ref(), "Copied from EVB Viewer");
        assert_eq!(
            item.description.as_deref(),
            Some("Copied: settings, recent files.")
        );
        assert_eq!(item.actions.len(), 1);
        assert_eq!(item.actions[0].label.as_ref(), "Open Settings");
        item.actions[0].on_click.clone()
    });

    // Clicking "Open Settings" dismisses the toast and opens the Settings page.
    handle
        .window()
        .update(cx, |_, window, cx| {
            open_action(window, cx);
        })
        .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let workspace = handle.read(cx).unwrap();
        assert!(
            !workspace.toasts().read(cx).contains("stable-import-notice"),
            "Open Settings action must dismiss the import toast"
        );
        let has_settings = workspace
            .agent_tabs()
            .1
            .iter()
            .any(|(_, _, _, viewer)| viewer.read(cx).is_settings_page());
        assert!(has_settings, "Open Settings action must open Settings page");
    });

    // Second start copies nothing and produces no toast.
    let second_outcome = crate::stable_import::run_sync(&stable, &next);
    assert!(second_outcome.copied.is_empty());
    assert!(!second_outcome.ocr_pending);
    cx.update(|cx| {
        set_stable_import(second_outcome, cx);
    });
    cx.spawn(async move |mut cx| {
        finish_stable_import(&mut cx);
    })
    .detach();
    cx.run_until_parked();
    cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts();
        assert!(
            !toasts.read(cx).contains("stable-import-notice"),
            "second start must not show any import toast"
        );
    });
}

#[gpui::test]
fn stable_import_empty_summary_shows_no_toast(cx: &mut gpui::TestAppContext) {
    let options = cx.update(|cx| {
        let options = test_session(cx);
        set_stable_import(crate::stable_import::SyncOutcome::default(), cx);
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    cx.read(|cx| {
        let handle = workspaces(cx)[0];
        let toasts = handle.read(cx).unwrap().toasts();
        assert!(!toasts.read(cx).contains("stable-import-notice"));
    });
}

#[gpui::test]
fn default_app_offer_toast_respects_starts_rested_document_blockers_and_answers(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("sample.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n%%EOF\n").unwrap();

    let options = cx.update(|cx| {
        let options = test_session(cx);
        cx.set_global(Settings::load(Some(dir.path())));
        cx.global_mut::<Session>().profile = Some(dir.path().to_path_buf());
        // Simulate 2nd interactive start and NotDefault status.
        Settings::set_preference(
            crate::shell::settings::PreferenceEdit::DefaultViewerPrompt(
                crate::shell::settings::DefaultViewerPromptState {
                    starts: 2,
                    dismissals: 0,
                    last_dismissed_at_ms: None,
                    takeover_receipt: None,
                },
                false,
            ),
            cx,
        );
        crate::default_app::install_for_test(true, crate::default_app::Status::NotDefault, cx);
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();

    let handle = cx.read(|cx| workspaces(cx)[0]);

    // No open rested document yet -> offer must not show.
    cx.update(crate::default_app::maybe_show_offer);
    cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts();
        assert!(!toasts.read(cx).contains(crate::default_app::OFFER_TOAST_ID));
    });

    // Open a document while another notice is showing -> offer must stay blocked even after rest.
    let _keep = cx.read(|cx| {
        cx.global::<Session>().readers.inert_pdf_pages(
            pdf.clone(),
            vec![crate::layout::PageBox {
                view_box: [0., 0., 612., 792.],
                rotation: 0,
                user_unit: 1.,
            }],
        )
    });
    let opened = crate::viewport::Opened::open(
        pdf,
        None,
        cx.read(|cx| cx.global::<Session>().readers.clone()),
        None,
    )
    .expect("open inert pdf");
    cx.update(|cx| {
        let _ = handle.update(cx, |workspace, _, cx| {
            workspace.add_error_notice("another notice".into(), None, cx);
        });
        present(opened, false, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let viewer = handle
            .read(cx)
            .unwrap()
            .agent_tabs()
            .1
            .into_iter()
            .find(|(_, _, _, v)| v.read(cx).shared().is_some())
            .expect("opened document tab")
            .3
            .clone();
        viewer.update(cx, |v, _| v.set_rested_for_test(true));
        crate::default_app::maybe_show_offer(cx);
    });
    cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts();
        assert!(
            !toasts.read(cx).contains(crate::default_app::OFFER_TOAST_ID),
            "another notice must block the default-app offer toast"
        );
    });

    // Clear the blocking notice -> offer toast appears with EVB Viewer Next wording and buttons.
    let toasts = cx.read(|cx| handle.read(cx).unwrap().toasts());
    handle
        .window()
        .update(cx, |_, window, cx| {
            toasts.update(cx, |host, cx| {
                host.dismiss_all(window, cx);
            });
        })
        .unwrap();
    let (dismiss_x, dont_ask) = cx.update(|cx| {
        assert_eq!(
            default_app_offer_target(cx).map(|(_, rested, blocker)| (rested, blocker)),
            Some((true, false)),
            "expected rested document and no blockers"
        );
        crate::default_app::maybe_show_offer(cx);
        let toasts = handle.read(cx).unwrap().toasts();
        let host = toasts.read(cx);
        let item = host
            .item_for_test(crate::default_app::OFFER_TOAST_ID)
            .expect("default-app offer toast must appear");
        assert!(
            item.description
                .as_deref()
                .is_some_and(|d| d.contains(crate::version::product_name())),
            "toast description must name the app: {:?}",
            item.description
        );
        assert_eq!(item.actions.len(), 2);
        assert_eq!(item.actions[0].label.as_ref(), "Set as Default");
        assert!(item.actions[0].is_primary());
        assert_eq!(item.actions[1].label.as_ref(), "Don't Ask Again");
        assert!(!item.actions[1].is_primary());
        (
            item.on_dismiss.clone().expect("X callback"),
            item.actions[1].on_click.clone(),
        )
    });

    // Simulate X (Not Now): records dismissal count + timestamp, does NOT suppress yet.
    handle
        .window()
        .update(cx, |_, window, cx| {
            dismiss_x(window, cx);
        })
        .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let active = &cx.global::<Settings>().active;
        assert!(!active.suppress_default_viewer_prompt);
        assert_eq!(active.default_viewer_prompt.dismissals, 1);
        assert!(active.default_viewer_prompt.last_dismissed_at_ms.is_some());
    });

    // Simulate clicking "Don't Ask Again": sets suppressDefaultViewerPrompt = true.
    handle
        .window()
        .update(cx, |_, window, cx| {
            dont_ask(window, cx);
        })
        .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let active = &cx.global::<Settings>().active;
        assert!(active.suppress_default_viewer_prompt);
        let toasts = handle.read(cx).unwrap().toasts();
        assert!(!toasts.read(cx).contains(crate::default_app::OFFER_TOAST_ID));
    });
}

#[gpui::test]
fn a_crash_is_asked_about_once_and_the_answer_is_kept(cx: &mut gpui::TestAppContext) {
    use crate::crash_report::{self, Consent};
    let dir = tempfile::tempdir().unwrap();
    let reports = dir.path().join("crash-reports");
    let options = cx.update(|cx| {
        let options = test_session(cx);
        cx.set_global(Settings::load(Some(dir.path())));
        cx.global_mut::<Session>().profile = Some(dir.path().to_path_buf());
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let toasts = cx.read(|cx| handle.read(cx).unwrap().toasts());

    // Nothing crashed: no question.
    let (wake, woken) = futures::channel::mpsc::unbounded();
    cx.update(|cx| crash_report::watch((reports.clone(), woken), cx));
    cx.run_until_parked();
    assert!(!cx.read(|cx| toasts.read(cx).contains(crash_report::QUESTION)));

    crash_report::tests::crash_in(&reports);
    wake.unbounded_send(()).unwrap();
    cx.run_until_parked();
    let refuse = cx.read(|cx| {
        let host = toasts.read(cx);
        let item = host
            .item_for_test(crash_report::QUESTION)
            .expect("the question");
        assert_eq!(item.actions.len(), 2);
        assert!(item.actions[0].is_primary());
        assert!(!item.dismissible);
        item.actions[1].on_click.clone()
    });
    assert!(reports.exists(), "a report waits for the answer");

    handle
        .window()
        .update(cx, |_, window, cx| refuse(window, cx))
        .unwrap();
    wake.unbounded_send(()).unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(
            cx.global::<Settings>().active.error_reports,
            Consent::Denied
        );
        assert!(!toasts.read(cx).contains(crash_report::QUESTION));
    });
    assert!(!reports.exists(), "a refusal deletes the report");
}

#[gpui::test]
fn explorer_adds_to_the_same_list_while_an_earlier_picture_is_being_identified(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("1");
    let second = dir.path().join("2.jpg");
    std::fs::write(&first, b"\x89PNG\r\n\x1a\n").unwrap();
    std::fs::write(&second, b"picture").unwrap();
    let options = cx.update(test_session);
    cx.update(|cx| window::open(options, vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    // Both deferred deliveries run before the foreground task can finish the first probe.
    cx.update(|cx| {
        combine(vec![first], cx);
        combine(vec![second], cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let tabs = workspaces(cx)[0].read(cx).unwrap().agent_tabs().1;
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].3.read(cx).combine_names_for_test(), ["1", "2.jpg"]);
    });
}

#[gpui::test]
fn pictures_from_explorer_join_one_combine_list(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let pictures: Vec<_> = ["10.png", "2.jpg", "1.tif"]
        .iter()
        .map(|name| dir.path().join(name))
        .collect();
    for picture in &pictures {
        std::fs::write(picture, b"picture").unwrap();
    }
    let options = cx.update(test_session);
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    for picture in &pictures {
        cx.update(|cx| combine(vec![picture.clone()], cx));
        cx.run_until_parked();
    }
    cx.read(|cx| {
        let windows = workspaces(cx);
        assert_eq!(windows.len(), 1);
        let lists: Vec<_> = windows[0]
            .read(cx)
            .unwrap()
            .agent_tabs()
            .1
            .into_iter()
            .map(|(_, _, _, viewer)| viewer.read(cx).combine_names_for_test())
            .collect();
        assert_eq!(lists, [["1.tif", "2.jpg", "10.png"]]);
    });
}

#[gpui::test]
fn a_selection_from_explorer_stays_in_one_list_when_the_focus_changes(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let picture = |name: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, b"picture").unwrap();
        path
    };
    let options = cx.update(test_session);
    cx.update(|cx| window::open(options.clone(), vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    let first = cx.read(|cx| workspaces(cx)[0]);
    cx.update(|cx| window::open(options, vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    let second = cx.read(|cx| {
        let windows = workspaces(cx);
        assert_eq!(windows.len(), 2);
        windows
            .into_iter()
            .find(|window| window.window_id() != first.window_id())
            .unwrap()
    });
    let focus = |window: WorkspaceHandle, cx: &mut gpui::TestAppContext| {
        window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
    };
    let send = |name: &str, cx: &mut gpui::TestAppContext| {
        let path = picture(name);
        cx.update(|cx| combine(vec![path], cx));
        cx.run_until_parked();
    };
    let lists = |window: WorkspaceHandle, cx: &gpui::TestAppContext| {
        cx.read(|cx| {
            let tabs = window.read(cx).unwrap().agent_tabs().1;
            tabs.into_iter()
                .map(|(_, _, _, viewer)| viewer.read(cx).combine_names_for_test())
                .filter(|names| !names.is_empty())
                .collect::<Vec<_>>()
        })
    };

    focus(first, cx);
    send("10.png", cx);
    // The user goes to the other window while the rest of the selection arrives.
    focus(second, cx);
    send("2.png", cx);
    cx.read(|cx| {
        let active = cx.active_window().unwrap();
        assert_eq!(
            active.window_id(),
            second.window_id(),
            "the user stays there"
        );
    });
    // Several files at once are no part of that selection and do not end it.
    let batch = ["a.png", "b.png"].map(picture).to_vec();
    cx.update(|cx| combine(batch, cx));
    cx.run_until_parked();
    assert_eq!(lists(second, cx), [["a.png", "b.png"]]);
    cx.executor().advance_clock(COMBINE_PAUSE / 2);
    send("1.png", cx);
    assert_eq!(lists(first, cx), [["1.png", "2.png", "10.png"]]);
    assert_eq!(lists(second, cx), [["a.png", "b.png"]]);

    // A later selection goes to the window in front.
    cx.executor().advance_clock(COMBINE_PAUSE);
    cx.run_until_parked();
    send("later.png", cx);
    assert_eq!(lists(first, cx), [["1.png", "2.png", "10.png"]]);
    assert_eq!(lists(second, cx), [["a.png", "b.png", "later.png"]]);
}

#[gpui::test]
fn pictures_from_outside_go_to_the_combine_list_in_view(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let send = |names: &[&str], cx: &mut gpui::TestAppContext| {
        let paths = names
            .iter()
            .map(|name| {
                let path = dir.path().join(name);
                std::fs::write(&path, b"picture").unwrap();
                path
            })
            .collect();
        cx.update(|cx| combine(paths, cx));
        cx.run_until_parked();
    };
    let options = cx.update(test_session);
    cx.update(|cx| window::open(options, vec![Seed::blank()], None, cx));
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    send(&["a.png", "b.png"], cx);
    // A second list, as one opens while the first is making its PDF.
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::NewTab), cx);
        })
        .unwrap();
    cx.run_until_parked();
    handle
        .update(cx, |workspace, window, cx| {
            let viewer = workspace.active_viewer().cloned().unwrap();
            assert!(!viewer.read(cx).is_combine_page());
            viewer.update(cx, |viewer, cx| viewer.open_combine_page(window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    send(&["c.png", "d.png"], cx);
    let lists: Vec<_> = cx.read(|cx| {
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        tabs.into_iter()
            .map(|(_, _, _, viewer)| viewer.read(cx).combine_names_for_test())
            .collect()
    });
    assert_eq!(lists, [["a.png", "b.png"], ["c.png", "d.png"]]);
}

type SplitPane = (String, String, Entity<crate::viewport::Viewer>);

/// Helper: opens a window with two multi-page PDFs split side-by-side
/// (Pane A left, Pane B right) with Pane A active.
pub(crate) fn two_pane_pdf_split(
    root: &std::path::Path,
    cx: &mut gpui::TestAppContext,
) -> (
    WorkspaceHandle,
    gpui::VisualTestContext,
    SplitPane,
    SplitPane,
) {
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path_a = root.join("alpha.pdf");
    let path_b = root.join("beta.pdf");
    std::fs::write(&path_a, b"%PDF-1.4\n%alpha\n").unwrap();
    std::fs::write(&path_b, b"%PDF-1.4\n%beta\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        let opened_a = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path_a.clone(), vec![page; 3]);
        let rev_a = crate::engine::file_revision(&path_a).unwrap();
        let mut edits_a = PilotEdit::new(path_a.clone(), None);
        edits_a.import(vec![], &rev_a).unwrap();
        let shared_a = cx.new(|cx| SharedDocument::new(path_a.clone(), rev_a, Some(edits_a), cx));
        let mut seed_a = Seed::opened(Ok(opened_a));
        seed_a.tab.shared = Some(shared_a);

        let opened_b = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path_b.clone(), vec![page; 3]);
        let rev_b = crate::engine::file_revision(&path_b).unwrap();
        let mut edits_b = PilotEdit::new(path_b.clone(), None);
        edits_b.import(vec![], &rev_b).unwrap();
        let shared_b = cx.new(|cx| SharedDocument::new(path_b.clone(), rev_b, Some(edits_b), cx));
        let mut seed_b = Seed::opened(Ok(opened_b));
        seed_b.tab.shared = Some(shared_b);

        window::open(options, vec![seed_a, seed_b], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));
    view.run_until_parked();

    let (tab_a, tab_b) = handle
        .update(&mut view, |w, _, _| {
            let tabs = w.agent_tabs().1;
            (tabs[0].0.clone(), tabs[1].0.clone())
        })
        .unwrap();
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&tab_a, window, cx);
            w.choose_split_move_tab_for_test(&tab_b, window, cx);
            w.activate_tab(&tab_a, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    let (pane_a, viewer_a, pane_b, viewer_b) = handle
        .update(&mut view, |w, _, _| {
            let tabs = w.agent_tabs().1;
            let a = tabs.iter().find(|(id, ..)| *id == &tab_a).unwrap();
            let b = tabs.iter().find(|(id, ..)| *id == &tab_b).unwrap();
            (a.1.clone(), a.3.clone(), b.1.clone(), b.3.clone())
        })
        .unwrap();
    (
        handle,
        view,
        (pane_a, tab_a, viewer_a),
        (pane_b, tab_b, viewer_b),
    )
}

/// R17.1: one shared toolbar + one shared status bar entity across split panes,
/// observing only the active viewer. Scrolling or changing a tool in Pane A
/// never notifies WorkspaceWindow or re-renders inactive Pane B, and notifying
/// inactive Pane B never re-renders Pane A or the shared chrome.
#[gpui::test]
fn r17_1_shared_chrome_isolates_renders_and_binds_directly_to_active_pane(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("r17-1-render-isolation");
    let (handle, mut view, (pane_a, tab_a, viewer_a), (pane_b, tab_b, viewer_b)) =
        two_pane_pdf_split(&root, cx);

    // Geometry: Row 0 top strip -> Row 1 full-width toolbar -> Row 2 split panes -> Row 3 status bar.
    let top_strip = view
        .debug_bounds("workspace-top-strip")
        .expect("Row 0 top strip");
    let toolbar = view
        .debug_bounds("reader-toolbar")
        .expect("Row 1 shared toolbar");
    let status = view
        .debug_bounds("status-bar")
        .expect("Row 3 shared status bar");
    let content_a = view
        .debug_bounds(Box::leak(format!("content-{pane_a}").into_boxed_str()))
        .expect("Pane A content");
    let content_b = view
        .debug_bounds(Box::leak(format!("content-{pane_b}").into_boxed_str()))
        .expect("Pane B content");
    assert!(top_strip.bottom() <= toolbar.top() + gpui::px(1.));
    assert!(toolbar.bottom() <= content_a.top() + gpui::px(1.));
    assert!(toolbar.bottom() <= content_b.top() + gpui::px(1.));
    assert!(content_a.bottom() <= status.top() + gpui::px(1.));
    assert!(content_b.bottom() <= status.top() + gpui::px(1.));
    assert!(
        toolbar.size.width >= content_a.size.width + content_b.size.width,
        "shared toolbar ({:?}) must span both split panes ({:?} + {:?})",
        toolbar.size.width,
        content_a.size.width,
        content_b.size.width
    );

    // Track WorkspaceWindow notifications.
    let workspace_notifies = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let _workspace_sub = {
        let counter = workspace_notifies.clone();
        handle
            .update(&mut view, |_, _, cx| {
                let entity = cx.entity();
                cx.observe(&entity, move |_, _, _| {
                    counter.set(counter.get() + 1);
                })
            })
            .unwrap()
    };

    // Stabilize initial layout frames.
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.update(|window, cx| window.draw(cx).clear(cx));

    let snap = |view: &mut gpui::VisualTestContext| {
        let wn = workspace_notifies.get();
        let a = view.read(|cx| viewer_a.read(cx).render_count());
        let b = view.read(|cx| viewer_b.read(cx).render_count());
        let (tb, sb) = handle
            .update(view, |w, _, cx| {
                (
                    w.chrome().toolbar_renders(cx),
                    w.chrome().status_bar_renders(cx),
                )
            })
            .unwrap();
        (wn, a, b, tb, sb)
    };

    // 1. Scroll within page 1 of active Pane A: WorkspaceWindow gets 0 notifies,
    //    inactive Pane B gets 0 renders, and unchanged shared chrome stays cached.
    let (wn0, a0, b0, tb0, sb0) = snap(&mut view);
    view.update(|_, cx| {
        viewer_a.update(cx, |v, cx| v.scroll_for_test(120., cx));
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (wn1, a1, b1, tb1, sb1) = snap(&mut view);
    assert_eq!(wn1, wn0, "scrolling Pane A must not notify WorkspaceWindow");
    assert!(a1 > a0, "active Pane A must render on scroll");
    assert_eq!(
        b1, b0,
        "scrolling Pane A must not re-render inactive Pane B"
    );
    assert_eq!(
        tb1, tb0,
        "within-page scroll must keep shared toolbar cached"
    );
    assert_eq!(
        sb1, sb0,
        "within-page scroll must keep shared status bar cached"
    );

    // 1b. Turn to page 2 in active Pane A: shared toolbar updates its page indicator while
    //     shared status bar (unchanged zoom and file metrics) stays cached.
    view.update(|window, cx| {
        viewer_a.update(cx, |v, cx| {
            v.run_action(
                crate::shell::commands::Action::NextPage,
                crate::shell::commands::Origin::Toolbar,
                window,
                cx,
            );
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (wn1b, a1b, b1b, tb1b, sb1b) = snap(&mut view);
    assert_eq!(
        wn1b, wn1,
        "turning page in Pane A must not notify WorkspaceWindow"
    );
    assert!(a1b > a1, "active Pane A must render on page turn");
    assert_eq!(
        b1b, b1,
        "turning page in Pane A must not re-render inactive Pane B"
    );
    assert!(tb1b > tb1, "shared toolbar must update on page turn");
    assert_eq!(
        sb1b, sb1,
        "uniform-page turn must keep shared status bar cached"
    );
    assert_eq!(view.read(|cx| viewer_a.read(cx).page_for_test()), 2);

    // 2. Change tool / zoom in active Pane A: acts only on Pane A, 0 notifies on WorkspaceWindow,
    //    0 renders on inactive Pane B.
    let zoom_a_before = view.read(|cx| viewer_a.read(cx).zoom_scale_for_test());
    let zoom_b_before = view.read(|cx| viewer_b.read(cx).zoom_scale_for_test());
    view.update(|window, cx| {
        viewer_a.update(cx, |v, cx| {
            v.run_action(
                crate::shell::commands::Action::Reader(crate::shell::catalog::Command::Zoom),
                crate::shell::commands::Origin::Toolbar,
                window,
                cx,
            );
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (wn2, a2, b2, tb2, sb2) = snap(&mut view);
    assert_eq!(
        wn2, wn1b,
        "tool/zoom change in Pane A must not notify WorkspaceWindow"
    );
    assert!(a2 > a1b, "active Pane A must render on zoom change");
    assert_eq!(
        b2, b1b,
        "tool/zoom change in Pane A must not re-render inactive Pane B"
    );
    assert!(tb2 > tb1b);
    assert!(sb2 > sb1b);
    assert!(view.read(|cx| viewer_a.read(cx).zoom_scale_for_test()) > zoom_a_before);
    assert_eq!(
        view.read(|cx| viewer_b.read(cx).zoom_scale_for_test()),
        zoom_b_before,
        "Pane A toolbar action must never mutate Pane B"
    );

    // 3. Inactive Pane B notifies (e.g. background tile): Pane A and shared chrome get 0 renders.
    view.update(|_, cx| {
        viewer_b.update(cx, |_, cx| cx.notify());
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (wn3, a3, b3, tb3, sb3) = snap(&mut view);
    assert_eq!(
        wn3, wn2,
        "inactive Pane B notify must not notify WorkspaceWindow"
    );
    assert_eq!(a3, a2, "inactive Pane B notify must not re-render Pane A");
    assert!(b3 > b2, "notified Pane B renders");
    assert_eq!(
        tb3, tb2,
        "inactive Pane B notify must not re-render shared toolbar"
    );
    assert_eq!(
        sb3, sb2,
        "inactive Pane B notify must not re-render shared status bar"
    );

    // 4. Switch active pane to Pane B: SharedChrome rebinds to viewer_b, and notifying Pane A
    //    now leaves Pane B and shared chrome untouched.
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&tab_b, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        handle
            .update(&mut view, |w, _, cx| {
                w.chrome().bound_viewer(cx).map(|v| v.entity_id())
            })
            .unwrap(),
        Some(viewer_b.entity_id())
    );
    let (_, _, b4, tb4, sb4) = snap(&mut view);
    view.update(|_, cx| {
        viewer_a.update(cx, |_, cx| cx.notify());
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (_, _, b5, tb5, sb5) = snap(&mut view);
    assert_eq!(
        b5, b4,
        "inactive Pane A notify must not re-render active Pane B"
    );
    assert_eq!(tb5, tb4, "shared toolbar must unbind Pane A on switch");
    assert_eq!(sb5, sb4, "shared status bar must unbind Pane A on switch");

    let _ = tab_a;
    std::fs::remove_dir_all(root).unwrap();
}

/// Shared toolbar and status bar skip unchanged scroll frames, still update on page turns,
/// mixed-size FitHeight zoom changes, tool changes, dirty edits, sidebar toggles, and survive
/// `free_rebuildable_caches` cleanly.
#[gpui::test]
fn shared_chrome_skips_unchanged_scroll_and_updates_on_visible_state_changes(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("shared-chrome-dirty-filter");
    let path = root.join("mixed-heights.pdf");
    std::fs::write(&path, b"%PDF-1.4\n%mixed\n").unwrap();
    let standard = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let tall = crate::layout::PageBox {
        view_box: [0., 0., 612., 1584.],
        rotation: 0,
        user_unit: 1.,
    };

    cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![standard, standard, tall]);
        let rev = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], &rev).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), rev, Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));
    view.run_until_parked();

    let viewer = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    for _ in 0..3 {
        view.update(|window, cx| window.draw(cx).clear(cx));
    }
    let chrome = |view: &mut gpui::VisualTestContext| {
        handle
            .update(view, |w, _, cx| {
                (
                    w.chrome().toolbar_renders(cx),
                    w.chrome().status_bar_renders(cx),
                )
            })
            .unwrap()
    };

    // 1. Multiple within-page scrolls keep both toolbar and status bar cached.
    let (tb0, sb0) = chrome(&mut view);
    for _ in 0..10 {
        view.update(|_, cx| {
            viewer.update(cx, |v, cx| v.scroll_for_test(15., cx));
        });
        view.update(|window, cx| window.draw(cx).clear(cx));
    }
    let (tb1, sb1) = chrome(&mut view);
    assert_eq!(tb1, tb0, "within-page scrolls must not repaint toolbar");
    assert_eq!(sb1, sb0, "within-page scrolls must not repaint status bar");

    // 2. Switch to FitHeight, then move to the double-height page 3: both toolbar and status bar
    //    must repaint because the FitHeight zoom percentage drops on page 3.
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.run_action(
                crate::shell::commands::Action::Reader(crate::shell::catalog::Command::FitHeight),
                crate::shell::commands::Origin::Toolbar,
                window,
                cx,
            );
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let zoom_p1 = view.read(|cx| viewer.read(cx).zoom_scale_for_test());
    let (tb2, sb2) = chrome(&mut view);
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.run_action(
                crate::shell::commands::Action::NextPage,
                crate::shell::commands::Origin::Toolbar,
                window,
                cx,
            );
            v.run_action(
                crate::shell::commands::Action::NextPage,
                crate::shell::commands::Origin::Toolbar,
                window,
                cx,
            );
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb3, sb3) = chrome(&mut view);
    assert_eq!(view.read(|cx| viewer.read(cx).page_for_test()), 3);
    assert!(view.read(|cx| viewer.read(cx).zoom_scale_for_test()) < zoom_p1 * 0.75);
    assert!(tb3 > tb2, "page 3 FitHeight turn must repaint toolbar");
    assert!(
        sb3 > sb2,
        "mixed-height FitHeight zoom change must repaint status bar"
    );

    // 3. Tool toggle repaints toolbar without needing status bar repaint.
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.run_action(
                crate::shell::commands::Action::Reader(crate::shell::catalog::Command::DragMode),
                crate::shell::commands::Origin::Toolbar,
                window,
                cx,
            );
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb4, sb4) = chrome(&mut view);
    assert!(tb4 > tb3, "toggling DragMode must repaint toolbar");
    assert_eq!(sb4, sb3, "toggling DragMode must keep status bar cached");

    // 4. Sidebar open repaints toolbar (toggle button + reading width change).
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| v.toggle_sidebar(window, cx));
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb5, _) = chrome(&mut view);
    assert!(tb5 > tb4, "opening sidebar must repaint toolbar");

    // 5. Free Memory clears rebuildable caches (including toolbar label widths) cleanly,
    //    and a subsequent mode change repaints the toolbar without needing a status bar repaint.
    view.update(|_, cx| {
        viewer.update(cx, |v, cx| {
            let _ = v.free_rebuildable_caches(cx);
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb6, sb6) = chrome(&mut view);
    view.update(|window, cx| {
        viewer.update(cx, |v, cx| {
            v.run_action(
                crate::shell::commands::Action::Reader(crate::shell::catalog::Command::TextSelect),
                crate::shell::commands::Origin::Toolbar,
                window,
                cx,
            );
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb7, sb7) = chrome(&mut view);
    assert!(
        tb7 > tb6,
        "toolbar must repaint cleanly after free_rebuildable_caches"
    );
    assert_eq!(
        sb7, sb6,
        "switching to TextSelect must keep status bar cached"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// Point 2 audit (#3840): sidebar page highlight and auto-follow must track continuous
/// scrolling (both normal and fast wheel flings) in the active pane, the inactive second
/// pane, and fullscreen.
#[gpui::test]
fn audit_3840_sidebar_page_highlight_follows_scroll_in_second_pane_and_fullscreen(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("audit-3840-sidebar-highlight");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path_a = root.join("pane-a.pdf");
    let path_b = root.join("pane-b.pdf");
    std::fs::write(&path_a, b"%PDF-1.4\n%a\n").unwrap();
    std::fs::write(&path_b, b"%PDF-1.4\n%b\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        let opened_a = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path_a.clone(), vec![page; 24]);
        let rev_a = crate::engine::file_revision(&path_a).unwrap();
        let mut edits_a = PilotEdit::new(path_a.clone(), None);
        edits_a.import(vec![], &rev_a).unwrap();
        let shared_a = cx.new(|cx| SharedDocument::new(path_a.clone(), rev_a, Some(edits_a), cx));
        let mut seed_a = Seed::opened(Ok(opened_a));
        seed_a.tab.shared = Some(shared_a);

        let opened_b = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path_b.clone(), vec![page; 24]);
        let rev_b = crate::engine::file_revision(&path_b).unwrap();
        let mut edits_b = PilotEdit::new(path_b.clone(), None);
        edits_b.import(vec![], &rev_b).unwrap();
        let shared_b = cx.new(|cx| SharedDocument::new(path_b.clone(), rev_b, Some(edits_b), cx));
        let mut seed_b = Seed::opened(Ok(opened_b));
        seed_b.tab.shared = Some(shared_b);

        window::open(options, vec![seed_a, seed_b], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_accessibility_activation();
    view.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(760.)));
    view.run_until_parked();

    // Split second tab into Pane B, then reactivate Pane A so Pane B is the inactive second pane.
    let (tab_a, viewer_a, tab_b, viewer_b) = handle
        .update(&mut view, |w, window, cx| {
            let tabs = w.agent_tabs().1;
            let tab_a = tabs[0].0.clone();
            let viewer_a = tabs[0].3.clone();
            let tab_b = tabs[1].0.clone();
            let viewer_b = tabs[1].3.clone();
            w.activate_tab(&tab_a, window, cx);
            w.choose_split_move_tab_for_test(&tab_b, window, cx);
            w.activate_tab(&tab_a, window, cx);
            (tab_a, viewer_a, tab_b, viewer_b)
        })
        .unwrap();
    view.run_until_parked();
    let pane_b_id = handle
        .update(&mut view, |w, _, _| {
            w.agent_tabs()
                .1
                .into_iter()
                .find(|(id, ..)| **id == tab_b)
                .unwrap()
                .1
                .clone()
        })
        .unwrap();

    // Open Pages sidebar in BOTH Pane A (active) and Pane B (inactive).
    view.update(|window, cx| {
        viewer_a.update(cx, |v, cx| v.toggle_sidebar(window, cx));
        viewer_b.update(cx, |v, cx| v.toggle_sidebar(window, cx));
    });
    for _ in 0..3 {
        view.update(|window, cx| window.draw(cx).clear(cx));
    }
    let _ = tab_a;

    // Helper: collect all AccessKit ListItem nodes marked selected (1-based page numbers).
    let selected_pages = |view: &mut gpui::VisualTestContext| -> Vec<usize> {
        view.update(|window, _| {
            let mut out: Vec<usize> = crate::ui::a11y_nodes(window)
                .values()
                .filter(|node| {
                    node["aria"]["role"] == "ListItem"
                        && node["aria"]["selected"].as_bool() == Some(true)
                })
                .filter_map(|node| node["aria"]["position_in_set"].as_u64())
                .map(|pos| pos as usize + 1)
                .collect();
            out.sort_unstable();
            out
        })
    };

    assert_eq!(
        selected_pages(&mut view),
        vec![1, 1],
        "both panes start highlighting page 1"
    );

    // 1a. Single scroll in inactive Pane B WITHOUT clicking/activating Pane B and WITHOUT
    //     forcing an artificial extra draw beyond app-scheduled frames (`run_until_parked`):
    //     the Pages sidebar highlight and auto-follow must update on the very frame of the scroll.
    view.update(|_, cx| {
        viewer_b.update(cx, |v, cx| v.scroll_for_test(4500.0, cx));
    });
    view.run_until_parked();

    let page_b_step = view.read(|cx| viewer_b.read(cx).page_for_test());
    let followed_b_step = view.read(|cx| viewer_b.read(cx).rail_followed_for_test());
    let rail_scroll_b_step = view.read(|cx| viewer_b.read(cx).rail_scroll_for_test());
    assert!(
        page_b_step >= 4,
        "Pane B single scroll must advance well past page 1, got page {page_b_step}"
    );
    assert_eq!(
        followed_b_step, page_b_step,
        "inactive Pane B pages sidebar must auto-follow to page {page_b_step} on single scroll (followed={followed_b_step}, rail_scroll={rail_scroll_b_step})"
    );
    assert!(
        rail_scroll_b_step > 0.0,
        "inactive Pane B pages sidebar must scroll to reveal page {page_b_step}, got rail_scroll={rail_scroll_b_step}"
    );
    assert_eq!(
        selected_pages(&mut view),
        vec![1, page_b_step],
        "AccessKit selected ListItems must reflect Pane A page 1 and inactive Pane B page {page_b_step}"
    );

    // 1b. Fast wheel fling in inactive Pane B across more pages, then let quiet window settle
    //     via app-scheduled timers only (no manual extra draw).
    let content_b = view
        .debug_bounds(Box::leak(format!("content-{pane_b_id}").into_boxed_str()))
        .expect("Pane B content bounds");
    let scroll_point = gpui::point(content_b.right() - gpui::px(80.), content_b.center().y);
    for _ in 0..8 {
        view.simulate_event(gpui::ScrollEvent {
            position: scroll_point,
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-700.))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::default(),
        });
    }
    view.executor()
        .advance_clock(std::time::Duration::from_millis(500));
    view.run_until_parked();

    let page_b = view.read(|cx| viewer_b.read(cx).page_for_test());
    let followed_b = view.read(|cx| viewer_b.read(cx).rail_followed_for_test());
    let rail_scroll_b = view.read(|cx| viewer_b.read(cx).rail_scroll_for_test());
    assert!(
        page_b > page_b_step,
        "Pane B wheel fling must advance further past page {page_b_step}, got page {page_b}"
    );
    assert_eq!(
        followed_b, page_b,
        "inactive Pane B pages sidebar must auto-follow to page {page_b} after fast wheel scroll (followed={followed_b}, rail_scroll={rail_scroll_b})"
    );
    assert!(
        rail_scroll_b > rail_scroll_b_step,
        "inactive Pane B pages sidebar must scroll further to reveal page {page_b}"
    );
    assert_eq!(
        selected_pages(&mut view),
        vec![1, page_b],
        "AccessKit selected ListItems must reflect Pane A page 1 and inactive Pane B page {page_b}"
    );

    // 2. Fullscreen: enter fullscreen on Pane A, scroll Pane A down several pages with NO
    //    artificial extra draw, and verify its Pages sidebar highlight & auto-follow stay in sync
    //    even while SharedToolbar is hidden.
    view.update(|window, _| window.toggle_fullscreen());
    view.run_until_parked();
    assert!(view.update(|window, _| window.is_fullscreen()));

    // Page 5 can fit in the first three rows. Check the card itself, then move beyond
    // the first screen so following the current page also requires scrolling the panel.
    for (delta, minimum_page) in [(6000., 5), (12_000., 10)] {
        view.update(|_, cx| {
            viewer_a.update(cx, |v, cx| v.scroll_for_test(delta, cx));
        });
        view.run_until_parked();
        view.read(|cx| {
            let viewer = viewer_a.read(cx);
            let page = viewer.page_for_test();
            assert!(
                page >= minimum_page,
                "fullscreen scroll reached page {page}"
            );
            assert_eq!(viewer.rail_followed_for_test(), page);
            assert!(
                viewer.current_card_visible_for_test(),
                "fullscreen must show the whole card for page {page}"
            );
        });
    }
    assert!(
        view.read(|cx| viewer_a.read(cx).rail_scroll_for_test()) > 0.0,
        "fullscreen pages sidebar must scroll beyond the first screen"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// Point 1 audit (#3840): verify every toolbar and status bar value redraws on state change
/// (page scroll/jump, pinch zoom %, undo/redo, unsaved mark, selection tools, busy/save progress,
/// theme, language, fullscreen, second pane, another tab, screen-reader labels, tooltips & open
/// menu while scrolling, keyboard focus, and window activation).
#[gpui::test]
fn audit_3840_chrome_updates_for_every_visible_value_and_interaction(
    cx: &mut gpui::TestAppContext,
) {
    use crate::shell::{
        catalog::Command,
        commands::{Action, Origin},
        settings::PreferenceEdit,
    };

    let root = crate::store::testing::scratch("audit-3840-chrome-values");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path_a = root.join("doc-a.pdf");
    let path_b = root.join("doc-b.pdf");
    std::fs::write(&path_a, b"%PDF-1.4\n%doc-a\n").unwrap();
    std::fs::write(&path_b, b"%PDF-1.4\n%doc-b\n").unwrap();

    let (shared_a, shared_b) = cx.update(|cx| {
        let options = test_session(cx);
        let opened_a = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path_a.clone(), vec![page; 10]);
        let rev_a = crate::engine::file_revision(&path_a).unwrap();
        let mut edits_a = PilotEdit::new(path_a.clone(), None);
        edits_a.import(vec![], &rev_a).unwrap();
        let shared_a = cx.new(|cx| SharedDocument::new(path_a.clone(), rev_a, Some(edits_a), cx));
        let mut seed_a = Seed::opened(Ok(opened_a));
        seed_a.tab.shared = Some(shared_a.clone());

        let opened_b = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path_b.clone(), vec![page; 5]);
        let rev_b = crate::engine::file_revision(&path_b).unwrap();
        let mut edits_b = PilotEdit::new(path_b.clone(), None);
        edits_b.import(vec![], &rev_b).unwrap();
        let shared_b = cx.new(|cx| SharedDocument::new(path_b.clone(), rev_b, Some(edits_b), cx));
        let mut seed_b = Seed::opened(Ok(opened_b));
        seed_b.tab.shared = Some(shared_b.clone());

        window::open(options, vec![seed_a, seed_b], None, cx);
        (shared_a, shared_b)
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(820.)));
    view.run_until_parked();

    let (tab_a, viewer_a, tab_b, viewer_b) = handle
        .update(&mut view, |w, window, cx| {
            let tabs = w.agent_tabs().1;
            let tab_a = tabs[0].0.clone();
            let viewer_a = tabs[0].3.clone();
            let tab_b = tabs[1].0.clone();
            let viewer_b = tabs[1].3.clone();
            w.activate_tab(&tab_a, window, cx);
            (tab_a, viewer_a, tab_b, viewer_b)
        })
        .unwrap();
    view.run_until_parked();
    for _ in 0..3 {
        view.update(|window, cx| window.draw(cx).clear(cx));
    }

    let chrome = |view: &mut gpui::VisualTestContext| {
        handle
            .update(view, |w, _, cx| {
                (
                    w.chrome().toolbar_renders(cx),
                    w.chrome().status_bar_renders(cx),
                )
            })
            .unwrap()
    };

    // 1. Pinch zoom %: both toolbar and status bar must repaint immediately on PinchEvent.
    let (tb0, sb0) = chrome(&mut view);
    let place0 = view.read(|cx| viewer_a.read(cx).drawn_place().0);
    let area = view.read(|cx| viewer_a.read(cx).drawn_area().expect("drawn page area").0);
    view.simulate_event(gpui::PinchEvent {
        position: area.center(),
        delta: 0.25,
        modifiers: gpui::Modifiers::none(),
        phase: gpui::TouchPhase::Moved,
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb1, sb1) = chrome(&mut view);
    let place1 = view.read(|cx| viewer_a.read(cx).drawn_place().0);
    assert!(tb1 > tb0, "pinch zoom must repaint shared toolbar");
    assert!(sb1 > sb0, "pinch zoom must repaint shared status bar");
    assert_ne!(
        place1, place0,
        "pinch zoom must update toolbar zoom label: {place0} -> {place1}"
    );

    // 2. Continuous scroll across a page boundary & jump: toolbar updates page number.
    let (tb2, _) = chrome(&mut view);
    view.update(|_, cx| {
        viewer_a.update(cx, |v, cx| v.scroll_for_test(2400.0, cx));
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb3, _) = chrome(&mut view);
    let page_scrolled = view.read(|cx| viewer_a.read(cx).page_for_test());
    assert!(page_scrolled >= 2);
    assert!(
        tb3 > tb2,
        "scrolling across a page boundary must repaint toolbar"
    );
    assert!(
        view.read(|cx| viewer_a.read(cx).drawn_place().0)
            .ends_with(&format!("page {page_scrolled}")),
        "toolbar drawn_place must show page {page_scrolled}"
    );
    view.update(|window, cx| {
        viewer_a.update(cx, |v, cx| {
            v.run_action(Action::LastPage, Origin::Toolbar, window, cx);
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(view.read(|cx| viewer_a.read(cx).page_for_test()), 10);
    assert!(
        view.read(|cx| viewer_a.read(cx).drawn_place().0)
            .ends_with("page 10")
    );

    // 3. Unsaved mark + Undo / Redo: both toolbar and status bar update on edit, undo, redo.
    let (tb4, sb4) = chrome(&mut view);
    view.update(|_, cx| {
        shared_a.update(cx, |doc, cx| {
            doc.edits
                .as_mut()
                .unwrap()
                .highlight(0, page, &[[50., 700., 200., 700., 50., 680., 200., 680.]])
                .unwrap();
            cx.notify();
        });
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb5, sb5) = chrome(&mut view);
    assert!(view.read(|cx| shared_a.read(cx).dirty()));
    assert!(tb5 > tb4, "dirty edit must repaint toolbar (Save + Undo)");
    assert!(
        sb5 > sb4,
        "dirty edit must repaint status bar (unsaved mark)"
    );

    view.update(|window, cx| {
        viewer_a.update(cx, |v, cx| {
            v.run_action(Action::Reader(Command::Undo), Origin::Toolbar, window, cx);
        });
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb6, sb6) = chrome(&mut view);
    assert!(!view.read(|cx| shared_a.read(cx).dirty()));
    assert!(tb6 > tb5, "Undo must repaint toolbar (Undo/Redo/Save)");
    assert!(sb6 > sb5, "Undo to clean must repaint status bar");

    view.update(|window, cx| {
        viewer_a.update(cx, |v, cx| {
            v.run_action(Action::Reader(Command::Redo), Origin::Toolbar, window, cx);
        });
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb7, sb7) = chrome(&mut view);
    assert!(view.read(|cx| shared_a.read(cx).dirty()));
    assert!(tb7 > tb6, "Redo must repaint toolbar");
    assert!(sb7 > sb6, "Redo must repaint status bar");

    // 4. Busy / Save progress after 300ms reveal delay: both toolbar and status bar update.
    let (tb8, sb8) = chrome(&mut view);
    view.update(|_, cx| {
        shared_a.update(cx, |doc, cx| {
            doc.saving = true;
            cx.notify();
        });
        viewer_a.update(cx, |v, cx| {
            v.force_busy_elapsed_for_test(std::time::Duration::from_millis(400));
            cx.notify();
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb9, sb9) = chrome(&mut view);
    assert!(
        tb9 > tb8,
        "saving >300ms must repaint toolbar (busy/disabled Save)"
    );
    assert!(
        sb9 > sb8,
        "saving >300ms must repaint status bar (saving progress)"
    );
    view.update(|_, cx| {
        shared_a.update(cx, |doc, cx| {
            doc.saving = false;
            cx.notify();
        });
        viewer_a.update(cx, |_, cx| cx.notify());
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb10, sb10) = chrome(&mut view);
    assert!(tb10 > tb9, "finishing save must repaint toolbar");
    assert!(sb10 > sb9, "finishing save must repaint status bar");

    // 5. Selection tools (DragMode, QuickNote, ZoomToArea, TextSelect): toolbar repaints each time.
    for action in [
        Action::Reader(Command::DragMode),
        Action::Reader(Command::QuickNote),
        Action::ZoomToArea,
        Action::Reader(Command::TextSelect),
    ] {
        let (before, _) = chrome(&mut view);
        view.update(|window, cx| {
            viewer_a.update(cx, |v, cx| {
                v.run_action(action, Origin::Toolbar, window, cx)
            });
        });
        view.update(|window, cx| window.draw(cx).clear(cx));
        let (after, _) = chrome(&mut view);
        assert!(
            after > before,
            "tool switch {action:?} must repaint toolbar"
        );
    }

    // 6. Theme and Language changes: both toolbar and status bar repaint immediately.
    //    Also check status-bar update status while a11y is still OFF (`cache_chrome == true`).
    view.update(|_, cx| {
        crate::application::update::test_support::install_mock(
            crate::application::update::StateSummary::Idle,
            cx,
        );
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (_, sb_upd0) = chrome(&mut view);
    view.update(|_, cx| {
        crate::application::update::test_support::set_state(
            crate::application::update::StateSummary::Checking,
            cx,
        );
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (_, sb_upd1) = chrome(&mut view);
    assert!(
        sb_upd1 > sb_upd0,
        "update status change must repaint SharedStatusBar even when cached (a11y off)"
    );
    view.update(|_, cx| {
        crate::application::update::test_support::set_state(
            crate::application::update::StateSummary::Downloading {
                version: "0.2.1".into(),
                percent: 42,
            },
            cx,
        );
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (_, sb_upd2) = chrome(&mut view);
    assert!(
        sb_upd2 > sb_upd1,
        "update download progress must repaint SharedStatusBar even when cached (a11y off)"
    );
    let (tb_theme0, sb_theme0) = chrome(&mut view);
    view.update(|_, cx| {
        Settings::set_preference(PreferenceEdit::Dark(true), cx);
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb_theme1, sb_theme1) = chrome(&mut view);
    assert!(tb_theme1 > tb_theme0, "theme switch must repaint toolbar");
    assert!(
        sb_theme1 > sb_theme0,
        "theme switch must repaint status bar"
    );

    view.simulate_accessibility_activation();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb_lang0, sb_lang0) = chrome(&mut view);
    let label_before_lang = view.read(|cx| {
        cx.global::<Settings>()
            .active
            .strings
            .text("toolbar.readerToolbar")
            .to_owned()
    });
    view.update(|_, cx| {
        Settings::set_preference(PreferenceEdit::Locale(1), cx);
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb_lang1, sb_lang1) = chrome(&mut view);
    assert!(tb_lang1 > tb_lang0, "language switch must repaint toolbar");
    assert!(
        sb_lang1 > sb_lang0,
        "language switch must repaint status bar"
    );
    let has_updated_toolbar_label = view.update(|window, cx| {
        let expected = cx
            .global::<Settings>()
            .active
            .strings
            .text("toolbar.readerToolbar");
        assert_ne!(expected, label_before_lang);
        crate::ui::a11y_nodes(window)
            .values()
            .any(|node| node["aria"]["role"] == "Toolbar" && node["aria"]["label"] == expected)
    });
    assert!(
        has_updated_toolbar_label,
        "screen-reader toolbar label must reflect updated language"
    );
    view.update(|_, cx| {
        Settings::set_preference(PreferenceEdit::Locale(0), cx);
    });
    view.update(|window, cx| window.draw(cx).clear(cx));

    // 7. Fullscreen: scrolling while hidden in fullscreen must show updated page upon exiting.
    view.update(|window, _| window.toggle_fullscreen());
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.update(|window, cx| {
        viewer_a.update(cx, |v, cx| {
            v.run_action(Action::FirstPage, Origin::Keyboard, window, cx);
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.update(|window, _| window.toggle_fullscreen());
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        view.read(|cx| viewer_a.read(cx).drawn_place().0)
            .ends_with("page 1"),
        "exiting fullscreen must repaint toolbar with the page changed during fullscreen"
    );

    // 8. Open menu while scrolling: toolbar stays uncacheable while menu is open and recovers cleanly.
    let save_options = view
        .read(|cx| viewer_a.read(cx).button_bounds_for_test("save"))
        .expect("save button bounds");
    let _ = save_options;
    view.update(|window, cx| {
        viewer_a.update(cx, |v, cx| {
            v.run_action(Action::Menu, Origin::Platform, window, cx);
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        !view.read(|cx| viewer_a.read(cx).toolbar_cacheable(cx)),
        "open menu must make toolbar uncacheable"
    );
    let (tb_menu0, _) = chrome(&mut view);
    view.update(|_, cx| {
        viewer_a.update(cx, |v, cx| v.scroll_for_test(80.0, cx));
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb_menu1, _) = chrome(&mut view);
    assert!(
        tb_menu1 > tb_menu0,
        "scrolling with open menu must repaint toolbar"
    );
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        view.read(|cx| viewer_a.read(cx).toolbar_cacheable(cx)),
        "closing menu via Escape must restore cacheable toolbar"
    );

    // 9. Another tab + second pane switch: toolbar & status bar switch to the newly active tab/pane.
    let (tb_tab0, sb_tab0) = chrome(&mut view);
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&tab_b, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let (tb_tab1, sb_tab1) = chrome(&mut view);
    assert!(tb_tab1 > tb_tab0, "switching tab must repaint toolbar");
    assert!(sb_tab1 > sb_tab0, "switching tab must repaint status bar");
    assert_eq!(
        handle
            .update(&mut view, |w, _, cx| w
                .chrome()
                .bound_viewer(cx)
                .map(|v| v.entity_id()))
            .unwrap(),
        Some(viewer_b.entity_id())
    );

    // 10. Window activation & keyboard focus: activating/deactivating window and Tab-stepping
    //     inside the toolbar works cleanly while SharedToolbar/SharedStatusBar use `.cached()`.
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.update(|window, _| window.is_window_active()));
    view.update(|window, cx| {
        viewer_b.update(cx, |v, cx| {
            v.run_action(
                Action::Reader(Command::PageNavigation),
                Origin::Keyboard,
                window,
                cx,
            );
        });
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let focused_after_escape = view.update(|window, cx| window.focused(cx));
    assert!(
        focused_after_escape.is_some(),
        "Escape from page box must leave keyboard focus on the toolbar button"
    );
    view.simulate_keystrokes("tab");
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let focused_after_tab = view.update(|window, cx| window.focused(cx));
    assert!(
        focused_after_tab.is_some() && focused_after_tab != focused_after_escape,
        "Tab inside cached toolbar must advance keyboard focus to the next toolbar control"
    );
    view.deactivate_window();
    view.run_until_parked();
    assert!(!view.update(|window, _| window.is_window_active()));
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    assert!(view.update(|window, _| window.is_window_active()));
    // Open Find sidebar and verify it renders (search count lives in Viewer's sidebar, not SharedChrome).
    view.update(|window, cx| {
        viewer_b.update(cx, |v, cx| {
            v.run_action(Action::Find, Origin::Toolbar, window, cx)
        });
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        view.debug_bounds("sidebar-search-input").is_some()
            || view.update(|window, _| {
                crate::ui::a11y_nodes(window)
                    .values()
                    .any(|n| n["aria"]["role"] == "SearchBox")
            }),
        "Find sidebar search box must render"
    );
    let _ = (tab_a, shared_b);
    std::fs::remove_dir_all(root).unwrap();
}

/// R17.1 edge case 1: non-document tabs (Start, Settings, Combine Files) show
/// Stable's title toolbar + No file open status bar and sit strictly between
/// the shared bars, while a whiteboard shows the full reader toolbar.
#[gpui::test]
fn r17_1_non_document_and_whiteboard_tabs_match_stable_shared_chrome(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("r17-1-non-doc");
    let (handle, mut view, (_, tab_a, _), (_, _, _)) = two_pane_pdf_split(&root, cx);

    // Open a blank Start tab in the active pane.
    view.update(|window, cx| {
        window.dispatch_action(Box::new(crate::workspace::actions::NewTab), cx);
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    let toolbar = view.debug_bounds("reader-toolbar").expect("Start toolbar");
    let status = view.debug_bounds("status-bar").expect("Start status bar");
    let start_page = view.debug_bounds("start-page").expect("Start page shell");
    assert!(
        (start_page.top() - toolbar.bottom()).abs() <= gpui::px(1.),
        "Start page must sit flush below shared toolbar (no double inset): {start_page:?} vs {toolbar:?}"
    );
    assert!(
        (status.top() - start_page.bottom()).abs() <= gpui::px(1.),
        "Start page must sit flush above shared status bar: {start_page:?} vs {status:?}"
    );
    let active_start = handle
        .update(&mut view, |w, _, _| w.active_viewer().cloned().unwrap())
        .unwrap();
    assert!(
        view.read(|cx| active_start
            .read(cx)
            .button_bounds_for_test("page-navigation")
            .is_none()),
        "Start tab must show Stable's no-document toolbar"
    );

    // Switch to Settings page on the same tab.
    view.update(|window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::Preferences), cx);
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let settings_page = view
        .debug_bounds("settings-page")
        .expect("Settings page shell");
    assert!(
        (settings_page.top() - toolbar.bottom()).abs() <= gpui::px(1.),
        "Settings page must sit flush below shared toolbar: {settings_page:?} vs {toolbar:?}"
    );
    assert!(
        (status.top() - settings_page.bottom()).abs() <= gpui::px(1.),
        "Settings page must sit flush above shared status bar: {settings_page:?} vs {status:?}"
    );

    // Switch to Combine Files page.
    view.update(|window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::CombineFiles), cx);
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let combine_page = view
        .debug_bounds("combine-page-shell")
        .expect("Combine Files page shell");
    assert!(
        (combine_page.top() - toolbar.bottom()).abs() <= gpui::px(1.),
        "Combine page must sit flush below shared toolbar: {combine_page:?} vs {toolbar:?}"
    );

    // Open a real whiteboard PDF in a tab and verify full reader toolbar is shown.
    let wb_path = crate::whiteboard::create_whiteboard_file(&root).expect("whiteboard file");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    handle
        .update(&mut view, |w, window, cx| {
            let opened = cx
                .global::<Session>()
                .readers
                .inert_pdf(wb_path.clone(), page);
            w.open_document(opened, false, true, None, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let wb_viewer = handle
        .update(&mut view, |w, _, _| w.active_viewer().cloned().unwrap())
        .unwrap();
    assert!(
        view.read(|cx| wb_viewer
            .read(cx)
            .button_bounds_for_test("page-navigation")
            .is_some()),
        "Whiteboard tab must display the full reader toolbar"
    );

    // Switching back to the original PDF restores full toolbar for Pane A.
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&tab_a, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.debug_bounds("reader-toolbar").is_some());

    std::fs::remove_dir_all(root).unwrap();
}

/// R17.1 edge case 2: clicking a toolbar button acts on the active pane and
/// must not change the active pane or lose its text selection.
#[gpui::test]
fn r17_1_clicking_toolbar_keeps_active_pane_and_text_selection(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("r17-1-toolbar-selection");
    let (handle, mut view, (_, tab_a, viewer_a), (_, _, viewer_b)) = two_pane_pdf_split(&root, cx);

    view.update(|_, cx| {
        viewer_a.update(cx, |v, cx| {
            v.mount_selectable_text_for_test(cx);
        });
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let selected_before = view.read(|cx| viewer_a.read(cx).selected_text_for_test());
    assert!(
        !selected_before.is_empty(),
        "test setup must have non-empty selected text"
    );

    let zoom_in_bounds = view
        .read(|cx| viewer_a.read(cx).button_bounds_for_test("zoom-in"))
        .expect("zoom-in toolbar button bounds");
    let zoom_a_before = view.read(|cx| viewer_a.read(cx).zoom_scale_for_test());
    let zoom_b_before = view.read(|cx| viewer_b.read(cx).zoom_scale_for_test());

    view.simulate_click(zoom_in_bounds.center(), gpui::Modifiers::default());
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    assert_eq!(
        shown(handle, &mut view).0.as_deref(),
        Some(tab_a.as_str()),
        "clicking toolbar button must not change active pane/tab"
    );
    assert!(
        view.read(|cx| viewer_a.read(cx).zoom_scale_for_test()) > zoom_a_before,
        "toolbar click must apply to active Pane A"
    );
    assert_eq!(
        view.read(|cx| viewer_b.read(cx).zoom_scale_for_test()),
        zoom_b_before,
        "toolbar click must not affect inactive Pane B"
    );
    assert_eq!(
        view.read(|cx| viewer_a.read(cx).selected_text_for_test()),
        selected_before,
        "clicking a toolbar button must preserve the active pane's text selection"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// R17.1 edge case 3: switching panes while a page number or custom zoom is
/// typed commits the valid input to the pane that owned it and never applies it
/// to the newly active pane.
#[gpui::test]
fn r17_1_switching_pane_commits_typed_page_and_zoom_only_to_previous_pane(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("r17-1-commit-transients");
    let (handle, mut view, (_, tab_a, viewer_a), (_, tab_b, viewer_b)) =
        two_pane_pdf_split(&root, cx);

    // 1. Typed page number in Pane A, then switch to Pane B.
    assert_eq!(view.read(|cx| viewer_a.read(cx).page_for_test()), 1);
    assert_eq!(view.read(|cx| viewer_b.read(cx).page_for_test()), 1);
    view.update(|window, cx| {
        viewer_a.update(cx, |v, cx| {
            v.open_page_editor_and_type_for_test("3", window, cx);
        });
    });
    assert!(view.read(|cx| viewer_a.read(cx).page_editor_open_for_test()));

    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&tab_b, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        !view.read(|cx| viewer_a.read(cx).page_editor_open_for_test()),
        "switching pane must close Pane A's page editor"
    );
    assert_eq!(
        view.read(|cx| viewer_a.read(cx).page_for_test()),
        3,
        "valid typed page must commit to Pane A"
    );
    assert_eq!(
        view.read(|cx| viewer_b.read(cx).page_for_test()),
        1,
        "typed page must not apply to Pane B"
    );

    // 2. Typed custom zoom in Pane A, then switch to Pane B.
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&tab_a, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    let zoom_b_before = view.read(|cx| viewer_b.read(cx).zoom_scale_for_test());
    view.update(|window, cx| {
        viewer_a.update(cx, |v, cx| {
            v.open_zoom_popover_and_type_for_test("275", window, cx);
        });
    });
    assert!(view.read(|cx| viewer_a.read(cx).zoom_popover_open_for_test()));

    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&tab_b, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        !view.read(|cx| viewer_a.read(cx).zoom_popover_open_for_test()),
        "switching pane must close Pane A's zoom popover"
    );
    assert!(
        (view.read(|cx| viewer_a.read(cx).zoom_scale_for_test()) - 2.75).abs() < 0.01,
        "valid typed zoom must commit to Pane A"
    );
    assert_eq!(
        view.read(|cx| viewer_b.read(cx).zoom_scale_for_test()),
        zoom_b_before,
        "typed zoom must not apply to Pane B"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// R17.1 edge case 4: closing or joining the active pane while a toolbar or
/// split menu is open closes the menu cleanly with no stale overlay.
#[gpui::test]
fn r17_1_closing_or_joining_active_pane_dismisses_open_toolbar_menu(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("r17-1-close-join-menu");
    let (handle, mut view, (_, _, viewer_a), (_pane_b, _, viewer_b)) =
        two_pane_pdf_split(&root, cx);

    // Open toolbar App menu on active Pane A, then close Pane A's tab.
    view.update(|window, cx| {
        viewer_a.update(cx, |v, cx| {
            v.run_action(
                crate::shell::commands::Action::Menu,
                crate::shell::commands::Origin::Menu,
                window,
                cx,
            );
        });
    });
    view.run_until_parked();
    assert!(view.read(|cx| viewer_a.read(cx).menu_open(cx)));

    view.update(|window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::Close), cx);
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        !view.read(|cx| viewer_a.read(cx).menu_open(cx)),
        "closing active pane must close its open toolbar menu"
    );
    assert!(
        !view.read(|cx| viewer_b.read(cx).menu_open(cx)),
        "remaining pane must not inherit a stale menu"
    );
    assert_eq!(
        handle
            .update(&mut view, |w, _, cx| {
                w.chrome().bound_viewer(cx).map(|v| v.entity_id())
            })
            .unwrap(),
        Some(viewer_b.entity_id())
    );

    // Split again, open both a toolbar menu and the split menu, then join panes.
    view.update(|window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::SplitRight), cx);
    });
    view.run_until_parked();
    let split_active = handle
        .update(&mut view, |w, _, _| w.active_viewer().cloned().unwrap())
        .unwrap();
    let active_pane_id = handle
        .update(&mut view, |w, _, _| {
            let (active, tabs) = w.agent_tabs();
            tabs.into_iter()
                .find(|(id, ..)| Some(*id) == active)
                .unwrap()
                .1
                .clone()
        })
        .unwrap();
    view.update(|window, cx| {
        split_active.update(cx, |v, cx| {
            v.run_action(
                crate::shell::commands::Action::Menu,
                crate::shell::commands::Origin::Menu,
                window,
                cx,
            );
        });
    });
    handle
        .update(&mut view, |w, window, cx| {
            w.open_split_menu(&active_pane_id, window, cx);
        })
        .unwrap();
    assert!(view.read(|cx| split_active.read(cx).menu_open(cx)));
    assert!(
        handle
            .update(&mut view, |w, _, cx| w.split_menu_open(cx))
            .unwrap()
    );

    handle
        .update(&mut view, |w, window, cx| {
            w.close_side(&active_pane_id, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        !view.read(|cx| split_active.read(cx).menu_open(cx)),
        "joining panes must dismiss any open toolbar menu"
    );
    assert!(
        !handle
            .update(&mut view, |w, _, cx| w.split_menu_open(cx))
            .unwrap(),
        "joining panes must dismiss the split menu"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// R17.1 edge case 5: Scan Cleanup open in Pane A while Pane B shows a normal
/// PDF swaps the shared toolbar between `scan-toolbar` and `reader-toolbar`
/// without closing Pane A's Scan Cleanup workspace.
#[gpui::test]
fn r17_1_scan_cleanup_in_one_pane_and_document_in_other_swaps_shared_toolbar(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("r17-1-scan-split");
    // Use uneditable SharedDocuments (`edits: None`) as `scan.rs` does so the
    // real-thread scan detector is not spawned inside GPUI's TestScheduler.
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path_a = root.join("scan-a.pdf");
    let path_b = root.join("doc-b.pdf");
    std::fs::write(&path_a, b"%PDF-1.4\n%scan-a\n").unwrap();
    std::fs::write(&path_b, b"%PDF-1.4\n%doc-b\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        let opened_a = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path_a.clone(), vec![page; 2]);
        let rev_a = crate::engine::file_revision(&path_a).unwrap();
        let shared_a = cx.new(|cx| SharedDocument::new(path_a.clone(), rev_a, None, cx));
        let mut seed_a = Seed::opened(Ok(opened_a));
        seed_a.tab.shared = Some(shared_a);

        let opened_b = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path_b.clone(), vec![page; 2]);
        let rev_b = crate::engine::file_revision(&path_b).unwrap();
        let shared_b = cx.new(|cx| SharedDocument::new(path_b.clone(), rev_b, None, cx));
        let mut seed_b = Seed::opened(Ok(opened_b));
        seed_b.tab.shared = Some(shared_b);

        window::open(options, vec![seed_a, seed_b], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));
    view.run_until_parked();
    let (tab_a, tab_b) = handle
        .update(&mut view, |w, _, _| {
            let tabs = w.agent_tabs().1;
            (tabs[0].0.clone(), tabs[1].0.clone())
        })
        .unwrap();
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&tab_a, window, cx);
            w.choose_split_move_tab_for_test(&tab_b, window, cx);
            w.activate_tab(&tab_a, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    let (viewer_a, viewer_b) = handle
        .update(&mut view, |w, _, _| {
            let tabs = w.agent_tabs().1;
            let a = tabs
                .iter()
                .find(|(id, ..)| *id == &tab_a)
                .unwrap()
                .3
                .clone();
            let b = tabs
                .iter()
                .find(|(id, ..)| *id == &tab_b)
                .unwrap()
                .3
                .clone();
            (a, b)
        })
        .unwrap();

    // Open Scan Cleanup in Pane A.
    view.update(|window, cx| {
        viewer_a.update(cx, |v, cx| {
            v.run_action(
                crate::shell::commands::Action::Reader(crate::shell::catalog::Command::ScanCleanup),
                crate::shell::commands::Origin::Toolbar,
                window,
                cx,
            );
        });
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    assert!(view.debug_bounds("scan-advanced").is_some());
    assert!(view.read(|cx| viewer_a.read(cx).scan_open_for_test()));
    assert!(!view.read(|cx| viewer_b.read(cx).scan_open_for_test()));
    assert!(
        view.debug_bounds("scan-toolbar").is_some(),
        "Scan Cleanup in active Pane A must host scan-toolbar in Row 1"
    );
    assert!(
        view.debug_bounds("reader-toolbar").is_none(),
        "Row 1 must not show duplicate reader-toolbar while Scan Cleanup is active"
    );

    // Switch to normal PDF in Pane B.
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&tab_b, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        view.debug_bounds("reader-toolbar").is_some(),
        "switching to normal PDF Pane B must restore reader-toolbar in Row 1"
    );
    assert!(
        view.debug_bounds("scan-toolbar").is_none(),
        "scan-toolbar must leave Row 1 when normal PDF Pane B is active"
    );
    assert!(
        view.read(|cx| viewer_a.read(cx).scan_open_for_test()),
        "Pane A must keep its Scan Cleanup workspace open while inactive"
    );

    // Switch back to Pane A -> scan-toolbar returns in Row 1.
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&tab_a, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.debug_bounds("scan-toolbar").is_some());
    assert!(view.debug_bounds("reader-toolbar").is_none());

    std::fs::remove_dir_all(root).unwrap();
}

/// R17.1 edge case 6: narrow windows keep the shared toolbar full-width without
/// clipping, fullscreen hides Row 0/1/3 and restores them on exit, and layout
/// follows visual top-to-bottom focus order.
#[gpui::test]
fn r17_1_narrow_window_fullscreen_and_keyboard_focus_order(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("r17-1-narrow-fullscreen");
    let (handle, mut view, (pane_a, _, _), (pane_b, _, _)) = two_pane_pdf_split(&root, cx);

    for width in [480., 780., 1024.] {
        view.simulate_resize(gpui::size(gpui::px(width), gpui::px(640.)));
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.update(|window, cx| window.draw(cx).clear(cx));

        let top = view.debug_bounds("workspace-top-strip").expect("top strip");
        let toolbar = view.debug_bounds("reader-toolbar").expect("shared toolbar");
        let status = view.debug_bounds("status-bar").expect("shared status bar");
        let content_a = view
            .debug_bounds(Box::leak(format!("content-{pane_a}").into_boxed_str()))
            .expect("content A");
        let content_b = view
            .debug_bounds(Box::leak(format!("content-{pane_b}").into_boxed_str()))
            .expect("content B");

        // Full window width, zero overflow, strict vertical visual order.
        assert!(
            toolbar.size.width <= gpui::px(width + 1.)
                && toolbar.size.width >= gpui::px(width - 2.),
            "shared toolbar width {:?} must match window width {width}",
            toolbar.size.width
        );
        assert_eq!(toolbar.size.width, gpui::px(width), "reader toolbar");
        assert_eq!(status.size.width, gpui::px(width), "status bar");
        assert!(top.bottom() <= toolbar.top() + gpui::px(1.));
        assert!(toolbar.bottom() <= content_a.top() + gpui::px(1.));
        assert!(toolbar.bottom() <= content_b.top() + gpui::px(1.));
        assert!(content_a.bottom() <= status.top() + gpui::px(1.));
    }

    // The Fit group queries the window-wide reader content box even in a split.
    for (width, fits_inline) in [(1280., false), (1282., true)] {
        view.simulate_resize(gpui::size(gpui::px(width), gpui::px(640.)));
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(view.debug_bounds("fit-width").is_some(), fits_inline);
        assert_eq!(view.debug_bounds("fit-page").is_some(), fits_inline);
    }

    // Fullscreen hides Row 0, Row 1, and Row 3; leaving restores all three.
    view.update(|window, _| window.toggle_fullscreen());
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.debug_bounds("workspace-top-strip").is_none());
    assert!(view.debug_bounds("reader-toolbar").is_none());
    assert!(view.debug_bounds("status-bar").is_none());

    view.update(|window, _| window.toggle_fullscreen());
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(view.debug_bounds("workspace-top-strip").is_some());
    assert!(view.debug_bounds("reader-toolbar").is_some());
    assert!(view.debug_bounds("status-bar").is_some());

    // Keyboard Tab traversal stays alive across title row -> shared toolbar -> panes -> status bar.
    let first_tab = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[0].0.clone())
        .unwrap();
    handle
        .update(&mut view, |w, window, cx| {
            w.focus_tab_for_test(&first_tab, window, cx);
        })
        .unwrap();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let mut visited: Vec<gpui::FocusHandle> = Vec::new();
    for _ in 0..8 {
        if let Some(focused) = view.update(|window, cx| window.focused(cx))
            && !visited.contains(&focused)
        {
            visited.push(focused);
        }
        view.simulate_keystrokes("tab");
        view.update(|window, cx| window.draw(cx).clear(cx));
    }
    assert!(
        visited.len() >= 3,
        "keyboard Tab must traverse multiple controls across shared chrome without getting trapped (visited {})",
        visited.len()
    );

    // F8 goes to the toasts, as in Stable. Closing one keeps the keyboard there
    // until the last is gone, and then the focus returns to the document.
    view.update(|window, _| window.activate_window());
    let toasts = view.read(|cx| handle.read(cx).unwrap().toasts());
    view.update(|_, cx| {
        toasts.update(cx, |host, cx| {
            for id in ["one", "two"] {
                host.push(
                    crate::ui::ToastItem::new(id, crate::ui::ToastTone::Info, id),
                    cx,
                );
            }
        });
    });
    let draw = |view: &mut gpui::VisualTestContext| {
        for _ in 0..3 {
            view.run_until_parked();
            view.update(|window, cx| window.draw(cx).clear(cx));
        }
    };
    draw(&mut view);
    // A focused button is pressed when the key goes up.
    let enter = |view: &mut gpui::VisualTestContext| {
        view.simulate_keystrokes("enter");
        view.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
    };
    let before = view.update(|window, cx| window.focused(cx));
    view.simulate_keystrokes("f8");
    draw(&mut view);
    let stack = view.update(|window, cx| window.focused(cx));
    assert!(stack.is_some() && stack != before);
    view.simulate_keystrokes("tab");
    draw(&mut view);
    assert_ne!(view.update(|window, cx| window.focused(cx)), stack);
    enter(&mut view);
    draw(&mut view);
    assert_eq!(view.read(|cx| toasts.read(cx).visible_ids().len()), 1);
    assert_eq!(view.update(|window, cx| window.focused(cx)), stack);
    view.simulate_keystrokes("tab");
    draw(&mut view);
    enter(&mut view);
    draw(&mut view);
    assert!(view.read(|cx| toasts.read(cx).is_empty()));
    let after = view.update(|window, cx| window.focused(cx));
    assert!(after.is_some() && after != stack);

    std::fs::remove_dir_all(root).unwrap();
}

/// R17.1 `.cached()` invalidation audit: an inactive cached pane must still
/// repaint whenever external state changes:
/// 1. theme switch (light <-> dark),
/// 2. language switch,
/// 3. view-affecting settings (annotation colours, equal page widths),
/// 4. an edit made in another linked view of the same document,
/// 5. a finished page tile render or preview delivery, and
/// 6. a tab drag passing over the inactive pane.
#[gpui::test]
fn r17_1_cached_inactive_pane_repaints_for_external_changes(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::PreferenceEdit;

    let root = crate::store::testing::scratch("r17-1-cached-invalidation");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("shared.pdf");
    std::fs::write(&path, b"%PDF-1.4\n%shared\n").unwrap();
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(path.clone(), vec![page; 2]);
        let rev = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), None);
        edits.import(vec![], &rev).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), rev, Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));
    view.run_until_parked();

    // Open a linked split view of the same document (Pane A active, Pane B inactive).
    let tab_a = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[0].0.clone())
        .unwrap();
    view.update(|window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::SplitRight), cx);
    });
    view.run_until_parked();
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&tab_a, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    view.update(|window, cx| window.draw(cx).clear(cx));

    let ((_pane_a, viewer_a), (pane_b, viewer_b)) = handle
        .update(&mut view, |w, _, _| {
            let tabs = w.agent_tabs().1;
            let a = tabs.iter().find(|(id, ..)| *id == &tab_a).unwrap();
            let b = tabs.iter().find(|(id, ..)| *id != &tab_a).unwrap();
            ((a.1.clone(), a.3.clone()), (b.1.clone(), b.3.clone()))
        })
        .unwrap();

    // Baseline: confirm inactive Pane B stays cached (+0 renders) when Pane A scrolls.
    let b_base = view.read(|cx| viewer_b.read(cx).render_count());
    view.update(|_, cx| viewer_a.update(cx, |v, cx| v.scroll_for_test(40., cx)));
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        view.read(|cx| viewer_b.read(cx).render_count()),
        b_base,
        "sanity check: inactive Pane B must be cached before external invalidations"
    );

    // 1. Theme switch (light -> dark) must repaint inactive Pane B.
    let b0 = view.read(|cx| viewer_b.read(cx).render_count());
    view.update(|_, cx| {
        Settings::set_preference(PreferenceEdit::Dark(true), cx);
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let b1 = view.read(|cx| viewer_b.read(cx).render_count());
    assert!(b1 > b0, "theme switch must repaint cached inactive Pane B");

    // 2. Language switch must repaint inactive Pane B.
    view.update(|_, cx| {
        Settings::set_preference(
            PreferenceEdit::Locale(crate::shell::catalog::language("de")),
            cx,
        );
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let b2 = view.read(|cx| viewer_b.read(cx).render_count());
    assert!(
        b2 > b1,
        "language switch must repaint cached inactive Pane B"
    );

    // 3. View-affecting settings: annotation colour & equal page widths.
    view.update(|_, cx| {
        Settings::set_preference(PreferenceEdit::DefaultAnnotationColor("#3b82f6".into()), cx);
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let b3 = view.read(|cx| viewer_b.read(cx).render_count());
    assert!(
        b3 > b2,
        "annotation colour setting must repaint cached inactive Pane B"
    );

    assert!(!view.read(|cx| viewer_b.read(cx).equalize_widths_for_test()));
    view.update(|_, cx| {
        Settings::set_preference(PreferenceEdit::EqualizePageWidths(true), cx);
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let b4 = view.read(|cx| viewer_b.read(cx).render_count());
    assert!(
        b4 > b3,
        "equalize page widths setting must repaint cached inactive Pane B"
    );
    assert!(
        view.read(|cx| viewer_b.read(cx).equalize_widths_for_test()),
        "cached inactive Pane B must adopt updated equalize_page_widths"
    );

    // 4. Edit made in active linked Pane A must project into & repaint inactive Pane B.
    assert_eq!(
        view.read(|cx| viewer_b.read(cx).live_edits_count_for_test()),
        0
    );
    view.update(|_, cx| {
        let mut next = shared.read(cx).edits.clone().unwrap();
        let mut draft =
            crate::pilot_edit::NoteDraft::sticky(0, page, [100., 200.], "#ffd400").unwrap();
        draft.text = "Linked view edit".into();
        next.accept_sticky(draft).unwrap();
        shared.update(cx, |doc, cx| doc.set_edits(&tab_a, next, cx));
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let b5 = view.read(|cx| viewer_b.read(cx).render_count());
    assert!(
        b5 > b4,
        "edit in linked Pane A must repaint cached inactive Pane B"
    );
    assert_eq!(
        view.read(|cx| viewer_b.read(cx).live_edits_count_for_test()),
        1,
        "inactive Pane B must project the edit committed in Pane A"
    );

    // 5a. Preview adoption on the shared document must repaint inactive Pane B.
    view.update(|_, cx| {
        let shaped = shared.read(cx).edits.clone().unwrap();
        shared.update(cx, |doc, cx| doc.adopt_previews(&shaped, cx));
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let b6 = view.read(|cx| viewer_b.read(cx).render_count());
    assert!(
        b6 > b5,
        "preview adoption must repaint cached inactive Pane B"
    );

    // 5b. Finished page tile render on inactive Pane B repaints Pane B while
    //     active Pane A stays cached (+0 renders).
    // Clear the inert reader's pending ReadText so Pane B queues real page tiles.
    view.update(|_, cx| {
        viewer_b.update(cx, |v, cx| v.mount_selectable_text_for_test(cx));
    });
    view.update(|window, cx| window.draw(cx).clear(cx));
    let b6_tiles = view.read(|cx| viewer_b.read(cx).render_count());
    let a_before_tile = view.read(|cx| viewer_a.read(cx).render_count());
    let delivered =
        view.update(|_, cx| viewer_b.update(cx, |v, cx| v.deliver_pending_tiles_for_test(cx)));
    assert!(
        delivered > 0,
        "inactive Pane B must have in-flight page tiles to finish"
    );
    view.update(|window, cx| window.draw(cx).clear(cx));
    let b7 = view.read(|cx| viewer_b.read(cx).render_count());
    let a_after_tile = view.read(|cx| viewer_a.read(cx).render_count());
    assert!(
        b7 > b6_tiles,
        "finished page tile render must repaint cached inactive Pane B"
    );
    assert_eq!(
        a_after_tile, a_before_tile,
        "finished tile in inactive Pane B must not re-render active Pane A"
    );

    // 6. Drag passing over inactive Pane B paints the split-preview overlay over
    //    Pane B and clears it when leaving the outer edge.
    let from = view
        .debug_bounds(Box::leak(format!("tab-{tab_a}").into_boxed_str()))
        .expect("tab A bounds")
        .center();
    let content_b = view
        .debug_bounds(Box::leak(format!("content-{pane_b}").into_boxed_str()))
        .expect("Pane B content bounds");
    let over_b_edge = gpui::point(content_b.right() - gpui::px(12.), content_b.center().y);
    let over_b_center = content_b.center();
    let preview_selector: &'static str =
        Box::leak(format!("drop-preview-{pane_b}").into_boxed_str());

    view.simulate_mouse_down(from, gpui::MouseButton::Left, gpui::Modifiers::none());
    view.simulate_mouse_move(
        gpui::point(from.x + gpui::px(16.), from.y),
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    view.simulate_mouse_move(
        over_b_edge,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    view.update(|window, cx| window.draw(cx).clear(cx));
    let preview = view
        .debug_bounds(preview_selector)
        .expect("dragging over inactive Pane B edge must paint split preview overlay");
    assert!(
        preview.origin.x >= content_b.origin.x
            && preview.right() <= content_b.right() + gpui::px(1.),
        "split preview {preview:?} must lie within inactive Pane B {content_b:?}"
    );

    // Move drag into Pane B's center -> preview disappears; release without mutating layout.
    view.simulate_mouse_move(
        over_b_center,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    view.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        view.debug_bounds(preview_selector).is_none(),
        "leaving inactive Pane B's edge must clear the split preview overlay"
    );
    view.simulate_mouse_up(
        over_b_center,
        gpui::MouseButton::Left,
        gpui::Modifiers::none(),
    );
    view.run_until_parked();

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn reopen_closed_tab_keeps_an_absent_volume_for_retry(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("reopen-absent", &["a.pdf", "b.pdf"], cx);
    handle
        .update(&mut view, |w, window, cx| {
            let id = w.agent_tabs().1[1].0.clone();
            w.close_tab(&id, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    let path = crate::workspace::recent::tests::absent_volume().join("b.pdf");
    view.update(|_, cx| {
        cx.global_mut::<Session>()
            .closed_tabs
            .last_mut()
            .unwrap()
            .path = path.clone()
    });
    view.dispatch_action(crate::shell::commands::ReopenClosedTab);
    view.run_until_parked();
    assert_eq!(view.update(|_, cx| pop_closed_tab(cx)).unwrap().path, path);
    assert!(
        handle
            .update(&mut view, |w, _, _| w
                .notice_texts_for_test()
                .iter()
                .any(|n| n.contains("b.pdf")))
            .unwrap()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn reopen_closed_tab_absent_volume_stays_without_blocking_earlier_tabs(
    cx: &mut gpui::TestAppContext,
) {
    let (root, handle, mut view) =
        window_of("reopen-absent-passes-on", &["a.pdf", "b.pdf", "c.pdf"], cx);
    handle
        .update(&mut view, |w, window, cx| {
            let tabs = w.agent_tabs().1;
            let b_id = tabs[1].0.clone();
            let c_id = tabs[2].0.clone();
            w.close_tab(&b_id, window, cx);
            w.close_tab(&c_id, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    let absent_path = crate::workspace::recent::tests::absent_volume().join("c.pdf");
    view.update(|_, cx| {
        cx.global_mut::<Session>()
            .closed_tabs
            .last_mut()
            .unwrap()
            .path = absent_path.clone();
    });
    let _b = view.update(|_, cx| {
        cx.global::<Session>().readers.inert_pdf_pages(
            root.join("b.pdf"),
            vec![crate::layout::PageBox {
                view_box: [0., 0., 612., 792.],
                rotation: 0,
                user_unit: 1.,
            }],
        )
    });

    // First press hits the file on the absent drive: report it and keep it in the list.
    view.dispatch_action(crate::shell::commands::ReopenClosedTab);
    view.run_until_parked();
    assert_eq!(
        handle
            .update(&mut view, |w, _, _| w.agent_tabs().1.len())
            .unwrap(),
        1
    );
    assert!(
        handle
            .update(&mut view, |w, _, _| w
                .notice_texts_for_test()
                .iter()
                .any(|n| n.contains("c.pdf")))
            .unwrap()
    );
    assert!(view.read(has_closed_tabs));

    // Second press must pass on to b.pdf instead of blocking on c.pdf, while c.pdf stays queued.
    view.dispatch_action(crate::shell::commands::ReopenClosedTab);
    view.run_until_parked();
    let (tab_count, reopened_source) = handle
        .update(&mut view, |w, _, cx| {
            let tabs = w.agent_tabs().1;
            let active = w.active_viewer().expect("active viewer");
            (
                tabs.len(),
                active
                    .read(cx)
                    .checkpoint_tab("reopened", "pane", cx)
                    .source_ref,
            )
        })
        .unwrap();
    assert_eq!(tab_count, 2, "a.pdf plus reopened b.pdf");
    assert_eq!(
        reopened_source.as_deref(),
        Some(root.join("b.pdf").to_string_lossy().as_ref())
    );
    assert!(view.read(has_closed_tabs));
    assert_eq!(
        view.update(|_, cx| pop_closed_tab(cx)).unwrap().path,
        absent_path
    );
    assert!(!view.read(has_closed_tabs));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn reopen_closed_tab_looks_for_the_file_away_from_the_ui(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("reopen-slow-drive", &["alpha.pdf", "beta.pdf"], cx);
    let beta = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[1].0.clone())
        .unwrap();
    handle
        .update(&mut view, |w, window, cx| w.close_tab(&beta, window, cx))
        .unwrap();
    view.run_until_parked();
    std::fs::remove_file(root.join("beta.pdf")).unwrap();
    let told = |w: &window::WorkspaceWindow| {
        w.notice_texts_for_test()
            .iter()
            .any(|n| n.contains("beta.pdf"))
    };
    let told_at_once = handle
        .update(&mut view, |w, window, cx| {
            w.reopen_closed_tab(window, cx);
            told(w)
        })
        .unwrap();
    assert!(!told_at_once, "the UI thread waited for the drive");
    view.run_until_parked();
    assert!(handle.update(&mut view, |w, _, _| told(w)).unwrap());
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_file_dialog_that_fails_for_a_split_pane_says_so(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("split-dialog-fails", &["alpha.pdf"], cx);
    let mut notices = |picked| {
        handle
            .update(&mut view, |w, window, cx| {
                let pane = w.agent_tabs().1[0].1.clone();
                w.open_picked_in_split(&pane, picked, handle, window, cx);
                w.notice_texts_for_test()
            })
            .unwrap()
    };
    assert!(notices(Ok(None)).is_empty(), "a cancelled dialog is silent");
    assert_eq!(notices(Err(anyhow::anyhow!("no portal"))).len(), 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[gpui::test]
fn reopen_closed_tab_keeps_a_temporarily_unavailable_path(cx: &mut gpui::TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let (root, handle, mut view) =
        window_of("reopen-temporary-directory", &["alpha.pdf", "beta.pdf"], cx);
    let beta_id = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[1].0.clone())
        .unwrap();
    handle
        .update(&mut view, |w, window, cx| w.close_tab(&beta_id, window, cx))
        .unwrap();
    view.run_until_parked();
    let path = root.join("beta.pdf");
    let access = std::fs::metadata(&root).unwrap().permissions();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
    view.dispatch_action(crate::shell::commands::ReopenClosedTab);
    view.run_until_parked();
    assert!(view.read(has_closed_tabs));
    assert_eq!(
        handle
            .update(&mut view, |w, _, _| w.agent_tabs().1.len())
            .unwrap(),
        1
    );
    std::fs::set_permissions(&root, access).unwrap();
    let _beta = view.update(|_, cx| {
        cx.global::<Session>().readers.inert_pdf_pages(
            path.clone(),
            vec![crate::layout::PageBox {
                view_box: [0., 0., 612., 792.],
                rotation: 0,
                user_unit: 1.,
            }],
        )
    });
    view.dispatch_action(crate::shell::commands::ReopenClosedTab);
    view.run_until_parked();
    assert!(!view.read(has_closed_tabs));
    assert_eq!(
        handle
            .update(&mut view, |w, _, _| w.agent_tabs().1.len())
            .unwrap(),
        2
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn reopen_closed_tab_restores_page_and_zoom_skips_missing_files_and_updates_menu(
    cx: &mut gpui::TestAppContext,
) {
    let (root, handle, mut view) = window_of(
        "reopen-closed-tab",
        &["alpha.pdf", "beta.pdf", "gamma.pdf"],
        cx,
    );

    // Initially no closed tabs exist, so File -> Reopen Closed Tab is disabled.
    assert!(!view.read(has_closed_tabs));
    let menu_enabled = |view: &mut gpui::VisualTestContext| {
        view.read(|cx| {
            let strings = &cx.global::<Settings>().active.strings;
            let ctx = crate::workspace::actions::context(cx, |k| strings.text(k).to_owned());
            crate::shell::menus::build(ctx, strings)
                .into_iter()
                .flat_map(|m| m.items)
                .find_map(|item| match item {
                    gpui::MenuItem::Action {
                        action, disabled, ..
                    } if action
                        .as_any()
                        .is::<crate::shell::commands::ReopenClosedTab>() =>
                    {
                        Some(!disabled)
                    }
                    _ => None,
                })
                .expect("File -> Reopen Closed Tab menu item")
        })
    };
    assert!(!menu_enabled(&mut view));

    // Set a distinct page and manual zoom on beta.pdf, then close beta.pdf and gamma.pdf.
    let (beta_id, gamma_id, beta_viewer) = handle
        .update(&mut view, |w, _, _| {
            let tabs = w.agent_tabs().1;
            (tabs[1].0.clone(), tabs[2].0.clone(), tabs[1].3.clone())
        })
        .unwrap();
    view.update(|_, cx| {
        beta_viewer.update(cx, |v, _| {
            v.set_view_for_test(3, crate::viewport::Zoom::Manual(1.5));
        });
    });

    handle
        .update(&mut view, |w, window, cx| {
            w.close_tab(&beta_id, window, cx);
            w.close_tab(&gamma_id, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    assert!(view.read(has_closed_tabs));
    assert!(menu_enabled(&mut view));

    // Delete gamma.pdf from disk before reopening: Ctrl/Cmd+Shift+T must skip gamma.pdf,
    // tell the user, and reopen beta.pdf with its saved page=3 and zoom=1.5!
    std::fs::remove_file(root.join("gamma.pdf")).unwrap();
    // The stub cannot load, and a failed open removes its tab. A held test reader lets the
    // reopened beta.pdf join a document with enough pages for page 3.
    let _beta = view.update(|_, cx| {
        let page = crate::layout::PageBox {
            view_box: [0., 0., 612., 792.],
            rotation: 0,
            user_unit: 1.,
        };
        let readers = &cx.global::<Session>().readers;
        readers.inert_pdf_pages(root.join("beta.pdf"), vec![page; 5])
    });
    view.dispatch_action(crate::shell::commands::ReopenClosedTab);
    view.run_until_parked();

    let (tab_count, notices, reopened) = handle
        .update(&mut view, |w, _, cx| {
            let tabs = w.agent_tabs().1;
            let active = w.active_viewer().expect("active viewer");
            (
                tabs.len(),
                w.notice_texts_for_test(),
                active.read(cx).checkpoint_tab("reopened", "pane", cx),
            )
        })
        .unwrap();
    assert_eq!(tab_count, 2, "alpha.pdf plus reopened beta.pdf");
    assert!(
        notices.iter().any(|n| n.contains("gamma.pdf")),
        "missing gamma.pdf must be reported to the user: {notices:?}"
    );
    assert_eq!(
        reopened.source_ref.as_deref(),
        Some(root.join("beta.pdf").to_string_lossy().as_ref())
    );
    assert_eq!(
        (reopened.current_page, reopened.zoom),
        (Some(3), Some(1.5)),
        "reopened tab must carry the closed tab's page and zoom"
    );
    assert!(!view.read(has_closed_tabs));
    assert!(!menu_enabled(&mut view));

    // Closing alpha.pdf after deleting it and trying ReopenClosedTab must report the missing
    // file without opening an extra broken tab.
    let alpha_id = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[0].0.clone())
        .unwrap();
    handle
        .update(&mut view, |w, window, cx| {
            w.close_tab(&alpha_id, window, cx);
        })
        .unwrap();
    std::fs::remove_file(root.join("alpha.pdf")).unwrap();
    let before_count = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1.len())
        .unwrap();
    view.dispatch_action(crate::shell::commands::ReopenClosedTab);
    view.run_until_parked();
    let (after_count, notices) = handle
        .update(&mut view, |w, _, _| {
            (w.agent_tabs().1.len(), w.notice_texts_for_test())
        })
        .unwrap();
    assert_eq!(
        after_count, before_count,
        "missing file must not open an empty tab"
    );
    assert!(
        notices.iter().any(|n| n.contains("alpha.pdf")),
        "missing alpha.pdf must be reported: {notices:?}"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn ordinary_quit_holds_on_failed_checkpoint_and_allows_explicit_quit_preserving_recovery(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("quit-held-checkpoint");
    let store = Store::open(&root).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("book.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();
    // Establish an earlier on-disk checkpoint before disk writes start failing.
    cx.update(write_checkpoints);
    write_queued(&writes, &checkpoints);
    assert_eq!(checkpoints.read_all().unwrap().len(), 1);

    // 1. Ordinary quit when checkpoint write fails: stays open and shows the held toast.
    cx.update(quit);
    for _ in 0..8 {
        cx.run_until_parked();
        for job in writes.try_iter() {
            match job {
                Job::Write { written, .. } => {
                    if let Some(done) = written {
                        let _ = done.send(false);
                    }
                }
                Job::Remove { .. } => {}
                Job::Barrier(done) => {
                    let _ = done.send(false);
                }
            }
        }
    }
    assert_eq!(
        cx.read(workspaces).len(),
        1,
        "failed preservation must keep the window open"
    );
    assert!(!cx.read(is_quitting), "held quit must clear quitting state");
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let has_held_toast = cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts();
        toasts
            .read(cx)
            .item_for_test("quit-preservation-held")
            .is_some_and(|item| item.actions.iter().any(|action| action.id == "quit-anyway"))
    });
    assert!(
        has_held_toast,
        "held quit must show a persistent notice with a quit action"
    );
    assert_eq!(
        checkpoints.read_all().unwrap().len(),
        1,
        "held quit must keep the earlier checkpoint intact"
    );

    // 2. Explicit choice (`quit_anyway`) when writes still fail: closes window and keeps recovery.
    cx.update(quit_anyway);
    for _ in 0..8 {
        cx.run_until_parked();
        for job in writes.try_iter() {
            match job {
                Job::Write { written, .. } => {
                    if let Some(done) = written {
                        let _ = done.send(false);
                    }
                }
                Job::Remove { .. } => {}
                Job::Barrier(done) => {
                    let _ = done.send(false);
                }
            }
        }
    }
    assert!(
        cx.read(workspaces).is_empty(),
        "explicit quit choice must not stay stuck when disk writes fail"
    );
    assert_eq!(
        checkpoints.read_all().unwrap().len(),
        1,
        "forced quit after failed write must retain earlier recovery checkpoint"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// The notice at quit gives the same advice as the one beside the document.
#[gpui::test]
fn a_quit_held_by_the_record_of_the_tabs_says_the_documents_are_safe(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::drill::testing as hooks;
    let root = crate::store::testing::scratch("quit-held-full-disk");
    let checkpoints = Checkpoints::new(Store::open(&root).unwrap());
    let ledger = Ledger::new(checkpoints);
    let (sender, writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("book.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: ledger.clone(),
        });
        let opened = cx.global::<Session>().readers.inert_pdf(path, page);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();
    cx.update(quit);
    for _ in 0..8 {
        cx.run_until_parked();
        for job in writes.try_iter() {
            hooks::on("manifest-temp-written", || {
                Err(std::io::ErrorKind::StorageFull.into())
            });
            ledger.perform(job);
        }
    }
    hooks::clear();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let (title, text) = cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts().read(cx);
        let held = toasts.item_for_test("quit-preservation-held").unwrap();
        (held.title.clone(), held.description.clone().unwrap())
    });
    assert_eq!(title, "The open tabs could not be recorded");
    let folder = root.display().to_string();
    assert!(text.contains(&folder), "{text}");
    assert!(text.starts_with("Your documents and their edits are safe."));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn save_as_unadopted_reports_original_and_skips_recent_while_landed_warning_enters_recent(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::directory::{Change, Init, Mutation, MutationResult, Name};
    use crate::store::drill::{Forced, testing as hooks};
    use crate::workspace::document::SaveIntent;

    cx.executor().allow_parking();
    const ORIG: &[u8] = b"%PDF-1.7\n% original\n%%EOF\n";
    const EDIT: &[u8] = b"\n% first edit\n%%EOF\n";
    const EDIT2: &[u8] = b"\n% second edit\n%%EOF\n";

    let root = crate::store::fsio::resolve_destination(&crate::store::testing::scratch(
        "save-as-unadopted",
    ))
    .unwrap();
    let store = Store::open(&root.join("document-store")).unwrap();
    let make_doc = |name: &str, dir_id: &str, cx: &mut gpui::TestAppContext| {
        let source = root.join(name);
        std::fs::write(&source, ORIG).unwrap();
        let mut dir = DocumentDirectory::create(
            &store,
            Name::File(name),
            Some(dir_id.into()),
            Init::Destination(&source),
        )
        .unwrap();
        assert!(matches!(
            dir.mutate(None, Mutation::new(Change::Append(EDIT)))
                .unwrap(),
            MutationResult::Committed(_)
        ));
        drop(dir);
        let dir = DocumentDirectory::open(&store, dir_id).unwrap();
        let (edits, _) = PilotEdit::recover(source.clone(), &store, dir, "tab", |_| None).unwrap();
        let doc =
            cx.update(|cx| document::recovered(source.clone(), edits, Default::default(), cx));
        (source, doc)
    };

    cx.update(|cx| {
        let _ = test_session(cx);
        cx.global_mut::<Session>().profile = Some(root.join("profile"));
    });

    // 1. Final manifest refusal after B appears on disk: B is written, message says the tab still
    // uses the original, Recent does not record B, and a follow-up Save still targets A.
    let (source_a, doc_a) = make_doc("source-a.pdf", "doc-a", cx);
    let copy_b = root.join("copy-b.pdf");
    let watch_b = copy_b.clone();
    hooks::on("commit", move || {
        if watch_b.exists() {
            Err(std::io::Error::other(Forced))
        } else {
            Ok(())
        }
    });
    let ticket = cx
        .update(|cx| {
            doc_a.update(cx, |doc, cx| {
                doc.begin_save(
                    SaveIntent::SaveAs {
                        path: copy_b.clone(),
                        fact: None,
                    },
                    "",
                    std::sync::Arc::from([]),
                    cx,
                )
            })
        })
        .unwrap()
        .unwrap();
    let done = ticket.run();
    hooks::clear();
    let message = cx
        .update(|cx| doc_a.update(cx, |doc, cx| doc.finish_save(done, cx)))
        .expect("published Save As copy must settle as success with unadopted notice");
    assert!(
        message == crate::pilot_edit::Saved::Unadopted,
        "expected unadopted outcome, got: {message:?}"
    );
    assert_eq!(std::fs::read(&copy_b).unwrap(), [ORIG, EDIT].concat());
    assert_eq!(cx.read(|cx| doc_a.read(cx).destination()), source_a);
    // Wait until the Recent worker processes and publishes any queued opens.
    history::drain_recent_for_test(cx);
    assert!(
        !cx.read(recent_files).iter().any(|(_, p)| p == &copy_b),
        "unadopted Save As target must not enter Recent as opened"
    );
    // Next ordinary Save on the live directory (without cold recovery) still targets A and leaves B untouched.
    {
        let source_live = root.join("source-live.pdf");
        let copy_live_b = root.join("copy-live-b.pdf");
        std::fs::write(&source_live, ORIG).unwrap();
        let mut dir = DocumentDirectory::create(
            &store,
            Name::File("source-live.pdf"),
            Some("doc-live".into()),
            Init::Destination(&source_live),
        )
        .unwrap();
        assert!(matches!(
            dir.mutate(None, Mutation::new(Change::Append(EDIT)))
                .unwrap(),
            MutationResult::Committed(_)
        ));
        let expected = dir.state().current.map(|r| r.id);
        let watch_live_b = copy_live_b.clone();
        hooks::on("commit", move || {
            if watch_live_b.exists() {
                Err(std::io::Error::other(Forced))
            } else {
                Ok(())
            }
        });
        let saved = dir.save(crate::store::directory::SaveOptions {
            expected,
            save_as: Some(&copy_live_b),
            ..Default::default()
        });
        hooks::clear();
        assert!(saved.is_err());
        assert_eq!(
            dir.state().destination.as_deref(),
            Some(source_live.to_string_lossy().as_ref()),
            "live manifest must still target original A after unadopted Save As"
        );
        let expected = dir.state().current.map(|r| r.id);
        assert!(matches!(
            dir.mutate(expected, Mutation::new(Change::Append(EDIT2)))
                .unwrap(),
            MutationResult::Committed(_)
        ));
        let expected = dir.state().current.map(|r| r.id);
        assert!(matches!(
            dir.save(crate::store::directory::SaveOptions {
                expected,
                ..Default::default()
            })
            .unwrap(),
            crate::store::directory::SaveResult::Saved { .. }
        ));
        assert_eq!(
            std::fs::read(&source_live).unwrap(),
            [ORIG, EDIT, EDIT2].concat(),
            "next ordinary Save after unadopted Save As must write to original A"
        );
        assert_eq!(
            std::fs::read(&copy_live_b).unwrap(),
            [ORIG, EDIT].concat(),
            "previously published copy B must remain unchanged"
        );
    }

    // 2. Post-commit warning after B2's manifest landed: B2 IS adopted and enters Recent.
    let (_source_c, doc_c) = make_doc("source-c.pdf", "doc-c", cx);
    let copy_b2 = root.join("copy-b2.pdf");
    let watch_b2 = copy_b2.clone();
    hooks::on("s6-before-release", move || {
        if watch_b2.exists() {
            Err(std::io::Error::other(Forced))
        } else {
            Ok(())
        }
    });
    let ticket2 = cx
        .update(|cx| {
            doc_c.update(cx, |doc, cx| {
                doc.begin_save(
                    SaveIntent::SaveAs {
                        path: copy_b2.clone(),
                        fact: None,
                    },
                    "",
                    std::sync::Arc::from([]),
                    cx,
                )
            })
        })
        .unwrap()
        .unwrap();
    let done2 = ticket2.run();
    hooks::clear();
    let message2 = cx
        .update(|cx| doc_c.update(cx, |doc, cx| doc.finish_save(done2, cx)))
        .expect("landed Save As with post-commit warning must succeed");
    assert!(
        message2 == crate::pilot_edit::Saved::Unacknowledged,
        "landed warning must keep Unacknowledged outcome, got: {message2:?}"
    );
    assert_eq!(std::fs::read(&copy_b2).unwrap(), [ORIG, EDIT].concat());
    assert_eq!(cx.read(|cx| doc_c.read(cx).destination()), copy_b2);
    history::drain_recent_for_test(cx);
    assert!(
        cx.read(recent_files).iter().any(|(_, p)| p == &copy_b2),
        "adopted Save As with post-commit warning must still enter Recent"
    );

    // 3. Positive control: ordinary successful Save As adopts B3 and enters Recent.
    let (_source_d, doc_d) = make_doc("source-d.pdf", "doc-d", cx);
    let copy_b3 = root.join("copy-b3.pdf");
    let ticket3 = cx
        .update(|cx| {
            doc_d.update(cx, |doc, cx| {
                doc.begin_save(
                    SaveIntent::SaveAs {
                        path: copy_b3.clone(),
                        fact: None,
                    },
                    "",
                    std::sync::Arc::from([]),
                    cx,
                )
            })
        })
        .unwrap()
        .unwrap();
    let done3 = ticket3.run();
    let message3 = cx
        .update(|cx| doc_d.update(cx, |doc, cx| doc.finish_save(done3, cx)))
        .expect("ordinary Save As must succeed");
    assert_eq!(message3, crate::pilot_edit::Saved::Done);
    assert_eq!(std::fs::read(&copy_b3).unwrap(), [ORIG, EDIT].concat());
    assert_eq!(cx.read(|cx| doc_d.read(cx).destination()), copy_b3);
    history::drain_recent_for_test(cx);
    assert!(
        cx.read(recent_files).iter().any(|(_, p)| p == &copy_b3),
        "ordinary successful Save As must enter Recent"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn opening_changed_file_into_other_pane_reloads_and_receives_the_new_owner(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::OpenTarget;
    let (root, handle, mut view) = window_of("two-pane-changed-file", &[], cx);
    let path = root.join("shared.pdf");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    view.dispatch_action(crate::shell::commands::NewPaneRight);
    view.run_until_parked();
    let (pane_a, pane_b) = view.read(|cx| {
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        (tabs[0].1.clone(), tabs.last().unwrap().1.clone())
    });
    assert_ne!(pane_a, pane_b);
    let show = |pane: &str, count, view: &mut gpui::VisualTestContext| {
        gpui::TestAppContext::update(view, |cx| {
            let opened = cx
                .global::<Session>()
                .readers
                .inert_pdf_pages(path.clone(), vec![page; count]);
            present_in(
                opened,
                false,
                Some(OpenTarget {
                    window: handle,
                    pane: pane.to_owned(),
                }),
                cx,
            );
        });
        view.run_until_parked();
    };
    std::fs::write(&path, b"%PDF-1.4\n% first edition\n").unwrap();
    show(&pane_b, 1, &mut view);
    let viewer_b = view.read(|cx| {
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        tabs.iter()
            .find(|tab| tab.1.as_str() == pane_b.as_str())
            .unwrap()
            .3
            .clone()
    });
    view.update(|_, cx| {
        viewer_b.update(cx, |v, cx| v.commit_open_for_test(cx));
    });
    let old = view.read(|cx| {
        let viewer = viewer_b.read(cx);
        assert_eq!(viewer.page_count(), 1);
        assert!(!viewer.is_eviction_protected(cx));
        viewer.shared().unwrap().clone()
    });

    view.read(|cx| {
        old.read(cx).edits.as_ref().unwrap().remember_content(1024);
    });

    // Same inode and length, genuinely different bytes and a different page tree.
    // With a fresh file timestamp even the second pane needs the admitted reader.
    std::fs::write(&path, b"%PDF-1.4\n% other edition\n").unwrap();
    show(&pane_a, 3, &mut view);
    view.read(|cx| {
        let workspace = handle.read(cx).unwrap();
        let tabs = workspace.agent_tabs().1;
        let owner_in = |pane: &str| {
            let matching: Vec<_> = tabs
                .iter()
                .filter(|tab| tab.1 == pane && tab.3.read(cx).shared().is_some())
                .collect();
            assert_eq!(matching.len(), 1, "pane {pane} must receive the file");
            let viewer = matching[0].3.read(cx);
            assert_eq!(viewer.page_count(), 3);
            viewer.shared().unwrap().clone()
        };
        let a = owner_in(&pane_a);
        assert_ne!(a, old);
        assert_eq!(a, owner_in(&pane_b), "both panes must share the new owner");
    });
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn same_file_queued_into_two_panes_reaches_both_while_identical_destinations_deduplicate(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::{
        OpenTarget, queued_requests_for_test, submit, submit_in_pane, submit_recent,
    };

    // This test moves one unchanged, already settled file through the open queue.
    crate::store::drill::testing::let_time_pass();
    let (root, handle, mut view) = window_of("two-pane-open-queue", &[], cx);
    let pdf = root.join("shared.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };

    // Split into two live panes.
    view.dispatch_action(crate::shell::commands::NewPaneRight);
    view.run_until_parked();
    let (pane_a, pane_b) = handle
        .update(&mut view, |w, _, _| {
            let tabs = w.agent_tabs().1;
            let a = tabs[0].1.clone();
            let b = tabs.last().unwrap().1.clone();
            assert_ne!(a, b);
            (a, b)
        })
        .unwrap();
    let target_a = OpenTarget {
        window: handle,
        pane: pane_a.clone(),
    };
    let target_b = OpenTarget {
        window: handle,
        pane: pane_b.clone(),
    };

    // 1. While probes are held, requesting the same file into both panes keeps both destinations,
    //    whereas repeated identical pane or untargeted requests deduplicate, and submit_recent
    //    keeps its own request without mutating an earlier untargeted request.
    view.update(|_, cx| {
        submit_in_pane(vec![pdf.clone()], target_a.clone(), cx);
        submit_in_pane(vec![pdf.clone()], target_b.clone(), cx);
        submit_in_pane(vec![pdf.clone()], target_a.clone(), cx);
        submit(vec![pdf.clone()], cx);
        submit(vec![pdf.clone()], cx);
        submit_recent(pdf.clone(), true, cx);
        submit_recent(pdf.clone(), true, cx);
    });
    let queued = view.update(|_, cx| queued_requests_for_test(cx));
    assert_eq!(
        queued,
        vec![
            (pdf.clone(), false, Some(target_a.clone())),
            (pdf.clone(), false, Some(target_b.clone())),
            (pdf.clone(), false, None),
            (pdf.clone(), true, None),
        ],
        "distinct targets and new_tab modes must stay queued while identical requests deduplicate"
    );

    // 2. Reverse order (pane B then pane A) also preserves both destinations and delivers to both panes.
    view.update(|_, cx| {
        crate::application::cancel(cx);
        submit_in_pane(vec![pdf.clone()], target_b.clone(), cx);
        submit_in_pane(vec![pdf.clone()], target_a.clone(), cx);
    });
    let reverse = view.update(|_, cx| queued_requests_for_test(cx));
    assert_eq!(
        reverse,
        vec![
            (pdf.clone(), false, Some(target_b.clone())),
            (pdf.clone(), false, Some(target_a.clone())),
        ]
    );
    for (path, new_tab, target) in reverse {
        cx.update(|cx| {
            let opened = cx.global::<Session>().readers.inert_pdf(path, page);
            present_in(opened, new_tab, target, cx);
        });
    }
    cx.run_until_parked();
    let (tabs_in_a, tabs_in_b) = handle
        .update(&mut view, |w, _, cx| {
            let count_in = |pane: &str| {
                w.agent_tabs()
                    .1
                    .into_iter()
                    .filter(|(_, p, _, viewer)| {
                        *p == pane
                            && viewer
                                .read(cx)
                                .shared()
                                .is_some_and(|s| s.read(cx).destination() == pdf)
                    })
                    .count()
            };
            (count_in(&pane_a), count_in(&pane_b))
        })
        .unwrap();
    assert_eq!(tabs_in_a, 1, "pane A must receive the file");
    assert_eq!(tabs_in_b, 1, "pane B must receive the file");

    // 3. Cap enforcement still counts distinct queued targets against MAX_FILES (256).
    view.update(|_, cx| {
        crate::application::cancel(cx);
        for i in 0..256 {
            submit_in_pane(
                vec![pdf.clone()],
                OpenTarget {
                    window: handle,
                    pane: format!("pane-{i}"),
                },
                cx,
            );
        }
        assert_eq!(crate::application::pending(cx), 256);
        submit_in_pane(
            vec![pdf.clone()],
            OpenTarget {
                window: handle,
                pane: "pane-overflow".into(),
            },
            cx,
        );
        assert_eq!(
            crate::application::pending(cx),
            256,
            "distinct pane targets must still honor the 256-item queue cap"
        );
    });

    crate::store::drill::testing::clear();
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn edits_typed_during_quit_preservation_reenter_confirm_close(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("quit-edit-during-preserve");
    let store = Store::open(&root).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("live.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path.clone(), Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = handle
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();

    // Start ordinary Quit on a clean tab: preservation waits on the checkpoint barrier.
    cx.update(quit);
    cx.run_until_parked();
    assert!(cx.read(is_quitting));
    assert_eq!(cx.read(workspaces).len(), 1);

    // While preservation is still running, the user makes a new edit in the document.
    cx.update(|cx| {
        let shared = viewer.read(cx).shared().unwrap().clone();
        let mut edits = shared.read(cx).edits.clone().unwrap();
        let _ = edits.ink(0, &[vec![[10., 10.], [30., 30.]]], "#112233", 2., 1.);
        shared.update(cx, |doc, cx| doc.set_edits("tab", edits, cx));
    });

    // Preservation finishes cleanly: quit must re-check and prompt instead of dropping the edit.
    for _ in 0..8 {
        cx.run_until_parked();
        write_queued(&writes, &checkpoints);
    }
    assert_eq!(
        cx.read(workspaces).len(),
        1,
        "window must stay open when an edit arrived during quit preservation"
    );
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close"),
        "quit must re-enter ConfirmClose for edits typed while preserving"
    );
    assert!(
        cx.read(|cx| viewer.read(cx).shared().unwrap().read(cx).dirty()),
        "edits typed during preservation must remain intact"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn dont_save_before_failed_checkpoint_retires_refused_edits_on_explicit_quit_keeping_unrefused(
    cx: &mut gpui::TestAppContext,
) {
    use crate::store::directory::{Change, Init, Mutation, MutationResult, Name};

    let root = crate::store::testing::scratch("quit-dont-save-failed-checkpoint");
    let store = Store::open(&root.join("document-store")).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    const ORIG: &[u8] = b"%PDF-1.7\n% orig\n%%EOF\n";
    const EDIT: &[u8] = b"\n% edit\n%%EOF\n";

    // Create two dirty directories: `refused` (user will choose Don't Save) and `unrefused`
    // (an unshown dirty directory not refused by the user, which must stay on disk).
    let refused_path = root.join("refused.pdf");
    std::fs::write(&refused_path, ORIG).unwrap();
    let mut refused_dir = DocumentDirectory::create(
        &store,
        Name::File("refused.pdf"),
        Some("refused-dir".into()),
        Init::Destination(&refused_path),
    )
    .unwrap();
    assert!(matches!(
        refused_dir
            .mutate(None, Mutation::new(Change::Append(EDIT)))
            .unwrap(),
        MutationResult::Committed(_)
    ));
    drop(refused_dir);

    let unrefused_path = root.join("unrefused.pdf");
    std::fs::write(&unrefused_path, ORIG).unwrap();
    let mut unrefused_dir = DocumentDirectory::create(
        &store,
        Name::File("unrefused.pdf"),
        Some("unrefused-dir".into()),
        Init::Destination(&unrefused_path),
    )
    .unwrap();
    assert!(matches!(
        unrefused_dir
            .mutate(None, Mutation::new(Change::Append(EDIT)))
            .unwrap(),
        MutationResult::Committed(_)
    ));
    drop(unrefused_dir);

    let reopened = DocumentDirectory::open(&store, "refused-dir").unwrap();
    let (refused_edits, _) =
        PilotEdit::recover(refused_path.clone(), &store, reopened, "tab", |_| None).unwrap();

    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        let shared =
            document::recovered(refused_path.clone(), refused_edits, Default::default(), cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf(refused_path.clone(), page);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    cx.update(write_checkpoints);
    write_queued(&writes, &checkpoints);
    let handle = cx.read(|cx| workspaces(cx)[0]);

    let fail_writes = |cx: &mut gpui::TestAppContext| {
        for _ in 0..8 {
            cx.run_until_parked();
            for job in writes.try_iter() {
                match job {
                    Job::Write { written, .. } => {
                        if let Some(done) = written {
                            let _ = done.send(false);
                        }
                    }
                    Job::Remove { .. } => {}
                    Job::Barrier(done) => {
                        let _ = done.send(false);
                    }
                }
            }
        }
    };

    // 1. Quit -> Don't Save -> checkpoint fails -> held toast appears.
    cx.update(quit);
    cx.run_until_parked();
    cx.simulate_keystrokes(handle.window(), "down down enter");
    fail_writes(cx);
    assert_eq!(cx.read(workspaces).len(), 1);

    // 2. Explicit Quit from toast -> Don't Save again -> checkpoint still fails -> exits,
    //    retiring `refused-dir` while keeping `unrefused-dir` and the window checkpoint.
    cx.update(quit_anyway);
    cx.run_until_parked();
    cx.simulate_keystrokes(handle.window(), "down down enter");
    fail_writes(cx);
    assert!(cx.read(workspaces).is_empty());

    assert!(
        !checkpoint::holds_unsaved_work(store.root(), "refused-dir"),
        "refused edits confirmed with Don't Save must be retired before forced exit"
    );
    assert!(
        checkpoint::holds_unsaved_work(store.root(), "unrefused-dir"),
        "unrefused edits must stay intact on disk"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn the_last_check_of_a_quit_and_the_close_leave_no_room_for_an_edit(cx: &mut gpui::TestAppContext) {
    use crate::store::directory::{Change, Init, Mutation, MutationResult, Name};

    let root = crate::store::testing::scratch("quit-edit-before-exit");
    let store = Store::open(&root.join("document-store")).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, _writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("late.pdf");
    std::fs::write(&path, b"%PDF-1.7\n% orig\n%%EOF\n").unwrap();
    let mut directory = DocumentDirectory::create(
        &store,
        Name::File("late.pdf"),
        Some("late-dir".into()),
        Init::Destination(&path),
    )
    .unwrap();
    assert!(matches!(
        directory
            .mutate(None, Mutation::new(Change::Append(b"\n% edit\n%%EOF\n")))
            .unwrap(),
        MutationResult::Committed(_)
    ));
    drop(directory);
    let reopened = DocumentDirectory::open(&store, "late-dir").unwrap();
    let (edits, _) = PilotEdit::recover(path.clone(), &store, reopened, "tab", |_| None).unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        let shared = document::recovered(path.clone(), edits, Default::default(), cx);
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();

    let handle = cx.read(|cx| workspaces(cx)[0]);
    let viewer = handle
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    let shared = cx.read(|cx| viewer.read(cx).shared().unwrap().clone());
    let quitting = |allow_unpreserved| Quitting {
        attempt: 7,
        answers: Confirmations::default(),
        allow_unpreserved,
        preserving: true,
        work_written: false,
        windowless: false,
        ended: false,
    };

    // The write ended just after its deadline, and an edit had come meanwhile: the question about
    // it stays open, and the late notice of the held quit does not take its answer away.
    cx.update(|cx| {
        cx.global_mut::<Session>().quitting = Some(quitting(false));
        let outcome = end_quit(7, true, false, cx);
        assert!(matches!(
            outcome,
            crate::application::shutdown::QuitPreserve::Reconfirm
        ));
        quit_held(7, cx);
        assert!(is_quitting(cx), "the open question still belongs to a quit");
    });
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );

    // Don't Save covers the edit, not a note begun after it: their directory stays.
    let changes = cx.read(|cx| {
        let doc = shared.read(cx);
        crate::workspace::close::Changes {
            document: Some((doc.key, doc.edits.as_ref().unwrap().generation())),
            ..Default::default()
        }
    });
    cx.update(|cx| {
        let mut quit = quitting(true);
        quit.answers.record(&changes);
        cx.global_mut::<Session>().quitting = Some(quit);
        shared.update(cx, |doc, cx| {
            let mut note =
                crate::pilot_edit::NoteDraft::new(0, page, [72., 80., 192., 118.], 18.).unwrap();
            note.text = "Not asked about".into();
            doc.set_note("tab", Some(note), cx);
        });
        finish_quit(false, cx);
        // The windows are gone in this same turn, before any background job ends.
        assert!(workspaces(cx).is_empty());
        assert!(quit_ended(cx));
        // A file or the Dock may still ask for a window while the last jobs end.
        reopen(cx);
    });
    cx.run_until_parked();
    assert!(cx.read(workspaces).is_empty());
    assert!(checkpoint::holds_unsaved_work(store.root(), "late-dir"));
    std::fs::remove_dir_all(root).unwrap();
}

/// The time of a quit can end while its traces hang. What the reader discarded is gone by then.
#[gpui::test]
fn discarded_work_does_not_come_back_after_a_quit_whose_traces_hang(cx: &mut gpui::TestAppContext) {
    use crate::{
        application::{
            shutdown,
            update::{StateSummary, test_support},
        },
        jobs::shutdown::Reason,
        store::directory::{Change, Init, Mutation, Name},
    };

    let root = crate::store::testing::scratch("quit-discard-hanging-traces");
    let store = Store::open(&root.join("document-store")).unwrap();
    let (sender, _writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("discarded.pdf");
    std::fs::write(&path, b"%PDF-1.7\n% orig\n%%EOF\n").unwrap();
    let mut directory = DocumentDirectory::create(
        &store,
        Name::File("discarded.pdf"),
        Some("discarded-dir".into()),
        Init::Destination(&path),
    )
    .unwrap();
    directory
        .mutate(None, Mutation::new(Change::Append(b"\n% edit\n%%EOF\n")))
        .unwrap();
    drop(directory);
    let reopened = DocumentDirectory::open(&store, "discarded-dir").unwrap();
    let (edits, _) = PilotEdit::recover(path.clone(), &store, reopened, "tab", |_| None).unwrap();
    crate::engine::ANSWERED_HERE.set(true);
    cx.update(|cx| {
        test_support::install_mock(StateSummary::Idle, cx);
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(Checkpoints::new(store.clone())),
        });
        let shared = document::recovered(path.clone(), edits, Default::default(), cx);
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared);
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    assert!(checkpoint::holds_unsaved_work(
        store.root(),
        "discarded-dir"
    ));

    // The reader has answered Don't Save and quits although the disk failed.
    cx.update(|cx| {
        let viewer = workspaces(cx)[0]
            .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
            .unwrap();
        let shared = viewer.read(cx).shared().unwrap().clone();
        let doc = shared.read(cx);
        let mut answers = Confirmations::default();
        answers.record(&crate::workspace::close::Changes {
            document: Some((doc.key, doc.edits.as_ref().unwrap().generation())),
            ..Default::default()
        });
        cx.global_mut::<Session>().quitting = Some(Quitting {
            attempt: 1,
            answers,
            allow_unpreserved: true,
            preserving: true,
            work_written: false,
            windowless: false,
            ended: false,
        });
    });
    let (saw, seen) = mpsc::channel();
    let (go_on, hanging) = mpsc::channel::<()>();
    let folder = store.root().to_owned();
    let traces = move || {
        let _ = saw.send(checkpoint::holds_unsaved_work(&folder, "discarded-dir"));
        let _ = hanging.recv();
    };
    let until = std::time::Instant::now() + Duration::from_secs(60);
    cx.update(|cx| shutdown::leave(Some(false), || Reason::Graceful, until, traces, cx));
    cx.run_until_parked();
    assert!(
        !seen.recv_timeout(Duration::from_secs(20)).unwrap(),
        "the traces came before the reader's decision"
    );
    drop(go_on);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn quit_is_blocked_during_text_review_apply_ocr_adoption_and_page_operations(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("quit-busy-doc-ops");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("busy.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let revision = crate::engine::file_revision(&path).unwrap();
        let edits = crate::pilot_edit::PilotEdit::new(path.clone(), None);
        let shared = cx.new(|cx| SharedDocument::new(path.clone(), revision, Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();
    assert_eq!(cx.read(workspaces).len(), 1);

    // 1. Text Review Apply (`correcting`) blocks Quit.
    cx.update(|cx| shared.update(cx, |doc, _| doc.correcting = true));
    cx.update(quit);
    cx.run_until_parked();
    assert_eq!(cx.read(workspaces).len(), 1, "correcting must block Quit");
    assert!(!cx.read(is_quitting));
    cx.update(|cx| shared.update(cx, |doc, _| doc.correcting = false));

    // 2. Page operation (`paging`) blocks Quit.
    cx.update(|cx| shared.update(cx, |doc, _| doc.edits.as_mut().unwrap().set_paging(true)));
    cx.update(quit);
    cx.run_until_parked();
    assert_eq!(cx.read(workspaces).len(), 1, "paging must block Quit");
    assert!(!cx.read(is_quitting));
    cx.update(|cx| shared.update(cx, |doc, _| doc.edits.as_mut().unwrap().set_paging(false)));

    // 3. OCR adoption (`ocr.applying()`) blocks Quit.
    cx.update(|cx| {
        shared.update(cx, |doc, _| {
            doc.ocr.status = crate::ocr::session::Status::Applying;
        });
    });
    cx.update(quit);
    cx.run_until_parked();
    assert_eq!(cx.read(workspaces).len(), 1, "OCR adoption must block Quit");
    assert!(!cx.read(is_quitting));
    cx.update(|cx| {
        shared.update(cx, |doc, _| {
            doc.ocr.status = crate::ocr::session::Status::Idle;
        });
    });

    // 4. Positive control: once idle, Quit closes the window cleanly.
    cx.update(quit);
    cx.run_until_parked();
    assert!(cx.read(workspaces).is_empty());

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn local_ocr_adoption_finishes_behind_three_held_folder_calls_and_allows_quit(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("ocr-lane-folder");
    let store_root = crate::store::testing::scratch("ocr-lane-store");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("doc4.pdf");
    let seed_pdf = store_root.join("seed.pdf");
    std::fs::write(&path, crate::whiteboard::build_blank_pdf(1)).unwrap();
    std::fs::write(&seed_pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let revision = crate::engine::file_revision(&path).unwrap();
    let store = crate::store::Store::open(&store_root.join("store")).unwrap();
    let mut edits = crate::pilot_edit::PilotEdit::new(path.clone(), Some(store));
    let initial = edits.ocr_basis().unwrap();
    let adopted = edits
        .adopt_ocr(&initial, &revision, &seed_pdf, &Default::default(), &|| {
            false
        })
        .unwrap();
    edits.ocr_adopted(adopted);
    assert!(
        edits.ocr_basis().unwrap().file_revision.is_none(),
        "working copy must be local to the document store"
    );

    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let shared =
            cx.new(|cx| SharedDocument::new(path.clone(), revision.clone(), Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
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

    let output = crate::jobs::Output::for_test(&store_root);
    std::fs::write(&output.path, crate::whiteboard::build_blank_pdf(1)).unwrap();
    crate::ocr::run::NEXT_WRITTEN.with(|slot| {
        *slot.borrow_mut() = Some((
            crate::ocr::run::Candidate {
                output,
                pages: None,
            },
            Default::default(),
        ));
    });
    cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            doc.start_ocr(crate::ocr::chooser::Pages::All { count: 1 }, cx)
                .unwrap();
        });
    });
    for _ in 0..400 {
        cx.run_until_parked();
        let applied = cx.read(|cx| {
            matches!(
                shared.read(cx).ocr.status,
                crate::ocr::session::Status::Finished(crate::ocr::session::Outcome::Applied { .. })
            )
        });
        if applied {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        cx.read(|cx| matches!(
            shared.read(cx).ocr.status,
            crate::ocr::session::Status::Finished(crate::ocr::session::Outcome::Applied { .. })
        )),
        "local OCR adoption must finish despite three held calls in the same folder"
    );

    cx.update(quit);
    cx.run_until_parked();
    assert!(
        cx.read(is_quitting),
        "Quit must not be refused after local OCR adoption settles"
    );

    drop(guard);
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(store_root);
}

#[gpui::test]
fn local_text_review_apply_and_queued_cancel_behind_three_held_folder_calls(
    cx: &mut gpui::TestAppContext,
) {
    use crate::ocr::{catalog, layout};

    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("review-lane-folder");
    let store_root = crate::store::testing::scratch("review-lane-store");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let review_page = match catalog::from_evb_ocr_lines(
        1,
        &[layout::Line {
            block: 0,
            text: "Hello scan".into(),
            left: 10.0,
            right: 110.0,
            baseline: 200.0,
            size: 12.0,
            role: None,
            heading_level: None,
            paragraph_break: None,
            table_cell: None,
        }],
    ) {
        catalog::Read::Page(page) => page,
        _ => panic!("expected review page"),
    };

    // Part 1: Fourth document with a local working copy settles Text Review Apply on self.lane()
    // despite three held calls in the same folder, then Quit is not refused.
    let local_pdf = root.join("doc4.pdf");
    let seed_pdf = store_root.join("seed.pdf");
    std::fs::write(&local_pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
    std::fs::write(&seed_pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let local_rev = crate::engine::file_revision(&local_pdf).unwrap();
    let store = crate::store::Store::open(&store_root.join("store")).unwrap();
    let mut local_edits = crate::pilot_edit::PilotEdit::new(local_pdf.clone(), Some(store));
    let initial = local_edits.ocr_basis().unwrap();
    let adopted = local_edits
        .adopt_ocr(
            &initial,
            &local_rev,
            &seed_pdf,
            &Default::default(),
            &|| false,
        )
        .unwrap();
    local_edits.ocr_adopted(adopted);

    let local_shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf(local_pdf.clone(), page);
        let shared = cx.new(|cx| {
            SharedDocument::new(local_pdf.clone(), local_rev.clone(), Some(local_edits), cx)
        });
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();

    let folder = cx
        .read(|cx| local_shared.read(cx).destination())
        .parent()
        .unwrap()
        .to_path_buf();
    let mut guard =
        crate::jobs::files::testing::Guard::new(4, std::time::Duration::from_secs(3600));
    for n in 1..=3 {
        guard.hold(folder.join(format!("{n}.pdf")));
    }

    let _rx = cx.update(|cx| {
        local_shared.update(cx, |doc, cx| {
            doc.apply_correction(review_page.clone(), serde_json::json!({}), cx)
                .unwrap()
        })
    });
    for _ in 0..400 {
        cx.run_until_parked();
        if !cx.read(|cx| local_shared.read(cx).correcting) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        !cx.read(|cx| local_shared.read(cx).correcting),
        "local Text Review apply must run on self.lane() without waiting behind held folder calls"
    );
    cx.update(quit);
    cx.run_until_parked();
    assert!(
        cx.read(is_quitting),
        "Quit must not be refused after local Text Review apply settles"
    );

    drop(guard);
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(store_root);
}

#[gpui::test]
fn queued_folder_text_review_apply_cancels_on_quit_without_losing_draft(
    cx: &mut gpui::TestAppContext,
) {
    use crate::ocr::{catalog, layout, review};

    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("review-queued-folder");
    let store_root = crate::store::testing::scratch("review-queued-store");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let review_page = match catalog::from_evb_ocr_lines(
        1,
        &[layout::Line {
            block: 0,
            text: "Hello scan".into(),
            left: 10.0,
            right: 110.0,
            baseline: 200.0,
            size: 12.0,
            role: None,
            heading_level: None,
            paragraph_break: None,
            table_cell: None,
        }],
    ) {
        catalog::Read::Page(page) => page,
        _ => panic!("expected review page"),
    };

    let disk_pdf = root.join("doc4.pdf");
    std::fs::write(&disk_pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let disk_rev = crate::engine::file_revision(&disk_pdf).unwrap();
    let store = crate::store::Store::open(&store_root.join("store")).unwrap();
    let disk_edits = crate::pilot_edit::PilotEdit::new(disk_pdf.clone(), Some(store));
    let disk_shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf(disk_pdf.clone(), page);
        let shared = cx.new(|cx| {
            let mut doc =
                SharedDocument::new(disk_pdf.clone(), disk_rev.clone(), Some(disk_edits), cx);
            let mut draft = review::Draft::new(&review_page);
            draft.edit(0, "Corrected scan".into(), review::Choice::Auto);
            doc.review.put(&review_page, draft);
            doc
        });
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();

    let folder = cx
        .read(|cx| disk_shared.read(cx).destination())
        .parent()
        .unwrap()
        .to_path_buf();
    let mut guard =
        crate::jobs::files::testing::Guard::new(4, std::time::Duration::from_secs(3600));
    for n in 1..=3 {
        guard.hold(folder.join(format!("{n}.pdf")));
    }

    let _apply = cx.update(|cx| {
        disk_shared.update(cx, |doc, cx| {
            doc.apply_correction(review_page.clone(), serde_json::json!({}), cx)
                .unwrap()
        })
    });
    assert!(cx.read(|cx| disk_shared.read(cx).correcting));
    assert_eq!(guard.waiting_count(), 1);

    // Unconfirmed Quit opens ConfirmClose instead of refusing, and cancelling the dialog keeps
    // both the review draft and the queued Apply intact.
    cx.update(quit);
    cx.run_until_parked();
    assert!(
        cx.read(is_quitting),
        "queued folder-lane Text Review apply must not refuse Quit"
    );
    let win = cx.read(workspaces)[0];
    let viewer = win
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(win.window(), "escape");
    cx.run_until_parked();
    assert!(!cx.read(is_quitting));
    assert!(cx.read(|cx| disk_shared.read(cx).correcting));
    assert_eq!(guard.waiting_count(), 1);
    assert!(
        cx.read(|cx| disk_shared.read(cx).review.pending().is_some()),
        "cancelling ConfirmClose must preserve the review draft"
    );

    // Confirmed Quit cancels the queued correction immediately and frees its Waiting entry
    // before the three held calls are released.
    cx.update(quit);
    cx.run_until_parked();
    cx.simulate_keystrokes(win.window(), "down enter");
    cx.run_until_parked();
    assert!(
        !cx.read(|cx| disk_shared.read(cx).correcting),
        "confirmed Quit must settle queued folder-lane Text Review apply immediately"
    );
    assert_eq!(
        guard.waiting_count(),
        0,
        "confirmed Quit must remove queued correction from the queue before held calls release"
    );
    assert!(
        cx.read(|cx| disk_shared.read(cx).review.pending().is_some()),
        "cancelling queued correction must preserve the review draft"
    );
    assert!(cx.read(workspaces).is_empty());

    guard.release();
    std::thread::sleep(std::time::Duration::from_millis(50));
    cx.run_until_parked();
    assert!(cx.read(|cx| disk_shared.read(cx).review.pending().is_some()));

    drop(guard);
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(store_root);
}

#[gpui::test]
fn queued_page_operation_and_undo_cancel_on_confirmed_quit_behind_three_held_folder_calls(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("paging-lane-folder");
    let store_root = crate::store::testing::scratch("paging-lane-store");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = root.join("doc4.pdf");
    std::fs::write(&path, crate::whiteboard::build_blank_pdf(2)).unwrap();
    let revision = crate::engine::file_revision(&path).unwrap();

    // Part 1: Queued page operation (Rotate) on a published document behind 3 held folder calls.
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let store = crate::store::Store::open(&store_root.join("store1")).unwrap();
        let mut edits = crate::pilot_edit::PilotEdit::new(path.clone(), Some(store));
        edits.import(vec![], &revision).unwrap();
        let shared =
            cx.new(|cx| SharedDocument::new(path.clone(), revision.clone(), Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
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

    let op_task = cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let generation = doc.generation;
            doc.run_pages(
                crate::pilot_edit::PageOp::Rotate {
                    pages: vec![0],
                    angle: 90,
                },
                [page, page].into(),
                generation,
                false,
                cx,
            )
            .unwrap()
        })
    });
    assert!(cx.read(|cx| shared.read(cx).paging()));
    assert_eq!(guard.waiting_count(), 1);
    cx.update(quit);
    cx.run_until_parked();
    assert!(
        !cx.read(|cx| shared.read(cx).paging()),
        "confirmed Quit must cancel queued page operation immediately"
    );
    assert_eq!(
        guard.waiting_count(),
        0,
        "queued page operation must be removed from queue before held calls release"
    );
    assert!(cx.read(workspaces).is_empty());
    drop(op_task);
    drop(guard);

    // Part 2: Queued Undo (`run_step`) over a file checkpoint behind 3 held folder calls.
    let path2 = root.join("doc5.pdf");
    let seed_pdf = store_root.join("seed.pdf");
    std::fs::write(&path2, crate::whiteboard::build_blank_pdf(1)).unwrap();
    std::fs::write(&seed_pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let rev2 = crate::engine::file_revision(&path2).unwrap();
    let store2 = crate::store::Store::open(&store_root.join("store2")).unwrap();
    let mut edits2 = crate::pilot_edit::PilotEdit::new(path2.clone(), Some(store2));
    let initial = edits2.ocr_basis().unwrap();
    let adopted = edits2
        .adopt_ocr(&initial, &rev2, &seed_pdf, &Default::default(), &|| false)
        .unwrap();
    edits2.ocr_adopted(adopted);

    let shared2 = cx.update(|cx| {
        let options = test_session(cx);
        let opened = cx
            .global::<Session>()
            .readers
            .inert_pdf(path2.clone(), page);
        let shared =
            cx.new(|cx| SharedDocument::new(path2.clone(), rev2.clone(), Some(edits2), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();

    let folder2 = cx
        .read(|cx| shared2.read(cx).destination())
        .parent()
        .unwrap()
        .to_path_buf();
    let mut guard2 =
        crate::jobs::files::testing::Guard::new(4, std::time::Duration::from_secs(3600));
    for n in 1..=3 {
        guard2.hold(folder2.join(format!("{n}.pdf")));
    }

    let step_task = cx.update(|cx| {
        shared2.update(cx, |doc, cx| {
            let ticket = match doc
                .edits
                .as_mut()
                .unwrap()
                .begin_step(crate::history::ledger::Direction::Undo, false)
                .unwrap()
            {
                crate::pilot_edit::Step::File(ticket) => *ticket,
                crate::pilot_edit::Step::Done(_) => panic!("expected file Undo step"),
            };
            doc.run_step(ticket, None, cx).unwrap()
        })
    });
    assert!(cx.read(|cx| shared2.read(cx).paging()));
    assert_eq!(guard2.waiting_count(), 1);

    // Document is dirty (unwritten OCR revision), so Quit prompts first, then Discard confirms.
    cx.update(quit);
    cx.run_until_parked();
    assert!(cx.read(is_quitting));
    let win2 = cx.read(workspaces)[0];
    cx.simulate_keystrokes(win2.window(), "down down enter");
    cx.run_until_parked();
    assert!(
        !cx.read(|cx| shared2.read(cx).paging()),
        "confirmed Quit must cancel queued Undo immediately"
    );
    assert_eq!(
        guard2.waiting_count(),
        0,
        "queued Undo must be removed from queue before held calls release"
    );
    assert!(cx.read(workspaces).is_empty());

    drop(step_task);
    drop(guard2);
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(store_root);
}

#[gpui::test]
fn keep_copy_deduplicates_while_waiting_behind_three_held_folder_calls(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    let root = crate::store::testing::scratch("keep-copy-folder");
    let store_root = crate::store::testing::scratch("keep-copy-store");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = full_name(&root.join("doc4.pdf"));
    let folder = path.parent().unwrap().to_path_buf();
    std::fs::write(&path, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let revision = crate::engine::file_revision(&path).unwrap();
    let store = crate::store::Store::open(&store_root.join("store")).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let mut edits = crate::pilot_edit::PilotEdit::new(path.clone(), Some(store.clone()));
    edits.import(vec![], &revision).unwrap();

    let shared = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer::start(checkpoints));
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        let shared =
            cx.new(|cx| SharedDocument::new(path.clone(), revision.clone(), Some(edits), cx));
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
        shared
    });
    cx.run_until_parked();

    let mut guard =
        crate::jobs::files::testing::Guard::new(4, std::time::Duration::from_secs(3600));
    for n in 1..=3 {
        guard.hold(folder.join(format!("{n}.pdf")));
    }

    // Store three distinct drafts in a row while the folder lane is congested: each round
    // must persist its new draft, yet at most one keep_copy may wait in the folder lane.
    for round in 1..=3u64 {
        let expected = format!("draft {round}");
        let mut flushed = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                let mut note =
                    crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
                note.text = expected.clone();
                doc.set_note("tab-1", Some(note), cx);
                doc.flush_drafts(cx)
            })
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let stored = loop {
            cx.run_until_parked();
            match flushed.try_recv() {
                Ok(Some(ok)) => break ok,
                Ok(None) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "draft round {round} did not finish storing in time"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => panic!("draft round {round} flush channel closed"),
            }
        };
        assert!(stored, "draft round {round} must store successfully");
        let directory = cx
            .read(|cx| shared.read(cx).directory())
            .expect("stored draft must bind a document directory");
        let persisted = DocumentDirectory::open(&store, &directory)
            .unwrap()
            .drafts()
            .unwrap()
            .expect("drafts must be readable from the store")
            .to_string();
        assert!(
            persisted.contains(&expected),
            "draft round {round} must write {expected:?} to the store, got {persisted}"
        );
        assert_eq!(
            cx.read(|cx| shared.read(cx).destination()).parent(),
            Some(folder.as_path()),
            "document destination folder must match the held folder lane"
        );
        assert_eq!(
            guard.waiting_count(),
            1,
            "draft round {round} must not enqueue a duplicate keep_copy"
        );
    }

    guard.release();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while guard.waiting_count() > 0 && std::time::Instant::now() < deadline {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(guard.waiting_count(), 0);

    cx.update(|cx| cx.global_mut::<Session>().writer = None);
    drop(guard);
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(store_root);
}

/// N3: A tab's export toast stays hidden while another tab is active, keeps
/// ticking without restarting on return, never revives after expiry, and shows
/// a fresh toast when a new export finishes on that tab.
#[gpui::test]
fn tab_switch_does_not_restart_or_revive_tab_toast_and_shows_new_outcome(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("toast-tab-switch");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        let seed = |name: &str, cx: &App| {
            let path = root.join(name);
            std::fs::write(&path, b"%PDF-1.4\n").unwrap();
            Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path, page)))
        };
        let first = seed("first.pdf", cx);
        let second = seed("second.pdf", cx);
        window::open(options, vec![first, second], None, cx);
    });
    cx.run_until_parked();

    let handle = cx.read(workspaces)[0];
    let (tab0_id, tab0_viewer, tab1_id, toasts) = handle
        .update(cx, |w, _, _| {
            let (_, tabs) = w.agent_tabs();
            (
                tabs[0].0.clone(),
                tabs[0].3.clone(),
                tabs[1].0.clone(),
                w.toasts(),
            )
        })
        .unwrap();

    let draw = |cx: &mut gpui::TestAppContext| {
        let mut visual = gpui::VisualTestContext::from_window(handle.window(), cx);
        visual.refresh().unwrap();
        cx.run_until_parked();
    };

    // Activate tab 0 and finish an export on it.
    handle
        .update(cx, |w, window, cx| {
            assert!(w.activate_tab(&tab0_id, window, cx));
            tab0_viewer.update(cx, |v, cx| {
                v.set_export_outcome_for_test("Exported to PNG", cx);
            });
        })
        .unwrap();
    draw(cx);

    let toast_id = format!("export-{tab0_id}");
    assert_eq!(
        cx.read(|cx| toasts.read(cx).visible_ids()),
        vec![toast_id.clone()]
    );
    let initial_remaining = cx
        .read(|cx| toasts.read(cx).remaining(&toast_id))
        .expect("export toast must have a finite lifetime");

    // Switch to tab 1: toast hides, but keeps ticking in the background.
    handle
        .update(cx, |w, window, cx| {
            assert!(w.activate_tab(&tab1_id, window, cx));
        })
        .unwrap();
    draw(cx);
    assert!(
        cx.read(|cx| toasts.read(cx).visible_ids()).is_empty(),
        "tab 0's toast must stay hidden while tab 1 is active"
    );

    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();

    // Switch back to tab 0: countdown must have progressed (never restarted).
    handle
        .update(cx, |w, window, cx| {
            assert!(w.activate_tab(&tab0_id, window, cx));
        })
        .unwrap();
    draw(cx);
    assert_eq!(
        cx.read(|cx| toasts.read(cx).visible_ids()),
        vec![toast_id.clone()]
    );
    let after_return = cx
        .read(|cx| toasts.read(cx).remaining(&toast_id))
        .expect("toast should still have remaining time");
    assert!(
        after_return <= initial_remaining.saturating_sub(std::time::Duration::from_millis(1500)),
        "returning to tab 0 must not restart toast countdown: initial={initial_remaining:?}, after={after_return:?}"
    );

    // Switch back to tab 1 and let the remaining lifetime expire while hidden.
    handle
        .update(cx, |w, window, cx| {
            assert!(w.activate_tab(&tab1_id, window, cx));
        })
        .unwrap();
    draw(cx);
    cx.executor()
        .advance_clock(initial_remaining + std::time::Duration::from_secs(1));
    cx.run_until_parked();

    // Returning to tab 0 must NEVER revive the expired toast.
    handle
        .update(cx, |w, window, cx| {
            assert!(w.activate_tab(&tab0_id, window, cx));
        })
        .unwrap();
    draw(cx);
    assert!(
        cx.read(|cx| toasts.read(cx).visible_ids()).is_empty(),
        "expired toast must never reappear on return to tab 0"
    );

    // Running a NEW export with the exact same message on tab 0 must show a fresh toast.
    handle
        .update(cx, |_, _, cx| {
            tab0_viewer.update(cx, |v, cx| {
                v.set_export_outcome_for_test("Exported to PNG", cx);
            });
        })
        .unwrap();
    draw(cx);
    assert_eq!(
        cx.read(|cx| toasts.read(cx).visible_ids()),
        vec![toast_id],
        "a new export outcome on tab 0 must show even with the same message"
    );

    std::fs::remove_dir_all(root).unwrap();
}

/// Moving a tab with an open text box to another window does not carry field
/// typing history, so Ctrl+Z / Cmd+Z on the empty field must fall through to
/// document Undo immediately rather than doing nothing until the box is left.
#[gpui::test]
fn undo_after_moving_tab_with_open_text_box_falls_through_to_document_undo(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("undo-after-tab-move-textbox");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let (shared_label, shared_sticky) = cx.update(|cx| {
        let options = test_session(cx);
        let path_a = root.join("doc-a.pdf");
        let path_b = root.join("doc-b.pdf");
        std::fs::write(&path_a, b"%PDF-1.4\n").unwrap();
        std::fs::write(&path_b, b"%PDF-1.4\n").unwrap();
        let rev_a = crate::engine::file_revision(&path_a).unwrap();
        let rev_b = crate::engine::file_revision(&path_b).unwrap();
        let mut edits_a = crate::pilot_edit::PilotEdit::new(path_a.clone(), None);
        edits_a.import(vec![], &rev_a).unwrap();
        // Put a committed text box in history on doc-a so document Undo has an entry.
        let mut base_box = crate::pilot_edit::NoteDraft::label(
            0,
            crate::pilot_edit::geometry::Rect {
                left: 120.,
                top: 620.,
                width: 140.,
                height: 40.,
            },
            14.,
            0,
        )
        .annotation()
        .clone();
        base_box.fields["text"] = serde_json::json!("Committed text box");
        let box_id = base_box.identity.id.clone();
        edits_a.import(vec![base_box], &rev_a).unwrap();
        edits_a
            .restyle(&box_id, "fontSize", serde_json::json!(18.))
            .unwrap();
        let shared_a = cx.new(|cx| SharedDocument::new(path_a.clone(), rev_a, Some(edits_a), cx));
        let mut edits_b = crate::pilot_edit::PilotEdit::new(path_b.clone(), None);
        edits_b.import(vec![], &rev_b).unwrap();
        let shared_b = cx.new(|cx| SharedDocument::new(path_b.clone(), rev_b, Some(edits_b), cx));
        let mut seed_a = Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path_a, page)));
        seed_a.tab.shared = Some(shared_a.clone());
        let mut seed_b = Seed::opened(Ok(cx.global::<Session>().readers.inert_pdf(path_b, page)));
        seed_b.tab.shared = Some(shared_b.clone());
        window::open(options, vec![seed_a, seed_b], None, cx);
        (shared_a, shared_b)
    });
    cx.run_until_parked();

    let win1 = cx.read(|cx| workspaces(cx)[0]);
    let (tab_a, viewer_a, tab_b, viewer_b) = win1
        .update(cx, |w, _, _| {
            let (_, tabs) = w.agent_tabs();
            (
                tabs[0].0.clone(),
                tabs[0].3.clone(),
                tabs[1].0.clone(),
                tabs[1].3.clone(),
            )
        })
        .unwrap();

    // Case 1: Existing text box opened in Window 1, then tab moved to Window 2.
    win1.update(cx, |w, window, cx| {
        assert!(w.activate_tab(&tab_a, window, cx));
        let saved = shared_label
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .live()
            .next()
            .unwrap()
            .clone();
        viewer_a.update(cx, |v, cx| {
            let draft = crate::pilot_edit::NoteDraft::editing(&saved).expect("edit text box");
            v.restore_note_for_test(draft, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    // Move tab A to a new window.
    win1.update(cx, |_, window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::MoveTabToNewWindow), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| workspaces(cx).len()), 2);

    let win2 = cx.read(|cx| workspaces(cx)[1]);
    let viewer2 = win2
        .update(cx, |w, window, _| {
            window.activate_window();
            w.agent_tabs().1[0].3.clone()
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer2.read(cx).note_draft(cx).map(|d| d.text)),
        Some("Committed text box".to_owned()),
        "moved tab must keep the open text box"
    );

    // Typing new text in Window 2 still undoes locally first, then a second
    // Undo (empty field stack) falls through to document Undo immediately.
    let undo_key = if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    };
    {
        let mut visual = gpui::VisualTestContext::from_window(win2.window(), cx);
        visual.refresh().unwrap();
        visual.simulate_input("!");
        cx.run_until_parked();
    }
    assert_eq!(
        cx.read(|cx| viewer2.read(cx).note_draft(cx).map(|d| d.text)),
        Some("Committed text box!".to_owned())
    );
    // First Undo: field-local undo removes "!", keeping the box open.
    cx.simulate_keystrokes(win2.window(), undo_key);
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer2.read(cx).note_draft(cx).map(|d| d.text)),
        Some("Committed text box".to_owned()),
        "first Undo must undo local field typing"
    );
    // Second Undo: field undo stack is now empty, so Undo must fall through to document Undo.
    cx.simulate_keystrokes(win2.window(), undo_key);
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| shared_label
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .live()
            .next()
            .unwrap()
            .fields["fontSize"]
            .clone()),
        serde_json::json!(14.),
        "Undo with empty field history must fall through to document Undo immediately"
    );
    assert!(
        cx.read(|cx| shared_label.read(cx).edits.as_ref().unwrap().can_redo()),
        "undone document edit must be redoable"
    );

    // A sticky note owns its typing history. Only the page can undo a committed note.
    win1.update(cx, |w, window, cx| {
        window.activate_window();
        assert!(w.activate_tab(&tab_b, window, cx));
        viewer_b.update(cx, |v, cx| {
            let mut draft = crate::pilot_edit::NoteDraft::sticky(0, page, [120., 620.], "#f59e0b")
                .expect("sticky draft");
            draft.text = "Unsaved moved draft".into();
            v.restore_note_for_test(draft, cx);
            let focus = v.focus_handle(cx);
            window.focus(&focus, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    {
        let mut visual = gpui::VisualTestContext::from_window(win1.window(), cx);
        visual.refresh().unwrap();
    }
    cx.simulate_keystrokes(win1.window(), undo_key);
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer_b.read(cx).note_draft(cx).unwrap().text),
        "Unsaved moved draft"
    );
    assert!(!cx.read(|cx| shared_sticky.read(cx).edits.as_ref().unwrap().can_redo()));
    cx.simulate_keystrokes(
        win1.window(),
        if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        },
    );
    cx.run_until_parked();
    assert!(cx.read(|cx| viewer_b.read(cx).note_draft(cx).is_none()));
    assert_eq!(
        cx.read(|cx| shared_sticky
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .live()
            .next()
            .unwrap()
            .fields["contents"]
            .clone()),
        serde_json::json!("Unsaved moved draft")
    );
    cx.simulate_keystrokes(win1.window(), undo_key);
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| shared_sticky
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .live()
            .count()),
        0
    );
    assert!(cx.read(|cx| shared_sticky.read(cx).edits.as_ref().unwrap().can_redo()));

    // Case 3: an empty search box has nothing to undo or redo, and never reaches the pages.
    win1.update(cx, |_, window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::Find), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let focused = win1
        .update(cx, |_, window, cx| {
            !viewer_b.read(cx).focus_handle(cx).is_focused(window)
        })
        .unwrap();
    assert!(focused, "Find puts the keyboard into the search box");
    let redo_key = if cfg!(target_os = "macos") {
        "cmd-shift-z"
    } else {
        "ctrl-shift-z"
    };
    cx.simulate_keystrokes(win1.window(), redo_key);
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| shared_sticky
            .read(cx)
            .edits
            .as_ref()
            .unwrap()
            .live()
            .count()),
        0,
        "Redo in the search box must not bring back a page edit"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn an_open_from_start_changes_the_window_only_when_its_first_page_is_ready(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("open-commit");
    let [older, newer, next] = ["older.pdf", "newer.pdf", "next.pdf"].map(|name| {
        let path = root.join(name);
        std::fs::write(&path, b"%PDF-1.4\n").unwrap();
        path
    });
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let options = Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
        memory: None,
    };
    let _keep = cx.update(|cx| {
        cx.set_global(Settings::load(Some(&root)));
        crate::field::install(cx);
        crate::ui::install(cx);
        crate::application::install_test_workspace(cx);
        crate::assistant::runtime::install_with(None, true, vec![], cx);
        install(
            Some(root.clone()),
            None,
            Recent::load(Some(&root), false).unwrap(),
            options.clone(),
            (900., 672.),
            cx,
        );
        opened_file(&older, cx);
        opened_file(&newer, cx);
        let reader = cx
            .global::<Session>()
            .readers
            .inert_pdf_pages(next.clone(), vec![page; 2]);
        window::open(options.clone(), vec![], None, cx);
        reader
    });
    cx.run_until_parked();
    let window = cx.read(|cx| workspaces(cx)[0]);
    let draw = |cx: &mut gpui::TestAppContext| {
        // Through the untyped handle: a draw renders the root view.
        cx.update_window(window.window(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        cx.run_until_parked();
    };
    let open = |cx: &mut gpui::TestAppContext, path: &PathBuf| {
        cx.update(|cx| {
            window
                .update(cx, |workspace, window, cx| {
                    workspace.open_prepared(path.clone(), false, None, window, cx);
                })
                .unwrap();
        });
        cx.run_until_parked();
        draw(cx);
    };
    // Tab name, window title, menu names and Recent Files.
    let shown = |cx: &mut gpui::TestAppContext| {
        cx.update(|cx| {
            let (tab, title) = window
                .update(cx, |workspace, _, cx| {
                    let viewer = workspace.active_viewer().unwrap();
                    (
                        viewer.read(cx).shown_title(cx),
                        workspace.title().to_owned(),
                    )
                })
                .unwrap();
            let menus: Vec<String> = cx
                .get_menus()
                .unwrap_or_default()
                .into_iter()
                .map(|menu| menu.name.to_string())
                .collect();
            let recent: Vec<String> = recent_files(cx).into_iter().map(|file| file.0).collect();
            (tab, title, menus, recent)
        })
    };
    draw(cx);
    let start = shown(cx);
    assert_eq!(start.3, ["newer.pdf", "older.pdf"]);

    // A file already in Recent that does not open keeps its place.
    std::fs::remove_file(&older).unwrap();
    open(cx, &older);
    assert_eq!(shown(cx), start);

    open(cx, &next);
    assert_eq!(shown(cx), start, "attached, but no page to paint yet");

    cx.update(|cx| {
        window
            .update(cx, |workspace, _, cx| {
                let viewer = workspace.active_viewer().unwrap();
                viewer.update(cx, |viewer, cx| viewer.upload_planned_tiles_for_test(cx));
            })
            .unwrap();
    });
    draw(cx);
    let (tab, title, menus, recent) = shown(cx);
    assert_eq!(tab, "next.pdf");
    assert!(title.contains("next.pdf"), "{title}");
    assert!(menus.iter().any(|name| name == "Pages"), "{menus:?}");
    assert_eq!(recent, ["next.pdf", "newer.pdf", "older.pdf"]);
}

#[test]
fn crash_after_combine_before_first_checkpoint_restores_the_pdf_for_save_as() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let output = root.path().join("engine.pdf");
    let name = root.path().join("Combined.pdf");
    let bytes = crate::whiteboard::build_blank_pdf(3);
    std::fs::write(&output, &bytes).unwrap();
    let directory = PilotEdit::generated_in(&store, name.clone(), &output)
        .unwrap()
        .directory_id()
        .unwrap();
    std::fs::remove_file(output).unwrap();
    assert!(checkpoints.read_all().unwrap().is_empty());

    let mut restored = claim(&checkpoints).unwrap();
    assert_eq!(restored.claim.windows.len(), 1);
    assert_eq!(restored.claim.windows[0].workspace.tabs.len(), 1);
    assert_eq!(restored.claim.documents(), 1);
    let tab = &restored.claim.windows[0].workspace.tabs[0];
    assert!(tab.source_ref.is_none());
    assert_eq!(tab.file_name.as_deref(), Some("Combined.pdf"));
    let recovered = restored
        .recovered
        .remove(&directory)
        .unwrap()
        .expect("combined bytes must reopen");
    assert_eq!(recovered.source.file_name(), name.file_name());
    assert!(recovered.edits.needs_save_as());
    assert!(!recovered.edits.projection().published_destination);
    assert_eq!(
        std::fs::read(&recovered.edits.working().unwrap().path).unwrap(),
        bytes
    );
    assert!(!name.exists(), "recovery must not publish the document");
}

/// The power goes after a Save has recorded that its file holds everything, and before the drafts are written
/// anew: only the file beside the drafts has what was typed while the Save ran. The start must not take the
/// document for a finished one, whether a window names it or not.
#[test]
fn work_typed_during_a_finished_save_comes_back_at_the_next_start() {
    use crate::store::directory::DraftGuard;
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    for (left, is_named) in [
        ("typed", true),
        ("typed", false),
        ("nothing", true),
        ("nothing", false),
        ("damaged", true),
        ("damaged", false),
    ] {
        let case = format!("{left}, named: {is_named}");
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(&root.path().join("store")).unwrap();
        let checkpoints = Checkpoints::new(store.clone());
        let path = root.path().join("book.pdf");
        std::fs::write(&path, crate::whiteboard::build_blank_pdf(2)).unwrap();
        let revision = crate::engine::file_revision(&path).unwrap();
        let mut edits = PilotEdit::new(path, Some(store.clone()));
        edits.import(vec![], &revision).unwrap();
        let mut note =
            crate::pilot_edit::NoteDraft::sticky(1, page, [80., 700.], "#ffd400").unwrap();
        note.text = "Typed while it saved".into();
        let notes = [("tab".to_owned(), note)].into_iter().collect();
        let permit = Arc::new(());
        let directory = edits
            .store_drafts(&revision, &notes, &Arc::downgrade(&permit))
            .unwrap()
            .unwrap();
        if is_named {
            let claimed = checkpoints.plan_claim().unwrap();
            checkpoints.write("w-1", &claimed.windows[0]).unwrap();
        }
        let mut document = DocumentDirectory::open(&store, &directory).unwrap();
        let typed = document.drafts().unwrap().unwrap();
        document
            .set_drafts(None, None, DraftGuard::default())
            .unwrap();
        let (files, _) = document.begin_meanwhile();
        let drafts = if left == "nothing" {
            json!(null)
        } else {
            typed
        };
        files.write(&[(1, drafts)]).unwrap();
        let folder = document.path("");
        assert!(!document.state().dirty);
        drop(document);
        if left == "damaged" {
            let names = crate::store::fsio::list(&folder).unwrap();
            let name = names.iter().find(|name| name.contains("meanwhile"));
            std::fs::write(folder.join(name.unwrap()), b"{").unwrap();
        }

        // There is no engine here to read the pages.
        let mut restored = claim_reading(&checkpoints, &Waiting::default(), move |_| {
            Box::new(move |_| Some(page))
        })
        .unwrap();
        let recovered = restored.recovered.remove(&directory);
        match left {
            "typed" => {
                let notes = recovered.expect(&case).expect(&case).notes;
                let texts: Vec<_> = notes.values().map(|note| note.text.as_str()).collect();
                assert_eq!(texts, ["Typed while it saved"], "{case}");
            }
            "nothing" => {
                assert!(recovered.is_none(), "{case}");
                assert!(!folder.exists(), "{case}");
            }
            _ => {
                assert!(recovered.expect(&case).is_err(), "{case}");
                let mut names = crate::store::fsio::list(&folder).unwrap();
                // A disk that shares blocks gives the document its private copy at the first edit.
                names.retain(|name| name != "r1.pdf");
                names.sort();
                assert_eq!(
                    names,
                    ["drafts-meanwhile-1.json", "manifest.json"],
                    "{case}"
                );
            }
        }
    }
}

/// A Save As of a document without changes, whose drafts were never written. The reader writes a note while it
/// runs, and the power goes: at each point of the Save the start brings the note back.
#[test]
fn a_note_written_during_a_save_as_of_an_unchanged_document_comes_back() {
    use crate::store::drill::{Forced, testing};
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let points = [
        "s2a-committed",
        "s3-reserved",
        "s3-copied",
        "s3-staged",
        "s4-checked",
        "s4-replaced",
        "s5-before-acknowledge",
    ];
    for (nth, cut) in points.into_iter().enumerate() {
        for typed in &points[..=nth] {
            let case = format!("typed at {typed}, cut at {cut}");
            let root = tempfile::tempdir().unwrap();
            let store = Store::open(&root.path().join("store")).unwrap();
            let checkpoints = Checkpoints::new(store.clone());
            let (path, copy) = (root.path().join("book.pdf"), root.path().join("copy.pdf"));
            std::fs::write(&path, crate::whiteboard::build_blank_pdf(2)).unwrap();
            let revision = crate::engine::file_revision(&path).unwrap();
            let mut edits = PilotEdit::new(path, Some(store));
            edits.import(vec![], &revision).unwrap();
            assert!(!edits.dirty() && edits.directory_id().is_none(), "{case}");
            let ticket = edits
                .begin_save(Some(&copy), &revision, vec![page; 2].into(), false)
                .unwrap();
            let mut note =
                crate::pilot_edit::NoteDraft::sticky(1, page, [80., 700.], "#ffd400").unwrap();
            note.text = "Typed while it saved".into();
            let notes: crate::pilot_edit::NoteDrafts =
                [("tab".to_owned(), note)].into_iter().collect();
            let write = {
                let (during, edits) = (ticket.during(), edits.clone());
                move || {
                    let _ = during.update(edits.clone(), notes.clone());
                    assert_eq!(during.write(), Some(true));
                }
            };
            // Nothing after the point runs, as after a kill.
            let kill = || -> std::io::Result<()> { std::panic::resume_unwind(Box::new(Forced)) };
            if *typed == cut {
                testing::on(cut, move || {
                    write();
                    kill()
                });
            } else {
                testing::on(typed, move || {
                    write();
                    Ok(())
                });
                testing::on(cut, kill);
            }
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ticket.run()));
            testing::clear();
            assert!(ended.is_err(), "{case}: the Save never came there");
            drop(edits);

            // There is no engine here to read the pages.
            let restored = claim_reading(&checkpoints, &Waiting::default(), move |_| {
                Box::new(move |_| Some(page))
            })
            .unwrap();
            assert_eq!(restored.recovered.len(), 1, "{case}");
            let recovered = restored.recovered.into_values().next().unwrap();
            let notes = recovered.expect(&case).notes;
            let texts: Vec<_> = notes.values().map(|note| note.text.as_str()).collect();
            assert_eq!(texts, ["Typed while it saved"], "{case}");
        }
    }
}

/// The app dies during a Save As, and the disk of the profile is full at the next start. What was written of
/// the note during the Save is its only copy, so it stays for a start that has room.
#[test]
fn a_note_written_during_a_save_outlives_a_start_on_a_full_disk() {
    use crate::store::drill::{Forced, testing};
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (path, copy) = (root.path().join("book.pdf"), root.path().join("copy.pdf"));
    std::fs::write(&path, crate::whiteboard::build_blank_pdf(2)).unwrap();
    let revision = crate::engine::file_revision(&path).unwrap();
    let mut edits = PilotEdit::new(path, Some(store));
    edits.import(vec![], &revision).unwrap();
    let ticket = edits
        .begin_save(Some(&copy), &revision, vec![page; 2].into(), false)
        .unwrap();
    let mut note = crate::pilot_edit::NoteDraft::sticky(1, page, [80., 700.], "#ffd400").unwrap();
    note.text = "Typed while it saved".into();
    let notes: crate::pilot_edit::NoteDrafts = [("tab".to_owned(), note)].into_iter().collect();
    let (during, typed) = (ticket.during(), edits.clone());
    testing::on("s3-copied", move || {
        let _ = during.update(typed.clone(), notes.clone());
        assert_eq!(during.write(), Some(true));
        std::panic::resume_unwind(Box::new(Forced))
    });
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ticket.run()));
    testing::clear();
    assert!(ended.is_err());
    drop(edits);

    let start = || {
        claim_reading(&checkpoints, &Waiting::default(), move |_| {
            Box::new(move |_| Some(page))
        })
        .unwrap()
        .recovered
    };
    testing::on("commit", || Err(std::io::ErrorKind::StorageFull.into()));
    let full = start();
    testing::clear();
    assert!(full.into_values().all(|recovered| recovered.is_err()));
    let recovered = start().into_values().next().expect("the note comes back");
    let notes = recovered.unwrap().notes;
    let texts: Vec<_> = notes.values().map(|note| note.text.as_str()).collect();
    assert_eq!(texts, ["Typed while it saved"]);
}

#[test]
fn a_scan_cleanup_result_the_old_app_never_opened_is_restored_for_save_as() {
    use crate::scan::completed::{self, testing};
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let bytes = crate::whiteboard::build_blank_pdf(2);
    let uuid = "0b7c2d1e-1111-4222-8333-444455556666";
    let entry = testing::finished(root.path(), uuid, "Book-clean.pdf", &bytes);
    std::fs::write(testing::journal(root.path()), json!([entry]).to_string()).unwrap();
    completed::bring_in(root.path(), &checkpoints);

    let restored = claim(&checkpoints).unwrap();
    assert_eq!(restored.claim.documents(), 1);
    let tab = &restored.claim.windows[0].workspace.tabs[0];
    assert!(tab.source_ref.is_none());
    assert_eq!(tab.file_name.as_deref(), Some("Book-clean.pdf"));
    let (_, recovered) = restored.recovered.into_iter().next().unwrap();
    let recovered = recovered.expect("the result must reopen");
    assert!(recovered.edits.needs_save_as());
    assert_eq!(
        std::fs::read(&recovered.edits.working().unwrap().path).unwrap(),
        bytes
    );
}

/// The name the app gives a file: Windows temp folders are spelled `RUNNER~1`.
fn full_name(path: &Path) -> PathBuf {
    crate::store::fsio::resolve_destination(path).unwrap()
}

/// A generated file whose proposed filename exists on disk owns only its private revision.
#[gpui::test]
fn combined_suggestion_never_matches_a_disk_grant_and_save_as_establishes_the_destination(
    cx: &mut gpui::TestAppContext,
) {
    use crate::application::grant::Grant;
    let root = tempfile::tempdir().unwrap();
    let user_files = root.path().join("files");
    std::fs::create_dir(&user_files).unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let outside = user_files.join("Combined.pdf");
    let other = crate::whiteboard::build_blank_pdf(1);
    std::fs::write(&outside, &other).unwrap();
    let output = user_files.join("engine.pdf");
    let bytes = crate::whiteboard::build_blank_pdf(2);
    std::fs::write(&output, &bytes).unwrap();
    let target = user_files.join("Saved.pdf");
    let outside_grant = Grant::acquire(outside.clone()).unwrap();
    let shared = cx.update(|cx| {
        test_session(cx);
        let edits = PilotEdit::generated_in(&store, outside.clone(), &output).unwrap();
        let shared = document::recovered(outside.clone(), edits, Default::default(), cx);
        // Opening the unrelated file through the same pathname must not join the generated document.
        assert!(!shared.read(cx).shows(&outside_grant));
        assert!(shared.read(cx).published_path().is_none());
        shared.update(cx, |doc, _| doc.adopt_grant(&outside_grant));
        assert!(!shared.read(cx).shows(&outside_grant));
        shared
    });
    let ticket = cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            doc.begin_save(
                document::SaveIntent::SaveAs {
                    path: target.clone(),
                    fact: None,
                },
                "",
                std::sync::Arc::from([]),
                cx,
            )
            .unwrap()
            .unwrap()
        })
    });
    let done = ticket.run();
    cx.update(|cx| {
        shared.update(cx, |doc, cx| doc.finish_save(done, cx).unwrap());
        let doc = shared.read(cx);
        assert_eq!(doc.published_path(), Some(full_name(&target).as_path()));
        assert!(!doc.requires_save_as);
        assert!(doc.shows(&Grant::acquire(target.clone()).unwrap()));
        assert!(!doc.shows(&outside_grant));
    });
    assert_eq!(std::fs::read(&target).unwrap(), bytes);
    assert_eq!(std::fs::read(&outside).unwrap(), other);
}

/// A signed original needs Save As but still names the disk document.
#[gpui::test]
fn signed_published_document_keeps_its_disk_grant(cx: &mut gpui::TestAppContext) {
    use crate::application::grant::Grant;
    use crate::store::directory::{Init, Name};
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let source = root.path().join("Signed.pdf");
    std::fs::write(&source, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let mut dir = DocumentDirectory::create(
        &store,
        Name::File("Signed.pdf"),
        None,
        Init::Destination(&source),
    )
    .unwrap();
    dir.protect_signed_original(&source).unwrap();
    let (edits, notes) = PilotEdit::recover(source.clone(), &store, dir, "tab", |_| None).unwrap();
    cx.update(|cx| {
        test_session(cx);
        let doc = document::recovered(source.clone(), edits, notes, cx);
        let doc = doc.read(cx);
        assert!(doc.requires_save_as);
        assert_eq!(doc.published_path(), Some(full_name(&source).as_path()));
        assert!(doc.shows(&Grant::acquire(source).unwrap()));
    });
}

/// A repaired copy that may lack pages, brought back after a crash: its window says so once, Save leaves
/// the damaged file as it is, and Save As proposes another name.
#[gpui::test]
fn a_recovered_incomplete_copy_says_so_and_never_replaces_its_file(cx: &mut gpui::TestAppContext) {
    use crate::store::directory::{Change, Init, Mutation, Name, Source};
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let source = root.path().join("Cut.pdf");
    std::fs::write(&source, b"%PDF-1.4 cut off").unwrap();
    let id = {
        let mut dir = DocumentDirectory::create(
            &store,
            Name::File("Cut.pdf"),
            None,
            Init::Prepared(&source, crate::store::manifest::PreparedOpen::Incomplete),
        )
        .unwrap();
        dir.mutate(
            None,
            Mutation::new(Change::Rewrite {
                source: Source::Bytes(b"%PDF-1.4 repaired"),
                imported: false,
                open_only: true,
                destination: None,
            }),
        )
        .unwrap();
        dir.protect_incomplete_original(&source).unwrap();
        let expected = dir.state().current.map(|revision| revision.id);
        dir.mutate(expected, Mutation::new(Change::Append(b"\n% edit\n")))
            .unwrap();
        dir.id().to_owned()
    };
    let dir = DocumentDirectory::open(&store, &id).unwrap();
    let (edits, notes) = PilotEdit::recover(source.clone(), &store, dir, "tab", |_| None).unwrap();
    let shared = cx.update(|cx| {
        test_session(cx);
        document::recovered(source.clone(), edits, notes, cx)
    });
    cx.update(|cx| {
        assert!(shared.read(cx).requires_save_as);
        assert_eq!(
            shared.read(cx).save_as_name().as_deref(),
            Some("Cut-repaired.pdf")
        );
    });
    for (intent, code) in [
        (document::SaveIntent::Save, "save-as"),
        (
            document::SaveIntent::SaveAs {
                path: source.clone(),
                fact: crate::store::witness::approval(&source).unwrap(),
            },
            "incomplete-original",
        ),
    ] {
        let ticket = cx.update(|cx| {
            shared.update(cx, |doc, cx| {
                doc.begin_save(intent, "", std::sync::Arc::from([]), cx)
                    .unwrap()
                    .unwrap()
            })
        });
        let done = ticket.run();
        cx.update(|cx| {
            let refused = shared.update(cx, |doc, cx| doc.finish_save(done, cx));
            assert_eq!(refused.unwrap_err().code, code);
            assert!(shared.read(cx).pages_missing);
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read(&source).unwrap(), b"%PDF-1.4 cut off");
    }
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = cx.global::<Session>().options.clone();
        let working = shared.read(cx).view_path();
        let opened = cx.global::<Session>().readers.inert_pdf(working, page);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(shared.clone());
        window::open(options, vec![seed], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let expected = cx.read(|cx| {
        let strings = &cx.global::<Settings>().active.strings;
        strings
            .text("errors.workspace.pagesMissingDescription")
            .replace("{fileName}", "Cut.pdf")
    });
    let notices =
        |cx: &mut gpui::TestAppContext| handle.update(cx, |w, _, _| w.notice_texts()).unwrap();
    assert_eq!(notices(cx), [expected]);
    handle
        .update(cx, |w, _, cx| w.dismiss_notice(0, cx))
        .unwrap();

    shared.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(notices(cx).is_empty(), "a dismissed notice stays away");
}

/// A first Save As can commit before the previous generated-tab checkpoint is rewritten.
#[test]
fn generated_checkpoint_claims_the_published_destination_if_save_as_won_before_crash() {
    use crate::store::directory::{Init, Name, SaveOptions, Source};
    use crate::store::publication::Expected;
    for legacy in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(&root.path().join("store")).unwrap();
        let checkpoints = Checkpoints::new(store.clone());
        let bytes = crate::whiteboard::build_blank_pdf(2);
        let mut dir = DocumentDirectory::create(
            &store,
            Name::File("Combined.pdf"),
            None,
            Init::Source {
                source: Source::Bytes(&bytes),
                imported: false,
                open_only: false,
                destination: None,
            },
        )
        .unwrap();
        let mut planned = checkpoints.plan_claim().unwrap();
        let stored = &mut planned.windows[0];
        assert!(stored.workspace.tabs[0].source_ref.is_none());
        let other = root.path().join("Combined.pdf");
        let other_bytes = crate::whiteboard::build_blank_pdf(1);
        std::fs::write(&other, &other_bytes).unwrap();
        if legacy {
            // Earlier Next builds persisted the suggested path as though it were a real source.
            stored.workspace.tabs[0].source_ref = Some(other.to_string_lossy().into_owned());
        }
        checkpoints.write("w-source", stored).unwrap();
        let directory = dir.id().to_owned();
        let current = dir.state().current.unwrap().id;
        let target = root.path().join("Published.pdf");
        dir.save(SaveOptions {
            expected: Some(current),
            save_as: Some(&target),
            save_as_expected: Expected::Missing,
            ..SaveOptions::default()
        })
        .unwrap();
        assert!(!dir.state().dirty);
        drop(dir);
        // A second crash before the new checkpoint reaches disk must not erase the receipt.
        for _ in 0..2 {
            let restored = claim(&checkpoints).unwrap();
            assert_eq!(restored.claim.documents(), 1);
            let tab = &restored.claim.windows[0].workspace.tabs[0];
            assert_eq!(tab.source_ref.as_deref(), full_name(&target).to_str());
            assert_eq!(tab.file_name.as_deref(), Some("Published.pdf"));
            assert_ne!(tab.requires_save_as_on_first_save, Some(true));
            assert!(restored.recovered.is_empty());
            assert!(DocumentDirectory::open(&store, &directory).is_ok());
        }
        // A durable corrected checkpoint supersedes the old name and no longer needs the receipt.
        let restored = claim(&checkpoints).unwrap();
        checkpoints
            .write("w-source", &restored.claim.windows[0])
            .unwrap();
        checkpoints.remove_leftovers();
        assert!(DocumentDirectory::open(&store, &directory).is_err());
        assert_eq!(std::fs::read(target).unwrap(), bytes);
        assert_eq!(std::fs::read(other).unwrap(), other_bytes);
    }
}

/// The lost generated directory cannot be replaced by an unrelated filename.
#[test]
fn missing_generated_directory_is_reported_instead_of_trying_a_disk_name() {
    use crate::store::directory::{Init, Name, Source};
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let bytes = crate::whiteboard::build_blank_pdf(2);
    let dir = DocumentDirectory::create(
        &store,
        Name::File("Combined.pdf"),
        None,
        Init::Source {
            source: Source::Bytes(&bytes),
            imported: false,
            open_only: false,
            destination: None,
        },
    )
    .unwrap();
    let id = dir.id().to_owned();
    let planned = checkpoints.plan_claim().unwrap();
    checkpoints.write("w-source", &planned.windows[0]).unwrap();
    let path = dir.path("");
    drop(dir);
    std::fs::remove_dir_all(path).unwrap();
    let other = root.path().join("Combined.pdf");
    let other_bytes = crate::whiteboard::build_blank_pdf(1);
    std::fs::write(&other, &other_bytes).unwrap();
    let mut restored = claim(&checkpoints).unwrap();
    assert!(restored.recovered.remove(&id).unwrap().is_err());
    assert_eq!(std::fs::read(other).unwrap(), other_bytes);
}

/// The document that already holds the file at `path` when it asks for its password.
fn prepared_at(
    path: &std::path::Path,
    cx: &gpui::App,
) -> Option<gpui::Entity<document::SharedDocument>> {
    document::find_prepared(
        &crate::application::grant::Grant::acquire(path.to_owned()).unwrap(),
        cx,
    )
}

/// An encrypted open also consults shared-document identity before asking for
/// a password. The new generated document must never take that disk file's place.
#[gpui::test]
fn suggested_combine_path_is_not_a_prepared_open_destination(cx: &mut gpui::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let outside = root.path().join("Combined.pdf");
    std::fs::write(&outside, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let generated = root.path().join("generated.pdf");
    std::fs::write(&generated, crate::whiteboard::build_blank_pdf(3)).unwrap();
    cx.update(|cx| {
        test_session(cx);
        let edits = PilotEdit::generated_in(&store, outside.clone(), &generated).unwrap();
        let shared = document::recovered(outside.clone(), edits, Default::default(), cx);
        // This is the exact lookup called by Viewer::unlock before opening the PDF.
        assert!(prepared_at(&outside, cx).is_none());
        assert!(shared.read(cx).published_path().is_none());
        // Positive: genuine on-disk file with an already named owner is still joinable.
        let disk = document::recovered(
            outside.clone(),
            PilotEdit::new(outside.clone(), Some(store.clone())),
            Default::default(),
            cx,
        );
        assert_eq!(prepared_at(&outside, cx), Some(disk));
    });
}

/// Two independently generated documents with the same proposed name are two
/// owners, not two views of one owner. Checkpointing both does not reoffer either.
#[test]
fn two_same_name_generated_orphans_are_claimed_once_per_directory() {
    use std::collections::BTreeSet;
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let proposed = root.path().join("Combined.pdf");
    let outside = crate::whiteboard::build_blank_pdf(1);
    std::fs::write(&proposed, &outside).unwrap();
    let mut docs = Vec::new();
    for count in [2, 3] {
        let output = root.path().join(format!("generated-{count}.pdf"));
        let bytes = crate::whiteboard::build_blank_pdf(count);
        std::fs::write(&output, &bytes).unwrap();
        let id = PilotEdit::generated_in(&store, proposed.clone(), &output)
            .unwrap()
            .directory_id()
            .unwrap();
        std::fs::remove_file(&output).unwrap();
        docs.push((id, bytes));
    }
    let first = claim(&checkpoints).unwrap();
    assert_eq!(first.claim.documents(), 2);
    assert_eq!(
        first.recovered.keys().collect::<BTreeSet<_>>(),
        docs.iter().map(|(id, _)| id).collect()
    );
    assert_eq!(first.claim.windows[0].workspace.tabs.len(), 2);
    for tab in &first.claim.windows[0].workspace.tabs {
        assert_eq!(tab.file_name.as_deref(), Some("Combined.pdf"));
        assert!(tab.source_ref.is_none());
        assert_eq!(tab.requires_save_as_on_first_save, Some(true));
    }
    for (id, expected) in &docs {
        let found = first.recovered[id].as_ref().unwrap();
        assert!(found.edits.needs_save_as());
        assert_eq!(
            std::fs::read(&found.edits.working().unwrap().path).unwrap(),
            *expected
        );
    }
    // Persist the same list; the orphan enumeration must not add duplicates.
    checkpoints
        .write("w-generated", &first.claim.windows[0])
        .unwrap();
    drop(first);
    let second = claim(&checkpoints).unwrap();
    assert_eq!(second.claim.documents(), 2);
    assert_eq!(
        second.recovered.keys().collect::<BTreeSet<_>>(),
        docs.iter().map(|(id, _)| id).collect()
    );
    assert_eq!(std::fs::read(proposed).unwrap(), outside);
}

/// An old source-less checkpoint can also be marked restoring if another tab
/// was still opening. The previous-start crash-loop policy may leave this clean
/// tab closed, but the notice should identify the file that was actually saved.
#[test]
fn stale_generated_checkpoint_after_save_as_names_the_real_file_even_when_restoring() {
    use crate::store::directory::{Init, Name, SaveOptions, Source};
    use crate::store::publication::Expected;
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let bytes = crate::whiteboard::build_blank_pdf(2);
    let mut dir = DocumentDirectory::create(
        &store,
        Name::File("Combined.pdf"),
        None,
        Init::Source {
            source: Source::Bytes(&bytes),
            imported: false,
            open_only: false,
            destination: None,
        },
    )
    .unwrap();
    let mut stored = checkpoints.plan_claim().unwrap().windows.remove(0);
    stored.workspace.restoring = true;
    let claimed_tab = stored.workspace.tabs[0].tab_id.clone();
    let pane = stored
        .workspace
        .panes
        .iter_mut()
        .find(|p| p.tab_ids.contains(&claimed_tab))
        .unwrap();
    pane.active_tab_id = Some(claimed_tab);
    checkpoints.write("w-source", &stored).unwrap();
    let id = dir.state().current.unwrap().id;
    let target = root.path().join("Published.pdf");
    dir.save(SaveOptions {
        expected: Some(id),
        save_as: Some(&target),
        save_as_expected: Expected::Missing,
        ..SaveOptions::default()
    })
    .unwrap();
    drop(dir);
    let restored = claim(&checkpoints).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), bytes);
    // The existing crash-loop policy skips a previously shown clean document.
    assert_eq!(restored.claim.documents(), 0);
    let notice = &restored.claim.windows[0]
        .workspace
        .not_reopened
        .as_ref()
        .unwrap()[0];
    assert_eq!(notice.file_name.as_deref(), Some("Published.pdf"));
    assert_eq!(notice.source_ref.as_deref(), full_name(&target).to_str());
}

/// If a source disappears before the first draft write, that write makes a destinationless copy.
/// Its authority must settle before the old name can be reused by another PDF.
#[cfg(unix)]
#[gpui::test]
fn moved_file_draft_settlement_releases_the_old_disk_name(cx: &mut gpui::TestAppContext) {
    use crate::application::grant::Grant;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Book.pdf");
    let original = crate::whiteboard::build_blank_pdf(2);
    std::fs::write(&path, &original).unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let revision = crate::engine::file_revision(&path).unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 595., 842.],
        rotation: 0,
        user_unit: 1.,
    };
    let shared = cx.update(|cx| {
        test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer::start(checkpoints));
        let mut edits = PilotEdit::new(path.clone(), Some(store));
        edits.import(vec![], &revision).unwrap();
        let doc = cx.new(|cx| SharedDocument::new(path.clone(), revision.clone(), Some(edits), cx));
        register(&doc, cx);
        doc.update(cx, |doc, _| {
            doc.adopt_grant(&Grant::acquire(path.clone()).unwrap())
        });
        doc
    });
    assert!(cx.read(|cx| shared.read(cx).published_path().is_some()));
    std::fs::rename(&path, root.path().join("Moved.pdf")).unwrap();
    let receipt = cx.update(|cx| {
        shared.update(cx, |doc, cx| {
            let mut edits = doc.edits.clone().unwrap();
            let mut note =
                crate::pilot_edit::NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
            note.text = "Keep this note".into();
            edits.accept_sticky(note).unwrap();
            doc.set_edits("tab", edits, cx);
            doc.flush_drafts(cx)
        })
    });
    cx.run_until_parked();
    assert!(futures::executor::block_on(receipt).unwrap());
    let replacement = crate::whiteboard::build_blank_pdf(1);
    std::fs::write(&path, &replacement).unwrap();
    let grant = Grant::acquire(path.clone()).unwrap();
    cx.read(|cx| {
        let doc = shared.read(cx);
        assert!(doc.requires_save_as);
        assert!(doc.published_path().is_none());
        assert!(!doc.shows(&grant));
        assert!(prepared_at(&path, cx).is_none());
        assert_eq!(std::fs::read(doc.view_path()).unwrap(), original);
    });
    assert_eq!(std::fs::read(path).unwrap(), replacement);
}

/// A reader can begin before a Save and end after it. It has the replaced file under the document's name, and must
/// not become the disk version of what was saved.
#[gpui::test]
fn a_reader_from_before_a_save_never_joins_the_saved_document(cx: &mut gpui::TestAppContext) {
    use crate::application::grant::Grant;
    let root = tempfile::tempdir().unwrap();
    let path = full_name(&root.path().join("Book.pdf"));
    std::fs::write(&path, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let before = Grant::acquire(path.clone()).unwrap();
    let staged = root.path().join("staged");
    std::fs::write(&staged, crate::whiteboard::build_blank_pdf(2)).unwrap();
    std::fs::rename(&staged, &path).unwrap();
    let after = Grant::acquire(path.clone()).unwrap();
    cx.update(|cx| {
        test_session(cx);
        let doc = cx.new(|cx| SharedDocument::new(path, "saved".into(), None, cx));
        doc.update(cx, |doc, _| {
            doc.saved_for_test();
            assert!(!doc.shows(&before));
            doc.adopt_grant(&before);
            // It is still without a file of its own, so the right one is known by its version.
            assert!(doc.shows(&after));
            doc.adopt_grant(&after);
            assert!(doc.shows(&after));
            assert!(!doc.shows(&before));
        });
    });
}

/// The drive of a protected file can stop to answer once its open has ended. Showing the open tab of that file asks
/// it nothing, and the next file does not wait. What was cancelled shows nothing.
#[gpui::test]
fn showing_a_protected_file_asks_its_drive_nothing(cx: &mut gpui::TestAppContext) {
    use crate::store::drill::testing as hooks;
    let (root, handle, mut view) = window_of("prepared-asks-nothing", &["one.pdf", "two.pdf"], cx);
    let [first, second] = cx.read(|cx| {
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        [tabs[0].0.clone(), tabs[1].0.clone()]
    });
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&first, window, cx)
        })
        .unwrap();
    view.run_until_parked();
    let viewer = cx.read(|cx| handle.read(cx).unwrap().active_viewer().unwrap().clone());
    viewer.update(&mut view, |viewer, cx| {
        drop(viewer.linked_seed(cx).unwrap())
    });
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&second, window, cx)
        })
        .unwrap();
    view.run_until_parked();
    let files = [
        (root.join("one.pdf"), "encrypted"),
        (root.join("two.pdf"), "file-type"),
    ];
    for is_cancelled in [true, false] {
        view.update(|_, cx| crate::application::refuse_for_test(&files, cx));
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        let counts = asked.clone();
        hooks::on("grant-acquired", move || {
            counts.set(counts.get() + 1);
            Ok(())
        });
        view.update(|_, cx| {
            if is_cancelled {
                crate::application::cancel(cx);
            }
            crate::application::present_for_test(cx);
        });
        view.run_until_parked();
        hooks::clear();
        assert_eq!(asked.get(), 0);
        cx.read(|cx| {
            assert_eq!(crate::application::pending(cx), 0);
            let workspace = handle.read(cx).unwrap();
            let shown = if is_cancelled { &second } else { &first };
            assert_eq!(workspace.agent_tabs().0, Some(shown));
            assert_eq!(workspace.agent_tabs().1.len(), 2);
            let notices = workspace.toasts().read(cx).dismissible_count();
            assert_eq!(notices, usize::from(!is_cancelled));
        });
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// Moves the shown tab through the Move Tab to New Window command.
fn move_shown_tab(handle: WorkspaceHandle, cx: &mut gpui::TestAppContext) {
    handle
        .update(cx, |_, window, cx| {
            window.dispatch_action(Box::new(crate::shell::commands::MoveTabToNewWindow), cx)
        })
        .unwrap();
    cx.run_until_parked();
}

fn late_password(split: bool, cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("late-password", &["reading.pdf"], cx);
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    let (left, reading) = handle
        .update(&mut view, |w, _, _| {
            (
                w.agent_tabs().0.unwrap().clone(),
                w.active_viewer().unwrap().clone(),
            )
        })
        .unwrap();
    if split {
        view.dispatch_action(crate::shell::commands::SplitRight);
    } else {
        view.dispatch_action(crate::shell::commands::NewTab);
    }
    view.run_until_parked();
    let (right, locked) = handle
        .update(&mut view, |w, window, cx| {
            let right = w.agent_tabs().0.unwrap().clone();
            assert_ne!(left, right);
            let locked = w.active_viewer().unwrap().clone();
            w.activate_tab(&left, window, cx);
            assert_eq!(
                w.agent_tabs().1.iter().find(|t| t.0 == &right).unwrap().2,
                split
            );
            (right, locked)
        })
        .unwrap();
    let ask = |view: &mut gpui::VisualTestContext| {
        view.update(|window, cx| {
            locked.update(cx, |v, cx| {
                v.show_password_for_test(root.join("locked.pdf"), false, window, cx);
            })
        });
        view.run_until_parked();
    };
    ask(&mut view);
    view.update(|window, cx| {
        assert!(locked.read(cx).waiting_for_password());
        assert!(reading.read(cx).focus_handle(cx).is_focused(window));
    });
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&right, window, cx)
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| assert!(locked.read(cx).focus_handle(cx).is_focused(window)));
    handle
        .update(&mut view, |w, window, cx| w.activate_tab(&left, window, cx))
        .unwrap();
    ask(&mut view);
    view.update(|window, cx| assert!(reading.read(cx).focus_handle(cx).is_focused(window)));
    handle
        .update(&mut view, |w, window, cx| {
            w.activate_tab(&right, window, cx)
        })
        .unwrap();
    view.run_until_parked();
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    view.update(|window, cx| {
        assert!(!locked.read(cx).has_password_dialog());
        assert!(locked.read(cx).focus_handle(cx).is_focused(window));
    });
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn late_keyboard_password_in_the_other_pane(cx: &mut gpui::TestAppContext) {
    late_password(true, cx);
}

#[gpui::test]
fn late_keyboard_password_in_a_hidden_tab(cx: &mut gpui::TestAppContext) {
    late_password(false, cx);
}

#[gpui::test]
fn late_keyboard_password_waits_for_window_activation(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let options = test_session(cx);
        for _ in 0..2 {
            window::open(options.clone(), vec![Seed::blank()], None, cx);
        }
    });
    cx.run_until_parked();
    let handles = cx.read(workspaces);
    let mut first = gpui::VisualTestContext::from_window(handles[0].window(), cx);
    let mut second = gpui::VisualTestContext::from_window(handles[1].window(), cx);
    second.deactivate_window();
    first.update(|window, _| window.activate_window());
    first.run_until_parked();
    let ask = |handle: WorkspaceHandle, view: &mut gpui::VisualTestContext| {
        let locked = handle
            .update(view, |w, window, cx| {
                let locked = w.active_viewer().unwrap().clone();
                locked.update(cx, |v, cx| {
                    v.show_password_for_test("locked.pdf".into(), false, window, cx);
                });
                locked
            })
            .unwrap();
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        locked
    };
    let a = ask(handles[0], &mut first);
    first.simulate_input("a");
    let b = ask(handles[1], &mut second);
    second.update(|window, cx| {
        assert!(!window.is_window_active());
        assert!(!b.read(cx).focus_handle(cx).is_focused(window));
    });
    first.update(|window, cx| {
        assert!(window.is_window_active());
        assert!(a.read(cx).focus_handle(cx).is_focused(window));
    });
    first.simulate_input("b");
    first.run_until_parked();
    first.update(|_, cx| assert_eq!(a.read(cx).password_rows(cx)[0], "field:2"));
    first.deactivate_window();
    second.update(|window, _| window.activate_window());
    second.run_until_parked();
    second.update(|window, cx| window.draw(cx).clear(cx));
    second.simulate_input("xyz");
    second.run_until_parked();
    second.update(|_, cx| assert_eq!(b.read(cx).password_rows(cx)[0], "field:3"));
}

#[gpui::test]
fn late_keyboard_unlock_in_background_returns_to_the_reader(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("background-unlock", &[], cx);
    let path = root.join("locked.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    let viewer = handle
        .update(&mut view, |w, window, cx| {
            let viewer = w.active_viewer().unwrap().clone();
            viewer.update(cx, |v, cx| {
                v.show_password_for_test(path.clone(), false, window, cx)
            });
            viewer
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| assert!(viewer.read(cx).focus_handle(cx).is_focused(window)));
    view.deactivate_window();
    view.run_until_parked();
    answer_password(&viewer, &path, &mut view);
    view.update(|window, cx| {
        assert!(!window.is_window_active());
        assert!(!viewer.read(cx).has_password_dialog());
        assert!(viewer.read(cx).focus_handle(cx).is_focused(window));
        window.activate_window();
    });
    view.update(|window, cx| assert!(viewer.read(cx).focus_handle(cx).is_focused(window)));
    std::fs::remove_dir_all(root).unwrap();
}

/// Two tabs with a password question each for the `locked.pdf` of `root`.
fn two_password_questions(
    root: &std::path::Path,
    handle: WorkspaceHandle,
    view: &mut gpui::VisualTestContext,
) -> Vec<gpui::Entity<crate::viewport::Viewer>> {
    view.dispatch_action(crate::shell::commands::NewTab);
    view.run_until_parked();
    let viewers: Vec<_> = gpui::TestAppContext::read(view, |cx| {
        let tabs = handle.read(cx).unwrap().agent_tabs().1;
        tabs.into_iter().map(|tab| tab.3.clone()).collect()
    });
    assert_eq!(viewers.len(), 2);
    view.update(|window, cx| {
        for viewer in &viewers {
            viewer.update(cx, |viewer, cx| {
                viewer.show_password_for_test(root.join("locked.pdf"), true, window, cx)
            });
        }
    });
    viewers
}

/// The answer in `viewer`: the engine decrypted the file that is at `path` now.
fn answer_password(
    viewer: &gpui::Entity<crate::viewport::Viewer>,
    path: &std::path::Path,
    view: &mut gpui::VisualTestContext,
) -> gpui::Entity<document::SharedDocument> {
    view.update(|window, cx| {
        viewer.update(cx, |viewer, cx| {
            let edits = PilotEdit::new(path.to_owned(), None);
            viewer.unlock_for_test(path.to_owned(), edits, window, cx);
            viewer.owner().unwrap().clone()
        })
    })
}

/// Two tabs ask for the password of one PDF, and the reader answers both. The second answer
/// joins the document of the first: two working copies of one file would take different edits.
#[gpui::test]
fn two_password_answers_for_one_file_share_its_document(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("one-file-two-passwords", &[], cx);
    let path = root.join("locked.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let viewers = two_password_questions(&root, handle, &mut view);
    let first = answer_password(&viewers[0], &path, &mut view);
    let second = answer_password(&viewers[1], &path, &mut view);
    assert_eq!(first, second, "one file has one working document");
    std::fs::remove_dir_all(root).unwrap();
}

/// Another program replaces the PDF between the two answers: the second shows the new file, not
/// the version the first opened, even where only the file itself differs: not its size, not its time.
#[gpui::test]
fn a_password_answer_after_a_replacement_opens_the_new_file(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("replaced-between-passwords", &[], cx);
    let path = root.join("locked.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let viewers = two_password_questions(&root, handle, &mut view);
    let first = answer_password(&viewers[0], &path, &mut view);
    let replacement = root.join("replacement.pdf");
    std::fs::write(&replacement, b"%PDF-1.5\n").unwrap();
    let time = std::fs::metadata(&path).unwrap().modified().unwrap();
    let file = std::fs::File::options().write(true).open(&replacement);
    file.unwrap().set_modified(time).unwrap();
    std::fs::rename(&replacement, &path).unwrap();
    view.update(|_, cx| assert_eq!(prepared_at(&path, cx), None));
    let second = answer_password(&viewers[1], &path, &mut view);
    assert_ne!(first, second, "the new file has a document of its own");
    view.update(|_, cx| assert_eq!(prepared_at(&path, cx), Some(second)));
    std::fs::remove_dir_all(root).unwrap();
}

/// A tab whose password question is open takes the password from the keyboard as soon as it is
/// shown again, and when its window comes back to the front.
#[gpui::test]
fn a_shown_password_question_takes_the_keyboard(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("password-keyboard", &["one.pdf"], cx);
    view.dispatch_action(crate::shell::commands::NewTab);
    view.run_until_parked();
    let (tabs, viewer) = gpui::TestAppContext::read(&view, |cx| {
        let window = handle.read(cx).unwrap();
        let tabs: Vec<_> = window
            .agent_tabs()
            .1
            .iter()
            .map(|tab| tab.0.clone())
            .collect();
        (tabs, window.active_viewer().unwrap().clone())
    });
    assert_eq!(tabs.len(), 2);
    view.update(|window, cx| {
        viewer.update(cx, |viewer, cx| {
            viewer.show_password_for_test(root.join("locked.pdf"), false, window, cx)
        });
    });
    for (tab, shown) in [(&tabs[0], false), (&tabs[1], true)] {
        let found = handle.update(&mut *view, |w, window, cx| {
            assert!(w.activate_tab(tab, window, cx));
            w.active_viewer() == Some(&viewer)
        });
        assert_eq!(found.unwrap(), shown);
        view.run_until_parked();
    }
    view.simulate_input("abc");
    let typed = |view: &gpui::VisualTestContext| {
        gpui::TestAppContext::read(view, |cx| viewer.read(cx).password_rows(cx)[0].clone())
    };
    assert_eq!(typed(&view), "field:3");
    view.update(|_, cx| cx.dispatch_action(&crate::shell::commands::SaveLog));
    view.run_until_parked();
    assert_eq!(
        typed(&view),
        "field:3",
        "Save Log must leave the password question intact"
    );
    view.deactivate_window();
    view.run_until_parked();
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    view.simulate_input("de");
    assert_eq!(typed(&view), "field:5");
    view.simulate_keystrokes("escape");
    view.run_until_parked();
    assert_eq!(view.read(|cx| viewer.read(cx).dialog_kind()), None);
    std::fs::remove_dir_all(root).unwrap();
}

/// A Combine page moves with the files the reader chose.
#[gpui::test]
fn a_moved_combine_tab_keeps_its_files(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("move-combine", &["one.pdf", "two.pdf"], cx);
    view.dispatch_action(crate::shell::commands::CombineFiles);
    view.run_until_parked();
    cx.update(|cx| cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 2 }));
    assert!(cx.read(can_restart));
    handle
        .update(cx, |w, _, cx| {
            let viewer = w.active_viewer().unwrap().clone();
            viewer.update(cx, |viewer, cx| {
                viewer.queue_combine_for_test(vec![root.join("one.pdf"), root.join("two.pdf")], cx)
            });
        })
        .unwrap();
    move_shown_tab(handle, cx);
    assert!(
        !cx.read(can_restart),
        "the idle list in another window would be lost"
    );
    assert_eq!(cx.read(restart_hold_key), "updates.combinePending");
    cx.read(|cx| {
        let windows = workspaces(cx);
        assert_eq!(windows.len(), 2);
        let moved = windows.into_iter().find(|w| *w != handle).unwrap();
        let viewer = moved.read(cx).unwrap().active_viewer().unwrap().read(cx);
        assert_eq!(viewer.combine_names_for_test(), ["one.pdf", "two.pdf"]);
        assert_eq!(handle.read(cx).unwrap().agent_tabs().1.len(), 2);
    });
    std::fs::remove_dir_all(root).unwrap();
}

/// Explorer sends its files while the tab with their list moves. The move gets no answer, fails,
/// then succeeds: each time every file is in the one list that stays.
#[gpui::test]
fn files_that_come_while_their_combine_tab_moves_are_kept(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("move-combine-arrivals");
    let (sender, writes) = mpsc::channel();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(Checkpoints::new(Store::open(&root).unwrap())),
        });
        window::open(options, vec![Seed::blank(), Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let source = cx.read(|cx| workspaces(cx)[0]);
    let send = |names: &[&str], cx: &mut gpui::TestAppContext| {
        let paths = names
            .iter()
            .map(|name| {
                let path = root.join(name);
                std::fs::write(&path, b"picture").unwrap();
                path
            })
            .collect();
        cx.update(|cx| combine(paths, cx));
        cx.run_until_parked();
    };
    let lists = |cx: &gpui::TestAppContext| {
        cx.read(|cx| {
            let mut lists = Vec::new();
            for handle in workspaces(cx) {
                for (.., viewer) in handle.read(cx).unwrap().agent_tabs().1 {
                    let names = viewer.read(cx).combine_names_for_test();
                    if !names.is_empty() {
                        lists.push((handle, names));
                    }
                }
            }
            lists
        })
    };

    let mut sent = Vec::new();
    for (answer, first, [one, two, three]) in [
        (None, "10.png", ["11.png", "12.png", "13.png"]),
        (Some(false), "20.png", ["21.png", "22.png", "23.png"]),
        (Some(true), "30.png", ["31.png", "32.png", "33.png"]),
    ] {
        send(&[first], cx);
        source
            .update(cx, |workspace, window, cx| {
                let tab = workspace.agent_tabs().0.unwrap().clone();
                workspace.transfer(&tab, window::Target::NewWindow, window, cx);
            })
            .unwrap();
        cx.run_until_parked();
        let receipt = writes
            .try_iter()
            .find_map(|job| match job {
                Job::Write { written, .. } => written,
                Job::Remove { .. } | Job::Barrier(_) => None,
            })
            .expect("destination checkpoint");
        send(&[one], cx);
        send(&[two, three], cx);
        match answer {
            Some(success) => receipt.send(success).unwrap(),
            None => cx
                .executor()
                .advance_clock(std::time::Duration::from_secs(13)),
        }
        cx.run_until_parked();
        sent.extend([first, one, two, three].map(str::to_owned));
        let found = lists(cx);
        assert_eq!(found.len(), 1, "{answer:?}: {found:?}");
        assert_eq!(found[0].1, sent, "{answer:?}");
        assert_eq!(found[0].0 == source, answer != Some(true), "{answer:?}");
    }

    // The rest of the selection follows the tab, though the user is back in the first window.
    source
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    send(&["34.png"], cx);
    sent.push("34.png".into());
    let found = lists(cx);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1, sent);
    assert!(found[0].0 != source);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn moved_settings_and_task_manager_tabs_stay_what_they_are(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("move-tool-pages", &["one.pdf"], cx);
    view.dispatch_action(crate::shell::commands::Preferences);
    view.run_until_parked();
    move_shown_tab(handle, cx);
    view.dispatch_action(crate::shell::commands::TaskManager);
    view.run_until_parked();
    move_shown_tab(handle, cx);
    cx.read(|cx| {
        let moved: Vec<_> = workspaces(cx)
            .into_iter()
            .filter(|w| *w != handle)
            .collect();
        assert_eq!(moved.len(), 2);
        let shows = |page: fn(&crate::viewport::Viewer) -> bool| {
            moved
                .iter()
                .filter(|w| page(w.read(cx).unwrap().active_viewer().unwrap().read(cx)))
                .count()
        };
        assert_eq!(shows(|viewer| viewer.is_settings_page()), 1, "Settings");
        assert_eq!(
            shows(|viewer| viewer.is_task_manager_page()),
            1,
            "Task Manager"
        );
    });
    std::fs::remove_dir_all(root).unwrap();
}

/// The running job reports to the view that started it, so a move would end it unasked.
#[gpui::test]
fn a_tab_with_a_running_combine_is_not_moved(cx: &mut gpui::TestAppContext) {
    let (root, handle, mut view) = window_of("move-combining", &["one.pdf"], cx);
    view.dispatch_action(crate::shell::commands::CombineFiles);
    view.run_until_parked();
    let viewer = cx.read(|cx| handle.read(cx).unwrap().active_viewer().unwrap().clone());
    let stop = crate::jobs::Stop::default();
    viewer.update(cx, |viewer, _| viewer.run_combine_for_test(stop.clone()));
    move_shown_tab(handle, cx);
    assert!(!stop.stopped(), "the move stopped the combine");
    assert_eq!(cx.read(|cx| workspaces(cx).len()), 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn every_way_from_a_running_combine_leaves_it_running(cx: &mut gpui::TestAppContext) {
    use crate::shell::commands::{Close, CombineFiles, Preferences, TaskManager};
    let (root, handle, mut view) = window_of("leave-combining", &[], cx);
    view.dispatch_action(CombineFiles);
    view.run_until_parked();
    let shown = |view: &gpui::VisualTestContext| {
        view.read(|cx| handle.read(cx).unwrap().active_viewer().unwrap().clone())
    };
    let combining = shown(&view);
    let stop = crate::jobs::Stop::default();
    combining.update(&mut view, |viewer, _| viewer.run_combine_for_test(stop));
    for way in ["menu tasks", "menu settings", "recent", "settings"] {
        match way {
            "menu tasks" => view.dispatch_action(TaskManager),
            "menu settings" => view.dispatch_action(Preferences),
            _ => {
                let label = ["start-rail-recent-label", "start-rail-settings-label"];
                let at = view.debug_bounds(label[usize::from(way == "settings")]);
                view.simulate_click(at.unwrap().center(), gpui::Modifiers::default());
            }
        }
        view.run_until_parked();
        let page = shown(&view);
        view.read(|cx| {
            let page = page.read(cx);
            assert!(combining.read(cx).combine_running(), "{way} ended the run");
            assert_eq!(page.is_task_manager_page(), way == "menu tasks", "{way}");
            assert_eq!(page.is_settings_page(), way.ends_with("settings"), "{way}");
            assert!(!page.is_combine_page(), "{way}");
        });
        view.dispatch_action(Close);
        view.run_until_parked();
        assert_eq!(shown(&view), combining, "{way}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_waiting_combine_list_is_found_again_from_every_page(cx: &mut gpui::TestAppContext) {
    use crate::shell::commands::{CombineFiles, NewTab, Preferences, TaskManager};
    let (root, handle, mut view) = window_of("combine-list-stays", &[], cx);
    view.dispatch_action(CombineFiles);
    view.run_until_parked();
    let shown = |view: &gpui::VisualTestContext| {
        view.read(|cx| handle.read(cx).unwrap().active_viewer().unwrap().clone())
    };
    let combine = shown(&view);
    let files = ["b.png", "a.png"].map(|name| {
        let path = root.join(name);
        std::fs::write(&path, b"picture").unwrap();
        path
    });
    combine.update(&mut view, |viewer, cx| {
        viewer.queue_combine_for_test(files.to_vec(), cx);
    });
    let click = |view: &mut gpui::VisualTestContext, label| {
        let at = view.debug_bounds(label).unwrap().center();
        view.simulate_click(at, gpui::Modifiers::default());
    };
    for page in ["recent", "settings", "tasks", "new tab", "new tab settings"] {
        match page {
            "recent" => click(&mut view, "start-rail-recent-label"),
            "settings" => click(&mut view, "start-rail-settings-label"),
            "tasks" => view.dispatch_action(TaskManager),
            _ => view.dispatch_action(NewTab),
        }
        if page == "new tab settings" {
            view.run_until_parked();
            view.dispatch_action(Preferences);
        }
        view.run_until_parked();
        let now = shown(&view);
        view.read(|cx| {
            assert!(!now.read(cx).is_combine_page(), "{page}");
            assert!(!combine.read(cx).can_reuse_for_open(), "{page}");
        });
        if page == "tasks" {
            view.dispatch_action(CombineFiles);
        } else {
            click(&mut view, "start-rail-combine-label");
        }
        view.run_until_parked();
        assert_eq!(shown(&view), combine, "{page}");
        view.read(|cx| {
            let viewer = combine.read(cx);
            assert!(viewer.is_combine_page(), "{page}");
            assert_eq!(
                viewer.combine_names_for_test(),
                ["b.png", "a.png"],
                "{page}"
            );
        });
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// macOS keeps running without windows: a file from Finder that does not open must say so.
#[gpui::test]
fn a_failed_open_without_windows_shows_one_with_the_error(cx: &mut gpui::TestAppContext) {
    let (root, handle, _) = window_of("failed-open-no-window", &[], cx);
    handle
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| workspaces(cx).is_empty()));
    cx.executor().allow_parking();
    let mut seen = cx.read(crate::application::probe_seq_for_test);
    cx.update(|cx| {
        crate::application::present_for_test(cx);
        crate::application::submit(vec![root.join("missing.pdf")], cx);
    });
    // The probe runs on its own thread.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        cx.run_until_parked();
        if cx.read(crate::application::pending) == 0 {
            break;
        }
        assert!(
            cx.read(|cx| crate::application::wait_probe_for_test(cx, &mut seen, deadline)),
            "open result was never presented"
        );
    }
    assert_eq!(cx.read(crate::application::pending), 0);
    cx.read(|cx| {
        let windows = workspaces(cx);
        assert_eq!(windows.len(), 1);
        let toasts = windows[0].read(cx).unwrap().toasts();
        assert_eq!(toasts.read(cx).dismissible_count(), 1);
    });
    std::fs::remove_dir_all(root).unwrap();
}

/// Merge Windows moves the tabs one by one. Closing one that still waits leaves the others moving.
#[gpui::test]
fn closing_a_waiting_tab_does_not_end_a_merge(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("merge-close-waiting");
    let (handle, tabs) = three_tabs(&root, cx);
    cx.update(|cx| {
        let options = cx.global::<Session>().options.clone();
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let target = cx.read(|cx| workspaces(cx).into_iter().find(|w| *w != handle).unwrap());
    let into = target.window_id().as_u64();
    // In one turn the first tab starts to move and the second, still waiting, closes.
    cx.update(|cx| {
        cx.update_window(handle.window(), |_, window, cx| {
            window.dispatch_action(
                Box::new(crate::workspace::actions::MergeWindowInto { window: into }),
                cx,
            )
        })
        .unwrap();
        cx.defer(move |cx| {
            handle
                .update(cx, |w, window, cx| w.close_tab(&tabs[1], window, cx))
                .unwrap();
        });
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(workspaces(cx), [target], "the merged window is gone");
        let names: Vec<_> = target
            .read(cx)
            .unwrap()
            .agent_tabs()
            .1
            .into_iter()
            .map(|tab| tab.3.read(cx).title(cx))
            .collect();
        assert_eq!(names, ["One.pdf", "Three.pdf"]);
    });
    std::fs::remove_dir_all(root).unwrap();
}

/// A volume that gives its files other numbers after a crash. The unsaved whiteboard always comes back.
/// Where its bytes are known a close saves it as ever, without a word; where nothing is known the close
/// stays open and says so once, and Save As writes the same file.
#[gpui::test]
fn a_restored_whiteboard_on_a_renumbered_volume_is_saved_where_its_bytes_are_known(
    cx: &mut gpui::TestAppContext,
) {
    restored_on_a_renumbered_volume(true, cx);
}

#[gpui::test]
fn a_restored_whiteboard_on_a_renumbered_volume_asks_once_where_nothing_is_known(
    cx: &mut gpui::TestAppContext,
) {
    restored_on_a_renumbered_volume(false, cx);
}

fn restored_on_a_renumbered_volume(known: bool, cx: &mut gpui::TestAppContext) {
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let base = tempfile::tempdir().unwrap();
    let root = base.path().canonicalize().unwrap();
    let store = Store::open(&root.join("store")).unwrap();
    let path = crate::whiteboard::create_whiteboard_file(&root).unwrap();
    let opened = std::fs::read(&path).unwrap();
    let edited = crate::whiteboard::build_blank_pdf(3);
    let fact = crate::store::witness::path_fact(&path).unwrap().unwrap();
    let elsewhere = {
        let parts: Vec<_> = fact.split(':').collect();
        [parts[0], parts[1], parts[2], "1", "2"].join(":")
    };
    let named = crate::store::witness::file_witness(&path, true).unwrap();
    let baseline = if known {
        named.unwrap().replace(&fact, &elsewhere)
    } else {
        elsewhere
    };
    let directory = store.root().join("documents/board");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("r2.pdf"), &edited).unwrap();
    let manifest = json!({
        "version": 1, "ext": "pdf", "next": 3, "destination": path, "baseline": baseline,
        "history": [{"id": 1, "witness": baseline}],
        "current": {"id": 2, "file": "r2.pdf", "length": edited.len()},
    });
    std::fs::write(directory.join("manifest.json"), manifest.to_string()).unwrap();

    let mut restore = claim(&Checkpoints::new(store)).unwrap();
    let mut recovered = restore.recovered.remove("board").unwrap().ok().unwrap();
    let working = recovered.edits.working().unwrap();
    assert_eq!(std::fs::read(&working.path).unwrap(), edited, "{known}");
    // The test's reader reads no annotations, and Save As waits for them.
    let revision = crate::engine::file_revision(&working.path).unwrap();
    recovered.edits.import(vec![], &revision).unwrap();
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().profile = Some(root.clone());
        let doc = document::recovered(recovered.source, recovered.edits, recovered.notes, cx);
        let working = doc.read(cx).view_path();
        let opened = cx.global::<Session>().readers.inert_pdf(working, page);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(doc.clone());
        window::open(options, vec![seed], None, cx);
        doc
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| shared.read(cx).dirty()), "{known}");
    let handle = cx.read(|cx| *workspaces(cx).last().unwrap());
    let (tab, viewer) = handle
        .update(cx, |w, _, _| {
            let (_, tabs) = w.agent_tabs();
            (tabs[0].0.clone(), tabs[0].3.clone())
        })
        .unwrap();
    handle
        .update(cx, |w, window, cx| w.close_tab(&tab, window, cx))
        .unwrap();
    cx.run_until_parked();
    assert!(!cx.did_prompt_for_new_path(), "{known}");
    assert_eq!(cx.read(|cx| viewer.read(cx).dialog_kind()), None, "{known}");
    if known {
        assert_eq!(std::fs::read(&path).unwrap(), edited);
        assert!(!cx.read(|cx| shared.read(cx).dirty()));
    } else {
        assert_eq!(std::fs::read(&path).unwrap(), opened);
        assert!(cx.read(|cx| shared.read(cx).dirty()));
        assert!(
            cx.read(|cx| viewer.read(cx).has_editor_feedback_for_test()),
            "the tab stays and says why"
        );
        let save_as = if cfg!(target_os = "macos") {
            "cmd-shift-s"
        } else {
            "ctrl-shift-s"
        };
        cx.simulate_keystrokes(handle.window(), save_as);
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.run_until_parked();
        assert_eq!(std::fs::read(&path).unwrap(), edited);
        cx.read(|cx| {
            let shared = shared.read(cx);
            assert!(!shared.dirty() && !shared.save_failed());
            // The app keeps the path without Windows' verbatim prefix.
            let saved = crate::store::fsio::resolve_destination(&path).unwrap();
            assert_eq!(shared.saved_path(), Some(saved.as_path()));
        });
    }
    let _ = handle.update(cx, |_, window, _| window.remove_window());
    cx.run_until_parked();
}

/// After a refused name, Save and the Save of the Quit question ask for a name again, and nothing is closed
/// before the work is in a file. For a new document of the old app, and for a protected signed original.
#[gpui::test]
fn a_refused_name_is_asked_again_by_save_and_by_quit(cx: &mut gpui::TestAppContext) {
    for signed in [false, true] {
        refused_name_is_asked_again(signed, cx);
    }
}

fn refused_name_is_asked_again(signed: bool, cx: &mut gpui::TestAppContext) {
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let base = tempfile::tempdir().unwrap();
    let root = base.path().canonicalize().unwrap();
    let store = Store::open(&root.join("store")).unwrap();
    let suggested = root.join("Scan.pdf");
    let other = root.join("Other.pdf");
    let original = b"%PDF-1.4 the file there".as_slice();
    std::fs::write(&suggested, original).unwrap();
    let edited = crate::whiteboard::build_blank_pdf(1);
    let directory = store.root().join("documents/scan");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("r1.pdf"), &edited).unwrap();
    let mut manifest = json!({
        "version": 1, "ext": "pdf", "next": 2, "history": [],
        "current": {"id": 1, "file": "r1.pdf", "length": edited.len()},
    });
    if signed {
        manifest["destination"] = json!(suggested);
        manifest["baseline"] = json!(crate::store::witness::path_fact(&suggested).unwrap());
    }
    std::fs::write(directory.join("manifest.json"), manifest.to_string()).unwrap();
    // As the old app writes it where it finds no file: for a new document, or with the drive away.
    let records = store.root().join(crate::store::signed::DIR);
    std::fs::create_dir_all(&records).unwrap();
    let record = json!({
        "version": 1, "rawPath": suggested, "lookupPath": suggested,
        "realPath": null, "dev": null, "ino": null,
    });
    std::fs::write(records.join("scan.json"), record.to_string()).unwrap();

    let mut restore = claim(&Checkpoints::new(store)).unwrap();
    let mut recovered = restore.recovered.remove("scan").unwrap().ok().unwrap();
    let working = recovered.edits.working().unwrap();
    // The test's reader reads no annotations, and Save As waits for them.
    let revision = crate::engine::file_revision(&working.path).unwrap();
    recovered.edits.import(vec![], &revision).unwrap();
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Settings>().active.optimize_pdf_on_save_as = false;
        cx.global_mut::<Session>().profile = Some(root.clone());
        let doc = document::recovered(recovered.source, recovered.edits, recovered.notes, cx);
        let working = doc.read(cx).view_path();
        let opened = cx.global::<Session>().readers.inert_pdf(working, page);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(doc.clone());
        window::open(options, vec![seed], None, cx);
        doc
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| *workspaces(cx).last().unwrap());
    let viewer = handle
        .update(cx, |w, _, _| w.agent_tabs().1[0].3.clone())
        .unwrap();
    let save = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    let refuse = |cx: &mut gpui::TestAppContext, case: &str| {
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path(), "signed {signed}: {case}");
        cx.simulate_new_path_selection(|_| Some(suggested.clone()));
        cx.run_until_parked();
        assert_eq!(std::fs::read(&suggested).unwrap(), original);
        assert!(!cx.did_prompt_for_new_path(), "signed {signed}: {case}");
        cx.read(|cx| {
            assert_eq!(workspaces(cx).len(), 1, "signed {signed}: {case}");
            assert!(!is_quitting(cx), "signed {signed}: {case}");
            assert!(shared.read(cx).dirty(), "signed {signed}: {case}");
            let notice = viewer.read(cx).editor_notice_for_test();
            let key = if signed {
                "errors.save.signedOriginal"
            } else {
                "errors.save.nameTaken"
            };
            assert!(notice.contains(key), "signed {signed}: {case}: {notice}");
        });
    };
    for case in ["first Save", "Save again"] {
        cx.simulate_keystrokes(handle.window(), save);
        refuse(cx, case);
    }
    for case in ["Quit", "Quit again"] {
        cx.update(quit);
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| viewer.read(cx).dialog_kind()),
            Some("confirm-close")
        );
        cx.simulate_keystrokes(handle.window(), "down enter");
        refuse(cx, case);
    }
    cx.update(quit);
    cx.run_until_parked();
    cx.simulate_keystrokes(handle.window(), "down enter");
    cx.run_until_parked();
    cx.simulate_new_path_selection(|_| Some(other.clone()));
    cx.run_until_parked();
    assert_eq!(std::fs::read(&other).unwrap(), edited, "signed {signed}");
    assert_eq!(std::fs::read(&suggested).unwrap(), original);
    assert!(cx.read(|cx| workspaces(cx).is_empty()), "signed {signed}");
}

const OPENED: &[u8] = b"%PDF-1.7\n% opened\n%%EOF\n";
const CHANGE: &[u8] = b"\n% the change the disk did not confirm\n%%EOF\n";

/// A PDF `name` with nothing unsaved in view, after a change whose commit the disk did not confirm. The
/// answer gives the disk back, with the change if it `landed`.
fn unconfirmed(
    store: &Store,
    path: &std::path::Path,
    landed: bool,
) -> (PilotEdit, String, impl FnOnce() + use<>) {
    std::fs::write(path, OPENED).unwrap();
    let revision = crate::engine::file_revision(path).unwrap();
    let mut edits = PilotEdit::new(path.to_owned(), Some(store.clone()));
    edits.import(vec![], &revision).unwrap();
    let access = edits.lose_change_for_test(CHANGE, &revision, landed);
    assert!(!edits.dirty());
    (edits, revision, access)
}

/// What the next start gives back as unsaved work: each file with its bytes.
fn given_back(restored: &Restore) -> Vec<(String, Vec<u8>)> {
    restored
        .recovered
        .values()
        .map(|recovered| {
            let recovered = recovered.as_ref().expect("the document reopens");
            let name = recovered.source.file_name().unwrap().to_string_lossy();
            let working = recovered.edits.working().expect("its own bytes");
            (name.into_owned(), std::fs::read(&working.path).unwrap())
        })
        .collect()
}

/// The disk took the change or not, and nobody could tell. Whether the disk is back before the document
/// closes, after it or only after another start, and whatever the reader answered about other work, the
/// next start offers the change when it is there, whole, and nothing when it is not.
#[test]
fn a_change_the_disk_did_not_confirm_outlives_the_close_of_its_document() {
    for case in 0..12 {
        let (landed, discarded, back) = (case & 1 == 0, case & 2 == 0, case / 4);
        let told = format!("landed: {landed}, discarded: {discarded}, back: {back}");
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(&root.path().join("store")).unwrap();
        let path = root.path().join("Book.pdf");
        let (edits, _, access) = unconfirmed(&store, &path, landed);
        let folder = store
            .root()
            .join("documents")
            .join(edits.directory_id().unwrap());
        if back == 0 {
            access();
            edits.retire(discarded).unwrap();
            assert_eq!(folder.exists(), landed, "{told}");
        } else {
            edits.retire(discarded).unwrap();
            if back == 2 {
                let restored = claim(&Checkpoints::new(store.clone())).unwrap();
                assert_eq!(restored.claim.documents(), 0, "{told}");
                let files = crate::store::fsio::list(&folder).unwrap();
                let is_revision = |name: &String| crate::store::manifest::is_revision_file(name);
                assert!(files.iter().any(is_revision), "{told}: {files:?}");
            }
            access();
        }
        drop(edits);

        let restored = claim(&Checkpoints::new(store)).unwrap();
        let expected = landed.then(|| ("Book.pdf".to_owned(), [OPENED, CHANGE].concat()));
        assert_eq!(given_back(&restored), Vec::from_iter(expected), "{told}");
        assert_eq!(restored.claim.documents(), usize::from(landed), "{told}");
        assert_eq!(folder.exists(), landed, "{told}");
        assert_eq!(std::fs::read(&path).unwrap(), OPENED, "{told}");
    }
}

#[derive(Clone, Copy, PartialEq)]
enum End {
    CloseTabs,
    Quit,
    Crash,
}

/// Two windows, each with a document after such a change: it landed in one and not in the other.
fn end_with_unconfirmed_changes(end: End, cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("unconfirmed-changes");
    let store = Store::open(&root.join("store")).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let (sender, writes) = mpsc::channel();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().writer = Some(Writer {
            sender,
            ledger: Ledger::new(checkpoints.clone()),
        });
        for (name, landed) in [("Landed.pdf", true), ("Refused.pdf", false)] {
            let path = root.join(name);
            let (edits, revision, access) = unconfirmed(&store, &path, landed);
            access();
            let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
            let shared = cx.new(|cx| SharedDocument::new(path, revision, Some(edits), cx));
            assert!(shared.read(cx).directory().is_some());
            let mut seed = Seed::opened(Ok(opened));
            seed.tab.shared = Some(shared);
            window::open(options.clone(), vec![seed], None, cx);
        }
    });
    cx.run_until_parked();
    cx.update(write_checkpoints);
    write_queued(&writes, &checkpoints);
    let handles = cx.read(workspaces);
    assert_eq!(handles.len(), 2);
    match end {
        End::CloseTabs => {
            for handle in &handles {
                handle
                    .update(cx, |workspace, window, cx| {
                        let tab = workspace.agent_tabs().1[0].0.clone();
                        workspace.close_tab(&tab, window, cx);
                    })
                    .unwrap();
            }
            for _ in 0..4 {
                cx.run_until_parked();
                cx.update(write_checkpoints);
                write_queued(&writes, &checkpoints);
            }
        }
        End::Quit => {
            cx.update(quit);
            for _ in 0..10 {
                cx.run_until_parked();
                write_queued(&writes, &checkpoints);
            }
            assert!(
                cx.read(workspaces).is_empty(),
                "a quit asks nothing the reader could answer wrongly"
            );
        }
        End::Crash => {}
    }

    let restored = claim(&checkpoints).unwrap();
    assert_eq!(
        given_back(&restored),
        [("Landed.pdf".to_owned(), [OPENED, CHANGE].concat())]
    );
    // After a crash the other document is open again too, from its file.
    let documents = if end == End::Crash { 2 } else { 1 };
    assert_eq!(restored.claim.documents(), documents);
    assert_eq!(std::fs::read(root.join("Refused.pdf")).unwrap(), OPENED);
    let folders = crate::store::fsio::list(&store.root().join("documents")).unwrap();
    assert_eq!(folders.len(), 1);
    drop(restored);
    for handle in cx.read(workspaces) {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
    cx.run_until_parked();
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn closing_tabs_keeps_a_change_the_disk_did_not_confirm(cx: &mut gpui::TestAppContext) {
    end_with_unconfirmed_changes(End::CloseTabs, cx);
}

#[gpui::test]
fn quitting_two_windows_keeps_a_change_the_disk_did_not_confirm(cx: &mut gpui::TestAppContext) {
    end_with_unconfirmed_changes(End::Quit, cx);
}

#[gpui::test]
fn a_crash_keeps_a_change_the_disk_did_not_confirm(cx: &mut gpui::TestAppContext) {
    end_with_unconfirmed_changes(End::Crash, cx);
}

/// A settings file that cannot be read has its own message. It is no unsaved document.
#[gpui::test]
fn unreadable_settings_hold_neither_an_update_restart_nor_a_quit(cx: &mut gpui::TestAppContext) {
    let profile = tempfile::tempdir().unwrap();
    std::fs::create_dir(profile.path().join("settings.json")).unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.set_global(Settings::load(Some(profile.path())));
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let settings = cx.global::<Settings>();
        assert!(settings.error.is_some());
        assert!(settings.settled());
    });
    let ready = std::rc::Rc::new(std::cell::Cell::new(None));
    let answer = ready.clone();
    cx.update(|cx| begin_update_restart(move |written, _| answer.set(Some(written.is_ok())), cx));
    cx.run_until_parked();
    assert_eq!(ready.get(), Some(true));
    cx.update(clear_update_restart);
    let quit = cx.update(preserve);
    cx.run_until_parked();
    assert!(futures::executor::block_on(quit), "a quit goes on");
}

/// Both services are allowed on disk and the settings cannot be written. The app has one window.
fn allowed_and_unwritable(
    change: impl FnOnce(&mut App),
    cx: &mut gpui::TestAppContext,
) -> (tempfile::TempDir, WorkspaceHandle) {
    let profile = tempfile::tempdir().unwrap();
    let file = profile.path().join("settings.json");
    std::fs::write(&file, ALLOWED).unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.set_global(Settings::load(Some(profile.path())));
        cx.global_mut::<Session>().inspected = Some(SessionInspected { documents: 0 });
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    // The writer never replaces what another program has put there.
    std::fs::write(&file, b"foreign write").unwrap();
    cx.update(change);
    cx.run_until_parked();
    assert!(cx.read(|cx| cx.global::<Settings>().error.is_some()));
    let handle = cx.read(|cx| workspaces(cx)[0]);
    (profile, handle)
}

const ALLOWED: &str =
    r#"{"locale":"en","usageCountEnabled":true,"clientDiagnosticsPreference":"granted"}"#;

fn restart_goes_on(cx: &mut gpui::TestAppContext) -> bool {
    let ready = std::rc::Rc::new(std::cell::Cell::new(None));
    let answer = ready.clone();
    cx.update(|cx| begin_update_restart(move |written, _| answer.set(Some(written.is_ok())), cx));
    cx.run_until_parked();
    cx.update(clear_update_restart);
    ready.get().expect("the restart gets an answer")
}

#[gpui::test]
fn an_unwritable_profile_reports_why_the_unprotected_warning_stays(cx: &mut gpui::TestAppContext) {
    let profile = tempfile::tempdir().unwrap();
    std::fs::create_dir(profile.path().join("settings.json")).unwrap();
    cx.update(|cx| {
        let options = test_session(cx);
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(profile.path())));
        Settings::set_preference(
            crate::shell::settings::PreferenceEdit::SilenceUnprotected { copy: true },
            cx,
        );
    });
    cx.read(|cx| {
        let settings = cx.global::<Settings>();
        assert!(!settings.suppresses_unencrypted_notice(true));
        let expected = settings.active.strings.text("errors.settings.fileUnusable");
        assert_eq!(
            workspaces(cx)[0].read(cx).unwrap().notice_texts(),
            [expected]
        );
    });
}

/// A yes to External MCP that cannot be saved holds for this session, and the window says so.
#[gpui::test]
fn a_yes_to_external_mcp_that_is_not_on_disk_is_reported(cx: &mut gpui::TestAppContext) {
    let (profile, handle) = allowed_and_unwritable(
        |cx| Settings::set_preference(crate::shell::settings::PreferenceEdit::AgentMcp(true), cx),
        cx,
    );
    cx.read(|cx| {
        let settings = cx.global::<Settings>();
        assert!(settings.active.agent_mcp);
        let expected = settings.active.strings.text("errors.settings.save");
        assert_eq!(handle.read(cx).unwrap().notice_texts(), [expected]);
    });
    assert!(!Settings::load(Some(profile.path())).active.agent_mcp);
}

fn refusal_notice(handle: WorkspaceHandle, cx: &gpui::TestAppContext) -> bool {
    cx.read(|cx| {
        let toasts = handle.read(cx).unwrap().toasts().read(cx);
        toasts
            .item_for_test("quit-preservation-held")
            .is_some_and(|item| item.title.as_ref() == "A privacy choice is not saved")
    })
}

fn holds_a_restart_and_asks_once_at_a_quit(
    edit: crate::shell::settings::PreferenceEdit,
    cx: &mut gpui::TestAppContext,
) {
    let (_profile, handle) = allowed_and_unwritable(|cx| Settings::set_preference(edit, cx), cx);
    assert!(!restart_goes_on(cx));
    assert!(!refusal_notice(handle, cx));

    // Closing the last window ends the app as well, except on macOS.
    if !cfg!(target_os = "macos") {
        let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
        assert!(!view.simulate_close());
        cx.run_until_parked();
        assert!(refusal_notice(handle, cx));
    }
    cx.update(quit);
    cx.run_until_parked();
    assert_eq!(cx.read(workspaces).len(), 1);
    assert!(!cx.read(is_quitting));
    assert!(refusal_notice(handle, cx));
    cx.update(quit_anyway);
    cx.run_until_parked();
    assert!(cx.read(workspaces).is_empty());
}

#[gpui::test]
fn a_refused_usage_count_that_is_not_on_disk_holds_a_restart(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::PreferenceEdit;
    holds_a_restart_and_asks_once_at_a_quit(PreferenceEdit::UsageCount(false), cx);
}

#[gpui::test]
fn refused_error_reports_that_are_not_on_disk_hold_a_restart(cx: &mut gpui::TestAppContext) {
    use crate::{crash_report::Consent, shell::settings::PreferenceEdit};
    holds_a_restart_and_asks_once_at_a_quit(PreferenceEdit::ErrorReports(Consent::Denied), cx);
}

#[gpui::test]
fn a_refusal_saved_by_the_next_try_holds_nothing(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::PreferenceEdit;
    let (profile, _) = allowed_and_unwritable(
        |cx| Settings::set_preference(PreferenceEdit::UsageCount(false), cx),
        cx,
    );
    std::fs::write(profile.path().join("settings.json"), ALLOWED).unwrap();
    assert!(restart_goes_on(cx));
    let next = Settings::load(Some(profile.path()));
    assert!(!next.active.usage_count);
    cx.update(quit);
    cx.run_until_parked();
    assert!(cx.read(workspaces).is_empty());
}

fn holds_nothing(edit: crate::shell::settings::PreferenceEdit, cx: &mut gpui::TestAppContext) {
    let (_profile, _) = allowed_and_unwritable(|cx| Settings::set_preference(edit, cx), cx);
    assert!(restart_goes_on(cx));
    cx.update(quit);
    cx.run_until_parked();
    assert!(cx.read(workspaces).is_empty());
}

#[gpui::test]
fn a_theme_that_cannot_be_saved_holds_nothing(cx: &mut gpui::TestAppContext) {
    use crate::shell::settings::PreferenceEdit;
    holds_nothing(PreferenceEdit::Dark(true), cx);
}

#[gpui::test]
fn a_permission_that_cannot_be_saved_holds_nothing(cx: &mut gpui::TestAppContext) {
    use crate::{crash_report::Consent, shell::settings::PreferenceEdit};
    holds_nothing(PreferenceEdit::ErrorReports(Consent::Granted), cx);
}

/// On a full disk the open tabs and the refusal can be lost together. The question names both.
#[gpui::test]
fn a_quit_that_loses_the_tabs_and_a_refusal_names_both(cx: &mut gpui::TestAppContext) {
    use crate::{application::shutdown::QuitPreserve, shell::settings::PreferenceEdit};
    let (_profile, handle) = allowed_and_unwritable(
        |cx| Settings::set_preference(PreferenceEdit::UsageCount(false), cx),
        cx,
    );
    cx.update(|cx| {
        cx.global_mut::<Session>().quitting = Some(Quitting {
            attempt: 7,
            answers: Confirmations::default(),
            allow_unpreserved: false,
            preserving: true,
            work_written: false,
            windowless: false,
            ended: false,
        });
        let outcome = end_quit(7, false, false, cx);
        assert!(matches!(outcome, QuitPreserve::WriteFailed));
        quit_held(7, cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let strings = &cx.global::<Settings>().active.strings;
        let toasts = handle.read(cx).unwrap().toasts().read(cx);
        let item = toasts.item_for_test("quit-preservation-held").unwrap();
        let shown = item.description.as_ref().unwrap();
        for lost in [
            "errors.workspace.openTabsNotWritten",
            "errors.settings.refusalNotKept",
        ] {
            assert!(shown.contains(strings.text(lost)), "{lost}");
        }
    });
}

/// The work was written, and then another window changed a document: the privacy choice is not all that
/// can be lost.
#[gpui::test]
fn a_refusal_does_not_hide_an_edit_made_after_the_work_was_written(cx: &mut gpui::TestAppContext) {
    use crate::{pilot_edit::NoteDraft, shell::settings::PreferenceEdit};
    let (profile, handle) = allowed_and_unwritable(
        |cx| Settings::set_preference(PreferenceEdit::UsageCount(false), cx),
        cx,
    );
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let path = profile.path().join("Book.pdf");
    let mut note = NoteDraft::sticky(0, page, [30., 150.], "#ffd400").unwrap();
    note.text = "late".into();
    let _document = cx.update(|cx| {
        let edits = PilotEdit::new(path.clone(), None);
        let shared = cx.new(|cx| SharedDocument::new(path, String::new(), Some(edits), cx));
        register(&shared, cx);
        shared.update(cx, |shared, cx| shared.set_note("tab", Some(note), cx));
        cx.global_mut::<Session>().quitting = Some(Quitting {
            attempt: 7,
            answers: Confirmations::default(),
            allow_unpreserved: false,
            preserving: true,
            work_written: true,
            windowless: false,
            ended: false,
        });
        quit_held(7, cx);
        shared
    });
    cx.read(|cx| {
        let strings = &cx.global::<Settings>().active.strings;
        let toasts = handle.read(cx).unwrap().toasts().read(cx);
        let item = toasts.item_for_test("quit-preservation-held").unwrap();
        let title = strings.text("errors.workspace.recoveryProtectionTitle");
        assert_eq!(item.title.as_ref(), title);
        let shown = item.description.as_ref().unwrap();
        for lost in ["errors.save.writeFailed", "errors.settings.refusalNotKept"] {
            assert!(shown.contains(strings.text(lost)), "{lost}");
        }
    });
}

/// The window went while its tab was still opening: the start waits for that tab no longer.
#[gpui::test]
fn a_closed_window_ends_the_wait_for_its_opening_tabs(cx: &mut gpui::TestAppContext) {
    let (restarted, _kept) = start_without_its_file(cx);
    restarted.update(|cx| {
        let window = workspaces(cx)[0];
        window
            .update(cx, |workspace, _, cx| workspace.finish_close(cx))
            .unwrap();
    });
    restarted.run_until_parked();
    restarted.read(|cx| {
        let session = cx.global::<Session>();
        assert!(session.inspection.is_none(), "nothing is waited for");
        assert!(session.inspected.is_none(), "and nothing was proved");
    });
}

#[gpui::test]
fn design5_split_button_stays_in_toolbar_when_assistant_opens_and_closes(
    cx: &mut gpui::TestAppContext,
) {
    let root = crate::store::testing::scratch("design5-toolbar-split");
    let (handle, _) = three_tabs(&root, cx);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(820.)));
    view.update(|window, cx| {
        window.activate_window();
        Settings::set_preference(
            crate::shell::settings::PreferenceEdit::AssistantPanelEnabled(true),
            cx,
        );
        crate::assistant::runtime::install_with(Some(root.clone()), true, vec![], cx);
    });
    view.run_until_parked();
    view.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });

    let pane = handle
        .update(&mut view, |w, _, _| w.agent_tabs().1[0].1.clone())
        .unwrap();
    assert!(
        view.debug_bounds(Box::leak(format!("pane-split-{pane}").into_boxed_str()))
            .is_none(),
        "pane tab strip must not carry a split button"
    );
    let toolbar = view.debug_bounds("reader-toolbar").expect("reader-toolbar");
    let before = view.debug_bounds("split-view").expect("split-view");
    assert!(
        toolbar.left() <= before.left() && before.right() <= toolbar.right(),
        "split-view must sit inside reader-toolbar"
    );

    // Open and close the assistant side panel: the shared-toolbar Split view button
    // must stay in the exact same position.
    for expected in [true, false] {
        handle
            .update(&mut view, |_, window, cx| {
                window.dispatch_action(Box::new(crate::shell::commands::ToggleAssistant), cx);
            })
            .unwrap();
        view.run_until_parked();
        view.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        assert_eq!(
            handle
                .update(&mut view, |w, _, cx| {
                    crate::assistant::panel::is_open(
                        w.agent_tabs().0.unwrap(),
                        w.active_viewer().unwrap().read(cx),
                        cx,
                    )
                })
                .unwrap(),
            expected
        );
        let now = view.debug_bounds("split-view").expect("split-view");
        assert_eq!(
            now, before,
            "Split view button must not jump when the assistant panel opens or closes"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn new_split_side_keeps_zoom_and_open_sidebar_of_source_pane(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("new-split-keeps-zoom-sidebar");
    let (handle, _) = three_tabs(&root, cx);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(820.)));
    view.run_until_parked();

    let (first_pane, first_viewer) = handle
        .update(&mut view, |w, _, _| {
            let tabs = w.agent_tabs().1;
            let tab = tabs.last().unwrap();
            (tab.1.clone(), tab.3.clone())
        })
        .unwrap();

    // Open the sidebar and set a manual zoom on the original side.
    view.update(|window, cx| {
        window.activate_window();
        let focus = first_viewer.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        first_viewer.update(cx, |viewer, cx| {
            viewer.show_place_for_test(true, crate::viewport::Zoom::Manual(1.8), 1, 0.0, cx);
        });
        window.dispatch_action(Box::new(crate::shell::commands::ToggleSidebar), cx);
    });
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    let (before_zoom, before_sidebar) =
        view.read(|cx| first_viewer.read(cx).view_zoom_and_sidebar_for_test());
    assert_eq!(before_zoom, crate::viewport::Zoom::Manual(1.8));
    assert!(before_sidebar, "old side should start with sidebar open");

    // Split side by side.
    handle
        .update(&mut view, |w, window, cx| {
            w.open_split_menu(&first_pane, window, cx);
            w.choose_split_for_test(super::super::layout::Direction::Right, window, cx);
        })
        .unwrap();
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    let new_viewer = handle
        .update(&mut view, |w, _, _| {
            w.agent_tabs()
                .1
                .into_iter()
                .find(|(_, pane, ..)| pane.as_str() != first_pane.as_str())
                .unwrap()
                .3
                .clone()
        })
        .unwrap();
    let (old_zoom, old_sidebar) =
        view.read(|cx| first_viewer.read(cx).view_zoom_and_sidebar_for_test());
    let (new_zoom, new_sidebar) =
        view.read(|cx| new_viewer.read(cx).view_zoom_and_sidebar_for_test());
    assert_eq!(
        old_zoom,
        crate::viewport::Zoom::Manual(1.8),
        "old side keeps its zoom"
    );
    assert!(old_sidebar, "old side keeps its open sidebar");
    assert_eq!(
        new_zoom,
        crate::viewport::Zoom::Manual(1.8),
        "new split side keeps the zoom of its source pane"
    );
    assert!(
        new_sidebar,
        "new split side keeps the open sidebar of its source pane"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn design5_split_menu_open_tabs_scrolls_after_six(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("design5-scroll-tabs");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 595., 842.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        let seeds: Vec<_> = (1..=40)
            .map(|i| {
                let path = root.join(format!("Doc{i:02}.pdf"));
                std::fs::write(&path, b"%PDF-1.4\n").unwrap();
                let opened = cx.global::<Session>().readers.inert_pdf(path, page);
                Seed::opened(Ok(opened))
            })
            .collect();
        window::open(options, seeds, None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    view.run_until_parked();

    let initial = panes(handle, &mut view);
    let last_inactive = initial[0][38].clone();
    click_split(&mut view);
    view.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });

    let labels = handle
        .update(&mut view, |w, _, cx| w.split_menu_labels_for_test(cx))
        .unwrap();
    for i in 1..=39 {
        let expected = format!("Doc{i:02}.pdf");
        assert!(
            labels.iter().any(|l| l == &expected),
            "missing tab {expected} in split menu labels: {labels:?}"
        );
    }
    let list_bounds = view
        .debug_bounds("menu-scroll-list")
        .expect("open tabs list must scroll when more than 6 tabs are listed");
    let row_height = crate::ui::menu::ROW_HEIGHT;
    assert!(
        f32::from(list_bounds.size.height) <= 6.0 * row_height + 12.0,
        "scrollable tab list should cap around 6 visible rows, got {:?}",
        list_bounds.size.height
    );
    for _ in 0..43 {
        view.simulate_keystrokes("down");
    }
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));
    let last = view.debug_bounds("menu-scroll-row-6-38").unwrap();
    assert!(
        last.top() >= list_bounds.top() && last.bottom() <= list_bounds.bottom() + gpui::px(1.)
    );
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    let moved = panes(handle, &mut view);
    assert_eq!(moved.len(), 2);
    assert_eq!(moved[0].len(), 39);
    assert_eq!(moved[1], vec![last_inactive.clone()]);
    assert_eq!(
        handle
            .update(&mut view, |w, _, _| w.agent_tabs().0.cloned())
            .unwrap(),
        Some(last_inactive)
    );
    click_split(&mut view);
    view.simulate_keystrokes("up enter");
    view.run_until_parked();
    let joined = panes(handle, &mut view);
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0].len(), 40);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn design5_narrow_window_puts_split_view_in_more_tools_menu(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("design5-narrow-overflow");
    let (handle, _) = three_tabs(&root, cx);
    let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
    view.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(820.)));
    view.run_until_parked();
    view.update(|window, cx| {
        window.activate_window();
        window.refresh();
        window.draw(cx).clear(cx);
    });
    assert!(
        view.debug_bounds("split-view").is_some(),
        "wide window must keep Split view on the toolbar"
    );

    // Narrow window below the 16 em edges breakpoint folds Split view off the toolbar
    // and into the More tools (`…`) overflow menu.
    view.simulate_resize(gpui::size(gpui::px(520.), gpui::px(760.)));
    view.run_until_parked();
    view.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    assert!(
        view.debug_bounds("split-view").is_none(),
        "narrow window must fold Split view off the toolbar"
    );

    let more_btn = view.debug_bounds("menu").expect("more-tools menu button");
    view.simulate_click(more_btn.center(), gpui::Modifiers::none());
    view.run_until_parked();
    view.update(|window, cx| window.draw(cx).clear(cx));

    // Searching/selecting Split view inside More tools opens the real Split view menu
    // anchored below `…`, and choosing Side by side splits the window.
    view.simulate_input("Split view");
    view.run_until_parked();
    view.simulate_keystrokes("down enter");
    view.run_until_parked();
    view.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    assert!(
        handle
            .update(&mut view, |w, _, cx| w.split_menu_open(cx))
            .unwrap(),
        "activating Split view from narrow More tools must open the Split view menu"
    );
    view.simulate_keystrokes("down enter");
    view.run_until_parked();
    assert_eq!(panes(handle, &mut view).len(), 2);

    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn assistant_start_screen_stays_silent_on_check_announces_failure_above_composer_and_opens_settings(
    cx: &mut gpui::TestAppContext,
) {
    use crate::assistant::{
        panel,
        providers::{Driver, Instance},
        runtime::{self, Assistant, Catalog},
    };
    use crate::shell::settings::PreferenceEdit;

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("document.pdf");
    std::fs::write(&path, b"%PDF-1.4\n").unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        runtime::install_with(Some(root.path().to_path_buf()), true, vec![], cx);
        let opened = cx.global::<Session>().readers.inert_pdf(path.clone(), page);
        window::open(options, vec![Seed::opened(Ok(opened))], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut visual = gpui::VisualTestContext::from_window(handle.window(), cx);
    visual.simulate_resize(gpui::size(gpui::px(1100.), gpui::px(700.)));
    handle
        .update(&mut visual, |workspace, window, cx| {
            let tab = workspace.agent_tabs().0.unwrap().clone();
            let viewer = workspace.active_viewer().cloned().unwrap();
            panel::toggle(Some(tab), Some(viewer), window, cx);
            let assistant = cx.global_mut::<Assistant>();
            assistant.instances = Some(vec![Instance {
                id: "codex".into(),
                driver: Driver::Codex,
                display_name: "Codex".into(),
                accent_color: None,
                enabled: true,
                binary_path: None,
                home_path: None,
                shadow_home_path: None,
                launch_args: None,
                launch_args_secret: false,
                launch_args_blob: false,
                environment: vec![],
                custom_models: vec![],
                hidden_models: vec![],
                customized: true,
            }]);
            assistant.selected = Some("codex".into());
            assistant.catalogs.insert("codex".into(), Catalog::Checking);
            assistant
                .checking_delay
                .force_elapsed_for_test(crate::ui::motion::LOADING_REVEAL_DELAY);
            cx.refresh_windows();
        })
        .unwrap();
    visual.simulate_accessibility_activation();
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));

    // Routine check stays silent on the start screen.
    assert!(
        visual.debug_bounds("assistant-provider-banner").is_none(),
        "routine check must not show a banner on the start screen"
    );

    // Failure appears just above the composer, announces via status::Message, disables presets,
    // and offers Try again beside Assistant settings.
    visual.update(|window, cx| {
        cx.global_mut::<Assistant>().catalogs.insert(
            "codex".into(),
            Catalog::Failed("Provider binary missing".into()),
        );
        cx.refresh_windows();
        window.draw(cx).clear(cx);
    });

    let presets = visual
        .debug_bounds("assistant-presets")
        .expect("preset row");
    let banner = visual
        .debug_bounds("assistant-provider-banner")
        .expect("failure banner");
    let composer = visual
        .debug_bounds("assistant-composer")
        .expect("composer card");
    let retry_btn = visual
        .debug_bounds("assistant-banner-refresh-btn")
        .expect("Try again button");
    let settings_btn = visual
        .debug_bounds("assistant-banner-settings-btn")
        .expect("Assistant settings button");

    assert!(
        banner.top() >= presets.bottom() - gpui::px(1.)
            && banner.bottom() <= composer.top() + gpui::px(1.),
        "failure notice {banner:?} must sit below start-screen presets {presets:?} and just above composer {composer:?}"
    );
    assert!(
        settings_btn.size.width > gpui::px(0.) && retry_btn.size.width > gpui::px(0.),
        "both Try again and Assistant settings buttons must be laid out"
    );

    visual.update(|window, cx| {
        let nodes = crate::ui::a11y_nodes(window);
        let alert = nodes.values().find(|n| {
            n["aria"]["role"] == "Alert"
                && n["aria"]["label"]
                    .as_str()
                    .is_some_and(|s| s.contains("Provider binary missing"))
                && n["aria"]["value"]
                    .as_str()
                    .is_some_and(|s| s.contains("Provider binary missing"))
        });
        assert!(
            alert.is_some(),
            "failure notice must announce label and value as Alert: {nodes:?}"
        );
        for key in [
            "assistant.presetAddBookmarks",
            "assistant.presetNumberPages",
            "assistant.presetDoBothDescription",
        ] {
            let label = cx.global::<Settings>().active.strings.text(key);
            let node = nodes
                .values()
                .find(|n| n["aria"]["role"] == "Button" && n["aria"]["label"] == label)
                .unwrap_or_else(|| panic!("preset button {label:?} missing"));
            let clickable = node["aria"]["on_action"].to_string().contains("Click");
            assert!(
                !clickable,
                "preset {label:?} must be disabled on failure: {node:?}"
            );
        }
    });

    // Keep the in-memory provider fixture when Settings opens. A disk profile
    // would reload real provider defaults and start probes off GPUI's test thread.
    visual.update(|_, cx| cx.global_mut::<Assistant>().profile = None);

    // Clicking "Assistant settings" opens the Settings page.
    visual.simulate_click(settings_btn.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    let settings_open = handle
        .update(&mut visual, |workspace, _, cx| {
            workspace
                .active_viewer()
                .is_some_and(|viewer| viewer.read(cx).is_settings_page())
        })
        .unwrap();
    assert!(
        settings_open,
        "Assistant settings button must open the Settings page"
    );
}

#[gpui::test]
fn assistant_panel_stays_open_when_view_is_split(cx: &mut gpui::TestAppContext) {
    use crate::assistant::{panel, runtime};
    use crate::shell::settings::PreferenceEdit;

    let root = tempfile::tempdir().unwrap();
    let path_a = root.path().join("first.pdf");
    let path_b = root.path().join("second.pdf");
    std::fs::write(&path_a, b"%PDF-1.4\n").unwrap();
    std::fs::write(&path_b, b"%PDF-1.4\n").unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    cx.update(|cx| {
        let options = test_session(cx);
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        runtime::install_with(Some(root.path().to_path_buf()), true, vec![], cx);
        let opened_a = cx
            .global::<Session>()
            .readers
            .inert_pdf(path_a.clone(), page);
        let opened_b = cx
            .global::<Session>()
            .readers
            .inert_pdf(path_b.clone(), page);
        window::open(
            options,
            vec![Seed::opened(Ok(opened_a)), Seed::opened(Ok(opened_b))],
            None,
            cx,
        );
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut visual = gpui::VisualTestContext::from_window(handle.window(), cx);
    visual.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(800.)));

    let is_panel_open = |handle: WorkspaceHandle, visual: &mut gpui::VisualTestContext| {
        handle
            .update(visual, |workspace, _, cx| {
                let tab = workspace.agent_tabs().0.unwrap().clone();
                let viewer = workspace.active_viewer().unwrap();
                panel::is_open(&tab, viewer.read(cx), cx)
            })
            .unwrap()
    };

    // Splitting while the panel is closed must NOT spontaneously open it.
    assert!(!is_panel_open(handle, &mut visual));
    visual.update(|window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::SplitRight), cx);
    });
    visual.run_until_parked();
    assert!(!is_panel_open(handle, &mut visual));

    // Open the assistant panel, then split right (linked view): it must stay open.
    handle
        .update(&mut visual, |workspace, window, cx| {
            let tab = workspace.agent_tabs().0.unwrap().clone();
            let viewer = workspace.active_viewer().cloned().unwrap();
            panel::toggle(Some(tab), Some(viewer), window, cx);
        })
        .unwrap();
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(is_panel_open(handle, &mut visual));
    assert!(visual.debug_bounds("assistant-composer").is_some());

    let before_tab = handle
        .update(&mut visual, |workspace, _, _| {
            workspace.agent_tabs().0.unwrap().clone()
        })
        .unwrap();
    visual.update(|window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::SplitRight), cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let after_linked_tab = handle
        .update(&mut visual, |workspace, _, _| {
            workspace.agent_tabs().0.unwrap().clone()
        })
        .unwrap();
    assert_ne!(before_tab, after_linked_tab);
    handle
        .update(&mut visual, |workspace, _, cx| {
            let original = workspace.tab_viewer(&before_tab).unwrap();
            assert!(panel::is_open(&before_tab, original.read(cx), cx));
        })
        .unwrap();
    assert!(
        is_panel_open(handle, &mut visual),
        "linked split must keep the assistant panel open"
    );
    assert!(
        visual.debug_bounds("assistant-composer").is_some(),
        "assistant panel must remain mounted after linked split"
    );

    // Splitting into an empty pane and opening a file in it must keep the panel open too.
    visual.update(|window, cx| {
        window.dispatch_action(Box::new(crate::shell::commands::NewPaneDown), cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        is_panel_open(handle, &mut visual),
        "blank split pane must keep the assistant panel open"
    );
    let opened_c = visual.update(|_, cx| {
        cx.global::<Session>()
            .readers
            .inert_pdf(path_a.clone(), page)
    });
    handle
        .update(&mut visual, |workspace, window, cx| {
            workspace.open_document(opened_c, true, false, None, window, cx);
        })
        .unwrap();
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        is_panel_open(handle, &mut visual),
        "opening a document into the empty split tab must keep the assistant panel open"
    );
    assert!(visual.debug_bounds("assistant-composer").is_some());
}

#[gpui::test]
fn save_log_dialog_shows_periods_sizes_truncation_and_writes_chosen_period(
    cx: &mut gpui::TestAppContext,
) {
    use crate::app_log::{LOG_FILE_NAME, Period, PeriodOverview, PeriodSummary};
    let root = crate::store::testing::scratch("save-log-dialog")
        .canonicalize()
        .unwrap();
    let log_dir = root.join("logs");
    std::fs::create_dir_all(&log_dir).unwrap();
    let now = crate::app_log::now_millis();
    let ts_ago = |hours: i64| {
        now.checked_sub(jiff::SignedDuration::from_hours(hours))
            .unwrap()
            .to_string()
    };
    let session_pid = 4242;
    std::fs::write(
        log_dir.join(LOG_FILE_NAME),
        format!(
            "{old} INFO  [pid=1] older-than-week-marker\n\
             {week} INFO  [pid=2] within-week-marker\n\
             {day} INFO  [pid=3] within-day-marker\n\
             {start} INFO  [pid=4242] startup version=0.2.0\n\
             {back} ERROR [pid=4242] backward-clock-session-marker\n",
            old = ts_ago(24 * 30),
            week = ts_ago(24 * 3),
            day = ts_ago(6),
            start = ts_ago(0),
            back = ts_ago(48),
        ),
    )
    .unwrap();

    cx.executor().allow_parking();
    cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().store = Some(Store::open(&root.join("store")).unwrap());
        cx.global_mut::<Session>().test_log = Some((log_dir.clone(), session_pid));
        window::open(options, vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let active_descendant = |view: &mut gpui::VisualTestContext| -> (String, String) {
        view.update(|window, cx| {
            window.draw(cx).clear(cx);
            let tree = window.debug_a11y_tree_json().unwrap();
            let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
            let id = tree["active_descendant_focus"]
                .as_str()
                .expect("Save Log dialog must report active_descendant_focus");
            let aria = &tree["nodes"][id]["aria"];
            (
                aria["role"].as_str().unwrap_or_default().to_owned(),
                aria["label"].as_str().unwrap_or_default().to_owned(),
            )
        })
    };

    let week_description;
    // 1. Open dialog, check keyboard navigation + a11y active_descendant, click card 2
    //    ("Last 7 days"), then press Enter to submit — verifies RadioCard does not steal Enter
    //    and that the written file actually contains only the chosen period's lines.
    {
        let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
        view.simulate_accessibility_activation();
        view.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(700.)));

        view.update(|_, cx| save_log(cx));
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));

        assert_eq!(
            handle
                .update(&mut view, |w, _, cx| w
                    .active_viewer()
                    .unwrap()
                    .read(cx)
                    .dialog_kind())
                .unwrap(),
            Some("save-log")
        );
        assert!(view.debug_bounds("save-log-privacy").is_some());
        for selector in [
            "save-log-periods-0",
            "save-log-periods-1",
            "save-log-periods-2",
            "save-log-periods-3",
        ] {
            assert!(
                view.debug_bounds(selector).is_some(),
                "period card {selector} must be rendered"
            );
        }
        assert!(
            view.debug_bounds("save-log-limit-note").is_none(),
            "non-truncated default period must not show the 20 MB limit note"
        );
        assert_eq!(
            active_descendant(&mut view),
            ("RadioButton".into(), "Since the app started".into())
        );

        // Down arrow moves selection AND updates screen-reader active descendant.
        view.simulate_keystrokes("down");
        view.run_until_parked();
        assert_eq!(
            active_descendant(&mut view),
            ("RadioButton".into(), "Last 24 hours".into())
        );

        // Clicking a period card keeps focus on the dialog so Enter still submits.
        let week_card = view.debug_bounds("save-log-periods-2").unwrap();
        view.simulate_click(week_card.center(), gpui::Modifiers::none());
        view.run_until_parked();
        assert_eq!(
            active_descendant(&mut view),
            ("RadioButton".into(), "Last 7 days".into())
        );

        week_description = view.update(|window, _| {
            let tree: serde_json::Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            let id = tree["active_descendant_focus"].as_str().unwrap();
            tree["nodes"][id]["aria"]["description"]
                .as_str()
                .unwrap()
                .to_owned()
        });
        view.simulate_keystrokes("enter");
        view.run_until_parked();
        assert_eq!(
            handle
                .update(&mut view, |w, _, cx| w
                    .active_viewer()
                    .unwrap()
                    .read(cx)
                    .dialog_kind())
                .unwrap(),
            None,
            "Enter after clicking a period card must submit Save Log"
        );
    }
    // The displayed size and period describe the snapshot from before the picker opened.
    let source = log_dir.join(LOG_FILE_NAME);
    let original = std::fs::read(&source).unwrap();
    std::fs::write(&source, format!("{now} INFO  [pid=4242] replacement-log\n")).unwrap();
    let week_path = root.join("last-7-days.txt");
    cx.simulate_new_path_selection(|_| Some(week_path.clone()));
    cx.run_until_parked();
    let week_written = std::fs::read_to_string(&week_path).unwrap();
    std::fs::write(&source, original).unwrap();
    assert!(!week_written.contains("replacement-log"));
    let size = cx.read(|cx| {
        cx.global::<Settings>()
            .active
            .strings
            .format_log_bytes(week_written.len() as u64)
    });
    assert!(
        week_description.ends_with(&size),
        "{week_description} should end with {size}"
    );
    assert!(
        week_written.contains("within-week-marker"),
        "{week_written}"
    );
    assert!(week_written.contains("within-day-marker"), "{week_written}");
    assert!(
        week_written.contains("backward-clock-session-marker"),
        "{week_written}"
    );
    assert!(
        !week_written.contains("older-than-week-marker"),
        "Last 7 days export must exclude 30-day-old lines: {week_written}"
    );

    // 2. Click a period card, Tab to Cancel and activate with Space, then reopen, click card 0
    //    ("Since the app started"), Tab + Right to Save Log and activate with Space — verifying
    //    both footer keyboard activation AND session-mark filtering under a backward clock step.
    {
        let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
        view.simulate_accessibility_activation();

        view.update(|_, cx| save_log(cx));
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));

        let day_card = view.debug_bounds("save-log-periods-1").unwrap();
        view.simulate_click(day_card.center(), gpui::Modifiers::none());
        view.run_until_parked();
        view.simulate_keystrokes("tab");
        view.run_until_parked();
        assert_eq!(
            active_descendant(&mut view),
            ("Button".into(), "Cancel".into())
        );
        view.simulate_keystrokes("space");
        view.run_until_parked();
        assert_eq!(
            handle
                .update(&mut view, |w, _, cx| w
                    .active_viewer()
                    .unwrap()
                    .read(cx)
                    .dialog_kind())
                .unwrap(),
            None,
            "Space on Cancel after clicking a card must dismiss Save Log"
        );

        view.update(|_, cx| save_log(cx));
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));

        let session_card = view.debug_bounds("save-log-periods-0").unwrap();
        view.simulate_click(session_card.center(), gpui::Modifiers::none());
        view.run_until_parked();
        view.simulate_keystrokes("tab");
        view.run_until_parked();
        view.simulate_keystrokes("right");
        view.run_until_parked();
        assert_eq!(
            active_descendant(&mut view),
            ("Button".into(), "Save Log".into())
        );
        view.simulate_keystrokes("space");
        view.run_until_parked();
        assert_eq!(
            handle
                .update(&mut view, |w, _, cx| w
                    .active_viewer()
                    .unwrap()
                    .read(cx)
                    .dialog_kind())
                .unwrap(),
            None,
            "Space on Save Log after Tab/Right must submit Save Log"
        );
    }
    let session_path = root.join("this-session.txt");
    cx.simulate_new_path_selection(|_| Some(session_path.clone()));
    cx.run_until_parked();
    let session_written = std::fs::read_to_string(&session_path).unwrap();
    assert!(
        session_written.contains("startup version=0.2.0"),
        "{session_written}"
    );
    assert!(
        session_written.contains("backward-clock-session-marker"),
        "Since the app started must keep lines written after a backward clock step: {session_written}"
    );
    assert!(
        !session_written.contains("within-day-marker"),
        "Since the app started must exclude lines before startup: {session_written}"
    );
    assert!(
        !session_written.contains("older-than-week-marker"),
        "{session_written}"
    );

    // 3. Truncation UI: when "Everything kept" exceeds 20 MB, the last choice switches to
    //    "Newest 20 MB" with a "From <date>" line and shows the 20 MB limit note on selection.
    {
        let mut view = gpui::VisualTestContext::from_window(handle.window(), cx);
        view.simulate_accessibility_activation();

        view.update(|_, cx| save_log(cx));
        view.run_until_parked();
        let from_ts: jiff::Timestamp = "2026-12-24T09:15:00.000Z".parse().unwrap();
        let overview = PeriodOverview {
            periods: [
                PeriodSummary {
                    period: Period::Session,
                    text: std::sync::Arc::new("x".repeat(1_536)),
                    truncated: false,
                    earliest: Some(from_ts),
                    written_from: Some(from_ts),
                },
                PeriodSummary {
                    period: Period::Last24Hours,
                    text: std::sync::Arc::new("x".repeat(24_576)),
                    truncated: false,
                    earliest: Some(from_ts),
                    written_from: Some(from_ts),
                },
                PeriodSummary {
                    period: Period::Last7Days,
                    text: std::sync::Arc::new("x".repeat(524_288)),
                    truncated: false,
                    earliest: Some(from_ts),
                    written_from: Some(from_ts),
                },
                PeriodSummary {
                    period: Period::All,
                    text: std::sync::Arc::new("x".repeat(20_000_000)),
                    truncated: true,
                    earliest: Some("2026-12-01T00:00:00.000Z".parse().unwrap()),
                    written_from: Some(from_ts),
                },
            ],
        };
        handle
            .update(&mut view, |w, _, cx| {
                w.active_viewer()
                    .unwrap()
                    .update(cx, |v, cx| v.set_save_log_overview_for_test(overview, cx));
            })
            .unwrap();
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));

        let fourth_card = view.update(|window, _| {
            let nodes = crate::ui::a11y_nodes(window);
            nodes
                .values()
                .find(|node| {
                    node["aria"]["role"] == "RadioButton" && node["aria"]["label"] == "Newest 20 MB"
                })
                .cloned()
        });
        let fourth_card =
            fourth_card.expect("last choice must say 'Newest 20 MB' when > 20 MB kept");
        let desc = fourth_card["aria"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(
            desc.contains("From ") && desc.contains("20.0 MB"),
            "4th choice description must include its date and size, got: {desc}"
        );

        let card_bounds = view.debug_bounds("save-log-periods-3").unwrap();
        view.simulate_click(card_bounds.center(), gpui::Modifiers::none());
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            view.debug_bounds("save-log-limit-note").is_some(),
            "selecting a truncated period must show the 20 MB limit note"
        );

        view.update(|window, cx| {
            let tree: serde_json::Value =
                serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
            let privacy = cx
                .global::<Settings>()
                .active
                .strings
                .text("saveLog.privacyNotice");
            assert!(tree["nodes"].as_object().unwrap().values().any(|node| {
                let aria = &node["aria"];
                aria["role"] == "Dialog"
                    && aria["description"]
                        .as_str()
                        .is_some_and(|d| d.contains(privacy) && d.contains("20 MB"))
            }));
        });
        view.update(|_, cx| {
            Settings::set_preference(crate::shell::settings::PreferenceEdit::UiScale(4), cx)
        });
        view.simulate_resize(gpui::size(gpui::px(800.), gpui::px(340.)));
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        view.simulate_keystrokes("tab");
        view.run_until_parked();
        view.update(|window, cx| window.draw(cx).clear(cx));
        let cancel = view.debug_bounds("dialog-button-0").unwrap();
        assert!(
            cancel.top() >= gpui::px(0.) && cancel.bottom() <= gpui::px(340.),
            "{cancel:?}"
        );
        for (key, row) in [
            ("home", 0),
            ("up", 3),
            ("down", 0),
            ("end", 3),
            ("left", 2),
            ("right", 3),
        ] {
            view.simulate_keystrokes(key);
            view.run_until_parked();
            view.update(|window, cx| window.draw(cx).clear(cx));
            let card = view
                .debug_bounds(
                    [
                        "save-log-periods-0",
                        "save-log-periods-1",
                        "save-log-periods-2",
                        "save-log-periods-3",
                    ][row],
                )
                .unwrap();
            let surface = view.debug_bounds("dialog-surface").unwrap();
            assert!(
                card.top() >= surface.top() && card.bottom() <= surface.bottom(),
                "{key}: {card:?} outside {surface:?}"
            );
        }
        view.simulate_keystrokes("escape");
        view.run_until_parked();
        assert_eq!(
            handle
                .update(&mut view, |w, _, cx| w
                    .active_viewer()
                    .unwrap()
                    .read(cx)
                    .dialog_kind())
                .unwrap(),
            None
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

#[gpui::test]
fn about_window_is_single_instance_accessible_and_does_not_block_restart_or_close(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    let options = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Session>().settled = true;
        window::open(options.clone(), vec![Seed::blank()], None, cx);
        options
    });
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| workspaces(cx).len()), 1);
    assert!(cx.read(about_window).is_none());

    // 1. Opening About creates a single non-workspace window and reuses it on repeat calls.
    cx.update(show_about_window);
    cx.run_until_parked();
    let first = cx.read(about_window).expect("About window must open");
    assert_eq!(cx.read(|cx| workspaces(cx).len()), 1);
    assert_eq!(cx.read(|cx| cx.windows().len()), 2);

    cx.update(show_about_window);
    cx.run_until_parked();
    let second = cx.read(about_window).expect("About window must stay open");
    assert_eq!(first.window_id(), second.window_id());
    assert_eq!(cx.read(|cx| cx.windows().len()), 2);

    // About window must not block update restart or alter single-window close detection.
    assert!(
        cx.read(can_restart),
        "open About window must not block can_restart"
    );
    assert_eq!(
        cx.read(|cx| ends_app(Scope::Window, cx)),
        !cfg!(target_os = "macos"),
        "open About window must not prevent last workspace window close from ending the app"
    );

    // 2. Verify content, Dialog role + name, Acknowledgements button, and Escape close.
    {
        let mut about_cx = gpui::VisualTestContext::from_window(first.into(), cx);
        about_cx.simulate_accessibility_activation();
        about_cx.update(|window, cx| window.draw(cx).clear(cx));
        for selector in [
            "about-window",
            "about-window-title",
            "about-window-version",
            "about-window-copyright",
            "about-window-acknowledgements",
            "about-window-close",
        ] {
            assert!(
                about_cx.debug_bounds(selector).is_some(),
                "About window must render {selector}"
            );
        }
        let unnamed = about_cx.update(|window, _| crate::ui::a11y_unnamed("about-window", window));
        assert!(
            unnamed.is_empty(),
            "About window unnamed a11y nodes: {unnamed:#?}"
        );
        let has_named_dialog = about_cx.update(|window, _| {
            crate::ui::a11y_nodes(window).values().any(|node| {
                node["aria"]["role"] == "Dialog" && node["aria"]["label"] == "About EVB Viewer"
            })
        });
        assert!(
            has_named_dialog,
            "About window root must expose Role::Dialog with name 'About EVB Viewer'"
        );

        // Open the credits themselves, with a way back to Start.
        let ack = about_cx
            .debug_bounds("about-window-acknowledgements")
            .unwrap();
        about_cx.simulate_click(ack.center(), gpui::Modifiers::none());
        about_cx.run_until_parked();
        let workspace = about_cx.read(|cx| workspaces(cx)[0]);
        assert!(about_cx.read(|cx| {
            workspace
                .read(cx)
                .unwrap()
                .active_viewer()
                .unwrap()
                .read(cx)
                .about_shown()
        }));

        // Escape closes the About window cleanly.
        about_cx.simulate_keystrokes("escape");
        about_cx.run_until_parked();
    }
    assert!(cx.read(about_window).is_none());
    assert_eq!(cx.read(|cx| cx.windows().len()), 1);

    let workspace = cx.read(|cx| workspaces(cx)[0]);
    {
        let mut view = gpui::VisualTestContext::from_window(workspace.window(), cx);
        view.update(|window, cx| window.draw(cx).clear(cx));
        let back = view
            .debug_bounds("settings-about-back")
            .expect("credits have Back");
        view.simulate_click(back.center(), gpui::Modifiers::none());
        view.run_until_parked();
        assert!(!view.read(|cx| {
            workspace
                .read(cx)
                .unwrap()
                .active_viewer()
                .unwrap()
                .read(cx)
                .is_settings_page()
        }));
    }

    // 3. Update restart closes the standalone About window.
    cx.update(show_about_window);
    cx.run_until_parked();
    assert!(cx.read(about_window).is_some());
    cx.update(finish_update_restart);
    cx.run_until_parked();
    assert!(
        cx.read(about_window).is_none(),
        "finish_update_restart must close the About window"
    );

    // 4. Closing the last workspace window on Windows/Linux closes About too (both when already
    //    open AND when an async open is still in flight).
    cx.update(show_about_window);
    cx.run_until_parked();
    assert!(cx.read(about_window).is_some());
    let ws = cx.read(|cx| workspaces(cx)[0]);
    cx.update(|cx| {
        let _ = ws.update(cx, |_, window, _| window.remove_window());
    });
    cx.run_until_parked();
    if cfg!(not(target_os = "macos")) {
        assert!(
            cx.read(about_window).is_none(),
            "closing the last workspace window on Windows/Linux must close About"
        );
        assert!(cx.read(|cx| cx.windows().is_empty()));

        // Async open race: opening About right as the last workspace closes must not leave
        // About alive with zero workspace windows.
        cx.update(|cx| {
            window::open(options.clone(), vec![Seed::blank()], None, cx);
        });
        cx.run_until_parked();
        let ws = cx.read(|cx| workspaces(cx)[0]);
        cx.update(|cx| {
            show_about_window(cx);
            let _ = ws.update(cx, |_, window, _| window.remove_window());
        });
        cx.run_until_parked();
        assert!(
            cx.read(about_window).is_none(),
            "in-flight About open must not survive closing the last workspace window"
        );
        assert!(cx.read(|cx| cx.windows().is_empty()));
    } else {
        // Windowless quit on macOS closes any open About window.
        assert!(cx.read(about_window).is_some());
        cx.update(quit);
        cx.run_until_parked();
        assert!(
            cx.read(about_window).is_none(),
            "windowless quit must close About window"
        );
        cx.update(|cx| {
            cx.global_mut::<Session>().quitting = None;
        });
    }

    // 5. Ctrl+Q while About window has focus initiates quit and closes all windows.
    cx.update(|cx| {
        window::open(options.clone(), vec![Seed::blank()], None, cx);
    });
    cx.run_until_parked();
    cx.update(show_about_window);
    cx.run_until_parked();
    let about_for_quit = cx.read(about_window).expect("About window must reopen");
    {
        let mut about_cx = gpui::VisualTestContext::from_window(about_for_quit.into(), cx);
        about_cx.update(|window, cx| window.draw(cx).clear(cx));
        about_cx.simulate_keystrokes("ctrl-q");
        about_cx.run_until_parked();
    }
    assert!(
        cx.read(about_window).is_none(),
        "Ctrl+Q in About window must close About window"
    );
    assert!(
        cx.read(|cx| workspaces(cx).is_empty()),
        "Ctrl+Q in About window must quit the workspace windows"
    );
}

#[gpui::test]
fn failed_copy_on_a_managed_board_blocks_automatic_save(cx: &mut gpui::TestAppContext) {
    use crate::shell::{
        catalog::Command,
        commands::{Action, Origin},
    };
    let root = crate::store::testing::scratch("board-copy-quit");
    let (shared, viewer) = open_unsaved_board(&root, cx);
    cx.update(|cx| use_profile(Some(root.clone()), cx));
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let view = &mut gpui::VisualTestContext::from_window(handle.window(), cx);
    view.update(|window, cx| {
        viewer.update(cx, |viewer, cx| {
            viewer.run_action(Action::Reader(Command::SaveAs), Origin::Menu, window, cx);
        })
    });
    view.run_until_parked();
    assert!(view.did_prompt_for_new_path());
    view.simulate_new_path_selection(|_| Some(root.join("invalid\0name.pdf")));
    view.run_until_parked();
    assert!(view.read(|cx| shared.read(cx).save_failed()));
    view.update(|_, cx| quit(cx));
    view.run_until_parked();
    assert_eq!(
        view.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    assert!(view.read(|cx| shared.read(cx).dirty()));
    view.simulate_keystrokes("enter");
    view.run_until_parked();
    delete_profile(&root, cx);
}

#[gpui::test]
fn save_failure_reaches_window_and_assistant_after_detach(cx: &mut gpui::TestAppContext) {
    let root = crate::store::testing::scratch("save-detach");
    let (shared, viewer) = open_unsaved_board(&root, cx);
    let handle = cx.read(|cx| workspaces(cx)[0]);
    let mut wait = handle
        .update(cx, |_, window, cx| {
            viewer.update(cx, |viewer, cx| {
                let wait = viewer.agent_save(&Default::default(), window, cx);
                assert!(shared.read(cx).saving);
                viewer.release(cx);
                wait
            })
        })
        .unwrap();
    cx.run_until_parked();
    let answer = cx.update(|cx| (wait.poll)(cx)).unwrap().unwrap_err();
    let notices = cx.read(|cx| handle.read(cx).unwrap().notice_texts_for_test());
    let name = cx.read(|cx| {
        shared
            .read(cx)
            .destination()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    });
    assert!(
        answer.contains("No document store") && notices.iter().any(|notice| notice.contains(&name)),
        "{answer}, {notices:?}"
    );
    delete_profile(&root, cx);
}

#[gpui::test]
fn failed_external_activation_brings_inactive_window_forward(cx: &mut gpui::TestAppContext) {
    use crate::{application::Activation, ui::toast::FAILURE_LIFETIME};

    let (root, handle, mut view) = window_of("activation-failed-open", &[], cx);
    cx.executor().allow_parking();
    view.deactivate_window();
    view.run_until_parked();
    assert!(!view.update(|window, _| window.is_window_active()));

    let bad = root.join("unsupported.txt");
    let mut seen = view.read(crate::application::probe_seq_for_test);
    gpui::TestAppContext::update(&view, |cx| {
        crate::application::present_for_test(cx);
        assert!(crate::application::handle_activation(
            Activation::Open(vec![bad]),
            cx,
        ));
    });
    wait_for_open(&mut view, &mut seen);

    assert!(
        view.update(|window, _| window.is_window_active()),
        "the window showing the open failure must come forward"
    );
    let toasts = cx.read(|cx| handle.read(cx).unwrap().toasts());
    let toast_id = cx.read(|cx| {
        let host = toasts.read(cx);
        assert_eq!(host.dismissible_count(), 1);
        let id = host.ids()[0].clone();
        assert_eq!(host.remaining(&id), Some(FAILURE_LIFETIME));
        id
    });
    // The failure notice remains visible for its full lifetime once the window comes forward.
    view.background_executor
        .advance_clock(FAILURE_LIFETIME - std::time::Duration::from_secs(1));
    view.run_until_parked();
    assert!(cx.read(|cx| toasts.read(cx).contains(&toast_id)));
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn oversized_external_activation_brings_inactive_window_forward(cx: &mut gpui::TestAppContext) {
    use crate::{application::Activation, ui::toast::FAILURE_LIFETIME};

    let (root, handle, mut view) = window_of("activation-over-limit", &[], cx);
    let expected = |attempted: usize, cx: &App| {
        cx.global::<Settings>()
            .active
            .strings
            .count("errors.file.openLimit", attempted)
            .replace("{limit}", "256")
    };

    // Forwarded second-instance OverLimit activation.
    view.deactivate_window();
    view.run_until_parked();
    assert!(!view.update(|window, _| window.is_window_active()));
    gpui::TestAppContext::update(&view, |cx| {
        assert!(crate::application::handle_activation(
            Activation::OverLimit { attempted: 300 },
            cx,
        ));
    });
    view.run_until_parked();
    assert!(
        view.update(|window, _| window.is_window_active()),
        "the window showing the over-limit notice must come forward"
    );
    let toasts = cx.read(|cx| handle.read(cx).unwrap().toasts());
    let toast_id = cx.read(|cx| {
        assert_eq!(handle.read(cx).unwrap().notice_texts(), [expected(300, cx)]);
        let host = toasts.read(cx);
        let id = host.ids()[0].clone();
        assert_eq!(host.remaining(&id), Some(FAILURE_LIFETIME));
        id
    });
    view.background_executor
        .advance_clock(FAILURE_LIFETIME - std::time::Duration::from_secs(1));
    view.run_until_parked();
    assert!(cx.read(|cx| toasts.read(cx).contains(&toast_id)));

    // Direct open batch and Combine batch over the 256-file cap also bring the window forward.
    let paths: Vec<_> = (0..257)
        .map(|i| root.join(format!("batch-{i}.pdf")))
        .collect();
    for event in [
        Activation::Open(paths.clone()),
        Activation::Combine { combine: paths },
    ] {
        handle
            .update(&mut view, |workspace, _, cx| {
                workspace.dismiss_notice(0, cx)
            })
            .unwrap();
        view.deactivate_window();
        view.run_until_parked();
        assert!(!view.update(|window, _| window.is_window_active()));
        gpui::TestAppContext::update(&view, |cx| {
            assert!(crate::application::handle_activation(event, cx));
        });
        view.run_until_parked();
        assert!(view.update(|window, _| window.is_window_active()));
        cx.read(|cx| {
            assert_eq!(handle.read(cx).unwrap().notice_texts(), [expected(257, cx)]);
        });
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn external_activation_of_open_file_raises_only_its_window(cx: &mut gpui::TestAppContext) {
    use crate::application::Activation;
    use std::{cell::Cell, rc::Rc};

    let (root, window_a, mut view_a) = window_of("activation-two-windows", &["a.pdf"], cx);
    cx.executor().allow_parking();
    let a_pdf = root.join("a.pdf");

    // Open a second window and make it the last front window before switching away from the app.
    gpui::TestAppContext::update(&view_a, |cx| {
        let options = cx.global::<Session>().options.clone();
        window::open(options, vec![Seed::blank()], None, cx);
    });
    view_a.run_until_parked();
    let window_b = cx.read(|cx| {
        workspaces(cx)
            .into_iter()
            .find(|handle| *handle != window_a)
            .expect("second window")
    });
    let mut view_b = gpui::VisualTestContext::from_window(window_b.window(), cx);
    view_b.update(|window, _| window.activate_window());
    view_b.run_until_parked();
    let b_activations = Rc::new(Cell::new(0usize));
    window_b
        .update(&mut view_b, |_, window, cx| {
            let count = b_activations.clone();
            cx.observe_window_activation(window, move |_, window, _| {
                if window.is_window_active() {
                    count.set(count.get() + 1);
                }
            })
            .detach();
        })
        .unwrap();

    // Leave both windows inactive while window B remains the remembered front window.
    view_b.deactivate_window();
    view_b.run_until_parked();
    b_activations.set(0);
    assert_eq!(cx.read(front), Some(window_b));
    assert!(!view_a.update(|window, _| window.is_window_active()));
    assert!(!view_b.update(|window, _| window.is_window_active()));

    let mut seen = view_a.read(crate::application::probe_seq_for_test);
    gpui::TestAppContext::update(&view_a, |cx| {
        crate::application::present_for_test(cx);
        assert!(crate::application::handle_activation(
            Activation::Open(vec![a_pdf]),
            cx,
        ));
    });
    wait_for_open(&mut view_a, &mut seen);

    assert!(
        view_a.update(|window, _| window.is_window_active()),
        "the window that already holds a.pdf must come forward"
    );
    assert!(!view_b.update(|window, _| window.is_window_active()));
    assert_eq!(
        b_activations.get(),
        0,
        "the other front window must never activate when opening a file already in window A"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn external_open_failure_in_inactive_window_waits_for_activation_to_expire(
    cx: &mut gpui::TestAppContext,
) {
    use crate::ui::toast::FAILURE_LIFETIME;

    let (root, handle, mut view) = window_of("activation-inactive-toast", &[], cx);
    view.deactivate_window();
    view.run_until_parked();
    assert!(!view.update(|window, _| window.is_window_active()));

    // Simulate a compositor refusing focus: the window stays inactive while the external open
    // failure and an ordinary non-external error notice are posted to it.
    let bad = root.join("unsupported.txt");
    handle
        .update(&mut view, |workspace, _, cx| {
            workspace.open_error_with_reason(
                "errors.file.unsupportedFileType",
                Some(bad.clone()),
                None,
                None,
                true,
                cx,
            );
            workspace.add_error_notice("background notice".into(), None, cx);
        })
        .unwrap();
    view.run_until_parked();

    let toasts = cx.read(|cx| handle.read(cx).unwrap().toasts());
    let (external_id, regular_id) = cx.read(|cx| {
        let host = toasts.read(cx);
        let ids = host.ids();
        assert_eq!(ids.len(), 2);
        let external = ids
            .iter()
            .find(|id| id.starts_with("open-failure-"))
            .unwrap()
            .clone();
        let regular = ids
            .iter()
            .find(|id| id.starts_with("window-notice-"))
            .unwrap()
            .clone();
        (external, regular)
    });

    // Past the normal failure lifetime in an inactive window: the regular notice expires, while
    // the external open failure stays paused at its full lifetime.
    view.background_executor
        .advance_clock(FAILURE_LIFETIME + std::time::Duration::from_secs(2));
    view.run_until_parked();
    cx.read(|cx| {
        let host = toasts.read(cx);
        assert!(
            !host.contains(&regular_id),
            "ordinary notices must not pause while the window is inactive"
        );
        assert!(
            host.contains(&external_id),
            "external open failure notice must stay until its window has been active"
        );
        assert_eq!(host.remaining(&external_id), Some(FAILURE_LIFETIME));
    });

    // Once the user activates the window, the external open failure counts down its full time.
    view.update(|window, _| window.activate_window());
    view.run_until_parked();
    view.background_executor
        .advance_clock(FAILURE_LIFETIME - std::time::Duration::from_secs(1));
    view.run_until_parked();
    assert!(cx.read(|cx| toasts.read(cx).contains(&external_id)));

    view.background_executor
        .advance_clock(std::time::Duration::from_secs(2));
    view.run_until_parked();
    assert!(
        !cx.read(|cx| toasts.read(cx).contains(&external_id)),
        "external open failure notice must expire after its window has been active for its full time"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn mcp_commands_do_not_bring_inactive_window_forward(cx: &mut gpui::TestAppContext) {
    use crate::assistant::{
        bridge::{Bridge, Job},
        http::Cancel,
        scope::Turn,
        workspace::{Command, Workspace as _},
    };
    use futures::channel::mpsc::unbounded;

    let (root, handle, mut view) = window_of("mcp-stays-background", &["a.pdf", "b.pdf"], cx);
    cx.executor().allow_parking();
    let first_tab = cx.read(|cx| handle.read(cx).unwrap().agent_tabs().0.cloned().unwrap());
    let second_tab = cx.read(|cx| {
        handle
            .read(cx)
            .unwrap()
            .agent_tabs()
            .1
            .into_iter()
            .find(|(id, ..)| **id != first_tab)
            .unwrap()
            .0
            .clone()
    });
    view.deactivate_window();
    view.run_until_parked();
    assert!(!view.update(|window, _| window.is_window_active()));

    let run_mcp = |view: &mut gpui::VisualTestContext, command: Command| {
        let (send, jobs) = unbounded::<Job>();
        let command = std::thread::spawn(move || {
            Bridge::new(send).run(None, command, None, &Turn::default(), &Cancel::default())
        });
        // The command owns the only sender, so completion closes this stream.
        for job in futures::executor::block_on_stream(jobs) {
            gpui::TestAppContext::update(view, job);
            view.run_until_parked();
        }
        command.join().unwrap()
    };

    run_mcp(
        &mut view,
        Command::ActivateTab {
            tab_id: second_tab.clone(),
        },
    )
    .expect("MCP ActivateTab should succeed");
    assert!(!view.update(|window, _| window.is_window_active()));
    assert_eq!(
        cx.read(|cx| handle.read(cx).unwrap().agent_tabs().0.cloned()),
        Some(second_tab)
    );

    // An external MCP UI action targeting the other tab switches tabs and opens its panel
    // without taking OS focus from an inactive window.
    run_mcp(
        &mut view,
        Command::Action {
            tab_id: Some(first_tab.clone()),
            id: "ui.open_sidebar_tab".into(),
            input: json!({"tab": "bookmarks"}),
            dry_run: false,
            scoped: false,
            edits: false,
        },
    )
    .expect("MCP ui.open_sidebar_tab should succeed");
    assert_eq!(
        cx.read(|cx| handle.read(cx).unwrap().agent_tabs().0.cloned()),
        Some(first_tab)
    );
    assert!(
        !view.update(|window, _| window.is_window_active()),
        "External MCP must never take focus from an inactive window"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn viewed_picture_fifty_clean_closes_and_a_crash_leave_no_recovery_or_notice() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let checkpoints = Checkpoints::new(store.clone());
    let pdf = root.path().join("converted.pdf");
    for i in 0..=50 {
        std::fs::write(&pdf, crate::whiteboard::build_blank_pdf(1)).unwrap();
        let picture = root.path().join(format!("{i}.png"));
        std::fs::write(&picture, b"picture").unwrap();
        let edits = PilotEdit::viewed_picture(&store, &picture, &pdf).unwrap();
        let dir = edits.working().unwrap().path.parent().unwrap().to_owned();
        assert!(dir.exists());
        assert!(crate::store::signed::read(store.root(), &edits.directory_id().unwrap()).is_none());
        if i < 50 {
            assert!(edits.retire(false).unwrap().is_empty());
        } else {
            drop(edits);
            let restored = claim(&checkpoints).unwrap();
            assert!(restored.recovered.is_empty());
            assert!(restored.kept_originals.is_empty());
            assert_eq!(restored.claim.documents(), 0);
        }
        assert!(!dir.exists(), "picture {i}");
        assert_eq!(std::fs::read(picture).unwrap(), b"picture");
    }
}

#[gpui::test]
fn viewed_picture_dropped_restore_leaves_the_bounded_queue(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scan.tiff");
    let mut lanes = files::testing::Guard::new(2, Duration::from_secs(60));
    let pending = cx.update(|cx| {
        test_session(cx);
        cx.global_mut::<Session>().store = Some(Store::open(dir.path()).unwrap());
        lanes.hold(path.clone());
        convert_image(
            path,
            None,
            false,
            Some(Box::new(|made, _| {
                assert!(matches!(made, Err(None)));
            })),
            cx,
        )
    });
    let first = Rc::new(PictureGroup::default());
    assert!(first.work.borrow().set(pending).is_ok());
    let second = first.clone();
    assert_eq!(lanes.waiting_count(), 1);
    drop(first);
    assert_eq!(lanes.waiting_count(), 1, "the linked view still waits");
    drop(second);
    assert_eq!(lanes.waiting_count(), 0);
    lanes.release();
}

#[gpui::test]
fn finished_result_discard_removes_only_the_selected_scan(cx: &mut gpui::TestAppContext) {
    use crate::jobs::checkpoint::waiting::WAITING;
    use std::fs;
    let (root, handle, _visual) = window_of("finished-scan-actions", &["source.pdf"], cx);
    let slots = root.join("finished-v1").join("engine-checkpoints");
    let slot = |key: &str| slots.join(key.repeat(64));
    for key in ["a", "b"] {
        let dir = slot(key);
        fs::create_dir_all(dir.join("job")).unwrap();
        fs::write(dir.join("job/output"), b"pdf").unwrap();
        fs::write(dir.join(WAITING),json!({"id":format!("finished-{key}"),"name":format!("{key}.pdf"),"kind":"scan-convert"}).to_string()).unwrap();
    }
    cx.update(|cx| {
        use_profile(Some(root.clone()), cx);
        cx.global_mut::<Session>().store = Some(Store::open(&root.join("store")).unwrap());
        finished::refresh(cx);
    });
    cx.run_until_parked();
    let toast = |key: &str| format!("scan-{}", slot(key).display());
    let discard = cx.read(|cx| {
        let host = handle.read(cx).unwrap().toasts();
        let item = host.read(cx).item_for_test(&toast("a")).unwrap();
        assert_eq!(item.description.as_deref(), Some("a.pdf"));
        assert_eq!(item.actions.len(), 2);
        item.actions
            .iter()
            .find(|a| a.id.as_ref() == "externalDocuments.discardResult")
            .unwrap()
            .on_click
            .clone()
    });
    handle
        .window()
        .update(cx, |_, window, cx| discard(window, cx))
        .unwrap();
    cx.run_until_parked();
    assert!(!slot("a").exists());
    assert!(slot("b").join("job/output").is_file());
    cx.read(|cx| {
        let host = handle.read(cx).unwrap().toasts();
        assert!(!host.read(cx).contains(&toast("a")));
        assert!(host.read(cx).contains(&toast("b")));
    });
    fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn committed_scans_have_one_owner_before_save_or_discard(cx: &mut gpui::TestAppContext) {
    use crate::jobs::{Output, checkpoint::waiting::WAITING};
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = Store::open(&root.join("store")).unwrap();
    let bytes = crate::whiteboard::build_blank_pdf(1);
    for key in ["a", "b"] {
        let dir = root
            .join("finished-v1")
            .join("engine-checkpoints")
            .join(key.repeat(64));
        fs::create_dir_all(dir.join("job")).unwrap();
        let file = dir.join("job/output");
        fs::write(&file, &bytes).unwrap();
        let id = format!("finished-{key}");
        fs::write(
            dir.join(WAITING),
            json!({"id":id,"kind":"scan-convert","name":format!("{key}.pdf")}).to_string(),
        )
        .unwrap();
        // Leave exactly the two durable halves of a crash after the store commit.
        drop(
            PilotEdit::generated_as(&store, root.join(format!("{key}.pdf")), &file, Some(id))
                .unwrap(),
        );
    }
    let options = cx.update(|cx| {
        let options = test_session(cx);
        install(
            Some(root.to_owned()),
            Some(store.clone()),
            Recent::load(None, false).unwrap(),
            options.clone(),
            (900., 672.),
            cx,
        );
        options
    });
    cx.spawn(async move |mut cx| start(options, None, &mut cx).await)
        .detach();
    cx.run_until_parked();
    let docs = cx.read(|cx| {
        documents(cx)
            .filter(|doc| {
                doc.read(cx)
                    .directory()
                    .is_some_and(|id| id.starts_with("finished-"))
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(docs.len(), 2);
    let saved = root.join("saved.pdf");
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    for (i, doc) in docs.into_iter().enumerate() {
        doc.update(cx, |doc, cx| {
            let edits = doc.edits.as_mut().unwrap();
            if i == 0 {
                edits.save(Some(&saved), "", &[page]).unwrap();
            }
            doc.detach(i == 1, cx);
        });
    }
    assert_eq!(fs::read(saved).unwrap(), bytes);
    let restarted = Store::open(&root.join("store")).unwrap();
    assert!(
        Output::recover(root, &restarted).is_empty(),
        "closed scans came back"
    );
    assert!(restarted.document_ids().unwrap().is_empty());
}

#[gpui::test]
fn stopped_scan_retries_damaged_receipt_and_opens_after_parent_flush_failure(
    cx: &mut gpui::TestAppContext,
) {
    use crate::{jobs::checkpoint::waiting::WAITING, scan::review::RunEnd, store::drill::testing};
    use std::fs;
    let (root, handle, _visual) = window_of("retry-scan-receipt", &["source.pdf"], cx);
    let store = Store::open(&root.join("store")).unwrap();
    let dir = root
        .join("finished-v1")
        .join("engine-checkpoints")
        .join("c".repeat(64));
    let file = dir.join("job/output");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, crate::whiteboard::build_blank_pdf(1)).unwrap();
    fs::write(dir.join(WAITING), b"{").unwrap();
    testing::on("generated-parent", || {
        Err(std::io::ErrorKind::StorageFull.into())
    });
    let result = PilotEdit::generated_as(
        &store,
        root.join("ready.pdf"),
        &file,
        Some("finished-retry".into()),
    );
    testing::clear();
    assert!(result.is_err());
    cx.update(|cx| {
        use_profile(Some(root.clone()), cx);
        cx.global_mut::<Session>().store = Some(store);
        let source = handle
            .read(cx)
            .unwrap()
            .active_viewer()
            .unwrap()
            .read(cx)
            .owner()
            .unwrap()
            .clone();
        source.update(cx, |doc, cx| {
            let serial = doc.scan.begin_run(vec![1], doc.scan.options.clone()).serial;
            doc.end_scan_run(
                serial,
                doc.generation,
                Err(RunEnd::Stopped),
                false,
                gpui::WeakEntity::new_invalid(),
                cx,
            );
        });
    });
    cx.run_until_parked();
    let toast = format!("scan-{}", dir.display());
    let retry = cx.read(|cx| {
        let host = handle.read(cx).unwrap().toasts();
        let item = host.read(cx).item_for_test(&toast).unwrap();
        assert!(item.dismissible);
        assert!(
            item.details
                .as_deref()
                .unwrap()
                .contains(dir.to_str().unwrap())
        );
        assert_eq!(item.actions.len(), 1);
        assert_eq!(item.actions[0].id.as_ref(), "retry");
        item.actions[0].on_click.clone()
    });
    assert!(file.exists());
    fs::write(
        dir.join(WAITING),
        json!({"id":"finished-retry","kind":"scan-convert","name":"ready.pdf","partial":true,
            "content":crate::store::witness::content_of_path(&file,file.metadata().unwrap().len()).unwrap(),
            "summary":crate::scan::job::Summary { input_pages: 2, output_pages: 1,
                accessibility_tags_removed: Some(true),
                annotations_outside_crop: Some(crate::scan::job::Omission { count: 1, pages: vec![2] }),
                ..Default::default()
            }}).to_string(),
    )
    .unwrap();
    handle
        .window()
        .update(cx, |_, window, cx| retry(window, cx))
        .unwrap();
    cx.run_until_parked();
    let open = cx.read(|cx| {
        let host = handle.read(cx).unwrap().toasts();
        host.read(cx).item_for_test(&toast).unwrap().actions[0]
            .on_click
            .clone()
    });
    handle
        .window()
        .update(cx, |_, window, cx| open(window, cx))
        .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let workspace = handle.read(cx).unwrap();
        assert!(!workspace.toasts().read(cx).contains(&toast));
        assert_eq!(
            workspace
                .active_viewer()
                .unwrap()
                .read(cx)
                .owner()
                .unwrap()
                .read(cx)
                .directory()
                .as_deref(),
            Some("finished-retry")
        );
        let viewer = workspace.active_viewer().unwrap();
        let summary = viewer
            .read(cx)
            .collect_toasts("scan", viewer, cx)
            .into_iter()
            .find(|item| item.title.as_ref() == "Selected pages cleaned")
            .unwrap();
        assert_eq!(summary.tone, ui::ToastTone::Warning);
        assert_eq!(summary.lifetime, ui::ToastLifetime::Persistent);
        let text = summary.description.as_deref().unwrap();
        assert!(text.contains("Accessibility tags were removed"), "{text}");
        assert!(text.contains("outside the cropped output: 2"), "{text}");
    });
    fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn finished_scan_reserves_the_adoption_while_the_payload_is_offline(cx: &mut gpui::TestAppContext) {
    recover_waiting_scan("offline-scan", false, cx);
}

#[gpui::test]
fn finished_scan_discard_reopens_the_edited_adoption(cx: &mut gpui::TestAppContext) {
    recover_waiting_scan("edited-scan", true, cx);
}

#[gpui::test]
fn finished_scan_recovers_edits_without_the_waiting_pdf(cx: &mut gpui::TestAppContext) {
    recover_waiting_scan("missing-scan", false, cx);
}

#[gpui::test]
fn finished_scan_recovers_edits_and_keeps_an_unreadable_waiting_pdf(cx: &mut gpui::TestAppContext) {
    recover_waiting_scan("unreadable-scan", false, cx);
}

#[test]
fn consumed_scan_without_a_payload_is_not_offered() {
    use crate::jobs::{Output, checkpoint::waiting::WAITING};
    use std::fs;
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(&root.path().join("store")).unwrap();
    let dir = root
        .path()
        .join("finished-v1")
        .join("engine-checkpoints")
        .join("d".repeat(64));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(WAITING), br#"{"id":"finished-done"}"#).unwrap();
    fs::create_dir_all(store.root()).unwrap();
    fs::write(store.root().join(".finished-done"), b"consumed").unwrap();
    assert!(Output::recover(root.path(), &store).is_empty());
    assert!(!dir.join(WAITING).exists());
}

fn recover_waiting_scan(scratch: &str, discard: bool, cx: &mut gpui::TestAppContext) {
    use crate::{
        jobs::{Output, checkpoint::waiting::WAITING},
        store::directory::{Change, Mutation},
    };
    use std::fs;
    let (root, handle, _visual) = window_of(scratch, &["source.pdf"], cx);
    let store = Store::open(&root.join("store")).unwrap();
    let dir = root
        .join("finished-v1")
        .join("engine-checkpoints")
        .join("a".repeat(64));
    let file = dir.join("job/output");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut bytes = crate::whiteboard::build_blank_pdf(1);
    fs::write(&file, &bytes).unwrap();
    let original = bytes.clone();
    let id = "finished-made";
    let unreadable = scratch == "unreadable-scan";
    let hash = crate::store::witness::content_of_path(&file, bytes.len() as u64).unwrap();
    fs::write(
        dir.join(WAITING),
        json!({"id":id,"content":hash,"kind":"scan-convert","name":"made.pdf"}).to_string(),
    )
    .unwrap();
    let mut doc = DocumentDirectory::generated(&store, "made.pdf", Some(id.into()), &file).unwrap();
    if scratch != "offline-scan" {
        let edit = b"\n% second revision\n%%EOF\n";
        doc.mutate(Some(1), Mutation::new(Change::Append(edit)))
            .unwrap();
        assert_eq!(doc.state().current.unwrap().id, 2);
        bytes.extend_from_slice(edit);
    }
    drop(doc);
    if !discard {
        if unreadable {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
            }
            // Privileged test runners and Windows may still read the file.
            if fs::File::open(&file).is_ok() {
                fs::rename(&file, root.join("kept")).unwrap();
                fs::create_dir(&file).unwrap();
                fs::rename(root.join("kept"), file.join("bytes")).unwrap();
            }
        } else {
            fs::rename(dir.join("job"), root.join("offline")).unwrap();
        }
        let mut waiting = Waiting::default();
        assert_eq!(finished::reserve(&root, &store, &mut waiting).len(), 1);
        let restore = claim_with(&Checkpoints::new(store.clone()), &waiting).unwrap();
        assert!(restore.recovered.is_empty());
        if scratch == "offline-scan" {
            fs::rename(root.join("offline"), dir.join("job")).unwrap();
        }
    }
    cx.update(|cx| {
        use_profile(Some(root.clone()), cx);
        cx.global_mut::<Session>().store = Some(store.clone());
        finished::refresh(cx);
    });
    cx.run_until_parked();
    let toast = format!("scan-{}", dir.display());
    let choose = cx.read(|cx| {
        let host = handle.read(cx).unwrap().toasts();
        let item = host.read(cx).item_for_test(&toast).unwrap();
        let action = if discard {
            "externalDocuments.discardResult"
        } else {
            "scanCleanup.activity.step.open"
        };
        item.actions
            .iter()
            .find(|a| a.id.as_ref() == action)
            .unwrap()
            .on_click
            .clone()
    });
    handle
        .window()
        .update(cx, |_, window, cx| choose(window, cx))
        .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let mut found = documents(cx).filter(|d| d.read(cx).directory().as_deref() == Some(id));
        assert_eq!(
            fs::read(found.next().unwrap().read(cx).view_path()).unwrap(),
            bytes
        );
        assert!(found.next().is_none());
        let host = handle.read(cx).unwrap().toasts();
        if unreadable {
            let item = host.read(cx).item_for_test(&toast).unwrap();
            assert!(item.details.as_deref().unwrap().contains("kept"));
            let kept = if file.is_dir() {
                file.join("bytes")
            } else {
                file.clone()
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&kept, fs::Permissions::from_mode(0o600)).unwrap();
            }
            assert_eq!(fs::read(kept).unwrap(), original);
        } else {
            assert!(!host.read(cx).contains(&toast));
        }
    });
    assert_eq!(
        Output::recover(&root, &store).len(),
        usize::from(unreadable)
    );
    delete_profile(&root, cx);
}

#[gpui::test]
fn assistant_pending_and_queued_sends_follow_moved_tab_and_refuse_closed_tab(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    use crate::assistant::{
        chat::{DocumentTab, Key, Outgoing},
        panel,
        providers::{
            Driver, Instance,
            account::{Auth, Status as AccountStatus},
        },
        runtime::{self, Assistant, Catalog, DraftSnapshot, PendingSend},
        workspace::Guard,
    };
    use crate::shell::settings::PreferenceEdit;
    use gpui::EntityInputHandler;

    let root = crate::store::testing::scratch("b4-live-target");
    let (handle, tabs) = three_tabs(&root, cx);
    let win1_id = handle.window_id().as_u64();

    let mut codex = Instance::slot(Driver::Codex, "test-codex");
    codex.binary_path = Some(root.join("missing-codex-cli"));
    codex.customized = true;

    let (owner, guard1, shared1) = handle
        .update(cx, |workspace, window, cx| {
            Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
            runtime::install_with(Some(root.clone()), true, Vec::new(), cx);
            let (_, all_tabs) = workspace.agent_tabs();
            let viewer = all_tabs
                .into_iter()
                .find(|(id, _, _, _)| id.as_str() == tabs[1])
                .map(|(_, _, _, v)| v.clone())
                .expect("tab[1] viewer");
            let path = viewer.read(cx).agent_tab(cx).path.expect("tab[1] path");
            let shared = viewer.read(cx).shared().cloned().expect("shared document");
            shared.update(cx, |doc, _| {
                if doc.edits.is_none() {
                    doc.edits = Some(PilotEdit::new(path, None));
                }
            });
            let state = viewer.read(cx).agent_tab(cx);
            let owner = DocumentTab {
                tab: tabs[1].clone(),
                document: state.instance,
            };
            let guard = Guard {
                tab_id: owner.tab.clone(),
                instance: state.instance,
                content: state.content,
            };
            panel::toggle(Some(tabs[1].clone()), Some(viewer.clone()), window, cx);
            let assistant = cx.global_mut::<Assistant>();
            assistant.instances = Some(vec![codex.clone()]);
            assistant.selected = Some("test-codex".into());
            assistant
                .catalogs
                .insert("test-codex".into(), Catalog::Checking);
            let panel = assistant.panels.get_mut(&owner).expect("panel opened");
            let field = panel.field.clone();
            field.update(cx, |f, cx| {
                f.replace_text_in_range(None, "check moved tab", window, cx);
            });
            cx.global_mut::<Assistant>()
                .panels
                .get_mut(&owner)
                .unwrap()
                .pending_send = Some(PendingSend {
                instance: Some("test-codex".into()),
                guard: guard.clone(),
                window_id: win1_id,
                outgoing: Outgoing {
                    shown: "check moved tab".into(),
                    text: "check moved tab".into(),
                    ..Outgoing::default()
                },
                draft: Some(DraftSnapshot("check moved tab".into(), Vec::new())),
            });
            (owner, guard, shared)
        })
        .unwrap();

    // Change the document's page order before moving the tab: content revision advances,
    // but PendingSend and queued steers must keep the content guard captured at submission.
    cx.update(|cx| {
        shared1.update(cx, |doc, _| {
            doc.edits.as_mut().unwrap().apply_pages_for_test(
                crate::history::pages::PageMap::reorder(&[1, 0]).unwrap(),
                Vec::new(),
            );
        });
    });

    // Move tabs[1] to a new Window 2, then close Window 1 so win1_id is dead.
    handle
        .update(cx, |w, window, cx| w.tab_menu(&tabs[1], None, window, cx))
        .unwrap();
    cx.simulate_keystrokes(handle.window(), "up enter");
    cx.run_until_parked();
    let destination = cx
        .read(workspaces)
        .into_iter()
        .find(|w| *w != handle)
        .expect("tab moved to second window");
    let win2_id = destination.window_id().as_u64();
    assert_ne!(win1_id, win2_id);
    let live_content_after_reorder = destination
        .update(cx, |w, _, cx| {
            w.agent_tabs()
                .1
                .into_iter()
                .find(|(id, _, _, _)| id.as_str() == tabs[1])
                .map(|(_, _, _, v)| v.read(cx).agent_tab(cx).content)
                .expect("moved tab in Window 2")
        })
        .unwrap();
    assert_ne!(
        live_content_after_reorder, guard1.content,
        "page reorder must advance the live content revision"
    );
    handle
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();

    let key = Key {
        instance: "test-codex".into(),
        owner: owner.clone(),
    };
    let ready_status = AccountStatus {
        version: None,
        auth: Auth::SignedIn(None),
        email: None,
        program: None,
        home: None,
        checked: std::time::Instant::now(),
    };

    // 1) PendingSend created in Window 1 must dispatch once to live Window 2 with the old guard.
    cx.update(|cx| {
        runtime::finish_probe(
            "test-codex",
            ready_status.clone(),
            Catalog::Ready(Vec::new()),
            cx,
        );
        let chats = runtime::chats(cx).expect("chats");
        let conv = chats.get(&key).expect("conversation created");
        assert_eq!(conv.dispatch_count, 1, "PendingSend must dispatch once");
        assert_eq!(
            conv.last_dispatched_window,
            Some(win2_id),
            "PendingSend must rebind live Window 2 instead of closed Window 1"
        );
        assert_eq!(
            conv.last_dispatched_guard,
            Some(guard1.clone()),
            "PendingSend must preserve the content guard captured at submission"
        );
    });
    cx.run_until_parked();

    // 2) Queued steer carrying stale win1_id and old guard after another page reorder:
    //    sent once, to live Window 2, preserving the old content guard.
    cx.update(|cx| {
        shared1.update(cx, |doc, _| {
            doc.edits.as_mut().unwrap().apply_pages_for_test(
                crate::history::pages::PageMap::reorder(&[1, 0]).unwrap(),
                Vec::new(),
            );
        });
        let chats = runtime::chats(cx).expect("chats");
        let conv = chats.open_for_test(&key, Driver::Codex);
        conv.last_dispatched_window = None;
        conv.last_dispatched_guard = None;
        conv.dispatch_count = 0;
        chats.queue_followup_for_test(
            &key,
            codex.clone(),
            win1_id,
            guard1.clone(),
            "steer",
            Vec::new(),
        );
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let conv = cx
            .global::<Assistant>()
            .chats
            .as_ref()
            .unwrap()
            .get(&key)
            .unwrap();
        assert_eq!(conv.dispatch_count, 1, "queued steer must dispatch once");
        assert_eq!(
            conv.last_dispatched_window,
            Some(win2_id),
            "queued steer must dispatch on live Window 2, not stale Window 1"
        );
        assert_eq!(
            conv.last_dispatched_guard,
            Some(guard1.clone()),
            "queued steer must keep the old content guard, not adopt the reordered revision"
        );
    });

    // 3a) Closing the tab refuses PendingSend if probe finishes before retirement, preserving draft.
    let saved_panel = destination
        .update(cx, |w, window, cx| {
            let field = cx.global::<Assistant>().panels[&owner].field.clone();
            field.update(cx, |f, cx| {
                f.replace_text_in_range(None, "keep my draft", window, cx);
            });
            let assistant = cx.global_mut::<Assistant>();
            assistant
                .catalogs
                .insert("test-codex".into(), Catalog::Checking);
            let mut panel = assistant.panels.remove(&owner).unwrap();
            panel.error = None;
            panel.pending_send = Some(PendingSend {
                instance: Some("test-codex".into()),
                guard: guard1.clone(),
                window_id: win2_id,
                outgoing: Outgoing {
                    shown: "keep my draft".into(),
                    text: "keep my draft".into(),
                    ..Outgoing::default()
                },
                draft: Some(DraftSnapshot("keep my draft".into(), Vec::new())),
            });
            shared1.update(cx, |doc, _| doc.edits = None);
            w.close_tab(&tabs[1], window, cx);
            assert!(
                w.agent_tabs()
                    .1
                    .iter()
                    .all(|(id, _, _, _)| id.as_str() != tabs[1]),
                "tab[1] must close before testing closed-tab refusals"
            );
            panel
        })
        .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let assistant = cx.global_mut::<Assistant>();
        assistant.panels.insert(owner.clone(), saved_panel);
        let chats = assistant.chats.as_mut().unwrap();
        let conv = chats.open_for_test(&key, Driver::Codex);
        conv.last_dispatched_window = None;
        conv.dispatch_count = 0;
        runtime::finish_probe(
            "test-codex",
            ready_status.clone(),
            Catalog::Ready(Vec::new()),
            cx,
        );
    });
    cx.read(|cx| {
        let assistant = cx.global::<Assistant>();
        let conv = assistant.chats.as_ref().unwrap().get(&key).unwrap();
        assert_eq!(
            conv.last_dispatched_window, None,
            "closed tab must not dispatch PendingSend"
        );
        assert_eq!(conv.dispatch_count, 0);
        let panel = &assistant.panels[&owner];
        assert_eq!(panel.field.read(cx).text(), "keep my draft");
        let err = panel
            .error
            .as_deref()
            .expect("panel.error set on closed tab");
        assert!(
            err.contains("Open a document tab"),
            "expected localized noDocumentTab notice, got: {err}"
        );
    });

    // 3b) Queued steer for the closed tab is refused with noDocumentTab notice,
    //     preserving its user lines and attachment names in the transcript as Stop does.
    cx.update(|cx| {
        let assistant = cx.global_mut::<Assistant>();
        assistant.panels.get_mut(&owner).unwrap().error = None;
        let chats = assistant.chats.as_mut().unwrap();
        let conv = chats.open_for_test(&key, Driver::Codex);
        conv.last_dispatched_window = None;
        conv.dispatch_count = 0;
        chats.queue_followup_for_test(
            &key,
            codex,
            win2_id,
            guard1,
            "steer after close",
            vec!["shot.png".into()],
        );
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let assistant = cx.global::<Assistant>();
        let conv = assistant.chats.as_ref().unwrap().get(&key).unwrap();
        assert_eq!(
            conv.last_dispatched_window, None,
            "closed tab must not dispatch queued steer"
        );
        assert_eq!(conv.dispatch_count, 0);
        let len = conv.messages.len();
        assert!(len >= 2, "expected preserved user line and notice");
        let preserved = &conv.messages[len - 2];
        assert_eq!(preserved.role, crate::assistant::chat::Role::User);
        assert_eq!(preserved.text, "steer after close");
        assert_eq!(preserved.images, vec!["shot.png".to_owned()]);
        assert!(
            matches!(
                conv.messages[len - 1].notice,
                Some(crate::assistant::chat::Notice::Localized {
                    key: "dialogs.agentAssistant.noDocumentTab",
                    ..
                })
            ),
            "queued steer for closed tab must record noDocumentTab notice after user line"
        );
        assert!(
            assistant.panels[&owner]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("Open a document tab")),
            "queued steer for closed tab must set panel.error"
        );
    });

    cx.update(runtime::shutdown);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn edited_picture_close_prompt_save_opens_save_dialog_and_keeps_tab_on_cancel(
    cx: &mut gpui::TestAppContext,
) {
    use crate::history::pages::PageMap;
    use crate::pilot_edit::PilotEdit;

    let root = crate::store::testing::scratch("picture-close-prompt-save");
    let root = crate::store::fsio::resolve_destination(&root).unwrap();
    let store = Store::open(&root.join("store")).unwrap();
    let tiff = b"II*\x00tiff-picture-bytes";
    let picture = root.join("scan.tiff");
    std::fs::write(&picture, tiff).unwrap();
    let blank = crate::whiteboard::build_blank_pdf(1);
    let converted = root.join("converted.pdf");
    std::fs::write(&converted, &blank).unwrap();

    let mut edits = PilotEdit::viewed_picture(&store, &picture, &converted).unwrap();
    let working = edits.working().unwrap().path.clone();
    let revision = crate::engine::file_revision(&working).unwrap();
    edits.import(Vec::new(), &revision).unwrap();
    edits.apply_pages_for_test(PageMap::touch(1, &[0]).unwrap(), Vec::new());
    let name = root.join("scan.pdf");

    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let shared = cx.update(|cx| {
        let options = test_session(cx);
        cx.global_mut::<Settings>().active.optimize_pdf_on_save_as = false;
        cx.global_mut::<Session>().profile = Some(root.clone());
        let doc = document::recovered(name.clone(), edits, Default::default(), cx);
        let opened = cx.global::<Session>().readers.inert_pdf(working, page);
        let mut seed = Seed::opened(Ok(opened));
        seed.tab.shared = Some(doc.clone());
        window::open(options, vec![seed], None, cx);
        doc
    });
    cx.run_until_parked();
    let handle = cx.read(|cx| *workspaces(cx).last().unwrap());
    let (tab_id, viewer) = handle
        .update(cx, |w, _, _| {
            let tab = &w.agent_tabs().1[0];
            (tab.0.clone(), tab.3.clone())
        })
        .unwrap();

    // Closing an edited picture prompts; choosing Save opens the Save dialog, and Cancel keeps the tab and edits without a red error.
    handle
        .update(cx, |w, window, cx| w.close_tab(&tab_id, window, cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(handle.window(), "down enter");
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|proposed| {
        assert_eq!(proposed, root);
        None
    });
    cx.run_until_parked();
    cx.read(|cx| {
        assert_eq!(workspaces(cx).len(), 1);
        assert!(shared.read(cx).dirty() && shared.read(cx).requires_save_as);
        assert!(!shared.read(cx).save_failed());
        assert!(!viewer.read(cx).has_editor_feedback_for_test());
    });
    assert!(!name.exists());
    assert_eq!(std::fs::read(&picture).unwrap(), tiff);

    // Choosing Save in the close prompt and picking scan.pdf writes the PDF and closes the tab.
    handle
        .update(cx, |w, window, cx| w.close_tab(&tab_id, window, cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| viewer.read(cx).dialog_kind()),
        Some("confirm-close")
    );
    cx.simulate_keystrokes(handle.window(), "down enter");
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| Some(name.clone()));
    cx.run_until_parked();
    assert_eq!(std::fs::read(&name).unwrap(), blank);
    assert_eq!(std::fs::read(&picture).unwrap(), tiff);
    handle
        .update(cx, |w, _, cx| {
            let tabs = w.agent_tabs().1;
            assert!(!tabs.iter().any(|t| *t.0 == tab_id));
            assert!(tabs.iter().all(|t| t.3.read(cx).shared().is_none()));
        })
        .unwrap();

    std::fs::remove_dir_all(root).unwrap();
}
