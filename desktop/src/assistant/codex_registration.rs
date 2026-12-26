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
use super::foreign_config::{self, Edit};
use std::{
    ffi::{OsStr, OsString},
    ops::Range,
    path::{Path, PathBuf},
};
use toml_parser::{
    ErrorSink, ParseError, Source,
    parser::{Event, EventKind, parse_document},
};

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

fn env_value<'a>(env: &'a [(OsString, OsString)], name: &str) -> Option<&'a OsStr> {
    env.iter()
        .find(|(key, _)| {
            if cfg!(windows) {
                key.eq_ignore_ascii_case(name)
            } else {
                key == name
            }
        })
        .map(|(_, value)| value.as_os_str())
        .filter(|value| !value.is_empty() && !value.to_str().is_some_and(|s| s.trim().is_empty()))
}

fn format_error(error: foreign_config::Error, token: &str) -> String {
    let text = error.to_string();
    let full = if text.starts_with("Codex settings") || text.starts_with("Refusing to write Codex")
    {
        text
    } else {
        format!("Codex settings: {text}")
    };
    redact(&full, token)
}

impl Codex {
    fn config_path(&self) -> Result<PathBuf, String> {
        let home = env_value(&self.env, "CODEX_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                let primary = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
                let fallback = if cfg!(windows) { "HOME" } else { "USERPROFILE" };
                env_value(&self.env, primary)
                    .or_else(|| env_value(&self.env, fallback))
                    .map(|home| PathBuf::from(home).join(".codex"))
            })
            .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
            .ok_or_else(|| "Could not determine the Codex configuration folder.".to_owned())?;
        Ok(home.join("config.toml"))
    }

    pub fn state(&self, name: &str, launch: &Launch, token: &str) -> Result<State, String> {
        let path = self.config_path()?;
        let bytes = foreign_config::read_file(&path).map_err(|error| format_error(error, token))?;
        let Some(bytes) = bytes else {
            return Ok(State::Missing);
        };
        let (_, body) = decode_utf8_with_bom(&bytes)?;
        let doc = parse_validated_toml(body).map_err(|error| redact(&error, token))?;
        inspect_document(&doc, name, launch, token).map_err(|error| redact(&error, token))
    }

    /// Registers EVB's server. The user confirmed; an entry by the same name is replaced.
    pub fn register(&self, name: &str, launch: &Launch, token: &str) -> Result<(), String> {
        let path = self.config_path()?;
        foreign_config::update_file(&path, |current| {
            patch_for_register(current, name, launch, token)
        })
        .map_err(|error| format_error(error, token))
    }

    /// Removes EVB's entry only while it is exactly EVB's; returns the state left.
    pub fn unregister(&self, name: &str, launch: &Launch, token: &str) -> Result<State, String> {
        let path = self.config_path()?;
        foreign_config::update_file(&path, |current| {
            patch_for_unregister(current, name, launch, token)
        })
        .map_err(|error| format_error(error, token))
    }
}

fn decode_utf8_with_bom(bytes: &[u8]) -> Result<(&'static str, &str), String> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| "Codex settings are not valid UTF-8.".to_owned())?;
    Ok(match text.strip_prefix('\u{FEFF}') {
        Some(rest) => ("\u{FEFF}", rest),
        None => ("", text),
    })
}

fn parse_validated_toml(body: &str) -> Result<toml_edit::Document<&str>, String> {
    toml_edit::Document::parse(body)
        .map_err(|error| format!("Codex settings contain invalid TOML: {}", error.message()))
}

fn detect_newline(body: &str) -> &'static str {
    if body.contains("\r\n") { "\r\n" } else { "\n" }
}

