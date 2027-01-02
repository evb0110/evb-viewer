//! The assistant's one owner in the app (section 12.1). Two opt-ins, both
//! off by default and independent: `assistantPanelEnabled` shows the panel,
//! and its providers start only when the user sends a message;
//! `agentMcpEnabled` runs the external server. Ordinary reading, export,
//! search and the rest start no provider and open no port.
//!
//! Teardown has three paths, each enough on its own: turning an opt-in off,
//! GPUI's quit hook (bounded, it only kills), and dropping a handle, which
//! kills the provider's process tree and closes its server.
use super::{
    bridge::{Bridge, Job},
    chat::{self, Chats, DocumentTab, Environment, Kept, Tagged},
    codex_registration::{self as codex, State as Registration},
    http::Cancel,
    models::{self, Choice, Model},
    process::Children,
    providers::{
        self, Instance,
        account::{self, Auth, Status},
        store::{Refused, Values},
    },
    scope::Scopes,
    secrets, server,
    shell_environment::ShellEnvironment,
    usage,
};
use crate::{
    field::Field,
    shell::{
        catalog::Strings,
        settings::{PreferenceEdit, Settings},
    },
};
use futures::{
    StreamExt,
    channel::{mpsc, oneshot},
};
use gpui::{AnyWindowHandle, App, Entity, FocusHandle, Global, ScrollHandle, Window};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopiedTarget {
    Message(usize),
    Code(usize, usize, usize),
}

/// Exact composer draft bound to a pending send so edits invalidate it (B3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftSnapshot(pub String, pub Vec<u64>);

/// A send or preset waiting for provider choice (`instance: None`) or a hidden check (`Some(id)`).
pub struct PendingSend {
    pub instance: Option<String>,
    pub guard: super::workspace::Guard,
    pub window_id: u64,
    pub outgoing: super::chat::Outgoing,
    pub draft: Option<DraftSnapshot>,
}

pub struct Panel {
    pub field: Entity<Field>,
    pub scroll: ScrollHandle,
    pub buttons: Vec<FocusHandle>,
    /// Focus handles for inline provider chooser buttons, keyed by stable provider id.
    pub chooser_focus: HashMap<String, FocusHandle>,
    /// Focus the first chooser button on the next draw (only set when the user opens the panel
    /// with a hinted provider or presses Send while awaiting a choice; never on draw alone).
    pub focus_chooser: bool,
    /// Cancels a pending composer send when the field text changes.
    pub _field_watch: gpui::Subscription,
    /// Images pasted into this composer, not yet sent.
    pub images: Vec<super::panel::Pasted>,
    /// The composer's last refusal, shown until the next change.
    pub error: Option<String>,
    /// Shared anchored popover owning the model picker's open/focus state.
    pub popover: Entity<crate::ui::Popover>,
    /// Single-line search input inside the model picker.
    pub picker_search: Entity<Field>,
    /// Tab, highlight, and legacy-expansion state inside the model picker.
    pub picker_state: super::panel::PickerState,
    /// Index into `images` when the full-window image lightbox is open.
    pub expanded_image: Option<usize>,
    /// Focus handles for the open attachment preview: `[surface, close, prev, next]`.
    pub lightbox_focus: [FocusHandle; 4],
    /// Focus held before the attachment preview opened, restored when it closes.
    pub lightbox_return_focus: Option<FocusHandle>,
    /// Status key of the provider banner the user dismissed (reappears on status change).
    pub dismissed_banner: Option<String>,
    /// The provider instance this tab shows; `None` follows the default.
    pub instance: Option<String>,
    /// The instance it used was removed: it follows nothing until the user chooses.
    pub choose_again: bool,
    /// Last copied transcript message or code block for "Copied" feedback (W39).
    pub copied: Option<CopiedTarget>,
    /// Queued send/preset waiting for the provider's hidden check to finish.
    pub pending_send: Option<PendingSend>,
    /// True while an explicit "Try again" check is running for this panel.
    pub checking_requested: bool,
    /// Whether the multi-message waiting strip above the composer is expanded.
    pub waiting_expanded: bool,
    /// Cancelled waiting messages kept reachable when the composer already held a draft.
    pub stashed_drafts: Vec<super::chat::Outgoing>,
    /// 1-second elapsed-time redraw timer while this panel is open and showing a busy turn.
    pub timer_task: Option<gpui::Task<()>>,
    /// True once `render_timeline` drew this panel since the last timer tick.
    pub timer_rendered: bool,
    /// Conversation key tracked by `timer_task`.
    pub timer_key: Option<super::chat::Key>,
}

impl Panel {
    /// The provider this tab's questions go to, if one was chosen for them.
    fn talks_to<'a>(&'a self, default: Option<&'a str>) -> Option<&'a str> {
        if self.choose_again {
            return None;
        }
        let asked = self.pending_send.as_ref();
        self.instance
            .as_deref()
            .or_else(|| default.filter(|_| asked.is_none_or(|p| p.instance.is_some())))
    }
}

/// An instance's reported models: read once, when the user first opens its
/// model choice, by a short CLI run that starts no conversation.
#[derive(Clone, Debug, PartialEq)]
pub enum Catalog {
    Checking,
    Ready(Vec<Model>),
    Blocked(providers::Blocked),
    Failed(String),
}

impl Catalog {
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Blocked(_) | Self::Failed(_))
    }

    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Blocked(providers::Blocked::Missing))
    }

    /// The state of a provider that cannot be used, in two words.
    pub fn failure_key(&self) -> &'static str {
        if self.is_missing() {
            "assistant.statusNotFound"
        } else {
            "assistant.statusUnavailable"
        }
    }

    pub fn reason(&self, instance: &Instance, strings: &Strings) -> Option<String> {
        match self {
            Self::Blocked(blocked) => {
                Some(chat::Notice::from_blocked(instance, blocked).render(strings))
            }
            Self::Failed(why) => Some(why.clone()),
            Self::Checking | Self::Ready(_) => None,
        }
    }
}

pub struct Assistant {
    pub profile: Option<PathBuf>,
    automation: bool,
    bridge: Arc<Bridge>,
    scopes: Scopes,
    /// The external server, once it serves.
    pub external: Option<Arc<server::Running>>,
    /// Cancelling it ends the access to the external server at once, also of one that still starts.
    access: Option<Cancel>,
    servers: mpsc::UnboundedSender<ServerJob>,
    embedded: Arc<Mutex<Option<server::Running>>>,
    pub chats: Option<Chats>,
    events: mpsc::UnboundedSender<Tagged>,
    pub instances: Option<Vec<Instance>>,
    pub instances_error: Option<String>,
    /// The instance the user chose last, which a new tab starts with. Kept while that instance is off:
    /// only the user puts another provider in its place.
    pub selected: Option<String>,
    /// That instance was removed, which is not the same as no choice yet: nothing is used by itself.
    pub(super) choose_again: bool,
    /// Whether each secret field of an instance has a usable value, read
    /// when the panel opens or a selection changes, never per frame. A field
    /// that is missing here is not read yet.
    pub secrets: HashMap<String, Vec<(String, secrets::Secret)>>,
    /// The same for the launch arguments of an instance that keeps them secret.
    pub launch_args: HashMap<String, secrets::Secret>,
    keyring: mpsc::UnboundedSender<KeyringJob>,
    /// The instances with a read that has not started.
    reading: HashSet<String>,
    /// How often the stored values were taken away: of an instance (removed or reset), and of one of its
    /// fields. A save that waits meanwhile is refused.
    taken: HashMap<(String, Option<String>), u64>,
    /// Whether the values were deleted that an earlier run had retired only.
    swept: bool,
    /// How often the credential service kept a value that should go.
    pub unremoved: u64,
    #[cfg(test)]
    pub test_keyring: Option<Arc<secrets::double::Memory>>,
    #[cfg(test)]
    reserved_listener: Arc<Mutex<Option<std::net::TcpListener>>>,
    #[cfg(test)]
    opened_servers: Arc<Mutex<Vec<super::http::ServerState>>>,
    /// Ephemeral, like the provider sessions. Never written to a checkpoint.
    pub panels: HashMap<DocumentTab, Panel>,
    pub catalogs: HashMap<String, Catalog>,
    /// The version and login each instance last reported.
    pub statuses: HashMap<String, Status>,
    /// The last catalog run of an instance; an earlier one is dropped.
    probes: HashMap<String, Arc<Instance>>,
    /// The CLIs those runs started; they end with the assistant.
    probing: Children,
    /// Persisted default model, effort and speed per instance (W38).
    pub choices: HashMap<String, Choice>,
    /// Per-tab model, effort and speed choices so switching in one tab leaves others intact (§7 C9).
    pub tab_choices: HashMap<(DocumentTab, String), Choice>,
    /// Persisted favorite model IDs per instance (W38).
    pub favorites: HashMap<String, Vec<String>>,
    /// False when startup could not read or recognize the preferences file.
    preferences_writable: bool,
    /// True when the last attempt to persist preferences failed.
    preferences_save_failed: bool,
    /// True once `selected` was explicitly chosen or migrated after legacy colliding IDs were checked (B1).
    selected_confirmed: bool,
    jobs: mpsc::UnboundedSender<Job>,
    /// Do the jobs and take the providers' events. They end with this owner on its thread: a request
    /// thread that outlives it holds a sender, whose end must not wake them.
    _pumps: [gpui::Task<()>; 2],
    applied: (bool, bool),
    /// Codex is taking EVB's entry; a switch-off meanwhile removes it afterwards.
    registering: bool,
    /// What the user is asked about External MCP, and the window that asked for it, which alone shows
    /// it. Nothing is saved and nothing listens before the yes.
    pub pending: Option<(u64, Pending)>,
    /// Windows that show the External MCP setup guide.
    pub(crate) guides: HashMap<u64, super::panel::OpenGuide>,
    pub guide: Guide,
    #[expect(clippy::disallowed_types, reason = "to move: waiting")]
    pub(crate) checking_delay: crate::ui::motion::DelayedLoading,
    shell: Arc<ShellEnvironment>,
}

