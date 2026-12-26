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
use super::process::{Finished, Provider, Spec};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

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

    /// The CLI reports the transport but omits custom settings. Check the same
    /// entry on disk, including nested tables regardless of how keys are quoted.
    fn is_untouched(&self, name: &str, launch: &Launch, token: &str) -> bool {
        use toml_edit::{DocumentMut, Item};
        let Some(config) = std::fs::read_to_string(self.config_path())
            .ok()
            .and_then(|text| text.parse::<DocumentMut>().ok())
        else {
            return false;
        };
        let Some(server) = config
            .get("mcp_servers")
            .and_then(|s| s.get(name))
            .and_then(Item::as_table)
        else {
            return false;
        };
        let Some(env) = server.get("env").and_then(Item::as_table) else {
            return false;
        };
        let mut entry = DocumentMut::new();
        entry[name] = Item::Table(server.clone());
        server.len() == 3
            && env.len() == 2
            && server.get("command").and_then(Item::as_str)
                == Some(&*launch.command.to_string_lossy())
            && server
                .get("args")
                .and_then(Item::as_array)
                .is_some_and(|args| {
                    args.iter()
                        .map(|arg| arg.as_str())
                        .eq(launch.args.iter().map(|arg| Some(arg.as_str())))
                })
            && env.get("EVB_MCP_URL").and_then(Item::as_str) == Some(launch.url.as_str())
            && env.get("EVB_MCP_TOKEN").and_then(Item::as_str) == Some(token)
            && !entry.to_string().contains('#')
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
            State::Configured if !self.is_untouched(name, launch, token) => Ok(State::Mismatched),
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

    /// The Codex command shows none of these the way `state` reads it.
    #[test]
    fn an_entry_with_anything_of_the_user_in_it_stays() {
        let launch = launch(
            Path::new("/opt/EVB Viewer Next/evb-viewer-next"),
            "http://127.0.0.1:38673",
        );
        let (name, token) = ("evb_viewer_next", "a".repeat(64));
        for (line, with) in [
            (
                "[mcp_servers.evb_viewer_next.env]",
                "[mcp_servers.\"evb_viewer_next\".tools.read]\napproval_mode = \"approve\"\n[mcp_servers.evb_viewer_next.env]",
            ),
            ("args = ", "startup_timeout_sec = 30\nargs = "),
            ("args = ", "# needed for my books\nargs = "),
            ("[\"--mcp-proxy\"]", "[\"--mcp-proxy\"] # mine"),
            ("EVB_MCP_URL", "MY_OWN = \"1\"\nEVB_MCP_URL"),
            (
                "[mcp_servers.evb_viewer_next.env]",
                "[mcp_servers.evb_viewer_next.tools.evb_render]\napproval_mode = \"approve\"\n\n[mcp_servers.evb_viewer_next.env]",
            ),
        ] {
            let home = tempfile::tempdir().unwrap();
            let config = home.path().join("config.toml");
            let codex = codex(home.path());
            codex.register(name, &launch, &token).unwrap();
            let changed = std::fs::read_to_string(&config)
                .unwrap()
                .replacen(line, with, 1);
            assert!(changed.contains(with));
            std::fs::write(&config, &changed).unwrap();
            assert_eq!(
                codex.unregister(name, &launch, &token).unwrap(),
                State::Mismatched,
                "{with}"
            );
            assert_eq!(std::fs::read_to_string(&config).unwrap(), changed);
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
