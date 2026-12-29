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
        ("TERM".into(), "xterm".into()),
        ("PATH".into(), "/bin:/usr/bin".into()),
        ("FAKE_PROVIDER_BEHAVIOR".into(), behavior.into()),
        ("FAKE_PROVIDER_RECORD".into(), record.clone().into()),
        (
            "FAKE_PROVIDER_CHILD".into(),
            profile.path().join("child.pid").into(),
        ),
        (
            "FAKE_PROVIDER_LOST_SESSION".into(),
            profile.path().join("lost").into(),
        ),
    ];
    let server_scopes = scopes.clone();
    let server_fake = fake.clone();
    let server_slot = running.clone();
    let environment = Arc::new(Environment {
        secrets: Store::open(profile.path(), Box::new(Memory::new())),
        profile: Some(profile.path().to_owned()),
        cwd: profile.path().to_owned(),
        shell: Arc::new(ShellEnvironment::new(base)),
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

    /// No event from the retired process may reach the conversation.
    fn drain_late_until(&mut self, key: &Key, done: impl Fn(&Tagged) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            match self.events.try_recv() {
                Ok(event) => {
                    let finished = event.key == *key && done(&event);
                    assert!(!self.chats.apply(event));
                    if finished {
                        return;
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        panic!("timed out waiting for late event on {key:?}");
    }

    /// The only conversation's process, once it answers.
    fn pid_once_running(&mut self) -> u32 {
        let answering = |c: &Conversation| c.messages.iter().any(|m| m.role == Role::Assistant);
        self.pump(|chats| chats.conversations.values().any(answering));
        let conversation = self.chats.conversations.values().next().unwrap();
        conversation.process_id().unwrap()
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

fn say(text: &str, model: Option<String>) -> Outgoing {
    let text = text.to_owned();
    Outgoing {
        leave_unsaved: false,
        shown: text.clone(),
        text,
        images: Vec::new(),
        settings: Settings {
            model,
            ..Settings::default()
        },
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
        rig.chats
            .send(
                &key,
                &instance(driver.id(), driver),
                1,
                rig.guard("tab-a"),
                say("hello", None),
            )
            .unwrap();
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
        // A command file on Windows is given nothing after a line break, and `cmd.exe` takes at most
        // 8,191 characters, with the program, the model and the session to resume.
        assert!(!args.iter().any(|a| a.contains('\n')), "{driver:?}");
        let length: usize = args.iter().map(|a| a.replace('"', "\"\"").len() + 3).sum();
        assert!(length < 7_600, "{driver:?}: {length}");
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
        rig.chats
            .send(
                key,
                &instance(&key.instance, Driver::Codex),
                1,
                rig.guard("tab-a"),
                say(&format!("hi {}", key.instance), None),
            )
            .unwrap();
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
    rig.chats
        .send(
            &personal,
            &instance("codex-personal", Driver::Codex),
            1,
            rig.guard("tab-a"),
            say("again", None),
        )
        .unwrap();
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
            .send(&key, &instance, 1, rig.guard("tab-a"), say("one", None))
            .unwrap();
        rig.settle(&key);
        let pid = rig.chats.get(&key).unwrap().process_id().unwrap();
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        rig.pump(|c| c.conversations.values().all(|c| c.process_id().is_none()));
        rig.chats
            .send(&key, &instance, 1, rig.guard("tab-a"), say("two", None))
            .unwrap();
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
fn codex_reports_fresh_context_only_when_it_replaces_an_earlier_conversation() {
    for (behavior, previous) in [
        ("refuse-resume", true),
        ("refuse-resume", false),
        ("", true),
    ] {
        let mut rig = rig(behavior);
        let key = rig.key("codex", "tab-a");
        let chat = rig.chats.open(&key, Driver::Codex);
        chat.resumable = Some("other-home".into());
        if previous {
            chat.messages
                .push(Message::says(Role::Assistant, "earlier".into()));
        }
        rig.chats
            .send(
                &key,
                &instance("codex", Driver::Codex),
                1,
                rig.guard("tab-a"),
                say("continue", None),
            )
            .unwrap();
        rig.settle(&key);
        let chat = rig.chats.get(&key).unwrap();
        let fresh = behavior == "refuse-resume";
        assert_eq!(
            chat.resumable.as_deref(),
            Some(if fresh { "thread-1" } else { "other-home" })
        );
        let records = rig.records();
        assert!(records.iter().any(|r| r["method"] == "thread/resume"));
        assert_eq!(records.iter().any(|r| r["method"] == "thread/start"), fresh);
        assert!(rig.last(&key).ends_with("you said: continue"));
        let notices: Vec<_> = chat
            .messages
            .iter()
            .filter_map(|m| m.notice.as_ref())
            .collect();
        if fresh && previous {
            let expected = Notice::new(
                "dialogs.agentAssistant.freshContext",
                &[("provider", "Codex")],
            );
            assert_eq!(notices, [&expected]);
            assert_eq!(chat.messages[2].notice.as_ref(), Some(&expected));
            assert!(
                chat.messages[2]
                    .text
                    .starts_with("Codex could not continue")
            );
        } else {
            assert!(notices.is_empty());
        }
        rig.chats.shutdown();
    }
}

#[test]
fn a_late_reply_after_the_document_is_replaced_reaches_no_conversation() {
    let mut rig = rig("slow");
    let key = rig.key("claude", "tab-a");
    rig.chats
        .send(
            &key,
            &instance("claude", Driver::Claude),
            1,
            rig.guard("tab-a"),
            say("summarize", None),
        )
        .unwrap();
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
    rig.drain_late_until(&key, |e| matches!(e.event, Ok(Event::Exited(_))));
    assert!(rig.chats.conversations.is_empty());
}

#[test]
fn stop_interrupts_each_driver_and_ends_the_turns_grant() {
    for driver in [Driver::Codex, Driver::Claude, Driver::Pi] {
        let mut rig = rig("slow");
        let key = rig.key(driver.id(), "tab-a");
        let instance = instance(driver.id(), driver);
        rig.chats
            .send(&key, &instance, 1, rig.guard("tab-a"), say("long", None))
            .unwrap();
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

/// A provider that hangs does not hold the chat: after the limit its process is ended, the text so
/// far stays, and the next message gets an answer from a new process.
#[test]
fn a_stop_the_provider_does_not_confirm_ends_its_process_and_keeps_the_chat() {
    for driver in [Driver::Codex, Driver::Claude, Driver::Pi] {
        let mut rig = rig("");
        rig.chats.stop_limit = Duration::from_millis(300);
        let key = rig.key(driver.id(), "tab-a");
        let instance = instance(driver.id(), driver);
        let send = |rig: &mut Rig, text: &str| {
            rig.chats
                .send(&key, &instance, 1, rig.guard("tab-a"), say(text, None))
                .unwrap();
        };
        send(&mut rig, "[slow] first");
        let pid = rig.pid_once_running();
        // SAFETY: a child of this test, which hangs from here on.
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGSTOP) }, 0);
        while let Ok(event) = rig.events.try_recv() {
            rig.chats.apply(event);
        }
        let answer = |chats: &Chats| {
            let messages = &chats.get(&key).unwrap().messages;
            let answer = messages.iter().find(|m| m.role == Role::Assistant);
            answer.unwrap().text.clone()
        };
        let before = answer(&rig.chats);
        rig.chats.stop(&key);
        rig.settle(&key);
        let notices: Vec<_> = rig
            .chats
            .get(&key)
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.role == Role::Notice)
            .map(|m| m.text.clone())
            .collect();
        assert_eq!(notices[0], "Interrupted", "{driver:?}");
        // Only Pi loses what was said before, and says so.
        assert_eq!(
            notices.len(),
            if driver == Driver::Pi { 2 } else { 1 },
            "{notices:?}"
        );
        assert!(answer(&rig.chats).starts_with(&before), "{driver:?}");
        assert!(gone(pid), "{driver:?} outlived its stop");

        send(&mut rig, "second");
        rig.settle(&key);
        let chat = rig.chats.get(&key).unwrap();
        assert_eq!(chat.status, Status::Idle, "{driver:?}");
        assert!(
            chat.process_id().is_some_and(|new| new != pid),
            "{driver:?}"
        );
        assert_eq!(chat.messages.last().unwrap().role, Role::Assistant);
        rig.chats.shutdown();
    }
}

/// Claude's session file is gone: the message that finds out opens a new session, the old text stays
/// here, and none of it is sent again.
#[test]
fn a_lost_claude_session_starts_anew_and_says_so_once() {
    let _ = fake_provider();
    for how in ["stdout", "stderr only"] {
        let mut rig = rig("");
        let key = rig.key("claude", "tab-a");
        let claude = instance("claude", Driver::Claude);
        let send = |rig: &mut Rig, text: &str| {
            rig.chats
                .send(&key, &claude, 1, rig.guard("tab-a"), say(text, None))
                .unwrap();
            rig.settle(&key);
        };
        send(&mut rig, "one");
        let pid = rig.chats.get(&key).unwrap().process_id().unwrap();
        // SAFETY: a child of this test.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        rig.pump(|c| c.conversations.values().all(|c| c.process_id().is_none()));
        let lost = rig.profile.path().join("lost");
        std::fs::write(&lost, how).unwrap();

        send(&mut rig, "two");
        let messages = &rig.chats.get(&key).unwrap().messages;
        let shown: Vec<_> = messages
            .iter()
            .map(|m| (m.role.clone(), m.text.as_str()))
            .collect();
        let answer = "Bound to alpha.pdf (1 tab); you said:";
        assert_eq!(
            shown,
            [
                (Role::User, "one"),
                (Role::Assistant, format!("{answer} one").as_str()),
                (Role::User, "two"),
                (
                    Role::Notice,
                    "Claude could not continue the earlier conversation in this setup, so it starts with a fresh context."
                ),
                (Role::Assistant, format!("{answer} two").as_str()),
            ],
            "{how}"
        );
        // The new session goes on by itself.
        send(&mut rig, "three");
        assert_eq!(rig.last(&key), format!("{answer} three"), "{how}");
        let records = rig.records();
        let read = records.iter().filter(|r| r["method"] == "user").count();
        assert_eq!(read, 3, "each message was read once: {how}");
        rig.chats.shutdown();
    }
}

/// A provider that reads nothing holds its sender in a write. Whatever ends the conversation soon
/// after Stop does not wait for that sender, and the process and what it started are gone.
#[test]
fn a_blocked_sender_holds_neither_the_window_nor_the_process() {
    let _ = fake_provider();
    type End = fn(&mut Chats, &Key);
    let ends: [(&str, End); 6] = [
        ("new chat", |chats, key| chats.discard(key)),
        ("tab closed", |chats, _| chats.retain_documents(&|_| false)),
        ("provider removed", |chats, key| {
            chats.retire_instance(&key.instance, true);
        }),
        ("provider changed", |chats, key| {
            chats.retire_instance(&key.instance, false);
        }),
        ("process ended", |chats, key| {
            chats.stop_provider_process(key)
        }),
        ("quit", |chats, _| chats.shutdown()),
    ];
    for (name, end) in ends {
        let mut rig = rig("deaf,child");
        let key = rig.key("claude", "tab-a");
        let claude = instance("claude", Driver::Claude);
        let long = "long ".repeat(200_000);
        rig.chats
            .send(&key, &claude, 1, rig.guard("tab-a"), say(&long, None))
            .unwrap();
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !done() {
                assert!(Instant::now() < deadline, "{name}: {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let child = rig.profile.path().join("child.pid");
        let started = || std::fs::read_to_string(&child).is_ok_and(|pid| !pid.is_empty());
        until("the provider started", &started);
        let process = rig.chats.get(&key).unwrap().process.clone();
        let held = || process.try_lock().is_err();
        until("the sender is blocked", &held);
        std::thread::sleep(Duration::from_millis(50));
        assert!(held(), "{name}: the message went through");

        let before = Instant::now();
        rig.chats.stop(&key);
        end(&mut rig.chats, &key);
        let took = before.elapsed();
        assert!(took < Duration::from_secs(2), "{name} waited {took:?}");
        let provider = rig.records()[0]["pid"].as_u64().unwrap() as u32;
        let child: u32 = std::fs::read_to_string(&child).unwrap().parse().unwrap();
        assert!(gone(provider), "{name}: the provider survived");
        assert!(gone(child), "{name}: its child survived");
        rig.chats.shutdown();
    }
}

/// Once text or a tool call has arrived, the message was read, and a lost session never sends it again.
#[test]
fn a_session_lost_after_any_output_sends_nothing_twice() {
    let _ = fake_provider();
    let text = || Event::Delta {
        item_id: None,
        text: "Partial".into(),
    };
    let tool = || Event::Tool {
        call: None,
        name: "evb_workspace_snapshot".into(),
        action: None,
        target: None,
        dry_run: false,
    };
    for (first, sends) in [(None, 1), (Some(text()), 0), (Some(tool()), 0)] {
        let mut rig = rig("");
        let key = rig.key("claude", "tab-a");
        rig.chats.open(&key, Driver::Claude).resumable = Some("session-0".into());
        let claude = instance("claude", Driver::Claude);
        rig.chats
            .send(&key, &claude, 1, rig.guard("tab-a"), say("question", None))
            .unwrap();
        // Only the events below are applied, whatever the process itself reports.
        let turn = rig.chats.get(&key).unwrap().active_turn();
        let generation = rig.chats.get(&key).unwrap().generation;
        for event in first.clone().into_iter().chain([Event::SessionLost]) {
            rig.chats.apply(Tagged {
                key: key.clone(),
                generation,
                event: Ok(event),
            });
        }
        let chat = rig.chats.get(&key).unwrap();
        assert_eq!(chat.resumable, None);
        assert!(chat.active_turn() != turn, "the old turn ended");
        assert_eq!(usize::from(chat.busy()), sends, "after {first:?}");
        rig.chats.shutdown();
    }
}

/// Changing an instance cancels its turn and ends its process, and the next
/// message starts a new one; deleting it takes the conversation along.
#[test]
fn a_changed_instance_stops_its_turn_and_a_deleted_one_its_conversation() {
    for driver in [Driver::Codex, Driver::Claude, Driver::Pi] {
        let mut rig = rig("slow");
        let key = rig.key(driver.id(), "tab-a");
        let instance = instance(driver.id(), driver);
        let send = |rig: &mut Rig| {
            let guard = rig.guard("tab-a");
            rig.chats
                .send(&key, &instance, 1, guard, say("long", None))
                .unwrap();
            let before = rig.chats.get(&key).unwrap().messages.len();
            rig.pump(|c| c.get(&key).is_some_and(|c| c.messages.len() > before));
            rig.chats.get(&key).unwrap().process_id().unwrap()
        };
        let first = send(&mut rig);
        rig.chats.retire_instance("another", true);
        assert!(alive(first) && rig.chats.get(&key).unwrap().busy());
        rig.chats.retire_instance(driver.id(), false);
        assert!(!rig.chats.get(&key).unwrap().busy());
        assert_eq!(rig.last(&key), "Interrupted", "{driver:?}");
        assert!(gone(first));
        let second = send(&mut rig);
        assert_ne!(first, second);
        rig.chats.retire_instance(driver.id(), true);
        assert!(rig.chats.get(&key).is_none());
        assert!(gone(second));
        rig.chats.shutdown();
    }
}

/// A conversation that goes while its provider starts takes its message along,
/// and a chat started right after in the same tab is not cancelled with it.
#[test]
fn a_conversation_discarded_while_its_provider_starts_sends_nothing() {
    let ends: [fn(&mut Chats, &Key); 4] = [
        |chats, key| chats.discard(key),
        |chats, _| chats.retain_documents(&|_| false),
        |chats, key| chats.retire_instance(&key.instance, true),
        |chats, _| chats.shutdown(),
    ];
    for (case, end) in ends.into_iter().enumerate() {
        let mut rig = rig("");
        let key = rig.key("codex", "tab-a");
        let codex = instance("codex", Driver::Codex);
        let guard = rig.guard("tab-a");
        rig.chats
            .send(&key, &codex, 1, guard, say("discarded", None))
            .unwrap();
        assert_eq!(rig.chats.get(&key).unwrap().status, Status::Starting);
        end(&mut rig.chats, &key);
        let guard = rig.guard("tab-a");
        rig.chats
            .send(&key, &codex, 1, guard, say("kept", None))
            .unwrap();
        rig.settle(&key);
        assert!(rig.last(&key).ends_with("you said: kept"), "case {case}");
        let kept = rig.chats.get(&key).unwrap().process_id().unwrap();
        // The discarded start was refused or ended; only the new chat's provider stays.
        let launched = |rig: &Rig| -> Vec<u32> {
            let records = rig.records();
            let launches = records.iter().filter(|r| r["mode"].is_string());
            launches
                .map(|r| r["pid"].as_u64().unwrap() as u32)
                .collect()
        };
        for pid in launched(&rig) {
            assert!(pid == kept || gone(pid), "case {case}: a provider survived");
        }
        let turns = noted(&rig.records(), "turn/start").len();
        assert_eq!(turns, 1, "case {case}");
        rig.chats.shutdown();
    }
}

#[test]
fn a_start_finishing_after_stop_cannot_reopen_the_retired_process() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let codex = instance("codex", Driver::Codex);
    let (entered, starting) = std::sync::mpsc::channel();
    let (resume, waiting) = std::sync::mpsc::channel();
    let waiting = Mutex::new(waiting);
    let environment = Arc::get_mut(&mut rig.chats.environment).unwrap();
    let server = std::mem::replace(&mut environment.server_url, Box::new(|| unreachable!()));
    environment.server_url = Box::new(move || {
        if entered.send(()).is_ok() {
            waiting
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(20))
                .unwrap();
        }
        server()
    });
    rig.chats
        .send(&key, &codex, 1, rig.guard("tab-a"), say("cancelled", None))
        .unwrap();
    starting.recv_timeout(Duration::from_secs(20)).unwrap();
    drop(starting);
    let chat = rig.chats.get(&key).unwrap();
    let token = rig.chats.scopes.issue(chat.session_key()).unwrap();
    let children = chat.children.clone();
    rig.chats.stop_provider_process(&key);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !children.ended() {
        assert!(Instant::now() < deadline, "start was not retired");
        std::thread::sleep(Duration::from_millis(5));
    }
    resume.send(()).unwrap();
    rig.drain_late_until(&key, |event| event.event.is_err());
    assert!(rig.chats.scopes.authenticate(&token).is_none());
    rig.chats
        .send(&key, &codex, 1, rig.guard("tab-a"), say("kept", None))
        .unwrap();
    rig.settle(&key);
    assert!(rig.last(&key).ends_with("you said: kept"));
    assert_eq!(noted(&rig.records(), "turn/start").len(), 1);
    rig.chats.shutdown();
}

#[test]
fn ending_the_process_keeps_the_waiting_message_and_the_next_one_resumes() {
    let mut rig = rig("");
    let key = rig.key("claude", "tab-a");
    let claude = instance("claude", Driver::Claude);
    let send = |rig: &mut Rig, text: &str| {
        let guard = rig.guard("tab-a");
        rig.chats
            .send(&key, &claude, 1, guard, say(text, None))
            .unwrap();
    };
    send(&mut rig, "[slow] first");
    let pid = rig.pid_once_running();
    send(&mut rig, "second");
    rig.chats.stop_provider_process(&key);
    // A second click finds nothing to do.
    rig.chats.stop_provider_process(&key);
    let conversation = rig.chats.get(&key).unwrap();
    assert!(!conversation.busy());
    assert!(conversation.messages.iter().any(|m| m.text == "second"));
    assert!(gone(pid));
    send(&mut rig, "third");
    rig.settle(&key);
    assert!(rig.last(&key).ends_with("you said: third"));
    rig.chats.shutdown();
}

#[test]
fn unexpected_provider_exit_during_an_answer_preserves_partial_text_and_next_turn() {
    for driver in Driver::ALL {
        let mut rig = rig("");
        let key = rig.key(driver.id(), "tab-a");
        let inst = instance(driver.id(), driver);
        rig.chats
            .send(
                &key,
                &inst,
                1,
                rig.guard("tab-a"),
                say("[exit-mid-answer] first", None),
            )
            .unwrap();
        // The synthetic child flushes partial text, then exits. Do not depend
        // on how long the transient Streaming presentation lasts.
        rig.pump(|chats| {
            chats
                .get(&key)
                .is_some_and(|c| !c.busy() && c.process_id().is_none())
        });
        let chat = rig.chats.get(&key).unwrap();
        assert!(
            chat.messages
                .iter()
                .any(|m| m.role == Role::Assistant && m.text == "Partial answer"),
            "{driver:?} partial answer lost"
        );
        assert!(
            chat.messages.iter().any(|m| m.role == Role::Notice),
            "{driver:?} no interruption notice"
        );
        rig.chats
            .send(&key, &inst, 1, rig.guard("tab-a"), say("next", None))
            .unwrap();
        rig.settle(&key);
        assert!(rig.last(&key).ends_with("you said: next"), "{driver:?}");
        rig.chats.shutdown();
    }
}

#[test]
fn provider_error_keeps_its_original_text() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let generation = rig.chats.open(&key, Driver::Codex).generation;
    let detail = "Codex could not start: executable unavailable.";
    assert!(rig.chats.apply(Tagged {
        key: key.clone(),
        generation,
        event: Ok(Event::Failed(detail.into())),
    }));
    assert_eq!(rig.last(&key), detail);
}

#[test]
fn secret_arguments_cannot_be_echoed_by_a_startup_refusal() {
    let mut rig = rig("");
    let key = rig.key("claude", "tab-a");
    let mut claude = instance("claude", Driver::Claude);
    claude.launch_args_secret = true;
    rig.chats
        .environment
        .secrets
        .set("claude", providers::store::LAUNCH_ARGS, "-private-flag")
        .unwrap();
    rig.chats
        .send(&key, &claude, 1, rig.guard("tab-a"), say("hello", None))
        .unwrap();
    rig.settle(&key);
    assert_eq!(
        rig.last(&key),
        "The provider could not complete this request."
    );
}

#[test]
fn only_the_launch_with_a_secret_filters_its_failure() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    for (secret, expected) in [
        (Some("Net"), "The provider could not complete this request."),
        (Some("Network"), "[redacted] unavailable."),
        (None, "Network unavailable."),
    ] {
        let mut codex = instance("codex", Driver::Codex);
        if let Some(value) = secret {
            rig.chats
                .environment
                .secrets
                .set("codex", "env:EXAMPLE", value)
                .unwrap();
            codex.environment.push(providers::EnvEntry {
                name: "EXAMPLE".into(),
                value: None,
                secret: true,
                legacy_blob: false,
            });
        }
        rig.chats
            .send(
                &key,
                &codex,
                1,
                rig.guard("tab-a"),
                say("[network-failure]", None),
            )
            .unwrap();
        rig.settle(&key);
        assert_eq!(rig.last(&key), expected);
        rig.chats.discard(&key);
    }
}

#[test]
fn a_failed_providers_exit_cannot_end_the_waiting_message() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let codex = instance("codex", Driver::Codex);
    let send = |rig: &mut Rig, text: &str| {
        rig.chats
            .send(&key, &codex, 1, rig.guard("tab-a"), say(text, None))
            .unwrap();
    };
    send(&mut rig, "[slow] first");
    streaming(&mut rig, &key);
    let generation = rig.chats.get(&key).unwrap().generation;
    send(&mut rig, "next");
    // Deliver the terminal pair in order, before pumping any reply to the new turn.
    let old = |event| Tagged {
        key: key.clone(),
        generation,
        event: Ok(event),
    };
    assert!(
        rig.chats
            .apply(old(Event::Failed("Network unavailable.".into())))
    );
    assert!(
        !rig.chats
            .apply(old(Event::Exited("provider stopped".into())))
    );
    rig.settle(&key);
    assert!(rig.last(&key).ends_with("you said: next"));
    let records = rig.records();
    assert!(records.iter().any(|r| r["method"] == "thread/resume"));
    assert_eq!(noted(&records, "turn/start").len(), 2);
    rig.chats.shutdown();
}

#[test]
fn claude_without_a_session_id_restarts_after_failure_and_reports_lost_context() {
    let mut rig = rig("no-session-id");
    let key = rig.key("claude", "tab-a");
    let claude = instance("claude", Driver::Claude);
    let send = |rig: &mut Rig, text: &str| {
        rig.chats
            .send(&key, &claude, 1, rig.guard("tab-a"), say(text, None))
            .unwrap();
    };
    send(&mut rig, "[slow] first");
    streaming(&mut rig, &key);
    let chat = rig.chats.get(&key).unwrap();
    assert!(chat.resumable.is_none());
    let pid = chat.process_id().unwrap();
    let generation = chat.generation;
    send(&mut rig, "next");
    assert!(rig.chats.apply(Tagged {
        key: key.clone(),
        generation,
        event: Ok(Event::Failed("Network unavailable.".into())),
    }));
    rig.settle(&key);
    assert!(rig.last(&key).ends_with("you said: next"));
    let chat = rig.chats.get(&key).unwrap();
    assert_ne!(chat.process_id().unwrap(), pid);
    let fresh = Notice::new(
        "dialogs.agentAssistant.freshContext",
        &[("provider", "Claude")],
    );
    assert!(
        chat.messages
            .iter()
            .any(|m| m.notice.as_ref() == Some(&fresh))
    );
    rig.chats.shutdown();
}

#[test]
fn interrupting_claude_without_a_session_retires_the_process_and_its_grant() {
    let mut rig = rig("no-session-id");
    let key = rig.key("claude", "tab-a");
    let claude = instance("claude", Driver::Claude);
    rig.chats
        .send(
            &key,
            &claude,
            1,
            rig.guard("tab-a"),
            say("[slow] first", None),
        )
        .unwrap();
    let pid = rig.pid_once_running();
    let chat = rig.chats.get(&key).unwrap();
    assert!(chat.resumable.is_none());
    let token = rig.chats.scopes.issue(chat.session_key()).unwrap();
    rig.chats.stop(&key);
    rig.settle(&key);
    assert!(rig.chats.scopes.authenticate(&token).is_none());
    assert!(gone(pid));
    assert!(rig.last(&key).starts_with("Claude could not continue"));
    rig.chats.shutdown();
}

#[test]
fn pi_keeps_its_conversation_after_a_settled_network_error() {
    let mut rig = rig("");
    let key = rig.key("pi", "tab-a");
    let pi = instance("pi", Driver::Pi);
    let send = |rig: &mut Rig, text: &str| {
        rig.chats
            .send(&key, &pi, 1, rig.guard("tab-a"), say(text, None))
            .unwrap();
        rig.settle(&key);
    };
    send(&mut rig, "first");
    let pid = rig.chats.get(&key).unwrap().process_id().unwrap();
    send(&mut rig, "[network-failure]");
    assert_eq!(rig.last(&key), "Network unavailable.");
    assert_eq!(rig.chats.get(&key).unwrap().process_id(), Some(pid));
    send(&mut rig, "next");
    assert!(rig.last(&key).ends_with("you said: next"));
    let chat = rig.chats.get(&key).unwrap();
    assert_eq!(chat.process_id(), Some(pid));
    let notices: Vec<_> = chat
        .messages
        .iter()
        .filter(|m| m.role == Role::Notice)
        .map(|m| m.text.as_str())
        .collect();
    assert_eq!(notices, ["Network unavailable."]);
    rig.chats.shutdown();
}

#[test]
fn codex_network_error_settles_once_and_the_next_turn_answers() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let codex = instance("codex", Driver::Codex);
    let send = |rig: &mut Rig, text: &str| {
        rig.chats
            .send(&key, &codex, 1, rig.guard("tab-a"), say(text, None))
            .unwrap();
    };
    send(&mut rig, "[network-failure]");
    rig.settle(&key);
    let messages = &rig.chats.get(&key).unwrap().messages;
    assert!(
        messages
            .iter()
            .any(|m| m.role == Role::Assistant && m.text == "Partial answer"),
        "{messages:?}"
    );
    assert_eq!(rig.last(&key), "Network unavailable.");
    send(&mut rig, "next");
    rig.settle(&key);
    assert!(rig.last(&key).ends_with("you said: next"));
    let notices = rig
        .chats
        .get(&key)
        .unwrap()
        .messages
        .iter()
        .filter(|m| m.role == Role::Notice && m.text == "Network unavailable.")
        .count();
    assert_eq!(notices, 1);
    rig.chats.shutdown();
}

/// The conversation ends each of `texts` in turn; returns its notices.
fn codex_answers_after(texts: &[&str], steer: bool) -> Vec<String> {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let codex = instance("codex", Driver::Codex);
    for text in texts.iter().chain(&["next"]) {
        rig.chats
            .send(&key, &codex, 1, rig.guard("tab-a"), say(text, None))
            .unwrap();
        if steer {
            // A steer sent earlier would replace the message it follows.
            let deadline = Instant::now() + Duration::from_secs(20);
            while !rig.records().iter().any(|r| r["method"] == "turn/start") {
                assert!(Instant::now() < deadline, "the turn did not start");
                std::thread::sleep(Duration::from_millis(5));
            }
        } else {
            rig.settle(&key);
        }
    }
    rig.settle(&key);
    let messages = &rig.chats.get(&key).unwrap().messages;
    assert!(
        messages.last().unwrap().text.ends_with("you said: next"),
        "{messages:?}"
    );
    let notices = messages
        .iter()
        .filter(|m| m.role == Role::Notice)
        .map(|m| m.text.clone())
        .collect();
    rig.chats.shutdown();
    notices
}

#[test]
fn a_codex_error_without_a_completion_ends_its_turn_and_no_later_one() {
    let failed = "[error-without-completion]";
    assert_eq!(
        codex_answers_after(&[failed], false),
        ["Network unavailable."]
    );
    // The message waiting behind the failed turn is sent too.
    codex_answers_after(&[failed], true);
}

#[test]
fn a_codex_error_before_a_refused_start_is_not_charged_to_the_next_turn() {
    assert_eq!(
        codex_answers_after(&["[error-then-refusal]"], false),
        ["Network unavailable."]
    );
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
        rig.chats
            .send(
                &key,
                &instance(driver.id(), *driver),
                1,
                rig.guard("tab-a"),
                say("go", None),
            )
            .unwrap();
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
        .send(&key, &missing, 1, rig.guard("tab-a"), say("go", None))
        .unwrap();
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
    rig.chats
        .send(
            &key,
            &instance("codex", Driver::Codex),
            1,
            rig.guard("tab-a"),
            say("go", None),
        )
        .unwrap();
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
    env.shell = Arc::new(ShellEnvironment::new(base));
    let mut claude = instance("claude", Driver::Claude);
    claude.binary_path = None;
    let key = rig.key("claude", "tab-a");
    let model = std::env::var("EVB_AS5_MODEL").ok().or(Some("haiku".into()));
    let started = Instant::now();
    rig.chats.send(&key, &claude, 1, rig.guard("tab-a"), say("Use the evb_workspace_snapshot tool and tell me only the file name of the open document.", model.clone())).unwrap();
    let mut deltas = 0;
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut first_delta = None;
    while rig.chats.get(&key).is_none_or(|c| c.busy()) {
        assert!(Instant::now() < deadline, "first turn timed out");
        match rig.events.try_recv() {
            Ok(event) => {
                if matches!(event.event, Ok(Event::Delta { .. })) {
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
    rig.chats
        .send(
            &key,
            &claude,
            1,
            rig.guard("tab-a"),
            say(
                "Count slowly from 1 to 400, one number per line.",
                model.clone(),
            ),
        )
        .unwrap();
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
    rig.chats
        .send(
            &key,
            &claude,
            1,
            rig.guard("tab-a"),
            say(
                "Without using any tool: what file name did you report in your first answer?",
                model,
            ),
        )
        .unwrap();
    rig.settle(&key);
    let resumed = rig.last(&key);
    println!("resumed session {session}: {resumed}");
    assert!(resumed.contains("alpha.pdf"), "{resumed}");
    rig.chats.shutdown();
}

// ---- M23b: model settings, images, presets' carriers and steering ----------

fn png() -> Attachment {
    let mut bytes = Vec::new();
    image::RgbImage::new(3, 2)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    crate::assistant::attachments::admit(0, 7, "Image 1".into(), "image/png", bytes).unwrap()
}

fn noted<'a>(records: &'a [serde_json::Value], method: &str) -> Vec<&'a serde_json::Value> {
    // `note_value` lines carry what the request held; bare method notes do not.
    records
        .iter()
        .filter(|r| r["method"] == method && r.as_object().is_some_and(|o| o.len() > 2))
        .collect()
}

fn streaming(rig: &mut Rig, key: &Key) {
    let key = key.clone();
    rig.pump(move |c| {
        c.get(&key).is_some_and(|c| {
            c.status == Status::Streaming
                && c.messages.last().is_some_and(|m| m.role == Role::Assistant)
        })
    });
}

#[test]
fn each_driver_receives_model_effort_speed_and_images_in_its_documented_form() {
    let settings = |model: &str, effort: Option<&str>, tier: Option<&str>| Settings {
        model: Some(model.into()),
        effort: effort.map(Into::into),
        tier: tier.map(Into::into),
    };
    let cases = [
        (
            Driver::Codex,
            settings("gpt-test-pro", Some("high"), Some("priority")),
        ),
        (Driver::Claude, settings("opus", Some("high"), Some("fast"))),
        (Driver::Pi, settings("openai/gpt-test", Some("high"), None)),
    ];
    for (driver, settings) in cases {
        let mut rig = rig("");
        let key = rig.key(driver.id(), "tab-a");
        let image = png();
        let outgoing = Outgoing {
            leave_unsaved: false,
            shown: String::new(),
            text: String::new(),
            images: vec![image.clone()],
            settings: settings.clone(),
        };
        rig.chats
            .send(
                &key,
                &instance(driver.id(), driver),
                1,
                rig.guard("tab-a"),
                outgoing,
            )
            .unwrap();
        rig.settle(&key);
        let user = &rig.chats.get(&key).unwrap().messages[0];
        assert_eq!(
            (user.role.clone(), user.images.clone()),
            (Role::User, vec!["Image 1".to_owned()])
        );
        // An image-only message carries Electron's image prompt.
        assert!(
            rig.last(&key)
                .contains("you said: Please answer using the attached image."),
            "{driver:?}: {}",
            rig.last(&key)
        );
        let records = rig.records();
        let want_image = serde_json::json!([{"mime": "image/png", "bytes": image.bytes.len()}]);
        let images = |r: &serde_json::Value| {
            serde_json::json!(
                r["images"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| serde_json::json!({"mime": i["mime"], "bytes": i["bytes"]}))
                    .collect::<Vec<_>>()
            )
        };
        match driver {
            Driver::Codex => {
                assert_eq!(noted(&records, "thread/start")[0]["model"], "gpt-test-pro");
                let turn = noted(&records, "turn/start")[0];
                assert_eq!(
                    (&turn["model"], &turn["effort"], &turn["serviceTier"]),
                    (&"gpt-test-pro".into(), &"high".into(), &"priority".into())
                );
                assert_eq!(images(turn), want_image);
            }
            Driver::Claude => {
                let launch = records.iter().find(|r| r["mode"] == "claude").unwrap();
                let args: Vec<&str> = launch["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|a| a.as_str())
                    .collect();
                let after = |flag: &str| args.iter().position(|a| *a == flag).map(|i| args[i + 1]);
                assert_eq!(
                    (after("--model"), after("--effort"), after("--settings")),
                    (Some("opus"), Some("high"), Some(r#"{"fastMode":true}"#))
                );
                assert_eq!(images(noted(&records, "user")[0]), want_image);
            }
            Driver::Pi => {
                let model = noted(&records, "set_model")[0];
                assert_eq!(
                    (&model["provider"], &model["modelId"]),
                    (&"openai".into(), &"gpt-test".into())
                );
                assert_eq!(noted(&records, "set_thinking_level")[0]["level"], "high");
                assert_eq!(images(noted(&records, "prompt")[0]), want_image);
            }
        }
        // The same settings again send nothing more to Pi, and Codex keeps one process.
        rig.chats
            .send(
                &key,
                &instance(driver.id(), driver),
                1,
                rig.guard("tab-a"),
                Outgoing {
                    leave_unsaved: false,
                    shown: "again".into(),
                    text: "again".into(),
                    images: Vec::new(),
                    settings,
                },
            )
            .unwrap();
        rig.settle(&key);
        let records = rig.records();
        assert_eq!(
            records.iter().filter(|r| r.get("mode").is_some()).count(),
            1,
            "{driver:?} restarted"
        );
        if driver == Driver::Pi {
            assert_eq!(noted(&records, "set_model").len(), 1);
            assert_eq!(noted(&records, "set_thinking_level").len(), 1);
        }
    }
}

#[test]
fn claude_restarts_with_resume_when_its_fixed_settings_change() {
    let mut rig = rig("");
    let key = rig.key("claude", "tab-a");
    let claude = instance("claude", Driver::Claude);
    let with = |effort: &str| Outgoing {
        settings: Settings {
            model: Some("opus".into()),
            effort: Some(effort.into()),
            tier: None,
        },
        ..say("hi", None)
    };
    rig.chats
        .send(&key, &claude, 1, rig.guard("tab-a"), with("low"))
        .unwrap();
    rig.settle(&key);
    let first = rig.chats.get(&key).unwrap().process_id().unwrap();
    rig.chats
        .send(&key, &claude, 1, rig.guard("tab-a"), with("max"))
        .unwrap();
    rig.settle(&key);
    assert!(gone(first));
    let launches: Vec<serde_json::Value> = rig
        .records()
        .into_iter()
        .filter(|r| r["mode"] == "claude")
        .collect();
    assert_eq!(launches.len(), 2);
    let args: Vec<String> = serde_json::from_value(launches[1]["args"].clone()).unwrap();
    assert!(args.windows(2).any(|w| w == ["--effort", "max"]));
    assert!(args.windows(2).any(|w| w == ["--resume", "session-1"]));
}

#[test]
fn an_interrupt_delayed_until_the_queued_turn_cannot_stop_it() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let codex = instance("codex", Driver::Codex);
    let send = |rig: &mut Rig, text: &str| {
        rig.chats
            .send(&key, &codex, 1, rig.guard("tab-a"), say(text, None))
            .unwrap();
        streaming(rig, &key);
    };
    send(&mut rig, "[slow] first");
    let chat = rig.chats.get(&key).unwrap();
    let pid = chat.process_id().unwrap();
    let delayed = chat.interrupt_task();
    send(&mut rig, "[slow] second");
    assert_eq!(rig.chats.get(&key).unwrap().process_id(), Some(pid));
    delayed();
    let interrupts = rig
        .records()
        .into_iter()
        .filter(|r| r["method"] == "turn/interrupt")
        .count();
    assert_eq!(
        interrupts, 1,
        "only the first turn should have been interrupted"
    );
    rig.chats.shutdown();
}

#[test]
fn a_message_sent_while_a_turn_runs_steers_it_in_order() {
    for driver in Driver::ALL {
        let mut rig = rig("");
        let key = rig.key(driver.id(), "tab-a");
        let inst = instance(driver.id(), driver);
        rig.chats
            .send(
                &key,
                &inst,
                1,
                rig.guard("tab-a"),
                say("[slow] first", None),
            )
            .unwrap();
        streaming(&mut rig, &key);
        rig.chats
            .send(&key, &inst, 1, rig.guard("tab-a"), say("second", None))
            .unwrap();
        rig.chats
            .send(&key, &inst, 1, rig.guard("tab-a"), say("third", None))
            .unwrap();
        let chat = rig.chats.get(&key).unwrap();
        assert_eq!(chat.queued(), ["second", "third"], "{driver:?}");
        assert_eq!(chat.status, Status::Stopping);
        rig.pump(|c| {
            c.get(&key)
                .is_some_and(|c| c.queued().is_empty() && !c.busy())
        });
        let chat = rig.chats.get(&key).unwrap();
        let roles: Vec<(Role, &str)> = chat
            .messages
            .iter()
            .map(|m| {
                (
                    m.role.clone(),
                    if m.role == Role::Assistant {
                        "…"
                    } else {
                        m.text.as_str()
                    },
                )
            })
            .collect();
        assert_eq!(
            roles,
            [
                (Role::User, "[slow] first"),
                (Role::Assistant, "…"),
                (Role::Notice, "Interrupted"),
                (Role::User, "second"),
                (Role::User, "third"),
                (Role::Assistant, "…"),
            ],
            "{driver:?}"
        );
        // Ordinary waiting steers with the same context reach the provider
        // together in order as one turn, while staying separate chat bubbles.
        assert_eq!(
            rig.last(&key),
            "Bound to alpha.pdf (1 tab); you said: second\n\nthird",
            "{driver:?}"
        );
        let records = rig.records();
        let sends = match driver {
            Driver::Codex => noted(&records, "turn/start"),
            Driver::Claude => noted(&records, "user"),
            Driver::Pi => noted(&records, "prompt"),
        };
        assert_eq!(sends.len(), 2, "{driver:?}");
        if driver == Driver::Codex {
            let order: Vec<&str> = records
                .iter()
                .filter_map(|r| r["method"].as_str())
                .filter(|m| matches!(*m, "turn/start" | "turn/interrupt"))
                .collect();
            assert_eq!(
                order,
                [
                    "turn/start",
                    "turn/start",
                    "turn/interrupt",
                    "turn/start",
                    "turn/start",
                ]
            );
        }
    }
}

#[test]
fn waiting_save_and_correction_combine_into_one_turn_for_all_drivers() {
    for driver in Driver::ALL {
        let mut rig = rig("");
        let key = rig.key(driver.id(), "tab-a");
        let inst = instance(driver.id(), driver);
        let guard = rig.guard("tab-a");
        rig.chats
            .send(&key, &inst, 1, guard.clone(), say("[slow] first", None))
            .unwrap();
        streaming(&mut rig, &key);
        let mut save = say("Save this PDF", None);
        save.images.push(png());
        rig.chats.send(&key, &inst, 1, guard.clone(), save).unwrap();
        rig.chats
            .send(
                &key,
                &inst,
                1,
                guard.clone(),
                say("Wait, do not save", None),
            )
            .unwrap();
        rig.chats
            .send(&key, &inst, 1, guard, say("Drop this one", None))
            .unwrap();

        let entries = rig.chats.get(&key).unwrap().queued_entries();
        assert_eq!(entries.len(), 3, "{driver:?}");
        assert_eq!(entries[0].2, 1, "{driver:?}");
        let drop_id = entries[2].0;
        let cancelled = rig.chats.cancel_queued(&key, drop_id).unwrap();
        assert_eq!(cancelled.text, "Drop this one", "{driver:?}");
        assert_eq!(
            rig.chats.get(&key).unwrap().queued(),
            ["Save this PDF", "Wait, do not save"],
            "{driver:?}"
        );

        rig.pump(|c| {
            c.get(&key)
                .is_some_and(|c| c.queued().is_empty() && !c.busy())
        });
        let chat = rig.chats.get(&key).unwrap();
        let roles: Vec<(Role, &str, &[String])> = chat
            .messages
            .iter()
            .map(|m| {
                (
                    m.role.clone(),
                    if m.role == Role::Assistant {
                        "…"
                    } else {
                        m.text.as_str()
                    },
                    m.images.as_slice(),
                )
            })
            .collect();
        let one_image = [String::from("Image 1")];
        assert_eq!(
            roles,
            [
                (Role::User, "[slow] first", &[][..]),
                (Role::Assistant, "…", &[][..]),
                (Role::Notice, "Interrupted", &[][..]),
                (Role::User, "Save this PDF", &one_image[..]),
                (Role::User, "Wait, do not save", &[][..]),
                (Role::Assistant, "…", &[][..]),
            ],
            "{driver:?}"
        );
        assert_eq!(
            rig.last(&key),
            "Bound to alpha.pdf (1 tab); you said: Save this PDF\n\nWait, do not save",
            "{driver:?}"
        );
        let records = rig.records();
        let sends = match driver {
            Driver::Codex => noted(&records, "turn/start"),
            Driver::Claude => noted(&records, "user"),
            Driver::Pi => noted(&records, "prompt"),
        };
        assert_eq!(sends.len(), 2, "{driver:?}");
        assert_eq!(
            sends[1]["images"].as_array().map(Vec::len),
            Some(1),
            "{driver:?}"
        );
        rig.chats.shutdown();
    }

    // Neighbouring steers stay separate when model settings, window, provider
    // instance, or save permission differ, while ordinary messages with images
    // (including image-only ones) join in order.
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let inst = instance("codex", Driver::Codex);
    let mut alt_inst = inst.clone();
    alt_inst.launch_args = Some("--extra".into());
    let guard = rig.guard("tab-a");
    let mut with_image = say("with image", Some("model-b".into()));
    with_image.images.push(png());
    let mut second_image = png();
    second_image.name = "Image 2".into();
    let mut image_only = say("", Some("model-b".into()));
    image_only.images.push(second_image);
    let mut preset = say("Preset workflow", Some("model-b".into()));
    preset.shown = "Preset".into();
    preset.leave_unsaved = true;
    let convo = rig.chats.open(&key, Driver::Codex);
    convo.status = Status::Stopping;
    for (i, w, out) in [
        (&inst, 1, say("plain one", None)),
        (&inst, 1, say("plain two", None)),
        (&inst, 1, say("other model", Some("model-b".into()))),
        (&inst, 2, say("other window", Some("model-b".into()))),
        (&alt_inst, 2, say("other instance", Some("model-b".into()))),
        (&alt_inst, 2, with_image),
        (&alt_inst, 2, image_only),
        (&alt_inst, 2, say("after image", Some("model-b".into()))),
        (&alt_inst, 2, preset),
    ] {
        rig.chats.send(&key, i, w, guard.clone(), out).unwrap();
    }
    rig.chats.open(&key, Driver::Codex).status = Status::Idle;
    let mut batches = Vec::new();
    while let Some(q) = rig.chats.take_ready_queued(&key) {
        let images: Vec<String> = q.outgoing.images.into_iter().map(|i| i.name).collect();
        batches.push((q.outgoing.text, images, q.shown.len()));
    }
    assert_eq!(
        batches,
        vec![
            ("plain one\n\nplain two".into(), vec![], 2),
            ("other model".into(), vec![], 1),
            ("other window".into(), vec![], 1),
            (
                "other instance\n\nwith image\n\nafter image".into(),
                vec!["Image 1".into(), "Image 2".into()],
                4,
            ),
            ("Preset workflow".into(), vec![], 1),
        ]
    );
}

#[test]
fn turn_started_with_a_later_message_still_waiting_cannot_save() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let inst = instance("codex", Driver::Codex);
    let guard = rig.guard("tab-a");
    rig.chats
        .send(&key, &inst, 1, guard.clone(), say("[slow] first", None))
        .unwrap();
    streaming(&mut rig, &key);
    rig.chats
        .send(&key, &inst, 1, guard.clone(), say("Save this PDF", None))
        .unwrap();
    rig.chats
        .send(
            &key,
            &inst,
            1,
            guard,
            say("Wait, do not save", Some("model-b".into())),
        )
        .unwrap();
    // Different model settings keep the two steers separate, so the first turn
    // must leave changes unsaved while the later message is still waiting.
    rig.pump(|chats| {
        let chat = chats.get(&key).unwrap();
        chat.queued() == ["Wait, do not save"]
            && chats
                .scopes
                .current(chat.session_key())
                .is_some_and(|b| b.leave_unsaved)
    });
    // Once the later message runs with nothing behind it, saving is allowed again.
    rig.pump(|chats| {
        let chat = chats.get(&key).unwrap();
        chat.queued().is_empty()
            && chats
                .scopes
                .current(chat.session_key())
                .is_some_and(|b| !b.leave_unsaved)
    });
    rig.settle(&key);
    rig.chats.shutdown();
}

#[test]
fn steers_on_different_revisions_reach_the_provider_as_separate_turns_in_order() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let inst = instance("codex", Driver::Codex);
    let first = rig.guard("tab-a");
    let mut next = first.clone();
    next.content = Some("edited".into());
    rig.chats
        .send(&key, &inst, 1, first.clone(), say("[slow] first", None))
        .unwrap();
    streaming(&mut rig, &key);
    rig.chats
        .send(&key, &inst, 1, first.clone(), say("before edit", None))
        .unwrap();
    rig.chats
        .send(&key, &inst, 1, next.clone(), say("after edit", None))
        .unwrap();
    rig.pump(|chats| chats.get(&key).unwrap().status != Status::Stopping);
    assert_eq!(
        rig.chats.get(&key).unwrap().last_dispatched_guard.as_ref(),
        Some(&first)
    );
    rig.settle(&key);
    let chat = rig.chats.get(&key).unwrap();
    assert_eq!(chat.last_dispatched_guard.as_ref(), Some(&next));
    let replies: Vec<_> = chat
        .messages
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .map(|m| m.text.as_str())
        .collect();
    assert!(
        replies.ends_with(&[
            "Bound to alpha.pdf (1 tab); you said: before edit",
            "Bound to alpha.pdf (1 tab); you said: after edit",
        ]),
        "{replies:?}"
    );
}

#[test]
fn stop_with_a_waiting_steer_shows_it_unsent_and_new_chat_discards_it() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let codex = instance("codex", Driver::Codex);
    rig.chats
        .send(
            &key,
            &codex,
            1,
            rig.guard("tab-a"),
            say("[slow] first", None),
        )
        .unwrap();
    streaming(&mut rig, &key);
    rig.chats
        .send(&key, &codex, 1, rig.guard("tab-a"), say("steer", None))
        .unwrap();
    rig.chats.stop(&key);
    rig.settle(&key);
    let chat = rig.chats.get(&key).unwrap();
    assert!(chat.queued().is_empty());
    assert!(
        chat.messages
            .iter()
            .any(|m| m.role == Role::User && m.text == "steer")
    );
    assert_eq!(
        noted(&rig.records(), "turn/start").len(),
        1,
        "a stopped steer never runs"
    );
    // New chat while a steer waits: nothing of it survives.
    rig.chats
        .send(
            &key,
            &codex,
            1,
            rig.guard("tab-a"),
            say("[slow] again", None),
        )
        .unwrap();
    streaming(&mut rig, &key);
    rig.chats
        .send(
            &key,
            &codex,
            1,
            rig.guard("tab-a"),
            say("lost with the chat", None),
        )
        .unwrap();
    let pid = rig.chats.get(&key).unwrap().process_id().unwrap();
    rig.chats.discard(&key);
    assert!(gone(pid));
    rig.drain_late_until(&key, |e| matches!(e.event, Ok(Event::Exited(_))));
    assert!(rig.chats.get(&key).is_none());
}

#[test]
fn one_tab_runs_one_turn_across_its_instances() {
    let mut rig = rig("");
    let a = rig.key("codex", "tab-a");
    let b = rig.key("codex-work", "tab-a");
    rig.chats
        .send(
            &a,
            &instance("codex", Driver::Codex),
            1,
            rig.guard("tab-a"),
            say("[slow] a", None),
        )
        .unwrap();
    streaming(&mut rig, &a);
    rig.chats
        .send(
            &b,
            &instance("codex-work", Driver::Codex),
            1,
            rig.guard("tab-a"),
            say("b", None),
        )
        .unwrap();
    rig.settle(&a);
    rig.settle(&b);
    assert_eq!(
        rig.chats.get(&a).unwrap().messages.last().unwrap().text,
        "Interrupted"
    );
    assert_eq!(rig.last(&b), "Bound to alpha.pdf (1 tab); you said: b");
}

#[test]
fn each_cli_reports_its_catalog_without_a_conversation() {
    let rig = rig("");
    for (driver, want) in [
        (Driver::Codex, vec!["gpt-test-pro", "gpt-test-mini"]),
        (Driver::Claude, vec!["opus", "haiku"]),
        (Driver::Pi, vec!["openai/gpt-test", "local/tiny"]),
    ] {
        let env = &rig.chats.environment;
        let launch = providers::prepare(
            &instance(driver.id(), driver),
            &env.secrets,
            &env.shell,
            rig.profile.path(),
        )
        .unwrap();
        let models = providers::probe(driver, launch, rig.profile.path(), &Default::default())
            .unwrap()
            .models;
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            want,
            "{driver:?}"
        );
        assert!(models[0].is_default);
    }
    let claude = providers::probe(
        Driver::Claude,
        providers::prepare(
            &instance("claude", Driver::Claude),
            &rig.chats.environment.secrets,
            &rig.chats.environment.shell,
            rig.profile.path(),
        )
        .unwrap(),
        rig.profile.path(),
        &Default::default(),
    )
    .unwrap()
    .models;
    assert_eq!(claude[0].tiers, ["fast"]);
    assert!(claude[1].efforts.is_none());
    // A probe sends no message, so no turn and no MCP call happen.
    let records = rig.records();
    assert!(
        records.iter().all(|r| r.get("mode").is_some()
            || r["method"] == "initialize"
            || r["method"] == "initialized"
            || r["method"] == "account/read"
            || r["method"] == "config/read"
            || r["method"] == "model/list"),
        "{records:?}"
    );
}

#[test]
fn a_steer_before_the_provider_has_started_sends_only_the_steer() {
    for driver in Driver::ALL {
        let mut rig = rig("");
        let key = rig.key(driver.id(), "tab-a");
        let inst = instance(driver.id(), driver);
        rig.chats
            .send(&key, &inst, 1, rig.guard("tab-a"), say("first", None))
            .unwrap();
        assert_eq!(rig.chats.get(&key).unwrap().status, Status::Starting);
        rig.chats
            .send(&key, &inst, 1, rig.guard("tab-a"), say("instead", None))
            .unwrap();
        rig.pump(|c| {
            c.get(&key)
                .is_some_and(|c| c.queued().is_empty() && !c.busy())
        });
        assert_eq!(
            rig.last(&key),
            "Bound to alpha.pdf (1 tab); you said: instead",
            "{driver:?}"
        );
        let records = rig.records();
        let sends = match driver {
            Driver::Codex => noted(&records, "turn/start"),
            Driver::Claude => noted(&records, "user"),
            Driver::Pi => noted(&records, "prompt"),
        };
        assert_eq!(
            sends.len(),
            1,
            "{driver:?}: the cancelled first turn was submitted"
        );
    }
}

#[test]
fn second_assistant_message_does_not_overwrite_first_item() {
    let rig = rig("");
    let mut chats = rig.chats;
    let key = Key {
        instance: "codex".into(),
        owner: DocumentTab {
            tab: "tab-a".into(),
            document: Some(1),
        },
    };
    let convo = chats.open(&key, Driver::Codex);
    convo.generation = 1;
    convo.status = Status::Streaming;

    // Item 1 streams and completes.
    assert!(chats.apply(Tagged {
        key: key.clone(),
        generation: 1,
        event: Ok(Event::Delta {
            item_id: Some("item-1".into()),
            text: "First ".into(),
        }),
    }));
    assert!(chats.apply(Tagged {
        key: key.clone(),
        generation: 1,
        event: Ok(Event::Message {
            item_id: Some("item-1".into()),
            text: "First reply".into(),
        }),
    }));
    // Tool call + Item 2 in the same turn must append a second message, never overwrite item 1.
    assert!(chats.apply(Tagged {
        key: key.clone(),
        generation: 1,
        event: Ok(Event::Tool {
            call: None,
            name: "evb_workspace_snapshot".into(),
            action: None,
            target: None,
            dry_run: false,
        }),
    }));
    assert!(chats.apply(Tagged {
        key: key.clone(),
        generation: 1,
        event: Ok(Event::Delta {
            item_id: Some("item-2".into()),
            text: "Second ".into(),
        }),
    }));
    assert!(chats.apply(Tagged {
        key: key.clone(),
        generation: 1,
        event: Ok(Event::Message {
            item_id: Some("item-2".into()),
            text: "Second reply".into(),
        }),
    }));
    // Even without explicit item_id, a tool boundary seals the prior message so a third starts fresh.
    assert!(chats.apply(Tagged {
        key: key.clone(),
        generation: 1,
        event: Ok(Event::Tool {
            call: None,
            name: "evb_list_capabilities".into(),
            action: None,
            target: None,
            dry_run: false,
        }),
    }));
    assert!(chats.apply(Tagged {
        key: key.clone(),
        generation: 1,
        event: Ok(Event::Message {
            item_id: None,
            text: "Third reply".into(),
        }),
    }));

    let conversation = chats.get(&key).unwrap();
    let texts: Vec<&str> = conversation
        .messages
        .iter()
        .map(|m| m.text.as_str())
        .collect();
    assert_eq!(texts, ["First reply", "Second reply", "Third reply"]);
    assert_eq!(
        conversation.tool_history,
        ["evb_workspace_snapshot", "evb_list_capabilities"]
    );
}

#[test]
fn a_finished_tool_stops_being_current_and_its_name_outlives_the_turn() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let guard = rig.guard("tab-a");
    let instance = instance("codex", Driver::Codex);
    rig.chats
        .send(&key, &instance, 1, guard.clone(), say("one", None))
        .unwrap();
    rig.settle(&key);
    let generation = rig.chats.get(&key).unwrap().generation;
    let report = |chats: &mut Chats, event| {
        assert!(chats.apply(Tagged {
            key: key.clone(),
            generation,
            event: Ok(event),
        }));
    };
    report(
        &mut rig.chats,
        Event::Tool {
            call: None,
            name: "evb_earlier".into(),
            action: None,
            target: None,
            dry_run: false,
        },
    );
    assert!(rig.chats.get(&key).unwrap().tool.is_some());
    report(
        &mut rig.chats,
        Event::ToolDone {
            call: None,
            outcome: providers::ToolOutcome::Unconfirmed,
        },
    );
    assert_eq!(rig.chats.get(&key).unwrap().tool, None);

    rig.chats
        .send(&key, &instance, 1, guard, say("two", None))
        .unwrap();
    let history = &rig.chats.get(&key).unwrap().tool_history;
    assert!(history.iter().any(|t| t == "evb_earlier"), "{history:?}");
    rig.settle(&key);
}

#[test]
fn desktop_launch_finds_node_for_the_npm_codex_shim() {
    let mut rig = rig("");
    let home = rig.profile.path();
    let mut codex = instance("codex", Driver::Codex);
    codex.binary_path = Some(home.join("codex"));
    let base = providers::double::npm(home);
    Arc::get_mut(&mut rig.chats.environment).unwrap().shell = Arc::new(ShellEnvironment::new(base));
    let key = rig.key("codex", "tab-a");
    rig.chats
        .send(&key, &codex, 1, rig.guard("tab-a"), say("hello", None))
        .unwrap();
    rig.settle(&key);
    assert_eq!(
        rig.last(&key),
        "Bound to alpha.pdf (1 tab); you said: hello"
    );
    assert_eq!(
        std::fs::read(rig.profile.path().join("invocations")).unwrap(),
        b"x"
    );
}

#[test]
fn missing_node_names_the_dependency_in_the_transcript() {
    let mut rig = rig("");
    let home = rig.profile.path();
    let shim = home.join("codex");
    providers::double::script(&shim, "#!/usr/bin/env node\n");
    let mut codex = instance("codex", Driver::Codex);
    codex.binary_path = Some(shim);
    Arc::get_mut(&mut rig.chats.environment).unwrap().shell =
        Arc::new(ShellEnvironment::new(vec![
            ("PATH".into(), home.into()),
            ("TERM".into(), "xterm".into()),
        ]));
    let key = rig.key("codex", "tab-a");
    rig.chats
        .send(&key, &codex, 1, rig.guard("tab-a"), say("hello", None))
        .unwrap();
    rig.settle(&key);
    assert_eq!(
        rig.last(&key),
        "Codex needs Node.js. Install Node.js or add it to your PATH, then restart EVB Viewer."
    );
}

#[test]
fn repeated_provider_item_ids_do_not_replace_previous_turns() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    for (turn, text) in [(1, "first reply"), (2, "second reply")] {
        let conversation = rig.chats.open(&key, Driver::Codex);
        conversation.turn = Some(turn);
        for event in [
            Event::Delta {
                item_id: Some("reply".into()),
                text: text[..3].into(),
            },
            Event::Message {
                item_id: Some("reply".into()),
                text: text.into(),
            },
            Event::Done,
        ] {
            assert!(rig.chats.apply_event(Tagged {
                key: key.clone(),
                generation: 0,
                event: Ok(event)
            }));
        }
    }
    let lines: Vec<_> = rig
        .chats
        .get(&key)
        .unwrap()
        .messages
        .iter()
        .map(|line| (line.turn, line.text.as_str()))
        .collect();
    assert_eq!(lines, [(Some(1), "first reply"), (Some(2), "second reply")]);
}

