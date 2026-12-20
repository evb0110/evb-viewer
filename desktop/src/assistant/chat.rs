//! Assistant conversations (section 12.1, panel row). A conversation is bound
//! to one provider instance and one tab's document: two instances of the
//! same driver in one tab are two conversations, and resetting one leaves
//! the other. A Save As keeps the document and so its conversation; opening
//! another file in the tab, closing the tab or quitting discards it. The
//! panel only shows conversations; closing it changes none of them.
//!
//! Each provider process gets a generation. An event carries the
//! conversation and the generation that produced it, so a reply that
//! arrives after a reset, a replacement or a stop is dropped instead of
//! reaching another conversation. Each turn binds the conversation's MCP
//! token to the document it was sent for, and the binding ends with the
//! turn.
use super::{
    providers::{self, Blocked, Driver, Event, Instance, Session},
    scope::{Binding, Scopes},
    secrets::Store,
    workspace::Guard,
};
use futures::channel::mpsc::UnboundedSender;
use std::{
    collections::HashMap,
    ffi::OsString,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
};

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct DocumentTab {
    pub tab: String,
    /// Shared by linked views, stable across edits and a move to another window.
    pub document: Option<u64>,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct Key {
    pub instance: String,
    pub owner: DocumentTab,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Role {
    User,
    Assistant,
    Notice,
}

/// A status line in the transcript, shown in the reader's language. Every
/// key exists in the nine catalogs; `text` keeps the English form.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub key: &'static str,
    pub params: Vec<(&'static str, String)>,
}

impl Notice {
    pub fn new(key: &'static str, params: &[(&'static str, &str)]) -> Self {
        Self {
            key,
            params: params.iter().map(|(k, v)| (*k, (*v).to_owned())).collect(),
        }
    }

    pub fn render(&self, strings: &crate::shell::catalog::Strings) -> String {
        let mut text = strings.text(self.key).to_owned();
        for (name, value) in &self.params {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }

    fn english(&self) -> String {
        thread_local! {
            static EN: crate::shell::catalog::Strings =
                crate::shell::catalog::Strings::new(crate::shell::catalog::language("en"));
        }
        EN.with(|en| self.render(en))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub role: Role,
    pub text: String,
    pub notice: Option<Notice>,
}

impl Message {
    fn says(role: Role, text: String) -> Self {
        Self {
            role,
            text,
            notice: None,
        }
    }

    fn notice(notice: Notice) -> Self {
        Self {
            role: Role::Notice,
            text: notice.english(),
            notice: Some(notice),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Idle,
    Starting,
    Streaming,
    Stopping,
    Blocked(Notice),
}

type Shared = Arc<Mutex<Option<Box<dyn Session>>>>;

pub struct Conversation {
    pub driver: Driver,
    pub messages: Vec<Message>,
    pub status: Status,
    pub tool: Option<String>,
    /// The provider's own id to resume after its process ends.
    pub resumable: Option<String>,
    session_key: String,
    generation: u64,
    turn: Option<u64>,
    process: Shared,
}

impl Conversation {
    pub fn busy(&self) -> bool {
        matches!(
            self.status,
            Status::Starting | Status::Streaming | Status::Stopping
        )
    }

    #[cfg(all(test, unix))]
    pub fn process_id(&self) -> Option<u32> {
        self.process
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|s| s.process_id())
    }
}

/// A tagged provider event for the UI thread.
pub struct Tagged {
    pub key: Key,
    pub generation: u64,
    pub event: Result<Event, Notice>,
}

/// What starting a provider needs. Owned by the app; read on worker threads.
/// Reads one variable of the app's environment.
pub type Lookup = Box<dyn Fn(&str) -> Option<OsString> + Send + Sync>;

pub struct Environment {
    pub secrets: Store,
    pub profile: Option<PathBuf>,
    pub cwd: PathBuf,
    pub base_env: Vec<(OsString, OsString)>,
    pub lookup: Lookup,
    /// The embedded server's URL, started on first use.
    pub server_url: Box<dyn Fn() -> Result<String, String> + Send + Sync>,
}

pub struct Chats {
    pub conversations: HashMap<Key, Conversation>,
    scopes: Scopes,
    environment: Arc<Environment>,
    events: UnboundedSender<Tagged>,
    next_generation: u64,
}

impl Chats {
    pub fn new(
        scopes: Scopes,
        environment: Arc<Environment>,
        events: UnboundedSender<Tagged>,
    ) -> Self {
        Self {
            conversations: HashMap::new(),
            scopes,
            environment,
            events,
            next_generation: 0,
        }
    }

    pub fn get(&self, key: &Key) -> Option<&Conversation> {
        self.conversations.get(key)
    }

    fn open(&mut self, key: &Key, driver: Driver) -> &mut Conversation {
        self.conversations
            .entry(key.clone())
            .or_insert_with(|| Conversation {
                driver,
                messages: Vec::new(),
                status: Status::Idle,
                tool: None,
                resumable: None,
                session_key: format!(
                    "{}:{}:{}",
                    key.instance,
                    key.owner.tab,
                    crate::store::fsio::random_hex(8)
                ),
                generation: 0,
                turn: None,
                process: Arc::default(),
            })
    }

    /// Sends one user message for the document `guard` names. Starts the
    /// provider on first use; nothing starts before a user sends.
    pub fn send(
        &mut self,
        key: &Key,
        instance: &Instance,
        window: u64,
        guard: Guard,
        text: String,
        model: Option<String>,
    ) {
        let scopes = self.scopes.clone();
        let environment = self.environment.clone();
        let events = self.events.clone();
        let started = self.next_generation + 1;
        let conversation = self.open(key, instance.driver);
        if conversation.busy() {
            return;
        }
        conversation
            .messages
            .push(Message::says(Role::User, text.clone()));
        conversation.tool = None;
        let turn = scopes.next_turn();
        conversation.turn = Some(turn);
        scopes.bind(Binding {
            session: conversation.session_key.clone(),
            turn,
            window,
            guard,
        });
        let needs_start = conversation.process.lock().unwrap().is_none();
        if needs_start {
            conversation.generation = started;
        }
        conversation.status = if needs_start {
            Status::Starting
        } else {
            Status::Streaming
        };
        let generation = conversation.generation;
        let process = conversation.process.clone();
        let session_key = conversation.session_key.clone();
        let resume = conversation.resumable.clone();
        let key = key.clone();
        let instance = instance.clone();
        if needs_start {
            self.next_generation = started;
        }
        thread::spawn(move || {
            let tag = |event| Tagged {
                key: key.clone(),
                generation,
                event,
            };
            if needs_start {
                match start(
                    &environment,
                    &scopes,
                    &session_key,
                    &instance,
                    model.clone(),
                    resume,
                    key.clone(),
                    generation,
                    events.clone(),
                ) {
                    Ok(session) => {
                        *process.lock().unwrap() = Some(session);
                        let _ = events.unbounded_send(tag(Ok(Event::Resumable(String::new()))));
                    }
                    Err(error) => {
                        let _ = events.unbounded_send(tag(Err(error)));
                        return;
                    }
                }
            }
            let sent = process
                .lock()
                .unwrap()
                .as_mut()
                .map_or(Err("the provider is not running".into()), |s| {
                    s.send(&text, model.as_deref())
                });
            if let Err(error) = sent {
                let _ = events.unbounded_send(tag(Ok(Event::Failed(error))));
            }
        });
    }

    pub fn stop(&mut self, key: &Key) {
        let Some(conversation) = self.conversations.get_mut(key) else {
            return;
        };
        if !matches!(conversation.status, Status::Starting | Status::Streaming) {
            return;
        }
        conversation.status = Status::Stopping;
        // The turn's grant ends now: a tool call still in flight is denied.
        if let Some(turn) = conversation.turn {
            self.scopes.unbind(&conversation.session_key, turn);
        }
        let process = conversation.process.clone();
        thread::spawn(move || {
            if let Some(session) = process.lock().unwrap().as_mut() {
                let _ = session.interrupt();
            }
        });
    }

    /// Discards one conversation: its process, token, grant and transcript.
    /// No remote erasure is implied; the provider may keep its own history.
    pub fn discard(&mut self, key: &Key) {
        if let Some(conversation) = self.conversations.remove(key) {
            self.scopes.revoke_session(&conversation.session_key);
            let process = conversation.process;
            thread::spawn(move || {
                if let Some(mut session) = process.lock().unwrap().take() {
                    session.stop();
                }
            });
        }
    }

    /// Retire every provider instance when its document tab goes away.
    pub fn retain_documents(&mut self, live: &dyn Fn(&DocumentTab) -> bool) {
        let gone: Vec<Key> = self
            .conversations
            .keys()
            .filter(|k| !live(&k.owner))
            .cloned()
            .collect();
        for key in gone {
            self.discard(&key);
        }
    }

    pub fn shutdown(&mut self) {
        let keys: Vec<Key> = self.conversations.keys().cloned().collect();
        for key in keys {
            if let Some(conversation) = self.conversations.remove(&key) {
                self.scopes.revoke_session(&conversation.session_key);
                if let Some(mut session) = conversation.process.lock().unwrap().take() {
                    session.stop();
                }
            }
        }
        self.scopes.clear();
    }

    /// Applies one event on the UI thread. Returns false for a late event.
    pub fn apply(&mut self, tagged: Tagged) -> bool {
        let Some(conversation) = self.conversations.get_mut(&tagged.key) else {
            return false;
        };
        if conversation.generation != tagged.generation {
            return false;
        }
        let end_turn = |c: &mut Conversation, scopes: &Scopes| {
            if let Some(turn) = c.turn.take() {
                scopes.unbind(&c.session_key, turn);
            }
            c.tool = None;
        };
        let provider = conversation.driver.label();
        match tagged.event {
            Err(notice) => {
                end_turn(conversation, &self.scopes);
                conversation.status = Status::Blocked(notice.clone());
                conversation.messages.push(Message::notice(notice));
            }
            Ok(Event::Resumable(id)) => {
                if !id.is_empty() {
                    conversation.resumable = Some(id);
                }
                if conversation.status == Status::Starting {
                    conversation.status = Status::Streaming;
                }
            }
            Ok(Event::Delta(text)) => match conversation.messages.last_mut() {
                Some(Message {
                    role: Role::Assistant,
                    text: last,
                    ..
                }) => last.push_str(&text),
                _ => conversation
                    .messages
                    .push(Message::says(Role::Assistant, text)),
            },
            Ok(Event::Message(text)) => match conversation.messages.last_mut() {
                Some(Message {
                    role: Role::Assistant,
                    text: last,
                    ..
                }) => *last = text,
                _ => conversation
                    .messages
                    .push(Message::says(Role::Assistant, text)),
            },
            Ok(Event::Tool(name)) => conversation.tool = Some(name),
            Ok(Event::Done) => {
                end_turn(conversation, &self.scopes);
                conversation.status = Status::Idle;
            }
            Ok(Event::Interrupted) => {
                end_turn(conversation, &self.scopes);
                conversation.status = Status::Idle;
                conversation
                    .messages
                    .push(Message::notice(Notice::new("assistant.interrupted", &[])));
            }
            Ok(Event::Failed(detail)) => {
                end_turn(conversation, &self.scopes);
                conversation.status = Status::Idle;
                conversation.messages.push(Message::notice(Notice::new(
                    "dialogs.agentAssistant.providerReported",
                    &[("provider", provider), ("detail", &detail)],
                )));
            }
            Ok(Event::Exited(reason)) => {
                end_turn(conversation, &self.scopes);
                conversation.process.lock().unwrap().take();
                // The next message starts a new process, resuming when it can.
                if conversation.status != Status::Idle || conversation.driver == Driver::Pi {
                    conversation.messages.push(Message::notice(Notice::new(
                        "dialogs.agentAssistant.providerStopped",
                        &[("provider", provider), ("reason", &reason)],
                    )));
                }
                conversation.status = Status::Idle;
            }
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
fn start(
    environment: &Environment,
    scopes: &Scopes,
    session_key: &str,
    instance: &Instance,
    model: Option<String>,
    resume: Option<String>,
    key: Key,
    generation: u64,
    events: UnboundedSender<Tagged>,
) -> Result<Box<dyn Session>, Notice> {
    let label = instance.display_name.as_str();
    let launch = providers::prepare(
        instance,
        &environment.secrets,
        &environment.base_env,
        &*environment.lookup,
    )
    .map_err(|blocked| match blocked {
        Blocked::Missing => Notice::new(
            match instance.driver {
                Driver::Codex => "dialogs.agentAssistant.codexMissing",
                Driver::Claude => "dialogs.agentAssistant.claudeMissing",
                Driver::Pi => "dialogs.agentAssistant.piMissing",
            },
            &[],
        ),
        Blocked::Disabled => Notice::new("dialogs.agentAssistant.instanceUnavailable", &[]),
        Blocked::Reauthorize(name) => Notice::new(
            "dialogs.agentAssistant.secretUnreadable",
            &[("label", label), ("name", &name)],
        ),
        Blocked::Storage(_) => Notice::new("dialogs.agentAssistant.secureStorageUnavailable", &[]),
        Blocked::SecretArguments => {
            Notice::new("dialogs.agentAssistant.argsUnreadable", &[("label", label)])
        }
    })?;
    let reported = |detail: String| {
        Notice::new(
            "dialogs.agentAssistant.providerReported",
            &[("provider", instance.driver.label()), ("detail", &detail)],
        )
    };
    let url = (environment.server_url)().map_err(reported)?;
    let token = scopes
        .issue(session_key)
        .map_err(|e| reported(e.to_string()))?;
    let (send, receive) = std::sync::mpsc::channel();
    let started = providers::start(
        instance.driver,
        providers::Start {
            launch,
            cwd: &environment.cwd,
            mcp_url: url,
            mcp_token: token,
            model,
            resume,
            profile: environment.profile.as_deref(),
        },
        send,
    )
    .map_err(reported)?;
    thread::spawn(move || {
        while let Ok(event) = receive.recv() {
            let exit = matches!(event, Event::Exited(_));
            if events
                .unbounded_send(Tagged {
                    key: key.clone(),
                    generation,
                    event: Ok(event),
                })
                .is_err()
                || exit
            {
                break;
            }
        }
    });
    Ok(started)
}

#[cfg(all(test, unix))]
mod tests;