impl Assistant {
    /// True when provider/model choices apply only to this session because preferences cannot be saved.
    pub fn choice_session_only(&self) -> bool {
        !self.preferences_writable || self.preferences_save_failed
    }

    /// The instance a tab without its own choice shows: the user's last choice. Before the first one it
    /// is the only instance that is on. With several, or if the choice could not be read, it is none,
    /// and the user is asked, because the document's text goes to whoever is chosen.
    fn default_instance(&self) -> Option<String> {
        if self.selected.is_some() || self.choose_again || !self.preferences_writable {
            return self.selected.clone();
        }
        let mut on = self.instances.iter().flatten().filter(|i| i.enabled);
        let only = on.next()?;
        on.next().is_none().then(|| only.id.clone())
    }

    /// Forgets the choice of an instance that is `gone`, for new tabs and for each open tab that used
    /// it. Its id can come back with another account, which the user has not chosen.
    fn forget_choice(&mut self, gone: impl Fn(&str) -> bool) {
        let default_gone = self.default_instance().is_some_and(|id| gone(&id));
        for panel in self.panels.values_mut() {
            let used = panel.instance.as_deref();
            if !panel.choose_again && used.map_or(default_gone, &gone) {
                panel.instance = None;
                panel.copied = None;
                panel.choose_again = true;
            }
        }
        if default_gone {
            self.selected = None;
            self.choose_again = true;
            self.selected_confirmed = false;
            persist_preferences(self);
        }
    }

    /// Whether it is known if this provider can answer. Until then nothing says that it can.
    pub fn is_checked(&self, instance: &Instance) -> bool {
        let catalog = self.catalogs.get(&instance.id);
        !matches!(catalog, None | Some(Catalog::Checking))
    }

    pub fn is_found(&self, instance: &Instance) -> bool {
        self.is_checked(instance) && !self.catalogs[&instance.id].is_missing()
    }

    /// How to sign in, if the last check of `instance` found no login. A question would only fail.
    pub fn sign_in_needed(
        &self,
        instance: &Instance,
        strings: &crate::shell::catalog::Strings,
    ) -> Option<String> {
        if !self.is_checked(instance) {
            return None;
        }
        self.statuses
            .get(&instance.id)
            .filter(|status| status.auth == Auth::SignedOut)
            .map(|status| status.sign_in_message(instance, strings))
    }

    fn instance(&self, id: &str) -> Option<&Instance> {
        self.instances.iter().flatten().find(|i| i.id == id)
    }

    /// Drops what was read of the fields that are secret no more. True if the instance has others.
    fn forget_dropped(&mut self, id: &str) -> bool {
        let instance = self.instances.iter().flatten().find(|i| i.id == id);
        let secret = |name: &str| {
            instance.is_some_and(|i| i.environment.iter().any(|e| e.secret && e.name == name))
        };
        if let Some(read) = self.secrets.get_mut(id) {
            read.retain(|(name, _)| secret(name));
        }
        let arguments = instance.is_some_and(|i| i.launch_args_secret);
        if !arguments {
            self.launch_args.remove(id);
        }
        arguments || instance.is_some_and(|i| i.environment.iter().any(|e| e.secret))
    }

    fn var(&self, name: &str) -> Option<String> {
        self.shell.inherited(name)?.to_str().map(str::to_owned)
    }

    fn port(&self) -> u16 {
        server::configured_port(self.var("EVB_MCP_PORT").as_deref())
    }

    /// Opens a question at Cancel: a key pressed for something else is no yes.
    pub(crate) fn ask(&mut self, window: u64, question: Pending) {
        let before = self.pending.replace((window, question));
        if let Some((before, _)) = before.filter(|(before, _)| *before != window) {
            self.guides.remove(&before);
        }
        if let Some(guide) = self.guides.get_mut(&window) {
            guide.choice = 0;
        }
    }

    fn external_token(&self) -> Option<String> {
        self.external.as_ref()?.token.clone()
    }

    /// Ends the access to the external server. Its port is released by the worker.
    fn close_external(&mut self) {
        if let Some(access) = self.access.take() {
            access.cancel();
            self.external = None;
            self.guide.snippets.clear();
            let _ = self.servers.unbounded_send(ServerJob::Close);
        }
    }
}

/// `None`: External MCP was switched off before the server served.
type Started = Box<dyn FnOnce(Option<Result<(), String>>, &mut App)>;

/// How long `start_servers` remembers a port it closed so an immediate reopen can retry
/// `AddrInUse` while a starting child process still releases the old listening socket.
const REBIND_MEMORY: Duration = Duration::from_secs(2);
/// Bounded retry window when rebinding a port this app itself just closed.
const REBIND_RETRY: Duration = Duration::from_secs(1);

fn rebind_retry_for(port: u16, recent: Option<(u16, Instant)>, now: Instant) -> Duration {
    if port != 0
        && recent.is_some_and(|(closed_port, closed_at)| {
            closed_port == port
                && now
                    .checked_duration_since(closed_at)
                    .is_some_and(|elapsed| elapsed <= REBIND_MEMORY)
        })
    {
        REBIND_RETRY
    } else {
        Duration::ZERO
    }
}

/// Files and sockets of the external server, done by one worker in the order of the user's changes.
/// Each job first closes the server of the one before.
enum ServerJob {
    Open {
        access: Cancel,
        port: u16,
        open: Box<dyn FnOnce(Duration) -> std::io::Result<server::Running> + Send>,
        started: Started,
    },
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    Enable,
    /// Enabling needs Codex for the automatic registration, as in Electron.
    InstallCodex,
    /// Register EVB's entry again over one that no longer matches.
    Repair,
}

