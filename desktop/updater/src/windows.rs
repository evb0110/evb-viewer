//! Windows update handoff: the separate launcher that installs a staged NSIS
//! package after the app has exited (docs/gpui-migration.md D18, section 13.1).
//!
//! The app copies `evb-update-launcher.exe` into the selector's staging
//! directory, outside the installation it replaces, writes `handoff.json`
//! beside it and exits. Neither the installer's running-app check nor its file
//! copy sees the launcher there. The launcher trusts nothing it is handed:
//!
//! - [`crate::Updater::recheck`] re-runs eligibility and the GitHub release
//!   authentication and re-hashes the staged bytes, and the returned stage
//!   keeps them locked until the installer exits;
//! - an enrolled build also requires a valid Authenticode signature whose
//!   common name is the publisher pinned at compile time, on the installer and
//!   again on the installed executable before it is started.
//!
//! `handoff.json` identifies the installation and process, the requested update
//! and how to reopen. It cannot carry a pin, digest or path to run: unknown
//! fields are rejected. The launcher never stops a running installer or app;
//! only its own never-resumed child may be cleaned up after a spawn failure.
//! If another process from the installation is still running, or the executable
//! is still locked, installation is deferred and the working version stays.
//!
//! The failed-attempt count belongs to [`crate::health`]: the app commits the
//! install there after preservation and before it starts the launcher.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    Blocked, Channel, CheckRequest, Disposition, Problem, PublisherPolicy, PublisherVerifier,
    Refusal, ReleaseTag, Updater,
};

#[cfg(windows)]
mod rights;
#[cfg(any(windows, test))]
mod shipped;
#[cfg(windows)]
pub(crate) mod successor;
#[cfg(windows)]
pub mod sys;

#[cfg(windows)]
pub use rights::{installation, obstacle, repair_obstacle, setup_runs};
#[cfg(windows)]
pub use successor::setup_unfinished;

/// Executable name the per-user NSIS package installs and its running-app
/// check looks for (`APP_EXECUTABLE_FILENAME` in electron-builder's template).
pub const APP_EXECUTABLE: &str = crate::Identity::THIS_BUILD.windows_executable();
/// The engine beside it, without which the app can show nothing.
#[cfg(windows)]
const ENGINE_EXECUTABLE: &str = "evb-engine.exe";
/// The launcher's name inside the staging directory.
pub const LAUNCHER_EXECUTABLE: &str = "evb-update-launcher.exe";
pub const HANDOFF_FILE: &str = "handoff.json";
pub const LOCK_FILE: &str = "handoff.lock";
pub const RESULT_FILE: &str = "result.json";
pub const HANDOFF_SCHEMA: u32 = 1;
const MAX_HANDOFF_BYTES: u64 = 16 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    /// How long the app may take to finish saving and exit.
    pub app_exit: Duration,
    /// How long other processes from the installation, or a lock on the
    /// installation, may linger. The NSIS check itself waits about 30 seconds.
    pub residual: Duration,
    /// How long the installer may run before the launcher stops waiting.
    pub installer: Duration,
    pub poll: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            app_exit: Duration::from_secs(60),
            residual: Duration::from_secs(30),
            installer: Duration::from_secs(15 * 60),
            poll: Duration::from_millis(500),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HandoffChannel {
    Stable,
    Nightly,
}

/// What the app wrote beside the launcher.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handoff {
    pub schema: u32,
    /// Process id of the app that requested the update.
    pub app_pid: u32,
    /// Installation directory containing [`APP_EXECUTABLE`].
    pub install_dir: PathBuf,
    /// The version that is to be installed.
    pub version: String,
    /// The user's update channel preference.
    pub channel: HandoffChannel,
    /// The persisted rollout cohort, as the selector returned it.
    #[serde(default)]
    pub cohort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_nightly: Option<bool>,
    /// None for a click, otherwise whether to reopen in the background.
    pub automatic: Option<bool>,
}

/// A staged installer that passed the handoff recheck. Dropping it releases
/// the lock on the bytes, so it must outlive the installer process.
pub trait StagedInstaller {
    fn version(&self) -> &str;
    fn installer(&self) -> &Path;
    fn sha256_hex(&self) -> String;
}

impl StagedInstaller for crate::VerifiedStage {
    fn version(&self) -> &str {
        self.tag().version()
    }

    fn installer(&self) -> &Path {
        self.artifact_path()
    }

    fn sha256_hex(&self) -> String {
        crate::VerifiedStage::sha256_hex(self)
    }
}

/// The selector's handoff recheck ([`crate::Updater::recheck`]).
pub trait Recheck {
    fn policy(&self) -> PublisherPolicy;

    fn recheck(
        &self,
        staging: &Path,
        handoff: &Handoff,
        verifier: &dyn PublisherVerifier,
    ) -> Result<Box<dyn StagedInstaller>, Refusal>;
}

impl Recheck for Updater {
    fn policy(&self) -> PublisherPolicy {
        *Updater::policy(self)
    }

