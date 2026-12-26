//! The External MCP entry in the user's Codex `config.toml`.
//!
//! Enabling External MCP (after the user confirms) reads `$CODEX_HOME/config.toml`
//! (or `$HOME/.codex/config.toml`), validates it with `toml_edit`, and surgically
//! updates only EVB's `mcp_servers.<name>` entry through [`super::foreign_config`].
//! Every untouched byte (UTF-8 BOM, CRLF/LF line endings, comments, key order,
//! inline tables, dotted keys, and other entries) stays intact, symlinks and
//! permissions are preserved, broken TOML is refused with a clear reason, and
//! concurrent writes by other programs are detected before replacement and
//! retried instead of overwritten.
//!
//! Removal happens only while the entry still matches EVB's own launch and token
//! exactly; a user-edited entry is left alone and reported as needing repair.
use super::foreign_config::{self, Edit, Error};
use std::{
    ffi::{OsStr, OsString},
    ops::Range,
    path::{Path, PathBuf},
};
use toml_edit::{Document, InlineTable, Item, Value};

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

fn env_value<'a>(env: &'a [(OsString, OsString)], name: &str) -> Option<&'a OsStr> {
    env.iter()
        .rfind(|(key, _)| {
            if cfg!(windows) {
                key.eq_ignore_ascii_case(name)
            } else {
                key == name
            }
        })
        .map(|(_, v)| v.as_os_str())
}

impl Codex {
    fn config_path(&self) -> Result<PathBuf, Error> {
        if let Some(home) = env_value(&self.env, "CODEX_HOME") {
            let path = Path::new(home);
            if home.to_string_lossy().trim().is_empty() || !path.is_dir() {
                return Err(Error::Home);
            }
            return Ok(path.join("config.toml"));
        }
        let primary = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let home = env_value(&self.env, primary)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(dirs::home_dir)
            .ok_or(Error::Home)?;
        Ok(home.join(".codex/config.toml"))
    }

    pub fn state(&self, name: &str, launch: &Launch, token: &str) -> Result<State, Error> {
        let bytes = foreign_config::read_file(&self.config_path()?)?.unwrap_or_default();
        let (_, doc) = parse(&bytes)?;
        inspect(&doc, name, launch, token)
    }

    pub fn register(&self, name: &str, launch: &Launch, token: &str) -> Result<(), Error> {
        self.change(name, launch, token, true).map(drop)
    }

    pub fn unregister(&self, name: &str, launch: &Launch, token: &str) -> Result<State, Error> {
        self.change(name, launch, token, false)
    }

    fn change(&self, name: &str, launch: &Launch, token: &str, add: bool) -> Result<State, Error> {
        foreign_config::update_file(&self.config_path()?, |current| {
            let (bom, doc) = parse(current.unwrap_or_default())?;
            let state = inspect(&doc, name, launch, token)?;
            if add == (state == State::Configured) {
                return Ok(Edit::Keep(state));
            }
            let body = doc.raw();
            let mut edits = Vec::new();
            let output = if add {
                register_edits(&doc, name, launch, token, &mut edits)?;
                State::Configured
            } else {
                let entry = &doc["mcp_servers"][name];
                if !ours(entry) || !removal_edits(&doc, name, &mut edits)? {
                    return Ok(Edit::Keep(State::Mismatched));
                }
                State::Missing
            };
            let mut text = String::with_capacity(bom.len() + body.len() + 256);
            text.push_str(bom);
            edits.sort_by_key(|(span, _)| span.start);
            let mut pos = 0;
            for (span, replacement) in edits {
                text.push_str(body.get(pos..span.start).ok_or(Error::Invalid)?);
                text.push_str(&replacement);
                pos = span.end;
            }
            text.push_str(body.get(pos..).ok_or(Error::Invalid)?);
            let patched = &text[bom.len()..];
            let after = Document::parse(patched).map_err(|_| Error::Invalid)?;
            if inspect(&after, name, launch, token)? != output
                || unrelated(body, name, add)? != unrelated(patched, name, add)?
            {
                return Err(Error::Invalid);
            }
            Ok(Edit::Write {
                bytes: text.into_bytes(),
                output,
            })
        })
    }
}

fn parse(bytes: &[u8]) -> Result<(&str, Document<&str>), Error> {
    let text = std::str::from_utf8(bytes).map_err(|_| Error::Invalid)?;
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    Ok((
        &text[..text.len() - body.len()],
        Document::parse(body).map_err(|_| Error::Invalid)?,
    ))
}

