//! Claude through the separately installed `claude` CLI and its documented
//! stdio interface (AS5): `--print` with stream-json input and output. The
//! Electron SDK path is not ported and no Node runtime ships. Restrictions
//! match the SDK session: no built-in tools (`--tools ""`), only EVB's
//! embedded server (`--strict-mcp-config`), only its seven assistant tools
//! allowed and its other tools removed, no user or project settings, and
//! permissions that never prompt (`dontAsk`, as the SDK session). The bearer
//! token reaches the CLI through `EVB_MCP_TOKEN`; the MCP configuration
//! names the variable, so no token appears in the arguments. The `init`
//! event's tool list is checked before the first message, and a session
//! that exposes anything else is refused. Stop is the CLI's interrupt
//! control request; resume is `--resume` with the session id.
use super::{Event, Events, Session, Start};
use crate::assistant::process::{Children, Line, Provider, Spec, last_words, receive_before};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

/// Our MCP server's name inside Claude; tools become `mcp__evb__<tool>`.
const SERVER: &str = "evb";

pub fn allowed_tools() -> Vec<String> {
    crate::assistant::mcp::contract()
        .assistant_tools
        .iter()
        .map(|t| format!("mcp__{SERVER}__{t}"))
        .collect()
}

/// The embedded server's tools that are not assistant tools.
pub fn disallowed_tools() -> Vec<String> {
    let contract = crate::assistant::mcp::contract();
    contract
        .tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .filter(|name| !contract.assistant_tools.iter().any(|a| a == name))
        .map(|name| format!("mcp__{SERVER}__{name}"))
        .collect()
}

pub fn args(start: &Start) -> Vec<String> {
    let config = json!({"mcpServers": {SERVER: {"type": "http", "url": start.mcp_url,
        "headers": {"Authorization": "Bearer ${EVB_MCP_TOKEN}"}}}});
    let mut args: Vec<String> = [
        "--print",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--strict-mcp-config",
        "--setting-sources",
        "",
        "--permission-mode",
        "dontAsk",
        "--tools",
        "",
    ]
    .map(str::to_owned)
    .into();
    args.push("--mcp-config".into());
    args.push(config.to_string());
    args.push("--allowedTools".into());
    args.push(allowed_tools().join(","));
    // Electron's SDK session lists the server's other tools and denies them
    // at use (`canUseTool`); the CLI removes them from the session instead.
    args.push("--disallowedTools".into());
    args.push(disallowed_tools().join(","));
    // As the SDK's `claude_code` preset with `append`.
    args.push("--append-system-prompt".into());
    args.push(super::role_argument());
    // Model, effort and Fast mode are fixed for the process, as for the
    // SDK query; a change starts a new process that resumes the session.
    let settings = &start.settings;
    if let Some(model) = &settings.model {
        args.push("--model".into());
        args.push(model.clone());
    }
    if let Some(effort) = &settings.effort {
        args.push("--effort".into());
        args.push(effort.clone());
    }
    if settings.tier.as_deref() == Some("fast") {
        args.push("--settings".into());
        args.push(json!({"fastMode": true}).to_string());
    }
    if let Some(resume) = &start.resume {
        args.push("--resume".into());
        args.push(resume.clone());
    }
    // Instance flags that would undo a restriction are refused at setup.
    args.extend(start.launch.launch_args.iter().cloned());
    args
}

/// `CLAUDE_RESERVED_FLAGS`: launch arguments that could widen the session.
pub fn refuse_reserved(args: &[String]) -> Result<(), String> {
    const RESERVED: &[&str] = &[
        "tools",
        "allowedtools",
        "allowed-tools",
        "disallowedtools",
        "disallowed-tools",
        "permission-mode",
        "permission-prompt-tool",
        "dangerously-skip-permissions",
        "allow-dangerously-skip-permissions",
        "mcp-config",
        "strict-mcp-config",
        "settings",
        "setting-sources",
        "add-dir",
        "system-prompt",
        "system-prompt-file",
        "append-system-prompt",
        "append-system-prompt-file",
        "plugin-dir",
        "agents",
        "resume",
        "continue",
        "session-id",
        "fork-session",
        "print",
        "output-format",
        "input-format",
        "model",
        "effort",
    ];
    for arg in args {
        let Some(name) = arg.strip_prefix("--") else {
            if arg.starts_with('-') {
                return Err(format!("Unsupported Claude launch argument {arg}."));
            }
            continue;
        };
        let name = name
            .split('=')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if RESERVED.contains(&name.as_str()) {
            return Err(format!("Unsupported Claude launch argument --{name}."));
        }
    }
    Ok(())
}

