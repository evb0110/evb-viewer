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
    chat::{Chats, DocumentTab, Environment, Tagged},
    codex_registration::{self as codex, State as Registration},
    providers::{self, Instance},
    scope::Scopes,
    secrets, server, usage,
};
use crate::{field::Field, shell::settings::Settings};
use futures::{StreamExt, channel::mpsc};
use gpui::{App, Entity, FocusHandle, Global, ScrollHandle};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub struct Panel {
    pub open: bool,
    pub field: Entity<Field>,
    pub scroll: ScrollHandle,
    pub buttons: Vec<FocusHandle>,
    pub strip: FocusHandle,
}

pub struct Assistant {
    pub profile: Option<PathBuf>,
    automation: bool,
    bridge: Arc<Bridge>,
    scopes: Scopes,
    pub external: Option<server::Running>,
    embedded: Arc<Mutex<Option<server::Running>>>,
    pub chats: Option<Chats>,
    events: mpsc::UnboundedSender<Tagged>,
    pub instances: Option<Vec<Instance>>,
    pub instances_error: Option<String>,
    pub selected: Option<String>,
    /// Whether each secret field of the selected instance has a usable value,
    /// read when the panel opens or the selection changes, never per frame.
    pub secrets: Vec<(String, secrets::Secret)>,
    /// Ephemeral, like the provider sessions. Never written to a checkpoint.
    pub panels: HashMap<DocumentTab, Panel>,
    applied: (bool, bool),
    /// The first `apply` follows the stored settings without asking.
    started: bool,
    /// An External MCP change the user made in Settings, awaiting confirmation.
    pub pending: Option<Pending>,
    /// Windows that show the External MCP setup guide.
    pub guides: std::collections::HashSet<u64>,
    pub guide: Guide,
    /// The app's environment at start: CLI lookup, Codex's environment and
    /// the `EVB_MCP_*` overrides read from it.
    env: Arc<Vec<(std::ffi::OsString, std::ffi::OsString)>>,
}

impl Assistant {
    fn var(&self, name: &str) -> Option<String> {
        self.env
            .iter()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| v.to_str().map(str::to_owned))
    }

    fn codex_cli(&self) -> Option<PathBuf> {
        let env = self.env.clone();
        providers::codex_cli(&move |name| {
            env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
        })
    }

    fn port(&self) -> u16 {
        server::configured_port(self.var("EVB_MCP_PORT").as_deref())
    }

    fn external_token(&self, profile: &std::path::Path) -> std::io::Result<String> {
        match self.var("EVB_MCP_TOKEN").filter(|t| !t.trim().is_empty()) {
            Some(token) => Ok(token.trim().to_owned()),
            None => super::token::ensure(profile),
        }
    }

    fn codex(&self, program: PathBuf) -> codex::Codex {
        codex::Codex {
            program,
            env: self.env.to_vec(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    Enable,
    Disable,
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
    pub error: Option<String>,
    pub copied: Option<&'static str>,
    /// The confirmation's default button, focused when it appears as
    /// Electron's dialog focuses its Allow button.
    pub allow: Option<gpui::FocusHandle>,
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
            "pending": a.pending.map(|p| format!("{p:?}")), "running": a.external.is_some(),
            "registration": a.guide.registration.as_ref().map(|r| format!("{r:?}")),
            "busy": a.guide.busy, "error": a.guide.error.is_some(), "copied": a.guide.copied}),
        cx,
    );
}

