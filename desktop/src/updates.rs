//! Process-wide update admission (D12, D18, sections 3.6, 10.3 and 13).
//! Run jobs away from the UI. Serialize their completions, quit decisions
//! and mutation admission through the same owner. A worker can prepare a
//! cancellable handoff. Only the owner can authorize the worker to commit it.

use std::fs::{File, TryLockError};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use evb_updater::health::{
    CandidateStatus, HealthError, HealthStore, INSTALL_HANDOFF_GRACE_MS, LaunchReport,
    LegacyStartup, StartTicket,
};
use evb_updater::linux::Reply;
use evb_updater::successor::Native;
use evb_updater::{
    Blocked, Candidate, Channel, CheckRequest, Disposition, Identity, Problem, PublisherPolicy,
    PublisherVerifier, Refusal, ReleaseTag, STAGE_LOCK_FILE, Selection, StageLock, Updater,
    VerifiedStage,
};

#[cfg(target_os = "linux")]
#[path = "updates/linux.rs"]
mod linux;
#[cfg(target_os = "macos")]
#[path = "updates/macos.rs"]
mod macos;
#[cfg(any(windows, target_os = "macos", test))]
#[path = "updates/successor.rs"]
mod successor;
#[cfg(any(windows, test))]
#[path = "updates/windows.rs"]
mod windows;

/// EVB Viewer Next writes this into its profile just before it starts EVB
/// Viewer and quits. EVB Viewer then waits a little for that profile.
pub const HANDOVER_FILE: &str = "handover.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Disabled {
    DevelopmentIdentity,
    UnrecognizedPackaging,
    Store,
    NoReleaseVersion,
    Health(String),
    Unsupported(Refusal),
    Handoff(String),
}

fn admit(pin: Option<&str>, version: Option<ReleaseTag>) -> Result<ReleaseTag, Disabled> {
    match pin {
        None | Some("") => Err(Disabled::DevelopmentIdentity),
        Some("store") => Err(Disabled::Store),
        Some("direct" | "stable") => version.ok_or(Disabled::NoReleaseVersion),
        Some(_) => Err(Disabled::UnrecognizedPackaging),
    }
}

fn compiled_admission() -> Result<ReleaseTag, Disabled> {
    let version = ReleaseTag::this_build().filter(|v| v.version() == crate::version::APP_VERSION);
    admit(option_env!("EVB_APP_DISTRIBUTION"), version)
}

pub struct Settings {
    /// Supplied by the single-instance profile owner.
    pub profile_dir: PathBuf,
    pub channel: Channel,
    pub cohort: Option<String>,
    pub notices: Notices,
}

/// Shown on Linux while no app runs, in the language of the user.
#[derive(Clone, Default)]
pub struct Notices {
    /// The system does not finish an installation.
    pub still_installing: String,
    /// It left a package that is not complete, or an app that does not start.
    pub incomplete: String,
}

#[derive(Debug, PartialEq)]
pub struct StartupReport {
    pub legacy: Option<LegacyStartup>,
    pub candidate: CandidateStatus,
    pub previous_handoff: Option<PreviousHandoff>,
    /// For the log: what became of a marker older than this version.
    pub outdated_marker: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum PreviousHandoff {
    Finalizing,
    /// Looking at it failed, which can pass. Until then it counts as open.
    Unsettled(String),
    Windows {
        outcome: String,
        /// `None` if the version that was asked for is installed.
        problem: Option<Problem>,
        relaunched: Option<bool>,
        raw: String,
    },
    #[cfg(target_os = "macos")]
    Mac(evb_updater::macos::Outcome),
    Linux(Reply),
    /// The disk image for an administrator, or the user's own copy, did not open
    /// after the quit.
    NotOpened(Problem, String),
}

/// What the Windows launcher calls an installation that it could not finish.
const GAVE_UP: &str = "recovery-required";

impl PreviousHandoff {
    /// Asked again in this session, and nothing may be staged or discarded.
    fn is_open(&self) -> bool {
        matches!(self, Self::Finalizing | Self::Unsettled(_))
    }

    /// The version that runs is not all there, or its launcher gave up on it. That
    /// it runs is then no proof of an update.
    pub fn unfinished(&self) -> bool {
        matches!(self, Self::Windows { outcome, problem: Some(_), .. } if outcome == GAVE_UP)
    }

    /// Says nothing about the version that was to be installed, so its request is
    /// not counted against it.
    fn withdraws(&self) -> bool {
        match self {
            Self::Linux(reply) => *reply != Reply::Installed,
            _ => {
                self.unfinished()
                    || self.problem().is_some_and(|problem| {
                        problem.keeps_download()
                            || matches!(problem, Problem::Changed | Problem::Incomplete)
                    })
            }
        }
    }

    /// Why the version that was asked for is not in place.
    pub fn problem(&self) -> Option<Problem> {
        match self {
            Self::Finalizing | Self::Unsettled(_) => None,
            Self::Windows { problem, .. } => *problem,
            #[cfg(target_os = "macos")]
            Self::Mac(outcome) => outcome.problem(),
            Self::Linux(Reply::Refused { problem, .. }) => Some(*problem),
            Self::Linux(_) => None,
            Self::NotOpened(problem, _) => Some(*problem),
        }
    }
}

pub enum Launch {
    Run(Box<Updates>),
    /// Exit before showing UI or counting an old-version startup.
    YieldToInstaller,
    /// The same, but say so: Linux still replaces the package, perhaps long after
    /// the app closed for it.
    StillInstalling,
}

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    Disabled(Disabled),
    Idle,
    Checking,
    /// With what would keep this installation from taking the update.
    Available(Box<Candidate>, Option<Blocked>),
    Downloading {
        tag: ReleaseTag,
        percent: u8,
    },
    Ready(ReleaseTag),
    Preserving(ReleaseTag),
    Held {
        tag: ReleaseTag,
        reason: &'static str,
    },
    Rechecking(ReleaseTag),
    Exiting(ReleaseTag),
    Suppressed(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Stale,
    UpToDate(Option<ReleaseTag>),
    NoFeed(ReleaseTag),
    Available,
    Ready,
    Suppressed,
    Refused(Refusal),
    /// The marker or handoff failed for no reason the user could act on.
    InstallFailed(String),
    /// An EVB Viewer that runs is in the way of the move to it.
    Occupied,
    /// A move to EVB Viewer that was cut cannot be settled. The reason names what
    /// is damaged and where another version is kept.
    Unsettled(String),
    /// The new version is not installed for a reason that can be told. The
    /// download stays ready if it is still good.
    InstallBlocked(Problem, String),
    /// The installer has been released. Exit now.
    Exit,
    /// A copy of EVB Viewer that a move took out of its place is here. Until the
    /// user has moved or deleted it, there is no other move.
    CopyKept(PathBuf),
}

/// A dropped preparation must never install, including after a late completion.
type Release = Box<dyn FnOnce() -> Result<(), Blocked> + Send>;

/// Can be repeated until it settles: [`PreviousHandoff::Finalizing`] and errors
/// mean that the replaced version is still kept.
pub type Confirmation = Box<dyn Fn() -> Result<Option<PreviousHandoff>, String> + Send>;

/// Looks again at a handoff that a setup keeps open. `None` as long as it does.
pub type Look = Box<dyn Fn() -> Result<Option<Settled>, String> + Send>;

/// What the last update left. The start or [`Updates::settle_handoff`] applies it,
/// and only then is a result that is `told` once given up.
#[derive(Debug, PartialEq)]
pub struct Settled {
    receipt: Option<Receipt>,
    told: bool,
}

impl Settled {
    fn kept(previous: PreviousHandoff, attempted: Option<ReleaseTag>) -> Self {
        Self {
            receipt: Some((previous, attempted)),
            told: false,
        }
    }
}

/// One attempt to install, as its worker sees it. Cancel and the first step that
/// cannot be taken back exclude each other: whichever comes first wins. Most
/// installers have no such step before [`Release`], which the worker calls after approval.
#[derive(Clone)]
struct Attempt {
    ticket: PreservationTicket,
    gate: Arc<Gate>,
}

#[derive(Default)]
struct Gate {
    state: Mutex<Passage>,
    /// Cancel has just appeared or gone.
    changed: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Passage {
    #[default]
    Open,
    Passed,
    Cancelled,
}

impl Gate {
    fn state(&self) -> Passage {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn turn(&self, from: Passage, to: Passage) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let turned = *state == from;
        if turned {
            *state = to;
        }
        turned
    }

