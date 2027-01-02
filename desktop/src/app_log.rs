//! One owner for application diagnostics: formats every diagnostic line once
//! with timestamp, level and process id, mirrors it to stderr, and writes it off
//! the UI thread to a size-bounded rotating log file when the process owns a
//! profile. Diagnostic and test runs that claim no profile write no file.

mod interactions;
pub(crate) use interactions::{Event, View, interaction, interactions_enabled, job, rest_memory};
#[cfg(test)]
pub(crate) use interactions::{capture_interactions, captured_count};

use crate::{store::fsio, version::Identity};
use regex::Regex;
use std::{
    fmt, fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

/// Active log file name inside the platform log directory.
pub const LOG_FILE_NAME: &str = match Identity::THIS_BUILD {
    Identity::Development | Identity::Next => "evb-viewer-next.log",
    Identity::Stable | Identity::Store => "evb-viewer.log",
};
const LOCK_FILE_NAME: &str = ".evb-viewer-next.log.lock";

// Match Stable's rotation and queue bounds (`electron/utils/createLogger.ts`).
pub const LOG_FILE_MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const LOG_FILE_MAX_BACKUPS: usize = 3;
pub const LOG_DIR_MAX_BYTES: u64 = 96 * 1024 * 1024;
const LOG_WRITE_QUEUE_MAX_PENDING: usize = 4_000;
const LOG_WRITE_FLUSH_INTERVAL: Duration = Duration::from_millis(100);
const LOG_WRITE_FLUSH_BYTES: usize = 16 * 1024;
const LOG_DIR_PRUNE_INTERVAL: Duration = Duration::from_secs(60);
const FLUSH_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    #[allow(dead_code)]
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

#[derive(Clone, Debug)]
struct Config {
    dir: PathBuf,
    file_name: &'static str,
    max_bytes: u64,
    max_backups: usize,
    dir_max_bytes: u64,
}

impl Config {
    fn default_in(dir: PathBuf) -> Self {
        Self {
            dir,
            file_name: LOG_FILE_NAME,
            max_bytes: LOG_FILE_MAX_BYTES,
            max_backups: LOG_FILE_MAX_BACKUPS,
            dir_max_bytes: LOG_DIR_MAX_BYTES,
        }
    }

    fn log_path(&self) -> PathBuf {
        self.dir.join(self.file_name)
    }

    fn lock_path(&self) -> PathBuf {
        self.dir.join(LOCK_FILE_NAME)
    }
}

enum Command {
    Interaction(interactions::Record),
    RestMemory {
        ts_ms: i64,
        pid: u32,
        elapsed_us: u64,
        reader_pids: Vec<u32>,
        tier: Option<&'static str>,
    },
    Line {
        text: String,
        immediate: bool,
    },
    Flush(mpsc::SyncSender<()>),
}

struct FileSink {
    config: Config,
    tx: SyncSender<Command>,
    dropped: Arc<AtomicUsize>,
}

impl FileSink {
    fn start(config: Config) -> Option<Self> {
        let (tx, rx) = mpsc::sync_channel::<Command>(LOG_WRITE_QUEUE_MAX_PENDING);
        let dropped = Arc::new(AtomicUsize::new(0));
        let worker_config = config.clone();
        let worker_dropped = dropped.clone();
        thread::Builder::new()
            .name("evb-app-log".into())
            .spawn(move || run_writer(worker_config, rx, worker_dropped))
            .ok()?;
        Some(Self {
            config,
            tx,
            dropped,
        })
    }

    fn enqueue(&self, line: String, immediate: bool) {
        self.send(Command::Line {
            text: line,
            immediate,
        });
    }

    fn send(&self, command: Command) {
        match self.tx.try_send(command) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    fn flush(&self, timeout: Duration) -> bool {
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        if self.tx.try_send(Command::Flush(done_tx)).is_err() {
            return false;
        }
        done_rx.recv_timeout(timeout).is_ok()
    }

    fn record_panic_line(&self, line: &str) {
        let mut with_newline = String::with_capacity(line.len() + 1);
        with_newline.push_str(line);
        with_newline.push('\n');
        let queued = self
            .tx
            .try_send(Command::Line {
                text: line.to_owned(),
                immediate: true,
            })
            .is_ok();
        if queued && self.flush(Duration::from_millis(250)) {
            return;
        }
        // Fallback when the queue is full or shutting down: write directly so
        // panic diagnostics are never lost before process exit.
        let mut last_prune = None;
        write_payload(&self.config, &with_newline, &mut last_prune);
    }

    fn file_path(&self) -> PathBuf {
        self.config.log_path()
    }
}

static SINK: OnceLock<FileSink> = OnceLock::new();
static STARTED_AT: OnceLock<jiff::Timestamp> = OnceLock::new();
static GRAPHICS_LOGGED: AtomicBool = AtomicBool::new(false);

fn timestamp_now_millis() -> jiff::Timestamp {
    let now = jiff::Timestamp::now();
    // Truncate to millisecond precision for compact, sortable timestamps.
    let secs = now.as_second();
    let millis = now.subsec_nanosecond() / 1_000_000;
    jiff::Timestamp::new(secs, millis * 1_000_000).unwrap_or(now)
}

/// Current wall-clock timestamp truncated to millisecond precision.
pub(crate) fn now_millis() -> jiff::Timestamp {
    timestamp_now_millis()
}

/// When this process started (millisecond precision, matching log line timestamps).
pub(crate) fn started_at() -> jiff::Timestamp {
    *STARTED_AT.get_or_init(timestamp_now_millis)
}

/// Platform log directory for interactive profile runs.
pub fn default_log_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        dirs::home_dir().map(|home| {
            home.join("Library")
                .join("Logs")
                .join(crate::version::product_name())
        })
    }
    #[cfg(windows)]
    {
        dirs::data_local_dir().map(|dir| dir.join(crate::version::product_name()).join("logs"))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        std::env::var_os("XDG_STATE_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| dirs::home_dir().map(|home| home.join(".local").join("state")))
            .map(|base| base.join(Identity::THIS_BUILD.package_name()))
    }
}

/// Initializes the process-wide file log in the platform directory and writes
/// the session startup header. Only called for runs that claimed a profile.
pub fn init_default() {
    let Some(dir) = default_log_dir() else {
        return;
    };
    interactions::init(&dir);
    init_in(dir);
}

/// Initializes only the opt-in interaction history (no-op unless
/// `~/.evb-viewer-interactions` exists), so pilot runs can compare it against
/// the same session's paint telemetry without claiming a user profile.
pub fn init_interactions_default() {
    if let Some(dir) = default_log_dir() {
        interactions::init(&dir);
    }
}

fn init_in(dir: PathBuf) {
    if SINK.get().is_some() {
        return;
    }
    let _ = started_at();
    let Some(sink) = FileSink::start(Config::default_in(dir)) else {
        return;
    };
    if SINK.set(sink).is_err() {
        return;
    }
    install_log_bridge();
    log_startup_header();
}

/// Path to the active log file when file logging is initialized for this process.
pub fn file_path() -> Option<PathBuf> {
    SINK.get().map(FileSink::file_path)
}

/// Formats and emits one diagnostic line to stderr and, when active, the log file.
pub fn emit(level: Level, args: fmt::Arguments<'_>) {
    let raw = fmt::format(args);
    emit_str(level, &raw);
}

#[cfg(test)]
thread_local! {
    static TEST_LOG: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// Capture only diagnostics from this test thread and export them through the normal filters.
#[cfg(test)]
pub(crate) fn capture_export(run: impl FnOnce()) -> String {
    install_log_bridge();
    TEST_LOG.set(Some(Vec::new()));
    run();
    let lines = TEST_LOG.take().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = Config::default_in(dir.path().to_owned());
    fs::write(config.log_path(), lines.join("\n")).unwrap();
    snapshot(&config, dir.path(), None, "", None, LOG_EXPORT_LIMIT).unwrap()
}

pub fn emit_str(level: Level, message: &str) {
    let line = format_line(level, message);
    #[cfg(test)]
    TEST_LOG.with_borrow_mut(|log| {
        if let Some(lines) = log {
            lines.push(line.clone());
        }
    });
    write_stderr_line(&line);
    if let Some(sink) = SINK.get() {
        sink.enqueue(line, level == Level::Error);
    }
}

pub fn info(message: &str) {
    emit_str(Level::Info, message);
}

pub fn warn(message: &str) {
    emit_str(Level::Warn, message);
}

pub fn error(message: &str) {
    emit_str(Level::Error, message);
}

/// Flushes buffered log lines to disk with a bounded wait so exit never stalls.
pub fn flush() {
    interactions::flush();
    if let Some(sink) = SINK.get() {
        let _ = sink.flush(FLUSH_TIMEOUT);
    }
}

/// Records panic details to the log file and flushes synchronously before exit.
pub fn record_panic(info: &std::panic::PanicHookInfo<'_>) {
    let text = format_panic_info(info);
    let line = format_line(Level::Error, &text);
    if let Some(sink) = SINK.get() {
        sink.record_panic_line(&line);
    }
}

/// Logs the active graphics adapter once per process start.
pub fn log_graphics_adapter(window: &gpui::Window) {
    if GRAPHICS_LOGGED.swap(true, Ordering::AcqRel) {
        return;
    }
    let (device, driver) = crate::task_manager::gpu_info(window);
    let line = format_graphics_line(device.as_deref(), driver.as_deref());
    if let Some(sink) = SINK.get() {
        sink.enqueue(format_line(Level::Info, &line), false);
    }
}

/// Flushes and reveals the log file in the OS file manager using `shell::reveal`.
pub fn reveal(cx: &mut gpui::App) {
    flush();
    let target = file_path()
        .or_else(|| default_log_dir().map(|dir| dir.join(LOG_FILE_NAME)))
        .unwrap_or_default();
    crate::shell::reveal::reveal_in_folder(&target, cx);
}

const LOG_EXPORT_LIMIT: usize = 20 * 1024 * 1024;
const OMITTED_LOG_NOTICE: &str = "[Older log lines omitted; newest log limit is 20 MB]\n";
static LAST_UPDATE_HANDOFF: OnceLock<String> = OnceLock::new();

/// How much of the log history to export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Period {
    /// Lines logged since this app process started.
    #[default]
    Session,
    /// Lines from the last 24 hours.
    Last24Hours,
    /// Lines from the last 7 days.
    Last7Days,
    /// Everything kept across active and rotated log files (capped at 20 MB).
    All,
}

impl Period {
    pub(crate) const ALL: [Self; 4] =
        [Self::Session, Self::Last24Hours, Self::Last7Days, Self::All];

    /// Wall-clock cutoff for time-bounded periods (`Last24Hours` and `Last7Days`).
    /// `Session` uses the startup header + process id in the log, never the clock.
    pub(crate) fn cutoff(self, now: jiff::Timestamp) -> Option<jiff::Timestamp> {
        match self {
            Self::Session | Self::All => None,
            Self::Last24Hours => Some(
                now.checked_sub(jiff::SignedDuration::from_hours(24))
                    .unwrap_or(jiff::Timestamp::MIN),
            ),
            Self::Last7Days => Some(
                now.checked_sub(jiff::SignedDuration::from_hours(24 * 7))
                    .unwrap_or(jiff::Timestamp::MIN),
            ),
        }
    }
}

/// Measured export size and date bounds for one log period.
#[derive(Clone)]
pub(crate) struct PeriodSummary {
    pub(crate) period: Period,
    /// Keep the bytes behind the displayed size even if the log rotates in the file picker.
    pub(crate) text: Arc<String>,
    /// Whether the matching log lines exceed the 20 MB export limit.
    pub(crate) truncated: bool,
    /// Earliest timestamp seen in this period.
    pub(crate) earliest: Option<jiff::Timestamp>,
    /// Earliest timestamp included within the written 20 MB tail for this period.
    pub(crate) written_from: Option<jiff::Timestamp>,
}

/// Measured export summaries for all four log periods.
#[derive(Clone)]
pub(crate) struct PeriodOverview {
    pub(crate) periods: [PeriodSummary; 4],
}

impl PeriodOverview {
    pub(crate) fn get(&self, period: Period) -> &PeriodSummary {
        self.periods
            .iter()
            .find(|summary| summary.period == period)
            .expect("every Period variant is represented")
    }
}

fn parse_line_timestamp(line: &str) -> Option<jiff::Timestamp> {
    let prefix = line.split(' ').next()?;
    let bytes = prefix.as_bytes();
    if !(20..=35).contains(&bytes.len())
        || bytes[4] != b'-'
        || !bytes[..4].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    prefix.parse::<jiff::Timestamp>().ok()
}

/// Extracts `[pid=N]` and whether the line is an `INFO` startup header written by `log_startup_header`.
fn parse_line_pid_and_startup(line: &str) -> (Option<u32>, bool) {
    let Some((before_pid, after_pid)) = line.split_once(" [pid=") else {
        return (None, false);
    };
    let Some((pid_str, payload)) = after_pid.split_once("] ") else {
        return (None, false);
    };
    let Ok(pid) = pid_str.parse::<u32>() else {
        return (None, false);
    };
    let is_startup = before_pid.ends_with(" INFO ") && payload.starts_with("startup ");
    (Some(pid), is_startup)
}

fn read_regular_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    crate::store::fsio::assert_no_symlink(path)?;
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a regular log file"));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    io::Read::read_to_end(&mut file, &mut bytes)?;
    Ok(Some(bytes))
}

