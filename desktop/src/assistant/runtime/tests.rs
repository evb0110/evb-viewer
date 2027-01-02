//! The four combinations of the two opt-ins, observed from outside (which
//! loopback ports serve HTTP, whether a provider or the embedded
//! server exists), and the confirmed External MCP changes with Codex.
use super::*;
use std::ffi::OsString;

fn external_answers_health(cx: &gpui::TestAppContext) -> bool {
    cx.read(|cx| {
        cx.global::<Assistant>()
            .external
            .as_ref()
            .is_some_and(|running| running.answers_health())
    })
}

fn profile_with(dir: &std::path::Path, assistant: bool, mcp: bool) {
    let settings = serde_json::json!({"version": 2, "assistantPanelEnabled": assistant, "agentMcpEnabled": mcp});
    std::fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
}

fn reserve_port() -> (std::net::TcpListener, u16) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

#[gpui::test]
fn the_four_opt_in_combinations_start_only_what_they_name(cx: &mut gpui::TestAppContext) {
    let empty = tempfile::tempdir().unwrap();
    for (assistant, mcp) in [(false, false), (true, false), (false, true), (true, true)] {
        let (reserved, port) = reserve_port();
        let profile = tempfile::tempdir().unwrap();
        profile_with(profile.path(), assistant, mcp);
        // No CLI on PATH: turning External MCP off needs no confirmation.
        let env: Vec<(OsString, OsString)> = vec![
            ("TERM".into(), "xterm".into()),
            ("EVB_MCP_PORT".into(), port.to_string().into()),
            ("PATH".into(), empty.path().into()),
        ];
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(profile.path())));
            install_with_reserved_listener(
                Some(profile.path().to_owned()),
                false,
                env,
                reserved,
                cx,
            );
            if mcp {
                refresh_guide(cx);
            }
        });
        cx.run_until_parked();
        cx.read(|cx| {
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
            if mcp {
                assert_eq!(state.guide.url, format!("http://127.0.0.1:{port}"));
                assert_eq!(
                    state.external.as_ref().unwrap().server.port(),
                    port,
                    "external server must bind the configured port"
                );
            }
        });
        if mcp {
            assert!(external_answers_health(cx));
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
            assert!(cx.read(|cx| {
                let state = cx.global::<Assistant>();
                let servers = state.opened_servers.lock().unwrap();
                state.external.is_none()
                    && !servers.is_empty()
                    && servers
                        .iter()
                        .all(|server| !server.is_serving() && server.is_closed())
            }));
        } else {
            assert!(cx.read(|cx| {
                let state = cx.global::<Assistant>();
                state.reserved_listener.lock().unwrap().is_some()
                    && state.opened_servers.lock().unwrap().is_empty()
            }));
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
    cx.update(|cx| Settings::set_preference(PreferenceEdit::AgentMcp(false), cx));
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
    window: AnyWindowHandle,
}

#[cfg(unix)]
impl Rig {
    fn new(behavior: &str, cx: &mut gpui::TestAppContext) -> Self {
        let (reserved, port) = reserve_port();
        Self::setup(behavior, port, Some(reserved), cx)
    }

    fn new_on_port(behavior: &str, port: u16, cx: &mut gpui::TestAppContext) -> Self {
        Self::setup(behavior, port, None, cx)
    }

