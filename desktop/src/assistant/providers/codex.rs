//! Codex through its installed `app-server` over stdio, as
//! `codexInstanceRuntime.ts` drives it. Per-process `-c` overrides turn the
//! instance's own home into EVB's document assistant: read-only sandbox, no
//! shell or web tools, and EVB's embedded server as the only MCP server,
//! reached with the conversation's token from `EVB_MCP_TOKEN`. The user's own
//! MCP servers and plugins are found with `config/read` and disabled by name
//! in a second launch; one still enabled refuses the session.
use super::{
    Event, Events, Session, Start,
    rpc::{Incoming, Rpc},
};
use crate::assistant::{
    limits::TOOL_TIMEOUT_SECONDS,
    process::{Children, Spec},
    server::EMBEDDED_NAME,
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

const INITIALIZE: Duration = Duration::from_secs(30);
const CONTROL: Duration = Duration::from_secs(20);
const DISABLED_FEATURES: &[&str] = &[
    "apps",
    "memories",
    "multi_agent",
    "shell_tool",
    "unified_exec",
    "shell_snapshot",
    "hooks",
];

fn toml(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

fn dotted(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '@' | '-'))
}

/// `createCodexIsolationArgs`.
pub fn isolation_args(url: &str, user_servers: &[String], user_plugins: &[String]) -> Vec<String> {
    let tools = crate::assistant::mcp::contract()
        .assistant_tools
        .iter()
        .map(|t| toml(t))
        .collect::<Vec<_>>()
        .join(", ");
    let mut overrides: Vec<String> = Vec::new();
    overrides.extend(
        user_servers
            .iter()
            .filter(|n| dotted(n))
            .map(|n| format!("mcp_servers.{n}.enabled=false")),
    );
    overrides.extend(
        user_plugins
            .iter()
            .filter(|n| dotted(n))
            .map(|n| format!("plugins.{n}.enabled=false")),
    );
    overrides.extend(
        DISABLED_FEATURES
            .iter()
            .map(|f| format!("features.{f}=false")),
    );
    overrides.extend(
        [
            "web_search=\"disabled\"",
            "sandbox_mode=\"read-only\"",
            "approval_policy=\"never\"",
            "project_doc_max_bytes=0",
            "default_permissions=\"evb-mcp-only\"",
            "permissions.evb-mcp-only.filesystem={\":minimal\"=\"read\"}",
            "permissions.evb-mcp-only.network={enabled=false}",
        ]
        .map(str::to_owned),
    );
    overrides.push(format!(
        "mcp_servers.{EMBEDDED_NAME}={{url={},bearer_token_env_var={},tool_timeout_sec={TOOL_TIMEOUT_SECONDS},enabled_tools=[{tools}]}}",
        toml(url),
        toml("EVB_MCP_TOKEN"),
    ));
    overrides
        .into_iter()
        .flat_map(|o| ["-c".to_owned(), o])
        .collect()
}

fn names(config: &Value, key: &str) -> Vec<String> {
    config["config"][key]
        .as_object()
        .map(|m| m.keys().filter(|k| *k != EMBEDDED_NAME).cloned().collect())
        .unwrap_or_default()
}

fn enabled_foreign(config: &Value) -> Vec<String> {
    let mut found = Vec::new();
    for key in ["mcp_servers", "plugins"] {
        if let Some(table) = config["config"][key].as_object() {
            for (name, entry) in table {
                if name != EMBEDDED_NAME && entry.get("enabled") != Some(&Value::Bool(false)) {
                    found.push(name.clone());
                }
            }
        }
    }
    found
}

/// How long a turn that reported a final error may stay silent before it ends
/// without its completion.
const SETTLE: Duration = Duration::from_secs(5);

/// The running turn and what it reported. `send` starts it, only `pump` ends it.
struct Turn {
    thread: String,
    id: Option<String>,
    interrupted: bool,
    failure: Option<Failure>,
}

struct Failure {
    turn: Option<String>,
    detail: String,
    due: Instant,
}

impl Turn {
    /// The error this turn reported. One from an earlier turn, received before
    /// this turn had an ID, does not count.
    fn failed(&mut self) -> Option<String> {
        let failure = self.failure.take()?;
        (failure.turn.is_none() || self.id.is_none() || failure.turn == self.id)
            .then_some(failure.detail)
    }
}