    fn recheck(
        &self,
        staging: &Path,
        handoff: &Handoff,
        verifier: &dyn PublisherVerifier,
    ) -> Result<Box<dyn StagedInstaller>, Refusal> {
        let running = ReleaseTag::this_build().ok_or(Refusal::UnsupportedTrustPath(
            "no running version was compiled into the launcher",
        ))?;
        let channel = match handoff.channel {
            HandoffChannel::Stable => Channel::Stable,
            HandoffChannel::Nightly => Channel::Nightly,
        };
        let request = CheckRequest {
            running: &running,
            channel,
            native_nightly: handoff.native_nightly,
            cohort: handoff.cohort.as_deref(),
        };
        Ok(Box::new(self.recheck(&request, staging, verifier)?))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppExit {
    Exited,
    /// The process id is gone or now belongs to another program.
    NotRunning,
    StillRunning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallerExit {
    Code(i64),
    /// The installer exited, and nothing is known of the processes it started.
    UntrackedCode(i64),
    /// The installer exited, but its job could not be confirmed empty.
    TreeUnconfirmed(i64),
    /// Still running at the deadline. The launcher does not terminate it.
    TimedOut,
}

/// Operating-system mechanisms implemented on Windows by `sys::WindowsPlatform`.
pub trait Platform {
    /// Waits for `pid` while it is the app at `app_exe`. Never terminates it.
    fn wait_for_app_exit(&self, pid: u32, app_exe: &Path, timeout: Duration)
    -> io::Result<AppExit>;
    /// Image paths of other processes running from inside `dir`.
    fn processes_inside(&self, dir: &Path) -> io::Result<Vec<PathBuf>>;
    /// Whether the app at `app_exe` runs. A proxy of it is not the app.
    fn app_runs(&self, app_exe: &Path) -> io::Result<bool>;
    /// Ends this user's MCP proxies of `app_exe`, which their clients hold open,
    /// and waits for that, at most `timeout` for all of them. Does nothing while
    /// the app itself runs.
    fn end_proxies(&self, app_exe: &Path, timeout: Duration);
    /// Whether another handle prevents opening `path` exclusively.
    fn is_locked(&self, path: &Path) -> io::Result<bool>;
    /// Checks a valid Authenticode signature from exactly `publisher`.
    fn verify_publisher(&self, path: &Path, publisher: &str) -> Result<(), String>;
    /// Which installation `install_dir` is, for the setup that replaces it.
    fn scope(&self, install_dir: &Path) -> Result<Scope, Blocked>;
    fn run_installer(
        &self,
        installer: &Path,
        args: &[String; 4],
        install_dir: &Path,
        timeouts: Timeouts,
    ) -> io::Result<InstallerExit>;
    fn launch_app(&self, app_exe: &Path, background: bool) -> io::Result<()>;
    /// Shows `text` in a window of the launcher until the user closes it.
    fn notify(&self, text: &str);
    fn sleep(&self, duration: Duration);
}

/// Same rule as `requirePublisher` in scripts/release/assert-windows-publisher.mjs:
/// one exact common name, not a distinguished name.
fn valid_publisher_pin(pin: &str) -> bool {
    !pin.is_empty() && pin.trim() == pin && !pin.chars().any(char::is_control) && !pin.contains('=')
}

/// The launcher's [`PublisherVerifier`]: Authenticode against the pinned
/// common name. Any other policy is refused.
pub struct AuthenticodeVerifier<'a> {
    pub platform: &'a dyn Platform,
}

impl PublisherVerifier for AuthenticodeVerifier<'_> {
    fn verify(
        &self,
        artifact: &Path,
        _scratch: &Path,
        policy: &PublisherPolicy,
    ) -> Result<String, String> {
        match policy {
            PublisherPolicy::WindowsAuthenticode { publisher }
                if valid_publisher_pin(publisher) =>
            {
                self.platform.verify_publisher(artifact, publisher)?;
                Ok((*publisher).to_owned())
            }
            PublisherPolicy::WindowsAuthenticode { .. } => {
                Err("the compiled Windows publisher pin is malformed".into())
            }
            _ => Err("no Windows publisher is pinned for this build".into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum Outcome {
    /// The installer finished and the new version was started.
    Installed,
    /// The installer finished but asked for a restart; nothing was started.
    RebootRequired { code: i64 },
    /// Nothing was installed; the working version is intact. Try again later.
    Deferred {
        reason: String,
        /// Reported once for every outcome, by [`Outcome::problem`].
        #[serde(skip)]
        problem: Problem,
        relaunched: bool,
    },
    /// The staged release was superseded or withdrawn meanwhile. Nothing was
    /// installed and nothing failed; the app offers what is current.
    Replaced { reason: String, relaunched: bool },
    /// The handoff or the staged package failed verification. Nothing was
    /// installed. `discarded` says the selector removed the staged files.
    Rejected {
        reason: String,
        discarded: bool,
        relaunched: bool,
    },
    /// The installer ran and failed.
    InstallerFailed { code: i64, relaunched: bool },
    /// The old installation cannot be started; the user may repair it manually.
    RecoveryRequired {
        code: Option<i64>,
        attempts: u8,
        reason: String,
        installer: Option<String>,
    },
    /// The installer did not exit in time and was left running.
    InstallerStillRunning,
    /// The new version installed but its executable failed verification or
    /// did not start.
    InstalledUnverified { reason: String },
    /// Another launcher or the selector holds the staging directory. No
    /// result file is written.
    Busy,
}

const SAFE: &str = "Your documents and settings are safe.";

impl Outcome {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Installed => 0,
            Self::Deferred { .. } => 10,
            Self::Rejected { .. } => 11,
            Self::InstallerFailed { .. } | Self::RecoveryRequired { .. } => 12,
            Self::RebootRequired { .. } => 13,
            Self::Replaced { .. } => 14,
            Self::Busy => 15,
            Self::InstallerStillRunning => 16,
            Self::InstalledUnverified { .. } => 17,
        }
    }

    /// What the launcher itself has to say when it leaves the app closed. An app
    /// that runs shows its own notice from the result file.
    fn closed_notice(&self) -> Option<String> {
        const FRESH: &str = "Download a fresh setup from https://evb-viewer.com/ and run it.";
        match self {
            Self::Installed | Self::Busy => None,
            Self::RecoveryRequired { installer, .. } => {
                let repair = installer.as_ref().map_or_else(
                    || FRESH.to_owned(),
                    |path| format!("Run this setup file again to repair the app:\n{path}"),
                );
                Some(format!(
                    "The update was interrupted. {SAFE} Wait until any running setup has finished.\n\n{repair}"
                ))
            }
            Self::InstallerStillRunning => Some(format!(
                "The setup of the update has not finished yet. {SAFE} Wait until it has finished, then open the app again."
            )),
            Self::RebootRequired { .. } => Some(format!(
                "The update is only complete after a restart. {SAFE} Restart the computer, then open the app again."
            )),
            Self::InstalledUnverified { .. } => Some(format!(
                "The update was installed, but the new version did not start. {SAFE} Open the app again.\n\nIf it does not open: {FRESH}"
            )),
            Self::InstallerFailed {
                code,
                relaunched: false,
            } if setup_problem(*code) == Problem::NeedsSignIn => Some(format!(
                "Windows could not identify or open your signed-in account. Sign out and sign in again. If this persists, contact your administrator. {SAFE}"
            )),
            Self::Deferred { relaunched, .. }
            | Self::Replaced { relaunched, .. }
            | Self::Rejected { relaunched, .. }
            | Self::InstallerFailed { relaunched, .. } => (!relaunched)
                .then(|| format!("The update was not installed. {SAFE} Open the app again.")),
        }
    }

    /// Why the version that was asked for is not in place and running.
    pub fn problem(&self) -> Option<Problem> {
        match self {
            Self::Installed => None,
            Self::Replaced { .. } => Some(Problem::Changed),
            Self::Deferred { problem, .. } => Some(*problem),
            Self::RebootRequired { .. } => Some(Problem::RestartComputer),
            Self::Rejected { .. } => Some(Problem::Unverified),
            Self::InstallerFailed { code, .. } => Some(setup_problem(*code)),
            Self::InstallerStillRunning | Self::Busy => Some(Problem::Busy),
            Self::RecoveryRequired { .. } | Self::InstalledUnverified { .. } => {
                Some(Problem::Other)
            }
        }
    }
}

/// Our setup ends with the system's error when it cannot get the rights of an
/// administrator (patches/app-builder-lib@*.patch), when the folder of the app is
/// in use, the disk is full or there is no signed-in user to notify (build/installer.nsh).
pub(crate) fn setup_problem(code: i64) -> Problem {
    const ERROR_SHARING_VIOLATION: i64 = 32;
    const ERROR_DISK_FULL: i64 = 112;
    const ERROR_CANCELLED: i64 = 1223;
    const ERROR_NOT_LOGGED_ON: i64 = 1245;
    const ERROR_ACCESS_DISABLED_BY_POLICY: i64 = 1260;
    match code {
        ERROR_SHARING_VIOLATION => Problem::StillRunning,
        ERROR_DISK_FULL => Problem::NoSpace,
        ERROR_CANCELLED => Problem::NotAuthorized,
        ERROR_NOT_LOGGED_ON => Problem::NeedsSignIn,
        ERROR_ACCESS_DISABLED_BY_POLICY => Problem::NeedsAdministrator,
        _ => Problem::Other,
    }
}

/// What is known of the files of the app that runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Installation {
    /// Setup can still have to clear up behind it, which is no concern of the user.
    Whole,
    /// A setup is at work, so the answer can change.
    AtWork,
    /// For certain, and why.
    Incomplete(String),
    /// Nobody can say, and why.
    Unknown(String),
}

#[cfg(windows)]
pub(crate) fn free_space(dir: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let dir: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let (mut free, null) = (0, std::ptr::null_mut());
    // SAFETY: a NUL-terminated name and a writable number. What is not asked for is null.
    if unsafe { GetDiskFreeSpaceExW(dir.as_ptr(), &mut free, null, null) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

/// The length of the token that ties a repair to the record of its setup.
#[cfg(any(windows, test))]
const REPAIR_TOKEN: usize = 16;

/// What setup writes for the next sign-in, if it fits: Windows ignores 260 characters or
/// more. The other command of a repair is as long as this one (`build/installer.nsh`).
#[cfg(any(windows, test))]
fn repair_command(setup: &Path) -> Option<String> {
    let command = format!(
        "\"{}\" --evb-repair={} --updated /S /currentuser",
        setup.display(),
        "0".repeat(REPAIR_TOKEN)
    );
    (command.encode_utf16().count() < 260).then_some(command)
}

/// The program that an entry for the next sign-in starts, as setup writes it.
#[cfg(any(windows, test))]
fn entry_program(command: &str) -> Option<&Path> {
    let (program, _) = command.strip_prefix('"')?.split_once('"')?;
    (!program.is_empty()).then(|| Path::new(program))
}

/// Whom an installation is for. The setup asks for an administrator only for
/// [`Scope::AllUsers`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    ThisUser,
    AllUsers,
}

impl Scope {
    pub fn argument(self) -> &'static str {
        match self {
            Self::ThisUser => "/currentuser",
            Self::AllUsers => "/allusers",
        }
    }
}

/// The scope of `install_dir` from the folders that the setup has recorded for
/// this user and for all users. Both can be there, each with a copy of its own.
pub fn installed_scope(
    install_dir: &Path,
    this_user: io::Result<Option<String>>,
    all_users: io::Result<Option<String>>,
) -> Result<Scope, Blocked> {
    let unknown = |detail: String| Blocked::new(Problem::ByHand, detail);
    let ours = fs::canonicalize(install_dir)
        .map_err(|error| unknown(format!("installation directory: {error}")))?;
    // The launcher asks this too, but only once the app is closed.
    install_target(&ours).map_err(&unknown)?;
    // This app runs from its folder, so a folder that cannot be opened is another one.
    let is_ours = |recorded: io::Result<Option<String>>| {
        recorded
            .map(|dir| dir.is_some_and(|dir| fs::canonicalize(dir).is_ok_and(|dir| dir == ours)))
            .map_err(|error| unknown(format!("reading where the app is installed: {error}")))
    };
    match (is_ours(this_user)?, is_ours(all_users)?) {
        (true, false) => Ok(Scope::ThisUser),
        (false, true) => Ok(Scope::AllUsers),
        (true, true) => Err(unknown(
            "the same folder is recorded for this user and for all users".to_owned(),
        )),
        (false, false) => Err(unknown("no setup has recorded this folder".to_owned())),
    }
}

/// Arguments for the electron-builder NSIS template. `--updated` selects the
/// upgrade path, whose running-app check waits instead of prompting; without a
/// scope the setup takes the installation for all users if there is one, even
/// if `/D=` names another; `/S` is silent; `/D=` must come last and unquoted.
/// `--force-run` is left out: the launcher starts the app itself once it knows
/// how the installer ended.
pub fn nsis_arguments(install_dir: &str, scope: Scope) -> [String; 4] {
    [
        "--updated".to_owned(),
        scope.argument().to_owned(),
        "/S".to_owned(),
        format!("/D={install_dir}"),
    ]
}

/// A path as setup, Windows and people get it. A canonical path starts with
/// `\\?\`, which is only good for comparing: Windows never starts such a program
/// from its RunOnce key, where setup writes how it was started. A path that needs
/// that form, because it is a device or longer than Windows takes without it, is
/// refused, and so is one that names something else without it, such as a name
/// that ends with a dot. So the path must exist.
pub fn plain_path(path: &Path) -> Result<PathBuf, String> {
    let plain = plain_form(path)?;
    if plain != path {
        let named = |path: &Path| {
            fs::canonicalize(path).map_err(|error| format!("{}: {error}", path.display()))
        };
        if named(&plain)? != named(path)? {
            return Err(format!(
                "{} is another path in its plain form",
                path.display()
            ));
        }
    }
    Ok(plain)
}

/// The text of a [`plain_path`], also of one that does not exist yet.
pub fn plain_form(path: &Path) -> Result<PathBuf, String> {
    const MAX_PATH: usize = 260;
    let text = path.to_str().ok_or("the path is not valid Unicode")?;
    let text = match text.strip_prefix(r"\\?\") {
        None => text.to_owned(),
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None if rest.as_bytes().get(1) == Some(&b':') => rest.to_owned(),
            None => return Err(format!("{text} is no ordinary path")),
        },
    };
    // Windows counts the terminating zero too.
    if text.encode_utf16().count() >= MAX_PATH {
        return Err(format!("the path is too long: {text}"));
    }
    Ok(text.into())
}

/// The folder of the app as setup gets it.
fn install_target(canonical: &Path) -> Result<String, String> {
    plain_path(canonical)?;
    installer_directory(canonical)
}

/// The form of a canonical path NSIS accepts for `/D=`: a [`plain_form`] on a
/// local drive.
pub fn installer_directory(canonical: &Path) -> Result<String, String> {
    let plain = plain_form(canonical)?;
    let text = plain.to_str().ok_or("the path is not valid Unicode")?;
    if text.starts_with(r"\\") {
        return Err("installation directory is not on a local drive".to_owned());
    }
    if text.ends_with(':') || text.ends_with('\\') || text.ends_with('.') || text.ends_with(' ') {
        return Err("installation directory cannot be represented safely by NSIS".to_owned());
    }
    if text.contains('"') {
        return Err("installation directory contains a quote".to_owned());
    }
    Ok(text.to_owned())
}

/// Return the process image if it belongs to the canonical installation.
/// QueryFullProcessImageNameW can retain 8.3 names from the launch path.
/// Resolve those before both the directory check and the app-name check,
/// without opening every unrelated executable in the process snapshot.
pub fn installation_image(image: PathBuf, dir: &str) -> Option<PathBuf> {
    fn normalize(path: &str) -> String {
        let path = path.strip_prefix(r"\\?\").unwrap_or(path);
        path.replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    }
    let image = if image.to_str()?.contains('~') {
        fs::canonicalize(&image).unwrap_or(image)
    } else {
        image
    };
    let child = normalize(image.to_str()?);
    let dir = normalize(dir);
    (!dir.is_empty()
        && child.len() > dir.len()
        && child.starts_with(&dir)
        && child.as_bytes()[dir.len()] == b'\\')
        .then_some(image)
}

#[derive(Serialize)]
struct ResultRecord<'a> {
    finished_at_unix: u64,
    /// The version that was to be installed. Missing only if the handoff could
    /// not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<Problem>,
    #[serde(flatten)]
    outcome: &'a Outcome,
}

/// Runs one handoff from `staging_dir`, the directory the launcher runs from.
/// Writes `result.json` there unless another launcher owns the directory.
pub fn run_handoff(
    staging_dir: &Path,
    platform: &dyn Platform,
    selector: &dyn Recheck,
    timeouts: Timeouts,
) -> Outcome {
    let rejected = |reason: String| Outcome::Rejected {
        reason,
        discarded: false,
        relaunched: false,
    };
    // The app has closed for this update, and nobody can say which one it was.
    let lost = |reason: String| {
        platform.notify(&not_started());
        rejected(reason)
    };
    let staging = match fs::canonicalize(staging_dir) {
        Ok(path) => path,
        Err(error) => return lost(format!("staging directory: {error}")),
    };
    // One launcher per staging directory for the whole handoff, so a second
    // one cannot run the same installer again after the first finished.
    let lock = match OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(staging.join(LOCK_FILE))
    {
        Ok(file) => file,
        Err(error) => return lost(format!("launcher lock: {error}")),
    };
    let lock = match crate::StageLock::try_lock(lock) {
        Ok(lock) => lock,
        Err(fs::TryLockError::WouldBlock) => return Outcome::Busy,
        Err(fs::TryLockError::Error(error)) => return lost(format!("launcher lock: {error}")),
    };
    let launcher = Launcher {
        staging,
        platform,
        selector,
        timeouts,
    };
    let mut launch = None;
    let handoff = launcher.read_handoff();
    let version = handoff.as_ref().ok().map(|handoff| &*handoff.version);
    let mut outcome = match &handoff {
        Ok(handoff) => launcher.install(handoff, &mut launch),
        Err(reason) => rejected(reason.clone()),
    };
    if outcome != Outcome::Busy {
        launcher.report(version, &outcome);
    }
    // Startup probes handoff.lock before reading result.json. In particular
    // the old app would immediately exit if we launched it under this lock.
    drop(lock);
    let background = handoff.as_ref().is_ok_and(|h| h.automatic == Some(true));
    if let Some((path, _read_guard)) = launch
        && let Err(error) = platform.launch_app(&path, background)
    {
        outcome.launch_failed(format!("starting the app: {error}"));
        launcher.report(version, &outcome);
    }
    let Ok(handoff) = &handoff else {
        platform.notify(&not_started());
        return outcome;
    };
    if let Some(notice) = outcome.closed_notice()
        && !matches!(
            platform.app_runs(&handoff.install_dir.join(APP_EXECUTABLE)),
            Ok(true)
        )
    {
        platform.notify(&notice);
    }
    outcome
}

/// The launcher cannot tell which app closed for it, so it starts none.
fn not_started() -> String {
    format!(
        "The update did not start. {SAFE} Open {} again.",
        crate::Identity::THIS_BUILD.product_name()
    )
}

impl Outcome {
    fn launch_failed(&mut self, reason: String) {
        match self {
            Self::Installed => *self = Self::InstalledUnverified { reason },
            Self::Deferred { relaunched, .. }
            | Self::Replaced { relaunched, .. }
            | Self::Rejected { relaunched, .. }
            | Self::InstallerFailed { relaunched, .. } => *relaunched = false,
            _ => {}
        }
    }
}

// Only a regular image can be launched. Keep this handle open through
// CreateProcess so verification and execution refer to the same bytes.
fn open_image(path: &Path) -> io::Result<File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("expected a regular executable"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
        options.share_mode(FILE_SHARE_READ);
    }
    options.open(path)
}