    fn setup(
        behavior: &str,
        port: u16,
        reserved: Option<std::net::TcpListener>,
        cx: &mut gpui::TestAppContext,
    ) -> Self {
        let rig = Self {
            profile: tempfile::tempdir().unwrap(),
            codex_home: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
            port,
            window: cx.add_window(|_, _| gpui::Empty).into(),
        };
        std::fs::write(
            rig.codex_home.path().join("config.toml"),
            "[mcp_servers.github]\ncommand = \"gh\"\n",
        )
        .unwrap();
        profile_with(rig.profile.path(), false, false);
        let mut env = crate::assistant::providers::double::npm(rig.home.path());
        env.push(("CODEX_HOME".into(), rig.codex_home.path().into()));
        env.push(("EVB_MCP_PORT".into(), port.to_string().into()));
        env.push(("FAKE_PROVIDER_BEHAVIOR".into(), behavior.into()));
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(rig.profile.path())));
            if let Some(listener) = reserved {
                install_with_reserved_listener(
                    Some(rig.profile.path().to_owned()),
                    false,
                    env,
                    listener,
                    cx,
                );
            } else {
                install_with(Some(rig.profile.path().to_owned()), false, env, cx);
            }
        });
        rig
    }

    fn serves(&self, cx: &gpui::TestAppContext) -> bool {
        cx.read(|cx| {
            cx.global::<Assistant>()
                .opened_servers
                .lock()
                .unwrap()
                .iter()
                .any(crate::assistant::http::ServerState::is_serving)
        })
    }

    /// What the next start would take from the settings file.
    fn stored(&self) -> bool {
        Settings::load(Some(self.profile.path())).active.agent_mcp
    }

    fn token(&self) -> PathBuf {
        crate::assistant::token::path(self.profile.path())
    }

    fn codex_config(&self) -> String {
        std::fs::read_to_string(self.codex_home.path().join("config.toml")).unwrap()
    }

    fn enable(&self, cx: &mut gpui::TestAppContext) {
        let pressed = self
            .window
            .update(cx, |_, window, cx| ask_external(window, cx));
        pressed.unwrap();
    }

    /// Presses Enable. Until the answer everything stays as it was.
    fn ask(&self, cx: &mut gpui::TestAppContext) {
        self.enable(cx);
        cx.run_until_parked();
        let expected_url = format!("http://127.0.0.1:{}", self.port);
        cx.read(|cx| {
            let state = cx.global::<Assistant>();
            let window = self.window.window_id().as_u64();
            assert_eq!(state.pending, Some((window, Pending::Enable)));
            assert!(state.external.is_none());
            assert!(!cx.global::<Settings>().active.agent_mcp);
            assert_eq!(state.guide.url, expected_url);
            assert!(
                state
                    .guide
                    .snippets
                    .iter()
                    .any(|(_, snippet)| snippet.contains(&expected_url)),
                "pre-consent guide snippets must reference {expected_url}: {:?}",
                state.guide.snippets
            );
        });
        assert!(!self.stored(), "nothing is saved before the yes");
        assert!(!self.serves(cx), "nothing listens before the yes");
    }

    fn assert_off(&self, cx: &gpui::TestAppContext) {
        assert!(!self.stored());
        cx.read(|cx| {
            let state = cx.global::<Assistant>();
            assert!(state.external.is_none());
            for server in state.opened_servers.lock().unwrap().iter() {
                assert!(
                    !server.is_serving() && server.is_closed(),
                    "opened server must be closed"
                );
            }
        });
        assert!(!self.serves(cx));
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
    rig.enable(cx);
    assert!(!invocations.exists(), "no shell on the UI thread");
    cx.run_until_parked();
    rig.ask(cx);
    let before = rig.codex_config();
    cx.update(|cx| answer(false, cx));
    cx.run_until_parked();
    assert!(cx.read(|cx| cx.global::<Assistant>().pending.is_none()));
    rig.assert_off(cx);
    assert_eq!(rig.codex_config(), before);

    rig.ask(cx);
    assert!(
        !rig.token().exists(),
        "opening the guide must not create a key"
    );
    cx.update(|cx| {
        answer(true, cx);
        assert!(!rig.token().exists(), "no file on the UI thread");
        let state = cx.global::<Assistant>();
        assert!(
            state.external.is_none()
                && state.reserved_listener.lock().unwrap().is_some()
                && state.opened_servers.lock().unwrap().is_empty(),
            "no socket on the UI thread"
        );
    });
    cx.run_until_parked();
    let expected_url = format!("http://127.0.0.1:{}", rig.port);
    cx.read(|cx| {
        let state = cx.global::<Assistant>();
        assert_eq!(
            state.external.as_ref().unwrap().server.port(),
            rig.port,
            "external server must bind the configured port"
        );
        assert_eq!(state.guide.url, expected_url);
    });
    let config = rig.codex_config();
    assert!(
        config.contains("[mcp_servers.evb_viewer_dev]") && config.contains("[mcp_servers.github]"),
        "{config}"
    );
    assert!(
        config.contains(&expected_url),
        "Codex registration must reference {expected_url}: {config}"
    );
    assert!(
        config.contains("--mcp-proxy")
            && !config.contains("app.asar")
            && !config.contains("ELECTRON_RUN_AS_NODE")
            && !config.contains("PLACEHOLDER"),
        "{config}"
    );
    assert!(external_answers_health(cx));
    assert!(rig.stored(), "the next start takes the yes over");
    cx.read(|cx| {
        assert_eq!(
            cx.global::<Assistant>().guide.registration,
            Some(Registration::Configured)
        )
    });

    cx.update(|cx| {
        end_external(cx);
        assert!(
            cx.global::<Assistant>()
                .opened_servers
                .lock()
                .unwrap()
                .iter()
                .all(|server| !server.is_serving()),
            "the access ends at once"
        );
        assert!(cx.global::<Assistant>().pending.is_none());
    });
    cx.run_until_parked();
    rig.assert_off(cx);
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
    assert!(rig.stored() && external_answers_health(cx));
    cx.read(|cx| {
        assert_eq!(
            cx.global::<Assistant>()
                .external
                .as_ref()
                .unwrap()
                .server
                .port(),
            rig.port
        );
    });
    cx.update(end_external);
    cx.run_until_parked();
    rig.assert_off(cx);
    assert!(rig.codex_config().contains("evb_viewer_dev"));
    let error = cx.read(|cx| cx.global::<Assistant>().guide.error.clone().unwrap());
    assert!(
        error.starts_with("External MCP is off") && error.contains("config.toml is locked"),
        "{error}"
    );
    cx.update(shutdown);
}

/// The user changed the entry in Codex's settings, so it is not removed. Off is off all the same, and
/// the guide names what is still there.
#[cfg(unix)]
#[gpui::test]
fn an_entry_changed_by_hand_is_named_when_external_mcp_goes_off(cx: &mut gpui::TestAppContext) {
    let rig = Rig::new("", cx);
    rig.ask(cx);
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();
    let changed = rig.codex_config().replace("--mcp-proxy", "--my-proxy");
    std::fs::write(rig.codex_home.path().join("config.toml"), &changed).unwrap();
    cx.update(end_external);
    cx.run_until_parked();
    rig.assert_off(cx);
    assert_eq!(rig.codex_config(), changed);
    let error = cx.read(|cx| cx.global::<Assistant>().guide.error.clone());
    let error = error.expect("the guide says that it is still there");
    assert!(
        error.starts_with("External MCP is off") && error.contains("evb_viewer_dev"),
        "{error}"
    );
    cx.update(shutdown);
}