pub struct Codex {
    rpc: Rpc,
    refusals: mpsc::Sender<Incoming>,
    thread: String,
    turn: Arc<Mutex<Option<Turn>>>,
    cwd: String,
}

/// `--enable` turns a feature on outside the `-c` overrides that keep the
/// shell, apps and similar features off (`refuseCodexEnableFlags`).
fn refuse_reserved(args: &[String]) -> Result<(), String> {
    if args
        .iter()
        .any(|arg| arg == "--enable" || arg.starts_with("--enable="))
    {
        return Err("Unsupported Codex launch argument --enable.".into());
    }
    Ok(())
}

fn launch(
    start: &Start,
    extra: Vec<String>,
    incoming: mpsc::Sender<Incoming>,
) -> Result<Rpc, String> {
    let mut args: Vec<std::ffi::OsString> = vec!["app-server".into()];
    args.extend(extra.into_iter().map(Into::into));
    args.extend(start.launch.launch_args.iter().map(Into::into));
    let mut env = start.launch.env.clone();
    env.push(("EVB_MCP_TOKEN".into(), start.mcp_token.clone().into()));
    Rpc::spawn(
        Spec {
            program: &start.launch.program,
            args,
            env,
            cwd: start.cwd,
            within: Some(start.within),
        },
        incoming,
    )
    .map_err(|e| format!("Codex could not start: {e}"))
}

fn initialize(rpc: &Rpc) -> Result<Value, String> {
    rpc.request(
        "initialize",
        json!({"clientInfo": {"name": "evb-viewer", "title": "EVB Viewer", "version": crate::version::APP_VERSION},
            "capabilities": {"experimentalApi": true}}),
        INITIALIZE,
    )?;
    rpc.notify("initialized", None)?;
    let account = rpc.request("account/read", json!({"refreshToken": false}), CONTROL)?;
    if account.get("account").is_some_and(Value::is_null) && account["requiresOpenaiAuth"] == true {
        return Err("Codex needs you to sign in. Run `codex login`, then try again.".into());
    }
    rpc.request("config/read", json!({}), CONTROL)
}

pub fn start(start: Start, events: Events) -> Result<Codex, String> {
    refuse_reserved(&start.launch.launch_args)?;
    let url = start.mcp_url.clone();
    let (incoming, mut received) = mpsc::channel();
    let mut refusals = incoming.clone();
    let mut rpc = launch(&start, isolation_args(&url, &[], &[]), incoming)?;
    let mut config = initialize(&rpc).inspect_err(|_| rpc.stop())?;
    let (servers, plugins) = (names(&config, "mcp_servers"), names(&config, "plugins"));
    if !servers.is_empty() || !plugins.is_empty() {
        rpc.stop();
        let (incoming, again) = mpsc::channel();
        received = again;
        refusals = incoming.clone();
        rpc = launch(&start, isolation_args(&url, &servers, &plugins), incoming)?;
        config = initialize(&rpc).inspect_err(|_| rpc.stop())?;
    }
    let exposed = enabled_foreign(&config);
    if !exposed.is_empty() {
        rpc.stop();
        return Err(format!(
            "Codex would expose tools outside EVB Viewer ({}); the session was refused.",
            exposed.join(", ")
        ));
    }
    let cwd = start.cwd.to_string_lossy().into_owned();
    let common = json!({"cwd": cwd, "approvalPolicy": "never", "sandbox": "read-only",
        "developerInstructions": super::role_prompt(), "personality": "friendly"});
    let mut thread_id = None;
    if let Some(resume) = &start.resume {
        let mut params = common.clone();
        params["threadId"] = resume.clone().into();
        if rpc.request("thread/resume", params, CONTROL).is_ok() {
            thread_id = Some(resume.clone());
        }
    }
    let thread_id = match thread_id {
        Some(id) => id,
        None => {
            let mut params = common.clone();
            if let Some(model) = &start.settings.model {
                params["model"] = model.clone().into();
            }
            params["serviceName"] = "EVB Assistant".into();
            params["ephemeral"] = false.into();
            params["threadSource"] = "user".into();
            let response = rpc
                .request("thread/start", params, CONTROL)
                .inspect_err(|_| rpc.stop())?;
            let id = response["thread"]["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    rpc.stop();
                    "Codex did not start a conversation.".to_owned()
                })?;
            if start.resume.is_some() {
                let _ = events.send(Event::FreshContext);
            }
            id
        }
    };
    let _ = events.send(Event::Resumable(thread_id.clone()));
    let turn: Arc<Mutex<Option<Turn>>> = Arc::default();
    let pump_turn = turn.clone();
    let pump_rpc = rpc.clone();
    let own_thread = thread_id.clone();
    thread::Builder::new()
        .name("evb-codex-events".into())
        .spawn(move || pump(received, pump_rpc, pump_turn, own_thread, events))
        .map_err(|e| e.to_string())?;
    Ok(Codex {
        rpc,
        refusals,
        thread: thread_id,
        turn,
        cwd,
    })
}

