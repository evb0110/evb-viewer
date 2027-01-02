//! The External MCP entry in the user's Codex configuration. Enabling External
//! MCP, after the user confirms, registers EVB's server with `codex mcp add`
//! using this executable and `--mcp-proxy`.
//!
//! The token never appears in argv: `mcp add` receives a placeholder, which
//! is then replaced in `config.toml` through a staged file renamed over the
//! original, so a failure cannot truncate the user's other servers. Enable,
//! Repair, and Disable only modify or remove an entry when `config.toml`
//! parses cleanly and the entry still matches EVB's own plain generated shape
//! (no comments, custom options, extra env keys, or ambiguous structure); any
//! hand-changed or unreadable configuration is left untouched and explained.
use super::process::{Finished, Provider, Spec};
use std::{
    ffi::{OsStr, OsString},
    ops::Range,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};
use toml_edit::{Decor, Document, Item, Key, RawString, Value};

const PLACEHOLDER: &str = "__EVB_MCP_TOKEN_PLACEHOLDER__";
const TIMEOUT: Duration = Duration::from_secs(15);
pub const INSTALL_URL: &str = "https://developers.openai.com/codex/app";

/// How a client launches EVB's stdio proxy.
#[derive(Clone, Debug, PartialEq)]
pub struct Launch {
    pub command: PathBuf,
    pub args: Vec<String>,
    pub url: String,
}

/// Native launch shape for this installation: the installed `evb-viewer-next`
/// executable with its `--mcp-proxy` argument (no Electron or `app.asar` paths).
pub fn launch(exe: &Path, url: &str) -> Launch {
    Launch {
        command: exe.to_owned(),
        args: vec![super::proxy::NATIVE_ARG.to_owned()],
        url: url.to_owned(),
    }
}

/// The shell-ready setup commands and the Cursor JSON of the setup guide,
/// using the native executable and `--mcp-proxy` per platform.
pub fn snippets(name: &str, launch: &Launch, token: &str) -> [(&'static str, String); 3] {
    let quote = |value: &str| {
        if cfg!(windows) {
            format!("\"{}\"", value.replace('"', "\\\""))
        } else {
            format!("'{}'", value.replace('\'', "'\\''"))
        }
    };
    let command = |prefix: &[&str], flag: &str| {
        let mut parts: Vec<String> = prefix.iter().map(|p| (*p).to_owned()).collect();
        parts.push(quote(name));
        for env in [
            format!("EVB_MCP_URL={}", launch.url),
            format!("EVB_MCP_TOKEN={token}"),
        ] {
            parts.push(flag.to_owned());
            parts.push(quote(&env));
        }
        parts.push("--".into());
        parts.push(quote(&launch.command.to_string_lossy()));
        parts.extend(launch.args.iter().map(|a| quote(a)));
        parts.join(" ")
    };
    let cursor = serde_json::json!({"mcpServers": {name: {
        "command": launch.command.to_string_lossy(),
        "args": launch.args,
        "env": {"EVB_MCP_URL": launch.url, "EVB_MCP_TOKEN": token},
    }}});
    [
        ("codex", command(&["codex", "mcp", "add"], "--env")),
        (
            "claude",
            command(&["claude", "mcp", "add", "--scope", "user"], "-e"),
        ),
        (
            "cursor",
            serde_json::to_string_pretty(&cursor).unwrap_or_default(),
        ),
    ]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Missing,
    Configured,
    /// An entry by that name that is not EVB's launch: the user's to repair.
    Mismatched,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterOutcome {
    /// Entry is registered (newly created, repaired, or an already-matching custom entry left as is).
    Configured,
    /// Existing entry could not be confirmed as an unmodified EVB entry, so `config.toml` was left untouched.
    KeptCustom,
}

#[derive(Debug, PartialEq, Eq)]
enum ConfigEntry {
    Missing,
    PlainEvb,
    Ambiguous,
}

fn raw_has_comment(raw: &RawString, src: &str) -> bool {
    raw.span().is_some_and(|r| src[r].contains('#'))
}

fn decor_has_comment(decor: &Decor, src: &str) -> bool {
    decor.prefix().is_some_and(|r| raw_has_comment(r, src))
        || decor.suffix().is_some_and(|r| raw_has_comment(r, src))
}

fn key_has_comment(key: &Key, src: &str) -> bool {
    decor_has_comment(key.leaf_decor(), src) || decor_has_comment(key.dotted_decor(), src)
}

fn span_end(decor: &Decor, span: Option<Range<usize>>) -> usize {
    let body = span.map_or(0, |r| r.end);
    let suffix = decor
        .suffix()
        .and_then(RawString::span)
        .map_or(0, |r| r.end);
    body.max(suffix)
}

fn has_trailing_comment(src: &str, end: usize) -> bool {
    let Some(rest) = src.get(end..) else {
        return true;
    };
    let has_next_table = rest.lines().any(|l| l.trim_start().starts_with('['));
    for line in rest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            return true;
        }
        if trimmed.starts_with('[') || (has_next_table && trimmed.is_empty()) {
            return false;
        }
    }
    false
}

