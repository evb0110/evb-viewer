//! Crash reports with consent, as `electron/features/diagnostics/sentry.ts`
//! sends them: to the same project, only when `clientDiagnosticsPreference`
//! is `granted`. A startup failure, panic or engine crash leaves a report
//! in the profile. With consent it is sent. Without an answer the user is
//! asked, and nothing leaves before the answer. A refusal deletes it.
//!
//! A report is built only from what this program knows at compile time or the
//! system says about a process: the source line, the kind of engine work and
//! how the process ended, or a startup error category and viewer offsets.
//! Panic messages can quote a document or a path and stay in the local log.
//! A report is checked again when it is read.
use crate::{engine::Error, shell::settings::Settings, store::fsio, ui};
use futures::{
    StreamExt as _,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
};
use gpui::{App, WeakEntity};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The key of the project, given to released builds as Electron's build gets it.
const DSN: Option<&str> = option_env!("SENTRY_DESKTOP_DSN");
pub(crate) const DIR: &str = "crash-reports";
/// A program that crashes again and again leaves no more than this.
const MAX_WAITING: usize = 5;
const MAX_BYTES: u64 = 4 * 1024;
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub(crate) const QUESTION: &str = "crash-report-question";

/// `clientDiagnosticsPreference`. Anything else a file holds is no answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Consent {
    #[default]
    Unknown,
    Granted,
    Denied,
}

impl Consent {
    pub fn from_settings(data: &Value) -> Self {
        match data["clientDiagnosticsPreference"].as_str() {
            Some("granted") => Self::Granted,
            Some("denied") => Self::Denied,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Granted => "granted",
            Self::Denied => "denied",
        }
    }
}

struct Outbox {
    dir: PathBuf,
    wake: UnboundedSender<()>,
}

static OUTBOX: OnceLock<Outbox> = OnceLock::new();
static CONSENT: AtomicU8 = AtomicU8::new(Consent::Unknown as u8);

fn consents(to: Consent) -> bool {
    CONSENT.load(Ordering::SeqCst) == to as u8
}

#[cfg(test)]
thread_local!(pub(crate) static OBEYED: std::cell::Cell<Consent> = const { std::cell::Cell::new(Consent::Unknown) });

/// Follows the choice in the settings, whoever makes it. A waiting report is
/// then sent or deleted. `Settings` calls it for a refusal at once, for a
/// consent when that is on disk.
pub fn obey(consent: Consent) {
    #[cfg(test)]
    OBEYED.set(consent);
    if CONSENT.swap(consent as u8, Ordering::SeqCst) == consent as u8 {
        return;
    }
    if let Some(outbox) = OUTBOX.get() {
        let _ = outbox.wake.unbounded_send(());
    }
}