fn pump(
    received: mpsc::Receiver<Incoming>,
    rpc: Rpc,
    turn: Arc<Mutex<Option<Turn>>>,
    thread: String,
    events: Events,
) {
    // Whatever still arrives for this turn is late.
    let mut ended: Option<String> = None;
    loop {
        let due = turn
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|t| Some(t.failure.as_ref()?.due));
        let message = match due {
            None => received.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(due) => received.recv_timeout(due.saturating_duration_since(Instant::now())),
        };
        let message = match message {
            Ok(message) => message,
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                let mut running = turn.lock().unwrap();
                let Some(current) = running.as_mut() else {
                    continue;
                };
                if current.id.is_none() {
                    // Its start is not answered yet, and that answer decides.
                    if let Some(failure) = &mut current.failure {
                        failure.due = Instant::now() + SETTLE;
                    }
                    continue;
                }
                let Some(detail) = current.failed() else {
                    continue;
                };
                let interrupted = current.interrupted;
                ended = running.take().and_then(|t| t.id);
                drop(running);
                let event = if interrupted {
                    Event::Interrupted
                } else {
                    Event::Failed(detail)
                };
                if events.send(event).is_err() {
                    return;
                }
                continue;
            }
        };
        let event = match message {
            Incoming::Exited(reason) => {
                let failure = turn.lock().unwrap().take().and_then(|mut t| t.failed());
                let _ = events.send(Event::Exited(failure.unwrap_or(reason)));
                return;
            }
            Incoming::Refused(reason) => match turn.lock().unwrap().take() {
                Some(turn) if turn.interrupted => Event::Interrupted,
                Some(mut turn) => Event::Failed(turn.failed().unwrap_or(reason)),
                None => continue,
            },
            Incoming::Request(id, method) => {
                // EVB grants no command, file or app access beyond its MCP tools.
                match method.as_str() {
                    "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                        rpc.respond(id, Ok(json!({"decision": "decline"})))
                    }
                    "mcpServer/elicitation/request" => {
                        rpc.respond(id, Ok(json!({"action": "decline"})))
                    }
                    _ => rpc.respond(id, Err((-32601, "EVB Viewer does not allow this request."))),
                }
                continue;
            }
            Incoming::Notification(method, params) => {
                if params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t != thread)
                {
                    continue;
                }
                let about = params["turnId"]
                    .as_str()
                    .or(params["turn"]["id"].as_str())
                    .map(str::to_owned);
                if about.is_some() {
                    let mut running = turn.lock().unwrap();
                    let current = running.as_mut();
                    let other = current
                        .as_ref()
                        .is_some_and(|t| t.id.is_some() && t.id != about);
                    if about == ended || other {
                        continue;
                    }
                    if let Some(failure) = current.and_then(|t| t.failure.as_mut()) {
                        failure.due = Instant::now() + SETTLE;
                    }
                }
                match method.as_str() {
                    "item/agentMessage/delta" => Event::Delta {
                        item_id: params["itemId"].as_str().map(str::to_owned),
                        text: params["delta"].as_str().unwrap_or_default().to_owned(),
                    },
                    "item/started" if params["item"]["type"] == "mcpToolCall" => super::tool_event(
                        params["item"]["id"].as_str(),
                        params["item"]["tool"].as_str().unwrap_or("tool"),
                        &params["item"]["arguments"],
                    ),
                    "item/completed" if params["item"]["type"] == "mcpToolCall" => {
                        let item = &params["item"];
                        Event::ToolDone {
                            call: item["id"].as_str().map(str::to_owned),
                            failed: if !item["error"].is_null() || item["result"]["isError"] == true
                            {
                                Some(true)
                            } else {
                                match item["status"].as_str() {
                                    Some("failed") => Some(true),
                                    Some("completed") => Some(false),
                                    _ => None,
                                }
                            },
                        }
                    }
                    "item/completed" if params["item"]["type"] == "agentMessage" => {
                        Event::Message {
                            item_id: params["item"]["id"].as_str().map(str::to_owned),
                            text: params["item"]["text"]
                                .as_str()
                                .unwrap_or_default()
                                .to_owned(),
                        }
                    }
                    "error" if params["willRetry"] != true => {
                        let detail = crate::assistant::sanitize(
                            params["error"]["message"]
                                .as_str()
                                .unwrap_or("Codex reported an error."),
                        );
                        // The app server normally sends the turn's completion next.
                        // Settling here could dispatch the next turn into this one.
                        if let Some(current) = turn.lock().unwrap().as_mut() {
                            current.failure = Some(Failure {
                                turn: about,
                                detail,
                                due: Instant::now() + SETTLE,
                            });
                        }
                        continue;
                    }
                    "turn/completed" => {
                        let mut over = turn.lock().unwrap().take();
                        if let Some(over) = &mut over {
                            over.id = about.clone().or(over.id.take());
                        }
                        ended = about;
                        let failure = over.as_mut().and_then(Turn::failed);
                        match params["turn"]["status"].as_str() {
                            Some("interrupted") => Event::Interrupted,
                            _ if over.is_some_and(|t| t.interrupted) => Event::Interrupted,
                            Some("failed") => Event::Failed(crate::assistant::sanitize(
                                params["turn"]["error"]["message"]
                                    .as_str()
                                    .or(failure.as_deref())
                                    .unwrap_or("The Codex turn failed."),
                            )),
                            _ => failure.map_or(Event::Done, Event::Failed),
                        }
                    }
                    _ => continue,
                }
            }
        };
        if events.send(event).is_err() {
            return;
        }
    }
}