    fn tell(&self) {
        if let Some(changed) = self.changed.get() {
            changed();
        }
    }
}

impl Attempt {
    fn cancelled(&self) -> bool {
        !self.ticket.live() || self.gate.state() == Passage::Cancelled
    }

    /// Asked before a step that cannot be taken back. After `true` there is no
    /// Cancel, after `false` the step must not happen.
    fn proceed(&self) -> bool {
        if !self.ticket.live() {
            return false;
        }
        if self.gate.turn(Passage::Open, Passage::Passed) {
            self.gate.tell();
        }
        self.gate.state() == Passage::Passed
    }

    /// That step came to nothing, and what follows can be cancelled again.
    fn reopen(&self) {
        if self.gate.turn(Passage::Passed, Passage::Open) {
            self.gate.tell();
        }
    }
}

/// What an earlier handoff came to, and the version it was to install. That is
/// `None` where nobody can tell.
type Receipt = (PreviousHandoff, Option<ReleaseTag>);

trait Installer: Send + Sync {
    fn unattended(&self) -> bool {
        cfg!(target_os = "macos")
    }
    fn dir(&self) -> &Path;
    fn verifier(&self) -> &dyn PublisherVerifier;
    /// What will keep this installation from becoming `tag`, as far as that is
    /// certain before the download.
    fn obstacle(&self, _tag: &ReleaseTag) -> Option<Blocked> {
        None
    }
    /// The same for the copy that this user has alone, where no administrator is
    /// needed. `None` if this is it or the system has none.
    fn for_this_user(&self) -> Option<Arc<dyn Installer>> {
        None
    }
    /// The folder of the app for everyone, where an administrator would have to
    /// put the new version by hand. `None` where the system has another way.
    fn folder(&self) -> Option<PathBuf> {
        None
    }
    /// The same installation through an administrator, who does it by hand.
    /// `None` where that is not offered.
    fn with_administrator(&self) -> Option<Arc<dyn Installer>> {
        None
    }
    /// Whether the own copy is there, whatever its version is.
    fn has_own_copy(&self) -> bool {
        false
    }
    /// That copy, if it is there and newer than this app.
    fn newer_copy(&self) -> Option<Native> {
        None
    }
    /// Whether that copy was opened before and has not been usable since. It is
    /// not opened unasked then, and it can still be a good one.
    fn did_not_start(&self, _copy: &Path) -> bool {
        false
    }
    fn running(&self) -> bool;
    /// Whether this app may not start yet, however long that takes.
    fn still_installing(&self) -> bool {
        false
    }
    /// An app that an earlier installation took out of its place and could not
    /// put back. The next installation waits until the user has taken it.
    fn kept(&self) -> Result<Option<PathBuf>, String> {
        Ok(None)
    }
    /// Settles an earlier handoff, but never counts this start as successful.
    fn recover(&self, running: &ReleaseTag) -> Result<Option<Receipt>, String>;
    /// Whether a setup that this app did not start is at work on it. Nothing is
    /// staged or handed over beside it.
    fn setup_runs(&self) -> bool {
        false
    }
    /// Whether an open handoff ends without a usable page. Then nothing is
    /// confirmed, and only [`Updates::look_again`] reads it after the start.
    fn ends_by_itself(&self) -> bool {
        false
    }
    /// [`Self::recover`] for a system whose result stays until it is applied.
    fn read(&self, running: &ReleaseTag) -> Result<Settled, String> {
        Ok(Settled {
            receipt: self.recover(running)?,
            told: false,
        })
    }
    /// What the last [`Self::read`] found has been applied.
    fn acknowledge(&self) -> Result<(), String> {
        Ok(())
    }
    /// Reports that this version is usable, which can take seconds.
    fn confirm(&self, _running: &ReleaseTag) -> Result<Option<PreviousHandoff>, String> {
        Ok(None)
    }
    /// The part of [`Self::confirm`] that an app can still do while it quits:
    /// it leaves the word, and an installer that waits or the next start acts on it.
    fn report(&self, _running: &ReleaseTag) -> Result<(), String> {
        Ok(())
    }
    fn prepare(
        &self,
        stage: VerifiedStage,
        request: CheckRequest<'_>,
        policy: &PublisherPolicy,
        attempt: &Attempt,
    ) -> Result<Release, Blocked>;
    /// An installed successor no older than `tag`, so no download is needed.
    fn ready_made(&self, _: &ReleaseTag) -> Option<Native> {
        None
    }
    /// Starts such an app and waits until it really runs.
    fn start(&self, _: &Path, _: &ReleaseTag, _: &Attempt) -> Result<Release, Blocked> {
        Err("this app only starts itself".into())
    }
    /// Whether another app has to quit first.
    fn occupied(&self) -> Result<bool, String> {
        Ok(false)
    }
}

#[derive(Clone)]
struct Engine {
    updater: Arc<Updater>,
    installer: Arc<dyn Installer>,
    running: ReleaseTag,
    channel: Channel,
    native_nightly: Option<bool>,
    cohort: Option<String>,
    /// Where the silence of this app's own feed is noted. Another app's has none.
    silence: Option<Arc<HealthStore>>,
    /// The way of the updates that this one brings.
    way: Way,
}

impl Engine {
    fn request(&self) -> CheckRequest<'_> {
        CheckRequest {
            running: &self.running,
            channel: self.channel,
            native_nightly: self.native_nightly,
            cohort: self.cohort.as_deref(),
        }
    }

    /// The personal copy has the same bundle ID on Stable and native Nightly.
    /// Apply the running app's policy both at discovery and at restart.
    fn newer_copy(&self) -> Option<Native> {
        let copy = self.installer.newer_copy()?;
        self.request()
            .accepts(copy.version.as_ref()?)
            .then_some(copy)
    }

    fn ready_made(&self, tag: &ReleaseTag) -> Option<Native> {
        self.newer_copy()
            .filter(|copy| copy.version.as_ref().is_some_and(|version| version >= tag))
            .or_else(|| self.installer.ready_made(tag))
    }

    /// Asks the feed. Every good answer of the own one ends its silence.
    fn ask(&self) -> Result<Selection, Refusal> {
        let selection = self.updater.check(&self.request())?;
        if let Some(store) = &self.silence
            && let Err(error) = store.feed_answered()
        {
            log::warn!("{error}");
        }
        Ok(selection)
    }

    /// The offer comes with what is in its way, so that nobody downloads or
    /// quits for nothing.
    fn checked(&self, selection: Selection) -> Done {
        let obstacle = match &selection {
            Selection::Available(candidate) => self.installer.obstacle(&candidate.tag),
            _ => None,
        };
        let way = match (&selection, &obstacle) {
            (Selection::Available(candidate), Some(blocked))
                if blocked.problem == Problem::NeedsAdministrator =>
            {
                self.installer
                    .for_this_user()
                    .filter(|own| own.obstacle(&candidate.tag).is_none())
                    .and_then(|_| self.administrator())
                    .map(|administrator| Way::Offered { administrator })
            }
            _ => None,
        };
        let way = way.unwrap_or_else(|| self.way.clone());
        Done::Checked(Box::new(selection), obstacle, way)
    }

    fn offer_again(&self) -> Done {
        self.ask().map_or_else(Done::Kept, |s| self.checked(s))
    }

    fn administrator(&self) -> Option<Administrator> {
        if self.installer.with_administrator().is_some() {
            return Some(Administrator::Guided {
                first: is_administrator(),
            });
        }
        self.installer.folder().map(Administrator::InFolder)
    }
}

/// Nothing may be staged over an earlier handoff that is still open.
fn settled(previous: Result<Option<PreviousHandoff>, String>) -> Result<(), Refusal> {
    match previous.map_err(Refusal::Storage)? {
        Some(PreviousHandoff::Finalizing) => Err(Refusal::Busy),
        Some(PreviousHandoff::Unsettled(error)) => Err(Refusal::Storage(error)),
        _ => Ok(()),
    }
}

/// How the offered version gets to this user.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Way {
    /// The app replaces itself.
    #[default]
    Itself,
    /// It may not. The user can choose the way for them alone, or the one that
    /// an administrator has.
    Offered { administrator: Administrator },
    /// Into the copy that this user has alone.
    ForMe,
    /// An administrator installs the disk image that this app opens.
    Administrator,
    /// The own copy is the newer version, so it only has to be opened.
    /// The flag preserves a ForMe installer across the new offer.
    NewerCopy(bool),
    /// The same, but the last start of the copy in this folder was not confirmed.
    /// The user can open it again or install a version by hand.
    CopyDidNotStart { folder: PathBuf, for_me: bool },
}

