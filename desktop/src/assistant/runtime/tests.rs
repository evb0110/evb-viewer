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

/// Enabling and disabling External MCP from Settings: confirmed in the guide,
/// registered in a disposable `CODEX_HOME` through the CLI double, removed
/// only when it is EVB's, and put back when the user cancels.
#[cfg(unix)]
#[gpui::test]
fn external_mcp_changes_are_confirmed_and_register_with_codex(cx: &mut gpui::TestAppContext) {
    let codex_home = tempfile::tempdir().unwrap();
    std::fs::write(
        codex_home.path().join("config.toml"),
        "[mcp_servers.github]\ncommand = \"gh\"\n",
    )
    .unwrap();
    let free = free_port();
    let empty = tempfile::tempdir().unwrap();
    // Only the double: the owner's ~/.codex is never read or written.
    let mut env = crate::assistant::providers::double::npm(empty.path());
    env.push(("CODEX_HOME".into(), codex_home.path().into()));
    env.push(("EVB_MCP_PORT".into(), free.to_string().into()));
    let profile = tempfile::tempdir().unwrap();
    profile_with(profile.path(), false, false);
    cx.update(|cx| {
        cx.set_global(Settings::load(Some(profile.path())));
        install_with(Some(profile.path().to_owned()), false, env, cx);
        assert!(!empty.path().join("invocations").exists());
        Settings::set_agent_mcp(true, cx);
        assert!(
            !empty.path().join("invocations").exists(),
            "no shell on the UI thread"
        );
    });
    cx.run_until_parked();
    cx.read(|cx| {
        let state = cx.global::<Assistant>();
        assert_eq!(state.pending, Some(Pending::Enable));
        assert!(
            state.external.is_none(),
            "nothing starts before the user allows it"
        );
    });
    assert!(!serves_http(free));
    // Cancel puts the setting back.
    cx.update(|cx| answer(false, cx));
    cx.run_until_parked();
    cx.read(|cx| {
        assert!(!cx.global::<Settings>().active.agent_mcp);
        assert!(cx.global::<Assistant>().pending.is_none());
    });
    // Allow starts the server and registers EVB's entry.
    cx.update(|cx| Settings::set_agent_mcp(true, cx));
    cx.run_until_parked();
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();
    let config = std::fs::read_to_string(codex_home.path().join("config.toml")).unwrap();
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
    assert!(serves_http(free));
    cx.read(|cx| {
        assert_eq!(
            cx.global::<Assistant>().guide.registration,
            Some(Registration::Configured)
        )
    });
    // Disable, confirmed: the entry goes, the user's server stays, the port closes.
    cx.update(|cx| Settings::set_agent_mcp(false, cx));
    cx.run_until_parked();
    cx.read(|cx| assert_eq!(cx.global::<Assistant>().pending, Some(Pending::Disable)));
    assert!(serves_http(free), "the server runs until the user confirms");
    cx.update(|cx| answer(true, cx));
    cx.run_until_parked();
    let config = std::fs::read_to_string(codex_home.path().join("config.toml")).unwrap();
    assert!(
        !config.contains("evb_viewer_dev") && config.contains("[mcp_servers.github]"),
        "{config}"
    );
    assert!(!serves_http(free));
    assert_eq!(
        std::fs::read(empty.path().join("invocations")).unwrap(),
        b"x"
    );
    cx.update(shutdown);
}