pub fn enabled(cx: &App) -> bool {
    cx.try_global::<Assistant>().is_some_and(|a| a.applied.0)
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
    let (jobs, mut job_stream) = mpsc::unbounded::<Job>();
    let (events, mut event_stream) = mpsc::unbounded::<Tagged>();
    cx.spawn(async move |cx| {
        while let Some(job) = job_stream.next().await {
            cx.update(|cx| job(cx));
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Some(event) = event_stream.next().await {
            cx.update(|cx| {
                if let Some(chats) = cx.global_mut::<Assistant>().chats.as_mut()
                    && chats.apply(event)
                {
                    trace(cx);
                    cx.refresh_windows();
                }
            });
        }
    })
    .detach();
    super::panel::bind(cx);
    let allow = cx.focus_handle();
    cx.set_global(Assistant {
        profile,
        automation,
        bridge: Arc::new(Bridge::new(jobs)),
        scopes: Scopes::default(),
        external: None,
        embedded: Arc::default(),
        chats: None,
        events,
        instances: None,
        instances_error: None,
        selected: None,
        secrets: Vec::new(),
        panels: HashMap::new(),
        applied: (false, false),
        started: false,
        pending: None,
        guides: Default::default(),
        guide: Guide {
            allow: Some(allow),
            ..Guide::default()
        },
        env: Arc::new(env),
    });
    apply(cx);
    cx.observe_global::<Settings>(apply).detach();
    // A conversation ends with its document: another file in the tab, a
    // closed tab or window. Late replies are dropped by generation anyway.
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            cx.update(retire_documents);
        }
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
    let Some(profile) = assistant.profile.clone() else {
        return;
    };
    if wanted.1 == assistant.applied.1 && assistant.pending != Some(Pending::Repair) {
        assistant.pending = None;
    }
    if wanted.0 != assistant.applied.0 {
        apply_assistant(wanted.0, assistant);
        assistant.applied.0 = wanted.0;
    }
    if wanted.1 != assistant.applied.1 {
        let codex = assistant.codex_cli().is_some();
        // A change made in Settings is confirmed in the setup guide first, as
        // Electron confirms it before touching the Codex settings. Startup
        // follows the stored setting, and without Codex disabling just stops.
        let ask = match (assistant.started, wanted.1, codex) {
            (false, ..) | (true, false, false) => None,
            (true, true, false) => Some(Pending::InstallCodex),
            (true, true, true) => Some(Pending::Enable),
            (true, false, true) => Some(Pending::Disable),
        };
        match ask {
            Some(pending) => {
                assistant.pending = Some(pending);
                let allow = assistant.guide.allow.clone();
                if cx.has_global::<crate::workspace::session::Session>()
                    && let Some(front) = crate::workspace::session::front(cx)
                {
                    cx.global_mut::<Assistant>()
                        .guides
                        .insert(front.window_id().as_u64());
                    if let Some(allow) = allow {
                        let _ = front.update(cx, |_, window, cx| window.focus(&allow, cx));
                    }
                }
                refresh_guide(cx);
            }
            None if wanted.1 => {
                let port = assistant.port();
                let token = assistant.var("EVB_MCP_TOKEN");
                match server::start_external(&profile, port, token, assistant.bridge.clone()) {
                    Ok(running) => {
                        assistant.external = Some(running);
                        assistant.guide.error = None;
                    }
                    Err(error) => assistant.guide.error = Some(error.to_string()),
                }
                assistant.applied.1 = true;
            }
            None => {
                // Dropping the server cancels its requests and releases the port.
                assistant.external = None;
                assistant.guide.error = None;
                assistant.applied.1 = false;
            }
        }
    }
    cx.global_mut::<Assistant>().started = true;
    trace_guide(cx);
    cx.refresh_windows();
}

fn apply_assistant(enabled: bool, assistant: &mut Assistant) {
    if !enabled {
        if let Some(mut chats) = assistant.chats.take() {
            chats.shutdown();
        }
        assistant.embedded.lock().unwrap().take();
        for panel in assistant.panels.values_mut() {
            panel.open = false;
        }
    }
}

