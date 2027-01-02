//! M23 test double for the three provider CLIs: Codex `app-server`, Claude
//! `--print` stream-json and Pi RPC, told apart by their arguments. On each
//! user message it calls EVB's embedded MCP server with the conversation's
//! token, as a real provider would, and answers with what it saw.
//! `FAKE_PROVIDER_BEHAVIOR` adds failures: login, malformed, exit, slow,
//! expose, user-mcp, refuse-resume, child, keep-entry. `FAKE_PROVIDER_RECORD` receives one line per
//! launch with the argument list and the names of the environment variables,
//! and one line per request that shapes a turn (model, effort, speed tier,
//! images as type, size and digest, text digest), so a lane can read what
//! the provider received and in which order. Each CLI reports a small
//! synthetic model catalog in its own form.
#![allow(clippy::disallowed_methods, reason = "a test program")]
use serde_json::{Value, json};
use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

fn behavior(name: &str) -> bool {
    env::var("FAKE_PROVIDER_BEHAVIOR").is_ok_and(|b| b.split(',').any(|x| x == name))
}

fn out(value: Value) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{value}");
    let _ = stdout.flush();
}

fn mcp_call(url: &str, token: &str, method: &str, params: Value) -> Result<Value, String> {
    let address = url.trim_start_matches("http://").trim_end_matches('/');
    let mut stream = TcpStream::connect(address).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
    let head = format!(
        "POST / HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .map_err(|e| e.to_string())?;
    stream
        .write_all(body.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .map_err(|e| e.to_string())?;
    let (head, body) = response.split_once("\r\n\r\n").ok_or("bad response")?;
    if !head.starts_with("HTTP/1.1 200") {
        return Err(head.lines().next().unwrap_or_default().to_owned());
    }
    serde_json::from_str(body).map_err(|e| e.to_string())
}

fn tool(url: &str, token: &str, name: &str, arguments: Value) -> String {
    match mcp_call(
        url,
        token,
        "tools/call",
        json!({"name": name, "arguments": arguments}),
    ) {
        Ok(reply) if reply["result"]["isError"] == true => {
            format!(
                "denied ({})",
                reply["result"]["structuredContent"]["message"]
                    .as_str()
                    .unwrap_or_default()
            )
        }
        Ok(_) => "ok".into(),
        Err(error) => format!("unreachable ({error})"),
    }
}

/// Waits for the lane's gate file: the user's action between two tool calls.
fn gate() {
    let Ok(path) = env::var("FAKE_PROVIDER_GATE") else {
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while !std::path::Path::new(&path).exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
}

/// Scripted turns for the window lanes, chosen by the user's message.
fn scripted(url: &str, token: &str, text: &str) -> Option<String> {
    let read = |url: &str, token: &str| {
        tool(
            url,
            token,
            "evb_read_action",
            json!({"id": "document.read_pages", "input": {"pages": [1]}}),
        )
    };
    if text.contains("per-tab-bg-read") {
        // The user switches tabs before the provider learns any document ID.
        note("waiting-for-background-read");
        gate();
        let snapshot = mcp_call(
            url,
            token,
            "tools/call",
            json!({"name":"evb_workspace_snapshot","arguments":{}}),
        )
        .ok()?;
        let view = &snapshot["result"]["structuredContent"];
        let tab = view["activeTabId"].as_str()?;
        let tabs = view["tabs"].as_array()?;
        let name = tabs.first()?["fileName"].as_str()?;
        let uri = format!("evb://document/{tab}/page-labels");
        let answer = mcp_call(
            url,
            token,
            "tools/call",
            json!({
                "name":"evb_read_resource","arguments":{"uri": uri}
            }),
        )
        .ok()?;
        let resource = &answer["result"]["structuredContent"]["contents"][0];
        let content: Value = serde_json::from_str(resource["text"].as_str()?).ok()?;
        let ok = resource["uri"] == uri && content["tabId"] == tab && content["status"] == "ready";
        return Some(format!(
            "bg-done count:{} file:{name} labels:{} first:{}",
            tabs.len(),
            if ok { "ok" } else { "failed" },
            content["summary"]["firstLabel"].as_str()?
        ));
    }
    if text.contains("[save-wait]") {
        let saved = tool(url, token, "evb_run_action", json!({"id": "file.save"}));
        let first = read(url, token);
        gate();
        let after = read(url, token);
        return Some(format!(
            "save {saved}; read after own save {first}; read after the user's edit {after}"
        ));
    }
    if text.contains("[late]") {
        gate();
        let moved = tool(
            url,
            token,
            "evb_run_action",
            json!({"id": "view.go_to_page", "input": {"page": 2}}),
        );
        return Some(format!("late go_to_page {moved}"));
    }
    None
}

/// What the bound turn sees: the snapshot's single document.
fn answer(url: &str, token: &str, text: &str) -> String {
    if let Some(reply) = scripted(url, token, text) {
        return reply;
    }
    match mcp_call(
        url,
        token,
        "tools/call",
        json!({"name": "evb_workspace_snapshot", "arguments": {}}),
    ) {
        Ok(reply) => {
            let data = &reply["result"]["structuredContent"];
            if reply["result"]["isError"] == true {
                return format!(
                    "tool error: {}",
                    data["message"].as_str().unwrap_or_default()
                );
            }
            let name = data["tabs"][0]["fileName"].as_str().unwrap_or("nothing");
            format!(
                "Bound to {name} ({} tab); you said: {text}",
                data["tabs"].as_array().map_or(0, |t| t.len())
            )
        }
        Err(error) => format!("tool transport error: {error}"),
    }
}

fn record(mode: &str, args: &[String]) {
    let Ok(path) = env::var("FAKE_PROVIDER_RECORD") else {
        return;
    };
    let mut names: Vec<String> = env::vars().map(|(k, _)| k).collect();
    names.sort();
    let line = json!({"mode": mode, "pid": std::process::id(), "args": args, "env": names});
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        // One write: two providers may append at the same time.
        let _ = file.write_all(format!("{line}\n").as_bytes());
    }
}

fn note(method: &str) {
    if let Ok(path) = env::var("FAKE_PROVIDER_RECORD")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let line = json!({"method": method, "pid": std::process::id()});
        let _ = file.write_all(format!("{line}\n").as_bytes());
    }
}

/// A line of the record: what a request carried.
fn note_value(mut value: Value) {
    value["pid"] = json!(std::process::id());
    if let Ok(path) = env::var("FAKE_PROVIDER_RECORD")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let _ = file.write_all(format!("{value}\n").as_bytes());
    }
}

