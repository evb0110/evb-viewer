//! Provider instances and their CLIs (section 12.1, AS5). Instances come from
//! the profile's `assistant/providers.json`, which this build reads and never
//! writes (D15), and the two default slots (`codex`, `claude`) derived as
//! `assistantInstances.ts` derives them. A secret field resolves through the
//! native store; an Electron blob is opaque and asks for reauthorization.
//! Every provider is a separately installed CLI over its documented stdio
//! interface: Codex `app-server`, Claude `--print` stream-json and Pi RPC.
//! Nothing is bundled and no Node runtime ships.
pub mod claude;
pub mod codex;
mod home;
pub mod pi;
mod rpc;

use super::{
    codex_registration::Codex,
    models::{Model, Settings},
    secrets::{Secret, Store},
    shell_environment::{ShellEnvironment, Vars, value},
};
use serde::Deserialize;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Driver {
    Codex,
    Claude,
    Pi,
}

impl Driver {
    pub const ALL: [Self; 3] = [Self::Codex, Self::Claude, Self::Pi];

    pub fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Pi => "pi",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude",
            Self::Pi => "Pi",
        }
    }

    fn default_slot(self) -> Option<&'static str> {
        match self {
            Self::Codex => Some("codex"),
            Self::Claude => Some("claude"),
            Self::Pi => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredEnv {
    name: String,
    secret: bool,
    value: Option<String>,
    encrypted: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredInstance {
    id: String,
    driver: Driver,
    display_name: String,
    enabled: bool,
    binary_path: Option<String>,
    home_path: Option<String>,
    shadow_home_path: Option<String>,
    launch_args: Option<String>,
    launch_args_secret: Option<bool>,
    launch_args_encrypted: Option<String>,
    environment: Option<Vec<StoredEnv>>,
    custom_models: Option<Vec<StoredModel>>,
    hidden_models: Option<Vec<String>>,
}

#[derive(Clone, Debug, Deserialize)]
struct StoredModel {
    slug: String,
    name: Option<String>,
}

#[derive(Deserialize)]
struct StoredFile {
    version: u32,
    instances: Vec<StoredInstance>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EnvEntry {
    pub name: String,
    pub secret: bool,
    /// Plain values only. A secret's value is never kept here.
    pub value: Option<String>,
    pub legacy_blob: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    pub id: String,
    pub driver: Driver,
    pub display_name: String,
    pub enabled: bool,
    pub binary_path: Option<PathBuf>,
    pub home_path: Option<PathBuf>,
    pub shadow_home_path: Option<PathBuf>,
    pub launch_args: Option<String>,
    pub launch_args_secret: bool,
    pub launch_args_blob: bool,
    pub environment: Vec<EnvEntry>,
    /// `customModels` as (slug, name) and `hiddenModels`, read only.
    pub custom_models: Vec<(String, Option<String>)>,
    pub hidden_models: Vec<String>,
}

impl Instance {
    fn slot(driver: Driver, id: &str) -> Self {
        Self {
            id: id.into(),
            driver,
            display_name: driver.label().into(),
            enabled: true,
            binary_path: None,
            home_path: None,
            shadow_home_path: None,
            launch_args: None,
            launch_args_secret: false,
            launch_args_blob: false,
            environment: Vec::new(),
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
        }
    }

    fn from_stored(stored: StoredInstance, id: String) -> Self {
        let mut environment: Vec<EnvEntry> = Vec::new();
        for entry in stored.environment.unwrap_or_default() {
            // The last entry of a duplicated name wins, as Electron dedupes.
            environment.retain(|e| {
                if cfg!(windows) {
                    !e.name.eq_ignore_ascii_case(&entry.name)
                } else {
                    e.name != entry.name
                }
            });
            environment.push(EnvEntry {
                value: (!entry.secret).then_some(entry.value).flatten(),
                legacy_blob: entry.secret && entry.encrypted.is_some(),
                name: entry.name,
                secret: entry.secret,
            });
        }
        let secret_args = stored.launch_args_secret == Some(true);
        Self {
            id,
            driver: stored.driver,
            display_name: stored.display_name,
            enabled: stored.enabled,
            binary_path: stored
                .binary_path
                .filter(|p| !p.trim().is_empty())
                .map(PathBuf::from),
            home_path: stored
                .home_path
                .filter(|p| !p.trim().is_empty())
                .map(PathBuf::from),
            shadow_home_path: stored
                .shadow_home_path
                .filter(|p| !p.trim().is_empty())
                .map(PathBuf::from),
            launch_args: (!secret_args).then_some(stored.launch_args).flatten(),
            launch_args_secret: secret_args,
            launch_args_blob: stored.launch_args_encrypted.is_some(),
            environment,
            custom_models: stored
                .custom_models
                .unwrap_or_default()
                .into_iter()
                .filter(|m| !m.slug.trim().is_empty() && m.slug.trim().len() <= 128)
                .map(|m| (m.slug.trim().to_owned(), m.name))
                .collect(),
            hidden_models: stored.hidden_models.unwrap_or_default(),
        }
    }
}

fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(48).collect()
}

/// `providers.json` path in a profile.
pub fn store_path(profile: &Path) -> PathBuf {
    profile.join("assistant").join("providers.json")
}

#[derive(Debug, PartialEq)]
pub enum Load {
    Ok(Vec<Instance>),
    /// Unreadable or unsupported: providers stay off and the file is untouched.
    Unsupported(String),
}

/// The instances in T3 Code order: each driver's default slot, then its own
/// explicit instances. The file is only read.
pub fn load(profile: &Path) -> Load {
    let explicit = match std::fs::read(store_path(profile)) {
        Ok(bytes) => match serde_json::from_slice::<StoredFile>(&bytes) {
            Ok(file) if file.version == 1 => file.instances,
            Ok(file) => {
                return Load::Unsupported(format!("providers.json version {}", file.version));
            }
            Err(error) => return Load::Unsupported(error.to_string()),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Load::Unsupported(error.to_string()),
    };
    let reserved = ["codex", "claude"];
    let mut used: Vec<String> = reserved.iter().map(|s| s.to_string()).collect();
    used.extend(
        explicit
            .iter()
            .filter(|i| !reserved.contains(&i.id.as_str()))
            .map(|i| i.id.clone()),
    );
    let mut derived = Vec::new();
    for driver in Driver::ALL {
        let slot = driver.default_slot();
        let explicit_default =
            slot.and_then(|id| explicit.iter().find(|i| i.id == id && i.driver == driver));
        match (explicit_default, slot) {
            (Some(stored), _) => {
                derived.push(Instance::from_stored(stored.clone(), stored.id.clone()))
            }
            (None, Some(id)) => derived.push(Instance::slot(driver, id)),
            (None, None) => {}
        }
        for stored in explicit.iter().filter(|i| i.driver == driver) {
            if explicit_default.is_some_and(|d| std::ptr::eq(d, stored)) {
                continue;
            }
            let id = if reserved.contains(&stored.id.as_str()) {
                let base = format!(
                    "{}-{}",
                    driver.id(),
                    slug(if stored.display_name.is_empty() {
                        "legacy"
                    } else {
                        &stored.display_name
                    })
                );
                let mut id = base.clone();
                let mut n = 2;
                while used.contains(&id) {
                    id = format!("{base}-{n}");
                    n += 1;
                }
                used.push(id.clone());
                id
            } else {
                stored.id.clone()
            };
            derived.push(Instance::from_stored(stored.clone(), id));
        }
    }
    Load::Ok(derived)
}

/// Host-session markers a provider child must not inherit (`CLAUDE_HOST_ENV`),
/// and our own token variable, which each launch sets for itself.
const STRIPPED: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_HOST_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_DESKTOP_APP_VERSION",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "CLAUDE_AGENT_SDK_VERSION",
    "CLAUDE_CODE_SSE_PORT",
    "ELECTRON_RUN_AS_NODE",
    "EVB_MCP_TOKEN",
    "EVB_MCP_URL",
];

#[derive(Debug, PartialEq)]
pub enum Blocked {
    /// The CLI is not installed or not executable.
    Missing,
    MissingNode,
    Disabled,
    /// A configured account directory cannot be used. Never borrow another login.
    Home(&'static str),
    /// A secret field needs a new value; nothing was started.
    Reauthorize(String),
    /// Secure storage refused or is absent; offer repair.
    Storage(String),
    /// Launch arguments kept only as an Electron secret.
    SecretArguments,
}

pub struct Launch {
    pub program: PathBuf,
    pub env: Vec<(OsString, OsString)>,
    pub launch_args: Vec<String>,
}

fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// The installed CLI: the instance's path, the driver's variable, `PATH`,
/// then `~/.local/bin`. Nothing is installed or downloaded.
fn resolve(instance: &Instance, vars: &Vars) -> Option<PathBuf> {
    let env = |name: &str| value(vars, name);
    if let Some(path) = &instance.binary_path {
        return executable(path).then(|| path.clone());
    }
    let configured = match instance.driver {
        Driver::Codex => env("CODEX_CLI_PATH"),
        Driver::Pi => env("PI_CLI_PATH"),
        Driver::Claude => env("CLAUDE_CODE_PATH").or_else(|| env("CLAUDE_CLI_PATH")),
    };
    let names: Vec<String> = if cfg!(windows) {
        vec![
            format!("{}.exe", instance.driver.id()),
            format!("{}.cmd", instance.driver.id()),
        ]
    } else {
        vec![instance.driver.id().into()]
    };
    let home = env("HOME")
        .or_else(|| env("USERPROFILE"))
        .map(PathBuf::from);
    let mut candidates: Vec<PathBuf> = configured.into_iter().map(PathBuf::from).collect();
    if instance.driver == Driver::Codex && cfg!(target_os = "macos") {
        candidates.push("/Applications/Codex.app/Contents/Resources/codex".into());
    }
    if let Some(path) = env("PATH") {
        for dir in std::env::split_paths(path) {
            candidates.extend(names.iter().map(|n| dir.join(n)));
        }
    }
    if let Some(home) = home {
        candidates.extend(
            names
                .iter()
                .map(|n| home.join(".local").join("bin").join(n)),
        );
    }
    candidates
        .into_iter()
        .find(|p| p.is_absolute() && executable(p))
}

fn child_env(shell: &ShellEnvironment) -> Vars {
    shell
        .get()
        .iter()
        .filter(|(k, _)| {
            !STRIPPED
                .iter()
                .any(|s| k.to_str().is_some_and(|k| k.eq_ignore_ascii_case(s)))
        })
        .cloned()
        .collect()
}

fn launch(instance: &Instance, mut env: Vars) -> Option<Launch> {
    let program = resolve(instance, &env)?;
    // npm often puts node beside the CLI even when that directory is absent
    // from PATH. Keep the path of the shim, not the target of its symlink.
    if let Some(dir) = program.parent().filter(|p| p.is_absolute()) {
        let path = std::iter::once(dir.to_owned()).chain(
            value(&env, "PATH")
                .into_iter()
                .flat_map(std::env::split_paths)
                .filter(|p| p != dir),
        );
        if let Ok(path) = std::env::join_paths(path) {
            env.retain(|(k, _)| k != "PATH");
            env.push(("PATH".into(), path));
        }
    }
    Some(Launch {
        program,
        env,
        launch_args: split_args(instance.launch_args.as_deref().unwrap_or_default()),
    })
}

/// External MCP registration uses the same CLI lookup and child environment.
pub fn codex_cli(shell: &ShellEnvironment) -> Option<Codex> {
    let cli = launch(&Instance::slot(Driver::Codex, "codex"), child_env(shell))?;
    Some(Codex {
        program: cli.program,
        env: cli.env,
    })
}

impl Launch {
    // Check only npm shims with this interpreter. Native clients do not need Node.
    fn missing_node(&self) -> bool {
        #[cfg(unix)]
        {
            use std::io::Read;
            const SHEBANG: &[u8] = b"#!/usr/bin/env node\n";
            let mut first = [0; SHEBANG.len()];
            std::fs::File::open(&self.program)
                .and_then(|mut f| f.read_exact(&mut first))
                .is_ok()
                && first == SHEBANG
                && !value(&self.env, "PATH").is_some_and(|path| {
                    std::env::split_paths(path).any(|dir| executable(&dir.join("node")))
                })
        }
        #[cfg(not(unix))]
        false
    }
}

fn set_env(env: &mut Vars, name: &str, value: OsString) {
    env.retain(|(key, _)| {
        if cfg!(windows) {
            !key.eq_ignore_ascii_case(name)
        } else {
            key != name
        }
    });
    env.push((name.into(), value));
}

/// Everything one launch needs, with secrets resolved through D15.
pub fn prepare(
    instance: &Instance,
    secrets: &Store,
    shell: &ShellEnvironment,
) -> Result<Launch, Blocked> {
    if !instance.enabled {
        return Err(Blocked::Disabled);
    }
    if instance.launch_args_secret {
        // The arguments exist only as an Electron blob, which is opaque here.
        return Err(Blocked::SecretArguments);
    }
    let mut env = child_env(shell);
    for entry in &instance.environment {
        let value = if entry.secret {
            match secrets.get(
                &instance.id,
                &format!("env:{}", entry.name),
                entry.legacy_blob,
            ) {
                Secret::Value(value) => value,
                Secret::NotConfigured => continue,
                Secret::NeedsReauthorization | Secret::Revoked => {
                    return Err(Blocked::Reauthorize(entry.name.clone()));
                }
                Secret::Unavailable(failure) => return Err(Blocked::Storage(failure.to_string())),
            }
        } else {
            match &entry.value {
                Some(value) => value.clone(),
                None => continue,
            }
        };
        let key = if cfg!(windows) {
            entry.name.to_ascii_uppercase()
        } else {
            entry.name.clone()
        };
        set_env(&mut env, &key, value.into());
    }
    home::apply(instance, shell, &mut env)?;
    let cli = launch(instance, env).ok_or(Blocked::Missing)?;
    if cli.missing_node() {
        return Err(Blocked::MissingNode);
    }
    Ok(cli)
}

/// Shell-like words: whitespace separates, quotes group, no expansion.
pub fn split_args(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut any = false;
    for c in text.chars() {
        match (quote, c) {
            (None, '"' | '\'') => {
                quote = Some(c);
                any = true;
            }
            (Some(q), c) if c == q => quote = None,
            (None, c) if c.is_whitespace() => {
                if any {
                    words.push(std::mem::take(&mut word));
                    any = false;
                }
            }
            (_, c) => {
                word.push(c);
                any = true;
            }
        }
    }
    if any {
        words.push(word);
    }
    words
}

/// One image of a turn, already within the composer's limits.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub mime: String,
    pub base64: String,
}

impl Image {
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.base64)
    }
}