#[test]
fn an_unidentified_completion_does_not_choose_between_overlapping_tools() {
    let mut rig = rig("");
    let key = rig.key("pi", "tab-a");
    rig.chats.open(&key, Driver::Pi).turn = Some(1);
    for event in [
        Event::Tool {
            call: None,
            name: "read".into(),
            action: None,
            target: None,
            dry_run: false,
        },
        Event::Tool {
            call: None,
            name: "search".into(),
            action: None,
            target: None,
            dry_run: false,
        },
        Event::ToolDone {
            call: None,
            outcome: providers::ToolOutcome::Unconfirmed,
        },
    ] {
        assert!(rig.chats.apply_event(Tagged {
            key: key.clone(),
            generation: 0,
            event: Ok(event)
        }));
    }
    let status: Vec<_> = rig
        .chats
        .get(&key)
        .unwrap()
        .work_items
        .iter()
        .map(|item| item.status)
        .collect();
    assert_eq!(
        status,
        [WorkItemStatus::Streaming, WorkItemStatus::Streaming]
    );
}

#[test]
fn identified_tool_results_settle_only_the_matching_call() {
    let mut rig = rig("");
    let key = rig.key("pi", "tab-a");
    rig.chats.open(&key, Driver::Pi).turn = Some(3);
    let mut report = |event| {
        assert!(rig.chats.apply_event(Tagged {
            key: key.clone(),
            generation: 0,
            event: Ok(event)
        }));
    };
    for id in ["a", "b", "c"] {
        report(Event::Tool {
            call: Some(id.into()),
            name: "read".into(),
            action: None,
            target: None,
            dry_run: false,
        });
    }
    report(Event::ToolDone {
        call: Some("b".into()),
        outcome: providers::ToolOutcome::Failed,
    });
    report(Event::ToolDone {
        call: Some("a".into()),
        outcome: providers::ToolOutcome::Completed,
    });
    report(Event::Done);
    let conversation = rig.chats.get(&key).unwrap();
    let statuses: Vec<_> = conversation
        .work_items
        .iter()
        .map(|item| item.status)
        .collect();
    assert_eq!(
        statuses,
        [
            WorkItemStatus::Completed,
            WorkItemStatus::Failed,
            WorkItemStatus::Unconfirmed
        ]
    );
    assert_eq!(conversation.tool, None);
}

