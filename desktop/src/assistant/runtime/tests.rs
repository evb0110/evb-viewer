//! The four combinations of the two opt-ins, observed from outside: which
//! loopback ports accept connections and whether a provider or the embedded
//! server exists.
use super::*;
use std::net::TcpStream;

fn profile_with(dir: &std::path::Path, assistant: bool, mcp: bool) {
    let settings = serde_json::json!({"version": 2, "assistantPanelEnabled": assistant, "agentMcpEnabled": mcp});
    std::fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
}

fn listening(port: u16) -> bool {
    TcpStream::connect(("127.0.0.1", port)).is_ok()
}

#[gpui::test]
fn the_four_opt_in_combinations_start_only_what_they_name(cx: &mut gpui::TestAppContext) {
    // A free port: the variable follows Electron's rule, which refuses 0.
    let free = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    // SAFETY: only this test reads the variable, before any thread uses it.
    unsafe { std::env::set_var("EVB_MCP_PORT", free.to_string()) };
    for (assistant, mcp) in [(false, false), (true, false), (false, true), (true, true)] {
        let profile = tempfile::tempdir().unwrap();
        profile_with(profile.path(), assistant, mcp);
        let port = cx.update(|cx| {
            cx.set_global(Settings::load(Some(profile.path())));
            install(Some(profile.path().to_owned()), false, cx);
            let state = cx.global::<Assistant>();
            assert_eq!(enabled(cx), assistant, "{assistant} {mcp}");
            assert_eq!(
                state.external.is_some(),
                mcp,
                "{assistant} {mcp}: {:?}",
                state.external_error
            );
            // Reading never starts a provider or the embedded server.
            assert!(state.chats.is_none());
            assert!(state.embedded.lock().unwrap().is_none());
            state.external.as_ref().map(|r| r.server.port())
        });
        assert!(port.is_none_or(|p| p == free));
        if let Some(port) = port {
            assert!(listening(port));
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
            assert!(!listening(port));
        } else {
            assert!(!profile.path().join("agent-mcp").exists());
        }
        cx.update(shutdown);
    }
    unsafe { std::env::remove_var("EVB_MCP_PORT") };
}