fn is_evb_command(cmd: &str, launch: &Launch) -> bool {
    if Path::new(cmd) == launch.command {
        return true;
    }
    let absolute = cmd.starts_with('/')
        || (cmd.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && cmd.get(1..3).is_some_and(|s| s == ":\\" || s == ":/"));
    let Some(name) = absolute.then(|| cmd.rsplit(['/', '\\']).next()).flatten() else {
        return false;
    };
    matches!(
        name.to_ascii_lowercase().as_str(),
        "evb-viewer-next"
            | "evb-viewer-next.exe"
            | "evb-viewer"
            | "evb-viewer.exe"
            | "evb viewer"
            | "evb viewer.exe"
            | "evb viewer next"
            | "evb viewer next.exe"
    )
}

fn is_evb_url(url: &str, launch: &Launch) -> bool {
    url == launch.url
        || url.strip_prefix("http://127.0.0.1:").is_some_and(|port| {
            !port.is_empty()
                && !port.starts_with('0')
                && port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok()
        })
}

fn inspect_document(src: &str, name: &str, launch: &Launch, token: &str) -> ConfigEntry {
    let Ok(doc) = Document::parse(src) else {
        return ConfigEntry::Ambiguous;
    };
    let servers = match doc.as_table().get("mcp_servers") {
        None => return ConfigEntry::Missing,
        Some(Item::Table(table)) => table,
        Some(Item::Value(Value::InlineTable(t))) if !t.contains_key(name) => {
            return ConfigEntry::Missing;
        }
        Some(_) => return ConfigEntry::Ambiguous,
    };
    let Some((entry_key, entry_item)) = servers.get_key_value(name) else {
        return ConfigEntry::Missing;
    };
    let Item::Table(entry) = entry_item else {
        return ConfigEntry::Ambiguous;
    };
    if entry.is_dotted()
        || entry.is_implicit()
        || key_has_comment(entry_key, src)
        || decor_has_comment(entry.decor(), src)
    {
        return ConfigEntry::Ambiguous;
    }

    let (mut has_command, mut has_url, mut has_token) = (false, false, false);
    let mut args: Option<Vec<OsString>> = None;
    let mut run_as_node: Option<&str> = None;
    let mut max_end = span_end(entry.decor(), entry.span());

    for (k, _) in entry.iter() {
        let Some((key, item)) = entry.get_key_value(k) else {
            return ConfigEntry::Ambiguous;
        };
        if key_has_comment(key, src) {
            return ConfigEntry::Ambiguous;
        }
        match (k, item) {
            ("command", Item::Value(Value::String(v)))
                if !decor_has_comment(v.decor(), src) && is_evb_command(v.value(), launch) =>
            {
                max_end = max_end.max(span_end(v.decor(), v.span()));
                has_command = true;
            }
            ("args", Item::Value(Value::Array(arr)))
                if !decor_has_comment(arr.decor(), src)
                    && !raw_has_comment(arr.trailing(), src) =>
            {
                let mut parsed = Vec::with_capacity(arr.len());
                for elem in arr.iter() {
                    let Value::String(v) = elem else {
                        return ConfigEntry::Ambiguous;
                    };
                    if decor_has_comment(v.decor(), src) {
                        return ConfigEntry::Ambiguous;
                    }
                    parsed.push(OsString::from(v.value()));
                }
                max_end = max_end.max(span_end(arr.decor(), arr.span()));
                args = Some(parsed);
            }
            ("enabled", Item::Value(Value::Boolean(v)))
                if *v.value() && !decor_has_comment(v.decor(), src) =>
            {
                max_end = max_end.max(span_end(v.decor(), v.span()));
            }
            ("env", Item::Table(env))
                if !env.is_dotted()
                    && !env.is_implicit()
                    && !decor_has_comment(env.decor(), src) =>
            {
                max_end = max_end.max(span_end(env.decor(), env.span()));
                for (ek, _) in env.iter() {
                    let Some((ekey, Item::Value(Value::String(v)))) = env.get_key_value(ek) else {
                        return ConfigEntry::Ambiguous;
                    };
                    if key_has_comment(ekey, src) || decor_has_comment(v.decor(), src) {
                        return ConfigEntry::Ambiguous;
                    }
                    max_end = max_end.max(span_end(v.decor(), v.span()));
                    match ek {
                        "EVB_MCP_URL" if is_evb_url(v.value(), launch) => has_url = true,
                        "EVB_MCP_TOKEN"
                            if v.value() == token
                                || super::token::is_token(v.value())
                                || v.value() == PLACEHOLDER =>
                        {
                            has_token = true;
                        }
                        "ELECTRON_RUN_AS_NODE" => run_as_node = Some(v.value()),
                        _ => return ConfigEntry::Ambiguous,
                    }
                }
            }
            _ => return ConfigEntry::Ambiguous,
        }
    }

    let Some(args) = args else {
        return ConfigEntry::Ambiguous;
    };
    let recognized = match run_as_node {
        None => super::proxy::recognized(&args, None),
        Some("1") => {
            super::proxy::recognized(&args, Some(OsStr::new("1")))
                && matches!(args.as_slice(), [script] if evb_updater::mcp_proxy::is_legacy_script(script))
        }
        Some(_) => false,
    };
    if !has_command || !has_url || !has_token || !recognized || has_trailing_comment(src, max_end) {
        return ConfigEntry::Ambiguous;
    }
    ConfigEntry::PlainEvb
}