/// Custom Codex options and comments survive Enable, Repair, and Disable without turning External MCP off.
#[cfg(unix)]
#[gpui::test]
fn custom_codex_options_and_comments_survive_enable_repair_and_disable(
    cx: &mut gpui::TestAppContext,
) {
    let rig = Rig::new("", cx);
    rig.ask(cx);
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();

    // Add custom timeouts + comment to the live matching entry: Disable must keep it.
    let customized_matching = rig.codex_config().replace(
        "args = [\"--mcp-proxy\"]",
        "# keep custom timeout\nargs = [\"--mcp-proxy\"]\ntool_timeout_sec = 180",
    );
    std::fs::write(
        rig.codex_home.path().join("config.toml"),
        &customized_matching,
    )
    .unwrap();
    cx.update(end_external);
    cx.run_until_parked();
    rig.assert_off(cx);
    assert_eq!(rig.codex_config(), customized_matching);
    let off_notice = cx.read(|cx| cx.global::<Assistant>().guide.error.clone().unwrap());
    assert!(
        off_notice.starts_with("External MCP is off") && off_notice.contains("evb_viewer_dev"),
        "{off_notice}"
    );

    // Re-enable with the customized matching entry still present: must keep it untouched and succeed.
    rig.ask(cx);
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();
    assert_eq!(rig.codex_config(), customized_matching);
    assert!(rig.stored() && external_answers_health(cx));
    cx.read(|cx| {
        let guide = &cx.global::<Assistant>().guide;
        assert_eq!(guide.registration, Some(Registration::Configured));
        assert!(guide.error.is_none(), "{:?}", guide.error);
    });

    // Make the customized entry stale, then trigger Repair: must leave config.toml untouched,
    // keep External MCP running, and show the localized explanation.
    let customized_stale = customized_matching.replace("--mcp-proxy", "--custom-wrapper");
    std::fs::write(rig.codex_home.path().join("config.toml"), &customized_stale).unwrap();
    rig.window
        .update(cx, |_, window, cx| repair(window, cx))
        .unwrap();
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();
    assert_eq!(rig.codex_config(), customized_stale);
    assert!(rig.stored() && external_answers_health(cx));
    cx.read(|cx| {
        let guide = &cx.global::<Assistant>().guide;
        assert_eq!(guide.registration, Some(Registration::Mismatched));
        let error = guide.error.as_deref().unwrap_or("");
        assert!(
            error.contains("evb_viewer_dev") && error.contains("unchanged"),
            "{error}"
        );
    });

    // Broken TOML with a synthetic secret value on the failing line: Repair must leave it
    // untouched and never copy raw TOML source text into guide.error.
    let broken = "[mcp_servers.evb_viewer_dev\nEVB_MCP_TOKEN = \"SYNTHETIC_SECRET_NEVER_LEAK\"\n";
    std::fs::write(rig.codex_home.path().join("config.toml"), broken).unwrap();
    rig.window
        .update(cx, |_, window, cx| repair(window, cx))
        .unwrap();
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();
    assert_eq!(rig.codex_config(), broken);
    assert!(rig.stored() && external_answers_health(cx));
    cx.read(|cx| {
        let guide = &cx.global::<Assistant>().guide;
        assert_eq!(guide.registration, Some(Registration::Mismatched));
        let error = guide.error.as_deref().unwrap_or("");
        assert!(
            error.contains("evb_viewer_dev")
                && error.contains("unchanged")
                && !error.contains("SYNTHETIC_SECRET_NEVER_LEAK")
                && !error.contains("[mcp_servers.evb_viewer_dev"),
            "{error}"
        );
    });
    cx.update(shutdown);
}

/// The search for Codex can take seconds. Its question comes in the window that asked, or not at all.
#[cfg(unix)]
#[gpui::test]
fn the_question_stays_with_the_window_that_asked(cx: &mut gpui::TestAppContext) {
    let rig = Rig::new("", cx);
    let guides = |cx: &gpui::TestAppContext| -> Vec<u64> {
        cx.read(|cx| cx.global::<Assistant>().guides.keys().copied().collect())
    };
    rig.enable(cx);
    let other: AnyWindowHandle = cx.add_window(|_, _| gpui::Empty).into();
    cx.run_until_parked();
    assert_eq!(guides(cx), [rig.window.window_id().as_u64()]);

    // Asked again in the other window, it moves there.
    other
        .update(cx, |_, window, cx| ask_external(window, cx))
        .unwrap();
    assert_eq!(guides(cx), [other.window_id().as_u64()]);
    cx.update(|cx| answer(false, cx));
    cx.update(|cx| cx.global_mut::<Assistant>().guides.clear());

    rig.enable(cx);
    rig.window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(guides(cx).is_empty());
    cx.read(|cx| {
        let state = cx.global::<Assistant>();
        assert!(state.pending.is_none() && !state.guide.busy);
    });
    cx.update(shutdown);
}

