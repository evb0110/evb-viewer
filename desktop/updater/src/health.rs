//! Update health for the native updater (docs/gpui-migration.md D18, 13.1
//! and 13.3 items 4 to 6).
//!
//! Two records live in the profile directory the caller passes in:
//!
//! - `update-health.json`, the Electron predecessor's marker in its exact v1
//!   schema and formatting (`electron/updateHealthMarker.ts`). It answers one
//!   question: did the installed binary change? Three relaunches of the old
//!   version suppress the pending version for seven days. Native code creates
//!   it only in [`HealthStore::commit_install`], after preservation and
//!   immediately before the installer handoff, so a cancelled quit never
//!   charges an attempt.
//! - `update-candidate-health.json`, native only. It holds separate evidence
//!   that the new binary works: a successful launch, an inspected restored
//!   session and a clean later start. A candidate is healthy only with all
//!   three. The verdict is decided when the process starts, before any UI,
//!   so a recovery path can act even when the new UI never comes up.
//!
//! A third, `update-feed-silence.json`, says since when the update feed of this
//! app has given no answer while the website itself did. It exists only then.
//!
//! One [`HealthStore`] per process owns these files and serializes every
//! read-modify-write. The application's single-instance lock keeps other
//! processes out; this module takes no cross-process lock. Each write goes to
//! a sibling temporary file that is synced and then renamed over the record,
//! so an interruption leaves either the old or the new record. Electron's
//! Windows replace journals and backups (`*.evb-atomic-replace.json`,
//! `*.bak-*`) belong to the durable store (M12) and are never touched here.

use crate::version::ReleaseTag;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use std::{
    error::Error,
    fmt, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// The Electron predecessor's marker file name.
pub const LEGACY_MARKER_FILE: &str = "update-health.json";
/// The native candidate evidence file name.
pub const CANDIDATE_RECORD_FILE: &str = "update-candidate-health.json";
/// `UPDATE_STARTUP_FAILURE_THRESHOLD`: old-version relaunches that suppress a
/// pending version. Also the number of failed candidate starts that make the
/// candidate fail.
pub const STARTUP_FAILURE_THRESHOLD: u32 = 3;
pub const FEED_SILENCE_FILE: &str = "update-feed-silence.json";
/// How long the move to EVB Viewer waits for an answer about a newer Next.
pub const FEED_SILENCE_LIMIT_MS: i64 = 14 * 24 * 60 * 60 * 1000;
/// `UPDATE_SUPPRESSION_TTL_MS`.
pub const SUPPRESSION_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// `MAC_SHIPIT_INSTALL_GRACE_MS`: how long after the install request a start
/// of the old version yields to a still-running installer.
pub const INSTALL_HANDOFF_GRACE_MS: i64 = 5 * 60 * 1000;

const LEGACY_SCHEMA: f64 = 1.0;
const CANDIDATE_SCHEMA: u32 = 1;

/// `normalizeVersion`: trims, drops one leading `v` or `V` and the build
/// metadata after `+`. The trim matches JavaScript's `String.prototype.trim`.
pub fn normalize_version(version: &str) -> &str {
    let trimmed =
        version.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}');
    let unprefixed = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed);
    unprefixed.split('+').next().unwrap_or_default()
}

fn same_version(left: &str, right: &str) -> bool {
    normalize_version(left) == normalize_version(right)
}

/// The pending version is older than the running one, so its installer can no
/// longer matter. Versions that cannot be compared are not outdated.
fn outdated(marker: &LegacyMarker, current_version: &str) -> bool {
    let parse = |version| ReleaseTag::parse_version(normalize_version(version));
    parse(&marker.pending_version)
        .zip(parse(current_version))
        .is_some_and(|(pending, current)| pending < current)
}

/// The Electron marker. Numbers stay JavaScript numbers so a marker the old
/// app wrote is rewritten with the same values.
#[derive(Clone, Debug, PartialEq)]
pub struct LegacyMarker {
    pub pending_version: String,
    pub install_requested_at: f64,
    pub startup_attempts: f64,
}