#[test]
fn refused_thread_fails_the_turn_and_still_stops_the_provider() {
    use crate::worker::refusal;
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let instance = instance("codex", Driver::Codex);
    let guard = rig.guard("tab-a");
    refusal::during(|| rig.chats.send(&key, &instance, 1, guard, say("one", None))).unwrap();
    rig.settle(&key);
    let error = rig.chats.get(&key).unwrap().messages.last().unwrap();
    assert_ne!(error.role, Role::Assistant, "{}", error.text);

    // The next turn gets its thread, and the conversation works.
    let guard = rig.guard("tab-a");
    rig.chats
        .send(&key, &instance, 1, guard, say("two", None))
        .unwrap();
    rig.settle(&key);
    assert!(rig.last(&key).ends_with("you said: two"));
    let pid = rig.chats.get(&key).unwrap().process_id().unwrap();
    refusal::during(|| rig.chats.discard(&key));
    assert!(gone(pid), "the discarded chat's provider survived");
}

#[test]
fn a_retry_shows_until_the_provider_goes_on() {
    let mut rig = rig("");
    let key = rig.key("claude", "tab-a");
    rig.chats.open(&key, Driver::Claude).turn = Some(1);
    let retry = Retry {
        attempt: 1,
        max: 10,
        status: Some(529),
    };
    for next in [
        Event::Retrying(None),
        Event::Delta {
            item_id: None,
            text: "Hello".into(),
        },
        Event::Done,
    ] {
        for (event, shown) in [
            (Event::Retrying(Some(retry.clone())), Some(&retry)),
            (next, None),
        ] {
            assert!(rig.chats.apply_event(Tagged {
                key: key.clone(),
                generation: 0,
                event: Ok(event)
            }));
            assert_eq!(rig.chats.get(&key).unwrap().retry.as_ref(), shown);
        }
    }
}