/// Switched off while the server still starts, and while Codex still takes the entry: the later
/// answer counts, and the entry goes as well.
#[cfg(unix)]
#[gpui::test]
fn external_mcp_can_be_switched_off_while_it_is_still_starting(cx: &mut gpui::TestAppContext) {
    let handed_over =
        |cx: &gpui::TestAppContext| cx.read(|cx| cx.global::<Assistant>().external.is_some());
    // Before it listens, before the app has it, and after.
    for (listens, handed) in [(false, false), (true, false), (true, true)] {
        let rig = Rig::new("", cx);
        rig.ask(cx);
        cx.update(|cx| answer(true, cx));
        while listens != rig.serves(cx) || handed != handed_over(cx) {
            assert!(cx.executor().tick(), "the server never started");
        }
        cx.update(|cx| {
            assert!(cx.global::<Assistant>().registering);
            end_external(cx);
            assert!(!cx.global::<Settings>().active.agent_mcp);
        });
        assert!(!rig.serves(cx));
        cx.run_until_parked();
        rig.assert_off(cx);
        assert!(!rig.codex_config().contains("evb_viewer_dev"));
        cx.read(|cx| {
            let state = cx.global::<Assistant>();
            assert!(state.external.is_none());
            assert!(!state.guide.busy && state.guide.error.is_none());
        });
        cx.update(shutdown);
    }

    // The port is free for the next yes, which comes while the server before it still closes.
    let rig = Rig::new("", cx);
    rig.ask(cx);
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();
    let error = cx.read(|cx| cx.global::<Assistant>().guide.error.clone());
    assert!(
        rig.stored(),
        "initial enable was not stored (guide.error={error:?})"
    );
    assert!(
        external_answers_health(cx),
        "initial enable did not serve on {} (guide.error={error:?})",
        rig.port
    );
    cx.update(|cx| {
        cx.global_mut::<Assistant>().close_external();
        register_external(cx);
    });
    cx.run_until_parked();
    let (has_external, error) = cx.read(|cx| {
        let state = cx.global::<Assistant>();
        (state.external.is_some(), state.guide.error.clone())
    });
    assert!(
        rig.stored(),
        "re-enable after close_external was not stored (guide.error={error:?})"
    );
    assert!(
        has_external,
        "re-enable after close_external left external server absent (guide.error={error:?})"
    );
    assert!(
        external_answers_health(cx),
        "re-enable after close_external did not serve on {} (guide.error={error:?})",
        rig.port
    );
    cx.read(|cx| {
        assert_eq!(
            cx.global::<Assistant>()
                .external
                .as_ref()
                .unwrap()
                .server
                .port(),
            rig.port
        );
    });
    cx.update(shutdown);
}

#[cfg(unix)]
#[gpui::test]
fn failed_registration_after_a_failed_grant_is_not_a_user_refusal(cx: &mut gpui::TestAppContext) {
    use crate::store::drill::testing;
    let (owner, port) = reserve_port();
    let rig = Rig::new_on_port("", port, cx);
    rig.ask(cx);
    testing::on("manifest-temp-written", || {
        Err(std::io::ErrorKind::StorageFull.into())
    });
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();
    testing::clear();
    rig.assert_off(cx);
    cx.read(|cx| {
        assert!(cx.global::<Assistant>().guide.error.is_some());
        let settings = cx.global::<Settings>();
        assert!(settings.error.is_some() && !settings.active.agent_mcp);
        assert!(!settings.refusal_unsaved());
    });
    profile_with(rig.profile.path(), false, true);
    cx.update(Settings::reload);
    cx.run_until_parked();
    assert!(rig.stored());
    drop(owner);
    cx.update(shutdown);
}

/// The port belongs to another program: the yes is put back, and the guide says why.
#[cfg(unix)]
#[gpui::test]
fn external_mcp_that_cannot_start_stays_off(cx: &mut gpui::TestAppContext) {
    let owner = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = owner.local_addr().unwrap().port();
    let rig = Rig::new_on_port("", port, cx);
    rig.ask(cx);
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();
    assert!(!rig.stored());
    assert!(!rig.codex_config().contains("evb_viewer_dev"));
    cx.read(|cx| {
        let guide = &cx.global::<Assistant>().guide;
        assert!(!guide.busy && guide.error.is_some());
    });
    drop(owner);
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
    });
    let status = |cx: &mut gpui::TestAppContext| {
        cx.read(|cx| {
            let chats = cx.global::<Assistant>().chats.as_ref().unwrap();
            chats.get(&key).unwrap().status.clone()
        })
    };

    let values = vec![("env:KEY".to_owned(), "replacement".to_owned())];
    let told = cx.update(|cx| store_values("codex", values, |_| {}, cx));
    cx.run_until_parked();
    assert!(outcome(told).is_err());
    let bad_name = |i: &mut Instance| i.environment[0].name = "1BAD".into();
    assert!(
        cx.update(|cx| edit_instance("codex", bad_name, cx))
            .is_err()
    );
    assert_eq!(status(cx), chat::Status::Streaming);

    let removed = cx.update(|cx| edit_instance("codex", |i| i.environment.clear(), cx));
    assert_eq!(removed, Ok(()));
    assert_eq!(status(cx), chat::Status::Idle);
    // The service still has the value, which the user is told.
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| cx.global::<Assistant>().unremoved), 1);
    cx.update(shutdown);
}