/// What the setup guide shows, read when it opens and after each change.
#[derive(Default)]
pub struct Guide {
    pub server: String,
    pub url: String,
    pub snippets: Vec<(&'static str, String)>,
    pub codex: Option<PathBuf>,
    /// `None` while checking or when Codex is missing.
    pub registration: Option<Registration>,
    pub busy: bool,
    /// Active background `codex.state(...)` queries.
    pub checking: usize,
    /// The user switched External MCP off. What is still under way or failed is about Codex's entry.
    pub off: bool,
    pub error: Option<String>,
    pub copied: Option<&'static str>,
}

impl Global for Assistant {}

/// The guide's state on the workspace trace of Next lanes.
pub fn trace_guide(cx: &App) {
    if !cx.has_global::<crate::workspace::session::Session>()
        || !crate::workspace::session::logging(cx)
    {
        return;
    }
    let a = cx.global::<Assistant>();
    crate::workspace::session::log(
        serde_json::json!({"event": "mcp-guide", "open": !a.guides.is_empty(),
            "pending": a.pending.map(|(_, p)| format!("{p:?}")), "running": a.external.is_some(),
            "registration": a.guide.registration.as_ref().map(|r| format!("{r:?}")),
            "busy": a.guide.busy, "error": a.guide.error.is_some(), "copied": a.guide.copied}),
        cx,
    );
}

pub fn enabled(cx: &App) -> bool {
    cx.try_global::<Assistant>().is_some_and(|a| a.applied.0)
}

/// Read-only snapshot of running assistant programs and servers for Task Manager.
#[derive(Default)]
pub struct TaskManagerAssistantInfo {
    pub programs: Vec<AssistantProgramInfo>,
    pub external_server: Option<AssistantServerInfo>,
    pub embedded_server: Option<AssistantServerInfo>,
}

pub struct AssistantProgramInfo {
    pub key: super::chat::Key,
    pub driver_label: &'static str,
    pub pid: u32,
    pub status: super::chat::Status,
    pub tool: Option<String>,
}

pub struct AssistantServerInfo {
    pub port: u16,
    pub active_requests: usize,
}

/// Never waits for a worker that starts or stops a provider or a server.
pub fn task_manager_info(cx: &App) -> TaskManagerAssistantInfo {
    let Some(assistant) = cx.try_global::<Assistant>() else {
        return TaskManagerAssistantInfo::default();
    };
    let chats = assistant.chats.iter().flat_map(|c| &c.conversations);
    let mut programs: Vec<_> = chats
        .filter_map(|(key, conversation)| {
            Some(AssistantProgramInfo {
                key: key.clone(),
                driver_label: conversation.driver.label(),
                pid: conversation.idle_process_id()?,
                status: conversation.status.clone(),
                tool: conversation.tool.clone(),
            })
        })
        .collect();
    programs.sort_by(|a, b| {
        (&a.key.instance, &a.key.owner.tab).cmp(&(&b.key.instance, &b.key.owner.tab))
    });
    let info = |running: &server::Running| AssistantServerInfo {
        port: running.server.port(),
        active_requests: running.server.active_requests(),
    };
    TaskManagerAssistantInfo {
        programs,
        external_server: assistant.external.as_deref().map(info),
        embedded_server: assistant
            .embedded
            .try_lock()
            .ok()
            .and_then(|running| running.as_ref().map(info)),
    }
}

/// Ends one provider's process and keeps its conversation.
pub fn stop_provider(key: &super::chat::Key, cx: &mut App) {
    if let Some(chats) = &mut cx.global_mut::<Assistant>().chats {
        chats.stop_provider_process(key);
    }
    cx.refresh_windows();
}

/// Installs the owner. `profile` is `None` for diagnostic runs: they get no
/// server, provider or usage count.
pub fn install(profile: Option<PathBuf>, automation: bool, cx: &mut App) {
    install_with(profile, automation, std::env::vars_os().collect(), cx);
}

pub fn install_with(
    profile: Option<PathBuf>,
    automation: bool,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    cx: &mut App,
) {
    install_inner(profile, automation, env, None, cx);
}

#[cfg(test)]
fn install_with_reserved_listener(
    profile: Option<PathBuf>,
    automation: bool,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    reserved: std::net::TcpListener,
    cx: &mut App,
) {
    install_inner(profile, automation, env, Some(reserved), cx);
}

fn install_inner(
    profile: Option<PathBuf>,
    automation: bool,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    #[cfg_attr(not(test), allow(unused_variables))] reserved: Option<std::net::TcpListener>,
    cx: &mut App,
) {
    let (jobs, mut job_stream) = mpsc::unbounded::<Job>();
    let (events, mut event_stream) = mpsc::unbounded::<Tagged>();
    let serve_jobs = cx.spawn(async move |cx| {
        while let Some(job) = job_stream.next().await {
            cx.update(|cx| job(cx));
        }
    });
    let apply_events = cx.spawn(async move |cx| {
        while let Some(event) = event_stream.next().await {
            cx.update(|cx| {
                let key = event.key.clone();
                let Some(queued) = cx
                    .global_mut::<Assistant>()
                    .chats
                    .as_mut()
                    .and_then(|c| c.apply_event(event).then(|| c.take_ready_queued(&key)))
                else {
                    return;
                };
                if let Some(queued) = queued {
                    let live = live_window(&key.owner, queued.window, cx);
                    let strings = cx.global::<Settings>().active.strings.clone();
                    let a = cx.global_mut::<Assistant>();
                    match (live, a.chats.as_mut()) {
                        (Some(window), Some(chats)) => {
                            chats.dispatch_queued(&key, window, queued);
                        }
                        (None, chats) => {
                            let notice =
                                chat::Notice::new("dialogs.agentAssistant.noDocumentTab", &[]);
                            if let Some(p) = a.panels.get_mut(&key.owner) {
                                p.error = Some(notice.render(&strings));
                            }
                            if let Some(chats) = chats {
                                chats.refuse_queued(&key, queued, notice);
                            }
                        }
                        _ => {}
                    }
                }
                trace(cx);
                cx.refresh_windows();
            });
        }
    });
    let (keyring, keyring_jobs) = mpsc::unbounded();
    start_keyring(keyring_jobs, cx);
    let (servers, server_jobs) = mpsc::unbounded();
    #[cfg(test)]
    let opened_servers = Arc::new(Mutex::new(Vec::new()));
    start_servers(
        server_jobs,
        #[cfg(test)]
        opened_servers.clone(),
        cx,
    );
    super::panel::bind(cx);
    let stored_prefs = profile
        .as_deref()
        .map(models::Preferences::load)
        .unwrap_or_default();
    let preferences_writable = stored_prefs.writable();
    cx.set_global(Assistant {
        profile,
        automation,
        bridge: Arc::new(Bridge::new(jobs.clone())),
        jobs,
        _pumps: [serve_jobs, apply_events],
        catalogs: HashMap::new(),
        statuses: HashMap::new(),
        probes: HashMap::new(),
        probing: Children::default(),
        choices: stored_prefs.choices,
        tab_choices: HashMap::new(),
        favorites: stored_prefs.favorites,
        preferences_writable,
        preferences_save_failed: false,
        selected_confirmed: stored_prefs.selected_confirmed,
        scopes: Scopes::default(),
        external: None,
        access: None,
        servers,
        embedded: Arc::default(),
        chats: None,
        events,
        instances: None,
        instances_error: None,
        selected: stored_prefs.selected,
        choose_again: stored_prefs.choose_again,
        secrets: HashMap::new(),
        launch_args: HashMap::new(),
        keyring,
        reading: HashSet::new(),
        taken: HashMap::new(),
        swept: false,
        unremoved: 0,
        #[cfg(test)]
        test_keyring: None,
        #[cfg(test)]
        reserved_listener: Arc::new(Mutex::new(reserved)),
        #[cfg(test)]
        opened_servers,
        panels: HashMap::new(),
        applied: (false, false),
        registering: false,
        pending: None,
        guides: Default::default(),
        guide: Guide::default(),
        checking_delay: Default::default(),
        shell: Arc::new(ShellEnvironment::new(env)),
    });
    apply(cx);
    cx.observe_global::<Settings>(apply).detach();
    cx.on_window_closed(|cx, window_id| {
        super::panel::retire_guide(window_id.as_u64(), cx);
        schedule_retire_documents(cx);
    })
    .detach();
    schedule_usage(cx);
    cx.on_app_quit(|cx| {
        shutdown(cx);
        async {}
    })
    .detach();
}

fn apply(cx: &mut App) {
    let active = &cx.global::<Settings>().active;
    let wanted = (active.assistant, active.agent_mcp);
    let assistant = cx.global_mut::<Assistant>();
    if assistant.profile.is_none() {
        return;
    }
    if wanted.0 != assistant.applied.0 {
        apply_assistant(wanted.0, assistant);
        assistant.applied.0 = wanted.0;
    }
    if wanted.1 && !assistant.applied.1 {
        // A yes from the settings file. A new one starts the server itself (`register_external`).
        // This runs no shell and no CLI.
        assistant.applied.1 = true;
        let failed = |started: Option<Result<(), String>>, cx: &mut App| {
            if let Some(Err(error)) = started {
                cx.global_mut::<Assistant>().guide.error = Some(error);
            }
        };
        open_external(Box::new(failed), cx);
    } else if !wanted.1 && assistant.applied.1 {
        assistant.close_external();
        assistant.applied.1 = false;
        assistant.guide.error = None;
    }
    trace_guide(cx);
    cx.refresh_windows();
}

fn start_servers(
    mut jobs: mpsc::UnboundedReceiver<ServerJob>,
    #[cfg(test)] opened_servers: Arc<Mutex<Vec<super::http::ServerState>>>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        let mut serving: Option<Arc<server::Running>> = None;
        let mut last_closed: Option<(u16, Instant)> = None;
        while let Some(job) = jobs.next().await {
            let before = serving.take();
            let (open, then) = match job {
                ServerJob::Close => (None, None),
                ServerJob::Open {
                    access,
                    port,
                    open,
                    started,
                } => (Some((port, open)), Some((access, started))),
            };
            let previously_closed = last_closed;
            #[cfg(test)]
            let opened_log = opened_servers.clone();
            let (closed, opened) = cx
                .background_executor()
                .spawn(async move {
                    let closed = before.map(|before| {
                        let port = before.server.port();
                        before.server.stop();
                        (port, Instant::now())
                    });
                    let opened = open.map(|(port, open)| {
                        let retry =
                            rebind_retry_for(port, closed.or(previously_closed), Instant::now());
                        let running = open(retry);
                        #[cfg(test)]
                        if let Ok(running) = &running {
                            opened_log
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push(running.server.state());
                        }
                        running
                    });
                    (closed, opened)
                })
                .await;
            if let Some(closed) = closed {
                last_closed = Some(closed);
            }
            let (Some(opened), Some((access, started))) = (opened, then) else {
                continue;
            };
            if !matches!(&opened, Err(error) if error.kind() == std::io::ErrorKind::Interrupted) {
                last_closed = None;
            }
            let opened = opened.map(Arc::new);
            serving = opened.as_ref().ok().cloned();
            cx.update(|cx| {
                // Ended meanwhile: the job that closes it follows.
                let result = (!access.is_cancelled()).then(|| {
                    let running = opened.map_err(|error| {
                        #[cfg(windows)]
                        if error
                            .get_ref()
                            .is_some_and(|e| e.is::<super::token::windows::TokenStorage>())
                        {
                            put_back(cx);
                            let strings = &cx.global::<Settings>().active.strings;
                            return strings.text("settings.agentMcpTokenPrivate").to_owned();
                        }
                        error.to_string()
                    })?;
                    let assistant = cx.global_mut::<Assistant>();
                    assistant.external = Some(running);
                    assistant.guide.error = None;
                    if !assistant.guide.url.is_empty() && !assistant.registering {
                        refresh_guide(cx);
                    }
                    Ok(())
                });
                started(result, cx);
                trace_guide(cx);
                cx.refresh_windows();
            });
        }
    })
    .detach();
}

/// Starts the external server unless it serves already.
fn open_external(started: Started, cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    if assistant.external.is_some() {
        return started(Some(Ok(())), cx);
    }
    let Some(profile) = assistant.profile.clone() else {
        return;
    };
    let access = Cancel::default();
    if let Some(before) = assistant.access.replace(access.clone()) {
        before.cancel();
    }
    let port = assistant.port();
    let token = assistant.var("EVB_MCP_TOKEN");
    let bridge = assistant.bridge.clone();
    let until = access.clone();
    #[cfg(test)]
    let reserved = assistant.reserved_listener.clone();
    #[cfg(test)]
    let open = move |retry| {
        let listener = reserved.lock().unwrap_or_else(|e| e.into_inner()).take();
        server::start_external_with_listener(&until, &profile, port, retry, token, bridge, listener)
    };
    #[cfg(not(test))]
    let open = move |retry| server::start_external(&until, &profile, port, retry, token, bridge);
    let _ = assistant.servers.unbounded_send(ServerJob::Open {
        access,
        port,
        open: Box::new(open),
        started,
    });
}