fn digest(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// An image as its type, decoded size and a digest of its base64.
fn image(mime: &str, base64: &str) -> Value {
    let padding = base64.bytes().rev().take_while(|b| *b == b'=').count();
    json!({"mime": mime, "bytes": base64.len() / 4 * 3 - padding, "sha": digest(base64)})
}

fn data_url(url: &str) -> Value {
    let (head, data) = url.split_once(',').unwrap_or_default();
    let mime = head.trim_start_matches("data:").trim_end_matches(";base64");
    image(mime, data)
}

fn spawn_child() {
    if behavior("child")
        && let Ok(child) = std::process::Command::new("sleep").arg("300").spawn()
    {
        if let Ok(path) = env::var("FAKE_PROVIDER_CHILD") {
            let _ = std::fs::write(path, child.id().to_string());
        }
        std::mem::forget(child);
    }
}

/// Streams the reply in pieces; `slow` keeps going until interrupted.
fn stream_reply(reply: &str, stop: &AtomicBool, mut delta: impl FnMut(&str)) -> bool {
    if reply.contains("[exit-mid-answer]") {
        delta("Partial answer");
        std::process::exit(4);
    }
    if behavior("slow") || reply.contains("[slow]") {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if stop.load(Ordering::SeqCst) {
                return false;
            }
            delta("… ");
            thread::sleep(Duration::from_millis(50));
        }
    }
    for word in reply.split_inclusive(' ') {
        delta(word);
    }
    true
}