impl LegacyMarker {
    /// Mirrors the old reader: lossy UTF-8, `JSON.parse` (the last duplicate
    /// key wins), then the Valibot object schema, which ignores unknown keys.
    fn parse(bytes: &[u8]) -> Option<Self> {
        let Ok(Value::Object(fields)) = serde_json::from_str(&String::from_utf8_lossy(bytes))
        else {
            return None;
        };
        if fields.get("version")?.as_f64()? != LEGACY_SCHEMA {
            return None;
        }
        Some(Self {
            pending_version: fields.get("pendingVersion")?.as_str()?.to_owned(),
            install_requested_at: fields.get("installRequestedAt")?.as_f64()?,
            startup_attempts: fields.get("startupAttempts")?.as_f64()?,
        })
    }

    /// `JSON.stringify(marker, null, 2)` with the schema's key order.
    fn to_bytes(&self) -> Vec<u8> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct File<'a> {
            version: u8,
            pending_version: &'a str,
            install_requested_at: JsNumber,
            startup_attempts: JsNumber,
        }
        serde_json::to_vec_pretty(&File {
            version: 1,
            pending_version: &self.pending_version,
            install_requested_at: JsNumber(self.install_requested_at),
            startup_attempts: JsNumber(self.startup_attempts),
        })
        .expect("the marker has only strings and finite numbers")
    }
}

/// Serializes integral values the way JavaScript prints them, without `.0`.
struct JsNumber(f64);

impl Serialize for JsNumber {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        const SAFE_INTEGER: f64 = 9_007_199_254_740_992.0;
        if self.0.fract() == 0.0 && self.0.abs() <= SAFE_INTEGER {
            serializer.serialize_i64(self.0 as i64)
        } else {
            serializer.serialize_f64(self.0)
        }
    }
}

/// The legacy marker as one startup recorded it.
#[derive(Clone, Debug, PartialEq)]
pub struct LegacyStartup {
    /// The marker after this start was counted.
    pub marker: LegacyMarker,
    /// The running version is the pending one: the installer replaced the
    /// binary. False means the old version was relaunched and the install
    /// failed (`MAIN_UPDATE_STARTUP_FAILED`, reason `install-failed`).
    pub installation_applied: bool,
}

/// One piece of candidate evidence and the start that produced it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Evidence {
    pub start: u32,
    pub at: i64,
}

/// The restored session was inspected during `start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEvidence {
    pub start: u32,
    pub at: i64,
    pub documents: u32,
}

/// The most recent start that has not shut down cleanly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenStart {
    pub start: u32,
    pub launched: bool,
}

/// What the candidate has proved so far.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateRecord {
    pub version: u32,
    pub candidate_version: String,
    /// Process starts of the candidate, numbered from 1.
    pub starts: u32,
    /// Finished starts that ended without launching or without a clean
    /// shutdown.
    pub failed_starts: u32,
    pub open_start: Option<OpenStart>,
    /// The first successful launch.
    pub launch: Option<Evidence>,
    /// The first inspected restored session.
    pub session_inspection: Option<SessionEvidence>,
    /// A launch after an earlier launch and inspection whose process ended
    /// with a clean shutdown.
    pub clean_start: Option<Evidence>,
}

impl CandidateRecord {
    fn new(candidate_version: &str) -> Self {
        Self {
            version: CANDIDATE_SCHEMA,
            candidate_version: candidate_version.to_owned(),
            starts: 0,
            failed_starts: 0,
            open_start: None,
            launch: None,
            session_inspection: None,
            clean_start: None,
        }
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice::<Self>(bytes)
            .ok()
            .filter(|record| record.version == CANDIDATE_SCHEMA)
    }