const LOCK_WAIT_LIMIT: Duration = Duration::from_millis(500);
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(10);

fn acquire_log_lock(config: &Config) -> io::Result<Option<LogLock>> {
    if !config.dir.try_exists()? {
        return Ok(None);
    }
    let lock = open_log_lock(config)?;
    let deadline = Instant::now() + LOCK_WAIT_LIMIT;
    loop {
        match lock.0.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                #[cfg(test)]
                crate::store::drill::point("log-export:contended")?;
                thread::sleep(LOCK_RETRY_INTERVAL);
            }
            Err(err) => return Err(io::Error::other(err)),
        }
    }
}

pub(crate) fn record_update_handoff(result: &str) {
    let safe = redact_private_paths(result);
    info(&format!("update handoff result: {safe}"));
    let _ = LAST_UPDATE_HANDOFF.set(safe);
}

fn line_start(bytes: &[u8], offset: usize) -> usize {
    if offset == 0 || bytes[offset - 1] == b'\n' {
        return offset;
    }
    bytes[offset..]
        .iter()
        .position(|b| *b == b'\n')
        .map_or(bytes.len(), |i| offset + i + 1)
}

fn export_tail(path: &Path, limit: usize) -> io::Result<(Vec<u8>, bool)> {
    use io::{Read, Seek, SeekFrom};
    crate::store::fsio::assert_no_symlink(path)?;
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), false)),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a regular log file"));
    }
    let skip = meta.len().saturating_sub(limit as u64);
    let start = skip.saturating_sub(1);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(meta.len() - start).read_to_end(&mut bytes)?;
    if skip > 0 && !bytes.is_empty() {
        let first = line_start(&bytes, 1);
        bytes.drain(..first);
    }
    Ok((bytes, skip > 0))
}

fn home_pattern(home: &Path) -> Regex {
    let raw = home.to_string_lossy();
    let escaped = serde_json::to_string(&raw).expect("string");
    let mut pattern = [
        raw.as_ref(),
        &raw.replace('\\', "/"),
        &escaped[1..escaped.len() - 1],
    ]
    .map(regex::escape)
    .join("|");
    if let Ok(url) = url::Url::from_directory_path(home) {
        pattern.push('|');
        pattern.push_str(&regex::escape(url.path().trim_end_matches('/')));
    }
    regex::RegexBuilder::new(&pattern)
        .case_insensitive(cfg!(windows))
        .build()
        .expect("escaped home paths")
}

fn export_header(language: &str, graphics: &str, now: jiff::Timestamp) -> String {
    format!(
        "This log may contain document names, file paths and account names.\n{}\nGraphics: {graphics}\nLanguage: {language}\nTime: {now}\n",
        build_details(),
    )
}

fn sanitize_lines_into(out: &mut String, text: &str, home: Option<&Regex>) {
    use std::fmt::Write as _;
    for line in text.lines() {
        let safe = redact(line);
        let _ = match home {
            Some(p) => writeln!(out, "{}", p.replace_all(&safe, "~")),
            None => writeln!(out, "{safe}"),
        };
    }
}