fn inspect_document(
    doc: &toml_edit::Document<&str>,
    name: &str,
    launch: &Launch,
    token: &str,
) -> Result<State, String> {
    let Some(servers_item) = doc.as_table().get("mcp_servers") else {
        return Ok(State::Missing);
    };
    let Some(servers) = servers_item.as_table_like() else {
        return Err("Codex settings have a non-table `mcp_servers` entry.".into());
    };
    let Some(entry_item) = servers.get(name) else {
        return Ok(State::Missing);
    };
    let Some(entry) = entry_item.as_table_like() else {
        return Ok(State::Mismatched);
    };
    let expected_command = launch.command.to_string_lossy();
    let mut command_ok = false;
    let mut args_ok = launch.args.is_empty();
    let mut env_ok = false;
    for (key, value) in entry.iter() {
        match key {
            "command" => {
                command_ok = value.as_str() == Some(expected_command.as_ref());
            }
            "args" => {
                args_ok = value.as_array().is_some_and(|array| {
                    array.len() == launch.args.len()
                        && array
                            .iter()
                            .zip(&launch.args)
                            .all(|(item, expected)| item.as_str() == Some(expected.as_str()))
                });
            }
            "env" => {
                env_ok = value.as_table_like().is_some_and(|env| {
                    env.len() == 2
                        && env.get("EVB_MCP_URL").and_then(toml_edit::Item::as_str)
                            == Some(launch.url.as_str())
                        && env.get("EVB_MCP_TOKEN").and_then(toml_edit::Item::as_str) == Some(token)
                });
            }
            "enabled" => {
                if value.as_bool() != Some(true) {
                    return Ok(State::Mismatched);
                }
            }
            _ => return Ok(State::Mismatched),
        }
    }
    Ok(if command_ok && args_ok && env_ok {
        State::Configured
    } else {
        State::Mismatched
    })
}

fn patch_for_register(
    current: Option<&[u8]>,
    name: &str,
    launch: &Launch,
    token: &str,
) -> Result<Edit<()>, String> {
    let (bom, body) = match current {
        Some(bytes) => decode_utf8_with_bom(bytes)?,
        None => ("", ""),
    };
    let doc = parse_validated_toml(body)?;
    if inspect_document(&doc, name, launch, token)? == State::Configured {
        return Ok(Edit::Keep(()));
    }
    let nl = detect_newline(body);
    let patched_body = splice_register(body, name, launch, token, nl)?;
    verify_patched(&patched_body, name, launch, token, State::Configured)?;
    let mut out = String::with_capacity(bom.len() + patched_body.len());
    out.push_str(bom);
    out.push_str(&patched_body);
    Ok(Edit::Write {
        bytes: out.into_bytes(),
        output: (),
    })
}

fn patch_for_unregister(
    current: Option<&[u8]>,
    name: &str,
    launch: &Launch,
    token: &str,
) -> Result<Edit<State>, String> {
    let Some(bytes) = current else {
        return Ok(Edit::Keep(State::Missing));
    };
    let (bom, body) = decode_utf8_with_bom(bytes)?;
    let doc = parse_validated_toml(body)?;
    match inspect_document(&doc, name, launch, token)? {
        State::Configured => {}
        other => return Ok(Edit::Keep(other)),
    }
    let patched_body = splice_unregister(body, name)?;
    verify_patched(&patched_body, name, launch, token, State::Missing)?;
    let mut out = String::with_capacity(bom.len() + patched_body.len());
    out.push_str(bom);
    out.push_str(&patched_body);
    Ok(Edit::Write {
        bytes: out.into_bytes(),
        output: State::Missing,
    })
}

fn verify_patched(
    patched_body: &str,
    name: &str,
    launch: &Launch,
    token: &str,
    expected: State,
) -> Result<(), String> {
    let reparsed = toml_edit::Document::parse(patched_body).map_err(|_| {
        "Refusing to write Codex settings: the updated file did not parse as valid TOML.".to_owned()
    })?;
    let actual = inspect_document(&reparsed, name, launch, token)?;
    if actual != expected {
        return Err(
            "Refusing to write Codex settings: the updated entry did not verify cleanly.".into(),
        );
    }
    Ok(())
}

fn format_toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        key.to_owned()
    } else {
        format_toml_string(key)
    }
}

