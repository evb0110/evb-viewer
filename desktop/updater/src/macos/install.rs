//! The helper's side: one install transaction per staging directory.

use std::any::Any;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::bundle::{self, EXTRACTED_DIR};
use super::handoff::HandoffManifest;
use super::journal::{Journal, Phase, SWAP_APP};
use super::process::{app_processes, image, run_tool, shipit_install_running};
use super::signature::{MacVerifier, Trust, code_hash};
use super::successor::{check_new, exists};
use super::swap::{classify, exchange, sync_dir, sync_exchange, write_durable};
use super::{ACK_FILE, Error, JOURNAL_FILE, LOCK_FILE, Reason, SCRATCH_DIR};
use crate::{Blocked, Problem, PublisherPolicy, PublisherVerifier, Refusal, ReleaseTag};

#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    /// How long the app may take to exit after committing its quit.
    pub app_exit: Duration,
    /// How long an active Squirrel.Mac install may keep the bundle
    /// (`MAC_SHIPIT_INSTALL_GRACE_MS`).
    pub shipit: Duration,
    /// How long a launched version may take to appear, and a failed one to
    /// leave, before the previous bundle is swapped back.
    pub launch_grace: Duration,
    /// How long the helper stays with a new version that runs without an
    /// acknowledgement. If that version ends before, the previous one returns.
    pub ack: Duration,
    /// How long one main process of the Electron edition, which never
    /// acknowledges, has to run before its launch counts as confirmed.
    pub stays_up: Duration,
    pub poll: Duration,
    /// The slower pace after `launch_grace`, because `ack` is long.
    pub watch_poll: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            app_exit: Duration::from_secs(60),
            shipit: Duration::from_secs(5 * 60),
            launch_grace: Duration::from_secs(20),
            ack: Duration::from_secs(4 * 60 * 60),
            stays_up: Duration::from_secs(10),
            poll: Duration::from_millis(250),
            watch_poll: Duration::from_secs(2),
        }
    }
}

/// Starts an installed bundle.
pub trait Launcher {
    fn launch(&self, bundle: &Path, background: bool) -> io::Result<()>;
}

/// `/usr/bin/open`: LaunchServices registration, Gatekeeper and quarantine
/// checks apply exactly as when the user opens the app.
pub struct LaunchServices;

fn launch_args(bundle: &Path, background: bool) -> Vec<&std::ffi::OsStr> {
    let flags: &'static [&'static str] = if background {
        &["-g", "--env", "EVB_RESTORE_BACKGROUND=1"]
    } else {
        &["--env", "EVB_RESTORE_BACKGROUND=0"]
    };
    flags
        .iter()
        .copied()
        .map(std::ffi::OsStr::new)
        .chain([bundle.as_os_str()])
        .collect()
}

fn retry_launch(
    mut launch: impl FnMut() -> io::Result<()>,
    wait: Duration,
    poll: Duration,
    mut idle: impl FnMut() -> bool,
) -> io::Result<bool> {
    if launch().is_ok() || wait_until(wait, poll, || !idle()) {
        return Ok(false);
    }
    launch()?;
    Ok(true)
}

impl Launcher for LaunchServices {
    fn launch(&self, bundle: &Path, background: bool) -> io::Result<()> {
        let args = launch_args(bundle, background);
        let output = run_tool("/usr/bin/open", &args, Duration::from_secs(60))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "open failed: {}",
                output.stderr.trim()
            )))
        }
    }
}

/// The selector's handoff recheck: re-authenticates the staged release,
/// re-verifies its publisher through `verifier` (which extracts the bundle
/// into the scratch directory) and keeps the staging lock in `guard`.
pub trait Recheck {
    fn recheck(
        &self,
        staging: &Path,
        handoff: &HandoffManifest,
        verifier: &dyn PublisherVerifier,
    ) -> Result<Rechecked, Refusal>;
}

pub struct Rechecked {
    pub version: ReleaseTag,
    /// Holds the staging lock (the selector's `VerifiedStage`).
    pub guard: Box<dyn Any>,
}

impl Error {
    pub(crate) fn from_refusal(refusal: &Refusal) -> Self {
        let reason = match refusal {
            Refusal::Busy => Reason::Busy,
            Refusal::RateLimited(_) | Refusal::Unavailable(_) => Reason::Unavailable,
            Refusal::NotNewer { .. } | Refusal::Withdrawn { .. } | Refusal::Superseded { .. } => {
                Reason::Version
            }
            Refusal::Storage(_) => Reason::NoSpace,
            _ => Reason::Untrusted,
        };
        Self::new(reason, refusal.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum Outcome {
    /// The new version runs and acknowledged its launch, or is the Electron
    /// edition, which cannot acknowledge, and kept running.
    Installed { version: String },
    /// The new version was installed, then the previous one put back.
    RolledBack { reason: Reason, detail: String },
    /// Nothing was changed; the working version is in place.
    NotApplied { reason: Reason, detail: String },
    /// Not finished. The journal is kept and recovery resumes from it.
    Pending { phase: Phase, detail: String },
}

impl Outcome {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Installed { .. } => 0,
            Self::NotApplied { .. } => 10,
            Self::RolledBack { .. } => 11,
            Self::Pending { .. } => 12,
        }
    }

    /// Why the version that was asked for is not in place. A quit that was
    /// cancelled is no failure.
    pub fn problem(&self) -> Option<Problem> {
        match self {
            Self::Installed { .. }
            | Self::NotApplied {
                reason: Reason::Cancelled,
                ..
            } => None,
            Self::NotApplied { reason, .. } => Some((*reason).into()),
            Self::RolledBack { .. } => Some(Problem::DidNotStart),
            Self::Pending { .. } => Some(Problem::Interrupted),
        }
    }
}

/// Written by an app that runs from the target. Only this exact bundle counts.
#[derive(Serialize, Deserialize)]
struct Ack {
    version: String,
    code_hash: Option<String>,
}

fn same_version(left: &str, right: &str) -> bool {
    match (
        ReleaseTag::parse_version(left),
        ReleaseTag::parse_version(right),
    ) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

enum Start {
    Reported(String),
    Absent,
    Unknown(String),
}

fn reported_start(dir: &Path, target: &Path) -> Start {
    let path = dir.join(ACK_FILE);
    let unknown = |why: String| Start::Unknown(format!("{}: {why}", path.display()));
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound && matches!(is_left(&path), Ok(false)) => {
            return Start::Absent;
        }
        Err(e) => return unknown(e.to_string()),
    };
    let ack = match serde_json::from_slice::<Ack>(&bytes) {
        Ok(ack) if ReleaseTag::parse_version(&ack.version).is_some() => ack,
        Ok(_) => return unknown("invalid version".into()),
        Err(e) => return unknown(e.to_string()),
    };
    let Some(installed) = installed_version(target) else {
        return unknown("cannot read installed version".into());
    };
    if !same_version(&ack.version, &installed) {
        return Start::Absent;
    }
    match (ack.code_hash, code_hash(target)) {
        (Some(given), Some(found)) if given == found => Start::Reported(installed),
        (Some(given), Some(found))
            if given.len() == found.len() && given.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            Start::Absent
        }
        _ => unknown("code hash unavailable".into()),
    }
}

