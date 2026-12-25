//! The four combinations of the two opt-ins, observed from outside (which
//! loopback ports serve HTTP, whether a provider or the embedded
//! server exists), and the confirmed External MCP changes with Codex.
use super::*;
use crate::assistant::http::serves_http;
use std::ffi::OsString;

fn profile_with(dir: &std::path::Path, assistant: bool, mcp: bool) {
    let settings = serde_json::json!({"version": 2, "assistantPanelEnabled": assistant, "agentMcpEnabled": mcp});
    std::fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
}

/// A free port: `EVB_MCP_PORT` follows Electron's rule, which refuses 0.
fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[gpui::test]
fn the_four_opt_in_combinations_start_only_what_they_name(cx: &mut gpui::TestAppContext) {
    let free = free_port();
    let empty = tempfile::tempdir().unwrap();
    // No CLI on PATH: turning External MCP off needs no confirmation.
    let env: Vec<(OsString, OsString)> = vec![
        ("TERM".into(), "xterm".into()),
        ("EVB_MCP_PORT".into(), free.to_string().into()),
        ("PATH".into(), empty.path().into()),
    ];
    for (assistant, mcp) in [(false, false), (true, false), (false, true), (true, true)] {
        let profile = tempfile::tempdir().unwrap();
        profile_with(profile.path(), assistant, mcp);
        let port = cx.update(|cx| {
            cx.set_global(Settings::load(Some(profile.path())));
            install_with(Some(profile.path().to_owned()), false, env.clone(), cx);
            let state = cx.global::<Assistant>();
            assert_eq!(enabled(cx), assistant, "{assistant} {mcp}");
            assert_eq!(
                state.external.is_some(),
                mcp,
                "{assistant} {mcp}: {:?}",
                state.guide.error
            );
            // Reading never starts a provider or the embedded server.
            assert!(state.chats.is_none());
            assert!(state.embedded.lock().unwrap().is_none());
            state.external.as_ref().map(|r| r.server.port())
        });
        assert!(port.is_none_or(|p| p == free));
        if let Some(port) = port {
            assert!(serves_http(port));
            assert!(
                profile
                    .path()
                    .join("agent-mcp")
                    .join("bearer-token")
                    .is_file()
            );
            // Turning the opt-in off closes the port.
            profile_with(profile.path(), assistant, false);
            cx.update(|cx| cx.set_global(Settings::load(Some(profile.path()))));
            cx.run_until_parked();
            assert!(cx.read(|cx| cx.global::<Assistant>().external.is_none()));
            assert!(!serves_http(port));
        } else {
            assert!(!profile.path().join("agent-mcp").exists());
        }
        cx.update(shutdown);
    }
}

#[gpui::test]
fn a_busy_external_port_is_reported_in_the_guide_without_moving_clients(
    cx: &mut gpui::TestAppContext,
) {
    let owner = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = owner.local_addr().unwrap().port();
    let profile = tempfile::tempdir().unwrap();
    profile_with(profile.path(), false, true);
    let env = vec![
        ("TERM".into(), "xterm".into()),
        ("EVB_MCP_PORT".into(), port.to_string().into()),
        ("PATH".into(), profile.path().into()),
    ];
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(profile.path())));
        install_with(Some(profile.path().to_owned()), false, env, cx);
        refresh_guide(cx);
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let state = cx.global::<Assistant>();
        assert!(state.external.is_none());
        assert_eq!(state.guide.url, format!("http://127.0.0.1:{port}"));
        assert!(
            state
                .guide
                .error
                .as_ref()
                .is_some_and(|error| !error.is_empty())
        );
    });
    cx.update(|cx| Settings::set_agent_mcp(false, cx));
    cx.run_until_parked();
    assert!(cx.read(|cx| cx.global::<Assistant>().guide.error.is_none()));
    cx.update(shutdown);
}

/// A profile with External MCP off, and the Codex double with its own disposable `CODEX_HOME`: the
/// owner's ~/.codex is never read or written.
#[cfg(unix)]
struct Rig {
    profile: tempfile::TempDir,
    codex_home: tempfile::TempDir,
    home: tempfile::TempDir,
    port: u16,
}

