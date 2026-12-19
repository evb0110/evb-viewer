//! Read-only profile inspector (M09, U1). `--inspect-profile USER_DATA [APP_STATE]` walks an EVB Viewer
//! profile, the Electron user-data folder and, when given or nested as in an automation profile, the
//! app state folder whose namespaces hold the document store. Every entry, file or directory, becomes one
//! JSON line: understood, with what it is and a decoded summary of structured files, or not understood,
//! with the reason. A final line counts both.
//!
//! It only reads. Files open read-only, symlinks are reported and never followed, and nothing is created,
//! renamed, truncated, locked or written, so no recovery runs. Paths that profile JSON names outside the
//! profile (a document's destination, a publish's staged copy, the original it displaced, a kept
//! original, a signed original) are untrusted: they get a stat and a read-only hash, nothing else.
//!
//! The layout follows the Electron owners at the source pin: `packages/document-store` for the store,
//! `electron/settings.ts`, `recentFiles.ts`, `updateHealthMarker.ts`, `file-access/` and the feature
//! stores for the user-data files. Each file is validated once, here, when it is read (W2 item 3).

use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::path::Path;

const USAGE: &str = "usage: evb-viewer-next --inspect-profile USER_DATA_DIR [APP_STATE_DIR]";
const UNTRUSTED: &str =
    "path named by profile JSON: only a read-only stat and hash, never followed further";
/// Larger structured files are not read: no owner writes JSON this size.
const MAX_JSON_BYTES: u64 = 512 * 1024 * 1024;
const BLOCK_BYTES: usize = 64 * 1024;

/// Files at the top of user data that the old app replaces through a sibling temp file.
const REPLACED_FILES: &[&str] = &[
    "settings.json",
    "recentFiles.json",
    "update-health.json",
    "kept-original-notices.json",
    "scan-cleanup-settings.json",
];

/// Entries Chromium and Electron keep in user data. Recognized by name, never read.
const CHROMIUM_ENTRIES: &[&str] = &[
    "Cache",
    "Code Cache",
    "Cookies",
    "Cookies-journal",
    "Crashpad",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "DIPS",
    "DIPS-journal",
    "DIPS-wal",
    "Dictionaries",
    "GPUCache",
    "GrShaderCache",
    "GraphiteDawnCache",
    "IndexedDB",
    "Local State",
    "Local Storage",
    "Network",
    "Network Persistent State",
    "Partitions",
    "Preferences",
    "QuotaManager",
    "QuotaManager-journal",
    "Service Worker",
    "Session Storage",
    "Shared Dictionary",
    "SharedStorage",
    "SharedStorage-wal",
    "ShaderCache",
    "SingletonCookie",
    "SingletonLock",
    "SingletonSocket",
    "TransportSecurity",
    "Trust Tokens",
    "Trust Tokens-journal",
    "VideoDecodeStats",
    "WebStorage",
    "blob_storage",
    "databases",
    "lockfile",
];

/// `managedScratchTemp.ts`: `mkdtemp(prefix)` directories in a namespace.
const SCRATCH_PREFIXES: &[&str] = &[
    "engine-",
    "pdfExport-",
    "pdfExport-scope-",
    "qpdfArgs-",
    "qpdfOutput-",
    "pdf-page-ops-",
    "native-command-",
    "djvu-export-",
    "djvu-image-export-",
    "djvu-tiff-export-",
    "scan-cleanup-preview-",
];

/// The one error at this boundary (W6): a usage or root failure ends the walk with a code and a message.
#[derive(Debug)]
pub struct InspectError {
    pub code: &'static str,
    pub message: String,
}