/// Released builds that carry the project's key send reports. Settings shows the switch under the same rule.
pub fn sends() -> bool {
    crate::version::is_packaged()
        && DSN.is_some_and(|dsn| !dsn.is_empty())
        && std::env::var_os("CI").is_none_or(|value| value.is_empty())
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Report {
    id: String,
    /// Seconds since 1970.
    at: u64,
    version: String,
    code: String,
    source: Option<Source>,
    /// What the engine was asked for.
    work: Option<String>,
    /// How its process ended.
    exit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    startup: Option<Startup>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Source {
    file: String,
    line: u32,
    column: u32,
}

const PANIC: &str = "NATIVE_PANIC";
const ENGINE_PANIC: &str = "NATIVE_ENGINE_PANIC";
const ENGINE_CRASH: &str = "NATIVE_ENGINE_CRASH";

const STARTUP: &str = "NATIVE_STARTUP_ERROR";
const MAX_FRAMES: usize = 32;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Stage {
    Store,
    Window,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Startup {
    stage: Stage,
    reason: Reason,
    // Innermost first. None is one outside frame. Never persist a module name or address.
    frames: Vec<Option<u32>>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Reason {
    DiskFull,
    NoAccess,
    NotFound,
    InvalidData,
    TimedOut,
    Other,
}

impl Startup {
    fn capture(stage: Stage, kind: io::ErrorKind) -> Option<Self> {
        use io::ErrorKind::*;
        let reason = match kind {
            WouldBlock => return None,
            StorageFull | QuotaExceeded => Reason::DiskFull,
            PermissionDenied | ReadOnlyFilesystem => Reason::NoAccess,
            NotFound => Reason::NotFound,
            InvalidData => Reason::InvalidData,
            TimedOut => Reason::TimedOut,
            _ => Reason::Other,
        };
        Some(Self {
            stage,
            reason,
            frames: callers(),
        })
    }
}

// Only on ordinary error returns. Walking a stack or querying the loader from
// the panic hook can block the local log and exit. Never walk a handler stack.
#[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
#[inline(never)]
fn callers() -> Vec<Option<u32>> {
    fn image(address: usize) -> Option<usize> {
        let mut info = std::mem::MaybeUninit::<libc::Dl_info>::uninit();
        // SAFETY: dladdr looks up the address without dereferencing it. On
        // success it initializes info. No symbol or file name is read.
        unsafe {
            if libc::dladdr(address as *const _, info.as_mut_ptr()) == 0 {
                return None;
            }
            let base = info.assume_init().dli_fbase as usize;
            (base != 0).then_some(base)
        }
    }
    let Some(base) = image(callers as *const () as usize) else {
        return Vec::new();
    };
    let mut raw = [std::ptr::null_mut(); MAX_FRAMES + 1];
    // SAFETY: backtrace can write at most raw.len() pointers.
    let count = unsafe { libc::backtrace(raw.as_mut_ptr(), raw.len() as _) };
    raw.into_iter()
        .take(count.max(0) as usize)
        .skip(1)
        .map(|address| {
            let pc = (address as usize).checked_sub(1)?;
            if image(pc) != Some(base) {
                return None;
            }
            u32::try_from(pc.checked_sub(base)?).ok()
        })
        .collect()
}

#[cfg(windows)]
#[inline(never)]
fn callers() -> Vec<Option<u32>> {
    use std::ptr;
    use windows_sys::Win32::System::{
        Diagnostics::Debug::RtlCaptureStackBackTrace,
        LibraryLoader::GetModuleHandleW,
        ProcessStatus::{K32GetModuleInformation, MODULEINFO},
        Threading::GetCurrentProcess,
    };
    let mut image = MODULEINFO::default();
    let mut raw = [ptr::null_mut(); MAX_FRAMES];
    // SAFETY: null selects the executable. Both buffers have the supplied sizes.
    let count = unsafe {
        let module = GetModuleHandleW(ptr::null());
        if module.is_null()
            || K32GetModuleInformation(
                GetCurrentProcess(),
                module,
                &mut image,
                size_of::<MODULEINFO>() as u32,
            ) == 0
        {
            return Vec::new();
        }
        RtlCaptureStackBackTrace(1, raw.len() as u32, raw.as_mut_ptr(), ptr::null_mut())
    };
    raw.into_iter()
        .take(usize::from(count))
        .map(|address| {
            let pc = (address as usize).checked_sub(1)?;
            let offset = u32::try_from(pc.checked_sub(image.lpBaseOfDll as usize)?).ok()?;
            (offset < image.SizeOfImage).then_some(offset)
        })
        .collect()
}

#[cfg(not(any(
    windows,
    target_os = "macos",
    all(target_os = "linux", target_env = "gnu")
)))]
fn callers() -> Vec<Option<u32>> {
    Vec::new()
}

pub(crate) fn record_startup(stage: Stage, kind: io::ErrorKind) {
    if OUTBOX.get().is_none() || consents(Consent::Denied) {
        return;
    }
    if let Some(startup) = Startup::capture(stage, kind) {
        record(&Report {
            startup: Some(startup),
            ..Report::new(STARTUP)
        });
    }
}

/// Every job an engine is given. One that is missing here is reported without its name.
const JOBS: [&str; 10] = [
    "combine",
    "djvu-read",
    "djvu-to-pdf",
    "image-export",
    "images-to-pdf",
    "ocr",
    "pdf-operation",
    "pdf-structure",
    "scan-convert",
    "scan-detect",
];
/// What a `pdf-operation` or a `pdf-structure` does.
const OPERATIONS: [&str; 30] = [
    "annotationNameIndex",
    "check",
    "conformance",
    "conformance-repair",
    "decryptFile",
    "deletePagesAndPruneBookmarks",
    "equalizePageSizes",
    "equalizeSizes",
    "extractPages",
    "getPageGeometry",
    "insertPages",
    "inspectPdfOptimize",
    "lossless-rewrite",
    "ocrTextLayer",
    "ocrTextVisibility",
    "optimize",
    "optimize-rewrite",
    "parseAnnotationsToSink",
    "printLayoutFile",
    "readCatalog",
    "readOpeningCatalog",
    "readPageSizes",
    "readPageSizesSidecar",
    "readViewerData",
    "renderPageTile",
    "reorderPages",
    "rewrite",
    "saveMutations",
    "saveMutationsReported",
    "textBoxAppearance",
];