impl Session for Codex {
    fn send(&mut self, turn: &super::Turn) -> Result<(), String> {
        *self.turn.lock().unwrap() = Some(Turn {
            thread: self.thread.clone(),
            id: None,
            interrupted: false,
            failure: None,
        });
        let mut input = vec![json!({"type": "text", "text": turn.prompt(), "text_elements": []})];
        input.extend(
            turn.images
                .iter()
                .map(|image| json!({"type": "image", "url": image.data_url()})),
        );
        let mut params = json!({"threadId": self.thread, "input": input,
            "cwd": self.cwd, "approvalPolicy": "never",
            "sandboxPolicy": {"type": "readOnly", "networkAccess": false}, "personality": "friendly"});
        let settings = &turn.settings;
        if let Some(model) = &settings.model {
            params["model"] = model.clone().into();
        }
        if let Some(effort) = &settings.effort {
            params["effort"] = effort.clone().into();
        }
        if let Some(tier) = &settings.tier {
            params["serviceTier"] = tier.clone().into();
        }
        let accepted = self
            .rpc
            .request("turn/start", params, CONTROL)
            .and_then(|response| {
                response["turn"]["id"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| "Codex did not accept the message.".to_owned())
            });
        match accepted {
            Ok(id) => {
                if let Some(turn) = self.turn.lock().unwrap().as_mut() {
                    turn.id = Some(id);
                }
            }
            // Behind the notifications already received, so that an error sent
            // before the refusal ends with this turn.
            Err(reason) => self
                .refusals
                .send(Incoming::Refused(reason.clone()))
                .map_err(|_| reason)?,
        }
        Ok(())
    }