fn inspect(doc: &Document<&str>, name: &str, launch: &Launch, token: &str) -> Result<State, Error> {
    let Some(servers) = doc.get("mcp_servers") else {
        return Ok(State::Missing);
    };
    let Some(entry) = servers.as_table_like().ok_or(Error::Invalid)?.get(name) else {
        return Ok(State::Missing);
    };
    let matches = entry.get("command").and_then(Item::as_str)
        == Some(launch.command.to_string_lossy().as_ref())
        && entry
            .get("args")
            .and_then(Item::as_array)
            .is_some_and(|args| {
                args.iter()
                    .map(Value::as_str)
                    .eq(launch.args.iter().map(|a| Some(a.as_str())))
            })
        && entry.get("env").is_some_and(|env| {
            env.get("EVB_MCP_URL").and_then(Item::as_str) == Some(&launch.url)
                && env.get("EVB_MCP_TOKEN").and_then(Item::as_str) == Some(token)
        })
        && entry
            .get("enabled")
            .is_none_or(|v| v.as_bool() == Some(true))
        && entry
            .get("type")
            .is_none_or(|v| v.as_str() == Some("stdio"))
        && entry.get("url").is_none();
    Ok(if matches {
        State::Configured
    } else {
        State::Mismatched
    })
}

// Being usable and being ours to delete are different questions.
fn ours(entry: &Item) -> bool {
    entry.as_table_like().is_some_and(|t| {
        t.iter()
            .all(|(k, _)| matches!(k, "command" | "args" | "env"))
    }) && entry
        .get("env")
        .and_then(Item::as_table_like)
        .is_some_and(|t| t.len() == 2)
}

// Compare by meaning, including the user's own options in our server and environment.
fn unrelated(body: &str, name: &str, add: bool) -> Result<toml::Table, Error> {
    let mut root = body.parse::<toml::Table>().map_err(|_| Error::Invalid)?;
    if let Some(servers) = root
        .get_mut("mcp_servers")
        .and_then(toml::Value::as_table_mut)
    {
        if add && let Some(entry) = servers.get_mut(name).and_then(toml::Value::as_table_mut) {
            entry.remove("command");
            entry.remove("args");
            if let Some(env) = entry.get_mut("env").and_then(toml::Value::as_table_mut) {
                env.remove("EVB_MCP_URL");
                env.remove("EVB_MCP_TOKEN");
                if env.is_empty() {
                    entry.remove("env");
                }
            }
            if entry.is_empty() {
                servers.remove(name);
            }
        } else if !add {
            servers.remove(name);
        }
        if servers.is_empty() {
            root.remove("mcp_servers");
        }
    }
    Ok(root)
}

// DocumentMut re-encodes CRLF and the final newline, and can regroup interleaved
// dotted keys. Use toml_edit's original spans, rendering only the changed values.
type Edits = Vec<(Range<usize>, String)>;

fn register_edits(
    doc: &Document<&str>,
    name: &str,
    launch: &Launch,
    token: &str,
    edits: &mut Edits,
) -> Result<(), Error> {
    let body = doc.raw();
    let nl = if body.contains("\r\n") { "\r\n" } else { "\n" };
    let mut env = InlineTable::new();
    env.insert("EVB_MCP_URL", Value::from(launch.url.as_str()));
    env.insert("EVB_MCP_TOKEN", Value::from(token));
    let mut wanted = InlineTable::new();
    wanted.insert(
        "command",
        Value::from(launch.command.to_string_lossy().as_ref()),
    );
    wanted.insert(
        "args",
        Value::Array(launch.args.iter().map(|a| a.as_str()).collect()),
    );
    wanted.insert("env", Value::InlineTable(env));
    let servers = doc.get("mcp_servers");
    let key = toml_edit::Key::new(name);
    if let Some(entry) = servers.and_then(|s| s.get(name)) {
        let mut parent = doc.as_item();
        let mut prefix = String::new();
        for (part, item) in [
            ("mcp_servers", servers.ok_or(Error::Invalid)?),
            (name, entry),
        ] {
            if explicit(item) {
                parent = item;
                prefix.clear();
            } else {
                prefix.push_str(&format!("{}.", toml_edit::Key::new(part)));
            }
        }
        if entry.get("enabled").and_then(Item::as_bool) == Some(false) {
            return Err(Error::Disabled);
        }
        repair_fields(body, entry, &wanted, (parent, prefix), nl, edits)?;
    } else if let Some(inline) = servers.and_then(Item::as_inline_table) {
        let start = inline.span().ok_or(Error::Invalid)?.start + 1;
        let comma = if inline.is_empty() { "" } else { "," };
        edits.push((start..start, format!("{key} = {wanted}{comma}")));
    } else {
        let end = body.len();
        let unterminated = !body.is_empty() && !body.ends_with('\n');
        let mut block = if unterminated {
            nl.to_owned()
        } else {
            String::new()
        };
        block.push_str(&format!("[mcp_servers.{key}]"));
        for (field, value) in &wanted {
            block.push_str(&format!("{nl}{field} = {value}"));
        }
        if !unterminated {
            block.push_str(nl);
        }
        edits.push((end..end, block));
    }
    Ok(())
}

fn explicit(item: &Item) -> bool {
    item.as_table().is_some_and(|t| !t.is_implicit())
        || item.as_inline_table().is_some_and(|t| !t.is_dotted())
}