fn fingerprint(mut file: &File) -> io::Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut bytes = [0; 65536];
    loop {
        let count = file.read(&mut bytes)?;
        if count == 0 {
            return Ok(hash.finalize().into());
        }
        hash.update(&bytes[..count]);
    }
}

fn image_missing(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

/// Whether another program holds the file open.
fn in_use(error: &io::Error) -> bool {
    #[cfg(windows)]
    return sys::sharing_violation(error);
    #[cfg(not(windows))]
    {
        let _ = error;
        false
    }
}

/// The files of the installation with their sizes. Setup writes its uninstaller
/// anew, and the app does not need it to run.
fn files(dir: &Path) -> io::Result<Vec<(PathBuf, u64)>> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let metadata = entry.metadata()?;
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if !entry
                .file_name()
                .to_string_lossy()
                .to_lowercase()
                .starts_with("uninstall")
            {
                found.push((entry.path(), metadata.len()));
            }
        }
    }
    Ok(found)
}

/// Whether every file that was in the installation before setup is still there.
fn still_whole(dir: &Path, before: &[(PathBuf, u64)]) -> bool {
    files(dir).is_ok_and(|now| before.iter().all(|file| now.contains(file)))
}

struct Launcher<'a> {
    staging: PathBuf,
    platform: &'a dyn Platform,
    selector: &'a dyn Recheck,
    timeouts: Timeouts,
}

