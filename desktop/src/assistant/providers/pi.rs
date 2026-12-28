//! Pi through its installed RPC mode, as `piInstanceRuntime.ts` runs it:
//! offline, no session file, no built-in tools, skills, templates, themes or
//! context files, and only EVB's extension, which connects to the embedded
//! server and registers exactly the seven assistant tools. The extension
//! confirms that tool surface by echoing a per-process nonce through
//! `setStatus`; a process that has not confirmed it by `get_state` is
//! refused. Pi keeps no session, so a new chat is a new process.
//!
//! The extension is the same script the Electron app ships. Pi, a Node
//! program, loads it itself; this app only writes it, byte for byte, into
//! the profile and passes its path.
use super::{Event, Events, Session, Start};
use crate::assistant::process::{Children, Line, Provider, Spec, receive_before};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

const VERIFY_KEY: &str = "evb-mcp-isolation";
const CONTROL: Duration = Duration::from_secs(20);

/// The reserved flags of `PI_RESERVED_FLAGS`: an instance cannot pass them.
const RESERVED: &[&str] = &[
    "--continue",
    "-c",
    "--export",
    "--fork",
    "--help",
    "-h",
    "--list-models",
    "--mode",
    "--no-session",
    "--print",
    "-p",
    "--resume",
    "-r",
    "--session",
    "--session-id",
    "--session-dir",
    "--agent-dir",
    "--version",
    "-v",
    "--tools",
    "-t",
    "--no-tools",
    "-nt",
    "--no-builtin-tools",
    "-nbt",
    "--exclude-tools",
    "-xt",
    "--extension",
    "-e",
    "--no-extensions",
    "-ne",
    "--mcp",
    "--no-mcp",
    "--tui-mode",
    "--",
    "--skill",
    "--no-skills",
    "-ns",
    "--prompt-template",
    "--no-prompt-templates",
    "-np",
    "--theme",
    "--use-theme",
    "--no-themes",
    "--no-context-files",
    "-nc",
    "--approve",
    "-a",
    "--no-approve",
    "-na",
    "--system-prompt",
    "--append-system-prompt",
    "--model",
    "--provider",
    "--thinking",
    "--offline",
];

pub fn refuse_reserved(args: &[String]) -> Result<(), String> {
    for arg in args {
        let flag = arg.split('=').next().unwrap_or_default();
        if RESERVED.contains(&flag) {
            return Err(format!("Unsupported Pi launch argument {flag}."));
        }
    }
    Ok(())
}

/// Writes the extension into the profile unless the same bytes are there.
pub fn extension(profile: &Path) -> std::io::Result<PathBuf> {
    let source = crate::assistant::mcp::contract().pi_extension.as_bytes();
    let dir = profile.join("assistant").join("pi");
    crate::store::fsio::ensure_dir(&dir)?;
    let path = dir.join("evb-pi-mcp-extension.mjs");
    let current = std::fs::read(&path).ok();
    if current.as_deref().map(Sha256::digest) != Some(Sha256::digest(source)) {
        crate::store::fsio::write_atomic(&path, source)?;
    }
    Ok(path)
}

#[derive(Default)]
struct State {
    pending: HashMap<String, mpsc::Sender<Result<Value, String>>>,
    verified: bool,
    busy: bool,
    interrupted: bool,
    next: u64,
}

pub struct Pi {
    provider: Arc<Mutex<Provider>>,
    state: Arc<Mutex<State>>,
    /// What this process was last told; Pi resets thinking on `set_model`.
    model: Option<String>,
    thinking: Option<String>,
}