fn outcome(mut told: Saved) -> Result<(), Refused> {
    told.try_recv().unwrap().expect("no answer yet")
}

/// A change is checked again when its turn at the keyring comes, before anything is stored.
#[gpui::test]
fn a_waiting_change_that_is_out_of_date_leaves_the_keyring_alone(cx: &mut gpui::TestAppContext) {
    use crate::assistant::secrets::double::Memory;
    let profile = tempfile::tempdir().unwrap();
    profile_with(profile.path(), true, false);
    let path = providers::store_path(profile.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Disabled, as above.
    std::fs::write(
        &path,
        r#"{"version": 1, "instances": [{"id": "codex", "driver": "codex", "displayName": "Codex",
            "enabled": false, "environment": [{"name": "KEY", "secret": true}]}]}"#,
    )
    .unwrap();
    let memory = Memory::new();
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(profile.path())));
        let env = vec![
            ("TERM".into(), "xterm".into()),
            ("PATH".into(), profile.path().into()),
        ];
        install_with(Some(profile.path().to_owned()), false, env, cx);
        let assistant = cx.global_mut::<Assistant>();
        assistant.test_keyring = Some(memory.clone());
        // Reset enables the provider, whose models would be read on a real thread.
        assistant.applied.0 = false;
        load_instances(cx);
    });
    cx.run_until_parked();
    let stored = || -> Vec<String> { memory.items.lock().unwrap().values().cloned().collect() };
    let values = |value: &str| vec![("env:KEY".to_owned(), value.to_owned())];

    // Two windows add the same provider.
    let mut added = cx.read(|cx| cx.global::<Assistant>().instance("codex").cloned().unwrap());
    added.id = "mine".into();
    let (first, second) = cx.update(|cx| {
        (
            add_instance(added.clone(), values("first"), cx),
            add_instance(added.clone(), values("second"), cx),
        )
    });
    cx.run_until_parked();
    assert_eq!(outcome(first), Ok(()));
    assert!(outcome(second).is_err());
    assert_eq!(stored(), ["first"]);

    // Reset, and the removal of the variable, while a save waits.
    let reset = cx.update(|cx| {
        let late = store_values("codex", values("late"), |_| {}, cx);
        // A value from before is unusable by the answer, before the service has done anything.
        let keyring = secrets::Store::open(profile.path(), Box::new(memory.clone()));
        keyring.set("codex", "env:KEY", "old").unwrap();
        remove_instance("codex", cx).unwrap();
        let read = keyring.get("codex", "env:KEY", false);
        assert_eq!(read, secrets::Secret::Revoked);
        assert!(stored().contains(&"old".to_owned()));
        late
    });
    let removed = cx.update(|cx| {
        let late = store_values("mine", values("late"), |_| {}, cx);
        edit_instance("mine", |i| i.environment.clear(), cx).unwrap();
        late
    });
    cx.run_until_parked();
    assert!(outcome(reset).is_err());
    assert!(outcome(removed).is_err());
    assert!(stored().is_empty());
    cx.update(shutdown);
}

/// A keyring can wait for a password, so no change waits for it on the UI thread.
#[gpui::test]
fn the_keyring_is_only_used_off_the_ui_thread_and_in_order(cx: &mut gpui::TestAppContext) {
    use crate::assistant::secrets::{
        Secret,
        double::{Memory, Mode},
    };
    let profile = tempfile::tempdir().unwrap();
    profile_with(profile.path(), true, false);
    let path = providers::store_path(profile.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Disabled, as above.
    std::fs::write(
        &path,
        r#"{"version": 1, "instances": [{"id": "codex", "driver": "codex", "displayName": "Codex",
            "enabled": false}]}"#,
    )
    .unwrap();
    let memory = Memory::new();
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(profile.path())));
        let env = vec![
            ("TERM".into(), "xterm".into()),
            ("PATH".into(), profile.path().into()),
        ];
        install_with(Some(profile.path().to_owned()), false, env, cx);
        cx.global_mut::<Assistant>().test_keyring = Some(memory.clone());
        load_instances(cx);
    });
    cx.run_until_parked();
    let file = || std::fs::read_to_string(&path).unwrap();
    let stored = || -> Vec<String> { memory.items.lock().unwrap().values().cloned().collect() };
    let save = |value: &str, cx: &mut App| {
        let values = vec![("env:KEY".to_owned(), value.to_owned())];
        let change = |i: &mut Instance| {
            i.environment = vec![providers::EnvEntry {
                name: "KEY".into(),
                secret: true,
                value: None,
                legacy_blob: false,
            }];
        };
        store_values("codex", values, change, cx)
    };

    // A refused value leaves the file as it is.
    let before = file();
    *memory.mode.lock().unwrap() = Mode::Locked;
    let refused = cx.update(|cx| save("locked", cx));
    cx.run_until_parked();
    assert!(outcome(refused).is_err());
    assert_eq!(file(), before);
    *memory.mode.lock().unwrap() = Mode::Normal;

    let (first, second) = cx.update(|cx| {
        let both = (save("first", cx), save("second", cx));
        assert!(stored().is_empty());
        assert_eq!(file(), before);
        both
    });
    cx.run_until_parked();
    assert_eq!((outcome(first), outcome(second)), (Ok(()), Ok(())));
    assert_eq!(stored(), ["second"]);
    assert!(file().contains("KEY") && !file().contains("second"));
    cx.read(|cx| {
        let read = &cx.global::<Assistant>().secrets["codex"];
        assert_eq!(read, &[("KEY".to_owned(), Secret::Value("second".into()))]);
    });

    cx.update(|cx| {
        edit_instance("codex", |i| i.environment.clear(), cx).unwrap();
        assert!(!file().contains("KEY"));
        assert_eq!(stored(), ["second"]);
    });
    cx.run_until_parked();
    assert!(stored().is_empty());
    assert_eq!(cx.read(|cx| cx.global::<Assistant>().unremoved), 0);
    cx.update(shutdown);
}