/// What an administrator can do for the app for everyone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Administrator {
    /// [`Way::Administrator`].
    Guided {
        /// The user is one, so this way comes first.
        first: bool,
    },
    /// The app is not where its disk image would put it, so they have to put the
    /// new version into this folder without the help of the app.
    InFolder(PathBuf),
}

fn is_administrator() -> bool {
    #[cfg(target_os = "macos")]
    {
        evb_updater::macos::is_administrator()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Whether the move to EVB Viewer comes next, given the `newest` release of this
/// app, and then the cohort to ask with.
fn move_from(newest: &Selection, passed_over: &[String]) -> Option<Option<String>> {
    match newest {
        Selection::UpToDate { cohort, .. } => Some(cohort.clone()),
        Selection::Available(candidate) => passed_over
            .iter()
            .any(|version| version == candidate.tag.version())
            .then(|| candidate.cohort.clone()),
        Selection::NoFeed { .. } => None,
    }
}

/// Each new attempt invalidates all prior tickets and completions, even
/// when retrying the very same release.
#[derive(Clone)]
pub struct PreservationTicket {
    live: Weak<()>,
    /// For automatic restarts, whether to reopen in the background.
    pub automatic: Option<bool>,
}

impl PreservationTicket {
    pub fn live(&self) -> bool {
        self.live.strong_count() != 0
    }
}

pub enum InstallStep {
    Stale,
    Held,
    Recheck(Job),
}

/// The worker retains the helper and stage. Dropping this request declines it.
pub struct Decision {
    attempt: Attempt,
    commit: std::sync::mpsc::Sender<()>,
}

impl Decision {
    fn approve(self) {
        if self.attempt.proceed() {
            let _ = self.commit.send(());
        }
    }
}

type Ask = Box<dyn FnOnce(Decision) + Send>;

pub struct Job {
    attempt: Weak<()>,
    /// Alive until this job has given up everything it holds in staging.
    staging: Option<Arc<()>>,
    gate: Option<Arc<Gate>>,
    work: Box<dyn FnOnce(Ask) -> Result<Done, Refusal> + Send>,
}

pub struct Completion {
    attempt: Weak<()>,
    result: Result<Done, Refusal>,
}

pub struct Progress {
    attempt: Weak<()>,
    percent: u8,
}

enum Done {
    /// See [`Event::Unsettled`].
    Unsettled(String),
    /// With what is in the way, and how this offer gets to the user.
    Checked(Box<Selection>, Option<Blocked>, Way),
    /// This user has a newer copy already.
    NewerCopy(ReleaseTag, Way),
    /// See [`Event::CopyKept`].
    CopyKept(PathBuf),
    Retry(Box<Candidate>, Refusal),
    Staged(Box<Candidate>),
    /// The recheck could not finish. The downloaded update is still good.
    Kept(Refusal),
    Blocked(Blocked),
    Settled(Event),
    Occupied,
    Cancelled,
}

impl Job {
    /// Calls `changed` each time [`Updates::can_cancel`] may
    /// answer otherwise than before.
    pub fn when_cancel_changes(&self, changed: impl Fn() + Send + Sync + 'static) {
        if let Some(gate) = &self.gate {
            let _ = gate.changed.set(Box::new(changed));
        }
    }

    pub fn run_with(self, ask: impl FnOnce(Decision) + Send + 'static) -> Completion {
        let live = || self.attempt.strong_count() != 0;
        let mut result = if live() {
            (self.work)(Box::new(ask))
        } else {
            Ok(Done::Cancelled)
        };
        if !live() {
            result = Ok(Done::Cancelled);
        }
        drop(self.staging);
        Completion {
            attempt: self.attempt,
            result,
        }
    }
}

struct Health {
    store: Arc<HealthStore>,
    ticket: StartTicket,
    report: StartupReport,
}

/// Resolves on the foreground owner's settlement, never just the worker's return.
pub struct Settlement(pub futures::channel::oneshot::Receiver<bool>);

impl Settlement {
    /// Only confirmed acceptance changes the restart answers. A lost owner or
    /// a deadline leaves evidence for next-start recovery.
    pub async fn wait(self, deadline: impl Future<Output = ()> + Unpin) -> Option<bool> {
        use futures::future::{Either, select};
        match select(self.0, deadline).await {
            Either::Left((answer, _)) => answer.ok(),
            Either::Right(_) => None,
        }
    }
}

pub struct Updates {
    leaving: bool,
    settlement: Option<futures::channel::oneshot::Sender<bool>>,
    health: Option<Health>,
    engine: Option<Engine>,
    /// Only in EVB Viewer Next: the releases of EVB Viewer that end it.
    successor: Option<Engine>,
    /// The version that the reader does not want to be asked about again.
    skipped: Option<String>,
    /// Holds the previous version until this one is usable. It does not depend
    /// on `engine`: a start without updates has to be confirmed too.
    unconfirmed: Option<(Arc<dyn Installer>, ReleaseTag)>,
    /// A page was drawn, so a check may confirm this start as well.
    usable: bool,
    state: State,
    way: Way,
    attempt: Arc<()>,
    /// Tracks a download or recheck until it can no longer hold the staging
    /// lock. Cancelling closes its connections, but the worker ends later.
    staging: Weak<()>,
    /// Of the running or last attempt to install.
    gate: Arc<Gate>,
}

impl Updates {
    /// The only production constructor. The release, distribution, endpoints
    /// and trust policy are all build inputs. Call once before the first window.
    pub fn start(settings: Settings) -> Launch {
        let profile = settings.profile_dir.clone();
        let notices = settings.notices.clone();
        let mut launch = Self::assemble(
            compiled_admission(),
            settings,
            Updater::for_this_build,
            || platform_installer(profile.clone(), notices),
        );
        // On Linux the package manager replaces Next.
        if let Launch::Run(updates) = &mut launch
            && Identity::THIS_BUILD == Identity::Next
            && !cfg!(target_os = "linux")
        {
            updates.follow(
                Updater::for_successor(),
                successor_installer(profile.clone()),
            );
        }
        if let Launch::Run(updates) = &launch
            && Identity::THIS_BUILD == Identity::Stable
            && let Some(caches) = user_caches()
        {
            let settled = updates.startup_report().is_some_and(|report| {
                !report
                    .legacy
                    .as_ref()
                    .is_some_and(|legacy| legacy.installation_applied)
            });
            let _ = crate::worker::builder("evb-old-updater").spawn(move || {
                #[cfg(windows)]
                let keeps_setup = evb_updater::windows::setup_unfinished();
                #[cfg(not(windows))]
                let keeps_setup = false;
                #[cfg(target_os = "macos")]
                let shipit_running =
                    || evb_updater::macos::shipit_install_running(Identity::Stable.bundle_id());
                #[cfg(not(target_os = "macos"))]
                let shipit_running = || Ok(false);
                remove_electron_updater(&caches, &profile, settled, keeps_setup, shipit_running);
            });
        }
        launch
    }

    /// Once this app is up to date, offers the app that replaces it.
    fn follow(
        &mut self,
        updater: Result<Updater, Refusal>,
        installer: Result<Arc<dyn Installer>, String>,
    ) {
        if self.engine.is_none() {
            return;
        }
        match (updater, installer) {
            (Ok(updater), Ok(installer)) => {
                self.successor = Some(Engine {
                    updater: Arc::new(updater),
                    installer,
                    running: evb_updater::successor::before_any(),
                    channel: Channel::Stable,
                    native_nightly: None,
                    cohort: None,
                    silence: None,
                    way: Way::Itself,
                });
            }
            (Err(error), _) => log::warn!("the move to EVB Viewer is unavailable: {error}"),
            (_, Err(error)) => log::warn!("the move to EVB Viewer is unavailable: {error}"),
        }
    }

    /// The engine that offers and installs `tag`. Both share one cohort.
    fn engine_for(&self, tag: &ReleaseTag) -> Option<Engine> {
        let own = self.engine.as_ref()?;
        let engine = if own.request().accepts(tag) {
            own.clone()
        } else {
            self.successor()
                .filter(|other| tag.channel() == other.channel)?
        };
        Some(match self.way {
            Way::ForMe | Way::NewerCopy(true) | Way::CopyDidNotStart { for_me: true, .. } => {
                Engine {
                    way: Way::ForMe,
                    installer: engine.installer.for_this_user()?,
                    ..engine
                }
            }
            Way::Administrator => Engine {
                way: Way::Administrator,
                installer: engine.installer.with_administrator()?,
                updater: Arc::new(engine.updater.for_disk_image()),
                ..engine
            },
            Way::Itself | Way::Offered { .. } | Way::NewerCopy(_) | Way::CopyDidNotStart { .. } => {
                engine
            }
        })
    }

    /// Call before [`Self::check`].
    pub fn set_native_nightly(&mut self, choice: Option<bool>) {
        if let Some(engine) = &mut self.engine {
            engine.native_nightly = choice;
        }
    }

    pub fn set_skipped(&mut self, version: Option<String>) {
        self.skipped = version;
    }

    /// The versions of this app that must not keep the reader from a newer one or
    /// from the move to EVB Viewer: the skipped one, and one that is held back
    /// because it did not start.
    fn passed_over(&self) -> Vec<String> {
        let held_back = self.engine.as_ref().zip(self.health.as_ref());
        // If this cannot be read, the offer of that version says so.
        let held_back = held_back.and_then(|(engine, health)| {
            let running = engine.running.version();
            health.store.suppressed_version(running).ok().flatten()
        });
        self.skipped.iter().cloned().chain(held_back).collect()
    }

    fn successor(&self) -> Option<Engine> {
        Some(Engine {
            cohort: self.engine.as_ref()?.cohort.clone(),
            ..self.successor.clone()?
        })
    }

    fn assemble(
        admission: Result<ReleaseTag, Disabled>,
        settings: Settings,
        updater: impl FnOnce() -> Result<Updater, Refusal>,
        installer: impl FnOnce() -> Result<Arc<dyn Installer>, String>,
    ) -> Launch {
        let disabled = |reason, unconfirmed| {
            Launch::Run(Box::new(Self {
                health: None,
                engine: None,
                successor: None,
                skipped: None,
                unconfirmed,
                usable: false,
                state: State::Disabled(reason),
                way: Way::Itself,
                attempt: Arc::new(()),
                staging: Weak::new(),
                gate: Arc::default(),
                leaving: false,
                settlement: None,
            }))
        };
        let running = match admission {
            Ok(running) => running,
            Err(reason) => return disabled(reason, None),
        };
        let store = Arc::new(HealthStore::new(settings.profile_dir));
        let installer = installer();
        if installer.as_ref().is_ok_and(|i| i.still_installing()) {
            return Launch::StillInstalling;
        }
        if store
            .pending_install_handoff(running.version(), INSTALL_HANDOFF_GRACE_MS, || {
                installer.as_ref().is_ok_and(|i| i.running())
            })
            .is_some()
        {
            return Launch::YieldToInstaller;
        }
        // Let the macOS helper resolve any interrupted exchange before
        // allowing the selector to discard or stage another update.
        let recovery = installer.and_then(|i| {
            let Settled { receipt, told } = i.read(&running)?;
            let (previous, attempted) = receipt.unzip();
            Ok((i, previous, attempted.flatten(), told))
        });
        let unconfirmed = match &recovery {
            Ok((installer, Some(previous), ..)) if previous.is_open() => {
                Some((installer.clone(), running.clone()))
            }
            _ => None,
        };
        // None of this says anything about the version that was to be installed.
        let withdrawn = match &recovery {
            Ok((_, Some(previous), ..)) => previous.withdraws(),
            _ => false,
        };
        // Another version can have been asked for since.
        if withdrawn
            && let Ok((_, _, Some(attempted), _)) = &recovery
            && let Err(error) = store.withdraw_install(attempted.version())
        {
            return disabled(Disabled::Health(error.to_string()), unconfirmed);
        }
        let mut outdated_marker = None;
        if let Ok((installer, ..)) = &recovery
            && let Some(_locks) = handoff_locks(installer.dir())
        {
            outdated_marker = match store.remove_outdated(running.version()) {
                Ok(marker) => marker.map(|marker| {
                    format!(
                        "removed an outdated update marker: requested {}, startup attempt {}",
                        marker.pending_version, marker.startup_attempts
                    )
                }),
                // It is ignored below and can be removed at the next start.
                Err(error) => Some(error.to_string()),
            };
        }
        let startup = match store.record_startup(running.version()) {
            Ok(startup) => startup,
            Err(error) => return disabled(Disabled::Health(error.to_string()), unconfirmed),
        };
        let mut previous_handoff = None;
        let handoff = recovery.map(|(installer, previous, _, told)| {
            if told && let Err(error) = installer.acknowledge() {
                log::warn!("the last update will be reported again: {error}");
            }
            let applied = startup
                .legacy
                .as_ref()
                .is_some_and(|l| l.installation_applied)
                || previous == Some(PreviousHandoff::Linux(Reply::Installed))
                || matches!(
                    &previous,
                    Some(PreviousHandoff::Windows { problem: None, .. })
                );
            if applied && !(previous.as_ref()).is_some_and(|it| it.is_open() || it.unfinished()) {
                let _ = Updater::discard(installer.dir());
            }
            previous_handoff = previous;
            installer
        });
        let (engine, state) = match (updater(), handoff) {
            (Err(reason), _) => (None, State::Disabled(Disabled::Unsupported(reason))),
            (_, Err(error)) => (None, State::Disabled(Disabled::Handoff(error))),
            (Ok(updater), Ok(installer)) => (
                Some(Engine {
                    updater: Arc::new(updater),
                    installer,
                    running,
                    channel: settings.channel,
                    native_nightly: None,
                    cohort: settings.cohort,
                    silence: Some(store.clone()),
                    way: Way::Itself,
                }),
                State::Idle,
            ),
        };
        let report = StartupReport {
            legacy: startup.legacy,
            candidate: startup.candidate,
            previous_handoff,
            outdated_marker,
        };
        Launch::Run(Box::new(Self {
            health: Some(Health {
                store,
                ticket: startup.ticket,
                report,
            }),
            engine,
            successor: None,
            skipped: None,
            unconfirmed,
            usable: false,
            state,
            way: Way::Itself,
            attempt: Arc::new(()),
            staging: Weak::new(),
            gate: Arc::default(),
            leaving: false,
            settlement: None,
        }))
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn startup_report(&self) -> Option<&StartupReport> {
        self.health.as_ref().map(|h| &h.report)
    }

    /// The same once it can be told: nothing is certain about the last update, nor
    /// about a start that failed, before the setup beside this app has ended.
    pub fn told_report(&self) -> Option<&StartupReport> {
        self.startup_report()
            .filter(|_| self.look_again().is_none())
    }

    /// Why the offer leads to the download page instead of to a download.
    pub fn obstacle(&self) -> Option<&Blocked> {
        match &self.state {
            State::Available(_, obstacle) => obstacle.as_ref(),
            _ => None,
        }
    }

    /// The first check does not wait then, because that copy can be newer.
    pub fn has_own_copy(&self) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|engine| engine.installer.has_own_copy())
    }

    pub fn unattended(&self) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|engine| engine.installer.unattended())
    }

    pub fn way(&self) -> &Way {
        &self.way
    }

    /// Where the offered release can be downloaded by hand.
    pub fn release_page(&self) -> Option<String> {
        let tag = match &self.state {
            State::Available(offer, _) => &offer.tag,
            State::Ready(tag) | State::Held { tag, .. } => tag,
            _ => return None,
        };
        let github_tag = tag.github_tag(self.engine.as_ref()?.channel);
        Some(format!(
            "https://github.com/evb0110/evb-viewer/releases/tag/{github_tag}"
        ))
    }

    /// Persist the latest rollout cohort with the user's track preference.
    pub fn cohort(&self) -> Option<&str> {
        self.engine.as_ref()?.cohort.as_deref()
    }

    pub fn accepts_mutations(&self) -> bool {
        !matches!(
            self.state,
            State::Preserving(_) | State::Rechecking(_) | State::Exiting(_)
        )
    }

    /// A cancelled download or recheck may still have the staging lock until
    /// its worker returns. Do not offer a new check during that interval.
    pub fn stopping(&self) -> bool {
        matches!(self.state, State::Idle) && self.staging.strong_count() > 0
    }

    /// Makes every earlier job stale and closes its connections, so that a
    /// server which has stopped sending cannot keep it alive.
    fn new_attempt(&mut self) -> Weak<()> {
        self.attempt = Arc::new(());
        for engine in self.engine.iter_mut().chain(&mut self.successor) {
            let fresh = Arc::new(engine.updater.reconnected());
            std::mem::replace(&mut engine.updater, fresh).close();
        }
        Arc::downgrade(&self.attempt)
    }

    fn enter_staging(&mut self) -> Option<Arc<()>> {
        let staging = Arc::new(());
        self.staging = Arc::downgrade(&staging);
        Some(staging)
    }

    pub fn check(&mut self) -> Option<Job> {
        if let State::Ready(tag) = &self.state {
            let tag = tag.clone();
            let attempt = self.new_attempt();
            let engine = self.engine.clone()?;
            return Some(Job {
                attempt,
                staging: None,
                gate: None,
                work: Box::new(move |_| {
                    Ok(match engine.ask() {
                        Ok(selection) if !selection.selects(&tag) => engine.checked(selection),
                        _ => Done::Cancelled,
                    })
                }),
            });
        }
        if self.stopping()
            || !matches!(
                self.state,
                State::Idle | State::Available(..) | State::Suppressed(_)
            )
        {
            return None;
        }
        let open = (self.startup_report()?.previous_handoff.as_ref())
            .is_some_and(PreviousHandoff::is_open);
        let waits = self.look_again().is_some();
        let usable = self.usable;
        let attempt = self.new_attempt();
        let engine = self.engine.clone()?;
        let successor = self.successor();
        let passed_over = self.passed_over();
        let store = self.health.as_ref()?.store.clone();
        self.state = State::Checking;
        self.way = Way::Itself;
        Some(Job {
            attempt: attempt.clone(),
            staging: None,
            gate: None,
            work: Box::new(move |_| {
                // A power cut can have ended the move halfway. Until the EVB
                // Viewer it left is settled there is nothing to offer.
                let unsettled = successor.as_ref().and_then(|successor| {
                    let damaged = |error| {
                        log::warn!("cannot settle the last move to EVB Viewer: {error}");
                        Some(Ok(Done::Unsettled(error)))
                    };
                    match successor.installer.recover(&successor.running) {
                        Ok(None) => {}
                        Ok(_) => {
                            log::info!("the last move to EVB Viewer is not finished yet");
                            return Some(Err(Refusal::Busy));
                        }
                        Err(error) => return damaged(error),
                    }
                    match successor.installer.kept() {
                        Ok(copy) => copy.map(|copy| Ok(Done::CopyKept(copy))),
                        Err(error) => damaged(error),
                    }
                });
                // Its result has one reader, see [`Updates::look_again`].
                if waits {
                    return Err(Refusal::Busy);
                }
                if open && !engine.installer.ends_by_itself() {
                    let previous = if usable {
                        engine.installer.confirm(&engine.running)
                    } else {
                        let receipt = engine.installer.recover(&engine.running);
                        receipt.map(|receipt| receipt.map(|(previous, _)| previous))
                    };
                    settled(previous)?;
                }
                let copy = engine.newer_copy();
                let copy = copy.and_then(|copy| Some((copy.version?, copy.app)));
                let stopped =
                    (copy.as_ref()).is_some_and(|(_, app)| engine.installer.did_not_start(app));
                let local = copy.and_then(|(tag, app)| {
                    let way = if stopped {
                        Way::CopyDidNotStart {
                            folder: app.parent()?.to_owned(),
                            for_me: false,
                        }
                    } else if !passed_over.iter().any(|v| v == tag.version()) {
                        Way::NewerCopy(false)
                    } else {
                        return None;
                    };
                    Some((tag, way))
                });
                // A Nightly subscriber may already have a newer release on either feed.
                if let Some((tag, Way::NewerCopy(_))) = &local
                    && engine.native_nightly != Some(true)
                {
                    return Ok(Done::NewerCopy(tag.clone(), Way::NewerCopy(false)));
                }
                let instead = |selection: Result<&Selection, &Refusal>| {
                    let (tag, way) = local.as_ref()?;
                    match selection {
                        Ok(Selection::Available(newest)) if newest.tag > *tag => None,
                        Err(refusal) if Problem::from(refusal) != Problem::Network => None,
                        _ => Some(Done::NewerCopy(tag.clone(), way.clone())),
                    }
                };
                let selection = engine.ask();
                let moves =
                    (selection.as_ref().ok()).and_then(|newest| move_from(newest, &passed_over));
                // Only a newer Next goes first. It can bring the repair.
                if (moves.is_some() || !matches!(selection, Ok(Selection::Available(_))))
                    && let Some(unsettled) = unsettled
                {
                    return unsettled;
                }
                if moves.is_none()
                    && let Some(copy) = instead(selection.as_ref())
                {
                    return Ok(copy);
                }
                let selection = match selection {
                    Ok(selection) => selection,
                    Err(error @ Refusal::RateLimited(_)) => return Err(error),
                    // The move does not wait for ever for an answer about Next.
                    Err(refusal) => {
                        let Some(successor) = successor else {
                            return Err(refusal);
                        };
                        let offer = successor.ask();
                        if offer.is_ok()
                            && attempt.strong_count() != 0
                            && let Err(error) = store.feed_did_not_answer()
                        {
                            log::warn!("{error}");
                        }
                        return match offer {
                            Ok(offer @ Selection::Available(_)) if store.feed_is_silent() => {
                                Ok(successor.checked(offer))
                            }
                            _ => Err(refusal),
                        };
                    }
                };
                if let Some(cohort) = moves
                    && let Some(mut successor) = successor
                {
                    successor.cohort = cohort;
                    match successor.ask() {
                        Ok(offer @ Selection::Available(_)) => return Ok(successor.checked(offer)),
                        Ok(_) => {}
                        Err(error @ Refusal::RateLimited(_)) => return Err(error),
                        Err(error) => log::info!("no answer about EVB Viewer: {error}"),
                    }
                }
                Ok(instead(Ok(&selection)).unwrap_or_else(|| engine.checked(selection)))
            }),
        })
    }

    /// Remove just the offer (before or after download). A later manual check may offer the same tag.
    pub fn dismiss_offer(&mut self) {
        if matches!(
            self.state,
            State::Available(..) | State::Ready(_) | State::Held { .. }
        ) {
            self.new_attempt();
            self.state = State::Idle;
        }
    }

    pub fn cancel_check(&mut self) -> bool {
        if !matches!(self.state, State::Checking | State::Downloading { .. }) {
            return false;
        }
        self.new_attempt();
        self.state = State::Idle;
        true
    }

    /// Downloads the offer for one of the two ways around the missing rights.
    pub fn download_by(
        &mut self,
        way: Way,
        report: impl FnMut(Progress) + Send + 'static,
    ) -> Option<Job> {
        let State::Available(_, obstacle) = &mut self.state else {
            return None;
        };
        let Way::Offered { administrator } = &self.way else {
            return None;
        };
        if way == Way::Administrator && matches!(administrator, Administrator::InFolder(_)) {
            return None;
        }
        *obstacle = None;
        self.way = way;
        self.download(report)
    }

    /// Download a checked offer, reusing any verified bytes for this release.
    pub fn download(&mut self, mut report: impl FnMut(Progress) + Send + 'static) -> Option<Job> {
        let State::Available(candidate, None) = &self.state else {
            return None;
        };
        let mut candidate = candidate.clone();
        let attempt = self.new_attempt();
        let engine = self.engine_for(&candidate.tag)?;
        let way = self.way.clone();
        let staging = self.enter_staging();
        self.state = State::Downloading {
            tag: candidate.tag.clone(),
            percent: 0,
        };
        Some(Job {
            attempt: attempt.clone(),
            staging,
            gate: None,
            work: Box::new(move |_| {
                // An earlier update of the own copy can have been interrupted,
                // and the running app has not looked there.
                if way == Way::ForMe {
                    let receipt = engine.installer.recover(&engine.running);
                    settled(receipt.map(|receipt| receipt.map(|(previous, _)| previous)))?;
                    if let Some(copy) = engine.installer.kept().map_err(Refusal::Storage)? {
                        return Ok(Done::CopyKept(copy));
                    }
                }
                let native = engine.ready_made(&candidate.tag);
                if native.is_none() && engine.installer.setup_runs() {
                    return Err(Refusal::Busy);
                }
                // An installed copy and the administrator's image must still
                // belong to the offered release, just like a staged installer.
                if native.is_some() || way == Way::Administrator {
                    match engine.ask() {
                        Ok(Selection::Available(image)) if image.tag == candidate.tag => {
                            *candidate = image;
                        }
                        Ok(selection) => return Ok(engine.checked(selection)),
                        Err(error) if error.disposition() == Disposition::Retry => {
                            return Ok(Done::Retry(candidate, error));
                        }
                        Err(error) => return Err(error),
                    }
                }
                if let Some(native) = native {
                    if let Some(newer) = native.version.filter(|v| v != &candidate.tag) {
                        return Ok(Done::NewerCopy(newer, Way::NewerCopy(way == Way::ForMe)));
                    }
                    return Ok(Done::Staged(candidate));
                }
                let staged = engine.updater.stage(
                    &engine.request(),
                    &candidate,
                    engine.installer.dir(),
                    engine.installer.verifier(),
                    |percent| {
                        if attempt.strong_count() == 0 {
                            return ControlFlow::Break(());
                        }
                        if let Some(percent) = percent {
                            report(Progress {
                                attempt: attempt.clone(),
                                percent,
                            });
                            if attempt.strong_count() == 0 {
                                return ControlFlow::Break(());
                            }
                        }
                        ControlFlow::Continue(())
                    },
                );
                let result = match staged.map(drop) {
                    Err(refusal) if refusal.replaced() => engine.ask(),
                    Ok(()) => return Ok(Done::Staged(candidate)),
                    Err(error) => Err(error),
                };
                match result {
                    _ if attempt.strong_count() == 0 => Ok(Done::Cancelled),
                    Ok(selection) => Ok(engine.checked(selection)),
                    Err(error) if error.disposition() == Disposition::Retry => {
                        Ok(Done::Retry(candidate, error))
                    }
                    Err(error) => Err(error),
                }
            }),
        })
    }

    pub fn advance(&mut self, progress: Progress) -> bool {
        if let State::Downloading { percent, .. } = &mut self.state
            && progress.attempt.ptr_eq(&Arc::downgrade(&self.attempt))
        {
            *percent = progress.percent;
            return true;
        }
        false
    }

    /// Called once when exit can no longer be refused. Cancel while that is
    /// still possible, otherwise let the existing owner settle the handoff.
    pub fn begin_shutdown(&mut self) -> Option<Settlement> {
        if std::mem::replace(&mut self.leaving, true)
            || self.cancel_install()
            || !matches!(self.state, State::Rechecking(_))
        {
            return None;
        }
        let (done, wait) = futures::channel::oneshot::channel();
        self.settlement = Some(done);
        Some(Settlement(wait))
    }

    pub fn leaving(&self) -> bool {
        self.leaving
    }

    pub fn authorize(&self, decision: Decision) {
        let attempt = &decision.attempt;
        if !self.leaving
            && matches!(self.state, State::Rechecking(_))
            && attempt.ticket.live.ptr_eq(&Arc::downgrade(&self.attempt))
            && Arc::ptr_eq(&attempt.gate, &self.gate)
        {
            decision.approve();
        }
    }

    pub fn finish(&mut self, completion: Completion) -> Event {
        if !completion.attempt.ptr_eq(&Arc::downgrade(&self.attempt)) {
            Event::Stale
        } else {
            let event = match self.apply(completion.result) {
                Ok(event) => event,
                Err(refusal) => {
                    self.state = if refusal.disposition() == Disposition::Unsupported {
                        self.engine = None;
                        State::Disabled(Disabled::Unsupported(refusal.clone()))
                    } else {
                        State::Idle
                    };
                    Event::Refused(refusal)
                }
            };
            if let Some(done) = self.settlement.take() {
                let _ = done.send(event == Event::Exit);
            }
            event
        }
    }

    fn apply(&mut self, result: Result<Done, Refusal>) -> Result<Event, Refusal> {
        let (Some(engine), Some(health)) = (&mut self.engine, &self.health) else {
            return Ok(Event::Stale);
        };
        match result? {
            Done::Cancelled => Ok(Event::Stale),
            Done::Unsettled(reason) => {
                self.state = State::Idle;
                Ok(Event::Unsettled(reason))
            }
            Done::CopyKept(copy) => {
                self.state = State::Idle;
                Ok(Event::CopyKept(copy))
            }
            Done::NewerCopy(tag, way) => {
                self.way = way;
                self.state = State::Ready(tag);
                Ok(Event::Ready)
            }
            Done::Checked(selection, obstacle, way) => {
                self.state = State::Idle;
                self.way = way;
                let candidate = match *selection {
                    Selection::UpToDate { latest, cohort } => {
                        engine.cohort = cohort;
                        return Ok(Event::UpToDate(latest));
                    }
                    Selection::NoFeed { tag, cohort } => {
                        engine.cohort = cohort;
                        return Ok(Event::NoFeed(tag));
                    }
                    Selection::Available(candidate) => candidate,
                };
                engine.cohort = candidate.cohort.clone();
                if let Some(version) = health
                    .store
                    .suppressed_version(engine.running.version())
                    .map_err(|e| Refusal::Storage(e.to_string()))?
                    && version == candidate.tag.version()
                {
                    Updater::discard(engine.installer.dir())?;
                    self.state = State::Suppressed(version);
                    return Ok(Event::Suppressed);
                }
                self.state = State::Available(Box::new(candidate), obstacle);
                Ok(Event::Available)
            }
            Done::Retry(candidate, refusal) => {
                self.state = State::Available(candidate, None);
                Ok(Event::Refused(refusal))
            }
            Done::Staged(candidate) => {
                engine.cohort = candidate.cohort;
                self.state = State::Ready(candidate.tag);
                Ok(Event::Ready)
            }
            Done::Kept(refusal) => {
                let State::Rechecking(tag) = &self.state else {
                    return Ok(Event::Stale);
                };
                self.state = State::Ready(tag.clone());
                Ok(Event::Refused(refusal))
            }
            Done::Occupied => {
                let State::Rechecking(tag) = &self.state else {
                    return Ok(Event::Stale);
                };
                self.state = State::Ready(tag.clone());
                Ok(Event::Occupied)
            }
            Done::Blocked(blocked) => {
                let State::Rechecking(tag) = &self.state else {
                    return Ok(Event::Stale);
                };
                self.state = if blocked.problem.keeps_download() {
                    State::Ready(tag.clone())
                } else {
                    State::Idle
                };
                Ok(not_installed(blocked))
            }
            Done::Settled(event) => {
                let State::Rechecking(tag) = &self.state else {
                    return Ok(Event::Stale);
                };
                self.state = if event == Event::Exit {
                    State::Exiting(tag.clone())
                } else {
                    State::Idle
                };
                Ok(event)
            }
        }
    }

    /// Stop new mutations and provider effects before taking any snapshots.
    pub fn begin_install(&mut self) -> Option<PreservationTicket> {
        if self.leaving {
            return None;
        }
        let (State::Ready(tag) | State::Held { tag, .. }) = &self.state else {
            return None;
        };
        self.state = State::Preserving(tag.clone());
        Some(PreservationTicket {
            live: self.new_attempt(),
            automatic: None,
        })
    }

    /// Whether an install that has begun can still be cancelled.
    pub fn can_cancel(&self) -> bool {
        match self.state {
            State::Preserving(_) | State::Held { .. } => true,
            State::Rechecking(_) => self.gate.state() == Passage::Open,
            _ => false,
        }
    }

    /// `false` leaves everything as it is: there is nothing to cancel any more.
    pub fn cancel_install(&mut self) -> bool {
        match &self.state {
            State::Preserving(tag) | State::Held { tag, .. } => {
                self.state = State::Ready(tag.clone())
            }
            // A recheck may have discarded the stage. A fresh check can reuse verified bytes.
            State::Rechecking(_) => {
                if !self.gate.turn(Passage::Open, Passage::Cancelled) {
                    return false;
                }
                self.state = State::Idle;
            }
            _ => return false,
        }
        self.new_attempt();
        true
    }

    pub fn preservation_finished(
        &mut self,
        ticket: PreservationTicket,
        result: Result<(), &'static str>,
    ) -> InstallStep {
        let State::Preserving(tag) = &self.state else {
            return InstallStep::Stale;
        };
        let Some(engine) = self.engine_for(tag) else {
            return InstallStep::Stale;
        };
        if !ticket.live.ptr_eq(&Arc::downgrade(&self.attempt)) {
            return InstallStep::Stale;
        }
        let tag = tag.clone();
        let own = self.engine.clone();
        let own = own.filter(|own| !own.request().accepts(&tag));
        let passed_over = self.passed_over();
        let Some(health) = self.health.as_ref() else {
            return InstallStep::Stale;
        };
        let silent = health.store.feed_is_silent();
        let local_offer = matches!(self.way, Way::NewerCopy(_) | Way::CopyDidNotStart { .. });
        // A successor owns its own profile. A manual image may never be installed.
        let marker =
            (own.is_none() && self.way != Way::Administrator).then(|| health.store.clone());
        if let Err(reason) = result {
            if ticket.automatic.is_some() {
                self.cancel_install();
            } else {
                self.state = State::Held { tag, reason };
            }
            return InstallStep::Held;
        }
        self.state = State::Rechecking(tag.clone());
        self.gate = Arc::default();
        let gate = self.gate.clone();
        let attempt = Attempt {
            ticket,
            gate: gate.clone(),
        };
        let staging = self.enter_staging();
        InstallStep::Recheck(Job {
            attempt: attempt.ticket.live.clone(),
            staging,
            gate: Some(gate),
            work: Box::new(move |ask| {
                let settle = |release: Release| {
                    if attempt.cancelled() {
                        return Done::Cancelled;
                    }
                    let (commit, answer) = std::sync::mpsc::channel();
                    ask(Decision {
                        attempt: attempt.clone(),
                        commit,
                    });
                    if answer.recv().is_err() {
                        // A successor can already have opened and claimed its profile.
                        return Done::Settled(if attempt.gate.state() == Passage::Passed {
                            Event::Exit
                        } else {
                            Event::InstallFailed("the installer handoff was not approved".into())
                        });
                    }
                    Done::Settled(release_install(release, marker, &tag))
                };
                match engine.installer.occupied() {
                    Ok(false) => {}
                    Ok(true) => return Ok(Done::Occupied),
                    Err(reason) => return Ok(Done::Blocked(reason.into())),
                }
                // A newer Next can have come out since the offer, and it may
                // be there to repair this very move.
                if let Some(own) = own {
                    match own.ask() {
                        Ok(newest) if move_from(&newest, &passed_over).is_some() => {}
                        Ok(newest) => return Ok(own.checked(newest)),
                        Err(refusal) if silent => {
                            log::info!("no answer about EVB Viewer Next for too long: {refusal}");
                        }
                        Err(refusal) => return Ok(Done::Kept(refusal)),
                    }
                }
                let request = engine.request();
                if let Some(native) = engine.ready_made(&tag) {
                    let for_me = engine.way == Way::ForMe;
                    if !local_offer {
                        match engine.ask() {
                            Ok(selection) if !selection.selects(&tag) => {
                                return Ok(engine.checked(selection));
                            }
                            Err(error) => return Ok(Done::Kept(error)),
                            _ => {}
                        }
                    }
                    if let Some(newer) = native.version.as_ref().filter(|v| *v != &tag) {
                        return Ok(Done::NewerCopy(newer.clone(), Way::NewerCopy(for_me)));
                    }
                    let blocked = match engine.installer.start(&native.app, &tag, &attempt) {
                        Ok(release) => return Ok(settle(release)),
                        Err(blocked) => blocked,
                    };
                    if attempt.cancelled() {
                        return Ok(Done::Cancelled);
                    }
                    attempt.reopen();
                    if blocked.problem != Problem::DidNotStart {
                        return Ok(Done::Blocked(blocked));
                    }
                    log::warn!("the installed EVB Viewer did not start: {blocked}");
                    match engine.installer.occupied() {
                        Ok(false) => {}
                        Ok(true) => return Ok(Done::Occupied),
                        Err(reason) => return Ok(Done::Blocked(reason.into())),
                    }
                    let candidate = match engine.ask() {
                        Ok(Selection::Available(candidate)) if candidate.tag == tag => candidate,
                        Ok(Selection::Available(newer)) if newer.tag > tag => {
                            return Ok(engine.checked(Selection::Available(newer)));
                        }
                        Err(error) if Problem::from(&error) != Problem::Network => {
                            return Ok(Done::Kept(error));
                        }
                        _ => {
                            // An older offer would keep sending the reader back to this broken copy.
                            let Some(folder) = native.app.parent() else {
                                return Ok(Done::Blocked(blocked));
                            };
                            let way = Way::CopyDidNotStart {
                                folder: folder.to_owned(),
                                for_me,
                            };
                            return Ok(Done::NewerCopy(tag, way));
                        }
                    };
                    if engine.installer.setup_runs() {
                        return Ok(Done::Kept(Refusal::Busy));
                    }
                    let staged = engine.updater.stage(
                        &request,
                        &candidate,
                        engine.installer.dir(),
                        engine.installer.verifier(),
                        |_| {
                            if attempt.cancelled() {
                                ControlFlow::Break(())
                            } else {
                                ControlFlow::Continue(())
                            }
                        },
                    );
                    if let Err(refusal) = staged.map(drop) {
                        return Ok(if refusal.replaced() {
                            engine.offer_again()
                        } else {
                            Done::Kept(refusal)
                        });
                    }
                }
                // The rights can have changed since the offer.
                if let Some(blocked) = engine.installer.obstacle(&tag) {
                    return Ok(Done::Blocked(blocked));
                }
                let stage = match engine.updater.recheck(
                    &request,
                    engine.installer.dir(),
                    engine.installer.verifier(),
                ) {
                    Ok(stage) => stage,
                    // Never install a replaced release: a withdrawn one looks
                    // the same from here. Offer the current one instead.
                    Err(refusal)
                        if refusal.replaced()
                            || matches!(refusal, Refusal::Storage(_))
                                && Updater::no_stage(engine.installer.dir()) =>
                    {
                        return Ok(engine.offer_again());
                    }
                    Err(refusal @ (Refusal::Unavailable(_) | Refusal::Busy)) => {
                        return Ok(Done::Kept(refusal));
                    }
                    Err(refusal) => return Err(refusal),
                };
                if stage.tag() != &tag {
                    drop(stage);
                    return Ok(engine.offer_again());
                }
                if attempt.cancelled() {
                    return Ok(Done::Cancelled);
                }
                let prepared =
                    engine
                        .installer
                        .prepare(stage, request, engine.updater.policy(), &attempt);
                if let Err(blocked) = &prepared
                    && let Ok(Some(copy)) = engine.installer.kept()
                {
                    log::warn!("a copy is kept at {}: {blocked}", copy.display());
                    return Ok(Done::CopyKept(copy));
                }
                // The helper checks the release once more. If that is why it
                // refused, a check now answers with another selection.
                if prepared
                    .as_ref()
                    .is_err_and(|blocked| !blocked.problem.keeps_download())
                    && let Ok(selection) = engine.ask()
                    && !selection.selects(&tag)
                {
                    return Ok(engine.checked(selection));
                }
                Ok(prepared.map_or_else(Done::Blocked, settle))
            }),
        })
    }

    /// Work for a background thread at the first drawn page or Start page. Only
    /// after it does an update give up the version it replaced.
    pub fn confirm_start(&mut self) -> Option<Confirmation> {
        self.usable = true;
        let (installer, running) = self.unconfirmed.clone()?;
        (!installer.ends_by_itself())
            .then(|| Box::new(move || installer.confirm(&running)) as Confirmation)
    }

    /// For a background thread, from the start on: an app that is not complete may
    /// never draw a page. While there is one, nothing is said about the last update.
    pub fn look_again(&self) -> Option<Look> {
        let (installer, running) =
            (self.unconfirmed.clone()).filter(|(installer, _)| installer.ends_by_itself())?;
        Some(Box::new(move || {
            let at_work = installer.setup_runs();
            match installer.read(&running) {
                Ok(settled) => {
                    let open = matches!(settled.receipt, Some((PreviousHandoff::Finalizing, _)));
                    Ok((!open).then_some(settled))
                }
                Err(error) if at_work => Err(error),
                // No setup ends that, so it is told and stays for the next start.
                Err(error) => Ok(Some(Settled::kept(PreviousHandoff::Unsettled(error), None))),
            }
        }))
    }

    /// Does at the end of the wait what a start does with a result that is there.
    pub fn settle_handoff(&mut self, settled: Settled) -> Option<&StartupReport> {
        let health = self.health.as_mut()?;
        let (installer, _) = self.unconfirmed.take()?;
        let (previous, attempted) = settled.receipt.unzip();
        let report = &mut health.report;
        let mut applied = Ok(());
        if previous.as_ref().is_some_and(PreviousHandoff::withdraws)
            && let Some(attempted) = attempted.flatten()
        {
            applied = (health.store.withdraw_install(attempted.version()))
                .map_err(|error| error.to_string());
            report.legacy = report.legacy.take().filter(|legacy| {
                ReleaseTag::parse_version(&legacy.marker.pending_version) != Some(attempted)
            });
        }
        if settled.told {
            applied = applied.and_then(|()| installer.acknowledge());
        }
        if let Err(error) = applied {
            log::warn!("the last update will be reported again: {error}");
        }
        report.previous_handoff = previous;
        Some(report)
    }

    /// Instead of [`Self::confirm_start`] in an app that quits before a usable page.
    pub fn report_start(&self) -> Result<(), String> {
        match &self.unconfirmed {
            Some((installer, running)) => installer.report(running),
            None => Ok(()),
        }
    }

    pub fn record_launch(&self) -> Option<Result<LaunchReport, HealthError>> {
        self.health
            .as_ref()
            .map(|h| h.store.record_launch(&h.ticket))
    }

    pub fn record_session_inspected(
        &self,
        documents: u32,
    ) -> Option<Result<CandidateStatus, HealthError>> {
        self.health
            .as_ref()
            .map(|h| h.store.record_session_inspected(&h.ticket, documents))
    }

    /// Ordinary quit or Event::Exit, only once exit is irrevocable.
    pub fn record_clean_shutdown(&self) -> Option<Result<CandidateStatus, HealthError>> {
        self.health
            .as_ref()
            .map(|h| h.store.record_clean_shutdown(&h.ticket))
    }
}