struct PreparedLine {
    range: std::ops::Range<usize>,
    ts: Option<jiff::Timestamp>,
    pid: Option<u32>,
    is_startup: bool,
}

/// Sanitized log lines and export framing prepared once from disk under the log lock.
/// Both period measurement and file export select from this exact buffer so the size
/// shown in the Save Log dialog matches the written file byte-for-byte.
struct PreparedLog {
    buf: String,
    lines: Vec<PreparedLine>,
    header: String,
    marker: String,
    explicit_handoff: Option<String>,
}

impl PreparedLog {
    fn load(
        config: &Config,
        profile: &Path,
        home: Option<&Path>,
        header: &str,
        handoff: Option<&str>,
    ) -> io::Result<Self> {
        let lock = acquire_log_lock(config)?;
        let mut raw_files = Vec::new();
        for i in (0..=config.max_backups).rev() {
            let path = if i == 0 {
                config.log_path()
            } else {
                backup_path(&config.log_path(), i)
            };
            if let Some(bytes) = read_regular_file(&path)? {
                raw_files.push(bytes);
            }
        }
        drop(lock);

        let home = home.filter(|p| p.parent().is_some()).map(home_pattern);
        let mut buf = String::new();
        let mut lines = Vec::new();
        let mut current_ts: Option<jiff::Timestamp> = None;

        for bytes in raw_files {
            let text = String::from_utf8_lossy(&bytes);
            for raw_line in text.lines() {
                let parsed_ts = parse_line_timestamp(raw_line);
                if parsed_ts.is_some() {
                    current_ts = parsed_ts;
                }
                let (pid, is_startup) = if parsed_ts.is_some() {
                    parse_line_pid_and_startup(raw_line)
                } else {
                    (None, false)
                };
                let start = buf.len();
                let safe = redact(raw_line);
                match &home {
                    Some(p) => buf.push_str(&p.replace_all(&safe, "~")),
                    None => buf.push_str(&safe),
                }
                buf.push('\n');
                let end = buf.len();
                lines.push(PreparedLine {
                    range: start..end,
                    ts: current_ts,
                    pid,
                    is_startup,
                });
            }
        }

        let mut header_out = String::new();
        sanitize_lines_into(&mut header_out, header, home.as_ref());

        let mut marker_out = String::new();
        let marker = profile.join(evb_updater::health::LEGACY_MARKER_FILE);
        if marker.try_exists()? {
            let (bytes, cut) = export_tail(&marker, 64 * 1024)?;
            marker_out.push_str("\n--- update-health.json ---\n");
            if cut {
                marker_out.push_str("[Older record text omitted]\n");
            }
            sanitize_lines_into(
                &mut marker_out,
                &String::from_utf8_lossy(&bytes),
                home.as_ref(),
            );
        }

        let explicit_handoff = handoff.map(|text| {
            let mut out = String::from("\n--- Last update handoff result ---\n");
            sanitize_lines_into(&mut out, text, home.as_ref());
            out
        });

        Ok(Self {
            buf,
            lines,
            header: header_out,
            marker: marker_out,
            explicit_handoff,
        })
    }

    fn select(
        &self,
        period: Period,
        now: jiff::Timestamp,
        session_pid: u32,
        limit: usize,
    ) -> PeriodSummary {
        let matching: Vec<usize> = match period {
            Period::All => (0..self.lines.len()).collect(),
            Period::Session => {
                // Anchor on the latest startup header for this process id across rotated files,
                // never on wall-clock timestamps (so backward or forward clock jumps never drop
                // lines from this session or pull in earlier runs).
                if let Some(start) = self
                    .lines
                    .iter()
                    .rposition(|line| line.is_startup && line.pid == Some(session_pid))
                {
                    (start..self.lines.len()).collect()
                } else if !self.lines.iter().any(|line| line.is_startup)
                    && self.lines.iter().find_map(|line| line.pid) == Some(session_pid)
                {
                    // This session rotated its own startup line off the oldest backup (or the
                    // active file was cleared mid-session and this process kept logging).
                    (0..self.lines.len()).collect()
                } else {
                    Vec::new()
                }
            }
            Period::Last24Hours | Period::Last7Days => {
                let cutoff = period.cutoff(now).expect("bounded period has cutoff");
                (0..self.lines.len())
                    .filter(|&idx| {
                        self.lines[idx]
                            .ts
                            .is_some_and(|ts| (cutoff..=now).contains(&ts))
                    })
                    .collect()
            }
        };

        let mut earliest: Option<jiff::Timestamp> = None;
        for &idx in &matching {
            if let Some(ts) = self.lines[idx].ts {
                earliest = Some(earliest.map_or(ts, |prev| prev.min(ts)));
            }
        }

        let mut kept_log_bytes: usize = 0;
        let mut kept_start_pos = matching.len();
        let mut truncated = false;
        for pos in (0..matching.len()).rev() {
            let len = self.lines[matching[pos]].range.len();
            if kept_log_bytes.saturating_add(len) <= limit {
                kept_log_bytes += len;
                kept_start_pos = pos;
            } else {
                truncated = true;
                break;
            }
        }
        let kept = &matching[kept_start_pos..];

        let mut written_from: Option<jiff::Timestamp> = None;
        for &idx in kept {
            if let Some(ts) = self.lines[idx].ts {
                written_from = Some(written_from.map_or(ts, |prev| prev.min(ts)));
            }
        }

        let handoff_section = if let Some(explicit) = &self.explicit_handoff {
            explicit.clone()
        } else if let Some(found) = kept.iter().rev().find_map(|&idx| {
            let line = self.buf[self.lines[idx].range.clone()].trim_end_matches('\n');
            let (_, rest) = line.split_once(" INFO  [pid=")?;
            rest.split_once("] ")?
                .1
                .strip_prefix("update handoff result: ")
        }) {
            let mut out = String::from("\n--- Last update handoff result ---\n");
            out.push_str(found);
            out.push('\n');
            out
        } else {
            String::new()
        };

        let mut output = String::with_capacity(
            self.header.len()
                + kept_log_bytes
                + self.marker.len()
                + handoff_section.len()
                + if truncated {
                    OMITTED_LOG_NOTICE.len()
                } else {
                    0
                },
        );
        output.push_str(&self.header);
        if truncated {
            output.push_str(OMITTED_LOG_NOTICE);
        }
        for &idx in kept {
            output.push_str(&self.buf[self.lines[idx].range.clone()]);
        }
        if period != Period::All && (!self.marker.is_empty() || !handoff_section.is_empty()) {
            output.push_str("\n--- Update details outside the period filter ---\n");
        }
        output.push_str(&self.marker);
        output.push_str(&handoff_section);
        PeriodSummary {
            period,
            text: Arc::new(output),
            truncated,
            earliest,
            written_from,
        }
    }
}

#[cfg(test)]
fn snapshot(
    config: &Config,
    profile: &Path,
    home: Option<&Path>,
    header: &str,
    handoff: Option<&str>,
    limit: usize,
) -> io::Result<String> {
    snapshot_for_period(
        config,
        profile,
        home,
        header,
        handoff,
        limit,
        Period::All,
        timestamp_now_millis(),
        std::process::id(),
    )
}

#[allow(clippy::too_many_arguments)]
fn snapshot_for_period(
    config: &Config,
    profile: &Path,
    home: Option<&Path>,
    header: &str,
    handoff: Option<&str>,
    limit: usize,
    period: Period,
    now: jiff::Timestamp,
    session_pid: u32,
) -> io::Result<String> {
    let prepared = PreparedLog::load(config, profile, home, header, handoff)?;
    let selected = prepared.select(period, now, session_pid, limit);
    Ok(Arc::unwrap_or_clone(selected.text))
}

#[allow(clippy::too_many_arguments)]
fn measure_periods_in(
    config: &Config,
    profile: &Path,
    home: Option<&Path>,
    header: &str,
    handoff: Option<&str>,
    limit: usize,
    now: jiff::Timestamp,
    session_pid: u32,
) -> io::Result<PeriodOverview> {
    let prepared = PreparedLog::load(config, profile, home, header, handoff)?;
    Ok(PeriodOverview {
        periods: Period::ALL.map(|period| prepared.select(period, now, session_pid, limit)),
    })
}