pub struct Codex {
    pub program: PathBuf,
    /// The environment the CLI runs with; `CODEX_HOME` selects its configuration.
    pub env: Vec<(OsString, OsString)>,
}

fn redact(text: &str, token: &str) -> String {
    if token.is_empty() {
        text.to_owned()
    } else {
        text.replace(token, "<redacted>")
    }
}

impl Codex {
    fn run(&self, args: &[&str]) -> Result<Finished, String> {
        self.run_for(args, TIMEOUT)
    }

    /// The CLI from npm is a script that starts the real one. At the deadline all of it ends:
    /// otherwise it could still change the configuration after the user was told that it failed.
    fn run_for(&self, args: &[&str], timeout: Duration) -> Result<Finished, String> {
        let deadline = Instant::now() + timeout;
        let mut env = self.env.clone();
        env.push(("NO_COLOR".into(), "1".into()));
        let (lines, received) = mpsc::channel();
        let cli = Provider::spawn(
            Spec {
                diagnostics: Default::default(),
                program: &self.program,
                args: args.iter().map(Into::into).collect(),
                env,
                cwd: Path::new("."),
                // Quit does not end it: it may be writing the user's configuration.
                within: None,
            },
            lines,
        )
        .map_err(|e| format!("Codex could not start: {e}"))?;
        cli.finish(&received, deadline)
            .ok_or_else(|| format!("Codex did not finish within {} seconds.", timeout.as_secs()))
    }