/// Tool failures and access errors are not evidence of damage.
fn broken(target: &Path) -> bool {
    use core_foundation::{data::CFData, dictionary::CFDictionary, propertylist as plist};
    let contents = target.join("Contents");
    let bytes = match fs::read(contents.join("Info.plist")) {
        Ok(bytes) => bytes,
        Err(e) => {
            return e.kind() == io::ErrorKind::NotFound
                && fs::read_dir(target).is_ok()
                && fs::read_dir(contents).is_ok();
        }
    };
    let data = CFData::from_buffer(&bytes);
    let raw = match plist::create_with_data(data, plist::kCFPropertyListImmutable) {
        Ok((raw, _)) => raw,
        Err(error) => return error.code() == plist::kCFPropertyListReadCorruptError,
    };
    // SAFETY: create_with_data transfers one owned property list on success.
    let value = unsafe { plist::CFPropertyList::wrap_under_create_rule(raw) };
    if !value.instance_of::<CFDictionary>() {
        return true;
    }
    let flags = ["--verify", "--verbose=1", "--strict", "--deep"].map(std::ffi::OsStr::new);
    let args = [flags.as_slice(), &[target.as_os_str()]].concat();
    let invalid = [
        "a sealed resource is missing or invalid",
        "invalid signature (code or signature have been modified)",
        "code object is not signed at all",
    ];
    run_tool("/usr/bin/codesign", &args, Duration::from_secs(120)).is_ok_and(|output| {
        let lines = output.stderr.lines();
        let mut reasons = lines.filter_map(|line| line.rsplit_once(": "));
        output.status.code() == Some(1) && reasons.any(|(_, reason)| invalid.contains(&reason))
    })
}

fn wait_until(timeout: Duration, poll: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(poll);
    }
}

/// Listing failures count as "still running": never move a bundle blind.
pub(super) fn bundle_idle(target: &Path) -> bool {
    app_processes(target).is_ok_and(|found| found.is_empty())
}

/// Watches for one process that keeps running the bundle's main executable.
/// It reads the kernel's image path, and nothing runs from the target when the
/// bundles are exchanged, so such a process runs the new version.
struct SteadyProcess {
    bundle: PathBuf,
    main: PathBuf,
    seen: Option<(u32, Instant)>,
}

impl SteadyProcess {
    fn of(bundle: &Path) -> Option<Self> {
        let info = bundle::info(bundle).ok()?;
        Some(Self {
            bundle: bundle.to_owned(),
            main: bundle.join("Contents/MacOS").join(info.executable),
            seen: None,
        })
    }

    fn has_run_for(&mut self, wanted: Duration) -> bool {
        let running: Vec<u32> = app_processes(&self.bundle)
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, image)| *image == self.main)
            .map(|(pid, _)| pid)
            .collect();
        self.seen = self
            .seen
            .filter(|(pid, _)| running.contains(pid))
            .or_else(|| running.first().map(|&pid| (pid, Instant::now())));
        self.seen
            .is_some_and(|(_, since)| since.elapsed() >= wanted)
    }
}

fn installed_version(bundle: &Path) -> Option<String> {
    bundle::info(bundle).ok().map(|info| info.version)
}

/// The version a finished transaction left at the target, and the other one,
/// which lies at the swap path.
fn settled_versions(journal: &Journal) -> (&str, &str) {
    match journal.phase {
        Phase::RolledBack | Phase::NotApplied => (&journal.old_version, &journal.new_version),
        _ => (&journal.new_version, &journal.old_version),
    }
}

/// The fixed swap path is owned by this transaction and outside selector scratch.
/// A terminal journal must be durable before its backup or ack can disappear,
/// and `check` must have passed the whole installed bundle just now: a journal
/// says nothing about what happened to the bundle since. What cannot be removed
/// is an error, because the next update does not start over it.
fn cleanup(
    dir: &Path,
    journal: &Journal,
    check: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    if journal.phase.is_terminal() {
        check()?;
        let swap = dir.join(SWAP_APP);
        let removed = match swap.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(&swap),
            Ok(_) => fs::remove_file(&swap),
            Err(error) => Err(error),
        };
        match removed {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(Error::io(&format!("removing {}", swap.display()), error));
            }
            _ => remove_ack(dir)?,
        }
    }
    Ok(())
}

/// Whether anything is at `path`. Only a missing entry means no.
pub(super) fn is_left(path: &Path) -> Result<bool, Error> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::io(&format!("checking {}", path.display()), error)),
    }
}

fn remove_ack(dir: &Path) -> Result<(), Error> {
    match fs::remove_file(dir.join(ACK_FILE)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::io(&dir.join(ACK_FILE).display().to_string(), error)),
    }
}

/// What will still be in the way of replacing `target` after the download, or
/// of putting it there for the first time, so that it is told with the offer.
/// Whatever can pass by then is not told.
pub fn obstacle(target: &Path, staging: &Path) -> Option<Blocked> {
    lasting(staging, || {
        if exists(target) {
            check_target(target, staging)
        } else {
            check_new(target, staging)
        }
    })
}

/// The answer of `check`, then of the staging directory itself, if it is about
/// the place of the app or the rights of the user. Creates nothing.
fn lasting(staging: &Path, check: impl FnOnce() -> Result<(), Error>) -> Option<Blocked> {
    check()
        .and_then(|()| Room::of(staging)?.check_usable())
        .err()
        .map(Blocked::from)
        .filter(|blocked| {
            matches!(
                blocked.problem,
                Problem::Misplaced | Problem::NeedsAdministrator | Problem::UpdateFolder
            )
        })
}

/// A staging directory as it is, or as it would be if it were made now.
pub(super) struct Room {
    /// The directory itself, or the nearest one above it that exists.
    dir: PathBuf,
    pub(super) device: u64,
    owner: u32,
}