fn known_work(work: &str) -> bool {
    match work.split_once(' ') {
        Some((job, operation)) => JOBS.contains(&job) && OPERATIONS.contains(&operation),
        None => work == "view" || JOBS.contains(&work),
    }
}

/// What `crash` can say.
fn known_exit(exit: &str) -> bool {
    #[cfg(unix)]
    if FAULTS
        .iter()
        .any(|signal| exit == format!("signal {signal}"))
    {
        return true;
    }
    exit == "code 101"
        || exit.strip_prefix("0x").is_some_and(|code| {
            u32::from_str_radix(code, 16)
                .is_ok_and(|number| number >= 0xC000_0000 && code == format!("{number:08X}"))
        })
}

/// A source file of this program, by the list `build.rs` makes. Of a dependency only the name is
/// known: its files have the names Rust modules have.
fn known_source(file: &str) -> bool {
    const KNOWN: &str = include_str!(concat!(env!("OUT_DIR"), "/known-sources.txt"));
    let known = |name: &str| KNOWN.lines().any(|line| line == name);
    let Some(path) = file.strip_suffix(".rs").filter(|_| file.len() <= 200) else {
        return false;
    };
    if known(file) {
        return true;
    }
    let Some((package, path)) = path.split_once('/') else {
        return false;
    };
    let numbers = |text: &str| {
        text.starts_with(|c: char| c.is_ascii_digit())
            && text.chars().all(|c| c.is_ascii_digit() || c == '.')
    };
    let dependency = if package == "library" {
        ["core/", "alloc/", "std/"]
            .iter()
            .any(|library| path.starts_with(library))
    } else {
        package
            .match_indices('-')
            .any(|(at, _)| known(&package[..=at]) && numbers(&package[at + 1..]))
    };
    dependency
        && path.split('/').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

/// The source file as its own project names it, without the folders of the machine that built it.
fn source_name(file: &str) -> Option<String> {
    let file = file.replace('\\', "/");
    let name = if let Some((_, rest)) = file.split_once("/registry/src/") {
        rest.split_once('/')?.1
    } else if let Some(at) = [
        "/library/core/",
        "/library/alloc/",
        "/library/std/",
        "/vendor/",
    ]
    .iter()
    .find_map(|folder| file.rfind(folder))
    {
        &file[at + 1..]
    } else {
        file.as_str()
    };
    known_source(name).then(|| name.to_owned())
}

impl Report {
    fn new(code: &str) -> Self {
        Self {
            id: fsio::random_hex(16),
            at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |time| time.as_secs()),
            version: crate::version::APP_VERSION.into(),
            code: code.into(),
            source: None,
            work: None,
            exit: None,
            startup: None,
        }
    }

    /// The one check before a report is used, for a file on disk can hold anything:
    /// every text in it is one that this program can write.
    fn valid(&self) -> bool {
        (self.version == crate::version::APP_VERSION
            || evb_updater::ReleaseTag::parse_version(&self.version).is_some())
            && match (&self.startup, self.code.as_str()) {
                (Some(start), STARTUP) => {
                    start.frames.len() <= MAX_FRAMES
                        && self.source.is_none()
                        && self.work.is_none()
                        && self.exit.is_none()
                }
                (None, PANIC | ENGINE_PANIC | ENGINE_CRASH) => true,
                _ => false,
            }
            && self
                .source
                .as_ref()
                .is_none_or(|source| known_source(&source.file))
            && self.work.as_deref().is_none_or(known_work)
            && self.exit.as_deref().is_none_or(known_exit)
    }

    fn event(&self) -> Value {
        let mut exception = json!({
            "type": match self.code.as_str() {
                PANIC => "Panic",
                STARTUP => "StartupError",
                ENGINE_PANIC => "EnginePanic",
                _ => "EngineCrash",
            },
            "value": "Application error",
            "mechanism": {"type": "generic", "handled": self.code != PANIC},
        });
        if let Some(source) = &self.source {
            exception["stacktrace"] = json!({"frames": [{
                "filename": source.file,
                "lineno": source.line,
                "colno": source.column,
                "in_app": source.file.starts_with("src/"),
            }]});
        }
        let mut tags = json!({
            "diagnostic_code": self.code,
            // Electron's reports have no such tag.
            "app_shell": "native",
            "arch": std::env::consts::ARCH,
        });
        if let Some(start) = &self.startup {
            tags["startup_stage"] = json!(start.stage);
            tags["startup_reason"] = json!(start.reason);
            if !start.frames.is_empty() {
                let frames: Vec<_> = start.frames.iter().rev().map(|offset| match offset {
                    Some(offset) => json!({"module":"evb-viewer","function":format!("evb-viewer+0x{offset:x}"),"in_app":true}),
                    None => json!({"function":"other","in_app":false}),
                }).collect();
                exception["stacktrace"] = json!({"frames":frames});
            }
        }
        let mut fingerprint = vec!["{{ default }}", self.code.as_str()];
        for (tag, value) in [("engine_work", &self.work), ("engine_exit", &self.exit)] {
            if let Some(value) = value {
                tags[tag] = value.as_str().into();
                fingerprint.push(value);
            }
        }
        json!({
            "event_id": self.id,
            "timestamp": self.at,
            "platform": "native",
            "level": if self.code == PANIC { "fatal" } else { "error" },
            "release": format!("evb-viewer-desktop@{}", self.version),
            "environment": environment(&self.version),
            "exception": {"values": [exception]},
            "tags": tags,
            "fingerprint": fingerprint,
            "contexts": {
                "app": {"app_version": self.version},
                "os": os(&crate::app_log::system_version()),
            },
            // Neither the server nor a proxy may add the sender's address.
            "sdk": {"name": "evb-viewer.native", "version": "1", "settings": {"infer_ip": "never"}},
        })
    }
}