fn active_config() -> io::Result<Config> {
    SINK.get()
        .map(|s| s.config.clone())
        .or_else(|| default_log_dir().map(Config::default_in))
        .ok_or_else(|| io::Error::other("log directory unavailable"))
}

pub(crate) fn log_dir() -> io::Result<PathBuf> {
    active_config().map(|config| config.dir)
}

/// Measures exact export sizes and date bounds for every period off the UI thread.
pub(crate) fn measure_periods(
    language: &str,
    graphics: &str,
    now: jiff::Timestamp,
) -> io::Result<PeriodOverview> {
    let config = active_config()?;
    if SINK.get().is_some_and(|sink| !sink.flush(FLUSH_TIMEOUT)) {
        return Err(io::Error::other("log flush did not finish"));
    }
    measure_periods_in(
        &config,
        &crate::application::profile_root()?,
        dirs::home_dir().as_deref(),
        &export_header(language, graphics, now),
        LAST_UPDATE_HANDOFF.get().map(String::as_str),
        LOG_EXPORT_LIMIT,
        now,
        std::process::id(),
    )
}

/// Test-only measurement against an isolated log directory and session pid.
#[cfg(test)]
pub(crate) fn measure_periods_for_dir(
    dir: &Path,
    session_pid: u32,
    language: &str,
    graphics: &str,
    now: jiff::Timestamp,
) -> io::Result<PeriodOverview> {
    let config = Config::default_in(dir.to_path_buf());
    measure_periods_in(
        &config,
        dir,
        dirs::home_dir().as_deref(),
        &export_header(language, graphics, now),
        None,
        LOG_EXPORT_LIMIT,
        now,
        session_pid,
    )
}

/// The log as it is now for `period`, without secrets and with home directory paths shortened.
pub(crate) fn take_snapshot_for(
    period: Period,
    language: &str,
    graphics: &str,
    now: jiff::Timestamp,
) -> io::Result<String> {
    let config = active_config()?;
    if SINK.get().is_some_and(|sink| !sink.flush(FLUSH_TIMEOUT)) {
        return Err(io::Error::other("log flush did not finish"));
    }
    snapshot_for_period(
        &config,
        &crate::application::profile_root()?,
        dirs::home_dir().as_deref(),
        &export_header(language, graphics, now),
        LAST_UPDATE_HANDOFF.get().map(String::as_str),
        LOG_EXPORT_LIMIT,
        period,
        now,
        std::process::id(),
    )
}

fn build_details() -> String {
    let commit = option_env!("EVB_BUILD_COMMIT").unwrap_or("unknown");
    format!(
        "version={} commit={} os=\"{}\" arch={}",
        crate::version::APP_VERSION,
        commit,
        system_version(),
        std::env::consts::ARCH
    )
}

fn log_startup_header() {
    let header = format!("startup {}", build_details());
    if let Some(sink) = SINK.get() {
        sink.enqueue(format_line(Level::Info, &header), false);
        #[cfg(target_os = "macos")]
        {
            if let Some(adapter) = macos_graphics_adapter()
                && !GRAPHICS_LOGGED.swap(true, Ordering::AcqRel)
            {
                let gpu = format_graphics_line(Some(&adapter), Some("Metal"));
                sink.enqueue(format_line(Level::Info, &gpu), false);
            }
        }
    }
}

fn format_graphics_line(device: Option<&str>, driver: Option<&str>) -> String {
    match (device, driver) {
        (Some(dev), Some(drv)) => format!("graphics adapter=\"{dev}\" driver=\"{drv}\""),
        (Some(dev), None) => format!("graphics adapter=\"{dev}\""),
        (None, Some(drv)) => format!("graphics adapter=unknown driver=\"{drv}\""),
        (None, None) => "graphics adapter=unknown".to_owned(),
    }
}

#[cfg(target_os = "macos")]
fn macos_graphics_adapter() -> Option<String> {
    use objc2_metal::{MTLCopyAllDevices, MTLDevice};
    MTLCopyAllDevices()
        .iter()
        .min_by_key(|device| (device.isRemovable(), !device.isLowPower()))
        .map(|device| device.name().to_string())
}

pub(crate) fn system_version() -> String {
    #[cfg(target_os = "macos")]
    {
        let product = sysctl_string("kern.osproductversion");
        let build = sysctl_string("kern.osversion");
        match (product, build) {
            (Some(p), Some(b)) => format!("macOS {p} ({b})"),
            (Some(p), None) => format!("macOS {p}"),
            _ => "macOS".to_owned(),
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(content) = fs::read_to_string("/etc/os-release") {
            for line in content.lines() {
                if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
                    let trimmed = rest.trim().trim_matches('"');
                    if !trimmed.is_empty() {
                        return trimmed.to_owned();
                    }
                }
            }
        }
        "Linux".to_owned()
    }
    #[cfg(windows)]
    {
        windows_os_version().unwrap_or_else(|| "Windows".to_owned())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        std::env::consts::OS.to_owned()
    }
}

#[cfg(target_os = "macos")]
fn sysctl_string(name: &str) -> Option<String> {
    use std::ffi::CString;
    let c_name = CString::new(name).ok()?;
    let mut size: libc::size_t = 0;
    // SAFETY: querying buffer size for a NUL-terminated sysctl key.
    if unsafe {
        libc::sysctlbyname(
            c_name.as_ptr(),
            std::ptr::null_mut(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || size == 0
    {
        return None;
    }
    let mut buf = vec![0u8; size];
    // SAFETY: `buf` is allocated with `size` writable bytes.
    if unsafe {
        libc::sysctlbyname(
            c_name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }
    buf.truncate(size);
    while buf.last() == Some(&0) {
        buf.pop();
    }
    String::from_utf8(buf).ok().filter(|s| !s.is_empty())
}

#[cfg(windows)]
fn windows_os_version() -> Option<String> {
    use windows_sys::Win32::System::{
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
        SystemInformation::OSVERSIONINFOW,
    };
    type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;
    let module_name: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    // SAFETY: `ntdll.dll` is always loaded in every Windows process.
    let module = unsafe { GetModuleHandleW(module_name.as_ptr()) };
    if module.is_null() {
        return None;
    }
    // SAFETY: looking up the documented `RtlGetVersion` export in `ntdll.dll`.
    let proc = unsafe { GetProcAddress(module, c"RtlGetVersion".as_ptr().cast()) }?;
    // SAFETY: `RtlGetVersion` has signature `extern "system" fn(*mut OSVERSIONINFOW) -> NTSTATUS`.
    let rtl_get_version: RtlGetVersionFn = unsafe { std::mem::transmute(proc) };
    let mut info: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
    info.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
    // SAFETY: `info` is zero-initialized with its exact byte size set.
    if unsafe { rtl_get_version(&raw mut info) } == 0 {
        Some(format!(
            "Windows {}.{}.{}",
            info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
        ))
    } else {
        None
    }
}

fn format_panic_info(info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    };
    match info.location() {
        Some(loc) => format!("panic at {}:{}: {payload}", loc.file(), loc.line()),
        None => format!("panic: {payload}"),
    }
}

fn write_stderr_line(line: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

fn format_timestamp_now() -> String {
    timestamp_now_millis().to_string()
}

fn format_line(level: Level, message: &str) -> String {
    let ts = format_timestamp_now();
    let pid = std::process::id();
    let safe = redact(message);
    format!("{ts} {:<5} [pid={pid}] {safe}", level.tag())
}

/// Redacts secrets, credentials, bearer tokens, data URLs and URL query/fragment
/// parameters while preserving file paths and diagnostic host/path info.
pub fn redact(input: &str) -> String {
    let single_line = collapse_newlines(input);
    let urls_done = redact_urls(&single_line);
    let data_urls_done = data_url_regex()
        .replace_all(&urls_done, "data:[redacted]")
        .into_owned();
    let secrets_done = redact_named_secrets(&data_urls_done);
    bearer_regex()
        .replace_all(&secrets_done, "$1 [redacted]")
        .into_owned()
}

/// Redacts secrets, credentials, URL queries/fragments, and private user home
/// directory prefixes (both the current user's home directory and standard
/// macOS/Linux/Windows user-home prefixes) to `~` while keeping relative suffixes.
pub(crate) fn redact_private_paths(input: &str) -> String {
    let mut safe = redact(input);
    if let Some(pattern) = current_home_pattern() {
        safe = pattern.replace_all(&safe, "~").into_owned();
    }
    private_user_home_regex()
        .replace_all(&safe, "~")
        .into_owned()
}

fn current_home_pattern() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        dirs::home_dir()
            .filter(|home| home.parent().is_some())
            .map(|home| home_pattern(&home))
    })
    .as_ref()
}

fn private_user_home_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:/(?:Users|home)/[^/\s"'<>|:,;)]+|[A-Za-z]:(?:\\{1,2}|/)Users(?:\\{1,2}|/)[^/\\\s"'<>|:,;)]+)"#,
        )
        .expect("valid private user home regex")
    })
}