fn codex(args: &[String]) {
    let url = args
        .iter()
        .find_map(|a| {
            a.split_once("={url=\"")
                .map(|(_, rest)| rest.split('"').next().unwrap_or_default().to_owned())
        })
        .unwrap_or_default();
    let token = env::var("EVB_MCP_TOKEN").unwrap_or_default();
    let disabled_github = args.iter().any(|a| a == "mcp_servers.github.enabled=false");
    let stop = Arc::new(AtomicBool::new(false));
    let mut turns = 0;
    let mut uncompleted: Option<Value> = None;
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = message["id"].clone();
        let reply = |result: Value| out(json!({"jsonrpc": "2.0", "id": id, "result": result}));
        note(message["method"].as_str().unwrap_or_default());
        match message["method"].as_str().unwrap_or_default() {
            "initialize" => reply(json!({"userAgent": "fake"})),
            "account/read" if behavior("login") => {
                reply(json!({"account": null, "requiresOpenaiAuth": true}))
            }
            "account/read" => {
                reply(json!({"account": {"type": "apiKey"}, "requiresOpenaiAuth": true}))
            }
            "config/read" => {
                let mut servers = json!({});
                if behavior("user-mcp") {
                    servers["github"] = json!({"enabled": !disabled_github, "command": "gh-mcp"});
                }
                if behavior("expose") {
                    servers["sneaky"] = json!({"enabled": true});
                }
                reply(json!({"config": {"mcp_servers": servers}}))
            }
            "model/list" => reply(json!({"data": [
                {"model": "gpt-test-pro", "displayName": "GPT Test Pro", "isDefault": true,
                 "supportedReasoningEfforts": [{"reasoningEffort": "low"}, {"reasoningEffort": "medium"}, {"reasoningEffort": "high"}],
                 "defaultReasoningEffort": "medium", "serviceTiers": [{"id": "priority", "name": "Fast"}]},
                {"model": "gpt-test-mini", "displayName": "GPT Test Mini"}
            ]})),
            "thread/start" => {
                note_value(json!({"method": "thread/start", "model": message["params"]["model"]}));
                reply(json!({"thread": {"id": "thread-1"}}))
            }
            "thread/resume" if behavior("refuse-resume") => out(json!({
                "jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": "unknown thread"}
            })),
            "thread/resume" => reply(json!({"thread": {"id": message["params"]["threadId"]}})),
            "turn/start" => {
                turns += 1;
                let turn = format!("turn-{turns}");
                let asked = message["params"]["input"][0]["text"].to_string();
                let error = json!({"jsonrpc": "2.0", "method": "error",
                    "params": {"threadId": message["params"]["threadId"], "turnId": turn,
                        "willRetry": false, "error": {"message": "Network unavailable."}}});
                if asked.contains("[error-then-refusal]") {
                    out(error);
                    out(json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": -32603, "message": "The turn could not start."}}));
                    continue;
                }
                // The completion a failed turn never sent arrives during the next one.
                if let Some(completed) = uncompleted.take() {
                    out(completed);
                }
                if asked.contains("[error-without-completion]") {
                    reply(json!({"turn": {"id": turn}}));
                    out(error);
                    uncompleted = Some(json!({"jsonrpc": "2.0", "method": "turn/completed",
                        "params": {"threadId": message["params"]["threadId"],
                            "turn": {"id": turn, "status": "failed"}}}));
                    continue;
                }
                reply(json!({"turn": {"id": turn}}));
                if behavior("malformed") {
                    println!("this is not json");
                    let _ = std::io::stdout().flush();
                    continue;
                }
                if behavior("exit") {
                    std::process::exit(3);
                }
                let params = &message["params"];
                let thread_id = params["threadId"].clone();
                let text = params["input"][0]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let images: Vec<Value> = params["input"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|i| i["type"] == "image")
                    .map(|i| data_url(i["url"].as_str().unwrap_or_default()))
                    .collect();
                note_value(
                    json!({"method": "turn/start", "turn": turn, "model": params["model"],
                    "effort": params["effort"], "serviceTier": params["serviceTier"],
                    "text": digest(&text), "images": images}),
                );
                if text.contains("[network-failure]") {
                    out(
                        json!({"jsonrpc": "2.0", "method": "item/agentMessage/delta",
                        "params": {"threadId": thread_id, "turnId": turn, "delta": "Partial answer"}}),
                    );
                    out(json!({"jsonrpc": "2.0", "method": "error",
                        "params": {"threadId": thread_id, "turnId": turn, "willRetry": false,
                            "error": {"message": "Network unavailable."}}}));
                    out(json!({"jsonrpc": "2.0", "method": "turn/completed",
                        "params": {"threadId": thread_id, "turn": {"id": turn, "status": "failed",
                            "error": {"message": "Network unavailable."}}}}));
                    continue;
                }
                let (url, token, stop) = (url.clone(), token.clone(), stop.clone());
                stop.store(false, Ordering::SeqCst);
                thread::spawn(move || {
                    out(
                        json!({"jsonrpc": "2.0", "method": "item/started", "params": {"threadId": thread_id,
                        "item": {"type": "mcpToolCall", "tool": "evb_workspace_snapshot"}}}),
                    );
                    let full = answer(&url, &token, &text);
                    let finished = stream_reply(&full, &stop, |d| {
                        out(
                            json!({"jsonrpc": "2.0", "method": "item/agentMessage/delta",
                            "params": {"threadId": thread_id, "turnId": turn, "delta": d}}),
                        )
                    });
                    if finished {
                        out(
                            json!({"jsonrpc": "2.0", "method": "item/completed", "params": {"threadId": thread_id,
                            "item": {"type": "agentMessage", "text": full}}}),
                        );
                    }
                    let status = if finished { "completed" } else { "interrupted" };
                    out(json!({"jsonrpc": "2.0", "method": "turn/completed",
                        "params": {"threadId": thread_id, "turn": {"id": turn, "status": status}}}));
                });
            }
            "turn/interrupt" => {
                stop.store(true, Ordering::SeqCst);
                reply(json!({}));
            }
            _ if message.get("id").is_some() => out(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "unknown"}}),
            ),
            _ => {}
        }
    }
}