/// Quit while a CLI holds its version or its catalog: the CLI and what it
/// started are gone at once, and quit does not wait for them.
#[cfg(unix)]
#[gpui::test]
fn quit_ends_a_held_version_or_catalog_check(cx: &mut gpui::TestAppContext) {
    use providers::double;
    let alive = |pid: i32| unsafe { libc::kill(pid, 0) == 0 };
    for driver in providers::Driver::ALL {
        for held in ["version", "catalog"] {
            let profile = tempfile::tempdir().unwrap();
            profile_with(profile.path(), false, false);
            let (cli, pids) = (profile.path().join("cli"), profile.path().join("pids"));
            let version = if held == "catalog" {
                "[ \"$1\" = --version ] && echo 'codex-cli 1.2.3 (Claude Code)' && exit\n"
            } else {
                ""
            };
            let hold = format!(
                "sleep 300 &\necho $$ $! > '{0}.new'\nmv '{0}.new' '{0}'\nwait\n",
                pids.display()
            );
            double::script(&cli, &format!("#!/bin/sh\n{version}{hold}"));
            let mut instance = double::instance(driver.id(), driver);
            instance.binary_path = Some(cli);
            cx.update(|cx| {
                cx.set_global(Settings::load(Some(profile.path())));
                let env = vec![
                    ("TERM".into(), "xterm".into()),
                    ("PATH".into(), "/usr/bin:/bin".into()),
                ];
                install_with(Some(profile.path().to_owned()), false, env, cx);
                probe(&instance, false, cx);
            });
            let until = |done: &dyn Fn() -> bool, bound: Duration| {
                let deadline = Instant::now() + bound;
                while !done() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                done()
            };
            assert!(until(&|| pids.exists(), Duration::from_secs(10)));
            let started: Vec<i32> = std::fs::read_to_string(&pids)
                .unwrap()
                .split_whitespace()
                .map(|pid| pid.parse().unwrap())
                .collect();
            assert!(started.iter().all(|pid| alive(*pid)));
            let asked = Instant::now();
            cx.update(shutdown);
            // chance-ok: the CLI holds for 300 s, so a quit that waits for it is far past this bound.
            assert!(asked.elapsed() < Duration::from_secs(5), "quit waited");
            assert!(
                until(
                    &|| started.iter().all(|pid| !alive(*pid)),
                    Duration::from_secs(5)
                ),
                "{driver:?} outlived quit while it held its {held}"
            );
        }
    }
}

/// A request thread can hold the bridge a moment longer than the app does. Letting go of it there
/// wakes nothing: the test scheduler refuses a wake from another thread.
#[gpui::test]
fn a_request_that_outlives_the_owner_wakes_nothing(cx: &mut gpui::TestAppContext) {
    let install = |cx: &mut App| install_with(None, false, Vec::new(), cx);
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        install(cx);
    });
    cx.run_until_parked();
    let bridge = cx.update(|cx| {
        let held = cx.global::<Assistant>().bridge.clone();
        install(cx);
        held
    });
    cx.run_until_parked();
    std::thread::spawn(move || drop(bridge)).join().unwrap();
    cx.run_until_parked();
    cx.update(shutdown);
}

#[test]
fn rebind_retry_applies_only_to_the_port_just_closed() {
    let now = Instant::now();
    assert_eq!(rebind_retry_for(38672, None, now), Duration::ZERO);
    assert_eq!(
        rebind_retry_for(38672, Some((38671, now)), now),
        Duration::ZERO
    );
    assert_eq!(rebind_retry_for(0, Some((0, now)), now), Duration::ZERO);
    let later = now + REBIND_MEMORY + Duration::from_millis(1);
    assert_eq!(
        rebind_retry_for(38672, Some((38672, now)), later),
        Duration::ZERO
    );
    assert_eq!(
        rebind_retry_for(38672, Some((38672, now)), now),
        REBIND_RETRY
    );
}