fn environment(version: &str) -> &'static str {
    let nightly = evb_updater::ReleaseTag::parse_version(version)
        .is_some_and(|tag| tag.channel() == evb_updater::Channel::Nightly);
    if nightly || evb_updater::Identity::THIS_BUILD == evb_updater::Identity::Next {
        "nightly"
    } else {
        "production"
    }
}

/// The system's name from a fixed list and the numbers of its version, never what a file calls it.
fn os(description: &str) -> Value {
    let name = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        _ => "Linux",
    };
    let version = description.split(' ').find(|word| {
        word.starts_with(|c: char| c.is_ascii_digit())
            && word.len() <= 20
            && word.chars().all(|c| c.is_ascii_digit() || c == '.')
    });
    match version {
        Some(version) => json!({"name": name, "version": version}),
        None => json!({"name": name}),
    }
}

fn is_folder(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|dir| dir.is_dir())
}

/// The report in a file that this app made: named after the id its content begins with. `None` is a
/// file of someone else, `Some(None)` a report of ours that cannot be used.
fn read_own(file: &Path) -> Option<Option<Report>> {
    use io::Read as _;
    let id = file.file_name()?.to_str()?.strip_suffix(".json")?;
    let hex = |byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    if id.len() != 32 || !id.bytes().all(hex) {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(file)
        .ok()?
        .take(MAX_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    bytes
        .starts_with(format!("{{\"id\":\"{id}\"").as_bytes())
        .then(|| serde_json::from_slice(&bytes).ok().filter(Report::valid))
}

/// The files of this app directly in `dir`. A link, a folder or any other file is not ours to
/// read or delete.
fn own_files(dir: &Path) -> Vec<(PathBuf, Option<Report>)> {
    if !is_folder(dir) {
        return Vec::new();
    }
    let Ok(files) = fs::read_dir(dir) else {
        return Vec::new();
    };
    files
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let file = entry.path();
            read_own(&file).map(|report| (file, report))
        })
        .collect()
}

/// The reports in `dir` that can still be sent. Our others are deleted.
fn waiting(dir: &Path) -> Vec<(PathBuf, Report)> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs());
    let mut found = Vec::new();
    for (file, report) in own_files(dir) {
        match report.filter(|report| now.saturating_sub(report.at) <= MAX_AGE.as_secs()) {
            Some(report) => found.push((file, report)),
            None => {
                let _ = fs::remove_file(&file);
            }
        }
    }
    found.sort_by_key(|(_, report)| report.at);
    found
}

/// Deletes our reports, and the folder if nothing else is in it.
fn discard(dir: &Path) {
    for (file, _) in own_files(dir) {
        let _ = fs::remove_file(file);
    }
    if is_folder(dir) {
        let _ = fs::remove_dir(dir);
    }
}

fn keep(dir: &Path, report: &Report) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    if !is_folder(dir) || own_files(dir).len() >= MAX_WAITING {
        return Ok(());
    }
    fs::write(
        dir.join(format!("{}.json", report.id)),
        serde_json::to_vec(report)?,
    )
}

/// Leaves a report unless the user refused them.
fn record(report: &Report) {
    if let Some(outbox) = OUTBOX.get().filter(|_| !consents(Consent::Denied)) {
        if let Err(error) = keep(&outbox.dir, report) {
            stderr_line!("evb-viewer-next: the crash report is not kept: {error}");
        }
        let _ = outbox.wake.unbounded_send(());
    }
}

