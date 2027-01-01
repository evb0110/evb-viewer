//! The two loopback MCP servers of `mcpServer.ts`. The external server is
//! the opt-in service for clients the user configures: the persistent token
//! of `token.rs`, a distinct default name and port per product, or
//! `EVB_MCP_PORT`. The embedded server exists while an assistant chat needs
//! it: an ephemeral port, and one token per provider process. Requests capture the
//! current turn at admission. Both refuse browser-originated requests.
use super::{
    http::{self, Cancel, Handler, Request, Response},
    mcp::{self, Caller, Context, Identity},
    scope::Scopes,
    token,
    workspace::Workspace,
};
use serde_json::json;
use std::{io, path::Path, sync::Arc, time::Duration};

pub const PACKAGED_PORT: u16 = 38671;
pub const DEVELOPMENT_PORT: u16 = 38672;
const NEXT_PORT: u16 = 38673;
/// `ASSISTANT_MCP_SERVER_NAME`: Codex keys its server table by it.
pub const EMBEDDED_NAME: &str = "evb_viewer_embedded_v4";

fn external(packaged: bool, product: &str) -> (&'static str, u16) {
    match (packaged, product) {
        (false, _) => ("evb_viewer_dev", DEVELOPMENT_PORT),
        (true, crate::version::NEXT_NAME) => ("evb_viewer_next", NEXT_PORT),
        (true, _) => ("evb_viewer", PACKAGED_PORT),
    }
}

pub fn identity(port: u16, embedded: bool, profile: Option<&Path>) -> Identity {
    let app = crate::version::product_name().to_owned();
    let packaged = crate::version::is_packaged();
    Identity {
        name: if embedded {
            EMBEDDED_NAME
        } else {
            external(packaged, &app).0
        }
        .into(),
        title: if embedded {
            format!("{app} Assistant")
        } else {
            app.clone()
        },
        app_name: app,
        version: crate::version::APP_VERSION.into(),
        is_packaged: packaged,
        user_data_path: profile.map(|p| p.to_string_lossy().into_owned()),
        port,
    }
}

/// `EVB_MCP_PORT` when it is an integer in 1..=65535, else the default.
pub fn configured_port(value: Option<&str>) -> u16 {
    let default = external(
        crate::version::is_packaged(),
        crate::version::product_name(),
    )
    .1;
    value
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|p| *p >= 1)
        .unwrap_or(default)
}

enum Auth {
    Bearer(String),
    Scoped(Scopes),
}

struct McpHandler {
    identity: Identity,
    workspace: Arc<dyn Workspace>,
    auth: Auth,
}

fn bearer(request: &Request) -> Option<&str> {
    request
        .header("authorization")?
        .strip_prefix("Bearer ")
        .filter(|t| !t.is_empty())
}

fn equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl McpHandler {
    fn caller(&self, request: &Request) -> Option<Caller> {
        let presented = bearer(request)?;
        match &self.auth {
            Auth::Bearer(token) => {
                equal(presented.as_bytes(), token.as_bytes()).then_some(Caller::External)
            }
            Auth::Scoped(scopes) => scopes.authenticate(presented).map(Caller::Internal),
        }
    }
}

impl Handler for McpHandler {
    fn handle(&self, request: Request, cancel: &Cancel) -> Response {
        let unauthorized = || Response::json(401, &json!({"error": "Unauthorized."}));
        if ["origin", "referer", "sec-fetch-site"]
            .iter()
            .any(|h| request.header(h).is_some())
        {
            return Response::json(
                403,
                &json!({"error": "Browser-origin MCP requests are not allowed."}),
            );
        }
        if request.method == "GET" && request.path == "/health" {
            return match self.caller(&request) {
                Some(_) => Response::json(200, &self.identity.health()),
                None => unauthorized(),
            };
        }
        if request.method != "POST" {
            return Response::json(
                405,
                &json!({"error": "Only POST JSON-RPC requests are supported."}),
            );
        }
        let Some(caller) = self.caller(&request) else {
            return unauthorized();
        };
        let cx = Context {
            identity: &self.identity,
            caller,
            workspace: &*self.workspace,
            cancel,
        };
        let response = match mcp::process_body(&request.body, &cx) {
            (status, Some(body)) => Response::json(status, &body),
            (_, None) => Response::accepted(),
        };
        // A batch may still contain an earlier read when the turn ends during a later one.
        match cx.check_live() {
            Ok(()) => response,
            Err(error) => Response::json(403, &json!({"error": error})),
        }
    }
}