#[cfg(unix)]
impl Rig {
    fn new(behavior: &str, cx: &mut gpui::TestAppContext) -> Self {
        let rig = Self {
            profile: tempfile::tempdir().unwrap(),
            codex_home: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
            port: free_port(),
        };
        std::fs::write(
            rig.codex_home.path().join("config.toml"),
            "[mcp_servers.github]\ncommand = \"gh\"\n",
        )
        .unwrap();
        profile_with(rig.profile.path(), false, false);
        let mut env = crate::assistant::providers::double::npm(rig.home.path());
        env.push(("CODEX_HOME".into(), rig.codex_home.path().into()));
        env.push(("EVB_MCP_PORT".into(), rig.port.to_string().into()));
        env.push(("FAKE_PROVIDER_BEHAVIOR".into(), behavior.into()));
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(rig.profile.path())));
            install_with(Some(rig.profile.path().to_owned()), false, env, cx);
        });
        rig
    }

    /// What the next start would take from the settings file.
    fn stored(&self) -> bool {
        Settings::load(Some(self.profile.path())).active.agent_mcp
    }

    fn codex_config(&self) -> String {
        std::fs::read_to_string(self.codex_home.path().join("config.toml")).unwrap()
    }

    /// Presses Enable. Until the answer everything stays as it was.
    fn ask(&self, cx: &mut gpui::TestAppContext) {
        cx.update(ask_external);
        cx.run_until_parked();
        cx.read(|cx| {
            let state = cx.global::<Assistant>();
            assert_eq!(state.pending, Some(Pending::Enable));
            assert!(state.external.is_none());
            assert!(!cx.global::<Settings>().active.agent_mcp);
        });
        assert!(!self.stored(), "nothing is saved before the yes");
        assert!(!serves_http(self.port), "nothing listens before the yes");
    }

    fn assert_off(&self) {
        assert!(!self.stored());
        assert!(!serves_http(self.port));
    }
}

/// Enabling External MCP is confirmed in the guide and registered with Codex; a no changes nothing.
/// Switching it off asks nothing, and removes only EVB's own entry.
#[cfg(unix)]
#[gpui::test]
fn external_mcp_starts_after_the_yes_and_registers_with_codex(cx: &mut gpui::TestAppContext) {
    let rig = Rig::new("", cx);
    let invocations = rig.home.path().join("invocations");
    assert!(!invocations.exists());
    cx.update(ask_external);
    assert!(!invocations.exists(), "no shell on the UI thread");
    cx.run_until_parked();
    rig.ask(cx);
    let before = rig.codex_config();
    cx.update(|cx| answer(false, cx));
    cx.run_until_parked();
    assert!(cx.read(|cx| cx.global::<Assistant>().pending.is_none()));
    rig.assert_off();
    assert_eq!(rig.codex_config(), before);

    rig.ask(cx);
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();
    let config = rig.codex_config();
    assert!(
        config.contains("[mcp_servers.evb_viewer_dev]") && config.contains("[mcp_servers.github]"),
        "{config}"
    );
    assert!(
        config.contains("--mcp-proxy")
            && !config.contains("app.asar")
            && !config.contains("ELECTRON_RUN_AS_NODE")
            && !config.contains("PLACEHOLDER"),
        "{config}"
    );
    assert!(serves_http(rig.port));
    assert!(rig.stored(), "the next start takes the yes over");
    cx.read(|cx| {
        assert_eq!(
            cx.global::<Assistant>().guide.registration,
            Some(Registration::Configured)
        )
    });

    cx.update(|cx| {
        end_external(cx);
        assert!(!serves_http(rig.port), "the port closes at once");
        assert!(cx.global::<Assistant>().pending.is_none());
    });
    cx.run_until_parked();
    rig.assert_off();
    let config = rig.codex_config();
    assert!(
        !config.contains("evb_viewer_dev") && config.contains("[mcp_servers.github]"),
        "{config}"
    );
    assert_eq!(std::fs::read(&invocations).unwrap(), b"x");
    cx.update(shutdown);
}