pub fn main(mut args: impl Iterator<Item = OsString>) -> i32 {
    let (Some(profile), state, None) = (args.next(), args.next(), args.next()) else {
        eprintln!("{USAGE}");
        return 2;
    };
    let stdout = io::stdout();
    match inspect(
        Path::new(&profile),
        state.as_deref().map(Path::new),
        &mut stdout.lock(),
    ) {
        Ok(_) => 0,
        Err(error) => {
            eprintln!("evb-viewer-next: {}: {}", error.code, error.message);
            1
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub understood: usize,
    pub not_understood: usize,
}

/// Walks `profile` (user data) and, when given, `state` (the app state folder), writing one line per entry.
pub fn inspect(
    profile: &Path,
    state: Option<&Path>,
    out: &mut impl Write,
) -> Result<Totals, InspectError> {
    let mut walker = Walker {
        out,
        totals: Totals::default(),
        root: "profile",
    };
    walker.walk_root(profile, &Scope::Profile)?;
    if let Some(state) = state {
        walker.root = "state";
        walker.walk_root(state, &Scope::AppState)?;
    }
    let Walker { out, totals, .. } = walker;
    let line = json!({
        "summary": true,
        "understood": totals.understood,
        "notUnderstood": totals.not_understood,
    });
    writeln!(out, "{line}").map_err(output_error)?;
    Ok(totals)
}

fn output_error(error: io::Error) -> InspectError {
    InspectError {
        code: "output",
        message: error.to_string(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry<'a> {
    root: &'static str,
    path: &'a str,
    kind: &'static str,
    status: &'static str,
    owner: &'static str,
    what: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<&'a Value>,
}

#[derive(Clone)]
struct Refusal {
    reason: &'static str,
    detail: String,
}

fn refuse(reason: &'static str, detail: impl Into<String>) -> Refusal {
    Refusal {
        reason,
        detail: detail.into(),
    }
}

type Outcome = Result<Option<Value>, Refusal>;

/// What one entry is, and how its children, if it is a directory, are classified.
struct Found {
    owner: &'static str,
    what: String,
    outcome: Outcome,
    inner: Scope,
}

/// Where a directory sits in the profile.
enum Scope {
    Profile,
    AppState,
    Namespace,
    Store,
    Documents,
    Document(Box<Doc>),
    Workspaces,
    SignedOriginals,
    Assistant,
    AgentMcp,
    Tessdata,
    ScanCleanup,
    ScanOutput,
    /// Everything below has the same class as the directory that holds it.
    Inside {
        owner: &'static str,
        what: String,
        refusal: Option<Refusal>,
    },
}

fn known(owner: &'static str, what: impl Into<String>) -> Found {
    let what = what.into();
    Found {
        owner,
        inner: Scope::Inside {
            owner,
            what: format!("inside: {what}"),
            refusal: None,
        },
        what,
        outcome: Ok(None),
    }
}

fn decoded(owner: &'static str, what: impl Into<String>, outcome: Outcome) -> Found {
    Found {
        outcome,
        ..known(owner, what)
    }
}

fn within(what: impl Into<String>, inner: Scope) -> Found {
    Found {
        inner,
        ..known("evb", what)
    }
}

fn unknown(detail: &str) -> Found {
    let refusal = refuse("unknown-name", detail);
    Found {
        owner: "unknown",
        what: "not an entry any owner at the source pin writes".into(),
        outcome: Err(refusal.clone()),
        inner: Scope::Inside {
            owner: "unknown",
            what: "inside a directory that is not understood".into(),
            refusal: Some(refusal),
        },
    }
}

struct Walker<'a, W: Write> {
    out: &'a mut W,
    totals: Totals,
    root: &'static str,
}

impl<W: Write> Walker<'_, W> {
    fn walk_root(&mut self, root: &Path, scope: &Scope) -> Result<(), InspectError> {
        let names = list(root).map_err(|error| InspectError {
            code: "unreadable-root",
            message: format!("{}: {error}", root.display()),
        })?;
        self.walk_names(root, "", names, scope)
    }

    fn walk_names(
        &mut self,
        dir: &Path,
        rel: &str,
        names: Vec<OsString>,
        scope: &Scope,
    ) -> Result<(), InspectError> {
        for name in names {
            let path = dir.join(&name);
            let shown = name.to_string_lossy();
            let rel = if rel.is_empty() {
                shown.to_string()
            } else {
                format!("{rel}/{shown}")
            };
            let meta = fs::symlink_metadata(&path);
            let kind = match &meta {
                Ok(meta) if meta.file_type().is_symlink() => "symlink",
                Ok(meta) if meta.is_dir() => "dir",
                Ok(meta) if meta.is_file() => "file",
                Ok(_) => "other",
                Err(_) => "unknown",
            };
            let mut found = match (&meta, name.to_str()) {
                (Err(error), _) => Found {
                    outcome: Err(refuse("unreadable", error.to_string())),
                    ..known("unknown", "an entry whose metadata cannot be read")
                },
                (Ok(_), None) => unknown("the name is not valid Unicode"),
                (Ok(meta), Some(name)) => classify(scope, name, &path, meta),
            };
            let children = if kind == "dir" {
                match list(&path) {
                    Ok(children) => Some(children),
                    Err(error) => {
                        found.outcome = Err(refuse("unreadable", error.to_string()));
                        None
                    }
                }
            } else {
                None
            };
            self.emit(&rel, kind, &found)?;
            if let Some(children) = children {
                self.walk_names(&path, &rel, children, &found.inner)?;
            }
        }
        Ok(())
    }

    fn emit(&mut self, path: &str, kind: &'static str, found: &Found) -> Result<(), InspectError> {
        let (status, summary, reason, detail) = match &found.outcome {
            Ok(summary) => ("understood", summary.as_ref(), None, None),
            Err(refusal) => (
                "not-understood",
                None,
                Some(refusal.reason),
                Some(refusal.detail.as_str()),
            ),
        };
        if found.outcome.is_ok() {
            self.totals.understood += 1;
        } else {
            self.totals.not_understood += 1;
        }
        let entry = Entry {
            root: self.root,
            path,
            kind,
            status,
            owner: found.owner,
            what: &found.what,
            reason,
            detail,
            summary,
        };
        let line = serde_json::to_string(&entry).map_err(|error| InspectError {
            code: "output",
            message: error.to_string(),
        })?;
        writeln!(self.out, "{line}").map_err(output_error)
    }
}

/// Entry names of `dir`, sorted so that two runs print the same lines.
fn list(dir: &Path) -> io::Result<Vec<OsString>> {
    let mut names = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

fn classify(scope: &Scope, name: &str, path: &Path, meta: &Metadata) -> Found {
    match scope {
        Scope::Profile => profile_entry(name, path, meta),
        Scope::AppState => match name.strip_prefix("evb-viewer-") {
            Some(namespace) if meta.is_dir() && is_namespace(namespace) => within(
                "app state namespace of one profile (appTempNamespace.ts)",
                Scope::Namespace,
            ),
            _ => unknown("not an app state namespace name"),
        },
        Scope::Namespace => namespace_entry(name, path, meta),
        Scope::Store => match name {
            "documents" if meta.is_dir() => within("document directories", Scope::Documents),
            "workspaces" if meta.is_dir() => {
                within("window workspace checkpoints", Scope::Workspaces)
            }
            "signed-originals" if meta.is_dir() => {
                within("signed original registry", Scope::SignedOriginals)
            }
            _ => unknown("not a document store entry"),
        },
        Scope::Documents if meta.is_dir() && is_store_id(name) => within(
            "document directory",
            Scope::Document(Box::new(Doc::read(path))),
        ),
        Scope::Documents => {
            unknown("not a document directory id; the old app's collection skips it")
        }
        Scope::Document(doc) => doc.entry(name, path, meta),
        Scope::Workspaces => workspace_entry(name, path, meta),
        Scope::SignedOriginals => signed_original_entry(name, path, meta),
        Scope::Assistant => match name {
            "providers.json" => decoded(
                "evb",
                "assistant provider instances (assistantInstances.ts); secrets are opaque",
                read_json(path, meta).and_then(|value| providers(&value)),
            ),
            "cwd" if meta.is_dir() => known("evb", "assistant working directory"),
            _ => replaced_sibling(name, &["providers.json"])
                .unwrap_or_else(|| unknown("not an assistant store entry")),
        },
        Scope::AgentMcp => match name {
            "bearer-token" => decoded(
                "evb",
                "local MCP bearer token (localMcpTokenStore.ts); the value is never printed",
                read_bytes(path, meta).map(|bytes| {
                    let well_formed = bytes.len() == 64 && bytes.iter().all(u8::is_ascii_hexdigit);
                    Some(json!({ "bytes": bytes.len(), "wellFormed": well_formed }))
                }),
            ),
            _ => unknown("not a local MCP token entry"),
        },
        Scope::Tessdata => tessdata_entry(name, meta),
        Scope::ScanCleanup => match name {
            "output" if meta.is_dir() => within("scan cleanup outputs", Scope::ScanOutput),
            _ => unknown("not a scan cleanup entry"),
        },
        Scope::ScanOutput => match name {
            ".evb-scan-cleanup-completed-outputs.json" => decoded(
                "evb",
                "scan cleanup completed-output journal (generatedOutputs.ts)",
                read_json(path, meta).and_then(|value| completed_outputs(&value)),
            ),
            _ if meta.is_dir() => known("evb", "one scan cleanup output"),
            _ => unknown("not a scan cleanup output entry"),
        },
        Scope::Inside {
            owner,
            what,
            refusal,
        } => Found {
            owner,
            what: what.clone(),
            outcome: refusal.clone().map_or(Ok(None), Err),
            inner: Scope::Inside {
                owner,
                what: what.clone(),
                refusal: refusal.clone(),
            },
        },
    }
}

fn profile_entry(name: &str, path: &Path, meta: &Metadata) -> Found {
    let dir = meta.is_dir();
    match name {
        "settings.json" => decoded(
            "evb",
            "settings (settings.ts)",
            read_json(path, meta).and_then(|value| settings(&value)),
        ),
        "recentFiles.json" => decoded(
            "evb",
            "recent files and their reading views (recentFiles.ts)",
            read_json(path, meta).and_then(|value| recent_files(&value)),
        ),
        "update-health.json" => decoded(
            "evb",
            "pending update health marker (updateHealthMarker.ts)",
            read_json(path, meta).and_then(|value| update_health(&value)),
        ),
        "kept-original-notices.json" => decoded(
            "evb",
            "kept original notices (keptOriginalNotices.ts)",
            read_json(path, meta).and_then(|value| kept_notices(&value)),
        ),
        "scan-cleanup-settings.json" => decoded(
            "evb",
            "scan cleanup settings (scanCleanupSettings.ts)",
            read_json(path, meta).and_then(|value| versioned_object(&value)),
        ),
        "startup-crash-marker.json" => decoded(
            "evb",
            "startup crash marker (sentry.ts); the old app reads and removes it at startup",
            read_json(path, meta).and_then(|value| object(&value).map(|_| None)),
        ),
        "workspace-checkpoint.json" => decoded(
            "evb",
            "workspace checkpoint of an earlier release",
            read_json(path, meta).and_then(|value| object(&value).map(|_| None)),
        ),
        "workspace-recovery" if dir => {
            known("evb", "workspace recovery records of an earlier release")
        }
        "evb-viewer-state" if dir => within(
            "app state folder of an automation profile (appTempNamespace.ts)",
            Scope::AppState,
        ),
        "assistant" if dir => within("assistant store", Scope::Assistant),
        "agent-mcp" if dir => within("local MCP token store", Scope::AgentMcp),
        "tessdata" if dir => within(
            "downloaded OCR language models (languageModels.ts)",
            Scope::Tessdata,
        ),
        "scan-cleanup" if dir => within(
            "scan cleanup data (generatedOutputs.ts)",
            Scope::ScanCleanup,
        ),
        "bug-reports" if dir => known("evb", "bug report bundles (writeHostBugReportBundle.ts)"),
        "assistant-chat" if dir => known(
            "evb",
            "assistant chat storage of an earlier release; the old app removes it at startup",
        ),
        "codex" if dir => known(
            "evb",
            "assistant local setup binaries (assistantLocalSetups.ts)",
        ),
        "logs" if dir => known("evb", "application logs"),
        "sentry" if dir => known("sentry-sdk", "Sentry SDK state; not read"),
        ".DS_Store" => known("os", "Finder metadata; not read"),
        _ if CHROMIUM_ENTRIES.contains(&name) => {
            known("chromium", "Chromium and Electron state; not read")
        }
        _ => replaced_sibling(name, REPLACED_FILES)
            .unwrap_or_else(|| unknown("not a user data entry any owner at the source pin writes")),
    }
}

/// Files beside a replaced store file: `atomicReplace.ts` temps and Windows journals, quarantined copies.
fn replaced_sibling(name: &str, files: &[&str]) -> Option<Found> {
    if let Some(hex) = name
        .strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(".tmp"))
        && is_hex(hex, 16)
    {
        return Some(known(
            "evb",
            "temporary file of an interrupted atomic replace (makeSiblingTempPath)",
        ));
    }
    files.iter().find_map(|file| {
        let rest = name.strip_prefix(file)?;
        if rest == ".evb-atomic-replace.json" {
            return Some(known(
                "evb",
                format!("Windows atomic replace journal of {file}"),
            ));
        }
        if let Some(hex) = rest.strip_prefix(".bak-")
            && is_hex(hex, 16)
        {
            return Some(known(
                "evb",
                format!("Windows atomic replace backup of {file}"),
            ));
        }
        let millis = rest.strip_prefix('.')?.strip_suffix(".corrupt")?;
        (!millis.is_empty() && millis.bytes().all(|byte| byte.is_ascii_digit())).then(|| {
            known(
                "evb",
                format!("quarantined unreadable copy of {file}, kept by the old app; not read"),
            )
        })
    })
}

fn namespace_entry(name: &str, path: &Path, meta: &Metadata) -> Found {
    let dir = meta.is_dir();
    match name {
        ".evb-app-temp-owner.json" => decoded(
            "evb",
            "namespace owner marker (appTempDir.ts)",
            read_json(path, meta).and_then(|value| namespace_owner(&value, path)),
        ),
        "document-store" if dir => within("document store (documentStore.ts)", Scope::Store),
        "pinned-revisions" if dir => known("evb", "pinned document revisions"),
        ".evb-scan-cleanup-sidecars" if dir => known("evb", "managed native process registry"),
        "engine-checkpoints" if dir => known("evb", "engine checkpoints"),
        "djvu-artifact-jobs" | "djvu-search" if dir => known("evb", "DjVu scratch"),
        _ => {
            let prefix = SCRATCH_PREFIXES.iter().find(|prefix| {
                name.strip_prefix(**prefix).is_some_and(|suffix| {
                    suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                })
            });
            match prefix {
                Some(prefix) if dir => {
                    known("evb", format!("managed scratch directory ({prefix})"))
                }
                _ => replaced_sibling(name, &[]).unwrap_or_else(|| {
                    unknown("not a namespace entry any owner at the source pin writes")
                }),
            }
        }
    }
}

fn tessdata_entry(name: &str, meta: &Metadata) -> Found {
    if let Some(code) = name.strip_suffix(".traineddata")
        && is_language_code(code)
    {
        return Found {
            outcome: Ok(Some(json!({ "bytes": meta.len() }))),
            ..known("evb", format!("OCR language model {code}"))
        };
    }
    if let Some((model, _)) = name.split_once(".traineddata.download-")
        && is_language_code(model)
    {
        return known(
            "evb",
            format!("interrupted download of OCR language model {model}"),
        );
    }
    unknown("not an OCR language model name")
}

fn is_language_code(code: &str) -> bool {
    !code.is_empty()
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn workspace_entry(name: &str, path: &Path, meta: &Metadata) -> Found {
    let Some(window) = name.strip_suffix(".json").filter(|id| is_store_id(id)) else {
        return known(
            "evb",
            "not a checkpoint name (a crashed checkpoint write); the old app's collection removes it",
        );
    };
    let store = path.parent().and_then(Path::parent).unwrap_or(path);
    decoded(
        "evb",
        format!("workspace checkpoint of window {window} (workspaceCheckpoint.ts)"),
        read_json(path, meta).and_then(|value| checkpoint(&value, store)),
    )
}

fn signed_original_entry(name: &str, path: &Path, meta: &Metadata) -> Found {
    let store = path.parent().and_then(Path::parent).unwrap_or(path);
    let Some(id) = name.strip_suffix(".json").filter(|id| is_store_id(id)) else {
        return known(
            "evb",
            "not a registry record name; the old app's collection removes it",
        );
    };
    if !store.join("documents").join(id).is_dir() {
        return known(
            "evb",
            format!(
                "signed original record of absent document {id}; the old app's collection removes it"
            ),
        );
    }
    decoded(
        "evb",
        format!("signed original record of document {id} (signedOriginalProtection.ts)"),
        read_json(path, meta).and_then(|value| signed_original(&value)),
    )
}

// ---- Persisted files, each decoded once as its owner reads it.

fn read_bytes(path: &Path, meta: &Metadata) -> Result<Vec<u8>, Refusal> {
    if !meta.is_file() {
        return Err(refuse(
            "not-a-file",
            "expected a regular file; a symlink or special file is not followed",
        ));
    }
    if meta.len() > MAX_JSON_BYTES {
        return Err(refuse(
            "unreadable",
            format!("{} bytes is too large to decode", meta.len()),
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .map_err(|error| refuse("unreadable", error.to_string()))?;
    Ok(bytes)
}

fn read_json(path: &Path, meta: &Metadata) -> Result<Value, Refusal> {
    serde_json::from_slice(&read_bytes(path, meta)?)
        .map_err(|error| refuse("malformed-json", error.to_string()))
}

fn object(value: &Value) -> Result<&Map<String, Value>, Refusal> {
    value
        .as_object()
        .ok_or_else(|| refuse("invalid-shape", "expected a JSON object"))
}

fn shape(detail: &str) -> Refusal {
    refuse("invalid-shape", detail)
}

/// `version` checked as the owner checks it: a number other than `supported` is a newer, unsupported store.
fn exact_version(record: &Map<String, Value>, supported: u64) -> Result<(), Refusal> {
    match record.get("version").and_then(Value::as_f64) {
        Some(version) if version == supported as f64 => Ok(()),
        Some(version) => Err(refuse(
            "unsupported-version",
            format!("version {version}; this reader knows version {supported}"),
        )),
        None => Err(shape("no numeric version")),
    }
}

fn settings(value: &Value) -> Outcome {
    let record = object(value)?;
    let version = record.get("version").and_then(Value::as_f64);
    if let Some(version) = version
        && version > 2.0
    {
        return Err(refuse(
            "unsupported-version",
            format!("settings schema {version}; this reader knows up to 2 (settings.ts)"),
        ));
    }
    Ok(Some(json!({
        "version": record.get("version"),
        "keys": record.len(),
        "clientDiagnosticsPreference": record.get("clientDiagnosticsPreference").and_then(Value::as_str),
        "updateChannel": record.get("updateChannel").and_then(Value::as_str),
    })))
}

fn recent_files(value: &Value) -> Outcome {
    let record = object(value)?;
    let files = record
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| shape("no files array"))?;
    let valid = files
        .iter()
        .filter(|file| {
            file.as_object().is_some_and(|file| {
                file.get("originalPath").is_some_and(Value::is_string)
                    && file.get("fileName").is_some_and(Value::is_string)
                    && file.get("timestamp").is_some_and(Value::is_number)
                    && file.get("fileSize").is_some_and(Value::is_number)
            })
        })
        .count();
    Ok(Some(json!({
        "version": record.get("version"),
        "entries": files.len(),
        "validEntries": valid,
    })))
}

fn update_health(value: &Value) -> Outcome {
    let record = object(value)?;
    exact_version(record, 1)?;
    let pending = record.get("pendingVersion").and_then(Value::as_str);
    let attempts = record.get("startupAttempts").and_then(Value::as_f64);
    if pending.is_none()
        || attempts.is_none()
        || !record
            .get("installRequestedAt")
            .is_some_and(Value::is_number)
    {
        return Err(shape(
            "expected pendingVersion, installRequestedAt and startupAttempts",
        ));
    }
    Ok(Some(
        json!({ "pendingVersion": pending, "startupAttempts": attempts }),
    ))
}

fn kept_notices(value: &Value) -> Outcome {
    let record = object(value)?;
    let kept: Vec<Value> = record
        .values()
        .filter_map(Value::as_str)
        .map(|kept| external("keptOriginal", kept, &[]))
        .collect();
    Ok(Some(json!({ "notices": kept.len(), "external": kept })))
}

fn versioned_object(value: &Value) -> Outcome {
    let record = object(value)?;
    Ok(Some(json!({ "version": record.get("version") })))
}

fn completed_outputs(value: &Value) -> Outcome {
    let entries = value
        .as_array()
        .ok_or_else(|| shape("expected an array of completed outputs"))?;
    let valid = entries
        .iter()
        .filter(|entry| {
            entry.get("version").and_then(Value::as_f64) == Some(1.0)
                && entry.get("outputPdfPath").is_some_and(Value::is_string)
        })
        .count();
    Ok(Some(
        json!({ "entries": entries.len(), "validEntries": valid }),
    ))
}

fn providers(value: &Value) -> Outcome {
    let record = object(value)?;
    exact_version(record, 1)?;
    let instances = record
        .get("instances")
        .and_then(Value::as_array)
        .ok_or_else(|| shape("no instances array"))?;
    let mut summary = Vec::new();
    for instance in instances {
        let instance = object(instance)?;
        let driver = instance.get("driver").and_then(Value::as_str);
        if !instance.get("id").is_some_and(Value::is_string)
            || !matches!(driver, Some("codex" | "claude" | "pi"))
            || !instance.get("displayName").is_some_and(Value::is_string)
            || !instance.get("enabled").is_some_and(Value::is_boolean)
        {
            return Err(shape(
                "an instance lacks id, a known driver, displayName or enabled",
            ));
        }
        let environment = instance.get("environment").and_then(Value::as_array);
        let protected = environment
            .into_iter()
            .flatten()
            .filter(|entry| entry.get("encrypted").is_some())
            .count()
            + usize::from(instance.get("launchArgsEncrypted").is_some());
        summary.push(json!({
            "id": instance.get("id"),
            "driver": driver,
            "enabled": instance.get("enabled"),
            "protectedFields": protected,
            "environmentEntries": environment.map_or(0, Vec::len),
        }));
    }
    Ok(Some(json!({
        "version": 1,
        "instances": summary,
        "secrets": "opaque; no value is printed or decrypted",
    })))
}

fn namespace_owner(value: &Value, path: &Path) -> Outcome {
    let record = object(value)?;
    let namespace = record
        .get("namespace")
        .and_then(Value::as_str)
        .filter(|namespace| is_namespace(namespace))
        .ok_or_else(|| shape("no valid namespace"))?;
    if !record
        .get("userDataPath")
        .and_then(Value::as_str)
        .is_some_and(|path| !path.trim().is_empty())
        || !record
            .get("pid")
            .and_then(Value::as_u64)
            .is_some_and(|pid| pid >= 1)
        || !record.get("startedAt").is_some_and(Value::is_number)
    {
        return Err(shape("expected userDataPath, pid and startedAt"));
    }
    let directory = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str());
    Ok(Some(json!({
        "pid": record.get("pid"),
        "matchesDirectory": directory == Some(format!("evb-viewer-{namespace}").as_str()),
    })))
}

fn checkpoint(value: &Value, store: &Path) -> Outcome {
    let record = object(value)?;
    exact_version(record, 1)?;
    let tabs = record
        .get("tabs")
        .and_then(Value::as_object)
        .ok_or_else(|| shape("no tabs record"))?;
    let mut directories = Vec::new();
    for tab in tabs.values() {
        let directory = tab
            .get("directory")
            .and_then(Value::as_str)
            .filter(|id| is_store_id(id))
            .ok_or_else(|| shape("a tab names no valid document directory"))?;
        directories.push(json!({
            "directory": directory,
            "exists": store.join("documents").join(directory).is_dir(),
        }));
    }
    Ok(Some(json!({
        "tabs": tabs.len(),
        "directories": directories,
        "hasLayout": record.get("layout").is_some_and(|layout| !layout.is_null()),
    })))
}

fn signed_original(value: &Value) -> Outcome {
    let record = object(value)?;
    exact_version(record, 1)?;
    let raw = record
        .get("rawPath")
        .and_then(Value::as_str)
        .filter(|raw| !raw.is_empty())
        .ok_or_else(|| shape("no rawPath"))?;
    let nullable = |key| {
        record
            .get(key)
            .is_some_and(|value| value.is_null() || value.is_string())
    };
    if !record.get("lookupPath").is_some_and(Value::is_string)
        || !nullable("realPath")
        || !nullable("dev")
        || !nullable("ino")
    {
        return Err(shape("expected lookupPath, realPath, dev and ino"));
    }
    Ok(Some(
        json!({ "external": [external("signedOriginal", raw, &[])] }),
    ))
}

// ---- The document store manifest, decoded exactly as `manifest.ts` `isManifest` accepts it.

struct Revision {
    id: u64,
    /// `None` for a destination revision: revision 1 kept as the destination's witness alone.
    file: Option<String>,
    length: u64,
    witness: Option<String>,
    open_only: bool,
}

struct Pending {
    destination: String,
    witness: Option<String>,
    temp: Option<String>,
    baseline: Option<String>,
}

struct Manifest {
    ext: String,
    next: u64,
    current: Option<Revision>,
    history: Vec<Revision>,
    destination: Option<String>,
    baseline: Option<String>,
    drafts: Option<String>,
    pending: Option<Pending>,
    unsettled: Vec<Pending>,
}

fn opt_str(record: &Map<String, Value>, key: &str) -> Result<Option<String>, Refusal> {
    match record.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(shape(&format!("{key} is not a string"))),
    }
}

/// `isCount`: a safe non-negative integer.
fn count(value: Option<&Value>) -> Option<u64> {
    let number = value?.as_f64()?;
    (number >= 0.0 && number.fract() == 0.0 && number <= 9_007_199_254_740_991.0)
        .then_some(number as u64)
}

fn optional_true(record: &Map<String, Value>, key: &str) -> Result<bool, Refusal> {
    match record.get(key) {
        None => Ok(false),
        Some(Value::Bool(true)) => Ok(true),
        Some(_) => Err(shape(&format!("{key} is neither absent nor true"))),
    }
}

fn revision(value: &Value) -> Result<Revision, Refusal> {
    let record = object(value)?;
    opt_str(record, "textIdentity")?;
    if record.contains_key("file") {
        let file = opt_str(record, "file")?.filter(|file| is_revision_file(file));
        let (Some(id), Some(file), Some(length)) =
            (count(record.get("id")), file, count(record.get("length")))
        else {
            return Err(shape("a revision lacks id, a revision file name or length"));
        };
        let foreign = record.get("foreign");
        if foreign.is_some_and(|foreign| !matches!(foreign.as_str(), Some("staged" | "committed")))
        {
            return Err(shape("foreign is neither staged nor committed"));
        }
        optional_true(record, "ocrApplied")?;
        return Ok(Revision {
            id,
            file: Some(file),
            length,
            witness: opt_str(record, "witness")?,
            open_only: optional_true(record, "openOnly")?,
        });
    }
    let witness = opt_str(record, "witness")?;
    if record.get("id").and_then(Value::as_f64) != Some(1.0) || witness.is_none() {
        return Err(shape(
            "a destination revision is not revision 1 with a witness",
        ));
    }
    Ok(Revision {
        id: 1,
        file: None,
        length: 0,
        witness,
        open_only: false,
    })
}

fn pending(value: &Value) -> Result<Pending, Refusal> {
    let record = object(value)?;
    Ok(Pending {
        destination: opt_str(record, "destination")?
            .ok_or_else(|| shape("a publish record has no destination"))?,
        witness: opt_str(record, "witness")?,
        temp: opt_str(record, "temp")?,
        baseline: opt_str(record, "baseline")?,
    })
}

fn decode_manifest(value: &Value) -> Result<Manifest, Refusal> {
    let record = object(value)?;
    exact_version(record, 1)?;
    let ext = opt_str(record, "ext")?
        .filter(|ext| {
            (1..=16).contains(&ext.len()) && ext.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
        .ok_or_else(|| shape("no valid ext"))?;
    opt_str(record, "name")?;
    opt_str(record, "destinationTextIdentity")?;
    let next = count(record.get("next")).ok_or_else(|| shape("next is not a count"))?;
    let history = record
        .get("history")
        .and_then(Value::as_array)
        .ok_or_else(|| shape("history is not an array"))?
        .iter()
        .map(revision)
        .collect::<Result<_, _>>()?;
    let current = record.get("current").map(revision).transpose()?;
    if current
        .as_ref()
        .is_some_and(|current| current.file.is_none())
    {
        return Err(shape("current is not a file revision"));
    }
    let drafts = opt_str(record, "drafts")?;
    if drafts
        .as_deref()
        .is_some_and(|drafts| !is_drafts_file(drafts))
    {
        return Err(shape("drafts is not a drafts file name"));
    }
    let unsettled = match record.get("unsettled") {
        None => Vec::new(),
        Some(Value::Array(records)) => records.iter().map(pending).collect::<Result<_, _>>()?,
        Some(_) => return Err(shape("unsettled is not an array")),
    };
    Ok(Manifest {
        ext,
        next,
        current,
        history,
        destination: opt_str(record, "destination")?,
        baseline: opt_str(record, "baseline")?,
        drafts,
        pending: record.get("pendingPublish").map(pending).transpose()?,
        unsettled,
    })
}

struct Doc {
    manifest: Result<Option<Manifest>, Refusal>,
}

impl Doc {
    fn read(dir: &Path) -> Doc {
        let path = dir.join("manifest.json");
        let manifest = match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(refuse("unreadable", error.to_string())),
            Ok(meta) => read_json(&path, &meta)
                .and_then(|value| decode_manifest(&value))
                .map(Some),
        };
        Doc { manifest }
    }

    fn entry(&self, name: &str, path: &Path, meta: &Metadata) -> Found {
        let manifest = match &self.manifest {
            Err(refusal) if name == "manifest.json" => {
                return decoded(
                    "evb",
                    "document manifest (manifest.ts)",
                    Err(refusal.clone()),
                );
            }
            Err(refusal) => {
                let refusal = refuse(
                    refusal.reason,
                    "in a document directory whose manifest is not understood",
                );
                return Found {
                    outcome: Err(refusal.clone()),
                    inner: Scope::Inside {
                        owner: "evb",
                        what: "inside a document directory whose manifest is not understood".into(),
                        refusal: Some(refusal),
                    },
                    ..known("evb", "document directory entry")
                };
            }
            Ok(None) => {
                return known(
                    "evb",
                    "file of an aborted document creation (no manifest); the old app's collection removes the directory",
                );
            }
            Ok(Some(manifest)) => manifest,
        };
        let dir = path.parent().unwrap_or(path);
        if name == "manifest.json" {
            return decoded(
                "evb",
                "document manifest (manifest.ts)",
                Ok(Some(manifest_summary(manifest, dir))),
            );
        }
        let revisions: Vec<&Revision> = manifest
            .current
            .iter()
            .chain(&manifest.history)
            .filter(|revision| revision.file.as_deref() == Some(name))
            .collect();
        if !revisions.is_empty() {
            return decoded(
                "evb",
                "revision file named by the manifest",
                Ok(Some(revision_file(&revisions, manifest, path, meta))),
            );
        }
        if manifest.drafts.as_deref() == Some(name) {
            return decoded(
                "evb",
                "drafts of the current revision, named by the manifest",
                read_json(path, meta).map(|value| Some(drafts_summary(&value))),
            );
        }
        if name == "derived" && meta.is_dir() {
            return known(
                "evb",
                "rebuildable derived cache; not named by the manifest, so the old app's open removes it",
            );
        }
        let temp = name
            .strip_prefix("manifest.json.")
            .is_some_and(|rest| rest.ends_with(".tmp"));
        known(
            "evb",
            if temp {
                "temporary file of an unfinished manifest write; the old app's open removes it"
            } else {
                "not named by the manifest; the old app's open removes it"
            },
        )
    }
}

fn manifest_summary(manifest: &Manifest, dir: &Path) -> Value {
    let current = manifest.current.as_ref();
    let damaged = current.is_some_and(|current| {
        let file = current.file.as_deref().unwrap_or_default();
        fs::symlink_metadata(dir.join(file))
            .map_or(true, |meta| !meta.is_file() || meta.len() < current.length)
    });
    let dirty = manifest.drafts.is_some()
        || manifest.pending.is_some()
        || !manifest.unsettled.is_empty()
        || current.is_some_and(|current| {
            !same_witness_opt(current.witness.as_deref(), manifest.baseline.as_deref())
        });
    let open_only = current.is_some_and(|current| current.open_only)
        && manifest.drafts.is_none()
        && manifest.pending.is_none()
        && manifest.unsettled.is_empty()
        && manifest
            .history
            .iter()
            .all(|revision| revision.file.is_none() || revision.open_only);
    let mut external_checks = Vec::new();
    if let Some(destination) = &manifest.destination {
        external_checks.push(external(
            "destination",
            destination,
            &[("baseline", manifest.baseline.as_deref())],
        ));
    }
    if let Some(record) = &manifest.pending {
        publish_checks(
            &mut external_checks,
            "pendingPublish",
            record,
            manifest.baseline.as_deref(),
        );
    }
    for (index, record) in manifest.unsettled.iter().enumerate() {
        publish_checks(
            &mut external_checks,
            &format!("unsettled[{index}]"),
            record,
            record.baseline.as_deref(),
        );
    }
    json!({
        "version": 1,
        "ext": manifest.ext,
        "next": manifest.next,
        "current": current.map(|current| json!({
            "id": current.id,
            "file": current.file,
            "length": current.length,
            "witness": witness_kind(current.witness.as_deref()),
        })),
        "revisions": usize::from(current.is_some()) + manifest.history.len(),
        "historyIds": manifest.history.iter().map(|revision| revision.id).collect::<Vec<_>>(),
        "hasDestination": manifest.destination.is_some(),
        "baseline": witness_kind(manifest.baseline.as_deref()),
        "drafts": manifest.drafts,
        "dirty": dirty || damaged,
        "damaged": damaged,
        "openOnly": open_only,
        "pendingPublish": manifest.pending.as_ref().map(publish_record),
        "unsettled": manifest.unsettled.iter().map(publish_record).collect::<Vec<_>>(),
        "external": external_checks,
        "note": "read without recovery: no truncation, removal or settlement was attempted",
    })
}

fn publish_record(record: &Pending) -> Value {
    json!({
        "destination": record.destination,
        "temp": record.temp,
        "witness": witness_kind(record.witness.as_deref()),
        "baseline": witness_kind(record.baseline.as_deref()),
    })
}

/// What an interrupted publish may have left outside the profile (`documentPublication.ts`): the destination,
/// the copy it staged beside it, the version it moved aside, and on Windows the replace journal.
fn publish_checks(checks: &mut Vec<Value>, role: &str, record: &Pending, baseline: Option<&str>) {
    let destination = Path::new(&record.destination);
    checks.push(external(
        &format!("{role}.destination"),
        &record.destination,
        &[
            ("published", record.witness.as_deref()),
            ("baseline", baseline),
        ],
    ));
    if let Some(temp) = &record.temp {
        let mut check = external(
            &format!("{role}.temp"),
            temp,
            &[("published", record.witness.as_deref())],
        );
        let temp = Path::new(temp);
        let sibling = temp.parent() == destination.parent()
            && temp
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix('.')?.strip_suffix(".tmp"))
                .is_some_and(|hex| is_hex(hex, 16));
        check["siblingTempName"] = Value::Bool(sibling);
        checks.push(check);
    }
    if let (Some(parent), Some(name)) = (destination.parent(), destination.file_name()) {
        let mut displaced = OsString::from(".");
        displaced.push(name);
        displaced.push(".evb-replaced");
        checks.push(external(
            &format!("{role}.displacedOriginal"),
            &parent.join(displaced).to_string_lossy(),
            &[("baseline", baseline)],
        ));
    }
    checks.push(external(
        &format!("{role}.atomicReplaceJournal"),
        &format!("{}.evb-atomic-replace.json", record.destination),
        &[],
    ));
}

fn revision_file(
    revisions: &[&Revision],
    manifest: &Manifest,
    path: &Path,
    meta: &Metadata,
) -> Value {
    let named = revisions
        .iter()
        .map(|revision| revision.length)
        .max()
        .unwrap_or(0);
    let size = meta.len();
    let state = if !meta.is_file() {
        "not-a-file"
    } else if size < named {
        "short: holds fewer bytes than the manifest names"
    } else if size > named {
        "unfinished append past the committed length; the old app's open would truncate it"
    } else {
        "complete"
    };
    let checks: Vec<Value> = revisions
        .iter()
        .map(|revision| {
            let content = revision.witness.as_deref().and_then(content_of);
            let matches = match content {
                Some(expected) if meta.is_file() && size >= revision.length => File::open(path)
                    .and_then(|mut file| digest(&mut file, Some(revision.length)))
                    .map(|found| Value::Bool(found.content == expected))
                    .unwrap_or(Value::Null),
                _ => Value::Null,
            };
            json!({
                "id": revision.id,
                "current": manifest.current.as_ref().is_some_and(|current| current.id == revision.id),
                "length": revision.length,
                "witness": witness_kind(revision.witness.as_deref()),
                "contentMatches": matches,
            })
        })
        .collect();
    json!({ "size": size, "committedLength": named, "state": state, "revisions": checks })
}

fn drafts_summary(value: &Value) -> Value {
    let mut rasters = Vec::new();
    collect_rasters(value, &mut rasters);
    let verified = rasters
        .iter()
        .filter(|raster| {
            let (Some(data), Some(length), Some(expected)) = (
                raster.get("dataBase64").and_then(Value::as_str),
                raster.get("byteLength").and_then(Value::as_u64),
                raster.get("sha256").and_then(Value::as_str),
            ) else {
                return false;
            };
            decode_base64(data).is_some_and(|bytes| {
                bytes.len() as u64 == length && hex(&Sha256::digest(&bytes)) == expected
            })
        })
        .count();
    json!({
        "artifactId": value.get("artifactId").and_then(Value::as_str),
        "hasPayload": value.get("payload").is_some_and(|payload| !payload.is_null()),
        "rasters": rasters.len(),
        "rastersVerified": verified,
    })
}

fn collect_rasters<'a>(value: &'a Value, found: &mut Vec<&'a Map<String, Value>>) {
    match value {
        Value::Object(record) => {
            if record.get("kind").and_then(Value::as_str) == Some("raster") {
                found.push(record);
            }
            record
                .values()
                .for_each(|value| collect_rasters(value, found));
        }
        Value::Array(values) => values
            .iter()
            .for_each(|value| collect_rasters(value, found)),
        _ => {}
    }
}

// ---- Untrusted external paths: stat and hash, nothing else.

/// Checks a path profile JSON names outside the profile. A relative path is never resolved. A present
/// regular file gets its length, SHA-256 and `content-v2` witness, compared with each witness given.
fn external(role: &str, raw: &str, compare: &[(&str, Option<&str>)]) -> Value {
    let path = Path::new(raw);
    let mut check = json!({ "role": role, "path": raw, "access": UNTRUSTED });
    if !path.is_absolute() {
        check["state"] = "not-checked: a relative path is never resolved".into();
        return check;
    }
    let state = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => "absent".to_string(),
        Err(error) => format!("unreadable: {error}"),
        Ok(meta) if meta.file_type().is_symlink() => "symlink, not followed".to_string(),
        Ok(meta) if !meta.is_file() => "not a regular file".to_string(),
        Ok(_) => match File::open(path).and_then(|mut file| {
            let fact = metadata_fact(&file);
            digest(&mut file, None).map(|digest| (fact, digest))
        }) {
            Err(error) => format!("unreadable: {error}"),
            Ok((fact, digest)) => {
                let found = match &fact {
                    Some(fact) => format!("{fact} {}", digest.content),
                    None => digest.content.clone(),
                };
                let mut matches = Map::new();
                for (label, witness) in compare {
                    matches.insert(
                        (*label).to_string(),
                        witness.map_or(Value::Null, |witness| {
                            Value::Bool(same_witness(&found, witness))
                        }),
                    );
                }
                check["length"] = digest.length.into();
                check["sha256"] = digest.sha256.into();
                check["contentWitness"] = digest.content.into();
                check["metadataFact"] = fact.into();
                if !matches.is_empty() {
                    check["matches"] = Value::Object(matches);
                }
                "present".to_string()
            }
        },
    };
    check["state"] = state.into();
    check
}

struct Digests {
    length: u64,
    sha256: String,
    /// `contentWitness.ts`: a SHA-256 chain over 64 KiB blocks, each block hashed after the previous digest.
    content: String,
}

/// One read of the first `limit` bytes (all when `None`): their plain SHA-256 and `content-v2` witness.
fn digest(file: &mut File, limit: Option<u64>) -> io::Result<Digests> {
    let mut plain = Sha256::new();
    let mut chain: Option<Vec<u8>> = None;
    let mut block = vec![0; BLOCK_BYTES];
    let mut length = 0u64;
    loop {
        let want = limit.map_or(BLOCK_BYTES, |limit| {
            BLOCK_BYTES.min((limit - length) as usize)
        });
        let mut filled = 0;
        while filled < want {
            let read = file.read(&mut block[filled..want])?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        if filled == 0 {
            break;
        }
        let bytes = &block[..filled];
        plain.update(bytes);
        let mut link = Sha256::new();
        if let Some(previous) = &chain {
            link.update(previous);
        }
        link.update(bytes);
        chain = Some(link.finalize().to_vec());
        length += filled as u64;
        if filled < want {
            break;
        }
    }
    let chained = chain.as_deref().map(hex).unwrap_or_default();
    Ok(Digests {
        length,
        sha256: hex(&plain.finalize()),
        content: format!("content-v2:{length}:{chained}"),
    })
}

/// `documentPublication.ts` `metadataFact`: size, modification time in ns, device and file id, as Node's
/// `stat` reports them.
#[cfg(unix)]
fn metadata_fact(file: &File) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().ok()?;
    let mtime_ns = i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
    Some(format!(
        "file-v2:{}:{mtime_ns}:{}:{}",
        meta.size(),
        meta.dev(),
        meta.ino()
    ))
}

/// On Windows Node reports the volume serial number as the device and the file index as the id.
#[cfg(windows)]
fn metadata_fact(file: &File) -> Option<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is a valid value of this plain C struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle stays open for the call and `info` is a valid, writable out pointer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    let join = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    let size = join(info.nFileSizeHigh, info.nFileSizeLow);
    let written = join(
        info.ftLastWriteTime.dwHighDateTime,
        info.ftLastWriteTime.dwLowDateTime,
    );
    let mtime_ns = (i128::from(written) - 116_444_736_000_000_000) * 100;
    let id = join(info.nFileIndexHigh, info.nFileIndexLow);
    Some(format!(
        "file-v2:{size}:{mtime_ns}:{}:{id}",
        info.dwVolumeSerialNumber
    ))
}