/// What one turn sends: the text the provider reads (a preset's workflow
/// included), its images and the instance's resolved model settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Turn {
    pub text: String,
    pub images: Vec<Image>,
    pub settings: Settings,
}

impl Turn {
    /// The text, or Electron's image-only prompt when there is none.
    pub fn prompt(&self) -> &str {
        if self.text.trim().is_empty() && !self.images.is_empty() {
            super::attachments::IMAGE_ONLY_PROMPT
        } else {
            &self.text
        }
    }
}

/// One running conversation's process, whatever its driver.
pub trait Session: Send {
    fn send(&mut self, turn: &Turn) -> Result<(), String>;
    fn interrupt(&mut self) -> Result<(), String>;
    /// Ends the process tree. Idempotent.
    fn stop(&mut self);
    #[cfg(all(test, unix))]
    fn process_id(&self) -> Option<u32>;
}

/// What a provider reports. Each event belongs to the conversation that
/// owns the channel; the chat drops it once that conversation is gone.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Codex could not resume the old thread and has opened a new one.
    FreshContext,
    /// The provider's own resumable id: a Codex thread or a Claude session.
    Resumable(String),
    Delta {
        item_id: Option<String>,
        text: String,
    },
    /// A finished assistant message; it replaces the deltas of its own item only.
    Message {
        item_id: Option<String>,
        text: String,
    },
    Tool(String),
    /// A tool call returned: the turn goes on without it.
    ToolDone,
    Done,
    Interrupted,
    Failed(String),
    Exited(String),
}

