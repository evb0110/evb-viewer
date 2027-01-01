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
//!
//! A message sent while a turn runs steers, as in Electron: the running
//! turn is interrupted, and the message waits, shown, until that turn has
//! settled, then goes as the next turn of the same conversation. A turn
//! running in another instance of the same tab is interrupted too, so one
//! tab runs one turn at a time.
use super::{
    attachments::{Attachment, MAX_IMAGES, Refused},
    models::Settings,
    process::Children,
    providers::{self, Blocked, Driver, Event, Instance, Retry, Session},
    scope::{Binding, Scopes},
    secrets::Store,
    shell_environment::ShellEnvironment,
    workspace::Guard,
};
use crate::worker;
use futures::channel::mpsc::UnboundedSender;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Role {
    User,
    Assistant,
    Notice,
}

/// A localized transcript status or a provider's own error message.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Notice {
    Localized {
        key: &'static str,
        params: Vec<(&'static str, String)>,
    },
    ProviderError(String),
}

impl<'de> Deserialize<'de> for Notice {
    fn deserialize<D: serde::Deserializer<'de>>(stored: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        enum Stored {
            Localized {
                key: String,
                params: Vec<(String, String)>,
            },
            ProviderError(String),
        }
        // Catalog keys live as long as the app. One start reads only the few it restores.
        let word = |word: String| -> &'static str { Box::leak(word.into_boxed_str()) };
        Ok(match Stored::deserialize(stored)? {
            Stored::Localized { key, params } => Self::Localized {
                key: word(key),
                params: params.into_iter().map(|(k, v)| (word(k), v)).collect(),
            },
            Stored::ProviderError(detail) => Self::ProviderError(detail),
        })
    }
}

impl From<String> for Notice {
    fn from(detail: String) -> Self {
        Self::ProviderError(detail)
    }
}

