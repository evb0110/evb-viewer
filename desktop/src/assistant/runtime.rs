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
    bridge::{self, Bridge, Job},
    chat::{Chats, Environment, Key, Tagged},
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
    pub external_error: Option<String>,
    embedded: Arc<Mutex<Option<server::Running>>>,
    pub chats: Option<Chats>,
    events: mpsc::UnboundedSender<Tagged>,
    pub instances: Option<Vec<Instance>>,
    pub instances_error: Option<String>,
    pub selected: Option<String>,
    /// Whether each secret field of the selected instance has a usable value,
    /// read when the panel opens or the selection changes, never per frame.
    pub secrets: Vec<(String, secrets::Secret)>,
    pub panels: HashMap<u64, Panel>,
    applied: (bool, bool),
}

impl Global for Assistant {}

pub fn enabled(cx: &App) -> bool {
    cx.try_global::<Assistant>().is_some_and(|a| a.applied.0)
}

/// Installs the owner. `profile` is `None` for diagnostic runs: they get no
/// server, provider or usage count.
pub fn install(profile: Option<PathBuf>, automation: bool, cx: &mut App) {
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
    cx.set_global(Assistant {
        profile,
        automation,
        bridge: Arc::new(Bridge::new(jobs)),
        scopes: Scopes::default(),
        external: None,
        external_error: None,
        embedded: Arc::default(),
        chats: None,
        events,
        instances: None,
        instances_error: None,
        selected: None,
        secrets: Vec::new(),
        panels: HashMap::new(),
        applied: (false, false),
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
            cx.update(retire_conversations);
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
    if wanted == assistant.applied {
        return;
    }
    if wanted.1 && assistant.external.is_none() {
        let port = server::configured_port(std::env::var("EVB_MCP_PORT").ok().as_deref());
        let token = std::env::var("EVB_MCP_TOKEN").ok();
        match server::start_external(&profile, port, token, assistant.bridge.clone()) {
            Ok(running) => {
                assistant.external = Some(running);
                assistant.external_error = None;
            }
            Err(error) => assistant.external_error = Some(error.to_string()),
        }
    } else if !wanted.1 {
        // Dropping the server cancels its requests and releases the port.
        assistant.external = None;
        assistant.external_error = None;
    }
    if !wanted.0 {
        if let Some(mut chats) = assistant.chats.take() {
            chats.shutdown();
        }
        assistant.embedded.lock().unwrap().take();
        for panel in assistant.panels.values_mut() {
            panel.open = false;
        }
    }
    assistant.applied = wanted;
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
            serde_json::json!({"instance": key.instance, "tab": key.tab, "document": key.document,
                "status": format!("{:?}", c.status).split('(').next().unwrap_or_default(), "messages": messages})
        })
        .collect();
    crate::workspace::session::log(
        serde_json::json!({"event": "assistant", "conversations": conversations}),
        cx,
    );
}

fn retire_conversations(cx: &mut App) {
    if cx
        .global::<Assistant>()
        .chats
        .as_ref()
        .is_none_or(|c| c.conversations.is_empty())
    {
        return;
    }
    let mut live = HashSet::new();
    for handle in crate::workspace::session::workspaces(cx) {
        if let Ok((view, _)) = bridge::view_of(handle, cx) {
            live.extend(view.tabs.into_iter().map(|t| (t.tab_id, t.instance)));
        }
    }
    if let Some(chats) = cx.global_mut::<Assistant>().chats.as_mut() {
        let before = chats.conversations.len();
        chats.retain_documents(&|tab, document| live.contains(&(tab.to_owned(), document)));
        if chats.conversations.len() != before {
            trace(cx);
            cx.refresh_windows();
        }
    }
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

pub fn conversation_key(instance: &str, tab: &str, document: Option<u64>) -> Key {
    Key {
        instance: instance.into(),
        tab: tab.into(),
        document,
    }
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