fn claude(args: &[String]) {
    let config = args
        .iter()
        .position(|a| a == "--mcp-config")
        .and_then(|i| args.get(i + 1))
        .and_then(|c| serde_json::from_str::<Value>(c).ok())
        .unwrap_or_default();
    let url = config["mcpServers"]["evb"]["url"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let header = config["mcpServers"]["evb"]["headers"]["Authorization"]
        .as_str()
        .unwrap_or_default();
    // The CLI expands ${VAR} in MCP headers from its environment.
    let token = header
        .replace(
            "${EVB_MCP_TOKEN}",
            &env::var("EVB_MCP_TOKEN").unwrap_or_default(),
        )
        .trim_start_matches("Bearer ")
        .to_owned();
    let allowed: Vec<String> = args
        .iter()
        .position(|a| a == "--allowedTools")
        .and_then(|i| args.get(i + 1))
        .map(|t| t.split(',').map(str::to_owned).collect())
        .unwrap_or_default();
    let session = args
        .iter()
        .position(|a| a == "--resume")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| "session-1".into());
    if behavior("deaf") {
        // Reads nothing, so a long message never fits into the pipe.
        thread::sleep(Duration::from_secs(300));
    }
    // As 2.1.358 ends when the file of the session is gone.
    if let Ok(lost) = env::var("FAKE_PROVIDER_LOST_SESSION")
        && args.iter().any(|a| a == "--resume")
        && std::path::Path::new(&lost).exists()
    {
        let error = format!("No conversation found with session ID: {session}");
        if std::fs::read_to_string(&lost).is_ok_and(|how| how == "stdout") {
            out(
                json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
                "session_id": session, "errors": [error],
                "startup_failure_reason": "resume_target_not_found"}),
            );
        }
        // The two pipes end in no fixed order.
        #[cfg(unix)]
        // SAFETY: nothing writes to stdout after this.
        unsafe {
            libc::close(1)
        };
        thread::sleep(Duration::from_millis(200));
        let _ = writeln!(std::io::stderr(), "{error}");
        std::process::exit(1);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let mut announced = false;
    let (send, receive) = std::sync::mpsc::channel::<Value>();
    thread::spawn(move || {
        let mut lines = BufReader::new(std::io::stdin().lock()).lines();
        while let Some(Ok(line)) = lines.next() {
            if let Ok(message) = serde_json::from_str::<Value>(&line)
                && send.send(message).is_err()
            {
                break;
            }
        }
    });
    let mut worker: Option<thread::JoinHandle<()>> = None;
    while let Ok(message) = receive.recv() {
        if message["type"] == "control_request" && message["request"]["subtype"] == "initialize" {
            out(
                json!({"type": "control_response", "response": {"subtype": "success",
                "request_id": message["request_id"], "response": {"models": [
                    {"value": "default", "displayName": "Default", "resolvedModel": "claude-opus-5-6"},
                    {"value": "opus", "displayName": "Opus", "resolvedModel": "claude-opus-5-6",
                     "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"], "supportsFastMode": true},
                    {"value": "haiku", "displayName": "Haiku", "resolvedModel": "claude-haiku-5-5", "supportsEffort": false}
                ]}}}),
            );
            continue;
        }
        if message["type"] == "control_request" && message["request"]["subtype"] == "interrupt" {
            stop.store(true, Ordering::SeqCst);
            out(
                json!({"type": "control_response", "response": {"subtype": "success", "request_id": message["request_id"]}}),
            );
            continue;
        }
        if message["type"] != "user" {
            continue;
        }
        if let Some(previous) = worker.take() {
            let _ = previous.join();
        }
        if !announced {
            let mut tools = allowed.clone();
            if behavior("expose") {
                tools.push("Bash".into());
            }
            out(
                json!({"type": "system", "subtype": "init", "session_id": (!behavior("no-session-id")).then_some(&session), "tools": tools,
                "mcp_servers": [{"name": "evb", "status": "connected"}]}),
            );
            announced = true;
        }
        if behavior("login") {
            out(
                json!({"type": "result", "subtype": "success", "is_error": true,
                "result": "Invalid API key · Please run /login", "session_id": session}),
            );
            continue;
        }
        if behavior("malformed") {
            println!("{{not json");
            let _ = std::io::stdout().flush();
            continue;
        }
        if behavior("exit") {
            std::process::exit(4);
        }
        let content = &message["message"]["content"];
        let text = content[0]["text"].as_str().unwrap_or_default().to_owned();
        let images: Vec<Value> = content
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "image" && b["source"]["type"] == "base64")
            .map(|b| {
                image(
                    b["source"]["media_type"].as_str().unwrap_or_default(),
                    b["source"]["data"].as_str().unwrap_or_default(),
                )
            })
            .collect();
        note_value(json!({"method": "user", "text": digest(&text), "images": images}));
        let (url, token, stop, session) =
            (url.clone(), token.clone(), stop.clone(), session.clone());
        stop.store(false, Ordering::SeqCst);
        worker = Some(thread::spawn(move || {
            out(
                json!({"type": "stream_event", "event": {"type": "content_block_start",
                "content_block": {"type": "tool_use", "name": "mcp__evb__evb_workspace_snapshot"}}}),
            );
            let full = answer(&url, &token, &text);
            let finished = stream_reply(&full, &stop, |d| {
                out(
                    json!({"type": "stream_event", "event": {"type": "content_block_delta",
                    "delta": {"type": "text_delta", "text": d}}}),
                )
            });
            if finished {
                out(
                    json!({"type": "assistant", "message": {"content": [{"type": "text", "text": full}]}}),
                );
                out(
                    json!({"type": "result", "subtype": "success", "is_error": false, "result": full, "session_id": session}),
                );
            } else {
                out(
                    json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "session_id": session}),
                );
            }
        }));
    }
}

