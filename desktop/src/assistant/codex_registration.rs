//! The External MCP entry in the user's Codex configuration, as
//! `codexMcpIntegration.ts` writes it. Enabling External MCP, after the user
//! confirms, registers EVB's server with `codex mcp add` in Electron's exact
//! launch shape: this executable, the old `app.asar` proxy path as its one
//! argument and `ELECTRON_RUN_AS_NODE=1`. The native executable recognizes
//! that invocation (`proxy.rs`), so one registration serves the native build
//! and a return to the Electron build at the same path.
//!
//! The token never appears in argv: `mcp add` receives a placeholder, which
//! is then replaced in `config.toml` through a staged file renamed over the
//! original, so a failure cannot truncate the user's other servers. Removal
//! happens only for an entry that still matches EVB's own launch exactly; a
//! user-edited entry is left alone and reported as needing repair.
use std::{
    ffi::OsString,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const PLACEHOLDER: &str = "__EVB_MCP_TOKEN_PLACEHOLDER__";
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_OUTPUT: usize = 256 * 1024;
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

pub struct Codex {
    pub program: PathBuf,
    /// The environment the CLI runs with; `CODEX_HOME` selects its configuration.
    pub env: Vec<(OsString, OsString)>,
}

struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}

fn redact(text: &str, token: &str) -> String {
    if token.is_empty() {
        text.to_owned()
    } else {
        text.replace(token, "<redacted>")
    }
}

impl Codex {
    fn run(&self, args: &[&str]) -> Result<Output, String> {
        self.run_for(args, TIMEOUT)
    }

    fn run_for(&self, args: &[&str], timeout: Duration) -> Result<Output, String> {
        let deadline = Instant::now() + timeout;
        let timeout_error =
            || format!("Codex did not finish within {} seconds.", timeout.as_secs());
        let mut child = Command::new(&self.program)
            .args(args)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Codex could not start: {e}"))?;
        let collect = |reader: Box<dyn Read + Send>| {
            let (sender, receiver) = std::sync::mpsc::channel();
            crate::worker::builder("evb-codex-output").spawn(move || {
                let mut buffer = Vec::new();
                let _ = reader.take(MAX_OUTPUT as u64).read_to_end(&mut buffer);
                let _ = sender.send(buffer);
            })?;
            Ok::<_, std::io::Error>(receiver)
        };
        let stdout = collect(Box::new(child.stdout.take().expect("piped")));
        let stderr = collect(Box::new(child.stderr.take().expect("piped")));
        let (stdout, stderr) = match (stdout, stderr) {
            (Ok(stdout), Ok(stderr)) => (stdout, stderr),
            (Err(error), _) | (_, Err(error)) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Codex output cannot be read: {error}"));
            }
        };
        let status = loop {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(timeout_error());
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error.to_string());
                }
            }
        };
        let receive = |stream: std::sync::mpsc::Receiver<Vec<u8>>| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(timeout_error());
            }
            stream.recv_timeout(remaining).map_err(|_| timeout_error())
        };
        let stdout = receive(stdout)?;
        let stderr = receive(stderr)?;
        Ok(Output {
            ok: status.success(),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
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

    pub fn state(&self, name: &str, launch: &Launch, token: &str) -> Result<State, String> {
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
            && env["EVB_MCP_TOKEN"].as_str() == Some(token);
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

    /// Registers EVB's server. The user confirmed; an entry by the same name is replaced.
    pub fn register(&self, name: &str, launch: &Launch, token: &str) -> Result<(), String> {
        if self.state(name, launch, token)? != State::Missing {
            self.remove(name, token)?;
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
        Ok(())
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
        crate::store::fsio::write_atomic(
            &path,
            config.replacen(&placeholder, &replacement, 1).as_bytes(),
        )
        .map_err(|e| format!("Codex settings: {e}"))
    }

    /// Removes EVB's entry only while it is exactly EVB's; returns the state left.
    pub fn unregister(&self, name: &str, launch: &Launch, token: &str) -> Result<State, String> {
        match self.state(name, launch, token)? {
            State::Configured => {
                self.remove(name, token)?;
                Ok(State::Missing)
            }
            other => Ok(other),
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
        assert_eq!(output.stdout, "out");
        assert_eq!(output.stderr, "err");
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
            codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Missing
        );
        codex.register("evb_viewer", &launch, &token).unwrap();
        assert_eq!(
            codex.state("evb_viewer", &launch, &token).unwrap(),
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
            codex.state("evb_viewer", &launch, &token).unwrap(),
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

    #[cfg(unix)]
    #[test]
    fn refused_thread_fails_the_command_and_ends_it() {
        let codex = Codex {
            program: "/bin/sleep".into(),
            env: Vec::new(),
        };
        let started = Instant::now();
        let error = crate::worker::refusal::during(|| codex.run_for(&["30"], TIMEOUT).err());
        assert!(error.unwrap().contains("cannot be read"));
        assert!(started.elapsed() < Duration::from_secs(20));
    }
}