#[test]
fn stop_save_preset_restricts_only_its_turn() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let instance = instance("codex", Driver::Codex);
    for preset in [true, false] {
        let mut outgoing = say(
            if preset {
                "Add bookmarks and leave unsaved"
            } else {
                "Save"
            },
            None,
        );
        outgoing.leave_unsaved = preset;
        rig.chats
            .send(&key, &instance, 1, rig.guard("tab-a"), outgoing)
            .unwrap();
        let session = rig.chats.get(&key).unwrap().session_key();
        assert_eq!(
            rig.chats.scopes.current(session).unwrap().leave_unsaved,
            preset
        );
        rig.settle(&key);
    }
    rig.chats.shutdown();
}

#[test]
fn queued_preset_and_ordinary_message_keep_separate_grants() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let instance = instance("codex", Driver::Codex);
    let guard = rig.guard("tab-a");
    rig.chats
        .send(&key, &instance, 1, guard.clone(), say("[slow] first", None))
        .unwrap();
    streaming(&mut rig, &key);
    let mut preset = say("Preset workflow", None);
    preset.shown = "Preset label".into();
    preset.leave_unsaved = true;
    rig.chats
        .send(&key, &instance, 1, guard.clone(), preset)
        .unwrap();
    rig.chats
        .send(&key, &instance, 1, guard, say("Save", None))
        .unwrap();
    rig.pump(|chats| {
        let chat = chats.get(&key).unwrap();
        chats
            .scopes
            .current(chat.session_key())
            .is_some_and(|b| b.leave_unsaved)
    });
    let chat = rig.chats.get(&key).unwrap();
    assert_eq!(chat.queued(), ["Save"]);
    assert_eq!(
        chat.messages
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .unwrap()
            .preset_text
            .as_deref(),
        Some("Preset workflow")
    );
    rig.pump(|chats| {
        let chat = chats.get(&key).unwrap();
        chat.queued().is_empty()
            && chats
                .scopes
                .current(chat.session_key())
                .is_some_and(|b| !b.leave_unsaved)
    });
    let chat = rig.chats.get(&key).unwrap();
    assert_eq!(
        chat.messages
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .unwrap()
            .text,
        "Save"
    );
    rig.settle(&key);
    rig.chats.shutdown();
}