#[cfg(not(any(unix, windows)))]
fn metadata_fact(_file: &File) -> Option<String> {
    None
}

fn content_of(witness: &str) -> Option<&str> {
    witness
        .split(' ')
        .find(|fact| fact.starts_with("content-v2:"))
}

/// `contentWitness.ts` `sameWitness`: by content when both carry it, else by their other facts.
fn same_witness(left: &str, right: &str) -> bool {
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if let (Some(left), Some(right)) = (content_of(left), content_of(right)) {
        return left == right;
    }
    let other = |witness: &str| {
        witness
            .split(' ')
            .filter(|fact| !fact.starts_with("content-v2:"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let left = other(left);
    !left.is_empty() && left == other(right)
}

fn same_witness_opt(left: Option<&str>, right: Option<&str>) -> bool {
    matches!((left, right), (Some(left), Some(right)) if same_witness(left, right))
}

/// Which facts a witness carries, without printing file identities.
fn witness_kind(witness: Option<&str>) -> Value {
    let Some(witness) = witness else {
        return Value::Null;
    };
    let kinds: Vec<&str> = witness
        .split(' ')
        .map(|fact| fact.split(':').next().unwrap_or_default())
        .collect();
    json!(kinds.join("+"))
}

// ---- Names.

/// `manifest.ts` `STORE_ID_PATTERN`: `^[A-Za-z0-9_-]{1,128}$`.
fn is_store_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// `appTempDir.ts` `SAFE_NAMESPACE_PATTERN`: `^[a-z\d][a-z\d-]{0,63}$`.
fn is_namespace(namespace: &str) -> bool {
    let lower = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    (1..=64).contains(&namespace.len())
        && namespace.bytes().next().is_some_and(lower)
        && namespace.bytes().all(|byte| lower(byte) || byte == b'-')
}

/// `^r\d+\.[A-Za-z0-9]{1,16}$`.
fn is_revision_file(name: &str) -> bool {
    let Some((id, ext)) = name.strip_prefix('r').and_then(|rest| rest.split_once('.')) else {
        return false;
    };
    !id.is_empty()
        && id.bytes().all(|byte| byte.is_ascii_digit())
        && (1..=16).contains(&ext.len())
        && ext.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// `^drafts-[A-Za-z0-9-]{1,64}\.json$`.
fn is_drafts_file(name: &str) -> bool {
    name.strip_prefix("drafts-")
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some_and(|id| {
            (1..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for byte in text.trim_end_matches('=').bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buffer = ((buffer << 6) | u32::from(value)) & 0xffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::SystemTime;

    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/profile");

    /// Fixture names that `.gitignore` would hide carry this suffix in the repository.
    fn materialized_name(name: &str) -> &str {
        name.strip_suffix(".fixture").unwrap_or(name)
    }

    fn copy_tree(from: &Path, to: &Path, fill: Option<&dyn Fn(String) -> String>) {
        fs::create_dir_all(to).unwrap();
        for name in list(from).unwrap() {
            let source = from.join(&name);
            let target = to.join(materialized_name(name.to_str().unwrap()));
            let text = target
                .extension()
                .is_some_and(|ext| ext == "json" || ext == "tmp");
            if source.is_dir() {
                copy_tree(&source, &target, fill);
            } else if let Some(fill) = fill.filter(|_| text) {
                fs::write(&target, fill(fs::read_to_string(&source).unwrap())).unwrap();
            } else {
                fs::copy(&source, &target).unwrap();
            }
        }
    }

    /// The test's own copy of the fixture: external files first, then the profile with their paths and
    /// metadata facts filled in, as the old app would have recorded them.
    fn materialize(root: &Path) -> (PathBuf, PathBuf) {
        let (profile, outside) = (root.join("profile"), root.join("external"));
        copy_tree(&Path::new(FIXTURE).join("external"), &outside, None);
        let json_path = |path: &Path| {
            let quoted = serde_json::to_string(&path.to_string_lossy()).unwrap();
            quoted[1..quoted.len() - 1].to_string()
        };
        let mut facts = Vec::new();
        for name in list(&outside).unwrap() {
            let file = File::open(outside.join(&name)).unwrap();
            facts.push((
                format!("{{{{FACT:{}}}}}", name.to_string_lossy()),
                metadata_fact(&file).unwrap(),
            ));
        }
        let (external_text, profile_text) = (json_path(&outside), json_path(&profile));
        let fill = move |text: String| {
            let mut text = text
                .replace(
                    "{{EXTERNAL}}/",
                    &format!("{external_text}{}", json_separator()),
                )
                .replace(
                    "{{PROFILE}}/",
                    &format!("{profile_text}{}", json_separator()),
                )
                .replace("{{PROFILE}}", &profile_text);
            for (placeholder, fact) in &facts {
                text = text.replace(placeholder, fact);
            }
            text
        };
        copy_tree(&Path::new(FIXTURE).join("profile"), &profile, Some(&fill));
        #[cfg(unix)]
        std::os::unix::fs::symlink("synthetic-host-4242", profile.join("SingletonLock")).unwrap();
        (profile, outside)
    }

    fn json_separator() -> &'static str {
        if cfg!(windows) { "\\\\" } else { "/" }
    }

    #[derive(Debug, PartialEq)]
    struct Snapshot {
        kind: &'static str,
        length: u64,
        modified: Option<SystemTime>,
        sha256: String,
    }

    fn snapshot(dir: &Path, rel: &str, into: &mut BTreeMap<String, Snapshot>) {
        for name in list(dir).unwrap() {
            let path = dir.join(&name);
            let rel = format!("{rel}/{}", name.to_string_lossy());
            let meta = fs::symlink_metadata(&path).unwrap();
            let (kind, sha256) = if meta.file_type().is_symlink() {
                (
                    "symlink",
                    fs::read_link(&path).unwrap().to_string_lossy().into_owned(),
                )
            } else if meta.is_dir() {
                ("dir", String::new())
            } else {
                ("file", hex(&Sha256::digest(fs::read(&path).unwrap())))
            };
            into.insert(
                rel.clone(),
                Snapshot {
                    kind,
                    length: meta.len(),
                    modified: meta.modified().ok(),
                    sha256,
                },
            );
            if kind == "dir" {
                snapshot(&path, &rel, into);
            }
        }
    }

    fn scratch_root() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "evb-profile-inspect-{}-{nanos}",
            std::process::id()
        ))
    }

    fn find<'a>(lines: &'a [Value], path: &str) -> &'a Value {
        let found: Vec<_> = lines.iter().filter(|line| line["path"] == path).collect();
        assert_eq!(found.len(), 1, "{path} listed {} times", found.len());
        found[0]
    }

    fn check<'a>(manifest: &'a Value, role: &str) -> &'a Value {
        manifest["summary"]["external"]
            .as_array()
            .unwrap()
            .iter()
            .find(|check| check["role"] == role)
            .unwrap_or_else(|| panic!("no {role} check"))
    }

    #[test]
    fn inspects_a_synthetic_profile_without_changing_a_byte() {
        let root = scratch_root();
        let (profile, _) = materialize(&root);
        let mut before = BTreeMap::new();
        snapshot(&root, "", &mut before);

        let mut out = Vec::new();
        let totals = inspect(&profile, None, &mut out).unwrap();

        let mut after = BTreeMap::new();
        snapshot(&root, "", &mut after);
        assert_eq!(
            before, after,
            "the inspector changed, added or removed an entry"
        );

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let (summary, entries) = lines.split_last().unwrap();
        assert_eq!(summary["understood"], totals.understood);
        assert_eq!(summary["notUnderstood"], totals.not_understood);
        assert_eq!(entries.len(), totals.understood + totals.not_understood);
        let mut listed: Vec<String> = entries
            .iter()
            .map(|entry| format!("/profile/{}", entry["path"].as_str().unwrap()))
            .collect();
        listed.sort();
        let walked: Vec<&String> = before
            .keys()
            .filter(|path| path.starts_with("/profile/"))
            .collect();
        assert_eq!(
            listed.iter().collect::<Vec<_>>(),
            walked,
            "every entry is listed once"
        );

        let ns = "evb-viewer-state/evb-viewer-u501-0123456789abcdef";
        let docs = format!("{ns}/document-store/documents");
        let not_understood = [
            ("mystery.dat", "unknown-name"),
            ("unknown-dir", "unknown-name"),
            ("unknown-dir/notes.txt", "unknown-name"),
            ("scan-cleanup-settings.json", "malformed-json"),
            (
                &format!("{docs}/doc-unsupported/manifest.json"),
                "unsupported-version",
            ),
            (
                &format!("{docs}/doc-unsupported/r1.pdf"),
                "unsupported-version",
            ),
            (
                &format!("{docs}/doc-malformed/manifest.json"),
                "malformed-json",
            ),
        ];
        for (path, reason) in not_understood {
            let entry = find(entries, path);
            assert_eq!(entry["status"], "not-understood", "{path}");
            assert_eq!(entry["reason"], reason, "{path}");
        }
        assert_eq!(totals.not_understood, not_understood.len());
        for path in [
            "Cookies",
            "Local Storage",
            "Local Storage/leveldb/CURRENT",
            "GPUCache/index",
            "Preferences",
        ] {
            assert_eq!(find(entries, path)["owner"], "chromium", "{path}");
        }
        #[cfg(unix)]
        assert_eq!(find(entries, "SingletonLock")["kind"], "symlink");
        for path in [
            "settings.json",
            "settings.json.1797700000000.corrupt",
            "recentFiles.json",
            "update-health.json",
            "assistant/providers.json",
            "agent-mcp/bearer-token",
            "tessdata/eng.traineddata",
            "scan-cleanup/output/.evb-scan-cleanup-completed-outputs.json",
            &format!("{ns}/.evb-app-temp-owner.json"),
            &format!("{ns}/document-store/workspaces/window-1.json"),
            &format!("{ns}/document-store/workspaces/window-1.json.5f1c.tmp"),
            &format!("{ns}/document-store/signed-originals/doc-drafts.json"),
            &format!("{docs}/doc-aborted/r1.pdf"),
            &format!("{docs}/doc-plain/derived"),
        ] {
            assert_eq!(find(entries, path)["status"], "understood", "{path}");
        }

        let owner = find(entries, &format!("{ns}/.evb-app-temp-owner.json"));
        assert_eq!(owner["summary"]["matchesDirectory"], true);
        let providers = find(entries, "assistant/providers.json").to_string();
        assert!(
            !providers.contains("synthetic-plain-value") && !providers.contains("c3ludGhldGlj")
        );

        let plain = find(entries, &format!("{docs}/doc-plain/r1.pdf"));
        assert_eq!(plain["summary"]["revisions"][0]["contentMatches"], true);
        let drafts = find(entries, &format!("{docs}/doc-drafts/manifest.json"));
        let drafts_file = drafts["summary"]["drafts"].as_str().unwrap();
        let drafts = find(entries, &format!("{docs}/doc-drafts/{drafts_file}"));
        assert_eq!(drafts["summary"]["rastersVerified"], 1);

        // The crash left the first save's copy staged and the destination moved aside; the second save's
        // copy installed at its destination.
        let pending = find(entries, &format!("{docs}/doc-pending/manifest.json"));
        assert_eq!(pending["summary"]["dirty"], true);
        assert_eq!(
            check(pending, "unsettled[0].destination")["state"],
            "absent"
        );
        let temp = check(pending, "unsettled[0].temp");
        assert_eq!(temp["matches"]["published"], true);
        assert_eq!(temp["siblingTempName"], true);
        let displaced = check(pending, "unsettled[0].displacedOriginal");
        assert_eq!(displaced["matches"]["baseline"], true);
        let installed = check(pending, "pendingPublish.destination");
        assert_eq!(installed["matches"]["published"], true);
        assert_eq!(installed["matches"]["baseline"], false);
        assert_eq!(check(pending, "pendingPublish.temp")["state"], "absent");
        let kept = find(entries, "kept-original-notices.json");
        assert_eq!(kept["summary"]["external"][0]["state"], "present");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_unreadable_root_is_an_error_and_usage_needs_a_directory() {
        let missing = scratch_root().join("absent");
        let error = inspect(&missing, None, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, "unreadable-root");
        assert_eq!(main(std::iter::empty()), 2);
    }
}