impl Room {
    pub(super) fn of(staging: &Path) -> Result<Self, Error> {
        for dir in staging.ancestors() {
            match fs::metadata(dir) {
                Ok(metadata) => {
                    return Ok(Self {
                        device: metadata.dev(),
                        owner: if dir == staging {
                            metadata.uid()
                        } else {
                            super::swap::this_user()
                        },
                        dir: dir.to_owned(),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(Self::closed(dir, &error)),
            }
        }
        Err(Error::new(Reason::Invalid, "the staging path is relative"))
    }

    fn check_usable(&self) -> Result<(), Error> {
        super::swap::check_usable(&self.dir).map_err(|error| Self::closed(&self.dir, &error))
    }

    fn closed(dir: &Path, error: &io::Error) -> Error {
        Error::new(
            Reason::Staging,
            format!("cannot keep updates in {}: {error}", dir.display()),
        )
    }
}

/// Where the bundle may be replaced from, checked before the app quits.
pub(super) fn check_target(target: &Path, staging: &Path) -> Result<(), Error> {
    if target
        .extension()
        .is_none_or(|extension| extension != "app")
        || !target.is_dir()
        || target.starts_with(staging)
        || staging.starts_with(target)
        || target.canonicalize().as_deref().ok() != Some(target)
    {
        return Err(Error::new(
            Reason::Invalid,
            "the target is not an app bundle",
        ));
    }
    if target
        .components()
        .any(|component| component == Component::Normal("AppTranslocation".as_ref()))
    {
        return Err(Error::new(
            Reason::ReadOnly,
            "the app runs from a translocated copy; move it to Applications",
        ));
    }
    let parent = target
        .parent()
        .ok_or_else(|| Error::new(Reason::Invalid, "the target has no parent"))?;
    let metadata = |path: &Path| {
        fs::metadata(path).map_err(|error| Error::io("inspecting the installation", error))
    };
    let (target_meta, parent_meta, room) =
        (metadata(target)?, metadata(parent)?, Room::of(staging)?);
    if parent_meta.dev() != room.device || target_meta.dev() != room.device {
        return Err(Error::new(
            Reason::CrossVolume,
            "the staging directory is on another volume",
        ));
    }
    if target_meta.uid() != room.owner {
        return Err(Error::new(
            Reason::NeedsAuthorization,
            "the app bundle belongs to another user",
        ));
    }
    for path in [parent, target] {
        if let Err(error) = super::swap::check_writable(path) {
            return Err(Error::new(
                classify(&error),
                format!("cannot replace {}: {error}", target.display()),
            ));
        }
    }
    Ok(())
}

pub(super) struct Session {
    background: bool,
    dir: PathBuf,
    stage: Box<dyn Any>,
    verifier: MacVerifier,
    trust: Trust,
    installed_requirement: String,
    bundle_id: String,
    /// The app that has to quit, if it does not run from the target.
    app: Option<u32>,
    /// What opens again if the new version does not stay.
    previous: PathBuf,
    journal: Journal,
}

impl Session {
    /// Runs before the app quits: everything that can refuse does so here,
    /// while the app is still open and nothing is charged.
    pub fn open(
        dir: &Path,
        helper: &Path,
        policy: &PublisherPolicy,
        recheck: &dyn Recheck,
        make_verifier: fn(PathBuf) -> MacVerifier,
    ) -> Result<Self, Error> {
        let dir = dir
            .canonicalize()
            .map_err(|error| Error::io("opening the staging directory", error))?;
        let handoff = HandoffManifest::load(&dir)?;
        let target = handoff
            .target
            .canonicalize()
            .map_err(|error| Error::io("finding the installed app", error))?;
        if let Some(journal) = Journal::load(&dir)?
            && !journal.phase.is_terminal()
        {
            return Err(Error::new(
                Reason::Interrupted,
                "an earlier update in this directory is unresolved",
            ));
        }
        check_target(&target, &dir)?;
        let verifier = make_verifier(target.clone());
        let trust = verifier.trust(policy)?;
        verifier.verify_helper(helper, trust)?;
        let installed_requirement = verifier.installed_requirement()?;
        let installed = verifier.verify_bundle(&target, trust, &installed_requirement)?;
        let old = ReleaseTag::parse_version(&installed.version).ok_or_else(|| {
            Error::new(
                Reason::Version,
                format!("installed version {} is not a release", installed.version),
            )
        })?;
        let wanted = ReleaseTag::parse_version(&handoff.version)
            .ok_or_else(|| Error::new(Reason::Invalid, "the handoff version is not a release"))?;
        // The helper of the app for all users replaces an app of any version.
        if handoff.app.is_none()
            && trust.assesses()
            && ReleaseTag::this_build().as_ref() != Some(&old)
        {
            return Err(Error::new(
                Reason::Version,
                "helper does not match the installed version",
            ));
        }

        let rechecked = recheck
            .recheck(&dir, &handoff, &verifier)
            .map_err(|refusal| Error::from_refusal(&refusal))?;
        if rechecked.version != wanted {
            return Err(Error::new(
                Reason::Version,
                format!("staged {} is not the requested {wanted}", rechecked.version),
            ));
        }
        let staged = bundle::single_app(&dir.join(SCRATCH_DIR).join(EXTRACTED_DIR))?;
        let new = bundle::info(&staged)?;
        let new_tag = ReleaseTag::parse_version(&new.version)
            .filter(|tag| *tag == wanted)
            .ok_or_else(|| {
                Error::new(
                    Reason::Version,
                    format!("the staged bundle is {}, not {wanted}", new.version),
                )
            })?;
        if new_tag <= old {
            return Err(Error::new(
                Reason::Version,
                format!("{new_tag} does not move {old} forward"),
            ));
        }
        let swap = dir.join(SWAP_APP);
        if is_left(&swap)? {
            return Err(Error::new(
                Reason::Interrupted,
                "the rollback location is occupied",
            ));
        }
        remove_ack(&dir)?;
        // An older copy could not read what the app that asked has written.
        let previous = handoff
            .app
            .and_then(image)
            .and_then(|image| image.ancestors().nth(3).map(Path::to_owned))
            .filter(|app| app.extension().is_some_and(|extension| extension == "app"))
            .unwrap_or_else(|| target.clone());
        let journal = Journal::new(
            target,
            swap,
            old.version().to_owned(),
            new_tag.version().to_owned(),
        );
        journal.store(&dir)?;
        fs::rename(&staged, &journal.staged)
            .map_err(|error| Error::io("reserving the swap copy", error))?;
        Ok(Self {
            dir,
            background: false,
            stage: rechecked.guard,
            verifier,
            trust,
            installed_requirement,
            bundle_id: installed.identifier,
            app: handoff.app,
            previous,
            journal,
        })
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    fn record(
        &mut self,
        phase: Phase,
        reason: Option<Reason>,
        detail: Option<String>,
    ) -> Result<(), Error> {
        #[cfg(feature = "fixture")]
        if phase == Phase::Committed
            && std::env::var_os(fixture::STOP_ENV).is_some_and(|value| value == "fail-committed")
        {
            return Err(Error::new(Reason::Io, "failed commit write"));
        }
        let next = Journal {
            phase,
            reason,
            detail,
            ..self.journal.clone()
        };
        next.store(&self.dir)?;
        self.journal = next;
        Ok(())
    }

    /// The app cancelled its quit (3.6 row 9): nothing moves, nothing is charged.
    pub fn cancel(mut self) -> Outcome {
        self.not_applied(Reason::Cancelled, "the app cancelled its quit".into(), None)
    }

    fn not_applied(
        &mut self,
        reason: Reason,
        detail: String,
        relaunch: Option<&dyn Launcher>,
    ) -> Outcome {
        let outcome = match self.record(Phase::NotApplied, Some(reason), Some(detail.clone())) {
            Ok(()) => {
                self.clean_up();
                Outcome::NotApplied { reason, detail }
            }
            Err(error) => Outcome::Pending {
                phase: self.journal.phase,
                detail: error.detail,
            },
        };
        // Whatever keeps the target from opening says nothing about another app.
        if let Some(launcher) = relaunch
            && (self.asked_by_another()
                || matches!(outcome, Outcome::NotApplied { .. })
                    && self.can_replace()
                    && self
                        .verify_version(&self.journal.target, &self.journal.old_version)
                        .is_ok())
        {
            self.relaunch(launcher);
        }
        outcome
    }

    /// Whether the app that asked is not the one that is replaced. Then it has
    /// quit and is as it was, whatever became of the target.
    fn asked_by_another(&self) -> bool {
        self.previous != self.journal.target
    }

    /// Opens the previous version. At its start it asks whether an installer
    /// still works here and ends itself if so, so the lock goes first. The
    /// journal is terminal by now and nothing else needs it.
    fn relaunch(&mut self, launcher: &dyn Launcher) {
        self.stage = Box::new(());
        if self.asked_by_another()
            && self
                .verifier
                .verify_bundle(&self.previous, self.trust, &self.installed_requirement)
                .is_err()
        {
            return;
        }
        let _ = launcher.launch(&self.previous, self.background);
    }

    /// A copy that stays here is dealt with, and named, by the next recovery.
    fn clean_up(&self) {
        #[cfg(feature = "fixture")]
        fixture::checkpoint("settled");
        let _ = cleanup(&self.dir, &self.journal, || {
            self.verify_version(&self.journal.target, settled_versions(&self.journal).0)
        });
    }

    fn can_replace(&self) -> bool {
        matches!(shipit_install_running(&self.bundle_id), Ok(false))
            && bundle_idle(&self.journal.target)
    }

    fn verify_version(&self, path: &Path, version: &str) -> Result<(), Error> {
        let info = self
            .verifier
            .verify_bundle(path, self.trust, &self.installed_requirement)?;
        if info.version != version {
            return Err(Error::new(
                Reason::Version,
                "bundle version changed during installation",
            ));
        }
        Ok(())
    }

    /// Runs after the app committed its quit.
    pub fn apply(
        mut self,
        launcher: &dyn Launcher,
        timeouts: Timeouts,
        background: bool,
    ) -> Outcome {
        self.background = background;
        let target = self.journal.target.clone();
        let staged = self.journal.staged.clone();
        if let Err(error) = self.record(Phase::Committed, None, None) {
            let other = self.asked_by_another();
            let exited = wait_until(timeouts.app_exit, timeouts.poll, || {
                self.app.and_then(image).is_none() && (other || bundle_idle(&target))
            });
            return self.not_applied(error.reason, error.detail, exited.then_some(launcher));
        }
        #[cfg(feature = "fixture")]
        fixture::checkpoint("committed");
        if !wait_until(timeouts.app_exit, timeouts.poll, || {
            bundle_idle(&target) && self.app.and_then(image).is_none()
        }) {
            let left = app_processes(&target).unwrap_or_default().into_iter();
            let left = left.map(|(_, image)| image).next();
            let left = left.or_else(|| self.app.and_then(image));
            let name = left.as_deref().and_then(Path::file_name);
            let name = name.map_or("a process".into(), |name| name.to_string_lossy());
            let detail = format!("{name} from the app did not exit");
            let outcome = self.not_applied(Reason::AppStillRunning, detail, None);
            // The user asked for a restart. What still runs is a worker, or the
            // app itself, which then only comes to the front.
            self.relaunch(launcher);
            return outcome;
        }
        // The target itself does not open in these cases.
        let other = self.asked_by_another().then_some(launcher);
        if !wait_until(timeouts.shipit, timeouts.poll, || {
            shipit_install_running(&self.bundle_id).is_ok_and(|active| !active)
        }) {
            return self.not_applied(
                Reason::ShipItActive,
                "a ShipIt install is still running".into(),
                other,
            );
        }
        // The staged files are the user's to change while the helper waited.
        if let Err(error) = self.verify_version(&target, &self.journal.old_version) {
            return self.not_applied(error.reason, error.detail, other);
        }
        if let Err(error) = self.verify_version(&staged, &self.journal.new_version) {
            return self.not_applied(error.reason, error.detail, Some(launcher));
        }
        if !self.can_replace() {
            return self.not_applied(Reason::Busy, "the installation became busy".into(), other);
        }
        if let Err(error) = self.record(Phase::Swapping, None, None) {
            return self.not_applied(error.reason, error.detail, Some(launcher));
        }
        #[cfg(feature = "fixture")]
        fixture::checkpoint("swapping");
        if let Err(error) = exchange(&staged, &target) {
            return self.not_applied(error.reason, error.detail, Some(launcher));
        }
        #[cfg(feature = "fixture")]
        fixture::checkpoint("exchanged");
        if let Err(error) =
            sync_exchange(&staged, &target).and_then(|()| self.record(Phase::Swapped, None, None))
        {
            return Outcome::Pending {
                phase: Phase::Swapping,
                detail: error.detail,
            };
        }
        #[cfg(feature = "fixture")]
        fixture::checkpoint("swapped");
        if let Err(error) = self.verify_version(&target, &self.journal.new_version) {
            return self.roll_back(error.reason, error.detail, launcher, timeouts);
        }
        let retry_after = (timeouts.launch_grace / 2).min(Duration::from_secs(3));
        let mut retried = match retry_launch(
            || launcher.launch(&target, self.background),
            retry_after,
            timeouts.poll,
            || bundle_idle(&target),
        ) {
            Ok(retried) => retried,
            Err(error) => {
                return self.roll_back(Reason::LaunchFailed, error.to_string(), launcher, timeouts);
            }
        };
        let _ = self.record(Phase::Launched, None, None);
        #[cfg(feature = "fixture")]
        fixture::checkpoint("launched");
        // `open` succeeding only means that LaunchServices took the request.
        let mut electron = self
            .trust
            .is_electron_edition(&target)
            .then(|| SteadyProcess::of(&target))
            .flatten();
        let started = Instant::now();
        let mut seen = false;
        loop {
            let elapsed = started.elapsed();
            // First whether it has ended: it can leave its word right before that.
            let idle = bundle_idle(&target);
            seen |= !idle;
            let ended = elapsed >= timeouts.launch_grace && idle;
            let started = match reported_start(&self.dir, &target) {
                Start::Reported(version) => same_version(&version, &self.journal.new_version),
                Start::Absent => false,
                Start::Unknown(detail) => {
                    return Outcome::Pending {
                        phase: self.journal.phase,
                        detail,
                    };
                }
            };
            if started
                || electron
                    .as_mut()
                    .is_some_and(|process| process.has_run_for(timeouts.stays_up))
            {
                return self.installed();
            }
            if !retried && !seen && idle && elapsed >= retry_after {
                retried = true;
                let _ = launcher.launch(&target, self.background);
            }
            if ended {
                let detail = "the new version exited without acknowledging its launch".to_owned();
                return self.roll_back(Reason::LaunchFailed, detail, launcher, timeouts);
            }
            // Never end it: it may hold work, and both bundles are still there.
            if elapsed >= timeouts.ack {
                return Outcome::Pending {
                    phase: Phase::Launched,
                    detail: "the new version runs but has not acknowledged".into(),
                };
            }
            thread::sleep(if elapsed < timeouts.launch_grace {
                timeouts.poll
            } else {
                timeouts.watch_poll
            });
        }
    }

    /// The sign of life names the code, not every file it seals, so the bundle
    /// is checked once more before the previous one goes.
    fn installed(&mut self) -> Outcome {
        if let Err(error) = self.verify_version(&self.journal.target, &self.journal.new_version) {
            return Outcome::Pending {
                phase: self.journal.phase,
                detail: format!(
                    "the new version started but did not pass its check: {}",
                    error.detail
                ),
            };
        }
        if let Err(error) = self.record(Phase::Installed, None, None) {
            return Outcome::Pending {
                phase: Phase::Launched,
                detail: error.detail,
            };
        }
        self.clean_up();
        Outcome::Installed {
            version: self.journal.new_version.clone(),
        }
    }

    fn roll_back(
        &mut self,
        reason: Reason,
        detail: String,
        launcher: &dyn Launcher,
        timeouts: Timeouts,
    ) -> Outcome {
        let target = self.journal.target.clone();
        if !wait_until(timeouts.launch_grace, timeouts.poll, || {
            bundle_idle(&target)
        }) {
            let detail = format!("{detail}; the new version is still running, so it stays");
            return Outcome::Pending {
                phase: self.journal.phase,
                detail,
            };
        }
        if let Err(error) = self.verify_version(&self.journal.staged, &self.journal.old_version) {
            return Outcome::Pending {
                phase: self.journal.phase,
                detail: error.detail,
            };
        }
        if !self.can_replace() {
            return Outcome::Pending {
                phase: self.journal.phase,
                detail: "the installation is busy".into(),
            };
        }
        if let Err(error) = exchange(&self.journal.staged, &target) {
            return Outcome::Pending {
                phase: self.journal.phase,
                detail: format!("{detail}; rollback failed: {}", error.detail),
            };
        }
        if let Err(error) = sync_exchange(&self.journal.staged, &target)
            .and_then(|()| self.record(Phase::RolledBack, Some(reason), Some(detail.clone())))
        {
            return Outcome::Pending {
                phase: self.journal.phase,
                detail: error.detail,
            };
        }
        self.clean_up();
        self.relaunch(launcher);
        Outcome::RolledBack { reason, detail }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// No transaction in this directory.
    Idle,
    /// A live helper holds the staging lock; an old version should yield.
    HelperRunning,
    /// The new version is not confirmed yet; nothing was moved.
    Pending { phase: Phase },
    /// Pending without a live helper. Retry after the evidence becomes available.
    Obstructed(String),
    /// The transaction is finished, now or earlier. Discard the directory.
    Resolved(Outcome),
}

fn outcome_of(journal: &Journal) -> Outcome {
    let reason = journal.reason.unwrap_or(Reason::Interrupted);
    let detail = journal.detail.clone().unwrap_or_default();
    match journal.phase {
        Phase::Installed => Outcome::Installed {
            version: journal.new_version.clone(),
        },
        Phase::RolledBack => Outcome::RolledBack { reason, detail },
        Phase::NotApplied => Outcome::NotApplied { reason, detail },
        phase => Outcome::Pending { phase, detail },
    }
}

/// Resolves an interrupted transaction from what is on disk. Takes the
/// staging lock, so it never races a live helper. Never launches anything.
pub fn recover(dir: &Path) -> Result<Recovery, Error> {
    recover_with(dir, MacVerifier::new, own_policy)
}

/// Drops the result of a finished transaction, so that it is reported once. It
/// stays while a copy is left that only the journal can name.
pub fn forget(dir: &Path) -> Result<(), Error> {
    let lock = File::open(dir.join(LOCK_FILE))
        .map_err(|error| Error::io("opening the staging lock", error))?;
    let _lock = crate::StageLock::try_lock(lock)
        .map_err(|_| Error::new(Reason::Busy, "the staging directory is in use"))?;
    let finished = Journal::load(dir)?.is_some_and(|journal| journal.phase.is_terminal());
    if !finished || is_left(&dir.join(SWAP_APP))? {
        return Ok(());
    }
    fs::remove_file(dir.join(JOURNAL_FILE))
        .and_then(|()| sync_dir(dir))
        .map_err(|error| Error::io("removing the update journal", error))
}

fn own_policy() -> Result<PublisherPolicy, Error> {
    let target = crate::Target::this_build()
        .ok_or_else(|| Error::new(Reason::Untrusted, "unknown build target"))?;
    PublisherPolicy::for_this_build(target).map_err(|error| Error::from_refusal(&error))
}

/// The complete check of the installed bundle, which must be `version`. The
/// previous bundle sets the requirement as long as it can still name one. After
/// a rollback the swap path holds the refused bundle, which sets nothing.
fn verify_installed(
    journal: &Journal,
    version: &str,
    make_verifier: fn(PathBuf) -> MacVerifier,
    policy: &PublisherPolicy,
) -> Result<(), Error> {
    let verifier = make_verifier(journal.target.clone());
    let trust = verifier.trust(policy)?;
    let requirement = match journal.phase {
        Phase::RolledBack | Phase::NotApplied => verifier.installed_requirement(),
        _ => make_verifier(journal.staged.clone())
            .installed_requirement()
            .or_else(|_| verifier.installed_requirement()),
    }?;
    let info = verifier.verify_bundle(&journal.target, trust, &requirement)?;
    if same_version(&info.version, version) {
        Ok(())
    } else {
        Err(Error::new(
            Reason::Version,
            "bundle version changed during its check",
        ))
    }
}

/// The previous bundle after its complete check, ready to be put back.
struct Kept {
    verifier: MacVerifier,
    trust: Trust,
    requirement: String,
    identifier: String,
}

impl Kept {
    fn verify(
        journal: &Journal,
        make_verifier: fn(PathBuf) -> MacVerifier,
        policy: &PublisherPolicy,
    ) -> Result<Self, Error> {
        if !journal
            .staged
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir())
        {
            return Err(Error::new(Reason::Invalid, "missing rollback bundle"));
        }
        // The kept copy sets the requirement: the installed one may be bad.
        let verifier = make_verifier(journal.staged.clone());
        let trust = verifier.trust(policy)?;
        let requirement = verifier.installed_requirement()?;
        let old = verifier.verify_bundle(&journal.staged, trust, &requirement)?;
        if old.version != journal.old_version {
            return Err(Error::new(
                Reason::Version,
                "the rollback copy has the wrong version",
            ));
        }
        Ok(Self {
            verifier,
            trust,
            requirement,
            identifier: old.identifier,
        })
    }

    /// Exchanges the bundles, unless the installation is in use.
    fn put_back(&self, journal: &Journal, require_damage: bool) -> Result<bool, Error> {
        if !matches!(shipit_install_running(&self.identifier), Ok(false))
            || require_damage && !broken(&journal.target)
            || !bundle_idle(&journal.target)
        {
            return Ok(false);
        }
        exchange(&journal.staged, &journal.target)?;
        sync_exchange(&journal.staged, &journal.target)?;
        Ok(true)
    }
}

fn recover_with(
    dir: &Path,
    make_verifier: fn(PathBuf) -> MacVerifier,
    policy: impl Fn() -> Result<PublisherPolicy, Error>,
) -> Result<Recovery, Error> {
    if !is_left(dir)? {
        return Ok(Recovery::Idle);
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(LOCK_FILE))
        .map_err(|error| Error::io("opening the staging lock", error))?;
    let _lock = match crate::StageLock::try_lock(lock) {
        Ok(lock) => lock,
        Err(fs::TryLockError::WouldBlock) => return Ok(Recovery::HelperRunning),
        Err(fs::TryLockError::Error(error)) => {
            return Err(Error::io("locking the staging directory", error));
        }
    };
    let Some(mut journal) = Journal::load(dir)? else {
        return Ok(Recovery::Idle);
    };
    // Also reached long after the transaction ended, if it was interrupted
    // before its last step. The target can be anything by then.
    let settle = |journal: &Journal| -> Result<Recovery, Error> {
        if is_left(&dir.join(SWAP_APP))? {
            let (settled, other) = settled_versions(journal);
            let version = match installed_version(&journal.target) {
                Some(found) if !same_version(&found, settled) => {
                    match reported_start(dir, &journal.target) {
                        Start::Reported(version) if version == found => {}
                        Start::Unknown(detail) => return Ok(Recovery::Obstructed(detail)),
                        _ => {
                            return Ok(Recovery::Pending {
                                phase: journal.phase,
                            });
                        }
                    }
                    found
                }
                _ => settled.to_owned(),
            };
            cleanup(dir, journal, || {
                policy()
                    .and_then(|policy| verify_installed(journal, &version, make_verifier, &policy))
                    .map_err(|error| Error::new(Reason::Invalid, damaged(journal, other, &error)))
            })?;
        } else {
            remove_ack(dir)?;
        }
        Ok(Recovery::Resolved(outcome_of(journal)))
    };
    if journal.phase.is_terminal() {
        return settle(&journal);
    }
    let resolve = |journal: &mut Journal,
                   phase: Phase,
                   reason: Option<Reason>,
                   detail: &str|
     -> Result<Recovery, Error> {
        journal.phase = phase;
        journal.reason = reason;
        journal.detail = Some(detail.to_owned());
        journal.store(dir)?;
        settle(journal)
    };
    let interrupted = Some(Reason::Interrupted);
    let at_target = installed_version(&journal.target);
    let mut require_damage = false;
    let is = |version: &Option<String>, wanted: &str| {
        version
            .as_deref()
            .is_some_and(|version| same_version(version, wanted))
    };
    // The installed version itself says that it runs, so the previous one is no
    // longer needed once the whole bundle has passed its check too. It may be
    // another version than this transaction brought. In doubt both stay.
    if !matches!(journal.phase, Phase::Verified | Phase::Committed)
        && !is(&at_target, &journal.old_version)
    {
        match reported_start(dir, &journal.target) {
            Start::Reported(started)
                if policy()
                    .and_then(|policy| verify_installed(&journal, &started, make_verifier, &policy))
                    .is_ok() =>
            {
                journal.new_version = started;
                return resolve(
                    &mut journal,
                    Phase::Installed,
                    None,
                    "the installed version acknowledged its launch",
                );
            }
            Start::Absent => require_damage = at_target.is_none(),
            _ if broken(&journal.target) => require_damage = true,
            Start::Unknown(detail) => return Ok(Recovery::Obstructed(detail)),
            _ => {
                return Ok(Recovery::Pending {
                    phase: journal.phase,
                });
            }
        }
    }
    match journal.phase {
        Phase::Verified | Phase::Committed => resolve(
            &mut journal,
            Phase::NotApplied,
            interrupted,
            "the helper stopped before the swap",
        ),
        _ if is(&at_target, &journal.old_version) => {
            let phase = if journal.phase == Phase::Swapping {
                Phase::NotApplied
            } else {
                Phase::RolledBack
            };
            resolve(
                &mut journal,
                phase,
                interrupted,
                "the previous version is installed",
            )
        }
        _ if is(&at_target, &journal.new_version) => {
            if !bundle_idle(&journal.target) {
                return Ok(Recovery::Pending {
                    phase: journal.phase,
                });
            }
            check_target(&journal.target, dir)?;
            let policy = policy()?;
            // Then the app that asked is not the one it replaced.
            let of_another = HandoffManifest::load(dir).is_ok_and(|handoff| handoff.app.is_some());
            if !of_another
                && make_verifier(journal.staged.clone())
                    .trust(&policy)?
                    .assesses()
                && ReleaseTag::this_build()
                    .is_none_or(|version| version.version() != journal.old_version)
            {
                return Err(Error::new(
                    Reason::Version,
                    "run recovery from the original helper",
                ));
            }
            let kept = Kept::verify(&journal, make_verifier, &policy)?;
            // Electron never acknowledges, so its silence proves nothing. If it
            // is intact it stays, and so does the previous bundle, until a later
            // version starts here. Anything else is put back.
            if kept.trust.is_electron_edition(&journal.target)
                && kept
                    .verifier
                    .verify_bundle(&journal.target, kept.trust, &kept.requirement)
                    .is_ok_and(|info| same_version(&info.version, &journal.new_version))
            {
                return Ok(Recovery::Pending {
                    phase: journal.phase,
                });
            }
            if !kept.put_back(&journal, require_damage)? {
                return Ok(Recovery::Pending {
                    phase: journal.phase,
                });
            }
            resolve(
                &mut journal,
                Phase::RolledBack,
                interrupted,
                "the new version never acknowledged its launch",
            )
        }
        // Electron or the user has replaced the app since. Until that version
        // starts, the kept bundle is the last one that is known to run.
        _ if at_target.is_some() => Ok(Recovery::Pending {
            phase: journal.phase,
        }),
        // Nothing can start from here any more, so any build of this app may
        // put the previous bundle back once it has passed its complete check.
        _ => {
            let put_back = check_target(&journal.target, dir)
                .and_then(|()| Kept::verify(&journal, make_verifier, &policy()?))
                .and_then(|kept| kept.put_back(&journal, require_damage));
            match put_back {
                Ok(true) => resolve(
                    &mut journal,
                    Phase::RolledBack,
                    interrupted,
                    "the installed version was unreadable",
                ),
                Ok(false) => Ok(Recovery::Pending {
                    phase: journal.phase,
                }),
                Err(error) => Err(Error::new(
                    Reason::Invalid,
                    damaged(&journal, &journal.old_version, &error),
                )),
            }
        }
    }
}

/// For the user, who has to repair this by hand.
fn damaged(journal: &Journal, version: &str, error: &Error) -> String {
    let kept = if matches!(is_left(&journal.staged), Ok(false)) {
        "no other version is kept".to_owned()
    } else {
        format!("version {version} is kept at {}", journal.staged.display())
    };
    format!(
        "the app at {} is missing or damaged and was not replaced ({}); {kept}",
        journal.target.display(),
        error.detail
    )
}

/// How long the app waits for the live helper to finish after its receipt.
const FINISH_WAIT: Duration = Duration::from_secs(30);

/// Called by the app once it is usable, never before: afterwards the previous
/// bundle is gone. If this process runs from the bundle that an open
/// transaction replaced, it reports its start, and the live helper or else this
/// process checks the bundle and finishes. It can take seconds, so it does not
/// belong on the UI thread. At startup the app only calls [`recover`], which
/// moves nothing while the app runs from the installed bundle.
pub fn acknowledge_launch(
    dir: &Path,
    own_bundle: &Path,
    own_version: &str,
) -> Result<Recovery, Error> {
    acknowledge_with(dir, own_bundle, own_version, recover)
}

fn acknowledge_with(
    dir: &Path,
    own_bundle: &Path,
    own_version: &str,
    recover: fn(&Path) -> Result<Recovery, Error>,
) -> Result<Recovery, Error> {
    if !is_left(dir)? {
        return Ok(Recovery::Idle);
    }
    if report_launch(dir, own_bundle, own_version)? {
        let deadline = Instant::now() + FINISH_WAIT;
        loop {
            let result = recover(dir)?;
            if result != Recovery::HelperRunning || Instant::now() >= deadline {
                return Ok(result);
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    recover(dir)
}

/// Leaves the word that this version works, without waiting for the helper. Says
/// whether anybody needs it.
pub fn report_launch(dir: &Path, own_bundle: &Path, own_version: &str) -> Result<bool, Error> {
    if !is_left(dir)? {
        return Ok(false);
    }
    if let Some(journal) = Journal::load(dir)?
        && match journal.phase {
            Phase::Verified | Phase::Committed => false,
            Phase::Swapping | Phase::Swapped | Phase::Launched => {
                !same_version(own_version, &journal.old_version)
            }
            // Finished, but another version at the target has to release the copy.
            Phase::Installed | Phase::RolledBack | Phase::NotApplied => {
                is_left(&dir.join(SWAP_APP))?
            }
        }
        && own_bundle
            .canonicalize()
            .is_ok_and(|own| own == journal.target)
    {
        let ack = serde_json::to_vec(&Ack {
            version: own_version.to_owned(),
            code_hash: code_hash(own_bundle),
        })
        .map_err(|error| Error::new(Reason::Io, error.to_string()))?;
        write_durable(&dir.join(ACK_FILE), &ack)
            .map_err(|error| Error::io(&dir.join(ACK_FILE).display().to_string(), error))?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(feature = "fixture")]
pub mod fixture {
    //! Test doubles for ad-hoc signed bundles in temporary directories. Never
    //! LaunchServices, never a window: fixture bundles hold command-line tools.

    use std::io::Write as _;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::Duration;
    use std::{fs, io};

    use super::{Launcher, Recheck, Rechecked, Timeouts};
    use crate::macos::{HandoffManifest, LOCK_FILE, SCRATCH_DIR};
    use crate::{PublisherPolicy, PublisherVerifier, Refusal, ReleaseTag};

    /// Fixture bundles never use the production identifier, so nothing in
    /// LaunchServices can confuse them with the real app.
    pub const BUNDLE_ID: &str = "com.evb.viewer.updater-fixture";
    pub const POLICY: PublisherPolicy = PublisherPolicy::MacDeveloperId {
        team_id: "FIXTURE001",
        bundle_id: BUNDLE_ID,
    };
    /// An app without an Electron edition, like EVB Viewer Next.
    pub const NEXT_BUNDLE_ID: &str = "com.evb.viewer.updater-fixture.next";
    pub const NEXT_POLICY: PublisherPolicy = PublisherPolicy::MacDeveloperId {
        team_id: "FIXTURE001",
        bundle_id: NEXT_BUNDLE_ID,
    };
    /// Set on a helper process to stop it right after the named step.
    pub const STOP_ENV: &str = "EVB_UPDATE_HELPER_FIXTURE_STOP";
    pub const STOP_EXIT_CODE: i32 = 86;
    /// Set on a helper process to launch the bundle's main executable, which
    /// has to be this crate's helper, for so many milliseconds.
    pub const RUN_ENV: &str = "EVB_UPDATE_HELPER_FIXTURE_RUN_MS";
    /// A file for one line per started app: whether the staging lock was free.
    pub const LAUNCHES_ENV: &str = "EVB_UPDATE_HELPER_FIXTURE_LAUNCHES";
    pub const RUN_FLAG: &str = "--fixture-run";

    pub fn artifact_name(version: &str) -> String {
        use super::super::signature::{Trust, archive_name};
        archive_name(
            version,
            Trust::Fixture {
                bundle_id: BUNDLE_ID,
            },
        )
        .expect("a release version")
    }

    /// What the way through an administrator checks before it opens the image.
    pub fn verify_image(image: &Path, installed: &Path) -> Result<String, super::Error> {
        let verifier = crate::macos::MacVerifier::fixture(installed.to_owned());
        let requirement = verifier.installed_requirement()?;
        crate::macos::image::verify(&verifier, image, &POLICY, &requirement)
    }

    pub fn quarantine(image: &Path) -> Result<(), super::Error> {
        crate::macos::image::quarantine(image)
    }

    pub(crate) fn checkpoint(step: &str) {
        if std::env::var_os(STOP_ENV).is_some_and(|value| value == step) {
            std::process::exit(STOP_EXIT_CODE);
        }
    }

    /// The selector's recheck without the network: takes the staging lock and
    /// verifies the archive of the handed-over version through the verifier.
    pub struct LocalRecheck;

    impl Recheck for LocalRecheck {
        fn recheck(
            &self,
            staging: &Path,
            handoff: &HandoffManifest,
            verifier: &dyn PublisherVerifier,
        ) -> Result<Rechecked, Refusal> {
            let lock = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(staging.join(LOCK_FILE))
                .map_err(|error| Refusal::Storage(error.to_string()))?;
            let lock = crate::StageLock::try_lock(lock).map_err(|_| Refusal::Busy)?;
            let version = ReleaseTag::parse_version(&handoff.version)
                .ok_or_else(|| Refusal::Metadata("version".into()))?;
            fs::create_dir_all(staging.join(SCRATCH_DIR))
                .map_err(|error| Refusal::Storage(error.to_string()))?;
            verifier
                .verify(
                    &staging.join(artifact_name(&handoff.version)),
                    &staging.join(SCRATCH_DIR),
                    &POLICY,
                )
                .map_err(Refusal::Publisher)?;
            Ok(Rechecked {
                version,
                guard: Box::new(lock),
            })
        }
    }

    /// Like `open`, it succeeds whether or not the app then runs. Without
    /// [`RUN_ENV`] nothing starts, and the test process may acknowledge.
    pub struct FixtureLaunch;

    impl Launcher for FixtureLaunch {
        fn launch(&self, bundle: &Path, _background: bool) -> io::Result<()> {
            if let Some(log) = std::env::var_os(LAUNCHES_ENV) {
                let dir = std::env::current_exe()?;
                let lock = fs::File::open(dir.with_file_name(LOCK_FILE))?;
                let free = crate::StageLock::try_lock(lock).is_ok();
                let mut log = fs::OpenOptions::new().create(true).append(true).open(log)?;
                writeln!(log, "{}", if free { "free" } else { "held" })?;
            }
            if let Some(time) = std::env::var_os(RUN_ENV) {
                let _ = Command::new(bundle.join("Contents/MacOS/fixture"))
                    .arg(RUN_FLAG)
                    .arg(time)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
            }
            Ok(())
        }
    }

    pub fn recover_with_unreadable_plist(dir: &Path, plist: &Path) -> super::Recovery {
        let fault = &super::super::process::UNREADABLE;
        fault.set(Some(plist.to_owned()));
        let result = recover(dir);
        fault.set(None);
        result.unwrap()
    }

    pub fn recover_with_codesign_timeout(dir: &Path, operation: &'static str) -> super::Recovery {
        let fault = &super::super::process::TIMEOUT;
        fault.set(Some(operation));
        let result = recover(dir);
        assert_eq!(fault.take(), None, "codesign was never called");
        result.unwrap()
    }

    pub fn recover(dir: &Path) -> Result<super::Recovery, super::Error> {
        super::recover_with(dir, super::MacVerifier::fixture, || Ok(POLICY))
    }

    pub fn acknowledge_launch(
        dir: &Path,
        own_bundle: &Path,
        own_version: &str,
    ) -> Result<super::Recovery, super::Error> {
        super::acknowledge_with(dir, own_bundle, own_version, recover)
    }

    /// Short timeouts for tests.
    pub fn timeouts() -> Timeouts {
        Timeouts {
            app_exit: Duration::from_secs(5),
            shipit: Duration::from_secs(5),
            launch_grace: Duration::from_millis(1500),
            ack: Duration::from_secs(10),
            stays_up: Duration::from_secs(1),
            poll: Duration::from_millis(50),
            watch_poll: Duration::from_millis(50),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn only_a_missing_entry_counts_as_gone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        assert_eq!(is_left(&file), Ok(false));
        fs::write(&file, b"").unwrap();
        assert_eq!(is_left(&file), Ok(true));
        assert!(is_left(&file.join("below")).is_err());
    }

    #[test]
    fn launch_args_carry_restore_background_flag() {
        let bundle = Path::new("/Applications/EVB Viewer.app");
        let bg: Vec<_> = launch_args(bundle, true)
            .into_iter()
            .map(|s| s.to_str().unwrap())
            .collect();
        let fg: Vec<_> = launch_args(bundle, false)
            .into_iter()
            .map(|s| s.to_str().unwrap())
            .collect();
        assert_eq!(
            bg,
            [
                "-g",
                "--env",
                "EVB_RESTORE_BACKGROUND=1",
                "/Applications/EVB Viewer.app"
            ]
        );
        assert_eq!(
            fg,
            [
                "--env",
                "EVB_RESTORE_BACKGROUND=0",
                "/Applications/EVB Viewer.app"
            ]
        );
    }

    #[test]
    fn retry_launch_retries_once_while_idle_and_skips_when_running() {
        let wait = Duration::from_millis(20);
        let poll = Duration::from_millis(5);
        let run = |fail_first: usize, idle: bool| {
            let calls = Cell::new(0);
            let res = retry_launch(
                || {
                    let n = calls.get() + 1;
                    calls.set(n);
                    (n > fail_first)
                        .then_some(())
                        .ok_or_else(|| io::Error::other("procNotFound (-600)"))
                },
                wait,
                poll,
                || idle,
            );
            (res.ok(), calls.get())
        };
        assert_eq!(run(1, true), (Some(true), 2));
        assert_eq!(run(5, true), (None, 2));
        assert_eq!(run(1, false), (Some(false), 1));
    }
}
