//! Crash reports with consent, as `electron/features/diagnostics/sentry.ts`
//! sends them: to the same project, only when `clientDiagnosticsPreference`
//! is `granted`. A panic, or an engine process that crashed, leaves a report
//! in the profile. With consent it is sent. Without an answer the user is
//! asked, and nothing leaves before the answer. A refusal deletes it.
//!
//! A report is built only from what this program knows at compile time or the
//! system says about a process: the source line, the kind of engine work and
//! how the process ended. A panic's message can quote a document or a path,
//! so it stays in the local log. A report is checked again when it is read.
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
const DIR: &str = "crash-reports";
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

/// Follows the choice in the settings, whoever makes it. A waiting report is
/// then sent or deleted.
pub fn obey(consent: Consent) {
    CONSENT.store(consent as u8, Ordering::SeqCst);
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

/// Whether `text` is one of our names: short, and nothing a path or a sentence needs.
fn plain(text: &str, max: usize, also: &str) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || also.contains(c))
}

fn plain_source(file: &str) -> bool {
    plain(file, 200, "/_-.+")
        && !file.starts_with('/')
        && file.ends_with(".rs")
        && !file.contains("..")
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
    plain_source(name).then(|| name.to_owned())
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
        }
    }

    /// The one check before a report is used, for a file on disk can hold anything.
    fn valid(&self) -> bool {
        plain(&self.id, 32, "")
            && self.id.len() == 32
            && plain(&self.version, 40, ".-+")
            && [PANIC, ENGINE_PANIC, ENGINE_CRASH].contains(&self.code.as_str())
            && self
                .source
                .as_ref()
                .is_none_or(|source| plain_source(&source.file))
            && self
                .work
                .as_deref()
                .is_none_or(|work| plain(work, 80, "-_ "))
            && self.exit.as_deref().is_none_or(|exit| plain(exit, 20, " "))
    }

    fn read(file: &Path) -> Option<Self> {
        use io::Read as _;
        let mut bytes = Vec::new();
        fs::File::open(file)
            .ok()?
            .take(MAX_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
        serde_json::from_slice::<Self>(&bytes)
            .ok()
            .filter(Self::valid)
    }

    fn event(&self) -> Value {
        let mut exception = json!({
            "type": match self.code.as_str() {
                PANIC => "Panic",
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

/// The reports in `dir` that can still be sent. Others are deleted.
fn waiting(dir: &Path) -> Vec<(PathBuf, Report)> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs());
    let Ok(files) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for file in files.flatten().map(|entry| entry.path()) {
        match Report::read(&file)
            .filter(|report| now.saturating_sub(report.at) <= MAX_AGE.as_secs())
        {
            Some(report) => found.push((file, report)),
            None => {
                let _ = fs::remove_file(&file);
            }
        }
    }
    found.sort_by_key(|(_, report)| report.at);
    found
}

fn keep(dir: &Path, report: &Report) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    if fs::read_dir(dir)?.count() >= MAX_WAITING {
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

/// How a crashed process ended. `None` for one that ended in order, was asked to, or was killed.
fn crash(status: ExitStatus) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(signal) = status.signal() {
            let fault = [
                libc::SIGILL,
                libc::SIGTRAP,
                libc::SIGABRT,
                libc::SIGBUS,
                libc::SIGFPE,
                libc::SIGSEGV,
                libc::SIGSYS,
            ]
            .contains(&signal);
            return fault.then(|| format!("signal {signal}"));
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
            work: Some(work.into()),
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
                        Consent::Denied => {
                            let _ = fs::remove_dir_all(&dir);
                        }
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
            (r"src\viewport\tab.rs", Some("src/viewport/tab.rs")),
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
            (r"C:\Users\someone\secret.rs", None),
        ] {
            assert_eq!(source_name(file).as_deref(), name, "{file}");
        }
    }

    #[test]
    fn a_file_that_holds_anything_else_is_deleted_unsent() {
        let dir = tempfile::tempdir().unwrap();
        let mut foreign = Vec::new();
        for change in [
            |report: &mut Report| report.work = Some("/home/someone/letter.pdf".into()),
            |report: &mut Report| report.exit = Some("see letter.pdf".into()),
            |report: &mut Report| {
                report.source.as_mut().unwrap().file = "/home/someone/a.rs".into()
            },
            |report: &mut Report| report.version = "1.0 for someone".into(),
            |report: &mut Report| report.code = "Dear someone".into(),
            |report: &mut Report| report.at = 1,
        ] {
            let mut report = panic_report();
            change(&mut report);
            foreign.push(serde_json::to_vec(&report).unwrap());
        }
        foreign.push(b"not a report".to_vec());
        for (index, bytes) in foreign.iter().enumerate() {
            fs::write(dir.path().join(format!("{index}.json")), bytes).unwrap();
        }
        assert!(waiting(dir.path()).is_empty());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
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