fn format_toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{08}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{0C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7F => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn format_args(args: &[String]) -> String {
    let items: Vec<String> = args.iter().map(|arg| format_toml_string(arg)).collect();
    format!("[{}]", items.join(", "))
}

fn format_standard_block(name: &str, launch: &Launch, token: &str, nl: &str) -> String {
    let key = format_toml_key(name);
    let command = format_toml_string(&launch.command.to_string_lossy());
    let args = format_args(&launch.args);
    let url = format_toml_string(&launch.url);
    let token = format_toml_string(token);
    format!(
        "[mcp_servers.{key}]{nl}command = {command}{nl}args = {args}{nl}{nl}[mcp_servers.{key}.env]{nl}EVB_MCP_URL = {url}{nl}EVB_MCP_TOKEN = {token}{nl}"
    )
}

fn format_inline_entry(launch: &Launch, token: &str) -> String {
    let command = format_toml_string(&launch.command.to_string_lossy());
    let args = format_args(&launch.args);
    let url = format_toml_string(&launch.url);
    let token = format_toml_string(token);
    format!(
        "{{ command = {command}, args = {args}, env = {{ EVB_MCP_URL = {url}, EVB_MCP_TOKEN = {token} }} }}"
    )
}

#[derive(Debug)]
struct InlineEntry {
    key_path: Vec<String>,
    key_start: usize,
    val_range: Range<usize>,
    comma_after: Option<Range<usize>>,
}

#[derive(Debug)]
struct InlineTableInfo {
    open_end: usize,
    close_start: usize,
    entries: Vec<InlineEntry>,
}

#[derive(Debug)]
enum TopItem {
    TableHeader {
        path: Vec<String>,
        line_range: Range<usize>,
    },
    KeyVal {
        full_path: Vec<String>,
        val_range: Range<usize>,
        line_range: Range<usize>,
        inline_table: Option<InlineTableInfo>,
    },
}

struct FirstError(Option<ParseError>);

impl ErrorSink for FirstError {
    fn report_error(&mut self, error: ParseError) {
        if self.0.is_none() {
            self.0 = Some(error);
        }
    }
}

fn decode_key(source: &Source<'_>, event: Event) -> Result<String, String> {
    let raw = source
        .get(event)
        .ok_or_else(|| "Codex settings contain an unreadable TOML key.".to_owned())?;
    let mut decoded = String::new();
    let mut err = FirstError(None);
    raw.decode_key(&mut decoded, &mut err);
    if err.0.is_some() {
        return Err("Codex settings contain an invalid TOML key.".into());
    }
    Ok(decoded)
}

fn scan_top_level(body: &str) -> Result<Vec<TopItem>, String> {
    let source = Source::new(body);
    let tokens: Vec<_> = source.lex().collect();
    let mut events = Vec::new();
    let mut err = FirstError(None);
    parse_document(&tokens, &mut events, &mut err);
    if err.0.is_some() {
        return Err("Codex settings contain invalid TOML.".into());
    }

    let mut items = Vec::new();
    let mut current_table: Vec<String> = Vec::new();
    let mut i = 0;
    while i < events.len() {
        match events[i].kind() {
            EventKind::StdTableOpen | EventKind::ArrayTableOpen => {
                let close_kind = if events[i].kind() == EventKind::StdTableOpen {
                    EventKind::StdTableClose
                } else {
                    EventKind::ArrayTableClose
                };
                let start = events[i].span().start();
                i += 1;
                let mut path = Vec::new();
                let mut end = start;
                while i < events.len() {
                    match events[i].kind() {
                        EventKind::SimpleKey => {
                            path.push(decode_key(&source, events[i])?);
                        }
                        kind if kind == close_kind => {
                            end = events[i].span().end();
                            i += 1;
                            break;
                        }
                        _ => {}
                    }
                    i += 1;
                }
                current_table = path.clone();
                items.push(TopItem::TableHeader {
                    path,
                    line_range: full_line_range(body, start, end),
                });
            }
            EventKind::SimpleKey => {
                let key_start = events[i].span().start();
                let mut rel_key = Vec::new();
                while i < events.len() {
                    match events[i].kind() {
                        EventKind::SimpleKey => {
                            rel_key.push(decode_key(&source, events[i])?);
                        }
                        EventKind::KeyValSep => {
                            i += 1;
                            break;
                        }
                        _ => {}
                    }
                    i += 1;
                }
                let mut full_path = current_table.clone();
                full_path.extend(rel_key);
                let capture_inline = full_path.len() == 1 && full_path[0] == "mcp_servers";
                let (val_range, inline_table, next_i) =
                    parse_value_events(&source, &events, i, capture_inline)?;
                i = next_i;
                let line_range = full_line_range(body, key_start, val_range.end);
                items.push(TopItem::KeyVal {
                    full_path,
                    val_range,
                    line_range,
                    inline_table,
                });
            }
            _ => i += 1,
        }
    }
    Ok(items)
}

fn parse_value_events(
    source: &Source<'_>,
    events: &[Event],
    mut i: usize,
    capture_inline: bool,
) -> Result<(Range<usize>, Option<InlineTableInfo>, usize), String> {
    while i < events.len()
        && matches!(
            events[i].kind(),
            EventKind::Whitespace | EventKind::Newline | EventKind::Comment
        )
    {
        i += 1;
    }
    let Some(first) = events.get(i).copied() else {
        return Err("Codex settings contain an incomplete value.".into());
    };
    match first.kind() {
        EventKind::Scalar => Ok((first.span().start()..first.span().end(), None, i + 1)),
        EventKind::ArrayOpen => {
            let start = first.span().start();
            let mut depth = 1usize;
            i += 1;
            while i < events.len() {
                match events[i].kind() {
                    EventKind::ArrayOpen | EventKind::InlineTableOpen => depth += 1,
                    EventKind::ArrayClose | EventKind::InlineTableClose => {
                        depth -= 1;
                        if depth == 0 {
                            return Ok((start..events[i].span().end(), None, i + 1));
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            Err("Codex settings contain an unclosed array.".into())
        }
        EventKind::InlineTableOpen => {
            let start = first.span().start();
            let open_end = first.span().end();
            let inner_start = i + 1;
            let mut depth = 1usize;
            i += 1;
            while i < events.len() {
                match events[i].kind() {
                    EventKind::ArrayOpen | EventKind::InlineTableOpen => depth += 1,
                    EventKind::ArrayClose | EventKind::InlineTableClose => {
                        depth -= 1;
                        if depth == 0 {
                            let close_start = events[i].span().start();
                            let end = events[i].span().end();
                            let info = if capture_inline {
                                Some(InlineTableInfo {
                                    open_end,
                                    close_start,
                                    entries: parse_inline_entries(source, &events[inner_start..i])?,
                                })
                            } else {
                                None
                            };
                            return Ok((start..end, info, i + 1));
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            Err("Codex settings contain an unclosed inline table.".into())
        }
        _ => Err("Codex settings contain an unexpected TOML token.".into()),
    }
}

fn parse_inline_entries(source: &Source<'_>, events: &[Event]) -> Result<Vec<InlineEntry>, String> {
    let mut entries = Vec::new();
    let mut i = 0;
    while i < events.len() {
        while i < events.len()
            && matches!(
                events[i].kind(),
                EventKind::Whitespace | EventKind::Newline | EventKind::Comment
            )
        {
            i += 1;
        }
        if i >= events.len() {
            break;
        }
        if events[i].kind() != EventKind::SimpleKey {
            return Err("Codex settings contain an unexpected inline-table entry.".into());
        }
        let key_start = events[i].span().start();
        let mut key_path = Vec::new();
        while i < events.len() {
            match events[i].kind() {
                EventKind::SimpleKey => key_path.push(decode_key(source, events[i])?),
                EventKind::KeyValSep => {
                    i += 1;
                    break;
                }
                _ => {}
            }
            i += 1;
        }
        let (val_range, _, next_i) = parse_value_events(source, events, i, false)?;
        i = next_i;
        while i < events.len()
            && matches!(
                events[i].kind(),
                EventKind::Whitespace | EventKind::Newline | EventKind::Comment
            )
        {
            i += 1;
        }
        let comma_after = if i < events.len() && events[i].kind() == EventKind::ValueSep {
            let span = events[i].span();
            i += 1;
            Some(span.start()..span.end())
        } else {
            None
        };
        entries.push(InlineEntry {
            key_path,
            key_start,
            val_range,
            comma_after,
        });
    }
    Ok(entries)
}

fn full_line_range(body: &str, start: usize, end: usize) -> Range<usize> {
    let bytes = body.as_bytes();
    let mut line_start = start;
    while line_start > 0 && matches!(bytes[line_start - 1], b' ' | b'\t') {
        line_start -= 1;
    }
    let mut line_end = end;
    while line_end < bytes.len() && matches!(bytes[line_end], b' ' | b'\t') {
        line_end += 1;
    }
    if line_end < bytes.len() && bytes[line_end] == b'#' {
        while line_end < bytes.len() && bytes[line_end] != b'\n' {
            line_end += 1;
        }
    }
    if line_end < bytes.len() && bytes[line_end] == b'\r' {
        line_end += 1;
    }
    if line_end < bytes.len() && bytes[line_end] == b'\n' {
        line_end += 1;
    }
    line_start..line_end
}

fn preceding_blank_line(body: &str, pos: usize) -> Option<Range<usize>> {
    let bytes = body.as_bytes();
    if pos == 0 || bytes[pos - 1] != b'\n' {
        return None;
    }
    let mut prev_end = pos - 1;
    if prev_end > 0 && bytes[prev_end - 1] == b'\r' {
        prev_end -= 1;
    }
    let mut prev_start = prev_end;
    while prev_start > 0 && bytes[prev_start - 1] != b'\n' {
        prev_start -= 1;
    }
    bytes[prev_start..prev_end]
        .iter()
        .all(|b| matches!(b, b' ' | b'\t'))
        .then_some(prev_start..pos)
}

fn following_blank_line(body: &str, pos: usize) -> Option<Range<usize>> {
    let bytes = body.as_bytes();
    let mut cur = pos;
    while cur < bytes.len() && matches!(bytes[cur], b' ' | b'\t') {
        cur += 1;
    }
    if cur < bytes.len() && bytes[cur] == b'\r' {
        cur += 1;
    }
    if cur < bytes.len() && bytes[cur] == b'\n' {
        return Some(pos..cur + 1);
    }
    None
}

fn after_line_end(body: &str, pos: usize) -> usize {
    let bytes = body.as_bytes();
    let mut cur = pos;
    while cur < bytes.len() && bytes[cur] != b'\n' {
        cur += 1;
    }
    if cur < bytes.len() { cur + 1 } else { cur }
}

fn line_indent(body: &str, pos: usize) -> &str {
    let bytes = body.as_bytes();
    let mut line_start = pos;
    while line_start > 0 && bytes[line_start - 1] != b'\n' {
        line_start -= 1;
    }
    let mut indent_end = line_start;
    while indent_end < pos && matches!(bytes[indent_end], b' ' | b'\t') {
        indent_end += 1;
    }
    &body[line_start..indent_end]
}

fn apply_edits(body: &str, mut edits: Vec<(Range<usize>, String)>) -> Result<String, String> {
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let mut out = String::with_capacity(body.len() + 256);
    let mut cursor = 0usize;
    for (range, replacement) in edits {
        if range.start < cursor || range.end < range.start || range.end > body.len() {
            return Err("Codex settings edit spans overlapped unexpectedly.".into());
        }
        out.push_str(&body[cursor..range.start]);
        out.push_str(&replacement);
        cursor = range.end;
    }
    out.push_str(&body[cursor..]);
    Ok(out)
}

fn is_owned_path(path: &[String], name: &str) -> bool {
    path.len() >= 2 && path[0] == "mcp_servers" && path[1] == name
}

fn top_level_inline_mcp_servers(items: &[TopItem]) -> Option<&InlineTableInfo> {
    items.iter().find_map(|item| match item {
        TopItem::KeyVal {
            full_path,
            inline_table: Some(info),
            ..
        } if full_path.len() == 1 && full_path[0] == "mcp_servers" => Some(info),
        _ => None,
    })
}

fn splice_register(
    body: &str,
    name: &str,
    launch: &Launch,
    token: &str,
    nl: &str,
) -> Result<String, String> {
    let items = scan_top_level(body)?;
    if let Some(info) = top_level_inline_mcp_servers(&items) {
        return splice_inline_register(body, info, name, launch, token, nl);
    }

    let owned: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| match item {
            TopItem::TableHeader { path, .. } if is_owned_path(path, name) => Some(idx),
            TopItem::KeyVal { full_path, .. } if is_owned_path(full_path, name) => Some(idx),
            _ => None,
        })
        .collect();

    // Case 1: single existing `[mcp_servers]\n<name> = { ... }` or `mcp_servers.<name> = ...`.
    if owned.len() == 1
        && let TopItem::KeyVal {
            full_path,
            val_range,
            ..
        } = &items[owned[0]]
        && full_path.len() == 2
    {
        return apply_edits(
            body,
            vec![(val_range.clone(), format_inline_entry(launch, token))],
        );
    }

    let block = format_standard_block(name, launch, token, nl);

    // Case 2: at least one `[mcp_servers.<name>...]` header exists -> replace the first in place.
    if let Some(&first_header) = owned
        .iter()
        .find(|&&idx| matches!(items[idx], TopItem::TableHeader { .. }))
    {
        let mut edits = Vec::new();
        let mut prev_end = 0usize;
        for &idx in &owned {
            if idx == first_header {
                let TopItem::TableHeader { line_range, .. } = &items[idx] else {
                    unreachable!();
                };
                edits.push((line_range.clone(), block.clone()));
                prev_end = line_range.end;
            } else {
                let range = match &items[idx] {
                    TopItem::TableHeader { line_range, .. } => {
                        let start = preceding_blank_line(body, line_range.start)
                            .filter(|blank| blank.start >= prev_end)
                            .map_or(line_range.start, |blank| blank.start);
                        start..line_range.end
                    }
                    TopItem::KeyVal { line_range, .. } => line_range.clone(),
                };
                prev_end = range.end;
                edits.push((range, String::new()));
            }
        }
        return apply_edits(body, edits);
    }

    // Case 3: dotted keys only (no table header) or entry is missing -> delete dotted keys if any, then append.
    let base = if owned.is_empty() {
        body.to_owned()
    } else {
        delete_owned_top_items(body, &items, &owned)?
    };
    Ok(append_standard_block(&base, &block, nl))
}

fn splice_unregister(body: &str, name: &str) -> Result<String, String> {
    let items = scan_top_level(body)?;
    if let Some(info) = top_level_inline_mcp_servers(&items) {
        let owned: Vec<usize> = info
            .entries
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| {
                (entry.key_path.first().map(String::as_str) == Some(name)).then_some(idx)
            })
            .collect();
        return remove_inline_entries(body, info, &owned);
    }

    let owned: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| match item {
            TopItem::TableHeader { path, .. } if is_owned_path(path, name) => Some(idx),
            TopItem::KeyVal { full_path, .. } if is_owned_path(full_path, name) => Some(idx),
            _ => None,
        })
        .collect();
    delete_owned_top_items(body, &items, &owned)
}

fn delete_owned_top_items(
    body: &str,
    items: &[TopItem],
    owned: &[usize],
) -> Result<String, String> {
    let mut raw_ranges: Vec<Range<usize>> = Vec::with_capacity(owned.len());
    let mut prev_end = 0usize;
    for &idx in owned {
        let range = match &items[idx] {
            TopItem::TableHeader { line_range, .. } => {
                let start = preceding_blank_line(body, line_range.start)
                    .filter(|blank| blank.start >= prev_end)
                    .map_or(line_range.start, |blank| blank.start);
                start..line_range.end
            }
            TopItem::KeyVal { line_range, .. } => line_range.clone(),
        };
        prev_end = range.end;
        raw_ranges.push(range);
    }

    // Merge touching deletion ranges so a top-of-file removal trims one following separator line.
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in raw_ranges {
        if let Some(last) = merged.last_mut()
            && last.end == range.start
        {
            last.end = range.end;
        } else {
            merged.push(range);
        }
    }
    if merged.first().is_some_and(|first| first.start == 0) {
        let next_start = merged.get(1).map_or(body.len(), |r| r.start);
        if let Some(blank) = following_blank_line(body, merged[0].end)
            && blank.end <= next_start
        {
            merged[0].end = blank.end;
        }
    }

    let edits = merged.into_iter().map(|r| (r, String::new())).collect();
    apply_edits(body, edits)
}

fn append_standard_block(body: &str, block: &str, nl: &str) -> String {
    if body.is_empty() {
        return block.to_owned();
    }
    if body.ends_with("\r\n\r\n") || body.ends_with("\n\n") {
        format!("{body}{block}")
    } else if body.ends_with('\n') {
        format!("{body}{nl}{block}")
    } else {
        format!("{body}{nl}{nl}{block}")
    }
}

fn splice_inline_register(
    body: &str,
    info: &InlineTableInfo,
    name: &str,
    launch: &Launch,
    token: &str,
    nl: &str,
) -> Result<String, String> {
    let owned: Vec<usize> = info
        .entries
        .iter()
        .enumerate()
        .filter_map(|(idx, entry)| {
            (entry.key_path.first().map(String::as_str) == Some(name)).then_some(idx)
        })
        .collect();

    // Single direct `<name> = <val>` entry inside `mcp_servers = { ... }`: replace value in place.
    if owned.len() == 1 && info.entries[owned[0]].key_path.len() == 1 {
        let range = info.entries[owned[0]].val_range.clone();
        return apply_edits(body, vec![(range, format_inline_entry(launch, token))]);
    }

    // If there are dotted entries for `<name>` inside `mcp_servers = { ... }`, remove them first,
    // then re-scan and insert cleanly so ranges never collide.
    if !owned.is_empty() {
        let cleaned = remove_inline_entries(body, info, &owned)?;
        let items = scan_top_level(&cleaned)?;
        let cleaned_info = top_level_inline_mcp_servers(&items)
            .ok_or_else(|| "Codex settings lost `mcp_servers` inline table.".to_owned())?;
        return insert_into_inline_table(&cleaned, cleaned_info, name, launch, token, nl);
    }

    insert_into_inline_table(body, info, name, launch, token, nl)
}

fn insert_into_inline_table(
    body: &str,
    info: &InlineTableInfo,
    name: &str,
    launch: &Launch,
    token: &str,
    nl: &str,
) -> Result<String, String> {
    let key = format_toml_key(name);
    let val = format_inline_entry(launch, token);
    let inner = &body[info.open_end..info.close_start];
    let multiline = inner.contains('\n');

    if info.entries.is_empty() {
        if multiline {
            let insert_at = after_line_end(body, info.open_end).min(info.close_start);
            return apply_edits(
                body,
                vec![(insert_at..insert_at, format!("  {key} = {val}{nl}"))],
            );
        }
        let replacement = if inner.chars().all(|c| matches!(c, ' ' | '\t')) {
            format!(" {key} = {val} ")
        } else {
            return apply_edits(
                body,
                vec![(
                    info.close_start..info.close_start,
                    format!(" {key} = {val} "),
                )],
            );
        };
        return apply_edits(body, vec![(info.open_end..info.close_start, replacement)]);
    }

    let last = info.entries.last().unwrap();
    if !multiline {
        if let Some(comma) = &last.comma_after {
            return apply_edits(
                body,
                vec![(comma.end..comma.end, format!(" {key} = {val},"))],
            );
        }
        return apply_edits(
            body,
            vec![(
                last.val_range.end..last.val_range.end,
                format!(", {key} = {val}"),
            )],
        );
    }

    // Multiline inline table.
    let indent = line_indent(body, last.key_start);
    let has_trailing_comma = last.comma_after.is_some();
    let comma_suffix = if has_trailing_comma { "," } else { "" };
    let anchor = last
        .comma_after
        .as_ref()
        .map_or(last.val_range.end, |comma| comma.end);
    let line_after = after_line_end(body, anchor);

    let mut edits = Vec::new();
    if !has_trailing_comma {
        edits.push((last.val_range.end..last.val_range.end, ",".to_owned()));
    }
    if line_after <= info.close_start {
        edits.push((
            line_after..line_after,
            format!("{indent}{key} = {val}{comma_suffix}{nl}"),
        ));
    } else {
        edits.push((
            info.close_start..info.close_start,
            format!("{nl}{indent}{key} = {val}{comma_suffix}{nl}"),
        ));
    }
    apply_edits(body, edits)
}

fn entry_own_line(body: &str, info: &InlineTableInfo, entry: &InlineEntry) -> Option<Range<usize>> {
    let bytes = body.as_bytes();
    let mut line_start = entry.key_start;
    while line_start > info.open_end && matches!(bytes[line_start - 1], b' ' | b'\t') {
        line_start -= 1;
    }
    if line_start == info.open_end || bytes[line_start - 1] != b'\n' {
        return None;
    }
    let after_end = entry
        .comma_after
        .as_ref()
        .filter(|comma| !body[entry.val_range.end..comma.start].contains('\n'))
        .map_or(entry.val_range.end, |comma| comma.end);
    let mut line_end = after_end;
    while line_end < info.close_start && matches!(bytes[line_end], b' ' | b'\t') {
        line_end += 1;
    }
    if line_end < info.close_start && bytes[line_end] == b'\r' {
        line_end += 1;
    }
    if line_end < info.close_start && bytes[line_end] == b'\n' {
        return Some(line_start..line_end + 1);
    }
    None
}

fn remove_inline_entries(
    body: &str,
    info: &InlineTableInfo,
    owned: &[usize],
) -> Result<String, String> {
    if owned.is_empty() {
        return Ok(body.to_owned());
    }
    let kept: Vec<usize> = (0..info.entries.len())
        .filter(|idx| !owned.contains(idx))
        .collect();
    let inner = &body[info.open_end..info.close_start];

    if kept.is_empty() && !inner.contains('#') && !inner.contains('\n') {
        return apply_edits(body, vec![(info.open_end..info.close_start, String::new())]);
    }

    let orig_had_trailing_comma = info
        .entries
        .last()
        .is_some_and(|entry| entry.comma_after.is_some());
    let last_kept = kept.last().copied();
    let drop_last_kept_comma = last_kept.is_some_and(|lk| {
        !orig_had_trailing_comma
            && lk + 1 < info.entries.len()
            && info.entries[lk].comma_after.is_some()
    });

    let bytes = body.as_bytes();
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut last_kept_comma_handled = false;

    for &idx in owned {
        let entry = &info.entries[idx];
        if let Some(line_range) = entry_own_line(body, info, entry) {
            edits.push((line_range, String::new()));
            continue;
        }
        // Single-line (or shared-line) entry inside `{ ... }`.
        if drop_last_kept_comma
            && Some(idx) == last_kept.map(|lk| lk + 1)
            && let Some(prev_comma) = &info.entries[idx - 1].comma_after
            && !body[prev_comma.end..entry.key_start].contains('#')
            && !body[prev_comma.end..entry.key_start].contains('\n')
        {
            let mut end = entry
                .comma_after
                .as_ref()
                .map_or(entry.val_range.end, |c| c.end);
            if entry.comma_after.is_some() {
                while end < info.close_start && matches!(bytes[end], b' ' | b'\t') {
                    end += 1;
                }
            }
            edits.push((prev_comma.start..end, String::new()));
            last_kept_comma_handled = true;
            continue;
        }
        let mut end = entry
            .comma_after
            .as_ref()
            .map_or(entry.val_range.end, |comma| comma.end);
        if entry.comma_after.is_some() {
            while end < info.close_start && matches!(bytes[end], b' ' | b'\t') {
                end += 1;
            }
        }
        edits.push((entry.key_start..end, String::new()));
    }

    if drop_last_kept_comma
        && !last_kept_comma_handled
        && let Some(lk) = last_kept
        && let Some(comma) = &info.entries[lk].comma_after
    {
        edits.push((comma.clone(), String::new()));
    }

    apply_edits(body, edits)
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
        // Direct patching spawns no CLI process.
        assert!(!home.path().join("calls.log").exists());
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

            let state_err = codex.state("evb_viewer", &launch, &token).unwrap_err();
            assert!(
                !state_err.is_empty() && !state_err.contains(&token),
                "{label}: {state_err}"
            );
            let reg_err = codex.register("evb_viewer", &launch, &token).unwrap_err();
            assert!(
                !reg_err.is_empty() && !reg_err.contains(&token),
                "{label}: {reg_err}"
            );
            let unreg_err = codex.unregister("evb_viewer", &launch, &token).unwrap_err();
            assert!(
                !unreg_err.is_empty() && !unreg_err.contains(&token),
                "{label}: {unreg_err}"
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

    #[test]
    fn does_not_lose_concurrent_changes_from_another_program() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.toml");
        std::fs::write(&path, "[mcp_servers.github]\ncommand = \"gh\"\n").unwrap();

        let launch_a = launch(
            Path::new("/opt/EVB Viewer/evb-viewer"),
            "http://127.0.0.1:38671",
        );
        let launch_b = launch(
            Path::new("/opt/EVB Viewer/evb-viewer-next"),
            "http://127.0.0.1:38672",
        );
        let token_a = "a".repeat(64);
        let token_b = "b".repeat(64);

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let home_a = home.path().to_owned();
        let home_b = home.path().to_owned();
        let b_a = barrier.clone();
        let b_b = barrier.clone();
        let la = launch_a.clone();
        let lb = launch_b.clone();
        let ta = token_a.clone();
        let tb = token_b.clone();

        let t1 = std::thread::spawn(move || {
            let c = codex(&home_a);
            b_a.wait();
            c.register("evb_viewer", &la, &ta)
        });
        let t2 = std::thread::spawn(move || {
            let c = codex(&home_b);
            b_b.wait();
            c.register("evb_viewer_next", &lb, &tb)
        });

        t1.join().unwrap().unwrap();
        t2.join().unwrap().unwrap();

        let c = codex(home.path());
        assert_eq!(
            c.state("evb_viewer", &launch_a, &token_a).unwrap(),
            State::Configured
        );
        assert_eq!(
            c.state("evb_viewer_next", &launch_b, &token_b).unwrap(),
            State::Configured
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[mcp_servers.github]"), "{text}");
    }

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
    fn creates_missing_config_privately_and_ignores_blank_codex_home() {
        let dir = tempfile::tempdir().unwrap();
        let codex = Codex {
            program: PathBuf::new(),
            env: vec![
                ("CODEX_HOME".into(), "   ".into()),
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
}