fn apply_assistant(enabled: bool, assistant: &mut Assistant) {
    if !enabled {
        if let Some(mut chats) = assistant.chats.take() {
            chats.shutdown();
        }
        assistant.embedded.lock().unwrap().take();
        for panel in assistant.panels.values_mut() {
            panel.pending_send = None;
            panel.checking_requested = false;
            panel.timer_task = None;
            panel.timer_rendered = false;
            panel.timer_key = None;
        }
    }
}

/// The server, URL, snippets and Codex state the guide shows.
pub fn refresh_guide(cx: &mut App) {
    discover_codex(None, cx);
}

/// Asks the user to allow External MCP. Until the yes nothing is saved and nothing listens, so a
/// question that ends in any other way leaves it off. It belongs to `window` and goes with it.
pub fn ask_external(window: &mut Window, cx: &mut App) {
    if !cx.has_global::<Assistant>() || cx.global::<Settings>().active.agent_mcp {
        return;
    }
    let assistant = cx.global::<Assistant>();
    if let Some((_, question)) = assistant.pending {
        // Another window may show it.
        show_question(question, window, cx);
    } else if !assistant.guide.busy {
        discover_codex(Some(window.window_handle()), cx);
    }
}

fn show_question(question: Pending, window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id().as_u64();
    cx.global_mut::<Assistant>().ask(id, question);
    super::panel::show_guide(window, cx);
}

/// Login profiles and CLI discovery can take seconds. `ask`: in this window the user wants to
/// switch External MCP on, and the question depends on whether Codex is there.
fn discover_codex(ask: Option<AnyWindowHandle>, cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    if assistant.profile.is_none() {
        return;
    }
    let shell = assistant.shell.clone();
    assistant.guide.busy = true;
    if ask.is_some() {
        assistant.guide.off = false;
        assistant.guide.error = None;
    }
    let task = cx
        .background_executor()
        .spawn(async move { providers::codex_cli(&shell) });
    cx.spawn(async move |cx| {
        let codex = task.await;
        cx.update(|cx| {
            let enabled = cx.global::<Settings>().active.agent_mcp;
            let assistant = cx.global_mut::<Assistant>();
            assistant.guide.busy = assistant.registering;
            if let Some(asked) = ask
                && !enabled
                && assistant.pending.is_none()
            {
                let question = if codex.is_some() {
                    Pending::Enable
                } else {
                    Pending::InstallCodex
                };
                // Closed meanwhile: then nobody asks any more.
                let _ = asked.update(cx, |_, window, cx| show_question(question, window, cx));
            }
            populate_guide(codex, cx);
            trace_guide(cx);
            cx.refresh_windows();
        });
    })
    .detach();
    cx.refresh_windows();
}

fn update_snippets(assistant: &mut Assistant) -> Option<(String, codex::Launch, String)> {
    let port = assistant.port();
    let name = server::identity(port, false, assistant.profile.as_deref()).name;
    let token = assistant.external_token();
    let guide = &mut assistant.guide;
    guide.server = name.clone();
    guide.url = format!("http://127.0.0.1:{port}");
    let (Ok(exe), Some(token)) = (std::env::current_exe(), token) else {
        guide.snippets = super::panel::fallback_snippets(&name, &guide.url);
        return None;
    };
    let launch = codex::launch(&exe, &guide.url);
    guide.snippets = codex::snippets(&name, &launch, &token).into();
    Some((name, launch, token))
}