impl Notice {
    pub fn new(key: &'static str, params: &[(&'static str, &str)]) -> Self {
        Self::Localized {
            key,
            params: params.iter().map(|(k, v)| (*k, (*v).to_owned())).collect(),
        }
    }

    pub fn render(&self, strings: &crate::shell::catalog::Strings) -> String {
        match self {
            Self::Localized { key, params } => {
                let mut text = strings.text(key).to_owned();
                for (name, value) in params {
                    text = text.replace(&format!("{{{name}}}"), value);
                }
                text
            }
            Self::ProviderError(detail) if detail.is_empty() => strings
                .text("dialogs.agentAssistant.providerFailureFallback")
                .to_owned(),
            Self::ProviderError(detail) => detail.clone(),
        }
    }

    pub(crate) fn from_blocked(instance: &Instance, blocked: &Blocked) -> Self {
        let label = instance.label();
        let label = label.as_str();
        match blocked {
            Blocked::Missing => Self::new(
                match instance.driver {
                    Driver::Codex => "dialogs.agentAssistant.codexMissing",
                    Driver::Claude => "dialogs.agentAssistant.claudeMissing",
                    Driver::Pi => "dialogs.agentAssistant.piMissing",
                },
                &[],
            ),
            Blocked::MissingNode => Self::missing_node(instance.driver),
            Blocked::Refused(key) => Self::new(key, &[]),
            Blocked::Disabled => Self::new("dialogs.agentAssistant.instanceUnavailable", &[]),
            Blocked::Reauthorize(name) => Self::new(
                "dialogs.agentAssistant.secretUnreadable",
                &[("label", label), ("name", name)],
            ),
            Blocked::Storage(_) => {
                Self::new("dialogs.agentAssistant.secureStorageUnavailable", &[])
            }
            Blocked::SecretArguments => {
                Self::new("dialogs.agentAssistant.argsUnreadable", &[("label", label)])
            }
        }
    }

    pub(super) fn missing_node(driver: Driver) -> Self {
        Self::new(
            "dialogs.agentAssistant.nodeMissing",
            &[("provider", driver.label())],
        )
    }

    fn english(&self) -> String {
        thread_local! {
            static EN: crate::shell::catalog::Strings =
                crate::shell::catalog::Strings::new(crate::shell::catalog::language("en"));
        }
        EN.with(|en| self.render(en))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkItemKind {
    Tool,
    #[allow(dead_code)] // Constructed once Track A adds reasoning events and in unit tests.
    Reasoning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkItemStatus {
    Streaming,
    Unconfirmed,
    Completed,
    Failed,
    Interrupted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItem {
    pub id: u64,
    pub turn: u64,
    /// Index into `Conversation::messages` before which this work item started,
    /// so the timeline interleaves work groups in chronological order.
    pub before_message: usize,
    pub kind: WorkItemKind,
    pub status: WorkItemStatus,
    pub tool_name: Option<String>,
    pub action: Option<String>,
    pub target: Option<String>,
    pub dry_run: bool,
    pub call: Option<String>,
    pub detail: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub text: String,
    pub notice: Option<Notice>,
    /// The names of a user message's images.
    pub images: Vec<String>,
    /// Exact provider text of a preset, distinct from its displayed label.
    pub preset_text: Option<String>,
    /// Provider item identifier (C9 §7 Second review): prevents a second
    /// assistant message in the same turn from overwriting the first.
    pub item_id: Option<String>,
    /// True once a completed message or subsequent tool/turn boundary seals this item.
    pub finalized: bool,
    /// Turn that produced this message, when known.
    pub turn: Option<u64>,
    /// Completed Markdown blocks sealed once as immutable `Arc<str>` slices so
    /// streaming deltas and repaints never recopy earlier paragraphs.
    #[serde(skip)]
    committed_blocks: Vec<Arc<str>>,
    /// Byte offset in `text` already sealed into `committed_blocks`.
    #[serde(skip)]
    committed_len: usize,
    /// Byte offset in `text` already scanned for line/fence boundaries.
    #[serde(skip)]
    scanned_len: usize,
    /// Open fenced code block marker `(char, run_len)` if the active tail is fenced.
    #[serde(skip)]
    open_fence: Option<(char, usize)>,
    /// Cached `Arc<str>` for the active streaming tail (invalidated only when `text` grows).
    #[serde(skip)]
    tail_cache: std::cell::OnceCell<Arc<str>>,
    /// Cached `Arc<str>` for plain text (user messages), allocated at most once.
    #[serde(skip)]
    shared_cache: std::cell::OnceCell<Arc<str>>,
}

impl PartialEq for Message {
    fn eq(&self, other: &Self) -> bool {
        self.role == other.role
            && self.text == other.text
            && self.notice == other.notice
            && self.images == other.images
            && self.preset_text == other.preset_text
            && self.item_id == other.item_id
            && self.finalized == other.finalized
            && self.turn == other.turn
    }
}

fn fence_run(line: &str) -> Option<(char, usize, &str)> {
    let stripped = line.strip_suffix('\r').unwrap_or(line);
    let indent = stripped.bytes().take_while(|&b| b == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &stripped[indent..];
    let marker = rest.chars().next().filter(|&c| c == '`' || c == '~')?;
    let count = rest.bytes().take_while(|&b| b == marker as u8).count();
    (count >= 3).then_some((marker, count, &rest[count..]))
}

impl Message {
    fn says(role: Role, text: String) -> Self {
        let mut msg = Self {
            role,
            text,
            notice: None,
            images: Vec::new(),
            preset_text: None,
            item_id: None,
            finalized: true,
            turn: None,
            committed_blocks: Vec::new(),
            committed_len: 0,
            scanned_len: 0,
            open_fence: None,
            tail_cache: std::cell::OnceCell::new(),
            shared_cache: std::cell::OnceCell::new(),
        };
        if msg.role == Role::Assistant {
            msg.finalize();
        }
        msg
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        role: Role,
        text: impl Into<String>,
        notice: Option<Notice>,
        turn: Option<u64>,
    ) -> Self {
        let mut msg = Self::says(role, text.into());
        msg.notice = notice;
        msg.turn = turn;
        msg
    }

    pub(crate) fn streaming(
        item_id: Option<String>,
        text: String,
        finalized: bool,
        turn: Option<u64>,
    ) -> Self {
        let mut msg = Self {
            role: Role::Assistant,
            text: String::new(),
            notice: None,
            images: Vec::new(),
            preset_text: None,
            item_id,
            finalized: false,
            turn,
            committed_blocks: Vec::new(),
            committed_len: 0,
            scanned_len: 0,
            open_fence: None,
            tail_cache: std::cell::OnceCell::new(),
            shared_cache: std::cell::OnceCell::new(),
        };
        msg.append_delta(&text);
        if finalized {
            msg.finalize();
        }
        msg
    }

    pub(super) fn notice(notice: Notice) -> Self {
        Self {
            notice: Some(notice.clone()),
            ..Self::says(Role::Notice, notice.english())
        }
    }

    /// Appends a streamed chunk in O(chunk.len()), sealing completed top-level
    /// Markdown blocks once so rendering never recopies earlier paragraphs.
    pub(crate) fn append_delta(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        self.text.push_str(delta);
        self.tail_cache = std::cell::OnceCell::new();
        self.shared_cache = std::cell::OnceCell::new();
        self.scan_completed_blocks();
    }

    /// Replaces the text with the provider's finalized message without
    /// discarding already-sealed blocks when the content is unchanged.
    pub(crate) fn replace_finalized(&mut self, text: String) {
        if self.text == text {
            self.finalize();
            return;
        }
        self.text = text;
        self.committed_blocks.clear();
        self.committed_len = 0;
        self.scanned_len = 0;
        self.open_fence = None;
        self.tail_cache = std::cell::OnceCell::new();
        self.shared_cache = std::cell::OnceCell::new();
        self.scan_completed_blocks();
        self.finalize();
    }

    /// Seals any remaining uncommitted tail once so subsequent renders perform
    /// zero string copies.
    pub(crate) fn finalize(&mut self) {
        self.finalized = true;
        if self.committed_len < self.text.len() {
            let tail = self.text[self.committed_len..].trim_matches(['\r', '\n']);
            if !tail.is_empty() {
                self.committed_blocks.push(Arc::from(tail));
            }
            self.committed_len = self.text.len();
            self.scanned_len = self.text.len();
            self.open_fence = None;
            self.tail_cache = std::cell::OnceCell::new();
        }
    }

    fn scan_completed_blocks(&mut self) {
        let bytes = self.text.as_bytes();
        while let Some(rel_nl) = bytes[self.scanned_len..].iter().position(|&b| b == b'\n') {
            let line_start = self.scanned_len;
            let line_end = line_start + rel_nl;
            let next_start = line_end + 1;
            let line = &self.text[line_start..line_end];

            if let Some((marker, count)) = self.open_fence {
                if let Some((close_marker, close_count, after)) = fence_run(line)
                    && close_marker == marker
                    && close_count >= count
                    && after.trim().is_empty()
                {
                    self.open_fence = None;
                }
            } else if let Some((marker, count, after)) = fence_run(line) {
                if marker != '`' || !after.contains('`') {
                    self.open_fence = Some((marker, count));
                }
            } else if line.trim().is_empty() {
                let block = self.text[self.committed_len..line_start].trim_matches(['\r', '\n']);
                if !block.is_empty() {
                    self.committed_blocks.push(Arc::from(block));
                }
                self.committed_len = next_start;
            }
            self.scanned_len = next_start;
        }
    }

    /// Immutable completed Markdown blocks sealed during streaming or finalization.
    pub fn committed_blocks(&self) -> &[Arc<str>] {
        &self.committed_blocks
    }

    /// The active uncommitted tail while streaming, cached per delta so
    /// hover/resize repaints allocate nothing.
    pub fn streaming_tail(&self) -> Option<Arc<str>> {
        if self.committed_len >= self.text.len() {
            return None;
        }
        let tail = self.text[self.committed_len..].trim_start_matches(['\r', '\n']);
        if tail.is_empty() {
            return None;
        }
        Some(Arc::clone(self.tail_cache.get_or_init(|| Arc::from(tail))))
    }

    /// Cached shared full text (used for plain user messages without per-frame cloning).
    pub fn shared_text(&self) -> Arc<str> {
        Arc::clone(
            self.shared_cache
                .get_or_init(|| Arc::from(self.text.as_str())),
        )
    }
}

/// Message IDs belong to one provider turn. The generation check rejects retired runs.
fn find_message<'a>(
    conversation: &'a mut Conversation,
    id: Option<&str>,
) -> Option<&'a mut Message> {
    let turn = conversation.turn;
    match id {
        Some(id) => conversation.messages.iter_mut().rev().find(|m| {
            m.turn == turn && m.role == Role::Assistant && m.item_id.as_deref() == Some(id)
        }),
        None => conversation.messages.last_mut().filter(|m| {
            m.turn == turn && m.role == Role::Assistant && !m.finalized && m.item_id.is_none()
        }),
    }
}

/// One message from the composer or a preset.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outgoing {
    /// Preset work must remain unsaved for the reader to review.
    pub leave_unsaved: bool,
    /// What the transcript shows: the typed text or the preset's label.
    pub shown: String,
    /// What the provider reads: the text and a preset's workflow.
    pub text: String,
    pub images: Vec<Attachment>,
    pub settings: Settings,
}

type TranscriptLine = (String, Vec<String>, Option<String>);

impl Outgoing {
    fn transcript_line(&self) -> TranscriptLine {
        (
            self.shown.clone(),
            self.images.iter().map(|i| i.name.clone()).collect(),
            self.leave_unsaved.then(|| self.text.clone()),
        )
    }
}

/// A finished chat in the checkpoint of its tab, which brings it back after an update restart.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Kept {
    pub instance: String,
    driver: Driver,
    messages: Vec<Message>,
    tool_history: Vec<String>,
    work_items: Vec<WorkItem>,
    turn_outcomes: HashMap<u64, WorkItemStatus>,
    resumable: Option<String>,
    completed_answer: Option<usize>,
    pub choice: Option<super::models::Choice>,
    /// The tab showed this one of its chats.
    pub shown: bool,
}