impl Launcher<'_> {
    fn report(&self, version: Option<&str>, outcome: &Outcome) {
        let record = ResultRecord {
            finished_at_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            version,
            problem: outcome.problem(),
            outcome,
        };
        // A reporting error cannot undo an install. Never truncate an
        // existing link or a file belonging to another process.
        let temp = self.staging.join("result.tmp");
        let _ = fs::remove_file(&temp);
        let _ = File::create_new(&temp).and_then(|mut file| {
            serde_json::to_writer(&mut file, &record)?;
            crate::sync_file(&file)?;
            drop(file);
            fs::rename(temp, self.staging.join(RESULT_FILE))
        });
    }

    fn read_handoff(&self) -> Result<Handoff, String> {
        let path = self.staging.join(HANDOFF_FILE);
        let file = File::open(&path).map_err(|e| format!("handoff: {e}"))?;
        // Consume the request under the launcher lock. Only a new app-side
        // preservation and commit may authorize another installation.
        fs::remove_file(path).map_err(|e| format!("consuming handoff: {e}"))?;
        let mut bytes = Vec::new();
        file.take(MAX_HANDOFF_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("handoff: {e}"))?;
        if bytes.len() as u64 > MAX_HANDOFF_BYTES {
            return Err("handoff is too large".to_owned());
        }
        let handoff: Handoff =
            serde_json::from_slice(&bytes).map_err(|e| format!("handoff: {e}"))?;
        if handoff.schema != HANDOFF_SCHEMA {
            return Err(format!(
                "handoff schema {} is not supported",
                handoff.schema
            ));
        }
        if handoff.app_pid == 0 {
            return Err("invalid app process id".to_owned());
        }
        if !handoff.install_dir.is_absolute() {
            return Err("installation directory is not absolute".to_owned());
        }
        Ok(handoff)
    }

    fn install(&self, handoff: &Handoff, launch: &mut Option<(PathBuf, File)>) -> Outcome {
        let refuse = |reason| Outcome::Rejected {
            reason,
            discarded: false,
            relaunched: false,
        };
        let install_dir = match fs::canonicalize(&handoff.install_dir) {
            Ok(path) => path,
            Err(error) => return refuse(format!("installation directory: {error}")),
        };
        if self.staging.starts_with(&install_dir) || install_dir.starts_with(&self.staging) {
            return refuse("staging and installation directories overlap".to_owned());
        }
        let nsis_dir = match install_target(&install_dir) {
            Ok(dir) => dir,
            Err(reason) => return refuse(reason),
        };
        // A stale staged launcher must not apply its older version floor or
        // publisher policy to an installation that has since been updated.
        let app_exe = install_dir.join(APP_EXECUTABLE);
        let mut original = match self.original_image(&install_dir) {
            Err(error) if in_use(&error) => None,
            Ok(digest) => Some(digest),
            Err(error) => return refuse(format!("checking the installation: {error}")),
        };
        // Ownership: the installation is ours to replace only after the app
        // that asked for the update has exited on its own.
        match self
            .platform
            .wait_for_app_exit(handoff.app_pid, &app_exe, self.timeouts.app_exit)
        {
            Ok(AppExit::Exited | AppExit::NotRunning) => {}
            Ok(AppExit::StillRunning) => {
                return Outcome::Deferred {
                    reason: "the app did not exit".to_owned(),
                    problem: Problem::StillRunning,
                    relaunched: false,
                };
            }
            Err(error) => {
                return Outcome::Deferred {
                    reason: format!("waiting for the app: {error}"),
                    problem: Problem::Other,
                    relaunched: false,
                };
            }
        }
        // Another program held the app or its launcher. It gets the same time as
        // one that holds any other file.
        let deadline = Instant::now() + self.timeouts.residual;
        while original.is_none() {
            match self.original_image(&install_dir) {
                Ok(digest) => original = Some(digest),
                Err(error) if !in_use(&error) => {
                    return refuse(format!("checking the installation: {error}"));
                }
                Err(_) if Instant::now() >= deadline => break,
                Err(_) => self.platform.sleep(self.timeouts.poll),
            }
        }
        let mut outcome = match original {
            Some(original) => self.apply(handoff, &install_dir, &nsis_dir, original),
            None => Outcome::Deferred {
                reason: "the installation is still in use".to_owned(),
                problem: Problem::StillRunning,
                relaunched: true,
            },
        };
        let installed = outcome == Outcome::Installed;
        if installed
            || matches!(
                outcome,
                Outcome::Deferred {
                    relaunched: true,
                    ..
                } | Outcome::Replaced {
                    relaunched: true,
                    ..
                } | Outcome::Rejected {
                    relaunched: true,
                    ..
                } | Outcome::InstallerFailed {
                    relaunched: true,
                    ..
                }
            )
        {
            // Nothing was replaced if the app could never be compared.
            let ready = match original {
                Some(original) => self.prepare_launch(&app_exe, original, installed),
                None => open_image(&app_exe)
                    .and_then(|file| fingerprint(&file))
                    .map_err(|error| error.to_string())
                    .and_then(|found| self.prepare_launch(&app_exe, found, false)),
            };
            match ready {
                // Setup took the folder, so only a very long name can fail here.
                Ok(file) => *launch = Some((plain_path(&app_exe).unwrap_or(app_exe), file)),
                Err(reason) => outcome.launch_failed(reason),
            }
        }
        outcome
    }

    fn original_image(&self, dir: &Path) -> io::Result<[u8; 32]> {
        if fingerprint(&open_image(&dir.join(LAUNCHER_EXECUTABLE))?)?
            != fingerprint(&open_image(&self.staging.join(LAUNCHER_EXECUTABLE))?)?
        {
            return Err(io::Error::other(
                "the staged launcher is not the installed version",
            ));
        }
        fingerprint(&open_image(&dir.join(APP_EXECUTABLE))?)
    }

    fn prepare_launch(
        &self,
        app: &Path,
        original: [u8; 32],
        installed: bool,
    ) -> Result<File, String> {
        if self.platform.app_runs(app).map_err(|e| e.to_string())? {
            return Err("the app is already running".to_owned());
        }
        let file = open_image(app).map_err(|e| e.to_string())?;
        let unchanged = fingerprint(&file).map_err(|e| e.to_string())? == original;
        if installed && unchanged {
            return Err("the installer exited successfully but left the old executable".to_owned());
        }
        if !installed && !unchanged {
            return Err("the old executable has been replaced".to_owned());
        }
        let policy = self.selector.policy();
        if policy != PublisherPolicy::WindowsUnenrolled {
            AuthenticodeVerifier {
                platform: self.platform,
            }
            .verify(app, &self.staging, &policy)?;
        }
        Ok(file)
    }

    fn apply(
        &self,
        handoff: &Handoff,
        install_dir: &Path,
        nsis_dir: &str,
        original: [u8; 32],
    ) -> Outcome {
        let reject = |reason| Outcome::Rejected {
            reason,
            discarded: false,
            relaunched: true,
        };
        let verifier = AuthenticodeVerifier {
            platform: self.platform,
        };
        let stage = match self.selector.recheck(&self.staging, handoff, &verifier) {
            Ok(stage) => stage,
            Err(Refusal::Busy) => return Outcome::Busy,
            Err(refusal) if refusal.replaced() => {
                return Outcome::Replaced {
                    reason: refusal.to_string(),
                    relaunched: true,
                };
            }
            Err(refusal) => {
                return match refusal.disposition() {
                    Disposition::Retry => Outcome::Deferred {
                        reason: refusal.to_string(),
                        problem: Problem::from(&refusal),
                        relaunched: true,
                    },
                    Disposition::Discarded => Outcome::Rejected {
                        reason: refusal.to_string(),
                        discarded: true,
                        relaunched: true,
                    },
                    Disposition::Unsupported => reject(refusal.to_string()),
                };
            }
        };
        let installer = stage.installer();
        if installer.parent() != Some(self.staging.as_path()) {
            return reject("the staged installer is outside the staging directory".to_owned());
        }
        if stage.version() != handoff.version {
            return reject(format!("{} is staged instead", stage.version()));
        }
        let program = match plain_path(installer) {
            Ok(program) => program,
            Err(reason) => {
                return Outcome::Deferred {
                    reason: format!("the staged installer cannot be started: {reason}"),
                    problem: Problem::ByHand,
                    relaunched: true,
                };
            }
        };
        if let Err(blocked) = self.wait_for_quiet_installation(install_dir) {
            return Outcome::Deferred {
                reason: blocked.detail,
                problem: blocked.problem,
                relaunched: true,
            };
        }

        // Eligibility checks and shutdown can take minutes. A concurrent
        // upgrade invalidates the version we just used for the selection.
        if self.original_image(install_dir).ok() != Some(original) {
            return Outcome::Rejected {
                reason: "installation changed during handoff".to_owned(),
                discarded: false,
                relaunched: false,
            };
        }
        let scope = match self.platform.scope(install_dir) {
            Ok(Scope::AllUsers) if handoff.automatic.is_some() => {
                return Outcome::Deferred {
                    reason: "setup would ask for an administrator".into(),
                    problem: Problem::NeedsAdministrator,
                    relaunched: true,
                };
            }
            Ok(scope) => scope,
            Err(blocked) => {
                return Outcome::Deferred {
                    reason: blocked.detail,
                    problem: blocked.problem,
                    relaunched: true,
                };
            }
        };
        let installer = installer.to_owned();
        let digest = stage.sha256_hex();
        let args = nsis_arguments(nsis_dir, scope);
        let before = files(install_dir);
        let exit = self
            .platform
            .run_installer(&program, &args, install_dir, self.timeouts);
        let recovery = |code, attempts, reason: String, trusted: bool| Outcome::RecoveryRequired {
            code,
            attempts,
            reason,
            installer: trusted.then(|| program.display().to_string()),
        };
        let app = install_dir.join(APP_EXECUTABLE);
        let code = match exit {
            Ok(InstallerExit::Code(0) | InstallerExit::UntrackedCode(0)) => {
                return if image_missing(&app) {
                    recovery(
                        Some(0),
                        1,
                        "setup succeeded but the app executable is missing".into(),
                        true,
                    )
                } else {
                    Outcome::Installed
                };
            }
            Ok(
                InstallerExit::Code(code @ (3010 | 1641))
                | InstallerExit::UntrackedCode(code @ (3010 | 1641)),
            ) => {
                return Outcome::RebootRequired { code };
            }
            Ok(
                InstallerExit::Code(code)
                | InstallerExit::UntrackedCode(code)
                | InstallerExit::TreeUnconfirmed(code),
            ) => code,
            Ok(InstallerExit::TimedOut) => {
                return if fs::symlink_metadata(&app).is_ok() {
                    Outcome::InstallerStillRunning
                } else {
                    recovery(None, 1, "setup exit could not be confirmed".into(), true)
                };
            }
            Err(error) => {
                return Outcome::Deferred {
                    reason: format!("starting the installer: {error}"),
                    problem: Problem::Other,
                    relaunched: true,
                };
            }
        };
        if fs::symlink_metadata(&app).is_ok() {
            // Setup or a child of it may still replace files unless setup refused
            // before recovery for lack of rights or a signed-in user.
            let unconfirmed = match exit {
                Ok(InstallerExit::TreeUnconfirmed(_)) => true,
                Ok(InstallerExit::UntrackedCode(code)) => !matches!(
                    setup_problem(code),
                    Problem::NotAuthorized | Problem::NeedsAdministrator | Problem::NeedsSignIn
                ),
                _ => false,
            };
            if unconfirmed {
                return Outcome::InstallerStillRunning;
            }
            let replaced = open_image(&app)
                .and_then(|file| fingerprint(&file))
                .is_ok_and(|found| found != original);
            if replaced || !before.is_ok_and(|before| still_whole(install_dir, &before)) {
                return recovery(
                    Some(code),
                    1,
                    "setup failed and left the app incomplete".into(),
                    true,
                );
            }
            return Outcome::InstallerFailed {
                code,
                relaunched: true,
            };
        }
        if !matches!(exit, Ok(InstallerExit::Code(_))) || !self.retry_ready(install_dir) {
            return recovery(
                Some(code),
                1,
                "installation or installer tree could not be confirmed safe to retry".into(),
                true,
            );
        }
        // The first verification held a read lock on the staged bytes. Release
        // it only to acquire the selector's complete verification again.
        drop(stage);
        let stage = match self.selector.recheck(&self.staging, handoff, &verifier) {
            Ok(stage) => stage,
            Err(refusal) => {
                return recovery(Some(code), 1, format!("setup recheck: {refusal}"), false);
            }
        };
        if stage.installer() != installer
            || stage.version() != handoff.version
            || stage.sha256_hex() != digest
        {
            return recovery(Some(code), 1, "staged setup changed".into(), false);
        }
        if !self.retry_ready(install_dir) {
            return recovery(
                Some(code),
                1,
                "installation changed before retry".into(),
                true,
            );
        }
        // Exactly one retry; the freshly verified stage stays locked through it.
        match self
            .platform
            .run_installer(&program, &args, install_dir, self.timeouts)
        {
            Ok(InstallerExit::Code(0) | InstallerExit::UntrackedCode(0)) => {
                if image_missing(&app) {
                    recovery(
                        Some(0),
                        2,
                        "setup retry succeeded but the app executable is missing".into(),
                        true,
                    )
                } else {
                    Outcome::Installed
                }
            }
            Ok(
                InstallerExit::Code(code @ (3010 | 1641))
                | InstallerExit::UntrackedCode(code @ (3010 | 1641)),
            ) => Outcome::RebootRequired { code },
            Ok(
                InstallerExit::Code(code)
                | InstallerExit::UntrackedCode(code)
                | InstallerExit::TreeUnconfirmed(code),
            ) => recovery(Some(code), 2, "setup retry failed".into(), true),
            Ok(InstallerExit::TimedOut) => recovery(
                None,
                2,
                "setup retry exit could not be confirmed".into(),
                true,
            ),
            Err(error) => recovery(
                Some(code),
                2,
                format!("starting setup retry: {error}"),
                true,
            ),
        }
    }

    fn retry_ready(&self, dir: &Path) -> bool {
        let app = dir.join(APP_EXECUTABLE);
        image_missing(&app)
            && fs::canonicalize(dir).is_ok_and(|canonical| canonical == dir)
            && self
                .platform
                .processes_inside(dir)
                .is_ok_and(|running| running.is_empty())
            && self.locked_file(dir).is_ok_and(|locked| locked.is_none())
            && image_missing(&app)
    }

    fn only_proxies(&self, running: &[PathBuf], app: &Path) -> bool {
        !running.is_empty()
            && running.iter().all(|image| {
                image
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(APP_EXECUTABLE))
            })
            && self.platform.app_runs(app).is_ok_and(|app_runs| !app_runs)
    }

    fn wait_for_quiet_installation(&self, dir: &Path) -> Result<(), Blocked> {
        let deadline = Instant::now() + self.timeouts.residual;
        let app = dir.join(APP_EXECUTABLE);
        loop {
            // Again each time, because a client can start its proxy anew.
            self.platform
                .end_proxies(&app, deadline.saturating_duration_since(Instant::now()));
            let running = self
                .platform
                .processes_inside(dir)
                .map_err(|e| format!("listing processes: {e}"))?;
            // A client that starts its proxy at once leaves no quiet moment. Setup ends
            // that proxy and moves the folder in the same breath.
            if self.only_proxies(&running, &app) {
                return Ok(());
            }
            let reason = if let Some(image) = running.first() {
                format!(
                    "{} is still running from the installation",
                    image.file_name().unwrap_or_default().to_string_lossy()
                )
            } else if let Some(path) = self
                .locked_file(dir)
                .map_err(|e| format!("checking installation locks: {e}"))?
            {
                // A client can start its proxy after `processes_inside` took its
                // snapshot and before `locked_file` probes the folder.
                let running = self
                    .platform
                    .processes_inside(dir)
                    .map_err(|e| format!("listing processes: {e}"))?;
                if self.only_proxies(&running, &app) {
                    return Ok(());
                }
                format!(
                    "{} is still in use",
                    path.file_name().unwrap_or_default().to_string_lossy()
                )
            } else {
                return Ok(());
            };
            if Instant::now() >= deadline {
                return Err(Blocked::new(Problem::StillRunning, reason));
            }
            self.platform.sleep(self.timeouts.poll);
        }
    }

    // A process outside the tree can hold a DLL, worker or resource open.
    // Never follow junctions into data outside the installation.
    fn locked_file(&self, dir: &Path) -> io::Result<Option<PathBuf>> {
        let mut pending = vec![dir.to_owned()];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(directory)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    if entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        return Err(io::Error::other("unexpected reparse point in installation"));
                    }
                }
                if kind.is_dir() {
                    pending.push(entry.path());
                } else if !kind.is_file() || self.platform.is_locked(&entry.path())? {
                    return Ok(Some(entry.path()));
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{entry_program, repair_command};

    #[test]
    fn an_entry_names_its_program_in_quotes() {
        let setup = r"C:\Some folder\setup.exe";
        assert_eq!(
            entry_program(&format!(r#""{setup}" --updated "/D=C:\App""#)),
            Some(Path::new(setup))
        );
        for unknown in ["", "setup.exe /S", r#""setup.exe"#, r#""" /S"#] {
            assert_eq!(entry_program(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn a_repair_needs_a_command_that_windows_starts() {
        let setup = |length: usize| format!(r"C:\{}", "ж".repeat(length - 3));
        let longest = setup(201);
        let command = repair_command(Path::new(&longest)).unwrap();
        assert_eq!(command.encode_utf16().count(), 259);
        assert_eq!(entry_program(&command), Some(Path::new(&longest)));
        assert_eq!(repair_command(Path::new(&setup(202))), None);
    }
}