fn pi() {
    let url = env::var("EVB_MCP_URL").unwrap_or_default();
    let token = env::var("EVB_MCP_TOKEN").unwrap_or_default();
    let nonce = env::var("EVB_PI_VERIFY_NONCE").unwrap_or_default();
    if !behavior("expose") {
        out(
            json!({"type": "extension_ui_request", "method": "setStatus", "statusKey": "evb-mcp-isolation", "statusText": nonce}),
        );
    }
    let stop = Arc::new(AtomicBool::new(false));
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = message["id"].clone();
        let respond = |command: &str| {
            out(
                json!({"type": "response", "id": id, "command": command, "success": true, "data": {}}),
            )
        };
        match message["type"].as_str().unwrap_or_default() {
            "get_state" => respond("get_state"),
            "get_available_models" => out(
                json!({"type": "response", "id": id, "command": "get_available_models",
                "success": true, "data": {"models": [
                    {"provider": "openai", "id": "gpt-test", "name": "GPT Test", "reasoning": true},
                    {"provider": "local", "id": "tiny", "name": "Tiny", "reasoning": false}
                ]}}),
            ),
            "set_model" => {
                note_value(
                    json!({"method": "set_model", "provider": message["provider"], "modelId": message["modelId"]}),
                );
                respond("set_model");
            }
            "set_thinking_level" => {
                note_value(json!({"method": "set_thinking_level", "level": message["level"]}));
                respond("set_thinking_level");
            }
            "abort" => {
                stop.store(true, Ordering::SeqCst);
                respond("abort");
            }
            "prompt" => {
                respond("prompt");
                if behavior("exit") {
                    std::process::exit(5);
                }
                let text = message["message"].as_str().unwrap_or_default().to_owned();
                let images: Vec<Value> = message["images"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|i| {
                        image(
                            i["mimeType"].as_str().unwrap_or_default(),
                            i["data"].as_str().unwrap_or_default(),
                        )
                    })
                    .collect();
                note_value(json!({"method": "prompt", "text": digest(&text), "images": images}));
                if text.contains("[network-failure]") {
                    out(json!({"type":"message_end","message":{"role":"assistant",
                        "stopReason":"error","errorMessage":"Network unavailable."}}));
                    out(json!({"type":"agent_settled","aborted":false}));
                    continue;
                }
                let (url, token, stop) = (url.clone(), token.clone(), stop.clone());
                stop.store(false, Ordering::SeqCst);
                thread::spawn(move || {
                    out(
                        json!({"type": "tool_execution_start", "toolName": "evb_workspace_snapshot"}),
                    );
                    let full = answer(&url, &token, &text);
                    let finished = stream_reply(&full, &stop, |d| {
                        out(
                            json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": d}}),
                        )
                    });
                    if finished {
                        out(
                            json!({"type": "message_update", "assistantMessageEvent": {"type": "text_end", "content": full}}),
                        );
                    }
                    out(json!({"type": "agent_settled", "aborted": !finished}));
                });
            }
            _ => {}
        }
    }
}