/// What people wrote stays out of every log.
impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Kept({} messages)", self.messages.len())
    }
}

/// A message that goes once the running turn has settled: a steer, or one to repeat.
pub(super) struct Queued {
    id: u64,
    outgoing: Outgoing,
    /// Each submission's own transcript line, in order.
    shown: Vec<TranscriptLine>,
    instance: Instance,
    pub(super) window: u64,
    pub(super) guard: Guard,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Idle,
    Starting,
    Streaming,
    Stopping,
    Blocked(Notice),
}

type Running = (Box<dyn Session>, super::Diagnostics);
type Shared = Arc<Mutex<Option<Running>>>;

pub struct Conversation {
    pub driver: Driver,
    pub messages: Vec<Message>,
    pub status: Status,
    pub tool: Option<String>,
    /// Ordered tool names invoked in this conversation (W39).
    pub tool_history: Vec<String>,
    /// Structured tool and reasoning steps for collapsible work groups.
    pub work_items: Vec<WorkItem>,
    pub turn_outcomes: HashMap<u64, WorkItemStatus>,
    /// When the active turn started, for the live `Working for {seconds}s` timer.
    pub turn_started_at: Option<std::time::Instant>,
    /// The repeated request the provider waits for, until it reports anything else.
    pub retry: Option<Retry>,
    /// The provider's own id to resume after its process ends.
    pub resumable: Option<String>,
    /// The settings the running process started with (Claude fixes them).
    started_with: Option<Settings>,
    queued: VecDeque<Queued>,
    next_queued_id: u64,
    session_key: String,
    generation: u64,
    turn: Option<u64>,
    /// Last answer confirmed by Done. Tool calls and interruptions also seal messages.
    pub(super) completed_answer: Option<usize>,
    next_work_id: u64,
    process: Shared,
    /// Ends `process`, also while a worker waits for it.
    children: Children,
    /// The message that resumes a Claude session, until the session is known to be there.
    resuming: Option<Queued>,
    /// The conversation owns the only strong reference. Replacing it for a new
    /// turn invalidates both the old send and its interrupt.
    cancel: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(test)]
    pub(crate) last_dispatched_window: Option<u64>,
    #[cfg(test)]
    pub(crate) last_dispatched_guard: Option<Guard>,
    #[cfg(test)]
    pub(crate) dispatch_count: usize,
}

impl Conversation {
    fn interrupt_task(&self) -> impl FnOnce() + use<> {
        let process = self.process.clone();
        let turn = Arc::downgrade(&self.cancel);
        move || {
            // Check under the send lock. A later turn either waits for this interrupt
            // or has replaced the cancellation handle already.
            if let Some((session, _)) = process.lock().unwrap().as_mut()
                && turn.upgrade().is_some()
            {
                let _ = session.interrupt();
            }
        }
    }

    pub fn busy(&self) -> bool {
        matches!(
            self.status,
            Status::Starting | Status::Streaming | Status::Stopping
        )
    }

    /// Ends the provider's process and answers once it is told to go. Never waits here: a worker can
    /// hold the session for good, in a write that the provider does not read. The next message starts
    /// another process.
    fn retire(&mut self, scopes: &Scopes) -> std::sync::mpsc::Receiver<()> {
        // No worker may submit, issue a new grant, or settle another turn after retirement.
        self.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        scopes.revoke_session(&self.session_key);
        self.generation = 0;
        self.started_with = None;
        let process = std::mem::take(&mut self.process);
        let children = std::mem::take(&mut self.children);
        let (tell, told) = std::sync::mpsc::channel();
        worker::run("evb-chat-end", move |refused| {
            // No worker to wait for the session lock: end its children directly.
            if refused.is_some() {
                children.end();
                let _ = tell.send(());
                return;
            }
            let (stopped, by_itself) = std::sync::mpsc::channel();
            let _ = worker::builder("evb-chat-stop").spawn(move || {
                if let Some((mut session, _)) = process.lock().unwrap().take() {
                    session.stop();
                }
                let _ = stopped.send(());
            });
            let _ = by_itself.recv_timeout(END_LIMIT);
            // Also one that is still starting.
            children.end();
            let _ = tell.send(());
        });
        told
    }

    /// The provider knows nothing of the messages above.
    fn starts_afresh(&mut self) {
        if self.messages.iter().any(|m| m.role == Role::Assistant) {
            self.messages.push(Message::notice(Notice::new(
                "dialogs.agentAssistant.freshContext",
                &[("provider", self.driver.label())],
            )));
        }
    }