pub fn start(start: Start, events: Events) -> Result<Pi, String> {
    refuse_reserved(&start.launch.launch_args)?;
    let profile = start
        .profile
        .ok_or("Pi needs a profile for its EVB extension.")?;
    let extension = extension(profile)
        .map_err(|e| format!("The EVB Pi extension could not be written: {e}"))?;
    let tools = crate::assistant::mcp::contract().assistant_tools.join(",");
    let nonce = crate::assistant::token::generate().map_err(|e| e.to_string())?;
    let mut args: Vec<std::ffi::OsString> = [
        "--mode",
        "rpc",
        "--offline",
        "--no-session",
        "--no-extensions",
        "--no-mcp",
        "--no-builtin-tools",
        "--no-skills",
        "--no-prompt-templates",
        "--no-themes",
        "--no-context-files",
        "--no-approve",
        "--system-prompt",
    ]
    .map(Into::into)
    .into();
    args.push(super::role_argument().into());
    args.push("-e".into());
    args.push(extension.into());
    args.push("--tools".into());
    args.push(tools.clone().into());
    args.extend(start.launch.launch_args.iter().map(Into::into));
    let mut env = start.launch.env.clone();
    env.push(("EVB_MCP_URL".into(), start.mcp_url.clone().into()));
    env.push(("EVB_MCP_TOKEN".into(), start.mcp_token.clone().into()));
    env.push(("EVB_MCP_ALLOWED_TOOLS".into(), tools.into()));
    env.push(("EVB_PI_VERIFY_NONCE".into(), nonce.clone().into()));
    env.push((
        "EVB_MCP_TOOL_TIMEOUT_MS".into(),
        crate::assistant::limits::TOOL_CALL_TIMEOUT_MS
            .to_string()
            .into(),
    ));
    let (lines, received) = mpsc::channel();
    let provider = Provider::spawn(
        Spec {
            program: &start.launch.program,
            args,
            env,
            cwd: start.cwd,
            within: Some(start.within),
        },
        lines,
    )
    .map_err(|e| format!("Pi could not start: {e}"))?;
    let provider = Arc::new(Mutex::new(provider));
    let state: Arc<Mutex<State>> = Arc::default();
    let pump_state = state.clone();
    let weak = Arc::downgrade(&provider);
    thread::Builder::new()
        .name("evb-pi-events".into())
        .spawn(move || pump(received, weak, pump_state, nonce, events))
        .map_err(|e| e.to_string())?;
    let mut pi = Pi {
        provider,
        state,
        model: None,
        thinking: None,
    };
    match pi.request(json!({"type": "get_state"})) {
        Ok(_) if pi.state.lock().unwrap().verified => Ok(pi),
        Ok(_) => {
            pi.stop();
            Err("Pi failed to confirm EVB document-only tool isolation.".into())
        }
        Err(error) => {
            pi.stop();
            Err(error)
        }
    }
}