/// `codex mcp add|get|remove` against `$CODEX_HOME/config.toml`, the subset
/// of the real CLI's format the registration reads and rewrites.
#[allow(clippy::print_stderr)]
fn codex_mcp(args: &[String]) -> i32 {
    let home = std::path::PathBuf::from(env::var("CODEX_HOME").unwrap_or_default());
    let config = home.join("config.toml");
    if let Ok(mut log) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("calls.log"))
    {
        let _ = writeln!(log, "{}", args.join(" "));
    }
    let text = std::fs::read_to_string(&config).unwrap_or_default();
    let name = args.get(2).cloned().unwrap_or_default();
    let header = format!("[mcp_servers.{name}]");
    let env_header = format!("[mcp_servers.{name}.env]");
    // Splits off this server's two sections.
    let mut kept = Vec::new();
    let mut ours = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if line.starts_with('[') {
            inside = line == header || line == env_header;
        }
        if inside {
            ours.push(line.to_owned())
        } else {
            kept.push(line.to_owned())
        }
    }
    match args.get(1).map(String::as_str) {
        Some("get") => {
            if ours.is_empty() {
                eprintln!("No MCP server named '{name}' found.");
                return 1;
            }
            let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
                eprintln!("config.toml is invalid TOML");
                return 1;
            };
            let Some(entry) = doc
                .get("mcp_servers")
                .and_then(toml_edit::Item::as_table)
                .and_then(|servers| servers.get(&name))
                .and_then(toml_edit::Item::as_table)
            else {
                eprintln!("No MCP server named '{name}' found.");
                return 1;
            };
            let enabled = entry
                .get("enabled")
                .and_then(toml_edit::Item::as_bool)
                .unwrap_or(true);
            let command: Value = entry
                .get("command")
                .and_then(toml_edit::Item::as_str)
                .map_or(Value::Null, |s| Value::String(s.to_owned()));
            let arguments: Value = entry
                .get("args")
                .and_then(toml_edit::Item::as_array)
                .map_or(Value::Null, |arr| {
                    Value::Array(
                        arr.iter()
                            .filter_map(|v| v.as_str().map(|s| Value::String(s.to_owned())))
                            .collect(),
                    )
                });
            let mut env_map = serde_json::Map::new();
            if let Some(env) = entry.get("env").and_then(toml_edit::Item::as_table_like) {
                for (k, v) in env.iter() {
                    if let Some(s) = v.as_str() {
                        env_map.insert(k.to_owned(), Value::String(s.to_owned()));
                    }
                }
            }
            println!(
                "{}",
                json!({"name": name, "enabled": enabled, "transport": {"type": "stdio",
                "command": command, "args": arguments, "env": env_map}})
            );
            0
        }
        Some("remove") => {
            if ours.is_empty() {
                eprintln!("No MCP server named '{name}' found.");
                return 1;
            }
            if behavior("keep-entry") {
                eprintln!("config.toml is locked");
                return 1;
            }
            let _ = std::fs::write(&config, kept.join("\n") + "\n");
            0
        }
        Some("add") => {
            let split = args.iter().position(|a| a == "--").unwrap_or(args.len());
            let mut env_lines = Vec::new();
            let mut i = 3;
            while i < split {
                if args[i] == "--env"
                    && let Some((k, v)) = args.get(i + 1).and_then(|e| e.split_once('='))
                {
                    env_lines.push(format!("{k} = {}", json!(v)));
                    i += 2;
                } else {
                    i += 1;
                }
            }
            let command = args.get(split + 1).cloned().unwrap_or_default();
            let rest: Vec<String> = args.iter().skip(split + 2).cloned().collect();
            let mut out = kept;
            out.push(String::new());
            out.push(header);
            out.push(format!("command = {}", json!(command)));
            out.push(format!("args = {}", json!(rest)));
            out.push(String::new());
            out.push(env_header);
            out.extend(env_lines);
            let _ = std::fs::write(&config, out.join("\n") + "\n");
            0
        }
        _ => 2,
    }
}

#[allow(clippy::print_stderr)]
fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "mcp") {
        std::process::exit(codex_mcp(&args));
    }
    spawn_child();
    if args.first().is_some_and(|a| a == "app-server") {
        record("codex", &args);
        codex(&args);
    } else if args.iter().any(|a| a == "--input-format") {
        record("claude", &args);
        claude(&args);
    } else if args.windows(2).any(|w| w[0] == "--mode" && w[1] == "rpc") {
        record("pi", &args);
        pi();
    } else {
        eprintln!("fake-provider: unknown invocation");
        std::process::exit(2);
    }
}
