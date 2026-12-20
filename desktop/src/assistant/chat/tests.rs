//! Conversations against the provider double: real child processes, the
//! real embedded server and an in-memory workspace.
use super::*;
use crate::assistant::{
    providers::double::{fake_provider, instance},
    secrets::double::Memory,
    server,
    workspace::double::{Fake, tab},
};
use futures::{StreamExt, channel::mpsc};
use std::{
    ffi::OsString,
    sync::Arc,
    time::{Duration, Instant},
};

struct Rig {
    chats: Chats,
    events: mpsc::UnboundedReceiver<Tagged>,
    fake: Arc<Fake>,
    _server: Arc<Mutex<Option<server::Running>>>,
    profile: tempfile::TempDir,
    record: PathBuf,
}

fn rig(behavior: &str) -> Rig {
    let profile = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::new(vec![
        tab("tab-a", "alpha.pdf", "r1"),
        tab("tab-bb", "beta.pdf", "r1"),
    ]));
    let scopes = Scopes::default();
    let running: Arc<Mutex<Option<server::Running>>> = Arc::default();
    let record = profile.path().join("record.jsonl");
    let base = vec![
        ("PATH".into(), "/bin:/usr/bin".into()),
        ("FAKE_PROVIDER_BEHAVIOR".into(), behavior.into()),
        ("FAKE_PROVIDER_RECORD".into(), record.clone().into()),
        (
            "FAKE_PROVIDER_CHILD".into(),
            profile.path().join("child.pid").into(),
        ),
    ];
    let server_scopes = scopes.clone();
    let server_fake = fake.clone();
    let server_slot = running.clone();
    let environment = Arc::new(Environment {
        secrets: Store::open(profile.path(), Box::new(Memory::new())),
        profile: Some(profile.path().to_owned()),
        cwd: profile.path().to_owned(),
        base_env: base,
        lookup: Box::new(|_| None),
        server_url: Box::new(move || {
            let mut slot = server_slot.lock().unwrap();
            if slot.is_none() {
                *slot = Some(
                    server::start_embedded(server_scopes.clone(), server_fake.clone(), None)
                        .map_err(|e| e.to_string())?,
                );
            }
            Ok(slot.as_ref().unwrap().url())
        }),
    });
    let (send, events) = mpsc::unbounded();
    Rig {
        chats: Chats::new(scopes, environment, send),
        events,
        fake,
        _server: running,
        profile,
        record,
    }
}

impl Rig {
    fn guard(&self, tab: &str) -> Guard {
        self.fake.view.lock().unwrap().tab(tab).unwrap().guard()
    }

    fn key(&self, instance: &str, tab: &str) -> Key {
        Key {
            instance: instance.into(),
            owner: DocumentTab {
                tab: tab.into(),
                document: self.guard(tab).instance,
            },
        }
    }