/// Switching External MCP off and immediately back on rebinds the same configured port even while
/// sibling threads spawn child processes that briefly inherit the old socket.
#[cfg(unix)]
#[gpui::test]
fn external_mcp_rebinds_after_close_while_sibling_threads_spawn_processes(
    cx: &mut gpui::TestAppContext,
) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct Spawners {
        stop: Arc<AtomicBool>,
        spawns: Arc<AtomicUsize>,
        threads: Vec<std::thread::JoinHandle<()>>,
    }
    impl Spawners {
        fn finish(mut self) -> usize {
            self.stop.store(true, Ordering::SeqCst);
            for handle in self.threads.drain(..) {
                handle.join().expect("sibling spawner thread panicked");
            }
            self.spawns.load(Ordering::SeqCst)
        }
    }
    impl Drop for Spawners {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            for handle in self.threads.drain(..) {
                let _ = handle.join();
            }
        }
    }

    let (reserved, port) = reserve_port();
    let profile = tempfile::tempdir().unwrap();
    let empty = tempfile::tempdir().unwrap();
    profile_with(profile.path(), false, true);
    let env: Vec<(OsString, OsString)> = vec![
        ("TERM".into(), "xterm".into()),
        ("EVB_MCP_PORT".into(), port.to_string().into()),
        ("PATH".into(), empty.path().into()),
    ];
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(profile.path())));
        install_with_reserved_listener(Some(profile.path().to_owned()), false, env, reserved, cx);
    });
    cx.run_until_parked();
    assert!(external_answers_health(cx));

    // macOS installs `true` at `/usr/bin/true`, Linux at `/bin/true` or `/usr/bin/true`;
    // picking the existing absolute path also stays independent of the app's empty PATH.
    let program = ["/usr/bin/true", "/bin/true"]
        .into_iter()
        .find(|path| std::path::Path::new(path).is_file())
        .expect("neither /usr/bin/true nor /bin/true exists");
    let stop = Arc::new(AtomicBool::new(false));
    let spawns = Arc::new(AtomicUsize::new(0));
    let threads = (0..8)
        .map(|_| {
            let stop = stop.clone();
            let spawns = spawns.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let status =
                        std::process::Command::new(program)
                            .status()
                            .unwrap_or_else(|error| {
                                panic!("sibling spawn of {program} failed: {error}")
                            });
                    assert!(
                        status.success(),
                        "sibling spawn of {program} exited with {status}"
                    );
                    spawns.fetch_add(1, Ordering::Relaxed);
                }
            })
        })
        .collect();
    let spawners = Spawners {
        stop,
        spawns,
        threads,
    };

    for round in 0..40 {
        cx.update(|cx| {
            cx.global_mut::<Assistant>().close_external();
            open_external(
                Box::new(|started, cx| {
                    if let Some(Err(error)) = started {
                        cx.global_mut::<Assistant>().guide.error = Some(error);
                    }
                }),
                cx,
            );
        });
        cx.run_until_parked();
        cx.read(|cx| {
            let state = cx.global::<Assistant>();
            assert!(
                state.external.is_some(),
                "rebind failed on round {round}: {:?}",
                state.guide.error
            );
        });
        assert!(
            external_answers_health(cx),
            "server not serving on round {round}"
        );
    }
    cx.update(shutdown);
    assert!(
        spawners.finish() > 0,
        "sibling threads must spawn child processes during the rebind loop"
    );
}

#[gpui::test]
fn idle_assistant_does_not_poll_and_retires_document_state_reactively(
    cx: &mut gpui::TestAppContext,
) {
    let profile = tempfile::tempdir().unwrap();
    profile_with(profile.path(), false, false);
    let (reserved, _port) = reserve_port();
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(profile.path())));
        install_with_reserved_listener(
            Some(profile.path().to_owned()),
            false,
            Vec::new(),
            reserved,
            cx,
        );
        let owner = DocumentTab {
            tab: "closed-tab".into(),
            document: None,
        };
        let assistant = cx.global_mut::<Assistant>();
        assistant
            .tab_choices
            .insert((owner, "codex".into()), models::Choice::default());
    });
    cx.run_until_parked();

    // Advancing the clock while nothing changes must not wake a background poller.
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    cx.read(|cx| {
        let assistant = cx.global::<Assistant>();
        assert_eq!(
            assistant.tab_choices.len(),
            1,
            "idle clock advance should not poll retire_documents"
        );
    });

    // Reactive retirement clears dead document state immediately with zero timer wait.
    cx.update(schedule_retire_documents);
    cx.run_until_parked();
    cx.read(|cx| {
        let assistant = cx.global::<Assistant>();
        assert!(assistant.tab_choices.is_empty());
    });
    cx.update(shutdown);
}

/// A readable but shared key must be rotated. A sharing lock prevents replacement.
#[cfg(windows)]
#[gpui::test]
fn a_blocked_token_replacement_turns_off_saved_external_access(cx: &mut gpui::TestAppContext) {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    let profile = tempfile::tempdir().unwrap();
    profile_with(profile.path(), false, true);
    let path = crate::assistant::token::path(profile.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let original = "a".repeat(64);
    std::fs::write(&path, &original).unwrap();
    let grant = std::process::Command::new("icacls")
        .arg(&path)
        .args(["/grant", "*S-1-1-0:(R)"])
        .output()
        .unwrap();
    assert!(grant.status.success(), "{grant:?}");
    let _held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)
        .unwrap();
    let (listener, port) = reserve_port();
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(profile.path())));
        install_with_reserved_listener(
            Some(profile.path().to_owned()),
            false,
            vec![("EVB_MCP_PORT".into(), port.to_string().into())],
            listener,
            cx,
        );
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let state = cx.global::<Assistant>();
        let active = &cx.global::<Settings>().active;
        assert!(state.external.is_none());
        assert!(!active.agent_mcp);
        assert_eq!(
            state.guide.error.as_deref(),
            Some(active.strings.text("settings.agentMcpTokenPrivate"))
        );
    });
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    cx.update(shutdown);
}