fn collapse_newlines(input: &str) -> String {
    if !input.contains(['\n', '\r']) {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut first = true;
    for part in input.split(['\n', '\r']) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !first {
            out.push_str(" | ");
        }
        out.push_str(trimmed);
        first = false;
    }
    out
}

fn http_url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\bhttps?://[^\s<>]+").expect("valid http url regex"))
}

fn data_url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\bdata:[^\s,;]+(?:;[^\s,]+)*,[^\s]+").expect("data regex"))
}

fn bearer_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]+").expect("bearer regex")
    })
}

fn secret_assignment_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)\b((?:x[-_])?(?:authorization|auth[-_]?token|api[-_]?key|access[-_]?token|refresh[-_]?token|client[-_]?secret|private[-_]?key|password|passwd|pwd|secret|token))\b(["']?\s*[:=]\s*)"#,
        )
        .expect("secret assignment regex")
    })
}

fn redact_urls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    for m in http_url_regex().find_iter(input) {
        out.push_str(&input[cursor..m.start()]);
        let raw = m.as_str();
        let trimmed_len = trim_trailing_url_punctuation(raw);
        let url_part = &raw[..trimmed_len];
        let trailing = &raw[trimmed_len..];
        out.push_str(&strip_url_query_and_creds(url_part));
        out.push_str(trailing);
        cursor = m.end();
    }
    out.push_str(&input[cursor..]);
    out
}

fn trim_trailing_url_punctuation(raw: &str) -> usize {
    let mut end = raw.len();
    while end > 0 {
        let last = raw[..end].chars().next_back().unwrap_or(' ');
        if matches!(last, '.' | ',' | ';' | '!' | ')' | ']' | '}' | '"' | '\'') {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    end
}

fn strip_url_query_and_creds(url_text: &str) -> String {
    let Some(scheme_end) = url_text.find("://") else {
        return url_text.to_owned();
    };
    let authority_start = scheme_end + 3;
    let rest = &url_text[authority_start..];
    let authority_end_rel = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end_rel];
    let redacted_authority = match authority.rfind('@') {
        Some(at) => format!("[redacted]@{}", &authority[at + 1..]),
        None => authority.to_owned(),
    };
    let suffix = &rest[authority_end_rel..];
    let path_end = suffix.find(['?', '#']).unwrap_or(suffix.len());
    let path = &suffix[..path_end];
    format!("{}{redacted_authority}{path}", &url_text[..authority_start])
}

fn redact_named_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    for caps in secret_assignment_regex().captures_iter(input) {
        let full = caps.get(0).expect("full match");
        if full.start() < cursor {
            continue;
        }
        out.push_str(&input[cursor..full.end()]);
        let value_start = full.end();
        let value_end = find_secret_value_end(input, value_start);
        out.push_str("[redacted]");
        cursor = value_end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn find_secret_value_end(input: &str, start: usize) -> usize {
    let rest = &input[start..];
    if rest.starts_with("[redacted]") {
        return start + "[redacted]".len();
    }
    let mut chars = rest.char_indices();
    let Some((_, first)) = chars.next() else {
        return start;
    };
    if first == '"' || first == '\'' {
        let mut escaped = false;
        for (offset, ch) in chars {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == first {
                return start + offset + ch.len_utf8();
            }
        }
        return input.len();
    }
    if let Some(scheme_len) = ["bearer ", "basic "].into_iter().find_map(|prefix| {
        rest.get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| prefix.len())
    }) {
        let after_scheme = &rest[scheme_len..];
        let ws_len = after_scheme.len() - after_scheme.trim_start().len();
        let token_start = scheme_len + ws_len;
        let token_rest = &rest[token_start..];
        let token_len = token_rest
            .char_indices()
            .find(|&(_, ch)| {
                ch.is_whitespace() || matches!(ch, ',' | ';' | '}' | ']' | ')' | '"' | '\'')
            })
            .map_or(token_rest.len(), |(offset, _)| offset);
        return start + token_start + token_len;
    }
    for (offset, ch) in rest.char_indices() {
        if ch.is_whitespace() || matches!(ch, ',' | ';' | '}' | ']' | ')' | '"' | '\'') {
            return start + offset;
        }
    }
    input.len()
}

fn run_writer(config: Config, rx: mpsc::Receiver<Command>, dropped: Arc<AtomicUsize>) {
    let mut buffer = String::new();
    let mut last_prune: Option<Instant> = None;

    let flush_buffer = |buffer: &mut String, last_prune: &mut Option<Instant>| {
        let dropped_count = dropped.swap(0, Ordering::AcqRel);
        if dropped_count > 0 {
            let warn_line = if config.file_name == interactions::FILE {
                serde_json::json!({"event": "dropped", "count": dropped_count,
                    "pid": std::process::id(), "ts_ms": jiff::Timestamp::now().as_millisecond()})
                .to_string()
            } else {
                format_line(
                    Level::Warn,
                    &format!("dropped {dropped_count} buffered log lines due to backpressure"),
                )
            };
            let mut combined = String::with_capacity(warn_line.len() + 1 + buffer.len());
            combined.push_str(&warn_line);
            combined.push('\n');
            combined.push_str(buffer);
            buffer.clear();
            write_payload(&config, &combined, last_prune);
            return;
        }
        if buffer.is_empty() {
            return;
        }
        let payload = std::mem::take(buffer);
        write_payload(&config, &payload, last_prune);
    };

    loop {
        let command = if buffer.is_empty() {
            match rx.recv() {
                Ok(cmd) => cmd,
                Err(_) => break,
            }
        } else {
            match rx.recv_timeout(LOG_WRITE_FLUSH_INTERVAL) {
                Ok(cmd) => cmd,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    flush_buffer(&mut buffer, &mut last_prune);
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        };

        match command {
            Command::Interaction(record) => {
                if let Ok(line) = serde_json::to_string(&record) {
                    buffer.push_str(&line);
                    buffer.push('\n');
                }
                if buffer.len() >= LOG_WRITE_FLUSH_BYTES {
                    flush_buffer(&mut buffer, &mut last_prune);
                }
            }
            Command::RestMemory {
                ts_ms,
                pid,
                elapsed_us,
                reader_pids,
                tier,
            } => {
                let app_kib = crate::task_manager::sys::memory(pid).unwrap_or(0) / 1024;
                let mut readers_bytes = 0u64;
                let mut readers = 0u32;
                for reader_pid in reader_pids {
                    if let Some(bytes) = crate::task_manager::sys::memory(reader_pid) {
                        readers_bytes = readers_bytes.saturating_add(bytes);
                        readers += 1;
                    }
                }
                let record = interactions::Record {
                    ts_ms,
                    pid,
                    elapsed_us,
                    event: Event::RestMemory {
                        app_kib,
                        readers_kib: readers_bytes / 1024,
                        readers,
                        metric: crate::task_manager::sys::MEMORY_METRIC,
                        tier,
                    },
                };
                if let Ok(line) = serde_json::to_string(&record) {
                    buffer.push_str(&line);
                    buffer.push('\n');
                }
                if buffer.len() >= LOG_WRITE_FLUSH_BYTES {
                    flush_buffer(&mut buffer, &mut last_prune);
                }
            }
            Command::Line { text, immediate } => {
                buffer.push_str(&text);
                buffer.push('\n');
                if immediate || buffer.len() >= LOG_WRITE_FLUSH_BYTES {
                    flush_buffer(&mut buffer, &mut last_prune);
                }
            }
            Command::Flush(done) => {
                flush_buffer(&mut buffer, &mut last_prune);
                let _ = done.send(());
            }
        }
    }

    flush_buffer(&mut buffer, &mut last_prune);
}

/// The lock file of the log. What locked it is free as soon as this goes.
struct LogLock(fs::File);

impl Drop for LogLock {
    fn drop(&mut self) {
        // A fork in another thread can keep the file open until exec.
        let _ = self.0.unlock();
    }
}

fn open_log_lock(config: &Config) -> io::Result<LogLock> {
    fsio::private_file(&mut fs::OpenOptions::new())
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(config.lock_path())
        .map(LogLock)
}

fn write_payload(config: &Config, payload: &str, last_prune: &mut Option<Instant>) {
    if payload.is_empty() || payload.len() as u64 > config.max_bytes {
        return;
    }
    if fsio::private_dir(&config.dir).is_err() {
        return;
    }
    if last_prune.is_none() {
        // Earlier versions made these files with the rights the folder above gave them.
        for entry in fs::read_dir(&config.dir).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_file()) {
                fsio::keep_private(&entry.path());
            }
        }
    }
    let Ok(lock_file) = open_log_lock(config) else {
        return;
    };
    if lock_file.0.lock().is_err() {
        return;
    }

    let log_path = config.log_path();
    let current_size = fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
    let mut rotated = false;
    if current_size > 0 && current_size.saturating_add(payload.len() as u64) > config.max_bytes {
        rotate_files(&log_path, config.max_backups);
        rotated = true;
    }

    if let Ok(mut file) = fsio::private_file(&mut fs::OpenOptions::new())
        .create(true)
        .append(true)
        .open(&log_path)
        // Windows can allow appends while another reader blocks renaming the file.
        && file.metadata().is_ok_and(|meta| meta.len() <= config.max_bytes - payload.len() as u64)
    {
        let _ = file.write_all(payload.as_bytes());
        let _ = file.flush();
    }

    let should_prune =
        rotated || last_prune.is_none_or(|prev| prev.elapsed() >= LOG_DIR_PRUNE_INTERVAL);
    if should_prune {
        prune_directory(config);
        *last_prune = Some(Instant::now());
    }

    drop(lock_file);
}