    fn config_path(&self) -> PathBuf {
        let home = self
            .env
            .iter()
            .find(|(k, _)| k == "CODEX_HOME")
            .map(|(_, v)| PathBuf::from(v))
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| {
                self.env
                    .iter()
                    .find(|(k, _)| k == "HOME" || k == "USERPROFILE")
                    .map(|(_, v)| PathBuf::from(v).join(".codex"))
            })
            .unwrap_or_else(|| PathBuf::from(".codex"));
        home.join("config.toml")
    }

    pub fn state(&self, name: &str, launch: &Launch, token: Option<&str>) -> Result<State, String> {
        let output = self.run(&["mcp", "get", name, "--json"])?;
        if !output.ok {
            return Ok(State::Missing);
        }
        let config: serde_json::Value = serde_json::from_str(&output.stdout).unwrap_or_default();
        let transport = &config["transport"];
        let env = &transport["env"];
        let args: Vec<&str> = transport["args"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str())
            .collect();
        let ours = config["enabled"] == true
            && transport["type"] == "stdio"
            && transport["command"].as_str() == Some(&*launch.command.to_string_lossy())
            && args == launch.args.iter().map(String::as_str).collect::<Vec<_>>()
            && env["EVB_MCP_URL"].as_str() == Some(launch.url.as_str())
            && token.is_some_and(|key| env["EVB_MCP_TOKEN"].as_str() == Some(key));
        Ok(if ours {
            State::Configured
        } else {
            State::Mismatched
        })
    }

    fn remove(&self, name: &str, token: &str) -> Result<(), String> {
        let output = self.run(&["mcp", "remove", name])?;
        if output.ok {
            return Ok(());
        }
        let detail = redact(
            format!("{}\n{}", output.stderr, output.stdout).trim(),
            token,
        );
        Err(if detail.is_empty() {
            "Codex MCP registration removal failed.".into()
        } else {
            detail
        })
    }

    fn inspect_config(&self, name: &str, launch: &Launch, token: &str) -> ConfigEntry {
        match std::fs::read_to_string(self.config_path()) {
            Ok(text) => inspect_document(&text, name, launch, token),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => ConfigEntry::Missing,
            Err(_) => ConfigEntry::Ambiguous,
        }
    }

    /// Registers or repairs EVB's server when no entry exists or the existing entry is
    /// strictly EVB's plain generated shape. Hand-edited, commented, or unreadable
    /// entries are left untouched.
    pub fn register(
        &self,
        name: &str,
        launch: &Launch,
        token: &str,
    ) -> Result<RegisterOutcome, String> {
        let cli = self.state(name, launch, Some(token))?;
        match (cli, self.inspect_config(name, launch, token)) {
            (State::Missing, ConfigEntry::Missing) => {}
            (State::Configured, ConfigEntry::PlainEvb) => {
                return Ok(RegisterOutcome::Configured);
            }
            (State::Mismatched, ConfigEntry::PlainEvb) => {
                self.remove(name, token)?;
            }
            (State::Configured, ConfigEntry::Ambiguous | ConfigEntry::Missing) => {
                return Ok(RegisterOutcome::Configured);
            }
            (
                State::Mismatched | State::Missing,
                ConfigEntry::Ambiguous | ConfigEntry::Missing | ConfigEntry::PlainEvb,
            ) => {
                return Ok(RegisterOutcome::KeptCustom);
            }
        }
        let url = format!("EVB_MCP_URL={}", launch.url);
        let placeholder = format!("EVB_MCP_TOKEN={PLACEHOLDER}");
        let command = launch.command.to_string_lossy().into_owned();
        let mut args = vec![
            "mcp",
            "add",
            name,
            "--env",
            &url,
            "--env",
            &placeholder,
            "--",
            &command,
        ];
        args.extend(launch.args.iter().map(String::as_str));
        let output = self.run(&args)?;
        if !output.ok {
            let detail = redact(output.stderr.trim(), token);
            let detail = if detail.is_empty() {
                redact(output.stdout.trim(), token)
            } else {
                detail
            };
            return Err(if detail.is_empty() {
                "Codex MCP registration failed.".into()
            } else {
                detail
            });
        }
        if let Err(error) = self.persist_token(token) {
            // A registration that still holds the placeholder cannot authenticate.
            let _ = self.remove(name, token);
            return Err(error);
        }
        Ok(RegisterOutcome::Configured)
    }

    fn persist_token(&self, token: &str) -> Result<(), String> {
        let path = self.config_path();
        let config = std::fs::read_to_string(&path).map_err(|e| format!("Codex settings: {e}"))?;
        let placeholder = format!(
            "EVB_MCP_TOKEN = {}",
            serde_json::to_string(PLACEHOLDER).unwrap_or_default()
        );
        if config.matches(&placeholder).count() != 1 {
            return Err(
                "Codex MCP registration did not produce exactly one token placeholder.".into(),
            );
        }
        let replacement = format!(
            "EVB_MCP_TOKEN = {}",
            serde_json::to_string(token).unwrap_or_default()
        );
        crate::store::fsio::write_atomic_on_drive(
            &path,
            config.replacen(&placeholder, &replacement, 1).as_bytes(),
        )
        .map_err(|e| format!("Codex settings: {e}"))
    }

    /// Removes EVB's entry only while it is strictly EVB's plain generated entry;
    /// hand-edited, commented, or unreadable configurations are left untouched.
    pub fn unregister(&self, name: &str, launch: &Launch, token: &str) -> Result<State, String> {
        match (
            self.state(name, launch, Some(token))?,
            self.inspect_config(name, launch, token),
        ) {
            (State::Configured, ConfigEntry::PlainEvb) => {
                self.remove(name, token)?;
                Ok(State::Missing)
            }
            (State::Missing, ConfigEntry::Missing) => Ok(State::Missing),
            _ => Ok(State::Mismatched),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn codex(home: &Path) -> Codex {
        Codex {
            program: crate::assistant::providers::double::fake_provider(),
            env: vec![
                ("CODEX_HOME".into(), home.into()),
                ("PATH".into(), "/bin:/usr/bin".into()),
            ],
        }
    }

    #[test]
    fn registration_timeout_covers_waiting_for_output() {
        let codex = Codex {
            program: PathBuf::from("/bin/sh"),
            env: vec![],
        };
        let result = codex.run_for(&["-c", "exec /bin/sleep 2"], Duration::from_millis(100));
        assert!(matches!(result, Err(error) if error.contains("did not finish within")));
    }

    #[test]
    fn registration_captures_both_streams_and_the_exit_status() {
        let codex = Codex {
            program: PathBuf::from("/bin/sh"),
            env: vec![],
        };
        let output = codex
            .run_for(
                &["-c", "printf out; printf err >&2; exit 3"],
                Duration::from_secs(5),
            )
            .unwrap();
        assert!(!output.ok);
        assert_eq!(output.stdout.trim(), "out");
        assert_eq!(output.stderr, "err");
    }

    fn assert_ends(pid: i32) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "it still runs");
    }

    /// The launcher from npm is a parent of the CLI that writes the configuration.
    #[test]
    fn a_timeout_also_ends_what_the_command_started() {
        let dir = tempfile::tempdir().unwrap();
        let started = dir.path().join("pid");
        let codex = Codex {
            program: PathBuf::from("/bin/sh"),
            env: vec![("STARTED".into(), started.clone().into())],
        };
        // A busy machine may need longer to start the second process.
        for timeout in [200, 1_000, 5_000, 20_000] {
            let result = codex.run_for(
                &["-c", "/bin/sleep 300 & echo $! > \"$STARTED\"; wait"],
                Duration::from_millis(timeout),
            );
            assert!(matches!(result, Err(error) if error.contains("did not finish within")));
            let pid = std::fs::read_to_string(&started).unwrap_or_default();
            if let Ok(pid) = pid.trim().parse() {
                return assert_ends(pid);
            }
        }
        panic!("the command never started its child");
    }

    /// What it leaves behind would hold its output, and with it the readers, for as long as it runs.
    #[test]
    fn a_finished_command_does_not_wait_for_what_it_left_running() {
        let codex = Codex {
            program: PathBuf::from("/bin/sh"),
            env: vec![],
        };
        let output = codex
            .run_for(&["-c", "/bin/sleep 300 & echo $!"], Duration::from_secs(60))
            .unwrap();
        assert!(output.ok);
        assert_ends(output.stdout.trim().parse().unwrap());
    }

    #[test]
    fn registers_unregisters_and_leaves_user_entries_alone() {
        let home = tempfile::tempdir().unwrap();
        let other = "[mcp_servers.github]\ncommand = \"gh-mcp\"\n";
        std::fs::write(home.path().join("config.toml"), other).unwrap();
        let codex = codex(home.path());
        let launch = launch(
            Path::new("/opt/EVB Viewer/evb-viewer-next"),
            "http://127.0.0.1:38671",
        );
        assert_eq!(launch.args, ["--mcp-proxy"]);
        let token = "a".repeat(64);
        assert_eq!(
            codex.state("evb_viewer", &launch, Some(&token)).unwrap(),
            State::Missing
        );
        assert_eq!(
            codex.register("evb_viewer", &launch, &token).unwrap(),
            RegisterOutcome::Configured
        );
        assert_eq!(
            codex.state("evb_viewer", &launch, Some(&token)).unwrap(),
            State::Configured
        );
        let config = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
        assert!(config.contains(other.trim()), "{config}");
        assert!(
            config.contains(&format!("EVB_MCP_TOKEN = \"{token}\""))
                && !config.contains(PLACEHOLDER)
        );
        // The token never reached the CLI's arguments.
        let calls = std::fs::read_to_string(home.path().join("calls.log")).unwrap();
        assert!(!calls.contains(&token), "{calls}");
        // A different token or URL is not ours: nothing is removed.
        assert_eq!(
            codex
                .unregister("evb_viewer", &launch, &"b".repeat(64))
                .unwrap(),
            State::Mismatched
        );
        assert_eq!(
            codex.state("evb_viewer", &launch, Some(&token)).unwrap(),
            State::Configured
        );
        assert_eq!(
            codex.unregister("evb_viewer", &launch, &token).unwrap(),
            State::Missing
        );
        assert_eq!(
            std::fs::read_to_string(home.path().join("config.toml"))
                .unwrap()
                .trim(),
            other.trim()
        );
    }

    #[test]
    fn preserves_custom_options_comments_and_unreadable_config_on_register_and_unregister() {
        let launch = launch(
            Path::new("/opt/EVB Viewer/evb-viewer-next"),
            "http://127.0.0.1:38671",
        );
        let token = "a".repeat(64);
        let old_token = "b".repeat(64);

        // 1. Matching EVB entry with custom timeouts and comments: kept untouched on both register and unregister.
        let matching_custom = format!(
            "# global comment\n[mcp_servers.github]\ncommand = \"gh\"\n\n# my EVB setup\n[mcp_servers.evb_viewer]\ncommand = \"/opt/EVB Viewer/evb-viewer-next\"\nargs = [\"--mcp-proxy\"]\nstartup_timeout_sec = 45\ntool_timeout_sec = 180 # big PDFs\n\n[mcp_servers.evb_viewer.env]\nEVB_MCP_URL = \"http://127.0.0.1:38671\"\nEVB_MCP_TOKEN = \"{token}\"\n"
        );
        let home = tempfile::tempdir().unwrap();
        let config_path = home.path().join("config.toml");
        std::fs::write(&config_path, &matching_custom).unwrap();
        let cli = codex(home.path());
        assert_eq!(
            cli.register("evb_viewer", &launch, &token).unwrap(),
            RegisterOutcome::Configured
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).unwrap(),
            matching_custom
        );
        assert_eq!(
            cli.unregister("evb_viewer", &launch, &token).unwrap(),
            State::Mismatched
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).unwrap(),
            matching_custom
        );

        // 2. Stale/mismatched custom entries (wrapper command, custom URL, custom token,
        // timeouts, comments including inside args, trailing comment, extra env,
        // enabled=false, non-EVB server, and broken TOML): never overwritten or deleted.
        let cases = [
            // Custom wrapper command keeping --mcp-proxy and valid env keys
            format!(
                "[mcp_servers.evb_viewer]\ncommand = \"/usr/local/bin/my-evb-wrapper\"\nargs = [\"--mcp-proxy\"]\n\n[mcp_servers.evb_viewer.env]\nEVB_MCP_URL = \"http://127.0.0.1:38671\"\nEVB_MCP_TOKEN = \"{token}\"\n"
            ),
            // Custom URL keeping EVB binary and --mcp-proxy
            format!(
                "[mcp_servers.evb_viewer]\ncommand = \"/opt/EVB Viewer/evb-viewer-next\"\nargs = [\"--mcp-proxy\"]\n\n[mcp_servers.evb_viewer.env]\nEVB_MCP_URL = \"http://localhost:38671/custom\"\nEVB_MCP_TOKEN = \"{token}\"\n"
            ),
            // Custom non-EVB token value
            "[mcp_servers.evb_viewer]\ncommand = \"/opt/EVB Viewer/evb-viewer-next\"\nargs = [\"--mcp-proxy\"]\n\n[mcp_servers.evb_viewer.env]\nEVB_MCP_URL = \"http://127.0.0.1:38671\"\nEVB_MCP_TOKEN = \"my-handwritten-token\"\n"
                .to_owned(),
            // Comment inside args element
            format!(
                "[mcp_servers.evb_viewer]\ncommand = \"/old/evb-viewer-next\"\nargs = [\n  \"--mcp-proxy\", # keep flag\n]\n\n[mcp_servers.evb_viewer.env]\nEVB_MCP_URL = \"http://127.0.0.1:38671\"\nEVB_MCP_TOKEN = \"{old_token}\"\n"
            ),
            // Custom timeout on stale entry
            format!(
                "[mcp_servers.evb_viewer]\ncommand = \"/old/evb-viewer-next\"\nargs = [\"--mcp-proxy\"]\ntool_timeout_sec = 180\n\n[mcp_servers.evb_viewer.env]\nEVB_MCP_URL = \"http://127.0.0.1:38671\"\nEVB_MCP_TOKEN = \"{old_token}\"\n"
            ),
            // Inline comment on stale entry
            format!(
                "[mcp_servers.evb_viewer]\ncommand = \"/old/evb-viewer-next\" # custom\nargs = [\"--mcp-proxy\"]\n\n[mcp_servers.evb_viewer.env]\nEVB_MCP_URL = \"http://127.0.0.1:38671\"\nEVB_MCP_TOKEN = \"{old_token}\"\n"
            ),
            // Trailing comment attached at end of entry
            format!(
                "[mcp_servers.evb_viewer]\ncommand = \"/old/evb-viewer-next\"\nargs = [\"--mcp-proxy\"]\n\n[mcp_servers.evb_viewer.env]\nEVB_MCP_URL = \"http://127.0.0.1:38671\"\nEVB_MCP_TOKEN = \"{old_token}\"\n# keep this note\n"
            ),
            // Extra env variable
            format!(
                "[mcp_servers.evb_viewer]\ncommand = \"/old/evb-viewer-next\"\nargs = [\"--mcp-proxy\"]\n\n[mcp_servers.evb_viewer.env]\nEVB_MCP_URL = \"http://127.0.0.1:38671\"\nEVB_MCP_TOKEN = \"{old_token}\"\nCUSTOM_FLAG = \"1\"\n"
            ),
            // Explicitly disabled by user
            format!(
                "[mcp_servers.evb_viewer]\nenabled = false\ncommand = \"/opt/EVB Viewer/evb-viewer-next\"\nargs = [\"--mcp-proxy\"]\n\n[mcp_servers.evb_viewer.env]\nEVB_MCP_URL = \"http://127.0.0.1:38671\"\nEVB_MCP_TOKEN = \"{token}\"\n"
            ),
            // Non-EVB server under the same name
            "[mcp_servers.evb_viewer]\ncommand = \"/usr/local/bin/my-server\"\nargs = [\"--serve\"]\n"
                .to_owned(),
            // Invalid TOML syntax
            "[mcp_servers.evb_viewer\ncommand = \"broken\"\n".to_owned(),
        ];
        for raw in cases {
            let home = tempfile::tempdir().unwrap();
            let config_path = home.path().join("config.toml");
            std::fs::write(&config_path, &raw).unwrap();
            let cli = codex(home.path());
            assert_eq!(
                cli.register("evb_viewer", &launch, &token).unwrap(),
                RegisterOutcome::KeptCustom,
                "register should keep custom config:\n{raw}"
            );
            assert_eq!(std::fs::read_to_string(&config_path).unwrap(), raw);
            assert_eq!(
                cli.unregister("evb_viewer", &launch, &token).unwrap(),
                State::Mismatched,
                "unregister should keep custom config:\n{raw}"
            );
            assert_eq!(std::fs::read_to_string(&config_path).unwrap(), raw);
        }

        // 3. Unreadable config.toml (e.g. a directory instead of a file): never touched or deleted.
        let home = tempfile::tempdir().unwrap();
        let config_dir = home.path().join("config.toml");
        std::fs::create_dir(&config_dir).unwrap();
        let cli = codex(home.path());
        assert_eq!(
            cli.register("evb_viewer", &launch, &token).unwrap(),
            RegisterOutcome::KeptCustom
        );
        assert!(config_dir.is_dir());
        assert_eq!(
            cli.unregister("evb_viewer", &launch, &token).unwrap(),
            State::Mismatched
        );
        assert!(config_dir.is_dir());
    }

    #[test]
    fn repairs_plain_stale_native_and_legacy_evb_entries() {
        let launch = launch(
            Path::new("/opt/EVB Viewer/evb-viewer-next"),
            "http://127.0.0.1:38671",
        );
        let token = "a".repeat(64);
        let old_token = "b".repeat(64);
        let stale_cases = [
            // Plain stale native entry with comments on an unrelated server
            format!(
                "# GitHub MCP\n[mcp_servers.github]\ncommand = \"gh-mcp\"\n\n[mcp_servers.evb_viewer]\ncommand = \"/old/evb-viewer-next\"\nargs = [\"--mcp-proxy\"]\n\n[mcp_servers.evb_viewer.env]\nEVB_MCP_URL = \"http://127.0.0.1:39999\"\nEVB_MCP_TOKEN = \"{old_token}\"\n\n# Another server\n[mcp_servers.other]\ncommand = \"other\"\n"
            ),
            // Plain legacy Electron app.asar entry
            format!(
                "[mcp_servers.github]\ncommand = \"gh-mcp\"\n\n[mcp_servers.evb_viewer]\ncommand = \"/Applications/EVB Viewer.app/Contents/MacOS/EVB Viewer\"\nargs = [\"/Applications/EVB Viewer.app/Contents/Resources/app.asar/scripts/evb-mcp-proxy.mjs\"]\n\n[mcp_servers.evb_viewer.env]\nELECTRON_RUN_AS_NODE = \"1\"\nEVB_MCP_URL = \"http://127.0.0.1:38672\"\nEVB_MCP_TOKEN = \"{old_token}\"\n"
            ),
        ];
        for raw in stale_cases {
            let home = tempfile::tempdir().unwrap();
            let config_path = home.path().join("config.toml");
            std::fs::write(&config_path, &raw).unwrap();
            let cli = codex(home.path());
            assert_eq!(
                cli.register("evb_viewer", &launch, &token).unwrap(),
                RegisterOutcome::Configured,
                "plain stale EVB entry should repair:\n{raw}"
            );
            assert_eq!(
                cli.state("evb_viewer", &launch, Some(&token)).unwrap(),
                State::Configured
            );
            let updated = std::fs::read_to_string(&config_path).unwrap();
            assert!(updated.contains("[mcp_servers.github]"), "{updated}");
            assert!(updated.contains("--mcp-proxy"), "{updated}");
            assert!(updated.contains(&token) && !updated.contains(&old_token));
        }
    }

    #[test]
    fn native_launch_and_snippets_avoid_electron_and_asar_paths() {
        let launch = launch(
            Path::new("/Applications/EVB Viewer Next.app/Contents/MacOS/evb-viewer-next"),
            "http://127.0.0.1:38671",
        );
        assert_eq!(launch.args, ["--mcp-proxy"]);
        assert!(crate::assistant::proxy::recognized(
            &[launch.args[0].clone().into()],
            None
        ));
        let [(_, codex), (_, claude), (_, cursor)] = snippets("evb_viewer", &launch, "TOKEN");
        assert!(codex.starts_with("codex mcp add 'evb_viewer' --env 'EVB_MCP_URL="));
        assert!(codex.ends_with("'--mcp-proxy'"));
        assert!(claude.contains("--scope user 'evb_viewer' -e 'EVB_MCP_URL="));
        assert!(cursor.contains("\"EVB_MCP_TOKEN\": \"TOKEN\""));
        assert!(cursor.contains("\"--mcp-proxy\""));
        for text in [&codex, &claude, &cursor] {
            assert!(!text.contains("ELECTRON_RUN_AS_NODE"), "{text}");
            assert!(!text.contains("app.asar"), "{text}");
        }
    }
}