    pub fn active_turn(&self) -> Option<u64> {
        self.turn
    }

    #[cfg(test)]
    pub fn set_active_turn_for_test(&mut self, turn: Option<u64>) {
        self.turn = turn;
    }

    pub fn session_key(&self) -> &str {
        &self.session_key
    }

    pub fn elapsed_turn_seconds(&self) -> u64 {
        self.turn_started_at
            .map_or(0, |started| started.elapsed().as_secs())
    }

    /// The transcript lines of a steer still waiting for its turn.
    pub fn queued(&self) -> Vec<&str> {
        self.queued
            .iter()
            .flat_map(|q| q.shown.iter().map(|(text, _, _)| text.as_str()))
            .collect()
    }

    /// Waiting user submissions in order: `(submission_id, shown_text, image_count)`.
    pub fn queued_entries(&self) -> Vec<(u64, &str, usize)> {
        self.queued
            .iter()
            .filter(|q| !q.shown.is_empty())
            .map(|q| (q.id, q.outgoing.shown.as_str(), q.outgoing.images.len()))
            .collect()
    }

    #[cfg(all(test, unix))]
    pub fn process_id(&self) -> Option<u32> {
        self.process
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|(s, _)| s.process_id())
    }

    /// The provider's process, or `None` while a worker talks to it. Never waits.
    pub fn idle_process_id(&self) -> Option<u32> {
        self.process.try_lock().ok()?.as_ref()?.0.process_id()
    }
}

/// A tagged provider event for the UI thread.
pub struct Tagged {
    pub key: Key,
    pub generation: u64,
    pub event: Result<Event, Notice>,
}

/// What starting a provider needs. Owned by the app; read on worker threads.
pub struct Environment {
    pub secrets: Store,
    pub profile: Option<PathBuf>,
    pub cwd: PathBuf,
    pub shell: Arc<ShellEnvironment>,
    /// The embedded server's URL, started on first use.
    pub server_url: Box<dyn Fn() -> Result<String, String> + Send + Sync>,
}

/// How long a provider may take to confirm a stop. Then its process is ended.
const STOP_LIMIT: Duration = Duration::from_secs(5);

/// How long a process may take to end by itself once its conversation needs it no more.
const END_LIMIT: Duration = Duration::from_millis(700);