#[derive(Default)]
struct State {
    busy: bool,
    interrupting: bool,
    next_request: u64,
}

pub struct Claude {
    provider: Arc<Mutex<Provider>>,
    state: Arc<Mutex<State>>,
}

pub fn start(start: Start, events: Events) -> Result<Claude, String> {
    refuse_reserved(&start.launch.launch_args)?;
    let mut env = start.launch.env.clone();
    env.push(("EVB_MCP_TOKEN".into(), start.mcp_token.clone().into()));
    let (lines, received) = mpsc::channel();
    let provider = Provider::spawn(
        Spec {
            diagnostics: start.launch.diagnostics.clone(),
            program: &start.launch.program,
            args: args(&start).into_iter().map(Into::into).collect(),
            env,
            cwd: start.cwd,
            within: Some(start.within),
        },
        lines,
    )
    .map_err(|e| format!("Claude could not start: {e}"))?;
    let provider = Arc::new(Mutex::new(provider));
    let state: Arc<Mutex<State>> = Arc::default();
    let (ready, ready_wait) = mpsc::channel();
    let pump_state = state.clone();
    let weak = Arc::downgrade(&provider);
    thread::Builder::new()
        .name("evb-claude-events".into())
        .spawn(move || pump(received, weak, pump_state, events, ready))
        .map_err(|e| e.to_string())?;
    // The CLI announces its session only once it reads the first message,
    // so the tool check happens on the first `init`, before any reply.
    let _ = ready_wait;
    Ok(Claude { provider, state })
}

fn text_blocks(message: &Value) -> String {
    message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("")
}

/// Whether the CLI ended because the session to resume is not there: its files were removed, or the
/// instance has another folder now. Older versions say it on stderr only.
fn session_lost(message: &Value) -> bool {
    let named = |text: &Value| text.as_str().is_some_and(names_lost_session);
    message["startup_failure_reason"] == "resume_target_not_found"
        || message["errors"]
            .as_array()
            .is_some_and(|all| all.iter().any(named))
}

fn names_lost_session(text: &str) -> bool {
    text.contains("No conversation found with session ID")
}

fn retry(message: &Value) -> super::Retry {
    super::Retry {
        attempt: message["attempt"].as_u64().unwrap_or(1).max(1),
        max: message["max_retries"].as_u64().unwrap_or(1).max(1),
        status: message["error_status"].as_u64(),
    }
}