pub struct Start<'a> {
    pub launch: Launch,
    pub cwd: &'a Path,
    pub mcp_url: String,
    pub mcp_token: String,
    /// The settings of the first turn. Claude fixes effort and Fast mode
    /// for its process; Codex and Pi apply each turn's own.
    pub settings: Settings,
    pub resume: Option<String>,
    pub profile: Option<&'a Path>,
}

pub type Events = std::sync::mpsc::Sender<Event>;

pub fn start(driver: Driver, start: Start, events: Events) -> Result<Box<dyn Session>, String> {
    match driver {
        Driver::Codex => codex::start(start, events).map(|s| Box::new(s) as Box<dyn Session>),
        Driver::Claude => claude::start(start, events).map(|s| Box::new(s) as Box<dyn Session>),
        Driver::Pi => pi::start(start, events).map(|s| Box::new(s) as Box<dyn Session>),
    }
}

/// Reads the instance's model catalog from its CLI without starting a
/// conversation: no MCP server, token or document is involved. Runs only
/// when the user opens the model choice.
pub fn probe(driver: Driver, launch: Launch, cwd: &Path) -> Result<Vec<Model>, String> {
    match driver {
        Driver::Codex => codex::probe(launch, cwd),
        Driver::Claude => claude::probe(launch, cwd),
        Driver::Pi => pi::probe(launch, cwd),
    }
}

/// `ASSISTANT_ROLE_PROMPT`, captured with the MCP contract.
pub fn role_prompt() -> &'static str {
    &crate::assistant::mcp::contract().role_prompt
}

#[cfg(all(test, unix))]
pub mod double;
#[cfg(test)]
mod tests;