    pub fn health(&self) -> CandidateHealth {
        if self.launch.is_some() && self.session_inspection.is_some() && self.clean_start.is_some()
        {
            CandidateHealth::Healthy
        } else if self.failed_starts >= STARTUP_FAILURE_THRESHOLD {
            CandidateHealth::Failing {
                failed_starts: self.failed_starts,
            }
        } else {
            CandidateHealth::Pending
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateHealth {
    /// Launch, restored-session inspection and a clean later start are all
    /// recorded. Tracking stops.
    Healthy,
    /// Evidence is still missing and the failure threshold is not reached.
    Pending,
    /// The candidate failed to launch or to shut down cleanly on this many
    /// finished starts. Offer a higher-version recovery package.
    Failing { failed_starts: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidateStatus {
    /// No record for the running version: it did not arrive through an
    /// update this module saw.
    NotTracked,
    /// A record exists but cannot be read. It is left in place and replaced
    /// only when the next candidate begins.
    Unreadable,
    Tracked(CandidateHealth),
}

/// Identifies one process start. Evidence is attributed to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartTicket {
    current_version: String,
    candidate_start: Option<u32>,
    previous_exit_clean: bool,
}

impl StartTicket {
    /// The candidate start number, when the running version is tracked.
    pub fn candidate_start(&self) -> Option<u32> {
        self.candidate_start
    }

    /// The previous candidate start launched and shut down cleanly.
    pub fn previous_exit_clean(&self) -> bool {
        self.previous_exit_clean
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Startup {
    pub legacy: Option<LegacyStartup>,
    pub candidate: CandidateStatus,
    pub ticket: StartTicket,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LaunchReport {
    /// The legacy marker named the running version and was removed. The old
    /// app reported the applied update at this point.
    pub legacy_cleared: bool,
    /// This launch was the clean later start.
    pub clean_start_recorded: bool,
    pub candidate: CandidateStatus,
}

/// A start of the old version while its installer may still be replacing it
/// (13.3 item 5).
#[derive(Clone, Debug, PartialEq)]
pub struct PendingHandoff {
    pub pending_version: String,
    pub install_requested_at: f64,
    pub elapsed_ms: f64,
}

/// What [`HealthStore::commit_install`] wrote, so a handoff that never
/// started can be taken back.
#[derive(Clone, Debug, PartialEq)]
#[must_use = "retract the commit when the installer handoff does not start"]
pub struct InstallCommit {
    pending_version: String,
    /// `installRequestedAt` of the marker this commit created. `None` when a
    /// marker for the same version already existed and kept its history.
    created_at: Option<f64>,
}

#[derive(Debug)]
pub struct HealthError {
    pub operation: &'static str,
    pub path: PathBuf,
    pub source: io::Error,
}

impl fmt::Display for HealthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "update health: cannot {} {}: {}",
            self.operation,
            self.path.display(),
            self.source
        )
    }
}

impl Error for HealthError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

#[derive(Serialize, Deserialize)]
struct FeedSilence {
    since: i64,
}

type Clock = Box<dyn Fn() -> i64 + Send + Sync>;

enum Stored<T> {
    Missing,
    Unreadable,
    Found(T),
}

pub struct HealthStore {
    directory: PathBuf,
    clock: Clock,
    lock: Mutex<()>,
}

impl HealthStore {
    /// `directory` is the profile's user-data directory.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self::with_clock(directory, || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| {
                    i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
                })
        })
    }

    /// `clock` returns milliseconds since the Unix epoch, like `Date.now()`.
    pub fn with_clock(
        directory: impl Into<PathBuf>,
        clock: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Self {
        Self {
            directory: directory.into(),
            clock: Box::new(clock),
            lock: Mutex::new(()),
        }
    }

    pub fn legacy_marker_path(&self) -> PathBuf {
        self.directory.join(LEGACY_MARKER_FILE)
    }

    pub fn candidate_record_path(&self) -> PathBuf {
        self.directory.join(CANDIDATE_RECORD_FILE)
    }

    /// Writes the legacy marker. Call only after the session and every
    /// unsettled write are preserved, immediately before handing off to the
    /// verified installer. A held or cancelled quit never gets here. On error
    /// do not install. A marker for the same version keeps its failed starts, but
    /// the installer that runs now is the one of this request.
    pub fn commit_install(&self, pending_version: &str) -> Result<InstallCommit, HealthError> {
        let _guard = self.guard();
        let created_at = (self.clock)() as f64;
        if let Some(marker) = self
            .read_legacy()
            .filter(|marker| marker.pending_version == pending_version)
        {
            self.write_legacy(&LegacyMarker {
                install_requested_at: created_at,
                ..marker
            })?;
            return Ok(InstallCommit {
                pending_version: pending_version.to_owned(),
                created_at: None,
            });
        }
        let marker = LegacyMarker {
            pending_version: pending_version.to_owned(),
            install_requested_at: created_at,
            startup_attempts: 0.0,
        };
        self.write_legacy(&marker)?;
        Ok(InstallCommit {
            pending_version: marker.pending_version,
            created_at: Some(created_at),
        })
    }

    /// The installer handoff did not start (spawn or handoff refused) and the
    /// app keeps running. Removes the marker `commit` created if no start has
    /// counted it since. Returns whether it was removed.
    pub fn retract_install(&self, commit: InstallCommit) -> Result<bool, HealthError> {
        let _guard = self.guard();
        let Some(created_at) = commit.created_at else {
            return Ok(false);
        };
        let untouched = LegacyMarker {
            pending_version: commit.pending_version,
            install_requested_at: created_at,
            startup_attempts: 0.0,
        };
        if self.read_legacy() != Some(untouched) {
            return Ok(false);
        }
        self.remove(&self.legacy_marker_path())?;
        Ok(true)
    }

    /// The install that was asked for last and that no start has settled yet.
    pub fn requested_install(&self) -> Option<LegacyMarker> {
        let _guard = self.guard();
        self.read_legacy()
    }

    /// The installer reported that it did not install `version`, for a reason
    /// that says nothing about it. Removes the request so that this start is not
    /// counted as a failed update. A request for another version stays. Call
    /// before [`Self::record_startup`].
    pub fn withdraw_install(&self, version: &str) -> Result<(), HealthError> {
        let _guard = self.guard();
        if self
            .read_legacy()
            .is_some_and(|marker| same_version(&marker.pending_version, version))
        {
            self.remove(&self.legacy_marker_path())?;
        }
        Ok(())
    }

    /// Removes a marker for a version older than the running one, which was
    /// installed some other way. Returns the marker it removed. Call only while
    /// no installer handoff can run.
    pub fn remove_outdated(
        &self,
        current_version: &str,
    ) -> Result<Option<LegacyMarker>, HealthError> {
        let _guard = self.guard();
        let marker = self
            .read_legacy()
            .filter(|marker| outdated(marker, current_version));
        if marker.is_some() {
            self.remove(&self.legacy_marker_path())?;
        }
        Ok(marker)
    }

    /// The installer may still be replacing the old version that is starting
    /// now. `installer_running` is the platform probe (ShipIt, the macOS
    /// helper or the Windows launcher). It runs only when the marker names
    /// another version requested less than `grace_ms` ago. When this returns
    /// a handoff, exit without [`Self::record_startup`]: the start is not
    /// charged. Read errors answer `None`.
    pub fn pending_install_handoff(
        &self,
        current_version: &str,
        grace_ms: i64,
        installer_running: impl FnOnce() -> bool,
    ) -> Option<PendingHandoff> {
        let _guard = self.guard();
        let mut marker = self.read_legacy()?;
        let pending = normalize_version(&marker.pending_version);
        if pending.is_empty() || pending == normalize_version(current_version) {
            return None;
        }
        let now = (self.clock)() as f64;
        // Not written, it is tried again at the next use.
        let _ = self.settle_request_time(&mut marker, now);
        let elapsed_ms = now - marker.install_requested_at;
        if !elapsed_ms.is_finite() || elapsed_ms >= grace_ms as f64 || !installer_running() {
            return None;
        }
        Some(PendingHandoff {
            pending_version: marker.pending_version,
            install_requested_at: marker.install_requested_at,
            elapsed_ms,
        })
    }

    /// Counts this process start. Call once, early, before any UI and after
    /// [`Self::pending_install_handoff`]. An outdated marker says nothing about
    /// this start and is not counted. Removes temporary files an interrupted
    /// write left behind.
    pub fn record_startup(&self, current_version: &str) -> Result<Startup, HealthError> {
        let _guard = self.guard();
        self.remove_interrupted_writes();

        let legacy = match self.read_legacy() {
            Some(marker) if !outdated(&marker, current_version) => {
                let marker = LegacyMarker {
                    startup_attempts: marker.startup_attempts + 1.0,
                    ..marker
                };
                self.write_legacy(&marker)?;
                Some(LegacyStartup {
                    installation_applied: same_version(&marker.pending_version, current_version),
                    marker,
                })
            }
            _ => None,
        };

        let mut stored = self.candidate_for(current_version);
        if !matches!(stored, Stored::Found(_))
            && legacy
                .as_ref()
                .is_some_and(|startup| startup.installation_applied)
        {
            stored = Stored::Found(CandidateRecord::new(current_version));
        }

        let mut ticket = StartTicket {
            current_version: current_version.to_owned(),
            candidate_start: None,
            previous_exit_clean: false,
        };
        let candidate = match stored {
            Stored::Missing => CandidateStatus::NotTracked,
            Stored::Unreadable => CandidateStatus::Unreadable,
            Stored::Found(record) if record.health() == CandidateHealth::Healthy => {
                CandidateStatus::Tracked(CandidateHealth::Healthy)
            }
            Stored::Found(mut record) => {
                ticket.previous_exit_clean = record.starts > 0 && record.open_start.is_none();
                if record.open_start.is_some() {
                    record.failed_starts += 1;
                }
                record.starts += 1;
                record.open_start = Some(OpenStart {
                    start: record.starts,
                    launched: false,
                });
                self.write_candidate(&record)?;
                ticket.candidate_start = Some(record.starts);
                CandidateStatus::Tracked(record.health())
            }
        };
        Ok(Startup {
            legacy,
            candidate,
            ticket,
        })
    }

    /// The first window shows a usable page. Records launch or clean-start
    /// evidence, then clears a legacy marker that names the running version.
    pub fn record_launch(&self, ticket: &StartTicket) -> Result<LaunchReport, HealthError> {
        let _guard = self.guard();
        let mut clean_start_recorded = false;
        // A superseded start cannot clear its successor's pending marker.
        let mut current = ticket.candidate_start.is_none();
        let candidate = self.update_open_candidate(ticket, |record, start, now| {
            current = true;
            let mut changed = false;
            if let Some(open) = record.open_start.as_mut().filter(|open| !open.launched) {
                open.launched = true;
                changed = true;
            }
            let earlier = |evidence_start: u32| evidence_start < start;
            match record.launch {
                None => {
                    record.launch = Some(Evidence { start, at: now });
                    changed = true;
                }
                Some(launch)
                    if record.clean_start.is_none()
                        && ticket.previous_exit_clean
                        && earlier(launch.start)
                        && record
                            .session_inspection
                            .is_some_and(|inspection| earlier(inspection.start)) =>
                {
                    record.clean_start = Some(Evidence { start, at: now });
                    clean_start_recorded = true;
                    changed = true;
                }
                Some(_) => {}
            }
            changed
        })?;

        let legacy_cleared = current
            && self.read_legacy().is_some_and(|marker| {
                same_version(&marker.pending_version, &ticket.current_version)
            });
        if legacy_cleared {
            self.remove(&self.legacy_marker_path())?;
        }
        Ok(LaunchReport {
            legacy_cleared,
            clean_start_recorded,
            candidate,
        })
    }

    /// The session restored at startup was inspected and matches what was
    /// saved. `documents` is how many documents it holds.
    pub fn record_session_inspected(
        &self,
        ticket: &StartTicket,
        documents: u32,
    ) -> Result<CandidateStatus, HealthError> {
        let _guard = self.guard();
        self.update_open_candidate(ticket, |record, start, now| {
            if record.session_inspection.is_some() {
                return false;
            }
            record.session_inspection = Some(SessionEvidence {
                start,
                at: now,
                documents,
            });
            true
        })
    }

    /// The process is about to exit after a quit that can no longer be
    /// cancelled. A start that never launched stays failed.
    pub fn record_clean_shutdown(
        &self,
        ticket: &StartTicket,
    ) -> Result<CandidateStatus, HealthError> {
        let _guard = self.guard();
        self.update_open_candidate(ticket, |record, _, _| {
            if !record.open_start.is_some_and(|open| open.launched) {
                return false;
            }
            record.open_start = None;
            true
        })
    }

    /// `getSuppressedUpdateVersion`: the pending version after the old
    /// version relaunched at least three times, for seven days from the
    /// install request. An expired marker is removed. Compare the result with
    /// the offered version exactly.
    pub fn suppressed_version(&self, current_version: &str) -> Result<Option<String>, HealthError> {
        let _guard = self.guard();
        let Some(mut marker) = self.read_legacy() else {
            return Ok(None);
        };
        if same_version(&marker.pending_version, current_version)
            || marker.startup_attempts < f64::from(STARTUP_FAILURE_THRESHOLD)
        {
            return Ok(None);
        }
        let now = (self.clock)() as f64;
        self.settle_request_time(&mut marker, now)?;
        if now - marker.install_requested_at >= SUPPRESSION_TTL_MS as f64 {
            self.remove(&self.legacy_marker_path())?;
            return Ok(None);
        }
        Ok(Some(marker.pending_version))
    }

    pub fn feed_answered(&self) -> Result<(), HealthError> {
        let _guard = self.guard();
        self.remove(&self.directory.join(FEED_SILENCE_FILE))
    }

    /// The feed gave no answer. Call only if the website works otherwise, or a
    /// computer without a network would count.
    pub fn feed_did_not_answer(&self) -> Result<(), HealthError> {
        let _guard = self.guard();
        let now = (self.clock)();
        // One from the future was written while the clock was ahead.
        if self.feed_silent_since().is_some_and(|since| since <= now) {
            return Ok(());
        }
        let record = serde_json::to_vec(&FeedSilence { since: now }).expect("one integer");
        self.write_durably(&self.directory.join(FEED_SILENCE_FILE), &record)
    }

    /// Whether the feed has been silent for [`FEED_SILENCE_LIMIT_MS`].
    pub fn feed_is_silent(&self) -> bool {
        let _guard = self.guard();
        self.feed_silent_since()
            .is_some_and(|since| (self.clock)().saturating_sub(since) >= FEED_SILENCE_LIMIT_MS)
    }

    fn feed_silent_since(&self) -> Option<i64> {
        let bytes = fs::read(self.directory.join(FEED_SILENCE_FILE)).ok()?;
        let record: FeedSilence = serde_json::from_slice(&bytes).ok()?;
        Some(record.since)
    }

    /// Reads the candidate verdict without writing. For a recovery path that
    /// runs while the candidate is not.
    pub fn candidate_status(&self, current_version: &str) -> CandidateStatus {
        let _guard = self.guard();
        match self.candidate_for(current_version) {
            Stored::Missing => CandidateStatus::NotTracked,
            Stored::Unreadable => CandidateStatus::Unreadable,
            Stored::Found(record) => CandidateStatus::Tracked(record.health()),
        }
    }

    /// The legacy marker as the old reader would see it.
    pub fn legacy_marker(&self) -> Option<LegacyMarker> {
        let _guard = self.guard();
        self.read_legacy()
    }

    /// The candidate record, if one is readable.
    pub fn candidate_record(&self) -> Option<CandidateRecord> {
        let _guard = self.guard();
        match self.read_candidate() {
            Stored::Found(record) => Some(record),
            Stored::Missing | Stored::Unreadable => None,
        }
    }

    fn guard(&self) -> MutexGuard<'_, ()> {
        // The state lives on disk, so a panic elsewhere leaves nothing to repair.
        self.lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn update_open_candidate(
        &self,
        ticket: &StartTicket,
        update: impl FnOnce(&mut CandidateRecord, u32, i64) -> bool,
    ) -> Result<CandidateStatus, HealthError> {
        let mut record = match self.candidate_for(&ticket.current_version) {
            Stored::Missing => return Ok(CandidateStatus::NotTracked),
            Stored::Unreadable => return Ok(CandidateStatus::Unreadable),
            Stored::Found(record) => record,
        };
        if let Some(start) = ticket.candidate_start
            && record.open_start.is_some_and(|open| open.start == start)
            && update(&mut record, start, (self.clock)())
        {
            self.write_candidate(&record)?;
        }
        Ok(CandidateStatus::Tracked(record.health()))
    }

    /// The old reader treats every read failure as no marker.
    fn read_legacy(&self) -> Option<LegacyMarker> {
        fs::read(self.legacy_marker_path())
            .ok()
            .and_then(|bytes| LegacyMarker::parse(&bytes))
    }

    /// A request from the future was written while the clock was ahead. It
    /// counts as made now, and its limits run from here on.
    fn settle_request_time(&self, marker: &mut LegacyMarker, now: f64) -> Result<(), HealthError> {
        if marker.install_requested_at <= now {
            return Ok(());
        }
        marker.install_requested_at = now;
        self.write_legacy(marker)
    }

    fn write_legacy(&self, marker: &LegacyMarker) -> Result<(), HealthError> {
        self.write_durably(&self.legacy_marker_path(), &marker.to_bytes())
    }

    fn candidate_for(&self, version: &str) -> Stored<CandidateRecord> {
        match self.read_candidate() {
            Stored::Found(record) if !same_version(&record.candidate_version, version) => {
                Stored::Missing
            }
            other => other,
        }
    }

    fn read_candidate(&self) -> Stored<CandidateRecord> {
        match fs::read(self.candidate_record_path()) {
            Ok(bytes) => CandidateRecord::parse(&bytes).map_or(Stored::Unreadable, Stored::Found),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Stored::Missing,
            Err(_) => Stored::Unreadable,
        }
    }

    fn write_candidate(&self, record: &CandidateRecord) -> Result<(), HealthError> {
        let bytes =
            serde_json::to_vec_pretty(record).expect("the record has only strings and integers");
        self.write_durably(&self.candidate_record_path(), &bytes)
    }

    fn write_durably(&self, path: &Path, bytes: &[u8]) -> Result<(), HealthError> {
        static WRITES: AtomicU64 = AtomicU64::new(0);
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.subsec_nanos());
        let temporary = self.directory.join(format!(
            ".{name}.{:x}-{nonce:x}-{:x}.tmp",
            std::process::id(),
            WRITES.fetch_add(1, Ordering::Relaxed)
        ));
        let fail = |operation, source| HealthError {
            operation,
            path: path.to_owned(),
            source,
        };
        // Never unlink a colliding file if exclusive creation failed.
        let mut file = fs::File::create_new(&temporary).map_err(|source| fail("stage", source))?;
        let staged = file.write_all(bytes).and_then(|()| crate::sync_file(&file));
        drop(file);
        let staged = staged
            .map_err(|source| fail("stage", source))
            .and_then(|()| fs::rename(&temporary, path).map_err(|source| fail("replace", source)));
        if staged.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        staged?;
        sync_directory(&self.directory);
        Ok(())
    }

    fn remove(&self, path: &Path) -> Result<(), HealthError> {
        match fs::remove_file(path) {
            Ok(()) => {
                sync_directory(&self.directory);
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(HealthError {
                operation: "remove",
                path: path.to_owned(),
                source,
            }),
        }
    }

    /// Only this module's temporary names. Other stores share the directory.
    fn remove_interrupted_writes(&self) {
        let Ok(entries) = fs::read_dir(&self.directory) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if is_staged_write(name) && entry.file_type().is_ok_and(|kind| kind.is_file()) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

// Match the complete .<file>.<pid>-<nanos>-<counter>.tmp name. Other
// tools may use the same marker prefix for their own recovery files.
fn is_staged_write(name: &str) -> bool {
    let Some((file, token)) = name
        .strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .and_then(|rest| rest.rsplit_once('.'))
    else {
        return false;
    };
    if !matches!(file, LEGACY_MARKER_FILE | CANDIDATE_RECORD_FILE) {
        return false;
    }
    let mut parts = token.split('-');
    let (Some(pid), Some(nanos), Some(counter), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let hex = |part: &str, max| {
        u64::from_str_radix(part, 16)
            .is_ok_and(|value| value <= max && format!("{value:x}") == part)
    };
    hex(pid, u64::from(u32::MAX)) && hex(nanos, 999_999_999) && hex(counter, u64::MAX)
}

/// Makes a rename or removal durable where the platform allows it. Like the
/// old `fsyncParentDirectory`, a failure is not an error: some filesystems
/// cannot sync a directory, and the file itself is already synced.
fn sync_directory(directory: &Path) {
    #[cfg(unix)]
    {
        let _ = fs::File::open(directory).and_then(|handle| crate::sync_file(&handle));
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
    }
}