/// Codex keeps the entry: External MCP is off all the same, and the guide says what stayed.
#[cfg(unix)]
#[gpui::test]
fn external_mcp_is_off_even_if_its_codex_entry_stays(cx: &mut gpui::TestAppContext) {
    let rig = Rig::new("keep-entry", cx);
    rig.ask(cx);
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();
    assert!(rig.stored() && serves_http(rig.port));
    cx.update(end_external);
    cx.run_until_parked();
    rig.assert_off();
    assert!(rig.codex_config().contains("evb_viewer_dev"));
    let error = cx.read(|cx| cx.global::<Assistant>().guide.error.clone().unwrap());
    assert!(
        error.starts_with("External MCP is off") && error.contains("config.toml is locked"),
        "{error}"
    );
    cx.update(shutdown);
}

/// Switched off while Codex still takes the entry: the entry goes as well.
#[cfg(unix)]
#[gpui::test]
fn external_mcp_can_be_switched_off_while_codex_registers_it(cx: &mut gpui::TestAppContext) {
    let rig = Rig::new("", cx);
    rig.ask(cx);
    cx.update(|cx| {
        answer(true, cx);
        assert!(serves_http(rig.port));
        end_external(cx);
        assert!(!serves_http(rig.port));
    });
    cx.run_until_parked();
    rig.assert_off();
    assert!(!rig.codex_config().contains("evb_viewer_dev"));
    cx.read(|cx| {
        let guide = &cx.global::<Assistant>().guide;
        assert!(!guide.busy && guide.error.is_none());
    });
    cx.update(shutdown);
}

/// A saved change stops the process that still has the removed secret, even
/// when the credential service keeps it. A change that was not saved stops nothing.
#[gpui::test]
fn only_a_saved_change_stops_the_running_provider(cx: &mut gpui::TestAppContext) {
    use crate::assistant::{chat, secrets::double::Memory};
    let profile = tempfile::tempdir().unwrap();
    profile_with(profile.path(), true, false);
    let path = providers::store_path(profile.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Disabled: a saved change would read an enabled one's models again on a
    // real thread, whose answer the test scheduler refuses.
    std::fs::write(
        &path,
        r#"{"version": 1, "instances": [{"id": "codex", "driver": "codex", "displayName": "Codex",
            "enabled": false, "environment": [{"name": "KEY", "secret": true}]}]}"#,
    )
    .unwrap();
    // The app's own store in tests is `Absent`, which refuses every call.
    secrets::Store::open(profile.path(), Box::new(Memory::new()))
        .set("codex", "env:KEY", "synthetic")
        .unwrap();
    let key = chat::Key {
        instance: "codex".into(),
        owner: DocumentTab {
            tab: "tab".into(),
            document: Some(1),
        },
    };
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(profile.path())));
        let env = vec![
            ("TERM".into(), "xterm".into()),
            ("PATH".into(), profile.path().into()),
        ];
        install_with(Some(profile.path().to_owned()), false, env, cx);
        load_instances(cx);
        let running = chats(cx)
            .unwrap()
            .open_for_test(&key, providers::Driver::Codex);
        running.status = chat::Status::Streaming;
        let status = |cx: &App| {
            let chats = cx.global::<Assistant>().chats.as_ref().unwrap();
            chats.get(&key).unwrap().status.clone()
        };

        let values = vec![("env:KEY".to_owned(), "replacement".to_owned())];
        assert!(edit_instance("codex", values, |_| {}, cx).is_err());
        let bad_name = |i: &mut Instance| i.environment[0].name = "1BAD".into();
        assert!(edit_instance("codex", Vec::new(), bad_name, cx).is_err());
        assert_eq!(status(cx), chat::Status::Streaming);

        let removed = edit_instance("codex", Vec::new(), |i| i.environment.clear(), cx);
        assert_eq!(removed, Err(Refused::SecretNotRemoved));
        assert_eq!(status(cx), chat::Status::Idle);
        shutdown(cx);
    });
}