fn backup_path(log_path: &Path, index: usize) -> PathBuf {
    let mut name = log_path.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

fn rotate_files(log_path: &Path, max_backups: usize) {
    if max_backups == 0 {
        let _ = fs::remove_file(log_path);
        return;
    }
    for index in (1..=max_backups).rev() {
        let source = if index == 1 {
            log_path.to_path_buf()
        } else {
            backup_path(log_path, index - 1)
        };
        let destination = backup_path(log_path, index);
        let _ = fs::remove_file(&destination);
        let _ = fs::rename(&source, &destination);
    }
}

fn prune_directory(config: &Config) {
    let Ok(entries) = fs::read_dir(&config.dir) else {
        return;
    };
    let active_path = config.log_path();
    let lock_path = config.lock_path();
    let active_size = fs::metadata(&active_path).map(|m| m.len()).unwrap_or(0);

    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path == active_path || path == lock_path {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        files.push((path, meta.len(), mtime));
    }

    let mut total: u64 = files.iter().map(|(_, size, _)| *size).sum::<u64>() + active_size;
    if total <= config.dir_max_bytes {
        return;
    }
    files.sort_by_key(|(_, _, mtime)| *mtime);
    for (path, size, _) in files {
        if total <= config.dir_max_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

/// Bridges `log::warn!` / `log::error!` records from our own crate into the app log.
struct LogBridge;

impl log::Log for LogBridge {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn && metadata.target().starts_with("evb_")
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let level = match record.level() {
            log::Level::Error => Level::Error,
            log::Level::Warn => Level::Warn,
            log::Level::Info => Level::Info,
            log::Level::Debug | log::Level::Trace => Level::Debug,
        };
        if record.target().starts_with("evb_desktop::updates") {
            emit_str(level, &redact_private_paths(&record.args().to_string()));
        } else {
            emit(level, *record.args());
        }
    }

    fn flush(&self) {
        flush();
    }
}

static LOG_BRIDGE: LogBridge = LogBridge;

fn install_log_bridge() {
    if log::set_logger(&LOG_BRIDGE).is_ok() {
        log::set_max_level(log::LevelFilter::Warn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A child that another thread forks shares the open files until its exec, and with them the lock.
    #[cfg(unix)]
    #[test]
    fn the_log_can_be_exported_while_a_forked_child_shares_the_lock_of_a_write() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::default_in(dir.path().to_owned());
        let lock = open_log_lock(&config).unwrap();
        lock.0.lock().unwrap();
        let _child = lock.0.try_clone().unwrap();
        drop(lock);
        snapshot(&config, dir.path(), None, "", None, 100).unwrap();
    }

    #[test]
    fn updater_warning_hides_both_home_paths_on_stderr() {
        // Isolate the process-wide logger and capture the actual diagnostic.
        if std::env::var_os("EVB_WARNING_CHILD").is_some() {
            install_log_bridge();
            log::warn!(target: "evb_desktop::updates",
                "a copy is kept at /Users/alice/Library/Caches/copy.app: failed at /home/jane/stage");
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("updater_warning_hides_both_home_paths_on_stderr")
            .env("EVB_WARNING_CHILD", "1")
            .output()
            .unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("a copy is kept at ~/Library/Caches/copy.app: failed at ~/stage"));
        assert!(!stderr.contains("alice") && !stderr.contains("jane"));
    }

    #[test]
    fn redacts_url_query_fragment_credentials_and_secrets_while_keeping_paths() {
        let input = concat!(
            "download failed https://cdn.example.com/EVB-Next.zip?X-Amz-Signature=secret123&token=abc#frag ",
            "and https://alice:hunter2@proxy.example.com/feed.yml?k=v ",
            "authorization: Bearer eyJhbGciOi.payload.sig ",
            "header Bearer standalone-tok ",
            "api_key=sk-secret-value ",
            "file=/Users/alice/Documents/book.pdf"
        );
        let redacted = redact(input);
        assert!(
            redacted.contains("https://cdn.example.com/EVB-Next.zip "),
            "base URL path must stay intact: {redacted}"
        );
        assert!(!redacted.contains("X-Amz-Signature"), "{redacted}");
        assert!(!redacted.contains("secret123"), "{redacted}");
        assert!(!redacted.contains("frag"), "{redacted}");
        assert!(!redacted.contains("hunter2"), "{redacted}");
        assert!(
            redacted.contains("https://[redacted]@proxy.example.com/feed.yml"),
            "{redacted}"
        );
        assert!(!redacted.contains("eyJhbGciOi"), "{redacted}");
        assert!(!redacted.contains("standalone-tok"), "{redacted}");
        assert!(redacted.contains("authorization: [redacted]"), "{redacted}");
        assert!(redacted.contains("header Bearer [redacted]"), "{redacted}");
        assert!(!redacted.contains("sk-secret-value"), "{redacted}");
        assert!(
            redacted.contains("file=/Users/alice/Documents/book.pdf"),
            "file paths must stay intact: {redacted}"
        );
        // Redaction is idempotent.
        assert_eq!(redact(&redacted), redacted);
    }

    #[test]
    fn a_blocked_log_rotation_stops_at_the_limit_and_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default_in(dir.path().to_owned());
        config.max_bytes = 6;
        config.max_backups = 1;
        let active = config.log_path();
        let backup = backup_path(&active, 1);
        // The active file is writable, but it cannot be renamed to the backup.
        fs::create_dir(&backup).unwrap();
        let mut prune = None;
        write_payload(&config, "first\n", &mut prune);
        for _ in 0..3 {
            write_payload(&config, "extra\n", &mut prune);
        }
        assert_eq!(fs::read(&active).unwrap(), b"first\n");
        fs::remove_dir(&backup).unwrap();
        write_payload(&config, "next\n", &mut prune);
        assert_eq!(fs::read(&backup).unwrap(), b"first\n");
        assert_eq!(fs::read(&active).unwrap(), b"next\n");
    }

    #[test]
    fn rotates_active_log_and_bounds_backups_and_directory_size() {
        let dir = crate::store::testing::scratch("app-log-rotate");
        let config = Config {
            dir: dir.clone(),
            file_name: LOG_FILE_NAME,
            max_bytes: 200,
            max_backups: 3,
            dir_max_bytes: 700,
        };
        let sink = FileSink::start(config.clone()).expect("writer starts");
        for i in 0..12 {
            let line = format_line(Level::Info, &format!("entry-{i:02} {}", "x".repeat(80)));
            sink.enqueue(line, true);
        }
        assert!(sink.flush(Duration::from_secs(2)));

        let active = config.log_path();
        assert!(active.exists(), "active log must exist");
        assert!(backup_path(&active, 1).exists(), "backup .1 must exist");
        assert!(backup_path(&active, 2).exists(), "backup .2 must exist");
        assert!(
            !backup_path(&active, 4).exists(),
            "backup .4 must never exist"
        );

        let total_bytes: u64 = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path() != config.lock_path())
            .filter_map(|entry| entry.metadata().ok())
            .map(|meta| meta.len())
            .sum();
        assert!(
            total_bytes <= config.dir_max_bytes + config.max_bytes,
            "directory size should stay bounded, got {total_bytes}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn other_users_cannot_read_the_logs() {
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::store::testing::scratch("app-log-private");
        let config = Config::default_in(dir.clone());
        let old = backup_path(&config.log_path(), 1);
        fs::write(&old, "older\n").unwrap();
        for (path, mode) in [(&dir, 0o755), (&old, 0o644)] {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
        write_payload(&config, "line\n", &mut None);
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        for file in [&old, &config.log_path(), &config.lock_path()] {
            assert_eq!(mode(file), 0o600, "{}", file.display());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unwritable_log_directory_never_blocks_or_panics() {
        let dir = crate::store::testing::scratch("app-log-unwritable");
        // Put a regular file where the log directory is expected so `create_dir_all` fails on every OS.
        let blocking_file = dir.join("not-a-directory");
        fs::write(&blocking_file, b"occupied").unwrap();
        let config = Config::default_in(blocking_file.join("nested"));
        let sink = FileSink::start(config).expect("writer starts");
        for i in 0..10 {
            sink.enqueue(format_line(Level::Error, &format!("line {i}")), true);
        }
        assert!(sink.flush(Duration::from_secs(2)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn panic_text_is_redacted_and_flushed_to_log_file() {
        let dir = crate::store::testing::scratch("app-log-panic");
        let config = Config::default_in(dir.clone());
        let sink = FileSink::start(config.clone()).expect("writer starts");

        let line = format_line(
            Level::Error,
            "panic at desktop/src/test.rs:42: boom https://example.com/a.zip?sig=topsecret",
        );
        sink.record_panic_line(&line);

        let contents = fs::read_to_string(config.log_path()).expect("log file written");
        assert!(
            contents.contains("panic at desktop/src/test.rs:42: boom"),
            "{contents}"
        );
        assert!(contents.contains("https://example.com/a.zip"), "{contents}");
        assert!(!contents.contains("topsecret"), "{contents}");

        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;

    #[test]
    fn snapshot_orders_backups_header_and_redacts_every_section() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::default_in(dir.path().join("logs"));
        fs::create_dir_all(&config.dir).unwrap();
        let home = dir.path().join("private-user");
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        fs::write(backup_path(&config.log_path(), 3), "oldest\n").unwrap();
        fs::write(backup_path(&config.log_path(), 1), "middle\n").unwrap();
        fs::write(
            config.log_path(),
            format!(
                "newest {} api_key=not-for-export\n",
                home.join("book.pdf").display()
            ),
        )
        .unwrap();
        fs::write(
            profile.join(evb_updater::health::LEGACY_MARKER_FILE),
            format!(
                "{}\npassword=very-secret\n",
                home.join("pending.pdf").display()
            ),
        )
        .unwrap();
        let header = export_header("en", "test-GPU", timestamp_now_millis());
        let text = snapshot(
            &config,
            &profile,
            Some(&home),
            &header,
            Some("Bearer another-secret"),
            LOG_EXPORT_LIMIT,
        )
        .unwrap();
        for label in [
            "may contain document names",
            "version=",
            "commit=",
            "os=",
            "arch=",
            "Graphics: test-GPU",
            "Language: en",
            "Time:",
        ] {
            assert!(text.contains(label), "{label}");
        }
        assert!(text.find("oldest").unwrap() < text.find("middle").unwrap());
        assert!(text.find("middle").unwrap() < text.find("newest").unwrap());
        assert!(text.find("newest").unwrap() < text.find("update-health.json").unwrap());
        assert!(
            text.find("update-health.json").unwrap()
                < text.find("Last update handoff result").unwrap()
        );
        for forbidden in [
            home.to_string_lossy().as_ref(),
            "not-for-export",
            "very-secret",
            "another-secret",
        ] {
            assert!(!text.contains(forbidden), "{forbidden}");
        }
        assert!(text.contains("book.pdf"));
        assert!(text.contains("pending.pdf"));
        assert!(text.contains('~'));
    }

    #[test]
    fn newest_log_budget_cuts_at_line_start_and_handles_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::default_in(dir.path().to_owned());
        fs::write(backup_path(&config.log_path(), 1), "αααααααααα\nkeep\n").unwrap();
        fs::write(config.log_path(), "newest\n").unwrap();
        let text = snapshot(&config, dir.path(), None, "header", None, 13).unwrap();
        assert!(text.contains("Older log lines omitted"));
        assert!(text.ends_with("keep\nnewest\n"));
        assert!(!text.contains('α'));
        fs::write(config.log_path(), "token=x\ntoken=y\n").unwrap();
        let text = snapshot(&config, dir.path(), None, "header", None, 18).unwrap();
        assert!(text.contains("Older log lines omitted"));
        assert!(text.ends_with("token=[redacted]\n"));
        assert_eq!(text.matches("token=[redacted]").count(), 1);
        fs::remove_file(config.log_path()).unwrap();
        fs::remove_file(backup_path(&config.log_path(), 1)).unwrap();
        assert_eq!(
            snapshot(&config, dir.path(), None, "header", None, 13).unwrap(),
            "header\n"
        );
        fs::write(
            dir.path().join(evb_updater::health::LEGACY_MARKER_FILE),
            b"",
        )
        .unwrap();
        assert!(
            snapshot(&config, dir.path(), None, "header", None, 13)
                .unwrap()
                .contains("update-health.json")
        );
    }

    #[test]
    fn snapshot_recovers_last_recorded_handoff_from_older_session() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::default_in(dir.path().to_owned());
        fs::write(
            backup_path(&config.log_path(), 1),
            format!(
                "{}\n",
                format_line(Level::Info, "update handoff result: older")
            ),
        )
        .unwrap();
        fs::write(
            config.log_path(),
            format!(
                "{}\n{}\n",
                format_line(Level::Info, "update handoff result: latest"),
                format_line(
                    Level::Info,
                    "ordinary message contains update handoff result: ignored"
                )
            ),
        )
        .unwrap();
        let text = snapshot(&config, dir.path(), None, "header", None, LOG_EXPORT_LIMIT).unwrap();
        assert!(text.ends_with("--- Last update handoff result ---\nlatest\n"));
    }

    #[test]
    fn a_failed_atomic_snapshot_publication_leaves_existing_destination_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::default_in(dir.path().to_owned());
        let output = snapshot(&config, dir.path(), None, "header", None, 13).unwrap();
        let destination = dir.path().join("log.txt");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("keep"), b"unchanged").unwrap();
        assert!(crate::store::fsio::write_atomic(&destination, output.as_bytes()).is_err());
        assert_eq!(fs::read(destination.join("keep")).unwrap(), b"unchanged");
        assert!(
            fs::read_dir(dir.path()).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp"))
        );
    }

    #[test]
    fn snapshot_for_period_filters_session_day_week_and_all_across_backups() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::default_in(dir.path().to_owned());
        let now: jiff::Timestamp = "2026-12-26T12:00:00.000Z".parse().unwrap();
        let session_pid = 4242;

        fs::write(
            backup_path(&config.log_path(), 2),
            concat!(
                "2026-12-10T08:00:00.000Z INFO  [pid=1] older-than-week\n",
                // Prior session whose clock was skewed into the future before launch:
                "2026-12-26T18:00:00.000Z INFO  [pid=9] prior-future-clock\n",
            ),
        )
        .unwrap();
        fs::write(
            backup_path(&config.log_path(), 1),
            concat!(
                "2026-12-22T09:00:00.000Z INFO  [pid=2] within-week\n",
                "2026-12-26T06:00:00.000Z INFO  [pid=3] within-day\n",
                "continuation-of-within-day\n",
                // Session startup header lives in a rotated backup file:
                "2026-12-26T11:30:00.000Z INFO  [pid=4242] startup version=0.2.0\n",
                "2026-12-26T11:35:00.000Z INFO  [pid=4242] rotated-session-line\n",
            ),
        )
        .unwrap();
        fs::write(
            config.log_path(),
            concat!(
                // Clock stepped backwards by 48 hours mid-session: still belongs to this session!
                "2026-12-24T11:40:00.000Z ERROR [pid=4242] backward-clock-session-error\n",
                "2026-12-26T11:45:00.000Z WARN  [pid=4242] recent-session\n",
            ),
        )
        .unwrap();

        let run = |period: Period| {
            snapshot_for_period(
                &config,
                dir.path(),
                None,
                "header",
                None,
                LOG_EXPORT_LIMIT,
                period,
                now,
                session_pid,
            )
            .unwrap()
        };

        let session = run(Period::Session);
        assert!(session.contains("startup version=0.2.0"), "{session}");
        assert!(session.contains("rotated-session-line"), "{session}");
        assert!(
            session.contains("backward-clock-session-error"),
            "{session}"
        );
        assert!(session.contains("recent-session"), "{session}");
        assert!(!session.contains("prior-future-clock"), "{session}");
        assert!(!session.contains("within-day"), "{session}");
        assert!(!session.contains("continuation-of-within-day"), "{session}");
        assert!(!session.contains("within-week"), "{session}");
        assert!(!session.contains("older-than-week"), "{session}");

        let day = run(Period::Last24Hours);
        assert!(day.contains("within-day"), "{day}");
        assert!(day.contains("continuation-of-within-day"), "{day}");
        assert!(day.contains("startup version=0.2.0"), "{day}");
        assert!(!day.contains("prior-future-clock"), "{day}");
        assert!(!day.contains("backward-clock-session-error"), "{day}");
        assert!(!day.contains("within-week"), "{day}");
        assert!(!day.contains("older-than-week"), "{day}");

        let week = run(Period::Last7Days);
        assert!(!week.contains("prior-future-clock"));
        assert!(week.contains("within-week"), "{week}");
        assert!(week.contains("within-day"), "{week}");
        assert!(week.contains("backward-clock-session-error"), "{week}");
        assert!(!week.contains("older-than-week"), "{week}");
        assert!(week.find("within-week").unwrap() < week.find("within-day").unwrap());

        let all = run(Period::All);
        assert!(all.contains("older-than-week"), "{all}");
        assert!(all.contains("within-week"), "{all}");
        assert!(all.contains("recent-session"), "{all}");
        assert!(all.find("older-than-week").unwrap() < all.find("within-week").unwrap());
    }

    #[test]
    fn measure_periods_reports_exact_sizes_truncation_and_written_from_date() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::default_in(dir.path().join("logs"));
        fs::create_dir_all(&config.dir).unwrap();
        let home = dir.path().join("private-home-directory-name");
        let profile = dir.path().join("profile");
        fs::create_dir_all(&profile).unwrap();
        let now: jiff::Timestamp = "2026-12-26T12:00:00.000Z".parse().unwrap();
        let session_pid = 4242;

        // Include redaction expansion (`token=x` -> `token=[redacted]`), home-path shortening,
        // CRLF line endings, a fallback handoff record, update-health.json, and a backward
        // clock step so any divergence between measuring and writing fails immediately.
        let line_old = "2026-12-10T08:00:00.000Z INFO  [pid=1] old-entry\r\n";
        let line_week = "2026-12-23T09:00:00.000Z INFO  [pid=2] week-entry token=x\r\n";
        let line_day = format!(
            "2026-12-26T08:00:00.000Z INFO  [pid=3] opened {}\r\n",
            home.join("docs/book.pdf").display()
        );
        let line_handoff = "2026-12-26T11:30:00.000Z INFO  [pid=4242] startup version=0.2.0\r\n\
             2026-12-26T11:32:00.000Z INFO  [pid=4242] update handoff result: applied-ok\r\n";
        let line_clock_back =
            "2026-12-26T07:00:00.000Z WARN  [pid=4242] session-clock-back token=y\r\n";
        let line_session = "2026-12-26T11:45:00.000Z INFO  [pid=4242] session-entry";

        fs::write(
            backup_path(&config.log_path(), 1),
            format!("{line_old}{line_week}"),
        )
        .unwrap();
        fs::write(
            config.log_path(),
            format!("{line_day}{line_handoff}{line_clock_back}{line_session}"),
        )
        .unwrap();
        fs::write(
            profile.join(evb_updater::health::LEGACY_MARKER_FILE),
            format!("health {}\n", home.join("p.pdf").display()),
        )
        .unwrap();

        // Untruncated case: measured size matches actual snapshot byte-for-byte.
        let header = export_header("en", "test-GPU", now);
        let overview = measure_periods_in(
            &config,
            &profile,
            Some(&home),
            &header,
            None,
            LOG_EXPORT_LIMIT,
            now,
            session_pid,
        )
        .unwrap();
        for period in Period::ALL {
            let summary = overview.get(period);
            assert!(!summary.truncated, "{period:?} should not be truncated");
            assert!(summary.text.contains("session-clock-back token=[redacted]"));
            assert!(!summary.text.contains("private-home-directory-name"));
            assert!(!summary.text.contains('\r'));
            assert!(summary.text.contains("--- update-health.json ---"));
            assert!(
                summary
                    .text
                    .ends_with("--- Last update handoff result ---\napplied-ok\n")
            );
        }
        assert_eq!(
            overview.get(Period::All).earliest,
            Some("2026-12-10T08:00:00.000Z".parse().unwrap())
        );
        // written_from takes the minimum timestamp even when a later line stepped back to 07:00.
        assert_eq!(
            overview.get(Period::Session).written_from,
            Some("2026-12-26T07:00:00.000Z".parse().unwrap())
        );

        // Truncated case: cap keeps only the last two sanitized lines (`line_clock_back` + `line_session`).
        let cap = "2026-12-26T07:00:00.000Z WARN  [pid=4242] session-clock-back token=[redacted]\n"
            .len()
            + "2026-12-26T11:45:00.000Z INFO  [pid=4242] session-entry\n".len();
        let capped = measure_periods_in(
            &config,
            &profile,
            Some(&home),
            &header,
            None,
            cap,
            now,
            session_pid,
        )
        .unwrap();
        assert!(capped.get(Period::Session).truncated);
        assert!(capped.get(Period::All).truncated);
        // `written_from` reports 07:00 (earliest timestamp among kept lines), never 11:45.
        assert_eq!(
            capped.get(Period::All).written_from,
            Some("2026-12-26T07:00:00.000Z".parse().unwrap())
        );
        for period in Period::ALL {
            let text = &capped.get(period).text;
            assert!(text.contains(OMITTED_LOG_NOTICE));
            assert!(text.contains("session-clock-back token=[redacted]"));
            assert!(text.contains("session-entry\n"));
            assert!(!text.contains("applied-ok"));
        }

        // Brief writer lock contention is retried cleanly instead of failing with WouldBlock.
        let lock = open_log_lock(&config).unwrap();
        lock.0.lock().unwrap();
        let mut held = Some(lock);
        crate::store::drill::testing::on("log-export:contended", move || {
            drop(held.take());
            Ok(())
        });
        let after_contention = snapshot_for_period(
            &config,
            &profile,
            Some(&home),
            &header,
            None,
            LOG_EXPORT_LIMIT,
            Period::Session,
            now,
            session_pid,
        )
        .unwrap();
        crate::store::drill::testing::clear();
        assert!(after_contention.contains("session-clock-back"));
    }

    #[cfg(windows)]
    #[test]
    fn export_home_redaction_recognizes_path_spellings() {
        let path = Path::new(r"C:\Users\example name");
        let pattern = home_pattern(path);
        for input in [
            r"C:\Users\example name\book.pdf",
            r"c:/users/EXAMPLE NAME/book.pdf",
            r"C:\\Users\\example name\\book.pdf",
        ] {
            let safe = pattern.replace_all(input, "~");
            assert!(
                safe.starts_with('~') && safe.ends_with("book.pdf"),
                "{safe}"
            );
        }
    }
}