/// The worker owns the marker until the installer confirms or refuses.
fn release_install(release: Release, marker: Option<Arc<HealthStore>>, tag: &ReleaseTag) -> Event {
    let Some(store) = marker else {
        return release().map_or_else(not_installed, |()| Event::Exit);
    };
    let commit = match store.commit_install(tag.version()) {
        Ok(commit) => commit,
        Err(error) => return Event::InstallFailed(error.to_string()),
    };
    if let Err(mut blocked) = release() {
        if let Err(error) = store.retract_install(commit) {
            blocked
                .detail
                .push_str(&format!(", retraction failed: {error}"));
        }
        return not_installed(blocked);
    }
    Event::Exit
}

fn not_installed(Blocked { problem, detail }: Blocked) -> Event {
    match problem {
        Problem::Other => Event::InstallFailed(detail),
        problem => Event::InstallBlocked(problem, detail),
    }
}

/// Where the updaters keep their downloads.
pub fn user_caches() -> Option<PathBuf> {
    let caches = if cfg!(windows) {
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
    } else if cfg!(target_os = "macos") {
        PathBuf::from(std::env::var_os("HOME")?).join("Library/Caches")
    } else {
        return None;
    };
    caches.is_absolute().then_some(caches)
}

/// Removes what the updater of the Electron app left behind, some hundred
/// megabytes. The Windows setup also keeps a copy of itself there each time it
/// runs. A file that is still in use goes at a later start, and an Electron
/// version creates all of it again. `keeps_setup` leaves the setup that a cut
/// update still runs from there, also for a later start. On macOS both caches
/// stay until Squirrel.Mac's ShipIt is proved idle.
fn remove_electron_updater(
    caches: &Path,
    profile: &Path,
    settled: bool,
    keeps_setup: bool,
    shipit_running: impl FnOnce() -> std::io::Result<bool>,
) {
    let updater = caches.join("evb-viewer-updater");
    let shipit = caches.join("com.evb.viewer.ShipIt");
    let wants_updater = !keeps_setup && updater.symlink_metadata().is_ok();
    // The macOS installer can still be finishing the update that just started us.
    let wants_shipit = settled && shipit.symlink_metadata().is_ok();
    if (wants_updater || wants_shipit) && matches!(shipit_running(), Ok(false)) {
        if wants_updater {
            let _ = std::fs::remove_dir_all(&updater);
        }
        if wants_shipit {
            let _ = std::fs::remove_dir_all(&shipit);
        }
    }
    let _ = std::fs::remove_file(profile.join(".updaterId"));
}