pub struct Chats {
    pub conversations: HashMap<Key, Conversation>,
    scopes: Scopes,
    environment: Arc<Environment>,
    events: UnboundedSender<Tagged>,
    stop_limit: Duration,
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
            stop_limit: STOP_LIMIT,
        }
    }

    /// The finished chats of one tab. A running answer holds the restart.
    pub fn kept(&self, owner: &DocumentTab) -> Vec<Kept> {
        let of_tab = self
            .conversations
            .iter()
            .filter(|(k, c)| k.owner == *owner && !c.busy() && !c.messages.is_empty());
        of_tab
            .map(|(key, chat)| Kept {
                instance: key.instance.clone(),
                driver: chat.driver,
                messages: chat.messages.clone(),
                tool_history: chat.tool_history.clone(),
                work_items: chat.work_items.clone(),
                turn_outcomes: chat.turn_outcomes.clone(),
                resumable: chat.resumable.clone(),
                completed_answer: chat.completed_answer,
                choice: None,
                shown: false,
            })
            .collect()
    }

    pub fn restore(&mut self, owner: DocumentTab, kept: Kept) {
        // Steps and messages belong together by their turn, so no later turn may repeat one.
        let turns = kept.messages.iter().filter_map(|m| m.turn);
        let last = turns.chain(kept.work_items.iter().map(|i| i.turn)).max();
        self.scopes.skip_turns(last.unwrap_or(0));
        let instance = kept.instance;
        let chat = self.open(&Key { instance, owner }, kept.driver);
        chat.messages = kept.messages;
        for message in &mut chat.messages {
            message.scan_completed_blocks();
            message.finalize();
        }
        chat.tool_history = kept.tool_history;
        chat.next_work_id = 1 + kept.work_items.iter().map(|i| i.id).max().unwrap_or(0);
        chat.work_items = kept.work_items;
        chat.turn_outcomes = kept.turn_outcomes;
        chat.completed_answer = kept.completed_answer;
        chat.resumable = kept.resumable;
        if chat.resumable.is_none() {
            chat.starts_afresh();
        }
    }

    pub fn get(&self, key: &Key) -> Option<&Conversation> {
        self.conversations.get(key)
    }

    #[cfg(test)]
    pub fn open_for_test(&mut self, key: &Key, driver: Driver) -> &mut Conversation {
        self.open(key, driver)
    }

    fn open(&mut self, key: &Key, driver: Driver) -> &mut Conversation {
        self.conversations
            .entry(key.clone())
            .or_insert_with(|| Conversation {
                driver,
                messages: Vec::new(),
                status: Status::Idle,
                tool: None,
                tool_history: Vec::new(),
                work_items: Vec::new(),
                turn_outcomes: HashMap::new(),
                turn_started_at: None,
                retry: None,
                resumable: None,
                started_with: None,
                queued: VecDeque::new(),
                next_queued_id: 1,
                session_key: format!(
                    "{}:{}:{}",
                    key.instance,
                    key.owner.tab,
                    crate::store::fsio::random_hex(8)
                ),
                generation: 0,
                turn: None,
                completed_answer: None,
                next_work_id: 1,
                process: Arc::default(),
                children: Children::default(),
                resuming: None,
                cancel: Arc::default(),
                #[cfg(test)]
                last_dispatched_window: None,
                #[cfg(test)]
                last_dispatched_guard: None,
                #[cfg(test)]
                dispatch_count: 0,
            })
    }

    #[cfg(test)]
    pub(crate) fn queue_followup_for_test(
        &mut self,
        key: &Key,
        instance: Instance,
        stale_window: u64,
        guard: Guard,
        text: &str,
        images: Vec<String>,
    ) {
        let conversation = self.open(key, instance.driver);
        conversation.turn = Some(1);
        conversation.status = Status::Streaming;
        let id = conversation.next_queued_id;
        conversation.next_queued_id += 1;
        conversation.queued.push_back(Queued {
            id,
            outgoing: Outgoing {
                shown: text.into(),
                text: text.into(),
                ..Outgoing::default()
            },
            shown: vec![(text.into(), images, None)],
            instance,
            window: stale_window,
            guard,
        });
        let generation = conversation.generation;
        let _ = self.events.unbounded_send(Tagged {
            key: key.clone(),
            generation,
            event: Ok(Event::Done),
        });
    }

    /// Sends one user message for the document `guard` names. Starts the
    /// provider on first use; nothing starts before a user sends. While a
    /// turn runs, the message steers: it is kept and sent once the
    /// interrupted turn settles. All waiting steers share one message's
    /// image limit. A refused draft stays in the composer.
    pub fn send(
        &mut self,
        key: &Key,
        instance: &Instance,
        window: u64,
        guard: Guard,
        outgoing: Outgoing,
    ) -> Result<(), Refused> {
        // One turn per tab: another instance's running turn is interrupted.
        let others: Vec<Key> = self
            .conversations
            .iter()
            .filter(|(k, c)| k.owner == key.owner && *k != key && c.busy())
            .map(|(k, _)| k.clone())
            .collect();
        for other in others {
            self.stop(&other);
        }
        let conversation = self.open(key, instance.driver);
        if !conversation.busy() {
            self.dispatch(key, instance.clone(), window, guard, outgoing);
            return Ok(());
        }
        if !outgoing.images.is_empty() {
            let waiting: usize = conversation
                .queued
                .iter()
                .map(|q| q.outgoing.images.len())
                .sum();
            if waiting + outgoing.images.len() > MAX_IMAGES {
                return Err(Refused::Limit);
            }
        }
        let line = outgoing.transcript_line();
        let id = conversation.next_queued_id;
        conversation.next_queued_id += 1;
        conversation.queued.push_back(Queued {
            id,
            outgoing,
            shown: vec![line],
            instance: instance.clone(),
            window,
            guard,
        });
        self.interrupt(key);
        Ok(())
    }

    fn dispatch(
        &mut self,
        key: &Key,
        instance: Instance,
        window: u64,
        guard: Guard,
        outgoing: Outgoing,
    ) {
        self.dispatch_lines(key, instance, window, guard, outgoing, None);
    }

    fn dispatch_lines(
        &mut self,
        key: &Key,
        instance: Instance,
        window: u64,
        guard: Guard,
        outgoing: Outgoing,
        lines: Option<Vec<TranscriptLine>>,
    ) {
        let scopes = self.scopes.clone();
        let environment = self.environment.clone();
        let events = self.events.clone();
        let conversation = self.open(key, instance.driver);
        let lines = lines.unwrap_or_else(|| vec![outgoing.transcript_line()]);
        let turn = scopes.next_turn();
        conversation.turn = Some(turn);
        conversation.turn_started_at = Some(std::time::Instant::now());
        for (text, images, preset_text) in lines {
            conversation.messages.push(Message {
                images,
                preset_text,
                turn: Some(turn),
                ..Message::says(Role::User, text)
            });
        }
        conversation.tool = None;
        // Claude fixes model, effort and Fast mode per process: a change
        // ends it, and the next process resumes the session.
        if conversation.driver == Driver::Claude
            && conversation
                .started_with
                .as_ref()
                .is_some_and(|with| *with != outgoing.settings)
        {
            conversation.retire(&scopes);
        }
        let sent_for = guard.clone();
        #[cfg(test)]
        {
            conversation.last_dispatched_window = Some(window);
            conversation.last_dispatched_guard = Some(guard.clone());
            conversation.dispatch_count += 1;
        }
        scopes.bind(Binding {
            leave_unsaved: outgoing.leave_unsaved
                || outgoing.text.trim().is_empty()
                || !conversation.queued.is_empty(),
            session: conversation.session_key.clone(),
            turn,
            window,
            guard,
        });
        // A worker that still holds the session has one.
        let needs_start = conversation
            .process
            .try_lock()
            .is_ok_and(|process| process.is_none());
        if needs_start {
            // Turn IDs are unique and nonzero even after a conversation is discarded.
            conversation.generation = turn;
            conversation.children = Children::default();
            conversation.started_with = Some(outgoing.settings.clone());
        }
        conversation.status = if needs_start {
            Status::Starting
        } else {
            Status::Streaming
        };
        let generation = conversation.generation;
        let process = conversation.process.clone();
        let children = conversation.children.clone();
        conversation.cancel = Arc::default();
        let cancel = Arc::downgrade(&conversation.cancel);
        // Issue before handing off to the worker. A delayed start cannot mint a grant after Stop.
        let token = needs_start.then(|| scopes.issue(&conversation.session_key));
        let resume = conversation.resumable.clone();
        conversation.resuming = (needs_start
            && conversation.driver == Driver::Claude
            && resume.is_some())
        .then(|| Queued {
            id: 0,
            outgoing: outgoing.clone(),
            shown: Vec::new(),
            instance: instance.clone(),
            window,
            guard: sent_for,
        });
        let key = key.clone();
        let turn = providers::Turn {
            text: outgoing.text,
            images: outgoing
                .images
                .iter()
                .map(|i| providers::Image {
                    mime: i.mime.clone(),
                    base64: i.base64(),
                })
                .collect(),
            settings: outgoing.settings,
        };
        worker::run("evb-chat-send", move |refused| {
            let tag = |event| Tagged {
                key: key.clone(),
                generation,
                event,
            };
            if let Some(error) = refused {
                let failure = if needs_start {
                    Err(Notice::ProviderError(error.to_string()))
                } else {
                    Ok(Event::Failed(error.to_string()))
                };
                let _ = events.unbounded_send(tag(failure));
                return;
            }
            if let Some(token) = token {
                match start(
                    &environment,
                    token,
                    &instance,
                    turn.settings.clone(),
                    resume,
                    key.clone(),
                    generation,
                    events.clone(),
                    &children,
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
            // The lock orders this with an interrupt: a turn cancelled before
            // it was sent ends here, one sent first is interrupted by it.
            let mut running = process.lock().unwrap();
            let Some(cancelled) = cancel
                .upgrade()
                .map(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
            else {
                return;
            };
            if cancelled {
                let _ = events.unbounded_send(tag(Ok(Event::Interrupted)));
                return;
            }
            let sent = running.as_mut().map_or(
                Err("the provider is not running".into()),
                |(s, diagnostics)| s.send(&turn).map_err(|e| diagnostics.filter(&e)),
            );
            drop(running);
            if let Err(error) = sent {
                let _ = events.unbounded_send(tag(Ok(Event::Failed(error))));
            }
        });
    }

    /// Stops only if `key` is still running `expected_turn`, so a stale Stop
    /// click never interrupts a later turn or another conversation.
    pub fn stop_turn(&mut self, key: &Key, expected_turn: Option<u64>) -> bool {
        let Some(conversation) = self.conversations.get(key) else {
            return false;
        };
        if !matches!(conversation.status, Status::Starting | Status::Streaming)
            || conversation.turn != expected_turn
        {
            return false;
        }
        self.stop(key);
        true
    }

    /// Stop: the running turn ends, and a steer still waiting is shown as
    /// sent but not run.
    pub fn stop(&mut self, key: &Key) {
        let Some(conversation) = self.conversations.get_mut(key) else {
            return;
        };
        while let Some(queued) = conversation.queued.pop_front() {
            Self::push_unsent_queued(
                conversation,
                queued,
                Notice::new("assistant.interrupted", &[]),
            );
        }
        self.interrupt(key);
    }

    pub(super) fn refuse_queued(&mut self, key: &Key, queued: Queued, notice: Notice) {
        let Some(conversation) = self.conversations.get_mut(key) else {
            return;
        };
        Self::push_unsent_queued(conversation, queued, notice.clone());
        while let Some(next) = conversation.queued.pop_front() {
            Self::push_unsent_queued(conversation, next, notice.clone());
        }
    }

    fn push_unsent_queued(conversation: &mut Conversation, queued: Queued, notice: Notice) {
        for (text, images, preset_text) in queued.shown {
            conversation.messages.push(Message {
                images,
                preset_text,
                ..Message::says(Role::User, text)
            });
        }
        conversation.messages.push(Message::notice(notice));
    }

    fn interrupt(&mut self, key: &Key) {
        let Some(conversation) = self.conversations.get_mut(key) else {
            return;
        };
        if !matches!(conversation.status, Status::Starting | Status::Streaming) {
            return;
        }
        conversation.status = Status::Stopping;
        conversation
            .cancel
            .store(true, std::sync::atomic::Ordering::SeqCst);
        // The turn's grant ends now: a tool call still in flight is denied.
        if let Some(turn) = conversation.turn {
            self.scopes.unbind(&conversation.session_key, turn);
            let (events, limit) = (self.events.clone(), self.stop_limit);
            let expired = Tagged {
                key: key.clone(),
                generation: conversation.generation,
                event: Ok(Event::StopUnconfirmed(turn)),
            };
            worker::run("evb-chat-timeout", move |refused| {
                if refused.is_none() {
                    thread::sleep(limit);
                }
                let _ = events.unbounded_send(expired);
            });
        }
        // If the interrupt cannot start, the turn's deadline still ends its process.
        let _ = worker::builder("evb-chat-interrupt").spawn(conversation.interrupt_task());
    }

    /// Discards one conversation: its process, token, grant and transcript.
    /// No remote erasure is implied; the provider may keep its own history.
    pub fn discard(&mut self, key: &Key) {
        if let Some(mut conversation) = self.conversations.remove(key) {
            conversation.retire(&self.scopes);
        }
    }

    /// Stops an instance whose configuration changed (`retireInstance`): its
    /// processes end and a running turn is cancelled. The transcripts stay,
    /// and the next message starts the new configuration. `gone`: the
    /// instance was deleted, and its conversations go with it.
    pub fn retire_instance(&mut self, instance: &str, gone: bool) {
        let keys: Vec<Key> = self
            .conversations
            .keys()
            .filter(|k| k.instance == instance)
            .cloned()
            .collect();
        for key in keys {
            if gone {
                self.discard(&key);
                continue;
            }
            self.stop_provider_process(&key);
        }
    }

    /// Ends the provider's process and keeps the conversation: the next message starts a process
    /// that resumes it.
    pub fn stop_provider_process(&mut self, key: &Key) {
        // The turn's grant ends, and a message still waiting stays in the transcript.
        self.stop(key);
        let Some(conversation) = self.conversations.get_mut(key) else {
            return;
        };
        if conversation.busy() {
            let generation = conversation.generation;
            self.apply_event(Tagged {
                key: key.clone(),
                generation,
                event: Ok(Event::Interrupted),
            });
        }
        let conversation = self.conversations.get_mut(key).expect("still open");
        conversation.status = Status::Idle;
        if conversation.generation != 0 {
            conversation.retire(&self.scopes);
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

    /// Quit runs this on the window thread, so it has one short limit for all.
    pub fn shutdown(&mut self) {
        let deadline = std::time::Instant::now() + END_LIMIT;
        let ending: Vec<_> = self
            .conversations
            .drain()
            .map(|(_, mut conversation)| {
                (
                    conversation.children.clone(),
                    conversation.retire(&self.scopes),
                )
            })
            .collect();
        for (_, told) in &ending {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let _ = told.recv_timeout(left);
        }
        for (children, _) in ending {
            children.end();
        }
    }

    /// Applies one event on the UI thread. Returns false for a late event.
    /// A steer waiting for this conversation goes once its turn settles.
    #[cfg(test)]
    pub fn apply(&mut self, tagged: Tagged) -> bool {
        let key = tagged.key.clone();
        if !self.apply_event(tagged) {
            return false;
        }
        if let Some(queued) = self.take_ready_queued(&key) {
            let window = queued.window;
            self.dispatch_queued(&key, window, queued);
        }
        true
    }

    /// Removes the exact waiting user submission identified by `submission_id`
    /// and returns its text and images, or `None` if it is no longer waiting.
    pub fn cancel_queued(&mut self, key: &Key, submission_id: u64) -> Option<Outgoing> {
        let conversation = self.conversations.get_mut(key)?;
        let index = conversation
            .queued
            .iter()
            .position(|q| q.id == submission_id && !q.shown.is_empty())?;
        conversation.queued.remove(index).map(|q| q.outgoing)
    }

    pub(super) fn take_ready_queued(&mut self, key: &Key) -> Option<Queued> {
        let conversation = self.conversations.get_mut(key)?;
        if conversation.busy() {
            return None;
        }
        let mut first = conversation.queued.pop_front()?;
        while conversation
            .queued
            .front()
            .is_some_and(|next| Self::can_combine_queued(&first, next))
        {
            let next = conversation.queued.pop_front().expect("checked front");
            first.outgoing.text = [first.outgoing.text.as_str(), next.outgoing.text.as_str()]
                .into_iter()
                .filter(|t| !t.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            first.outgoing.images.extend(next.outgoing.images);
            first.shown.extend(next.shown);
        }
        Some(first)
    }

    fn can_combine_queued(first: &Queued, next: &Queued) -> bool {
        let ordinary = |q: &Queued| !q.shown.is_empty() && !q.outgoing.leave_unsaved;
        ordinary(first)
            && ordinary(next)
            && first.guard == next.guard
            && first.instance == next.instance
            && first.window == next.window
            && first.outgoing.settings == next.outgoing.settings
    }

    pub(super) fn dispatch_queued(&mut self, key: &Key, window: u64, queued: Queued) {
        self.dispatch_lines(
            key,
            queued.instance,
            window,
            queued.guard,
            queued.outgoing,
            Some(queued.shown),
        );
    }

    pub(super) fn apply_event(&mut self, tagged: Tagged) -> bool {
        let Some(conversation) = self.conversations.get_mut(&tagged.key) else {
            return false;
        };
        if conversation.generation != tagged.generation {
            return false;
        }
        if let Ok(Event::StopUnconfirmed(turn)) = tagged.event
            && (conversation.status != Status::Stopping || conversation.turn != Some(turn))
        {
            return false;
        }
        let end_turn = |c: &mut Conversation, scopes: &Scopes, work_status: WorkItemStatus| {
            if let Some(turn) = c.turn.take() {
                scopes.unbind(&c.session_key, turn);
                c.turn_outcomes.insert(turn, work_status);
            }
            c.turn_started_at = None;
            c.tool = None;
            for message in &mut c.messages {
                message.finalize();
            }
            for item in &mut c.work_items {
                if item.status == WorkItemStatus::Streaming {
                    item.status = if item.kind == WorkItemKind::Tool {
                        WorkItemStatus::Unconfirmed
                    } else {
                        work_status
                    };
                }
            }
        };
        let provider = conversation.driver.label();
        conversation.retry = None;
        // Any sign of a session means that the message was read, and it must not go twice.
        let started = matches!(&tagged.event, Ok(Event::Resumable(id)) if id.is_empty());
        if !started && !matches!(&tagged.event, Ok(Event::SessionLost)) {
            conversation.resuming = None;
        }
        match tagged.event {
            Err(notice) => {
                self.scopes.revoke_session(&conversation.session_key);
                end_turn(conversation, &self.scopes, WorkItemStatus::Failed);
                conversation.retire(&self.scopes);
                conversation.status = Status::Blocked(notice.clone());
                conversation.messages.push(Message::notice(notice));
            }
            Ok(Event::FreshContext) => conversation.starts_afresh(),
            Ok(Event::SessionLost) => {
                let stopped = conversation.status == Status::Stopping;
                let waited = conversation.turn.is_some();
                end_turn(conversation, &self.scopes, WorkItemStatus::Interrupted);
                conversation.resumable = None;
                conversation.retire(&self.scopes);
                conversation.status = Status::Idle;
                if stopped {
                    conversation
                        .messages
                        .push(Message::notice(Notice::new("assistant.interrupted", &[])));
                }
                conversation.starts_afresh();
                // Nobody has read the message: it opens the new session, and nothing older goes along.
                if let Some(message) = conversation.resuming.take()
                    && waited
                    && !stopped
                {
                    conversation.queued.push_front(message);
                }
            }
            Ok(Event::Resumable(id)) => {
                if !id.is_empty() {
                    conversation.resumable = Some(id);
                }
                if conversation.status == Status::Starting {
                    conversation.status = Status::Streaming;
                }
            }
            Ok(Event::Delta { item_id, text }) => {
                let target = find_message(conversation, item_id.as_deref());
                if let Some(existing) = target {
                    existing.append_delta(&text);
                } else {
                    conversation.messages.push(Message::streaming(
                        item_id,
                        text,
                        false,
                        conversation.turn,
                    ));
                }
            }
            Ok(Event::Message { item_id, text }) => {
                let target = find_message(conversation, item_id.as_deref());
                if let Some(existing) = target {
                    existing.replace_finalized(text);
                } else {
                    conversation.messages.push(Message::streaming(
                        item_id,
                        text,
                        true,
                        conversation.turn,
                    ));
                }
            }
            Ok(Event::Tool {
                call,
                name,
                action,
                target,
                dry_run,
            }) => {
                let turn = conversation.turn.unwrap_or(0);
                for item in conversation.work_items.iter_mut().rev() {
                    if call.is_none() || item.turn != turn {
                        break;
                    }
                    if item.call == call {
                        item.action = action.or(item.action.take());
                        item.target = target.or(item.target.take());
                        item.dry_run |= dry_run;
                        return true;
                    }
                }
                if let Some(last) = conversation.messages.last_mut()
                    && last.role == Role::Assistant
                {
                    last.finalize();
                }
                let id = conversation.next_work_id;
                conversation.next_work_id += 1;
                conversation.work_items.push(WorkItem {
                    id,
                    turn,
                    before_message: conversation.messages.len(),
                    kind: WorkItemKind::Tool,
                    status: WorkItemStatus::Streaming,
                    tool_name: Some(name.clone()),
                    action,
                    target,
                    dry_run,
                    call,
                    detail: None,
                    text: String::new(),
                });
                conversation.tool = Some(name.clone());
                conversation.tool_history.push(name);
            }
            Ok(Event::ToolDone { call, outcome }) => {
                let turn = conversation.turn.unwrap_or(0);
                let mut candidates = conversation.work_items.iter_mut().filter(|item| {
                    item.turn == turn
                        && item.kind == WorkItemKind::Tool
                        && item.status == WorkItemStatus::Streaming
                        && call
                            .as_ref()
                            .is_none_or(|id| item.call.as_ref() == Some(id))
                });
                if let Some(item) = candidates.next()
                    && candidates.next().is_none()
                    && (call.is_some() || item.call.is_none())
                {
                    item.status = match outcome {
                        providers::ToolOutcome::Completed => WorkItemStatus::Completed,
                        providers::ToolOutcome::Failed => WorkItemStatus::Failed,
                        providers::ToolOutcome::Interrupted => WorkItemStatus::Interrupted,
                        providers::ToolOutcome::Unconfirmed => WorkItemStatus::Unconfirmed,
                    };
                }
                conversation.tool = conversation
                    .work_items
                    .iter()
                    .rev()
                    .find(|item| {
                        item.turn == turn
                            && item.kind == WorkItemKind::Tool
                            && item.status == WorkItemStatus::Streaming
                    })
                    .and_then(|item| item.tool_name.clone());
            }
            Ok(Event::Retrying(retry)) => conversation.retry = retry,
            Ok(Event::Done) => {
                conversation.completed_answer = conversation.messages.iter().rposition(|message| {
                    message.turn == conversation.turn
                        && message.role == Role::Assistant
                        && !message.text.trim().is_empty()
                });
                end_turn(conversation, &self.scopes, WorkItemStatus::Completed);
                conversation.status = Status::Idle;
            }
            Ok(event @ (Event::Interrupted | Event::StopUnconfirmed(_))) => {
                end_turn(conversation, &self.scopes, WorkItemStatus::Interrupted);
                let forced = matches!(event, Event::StopUnconfirmed(_));
                if forced {
                    // The stop deadline already elapsed. Do not wait for a graceful exit.
                    conversation.children.end();
                }
                // A cancelled start may never have established a session. Pi deliberately
                // keeps its context in the process and has no session ID.
                let retire = forced
                    || (conversation.driver != Driver::Pi && conversation.resumable.is_none());
                if retire {
                    conversation.retire(&self.scopes);
                }
                conversation.status = Status::Idle;
                conversation
                    .messages
                    .push(Message::notice(Notice::new("assistant.interrupted", &[])));
                if retire && conversation.resumable.is_none() {
                    conversation.starts_afresh();
                }
            }
            Ok(Event::Failed(detail)) => {
                end_turn(conversation, &self.scopes, WorkItemStatus::Failed);
                // A late exit must not end a queued turn, even if Claude gave us no session ID.
                // Pi keeps its context only in the running process, even after a failed turn.
                if conversation.driver != Driver::Pi {
                    conversation.retire(&self.scopes);
                }
                conversation.status = Status::Idle;
                conversation
                    .messages
                    .push(Message::notice(Notice::ProviderError(detail)));
                if conversation.driver != Driver::Pi && conversation.resumable.is_none() {
                    conversation.starts_afresh();
                }
            }
            Ok(Event::Exited(reason)) => {
                end_turn(conversation, &self.scopes, WorkItemStatus::Failed);
                conversation.retire(&self.scopes);
                // The next message starts a new process, resuming when it can.
                if conversation.status != Status::Idle || conversation.driver == Driver::Pi {
                    let notice = if reason.is_empty() {
                        Notice::new(
                            "dialogs.agentAssistant.replyFailed",
                            &[("provider", provider)],
                        )
                    } else {
                        Notice::new(
                            "dialogs.agentAssistant.providerStopped",
                            &[("provider", provider), ("reason", &reason)],
                        )
                    };
                    conversation.messages.push(Message::notice(notice));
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
    token: std::io::Result<String>,
    instance: &Instance,
    settings: Settings,
    resume: Option<String>,
    key: Key,
    generation: u64,
    events: UnboundedSender<Tagged>,
    children: &Children,
) -> Result<Running, Notice> {
    let launch = providers::prepare(
        instance,
        &environment.secrets,
        &environment.shell,
        &environment.cwd,
    )
    .map_err(|blocked| Notice::from_blocked(instance, &blocked))?;
    let reported = |detail: String| {
        Notice::new(
            "dialogs.agentAssistant.providerReported",
            &[("provider", instance.driver.label()), ("detail", &detail)],
        )
    };
    let url = (environment.server_url)().map_err(reported)?;
    let token = token.map_err(|e| reported(e.to_string()))?;
    let (send, receive) = std::sync::mpsc::channel();
    let diagnostics = launch.diagnostics.clone();
    let driver = instance.driver;
    let sign_in = providers::account::sign_in(
        instance,
        Some(&launch.program),
        providers::account::home(instance, &launch).as_deref(),
    );
    let started = providers::start(
        driver,
        providers::Start {
            launch,
            cwd: &environment.cwd,
            within: children,
            mcp_url: url,
            mcp_token: token,
            settings,
            resume,
            profile: environment.profile.as_deref(),
        },
        send,
        &sign_in,
    )
    .map_err(|notice| match notice {
        Notice::ProviderError(detail) => Notice::ProviderError(diagnostics.filter(&detail)),
        localized => localized,
    })?;
    let output = diagnostics.clone();
    worker::builder("evb-chat-events")
        .spawn(move || {
            while let Ok(mut event) = receive.recv() {
                if let Event::Failed(detail) | Event::Exited(detail) = &mut event {
                    *detail = output.filter(detail);
                }
                let exit = matches!(event, Event::Exited(_));
                let event = match event {
                    Event::Failed(detail) if providers::account::is_signed_out(driver, &detail) => {
                        Err(sign_in.clone())
                    }
                    event => Ok(event),
                };
                if events
                    .unbounded_send(Tagged {
                        key: key.clone(),
                        generation,
                        event,
                    })
                    .is_err()
                    || exit
                {
                    break;
                }
            }
        })
        .map_err(|error| Notice::ProviderError(error.to_string()))?;
    Ok((started, diagnostics))
}

#[cfg(all(test, unix))]
mod tests;