pub struct Running {
    pub server: http::Server,
    pub(super) token: Option<String>,
}

impl Running {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.server.port())
    }

    #[cfg(test)]
    pub fn answers_health(&self) -> bool {
        if !self.server.state().is_serving() {
            return false;
        }
        let Some(token) = self.token.as_deref() else {
            return false;
        };
        let port = self.server.port();
        let auth = format!("Bearer {token}");
        let Ok((200, body)) = http::get(
            port,
            "/health",
            &[("Authorization", auth.as_str())],
            Duration::from_secs(5),
        ) else {
            return false;
        };
        let Ok(health) = serde_json::from_slice::<serde_json::Value>(&body) else {
            return false;
        };
        let expected = identity(port, false, None);
        health["name"] == expected.name
            && health["port"] == port
            && health["appName"] == expected.app_name
    }
}

/// The external server: `EVB_MCP_TOKEN` when set, else the profile's token. It serves until `access`
/// is cancelled. When `rebind_retry` is non-zero, `AddrInUse` on a fixed port is retried for up to
/// that duration so an immediate reopen after closing the same port outlives a spawning child's
/// inherited socket.
pub fn start_external(
    access: &Cancel,
    profile: &Path,
    port: u16,
    rebind_retry: Duration,
    configured_token: Option<String>,
    workspace: Arc<dyn Workspace>,
) -> io::Result<Running> {
    start_external_inner(
        access,
        profile,
        port,
        rebind_retry,
        configured_token,
        workspace,
        None,
    )
}

#[cfg(test)]
pub fn start_external_with_listener(
    access: &Cancel,
    profile: &Path,
    port: u16,
    rebind_retry: Duration,
    configured_token: Option<String>,
    workspace: Arc<dyn Workspace>,
    reserved: Option<std::net::TcpListener>,
) -> io::Result<Running> {
    start_external_inner(
        access,
        profile,
        port,
        rebind_retry,
        configured_token,
        workspace,
        reserved,
    )
}

fn start_external_inner(
    access: &Cancel,
    profile: &Path,
    port: u16,
    rebind_retry: Duration,
    configured_token: Option<String>,
    workspace: Arc<dyn Workspace>,
    #[cfg_attr(not(test), allow(unused_variables))] reserved: Option<std::net::TcpListener>,
) -> io::Result<Running> {
    let token = token::external(profile, configured_token);
    #[cfg(windows)]
    let token = token.map_err(|error| io::Error::other(token::windows::TokenStorage(error)));
    let token = token?;
    if access.is_cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let identity = identity(port, false, Some(profile));
    let served = identity.clone();
    let bearer = token.clone();
    let make_handler = move |port| -> Arc<dyn http::Handler> {
        Arc::new(McpHandler {
            identity: Identity { port, ..served },
            workspace,
            auth: Auth::Bearer(bearer),
        })
    };
    #[cfg(test)]
    let server = match reserved {
        Some(listener) if listener.local_addr().is_ok_and(|addr| addr.port() == port) => {
            http::Server::bind_listener(access.clone(), listener, make_handler)?
        }
        _ => http::Server::bind_until_retrying(access.clone(), port, rebind_retry, make_handler)?,
    };
    #[cfg(not(test))]
    let server =
        http::Server::bind_until_retrying(access.clone(), port, rebind_retry, make_handler)?;
    Ok(Running {
        server,
        token: Some(token),
    })
}