/// The server, URL, snippets and Codex state the guide shows.
pub fn refresh_guide(cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    let Some(profile) = assistant.profile.clone() else {
        return;
    };
    let port = assistant.port();
    let identity = server::identity(port, false, Some(&profile));
    let url = format!("http://127.0.0.1:{port}");
    let launch = std::env::current_exe().map(|exe| codex::launch(&exe, &url));
    let token = assistant.external_token(&profile);
    let codex_cli = assistant.codex_cli();
    let codex = codex_cli.clone().map(|program| assistant.codex(program));
    let guide = &mut assistant.guide;
    guide.server = identity.name.clone();
    guide.url = url;
    guide.snippets = match (&launch, &token) {
        (Ok(launch), Ok(token)) => codex::snippets(&identity.name, launch, token).into(),
        _ => Vec::new(),
    };
    guide.codex = codex_cli;
    guide.registration = None;
    let (Some(codex), Ok(launch), Ok(token)) = (codex, launch, token) else {
        return;
    };
    let name = identity.name;
    let task = cx
        .background_executor()
        .spawn(async move { codex.state(&name, &launch, &token) });
    cx.spawn(async move |cx| {
        let state = task.await;
        cx.update(|cx| {
            let guide = &mut cx.global_mut::<Assistant>().guide;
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

/// The user's answer to a pending External MCP change.
pub fn answer(confirmed: bool, cx: &mut App) {
    let Some(pending) = cx.global_mut::<Assistant>().pending.take() else {
        return;
    };
    match (pending, confirmed) {
        (Pending::InstallCodex, open) => {
            if open {
                cx.open_url(codex::INSTALL_URL);
            }
            Settings::set_agent_mcp(false, cx);
        }
        (Pending::Enable, false) => Settings::set_agent_mcp(false, cx),
        (Pending::Repair, false) => {}
        (Pending::Repair, true) => change_external(true, cx),
        (Pending::Disable, false) => Settings::set_agent_mcp(true, cx),
        (Pending::Enable, true) => change_external(true, cx),
        (Pending::Disable, true) => change_external(false, cx),
    }
    trace_guide(cx);
    cx.refresh_windows();
}

/// Starts or stops the server and adds or removes EVB's Codex entry; a
/// failed registration puts both the server and the setting back.
fn change_external(enable: bool, cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    let Some(profile) = assistant.profile.clone() else {
        return;
    };
    let port = assistant.port();
    let url = format!("http://127.0.0.1:{port}");
    if enable && assistant.external.is_none() {
        match server::start_external(
            &profile,
            port,
            assistant.var("EVB_MCP_TOKEN"),
            assistant.bridge.clone(),
        ) {
            Ok(running) => assistant.external = Some(running),
            Err(error) => {
                assistant.guide.error = Some(error.to_string());
                Settings::set_agent_mcp(false, cx);
                return;
            }
        }
    }
    assistant.applied.1 = enable;
    assistant.guide.busy = true;
    assistant.guide.error = None;
    let name = server::identity(port, false, Some(&profile)).name;
    let codex = assistant
        .codex_cli()
        .map(|program| assistant.codex(program));
    let launch = std::env::current_exe()
        .map(|exe| codex::launch(&exe, &url))
        .map_err(|e| e.to_string());
    let token = assistant
        .external_token(&profile)
        .map_err(|e| e.to_string());
    let task = cx.background_executor().spawn(async move {
        let (Some(codex), launch, token) = (codex, launch?, token?) else {
            return Ok(None);
        };
        if enable {
            codex
                .register(&name, &launch, &token)
                .map(|()| Some(Registration::Configured))
        } else {
            codex.unregister(&name, &launch, &token).map(Some)
        }
    });
    cx.spawn(async move |cx| {
        let result: Result<Option<Registration>, String> = task.await;
        cx.update(|cx| {
            let assistant = cx.global_mut::<Assistant>();
            assistant.guide.busy = false;
            match result {
                Ok(state) => {
                    if !enable {
                        assistant.external = None;
                    }
                    assistant.guide.registration = state;
                }
                Err(error) => {
                    assistant.guide.error = Some(super::sanitize(&error));
                    if enable {
                        assistant.external = None;
                        assistant.applied.1 = false;
                        Settings::set_agent_mcp(false, cx);
                    }
                }
            }
            trace_guide(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Re-registers EVB's entry after the user confirms (Repair).
pub fn repair(cx: &mut App) {
    cx.global_mut::<Assistant>().pending = Some(Pending::Repair);
    cx.refresh_windows();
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
    assistant.external = None;
    assistant.embedded.lock().unwrap().take();
}

/// The lanes' view of the conversations, on the workspace trace of Next
/// builds only: keys, roles and a digest of each message, never its text.
pub fn trace(cx: &App) {
    use sha2::{Digest, Sha256};
    if !crate::workspace::session::logging(cx) {
        return;
    }
    let Some(chats) = cx.global::<Assistant>().chats.as_ref() else {
        return;
    };
    let conversations: Vec<serde_json::Value> = chats
        .conversations
        .iter()
        .map(|(key, c)| {
            let messages: Vec<serde_json::Value> = c
                .messages
                .iter()
                .map(|m| {
                    let digest: String = Sha256::digest(m.text.as_bytes())[..8].iter().map(|b| format!("{b:02x}")).collect();
                    serde_json::json!({"role": format!("{:?}", m.role), "sha": digest})
                })
                .collect();
            serde_json::json!({"instance": key.instance, "tab": key.owner.tab, "document": key.owner.document,
                "status": format!("{:?}", c.status).split('(').next().unwrap_or_default(), "messages": messages})
        })
        .collect();
    crate::workspace::session::log(
        serde_json::json!({"event": "assistant", "conversations": conversations}),
        cx,
    );
}

impl DocumentTab {
    pub(super) fn of(tab: String, viewer: &crate::viewport::Viewer, cx: &App) -> Self {
        Self {
            tab,
            document: viewer.owner().map(|s| s.read(cx).key),
        }
    }
}

fn retire_documents(cx: &mut App) {
    let assistant = cx.global::<Assistant>();
    if assistant.panels.is_empty()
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
            for (tab, _, _, viewer) in workspace.agent_tabs().1 {
                live.insert(DocumentTab::of(tab.clone(), viewer.read(cx), cx));
            }
        }
    }
    let assistant = cx.global_mut::<Assistant>();
    assistant.panels.retain(|owner, _| live.contains(owner));
    if let Some(chats) = assistant.chats.as_mut() {
        let before = chats.conversations.len();
        chats.retain_documents(&|owner| live.contains(owner));
        if chats.conversations.len() != before {
            trace(cx);
            cx.refresh_windows();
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
    secrets::Store::open(profile, secrets::system())
}

/// Reads the selected instance's secret fields from the credential service.
pub fn refresh_secrets(cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    let (Some(profile), Some(selected)) = (assistant.profile.clone(), assistant.selected.clone())
    else {
        assistant.secrets.clear();
        return;
    };
    let Some(instance) = assistant
        .instances
        .as_ref()
        .and_then(|all| all.iter().find(|i| i.id == selected))
    else {
        assistant.secrets.clear();
        return;
    };
    let store = store(&profile);
    assistant.secrets = instance
        .environment
        .iter()
        .filter(|e| e.secret)
        .map(|e| {
            (
                e.name.clone(),
                store.get(&instance.id, &format!("env:{}", e.name), e.legacy_blob),
            )
        })
        .collect();
}

/// Stores a value for a secret field of the selected instance: explicit
/// reauthorization. A conversation started before keeps its process.
pub fn store_secret(name: &str, value: &str, cx: &mut App) -> Result<(), secrets::Failure> {
    let assistant = cx.global::<Assistant>();
    let (Some(profile), Some(instance)) = (assistant.profile.clone(), assistant.selected.clone())
    else {
        return Ok(());
    };
    store(&profile).set(&instance, &format!("env:{name}"), value)?;
    refresh_secrets(cx);
    Ok(())
}

/// Deletes a secret field: it stays revoked until a new value is stored.
pub fn revoke_secret(name: &str, cx: &mut App) -> Result<(), secrets::Failure> {
    let assistant = cx.global::<Assistant>();
    let (Some(profile), Some(instance)) = (assistant.profile.clone(), assistant.selected.clone())
    else {
        return Ok(());
    };
    store(&profile).revoke(&instance, &format!("env:{name}"))?;
    refresh_secrets(cx);
    Ok(())
}

/// The provider instances, read from `providers.json` once per panel use.
pub fn load_instances(cx: &mut App) {
    let assistant = cx.global_mut::<Assistant>();
    let Some(profile) = assistant.profile.clone() else {
        return;
    };
    match providers::load(&profile) {
        providers::Load::Ok(instances) => {
            if assistant
                .selected
                .as_ref()
                .is_none_or(|s| !instances.iter().any(|i| &i.id == s))
            {
                assistant.selected = instances.iter().find(|i| i.enabled).map(|i| i.id.clone());
            }
            assistant.instances = Some(instances);
            assistant.instances_error = None;
            refresh_secrets(cx);
        }
        providers::Load::Unsupported(why) => {
            assistant.instances = Some(Vec::new());
            assistant.instances_error = Some(why);
        }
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
        base_env: std::env::vars_os().collect(),
        lookup: Box::new(|name: &str| std::env::var_os(name)),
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
            cx.background_executor()
                .timer(Duration::from_secs(15))
                .await;
            if !usage::due(started.elapsed(), last) {
                continue;
            }
            last = Some(started.elapsed());
            let state = cx.update(|cx| usage::State::from_settings(cx.global::<Settings>().raw()));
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
                        &usage::Https,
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

#[cfg(test)]
mod tests;