fn pump(
    received: mpsc::Receiver<Line>,
    provider: std::sync::Weak<Mutex<Provider>>,
    state: Arc<Mutex<State>>,
    events: Events,
    _ready: mpsc::Sender<()>,
) {
    let allowed = allowed_tools();
    let kill = |reason: String| {
        if let Some(provider) = provider.upgrade() {
            provider.lock().unwrap().stop(Duration::ZERO);
        }
        reason
    };
    let mut checked = false;
    let mut current_message_id: Option<String> = None;
    let tool = |b: &Value| {
        let name = b["name"].as_str().unwrap_or("tool");
        super::tool_event(b["id"].as_str(), name, &b["input"])
    };
    let mut retrying = false;
    let reason = loop {
        let message = match crate::assistant::process::message(&received, &provider, "Claude") {
            Ok(message) => message,
            Err(reason) if !checked && names_lost_session(&reason) => {
                let _ = events.send(Event::SessionLost);
                return;
            }
            Err(reason) => break kill(reason),
        };
        let event = match message["type"].as_str().unwrap_or_default() {
            "system" if message["subtype"] == "init" => {
                let tools: Vec<String> = message["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|t| t.as_str().map(str::to_owned))
                    .collect();
                let unexpected: Vec<&String> =
                    tools.iter().filter(|t| !allowed.contains(t)).collect();
                if !unexpected.is_empty() {
                    let names = unexpected
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    break kill(format!(
                        "Claude exposed tools outside EVB Viewer ({names}); the session was refused."
                    ));
                }
                let connected = message["mcp_servers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|s| s["name"] == SERVER && s["status"] == "connected");
                if !connected {
                    break kill("Claude could not reach EVB Viewer's tools.".into());
                }
                checked = true;
                match message["session_id"].as_str() {
                    Some(id) => Event::Resumable(id.to_owned()),
                    None => continue,
                }
            }
            "result"
                if !checked
                    && (session_lost(&message) || names_lost_session(&last_words(&provider))) =>
            {
                let _ = events.send(Event::SessionLost);
                return;
            }
            _ if !checked => {
                break kill(
                    "Claude replied before reporting its tools; the session was refused.".into(),
                );
            }
            "system" if message["subtype"] == "api_retry" => {
                retrying = true;
                Event::Retrying(Some(retry(&message)))
            }
            "stream_event" => {
                let event = &message["event"];
                if event["type"] == "message_start" {
                    current_message_id = event["message"]["id"].as_str().map(str::to_owned);
                    if !std::mem::take(&mut retrying) {
                        continue;
                    }
                    Event::Retrying(None)
                } else if event["type"] == "message_stop" {
                    current_message_id = None;
                    continue;
                } else if event["type"] == "content_block_delta"
                    && event["delta"]["type"] == "text_delta"
                {
                    Event::Delta {
                        item_id: current_message_id.clone(),
                        text: event["delta"]["text"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    }
                } else if event["type"] == "content_block_start"
                    && event["content_block"]["type"] == "tool_use"
                {
                    tool(&event["content_block"])
                } else {
                    continue;
                }
            }
            // Claude returns a tool's result as the next user message.
            "user" => {
                for block in message["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|b| b["type"] == "tool_result")
                {
                    let event = super::tool_done_event(
                        block["tool_use_id"].as_str(),
                        Some(block["is_error"] == true),
                        None,
                        &block["content"],
                    );
                    if events.send(event).is_err() {
                        return;
                    }
                }
                continue;
            }
            "assistant" => {
                if let Some(arr) = message["message"]["content"].as_array() {
                    for b in arr {
                        if b["type"] == "tool_use" && events.send(tool(b)).is_err() {
                            return;
                        }
                    }
                }
                let text = text_blocks(&message["message"]);
                if text.is_empty() {
                    continue;
                }
                let item_id =
                    assistant_message_id(&message["message"], current_message_id.as_deref());
                Event::Message { item_id, text }
            }
            "result" => {
                current_message_id = None;
                let mut s = state.lock().unwrap();
                s.busy = false;
                let interrupted = std::mem::take(&mut s.interrupting);
                drop(s);
                if interrupted {
                    Event::Interrupted
                } else if message["is_error"] == true {
                    let text = message["result"]
                        .as_str()
                        .or_else(|| message["subtype"].as_str())
                        .unwrap_or("The Claude turn failed.");
                    Event::Failed(text.to_owned())
                } else {
                    Event::Done
                }
            }
            _ => continue,
        };
        if events.send(event).is_err() {
            return;
        }
    };
    let _ = events.send(Event::Exited(reason));
}

impl Session for Claude {
    fn send(&mut self, turn: &super::Turn) -> Result<(), String> {
        let mut content = vec![json!({"type": "text", "text": turn.prompt()})];
        for image in &turn.images {
            if !matches!(
                image.mime.as_str(),
                "image/jpeg" | "image/png" | "image/gif" | "image/webp"
            ) {
                return Err("Claude Assistant accepts PNG, JPEG, GIF, or WebP images.".into());
            }
            content.push(json!({"type": "image", "source": {"type": "base64",
                "media_type": image.mime, "data": image.base64}}));
        }
        self.state.lock().unwrap().busy = true;
        let message = json!({"type": "user", "message": {"role": "user", "content": content}});
        let written = self
            .provider
            .lock()
            .unwrap()
            .write_line(&message.to_string());
        match written {
            // The CLI has ended, and its last output says why (`pump`).
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
            other => other.map_err(|e| format!("Claude stopped reading: {e}")),
        }
    }

    fn interrupt(&mut self) -> Result<(), String> {
        let id = {
            let mut state = self.state.lock().unwrap();
            if !state.busy {
                return Ok(());
            }
            state.interrupting = true;
            state.next_request += 1;
            state.next_request
        };
        let request = json!({"type": "control_request", "request_id": format!("evb-{id}"),
            "request": {"subtype": "interrupt"}});
        self.provider
            .lock()
            .unwrap()
            .write_line(&request.to_string())
            .map_err(|e| format!("Claude stopped reading: {e}"))
    }

    fn stop(&mut self) {
        self.provider
            .lock()
            .unwrap()
            .stop(Duration::from_millis(500));
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.provider.lock().unwrap().id())
    }
}

impl Drop for Claude {
    fn drop(&mut self) {
        self.provider.lock().unwrap().stop(Duration::ZERO);
    }
}

/// The models Claude Code reports in its `initialize` control response, as
/// the SDK's `initializationResult` reads them: no prompt is sent, so no
/// model turn runs, and no session is written.
pub fn probe(
    launch: super::Launch,
    cwd: &std::path::Path,
    within: &Children,
) -> Result<super::Report, String> {
    refuse_reserved(&launch.launch_args)?;
    let mut args: Vec<std::ffi::OsString> = [
        "--print",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--strict-mcp-config",
        "--setting-sources",
        "",
        "--permission-mode",
        "dontAsk",
        "--tools",
        "",
        "--no-session-persistence",
    ]
    .map(Into::into)
    .into();
    args.extend(launch.launch_args.iter().map(Into::into));
    let (lines, received) = mpsc::channel();
    let mut provider = Provider::spawn(
        Spec {
            diagnostics: launch.diagnostics.clone(),
            program: &launch.program,
            args,
            env: launch.env.clone(),
            cwd,
            within: Some(within),
        },
        lines,
    )
    .map_err(|e| format!("Claude could not start: {e}"))?;
    let request = json!({"type": "control_request", "request_id": "evb-models",
        "request": {"subtype": "initialize"}});
    let result = (|| {
        provider
            .write_line(&request.to_string())
            .map_err(|e| format!("Claude stopped reading: {e}"))?;
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let line = match receive_before(&received, deadline) {
                Ok(Line::Text(line)) => line,
                Ok(Line::Oversized) => continue,
                Ok(Line::Closed) | Err(_) => {
                    return Err("Claude did not report its models.".to_owned());
                }
            };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message["type"] == "control_response"
                && message["response"]["request_id"] == "evb-models"
            {
                if message["response"]["subtype"] == "error" {
                    return Err(message["response"]["error"]
                        .as_str()
                        .unwrap_or("Claude did not report its models.")
                        .to_owned());
                }
                let report = &message["response"]["response"];
                return Ok(super::Report {
                    models: crate::assistant::models::claude(&report["models"]),
                    auth: super::account::claude(&report["account"], &launch),
                    email: None,
                });
            }
        }
    })();
    provider.stop(Duration::ZERO);
    result
}

/// Maps Claude's flushed `assistant` message ID back to the streamed message ID.
/// When a stream is cut mid-response, Claude CLI emits `msg_cut_<id>` for the
/// abandoned partial text; stripping that prefix lets the timeline finalize the
/// streamed bubble in place instead of appending a duplicate copy.
fn assistant_message_id(message: &Value, current: Option<&str>) -> Option<String> {
    message["id"]
        .as_str()
        .map(|id| id.strip_prefix("msg_cut_").unwrap_or(id).to_owned())
        .or_else(|| current.map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_arguments_cannot_widen_the_session() {
        assert!(refuse_reserved(&["--max-turns".into(), "4".into()]).is_ok());
        for bad in [
            "--tools",
            "--allowedTools=Bash",
            "--dangerously-skip-permissions",
            "--mcp-config",
            "--resume",
            "-p",
        ] {
            assert!(refuse_reserved(&[bad.into()]).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_retry_carries_its_count_and_the_http_status() {
        let read = |status: Value| {
            retry(
                &json!({"type": "system", "subtype": "api_retry", "attempt": 2,
                "max_retries": 10, "retry_delay_ms": 1200, "error_status": status}),
            )
        };
        let expected = |status| super::super::Retry {
            attempt: 2,
            max: 10,
            status,
        };
        assert_eq!(read(json!(529)), expected(Some(529)));
        assert_eq!(read(Value::Null), expected(None));
    }

    #[test]
    fn a_cut_assistant_message_reuses_the_streamed_id() {
        assert_eq!(
            assistant_message_id(&json!({"id": "msg_cut_msg_01abc"}), Some("msg_01abc")),
            Some("msg_01abc".into()),
        );
        assert_eq!(
            assistant_message_id(&json!({"id": "msg_01abc"}), None),
            Some("msg_01abc".into()),
        );
        assert_eq!(
            assistant_message_id(&json!({}), Some("msg_01abc")),
            Some("msg_01abc".into()),
        );
    }
}