fn pump(
    received: mpsc::Receiver<Line>,
    provider: std::sync::Weak<Mutex<Provider>>,
    state: Arc<Mutex<State>>,
    nonce: String,
    events: Events,
) {
    // Each assistant message counts its blocks from zero, so items are keyed
    // by process, message and block; a block never streamed comes at the end.
    let mut ordinal = 0u64;
    let mut streamed = HashSet::new();
    let mut failure = None;
    let item = |ordinal: u64, index: u64| format!("pi-{nonce}-{ordinal}-{index}");
    let reason = loop {
        let line = match received.recv() {
            Ok(Line::Text(line)) => line,
            Ok(Line::Oversized) => continue,
            Ok(Line::Closed) | Err(_) => {
                let detail = provider
                    .upgrade()
                    .map(|p| p.lock().unwrap().diagnostic())
                    .unwrap_or_default();
                break if detail.is_empty() {
                    "Pi exited.".to_owned()
                } else {
                    format!("Pi exited: {detail}")
                };
            }
        };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let event = match message["type"].as_str().unwrap_or_default() {
            "response" => {
                if let Some(id) = message["id"].as_str()
                    && let Some(waiter) = state.lock().unwrap().pending.remove(id)
                {
                    let _ = waiter.send(if message["success"] == false {
                        Err(crate::assistant::sanitize(
                            message["error"]
                                .as_str()
                                .unwrap_or("Pi RPC request failed."),
                        ))
                    } else {
                        Ok(message["data"].clone())
                    });
                }
                continue;
            }
            "extension_ui_request" => {
                if message["method"] == "setStatus"
                    && message["statusKey"] == VERIFY_KEY
                    && message["statusText"] == nonce.as_str()
                {
                    state.lock().unwrap().verified = true;
                }
                continue;
            }
            _ if !state.lock().unwrap().verified => continue,
            "message_update" => {
                let delta = &message["assistantMessageEvent"];
                let item_id = message["messageId"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| {
                        delta["contentIndex"]
                            .as_u64()
                            .map(|index| item(ordinal, index))
                    });
                if matches!(delta["type"].as_str(), Some("text_delta" | "text_end")) {
                    streamed.insert(delta["contentIndex"].as_u64().unwrap_or(0));
                }
                match delta["type"].as_str() {
                    Some("text_delta") => Event::Delta {
                        item_id,
                        text: delta["delta"].as_str().unwrap_or_default().to_owned(),
                    },
                    Some("text_end") if delta["content"].is_string() => Event::Message {
                        item_id,
                        text: delta["content"].as_str().unwrap_or_default().to_owned(),
                    },
                    _ => continue,
                }
            }
            "tool_execution_start" => super::tool_event(
                message["toolCallId"].as_str(),
                message["toolName"].as_str().unwrap_or("tool"),
                &message["args"],
            ),
            "tool_execution_end" => super::tool_done_event(
                message["toolCallId"].as_str(),
                message["isError"]
                    .as_bool()
                    .or_else(|| message["result"]["isError"].as_bool()),
                None,
                &message["result"],
            ),
            "message_end" if message["message"]["role"] == "assistant" => {
                let said = &message["message"];
                for (index, block) in said["content"].as_array().into_iter().flatten().enumerate() {
                    let index = index as u64;
                    if block["type"] == "text"
                        && !streamed.contains(&index)
                        && let Some(text) = block["text"].as_str()
                        && events
                            .send(Event::Message {
                                item_id: Some(item(ordinal, index)),
                                text: text.to_owned(),
                            })
                            .is_err()
                    {
                        return;
                    }
                }
                // As in Electron, the turn's outcome waits for it to settle.
                failure =
                    (said["stopReason"] == "error").then(|| model_error(&said["errorMessage"]));
                ordinal += 1;
                streamed.clear();
                continue;
            }
            "agent_settled" => {
                let mut s = state.lock().unwrap();
                s.busy = false;
                let interrupted = std::mem::take(&mut s.interrupted) || message["aborted"] == true;
                drop(s);
                let failed = failure.take();
                match failed {
                    _ if interrupted => Event::Interrupted,
                    Some(error) => Event::Failed(error),
                    None => Event::Done,
                }
            }
            "auto_retry_end" => {
                failure =
                    (message["success"] == false).then(|| match message["finalError"].as_str() {
                        Some(_) => model_error(&message["finalError"]),
                        None => failure.take().unwrap_or_else(|| model_error(&Value::Null)),
                    });
                continue;
            }
            _ => continue,
        };
        if events.send(event).is_err() {
            return;
        }
    };
    for (_, waiter) in state.lock().unwrap().pending.drain() {
        let _ = waiter.send(Err(reason.clone()));
    }
    let _ = events.send(Event::Exited(reason));
}

fn model_error(detail: &Value) -> String {
    crate::assistant::sanitize(detail.as_str().unwrap_or("Pi reported a model error."))
}

impl Pi {
    fn request(&mut self, mut command: Value) -> Result<Value, String> {
        let (send, receive) = mpsc::channel();
        let id = {
            let mut state = self.state.lock().unwrap();
            state.next += 1;
            let id = format!("evb-{}", state.next);
            state.pending.insert(id.clone(), send);
            id
        };
        command["id"] = id.clone().into();
        self.provider
            .lock()
            .unwrap()
            .write_line(&command.to_string())
            .map_err(|e| format!("Pi stopped reading: {e}"))?;
        receive.recv_timeout(CONTROL).map_err(|_| {
            self.state.lock().unwrap().pending.remove(&id);
            "Pi did not answer in time.".to_owned()
        })?
    }
}

