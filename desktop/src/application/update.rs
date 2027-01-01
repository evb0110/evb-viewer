//! One update owner per interactive profile. Only the foreground thread
//! changes offers, preferences, shutdown admission and install approval.
use super::Workspace;
use crate::shell::{
    catalog::Strings,
    settings::{Settings, UpdateEdit},
};
use crate::ui::{ToastAction, ToastItem, ToastLifetime, ToastTone};
use crate::workspace::session;
use evb_desktop::updates::{
    self, Administrator, Disabled, Event, InstallStep, Job, Launch, PreviousHandoff, State,
    Updates, Way,
};
use evb_updater::linux::Reply;
use evb_updater::{
    APP_VERSION, Blocked, Channel, Identity, Problem, Refusal, ReleaseTag,
    health::{CandidateHealth, CandidateStatus},
};
use futures::{StreamExt, channel::mpsc};
use gpui::{App, Global};
use std::{
    path::PathBuf,
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Auto,
    Manual,
    /// One restart click can follow one replacement.
    Continue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StateSummary {
    Disabled,
    Idle,
    Checking,
    RateLimited(String),
    Stopping,
    Available { version: String },
    Downloading { version: String, percent: u8 },
    Ready { version: String },
    Preserving { version: String },
    Held { version: String, key: &'static str },
    Rechecking { version: String },
    Exiting { version: String },
    Suppressed,
}

impl From<&State> for StateSummary {
    fn from(state: &State) -> Self {
        match state {
            State::Disabled(_) => Self::Disabled,
            State::Idle => Self::Idle,
            State::Checking => Self::Checking,
            State::Available(offer, _) => Self::Available {
                version: offer.tag.version().to_owned(),
            },
            State::Downloading { tag, percent } => Self::Downloading {
                version: tag.version().to_owned(),
                percent: *percent,
            },
            State::Ready(tag) => Self::Ready {
                version: tag.version().to_owned(),
            },
            State::Preserving(tag) => Self::Preserving {
                version: tag.version().to_owned(),
            },
            State::Held { tag, reason } => Self::Held {
                version: tag.version().to_owned(),
                key: reason,
            },
            State::Rechecking(tag) => Self::Rechecking {
                version: tag.version().to_owned(),
            },
            State::Exiting(tag) => Self::Exiting {
                version: tag.version().to_owned(),
            },
            State::Suppressed(_) => Self::Suppressed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusAction {
    Settings,
    Run(Command),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusTone {
    Muted,
    Primary,
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatusPresentation {
    pub(crate) idle: bool,
    pub(crate) label: String,
    pub(crate) percent_label: Option<String>,
    pub(crate) tooltip: String,
    pub(crate) icon: &'static str,
    pub(crate) tone: StatusTone,
    pub(crate) action: Option<StatusAction>,
}

/// State and optional technical details in Settings > Updates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PanelStatus {
    pub(crate) text: String,
    pub(crate) detail: Option<String>,
    pub(crate) error: bool,
}

/// Outcome of a manual update check that found no newer published release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpToDateStatus {
    /// Running build matches the newest published release.
    Current { version: String },
    /// Running build is ahead of the newest published release (for example,
    /// withdrawn after install or an unreleased higher build).
    OlderPublished { latest: String },
    /// No eligible release is currently published on the channel.
    NoPublished,
}

impl UpToDateStatus {
    pub(crate) fn from_latest(latest: Option<&ReleaseTag>, running: &str) -> Self {
        match latest {
            Some(tag) if tag.version() == running => Self::Current {
                version: running.to_owned(),
            },
            Some(tag) => Self::OlderPublished {
                latest: tag.version().to_owned(),
            },
            None => Self::NoPublished,
        }
    }
}

/// Which phase of the update lifecycle failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateStep {
    Check,
    Download,
    Verify,
    Install,
}

impl UpdateStep {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Download => "download",
            Self::Verify => "verify",
            Self::Install => "install",
        }
    }
}

pub(crate) fn local_time_now() -> String {
    let dt = jiff::Zoned::now().datetime();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

pub(crate) fn format_error_details(
    reason: &str,
    offered_version: Option<&str>,
    step: UpdateStep,
    occurred_at: &str,
) -> String {
    let mut lines = Vec::new();
    let safe_reason = crate::app_log::redact_private_paths(reason.trim());
    if !safe_reason.is_empty() {
        lines.push(format!("Reason: {safe_reason}"));
    }
    lines.push(format!("Step: {}", step.as_str()));
    match offered_version.filter(|v| !v.trim().is_empty()) {
        Some(offered) => lines.push(format!("Version: {APP_VERSION} -> {offered}")),
        None => lines.push(format!("Version: {APP_VERSION}")),
    }
    if !occurred_at.trim().is_empty() {
        lines.push(format!("Time: {}", occurred_at.trim()));
    }
    lines.join("\n")
}

fn refusal_step(refusal: &Refusal, was_download: bool, was_installing: bool) -> UpdateStep {
    if matches!(refusal, Refusal::Integrity(_) | Refusal::Publisher(_)) {
        UpdateStep::Verify
    } else if was_installing && matches!(refusal, Refusal::Unavailable(_)) {
        UpdateStep::Check
    } else if was_installing {
        UpdateStep::Install
    } else if was_download {
        UpdateStep::Download
    } else {
        UpdateStep::Check
    }
}

#[cfg(test)]
struct MockUpdates {
    native_build: Option<bool>,
    state: StateSummary,
    obstacle: Option<Blocked>,
    way: Way,
    performed: Vec<Command>,
    idle: Option<f64>,
}

enum Source {
    Live(Box<Updates>),
    #[cfg(test)]
    Mock(MockUpdates),
}

impl Source {
    fn live(&self) -> Option<&Updates> {
        match self {
            Self::Live(updates) => Some(updates),
            #[cfg(test)]
            Self::Mock(_) => None,
        }
    }

    fn live_mut(&mut self) -> Option<&mut Updates> {
        match self {
            Self::Live(updates) => Some(updates),
            #[cfg(test)]
            Self::Mock(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LastError {
    key: &'static str,
    version: Option<String>,
    reason: String,
    step: UpdateStep,
    occurred_at: String,
    retry: Option<Command>,
}

/// A clean early quit proves update health, but only a usable page can
/// accept a handover from Next.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchHealth {
    Pending,
    Page,
    Quit,
}

#[derive(PartialEq, Eq)]
enum Notice {
    Off,
    Pending,
    Shown,
}

struct Owner {
    notice: Notice,
    waiting: Option<gpui::Task<()>>,
    attempted: Option<ReleaseTag>,
    background: bool,
    source: Source,
    check_origin: Origin,
    check_result: Option<gpui::Task<()>>,
    // Kept through the retry so a second refusal cannot start another timer.
    quota_until: Option<String>,
    last_up_to_date: Option<UpToDateStatus>,
    last_error: Option<LastError>,
    /// Technical details start closed for every new failure.
    details_open: bool,
    unread_failure: bool,
    changing: bool,
    recheck_choice: bool,
    health: LaunchHealth,
    next_cleanup: Option<NextCleanup>,
    startup: Option<super::instance::Startup>,
    empty_start: Option<bool>,
    /// A card about a file, a question for its password or the Combine page is on
    /// its way to the screen. Each proves an app that works.
    card: bool,
    /// The engine did not answer when a file was opened. It can have answered
    /// before or since.
    engine_failed: bool,
    /// A window has painted, whatever it showed.
    painted: bool,
}

/// Session restoration and the first usable paint can finish in either order.
pub(super) fn activation_ready(startup: super::instance::Startup, cx: &mut App) {
    if cx.has_global::<Owner>() {
        let owner = cx.global_mut::<Owner>();
        match owner.health {
            LaunchHealth::Pending => owner.startup = Some(startup),
            LaunchHealth::Page => startup.confirm(),
            LaunchHealth::Quit => {}
        }
    }
}

impl Owner {
    fn confirm_page(&mut self) {
        self.health = LaunchHealth::Page;
        if let Some(startup) = self.startup.take() {
            startup.confirm();
        }
    }

    fn engine_never_answered(&self) -> bool {
        self.engine_failed && !crate::engine::answered()
    }

    fn summary(&self) -> StateSummary {
        if let Some(reset) = self
            .quota_until
            .as_ref()
            .filter(|_| self.check_result.is_some())
        {
            return StateSummary::RateLimited(reset.clone());
        }
        match &self.source {
            Source::Live(updates) if updates.stopping() => StateSummary::Stopping,
            // Nothing can be cancelled any more, though the installer still works.
            Source::Live(updates) => match updates.state() {
                State::Rechecking(tag) if !updates.can_cancel() => StateSummary::Exiting {
                    version: tag.version().to_owned(),
                },
                state => StateSummary::from(state),
            },
            #[cfg(test)]
            Source::Mock(mock) => mock.state.clone(),
        }
    }

    /// What keeps this installation from taking the offered version.
    fn obstacle(&self) -> Option<&Blocked> {
        match &self.source {
            Source::Live(updates) => updates.obstacle(),
            #[cfg(test)]
            Source::Mock(mock) => mock.obstacle.as_ref(),
        }
    }

    fn way(&self) -> &Way {
        match &self.source {
            Source::Live(updates) => updates.way(),
            #[cfg(test)]
            Source::Mock(mock) => &mock.way,
        }
    }

    fn automatic(&self, version: &str) -> bool {
        self.obstacle().is_none()
            && self.way() == &Way::Itself
            && !successor(Identity::THIS_BUILD, version)
    }

    /// An automatic check is running. The user can take it over.
    fn checking_quietly(&self) -> bool {
        self.check_origin == Origin::Auto
            && matches!(
                self.summary(),
                StateSummary::Checking | StateSummary::RateLimited(_)
            )
    }

    fn automatic_restart(&self) -> Option<bool> {
        (self.check_origin == Origin::Auto).then_some(self.background)
    }

    fn idle_seconds(&self) -> Option<f64> {
        #[cfg(test)]
        if let Source::Mock(mock) = &self.source {
            return mock.idle;
        }
        #[cfg(target_os = "macos")]
        {
            #[link(name = "CoreGraphics", kind = "framework")]
            unsafe extern "C" {
                fn CGEventSourceSecondsSinceLastEventType(source: i32, event: u32) -> f64;
            }
            // SAFETY: combined session state, any input event. No event tap.
            Some(unsafe { CGEventSourceSecondsSinceLastEventType(0, u32::MAX) })
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::{
                System::SystemInformation::GetTickCount,
                UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
            };
            let mut last = LASTINPUTINFO {
                cbSize: size_of::<LASTINPUTINFO>() as u32,
                dwTime: 0,
            };
            // SAFETY: last has the requested size. Both ticks wrap at 32 bits.
            let elapsed = unsafe {
                (GetLastInputInfo(&mut last) != 0)
                    .then(|| GetTickCount().wrapping_sub(last.dwTime))?
            };
            // A timestamp slightly ahead of the clock is not a long idle.
            Some(f64::from(elapsed as i32) / 1000.)
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        None
    }

    fn accepts_mutations(&self) -> bool {
        if self.health == LaunchHealth::Quit {
            return false;
        }
        match &self.source {
            Source::Live(updates) => updates.accepts_mutations(),
            #[cfg(test)]
            Source::Mock(mock) => !matches!(
                mock.state,
                StateSummary::Preserving { .. }
                    | StateSummary::Rechecking { .. }
                    | StateSummary::Exiting { .. }
            ),
        }
    }

    fn failed(&mut self, mut error: LastError) {
        error.reason = crate::app_log::redact_private_paths(error.reason.trim());
        self.last_up_to_date = None;
        self.details_open = false;
        self.unread_failure = error.step == UpdateStep::Install;
        self.last_error = Some(error);
    }

    fn dismiss_offer(&mut self) {
        self.notice = Notice::Off;
        self.waiting = None;
        match &mut self.source {
            Source::Live(updates) => updates.dismiss_offer(),
            #[cfg(test)]
            Source::Mock(mock)
                if matches!(
                    mock.state,
                    StateSummary::Ready { .. }
                        | StateSummary::Available { .. }
                        | StateSummary::Held { .. }
                ) =>
            {
                mock.state = StateSummary::Idle
            }
            #[cfg(test)]
            _ => (),
        }
    }
}

type NextCleanup = Box<dyn FnOnce(&mut App)>;

impl Global for Owner {}

pub(super) fn start(profile: Option<PathBuf>, preferences: &Settings) -> Option<Launch> {
    let profile_dir = profile?;
    // No controls, timers, network or health I/O in development, diagnostic
    // and Store builds.
    let channel = Identity::THIS_BUILD.update_channel()?;
    let running = ReleaseTag::this_build()?;
    if !cfg!(any(windows, target_os = "macos", target_os = "linux"))
        || (channel == Channel::Nightly && running.channel() != Channel::Nightly)
    {
        return None;
    }
    let text = |key| preferences.active.strings.text(key).to_owned();
    Some(Updates::start(updates::Settings {
        profile_dir,
        channel,
        cohort: preferences.cohort().map(str::to_owned),
        notices: updates::Notices {
            still_installing: text("updates.stillInstalling"),
            incomplete: text("updates.installIncomplete"),
        },
    }))
}

fn startup_error(updates: &Updates) -> Option<LastError> {
    match updates.state() {
        State::Disabled(Disabled::Health(msg)) => {
            let reason =
                crate::app_log::redact_private_paths(&format!("update health store failed: {msg}"));
            crate::app_log::error(&format!("update startup install failed: {reason}"));
            return Some(LastError {
                key: "updates.installPreparationFailed",
                version: None,
                reason,
                step: UpdateStep::Install,
                occurred_at: local_time_now(),
                retry: None,
            });
        }
        State::Disabled(Disabled::Handoff(msg)) => {
            let reason =
                crate::app_log::redact_private_paths(&format!("update handoff unavailable: {msg}"));
            crate::app_log::error(&format!("update startup install failed: {reason}"));
            return Some(LastError {
                key: "updates.installPreparationFailed",
                version: None,
                reason,
                step: UpdateStep::Install,
                occurred_at: local_time_now(),
                retry: None,
            });
        }
        _ => {}
    }
    let report = updates.told_report()?;
    if let Some(note) = &report.outdated_marker {
        crate::app_log::info(&crate::app_log::redact_private_paths(note));
    }
    startup_report_error(report)
}

/// Why the installed version stays, and what the button beside that does.
fn blocked_install(problem: Problem) -> (&'static str, Command) {
    match problem {
        Problem::NeedsAdministrator if cfg!(windows) => (
            "updates.installNeedsAdministratorWindows",
            Command::DownloadPage,
        ),
        Problem::NeedsAdministrator => ("updates.installNeedsAdministrator", Command::DownloadPage),
        Problem::ByHand => ("updates.byHandDescription", Command::DownloadPage),
        Problem::Misplaced => ("updates.installMisplaced", Command::DownloadPage),
        Problem::UpdateFolder => ("updates.installUpdateFolder", Command::DownloadPage),
        Problem::StillRunning => ("updates.installStillRunning", Command::Install),
        Problem::Unverified => ("updates.installUnverified", Command::Check),
        Problem::Changed => ("updates.installChanged", Command::Check),
        Problem::DidNotStart => ("updates.installDidNotStart", Command::Check),
        Problem::Interrupted => ("updates.installInterrupted", Command::Check),
        Problem::RestartComputer => ("updates.installRestartComputer", Command::Check),
        Problem::Incomplete => ("updates.installIncomplete", Command::Check),
        Problem::NeedsSignIn => ("updates.installSignInWindows", Command::Install),
        Problem::NotAuthorized => ("updates.installNotAuthorized", Command::Install),
        Problem::NoPasswordDialog => ("updates.noPasswordDialog", Command::DownloadPage),
        Problem::NotOpened => ("updates.imageNotOpened", Command::Install),
        Problem::Busy => ("updates.packagesBusy", Command::Install),
        Problem::Dependencies => ("updates.dependenciesMissing", Command::DownloadPage),
        Problem::NoSpace => ("updates.downloadStorageFailed", Command::Install),
        Problem::Network => ("updates.networkUnavailable", Command::Install),
        Problem::Other => ("updates.installFailed", Command::Check),
    }
}

fn startup_report_error(report: &updates::StartupReport) -> Option<LastError> {
    if let Some(PreviousHandoff::Unsettled(error)) = &report.previous_handoff {
        let reason = crate::app_log::redact_private_paths(&format!(
            "the previous update is not finished: {error}"
        ));
        crate::app_log::error(&format!("update startup install failed: {reason}"));
        return Some(LastError {
            key: "updates.installPreparationFailed",
            version: None,
            reason,
            step: UpdateStep::Install,
            occurred_at: local_time_now(),
            // A check looks at it again first.
            retry: Some(Command::Check),
        });
    }
    // The version that was asked for runs. An answer that got lost on the way,
    // as at a logout during the installation, says nothing against that.
    let applied = report
        .legacy
        .as_ref()
        .is_some_and(|legacy| legacy.installation_applied)
        && !(report.previous_handoff.as_ref()).is_some_and(PreviousHandoff::unfinished);
    // A release that was replaced meanwhile is no failure: the check that
    // follows offers the current one.
    let previous = report.previous_handoff.as_ref().filter(|_| !applied);
    let handoff_failure = previous.and_then(|previous| {
        let problem = previous.problem().filter(|p| *p != Problem::Changed)?;
        Some((problem, handoff_detail(previous)?))
    });
    let legacy_failure = report
        .legacy
        .as_ref()
        .filter(|legacy| !legacy.installation_applied)
        .filter(|legacy| {
            use evb_updater::health::STARTUP_FAILURE_THRESHOLD;
            let marker = &legacy.marker;
            let hidden = marker.startup_attempts > f64::from(STARTUP_FAILURE_THRESHOLD);
            if hidden {
                crate::app_log::info(&format!(
                    "historical update marker: requested {}, running {}, startup attempt {}",
                    marker.pending_version, APP_VERSION, marker.startup_attempts
                ));
            }
            !hidden
        })
        .map(|legacy| {
            (
                Some(legacy.marker.pending_version.clone()),
                format!(
                    "update to {} was not applied (startup attempt {})",
                    legacy.marker.pending_version, legacy.marker.startup_attempts as u64
                ),
            )
        });
    if handoff_failure.is_some() || legacy_failure.is_some() {
        let problem = handoff_failure.as_ref().map(|(problem, _)| *problem);
        let (version, reason) = match (handoff_failure, legacy_failure) {
            (Some((_, handoff)), Some((version, legacy))) => {
                (version, format!("{handoff}; {legacy}"))
            }
            (Some((_, handoff)), None) => (None, handoff),
            (None, Some((version, legacy))) => (version, legacy),
            (None, None) => unreachable!(),
        };
        let reason = crate::app_log::redact_private_paths(&reason);
        crate::app_log::error(&format!(
            "update startup install failed (running {APP_VERSION}): {problem:?}: {reason}"
        ));
        return Some(LastError {
            key: match (problem, previous) {
                // Only the package manager of Linux can go on where it stopped.
                (Some(Problem::Incomplete), Some(PreviousHandoff::Windows { .. })) => {
                    "updates.setupIncomplete"
                }
                _ => blocked_install(problem.unwrap_or(Problem::Other)).0,
            },
            version,
            reason,
            step: UpdateStep::Install,
            occurred_at: local_time_now(),
            // The offer is gone with the last session, so look for it first.
            retry: (!matches!(
                problem,
                Some(Problem::RestartComputer | Problem::Incomplete)
            ))
            .then_some(Command::Check),
        });
    }
    match report.candidate {
        CandidateStatus::Unreadable => {
            let reason = "update candidate health record is unreadable".to_owned();
            crate::app_log::error(&format!("update startup install failed: {reason}"));
            Some(LastError {
                key: "updates.installPreparationFailed",
                version: None,
                reason,
                step: UpdateStep::Install,
                occurred_at: local_time_now(),
                retry: None,
            })
        }
        CandidateStatus::Tracked(CandidateHealth::Failing { failed_starts }) => {
            let reason = format!(
                "installed update failed startup health checks ({failed_starts} failed starts)"
            );
            crate::app_log::error(&format!("update startup install failed: {reason}"));
            Some(LastError {
                key: "updates.installPreparationFailed",
                version: None,
                reason,
                step: UpdateStep::Install,
                occurred_at: local_time_now(),
                retry: None,
            })
        }
        _ => None,
    }
}

/// What the system's half of the last handoff left, for the log and the
/// technical details.
fn handoff_detail(previous: &PreviousHandoff) -> Option<String> {
    match previous {
        PreviousHandoff::Finalizing | PreviousHandoff::Unsettled(_) => None,
        PreviousHandoff::Windows { raw, .. } => Some(raw.clone()),
        #[cfg(target_os = "macos")]
        PreviousHandoff::Mac(outcome) => Some(format!("{outcome:?}")),
        PreviousHandoff::Linux(Reply::Refused { detail, .. }) => Some(detail.clone()),
        PreviousHandoff::Linux(reply) => Some(format!("{reply:?}")),
        PreviousHandoff::NotOpened(_, detail) => Some(detail.clone()),
    }
}

pub(super) fn install(updates: Box<Updates>, cx: &mut App) {
    if let Some(report) = updates.startup_report() {
        if let Some(legacy) = &report.legacy
            && legacy.installation_applied
        {
            crate::app_log::info(&format!(
                "update startup running={APP_VERSION} pending={}",
                legacy.marker.pending_version
            ));
        }
        if let Some(detail) = report.previous_handoff.as_ref().and_then(handoff_detail) {
            crate::app_log::record_update_handoff(&detail);
        }
    }
    let initial = startup_error(&updates);
    let look = updates.look_again();
    let check_now = updates.startup_report().is_some_and(wants_check) || updates.has_own_copy();
    let mut owner = Owner {
        notice: Notice::Off,
        waiting: None,
        background: false,
        attempted: updates
            .startup_report()
            .and_then(|r| r.legacy.as_ref())
            .and_then(|l| ReleaseTag::parse_version(&l.marker.pending_version)),
        source: Source::Live(updates),
        check_origin: Origin::Auto,
        check_result: None,
        quota_until: None,
        last_up_to_date: None,
        last_error: None,
        details_open: false,
        unread_failure: false,
        changing: false,
        recheck_choice: false,
        health: LaunchHealth::Pending,
        next_cleanup: None,
        startup: None,
        empty_start: None,
        card: false,
        engine_failed: false,
        painted: false,
    };
    if let Some(kind) = initial {
        owner.failed(kind);
    }
    cx.set_global(owner);
    if let Some(look) = look {
        look_again(look, cx);
    }
    // GPUI has committed to exiting. A dismissed prompt or a cancelled
    // restart never reaches this observer.
    cx.on_app_quit(|cx| {
        let updates = cx.global::<Owner>().source.live();
        if let Some(Err(error)) = updates.and_then(Updates::record_clean_shutdown) {
            let safe = crate::app_log::redact_private_paths(&error.to_string());
            stderr_line!("Cannot record clean update shutdown: {safe}");
        }
        std::future::ready(())
    })
    .detach();
    if !supported(cx) {
        return;
    }
    // Match the two-minute startup delay and six-hour poll with ±12% jitter.
    cx.spawn(async move |cx| {
        let mut delay = if check_now {
            Duration::ZERO
        } else {
            Duration::from_secs(120)
        };
        loop {
            cx.background_executor().timer(delay).await;
            if !cx.update(|cx| {
                if !supported(cx) {
                    return false;
                }
                let owner = cx.global::<Owner>();
                if !owner.changing
                    && match owner.summary() {
                        StateSummary::Idle | StateSummary::Suppressed => true,
                        StateSummary::Ready { version } => owner.automatic(&version),
                        _ => false,
                    }
                {
                    if owner.waiting.is_some() && owner.notice == Notice::Off {
                        cx.global_mut::<Owner>().notice = Notice::Pending;
                    }
                    check(Origin::Auto, cx);
                }
                true
            }) {
                break;
            }
            let mut seed = [128];
            let _ = getrandom::fill(&mut seed);
            delay = Duration::from_secs_f64(21_600. * (0.88 + 0.24 * f64::from(seed[0]) / 255.));
        }
    })
    .detach();
}

/// Only the owner of the startup claim can certify a restored session.
pub(super) fn observe_session(cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    session::on_session_inspected(
        |inspected, cx| {
            let owner = cx.global_mut::<Owner>();
            if let Some(updates) = owner.source.live()
                && let Ok(documents) = u32::try_from(inspected.documents)
                && let Some(Err(error)) = updates.record_session_inspected(documents)
            {
                let safe = crate::app_log::redact_private_paths(&error.to_string());
                stderr_line!("Cannot record update session inspection: {safe}");
                owner.failed(LastError {
                    key: "updates.installPreparationFailed",
                    version: None,
                    reason: format!("update session inspection failed: {safe}"),
                    step: UpdateStep::Install,
                    occurred_at: local_time_now(),
                    retry: None,
                });
                cx.refresh_windows();
            }
        },
        cx,
    );
}

pub(crate) fn set_empty_start(eligible: bool, cx: &mut App) {
    if cx.has_global::<Owner>() {
        let owner = cx.global_mut::<Owner>();
        owner.empty_start = Some(eligible && owner.empty_start != Some(false));
    }
}

pub(crate) fn empty_start_painted(cx: &mut App) {
    if cx
        .try_global::<Owner>()
        .is_some_and(|owner| owner.empty_start == Some(true))
    {
        page_ready(cx);
    }
}

/// `key` is what the card says about a file that did not open. The general text
/// is about an engine that did not answer. If it never did, that proves nothing.
pub(crate) fn file_card_shown(key: &str, cx: &mut App) {
    if key != "errors.file.open" || crate::engine::answered() {
        card_shown(cx);
    } else if cx.has_global::<Owner>() {
        cx.global_mut::<Owner>().engine_failed = true;
    }
}

/// The Combine page works without the engine, so it proves nothing after the
/// engine has failed.
pub(crate) fn combine_shown(cx: &mut App) {
    if cx
        .try_global::<Owner>()
        .is_some_and(|owner| !owner.engine_never_answered())
    {
        card_shown(cx);
    }
}

pub(crate) fn card_shown(cx: &mut App) {
    if cx.has_global::<Owner>() {
        cx.global_mut::<Owner>().card = true;
    }
}

/// Whether the next drawn window has to call [`window_painted`].
pub(crate) fn start_is_open(cx: &App) -> bool {
    cx.try_global::<Owner>().is_some_and(|owner| {
        owner.health == LaunchHealth::Pending && (owner.card || !owner.painted)
    })
}

pub(crate) fn window_painted(cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let owner = cx.global_mut::<Owner>();
    owner.painted = true;
    if owner.card {
        page_ready(cx);
    }
}

/// The reader quits or has closed the last window, which can no longer be
/// cancelled. Without a usable page so far, as in a minimised window or while a
/// file still opens, that shows that the app works, once its engine has
/// answered. `shutdown::leave` calls this for no other end.
pub(super) fn confirm_by_quit(cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let owner = cx.global_mut::<Owner>();
    if owner.health != LaunchHealth::Pending {
        owner.health = LaunchHealth::Quit;
        // What the first page had to say may not have got through yet.
        if let Some(Err(error)) = owner.source.live().map(Updates::report_start) {
            let safe = crate::app_log::redact_private_paths(&error.to_string());
            stderr_line!("Cannot confirm the update: {safe}");
        }
        return;
    }
    if !owner.painted || !crate::engine::answered() {
        return;
    }
    owner.health = LaunchHealth::Quit;
    let Some(updates) = owner.source.live() else {
        return;
    };
    if let Err(error) = updates.report_start() {
        let safe = crate::app_log::redact_private_paths(&error.to_string());
        stderr_line!("Cannot confirm the update: {safe}");
    }
    if let Some(Err(error)) = updates.record_launch() {
        let safe = crate::app_log::redact_private_paths(&error.to_string());
        stderr_line!("Cannot record update launch: {safe}");
    }
}

/// The migration belongs to this launch. A failed restore or an early
/// quit drops the work without touching the previous installation.
pub(crate) fn after_next_import(cx: &mut App, cleanup: impl FnOnce(&mut App) + 'static) {
    if cx.has_global::<Owner>() {
        cx.global_mut::<Owner>().next_cleanup = Some(Box::new(cleanup));
    }
}

/// The one milestone of a usable start: a document's tile plan, an eligible
/// Start page, the Combine page, or a card about a file or its password has
/// painted. Only updater health can also be confirmed by an early quit.
pub(crate) fn page_ready(cx: &mut App) {
    if cx
        .try_global::<Owner>()
        .is_none_or(|owner| owner.health != LaunchHealth::Pending)
    {
        return;
    }
    cx.global_mut::<Owner>().confirm_page();
    if cx.global::<Owner>().notice != Notice::Off {
        cx.refresh_windows();
    }
    if let Some(cleanup) = cx.global_mut::<Owner>().next_cleanup.take() {
        cleanup(cx);
    }
    cx.defer(|cx| {
        confirm_start(cx);
        let owner = cx.global_mut::<Owner>();
        let result = owner.source.live().and_then(Updates::record_launch);
        match result {
            Some(Err(error)) => {
                let safe = crate::app_log::redact_private_paths(&error.to_string());
                stderr_line!("Cannot record update launch: {safe}");
                owner.failed(LastError {
                    key: "updates.installPreparationFailed",
                    version: None,
                    reason: format!("update launch health recording failed: {safe}"),
                    step: UpdateStep::Install,
                    occurred_at: local_time_now(),
                    retry: None,
                });
            }
            _ => return,
        }
        cx.refresh_windows();
    });
}

fn confirm_start(cx: &mut App) {
    let owner = cx.global_mut::<Owner>();
    let Some(confirm) = owner.source.live_mut().and_then(Updates::confirm_start) else {
        return;
    };
    let executor = cx.background_executor().clone();
    let timer = executor.clone();
    executor
        .spawn(async move {
            // A full disk, for one, can have room again later.
            let mut pause = Duration::from_secs(60);
            loop {
                match confirm() {
                    Ok(Some(PreviousHandoff::Finalizing)) => crate::app_log::info(
                        "the update is not confirmed yet, so the previous version is kept",
                    ),
                    Ok(Some(PreviousHandoff::Unsettled(error))) | Err(error) => {
                        let safe = crate::app_log::redact_private_paths(&error.to_string());
                        crate::app_log::error(&format!("cannot confirm the update: {safe}"));
                    }
                    Ok(_) => return,
                }
                timer.timer(pause).await;
                pause = (pause * 2).min(Duration::from_secs(60 * 60));
            }
        })
        .detach();
}

/// A setup was perhaps still at work when the app started. Once it has ended the
/// app says and does what it would have at the start.
fn look_again(look: updates::Look, cx: &mut App) {
    let executor = cx.background_executor().clone();
    let timer = executor.clone();
    let settled = executor.spawn(async move {
        let mut pause = Duration::from_secs(60);
        loop {
            match look() {
                Ok(Some(settled)) => return settled,
                Ok(None) => crate::app_log::info("a setup may still be at work on this app"),
                Err(error) => {
                    let safe = crate::app_log::redact_private_paths(&error.to_string());
                    crate::app_log::error(&format!("cannot read the last update: {safe}"));
                }
            }
            timer.timer(pause).await;
            pause = (pause * 2).min(Duration::from_secs(60 * 60));
        }
    });
    cx.spawn(async move |cx| {
        let settled = settled.await;
        cx.update(|cx| {
            let owner = cx.global_mut::<Owner>();
            let updates = owner.source.live_mut();
            let Some(report) = updates.and_then(|updates| updates.settle_handoff(settled)) else {
                return;
            };
            if let Some(detail) = report.previous_handoff.as_ref().and_then(handoff_detail) {
                crate::app_log::record_update_handoff(&detail);
            }
            let (kind, check_now) = (startup_report_error(report), wants_check(report));
            if let Some(kind) = kind {
                owner.failed(kind);
                cx.refresh_windows();
            }
            if check_now && supported(cx) {
                check(Origin::Auto, cx);
            }
        });
    })
    .detach();
}

/// Failed candidates need a forward repair immediately, and a restart that found
/// its release replaced owes the user the current one.
fn wants_check(report: &updates::StartupReport) -> bool {
    matches!(
        report.candidate,
        CandidateStatus::Tracked(CandidateHealth::Failing { .. })
    ) || report
        .previous_handoff
        .as_ref()
        .is_some_and(|previous| previous.problem() == Some(Problem::Changed))
}

pub(crate) fn supported(cx: &App) -> bool {
    cx.try_global::<Owner>()
        .is_some_and(|owner| !matches!(owner.summary(), StateSummary::Disabled))
}

pub(crate) fn accepting(cx: &App) -> bool {
    cx.try_global::<Owner>()
        .is_none_or(Owner::accepts_mutations)
}

/// True once preservation has settled and the update handoff is running
/// (`Rechecking`) or exiting (`Exiting`). Document, page, review, scan, and
/// inline-field edits are refused while sealed and reopen automatically as
/// soon as `Rechecking` ends without exiting.
pub(crate) fn sealed(cx: &App) -> bool {
    cx.try_global::<Owner>().is_some_and(|owner| {
        matches!(
            owner.summary(),
            StateSummary::Rechecking { .. } | StateSummary::Exiting { .. }
        )
    })
}

pub(crate) fn progress(cx: &App) -> Option<u8> {
    match cx.try_global::<Owner>()?.summary() {
        StateSummary::Downloading { percent, .. } => Some(percent),
        _ => None,
    }
}

pub(crate) fn background_download(cx: &App) -> bool {
    cx.try_global::<Owner>().is_some_and(|owner| {
        owner.check_origin == Origin::Auto
            && matches!(owner.summary(), StateSummary::Downloading { version, .. } if owner.automatic(&version))
    })
}

fn dismiss_notice(cx: &mut App) {
    cx.global_mut::<Owner>().notice = Notice::Off;
    cx.refresh_windows();
}

pub(crate) fn update_notice(window: &gpui::Window, cx: &App) -> Option<ToastItem> {
    let owner = cx.try_global::<Owner>()?;
    if owner.notice == Notice::Off || owner.health != LaunchHealth::Page {
        return None;
    }
    let shown = offer_frame(cx);
    let (version, restart) = match shown.as_ref()? {
        StateSummary::Ready { version } => (version, owner.automatic(version)),
        StateSummary::Available { version } if !owner.automatic(version) => (version, false),
        _ => return None,
    };
    let settings = cx.global::<Settings>();
    let offered = settings.update_offered(version);
    if owner.notice == Notice::Pending && (offered || !window.is_window_active()) {
        return None;
    }
    let strings = &settings.active.strings;
    let (title, action) = if restart {
        ("updates.readyNotice", "updates.restartNow")
    } else {
        ("updates.offerDescription", "settings.updates")
    };
    let title = strings.text(title).replace("{version}", version);
    let action = strings.text(action).to_owned();
    let remember = (!offered).then(|| version.clone());
    let accept = ToastAction::new("update-accept", action, move |_, cx| {
        if restart {
            perform_shown(Command::Install, &shown, cx);
        } else if shown == offer_frame(cx) {
            dismiss_notice(cx);
            session::show_updates(cx);
        }
    });
    let defer = strings.text("updates.deferAction").to_owned();
    let mut item = ToastItem::new("update-offer", ToastTone::Success, title)
        .lifetime(ToastLifetime::Persistent)
        .dismissible(false)
        .action(accept.primary())
        .action(ToastAction::new("update-later", defer, |_, cx| {
            dismiss_notice(cx)
        }));
    if let Some(version) = remember {
        item = item.on_shown(move |cx| {
            cx.global_mut::<Owner>().notice = Notice::Shown;
            Settings::remember_update_offer(version, cx);
        });
    }
    Some(item)
}

pub(crate) fn status_presentation(cx: &App) -> Option<StatusPresentation> {
    let owner = cx.try_global::<Owner>()?;
    let strings = &cx.global::<Settings>().active.strings;
    let state = owner.summary();
    let mut item = StatusPresentation {
        idle: false,
        label: String::new(),
        percent_label: None,
        tooltip: String::new(),
        icon: "ph:arrows-clockwise",
        tone: StatusTone::Muted,
        action: Some(StatusAction::Settings),
    };
    if let StateSummary::RateLimited(at) = &state
        && owner.check_origin != Origin::Auto
    {
        item.label = strings
            .text("updates.githubBusyStatus")
            .replace("{time}", at);
        item.tooltip = panel_status(cx)?.text;
        item.tone = StatusTone::Warning;
        return Some(item);
    }
    let failed_step = owner.last_error.as_ref().map(|error| error.step);
    let install_failed = failed_step == Some(UpdateStep::Install);
    let key = match &state {
        _ if owner.unread_failure && install_failed
            || owner.check_result.is_some()
                && !owner.checking_quietly()
                && matches!(failed_step, Some(UpdateStep::Download | UpdateStep::Verify)) =>
        {
            item.icon = "ph:warning";
            item.tone = StatusTone::Warning;
            "updates.errorTitle"
        }
        StateSummary::Checking if !owner.checking_quietly() => {
            item.action = None;
            "updates.checkingStatus"
        }
        StateSummary::Idle if owner.check_result.is_some() => {
            item.action = Some(StatusAction::Run(Command::Check));
            if let Some(error) = &owner.last_error {
                item.icon = "ph:warning";
                item.tone = StatusTone::Warning;
                item.tooltip = format_error_text(
                    error.key,
                    error.version.as_deref(),
                    Some(&error.reason),
                    strings,
                );
                "updates.checkFailedStatus"
            } else {
                "updates.upToDateTitle"
            }
        }
        StateSummary::Disabled if owner.last_error.is_none() => return None,
        StateSummary::Ready { version } if !install_failed && owner.automatic(version) => {
            item.tone = StatusTone::Primary;
            item.action = Some(StatusAction::Run(Command::Install));
            item.tooltip = strings
                .text("updates.toolbarReadyTooltip")
                .replace("{version}", version);
            "updates.restartStatus"
        }
        StateSummary::Available { .. } | StateSummary::Ready { .. } if !install_failed => {
            item.tone = StatusTone::Primary;
            "updates.availableTitle"
        }
        StateSummary::Downloading { percent, .. } if owner.check_origin != Origin::Auto => {
            item.action = Some(StatusAction::Run(Command::Cancel));
            item.percent_label = Some(strings.format_percent(i64::from(*percent)));
            item.tooltip = strings.text("common.cancel").to_owned();
            "updates.downloadingTitle"
        }
        StateSummary::Preserving { .. }
        | StateSummary::Rechecking { .. }
        | StateSummary::Exiting { .. } => {
            item.action = None;
            "updates.restartingStatus"
        }
        StateSummary::Held { .. } => "updates.restartHeldTitle",
        _ => {
            item.idle = true;
            item.label = format!("v{APP_VERSION}");
            item.action = Command::Check
                .enabled(cx)
                .then_some(StatusAction::Run(Command::Check));
            item.tooltip = strings.text(Command::Check.label(cx)).to_owned();
            return Some(item);
        }
    };
    item.label = strings.text(key).to_owned();
    if item.tooltip.is_empty() {
        item.tooltip.clone_from(&item.label);
    }
    Some(item)
}

pub(crate) fn viewed(cx: &mut App) {
    if std::mem::take(&mut cx.global_mut::<Owner>().unread_failure) {
        cx.refresh_windows();
    }
}

/// The text keys of a version that is ready.
struct Ready {
    description: &'static str,
    action: &'static str,
}

fn ready_texts(way: &Way) -> Ready {
    match way {
        Way::NewerCopy(_) => Ready {
            description: "updates.newerCopyDescription",
            action: "updates.openNewerCopyAction",
        },
        Way::CopyDidNotStart { .. } => Ready {
            description: "updates.copyNotStartedDescription",
            action: "updates.openAgainAction",
        },
        Way::Administrator => Ready {
            description: "updates.administratorReadyDescription",
            action: "updates.quitAndOpenAction",
        },
        Way::Itself | Way::Offered { .. } | Way::ForMe => Ready {
            description: "updates.readyDescription",
            action: "updates.restartStatus",
        },
    }
}

/// What [`Ready::description`] says about `version`.
fn ready_text(way: &Way, version: &str, strings: &Strings) -> String {
    let text = offer_text(ready_texts(way).description, version, strings);
    match way {
        Way::CopyDidNotStart { folder, .. } => text.replace(
            "{folder}",
            &crate::app_log::redact_private_paths(&folder.to_string_lossy()),
        ),
        _ => text,
    }
}

fn way(cx: &App) -> &Way {
    cx.try_global::<Owner>().map_or(&Way::Itself, Owner::way)
}

/// What an offer says that this installation cannot take by itself.
fn blocked_offer(owner: &Owner, state: &StateSummary, strings: &Strings) -> Option<String> {
    let StateSummary::Available { version } = state else {
        return None;
    };
    let problem = owner.obstacle()?.problem;
    let text = if let Way::Offered { administrator } = owner.way() {
        let everyone = match administrator {
            Administrator::Guided { .. } => strings
                .text("updates.installForEveryoneDescription")
                .to_owned(),
            Administrator::InFolder(folder) => {
                strings.text("updates.installInFolderDescription").replace(
                    "{folder}",
                    &crate::app_log::redact_private_paths(&folder.to_string_lossy()),
                )
            }
        };
        format!(
            "{} {everyone}",
            strings.text("updates.installForMeDescription")
        )
    } else {
        strings
            .text(blocked_install(problem).0)
            .replace("{version}", version)
    };
    if problem == Problem::ByHand {
        return Some(text);
    }
    let offer = strings
        .text("updates.offerDescription")
        .replace("{version}", version);
    Some(format!("{offer} {text}"))
}

/// What accepting an offer does.
pub(crate) fn offer(cx: &App) -> Command {
    cx.try_global::<Owner>().map_or(Command::Download, taking)
}

fn taking(owner: &Owner) -> Command {
    match (owner.obstacle(), owner.way()) {
        (
            Some(_),
            Way::Offered {
                administrator: Administrator::Guided { first: true },
            },
        ) => Command::DownloadForAdministrator,
        (Some(_), Way::Offered { .. }) => Command::DownloadForMe,
        (Some(_), _) => Command::DownloadPage,
        (None, _) => Command::Download,
    }
}

/// The other way, where there are two.
pub(crate) fn second_offer(cx: &App) -> Option<Command> {
    let owner = cx.try_global::<Owner>()?;
    if owner
        .last_error
        .as_ref()
        .is_some_and(|error| error.retry == Some(Command::DownloadPage))
        && Command::Install.enabled(cx)
    {
        return Some(Command::DownloadPage);
    }
    second_way(owner)
}

fn second_way(owner: &Owner) -> Option<Command> {
    match owner.way() {
        Way::Offered {
            administrator: Administrator::Guided { first },
        } => Some(if *first {
            Command::DownloadForMe
        } else {
            Command::DownloadForAdministrator
        }),
        Way::CopyDidNotStart { .. } => Some(Command::DownloadPage),
        _ => None,
    }
}

pub(crate) fn panel_status(cx: &App) -> Option<PanelStatus> {
    let owner = cx.try_global::<Owner>()?;
    let strings = &cx.global::<Settings>().active.strings;
    if let StateSummary::RateLimited(at) = owner.summary() {
        return Some(PanelStatus {
            text: strings.text("updates.githubBusy").replace("{time}", &at),
            detail: None,
            error: true,
        });
    }
    if let Some(error) = &owner.last_error
        && !matches!(owner.summary(), StateSummary::Checking)
    {
        return Some(PanelStatus {
            text: format_error_text(
                error.key,
                error.version.as_deref(),
                Some(&error.reason),
                strings,
            ),
            detail: Some(format_error_details(
                &error.reason,
                error.version.as_deref(),
                error.step,
                &error.occurred_at,
            )),
            error: true,
        });
    }
    let state = owner.summary();
    let mut detail = None;
    let text = match &state {
        StateSummary::Checking if !owner.checking_quietly() => {
            strings.text("updates.checkingStatus").to_owned()
        }
        StateSummary::Stopping => strings.text("assistant.stopping").to_owned(),
        StateSummary::Downloading { version, percent } => strings
            .text("updates.downloadingDescription")
            .replace("{version}", version)
            .replace("{percent}", &percent.to_string()),
        StateSummary::Preserving { .. }
        | StateSummary::Rechecking { .. }
        | StateSummary::Exiting { .. } => strings.text("updates.restartingStatus").to_owned(),
        StateSummary::Held { key, .. } => strings.text(key).to_owned(),
        StateSummary::Ready { version } => ready_text(owner.way(), version, strings),
        StateSummary::Available { version } => {
            detail = owner
                .obstacle()
                .map(|b| crate::app_log::redact_private_paths(b.detail.trim()));
            blocked_offer(owner, &state, strings)
                .unwrap_or_else(|| offer_text("updates.offerDescription", version, strings))
        }
        _ => format_up_to_date_description(owner.last_up_to_date.as_ref()?, strings),
    };
    Some(PanelStatus {
        text,
        detail,
        error: matches!(state, StateSummary::Held { .. }),
    })
}

pub(crate) fn details_open(cx: &App) -> bool {
    cx.try_global::<Owner>()
        .is_some_and(|owner| owner.details_open)
}

pub(crate) fn toggle_details(cx: &mut App) {
    if cx.has_global::<Owner>() {
        let owner = cx.global_mut::<Owner>();
        owner.details_open = !owner.details_open;
        cx.refresh_windows();
    }
}

pub(crate) fn is_checking(cx: &App) -> bool {
    cx.try_global::<Owner>()
        .is_some_and(|owner| matches!(owner.summary(), StateSummary::Checking))
}

pub(crate) fn format_error_text(
    key: &'static str,
    version: Option<&str>,
    reason: Option<&str>,
    strings: &Strings,
) -> String {
    let template = strings.text(key);
    let text = match version {
        Some(version) => template.replace("{version}", version),
        None => template.to_owned(),
    };
    // The reason of `updates.copyKept` is the path and nothing else.
    text.replace("{path}", reason.unwrap_or_default().trim())
}

pub(crate) fn format_up_to_date_description(status: &UpToDateStatus, strings: &Strings) -> String {
    match status {
        UpToDateStatus::Current { version } => strings
            .text("updates.upToDateDescription")
            .replace("{version}", version),
        UpToDateStatus::OlderPublished { latest } => strings
            .text("updates.noNewerVersionWithLatestDescription")
            .replace("{version}", latest),
        UpToDateStatus::NoPublished => strings.text("updates.noNewerVersionDescription").to_owned(),
    }
}

/// A text about the offered or downloaded `version`. EVB Viewer Next offers
/// two things: a newer Next, and EVB Viewer to replace it.
pub(crate) fn offer_text(key: &'static str, version: &str, strings: &Strings) -> String {
    offer_text_in(Identity::THIS_BUILD, key, version, strings)
}

fn successor(running: Identity, version: &str) -> bool {
    running == Identity::Next
        && ReleaseTag::parse_version(version).is_some_and(|tag| tag.channel() == Channel::Stable)
}

fn offer_text_in(running: Identity, key: &'static str, version: &str, strings: &Strings) -> String {
    let successor = successor(running, version);
    let key = match key {
        "updates.availableTitle" if successor => "nextImport.movedTitle",
        "updates.availableDescription" | "updates.offerDescription" if successor => {
            "updates.successorDescription"
        }
        "updates.readyDescription" if successor => "updates.successorReadyDescription",
        key => key,
    };
    strings.text(key).replace("{version}", version)
}

const OCCUPIED: &str = "EVB Viewer is running";

fn event_failure_info(
    event: &Event,
    state: &StateSummary,
    was_download: bool,
    was_installing: bool,
    offered_version: Option<&str>,
) -> Option<(UpdateStep, Option<String>, String)> {
    let offered = || {
        offered_version.map(str::to_owned).or_else(|| match state {
            StateSummary::Available { version }
            | StateSummary::Downloading { version, .. }
            | StateSummary::Ready { version }
            | StateSummary::Preserving { version }
            | StateSummary::Held { version, .. }
            | StateSummary::Rechecking { version }
            | StateSummary::Exiting { version } => Some(version.clone()),
            _ => None,
        })
    };
    match event {
        Event::NoFeed(tag) => Some((
            UpdateStep::Check,
            Some(tag.version().to_owned()),
            format!("no update feed published for release {}", tag.version()),
        )),
        Event::Suppressed => {
            let version = offered();
            let reason = match &version {
                Some(v) => {
                    format!("release {v} is suppressed after previous failed update attempts")
                }
                None => "release is suppressed after previous failed update attempts".to_owned(),
            };
            Some((UpdateStep::Install, version, reason))
        }
        Event::CopyKept(copy) => Some((
            UpdateStep::Install,
            offered(),
            format!("a copy of EVB Viewer is kept at {}", copy.display()),
        )),
        Event::InstallFailed(reason) | Event::Unsettled(reason) => {
            Some((UpdateStep::Install, offered(), reason.clone()))
        }
        Event::Occupied => Some((UpdateStep::Install, offered(), OCCUPIED.to_owned())),
        Event::InstallBlocked(problem, reason) => Some((
            UpdateStep::Install,
            offered(),
            format!("{problem:?}: {reason}"),
        )),
        Event::Refused(refusal) => Some((
            refusal_step(refusal, was_download, was_installing),
            offered(),
            refusal.to_string(),
        )),
        _ => None,
    }
}

fn handle_event(
    event: Event,
    origin: Origin,
    download: bool,
    installing: bool,
    skipped: bool,
    version: Option<String>,
    cx: &mut App,
) {
    let retry = cx.global_mut::<Owner>().quota_until.take().is_some();
    if !retry
        && !download
        && !installing
        && let Event::Refused(Refusal::RateLimited(reset)) = &event
        && let Ok(delay) = reset.duration_since(SystemTime::now())
        && !delay.is_zero()
        && delay <= Duration::from_secs(3600)
    {
        let timer = cx.background_executor().timer(delay);
        let task = cx.spawn(async move |cx| {
            timer.await;
            cx.update(|cx| {
                cx.global_mut::<Owner>().check_result = None;
                check(cx.global::<Owner>().check_origin, cx);
            });
        });
        let owner = cx.global_mut::<Owner>();
        let minute = jiff::TimestampRound::new()
            .smallest(jiff::Unit::Minute)
            .mode(jiff::RoundMode::Ceil);
        let local = jiff::Timestamp::try_from(*reset)
            .unwrap()
            .round(minute)
            .unwrap()
            .to_zoned(jiff::tz::TimeZone::system());
        owner.quota_until = Some(local.strftime("%H:%M").to_string());
        owner.check_result = Some(task);
        cx.refresh_windows();
        return;
    }
    let result = (origin != Origin::Auto
        && !installing
        && (matches!(event, Event::Refused(_))
            || !download && matches!(event, Event::UpToDate(_) | Event::NoFeed(_))))
    .then(|| {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            cx.update(|cx| {
                cx.global_mut::<Owner>().check_result = None;
                cx.refresh_windows();
            });
        })
    });
    let owner = cx.global_mut::<Owner>();
    owner.check_result = result;
    owner.waiting = None;
    if origin != Origin::Auto || skipped {
        owner.notice = Notice::Off;
    } else if owner.notice == Notice::Off && matches!(event, Event::Available | Event::Ready) {
        owner.notice = Notice::Pending;
    }
    let state = owner.summary();
    if !owner.unread_failure
        && matches!(event, Event::Available | Event::Ready | Event::UpToDate(_))
    {
        owner.last_error = None;
        owner.details_open = false;
    }
    let failure = |key, reason, step, retry| LastError {
        key,
        reason,
        step,
        retry,
        version: version.clone(),
        occurred_at: local_time_now(),
    };
    match event {
        Event::Stale | Event::Exit => return,
        Event::Available | Event::Ready if skipped && origin != Origin::Manual => {
            owner.dismiss_offer();
        }
        Event::Available => {
            let StateSummary::Available { version: offered } = state else {
                return;
            };
            if owner.automatic(&offered) {
                let follow = installing
                    && origin != Origin::Auto
                    && version.as_deref().is_some_and(|previous| {
                        !successor(Identity::THIS_BUILD, previous)
                            && ReleaseTag::parse_version(&offered)
                                > ReleaseTag::parse_version(previous)
                    });
                if download || origin == Origin::Continue {
                    // The replacement changed again. Wait for the next regular check.
                    owner.dismiss_offer();
                } else {
                    perform(Command::Download, cx);
                    cx.global_mut::<Owner>().check_origin =
                        if follow { Origin::Continue } else { origin };
                }
            }
        }
        Event::Ready => {
            if download
                && origin == Origin::Continue
                && matches!(state, StateSummary::Ready {ref version} if owner.automatic(version))
            {
                perform(Command::Install, cx);
                cx.global_mut::<Owner>().check_origin = Origin::Continue;
            } else if !skipped
                && let StateSummary::Ready { version } = state
                && owner.automatic(&version)
                && owner.source.live().is_none_or(Updates::unattended)
                && owner.idle_seconds().is_some()
                && ReleaseTag::parse_version(&version) > owner.attempted
            {
                owner.notice = Notice::Off;
                let wait = cx.spawn(async move |cx| {
                    let mut refused = None;
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_secs(60))
                            .await;
                        cx.update(|cx| restart_when_idle(&mut refused, cx));
                    }
                });
                cx.global_mut::<Owner>().waiting = Some(wait);
            }
        }
        Event::Refused(_) if download && origin == Origin::Auto => {
            owner.dismiss_offer();
        }
        Event::UpToDate(_) | Event::Suppressed | Event::Refused(_) | Event::NoFeed(_)
            if origin == Origin::Auto => {}
        Event::UpToDate(latest) => {
            owner.last_up_to_date = Some(UpToDateStatus::from_latest(latest.as_ref(), APP_VERSION));
        }
        Event::NoFeed(_) if download || installing => {
            owner.last_up_to_date = Some(UpToDateStatus::NoPublished)
        }
        Event::NoFeed(tag) => owner.failed(failure(
            "updates.feedUnavailable",
            format!("no update feed published for release {}", tag.version()),
            UpdateStep::Check,
            None,
        )),
        Event::Suppressed => owner.failed(failure(
            "updates.installSuppressed",
            "release suppressed after failed update attempts".into(),
            UpdateStep::Install,
            None,
        )),
        Event::CopyKept(path) => owner.failed(failure(
            "updates.copyKept",
            path.display().to_string(),
            UpdateStep::Install,
            None,
        )),
        Event::InstallFailed(reason) | Event::Unsettled(reason) => owner.failed(failure(
            "updates.installFailed",
            reason,
            UpdateStep::Install,
            Some(Command::Check),
        )),
        Event::Occupied => owner.failed(failure(
            "updates.successorOccupied",
            OCCUPIED.into(),
            UpdateStep::Install,
            Some(Command::Install),
        )),
        Event::InstallBlocked(problem, reason) => {
            let (key, retry) = blocked_install(problem);
            owner.failed(failure(key, reason, UpdateStep::Install, Some(retry)));
        }
        Event::Refused(refusal) => {
            let retry = match state {
                StateSummary::Available { .. } => Some(Command::Download),
                StateSummary::Ready { .. } => Some(Command::Install),
                StateSummary::Idle => Some(Command::Check),
                _ => None,
            };
            let key = match Problem::from(&refusal) {
                problem @ (Problem::Network | Problem::Busy) => blocked_install(problem).0,
                problem @ (Problem::NoSpace | Problem::Unverified) if download || installing => {
                    blocked_install(problem).0
                }
                _ if installing => "updates.installPreparationFailed",
                _ if download => "updates.downloadFailed",
                _ => "updates.checkFailed",
            };
            owner.failed(failure(
                key,
                refusal.to_string(),
                refusal_step(&refusal, download, installing),
                retry,
            ));
        }
    }
    cx.refresh_windows();
}

pub(crate) fn held(cx: &App) -> bool {
    cx.try_global::<Owner>()
        .is_some_and(|owner| matches!(owner.summary(), StateSummary::Held { .. }))
}

pub(crate) fn exiting(cx: &App) -> bool {
    cx.try_global::<Owner>()
        .is_some_and(|owner| matches!(owner.summary(), StateSummary::Exiting { .. }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Check,
    Download,
    /// The same into the copy that this user has alone.
    DownloadForMe,
    /// The disk image instead, which an administrator installs by hand.
    DownloadForAdministrator,
    /// Opens the release in the browser, for an install by hand.
    DownloadPage,
    Skip,
    Install,
    Cancel,
}

impl Command {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 8] = [
        Self::Check,
        Self::Download,
        Self::DownloadForMe,
        Self::DownloadForAdministrator,
        Self::DownloadPage,
        Self::Skip,
        Self::Install,
        Self::Cancel,
    ];

    pub(crate) fn label(self, cx: &App) -> &'static str {
        let owner = cx.global::<Owner>();
        if self == Self::Download
            && owner
                .last_error
                .as_ref()
                .is_some_and(|e| e.retry == Some(self))
        {
            return "updates.retryStatus";
        }
        if self == Self::Install {
            return ready_texts(owner.way()).action;
        }
        self.default_label()
    }

    fn default_label(self) -> &'static str {
        match self {
            Self::Check => "settings.checkForUpdates",
            Self::Download => "updates.downloadAction",
            Self::DownloadForMe => "updates.installForMeAction",
            Self::DownloadForAdministrator => "updates.installWithAdministratorAction",
            Self::DownloadPage => "updates.downloadPageAction",
            Self::Skip => "updates.skipAction",
            Self::Install => "updates.restartStatus",
            Self::Cancel => "common.cancel",
        }
    }

    /// The way around missing rights that this command takes.
    fn way(self) -> Option<Way> {
        match self {
            Self::DownloadForMe => Some(Way::ForMe),
            Self::DownloadForAdministrator => Some(Way::Administrator),
            _ => None,
        }
    }

    pub(crate) fn enabled(self, cx: &App) -> bool {
        cx.try_global::<Owner>().is_some_and(|owner| {
            !owner.changing
                && !(self == Self::Download && owner.obstacle().is_some())
                && (self.way().is_none()
                    || taking(owner) == self
                    || second_way(owner) == Some(self))
                && (self.admitted_summary(&owner.summary())
                    || self == Self::Check && owner.checking_quietly())
        })
    }

    #[cfg(test)]
    fn admitted(self, state: &State) -> bool {
        self.admitted_summary(&StateSummary::from(state))
    }

    fn admitted_summary(self, state: &StateSummary) -> bool {
        use StateSummary::*;
        match self {
            Self::Check => matches!(state, Idle | Available { .. } | Suppressed),
            Self::Download | Self::DownloadForMe | Self::DownloadForAdministrator => {
                matches!(state, Available { .. })
            }
            Self::DownloadPage | Self::Skip => {
                matches!(state, Available { .. } | Ready { .. } | Held { .. })
            }
            Self::Install => matches!(state, Ready { .. } | Held { .. }),
            Self::Cancel => matches!(
                state,
                Checking | Downloading { .. } | Preserving { .. } | Held { .. } | Rechecking { .. }
            ),
        }
    }
}

/// The version and action phase actually painted in this window.
pub(crate) fn offer_frame(cx: &App) -> Option<StateSummary> {
    use StateSummary::{Available, Held, Ready};
    cx.try_global::<Owner>()
        .map(Owner::summary)
        .filter(|s| matches!(s, Available { .. } | Ready { .. } | Held { .. }))
}

pub(crate) fn perform_shown(command: Command, shown: &Option<StateSummary>, cx: &mut App) {
    if &offer_frame(cx) == shown {
        perform(command, cx);
    }
}

pub(crate) fn perform(command: Command, cx: &mut App) {
    if !command.enabled(cx) {
        return;
    }
    if command == Command::Install {
        cx.global_mut::<Owner>().check_origin = Origin::Manual;
    }
    if command == Command::Check
        && matches!(cx.global::<Owner>().summary(), StateSummary::RateLimited(_))
    {
        cx.global_mut::<Owner>().check_origin = Origin::Manual;
        cx.refresh_windows();
        return;
    }
    if command.way().is_some() || matches!(command, Command::Install | Command::DownloadPage) {
        cx.global_mut::<Owner>().notice = Notice::Off;
    }
    // Keep following Nightly after crossing to a Stable with no previous choice.
    if command == Command::Install
        && nightly_choice(cx) == Some(true)
        && cx.global::<Settings>().native_nightly().is_none()
        && let StateSummary::Ready { version } | StateSummary::Held { version, .. } =
            cx.global::<Owner>().summary()
        && ReleaseTag::parse_version(&version).is_some_and(|tag| tag.channel() == Channel::Stable)
    {
        return save_choice(UpdateEdit::Nightly(true), Some(Command::Install), cx);
    }
    #[cfg(test)]
    if let Source::Mock(mock) = &mut cx.global_mut::<Owner>().source {
        mock.performed.push(command);
        let owner = cx.global_mut::<Owner>();
        match command {
            Command::Check => {
                owner.check_origin = Origin::Manual;
                owner.check_result = None;
                owner.last_up_to_date = None;
                owner.last_error = None;
                if let Source::Mock(mock) = &mut owner.source {
                    mock.state = StateSummary::Checking;
                }
            }
            Command::Download | Command::DownloadForMe | Command::DownloadForAdministrator => {
                owner.last_up_to_date = None;
                owner.last_error = None;
                if let Source::Mock(mock) = &mut owner.source
                    && let StateSummary::Available { version } = &mock.state
                {
                    mock.state = StateSummary::Downloading {
                        version: version.clone(),
                        percent: 0,
                    };
                }
            }
            Command::DownloadPage => {}
            Command::Skip => {
                owner.last_error = None;
                if let Source::Mock(mock) = &mut owner.source {
                    mock.state = StateSummary::Idle;
                }
            }
            Command::Install => {
                owner.last_error = None;
                if let Source::Mock(mock) = &mut owner.source
                    && let StateSummary::Ready { version } | StateSummary::Held { version, .. } =
                        &mock.state
                {
                    mock.state = StateSummary::Preserving {
                        version: version.clone(),
                    };
                }
            }
            Command::Cancel => {
                owner.last_error = None;
                let mut clear_restart = false;
                if let Source::Mock(mock) = &mut owner.source {
                    clear_restart = matches!(
                        mock.state,
                        StateSummary::Preserving { .. }
                            | StateSummary::Held { .. }
                            | StateSummary::Rechecking { .. }
                    );
                    mock.state = match &mock.state {
                        StateSummary::Preserving { version }
                        | StateSummary::Held { version, .. } => StateSummary::Ready {
                            version: version.clone(),
                        },
                        _ => StateSummary::Idle,
                    };
                }
                if clear_restart {
                    session::clear_update_restart(cx);
                }
            }
        }
        cx.refresh_windows();
        return;
    }
    match command {
        Command::Check => check(Origin::Manual, cx),
        // The offer stays, because nobody knows whether the user installed it.
        Command::DownloadPage => {
            let owner = cx.global_mut::<Owner>();
            let page = owner.source.live().and_then(Updates::release_page);
            if let Some(page) = page {
                cx.open_url(&page);
            }
        }
        Command::Skip => {
            let tag = {
                let owner = cx.global::<Owner>();
                let Some(updates) = owner.source.live() else {
                    return;
                };
                match updates.state() {
                    State::Available(offer, _) => offer.tag.clone(),
                    State::Ready(tag) | State::Held { tag, .. } => tag.clone(),
                    _ => return,
                }
            };
            save_choice(UpdateEdit::Skip(tag), None, cx);
        }
        Command::Download | Command::DownloadForMe | Command::DownloadForAdministrator => {
            // At most one message per whole percentage. The owner rejects
            // late reports from a cancelled download, including same-tag retries.
            let (tx, mut rx) = mpsc::unbounded();
            let job = {
                let owner = cx.global_mut::<Owner>();
                let Some(updates) = owner.source.live_mut() else {
                    return;
                };
                let report = move |progress| {
                    let _ = tx.unbounded_send(progress);
                };
                match command.way() {
                    Some(way) => updates.download_by(way, report),
                    None => updates.download(report),
                }
            };
            if let Some(job) = job {
                let owner = cx.global_mut::<Owner>();
                owner.check_origin = Origin::Manual;
                owner.last_up_to_date = None;

                cx.spawn(async move |cx| {
                    while let Some(progress) = rx.next().await {
                        cx.update(|cx| {
                            let owner = cx.global_mut::<Owner>();
                            let advanced = owner
                                .source
                                .live_mut()
                                .is_some_and(|updates| updates.advance(progress));
                            if advanced {
                                cx.refresh_windows();
                            }
                        });
                    }
                })
                .detach();
                run(job, cx);
            }
        }
        Command::Install => begin_install(cx),
        Command::Cancel => {
            let owner = cx.global_mut::<Owner>();
            if let Some(updates) = owner.source.live_mut() {
                let cancelled_check = updates.cancel_check();
                let cancelled_install = !cancelled_check && updates.cancel_install();
                if cancelled_check || cancelled_install {
                    owner.last_error = None;
                    if cancelled_install {
                        session::clear_update_restart(cx);
                    }
                }
            }
        }
    }
    cx.refresh_windows();
}

fn check(origin: Origin, cx: &mut App) {
    let nightly = nightly_choice(cx).and(cx.global::<Settings>().native_nightly());
    let skipped = cx.global::<Settings>().skipped_version().map(str::to_owned);
    let owner = cx.global_mut::<Owner>();
    if matches!(owner.summary(), StateSummary::RateLimited(_)) {
        return;
    }
    // The running check answers the user, a second one would tell no more.
    let taken_over = origin == Origin::Manual && owner.checking_quietly();
    let (started, job) = match &mut owner.source {
        Source::Live(updates) => {
            updates.set_native_nightly(nightly);
            updates.set_skipped(skipped);
            let job = updates.check();
            (job.is_some(), job)
        }
        #[cfg(test)]
        Source::Mock(mock) => {
            let can_start = Command::Check.admitted_summary(&mock.state);
            if can_start {
                mock.state = StateSummary::Checking;
                mock.performed.push(Command::Check);
            }
            (can_start, None)
        }
    };
    if taken_over || started {
        let owner = cx.global_mut::<Owner>();
        owner.check_origin = origin;
        owner.check_result = None;
        owner.last_up_to_date = None;

        // Automatic polls bypass perform(), so invalidate the status
        // presentation as soon as this check has been admitted.
        cx.refresh_windows();
        if let Some(job) = job {
            run(job, cx);
        }
    }
}

pub(crate) fn nightly_choice(cx: &App) -> Option<bool> {
    #[cfg(test)]
    if let Some(Owner {
        source: Source::Mock(mock),
        ..
    }) = cx.try_global::<Owner>()
    {
        return mock
            .native_build
            .map(|running| cx.global::<Settings>().native_nightly().unwrap_or(running));
    }
    if !cfg!(target_os = "macos") || Identity::THIS_BUILD != Identity::Stable {
        return None;
    }
    Some(cx.global::<Settings>().native_nightly().unwrap_or_else(|| {
        ReleaseTag::this_build().is_some_and(|tag| tag.channel() == Channel::Nightly)
    }))
}

pub(crate) fn can_choose(cx: &App) -> bool {
    Command::Skip.enabled(cx)
        || Command::Check.enabled(cx)
        || Command::Cancel.enabled(cx) && (is_checking(cx) || background_download(cx))
}

pub(crate) fn choose_nightly(on: bool, cx: &mut App) {
    if can_choose(cx) && nightly_choice(cx) == Some(!on) {
        save_choice(UpdateEdit::Nightly(on), Some(Command::Check), cx);
    }
}

/// A cancelled staging job must release its lock before the next check.
/// A handoff past the commit point can only be superseded if it returns.
pub(crate) fn choice_changed(cx: &mut App) {
    if !supported(cx) {
        return;
    }
    perform(Command::Cancel, cx);
    cx.global_mut::<Owner>().dismiss_offer();
    let owner = cx.global_mut::<Owner>();
    owner.last_up_to_date = None;

    let ready = Command::Check.enabled(cx);
    cx.global_mut::<Owner>().recheck_choice = !ready;
    if ready {
        check(Origin::Auto, cx);
    } else {
        cx.refresh_windows();
    }
}

fn save_choice(edit: UpdateEdit, next: Option<Command>, cx: &mut App) {
    let shown = offer_frame(cx);
    cx.global_mut::<Owner>().changing = true;
    cx.refresh_windows();
    let saved = Settings::save_update(edit, cx);
    cx.spawn(async move |cx| {
        let committed = if let Some(done) = saved {
            done.await == Ok(true)
        } else {
            false
        };
        cx.update(|cx| {
            let owner = cx.global_mut::<Owner>();
            owner.changing = false;
            if owner.recheck_choice || (committed && next == Some(Command::Check)) {
                choice_changed(cx);
            } else if committed && next == Some(Command::Install) {
                let origin = owner.check_origin;
                perform_shown(Command::Install, &shown, cx);
                cx.global_mut::<Owner>().check_origin = origin;
            } else if committed {
                cx.global_mut::<Owner>().dismiss_offer();
            } else {
                let reason = "could not save update preference".to_owned();
                crate::app_log::error(&reason);
                owner.failed(LastError {
                    key: "errors.settings.save",
                    version: match shown {
                        Some(StateSummary::Ready { version }) => Some(version),
                        _ => None,
                    },
                    reason,
                    step: UpdateStep::Check,
                    occurred_at: local_time_now(),
                    retry: next.filter(|command| *command == Command::Install),
                });
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

pub(super) fn begin_shutdown(cx: &mut App) -> Option<updates::Settlement> {
    if !cx.has_global::<Owner>() {
        return None;
    }
    let updates = cx.global_mut::<Owner>().source.live_mut()?;
    let restarting = !updates.accepts_mutations();
    let wait = updates.begin_shutdown();
    if restarting && updates.accepts_mutations() {
        session::clear_update_restart(cx);
    }
    wait
}

pub(crate) fn interrupt_install(cx: &mut App) {
    if !accepting(cx) {
        perform(Command::Cancel, cx);
    }
}

pub(crate) fn cancel_restart(cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let owner = cx.global_mut::<Owner>();
    let cancelled = owner.source.live_mut().is_some_and(Updates::cancel_install);
    if cancelled {
        cx.refresh_windows();
    }
}

pub(crate) fn workspace_settled(cx: &App) -> bool {
    cx.global::<Settings>().settled()
        && !cx.global::<Workspace>().presenting
        && super::pending(cx) == 0
}

/// `refused`: when the reader last had something to lose. The quiet time counts from there.
fn restart_when_idle(refused: &mut Option<Instant>, cx: &mut App) {
    const QUIET_SECONDS: f64 = 300.;
    let now = cx.background_executor().now();
    let Some(background) = session::idle_restart_background(cx) else {
        *refused = Some(now);
        return;
    };
    let owner = cx.global::<Owner>();
    if owner.health == LaunchHealth::Page
        && matches!(owner.summary(), StateSummary::Ready { .. })
        && Command::Install.enabled(cx)
        && owner.idle_seconds().is_some_and(|s| s >= QUIET_SECONDS)
        && refused.is_none_or(|at| (now - at).as_secs_f64() >= QUIET_SECONDS)
        && workspace_settled(cx)
    {
        perform(Command::Install, cx);
        let owner = cx.global_mut::<Owner>();
        owner.check_origin = Origin::Auto;
        owner.background = background;
    }
}

fn begin_install(cx: &mut App) {
    let ticket = {
        let owner = cx.global_mut::<Owner>();
        let Some(updates) = owner.source.live_mut() else {
            return;
        };
        updates.begin_install()
    };
    let Some(ticket) = ticket else {
        return;
    };
    let owner = cx.global_mut::<Owner>();
    owner.last_error = None;
    // Leave the initiating viewer's update before reading every window.
    cx.defer(move |cx| {
        if !ticket.live() {
            return;
        }
        if !workspace_settled(cx) {
            finish_preservation(ticket, Err(session::restart_hold_key(cx)), cx);
            return;
        }
        session::begin_update_restart(
            move |written, cx| finish_preservation(ticket, written, cx),
            cx,
        );
    });
}

fn finish_preservation(
    mut ticket: updates::PreservationTicket,
    written: Result<(), &'static str>,
    cx: &mut App,
) {
    let result = match written {
        Ok(()) if workspace_settled(cx) && !session::is_changing(cx) => Ok(()),
        _ if cx.global::<Settings>().refusal_unsaved() => Err("errors.settings.refusalNotKept"),
        Err(key) => Err(key),
        Ok(()) => Err(session::restart_hold_key(cx)),
    };
    let owner = cx.global_mut::<Owner>();
    let automatic = owner.automatic_restart();
    let Some(updates) = owner.source.live_mut() else {
        return;
    };
    ticket.automatic = automatic;
    match updates.preservation_finished(ticket, result) {
        InstallStep::Stale => return,
        InstallStep::Held => {
            session::clear_update_restart(cx);
            if automatic.is_none() {
                session::present_restart_held(cx);
            }
        }
        InstallStep::Recheck(job) => {
            owner.waiting = None;
            if let State::Rechecking(tag) = updates.state() {
                owner.attempted = Some(tag.clone());
            }
            session::seal_for_update_restart(cx);
            let (tx, mut rx) = mpsc::unbounded();
            job.when_cancel_changes(move || {
                let _ = tx.unbounded_send(());
            });
            cx.spawn(async move |cx| {
                while rx.next().await.is_some() {
                    cx.update(|cx| {
                        if cx.global::<Owner>().recheck_choice && Command::Cancel.enabled(cx) {
                            choice_changed(cx);
                        }
                        cx.refresh_windows();
                    });
                }
            })
            .detach();
            run(job, cx);
        }
    }
    cx.refresh_windows();
}

fn format_failure_log_line(
    origin: Origin,
    step: UpdateStep,
    version: Option<&str>,
    reason: &str,
) -> String {
    let origin_label = match origin {
        Origin::Auto => "auto",
        Origin::Manual | Origin::Continue => "manual",
    };
    let offered_label = version.unwrap_or("none");
    let safe_reason = crate::app_log::redact_private_paths(reason.trim());
    format!(
        "update {origin_label} {} failed (running={APP_VERSION}, offered={offered_label}): {safe_reason}",
        step.as_str()
    )
}

/// Whether the result is shown depends on who wants it when it arrives.
fn run(job: Job, cx: &mut App) {
    let (request, ready) = futures::channel::oneshot::channel();
    let work = cx.background_executor().spawn(async move {
        job.run_with(move |decision| {
            let _ = request.send(decision);
        })
    });
    cx.spawn(async move |cx| {
        if let Ok(decision) = ready.await {
            cx.update(|cx| {
                if let Some(updates) = cx
                    .try_global::<Owner>()
                    .and_then(|owner| owner.source.live())
                {
                    updates.authorize(decision);
                }
            });
        }
        let completion = work.await;
        cx.update(|cx| {
            let Some(origin) = cx.try_global::<Owner>().map(|owner| owner.check_origin) else {
                return;
            };
            let owner = cx.global_mut::<Owner>();
            let Some(updates) = owner.source.live_mut() else {
                return;
            };
            let download = matches!(updates.state(), State::Downloading { .. });
            let installing = matches!(updates.state(), State::Rechecking(_));
            let prior_version = match updates.state() {
                State::Downloading { tag, .. } | State::Rechecking(tag) | State::Ready(tag) => {
                    Some(tag.version().to_owned())
                }
                State::Available(offer, _) => Some(offer.tag.version().to_owned()),
                _ => None,
            };
            let event = updates.finish(completion);
            let cohort = updates.cohort().map(str::to_owned);
            let state_summary = StateSummary::from(updates.state());
            let offer_tag = match updates.state() {
                State::Available(offer, _) => Some(offer.tag.clone()),
                State::Ready(tag) => Some(tag.clone()),
                _ => None,
            };
            let offered_version = match updates.state() {
                State::Suppressed(version) => Some(version.clone()),
                _ => offer_tag
                    .as_ref()
                    .map(|tag| tag.version().to_owned())
                    .or_else(|| prior_version.clone()),
            };
            let skipped = offer_tag
                .as_ref()
                .is_some_and(|tag| cx.global::<Settings>().skipped(tag));
            if cx.global::<Owner>().recheck_choice && event != Event::Exit {
                if installing && event != Event::Stale && offer_frame(cx).is_some() {
                    session::clear_update_restart(cx);
                }
                if event == Event::Stale || offer_frame(cx).is_some() {
                    choice_changed(cx);
                    cx.refresh_windows();
                    return;
                }
                // A failed irrevocable handoff has no offer left. Keep its error visible.
                cx.global_mut::<Owner>().recheck_choice = false;
            }
            if event == Event::Stale {
                // A cancelled download's worker may have just released the
                // staging lock; refresh the waiting status without applying
                // its obsolete result.
                cx.refresh_windows();
                return;
            }
            if let Some(version) = offered_version.as_deref() {
                let step = match &event {
                    Event::Available if !(origin == Origin::Auto && skipped) => "offered",
                    Event::Ready
                        if matches!(way(cx), Way::NewerCopy(_) | Way::CopyDidNotStart { .. }) =>
                    {
                        "found in the user's own copy"
                    }
                    Event::Ready => "download finished",
                    Event::Exit => "installer handoff started",
                    _ => "",
                };
                if !step.is_empty() {
                    crate::app_log::info(&format!("update {step} from={APP_VERSION} to={version}"));
                }
            }
            if event == Event::Available
                && let Some(blocked) = cx.global::<Owner>().obstacle()
            {
                let safe = crate::app_log::redact_private_paths(&blocked.to_string());
                crate::app_log::warn(&format!("update cannot be installed here: {safe}"));
            }
            if event == Event::Exit {
                session::finish_update_restart(cx);
                let app = cx.global::<Owner>().source.live();
                if !app.is_some_and(Updates::leaving) {
                    super::shutdown::relaunch(cx);
                }
                return;
            }
            if installing {
                session::clear_update_restart(cx);
            }
            if let Some(cohort) = cohort {
                Settings::remember_cohort(&cohort, cx);
            }
            if let Some((step, version, reason)) = event_failure_info(
                &event,
                &state_summary,
                download,
                installing,
                offered_version.as_deref(),
            ) {
                let line = format_failure_log_line(origin, step, version.as_deref(), &reason);
                if origin == Origin::Auto {
                    crate::app_log::warn(&line);
                } else {
                    crate::app_log::error(&line);
                }
            }
            handle_event(
                event,
                origin,
                download,
                installing,
                skipped,
                if installing && matches!(state_summary, StateSummary::Available { .. }) {
                    prior_version
                } else {
                    offered_version
                },
                cx,
            );
        });
    })
    .detach();
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) fn install_mock(state: StateSummary, cx: &mut App) {
        cx.set_global(Owner {
            notice: Notice::Off,
            waiting: None,
            background: false,
            attempted: None,
            source: Source::Mock(MockUpdates {
                idle: None,
                native_build: None,
                state,
                obstacle: None,
                way: Way::Itself,
                performed: Vec::new(),
            }),
            check_origin: Origin::Auto,
            check_result: None,
            quota_until: None,
            last_up_to_date: None,
            last_error: None,
            details_open: false,
            unread_failure: false,
            changing: false,
            recheck_choice: false,
            health: LaunchHealth::Pending,
            next_cleanup: None,
            startup: None,
            empty_start: None,
            card: false,
            engine_failed: false,
            painted: false,
        });
    }

    pub(crate) fn idle(seconds: f64, tried: &str, cx: &mut App) {
        let owner = cx.global_mut::<Owner>();
        if let Source::Mock(mock) = &mut owner.source {
            mock.idle = Some(seconds);
        }
        owner.attempted = ReleaseTag::parse_version(tried);
    }

    pub(crate) fn background(cx: &App) -> Option<bool> {
        cx.global::<Owner>().automatic_restart()
    }

    pub(crate) fn native_build(nightly: bool, cx: &mut App) {
        let Source::Mock(mock) = &mut cx.global_mut::<Owner>().source else {
            unreachable!()
        };
        mock.native_build = Some(nightly);
    }

    pub(crate) fn confirm_by_quit(cx: &mut App) {
        super::confirm_by_quit(cx);
    }

    pub(crate) fn launched(cx: &App) -> bool {
        cx.global::<Owner>().health != LaunchHealth::Pending
    }

    pub(crate) fn set_state(state: StateSummary, cx: &mut App) {
        let owner = cx.global_mut::<Owner>();
        if let Source::Mock(mock) = &mut owner.source {
            mock.state = state;
        }
        cx.refresh_windows();
    }

    pub(crate) fn set_obstacle(blocked: Blocked, cx: &mut App) {
        if let Source::Mock(mock) = &mut cx.global_mut::<Owner>().source {
            mock.obstacle = Some(blocked);
        }
        cx.refresh_windows();
    }

    pub(crate) fn set_way(way: Way, cx: &mut App) {
        if let Source::Mock(mock) = &mut cx.global_mut::<Owner>().source {
            mock.way = way;
        }
        cx.refresh_windows();
    }

    pub(crate) fn set_check_origin(origin: Origin, cx: &mut App) {
        cx.global_mut::<Owner>().check_origin = origin;
        cx.refresh_windows();
    }

    pub(crate) fn simulate_event(
        event: Event,
        next_state: StateSummary,
        origin: Origin,
        was_download: bool,
        was_installing: bool,
        skipped: bool,
        cx: &mut App,
    ) {
        let prior_version = match &cx.global::<Owner>().source {
            Source::Mock(mock) => match &mock.state {
                StateSummary::Available { version }
                | StateSummary::Downloading { version, .. }
                | StateSummary::Ready { version }
                | StateSummary::Preserving { version }
                | StateSummary::Rechecking { version } => Some(version.clone()),
                _ => None,
            },
            Source::Live(_) => None,
        };
        if let Source::Mock(mock) = &mut cx.global_mut::<Owner>().source {
            mock.state = next_state;
        }
        handle_event(
            event,
            origin,
            was_download,
            was_installing,
            skipped,
            prior_version,
            cx,
        );
    }

    pub(crate) fn performed(cx: &App) -> Vec<Command> {
        match &cx.global::<Owner>().source {
            Source::Mock(mock) => mock.performed.clone(),
            Source::Live(_) => Vec::new(),
        }
    }

    pub(crate) fn summary(cx: &App) -> StateSummary {
        cx.global::<Owner>().summary()
    }
}

#[cfg(test)]
#[path = "../../updater/tests/selector/server.rs"]
mod server;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::catalog::{LANGUAGES, Strings};

    #[gpui::test]
    fn github_quota_waits_for_one_retry(cx: &mut gpui::TestAppContext) {
        use super::server::{Response, Server};
        use evb_updater::{
            Arch, CheckRequest, Os, PublisherPolicy, Selection, Target, Updater,
            fixture::FixtureConfig,
        };
        use test_support::*;

        let server = Server::new();
        let updater = Updater::fixture(FixtureConfig {
            origin: server.origin.clone(),
            ca_der: server.ca.clone(),
            target: Target {
                os: Os::Linux,
                arch: Arch::X64,
            },
            policy: PublisherPolicy::LinuxPackage,
            channel: Channel::Stable,
            native_only: false,
        })
        .unwrap();
        let ask = || {
            updater.check(&CheckRequest {
                running: &ReleaseTag::parse_version("0.2.6").unwrap(),
                channel: Channel::Stable,
                native_nightly: None,
                cohort: None,
            })
        };
        server.set(
            "/landing/api/releases/latest",
            Response::ok(r#"{"release":{"tag":"v0.2.7"}}"#),
        );
        let path = "/api/repos/evb0110/evb-viewer/releases/tags/v0.2.7";
        let reset = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            / 60
            * 60
            + 119;
        server.first(
            path,
            [
                Response::status(403),
                Response::status(429).header("retry-after", "45"),
                Response::status(403)
                    .header("x-ratelimit-remaining", "0")
                    .header("x-ratelimit-reset", &reset.to_string()),
            ],
        );
        assert!(matches!(ask(), Err(Refusal::Unavailable(_))));
        assert!(matches!(ask(), Err(Refusal::RateLimited(_))));
        let refusal = ask().unwrap_err();
        assert_eq!(
            refusal,
            Refusal::RateLimited(SystemTime::UNIX_EPOCH + Duration::from_secs(reset))
        );
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            let at = jiff::Timestamp::from_second((reset + 1) as i64)
                .unwrap()
                .to_zoned(jiff::tz::TimeZone::system())
                .strftime("%H:%M")
                .to_string();
            for origin in [Origin::Manual, Origin::Auto] {
                install_mock(StateSummary::Checking, cx);
                set_check_origin(origin, cx);
                simulate_event(
                    Event::Refused(refusal.clone()),
                    StateSummary::Idle,
                    origin,
                    false,
                    false,
                    false,
                    cx,
                );
                let initial = status_presentation(cx).unwrap();
                let panel = panel_status(cx).unwrap().text;
                assert_eq!(initial.idle, origin == Origin::Auto);
                assert!(panel.contains(&at));
                if origin == Origin::Auto {
                    assert_eq!(initial.action, Some(StatusAction::Run(Command::Check)));
                    perform(Command::Check, cx);
                }
                let shown = status_presentation(cx).unwrap();
                assert_eq!(shown.tooltip, panel);
                assert!(shown.label.ends_with(&at));
            }
            check(Origin::Auto, cx);
        });
        cx.executor().advance_clock(Duration::from_secs(55));
        cx.update(|cx| assert!(performed(cx).is_empty()));
        let name = "EVB-Viewer-0.2.7-amd64.deb";
        let download = format!("/gh/evb0110/evb-viewer/releases/download/v0.2.7/{name}");
        server.redirect(&download, 302, "/assets/package");
        server.set(
            path,
            Response::ok(
                serde_json::json!({
                    "tag_name": "v0.2.7", "draft": false, "prerelease": false,
                    "assets": [{
                        "name": name, "size": 1, "state": "uploaded",
                        "digest": format!("sha256:{}", "ab".repeat(32)),
                        "browser_download_url": format!("{}{download}", server.origin)
                    }]
                })
                .to_string(),
            ),
        );
        cx.executor().advance_clock(Duration::from_secs(65));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(performed(cx), [Command::Check]);
            assert_eq!(cx.global::<Owner>().check_origin, Origin::Manual);
            let Selection::Available(candidate) = ask().unwrap() else {
                panic!("no offer")
            };
            set_obstacle(Blocked::new(Problem::ByHand, "unpacked"), cx);
            simulate_event(
                Event::Available,
                StateSummary::Available {
                    version: candidate.tag.version().to_owned(),
                },
                Origin::Manual,
                false,
                false,
                false,
                cx,
            );
            assert!(panel_status(cx).unwrap().text.contains("0.2.7"));
        });
        assert_eq!(
            server
                .requests()
                .iter()
                .filter(|(url, _)| url == path)
                .count(),
            4
        );
    }

    #[gpui::test]
    fn failed_reload_keeps_the_confirmed_update_channel(cx: &mut gpui::TestAppContext) {
        let mut choices = Vec::new();
        for on in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("settings.json");
            cx.update(|cx| {
                cx.set_global(Settings::load(Some(dir.path())));
                test_support::install_mock(StateSummary::Idle, cx);
                test_support::native_build(!on, cx);
                choose_nightly(on, cx);
            });
            cx.run_until_parked();
            cx.update(|cx| {
                assert_eq!(Settings::load(Some(dir.path())).native_nightly(), Some(on));
                test_support::set_state(StateSummary::Idle, cx);
                std::fs::rename(&file, dir.path().join("saved")).unwrap();
                std::fs::create_dir(&file).unwrap();
                Settings::reload(cx);
                let unreadable = (nightly_choice(cx), Command::Check.enabled(cx));
                std::fs::remove_dir(&file).unwrap();
                std::fs::write(&file, b"{").unwrap();
                Settings::reload(cx);
                let recovered = Settings::load(Some(dir.path())).native_nightly();
                choices.push((
                    unreadable,
                    nightly_choice(cx),
                    Command::Check.enabled(cx),
                    recovered,
                ));
            });
        }
        assert_eq!(
            choices,
            [false, true].map(|on| ((Some(on), true), Some(on), true, Some(on)))
        );
    }

    #[gpui::test]
    fn replacing_ready_while_saving_nightly_needs_a_fresh_install_click(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let replacement = StateSummary::Ready {
            version: "0.2.2".into(),
        };
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            test_support::install_mock(
                StateSummary::Ready {
                    version: "0.2.1".into(),
                },
                cx,
            );
            test_support::native_build(true, cx);
            perform(Command::Install, cx);
            test_support::set_state(replacement.clone(), cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.global::<Settings>().native_nightly(), Some(true));
            assert!(test_support::performed(cx).is_empty());
            assert_eq!(test_support::summary(cx), replacement);
            perform(Command::Install, cx);
            assert_eq!(test_support::performed(cx), [Command::Install]);
        });
    }

    #[gpui::test]
    fn native_nightly_must_survive_a_stable_restart_even_after_a_failed_save(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let ready = StateSummary::Ready {
            version: "0.2.1".into(),
        };
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            test_support::install_mock(ready.clone(), cx);
            test_support::native_build(true, cx);
            assert_eq!(nightly_choice(cx), Some(true));
            std::fs::write(&file, b"concurrent edit").unwrap();
            perform(Command::Install, cx);
            assert!(!Command::Install.enabled(cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(std::fs::read(&file).unwrap(), b"concurrent edit");
            assert_eq!(cx.global::<Settings>().native_nightly(), None);
            assert_eq!(test_support::summary(cx), ready);
            assert!(test_support::performed(cx).is_empty());
            assert!(matches!(
                cx.global::<Owner>().last_error.clone().unwrap(),
                LastError {
                    retry: Some(Command::Install),
                    version: Some(version),
                    ..
                } if version == "0.2.1"
            ));
            std::fs::remove_file(&file).unwrap();
            perform(Command::Install, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(test_support::performed(cx), [Command::Install]);
            cx.set_global(Settings::load(Some(dir.path())));
            test_support::install_mock(StateSummary::Idle, cx);
            test_support::native_build(false, cx);
            assert_eq!(nightly_choice(cx), Some(true));
        });
    }

    #[gpui::test]
    fn usable_requires_both_a_page_and_the_activation_owner(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native-usable");
        for page_first in [false, true] {
            let (tx, _rx) = futures::channel::mpsc::unbounded();
            let instance = crate::application::Instance::claim(dir.path(), &[], false, tx)
                .unwrap()
                .unwrap();
            let id = std::fs::read_to_string(dir.path().join("native-instance")).unwrap();
            use crate::application::instance::handoff::{Phase, probe};
            cx.update(|cx| {
                test_support::install_mock(StateSummary::Idle, cx);
                if page_first {
                    page_ready(cx);
                } else {
                    activation_ready(instance.startup(true).unwrap(), cx);
                }
                assert_eq!(probe(&id).unwrap().phase, Phase::Starting);
                if page_first {
                    activation_ready(instance.startup(true).unwrap(), cx);
                } else {
                    page_ready(cx);
                }
                assert_eq!(probe(&id).unwrap().phase, Phase::Ready);
                assert!(!path.exists());
            });
        }
    }

    #[gpui::test]
    fn a_healthy_quit_cannot_make_a_handover_ready(cx: &mut gpui::TestAppContext) {
        use crate::application::instance::handoff::{Phase, probe};
        let dir = tempfile::tempdir().unwrap();
        for quit_first in [false, true] {
            let (tx, _rx) = futures::channel::mpsc::unbounded();
            let instance = crate::application::Instance::claim(dir.path(), &[], false, tx)
                .unwrap()
                .unwrap();
            let id = std::fs::read_to_string(dir.path().join("native-instance")).unwrap();
            cx.update(|cx| {
                test_support::install_mock(StateSummary::Idle, cx);
                window_painted(cx);
                if !quit_first {
                    activation_ready(instance.startup(true).unwrap(), cx);
                }
                crate::engine::ANSWERED_HERE.set(true);
                confirm_by_quit(cx);
                assert!(test_support::launched(cx));
                if quit_first {
                    activation_ready(instance.startup(true).unwrap(), cx);
                }
            });
            let status = probe(&id).unwrap();
            assert_eq!(status.phase, Phase::Starting);
            assert!(status.owner.confirm(dir.path()).is_err());
            assert!(!dir.path().join("native-usable").exists());
        }
    }

    fn startup_marker_report(pending: &str, attempts: f64) -> updates::StartupReport {
        updates::StartupReport {
            legacy: Some(evb_updater::health::LegacyStartup {
                marker: evb_updater::health::LegacyMarker {
                    pending_version: pending.into(),
                    install_requested_at: 0.0,
                    startup_attempts: attempts,
                },
                installation_applied: false,
            }),
            candidate: CandidateStatus::NotTracked,
            previous_handoff: None,
            outdated_marker: None,
        }
    }

    #[test]
    fn legacy_marker_warns_through_three_attempts_then_logs_only() {
        for count in [1.0, 3.0] {
            let report = startup_marker_report("0.1.626", count);
            assert!(matches!(
                startup_report_error(&report),
                Some(LastError {
                    key: "updates.installFailed",
                    ..
                })
            ));
        }
        let report = startup_marker_report("0.1.626", 4.0);
        assert!(startup_report_error(&report).is_none());
    }

    #[test]
    fn an_update_that_runs_is_no_failure_when_its_answer_got_lost() {
        let mut report = startup_marker_report("0.1.626", 1.0);
        report.previous_handoff = Some(PreviousHandoff::Linux(Reply::Refused {
            problem: Problem::Other,
            detail: "the installer ended without an answer".into(),
        }));
        assert!(matches!(
            startup_report_error(&report),
            Some(LastError {
                key: "updates.installFailed",
                retry: Some(Command::Check),
                ..
            })
        ));
        report.legacy.as_mut().unwrap().installation_applied = true;
        assert!(startup_report_error(&report).is_none());
    }

    #[test]
    fn an_unsettled_handoff_is_told_and_can_be_checked_again() {
        let mut report = startup_marker_report("0.1.626", 4.0);
        report.previous_handoff = Some(PreviousHandoff::Unsettled("cannot be read".into()));
        assert!(matches!(
            startup_report_error(&report),
            Some(LastError { key: "updates.installPreparationFailed", reason, retry: Some(Command::Check), .. })
                if reason.contains("cannot be read")
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cancelled_macos_quit_is_not_install_failure() {
        let mut report = startup_marker_report("0.1.626", 1.0);
        report.legacy = None;
        report.previous_handoff = Some(PreviousHandoff::Mac(
            evb_updater::macos::Outcome::NotApplied {
                reason: evb_updater::macos::Reason::Cancelled,
                detail: "the app cancelled its quit".into(),
            },
        ));
        assert!(startup_report_error(&report).is_none());
        report.previous_handoff = Some(PreviousHandoff::Mac(
            evb_updater::macos::Outcome::NotApplied {
                reason: evb_updater::macos::Reason::Unavailable,
                detail: "release service unavailable".into(),
            },
        ));
        assert!(startup_report_error(&report).is_some());
    }

    #[test]
    fn hidden_marker_does_not_hide_an_independent_handoff_failure() {
        let mut report = startup_marker_report("0.1.626", 4.0);
        report.previous_handoff = Some(PreviousHandoff::Windows {
            outcome: "installer-failed".into(),
            problem: Some(Problem::Other),
            relaunched: Some(false),
            raw: r#"{"outcome":"installer-failed","code":2}"#.into(),
        });
        let Some(LastError {
            key,
            version,
            reason,
            ..
        }) = startup_report_error(&report)
        else {
            panic!("handoff failure disappeared");
        };
        assert_eq!(key, "updates.installFailed");
        assert_eq!(version, None);
        assert!(reason.contains("installer-failed"));
        assert!(!reason.contains("startup attempt"));
    }

    #[test]
    fn an_incomplete_windows_installation_is_repaired_with_setup() {
        let mut report = startup_marker_report("0.1.631", 1.);
        report.legacy = None;
        report.previous_handoff = Some(PreviousHandoff::Windows {
            outcome: "recovery-required".into(),
            problem: Some(Problem::Incomplete),
            relaunched: None,
            raw: String::new(),
        });
        let Some(LastError { key, retry, .. }) = startup_report_error(&report) else {
            panic!("it says nothing")
        };
        assert_eq!((key, retry), ("updates.setupIncomplete", None));
    }

    #[test]
    fn a_release_replaced_while_the_launcher_ran_is_no_failure() {
        let mut report = startup_marker_report("0.1.626", 4.0);
        report.legacy = None;
        report.previous_handoff = Some(PreviousHandoff::Windows {
            outcome: "replaced".into(),
            problem: Some(Problem::Changed),
            relaunched: Some(true),
            raw: String::new(),
        });
        assert_eq!(startup_report_error(&report), None);
    }

    #[test]
    fn install_is_only_armed_for_a_verified_download() {
        let version = ReleaseTag::parse_version("0.1.631").unwrap();
        let allowed = |state| {
            Command::ALL
                .into_iter()
                .filter(|command| command.admitted(&state))
                .collect::<Vec<_>>()
        };
        assert_eq!(allowed(State::Idle), [Command::Check]);
        assert_eq!(allowed(State::Checking), [Command::Cancel]);
        assert_eq!(
            allowed(State::Downloading {
                tag: version.clone(),
                percent: 100
            }),
            [Command::Cancel]
        );
        assert_eq!(
            allowed(State::Ready(version.clone())),
            [Command::DownloadPage, Command::Skip, Command::Install]
        );
        assert_eq!(
            allowed(State::Preserving(version.clone())),
            [Command::Cancel]
        );
        assert_eq!(
            allowed(State::Held {
                tag: version.clone(),
                reason: "note"
            }),
            [
                Command::DownloadPage,
                Command::Skip,
                Command::Install,
                Command::Cancel
            ]
        );
        assert_eq!(
            allowed(State::Rechecking(version.clone())),
            [Command::Cancel]
        );
        assert!(allowed(State::Exiting(version)).is_empty());
        assert!(allowed(State::Disabled(Disabled::Store)).is_empty());
        assert!(allowed(State::Disabled(Disabled::DevelopmentIdentity)).is_empty());
    }

    #[test]
    fn every_update_control_uses_the_existing_locales() {
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            for key in Command::ALL.into_iter().map(Command::default_label).chain([
                "settings.updates",
                "menu.checkForUpdates",
                "updates.channelHelp",
                "updates.nightly",
                "updates.availableTitle",
                "updates.availableDescription",
                "common.close",
                "common.close",
                "common.cancel",
                "updates.downloadingTitle",
                "updates.toolbarReadyTooltip",
                "updates.errorTitle",
                "updates.restartStatus",
                "updates.restartingStatus",
                "updates.restartHeldTitle",
                "updates.installPreparationFailed",
                "updates.installFailed",
                "updates.downloadingDescription",
                "updates.retryStatus",
                "updates.checkingStatus",
                "updates.checkFailedStatus",
                "updates.githubBusy",
                "updates.githubBusyStatus",
                "errors.settings.save",
                "updates.restartHeldDescription",
                "updates.draftPending",
                "updates.draftNotKept",
                "updates.draftOff",
                "updates.combinePending",
                "errors.settings.refusalNotKept",
                "updates.offerDescription",
                "updates.readyDescription",
                "updates.successorDescription",
                "updates.successorReadyDescription",
                "updates.successorOccupied",
                "updates.upToDateTitle",
                "updates.upToDateDescription",
                "updates.noNewerVersionDescription",
                "updates.noNewerVersionWithLatestDescription",
                "updates.feedUnavailable",
                "updates.downloadFailed",
                "updates.downloadStorageFailed",
                "updates.byHandDescription",
                "updates.installNotAuthorized",
                "updates.noPasswordDialog",
                "updates.packagesBusy",
                "updates.dependenciesMissing",
                "updates.installNeedsAdministrator",
                "updates.installNeedsAdministratorWindows",
                "updates.installForMeDescription",
                "updates.installForEveryoneDescription",
                "updates.installInFolderDescription",
                "updates.imageNotOpened",
                "updates.installForMeAction",
                "updates.installWithAdministratorAction",
                "updates.administratorReadyDescription",
                "updates.quitAndOpenAction",
                "updates.newerCopyDescription",
                "updates.openNewerCopyAction",
                "updates.copyNotStartedDescription",
                "updates.openAgainAction",
                "updates.installMisplaced",
                "updates.installUpdateFolder",
                "updates.installSignInWindows",
                "updates.installStillRunning",
                "updates.installUnverified",
                "updates.installChanged",
                "updates.installDidNotStart",
                "updates.installInterrupted",
                "updates.installRestartComputer",
                "updates.setupIncomplete",
                "updates.installSuppressed",
                "errors.runtime.details",
                "updates.networkUnavailable",
                "updates.checkFailed",
                "common.retry",
                "about.version",
                "scanCleanup.settingsBadges.values.disabled",
            ]) {
                let text = strings.text(key);
                assert!(text != key && !text.trim().is_empty(), "{code} {key}");
                assert!(
                    !text
                        .replace("{version}", APP_VERSION)
                        .replace("{percent}", "50")
                        .replace("{time}", "13:15")
                        .replace("{folder}", "/Applications/Utilities")
                        .contains('{'),
                    "{code} {key}"
                );
            }
        }
    }

    #[test]
    fn only_next_offers_a_stable_version_as_its_successor() {
        let strings = Strings::new(0);
        let text = |running, version| {
            offer_text_in(running, "updates.offerDescription", version, &strings)
        };
        let nightly = "0.1.700-nightly.20270101.1";
        let successor = text(Identity::Next, "0.1.700");
        assert!(successor.starts_with(strings.text("updates.successorDescription")));
        for ordinary in [
            text(Identity::Next, nightly),
            text(Identity::Stable, "0.1.700"),
        ] {
            assert!(ordinary.contains("0.1.700") && ordinary != successor);
        }
    }

    #[test]
    fn diagnostic_sessions_cannot_activate_any_profile() {
        assert!(start(None, &Settings::load(None)).is_none());
        if !Identity::THIS_BUILD.updates_itself() {
            let profile = tempfile::tempdir().unwrap();
            assert!(
                start(
                    Some(profile.path().to_owned()),
                    &Settings::load(Some(profile.path()))
                )
                .is_none()
            );
            assert_eq!(std::fs::read_dir(profile.path()).unwrap().count(), 0);
        }
    }

    #[gpui::test]
    fn assisted_updates_wait_in_settings_and_background_downloads_can_change_channel(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            use test_support::*;
            cx.set_global(Settings::load(None));
            let available = StateSummary::Available {
                version: "0.2.5".into(),
            };
            install_mock(StateSummary::Checking, cx);
            set_obstacle(Blocked::new(Problem::ByHand, "unpacked"), cx);
            simulate_event(
                Event::Available,
                available,
                Origin::Auto,
                false,
                false,
                false,
                cx,
            );
            assert_eq!(
                status_presentation(cx).unwrap().action,
                Some(StatusAction::Settings)
            );
            assert_eq!(offer(cx), Command::DownloadPage);
            set_obstacle(Blocked::new(Problem::NeedsAdministrator, "read only"), cx);
            set_way(
                Way::Offered {
                    administrator: Administrator::Guided { first: false },
                },
                cx,
            );
            assert_eq!(offer(cx), Command::DownloadForMe);
            assert_eq!(second_offer(cx), Some(Command::DownloadForAdministrator));
            assert!(performed(cx).is_empty());
            install_mock(
                StateSummary::Downloading {
                    version: "0.2.5".into(),
                    percent: 46,
                },
                cx,
            );
            set_check_origin(Origin::Auto, cx);
            assert!(can_choose(cx));
            assert_eq!(progress(cx), Some(46));
            assert!(status_presentation(cx).unwrap().idle);
        });
    }

    #[gpui::test]
    fn manual_check_can_restart_a_skipped_version(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            use test_support::*;
            cx.set_global(Settings::load(None));
            let version = "0.2.5".to_owned();
            let ready = StateSummary::Ready {
                version: version.clone(),
            };
            install_mock(ready.clone(), cx);
            perform(Command::Skip, cx);
            let available = StateSummary::Available { version };
            for origin in [Origin::Auto, Origin::Manual] {
                if origin == Origin::Auto {
                    check(origin, cx);
                } else {
                    perform(Command::Check, cx);
                }
                simulate_event(
                    Event::Available,
                    available.clone(),
                    cx.global::<Owner>().check_origin,
                    false,
                    false,
                    true,
                    cx,
                );
                assert_eq!(
                    status_presentation(cx).unwrap().idle,
                    origin == Origin::Auto
                );
                assert_eq!(progress(cx).is_some(), origin == Origin::Manual);
            }
            assert!(!background_download(cx));
            assert!(!can_choose(cx));
            simulate_event(
                Event::Ready,
                ready,
                cx.global::<Owner>().check_origin,
                true,
                false,
                true,
                cx,
            );
            assert_eq!(
                status_presentation(cx).unwrap().action,
                Some(StatusAction::Run(Command::Install))
            );
        });
    }

    #[gpui::test]
    fn requested_download_failures_answer_in_the_status_bar(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            use test_support::*;
            cx.set_global(Settings::load(None));
            for origin in [Origin::Auto, Origin::Manual, Origin::Continue] {
                let restart = origin == Origin::Continue;
                install_mock(StateSummary::Idle, cx);
                if restart {
                    set_state(
                        StateSummary::Ready {
                            version: "0.2.5".into(),
                        },
                        cx,
                    );
                    perform(Command::Install, cx);
                } else {
                    check(origin, cx);
                }
                let available = StateSummary::Available {
                    version: "0.2.6".into(),
                };
                simulate_event(
                    Event::Available,
                    available.clone(),
                    if restart { Origin::Manual } else { origin },
                    false,
                    restart,
                    false,
                    cx,
                );
                assert!(progress(cx).is_some());
                simulate_event(
                    Event::Refused(if restart {
                        Refusal::Integrity("bad bytes".into())
                    } else {
                        Refusal::Unavailable("offline".into())
                    }),
                    if restart {
                        StateSummary::Idle
                    } else {
                        available
                    },
                    cx.global::<Owner>().check_origin,
                    true,
                    false,
                    false,
                    cx,
                );
                let status = status_presentation(cx).unwrap();
                if origin == Origin::Auto {
                    assert!(status.idle);
                    assert!(Command::Check.enabled(cx));
                    assert!(panel_status(cx).is_none());
                    continue;
                }
                assert_eq!(status.tone, StatusTone::Warning);
                assert_eq!(status.action, Some(StatusAction::Settings));
                viewed(cx);
                let detail = panel_status(cx).unwrap().detail.unwrap();
                assert!(detail.contains(if restart { "bad bytes" } else { "offline" }));
            }
        });
    }

    #[gpui::test]
    fn restart_follows_only_one_replacement(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            use test_support::*;
            cx.set_global(Settings::load(None));
            let version = "0.2.5".to_owned();
            for origin in [Origin::Auto, Origin::Manual] {
                install_mock(StateSummary::Checking, cx);
                set_check_origin(origin, cx);
                simulate_event(
                    Event::Available,
                    StateSummary::Available {
                        version: version.clone(),
                    },
                    origin,
                    false,
                    false,
                    false,
                    cx,
                );
                let status = status_presentation(cx).unwrap();
                assert_eq!(status.idle, origin == Origin::Auto);
                assert_eq!(status.percent_label.is_some(), origin == Origin::Manual);
                assert_eq!(performed(cx), [Command::Download]);
            }
            simulate_event(
                Event::Ready,
                StateSummary::Ready {
                    version: version.clone(),
                },
                cx.global::<Owner>().check_origin,
                true,
                false,
                false,
                cx,
            );
            assert_eq!(
                status_presentation(cx).unwrap().action,
                Some(StatusAction::Run(Command::Install))
            );
            perform(Command::Install, cx);
            simulate_event(
                Event::Refused(Refusal::Unavailable("offline".into())),
                StateSummary::Ready {
                    version: version.clone(),
                },
                Origin::Manual,
                false,
                true,
                false,
                cx,
            );
            assert_eq!(
                status_presentation(cx).unwrap().action,
                Some(StatusAction::Run(Command::Install))
            );
            assert!(panel_status(cx).unwrap().error);
            perform(Command::Install, cx);
            simulate_event(
                Event::Available,
                StateSummary::Available {
                    version: "0.2.6".into(),
                },
                Origin::Manual,
                false,
                true,
                false,
                cx,
            );
            assert_eq!(
                status_presentation(cx).unwrap().action,
                Some(StatusAction::Run(Command::Cancel))
            );
            simulate_event(
                Event::Ready,
                StateSummary::Ready {
                    version: "0.2.6".into(),
                },
                cx.global::<Owner>().check_origin,
                true,
                false,
                false,
                cx,
            );
            assert_eq!(
                performed(cx),
                [
                    Command::Download,
                    Command::Install,
                    Command::Install,
                    Command::Download,
                    Command::Install
                ]
            );
            simulate_event(
                Event::Available,
                StateSummary::Available {
                    version: "0.2.7".into(),
                },
                cx.global::<Owner>().check_origin,
                false,
                true,
                false,
                cx,
            );
            assert!(status_presentation(cx).unwrap().idle);
        });
    }
}