#[test]
fn stop_save_provider_grant_ends_on_exit() {
    let mut rig = rig("");
    let key = rig.key("codex", "tab-a");
    let instance = instance("codex", Driver::Codex);
    rig.chats
        .send(&key, &instance, 1, rig.guard("tab-a"), say("one", None))
        .unwrap();
    rig.settle(&key);
    let chat = rig.chats.get(&key).unwrap();
    let token = rig.chats.scopes.issue(chat.session_key()).unwrap();
    let pid = chat.process_id().unwrap();
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    rig.pump(|c| c.conversations.values().all(|c| c.process_id().is_none()));
    assert!(rig.chats.scopes.authenticate(&token).is_none());
    rig.chats.shutdown();
}

#[test]
fn turn_outcomes_and_verified_actions_survive_retries_and_two_phase_tool_events() {
    let mut rig = rig("");
    let key = rig.key("claude", "tab-a");
    let report = |chats: &mut Chats, event: Event| {
        assert!(chats.apply_event(Tagged {
            key: key.clone(),
            generation: 0,
            event: Ok(event),
        }));
    };

    // Turn 1: failed read, then successful retry, then Done -> Completed outcome; failed row stays Failed.
    rig.chats.open(&key, Driver::Claude).turn = Some(1);
    report(
        &mut rig.chats,
        Event::Tool {
            call: Some("r1".into()),
            name: "evb_read_document_pages".into(),
            action: None,
            target: None,
            dry_run: false,
        },
    );
    report(
        &mut rig.chats,
        Event::ToolDone {
            call: Some("r1".into()),
            outcome: providers::ToolOutcome::Failed,
        },
    );
    report(
        &mut rig.chats,
        Event::Tool {
            call: Some("r2".into()),
            name: "evb_read_document_pages".into(),
            action: None,
            target: None,
            dry_run: false,
        },
    );
    report(
        &mut rig.chats,
        Event::ToolDone {
            call: Some("r2".into()),
            outcome: providers::ToolOutcome::Completed,
        },
    );
    report(&mut rig.chats, Event::Done);

    // Turn 2: Claude sends content_block_start (action=None) then assistant (action=Some("file.save"));
    // deduplicated into one WorkItem, fails, followed by successful bookmarks.apply_plan, then Done.
    rig.chats.open(&key, Driver::Claude).turn = Some(2);
    report(
        &mut rig.chats,
        Event::Tool {
            call: Some("w1".into()),
            name: "evb_run_action".into(),
            action: None,
            target: None,
            dry_run: false,
        },
    );
    report(
        &mut rig.chats,
        Event::Tool {
            call: Some("w1".into()),
            name: "evb_run_action".into(),
            action: Some("file.save".into()),
            target: Some("|tab-a||".into()),
            dry_run: false,
        },
    );
    report(
        &mut rig.chats,
        Event::ToolDone {
            call: Some("w1".into()),
            outcome: providers::ToolOutcome::Failed,
        },
    );
    report(
        &mut rig.chats,
        Event::Tool {
            call: Some("w2".into()),
            name: "evb_run_action".into(),
            action: Some("bookmarks.apply_plan".into()),
            target: Some("|tab-a||".into()),
            dry_run: false,
        },
    );
    report(
        &mut rig.chats,
        Event::ToolDone {
            call: Some("w2".into()),
            outcome: providers::ToolOutcome::Completed,
        },
    );
    report(&mut rig.chats, Event::Done);

    // Turn 3: unconfirmed Save (turn ends before ToolDone) -> Unconfirmed Save + Interrupted outcome.
    rig.chats.open(&key, Driver::Claude).turn = Some(3);
    report(
        &mut rig.chats,
        Event::Tool {
            call: Some("w3".into()),
            name: "evb_run_action".into(),
            action: Some("file.save".into()),
            target: None,
            dry_run: false,
        },
    );
    report(&mut rig.chats, Event::Interrupted);

    // Turn 4: stopped OCR run -> Interrupted row even when turn ends Done.
    rig.chats.open(&key, Driver::Claude).turn = Some(4);
    report(
        &mut rig.chats,
        Event::Tool {
            call: Some("o1".into()),
            name: "evb_run_action".into(),
            action: Some("ocr.start".into()),
            target: None,
            dry_run: false,
        },
    );
    report(
        &mut rig.chats,
        Event::ToolDone {
            call: Some("o1".into()),
            outcome: providers::ToolOutcome::Interrupted,
        },
    );
    report(&mut rig.chats, Event::Done);

    let c = rig.chats.get(&key).unwrap();
    assert_eq!(c.turn_outcomes.get(&1), Some(&WorkItemStatus::Completed));
    assert_eq!(c.turn_outcomes.get(&2), Some(&WorkItemStatus::Completed));
    assert_eq!(c.turn_outcomes.get(&3), Some(&WorkItemStatus::Interrupted));
    assert_eq!(c.turn_outcomes.get(&4), Some(&WorkItemStatus::Completed));
    let turn2: Vec<_> = c.work_items.iter().filter(|i| i.turn == 2).collect();
    assert_eq!(turn2.len(), 2, "two-phase tool_use must not duplicate rows");
    assert_eq!(turn2[0].action.as_deref(), Some("file.save"));
    assert_eq!(turn2[0].target.as_deref(), Some("|tab-a||"));
    assert_eq!(turn2[0].status, WorkItemStatus::Failed);
    assert_eq!(turn2[1].action.as_deref(), Some("bookmarks.apply_plan"));
    assert_eq!(turn2[1].status, WorkItemStatus::Completed);
    let turn3: Vec<_> = c.work_items.iter().filter(|i| i.turn == 3).collect();
    assert_eq!(turn3.len(), 1);
    assert_eq!(turn3[0].action.as_deref(), Some("file.save"));
    assert_eq!(turn3[0].status, WorkItemStatus::Unconfirmed);
    let turn4: Vec<_> = c.work_items.iter().filter(|i| i.turn == 4).collect();
    assert_eq!(turn4.len(), 1);
    assert_eq!(turn4[0].action.as_deref(), Some("ocr.start"));
    assert_eq!(turn4[0].status, WorkItemStatus::Interrupted);
}