fn populate_guide(codex: Option<codex::Codex>, cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    assistant.guide.codex = codex.as_ref().map(|cli| cli.program.clone());
    assistant.guide.registration = None;
    let (Some(codex), Some((name, launch, token))) = (codex, update_snippets(assistant)) else {
        return;
    };
    assistant.guide.checking += 1;
    cx.spawn(async move |cx| {
        let state = cx
            .background_executor()
            .spawn(async move { codex.state(&name, &launch, Some(&token)) })
            .await;
        cx.update(|cx| {
            let guide = &mut cx.global_mut::<Assistant>().guide;
            guide.checking = guide.checking.saturating_sub(1);
            match state {
                Ok(state) => guide.registration = Some(state),
                // A registration query must not hide why the server failed to start.
                Err(error) => {
                    guide.error.get_or_insert_with(|| super::sanitize(&error));
                }
            }
            trace_guide(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

/// The user's answer to the open question. Closing it in any way is a no, which changes nothing.
pub fn answer(confirmed: bool, cx: &mut App) {
    let Some((_, pending)) = cx.global_mut::<Assistant>().pending.take() else {
        return;
    };
    if confirmed {
        match pending {
            Pending::InstallCodex => cx.open_url(codex::INSTALL_URL),
            Pending::Enable | Pending::Repair => register_external(cx),
        }
    }
    trace_guide(cx);
    cx.refresh_windows();
}

/// After the yes: saves the setting, starts the server and adds EVB's Codex entry. If one of them
/// fails, the setting goes back, and the server with it.
fn register_external(cx: &mut App) {
    let was_on = cx.global::<Settings>().active.agent_mcp;
    let assistant = cx.global_mut::<Assistant>();
    if assistant.profile.is_none() {
        return;
    }
    assistant.applied.1 = true;
    assistant.registering = true;
    assistant.guide.off = false;
    assistant.guide.busy = true;
    assistant.guide.error = None;
    Settings::set_preference(PreferenceEdit::AgentMcp(true), cx);
    let started = move |started: Option<Result<(), String>>, cx: &mut App| {
        let error = match started {
            Some(Ok(())) => return register_codex(was_on, cx),
            Some(Err(error)) => Some(error),
            None => None,
        };
        let assistant = cx.global_mut::<Assistant>();
        assistant.registering = false;
        assistant.guide.busy = false;
        if let Some(error) = error {
            assistant.guide.error = Some(error);
            if !was_on {
                put_back(cx);
            }
        } else if assistant.guide.off {
            unregister_external(None, cx);
        }
    };
    open_external(Box::new(started), cx);
}

/// What the yes began did not work.
fn put_back(cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    assistant.close_external();
    assistant.applied.1 = false;
    Settings::rollback_agent_mcp(cx);
}

fn register_codex(was_on: bool, cx: &mut App) {
    let assistant = cx.global::<Assistant>();
    let Some(token) = assistant.external_token() else {
        return;
    };
    let name = server::identity(assistant.port(), false, assistant.profile.as_deref()).name;
    let task = change_codex(true, Some(token.clone()), cx);
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            let enabled = cx.global::<Settings>().active.agent_mcp;
            let preserved = cx
                .global::<Settings>()
                .active
                .strings
                .text("settings.agentMcpEntryPreserved")
                .to_owned();
            let assistant = cx.global_mut::<Assistant>();
            assistant.registering = false;
            assistant.guide.busy = false;
            match result {
                // Switched off while Codex took the entry.
                _ if !enabled => unregister_external(Some(token), cx),
                Ok(change) => {
                    update_snippets(assistant);
                    match change {
                        Some((state, kept_custom)) => {
                            assistant.guide.registration = Some(state);
                            assistant.guide.error =
                                kept_custom.then(|| preserved.replace("{name}", &name));
                        }
                        None => assistant.guide.registration = None,
                    }
                }
                Err(error) => {
                    assistant.guide.error = Some(super::sanitize(&error));
                    if !was_on {
                        put_back(cx);
                    }
                }
            }
            trace_guide(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Switches External MCP off: the access ends and the setting is saved at once. The port and EVB's
/// Codex entry go afterwards, and an entry that stays is reported.
pub fn end_external(cx: &mut App) {
    if !cx.has_global::<Assistant>() {
        return Settings::set_preference(PreferenceEdit::AgentMcp(false), cx);
    }
    let assistant = cx.global_mut::<Assistant>();
    let token = assistant.external_token();
    assistant.close_external();
    assistant.applied.1 = false;
    assistant.pending = None;
    assistant.guide.off = true;
    assistant.guide.error = None;
    let registering = assistant.registering;
    Settings::set_preference(PreferenceEdit::AgentMcp(false), cx);
    if !registering {
        unregister_external(token, cx);
    }
    trace_guide(cx);
    cx.refresh_windows();
}

fn unregister_external(token: Option<String>, cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    if assistant.profile.is_none() {
        return;
    }
    assistant.guide.busy = true;
    let name = server::identity(assistant.port(), false, assistant.profile.as_deref()).name;
    let task = change_codex(false, token, cx);
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            let strings = &cx.global::<Settings>().active.strings;
            let left = strings.text("settings.agentMcpEntryLeft").to_owned();
            let kept = strings.text("settings.agentMcpEntryKept").to_owned();
            let guide = &mut cx.global_mut::<Assistant>().guide;
            guide.busy = false;
            match result {
                Ok(change) => {
                    let state = change.map(|(state, _)| state);
                    if state == Some(Registration::Mismatched) {
                        guide.error = Some(kept.replace("{name}", &name));
                    }
                    guide.registration = state;
                }
                Err(error) => {
                    guide.error = Some(left.replace("{error}", &super::sanitize(&error)));
                }
            }
            trace_guide(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Adds or removes EVB's entry in Codex's settings. `None`: there is no Codex.
fn change_codex(
    add: bool,
    token: Option<String>,
    cx: &mut App,
) -> gpui::Task<Result<Option<(Registration, bool)>, String>> {
    let assistant = cx.global::<Assistant>();
    let profile = assistant.profile.clone();
    let configured = assistant.var("EVB_MCP_TOKEN");
    let port = assistant.port();
    let url = format!("http://127.0.0.1:{port}");
    let name = server::identity(port, false, assistant.profile.as_deref()).name;
    let shell = assistant.shell.clone();
    let launch = std::env::current_exe()
        .map(|exe| codex::launch(&exe, &url))
        .map_err(|e| e.to_string());
    cx.background_executor().spawn(async move {
        let launch = launch?;
        let Some(codex) = providers::codex_cli(&shell) else {
            return Ok(None);
        };
        let Some(token) = token.or_else(|| super::token::existing(profile.as_deref()?, configured))
        else {
            return codex.state(&name, &launch, None).map(|s| Some((s, false)));
        };
        if add {
            codex.register(&name, &launch, &token).map(|outcome| {
                Some(match outcome {
                    codex::RegisterOutcome::Configured => (Registration::Configured, false),
                    codex::RegisterOutcome::KeptCustom => (Registration::Mismatched, true),
                })
            })
        } else {
            codex
                .unregister(&name, &launch, &token)
                .map(|s| Some((s, false)))
        }
    })
}

/// Re-registers EVB's entry after the user confirms (Repair).
pub fn repair(window: &mut Window, cx: &mut App) {
    show_question(Pending::Repair, window, cx);
}

/// Kills every provider and closes both servers; never waits on a provider.
pub fn shutdown(cx: &mut App) {
    if !cx.has_global::<Assistant>() {
        return;
    }
    let assistant = cx.global_mut::<Assistant>();
    if let Some(mut chats) = assistant.chats.take() {
        chats.shutdown();
    }
    assistant.probing.end();
    assistant.close_external();
    assistant.embedded.lock().unwrap().take();
}

/// The lanes' view of the conversations, on the workspace trace of Next
/// builds only: keys, roles and a digest of each message, never its text.
pub fn trace(cx: &App) {
    use sha2::{Digest, Sha256};
    if !cx.has_global::<crate::workspace::session::Session>()
        || !crate::workspace::session::logging(cx)
    {
        return;
    }
    let conversations: Vec<serde_json::Value> = cx
        .global::<Assistant>()
        .chats
        .iter()
        .flat_map(|chats| chats.conversations.iter())
        .map(|(key, c)| {
            let messages: Vec<serde_json::Value> = c
                .messages
                .iter()
                .map(|m| {
                    let digest: String = Sha256::digest(m.text.as_bytes())[..8].iter().map(|b| format!("{b:02x}")).collect();
                    serde_json::json!({"role": format!("{:?}", m.role), "sha": digest, "images": m.images.len()})
                })
                .collect();
            serde_json::json!({"instance": key.instance, "tab": key.owner.tab, "document": key.owner.document,
                "status": format!("{:?}", c.status).split('(').next().unwrap_or_default(), "messages": messages,
                "queued": c.queued().iter().map(|t| { let d: String = Sha256::digest(t.as_bytes())[..8].iter().map(|b| format!("{b:02x}")).collect(); d }).collect::<Vec<_>>()})
        })
        .collect();
    let assistant = cx.global::<Assistant>();
    let catalogs: serde_json::Map<String, serde_json::Value> = assistant
        .catalogs
        .iter()
        .map(|(id, c)| {
            let value = match c {
                Catalog::Checking => serde_json::json!("checking"),
                Catalog::Blocked(_) | Catalog::Failed(_) => serde_json::json!("failed"),
                Catalog::Ready(models) => {
                    serde_json::json!(models.iter().map(|m| &m.id).collect::<Vec<_>>())
                }
            };
            (id.clone(), value)
        })
        .collect();
    let choices: serde_json::Map<String, serde_json::Value> = assistant
        .choices
        .iter()
        .map(|(id, c)| {
            (
                id.clone(),
                serde_json::json!({"model": c.model, "effort": c.effort, "fast": c.fast}),
            )
        })
        .collect();
    let composers: Vec<serde_json::Value> = assistant
        .panels
        .iter()
        .map(|(owner, p)| serde_json::json!({"tab": owner.tab, "images": p.images.iter().map(|i| &i.attachment.name).collect::<Vec<_>>(),
            "error": p.error.is_some(), "picker": p.popover.read(cx).is_open()}))
        .collect();
    crate::workspace::session::log(
        serde_json::json!({"event": "assistant", "conversations": conversations, "catalogs": catalogs,
            "choices": choices, "composers": composers, "selected": assistant.selected}),
        cx,
    );
}

impl DocumentTab {
    pub(crate) fn of(tab: String, viewer: &crate::viewport::Viewer, cx: &App) -> Self {
        Self {
            tab,
            document: viewer.owner().map(|s| s.read(cx).key),
        }
    }
}

/// Schedules retirement of assistant state whose tab or document closed or changed,
/// avoiding an unconditional idle polling loop.
pub(crate) fn schedule_retire_documents(cx: &mut App) {
    let Some(assistant) = cx.try_global::<Assistant>() else {
        return;
    };
    if assistant.panels.is_empty()
        && assistant.tab_choices.is_empty()
        && assistant
            .chats
            .as_ref()
            .is_none_or(|c| c.conversations.is_empty())
    {
        return;
    }
    cx.defer(retire_documents);
}

fn retire_documents(cx: &mut App) {
    let assistant = cx.global::<Assistant>();
    if assistant.panels.is_empty()
        && assistant.tab_choices.is_empty()
        && assistant
            .chats
            .as_ref()
            .is_none_or(|c| c.conversations.is_empty())
    {
        return;
    }
    // A tab can temporarily exist in two windows during a move. Keep its state
    // until neither window owns the document. A new view of the same file gets
    // its own tab ID, even if it still shares the underlying document.
    let mut live = HashSet::new();
    for handle in crate::workspace::session::workspaces(cx) {
        if let Ok(workspace) = handle.read(cx) {
            for (tab, viewer) in workspace.owned_tabs() {
                live.insert(DocumentTab::of(tab.clone(), viewer.read(cx), cx));
            }
        }
    }
    let assistant = cx.global_mut::<Assistant>();
    // When a document opens inside an empty tab, what was typed to the assistant there goes
    // with it before the empty tab's entry retires.
    for owner in &live {
        if owner.document.is_none() || assistant.panels.contains_key(owner) {
            continue;
        }
        let empty = DocumentTab {
            tab: owner.tab.clone(),
            document: None,
        };
        if !live.contains(&empty)
            && let Some(panel) = assistant.panels.remove(&empty)
        {
            assistant.panels.insert(owner.clone(), panel);
        }
    }
    assistant.panels.retain(|owner, _| live.contains(owner));
    assistant
        .tab_choices
        .retain(|(owner, _), _| live.contains(owner));
    if let Some(chats) = assistant.chats.as_mut() {
        let before = chats.conversations.len();
        chats.retain_documents(&|owner| live.contains(owner));
        if chats.conversations.len() != before {
            trace(cx);
            cx.refresh_windows();
        }
    }
}

/// The finished chats of one tab, for the checkpoint an update restart comes back from.
pub(crate) fn kept_chats(owner: &DocumentTab, cx: &App) -> Option<Vec<Kept>> {
    let assistant = cx.try_global::<Assistant>()?;
    let mut kept = assistant.chats.as_ref()?.kept(owner);
    let shown = selected_for(owner, cx);
    for chat in &mut kept {
        let choice = (owner.clone(), chat.instance.clone());
        chat.choice = assistant.tab_choices.get(&choice).cloned();
        chat.shown = shown.as_ref() == Some(&chat.instance);
    }
    (!kept.is_empty()).then_some(kept)
}

pub(crate) fn restore_chats(owner: &DocumentTab, kept: Vec<Kept>, cx: &mut App) {
    if !cx.has_global::<Assistant>() || chats(cx).is_none() {
        return;
    }
    super::panel::ensure(owner, cx);
    let assistant = cx.global_mut::<Assistant>();
    for mut chat in kept {
        let instance = chat.instance.clone();
        if let Some(choice) = chat.choice.take() {
            let tab = (owner.clone(), instance.clone());
            assistant.tab_choices.insert(tab, choice);
        }
        if chat.shown
            && let Some(panel) = assistant.panels.get_mut(owner)
        {
            panel.instance = Some(instance);
        }
        if let Some(chats) = &mut assistant.chats {
            chats.restore(owner.clone(), chat);
        }
    }
}

pub fn working(tab: &str, reader: &crate::viewport::Viewer, cx: &App) -> bool {
    let Some(chats) = cx.try_global::<Assistant>().and_then(|a| a.chats.as_ref()) else {
        return false;
    };
    let document = reader.owner().map(|s| s.read(cx).key);
    chats
        .conversations
        .iter()
        .any(|(key, chat)| key.owner.tab == tab && key.owner.document == document && chat.busy())
}

fn store(profile: &std::path::Path) -> secrets::Store {
    #[cfg(test)]
    let credentials = Box::new(secrets::Absent);
    #[cfg(not(test))]
    let credentials = secrets::system();
    secrets::Store::open(profile, credentials)
}

/// The provider instance one tab talks to.
pub fn selected_for(owner: &DocumentTab, cx: &App) -> Option<String> {
    let assistant = cx.global::<Assistant>();
    let default = assistant.default_instance();
    match assistant.panels.get(owner) {
        Some(panel) => panel.talks_to(default.as_deref()).map(str::to_owned),
        None => default,
    }
}

/// Chooses one tab's instance; other open tabs keep the one they showed,
/// while tabs still awaiting an initial choice take the new selection unless
/// they already have their own unbound pending question.
pub fn select_instance(owner: &DocumentTab, id: String, cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    let prior = assistant.default_instance();
    assistant.selected = Some(id.clone());
    assistant.choose_again = false;
    assistant.selected_confirmed = true;
    persist_preferences(assistant);
    for (tab, panel) in &mut assistant.panels {
        if tab == owner {
            panel.instance = Some(id.clone());
            panel.copied = None;
            panel.choose_again = false;
            panel.pending_send = None;
            panel.checking_requested = false;
            panel.focus_chooser = false;
        } else if panel.instance.is_none()
            && !panel.choose_again
            && !panel
                .pending_send
                .as_ref()
                .is_some_and(|p| p.instance.is_none())
        {
            if prior.is_none() {
                panel.focus_chooser = false;
            } else {
                panel.instance = prior.clone();
            }
        }
    }
    refresh_secrets(&id, cx);
}

/// Work for the credential service. It can wait for a password or hang, so it never runs on the UI
/// thread; one at a time and in order, so a read sees every earlier write.
enum KeyringJob {
    /// The secret fields of an instance, as it is when the read starts.
    Read(String),
    Run(KeyringTurn),
}

/// Runs on the UI thread when the turn of a change comes. What it was asked for can be out of date by
/// then, so this decides whether anything reaches the credential service.
type KeyringTurn = Box<dyn FnOnce(&mut App) -> Option<KeyringWork>>;

type KeyringWork = Box<dyn FnOnce(&secrets::Store) -> Landing + Send>;

/// What the UI thread does with the answer.
type Landing = Box<dyn FnOnce(&mut App) + Send>;

fn start_keyring(mut jobs: mpsc::UnboundedReceiver<KeyringJob>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Some(job) = jobs.next().await {
            let Some((store, work)) = cx.update(|cx| keyring_work(job, cx)) else {
                continue;
            };
            let land = cx
                .background_executor()
                .spawn(async move { work(&store) })
                .await;
            cx.update(|cx| land(cx));
        }
    })
    .detach();
}

fn keyring_work(job: KeyringJob, cx: &mut App) -> Option<(secrets::Store, KeyringWork)> {
    let assistant = cx.global_mut::<Assistant>();
    let profile = assistant.profile.clone()?;
    #[cfg(not(test))]
    let store = store(&profile);
    #[cfg(test)]
    let store = match &assistant.test_keyring {
        Some(memory) => secrets::Store::open(&profile, Box::new(memory.clone())),
        None => store(&profile),
    };
    let work: KeyringWork = match job {
        KeyringJob::Run(turn) => turn(cx)?,
        KeyringJob::Read(id) => {
            assistant.reading.remove(&id);
            let instance = assistant.instance(&id)?.clone();
            Box::new(move |store: &secrets::Store| read_secrets(store, instance))
        }
    };
    Some((store, work))
}

fn read_secrets(store: &secrets::Store, instance: Instance) -> Landing {
    let variables: Vec<_> = instance
        .environment
        .iter()
        .filter(|e| e.secret)
        .map(|e| {
            let field = providers::store::env_field(&e.name);
            (
                e.name.clone(),
                store.get(&instance.id, &field, e.legacy_blob),
            )
        })
        .collect();
    let arguments = instance.launch_args_secret.then(|| {
        store.get(
            &instance.id,
            providers::store::LAUNCH_ARGS,
            instance.launch_args_blob,
        )
    });
    Box::new(move |cx| {
        let assistant = cx.global_mut::<Assistant>();
        assistant.secrets.insert(instance.id.clone(), variables);
        if let Some(arguments) = arguments {
            assistant.launch_args.insert(instance.id.clone(), arguments);
        }
        assistant.forget_dropped(&instance.id);
        cx.refresh_windows();
    })
}

/// Reads one instance's secret fields from the credential service again. What was read before stays
/// until the answer, and a field without an entry is not read yet.
pub fn refresh_secrets(instance: &str, cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    if assistant.profile.is_none() {
        return;
    }
    if assistant.forget_dropped(instance) && assistant.reading.insert(instance.to_owned()) {
        let _ = assistant
            .keyring
            .unbounded_send(KeyringJob::Read(instance.to_owned()));
    }
}

/// The answer to a change that waits for the credential service.
pub type Saved = oneshot::Receiver<Result<(), Refused>>;

fn answered(result: Result<(), Refused>) -> Saved {
    let (tell, told) = oneshot::channel();
    let _ = tell.send(result);
    told
}

fn queue(turn: impl FnOnce(&mut App) -> Option<KeyringWork> + 'static, cx: &App) {
    let _ = cx
        .global::<Assistant>()
        .keyring
        .unbounded_send(KeyringJob::Run(Box::new(turn)));
}

/// The state of `Assistant::taken` that a save of these values depends on.
fn taken(id: &str, values: &Values, cx: &App) -> Vec<Option<u64>> {
    let taken = &cx.global::<Assistant>().taken;
    let fields = values.iter().map(|(field, _)| Some(field.clone()));
    std::iter::once(None)
        .chain(fields)
        .map(|field| taken.get(&(id.to_owned(), field)).copied())
        .collect()
}

fn take(id: &str, field: Option<&String>, cx: &mut App) {
    let key = (id.to_owned(), field.cloned());
    *cx.global_mut::<Assistant>().taken.entry(key).or_default() += 1;
}

/// Removes values the file does not name any more. A value the service keeps cannot be used, but the
/// user has to know about it.
fn clean_up(
    remove: impl FnOnce(&secrets::Store) -> Result<(), Refused> + Send + 'static,
    cx: &App,
) {
    let work: KeyringWork = Box::new(move |store| {
        let result = remove(store);
        Box::new(move |cx| {
            if result.is_err() {
                cx.global_mut::<Assistant>().unremoved += 1;
                cx.refresh_windows();
            }
        })
    });
    queue(move |_| Some(work), cx);
}

/// Stores a value for a secret variable: explicit reauthorization. As with
/// any change of what it was started with, the instance's processes stop.
pub fn store_secret(instance: &str, name: &str, value: &str, cx: &mut App) -> Saved {
    let values = vec![(providers::store::env_field(name), value.to_owned())];
    store_values(instance, values, |_| {}, cx)
}

/// Deletes the value of a secret variable: it stays revoked until a new one
/// is stored.
pub fn revoke_secret(instance: &str, name: &str, cx: &mut App) -> Saved {
    let (id, field) = (instance.to_owned(), providers::store::env_field(name));
    if let Some(profile) = cx.global::<Assistant>().profile.clone() {
        take(&id, Some(&field), cx);
        let fields = std::slice::from_ref(&field);
        let retired = providers::store::references(&profile).retire_fields(&id, fields);
        if let Err(failure) = retired {
            return answered(Err(failure.into()));
        }
    }
    let (tell, told) = oneshot::channel();
    let work: KeyringWork = Box::new(move |store| {
        let result = store.revoke(&id, &field).map_err(Refused::from);
        Box::new(move |cx| {
            let _ = tell.send(saved(&id, true, result, cx));
        })
    });
    queue(move |_| Some(work), cx);
    told
}

/// Changes one instance in Next's own `providers.json`, at once. New values of its secret fields go
/// through `store_values`.
pub fn edit_instance(
    id: &str,
    change: impl FnOnce(&mut Instance),
    cx: &mut App,
) -> Result<(), Refused> {
    let Some(profile) = cx.global::<Assistant>().profile.clone() else {
        return Ok(());
    };
    let (restart, result) = put_edit(&profile, id, change, cx);
    saved(id, restart, result, cx)
}

/// Whether the instance now starts differently, and the outcome.
fn put_edit(
    profile: &std::path::Path,
    id: &str,
    change: impl FnOnce(&mut Instance),
    cx: &mut App,
) -> (bool, Result<(), Refused>) {
    match providers::store::put_edit(profile, id, change) {
        Ok((before, after)) => {
            let dropped = providers::store::dropped_fields(&before, &after);
            if !dropped.is_empty() {
                for field in &dropped {
                    take(id, Some(field), cx);
                }
                let id = id.to_owned();
                clean_up(
                    move |store| providers::store::revoke_fields(store, &id, &dropped),
                    cx,
                );
            }
            (!before.starts_like(&after), Ok(()))
        }
        Err(refused) => (false, Err(refused)),
    }
}

/// Stores new `values` of an instance's secret fields, then makes `change` in the file. `change` runs
/// on the instance as the file has it by then, and before to be checked. Refused if the values of the
/// instance or of these fields were taken away meanwhile, so that Reset is not undone.
pub fn store_values(
    id: &str,
    values: Values,
    change: impl Fn(&mut Instance) + Send + 'static,
    cx: &mut App,
) -> Saved {
    let Some(profile) = cx.global::<Assistant>().profile.clone() else {
        return answered(Ok(()));
    };
    if let Err(refused) = providers::store::check_edit(&profile, id, &change) {
        return answered(saved(id, false, Err(refused), cx));
    }
    let id = id.to_owned();
    let asked = taken(&id, &values, cx);
    let (tell, told) = oneshot::channel();
    queue(
        move |cx| {
            let current = if taken(&id, &values, cx) == asked {
                providers::store::check_edit(&profile, &id, &change)
            } else {
                Err(providers::store::unknown(&id))
            };
            if let Err(refused) = current {
                let _ = tell.send(saved(&id, false, Err(refused), cx));
                return None;
            }
            Some(Box::new(move |store| {
                let stored = providers::store::set_values(store, &id, &values);
                Box::new(move |cx| {
                    // What took the values away has also queued their removal.
                    let result = if taken(&id, &values, cx) == asked {
                        stored.and_then(|()| put_edit(&profile, &id, change, cx).1)
                    } else {
                        Err(providers::store::unknown(&id))
                    };
                    let _ = tell.send(saved(&id, result.is_ok(), result, cx));
                })
            }))
        },
        cx,
    );
    told
}

/// Adds an instance.
pub fn add_instance(instance: Instance, values: Values, cx: &mut App) -> Saved {
    let Some(profile) = cx.global::<Assistant>().profile.clone() else {
        return answered(Ok(()));
    };
    if let Err(refused) = providers::store::check_add(&profile, instance.clone()) {
        return answered(saved(&instance.id, false, Err(refused), cx));
    }
    let (tell, told) = oneshot::channel();
    queue(
        move |cx| {
            // Another window can have added the id by now, and its values stay.
            if let Err(refused) = providers::store::check_add(&profile, instance.clone()) {
                let _ = tell.send(saved(&instance.id, false, Err(refused), cx));
                return None;
            }
            Some(Box::new(move |store| {
                // An id used before starts without the values of its last owner.
                let stored = store
                    .forget(&instance.id)
                    .map_err(Refused::from)
                    .and_then(|()| providers::store::set_values(store, &instance.id, &values));
                Box::new(move |cx| {
                    let id = instance.id.clone();
                    let result =
                        stored.and_then(|()| providers::store::put_add(&profile, instance));
                    let _ = tell.send(saved(&id, result.is_ok(), result, cx));
                })
            }))
        },
        cx,
    );
    told
}

/// Deletes an instance with its secrets, or resets a default slot. By the answer no value of it can be
/// used any more; the credential service deletes them afterwards.
pub fn remove_instance(id: &str, cx: &mut App) -> Result<(), Refused> {
    let Some(profile) = cx.global::<Assistant>().profile.clone() else {
        return Ok(());
    };
    let result = providers::store::put_remove(&profile, id);
    if result.is_ok() {
        take(id, None, cx);
        cx.global_mut::<Assistant>()
            .forget_choice(|used| used == id);
        let id = id.to_owned();
        clean_up(move |store| store.forget(&id).map_err(Refused::from), cx);
    }
    saved(id, true, result, cx)
}

/// Follows the file after an edit (`syncInstances`): an instance that would
/// start differently, or is gone, stops its processes and running turns, and
/// its models are read again.
fn saved(
    id: &str,
    restart: bool,
    result: Result<(), Refused>,
    cx: &mut App,
) -> Result<(), Refused> {
    load_instances(cx);
    refresh_secrets(id, cx);
    let assistant = cx.global_mut::<Assistant>();
    let instance = assistant.instance(id).cloned();
    if restart {
        assistant.catalogs.remove(id);
        assistant.probes.remove(id);
        assistant.statuses.remove(id);
        let default = assistant.default_instance();
        for panel in assistant.panels.values_mut() {
            if panel.talks_to(default.as_deref()) == Some(id) {
                panel.checking_requested = false;
            }
            if panel
                .pending_send
                .as_ref()
                .is_some_and(|p| p.instance.as_deref() == Some(id))
            {
                panel.pending_send = None;
            }
        }
        if let Some(chats) = assistant.chats.as_mut() {
            chats.retire_instance(id, instance.is_none());
        }
        if assistant.applied.0
            && let Some(instance) = instance.filter(|i| i.enabled)
        {
            probe(&instance, false, cx);
        }
        trace(cx);
    }
    cx.refresh_windows();
    result
}

/// The provider instances, read from `providers.json` once per panel use.
pub fn load_instances(cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    let Some(profile) = assistant.profile.clone() else {
        return;
    };
    match providers::load_resolved(&profile) {
        Ok((instances, remapped)) => {
            // A remapped ID always also names its driver's own default slot.
            if !assistant.selected_confirmed
                && let Some(sel) = assistant.selected.clone()
                && remapped.iter().any(|(old, _)| old == &sel)
            {
                assistant.forget_choice(|used| used == sel);
            }
            // Also one that left the file in another way.
            assistant.forget_choice(|used| !instances.iter().any(|i| i.id == used));
            assistant.instances = Some(instances);
            assistant.instances_error = None;
            let used: HashSet<String> = assistant
                .panels
                .values()
                .filter_map(|p| p.instance.clone())
                .chain(assistant.default_instance())
                .collect();
            if !std::mem::replace(&mut assistant.swept, true) {
                let work: KeyringWork = Box::new(|store| {
                    store.delete_retired();
                    Box::new(|_| {})
                });
                queue(move |_| Some(work), cx);
            }
            for id in used {
                refresh_secrets(&id, cx);
            }
        }
        Err(why) => {
            assistant.instances = Some(Vec::new());
            assistant.instances_error = Some(why);
        }
    }
}

/// Reloads providers and clears stale failure/sign-out caches on panel open or return from Settings.
pub fn recheck_on_return(cx: &mut App) {
    if !enabled(cx) {
        return;
    }
    load_instances(cx);
    let a = cx.global_mut::<Assistant>();
    let stale: Vec<String> = a
        .instances
        .iter()
        .flatten()
        .filter(|i| {
            i.enabled
                && (a
                    .catalogs
                    .get(&i.id)
                    .is_some_and(|c| c.is_failed() && !c.is_missing())
                    || a.statuses
                        .get(&i.id)
                        .is_some_and(|s| s.auth == Auth::SignedOut))
        })
        .map(|i| i.id.clone())
        .collect();
    for id in stale {
        a.catalogs.remove(&id);
        a.statuses.remove(&id);
    }
    #[cfg(not(test))]
    probe_enabled(cx);
    cx.refresh_windows();
}

/// Relocates the live window owning `owner` immediately before dispatch,
/// without replacing the content guard captured at submission.
pub(super) fn live_window(owner: &DocumentTab, fallback: u64, cx: &App) -> Option<u64> {
    let workspaces = crate::workspace::session::workspaces(cx);
    if workspaces.is_empty() {
        return cx
            .windows()
            .iter()
            .any(|w| w.window_id().as_u64() == fallback)
            .then_some(fallback);
    }
    let mut borrowed = false;
    for handle in workspaces {
        let wid = handle.window_id().as_u64();
        let Ok(ws) = handle.read(cx) else {
            borrowed |= fallback == wid;
            continue;
        };
        for (tab, _, _, viewer) in ws.agent_tabs().1 {
            let s = viewer.read(cx).agent_tab(cx);
            if *tab == owner.tab && s.instance == owner.document {
                return s.path.is_some().then_some(wid);
            }
        }
    }
    borrowed.then_some(fallback)
}

/// The instance's models: what it reported, its custom models, less hidden ones.
pub fn catalog(instance: &Instance, cx: &App) -> Vec<Model> {
    let reported = match cx.global::<Assistant>().catalogs.get(&instance.id) {
        Some(Catalog::Ready(models)) => models.clone(),
        _ => Vec::new(),
    };
    models::merge(reported, &instance.custom_models, &instance.hidden_models)
}

/// The active model/effort/speed choice for one tab and provider instance (§7 C9, W38).
pub fn choice_for(owner: &DocumentTab, instance_id: &str, cx: &App) -> Choice {
    let assistant = cx.global::<Assistant>();
    assistant
        .tab_choices
        .get(&(owner.clone(), instance_id.to_owned()))
        .or_else(|| assistant.choices.get(instance_id))
        .cloned()
        .unwrap_or_default()
}

/// What the tab's next turn passes to its provider.
pub fn settings_for(owner: &DocumentTab, instance: &Instance, cx: &App) -> models::Settings {
    let choice = choice_for(owner, &instance.id, cx);
    match cx.global::<Assistant>().catalogs.get(&instance.id) {
        Some(Catalog::Ready(_)) => models::resolve(&catalog(instance, cx), &choice),
        _ => models::unresolved(instance.driver, &choice),
    }
}

/// Updates one tab's model/effort/speed choice without altering other open tabs (§7 C9),
/// and persists the latest choice as the default for new tabs and future launches (W38).
pub fn update_choice(
    owner: &DocumentTab,
    instance_id: &str,
    cx: &mut App,
    change: impl FnOnce(&mut Choice),
) {
    let assistant = cx.global_mut::<Assistant>();
    let prior_default = assistant
        .choices
        .get(instance_id)
        .cloned()
        .unwrap_or_default();
    // Freeze the prior default on every other open tab before updating the persisted default.
    let other_tabs: Vec<DocumentTab> = assistant
        .panels
        .keys()
        .filter(|tab| *tab != owner)
        .cloned()
        .collect();
    for other in other_tabs {
        assistant
            .tab_choices
            .entry((other, instance_id.to_owned()))
            .or_insert_with(|| prior_default.clone());
    }
    let entry = assistant
        .tab_choices
        .entry((owner.clone(), instance_id.to_owned()))
        .or_insert_with(|| prior_default.clone());
    change(entry);
    let updated = entry.clone();
    assistant.choices.insert(instance_id.to_owned(), updated);
    if let Some(panel) = assistant.panels.get_mut(owner) {
        panel.pending_send = None;
    }
    persist_preferences(assistant);
    trace(cx);
    cx.refresh_windows();
}

pub fn is_favorite(instance_id: &str, model_id: &str, cx: &App) -> bool {
    models::Preferences::is_favorite(&cx.global::<Assistant>().favorites, instance_id, model_id)
}

pub fn toggle_favorite(instance_id: &str, model_id: &str, cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    models::Preferences::toggle_favorite(&mut assistant.favorites, instance_id, model_id);
    persist_preferences(assistant);
    trace(cx);
    cx.refresh_windows();
}

fn persist_preferences(assistant: &mut Assistant) {
    if !assistant.preferences_writable {
        return;
    }
    let Some(profile) = assistant.profile.as_deref() else {
        return;
    };
    let mut prefs = models::Preferences::default();
    prefs.selected = assistant.selected.clone();
    prefs.choose_again = assistant.choose_again;
    prefs.selected_confirmed = assistant.selected_confirmed;
    prefs.choices = assistant.choices.clone();
    prefs.favorites = assistant.favorites.clone();
    match prefs.save(profile) {
        Ok(()) => assistant.preferences_save_failed = false,
        Err(error) => {
            assistant.preferences_save_failed = true;
            stderr_line!("evb-viewer-next: cannot save assistant preferences: {error}");
        }
    }
}

/// Explicit retries show Checking immediately, even when joining automatic discovery.
pub fn probe(instance: &Instance, refresh: bool, cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    let Some(profile) = assistant.profile.clone() else {
        return;
    };
    let catalog = assistant.catalogs.get(&instance.id);
    if !refresh && matches!(catalog, Some(Catalog::Ready(_))) {
        return;
    }
    if refresh || !catalog.is_some_and(Catalog::is_missing) {
        assistant
            .catalogs
            .insert(instance.id.clone(), Catalog::Checking);
    }
    let joining = assistant
        .probes
        .get(&instance.id)
        .is_some_and(|running| running.starts_like(instance));
    sync_checking_delay(cx);
    if joining {
        return;
    }
    let assistant = cx.global_mut::<Assistant>();
    let instance = Arc::new(instance.clone());
    assistant
        .probes
        .insert(instance.id.clone(), instance.clone());
    let shell = assistant.shell.clone();
    let jobs = assistant.jobs.clone();
    let children = assistant.probing.clone();
    crate::worker::run("evb-assistant-probe", move |refused| {
        let cwd = profile.join("assistant").join("cwd");
        let mut status = Status {
            version: None,
            auth: Auth::Unknown,
            email: None,
            program: None,
            home: None,
            checked: Instant::now(),
        };
        let driver = instance.driver;
        let catalog = match refused {
            Some(error) => Catalog::Failed(super::sanitize(&error.to_string())),
            None => {
                let _ = std::fs::create_dir_all(&cwd);
                match providers::prepare(&instance, &store(&profile), &shell, &cwd) {
                    Err(blocked) => Catalog::Blocked(blocked),
                    Ok(launch) => {
                        status.program = Some(launch.program.clone());
                        status.version = account::version(driver, &launch, &cwd, &children);
                        status.home = account::home(&instance, &launch);
                        let diagnostics = launch.diagnostics.clone();
                        match providers::probe(driver, launch, &cwd, &children) {
                            Ok(report) => {
                                status.email = report.email;
                                status.auth = report.auth;
                                Catalog::Ready(report.models)
                            }
                            Err(error) => {
                                if account::is_signed_out(driver, &error) {
                                    status.auth = Auth::SignedOut;
                                }
                                let detail = diagnostics.filter(&error);
                                if detail.is_empty() {
                                    Catalog::Blocked(providers::Blocked::Refused(
                                        "dialogs.agentAssistant.providerFailureFallback",
                                    ))
                                } else {
                                    Catalog::Failed(detail)
                                }
                            }
                        }
                    }
                }
            }
        };
        if children.ended() {
            return;
        }
        status.checked = Instant::now();
        let _ = jobs.unbounded_send(Box::new(move |cx: &mut App| {
            let assistant = cx.global::<Assistant>();
            if !assistant
                .probes
                .get(&instance.id)
                .is_some_and(|run| Arc::ptr_eq(run, &instance))
            {
                return;
            }
            finish_probe(&instance.id, status, catalog, cx);
        }));
    });
    trace(cx);
}

pub(crate) fn finish_probe(id: &str, status: Status, catalog: Catalog, cx: &mut App) {
    let failed = catalog.is_failed() || status.auth == Auth::SignedOut;
    let pending: Vec<(DocumentTab, PendingSend)> = {
        let assistant = cx.global_mut::<Assistant>();
        assistant.probes.remove(id);
        assistant.statuses.insert(id.to_owned(), status);
        assistant.catalogs.insert(id.to_owned(), catalog);
        let default = assistant.default_instance();
        let mut waiting = Vec::new();
        for (owner, panel) in &mut assistant.panels {
            if panel.talks_to(default.as_deref()) == Some(id) {
                if !failed {
                    panel.dismissed_banner = None;
                }
                if panel.checking_requested {
                    panel.checking_requested = false;
                    if failed {
                        panel.dismissed_banner = None;
                    }
                }
            }
            if panel
                .pending_send
                .as_ref()
                .is_some_and(|p| p.instance.as_deref() == Some(id))
            {
                if failed {
                    panel.dismissed_banner = None;
                }
                if let Some(item) = panel.pending_send.take() {
                    waiting.push((owner.clone(), item));
                }
            }
        }
        waiting
    };
    for (owner, item) in pending {
        super::panel::complete_pending_send(owner, item, cx);
    }
    trace(cx);
    cx.refresh_windows();
}

/// Probes every enabled provider instance whose catalog is not yet ready or checking.
pub fn probe_enabled(cx: &mut App) {
    let enabled: Vec<Instance> = cx
        .global::<Assistant>()
        .instances
        .as_ref()
        .map(|all| all.iter().filter(|i| i.enabled).cloned().collect())
        .unwrap_or_default();
    for instance in enabled {
        probe(&instance, false, cx);
    }
}

fn environment(assistant: &Assistant, profile: PathBuf) -> Arc<Environment> {
    let cwd = profile.join("assistant").join("cwd");
    let _ = std::fs::create_dir_all(&cwd);
    let scopes = assistant.scopes.clone();
    let bridge = assistant.bridge.clone();
    let embedded = assistant.embedded.clone();
    let server_profile = profile.clone();
    Arc::new(Environment {
        secrets: secrets::Store::open(&profile, secrets::system()),
        profile: Some(profile),
        cwd,
        shell: assistant.shell.clone(),
        server_url: Box::new(move || {
            let mut slot = embedded.lock().unwrap();
            if slot.is_none() {
                *slot = Some(
                    server::start_embedded(scopes.clone(), bridge.clone(), Some(&server_profile))
                        .map_err(|e| e.to_string())?,
                );
            }
            Ok(slot.as_ref().expect("started").url())
        }),
    })
}

#[cfg(test)]
pub(super) fn disconnect_provider_events(cx: &mut App) {
    // A real provider worker cannot wake GPUI's single-threaded test scheduler.
    cx.global_mut::<Assistant>().events = mpsc::unbounded().0;
}

/// The conversations, created on the first message.
pub fn chats(cx: &mut App) -> Option<&mut Chats> {
    let assistant = cx.global_mut::<Assistant>();
    if !assistant.applied.0 {
        return None;
    }
    if assistant.chats.is_none() {
        let profile = assistant.profile.clone()?;
        let environment = environment(assistant, profile);
        assistant.chats = Some(Chats::new(
            assistant.scopes.clone(),
            environment,
            assistant.events.clone(),
        ));
    }
    assistant.chats.as_mut()
}

fn schedule_usage(cx: &mut App) {
    let assistant = cx.global::<Assistant>();
    if assistant.profile.is_none() || !usage::Runtime::current(assistant.automation).allowed() {
        return;
    }
    let started = Instant::now();
    cx.spawn(async move |cx| {
        let mut last = None;
        loop {
            let wait = usage::next_wait(started.elapsed(), last);
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            if !usage::due(started.elapsed(), last) {
                continue;
            }
            last = Some(started.elapsed());
            let (state, consent) = cx.update(|cx| {
                let settings = cx.global::<Settings>();
                (
                    usage::State::from_settings(settings.raw()),
                    settings.usage_consent(),
                )
            });
            let automation = cx.update(|cx| cx.global::<Assistant>().automation);
            let endpoint = std::env::var("EVB_USAGE_PING_ENDPOINT")
                .ok()
                .filter(|e| !e.trim().is_empty())
                .unwrap_or_else(|| usage::DEFAULT_ENDPOINT.into());
            let website = std::env::var("EVB_USAGE_PING_WEBSITE_ID")
                .ok()
                .filter(|e| !e.trim().is_empty())
                .unwrap_or_else(|| usage::DESKTOP_WEBSITE_ID.into());
            let sent = cx
                .background_executor()
                .spawn(async move {
                    usage::attempt(
                        &usage::Runtime::current(automation),
                        &state,
                        std::time::SystemTime::now(),
                        &endpoint,
                        &website,
                        &usage::Count::this_build(),
                        &usage::WhileAllowed(consent, usage::Https),
                    )
                })
                .await;
            if let Some(periods) = sent {
                cx.update(|cx| Settings::record_usage(periods, cx));
            }
        }
    })
    .detach();
}

/// Synchronizes the shared 300 ms loading delay across assistant catalog probes
/// and MCP setup checks so fast local checks never flash a spinner.
pub(crate) fn sync_checking_delay(cx: &mut App) {
    if !cx.has_global::<Assistant>() {
        return;
    }
    let (active, needs_sync) = {
        let assistant = cx.global::<Assistant>();
        let active = assistant
            .catalogs
            .values()
            .any(|c| matches!(c, Catalog::Checking))
            || assistant.guide.busy
            || assistant.guide.checking > 0;
        (active, assistant.checking_delay.needs_sync(active))
    };
    if !needs_sync {
        return;
    }
    let mut delay = std::mem::take(&mut cx.global_mut::<Assistant>().checking_delay);
    delay.active_windows(active, cx);
    cx.global_mut::<Assistant>().checking_delay = delay;
}

/// True only once an assistant/MCP check has lasted at least `LOADING_REVEAL_DELAY` (300 ms).
pub(crate) fn checking_indicator_shown(cx: &App) -> bool {
    cx.try_global::<Assistant>()
        .is_some_and(|assistant| assistant.checking_delay.is_shown())
}

/// The mark of a running check: still until it has lasted long enough to spin.
pub(crate) fn checking_icon(cx: &App) -> &'static str {
    if checking_indicator_shown(cx) {
        "ph:circle-notch"
    } else {
        "ph:dots-three"
    }
}

#[cfg(test)]
mod tests;