fn platform_installer(profile: PathBuf, notices: Notices) -> Result<Arc<dyn Installer>, String> {
    #[cfg(not(windows))]
    let _ = profile;
    #[cfg(not(target_os = "linux"))]
    let _ = notices;
    #[cfg(windows)]
    {
        windows::for_this_process(profile)
    }
    #[cfg(target_os = "macos")]
    {
        macos::for_this_process()
    }
    #[cfg(target_os = "linux")]
    {
        linux::for_this_process(notices)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err("no direct installer for this system".into())
    }
}

fn successor_installer(profile: PathBuf) -> Result<Arc<dyn Installer>, String> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let place = evb_updater::successor::beside_next()?;
        // Not beside `profile`: Next's own folder can be a link that leads elsewhere.
        let target = dirs::config_dir()
            .ok_or("missing configuration folder")?
            .join(Identity::Stable.product_name());
        Ok(Arc::new(successor::Successor {
            place,
            target,
            profile,
            patience: successor::PATIENCE,
        }))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = profile;
        Err("no direct installer for this system".into())
    }
}

/// The updater's directory in the user's cache.
#[cfg(any(windows, target_os = "linux"))]
fn staging_name() -> &'static str {
    match Identity::THIS_BUILD {
        // `evb-viewer-updater` is the Electron updater's own cache.
        Identity::Stable | Identity::Store => "evb-viewer-native-updater",
        Identity::Development | Identity::Next => "evb-viewer-next-updater",
    }
}