fn repair_fields(
    body: &str,
    item: &Item,
    wanted: &InlineTable,
    (parent, prefix): (&Item, String),
    nl: &str,
    edits: &mut Edits,
) -> Result<(), Error> {
    let table = item.as_table_like().ok_or(Error::Invalid)?;
    let mut missing = Vec::new();
    for (key, value) in wanted {
        let Some(old) = table.get(key) else {
            missing.push(format!("{prefix}{key} = {value}"));
            continue;
        };
        if let Some(fields) = value.as_inline_table() {
            let anchor = if explicit(old) {
                (old, String::new())
            } else {
                (parent, format!("{prefix}{key}."))
            };
            repair_fields(body, old, fields, anchor, nl, edits)?;
        } else if !(old.as_str().is_some() && old.as_str() == value.as_str()
            || old
                .as_array()
                .zip(value.as_array())
                .is_some_and(|(a, b)| a.iter().map(Value::as_str).eq(b.iter().map(Value::as_str))))
        {
            let before = old.as_value().ok_or(Error::Invalid)?;
            if annotated(body, before) {
                return Err(Error::Unsafe);
            }
            edits.push((before.span().ok_or(Error::Invalid)?, value.to_string()));
        }
    }
    if !missing.is_empty() {
        let span = parent.span().ok_or(Error::Invalid)?;
        if let Some(t) = parent.as_inline_table() {
            let at = span.start + 1;
            let comma = if t.is_empty() { "" } else { "," };
            edits.push((at..at, format!("{}{comma}", missing.join(", "))));
        } else {
            let at = if span.is_empty() {
                0
            } else {
                line_end(body, span.end)
            };
            let before = if at > 0 && !body[..at].ends_with('\n') {
                nl
            } else {
                ""
            };
            edits.push((at..at, format!("{before}{}{nl}", missing.join(nl))));
        }
    }
    Ok(())
}

fn line_end(body: &str, end: usize) -> usize {
    body[end..].find('\n').map_or(body.len(), |n| end + n + 1)
}

// Only look between parsed values. A '#' in a quoted path is data.
fn annotated(body: &str, value: &Value) -> bool {
    let mut children: Vec<_> = match value {
        Value::Array(array) => array.iter().collect(),
        Value::InlineTable(table) => table.get_values().into_iter().map(|(_, v)| v).collect(),
        _ => return false,
    };
    let Some(span) = value.span() else {
        return false;
    };
    children.sort_by_key(|v| v.span().map(|s| s.start));
    let mut last = span.start;
    for child in children {
        let Some(at) = child.span() else { return true };
        if body[last..at.start].contains('#') || annotated(body, child) {
            return true;
        }
        last = at.end;
    }
    body[last..span.end].contains('#')
}