/// From the panic hook: no GPUI state, and nothing of the panic but its place.
pub fn record_panic(place: Option<&std::panic::Location<'_>>) {
    let source = place.and_then(|place| {
        Some(Source {
            file: source_name(place.file())?,
            line: place.line(),
            column: place.column(),
        })
    });
    record(&Report {
        source,
        ..Report::new(PANIC)
    });
}

#[cfg(unix)]
const FAULTS: [i32; 7] = [
    libc::SIGILL,
    libc::SIGTRAP,
    libc::SIGABRT,
    libc::SIGBUS,
    libc::SIGFPE,
    libc::SIGSEGV,
    libc::SIGSYS,
];

/// How a crashed process ended. `None` for one that ended in order, was asked to, or was killed.
fn crash(status: ExitStatus) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(signal) = status.signal() {
            return FAULTS.contains(&signal).then(|| format!("signal {signal}"));
        }
    }
    let code = status.code()? as u32;
    #[cfg(windows)]
    {
        // NTSTATUS errors, except the one of a console that closes.
        if code >= 0xC000_0000 && code != 0xC000_013A {
            return Some(format!("0x{code:08X}"));
        }
    }
    // What a Rust program leaves after a panic.
    (code == 101).then(|| "code 101".into())
}

/// The engine failed at `work`. `status` is how its process ended, if it did.
/// Each different crash is reported once in a session.
pub fn record_engine(work: &str, error: &Error, status: Option<ExitStatus>) {
    static SEEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    let (code, exit) = match (error.code.as_str(), status.and_then(crash)) {
        ("panic", _) => (ENGINE_PANIC, None),
        (_, Some(exit)) => (ENGINE_CRASH, Some(exit)),
        _ => return,
    };
    let mut seen = SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if seen
        .get_or_insert_default()
        .insert(format!("{code} {work} {exit:?}"))
    {
        record(&Report {
            work: known_work(work).then(|| work.into()),
            exit,
            ..Report::new(code)
        });
    }
}

#[derive(Debug, PartialEq)]
enum Sent {
    /// Accepted, or refused for good.
    Done,
    /// Offline or a busy server: the next start tries again.
    Later,
}

/// The envelope address and the public key of a DSN, `https://KEY@HOST/PROJECT`.
fn target(dsn: &str) -> Option<(String, String)> {
    let url = url::Url::parse(dsn).ok()?;
    let project = url.path().trim_matches('/');
    if url.username().is_empty() || project.is_empty() {
        return None;
    }
    let port = url
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    let endpoint = format!(
        "{}://{}{port}/api/{project}/envelope/",
        url.scheme(),
        url.host_str()?
    );
    Some((endpoint, url.username().to_owned()))
}

fn send(dsn: &str, report: &Report) -> Sent {
    let Some((endpoint, key)) = target(dsn) else {
        return Sent::Done;
    };
    let body = format!(
        "{}\n{}\n{}\n",
        json!({"event_id": report.id}),
        json!({"type": "event"}),
        report.event()
    );
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into();
    let reply = agent
        .post(&endpoint)
        .header("Content-Type", "application/x-sentry-envelope")
        .header(
            "X-Sentry-Auth",
            format!("Sentry sentry_version=7, sentry_client=evb-viewer.native/1, sentry_key={key}"),
        )
        .send(body);
    match reply {
        Ok(reply) if reply.status() == 429 || reply.status().is_server_error() => Sent::Later,
        Ok(_) => Sent::Done,
        Err(_) => Sent::Later,
    }
}

/// Sends what waits in `dir`, asking `allowed` before each one.
fn deliver(dsn: &str, dir: &Path, allowed: impl Fn() -> bool) {
    static BUSY: Mutex<()> = Mutex::new(());
    let _one_at_a_time = BUSY.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for (file, report) in waiting(dir) {
        if !allowed() || send(dsn, &report) == Sent::Later {
            return;
        }
        let _ = fs::remove_file(file);
    }
}

fn deliver_all() {
    if let (Some(outbox), Some(dsn)) = (OUTBOX.get(), DSN) {
        deliver(dsn, &outbox.dir, || consents(Consent::Granted));
    }
}

/// Where reports wait, and the word that one came or that the user answered.
pub type Waiting = (PathBuf, UnboundedReceiver<()>);

/// Starts taking reports for the process that claimed `profile`. With consent the
/// last one goes out at once, so an app that crashes in every start is heard too.
pub fn start(profile: &Path) -> Option<Waiting> {
    if !sends() {
        return None;
    }
    let (wake, woken) = unbounded();
    let dir = profile.join(DIR);
    let outbox = Outbox {
        dir: dir.clone(),
        wake,
    };
    OUTBOX.set(outbox).ok()?;
    if consents(Consent::Granted) {
        let _ = std::thread::Builder::new()
            .name("evb-crash-report".into())
            .spawn(deliver_all);
    }
    Some((dir, woken))
}