impl Session for Pi {
    fn send(&mut self, turn: &super::Turn) -> Result<(), String> {
        let settings = &turn.settings;
        if let Some(model) = &settings.model
            && self.model.as_ref() != Some(model)
        {
            // A `provider/modelId` slug splits on its first slash only.
            let (provider, id) = model
                .split_once('/')
                .filter(|(p, i)| !p.is_empty() && !i.is_empty())
                .ok_or_else(|| format!("Pi model \"{model}\" must use provider/model format."))?;
            self.request(json!({"type": "set_model", "provider": provider, "modelId": id}))?;
            self.model = Some(model.clone());
            self.thinking = None;
        }
        if let Some(effort) = &settings.effort
            && self.thinking.as_ref() != Some(effort)
        {
            self.request(json!({"type": "set_thinking_level", "level": effort}))?;
            self.thinking = Some(effort.clone());
        }
        let mut prompt = json!({"type": "prompt", "message": turn.prompt()});
        if !turn.images.is_empty() {
            prompt["images"] = turn
                .images
                .iter()
                .map(|i| json!({"type": "image", "data": i.base64, "mimeType": i.mime}))
                .collect();
        }
        self.state.lock().unwrap().busy = true;
        self.request(prompt).map(drop)
    }

    fn interrupt(&mut self) -> Result<(), String> {
        {
            let mut state = self.state.lock().unwrap();
            if !state.busy {
                return Ok(());
            }
            state.interrupted = true;
        }
        self.request(json!({"type": "abort"})).map(drop)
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

/// `get_state` and `get_available_models` from Pi's RPC mode with no
/// extension, tools or session, as Electron's probe reads them.
pub fn probe(
    launch: super::Launch,
    cwd: &Path,
    within: &Children,
) -> Result<super::Report, String> {
    refuse_reserved(&launch.launch_args)?;
    let mut args: Vec<std::ffi::OsString> = [
        "--mode",
        "rpc",
        "--offline",
        "--no-session",
        "--no-extensions",
        "--no-mcp",
        "--no-tools",
    ]
    .map(Into::into)
    .into();
    args.extend(launch.launch_args.iter().map(Into::into));
    let (lines, received) = mpsc::channel();
    let mut provider = Provider::spawn(
        Spec {
            program: &launch.program,
            args,
            env: launch.env.clone(),
            cwd,
            within: Some(within),
        },
        lines,
    )
    .map_err(|e| format!("Pi could not start: {e}"))?;
    let mut ask = |id: &str, kind: &str| -> Result<Value, String> {
        provider
            .write_line(&json!({"type": kind, "id": id}).to_string())
            .map_err(|e| format!("Pi stopped reading: {e}"))?;
        let deadline = std::time::Instant::now() + CONTROL;
        loop {
            let line = match receive_before(&received, deadline) {
                Ok(Line::Text(line)) => line,
                Ok(Line::Oversized) => continue,
                Ok(Line::Closed) | Err(_) => return Err("Pi did not report its models.".into()),
            };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message["type"] == "response" && message["id"] == id {
                if message["success"] == false {
                    return Err(crate::assistant::sanitize(
                        message["error"]
                            .as_str()
                            .unwrap_or("Pi RPC request failed."),
                    ));
                }
                return Ok(message["data"].clone());
            }
        }
    };
    let result = ask("evb-state", "get_state").and_then(|state| {
        let models = ask("evb-models", "get_available_models")?;
        let models = crate::assistant::models::pi(&models, &state)
            .ok_or("Pi returned an invalid model catalog.")?;
        let auth = if models.is_empty() {
            super::account::Auth::SignedOut
        } else {
            super::account::Auth::SignedIn(None)
        };
        Ok(super::Report {
            models,
            auth,
            email: None,
        })
    });
    provider.stop(Duration::ZERO);
    result
}

impl Drop for Pi {
    fn drop(&mut self) {
        self.provider.lock().unwrap().stop(Duration::ZERO);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a verified Pi's stdout lines report. No process is involved.
    fn events(lines: &[Value]) -> Vec<Event> {
        let (send, received) = mpsc::channel();
        for line in lines {
            send.send(Line::Text(line.to_string())).unwrap();
        }
        send.send(Line::Closed).unwrap();
        let state: Arc<Mutex<State>> = Arc::default();
        state.lock().unwrap().verified = true;
        let (events, out) = mpsc::channel();
        pump(received, Default::default(), state, "n".into(), events);
        out.into_iter()
            .filter(|e| !matches!(e, Event::Exited(_)))
            .collect()
    }

    fn update(kind: &str, key: &str, value: &str) -> Value {
        json!({"type": "message_update", "assistantMessageEvent":
            {"type": kind, "contentIndex": 0, key: value}})
    }

    fn end(extra: Value) -> Value {
        let mut message = json!({"role": "assistant"});
        for (key, value) in extra.as_object().unwrap() {
            message[key] = value.clone();
        }
        json!({"type": "message_end", "message": message})
    }

    fn settled() -> Value {
        json!({"type": "agent_settled", "aborted": false})
    }

    fn ids(events: &[Event]) -> Vec<(Option<String>, String)> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Message { item_id, text } => Some((item_id.clone(), text.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn each_model_call_answers_under_its_own_item() {
        let out = events(&[
            update("text_delta", "delta", "alpha"),
            update("text_end", "content", "alpha"),
            end(json!({"content": [{"type": "text", "text": "alpha"}]})),
            json!({"type": "tool_execution_start", "toolName": "evb_workspace_snapshot"}),
            json!({"type": "tool_execution_end", "toolName": "evb_workspace_snapshot"}),
            update("text_delta", "delta", "beta"),
            update("text_end", "content", "beta"),
            end(json!({"content": [{"type": "text", "text": "beta"}]})),
            settled(),
        ]);
        let said = ids(&out);
        assert_eq!(said.len(), 2, "{out:?}");
        assert_eq!((said[0].1.as_str(), said[1].1.as_str()), ("alpha", "beta"));
        assert_ne!(said[0].0, said[1].0);
        assert!(
            out.contains(&Event::ToolDone {
                call: None,
                outcome: super::super::ToolOutcome::Unconfirmed,
            }),
            "{out:?}"
        );
    }

    #[test]
    fn overlapping_calls_keep_their_ids_and_reported_failures() {
        let out = events(&[
            json!({"type":"tool_execution_start","toolName":"read","toolCallId":"a"}),
            json!({"type":"tool_execution_start","toolName":"read","toolCallId":"b"}),
            json!({"type":"tool_execution_end","toolCallId":"b","isError":true}),
            json!({"type":"tool_execution_end","toolCallId":"a","isError":false}),
        ]);
        assert_eq!(
            out,
            vec![
                Event::Tool {
                    call: Some("a".into()),
                    name: "read".into(),
                    action: None,
                    target: None,
                    dry_run: false,
                },
                Event::Tool {
                    call: Some("b".into()),
                    name: "read".into(),
                    action: None,
                    target: None,
                    dry_run: false,
                },
                Event::ToolDone {
                    call: Some("b".into()),
                    outcome: super::super::ToolOutcome::Failed,
                },
                Event::ToolDone {
                    call: Some("a".into()),
                    outcome: super::super::ToolOutcome::Completed,
                },
            ]
        );
    }

    #[test]
    fn an_answer_sent_only_at_the_end_is_kept() {
        let out = events(&[
            end(json!({"content": [{"type": "thinking", "thinking": "hm"},
                {"type": "text", "text": "final only"}]})),
            settled(),
        ]);
        assert_eq!(ids(&out)[0].1, "final only");
        assert_eq!(out.last(), Some(&Event::Done));
    }

    #[test]
    fn a_model_error_fails_the_turn_once_when_it_settles() {
        let error = end(json!({"stopReason": "error", "errorMessage": "Network unavailable."}));
        let failed = vec![Event::Failed("Network unavailable.".into())];
        assert_eq!(events(&[error.clone(), settled()]), failed);
        let retried = json!({"type": "auto_retry_end", "success": false,
            "finalError": "Network unavailable."});
        assert_eq!(events(&[error.clone(), retried, settled()]), failed);
        // A later successful call clears it.
        let recovered = events(&[error, end(json!({"stopReason": "stop"})), settled()]);
        assert_eq!(recovered, vec![Event::Done]);
    }

    #[test]
    fn action_tools_verify_semantic_capability_and_resolve_aliases() {
        use super::super::ToolOutcome;
        let out = events(&[
            json!({"type":"tool_execution_start","toolName":"evb_run_action","toolCallId":"s","args":{"id":"file.save","tabId":"t1"}}),
            json!({"type":"tool_execution_start","toolName":"mcp__evb__evb_run_action","toolCallId":"b","args":{"id":"toc.apply_plan"}}),
            json!({"type":"tool_execution_start","toolName":"evb_run_action","toolCallId":"x","args":{"id":"shell.exec"}}),
            json!({"type":"tool_execution_start","toolName":"evb_read_action","toolCallId":"ra","args":{"id":"file.save"}}),
            json!({"type":"tool_execution_start","toolName":"evb_run_action","toolCallId":"dry","args":{"id":"file.save","dryRun":true}}),
            json!({"type":"tool_execution_end","toolCallId":"ocr_refused","isError":false,"result":{"structuredContent":{"ok":false,"error":"already running"}}}),
            json!({"type":"tool_execution_end","toolCallId":"ocr_stopped","isError":true,"result":{"structuredContent":{"ok":false,"ocr":{"outcome":"cancelled"}}}}),
            json!({"type":"tool_execution_end","toolCallId":"partial_save","isError":false,"result":{"content":[{"type":"text","text":"{\"pendingChangesAfterSave\":true,\"recoveredChangesNotWritten\":true}"}]}}),
        ]);
        assert_eq!(
            out,
            vec![
                Event::Tool {
                    call: Some("s".into()),
                    name: "evb_run_action".into(),
                    action: Some("file.save".into()),
                    target: super::super::action_target(&json!({"id":"file.save","tabId":"t1"})),
                    dry_run: false,
                },
                Event::Tool {
                    call: Some("b".into()),
                    name: "evb_run_action".into(),
                    action: Some("bookmarks.apply_plan".into()),
                    target: super::super::action_target(&json!({"id":"toc.apply_plan"})),
                    dry_run: false,
                },
                Event::Tool {
                    call: Some("x".into()),
                    name: "evb_run_action".into(),
                    action: None,
                    target: None,
                    dry_run: false,
                },
                Event::Tool {
                    call: Some("ra".into()),
                    name: "evb_read_action".into(),
                    action: None,
                    target: None,
                    dry_run: false,
                },
                Event::Tool {
                    call: Some("dry".into()),
                    name: "evb_run_action".into(),
                    action: None,
                    target: None,
                    dry_run: true,
                },
                Event::ToolDone {
                    call: Some("ocr_refused".into()),
                    outcome: ToolOutcome::Failed,
                },
                Event::ToolDone {
                    call: Some("ocr_stopped".into()),
                    outcome: ToolOutcome::Interrupted,
                },
                Event::ToolDone {
                    call: Some("partial_save".into()),
                    outcome: ToolOutcome::Unconfirmed,
                },
            ]
        );
    }
}