// Follow the parsed keys, including quoted and dotted forms. An annotated
// entry belongs to the user. Never remove its comments along with our keys.
fn removal_edits(doc: &Document<&str>, name: &str, edits: &mut Edits) -> Result<bool, Error> {
    let body = doc.raw();
    let servers = &doc["mcp_servers"];
    let entry = &servers[name];
    if let Some(inline) = servers.as_inline_table() {
        let mut values = inline.get_values();
        values.sort_by_key(|(_, v)| v.span().map(|s| s.start));
        let mut prev = inline.span().ok_or(Error::Invalid)?.start + 1;
        let mut remove_previous: Option<usize> = None;
        for (keys, value) in values {
            let span = value.span().ok_or(Error::Invalid)?;
            if keys[0].get() == name {
                let gap = &body[prev..span.start];
                if gap.contains('#') || annotated(body, value) {
                    return Ok(false);
                }
                let start = prev
                    + gap
                        .find(|c: char| !c.is_whitespace() && c != ',')
                        .ok_or(Error::Invalid)?;
                let rest = &body[span.end..];
                let next = span.end + rest.len() - rest.trim_start().len();
                let mut end = span.end;
                if body[next..].starts_with(',') {
                    end = next + 1;
                } else if !body[next..].starts_with('}') {
                    return Ok(false);
                } else if let Some(comma) = remove_previous {
                    edits.push((comma..comma + 1, String::new()));
                }
                edits.push((start..end, String::new()));
            } else {
                let rest = &body[span.end..];
                let next = span.end + rest.len() - rest.trim_start().len();
                remove_previous = body[next..].starts_with(',').then_some(next);
            }
            prev = span.end;
        }
        return Ok(true);
    }
    if let Some(value) = entry.as_value() {
        if annotated(body, value) {
            return Ok(false);
        }
        edits.push((value.span().ok_or(Error::Invalid)?, String::new()));
    }
    for item in [entry, &entry["env"]] {
        if let Some(t) = item.as_table() {
            if !t.is_implicit() {
                edits.push((t.span().ok_or(Error::Invalid)?, String::new()));
            }
            for (_, v) in t.iter() {
                if let Some(value) = v.as_value() {
                    if annotated(body, value) {
                        return Ok(false);
                    }
                    edits.push((value.span().ok_or(Error::Invalid)?, String::new()));
                }
            }
        }
    }
    edits.sort_by_key(|(span, _)| span.start);
    let mut last: Option<usize> = None;
    for (span, _) in edits.iter_mut() {
        let start = body[..span.start].rfind('\n').map_or(0, |n| n + 1);
        let end = line_end(body, span.end);
        if body[span.end..end].contains('#')
            || last.is_some_and(|prev| {
                body[prev..start]
                    .lines()
                    .any(|line| line.trim_start().starts_with('#'))
            })
        {
            return Ok(false);
        }
        *span = start..end;
        last = Some(end);
    }
    // An unterminated final block encodes the separator we added for an
    // unterminated file. A hand-written, identical block follows that convention.
    if last == Some(body.len())
        && !body.ends_with('\n')
        && edits
            .windows(2)
            .all(|pair| pair[0].0.end == pair[1].0.start)
        && let Some((first, _)) = edits.first_mut()
    {
        let before = &body[..first.start];
        if before.ends_with('\n') {
            first.start -= if before.ends_with("\r\n") { 2 } else { 1 };
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codex(home: &Path) -> Codex {
        Codex {
            program: PathBuf::new(),
            env: vec![("CODEX_HOME".into(), home.into())],
        }
    }

    #[cfg(unix)]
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
        assert!(config.contains(&format!("EVB_MCP_TOKEN = \"{token}\"")));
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
            std::fs::read_to_string(home.path().join("config.toml")).unwrap(),
            other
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
        if cfg!(windows) {
            assert!(codex.starts_with("codex mcp add \"evb_viewer\" --env \"EVB_MCP_URL="));
            assert!(codex.ends_with("\"--mcp-proxy\""));
            assert!(claude.contains("--scope user \"evb_viewer\" -e \"EVB_MCP_URL="));
        } else {
            assert!(codex.starts_with("codex mcp add 'evb_viewer' --env 'EVB_MCP_URL="));
            assert!(codex.ends_with("'--mcp-proxy'"));
            assert!(claude.contains("--scope user 'evb_viewer' -e 'EVB_MCP_URL="));
        }
        assert!(cursor.contains("\"EVB_MCP_TOKEN\": \"TOKEN\""));
        assert!(cursor.contains("\"--mcp-proxy\""));
        for text in [&codex, &claude, &cursor] {
            assert!(!text.contains("ELECTRON_RUN_AS_NODE"), "{text}");
            assert!(!text.contains("app.asar"), "{text}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn preserves_crlf_bom_comments_and_order_when_registering_and_unregistering() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        let original = concat!(
            "\u{FEFF}# Keep top comment\r\n",
            "model = \"gpt-5\" # keep inline\r\n",
            "approval_policy = \"on-request\"\r\n",
            "\r\n",
            "# Keep server comment\r\n",
            "[mcp_servers.github]\r\n",
            "command = \"gh-mcp\"\r\n",
            "args = [\"--stdio\"]\r\n",
            "\r\n",
            "[mcp_servers.github.env]\r\n",
            "GITHUB_HOST = \"example.test\"\r\n",
        );
        std::fs::write(&path, original.as_bytes()).unwrap();
        let codex = codex(home.path());
        let launch = launch(
            Path::new("/opt/EVB Viewer/evb-viewer-next"),
            "http://127.0.0.1:38671",
        );
        let token = "a".repeat(64);

        codex.register("evb_viewer", &launch, &token).unwrap();
        assert_eq!(
            codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Configured
        );
        let after_add = std::fs::read(&path).unwrap();
        assert!(
            after_add.starts_with(original.as_bytes()),
            "existing bytes changed:\n{:?}",
            String::from_utf8_lossy(&after_add)
        );
        let added = std::str::from_utf8(&after_add[original.len()..]).unwrap();
        assert!(
            !added.replace("\r\n", "").contains('\n'),
            "added entry mixed LF into CRLF file: {added:?}"
        );

        assert_eq!(
            codex.unregister("evb_viewer", &launch, &token).unwrap(),
            State::Missing
        );
        assert_eq!(std::fs::read(&path).unwrap(), original.as_bytes());
    }

    #[cfg(unix)]
    #[test]
    fn preserves_inline_tables_and_dotted_keys() {
        let launch = launch(
            Path::new("/opt/EVB Viewer/evb-viewer-next"),
            "http://127.0.0.1:38671",
        );
        let token = "a".repeat(64);

        // Top-level inline table for `mcp_servers`.
        let inline_home = tempfile::tempdir().unwrap();
        let inline_path = inline_home.path().join("config.toml");
        let inline_original =
            "# inline servers\nmcp_servers = { github = { command = \"gh\" } } # keep\n";
        std::fs::write(&inline_path, inline_original).unwrap();
        let inline_codex = codex(inline_home.path());
        inline_codex
            .register("evb_viewer", &launch, &token)
            .unwrap();
        assert_eq!(
            inline_codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Configured
        );
        let after_inline = std::fs::read_to_string(&inline_path).unwrap();
        assert!(
            after_inline.contains("github = { command = \"gh\" }")
                && after_inline.contains("# inline servers")
                && after_inline.contains("# keep"),
            "{after_inline}"
        );
        // Updating an existing inline entry keeps its position and comments.
        let token_2 = "b".repeat(64);
        inline_codex
            .register("evb_viewer", &launch, &token_2)
            .unwrap();
        assert_eq!(
            inline_codex.state("evb_viewer", &launch, &token_2).unwrap(),
            State::Configured
        );
        assert_eq!(
            inline_codex
                .unregister("evb_viewer", &launch, &token_2)
                .unwrap(),
            State::Missing
        );
        assert_eq!(
            std::fs::read_to_string(&inline_path).unwrap(),
            inline_original
        );

        // Multiline inline table with comments and trailing comma.
        let multi_home = tempfile::tempdir().unwrap();
        let multi_path = multi_home.path().join("config.toml");
        let multi_original = concat!(
            "mcp_servers = {\r\n",
            "  # keep github\r\n",
            "  github = { command = \"gh\" },\r\n",
            "  # keep footer\r\n",
            "}\r\n",
        );
        std::fs::write(&multi_path, multi_original).unwrap();
        let multi_codex = codex(multi_home.path());
        multi_codex.register("evb_viewer", &launch, &token).unwrap();
        assert_eq!(
            multi_codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Configured
        );
        assert_eq!(
            multi_codex
                .unregister("evb_viewer", &launch, &token)
                .unwrap(),
            State::Missing
        );
        assert_eq!(
            std::fs::read_to_string(&multi_path).unwrap(),
            multi_original
        );

        // Dotted keys at root for both another server and EVB's own server.
        let dotted_home = tempfile::tempdir().unwrap();
        let dotted_path = dotted_home.path().join("config.toml");
        let dotted_original = format!(
            "# dotted servers\nmodel = \"gpt-5\"\nmcp_servers.github.command = \"gh\"\nmcp_servers.evb_viewer.command = \"{}\"\nmcp_servers.evb_viewer.args = [\"--mcp-proxy\"]\nmcp_servers.evb_viewer.env.EVB_MCP_URL = \"{}\"\nmcp_servers.evb_viewer.env.EVB_MCP_TOKEN = \"{token}\"\n",
            launch.command.to_string_lossy(),
            launch.url,
        );
        std::fs::write(&dotted_path, &dotted_original).unwrap();
        let dotted_codex = codex(dotted_home.path());
        assert_eq!(
            dotted_codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Configured
        );
        assert_eq!(
            dotted_codex
                .unregister("evb_viewer", &launch, &token)
                .unwrap(),
            State::Missing
        );
        assert_eq!(
            std::fs::read_to_string(&dotted_path).unwrap(),
            "# dotted servers\nmodel = \"gpt-5\"\nmcp_servers.github.command = \"gh\"\n"
        );
        // Re-registering over dotted keys for another server keeps those dotted keys intact.
        dotted_codex
            .register("evb_viewer", &launch, &token)
            .unwrap();
        assert_eq!(
            dotted_codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Configured
        );
        let text = std::fs::read_to_string(&dotted_path).unwrap();
        assert!(text.starts_with(
            "# dotted servers\nmodel = \"gpt-5\"\nmcp_servers.github.command = \"gh\"\n"
        ));

        // `[mcp_servers]` with an inline value for `evb_viewer` updates in place.
        let sub_home = tempfile::tempdir().unwrap();
        let sub_path = sub_home.path().join("config.toml");
        let sub_original = "[mcp_servers]\ngithub = { command = \"gh\" }\nevb_viewer = { command = \"old\", args = [], env = {} } # keep\n";
        std::fs::write(&sub_path, sub_original).unwrap();
        let sub_codex = codex(sub_home.path());
        assert_eq!(
            sub_codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Mismatched
        );
        sub_codex.register("evb_viewer", &launch, &token).unwrap();
        assert_eq!(
            sub_codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Configured
        );
        let sub_updated = std::fs::read_to_string(&sub_path).unwrap();
        assert!(
            sub_updated.contains("github = { command = \"gh\" }\nevb_viewer = {")
                && sub_updated.contains("# keep"),
            "{sub_updated}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn updates_existing_standard_entry_in_place_without_reordering_other_tables() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        let initial = concat!(
            "# first\n",
            "[mcp_servers.alpha]\n",
            "command = \"a\"\n",
            "\n",
            "# middle comment\n",
            "[mcp_servers.evb_viewer]\n",
            "command = \"old\"\n",
            "args = [\"--old\"]\n",
            "\n",
            "[mcp_servers.evb_viewer.env]\n",
            "EVB_MCP_URL = \"http://127.0.0.1:1\"\n",
            "EVB_MCP_TOKEN = \"old-token\"\n",
            "\n",
            "# last\n",
            "[mcp_servers.zeta]\n",
            "command = \"z\"\n",
        );
        std::fs::write(&path, initial).unwrap();
        let codex = codex(home.path());
        let launch = launch(
            Path::new("/opt/EVB Viewer/evb-viewer-next"),
            "http://127.0.0.1:38671",
        );
        let token = "c".repeat(64);
        codex.register("evb_viewer", &launch, &token).unwrap();
        assert_eq!(
            codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Configured
        );
        let updated = std::fs::read_to_string(&path).unwrap();
        let pos_alpha = updated.find("[mcp_servers.alpha]").unwrap();
        let pos_middle = updated.find("# middle comment").unwrap();
        let pos_evb = updated.find("[mcp_servers.evb_viewer]").unwrap();
        let pos_last = updated.find("# last").unwrap();
        let pos_zeta = updated.find("[mcp_servers.zeta]").unwrap();
        assert!(
            pos_alpha < pos_middle
                && pos_middle < pos_evb
                && pos_evb < pos_last
                && pos_last < pos_zeta,
            "{updated}"
        );
    }

    #[test]
    fn refuses_broken_toml_syntax_without_modifying_the_file() {
        let launch = launch(
            Path::new("/opt/EVB Viewer/evb-viewer-next"),
            "http://127.0.0.1:38671",
        );
        let token = "a".repeat(64);

        for (label, bytes) in [
            (
                "unclosed header",
                b"# user note\n[mcp_servers.broken\ncommand = \"gh\"\n".as_slice(),
            ),
            (
                "duplicate key",
                b"model = \"a\"\nmodel = \"b\"\n".as_slice(),
            ),
            ("invalid utf8", &[0xFF, 0xFE, 0x00, b'\n']),
            (
                "non-table mcp_servers",
                b"mcp_servers = \"bad\"\n".as_slice(),
            ),
        ] {
            let home = tempfile::tempdir().unwrap();
            let path = home.path().join("config.toml");
            std::fs::write(&path, bytes).unwrap();
            let codex = codex(home.path());

            assert!(
                matches!(
                    codex.state("evb_viewer", &launch, &token),
                    Err(Error::Invalid)
                ),
                "{label}"
            );
            assert!(
                matches!(
                    codex.register("evb_viewer", &launch, &token),
                    Err(Error::Invalid)
                ),
                "{label}"
            );
            assert!(
                matches!(
                    codex.unregister("evb_viewer", &launch, &token),
                    Err(Error::Invalid)
                ),
                "{label}"
            );
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{label}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn keeps_symlink_and_permissions_when_updating() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

        let root = tempfile::tempdir().unwrap();
        let real_dir = root.path().join("real");
        let codex_home = root.path().join("codex-home");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(&codex_home).unwrap();
        let real_path = real_dir.join("codex-config.toml");
        let original = "[mcp_servers.github]\ncommand = \"gh\"\n";
        std::fs::write(&real_path, original).unwrap();
        std::fs::set_permissions(&real_path, std::fs::Permissions::from_mode(0o640)).unwrap();

        let link_path = codex_home.join("config.toml");
        let rel_target = Path::new("../real/codex-config.toml");
        symlink(rel_target, &link_path).unwrap();

        let codex = codex(&codex_home);
        let launch = launch(
            Path::new("/opt/EVB Viewer/evb-viewer-next"),
            "http://127.0.0.1:38671",
        );
        let token = "a".repeat(64);

        codex.register("evb_viewer", &launch, &token).unwrap();
        assert!(
            std::fs::symlink_metadata(&link_path)
                .unwrap()
                .file_type()
                .is_symlink(),
            "symlink was replaced with a regular file"
        );
        assert_eq!(std::fs::read_link(&link_path).unwrap(), rel_target);
        assert_eq!(std::fs::metadata(&real_path).unwrap().mode() & 0o777, 0o640);
        assert_eq!(
            codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Configured
        );

        assert_eq!(
            codex.unregister("evb_viewer", &launch, &token).unwrap(),
            State::Missing
        );
        assert!(
            std::fs::symlink_metadata(&link_path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::metadata(&real_path).unwrap().mode() & 0o777, 0o640);
        assert_eq!(std::fs::read_to_string(&real_path).unwrap(), original);
    }

    #[cfg(unix)]
    #[test]
    fn deterministic_concurrent_external_edit_during_register_is_preserved() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        std::fs::write(&path, "[mcp_servers.github]\ncommand = \"gh\"\n").unwrap();

        let injected = std::sync::Arc::new(AtomicBool::new(false));
        let flag = injected.clone();
        let _guard = foreign_config::test_hooks::on_before_replace(move |target| {
            if !flag.swap(true, Ordering::SeqCst) {
                let mut current = std::fs::read_to_string(target).unwrap();
                current.push_str("\n[mcp_servers.other]\ncommand = \"other-mcp\"\n");
                std::fs::write(target, current).unwrap();
            }
        });

        let codex = codex(home.path());
        let launch = launch(
            Path::new("/opt/EVB Viewer/evb-viewer-next"),
            "http://127.0.0.1:38671",
        );
        let token = "d".repeat(64);
        codex.register("evb_viewer", &launch, &token).unwrap();

        assert!(injected.load(Ordering::SeqCst));
        assert_eq!(
            codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Configured
        );
        let final_text = std::fs::read_to_string(&path).unwrap();
        assert!(final_text.contains("[mcp_servers.github]"), "{final_text}");
        assert!(final_text.contains("[mcp_servers.other]"), "{final_text}");
    }

    #[test]
    fn creates_missing_default_config_privately() {
        let dir = tempfile::tempdir().unwrap();
        let codex = Codex {
            program: PathBuf::new(),
            env: vec![
                ("HOME".into(), dir.path().into()),
                ("USERPROFILE".into(), dir.path().into()),
            ],
        };
        let expected_path = dir.path().join(".codex").join("config.toml");
        assert_eq!(codex.config_path().unwrap(), expected_path);

        let launch = launch(
            Path::new(r"C:\Program Files\EVB Viewer\evb-viewer-next.exe"),
            "http://127.0.0.1:38671",
        );
        let token = "e".repeat(64);
        assert_eq!(
            codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Missing
        );
        assert_eq!(
            codex.unregister("evb_viewer", &launch, &token).unwrap(),
            State::Missing
        );
        assert!(!expected_path.exists());

        codex.register("evb_viewer", &launch, &token).unwrap();
        assert_eq!(
            codex.state("evb_viewer", &launch, &token).unwrap(),
            State::Configured
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                std::fs::metadata(&expected_path).unwrap().mode() & 0o777,
                0o600
            );
        }
    }
    #[cfg(unix)]
    #[test]
    fn repair_keeps_codex_options_comments_and_extra_environment() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        let cli = codex(home.path());
        let launch = launch(Path::new("/bin/viewer"), "url");
        for original in [
            "[mcp_servers.evb_viewer] # my restrictions\r\ntype = 'stdio'\r\ndisabled_tools = ['save']\r\ntool_timeout_sec = 3\r\nstartup_timeout_sec = 5\r\ncwd = '/tmp'\r\ncommand = '/bin/viewer' # keep\r\nargs = ['--mcp-proxy']\r\n[mcp_servers.evb_viewer.env]\r\nOTHER = 'yes'\r\nEVB_MCP_URL = 'url'\r\nEVB_MCP_TOKEN = \"old\" # rotate\r\n",
            "mcp_servers = { evb_viewer = { required = true, command = '/bin/viewer', args = ['--mcp-proxy'], env = { OTHER = 'yes', EVB_MCP_URL = 'url', EVB_MCP_TOKEN = \"old\" } } }",
            "mcp_servers.evb_viewer.command = '/bin/viewer'\nmcp_servers.evb_viewer.args = ['--mcp-proxy']\nmcp_servers.evb_viewer.env.EVB_MCP_URL = 'url'\nmcp_servers.evb_viewer.env.EVB_MCP_TOKEN = \"old\"\nmcp_servers.evb_viewer.enabled_tools = ['read']\n",
        ] {
            std::fs::write(&path, original).unwrap();
            assert_eq!(
                cli.state("evb_viewer", &launch, "old").unwrap(),
                State::Configured
            );
            cli.register("evb_viewer", &launch, "new").unwrap();
            let repaired = original.replace("\"old\"", "\"new\"");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), repaired);
            assert_eq!(
                cli.unregister("evb_viewer", &launch, "new").unwrap(),
                State::Mismatched
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), repaired);
        }
    }

    #[cfg(unix)]
    #[test]
    fn repair_round_trips_inline_multiline_strings_and_eof_whitespace() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        let cli = codex(home.path());
        let launch = launch(Path::new("/c#/viewer"), "url");
        for original in [
            "mcp_servers = { github = { command = '''gh\nmcp''' } }\n",
            "mcp_servers = { }\n",
            "mcp_servers = {}\n",
            "model = 'm'\n\n",
            "# no newline",
            "model = 'm'\r\nfoo = 1",
        ] {
            std::fs::write(&path, original).unwrap();
            cli.register("evb_viewer", &launch, "token").unwrap();
            let added = std::fs::read_to_string(&path).unwrap();
            added.parse::<toml_1_0::Table>().unwrap();
            if original.starts_with("mcp_servers") {
                assert_eq!(added.lines().count(), original.lines().count(), "{added}");
            }
            cli.unregister("evb_viewer", &launch, "token").unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }
    }

    #[test]
    fn repair_respects_the_last_explicit_home_and_refuses_a_typo() {
        let home = tempfile::tempdir().unwrap();
        let mut cli = codex(&home.path().join("typo"));
        assert!(cli.config_path().is_err());
        cli.env.push(("CODEX_HOME".into(), home.path().into()));
        assert_eq!(cli.config_path().unwrap(), home.path().join("config.toml"));
        cli.env.push(("CODEX_HOME".into(), " ".into()));
        assert!(cli.config_path().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn repair_two_processes_keep_both_registrations() {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Command, Stdio};
        let launch = launch(Path::new("/viewer"), "url");
        if let Some(dir) = std::env::var_os("EVB_TEST_CODEX_WRITER") {
            let home = Path::new(&dir);
            let folder = std::fs::File::open(home).unwrap();
            assert!(matches!(
                folder.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            println!("writer ready");
            std::io::stdout().flush().unwrap();
            codex(home)
                .register("evb_viewer_next", &launch, "next")
                .unwrap();
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        let _guard = foreign_config::test_hooks::on_before_replace(move |_| {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "repair_two_processes_keep_both_registrations",
                    "--nocapture",
                ])
                .env("EVB_TEST_CODEX_WRITER", &dir)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut reader = BufReader::new(child.stdout.take().unwrap());
            let mut line = String::new();
            while !line.contains("writer ready") {
                assert_ne!(reader.read_line(&mut line).unwrap(), 0, "{line}");
            }
            tx.send((child, reader)).unwrap();
        });
        let cli = codex(home.path());
        cli.register("evb_viewer", &launch, "stable").unwrap();
        let (mut child, _reader) = rx.recv().unwrap();
        assert!(child.wait().unwrap().success());
        for (name, token) in [("evb_viewer", "stable"), ("evb_viewer_next", "next")] {
            assert_eq!(cli.state(name, &launch, token).unwrap(), State::Configured);
        }
    }
    #[cfg(unix)]
    #[test]
    fn repair_keeps_notes_and_handles_next_line_commas() {
        let home = tempfile::tempdir().unwrap();
        let cli = codex(home.path());
        let path = home.path().join("config.toml");
        let launch = launch(Path::new("/viewer"), "url");
        let entry =
            "{command='/viewer',args=['--mcp-proxy'],env={EVB_MCP_URL='url',EVB_MCP_TOKEN='test'}}";
        let original = format!(
            "mcp_servers = {{\n evb_viewer = {entry}\n ,\n github = {{command='gh'}}\n}}\n"
        );
        std::fs::write(&path, original).unwrap();
        assert_eq!(
            cli.unregister("evb_viewer", &launch, "test").unwrap(),
            State::Missing
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("github = {command='gh'}") && !text.contains("evb_viewer"));
        for note in [
            "[mcp_servers.evb_viewer] # personal\ncommand='/viewer'\nargs=['--mcp-proxy']\nenv={EVB_MCP_URL='url',EVB_MCP_TOKEN='test'}",
            "[mcp_servers.evb_viewer]\ncommand='/viewer'\nargs=[\n # personal\n '--mcp-proxy']\nenv={EVB_MCP_URL='url',EVB_MCP_TOKEN='test'}",
            "mcp_servers = {evb_viewer={command='/viewer',\n # personal\nargs=['--mcp-proxy'],env={EVB_MCP_URL='url',EVB_MCP_TOKEN='test'}}}",
        ] {
            std::fs::write(&path, note).unwrap();
            assert_eq!(
                cli.unregister("evb_viewer", &launch, "test").unwrap(),
                State::Mismatched
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), note);
        }
    }

    #[cfg(unix)]
    #[test]
    fn repair_adds_missing_fields_to_partial_entries_without_touching_other_servers() {
        let home = tempfile::tempdir().unwrap();
        let cli = codex(home.path());
        let path = home.path().join("config.toml");
        let launch = launch(Path::new("/viewer"), "url");
        for text in [
            "[mcp_servers.evb_viewer] # mine\ncommand='old'\n[mcp_servers.evb_viewer.env]\nEXTRA='value'\n",
            "mcp_servers.evb_viewer.env.EXTRA='value'\n",
            "mcp_servers={evb_viewer={env={EXTRA='value'}}}\n",
            "mcp_servers={evb_viewer.env.EXTRA='value'}\n",
            "[mcp_servers]\nevb_viewer.env.EXTRA='value'\n",
        ] {
            let source = format!("{text}[other]\nfoo = 1 # untouched\n");
            std::fs::write(&path, source).unwrap();
            cli.register("evb_viewer", &launch, "test").unwrap();
            let result = std::fs::read_to_string(&path).unwrap();
            assert!(result.ends_with("[other]\nfoo = 1 # untouched\n"));
            assert!(result.contains("EXTRA='value'"));
            result.parse::<toml_1_0::Table>().unwrap();
            assert_eq!(
                cli.state("evb_viewer", &launch, "test").unwrap(),
                State::Configured
            );
        }
    }

    #[test]
    fn disabled_entry_has_its_own_refusal_and_is_unchanged() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        let original = "[mcp_servers.evb_viewer]\nenabled = false\ncommand = 'keep'\n";
        std::fs::write(&path, original).unwrap();
        let cli = codex(home.path());
        let launch = launch(Path::new("/viewer"), "url");
        assert_eq!(
            cli.register("evb_viewer", &launch, "token"),
            Err(Error::Disabled)
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }

    #[cfg(windows)]
    #[test]
    fn windows_can_create_and_check_a_config_but_never_moves_an_existing_one() {
        let home = tempfile::tempdir().unwrap();
        let cli = codex(home.path());
        let launch = launch(Path::new("viewer.exe"), "url");
        cli.register("evb_viewer", &launch, "token").unwrap();
        let path = home.path().join("config.toml");
        let created = std::fs::read(&path).unwrap();
        cli.register("evb_viewer", &launch, "token").unwrap();
        assert_eq!(
            cli.register("evb_viewer", &launch, "changed"),
            Err(Error::Manual)
        );
        assert_eq!(
            cli.unregister("evb_viewer", &launch, "token"),
            Err(Error::Manual)
        );
        assert_eq!(std::fs::read(path).unwrap(), created);
    }
}