/// Asks, sends or deletes, now and whenever a report or an answer comes.
pub fn watch((dir, mut woken): Waiting, cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut asked: Option<WeakEntity<ui::ToastHost>> = None;
        loop {
            let consent = cx.update(|cx| cx.global::<Settings>().active.error_reports);
            let dir = dir.clone();
            let ask = cx
                .background_executor()
                .spawn(async move {
                    match consent {
                        Consent::Granted => deliver_all(),
                        Consent::Denied => discard(&dir),
                        Consent::Unknown => return !waiting(&dir).is_empty(),
                    }
                    false
                })
                .await;
            cx.update(|cx| {
                let shown = asked.as_ref().and_then(WeakEntity::upgrade);
                match (ask, shown) {
                    // The window that showed it was closed: ask in another one.
                    (true, None) => asked = question(cx),
                    (false, Some(host)) => {
                        asked = None;
                        host.update(cx, |host, cx| host.remove(QUESTION, cx));
                    }
                    _ => {}
                }
            });
            if woken.next().await.is_none() {
                return;
            }
        }
    })
    .detach();
}

/// Stable's question (`app/app.vue`). It stays until it is answered.
fn question(cx: &mut App) -> Option<WeakEntity<ui::ToastHost>> {
    use crate::workspace::session;
    let host = session::front(cx)?
        .read(cx)
        .ok()
        .map(|window| window.toasts())?;
    let strings = &cx.global::<Settings>().active.strings;
    let text = |key: &'static str| strings.text(key).to_owned();
    let item = ui::ToastItem::new(
        QUESTION,
        ui::ToastTone::Info,
        text("errors.runtime.diagnosticsConsentTitle"),
    )
    .description(text("errors.runtime.diagnosticsConsentDescription"))
    .lifetime(ui::ToastLifetime::Persistent)
    .dismissible(false)
    .action(
        ui::ToastAction::new(
            "crash-report-send",
            text("errors.runtime.diagnosticsConsentGrant"),
            |_, cx| answer(Consent::Granted, cx),
        )
        .primary(),
    )
    .action(ui::ToastAction::new(
        "crash-report-refuse",
        text("errors.runtime.diagnosticsConsentDeny"),
        |_, cx| answer(Consent::Denied, cx),
    ));
    host.update(cx, |host, cx| host.push(item, cx));
    Some(host.downgrade())
}