pub fn start_embedded(
    scopes: Scopes,
    workspace: Arc<dyn Workspace>,
    profile: Option<&Path>,
) -> io::Result<Running> {
    let base = identity(0, true, profile);
    let served = base.clone();
    let server = http::Server::bind(0, move |port| {
        Arc::new(McpHandler {
            identity: Identity { port, ..served },
            workspace,
            auth: Auth::Scoped(scopes),
        })
    })?;
    Ok(Running {
        server,
        token: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::{
        scope::Binding,
        workspace::double::{Fake, tab},
    };
    use std::time::Duration;

    const T: Duration = Duration::from_secs(5);

    fn rpc(
        port: u16,
        token: &str,
        method: &str,
        params: serde_json::Value,
    ) -> (u16, serde_json::Value) {
        let auth = format!("Bearer {token}");
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let (status, body) = http::post(
            port,
            "/",
            &[("Authorization", &auth)],
            body.to_string().as_bytes(),
            T,
        )
        .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    #[test]
    fn next_registration_can_coexist_with_electron_and_development() {
        assert_eq!(
            external(true, crate::version::NEXT_NAME),
            ("evb_viewer_next", 38673)
        );
        assert_eq!(external(true, "EVB Viewer"), ("evb_viewer", 38671));
        assert_eq!(
            external(false, crate::version::NEXT_NAME),
            ("evb_viewer_dev", 38672)
        );
    }

    #[test]
    fn external_server_authenticates_identifies_and_releases_its_port() {
        let profile = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::new(vec![tab("tab-a", "a.pdf", "r1")]));
        let access = Cancel::default();
        let running = start_external(
            &access,
            profile.path(),
            0,
            Duration::ZERO,
            None,
            fake.clone(),
        )
        .unwrap();
        let port = running.server.port();
        let token = token::ensure(profile.path()).unwrap();
        assert_eq!(rpc(port, "wrong", "ping", json!({})).0, 401);
        let (status, _) = http::post(port, "/", &[], b"{}", T).unwrap();
        assert_eq!(status, 401);
        let (status, _) = http::post(
            port,
            "/",
            &[
                ("Authorization", &format!("Bearer {token}")),
                ("Origin", "https://example.com"),
            ],
            b"{}",
            T,
        )
        .unwrap();
        assert_eq!(status, 403);
        let (status, health) = http::get(
            port,
            "/health",
            &[("Authorization", &format!("Bearer {token}"))],
            T,
        )
        .unwrap();
        assert_eq!(status, 200);
        let health: serde_json::Value = serde_json::from_slice(&health).unwrap();
        assert_eq!(health["name"], "evb_viewer_dev");
        assert_eq!(health["port"], port);
        assert_eq!(http::get(port, "/health", &[], T).unwrap().0, 401);
        let (status, init) = rpc(port, &token, "initialize", json!({}));
        assert_eq!(status, 200);
        assert_eq!(init["result"]["serverInfo"]["name"], "evb_viewer_dev");
        let (_, docs) = rpc(
            port,
            &token,
            "tools/call",
            json!({"name": "evb_viewer_open_documents"}),
        );
        assert_eq!(docs["result"]["structuredContent"]["documentCount"], 1);
        running.server.stop();
        let state = running.server.state();
        assert!(!state.is_serving() && state.is_closed());
        // Disabled then enabled again: same token, served again.
        let running = start_external(
            &Cancel::default(),
            profile.path(),
            0,
            Duration::ZERO,
            None,
            fake,
        )
        .unwrap();
        assert_eq!(rpc(running.server.port(), &token, "ping", json!({})).0, 200);
    }

    #[test]
    fn embedded_server_accepts_only_issued_conversation_tokens() {
        let fake = Arc::new(Fake::new(vec![
            tab("tab-a", "a.pdf", "r1"),
            tab("tab-b", "b.pdf", "r1"),
        ]));
        let scopes = Scopes::default();
        let running = start_embedded(scopes.clone(), fake.clone(), None).unwrap();
        let port = running.server.port();
        let a = scopes.issue("chat-a").unwrap();
        let b = scopes.issue("chat-b").unwrap();
        let guard = fake.view.lock().unwrap().tab("tab-b").unwrap().guard();
        scopes.bind(Binding {
            leave_unsaved: false,
            session: "chat-b".into(),
            turn: scopes.next_turn(),
            window: 1,
            guard,
        });
        assert_eq!(
            rpc(
                port,
                &crate::assistant::token::generate().unwrap(),
                "ping",
                json!({})
            )
            .0,
            401
        );
        let (_, idle) = rpc(
            port,
            &a,
            "tools/call",
            json!({"name": "evb_workspace_snapshot"}),
        );
        assert!(
            idle["result"]["structuredContent"]["message"]
                .as_str()
                .unwrap()
                .contains("No active assistant turn")
        );
        let (_, seen) = rpc(
            port,
            &b,
            "tools/call",
            json!({"name": "evb_workspace_snapshot"}),
        );
        assert_eq!(seen["result"]["structuredContent"]["activeTabId"], "tab-b");
        let (_, init) = rpc(port, &b, "initialize", json!({}));
        assert_eq!(init["result"]["serverInfo"]["name"], EMBEDDED_NAME);
        scopes.revoke_session("chat-b");
        assert_eq!(rpc(port, &b, "ping", json!({})).0, 401);
    }

    #[test]
    fn port_override_follows_the_electron_rule() {
        assert_eq!(configured_port(Some("40001")), 40001);
        assert_eq!(configured_port(Some("0")), DEVELOPMENT_PORT);
        assert_eq!(configured_port(Some("70000")), DEVELOPMENT_PORT);
        assert_eq!(configured_port(None), DEVELOPMENT_PORT);
    }
}