#[gpui::test]
fn guide_keeps_the_running_key_when_the_file_becomes_shared(cx: &mut gpui::TestAppContext) {
    let profile = tempfile::tempdir().unwrap();
    let (listener, port) = reserve_port();
    profile_with(profile.path(), false, true);
    let env = vec![
        ("TERM".into(), "xterm".into()),
        ("EVB_MCP_PORT".into(), port.to_string().into()),
        ("PATH".into(), profile.path().into()),
    ];
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(profile.path())));
        install_with_reserved_listener(Some(profile.path().to_owned()), false, env, listener, cx);
    });
    cx.run_until_parked();
    let path = crate::assistant::token::path(profile.path());
    let original = std::fs::read_to_string(&path).unwrap();
    #[cfg(windows)]
    {
        let grant = std::process::Command::new("icacls")
            .arg(&path)
            .args(["/grant", "*S-1-1-0:(R)"])
            .output()
            .unwrap();
        assert!(grant.status.success(), "{grant:?}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    cx.update(refresh_guide);
    cx.run_until_parked();
    cx.read(|cx| {
        let guide = &cx.global::<Assistant>().guide;
        assert_eq!(guide.snippets.len(), 3);
        assert!(
            guide
                .snippets
                .iter()
                .all(|(_, command)| command.contains(original.trim()))
        );
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    assert!(external_answers_health(cx));
    cx.update(shutdown);
}

#[cfg(unix)]
#[gpui::test]
fn external_mcp_off_after_busy_start_only_removes_a_verified_entry(cx: &mut gpui::TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    for key in ["private", "missing", "shared"] {
        let (owner, port) = reserve_port();
        let rig = Rig::new_on_port("", port, cx);
        let token = crate::assistant::token::ensure(rig.profile.path()).unwrap();
        let shell = cx.read(|cx| cx.global::<Assistant>().shell.clone());
        let cli = providers::codex_cli(&shell).unwrap();
        let launch = codex::launch(
            &std::env::current_exe().unwrap(),
            &format!("http://127.0.0.1:{port}"),
        );
        cli.register("evb_viewer_dev", &launch, &token).unwrap();
        let before = rig.codex_config();
        assert!(before.contains("[mcp_servers.evb_viewer_dev]"));
        cx.update(|cx| Settings::set_preference(PreferenceEdit::AgentMcp(true), cx));
        cx.run_until_parked();
        cx.read(|cx| {
            assert!(cx.global::<Settings>().active.agent_mcp);
            let state = cx.global::<Assistant>();
            assert!(state.external.is_none() && state.guide.error.is_some());
        });
        match key {
            "missing" => std::fs::remove_file(rig.token()).unwrap(),
            "shared" => {
                std::fs::set_permissions(rig.token(), std::fs::Permissions::from_mode(0o644))
                    .unwrap()
            }
            _ => {}
        }
        let bytes = std::fs::read(rig.token()).ok();
        cx.update(end_external);
        cx.run_until_parked();
        rig.assert_off(cx);
        assert_eq!(std::fs::read(rig.token()).ok(), bytes);
        let notice = cx.read(|cx| cx.global::<Assistant>().guide.error.clone());
        if key == "private" {
            assert!(
                !rig.codex_config().contains("evb_viewer_dev"),
                "own entry remained after a busy start"
            );
            assert!(rig.codex_config().contains("[mcp_servers.github]"));
            assert!(notice.is_none());
        } else {
            assert_eq!(rig.codex_config(), before);
            assert!(
                notice.is_some_and(|text| text.contains("evb_viewer_dev")),
                "no retained-entry notice for {key} key"
            );
        }
        cx.update(shutdown);
        drop(owner);
    }
}

#[cfg(unix)]
#[gpui::test]
fn external_mcp_ready_updates_the_guide_in_another_window(cx: &mut gpui::TestAppContext) {
    let rig = Rig::new("", cx);
    let other: AnyWindowHandle = cx.add_window(|_, _| gpui::Empty).into();
    other
        .update(cx, |_, window, cx| {
            crate::assistant::panel::open_guide(window, cx)
        })
        .unwrap();
    cx.run_until_parked();
    rig.ask(cx);
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();
    let token = std::fs::read_to_string(rig.token()).unwrap();
    cx.read(|cx| {
        let state = cx.global::<Assistant>();
        assert!(state.guides.contains_key(&other.window_id().as_u64()));
        assert_eq!(state.guide.registration, Some(Registration::Configured));
        assert_eq!(state.guide.snippets.len(), 3);
        assert!(
            state
                .guide
                .snippets
                .iter()
                .all(|(_, command)| command.contains(token.trim())),
            "ready guide still has pre-start commands"
        );
    });
    let calls = std::fs::read_to_string(rig.codex_home.path().join("calls.log")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.starts_with("mcp add "))
            .count(),
        1
    );
    cx.update(shutdown);
}