/// Holds the staging lock and the handoff lock, which has one name on every
/// system. `None` while a handoff has either.
fn handoff_locks(dir: &Path) -> Option<Vec<StageLock>> {
    let mut locks = Vec::new();
    for name in [STAGE_LOCK_FILE, evb_updater::windows::LOCK_FILE] {
        match lock(&dir.join(name)) {
            Ok(lock) => locks.push(lock),
            Err(error) if is_held(&error) => return None,
            Err(_) => {}
        }
    }
    Some(locks)
}

fn lock_held(path: &Path) -> bool {
    lock(path).is_err_and(|error| is_held(&error))
}

/// NFS gives an exclusive lock only to a file opened for writing. On a local
/// disk a lock that somebody else holds is also seen without the right to write.
fn lock(path: &Path) -> Result<StageLock, TryLockError> {
    let file = File::options()
        .read(true)
        .write(true)
        .open(path)
        .or_else(|_| File::open(path))
        .map_err(TryLockError::Error)?;
    StageLock::try_lock(file)
}

/// Only an answer that somebody has the lock counts. A file that is missing or
/// may not be opened, or a file system without locks, never gives that answer,
/// and whoever waited for another one would wait for ever.
fn is_held(error: &TryLockError) -> bool {
    matches!(error, TryLockError::WouldBlock)
}

#[cfg(test)]
#[path = "updates/tests.rs"]
mod tests;