fn answer(consent: Consent, cx: &mut App) {
    Settings::set_preference(
        crate::shell::settings::PreferenceEdit::ErrorReports(consent),
        cx,
    );
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::assistant::http::{self, Cancel, Handler, Request, Response};
    use std::sync::{Arc, atomic::AtomicU16};

    /// A loopback stand-in for the project that records what reaches it.
    struct Project {
        received: Mutex<Vec<(String, String, String)>>,
        status: AtomicU16,
    }

    impl Handler for Project {
        fn handle(&self, request: Request, _: &Cancel) -> Response {
            self.received.lock().unwrap().push((
                request.path.clone(),
                request.header("X-Sentry-Auth").unwrap_or("").to_owned(),
                String::from_utf8(request.body).unwrap(),
            ));
            Response::json(self.status.load(Ordering::SeqCst), &json!({}))
        }
    }

    /// Leaves a report in `dir` as a crash does.
    pub(crate) fn crash_in(dir: &Path) {
        keep(dir, &panic_report()).unwrap();
    }

    fn panic_report() -> Report {
        Report {
            source: Some(Source {
                file: "src/viewport.rs".into(),
                line: 12,
                column: 5,
            }),
            ..Report::new(PANIC)
        }
    }

    #[test]
    fn startup_reports_show_only_viewer_offsets_in_call_order() {
        let mut data = serde_json::to_value(Report::new("NATIVE_STARTUP_ERROR")).unwrap();
        data["startup"] = json!({"stage":"store","reason":"no-access","frames":[32,null,17]});
        let report: Report = serde_json::from_value(data.clone()).unwrap();
        assert!(report.valid());
        let event = report.event();
        assert_eq!(event["tags"]["startup_stage"], "store");
        assert_eq!(event["tags"]["startup_reason"], "no-access");
        assert_eq!(
            event["exception"]["values"][0]["stacktrace"]["frames"],
            json!([
                {"module":"evb-viewer","function":"evb-viewer+0x11","in_app":true},
                {"function":"other","in_app":false},
                {"module":"evb-viewer","function":"evb-viewer+0x20","in_app":true}
            ])
        );
        for (field, value) in [
            ("stage", json!("instance")),
            ("reason", json!("/private/file.pdf")),
            ("frames", json!([{"module":"driver","offset":12}])),
            ("frames", json!([4294967296_u64])),
            ("frames", json!(vec![0; 33])),
        ] {
            let mut bad = data.clone();
            bad["startup"][field] = value;
            assert!(!serde_json::from_value::<Report>(bad).is_ok_and(|r| r.valid()));
        }
        data["code"] = json!("NATIVE_PANIC");
        assert!(!serde_json::from_value::<Report>(data).is_ok_and(|r| r.valid()));
    }

    #[test]
    fn startup_excludes_contention_and_keeps_only_the_error_category() {
        assert!(Startup::capture(Stage::Store, io::ErrorKind::WouldBlock).is_none());
        let startup = Startup::capture(Stage::Window, io::ErrorKind::PermissionDenied).unwrap();
        assert_eq!(startup.reason, Reason::NoAccess);
        #[cfg(any(
            windows,
            target_os = "macos",
            all(target_os = "linux", target_env = "gnu")
        ))]
        assert!(startup.frames.iter().any(Option::is_some));
        let report = Report {
            startup: Some(startup),
            ..Report::new(STARTUP)
        };
        let dir = tempfile::tempdir().unwrap();
        keep(dir.path(), &report).unwrap();
        assert_eq!(waiting(dir.path())[0].1, report);
    }

    #[test]
    fn a_report_leaves_only_with_consent_and_waits_while_offline() {
        let project = Arc::new(Project {
            received: Mutex::default(),
            status: AtomicU16::new(503),
        });
        let server = http::Server::bind(0, |_| project.clone()).unwrap();
        let dsn = format!("http://abc123@127.0.0.1:{}/42", server.port());
        let dir = tempfile::tempdir().unwrap();
        let report = panic_report();
        keep(dir.path(), &report).unwrap();

        deliver(&dsn, dir.path(), || false);
        assert!(project.received.lock().unwrap().is_empty());
        assert_eq!(waiting(dir.path()).len(), 1);

        deliver(&dsn, dir.path(), || true);
        assert_eq!(waiting(dir.path()).len(), 1, "a busy server is asked again");
        project.status.store(200, Ordering::SeqCst);
        deliver(&dsn, dir.path(), || true);
        assert!(waiting(dir.path()).is_empty());

        let received = project.received.lock().unwrap();
        let (path, key, body) = received.last().unwrap();
        assert_eq!(path, "/api/42/envelope/");
        assert!(key.contains("sentry_key=abc123"), "{key}");
        let lines: Vec<Value> = body
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["event_id"], report.id);
        assert_eq!(lines[1]["type"], "event");
        assert_eq!(lines[2]["tags"]["app_shell"], "native");
        assert_eq!(lines[2]["tags"]["diagnostic_code"], PANIC);
        let frame = &lines[2]["exception"]["values"][0]["stacktrace"]["frames"][0];
        assert_eq!(frame["filename"], "src/viewport.rs");
        assert_eq!(frame["lineno"], 12);
    }

    #[test]
    fn a_source_file_is_named_without_the_folders_of_its_builder() {
        for (file, name) in [
            ("src/viewport.rs", Some("src/viewport.rs")),
            (r"src\viewport\figures.rs", Some("src/viewport/figures.rs")),
            (
                "/home/someone/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/gpui-0.3.0/src/window.rs",
                Some("gpui-0.3.0/src/window.rs"),
            ),
            (
                r"C:\Users\someone\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\ureq-3.0.0\src\lib.rs",
                Some("ureq-3.0.0/src/lib.rs"),
            ),
            (
                "/rustc/0123abc/library/core/src/option.rs",
                Some("library/core/src/option.rs"),
            ),
            (
                "/work/someone/desktop/vendor/gpui_platform_windows/src/events.rs",
                Some("vendor/gpui_platform_windows/src/events.rs"),
            ),
            ("/home/someone/src/secret.rs", None),
            ("src/letter_to_someone.rs", None),
            ("letter-1.0.0/src/lib.rs", None),
            ("gpui-0.3.0/src/Letter to someone.rs", None),
            ("library/letters/src/lib.rs", None),
            (r"C:\Users\someone\secret.rs", None),
        ] {
            assert_eq!(source_name(file).as_deref(), name, "{file}");
        }
    }

    #[test]
    fn a_report_that_holds_anything_else_is_deleted_unsent() {
        let dir = tempfile::tempdir().unwrap();
        for change in [
            |report: &mut Report| report.work = Some("ocr of my letter".into()),
            |report: &mut Report| report.work = Some("letter".into()),
            |report: &mut Report| report.exit = Some("letter".into()),
            |report: &mut Report| report.exit = Some("code 7".into()),
            |report: &mut Report| {
                report.source.as_mut().unwrap().file = "src/letter.rs".into();
            },
            |report: &mut Report| report.version = "Letter".into(),
            |report: &mut Report| report.code = "LETTER".into(),
            |report: &mut Report| report.at = 1,
        ] {
            let mut report = panic_report();
            change(&mut report);
            keep(dir.path(), &report).unwrap();
            assert!(waiting(dir.path()).is_empty(), "{report:?}");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "{report:?}");
        }
        let mut report = Report::new(ENGINE_CRASH);
        report.work = Some("pdf-operation readCatalog".into());
        for exit in ["code 101", "0xC0000005"] {
            report.exit = Some(exit.into());
            assert!(report.valid(), "{exit}");
        }
    }

    #[test]
    fn only_reports_of_this_app_are_deleted() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(DIR);
        let id = |digit: &str| digit.repeat(32);
        let mut foreign = vec![
            ("notes.txt".into(), "my notes".to_owned()),
            (format!("{}.json", id("a")), "my notes".into()),
            (format!("{}.txt", id("b")), "my notes".into()),
            // A report of ours that somebody renamed.
            (
                "copy.json".into(),
                serde_json::to_string(&panic_report()).unwrap(),
            ),
        ];
        fs::create_dir(&dir).unwrap();
        // A folder with a report's name.
        fs::create_dir(dir.join(format!("{}.json", id("c")))).unwrap();
        foreign.push((format!("{}.json/notes.txt", id("c")), "my notes".into()));
        for (name, text) in &foreign {
            fs::write(dir.join(name), text).unwrap();
        }
        let unchanged = || {
            for (name, text) in &foreign {
                assert_eq!(&fs::read_to_string(dir.join(name)).unwrap(), text, "{name}");
            }
        };
        // They do not take the place of a report either.
        keep(&dir, &panic_report()).unwrap();
        assert_eq!(waiting(&dir).len(), 1);
        unchanged();
        discard(&dir);
        assert!(waiting(&dir).is_empty());
        unchanged();

        #[cfg(unix)]
        {
            let link = root.path().join("link");
            std::os::unix::fs::symlink(&dir, &link).unwrap();
            keep(&dir, &panic_report()).unwrap();
            keep(&link, &panic_report()).unwrap();
            discard(&link);
            assert_eq!(waiting(&dir).len(), 1, "a linked folder is not ours");
            assert!(link.exists());
        }
    }

    #[test]
    fn repeated_crashes_leave_a_few_reports() {
        let dir = tempfile::tempdir().unwrap();
        for _ in 0..20 {
            keep(dir.path(), &panic_report()).unwrap();
        }
        assert_eq!(waiting(dir.path()).len(), MAX_WAITING);
    }

    #[test]
    fn the_answer_stable_stored_is_read_and_anything_else_is_none() {
        for (stored, consent) in [
            (json!("granted"), Consent::Granted),
            (json!("denied"), Consent::Denied),
            (json!("unknown"), Consent::Unknown),
            (json!(true), Consent::Unknown),
            (Value::Null, Consent::Unknown),
        ] {
            let data = json!({"clientDiagnosticsPreference": stored});
            assert_eq!(Consent::from_settings(&data), consent, "{data}");
        }
        assert_eq!(Consent::from_settings(&json!({})), Consent::Unknown);
    }

    #[test]
    fn the_system_is_named_by_its_numbers_only() {
        assert_eq!(os("macOS 26.1 (25B78)")["version"], "26.1");
        assert_eq!(os("Windows 10.0.19045")["version"], "10.0.19045");
        assert_eq!(os("Ubuntu 24.04.2 LTS")["version"], "24.04.2");
        assert!(os("Somebody's own Linux").get("version").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn only_a_process_that_crashed_counts_as_a_crash() {
        let ended = |script: &str| {
            std::process::Command::new("sh")
                .args(["-c", script])
                .status()
                .unwrap()
        };
        assert_eq!(crash(ended("exit 0")), None);
        assert_eq!(crash(ended("exit 1")), None);
        assert_eq!(crash(ended("kill -TERM $$")), None);
        assert_eq!(crash(ended("kill -KILL $$")), None);
        assert_eq!(crash(ended("exit 101")).as_deref(), Some("code 101"));
        assert_eq!(crash(ended("kill -SEGV $$")).as_deref(), Some("signal 11"));
    }
}