    /// Applies events until `done` holds; returns how many were late.
    fn pump(&mut self, done: impl Fn(&Chats) -> bool) -> usize {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut late = 0;
        while !done(&self.chats) {
            assert!(Instant::now() < deadline, "timed out");
            match self.events.try_recv() {
                Ok(event) => {
                    if !self.chats.apply(event) {
                        late += 1;
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        late
    }

    fn settle(&mut self, key: &Key) {
        let key = key.clone();
        self.pump(move |c| c.get(&key).is_some_and(|c| !c.busy()));
    }

    fn last(&self, key: &Key) -> String {
        self.chats
            .get(key)
            .unwrap()
            .messages
            .last()
            .unwrap()
            .text
            .clone()
    }

    fn records(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(&self.record)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn gone(pid: u32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    !alive(pid)
}

#[test]
fn each_driver_chats_through_scoped_tools_and_reports_its_bound_document() {
    let _ = fake_provider();
    for driver in [Driver::Codex, Driver::Claude, Driver::Pi] {
        let mut rig = rig("");
        let key = rig.key(driver.id(), "tab-a");
        rig.chats.send(
            &key,
            &instance(driver.id(), driver),
            1,
            rig.guard("tab-a"),
            "hello".into(),
            None,
        );
        rig.settle(&key);
        // The user had tab B in front; the turn saw only its own document.
        assert_eq!(
            rig.last(&key),
            "Bound to alpha.pdf (1 tab); you said: hello",
            "{driver:?}"
        );
        let launch = rig
            .records()
            .into_iter()
            .find(|r| r["mode"] == driver.id())
            .unwrap();
        let args: Vec<String> = serde_json::from_value(launch["args"].clone()).unwrap();
        let env: Vec<String> = serde_json::from_value(launch["env"].clone()).unwrap();
        assert!(env.contains(&"EVB_MCP_TOKEN".to_owned()));
        // The token never appears in the arguments.
        assert!(
            !args
                .iter()
                .any(|a| a.len() >= 64 && a.chars().all(|c| c.is_ascii_hexdigit()))
        );
        match driver {
            Driver::Claude => {
                for flag in [
                    "--strict-mcp-config",
                    "--tools",
                    "--allowedTools",
                    "--setting-sources",
                ] {
                    assert!(args.contains(&flag.to_owned()), "{flag}");
                }
            }
            Driver::Pi => assert!(
                args.contains(&"--no-session".to_owned())
                    && args.contains(&"--no-builtin-tools".to_owned())
            ),
            Driver::Codex => assert!(args.iter().any(|a| a == "features.shell_tool=false")),
        }
        rig.chats.shutdown();
    }
}

#[test]
fn two_instances_of_one_driver_in_one_tab_reset_independently() {
    let mut rig = rig("");
    let (work, personal) = (
        rig.key("codex", "tab-a"),
        rig.key("codex-personal", "tab-a"),
    );
    for key in [&work, &personal] {
        rig.chats.send(
            key,
            &instance(&key.instance, Driver::Codex),
            1,
            rig.guard("tab-a"),
            format!("hi {}", key.instance),
            None,
        );
        rig.settle(key);
    }
    let (a, b) = (
        rig.chats.get(&work).unwrap().process_id().unwrap(),
        rig.chats.get(&personal).unwrap().process_id().unwrap(),
    );
    assert_ne!(a, b);
    rig.chats.discard(&work);
    assert!(gone(a), "the reset chat's provider survived");
    assert!(alive(b));
    assert!(rig.chats.get(&work).is_none());
    assert_eq!(
        rig.last(&personal),
        "Bound to alpha.pdf (1 tab); you said: hi codex-personal"
    );
    rig.chats.send(
        &personal,
        &instance("codex-personal", Driver::Codex),
        1,
        rig.guard("tab-a"),
        "again".into(),
        None,
    );
    rig.settle(&personal);
    assert_eq!(rig.chats.get(&personal).unwrap().process_id(), Some(b));
    rig.chats.shutdown();
    assert!(gone(b));
}

#[test]
fn codex_resumes_its_thread_and_claude_its_session_after_the_process_ends() {
    for driver in [Driver::Codex, Driver::Claude] {
        let mut rig = rig("");
        let key = rig.key(driver.id(), "tab-a");
        let instance = instance(driver.id(), driver);
        rig.chats
            .send(&key, &instance, 1, rig.guard("tab-a"), "one".into(), None);
        rig.settle(&key);
        let pid = rig.chats.get(&key).unwrap().process_id().unwrap();
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        rig.pump(|c| c.conversations.values().all(|c| c.process_id().is_none()));
        rig.chats
            .send(&key, &instance, 1, rig.guard("tab-a"), "two".into(), None);
        rig.settle(&key);
        assert!(
            rig.last(&key).ends_with("you said: two"),
            "{driver:?}: {}",
            rig.last(&key)
        );
        let records = rig.records();
        match driver {
            Driver::Codex => assert!(records.iter().any(|r| r["method"] == "thread/resume")),
            _ => {
                let second = records
                    .iter()
                    .filter(|r| r["mode"] == "claude")
                    .nth(1)
                    .unwrap();
                let args: Vec<String> = serde_json::from_value(second["args"].clone()).unwrap();
                let at = args.iter().position(|a| a == "--resume").unwrap();
                assert_eq!(args[at + 1], "session-1");
            }
        }
        rig.chats.shutdown();
    }
}

#[test]
fn a_late_reply_after_the_document_is_replaced_reaches_no_conversation() {
    let mut rig = rig("slow");
    let key = rig.key("claude", "tab-a");
    rig.chats.send(
        &key,
        &instance("claude", Driver::Claude),
        1,
        rig.guard("tab-a"),
        "summarize".into(),
        None,
    );
    rig.pump(|c| {
        c.conversations
            .values()
            .any(|c| c.messages.iter().any(|m| m.role == Role::Assistant))
    });
    let pid = rig.chats.get(&key).unwrap().process_id().unwrap();
    // The user opens another book in the same tab while the reply streams.
    rig.fake.view.lock().unwrap().tabs[0].instance = Some(77);
    let live = |owner: &DocumentTab| owner.tab != "tab-a" || owner.document == Some(77);
    rig.chats.retain_documents(&live);
    assert!(rig.chats.get(&key).is_none());
    assert!(gone(pid));
    // Whatever the old process managed to send is dropped.
    std::thread::sleep(Duration::from_millis(100));
    while let Ok(event) = rig.events.try_recv() {
        assert!(!rig.chats.apply(event));
    }
    assert!(rig.chats.conversations.is_empty());
}

#[test]
fn stop_interrupts_each_driver_and_ends_the_turns_grant() {
    for driver in [Driver::Codex, Driver::Claude, Driver::Pi] {
        let mut rig = rig("slow");
        let key = rig.key(driver.id(), "tab-a");
        let instance = instance(driver.id(), driver);
        rig.chats
            .send(&key, &instance, 1, rig.guard("tab-a"), "long".into(), None);
        rig.pump(|c| {
            c.conversations
                .values()
                .any(|c| c.messages.iter().any(|m| m.role == Role::Assistant))
        });
        rig.chats.stop(&key);
        rig.settle(&key);
        assert_eq!(rig.last(&key), "Interrupted", "{driver:?}");
        // The process stays for the next message.
        assert!(rig.chats.get(&key).unwrap().process_id().is_some_and(alive));
        rig.chats.shutdown();
    }
}

#[test]
fn provider_failures_are_reported_and_leave_no_process() {
    let _ = fake_provider();
    let cases: &[(Driver, &str, &str)] = &[
        (Driver::Codex, "login", "codex login"),
        (Driver::Claude, "login", "sign in"),
        (Driver::Codex, "malformed", "malformed output"),
        (Driver::Claude, "malformed", "malformed output"),
        (Driver::Codex, "exit", "exited"),
        (Driver::Pi, "exit", "exited"),
        (Driver::Claude, "expose", "outside EVB Viewer"),
        (Driver::Codex, "expose", "outside EVB Viewer"),
        (Driver::Pi, "expose", "isolation"),
    ];
    for (driver, behavior, expected) in cases {
        let mut rig = rig(behavior);
        let key = rig.key(driver.id(), "tab-a");
        rig.chats.send(
            &key,
            &instance(driver.id(), *driver),
            1,
            rig.guard("tab-a"),
            "go".into(),
            None,
        );
        rig.settle(&key);
        let conversation = rig.chats.get(&key).unwrap();
        assert!(
            conversation
                .messages
                .iter()
                .any(|m| m.role == Role::Notice && m.text.contains(expected)),
            "{driver:?} {behavior}: {:?}",
            conversation.messages
        );
        // Wait for the exit event, then check that every process is gone.
        rig.pump(|c| {
            c.conversations.values().all(|c| c.process_id().is_none())
                || c.conversations.values().all(|c| !c.busy())
        });
        for record in rig
            .records()
            .iter()
            .filter_map(|r| r["mode"].as_str().and(r["pid"].as_u64()))
        {
            if conversation_alive(&rig, &key) {
                continue;
            }
            assert!(
                gone(record as u32),
                "{driver:?} {behavior}: provider {record} survived"
            );
        }
        rig.chats.shutdown();
        for record in rig.records().iter().filter_map(|r| r["pid"].as_u64()) {
            assert!(gone(record as u32));
        }
    }
    // A missing CLI starts nothing.
    let mut rig = rig("");
    let key = rig.key("claude", "tab-a");
    let mut missing = instance("claude", Driver::Claude);
    missing.binary_path = Some(rig.profile.path().join("no-such-claude"));
    rig.chats
        .send(&key, &missing, 1, rig.guard("tab-a"), "go".into(), None);
    rig.settle(&key);
    assert!(
        rig.last(&key).contains("Claude Code was not found"),
        "{}",
        rig.last(&key)
    );
    assert!(rig.records().is_empty());
}

fn conversation_alive(rig: &Rig, key: &Key) -> bool {
    rig.chats.get(key).is_some_and(|c| c.process_id().is_some())
}

#[test]
fn closing_a_provider_kills_what_it_started() {
    let mut rig = rig("child");
    let key = rig.key("codex", "tab-a");
    rig.chats.send(
        &key,
        &instance("codex", Driver::Codex),
        1,
        rig.guard("tab-a"),
        "go".into(),
        None,
    );
    rig.settle(&key);
    let child: u32 = std::fs::read_to_string(rig.profile.path().join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(alive(child));
    rig.chats.shutdown();
    assert!(gone(child), "the provider's own child outlived it");
    drop(rig.events.next());
}

/// AS5 spike: the Claude route through the installed CLI's documented stdio
/// interface. Needs a logged-in `claude` on PATH and `EVB_AS5_SPIKE=1`; it
/// sends three short turns to the account's provider.
#[test]
#[ignore = "talks to the real Claude CLI"]
fn as5_spike_real_claude_cli() {
    assert_eq!(std::env::var("EVB_AS5_SPIKE").as_deref(), Ok("1"));
    let mut rig = rig("");
    let base: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let env = Arc::get_mut(&mut rig.chats.environment).unwrap();
    env.base_env = base;
    env.lookup = Box::new(|name| std::env::var_os(name));
    let mut claude = instance("claude", Driver::Claude);
    claude.binary_path = None;
    let key = rig.key("claude", "tab-a");
    let model = std::env::var("EVB_AS5_MODEL").ok().or(Some("haiku".into()));
    let started = Instant::now();
    rig.chats.send(
        &key,
        &claude,
        1,
        rig.guard("tab-a"),
        "Use the evb_workspace_snapshot tool and tell me only the file name of the open document."
            .into(),
        model.clone(),
    );
    let mut deltas = 0;
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut first_delta = None;
    while rig.chats.get(&key).is_none_or(|c| c.busy()) {
        assert!(Instant::now() < deadline, "first turn timed out");
        match rig.events.try_recv() {
            Ok(event) => {
                if matches!(event.event, Ok(Event::Delta(_))) {
                    deltas += 1;
                    first_delta.get_or_insert(started.elapsed());
                }
                rig.chats.apply(event);
            }
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let reply = rig.last(&key);
    println!(
        "turn 1 after {:?} (first delta {:?}, {deltas} deltas): {reply}",
        started.elapsed(),
        first_delta
    );
    assert!(reply.contains("alpha.pdf"), "{reply}");
    assert!(deltas > 0, "no streaming");
    let session = rig
        .chats
        .get(&key)
        .unwrap()
        .resumable
        .clone()
        .expect("session id");
    // Stop: interrupt a long answer.
    rig.chats.send(
        &key,
        &claude,
        1,
        rig.guard("tab-a"),
        "Count slowly from 1 to 400, one number per line.".into(),
        model.clone(),
    );
    rig.pump(|c| {
        c.conversations.values().any(|c| {
            c.messages
                .last()
                .is_some_and(|m| m.role == Role::Assistant && m.text.len() > 20)
        })
    });
    let stop = Instant::now();
    rig.chats.stop(&key);
    rig.settle(&key);
    println!("stop settled in {:?}: {}", stop.elapsed(), rig.last(&key));
    assert_eq!(rig.last(&key), "Interrupted");
    // Resume in a new process with the session id.
    let pid = rig.chats.get(&key).unwrap().process_id().unwrap();
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    rig.pump(|c| c.conversations.values().all(|c| c.process_id().is_none()));
    rig.chats.send(
        &key,
        &claude,
        1,
        rig.guard("tab-a"),
        "Without using any tool: what file name did you report in your first answer?".into(),
        model,
    );
    rig.settle(&key);
    let resumed = rig.last(&key);
    println!("resumed session {session}: {resumed}");
    assert!(resumed.contains("alpha.pdf"), "{resumed}");
    rig.chats.shutdown();
}