    fn interrupt(&mut self) -> Result<(), String> {
        let (thread, id) = {
            let mut turn = self.turn.lock().unwrap();
            let Some(turn) = turn.as_mut() else {
                return Ok(());
            };
            turn.interrupted = true;
            (turn.thread.clone(), turn.id.clone())
        };
        match id {
            Some(id) => self
                .rpc
                .request(
                    "turn/interrupt",
                    json!({"threadId": thread, "turnId": id}),
                    CONTROL,
                )
                .map(drop),
            None => Ok(()),
        }
    }

    fn stop(&mut self) {
        self.rpc.stop();
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.rpc.process_id())
    }
}

impl Drop for Codex {
    fn drop(&mut self) {
        self.rpc.stop();
    }
}

/// `model/list` through a bare `app-server`, as Electron's probe reads it:
/// no isolation overrides are needed because no conversation starts.
pub fn probe(
    launch: super::Launch,
    cwd: &std::path::Path,
    within: &Children,
) -> Result<super::Report, String> {
    refuse_reserved(&launch.launch_args)?;
    let (incoming, _received) = mpsc::channel();
    let mut args: Vec<std::ffi::OsString> = vec!["app-server".into()];
    args.extend(launch.launch_args.iter().map(Into::into));
    let rpc = Rpc::spawn(
        Spec {
            program: &launch.program,
            args,
            env: launch.env.clone(),
            cwd,
            within: Some(within),
        },
        incoming,
    )
    .map_err(|e| format!("Codex could not start: {e}"))?;
    let result = (|| {
        rpc.request(
            "initialize",
            json!({"clientInfo": {"name": "evb-viewer", "title": "EVB Viewer", "version": crate::version::APP_VERSION},
                "capabilities": {"experimentalApi": true}}),
            INITIALIZE,
        )?;
        rpc.notify("initialized", None)?;
        let account = rpc.request("account/read", json!({"refreshToken": false}), CONTROL)?;
        let config = rpc
            .request("config/read", json!({"includeLayers": false}), CONTROL)
            .unwrap_or_default();
        let auth = super::account::codex(&account, &config);
        let email = super::account::codex_email(&account);
        if auth == super::account::Auth::SignedOut {
            return Ok(super::Report {
                models: Vec::new(),
                auth,
                email,
            });
        }
        let mut models: Vec<super::Model> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = std::collections::HashSet::new();
        loop {
            let mut params = json!({"includeHidden": false});
            if let Some(cursor) = &cursor {
                params["cursor"] = cursor.clone().into();
            }
            let page = rpc.request("model/list", params, CONTROL)?;
            let listed = crate::assistant::models::codex(&page)
                .ok_or("Codex returned an invalid model catalog.")?;
            for model in listed {
                if !models.iter().any(|m| m.id == model.id) {
                    models.push(model);
                }
            }
            cursor = page["nextCursor"]
                .as_str()
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            match &cursor {
                None => break,
                Some(c) if !seen.insert(c.clone()) => {
                    return Err("Codex repeated a model catalog page.".to_owned());
                }
                Some(_) => {}
            }
        }
        Ok(super::Report {
            models,
            auth,
            email,
        })
    })();
    rpc.stop();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolation_disables_every_foreign_tool_surface() {
        let args = isolation_args(
            "http://127.0.0.1:5000",
            &["github".into(), "bad name".into()],
            &["notes".into()],
        );
        let joined = args.join(" ");
        assert!(joined.contains("mcp_servers.github.enabled=false"));
        assert!(!joined.contains("bad name"));
        assert!(joined.contains("plugins.notes.enabled=false"));
        assert!(joined.contains("features.shell_tool=false"));
        assert!(joined.contains(&format!("mcp_servers.{EMBEDDED_NAME}={{url=\"http://127.0.0.1:5000\",bearer_token_env_var=\"EVB_MCP_TOKEN\"")));
        assert!(joined.contains("\"evb_workspace_snapshot\", \"evb_list_capabilities\""));
        // The token itself never appears in the arguments.
        assert!(!joined.contains("Bearer"));
        let config = json!({"config": {"mcp_servers": {"github": {"enabled": false}, EMBEDDED_NAME: {}},
            "plugins": {"notes": {"enabled": true}}}});
        assert_eq!(enabled_foreign(&config), vec!["notes".to_owned()]);
    }
}
