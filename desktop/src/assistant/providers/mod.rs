//! Provider instances and their CLIs (section 12.1, AS5). Instances come from
//! Next's own `assistant/providers.json` (`store`), and the two default slots
//! (`codex`, `claude`) derived as `assistantInstances.ts` derives them. A
//! secret field resolves through the native store; an Electron blob is opaque
//! and asks for reauthorization.
//! Every provider is a separately installed CLI over its documented stdio
//! interface: Codex `app-server`, Claude `--print` stream-json and Pi RPC.
//! Nothing is bundled and no Node runtime ships.
pub mod account;
pub mod claude;
pub mod codex;
mod home;
pub mod pi;
mod rpc;
pub mod store;

use super::{
    codex_registration::Codex,
    models::{Model, Settings},
    process::Children,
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

    pub fn default_slot(self) -> Option<&'static str> {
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
    #[serde(default)]
    needs_reauthorization: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredInstance {
    id: String,
    driver: Driver,
    display_name: String,
    accent_color: Option<String>,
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
    /// `#rrggbb`, shown on the instance's initials badge.
    pub accent_color: Option<String>,
    pub enabled: bool,
    pub binary_path: Option<PathBuf>,
    pub home_path: Option<PathBuf>,
    pub shadow_home_path: Option<PathBuf>,
    pub launch_args: Option<String>,
    pub launch_args_secret: bool,
    pub launch_args_blob: bool,
    pub environment: Vec<EnvEntry>,
    /// `customModels` as (slug, name).
    pub custom_models: Vec<(String, Option<String>)>,
    pub hidden_models: Vec<String>,
    /// The file has a record of it: a default slot without one is untouched.
    pub customized: bool,
}

impl Instance {
    /// An enabled instance with nothing configured, as an untouched default slot is.
    pub fn slot(driver: Driver, id: &str) -> Self {
        Self {
            id: id.into(),
            driver,
            display_name: driver.label().into(),
            accent_color: None,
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
            customized: false,
        }
    }

    pub fn is_default_slot(&self) -> bool {
        self.driver.default_slot() == Some(self.id.as_str())
    }

    /// The name users see (`resolveAssistantInstanceDisplayName`): a second
    /// instance that kept its driver's name is told apart by its id.
    pub fn label(&self) -> String {
        let name = self.display_name.trim();
        if (!name.is_empty() && name != self.driver.label()) || self.is_default_slot() {
            return if name.is_empty() {
                self.driver.label().into()
            } else {
                name.into()
            };
        }
        self.id
            .split(['_', '-'])
            .filter(|word| !word.is_empty())
            .map(|word| {
                let mut chars = word.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Whether `other` starts the same process (`getAssistantInstanceFingerprints`):
    /// names, colours and model lists do not count.
    pub fn starts_like(&self, other: &Self) -> bool {
        self.enabled == other.enabled
            && self.binary_path == other.binary_path
            && self.home_path == other.home_path
            && self.shadow_home_path == other.shadow_home_path
            && self.launch_args == other.launch_args
            && self.launch_args_secret == other.launch_args_secret
            && self.environment == other.environment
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
                legacy_blob: entry.secret
                    && (entry.encrypted.is_some() || entry.needs_reauthorization),
                name: entry.name,
                secret: entry.secret,
            });
        }
        let secret_args = stored.launch_args_secret == Some(true);
        Self {
            id,
            driver: stored.driver,
            display_name: stored.display_name,
            accent_color: stored.accent_color.and_then(|c| store::accent(&c)),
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
                .filter(|m| !m.slug.trim().is_empty() && store::model_text_fits(m.slug.trim()))
                .map(|m| (m.slug.trim().to_owned(), m.name))
                .collect(),
            hidden_models: stored.hidden_models.unwrap_or_default(),
            customized: true,
        }
    }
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

/// Maker and display name, avoiding duplication when the name already starts with the maker.
pub fn maker_label(instance: &Instance) -> String {
    let (label, maker) = (instance.label(), instance.driver.label());
    let has_maker = label
        .get(..maker.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(maker))
        && label[maker.len()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
    if has_maker {
        label
    } else {
        format!("{maker} · {label}")
    }
}

/// Splits a disambiguated provider label across `pool` into `(primary, detail)`, where `detail`
/// is `Some` when an account email and/or stable non-secret instance id was needed to distinguish
/// two providers with the same maker and display name.
pub fn clear_label_parts(
    instance: &Instance,
    pool: &[Instance],
    statuses: &std::collections::HashMap<String, account::Status>,
    with_maker: bool,
) -> (String, Option<String>) {
    let label = instance.label();
    let dup_label = pool
        .iter()
        .any(|o| o.id != instance.id && o.label().eq_ignore_ascii_case(&label));
    if !with_maker && !dup_label {
        return (label, None);
    }
    let detail_of = |inst: &Instance| -> Option<String> {
        let base = maker_label(inst);
        let dup_base = pool
            .iter()
            .any(|o| o.id != inst.id && maker_label(o).eq_ignore_ascii_case(&base));
        if !dup_base {
            return None;
        }
        statuses
            .get(&inst.id)
            .and_then(account::Status::account_email)
            .map(str::to_owned)
    };
    let base = maker_label(instance);
    let email = detail_of(instance);
    let join = |inst: &Instance, d: Option<String>| match d {
        Some(d) => format!("{} · {d}", maker_label(inst)),
        None => maker_label(inst),
    };
    let candidate = join(instance, email.clone());
    let still_dup = pool
        .iter()
        .any(|o| o.id != instance.id && join(o, detail_of(o)).eq_ignore_ascii_case(&candidate));
    let detail = match (email, still_dup) {
        (Some(email), true) => Some(format!("{email} · {}", instance.id)),
        (Some(email), false) => Some(email),
        (None, true) => Some(instance.id.clone()),
        (None, false) => None,
    };
    (base, detail)
}

/// Disambiguated name across `pool`: adds maker when `with_maker` or another shares the label,
/// appends known account email when maker + name still collide, and appends the stable non-secret
/// instance id if two labels would still be identical (including before account checks finish).
pub fn clear_label(
    instance: &Instance,
    pool: &[Instance],
    statuses: &std::collections::HashMap<String, account::Status>,
    with_maker: bool,
) -> String {
    match clear_label_parts(instance, pool, statuses, with_maker) {
        (primary, Some(detail)) => format!("{primary} · {detail}"),
        (primary, None) => primary,
    }
}

/// The instances in T3 Code order: each driver's default slot, then its own
/// explicit instances. The file is only read.
pub fn load(profile: &Path) -> Load {
    load_resolved(profile).map_or_else(Load::Unsupported, |(i, _)| Load::Ok(i))
}

pub(crate) type IdRemaps = Vec<(String, String)>;

pub(crate) fn load_resolved(profile: &Path) -> Result<(Vec<Instance>, IdRemaps), String> {
    let (derived, remapped) = store::derive_with_remaps(store::records(&store::read(profile)?));
    Ok((derived.into_iter().map(|(_, i)| i).collect(), remapped))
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

#[derive(Clone, Debug, PartialEq)]
pub enum Blocked {
    /// The CLI is not installed or not executable.
    Missing,
    MissingNode,
    Disabled,
    /// The configuration cannot be used, such as its account directory; the
    /// message says why. Never borrow another login.
    Refused(&'static str),
    /// A secret field needs a new value; nothing was started.
    Reauthorize(String),
    /// Secure storage refused or is absent; offer repair.
    Storage(String),
    /// The secret launch arguments need to be entered again.
    SecretArguments,
}

pub struct Launch {
    pub program: PathBuf,
    pub env: Vec<(OsString, OsString)>,
    pub launch_args: Vec<String>,
}

pub(crate) fn executable(path: &Path) -> bool {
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

/// npm also installs a Unix script under the bare name, which Windows cannot run.
fn bare_names(path: &Path, windows: bool) -> Vec<PathBuf> {
    if !windows || path.extension().is_some() {
        return vec![path.to_owned()];
    }
    [".exe", ".cmd"]
        .into_iter()
        .map(|ext| OsString::from_iter([path.as_os_str(), std::ffi::OsStr::new(ext)]).into())
        .collect()
}

/// The installed CLI: the instance's path, the driver's variable, `PATH`,
/// then `~/.local/bin`. Nothing is installed or downloaded.
fn resolve(instance: &Instance, vars: &Vars) -> Option<PathBuf> {
    let env = |name: &str| value(vars, name);
    let on_path = |name: &Path| {
        std::env::split_paths(env("PATH")?)
            .map(|dir| dir.join(name))
            .find(|p| p.is_absolute() && executable(p))
    };
    if let Some(path) = &instance.binary_path {
        // A bare name is looked up as a shell does.
        if path.components().count() == 1 && path.is_relative() {
            return bare_names(path, cfg!(windows))
                .into_iter()
                .find_map(|name| on_path(&name));
        }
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

fn launch(instance: &Instance, launch_args: Vec<String>, mut env: Vars) -> Option<Launch> {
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
        launch_args,
    })
}

/// External MCP registration uses the same CLI lookup and child environment.
pub fn codex_cli(shell: &ShellEnvironment) -> Option<Codex> {
    let cli = launch(
        &Instance::slot(Driver::Codex, "codex"),
        Vec::new(),
        child_env(shell),
    )?;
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
    cwd: &Path,
) -> Result<Launch, Blocked> {
    if !instance.enabled {
        return Err(Blocked::Disabled);
    }
    let mut configured_secrets = Vec::new();
    let arguments = if instance.launch_args_secret {
        match secrets.get(&instance.id, store::LAUNCH_ARGS, instance.launch_args_blob) {
            Secret::Value(value) => {
                configured_secrets.push(value.clone());
                value
            }
            Secret::Unavailable(failure) => return Err(Blocked::Storage(failure.to_string())),
            Secret::NotConfigured | Secret::NeedsReauthorization | Secret::Revoked => {
                return Err(Blocked::SecretArguments);
            }
        }
    } else {
        instance.launch_args.clone().unwrap_or_default()
    };
    let arguments =
        split_args(&arguments).ok_or(Blocked::Refused("dialogs.agentAssistant.unmatchedQuote"))?;
    if instance.launch_args_secret {
        for arg in &arguments {
            if let Some((_, val)) = arg.split_once('=') {
                configured_secrets.push(val.to_owned());
            } else if !arg.starts_with('-') {
                configured_secrets.push(arg.clone());
            }
        }
    }
    let mut env = child_env(shell);
    for entry in &instance.environment {
        let value = if entry.secret {
            match secrets.get(
                &instance.id,
                &store::env_field(&entry.name),
                entry.legacy_blob,
            ) {
                Secret::Value(value) => {
                    configured_secrets.push(value.clone());
                    value
                }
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
    home::apply(instance, shell, cwd, &mut env)?;
    if account::has_secret_home(instance)
        && let Some(expanded) = value(&env, account::home_var(instance.driver))
    {
        configured_secrets.push(expanded.to_string_lossy().into_owned());
    }
    super::register_secrets(&configured_secrets);
    let mut instance = instance.clone();
    if let Some(path) = &instance.binary_path {
        instance.binary_path = Some(home::expand(path, shell)?);
    }
    let cli = launch(&instance, arguments, env).ok_or(Blocked::Missing)?;
    if cli.missing_node() {
        return Err(Blocked::MissingNode);
    }
    Ok(cli)
}

/// Shell-like words (`tokenizeLaunchArgs`): whitespace separates, quotes
/// group and a backslash escapes, without expansion. `None`: a quote is open.
pub fn split_args(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut any = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '"' | '\'') => {
                quote = Some(c);
                any = true;
            }
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\')
                if chars
                    .peek()
                    .is_some_and(|c| matches!(c, '"' | '\\' | '$' | '`')) =>
            {
                word.extend(chars.next());
            }
            // Windows paths keep their backslashes.
            (None, '\\') if !cfg!(windows) && chars.peek().is_some() => {
                word.extend(chars.next());
                any = true;
            }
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
    quote.is_none().then_some(words)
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
    fn process_id(&self) -> Option<u32>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolOutcome {
    Completed,
    Failed,
    Interrupted,
    Unconfirmed,
}

/// What a provider reports. Each event belongs to the conversation that
/// owns the channel; the chat drops it once that conversation is gone.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The chat's own: this turn was stopped, and the provider did not confirm it in time.
    StopUnconfirmed(u64),
    /// Claude does not have the session to resume any more and has not read the message.
    SessionLost,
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
    Tool {
        call: Option<String>,
        name: String,
        action: Option<String>,
        target: Option<String>,
        dry_run: bool,
    },
    /// A tool call returned: the turn goes on without it.
    ToolDone {
        call: Option<String>,
        outcome: ToolOutcome,
    },
    /// The provider waits to repeat a request; `None` once the request goes through.
    Retrying(Option<Retry>),
    Done,
    Interrupted,
    Failed(String),
    Exited(String),
}

/// Which repeat of a request a provider is at, and the HTTP status that caused it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retry {
    pub attempt: u64,
    pub max: u64,
    pub status: Option<u64>,
}

pub struct Start<'a> {
    pub launch: Launch,
    pub cwd: &'a Path,
    /// Whoever started the process may end it here, also while it is not answering.
    pub within: &'a Children,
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

/// What a CLI reports about itself without a conversation.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub models: Vec<Model>,
    pub auth: account::Auth,
    pub email: Option<String>,
}

/// Reads the instance's model catalog and login from its CLI without starting a
/// conversation: no MCP server, token or document is involved. Runs only
/// when the user opens the model choice.
pub fn probe(
    driver: Driver,
    launch: Launch,
    cwd: &Path,
    within: &Children,
) -> Result<Report, String> {
    match driver {
        Driver::Codex => codex::probe(launch, cwd, within),
        Driver::Claude => claude::probe(launch, cwd, within),
        Driver::Pi => pi::probe(launch, cwd, within),
    }
}

/// `ASSISTANT_ROLE_PROMPT`, captured with the MCP contract.
pub fn role_prompt() -> &'static str {
    &crate::assistant::mcp::contract().role_prompt
}

/// The role prompt as an argument, on one line. On Windows npm installs a CLI as a command file, and
/// `cmd.exe` drops the rest of the command after a line break.
fn role_argument() -> String {
    role_prompt().replace('\n', " ")
}

/// Document/tab target for an allowlisted whole-artifact write. Returns `None`
/// for non-allowlisted actions, non-object arguments, or conflicting tab IDs.
pub(crate) fn action_target(action: &str, args: &serde_json::Value) -> Option<String> {
    if !crate::assistant::mcp::can_settle_write(action) {
        return None;
    }
    let map = args.as_object()?;
    let outer_tab = map.get("tabId").and_then(|v| v.as_str()).map(str::trim);
    let inner_tab = map
        .get("input")
        .and_then(|i| i.get("tabId"))
        .and_then(|v| v.as_str())
        .map(str::trim);
    if let (Some(a), Some(b)) = (outer_tab, inner_tab)
        && a != b
    {
        return None;
    }
    let window = map
        .get("windowId")
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| (n as u64).to_string())
        .unwrap_or_default();
    let tab = outer_tab.or(inner_tab).unwrap_or_default();
    Some(format!("{window}|{tab}"))
}

pub(crate) fn tool_event(call: Option<&str>, raw: &str, args: &serde_json::Value) -> Event {
    let name = raw.rsplit("__").next().unwrap_or(raw).to_owned();
    let dry_run = name == "evb_run_action" && args["dryRun"] == true;
    let action = (name == "evb_run_action" && !dry_run)
        .then(|| args["id"].as_str().and_then(super::mcp::capability_info))
        .flatten()
        .map(|(id, _)| id.to_owned());
    let target = action.as_deref().and_then(|id| action_target(id, args));
    Event::Tool {
        call: call.map(str::to_owned),
        name,
        action,
        target,
        dry_run,
    }
}

fn result_payload(value: &serde_json::Value) -> Option<serde_json::Value> {
    if value["structuredContent"].is_object() {
        return Some(value["structuredContent"].clone());
    }
    let parse = |s: &str| {
        serde_json::from_str::<serde_json::Value>(s)
            .ok()
            .filter(serde_json::Value::is_object)
    };
    if let Some(text) = value.as_str().or_else(|| value["content"].as_str()) {
        return parse(text);
    }
    value
        .as_array()
        .or_else(|| value["content"].as_array())?
        .iter()
        .filter_map(|b| b["text"].as_str())
        .find_map(parse)
}

pub(crate) fn tool_done_event(
    call: Option<&str>,
    is_error: Option<bool>,
    status: Option<&str>,
    result: &serde_json::Value,
) -> Event {
    let payload = result_payload(result);
    let p = payload.as_ref();
    let outcome = if matches!(
        status,
        Some("cancelled" | "canceled" | "interrupted" | "aborted")
    ) || p.is_some_and(|d| {
        d["ocr"]["outcome"] == "cancelled" || d["cancelled"] == true || d["stopped"] == true
    }) {
        ToolOutcome::Interrupted
    } else if is_error == Some(true)
        || matches!(status, Some("failed" | "error"))
        || p.is_some_and(|d| d["ok"] == false || d["blocked"] == true)
    {
        ToolOutcome::Failed
    } else if p.is_some_and(|d| {
        d["recoveredChangesNotWritten"] == true
            || d["pendingChangesAfterSave"] == true
            || d["partial"] == true
            || d["unconfirmed"] == true
    }) {
        ToolOutcome::Unconfirmed
    } else if is_error == Some(false) || status == Some("completed") {
        ToolOutcome::Completed
    } else {
        ToolOutcome::Unconfirmed
    };
    Event::ToolDone {
        call: call.map(str::to_owned),
        outcome,
    }
}

#[cfg(all(test, unix))]
pub mod double;
#[cfg(test)]
mod tests;
