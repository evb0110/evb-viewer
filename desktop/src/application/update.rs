//! One update owner per interactive profile. Only the foreground thread
//! changes offers, preferences, shutdown admission and install approval.
//!
//! Ongoing update state (status bar pill, `Panel::Updates`, Settings Updates
//! section) is strictly separated from one-time update events (toasts).
use super::Workspace;
use crate::shell::{
    catalog::Strings,
    settings::{Settings, UpdateEdit},
};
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
use std::{path::PathBuf, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Auto,
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StateSummary {
    Disabled,
    Idle,
    Checking,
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

/// Ongoing status-bar presentation projected purely from update state.
/// One-time outcomes (up-to-date, check failure, applied) never replace the
/// version button here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusKind {
    Idle,
    Checking,
    Stopping,
    Available,
    DownloadFailed,
    Preparing,
    Downloading { percent: u8 },
    Ready,
    Restarting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusAction {
    Check,
    Download,
    OpenReady,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusTone {
    Muted,
    Primary,
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatusPresentation {
    pub(crate) kind: StatusKind,
    pub(crate) label: String,
    pub(crate) percent_label: Option<String>,
    pub(crate) tooltip: String,
    /// Stage-level announcement for assistive tech; never changes per percent tick.
    pub(crate) announcement: Option<String>,
    pub(crate) icon: &'static str,
    pub(crate) tone: StatusTone,
    pub(crate) action: Option<StatusAction>,
}

/// Inline status line for `Panel::Updates` and the Settings Updates section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PanelStatus {
    pub(crate) text: String,
    pub(crate) detail: Option<String>,
    pub(crate) error: bool,
    pub(crate) percent: Option<u8>,
}

/// Footer action offered by `Panel::Updates`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialogAction {
    Command(Command),
    /// Opens or closes the technical details of a failure.
    Details,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialogButtonRole {
    /// Shown above the technical details instead of in the footer.
    Disclosure,
    Primary,
    Secondary,
    Ghost,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DialogActionItem {
    pub(crate) action: DialogAction,
    pub(crate) role: DialogButtonRole,
    pub(crate) label: String,
    pub(crate) disabled: bool,
}

/// Complete modal presentation for `Panel::Updates` (Stable's `AppUpdatesDialog.vue`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DialogPresentation {
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) detail: Option<String>,
    pub(crate) error: bool,
    /// `None`: no bar; `Some(None)`: indeterminate; `Some(Some(0..=100))`: determinate.
    pub(crate) progress: Option<Option<u8>>,
    pub(crate) actions: Vec<DialogActionItem>,
}

/// One-time update notification routed exclusively to the toast stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UpdateToast {
    pub(crate) seq: u64,
    pub(crate) kind: UpdateToastKind,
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
    } else if was_installing {
        UpdateStep::Install
    } else if was_download {
        UpdateStep::Download
    } else {
        UpdateStep::Check
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpdateToastKind {
    /// Automatic offer when `Panel::Updates` is not open.
    OfferAvailable { version: String },
    /// Automatic staged download ready to install when `Panel::Updates` is not open.
    ReadyToInstall { version: String },
    /// Manual check found no newer version; no action button.
    UpToDate(UpToDateStatus),
    /// Previous update successfully applied after relaunch; no action button.
    Applied { version: String },
    /// Restart postponed due to unsaved/busy work; dismissing cancels `State::Held`.
    RestartHeld { version: String, key: &'static str },
    /// Failure with details and copy. `retry` is what its button does: try
    /// again, or open the download page.
    Error {
        key: &'static str,
        version: Option<String>,
        reason: String,
        step: UpdateStep,
        occurred_at: String,
        retry: Option<Command>,
    },
}

impl UpdateToastKind {
    fn is_offer(&self) -> bool {
        matches!(
            self,
            Self::OfferAvailable { .. } | Self::ReadyToInstall { .. }
        )
    }
}

#[cfg(test)]
struct MockUpdates {
    native_build: Option<bool>,
    state: StateSummary,
    obstacle: Option<Blocked>,
    way: Way,
    performed: Vec<Command>,
    attempt: u64,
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

/// Last update failure remembered for Settings after its toast is dismissed or expires.
struct LastError {
    key: &'static str,
    version: Option<String>,
    reason: String,
    step: UpdateStep,
}

/// A clean early quit proves update health, but only a usable page can
/// accept a handover from Next.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchHealth {
    Pending,
    Page,
    Quit,
}

struct Owner {
    source: Source,
    check_origin: Origin,
    download_failed: bool,
    download_progress_seen: bool,
    last_up_to_date: Option<UpToDateStatus>,
    /// Text key, version, and redacted reason of the last failure. Outlives its toast.
    last_error: Option<LastError>,
    /// Technical details start closed for every new failure.
    details_open: bool,
    toast: Option<UpdateToast>,
    next_toast_seq: u64,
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
    /// That the user's own copy did not start is told once per start, and then
    /// only to a user who asks.
    copy_told: bool,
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

    /// An automatic check is running. The user can take it over.
    fn checking_quietly(&self) -> bool {
        self.check_origin == Origin::Auto && self.summary() == StateSummary::Checking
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
                    | StateSummary::Held { .. }
                    | StateSummary::Rechecking { .. }
                    | StateSummary::Exiting { .. }
            ),
        }
    }

    fn set_toast(&mut self, mut kind: UpdateToastKind) {
        if !matches!(kind, UpdateToastKind::UpToDate(_)) {
            self.last_up_to_date = None;
        }
        if let UpdateToastKind::Error { reason, .. } = &mut kind {
            *reason = crate::app_log::redact_private_paths(reason.trim());
        }
        self.last_error = match &kind {
            UpdateToastKind::Error {
                key,
                version,
                reason,
                step,
                ..
            } => Some(LastError {
                key,
                version: version.clone(),
                reason: reason.clone(),
                step: *step,
            }),
            _ => None,
        };
        self.details_open = false;
        self.next_toast_seq = self.next_toast_seq.wrapping_add(1);
        self.toast = Some(UpdateToast {
            seq: self.next_toast_seq,
            kind,
        });
    }

    fn record_toast(&mut self, kind: UpdateToastKind, settings_visible: bool) {
        let hold_back = settings_visible
            && (kind.is_offer()
                || matches!(
                    kind,
                    UpdateToastKind::UpToDate(_)
                        | UpdateToastKind::Error {
                            step: UpdateStep::Check,
                            ..
                        }
                ));
        self.set_toast(kind);
        if hold_back {
            self.toast = None;
        }
    }

    fn clear_check_error(&mut self) {
        if self
            .last_error
            .as_ref()
            .is_some_and(|error| error.step == UpdateStep::Check)
        {
            self.last_error = None;
            self.details_open = false;
        }
        if matches!(
            self.toast.as_ref().map(|toast| &toast.kind),
            Some(UpdateToastKind::Error {
                step: UpdateStep::Check,
                ..
            })
        ) {
            self.toast = None;
        }
    }

    fn clear_toast(&mut self) {
        self.toast = None;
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

fn startup_toast(updates: &Updates) -> Option<UpdateToastKind> {
    match updates.state() {
        State::Disabled(Disabled::Health(msg)) => {
            let reason =
                crate::app_log::redact_private_paths(&format!("update health store failed: {msg}"));
            crate::app_log::error(&format!("update startup install failed: {reason}"));
            return Some(UpdateToastKind::Error {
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
            return Some(UpdateToastKind::Error {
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
    startup_report_toast(report)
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

fn startup_report_toast(report: &updates::StartupReport) -> Option<UpdateToastKind> {
    if let Some(PreviousHandoff::Unsettled(error)) = &report.previous_handoff {
        let reason = crate::app_log::redact_private_paths(&format!(
            "the previous update is not finished: {error}"
        ));
        crate::app_log::error(&format!("update startup install failed: {reason}"));
        return Some(UpdateToastKind::Error {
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
        return Some(UpdateToastKind::Error {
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
            Some(UpdateToastKind::Error {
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
            Some(UpdateToastKind::Error {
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
    let initial = startup_toast(&updates);
    let look = updates.look_again();
    let check_now = updates.startup_report().is_some_and(wants_check) || updates.has_own_copy();
    let mut owner = Owner {
        source: Source::Live(updates),
        check_origin: Origin::Auto,
        download_failed: false,
        download_progress_seen: false,
        last_up_to_date: None,
        last_error: None,
        details_open: false,
        toast: None,
        next_toast_seq: 0,
        changing: false,
        recheck_choice: false,
        health: LaunchHealth::Pending,
        next_cleanup: None,
        startup: None,
        empty_start: None,
        card: false,
        engine_failed: false,
        painted: false,
        copy_told: false,
    };
    if let Some(kind) = initial {
        owner.set_toast(kind);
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
                    && matches!(
                        owner.summary(),
                        StateSummary::Idle | StateSummary::Suppressed
                    )
                {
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
                owner.set_toast(UpdateToastKind::Error {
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
                owner.set_toast(UpdateToastKind::Error {
                    key: "updates.installPreparationFailed",
                    version: None,
                    reason: format!("update launch health recording failed: {safe}"),
                    step: UpdateStep::Install,
                    occurred_at: local_time_now(),
                    retry: None,
                });
            }
            Some(Ok(report))
                if report.legacy_cleared
                    && owner.toast.is_none()
                    && (owner.source.live()).is_some_and(|it| it.told_report().is_some()) =>
            {
                owner.set_toast(UpdateToastKind::Applied {
                    version: APP_VERSION.to_owned(),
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
            let (kind, check_now) = (startup_report_toast(report), wants_check(report));
            if let Some(kind) = kind {
                owner.set_toast(kind);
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

pub(crate) fn progress(cx: &App) -> Option<Option<u8>> {
    let owner = cx.try_global::<Owner>()?;
    match owner.summary() {
        StateSummary::Downloading { percent, .. } => {
            if owner.download_progress_seen || percent > 0 {
                Some(Some(percent.min(100)))
            } else {
                Some(None)
            }
        }
        StateSummary::Checking
        | StateSummary::Stopping
        | StateSummary::Preserving { .. }
        | StateSummary::Rechecking { .. } => Some(None),
        _ => None,
    }
}

pub(crate) fn status_presentation(cx: &App) -> Option<StatusPresentation> {
    let owner = cx.try_global::<Owner>()?;
    let strings = &cx.global::<Settings>().active.strings;
    let summary = owner.summary();
    let mut status = project_status(
        &summary,
        owner.check_origin,
        owner.download_failed,
        owner.download_progress_seen,
        strings,
    )?;
    if let Some(text) = blocked_offer(owner, &summary, strings) {
        status.tooltip.clone_from(&text);
        status.announcement = Some(text);
    }
    if let Some((ready, _)) = other_ready(owner, &summary) {
        let title = strings.text(ready.title);
        status.label = strings.text(ready.action).to_owned();
        status.tooltip = title.to_owned();
        status.announcement = Some(title.to_owned());
    }
    Some(status)
}

/// The text keys of a version that is ready.
struct Ready {
    title: &'static str,
    description: &'static str,
    action: &'static str,
}

fn ready_texts(way: &Way) -> Ready {
    match way {
        Way::NewerCopy(_) => Ready {
            title: "updates.newerCopyTitle",
            description: "updates.newerCopyDescription",
            action: "updates.openNewerCopyAction",
        },
        Way::CopyDidNotStart { .. } => Ready {
            title: "updates.copyNotStartedTitle",
            description: "updates.copyNotStartedDescription",
            action: "updates.openAgainAction",
        },
        Way::Administrator => Ready {
            title: "updates.readyTitle",
            description: "updates.administratorReadyDescription",
            action: "updates.quitAndOpenAction",
        },
        Way::Itself | Way::Offered { .. } | Way::ForMe => Ready {
            title: "updates.readyTitle",
            description: "updates.readyDescription",
            action: "updates.installAction",
        },
    }
}

/// The texts and the version, where the app does not simply replace itself.
fn other_ready<'a>(owner: &Owner, state: &'a StateSummary) -> Option<(Ready, &'a str)> {
    let StateSummary::Ready { version } = state else {
        return None;
    };
    let way = owner.way();
    matches!(
        way,
        Way::NewerCopy(_) | Way::CopyDidNotStart { .. } | Way::Administrator
    )
    .then(|| (ready_texts(way), &**version))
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

pub(crate) fn ready_title(cx: &App) -> &'static str {
    ready_texts(way(cx)).title
}

pub(crate) fn ready_description(version: &str, cx: &App) -> String {
    let strings = &cx.global::<Settings>().active.strings;
    ready_text(way(cx), version, strings)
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
    second_way(cx.try_global::<Owner>()?)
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

pub(crate) fn offer_description(version: &str, cx: &App) -> String {
    let strings = &cx.global::<Settings>().active.strings;
    let state = StateSummary::Available {
        version: version.to_owned(),
    };
    cx.try_global::<Owner>()
        .and_then(|owner| blocked_offer(owner, &state, strings))
        .unwrap_or_else(|| offer_text("updates.offerDescription", version, strings))
}

pub(crate) fn panel_status(cx: &App) -> Option<PanelStatus> {
    let owner = cx.try_global::<Owner>()?;
    let strings = &cx.global::<Settings>().active.strings;
    let summary = if owner.checking_quietly() {
        StateSummary::Idle
    } else {
        owner.summary()
    };
    let mut status = project_panel_status(
        &summary,
        owner.download_failed,
        owner.download_progress_seen,
        owner.last_up_to_date.as_ref(),
        owner.last_error.as_ref(),
        owner.toast.as_ref(),
        strings,
    )?;
    if let Some(text) = blocked_offer(owner, &summary, strings) {
        status.text = text;
    }
    if !status.error
        && let Some((_, version)) = other_ready(owner, &summary)
    {
        status.text = ready_text(owner.way(), version, strings);
    }
    Some(status)
}

fn second_item(other: Command, owner: &Owner, strings: &Strings) -> DialogActionItem {
    DialogActionItem {
        action: DialogAction::Command(other),
        role: DialogButtonRole::Secondary,
        label: strings.text(other.default_label()).to_owned(),
        disabled: owner.changing,
    }
}

pub(crate) fn dialog_presentation(cx: &App) -> DialogPresentation {
    let strings = &cx.global::<Settings>().active.strings;
    let Some(owner) = cx.try_global::<Owner>() else {
        return project_dialog(
            &StateSummary::Disabled,
            false,
            false,
            false,
            None,
            None,
            None,
            strings,
        );
    };
    let summary = owner.summary();
    let mut dialog = project_dialog(
        &summary,
        owner.changing,
        owner.download_failed,
        owner.download_progress_seen,
        owner.last_up_to_date.as_ref(),
        owner.last_error.as_ref(),
        owner.toast.as_ref(),
        strings,
    );
    if let Some(text) = blocked_offer(owner, &summary, strings) {
        dialog.description = text;
        let command = taking(owner);
        for item in &mut dialog.actions {
            if item.action == DialogAction::Command(Command::Download) {
                item.action = DialogAction::Command(command);
                item.label = strings.text(command.default_label()).to_owned();
            }
        }
        if let Some(other) = second_way(owner) {
            let last = dialog.actions.len().saturating_sub(1);
            dialog
                .actions
                .insert(last, second_item(other, owner, strings));
        }
        if let Some(blocked) = owner.obstacle() {
            dialog.detail = Some(crate::app_log::redact_private_paths(blocked.detail.trim()));
            dialog.actions.push(details_item(strings));
        }
    }
    if let Some((ready, version)) = other_ready(owner, &summary) {
        if !dialog.error {
            dialog.title = strings.text(ready.title).to_owned();
            dialog.description = ready_text(owner.way(), version, strings);
        }
        for item in &mut dialog.actions {
            if item.action == DialogAction::Command(Command::Install) {
                item.label = strings.text(ready.action).to_owned();
            }
        }
        if let Some(other) = second_way(owner) {
            let last = dialog.actions.len().saturating_sub(1);
            dialog
                .actions
                .insert(last, second_item(other, owner, strings));
        }
    }
    dialog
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

pub(crate) fn toast(cx: &App) -> Option<UpdateToast> {
    cx.try_global::<Owner>()?.toast.clone()
}

pub(crate) fn is_checking(cx: &App) -> bool {
    cx.try_global::<Owner>()
        .is_some_and(|owner| matches!(owner.summary(), StateSummary::Checking))
}

pub(crate) fn is_downloading(cx: &App) -> bool {
    cx.try_global::<Owner>()
        .is_some_and(|owner| matches!(owner.summary(), StateSummary::Downloading { .. }))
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

pub(crate) fn format_up_to_date_title(status: &UpToDateStatus, strings: &Strings) -> String {
    match status {
        UpToDateStatus::Current { .. } => strings.text("updates.upToDateTitle").to_owned(),
        UpToDateStatus::OlderPublished { .. } | UpToDateStatus::NoPublished => {
            strings.text("updates.noNewerVersionTitle").to_owned()
        }
    }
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

fn offer_text_in(running: Identity, key: &'static str, version: &str, strings: &Strings) -> String {
    let successor = running == Identity::Next
        && ReleaseTag::parse_version(version).is_some_and(|tag| tag.channel() == Channel::Stable);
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

fn project_status(
    state: &StateSummary,
    check_origin: Origin,
    download_failed: bool,
    download_progress_seen: bool,
    strings: &Strings,
) -> Option<StatusPresentation> {
    let idle = || StatusPresentation {
        kind: StatusKind::Idle,
        label: format!("v{APP_VERSION}"),
        percent_label: None,
        tooltip: strings.text("settings.checkForUpdates").to_owned(),
        announcement: None,
        icon: "ph:arrows-clockwise",
        tone: StatusTone::Muted,
        action: Some(StatusAction::Check),
    };

    match state {
        StateSummary::Disabled => None,
        StateSummary::Idle | StateSummary::Suppressed => Some(idle()),
        // A background check stays quiet, as in Stable. Check takes it over.
        StateSummary::Checking if check_origin == Origin::Auto => Some(StatusPresentation {
            kind: StatusKind::Checking,
            tooltip: strings.text("updates.checkingStatus").to_owned(),
            ..idle()
        }),
        StateSummary::Checking => {
            let label = strings.text("updates.checkingStatus").to_owned();
            Some(StatusPresentation {
                kind: StatusKind::Checking,
                tooltip: label.clone(),
                announcement: Some(label.clone()),
                label,
                percent_label: None,
                icon: "ph:circle-notch",
                tone: StatusTone::Muted,
                action: None,
            })
        }
        StateSummary::Stopping => {
            let label = strings.text("taskManager.jobStopping").to_owned();
            Some(StatusPresentation {
                kind: StatusKind::Stopping,
                tooltip: label.clone(),
                announcement: Some(label.clone()),
                label,
                percent_label: None,
                icon: "ph:circle-notch",
                tone: StatusTone::Muted,
                action: None,
            })
        }
        StateSummary::Available { version } => {
            if download_failed {
                let tooltip = strings
                    .text("updates.toolbarDownloadFailedTooltip")
                    .replace("{version}", version);
                Some(StatusPresentation {
                    kind: StatusKind::DownloadFailed,
                    label: strings.text("updates.retryStatus").to_owned(),
                    percent_label: None,
                    announcement: Some(tooltip.clone()),
                    tooltip,
                    icon: "ph:warning",
                    tone: StatusTone::Warning,
                    action: Some(StatusAction::Download),
                })
            } else {
                let tooltip = strings
                    .text("updates.toolbarAvailableTooltip")
                    .replace("{version}", version);
                Some(StatusPresentation {
                    kind: StatusKind::Available,
                    label: strings.text("updates.availableTitle").to_owned(),
                    percent_label: None,
                    announcement: Some(tooltip.clone()),
                    tooltip,
                    icon: "ph:download-simple",
                    tone: StatusTone::Primary,
                    action: Some(StatusAction::Download),
                })
            }
        }
        StateSummary::Downloading { version, percent } => {
            if !download_progress_seen && *percent == 0 {
                let label = strings.text("updates.preparingStatus").to_owned();
                Some(StatusPresentation {
                    kind: StatusKind::Preparing,
                    tooltip: label.clone(),
                    announcement: Some(label.clone()),
                    label,
                    percent_label: None,
                    icon: "ph:circle-notch",
                    tone: StatusTone::Muted,
                    action: None,
                })
            } else {
                let clamped = (*percent).min(100);
                let label = strings.text("updates.downloadingTitle").to_owned();
                let tooltip = strings
                    .text("updates.downloadingStatus")
                    .replace("{version}", version)
                    .replace("{percent}", &clamped.to_string());
                Some(StatusPresentation {
                    kind: StatusKind::Downloading { percent: clamped },
                    announcement: Some(label.clone()),
                    label,
                    percent_label: Some(strings.format_percent(i64::from(clamped))),
                    tooltip,
                    icon: "ph:circle-notch",
                    tone: StatusTone::Muted,
                    action: None,
                })
            }
        }
        StateSummary::Ready { version } | StateSummary::Held { version, .. } => {
            let tooltip = strings
                .text("updates.toolbarReadyTooltip")
                .replace("{version}", version);
            Some(StatusPresentation {
                kind: StatusKind::Ready,
                label: strings.text("updates.restartStatus").to_owned(),
                percent_label: None,
                announcement: Some(tooltip.clone()),
                tooltip,
                icon: "ph:arrows-clockwise",
                tone: StatusTone::Primary,
                action: Some(StatusAction::OpenReady),
            })
        }
        StateSummary::Preserving { .. }
        | StateSummary::Rechecking { .. }
        | StateSummary::Exiting { .. } => {
            let label = strings.text("updates.restartingStatus").to_owned();
            Some(StatusPresentation {
                kind: StatusKind::Restarting,
                tooltip: label.clone(),
                announcement: Some(label.clone()),
                label,
                percent_label: None,
                icon: "ph:circle-notch",
                tone: StatusTone::Muted,
                action: None,
            })
        }
    }
}

/// Active update failure, whether its toast is still on screen or remembered after dismissal.
fn active_error<'a>(
    toast: Option<&'a UpdateToast>,
    last_error: Option<&'a LastError>,
) -> Option<(&'static str, Option<&'a str>, Option<String>)> {
    let (key, version, reason) = match (toast.map(|t| &t.kind), last_error) {
        (
            Some(UpdateToastKind::Error {
                key,
                version,
                reason,
                ..
            }),
            _,
        ) => (*key, version.as_deref(), reason.as_str()),
        (_, Some(error)) => (error.key, error.version.as_deref(), error.reason.as_str()),
        _ => return None,
    };
    let reason = reason.trim();
    Some((
        key,
        version,
        (!reason.is_empty()).then(|| reason.to_owned()),
    ))
}

/// The failure to describe: its text key and its reason, if there is one.
fn shown_error(
    toast: Option<&UpdateToast>,
    last_error: Option<&LastError>,
) -> (&'static str, Option<String>) {
    active_error(toast, last_error).map_or(("updates.downloadFailed", None), |(key, _, detail)| {
        (key, detail)
    })
}

fn ready_status(version: &str, last_error: Option<&LastError>, strings: &Strings) -> PanelStatus {
    if let Some(error) = last_error
        && error.step == UpdateStep::Install
        && error.version.as_deref() == Some(version)
    {
        return PanelStatus {
            text: format_error_text(error.key, Some(version), Some(&error.reason), strings),
            detail: (!error.reason.is_empty()).then(|| error.reason.clone()),
            error: true,
            percent: None,
        };
    }
    PanelStatus {
        text: offer_text("updates.readyDescription", version, strings),
        detail: None,
        error: false,
        percent: None,
    }
}

fn project_panel_status(
    state: &StateSummary,
    download_failed: bool,
    download_progress_seen: bool,
    last_up_to_date: Option<&UpToDateStatus>,
    last_error: Option<&LastError>,
    toast: Option<&UpdateToast>,
    strings: &Strings,
) -> Option<PanelStatus> {
    match state {
        StateSummary::Checking => Some(PanelStatus {
            text: strings.text("updates.checkingStatus").to_owned(),
            detail: None,
            error: false,
            percent: None,
        }),
        StateSummary::Stopping => Some(PanelStatus {
            text: strings.text("taskManager.jobStopping").to_owned(),
            detail: None,
            error: false,
            percent: None,
        }),
        StateSummary::Downloading { version, percent } => {
            if !download_progress_seen && *percent == 0 {
                Some(PanelStatus {
                    text: strings.text("updates.preparingStatus").to_owned(),
                    detail: None,
                    error: false,
                    percent: None,
                })
            } else {
                let clamped = (*percent).min(100);
                Some(PanelStatus {
                    text: strings
                        .text("updates.downloadingDescription")
                        .replace("{version}", version)
                        .replace("{percent}", &clamped.to_string()),
                    detail: None,
                    error: false,
                    percent: Some(clamped),
                })
            }
        }
        StateSummary::Preserving { .. }
        | StateSummary::Rechecking { .. }
        | StateSummary::Exiting { .. } => Some(PanelStatus {
            text: strings.text("updates.restartingStatus").to_owned(),
            detail: None,
            error: false,
            percent: None,
        }),
        StateSummary::Held { key, .. } => Some(PanelStatus {
            text: strings.text(key).to_owned(),
            detail: None,
            error: true,
            percent: None,
        }),
        StateSummary::Ready { version } => Some(ready_status(version, last_error, strings)),
        StateSummary::Available { version } => {
            if download_failed {
                let (error_key, error_detail) = shown_error(toast, last_error);
                Some(PanelStatus {
                    text: format_error_text(error_key, None, error_detail.as_deref(), strings),
                    detail: error_detail,
                    error: true,
                    percent: None,
                })
            } else {
                Some(PanelStatus {
                    text: offer_text("updates.offerDescription", version, strings),
                    detail: None,
                    error: false,
                    percent: None,
                })
            }
        }
        StateSummary::Idle | StateSummary::Suppressed => {
            if let Some(status) = last_up_to_date {
                Some(PanelStatus {
                    text: format_up_to_date_description(status, strings),
                    detail: None,
                    error: false,
                    percent: None,
                })
            } else if let Some((key, version, detail)) = active_error(toast, last_error) {
                Some(PanelStatus {
                    text: format_error_text(key, version, detail.as_deref(), strings),
                    detail,
                    error: true,
                    percent: None,
                })
            } else {
                None
            }
        }
        StateSummary::Disabled => {
            active_error(toast, last_error).map(|(key, version, detail)| PanelStatus {
                text: format_error_text(key, version, detail.as_deref(), strings),
                detail,
                error: true,
                percent: None,
            })
        }
    }
}

/// Opens or closes `DialogPresentation::detail`.
fn details_item(strings: &Strings) -> DialogActionItem {
    DialogActionItem {
        action: DialogAction::Details,
        role: DialogButtonRole::Disclosure,
        label: strings.text("errors.runtime.details").to_owned(),
        disabled: false,
    }
}

#[allow(clippy::too_many_arguments)]
fn project_dialog(
    state: &StateSummary,
    changing: bool,
    download_failed: bool,
    download_progress_seen: bool,
    last_up_to_date: Option<&UpToDateStatus>,
    last_error: Option<&LastError>,
    toast: Option<&UpdateToast>,
    strings: &Strings,
) -> DialogPresentation {
    let enabled = |cmd: Command| !changing && cmd.admitted_summary(state);
    let cmd_item =
        |cmd: Command, role: DialogButtonRole, label_key: &'static str| DialogActionItem {
            action: DialogAction::Command(cmd),
            role,
            label: strings.text(label_key).to_owned(),
            disabled: !enabled(cmd),
        };
    let close_item = || DialogActionItem {
        action: DialogAction::Close,
        role: DialogButtonRole::Secondary,
        label: strings.text("settings.close").to_owned(),
        disabled: false,
    };

    let mut presentation = match state {
        StateSummary::Checking => DialogPresentation {
            title: strings.text("updates.checkingTitle").to_owned(),
            description: strings.text("updates.checkingDescription").to_owned(),
            detail: None,
            error: false,
            progress: Some(None),
            actions: vec![
                cmd_item(Command::Cancel, DialogButtonRole::Ghost, "common.cancel"),
                close_item(),
            ],
        },
        StateSummary::Stopping => DialogPresentation {
            title: strings.text("settings.updates").to_owned(),
            description: strings.text("taskManager.jobStopping").to_owned(),
            detail: None,
            error: false,
            progress: Some(None),
            actions: vec![close_item()],
        },
        StateSummary::Available { version } => {
            let (title, description, detail, error, download_label) = if download_failed {
                let (error_key, error_detail) = shown_error(toast, last_error);
                (
                    strings.text("updates.errorTitle").to_owned(),
                    format_error_text(error_key, None, error_detail.as_deref(), strings),
                    error_detail,
                    true,
                    "updates.retryStatus",
                )
            } else {
                (
                    offer_text("updates.availableTitle", version, strings),
                    offer_text("updates.availableDescription", version, strings),
                    None,
                    false,
                    "updates.downloadAction",
                )
            };
            DialogPresentation {
                title,
                description,
                detail,
                error,
                progress: None,
                actions: vec![
                    cmd_item(
                        Command::Defer,
                        DialogButtonRole::Ghost,
                        "updates.deferAction",
                    ),
                    cmd_item(Command::Skip, DialogButtonRole::Ghost, "updates.skipAction"),
                    cmd_item(Command::Download, DialogButtonRole::Primary, download_label),
                ],
            }
        }
        StateSummary::Downloading { version, percent } => {
            let (description, progress) = if !download_progress_seen && *percent == 0 {
                (
                    strings.text("updates.preparingStatus").to_owned(),
                    Some(None),
                )
            } else {
                let clamped = (*percent).min(100);
                (
                    strings
                        .text("updates.downloadingDescription")
                        .replace("{version}", version)
                        .replace("{percent}", &clamped.to_string()),
                    Some(Some(clamped)),
                )
            };
            DialogPresentation {
                title: strings.text("updates.downloadingTitle").to_owned(),
                description,
                detail: None,
                error: false,
                progress,
                actions: vec![
                    cmd_item(Command::Cancel, DialogButtonRole::Ghost, "common.cancel"),
                    close_item(),
                ],
            }
        }
        StateSummary::Ready { version } => {
            let status = ready_status(version, last_error, strings);
            DialogPresentation {
                title: strings
                    .text(if status.error {
                        "updates.errorTitle"
                    } else {
                        "updates.readyTitle"
                    })
                    .to_owned(),
                description: status.text,
                detail: status.detail,
                error: status.error,
                progress: None,
                actions: vec![
                    cmd_item(
                        Command::Defer,
                        DialogButtonRole::Ghost,
                        "updates.deferAction",
                    ),
                    cmd_item(Command::Skip, DialogButtonRole::Ghost, "updates.skipAction"),
                    cmd_item(
                        Command::Install,
                        DialogButtonRole::Primary,
                        "updates.installAction",
                    ),
                ],
            }
        }
        StateSummary::Preserving { .. } | StateSummary::Rechecking { .. } => DialogPresentation {
            title: strings.text("settings.updates").to_owned(),
            description: strings.text("updates.restartingStatus").to_owned(),
            detail: None,
            error: false,
            progress: Some(None),
            actions: vec![
                cmd_item(Command::Cancel, DialogButtonRole::Ghost, "common.cancel"),
                close_item(),
            ],
        },
        StateSummary::Held { key, .. } => DialogPresentation {
            title: strings.text("updates.restartHeldTitle").to_owned(),
            description: strings.text(key).to_owned(),
            detail: None,
            error: true,
            progress: None,
            actions: vec![cmd_item(
                Command::Cancel,
                DialogButtonRole::Secondary,
                "common.cancel",
            )],
        },
        StateSummary::Exiting { .. } => DialogPresentation {
            title: strings.text("settings.updates").to_owned(),
            description: strings.text("updates.restartingStatus").to_owned(),
            detail: None,
            error: false,
            progress: None,
            actions: vec![close_item()],
        },
        StateSummary::Idle | StateSummary::Suppressed => {
            let (title, description, detail, error) = if let Some(status) = last_up_to_date {
                (
                    format_up_to_date_title(status, strings),
                    format_up_to_date_description(status, strings),
                    None,
                    false,
                )
            } else if let Some((key, version, detail)) = active_error(toast, last_error) {
                (
                    strings.text("updates.errorTitle").to_owned(),
                    format_error_text(key, version, detail.as_deref(), strings),
                    detail,
                    true,
                )
            } else {
                (
                    strings.text("settings.updates").to_owned(),
                    strings
                        .text("about.version")
                        .replace("{version}", APP_VERSION),
                    None,
                    false,
                )
            };
            let mut actions = vec![close_item()];
            if enabled(Command::Check) {
                actions.push(cmd_item(
                    Command::Check,
                    DialogButtonRole::Primary,
                    "settings.checkForUpdates",
                ));
            }
            DialogPresentation {
                title,
                description,
                detail,
                error,
                progress: None,
                actions,
            }
        }
        StateSummary::Disabled => {
            let (title, description, detail, error) =
                if let Some((key, version, detail)) = active_error(toast, last_error) {
                    (
                        strings.text("updates.errorTitle").to_owned(),
                        format_error_text(key, version, detail.as_deref(), strings),
                        detail,
                        true,
                    )
                } else {
                    (
                        strings.text("updates.unsupportedTitle").to_owned(),
                        strings.text("updates.unsupportedDescription").to_owned(),
                        None,
                        false,
                    )
                };
            DialogPresentation {
                title,
                description,
                detail,
                error,
                progress: None,
                actions: vec![close_item()],
            }
        }
    };
    if presentation.detail.is_some() {
        presentation.actions.push(details_item(strings));
    }
    presentation
}

const OCCUPIED: &str = "EVB Viewer is running";

#[derive(Clone, Debug, PartialEq, Eq)]
enum EventResolution {
    Ignore,
    /// A quiet automatic check succeeded with no newer version; clears an old
    /// failed check in Settings while keeping any unfinished installation error.
    QuietCheckSucceeded,
    DismissSkippedOffer,
    OpenModalOrToast(UpdateToastKind),
    ShowToast {
        toast: UpdateToastKind,
        close_modal: bool,
        mark_download_failed: bool,
        mark_up_to_date: Option<UpToDateStatus>,
    },
}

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

#[allow(clippy::too_many_arguments)]
fn resolve_event(
    event: &Event,
    state: &StateSummary,
    origin: Origin,
    was_download: bool,
    was_installing: bool,
    skipped: bool,
    offered_version: Option<&str>,
    occurred_at: String,
) -> EventResolution {
    match event {
        Event::Available => {
            let StateSummary::Available { version } = state else {
                return EventResolution::Ignore;
            };
            if origin == Origin::Auto && skipped {
                return EventResolution::DismissSkippedOffer;
            }
            let toast = UpdateToastKind::OfferAvailable {
                version: version.clone(),
            };
            if origin == Origin::Manual {
                EventResolution::OpenModalOrToast(toast)
            } else {
                EventResolution::ShowToast {
                    toast,
                    close_modal: false,
                    mark_download_failed: false,
                    mark_up_to_date: None,
                }
            }
        }
        Event::Ready => {
            let StateSummary::Ready { version } = state else {
                return EventResolution::Ignore;
            };
            // Only a newer copy of this user is ready without a download.
            if origin == Origin::Auto && skipped {
                return EventResolution::DismissSkippedOffer;
            }
            let toast = UpdateToastKind::ReadyToInstall {
                version: version.clone(),
            };
            EventResolution::ShowToast {
                toast,
                close_modal: false,
                mark_download_failed: false,
                mark_up_to_date: None,
            }
        }
        // The installed EVB Viewer may not start any more, so this is told even if
        // nobody asked.
        Event::Unsettled(reason) => EventResolution::ShowToast {
            toast: UpdateToastKind::Error {
                key: "updates.installFailed",
                version: None,
                reason: reason.clone(),
                step: UpdateStep::Install,
                occurred_at,
                retry: Some(Command::Check),
            },
            close_modal: origin == Origin::Manual,
            mark_download_failed: false,
            mark_up_to_date: None,
        },
        // Nobody else knows where that copy is.
        Event::CopyKept(copy) => EventResolution::ShowToast {
            toast: UpdateToastKind::Error {
                key: "updates.copyKept",
                version: None,
                reason: copy.display().to_string(),
                step: UpdateStep::Install,
                occurred_at,
                retry: Some(Command::Check),
            },
            close_modal: origin == Origin::Manual,
            mark_download_failed: false,
            mark_up_to_date: None,
        },
        Event::UpToDate(_) | Event::Suppressed if origin == Origin::Auto => {
            EventResolution::QuietCheckSucceeded
        }
        _ if origin == Origin::Auto => EventResolution::Ignore,
        Event::UpToDate(latest) => {
            let status = UpToDateStatus::from_latest(latest.as_ref(), APP_VERSION);
            EventResolution::ShowToast {
                toast: UpdateToastKind::UpToDate(status.clone()),
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: Some(status),
            }
        }
        // The offer was replaced by a release without a build for this system.
        Event::NoFeed(_) if was_download || was_installing => EventResolution::ShowToast {
            toast: UpdateToastKind::UpToDate(UpToDateStatus::NoPublished),
            close_modal: true,
            mark_download_failed: false,
            mark_up_to_date: Some(UpToDateStatus::NoPublished),
        },
        Event::NoFeed(tag) => EventResolution::ShowToast {
            toast: UpdateToastKind::Error {
                key: "updates.feedUnavailable",
                version: Some(tag.version().to_owned()),
                reason: format!("no update feed published for release {}", tag.version()),
                step: UpdateStep::Check,
                occurred_at,
                retry: None,
            },
            close_modal: true,
            mark_download_failed: false,
            mark_up_to_date: None,
        },
        Event::Suppressed => {
            let version = offered_version.map(str::to_owned);
            let reason = match &version {
                Some(v) => {
                    format!("release {v} is suppressed after previous failed update attempts")
                }
                None => "release is suppressed after previous failed update attempts".to_owned(),
            };
            EventResolution::ShowToast {
                toast: UpdateToastKind::Error {
                    key: "updates.installSuppressed",
                    version,
                    reason,
                    step: UpdateStep::Install,
                    occurred_at,
                    retry: None,
                },
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: None,
            }
        }
        Event::InstallFailed(reason) => EventResolution::ShowToast {
            toast: UpdateToastKind::Error {
                key: "updates.installFailed",
                version: offered_version.map(str::to_owned),
                reason: reason.clone(),
                step: UpdateStep::Install,
                occurred_at,
                retry: Some(Command::Check),
            },
            close_modal: true,
            mark_download_failed: false,
            mark_up_to_date: None,
        },
        Event::Occupied => EventResolution::ShowToast {
            toast: UpdateToastKind::Error {
                key: "updates.successorOccupied",
                version: offered_version.map(str::to_owned),
                reason: OCCUPIED.to_owned(),
                step: UpdateStep::Install,
                occurred_at,
                retry: Some(Command::Install),
            },
            close_modal: true,
            mark_download_failed: false,
            mark_up_to_date: None,
        },
        Event::InstallBlocked(problem, reason) => {
            let (key, retry) = blocked_install(*problem);
            EventResolution::ShowToast {
                toast: UpdateToastKind::Error {
                    key,
                    version: offered_version.map(str::to_owned),
                    reason: reason.clone(),
                    step: UpdateStep::Install,
                    occurred_at,
                    retry: Some(retry),
                },
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: None,
            }
        }
        Event::Refused(refusal) => {
            let (retry, version) = match state {
                StateSummary::Available { version } => {
                    (Some(Command::Download), Some(version.clone()))
                }
                StateSummary::Ready { version } => (Some(Command::Install), Some(version.clone())),
                StateSummary::Idle => (Some(Command::Check), None),
                _ => (None, None),
            };
            let key = match Problem::from(refusal) {
                problem @ (Problem::Network | Problem::Busy) => blocked_install(problem).0,
                problem @ (Problem::NoSpace | Problem::Unverified)
                    if was_download || was_installing =>
                {
                    blocked_install(problem).0
                }
                _ if was_installing => "updates.installPreparationFailed",
                _ if was_download => "updates.downloadFailed",
                _ => "updates.checkFailed",
            };
            EventResolution::ShowToast {
                toast: UpdateToastKind::Error {
                    key,
                    version: version.or_else(|| offered_version.map(str::to_owned)),
                    reason: refusal.to_string(),
                    step: refusal_step(refusal, was_download, was_installing),
                    occurred_at,
                    retry,
                },
                close_modal: true,
                mark_download_failed: was_download && retry == Some(Command::Download),
                mark_up_to_date: None,
            }
        }
        Event::Stale | Event::Exit => EventResolution::Ignore,
    }
}

pub(crate) fn dismiss_toast(seq: u64, cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    if held(cx) {
        perform(Command::Cancel, cx);
        return;
    }
    let owner = cx.global_mut::<Owner>();
    if owner.toast.as_ref().is_some_and(|t| t.seq == seq) {
        owner.clear_toast();
        cx.refresh_windows();
    }
}

pub(crate) fn expire_toast(seq: u64, cx: &mut App) {
    if !cx.has_global::<Owner>() || held(cx) {
        return;
    }
    let owner = cx.global_mut::<Owner>();
    if owner.toast.as_ref().is_some_and(|t| t.seq == seq) {
        owner.clear_toast();
        cx.refresh_windows();
    }
}

/// Opening `Panel::Updates` retires any offer/ready toast so closing the modal
/// does not immediately re-show the same toast.
pub(crate) fn clear_offer_toast(cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let owner = cx.global_mut::<Owner>();
    if owner.toast.as_ref().is_some_and(|t| t.kind.is_offer()) {
        owner.clear_toast();
        cx.refresh_windows();
    }
}

/// Closing a refusal is a decision to stay. Hiding a progress indicator or
/// closing the panel during a download or recheck does not cancel it.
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
    Defer,
    Skip,
    Install,
    Cancel,
}

impl Command {
    // Stable positions prevent a delayed click or Enter from consenting to
    // installation just as a download completes.
    #[cfg(test)]
    pub(crate) const ALL: [Self; 9] = [
        Self::Check,
        Self::Download,
        Self::DownloadForMe,
        Self::DownloadForAdministrator,
        Self::DownloadPage,
        Self::Defer,
        Self::Skip,
        Self::Install,
        Self::Cancel,
    ];

    pub(crate) fn label(self, cx: &App) -> &'static str {
        let owner = cx.global::<Owner>();
        if self == Self::Download
            && matches!(owner.summary(), StateSummary::Available { .. })
            && owner.download_failed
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
            Self::Defer => "updates.deferAction",
            Self::Skip => "updates.skipAction",
            Self::Install => "updates.installAction",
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
            // C9 (§7 Second review): Defer and Skip work both before and after Download.
            Self::DownloadPage | Self::Defer | Self::Skip => {
                matches!(state, Available { .. } | Ready { .. })
            }
            Self::Install => matches!(state, Ready { .. }),
            Self::Cancel => matches!(
                state,
                Checking | Downloading { .. } | Preserving { .. } | Held { .. } | Rechecking { .. }
            ),
        }
    }
}

/// The version and action phase actually painted in this window.
pub(crate) fn offer_frame(cx: &App) -> Option<StateSummary> {
    use StateSummary::{Available, Ready};
    cx.try_global::<Owner>()
        .map(Owner::summary)
        .filter(|s| matches!(s, Available { .. } | Ready { .. }))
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
    // Keep following Nightly after crossing to a Stable with no previous choice.
    if command == Command::Install
        && nightly_choice(cx) == Some(true)
        && cx.global::<Settings>().native_nightly().is_none()
        && let StateSummary::Ready { version } = cx.global::<Owner>().summary()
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
                let was_quiet = owner.checking_quietly();
                owner.check_origin = Origin::Manual;
                owner.download_failed = false;
                owner.last_up_to_date = None;
                owner.last_error = None;
                owner.clear_toast();
                if let Source::Mock(mock) = &mut owner.source {
                    if !was_quiet {
                        mock.attempt += 1;
                    }
                    mock.state = StateSummary::Checking;
                }
            }
            Command::Download | Command::DownloadForMe | Command::DownloadForAdministrator => {
                owner.download_failed = false;
                owner.download_progress_seen = false;
                owner.last_up_to_date = None;
                owner.last_error = None;
                owner.clear_toast();
                if let Source::Mock(mock) = &mut owner.source
                    && let StateSummary::Available { version } = &mock.state
                {
                    mock.state = StateSummary::Downloading {
                        version: version.clone(),
                        percent: 0,
                    };
                }
                session::close_updates_dialog(cx);
            }
            Command::DownloadPage => {
                owner.clear_toast();
                session::close_updates_dialog(cx);
            }
            Command::Defer | Command::Skip => {
                owner.download_failed = false;
                owner.last_error = None;
                owner.clear_toast();
                if let Source::Mock(mock) = &mut owner.source {
                    mock.state = StateSummary::Idle;
                }
                session::close_updates_dialog(cx);
            }
            Command::Install => {
                owner.last_error = None;
                owner.clear_toast();
                if let Source::Mock(mock) = &mut owner.source
                    && let StateSummary::Ready { version } = &mock.state
                {
                    mock.state = StateSummary::Preserving {
                        version: version.clone(),
                    };
                }
                session::close_updates_dialog(cx);
            }
            Command::Cancel => {
                owner.download_failed = false;
                owner.last_error = None;
                owner.clear_toast();
                let mut clear_restart = false;
                if let Source::Mock(mock) = &mut owner.source {
                    mock.attempt += 1;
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
            owner.clear_toast();
            session::close_updates_dialog(cx);
            if let Some(page) = page {
                cx.open_url(&page);
            }
        }
        Command::Defer => {
            let owner = cx.global_mut::<Owner>();
            if let Some(updates) = owner.source.live_mut() {
                updates.dismiss_offer();
            }
            owner.download_failed = false;
            owner.last_error = None;
            owner.clear_toast();
            session::close_updates_dialog(cx);
        }
        Command::Skip => {
            let tag = {
                let owner = cx.global::<Owner>();
                let Some(updates) = owner.source.live() else {
                    return;
                };
                match updates.state() {
                    State::Available(offer, _) => offer.tag.clone(),
                    State::Ready(tag) => tag.clone(),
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
                owner.download_failed = false;
                owner.download_progress_seen = false;
                owner.last_up_to_date = None;
                owner.last_error = None;
                owner.clear_toast();
                session::close_updates_dialog(cx);
                cx.spawn(async move |cx| {
                    while let Some(progress) = rx.next().await {
                        cx.update(|cx| {
                            let owner = cx.global_mut::<Owner>();
                            let advanced = owner
                                .source
                                .live_mut()
                                .is_some_and(|updates| updates.advance(progress));
                            if advanced {
                                owner.download_progress_seen = true;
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
                    owner.download_failed = false;
                    owner.last_error = None;
                    owner.clear_toast();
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
    // The running check answers the user, a second one would tell no more.
    let taken_over = origin == Origin::Manual && owner.checking_quietly();
    #[cfg(test)]
    if let Source::Mock(mock) = &mut owner.source {
        let can_start = Command::Check.admitted_summary(&mock.state);
        if taken_over || can_start {
            if can_start {
                mock.attempt += 1;
                mock.state = StateSummary::Checking;
                mock.performed.push(Command::Check);
            }
            owner.check_origin = origin;
            owner.download_failed = false;
            owner.last_up_to_date = None;
            if origin == Origin::Manual {
                owner.last_error = None;
                if owner
                    .toast
                    .as_ref()
                    .is_some_and(|t| !matches!(t.kind, UpdateToastKind::Applied { .. }))
                {
                    owner.clear_toast();
                }
            }
            cx.refresh_windows();
        }
        return;
    }
    let job = owner.source.live_mut().and_then(|updates| {
        updates.set_native_nightly(nightly);
        updates.set_skipped(skipped);
        updates.check()
    });
    if taken_over || job.is_some() {
        let owner = cx.global_mut::<Owner>();
        owner.check_origin = origin;
        owner.download_failed = false;
        owner.last_up_to_date = None;
        if origin == Origin::Manual {
            owner.last_error = None;
            // Manual checking is shown exclusively in the status bar / Settings;
            // never emit a "Checking for updates..." toast, and clear any prior
            // check result toast so stale messages don't linger.
            if owner
                .toast
                .as_ref()
                .is_some_and(|t| !matches!(t.kind, UpdateToastKind::Applied { .. }))
            {
                owner.clear_toast();
            }
        }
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
    Command::Defer.enabled(cx)
        || Command::Check.enabled(cx)
        || Command::Cancel.enabled(cx) && is_checking(cx)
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
    perform(Command::Defer, cx);
    let owner = cx.global_mut::<Owner>();
    owner.last_up_to_date = None;
    owner.clear_check_error();
    if let Some(t) = &owner.toast
        && matches!(t.kind, UpdateToastKind::UpToDate(_))
    {
        owner.clear_toast();
    }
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
                perform_shown(Command::Install, &shown, cx);
            } else if committed {
                perform(Command::Defer, cx);
            } else {
                let reason = "could not save update preference".to_owned();
                crate::app_log::error(&reason);
                owner.set_toast(UpdateToastKind::Error {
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
        owner.clear_toast();
        cx.refresh_windows();
    }
}

fn workspace_settled(cx: &App) -> bool {
    let workspace = cx.global::<Workspace>();
    cx.global::<Settings>().settled()
        && !workspace.presenting
        && workspace.queue.active == 0
        && workspace.queue.items.is_empty()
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
    owner.clear_toast();
    session::close_updates_dialog(cx);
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
    ticket: updates::PreservationTicket,
    written: Result<(), &'static str>,
    cx: &mut App,
) {
    let result = match written {
        Ok(()) if workspace_settled(cx) && !session::is_changing(cx) => Ok(()),
        _ if cx.global::<Settings>().refusal_unsaved() => Err("errors.settings.refusalNotKept"),
        Err(key) => Err(key),
        Ok(()) => Err(session::restart_hold_key(cx)),
    };
    let (step, held) = {
        let owner = cx.global_mut::<Owner>();
        let Some(updates) = owner.source.live_mut() else {
            return;
        };
        let step = updates.preservation_finished(ticket, result);
        let held = match updates.state() {
            State::Held { tag, reason } => Some(UpdateToastKind::RestartHeld {
                version: tag.version().to_owned(),
                key: reason,
            }),
            _ => None,
        };
        (step, held)
    };
    match step {
        InstallStep::Stale => return,
        // Keep Cancel actionable until the user acknowledges the refusal.
        InstallStep::Held => {
            session::clear_update_restart(cx);
            session::close_updates_dialog(cx);
            if let Some(toast) = held {
                cx.global_mut::<Owner>().set_toast(toast);
            }
            session::present_restart_held(cx);
        }
        InstallStep::Recheck(job) => {
            session::close_updates_dialog(cx);
            session::seal_for_update_restart(cx);
            cx.global_mut::<Owner>().check_origin = Origin::Manual;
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
        Origin::Manual => "manual",
    };
    let offered_label = version.unwrap_or("none");
    let safe_reason = crate::app_log::redact_private_paths(reason.trim());
    format!(
        "update {origin_label} {} failed (running={APP_VERSION}, offered={offered_label}): {safe_reason}",
        step.as_str()
    )
}

fn apply_resolution(resolution: EventResolution, cx: &mut App) {
    match resolution {
        // A quiet outcome may still have ended an ongoing status. Let it
        // reach the common refresh without showing a notification.
        EventResolution::Ignore => {}
        EventResolution::QuietCheckSucceeded => {
            cx.global_mut::<Owner>().clear_check_error();
        }
        EventResolution::DismissSkippedOffer => {
            let owner = cx.global_mut::<Owner>();
            if let Some(updates) = owner.source.live_mut() {
                updates.dismiss_offer();
            }
            owner.clear_check_error();
        }
        EventResolution::OpenModalOrToast(toast) => {
            let owner = cx.global_mut::<Owner>();
            owner.download_failed = false;
            owner.last_up_to_date = None;
            owner.last_error = None;
            owner.clear_toast();
            if !session::open_updates_dialog(cx) {
                let settings_visible = session::updates_settings_visible(cx);
                cx.global_mut::<Owner>()
                    .record_toast(toast, settings_visible);
            }
        }
        EventResolution::ShowToast {
            toast,
            close_modal,
            mark_download_failed,
            mark_up_to_date,
        } => {
            if close_modal {
                session::close_updates_dialog(cx);
            }
            let settings_visible = session::updates_settings_visible(cx);
            let owner = cx.global_mut::<Owner>();
            owner.download_failed = mark_download_failed;
            owner.last_up_to_date = mark_up_to_date;
            owner.record_toast(toast, settings_visible);
        }
    }
    cx.refresh_windows();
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
            let (event, download, installing, cohort, state_summary, offer_tag, offered_version) = {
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
                let summary = StateSummary::from(updates.state());
                let offer_tag = match updates.state() {
                    State::Available(offer, _) => Some(offer.tag.clone()),
                    State::Ready(tag) => Some(tag.clone()),
                    _ => None,
                };
                let offered_version = match updates.state() {
                    State::Available(offer, _) => Some(offer.tag.version().to_owned()),
                    State::Suppressed(version) => Some(version.clone()),
                    State::Ready(tag) => Some(tag.version().to_owned()),
                    _ => prior_version,
                };
                (
                    event,
                    download,
                    installing,
                    cohort,
                    summary,
                    offer_tag,
                    offered_version,
                )
            };
            let skipped = offer_tag
                .as_ref()
                .is_some_and(|tag| cx.global::<Settings>().skipped(tag));
            let told = event == Event::Ready
                && matches!(way(cx), Way::CopyDidNotStart { .. })
                && std::mem::replace(&mut cx.global_mut::<Owner>().copy_told, true);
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
            let resolution = resolve_event(
                &event,
                &state_summary,
                origin,
                download,
                installing,
                skipped || told,
                offered_version.as_deref(),
                local_time_now(),
            );
            apply_resolution(resolution, cx);
        });
    })
    .detach();
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) fn install_mock(state: StateSummary, cx: &mut App) {
        cx.set_global(Owner {
            source: Source::Mock(MockUpdates {
                native_build: None,
                state,
                obstacle: None,
                way: Way::Itself,
                performed: Vec::new(),
                attempt: 0,
            }),
            check_origin: Origin::Auto,
            download_failed: false,
            download_progress_seen: false,
            last_up_to_date: None,
            last_error: None,
            details_open: false,
            toast: None,
            next_toast_seq: 0,
            changing: false,
            recheck_choice: false,
            health: LaunchHealth::Pending,
            next_cleanup: None,
            startup: None,
            empty_start: None,
            card: false,
            engine_failed: false,
            painted: false,
            copy_told: false,
        });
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

    pub(crate) fn set_download_failed(failed: bool, cx: &mut App) {
        cx.global_mut::<Owner>().download_failed = failed;
        cx.refresh_windows();
    }

    pub(crate) fn set_download_progress_seen(seen: bool, cx: &mut App) {
        cx.global_mut::<Owner>().download_progress_seen = seen;
        cx.refresh_windows();
    }

    pub(crate) fn emit_toast(kind: UpdateToastKind, cx: &mut App) {
        cx.global_mut::<Owner>().set_toast(kind);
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
                | StateSummary::Rechecking { version } => Some(version.clone()),
                _ => None,
            },
            Source::Live(_) => None,
        };
        if let Source::Mock(mock) = &mut cx.global_mut::<Owner>().source {
            mock.state = next_state.clone();
        }
        let resolution = resolve_event(
            &event,
            &next_state,
            origin,
            was_download,
            was_installing,
            skipped,
            prior_version.as_deref(),
            local_time_now(),
        );
        apply_resolution(resolution, cx);
    }

    pub(crate) fn performed(cx: &App) -> Vec<Command> {
        match &cx.global::<Owner>().source {
            Source::Mock(mock) => mock.performed.clone(),
            Source::Live(_) => Vec::new(),
        }
    }

    pub(crate) fn check_attempt(cx: &App) -> u64 {
        match &cx.global::<Owner>().source {
            Source::Mock(mock) => mock.attempt,
            Source::Live(_) => 0,
        }
    }

    pub(crate) fn finish_check(attempt: u64, event: Event, next_state: StateSummary, cx: &mut App) {
        if check_attempt(cx) != attempt {
            return;
        }
        let origin = cx.global::<Owner>().check_origin;
        simulate_event(event, next_state, origin, false, false, false, cx);
    }

    pub(crate) fn summary(cx: &App) -> StateSummary {
        cx.global::<Owner>().summary()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::catalog::{LANGUAGES, Strings};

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
                toast(cx).unwrap().kind,
                UpdateToastKind::Error {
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
                startup_report_toast(&report),
                Some(UpdateToastKind::Error {
                    key: "updates.installFailed",
                    ..
                })
            ));
        }
        let report = startup_marker_report("0.1.626", 4.0);
        assert!(startup_report_toast(&report).is_none());
    }

    #[test]
    fn an_update_that_runs_is_no_failure_when_its_answer_got_lost() {
        let mut report = startup_marker_report("0.1.626", 1.0);
        report.previous_handoff = Some(PreviousHandoff::Linux(Reply::Refused {
            problem: Problem::Other,
            detail: "the installer ended without an answer".into(),
        }));
        assert!(matches!(
            startup_report_toast(&report),
            Some(UpdateToastKind::Error {
                key: "updates.installFailed",
                retry: Some(Command::Check),
                ..
            })
        ));
        report.legacy.as_mut().unwrap().installation_applied = true;
        assert!(startup_report_toast(&report).is_none());
    }

    #[test]
    fn an_unsettled_handoff_is_told_and_can_be_checked_again() {
        let mut report = startup_marker_report("0.1.626", 4.0);
        report.previous_handoff = Some(PreviousHandoff::Unsettled("cannot be read".into()));
        assert!(matches!(
            startup_report_toast(&report),
            Some(UpdateToastKind::Error { key: "updates.installPreparationFailed", reason, retry: Some(Command::Check), .. })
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
        assert!(startup_report_toast(&report).is_none());
        report.previous_handoff = Some(PreviousHandoff::Mac(
            evb_updater::macos::Outcome::NotApplied {
                reason: evb_updater::macos::Reason::Unavailable,
                detail: "release service unavailable".into(),
            },
        ));
        assert!(startup_report_toast(&report).is_some());
    }

    #[test]
    fn every_reason_to_stay_has_its_own_text_and_a_button_that_works() {
        let version = "0.1.631".to_owned();
        let mut keys = vec!["updates.installFailed"];
        for problem in [
            Problem::NotAuthorized,
            Problem::NeedsSignIn,
            Problem::NoPasswordDialog,
            Problem::NeedsAdministrator,
            Problem::ByHand,
            Problem::Misplaced,
            Problem::UpdateFolder,
            Problem::Busy,
            Problem::StillRunning,
            Problem::Dependencies,
            Problem::NoSpace,
            Problem::Network,
            Problem::Unverified,
            Problem::Changed,
            Problem::DidNotStart,
            Problem::Interrupted,
            Problem::RestartComputer,
            Problem::NotOpened,
            Problem::Incomplete,
        ] {
            let left = if problem.keeps_download() {
                StateSummary::Ready {
                    version: version.clone(),
                }
            } else {
                StateSummary::Idle
            };
            let EventResolution::ShowToast {
                toast:
                    UpdateToastKind::Error {
                        key,
                        retry: Some(retry),
                        ..
                    },
                ..
            } = resolve_event(
                &Event::InstallBlocked(problem, "because".into()),
                &left,
                Origin::Manual,
                false,
                true,
                false,
                Some(&version),
                "now".into(),
            )
            else {
                panic!("{problem:?} says nothing")
            };
            assert!(retry.admitted_summary(&left), "{problem:?}");
            assert!(!keys.contains(&key), "{key}");
            keys.push(key);

            let mut report = startup_marker_report("0.1.631", 1.);
            report.legacy = None;
            report.previous_handoff = Some(PreviousHandoff::Linux(Reply::Refused {
                problem,
                detail: "because".into(),
            }));
            match startup_report_toast(&report) {
                None => assert_eq!(problem, Problem::Changed),
                Some(UpdateToastKind::Error {
                    key: after, retry, ..
                }) => {
                    assert_eq!(after, key);
                    let check = !matches!(problem, Problem::RestartComputer | Problem::Incomplete);
                    assert_eq!(retry, check.then_some(Command::Check), "{problem:?}");
                }
                Some(other) => panic!("{problem:?}: {other:?}"),
            }
        }
    }

    /// The rights are looked at with the offer, so the user hears of them
    /// before the download and before the app closes.
    #[gpui::test]
    fn an_offer_without_the_rights_says_so_and_what_to_do(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(
                StateSummary::Available {
                    version: "0.1.631".into(),
                },
                cx,
            );
            test_support::set_obstacle(
                Blocked::new(
                    Problem::NeedsAdministrator,
                    "Permission denied (os error 13)",
                ),
                cx,
            );
            let dialog = dialog_presentation(cx);
            let reason = {
                let strings = &cx.global::<Settings>().active.strings;
                strings
                    .text(blocked_install(Problem::NeedsAdministrator).0)
                    .to_owned()
            };
            assert!(dialog.description.contains("0.1.631"));
            assert!(dialog.description.ends_with(&reason));
            assert!(!dialog.description.contains("os error"));
            assert_eq!(
                dialog.detail.as_deref(),
                Some("Permission denied (os error 13)")
            );
            assert_eq!(offer_description("0.1.631", cx), dialog.description);
            assert!(!Command::Download.enabled(cx) && Command::DownloadPage.enabled(cx));
        });
    }

    #[gpui::test]
    fn an_offer_without_the_rights_can_go_to_this_user_alone(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(
                StateSummary::Available {
                    version: "0.1.631".into(),
                },
                cx,
            );
            test_support::set_obstacle(Blocked::new(Problem::NeedsAdministrator, "no"), cx);
            assert!(!Command::DownloadForMe.enabled(cx));
            test_support::set_way(
                Way::Offered {
                    administrator: Administrator::Guided { first: false },
                },
                cx,
            );
            assert_eq!(offer(cx), Command::DownloadForMe);
            let text = |key| {
                let strings = &cx.global::<Settings>().active.strings;
                strings.text(key).to_owned()
            };
            let dialog = dialog_presentation(cx);
            assert!(
                dialog
                    .description
                    .contains(&text("updates.installForMeDescription"))
            );
            let everyone = text("updates.installForEveryoneDescription");
            assert!(dialog.description.ends_with(&everyone));
            assert_eq!(offer_description("0.1.631", cx), dialog.description);
            let actions = |cx: &App| {
                let actions = dialog_presentation(cx).actions.into_iter();
                actions.map(|item| item.action).collect::<Vec<_>>()
            };
            let ways = |second, first| {
                [
                    DialogAction::Command(Command::Defer),
                    DialogAction::Command(Command::Skip),
                    DialogAction::Command(second),
                    DialogAction::Command(first),
                    DialogAction::Details,
                ]
            };
            assert_eq!(
                actions(cx),
                ways(Command::DownloadForAdministrator, Command::DownloadForMe)
            );
            test_support::set_way(
                Way::Offered {
                    administrator: Administrator::Guided { first: true },
                },
                cx,
            );
            assert_eq!(offer(cx), Command::DownloadForAdministrator);
            assert_eq!(second_offer(cx), Some(Command::DownloadForMe));
            assert_eq!(
                actions(cx),
                ways(Command::DownloadForMe, Command::DownloadForAdministrator)
            );

            // The image would put the app elsewhere, so only its folder is named.
            test_support::set_way(
                Way::Offered {
                    administrator: Administrator::InFolder("/Applications/Utilities".into()),
                },
                cx,
            );
            assert_eq!(offer(cx), Command::DownloadForMe);
            assert_eq!(second_offer(cx), None);
            assert!(!Command::DownloadForAdministrator.enabled(cx));
            let description = dialog_presentation(cx).description;
            assert!(description.contains("/Applications/Utilities"));
            assert!(!description.contains(&everyone) && !description.contains("{folder}"));
            perform(Command::DownloadForMe, cx);
            assert_eq!(test_support::performed(cx), [Command::DownloadForMe]);
        });
    }

    /// The app only opens the image, so the texts say what the person has to do.
    #[gpui::test]
    fn an_image_for_an_administrator_says_what_comes_after_the_quit(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(
                StateSummary::Ready {
                    version: "0.1.631".into(),
                },
                cx,
            );
            test_support::set_way(Way::Administrator, cx);
            let (steps, open) = {
                let strings = &cx.global::<Settings>().active.strings;
                (
                    strings
                        .text("updates.administratorReadyDescription")
                        .replace("{version}", "0.1.631"),
                    strings.text("updates.quitAndOpenAction").to_owned(),
                )
            };
            let dialog = dialog_presentation(cx);
            assert_eq!(dialog.description, steps);
            assert_eq!(ready_description("0.1.631", cx), steps);
            assert_eq!(panel_status(cx).unwrap().text, steps);
            assert_eq!(status_presentation(cx).unwrap().label, open);
            assert_eq!(Command::Install.label(cx), "updates.quitAndOpenAction");
            assert!(dialog.actions.iter().any(|item| {
                item.action == DialogAction::Command(Command::Install) && item.label == open
            }));
        });
    }

    /// Nothing is installed then, so no text may speak of an installation.
    #[gpui::test]
    fn a_newer_copy_of_this_user_is_offered_to_be_opened(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(
                StateSummary::Ready {
                    version: "0.1.631".into(),
                },
                cx,
            );
            assert_eq!(ready_title(cx), "updates.readyTitle");
            test_support::set_way(Way::NewerCopy(false), cx);
            let (title, open) = {
                let strings = &cx.global::<Settings>().active.strings;
                (
                    strings.text("updates.newerCopyTitle").to_owned(),
                    strings.text("updates.openNewerCopyAction").to_owned(),
                )
            };
            assert_eq!(ready_title(cx), "updates.newerCopyTitle");
            let dialog = dialog_presentation(cx);
            assert_eq!(dialog.title, title);
            assert!(dialog.description.contains("0.1.631"));
            assert_eq!(ready_description("0.1.631", cx), dialog.description);
            assert_eq!(panel_status(cx).unwrap().text, dialog.description);
            assert_eq!(status_presentation(cx).unwrap().label, open);
            assert!(dialog.actions.iter().any(|item| {
                item.action == DialogAction::Command(Command::Install) && item.label == open
            }));
        });
    }

    #[gpui::test]
    fn a_copy_that_did_not_start_can_be_opened_again_or_replaced_by_hand(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(
                StateSummary::Ready {
                    version: "0.1.631".into(),
                },
                cx,
            );
            let folder = PathBuf::from("/Users/example/Applications");
            test_support::set_way(
                Way::CopyDidNotStart {
                    folder,
                    for_me: false,
                },
                cx,
            );
            assert_eq!(ready_title(cx), "updates.copyNotStartedTitle");
            let dialog = dialog_presentation(cx);
            assert!(!dialog.description.contains("/Users/example"));
            for part in ["0.1.631", "~/Applications"] {
                assert!(dialog.description.contains(part), "{}", dialog.description);
            }
            assert_eq!(ready_description("0.1.631", cx), dialog.description);
            assert_eq!(panel_status(cx).unwrap().text, dialog.description);
            assert_eq!(second_offer(cx), Some(Command::DownloadPage));
            for command in [Command::Install, Command::DownloadPage] {
                let action = DialogAction::Command(command);
                let mut found = dialog.actions.iter().filter(|item| item.action == action);
                let item = found.next().unwrap();
                assert!(!item.disabled && command.enabled(cx));
                assert_eq!(found.next(), None);
                let strings = &cx.global::<Settings>().active.strings;
                assert_eq!(item.label, strings.text(command.label(cx)));
            }
        });
    }

    #[gpui::test]
    fn an_offer_to_install_by_hand_never_starts_a_download(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(
                StateSummary::Available {
                    version: "0.1.631".into(),
                },
                cx,
            );
            assert_eq!(offer(cx), Command::Download);
            test_support::set_obstacle(Blocked::new(Problem::ByHand, "unpacked"), cx);
            assert_eq!(offer(cx), Command::DownloadPage);
            assert!(!Command::Download.enabled(cx) && Command::DownloadPage.enabled(cx));
            let dialog = dialog_presentation(cx);
            assert_eq!(
                dialog
                    .actions
                    .iter()
                    .map(|item| (&item.action, item.disabled))
                    .collect::<Vec<_>>(),
                [
                    (&DialogAction::Command(Command::Defer), false),
                    (&DialogAction::Command(Command::Skip), false),
                    (&DialogAction::Command(Command::DownloadPage), false),
                    (&DialogAction::Details, false),
                ]
            );
            assert_eq!(panel_status(cx).unwrap().text, dialog.description);
            assert_eq!(status_presentation(cx).unwrap().tooltip, dialog.description);
            perform(Command::Download, cx);
            assert!(test_support::performed(cx).is_empty());
        });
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
        let Some(UpdateToastKind::Error {
            key,
            version,
            reason,
            ..
        }) = startup_report_toast(&report)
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
        let Some(UpdateToastKind::Error { key, retry, .. }) = startup_report_toast(&report) else {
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
        assert_eq!(startup_report_toast(&report), None);
    }

    #[gpui::test]
    fn restart_that_finds_a_newer_release_waits_for_a_click_on_that_version(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            let newer = StateSummary::Available {
                version: "0.1.639".into(),
            };
            let restarting = StateSummary::Rechecking {
                version: "0.1.638".into(),
            };
            test_support::install_mock(restarting.clone(), cx);
            test_support::simulate_event(
                Event::Available,
                newer,
                Origin::Manual,
                false,
                true,
                false,
                cx,
            );
            assert!(test_support::performed(cx).is_empty());
            assert_eq!(
                test_support::summary(cx),
                StateSummary::Available {
                    version: "0.1.639".into()
                }
            );
            let stale = Some(StateSummary::Available {
                version: "0.1.638".into(),
            });
            perform_shown(Command::Download, &stale, cx);
            assert!(
                test_support::performed(cx).is_empty(),
                "stale button in another window"
            );
            let current = offer_frame(cx);
            perform_shown(Command::Download, &current, cx);
            assert_eq!(test_support::performed(cx), [Command::Download]);

            // Nothing newer and nothing for this system: calm, never an error.
            let gone = ReleaseTag::parse_version("0.1.639").unwrap();
            for event in [Event::UpToDate(None), Event::NoFeed(gone)] {
                test_support::set_state(restarting.clone(), cx);
                test_support::simulate_event(
                    event,
                    StateSummary::Idle,
                    Origin::Manual,
                    false,
                    true,
                    false,
                    cx,
                );
                assert!(matches!(
                    toast(cx).unwrap().kind,
                    UpdateToastKind::UpToDate(UpToDateStatus::NoPublished)
                ));
            }

            // Without a network the downloaded update stays, and so does Restart.
            test_support::set_state(restarting, cx);
            test_support::simulate_event(
                Event::Refused(Refusal::Unavailable("offline".into())),
                StateSummary::Ready {
                    version: "0.1.638".into(),
                },
                Origin::Manual,
                false,
                true,
                false,
                cx,
            );
            let UpdateToastKind::Error { key, retry, .. } = toast(cx).unwrap().kind else {
                panic!("expected a failure");
            };
            assert_eq!(key, "updates.networkUnavailable");
            assert_eq!(retry, Some(Command::Install));
            assert!(!details_open(cx));
        });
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
            [
                Command::DownloadPage,
                Command::Defer,
                Command::Skip,
                Command::Install
            ]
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
            [Command::Cancel]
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
    fn every_update_control_and_notice_uses_the_existing_locales() {
        for (index, (code, _)) in LANGUAGES.iter().enumerate() {
            let strings = Strings::new(index);
            for key in Command::ALL.into_iter().map(Command::default_label).chain([
                "settings.updates",
                "menu.checkForUpdates",
                "updates.channelHelp",
                "updates.stable",
                "updates.nightly",
                "updates.availableTitle",
                "updates.availableDescription",
                "updates.checkingTitle",
                "updates.checkingDescription",
                "updates.unsupportedTitle",
                "updates.unsupportedDescription",
                "settings.close",
                "common.close",
                "common.cancel",
                "updates.downloadingTitle",
                "updates.downloadingStatus",
                "updates.toolbarAvailableTooltip",
                "updates.toolbarDownloadFailedTooltip",
                "updates.toolbarReadyTooltip",
                "updates.readyTitle",
                "updates.upToDateTitle",
                "updates.noNewerVersionTitle",
                "updates.errorTitle",
                "updates.restartStatus",
                "updates.restartingStatus",
                "updates.restartHeldTitle",
                "updates.appliedTitle",
                "updates.appliedDescription",
                "updates.checkingAction",
                "updates.installPreparationFailed",
                "updates.installFailed",
                "updates.downloadingDescription",
                "updates.retryStatus",
                "updates.checkingStatus",
                "updates.nightlyUnavailable",
                "updates.channelSaveFailed",
                "errors.settings.save",
                "updates.preparingStatus",
                "updates.restartHeldDescription",
                "updates.draftPending",
                "updates.draftNotKept",
                "updates.draftOff",
                "updates.combinePending",
                "errors.settings.refusalNotKept",
                "updates.offerDescription",
                "updates.readyDescription",
                "updates.waitForStable",
                "updates.successorDescription",
                "updates.successorReadyDescription",
                "updates.successorOccupied",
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
                "updates.newerCopyTitle",
                "updates.newerCopyDescription",
                "updates.openNewerCopyAction",
                "updates.copyNotStartedTitle",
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
    fn a_move_that_cannot_be_settled_is_told_with_the_kept_app() {
        let reason = "version 0.1.637 is kept at /Users/tester/Library/Caches/swap.app";
        for origin in [Origin::Auto, Origin::Manual] {
            let resolution = resolve_event(
                &Event::Unsettled(reason.into()),
                &StateSummary::Idle,
                origin,
                false,
                false,
                false,
                None,
                String::new(),
            );
            let EventResolution::ShowToast {
                toast,
                mark_up_to_date: None,
                ..
            } = resolution
            else {
                panic!("the user is not told: {resolution:?}")
            };
            let UpdateToastKind::Error {
                reason: told,
                step,
                retry,
                ..
            } = toast
            else {
                panic!("not an error: {toast:?}")
            };
            assert_eq!(retry, Some(Command::Check));
            let details = format_error_details(&told, None, step, "");
            assert!(details.contains("version 0.1.637 is kept at ~/Library/Caches/swap.app"));
            assert!(!details.contains("/Users/tester"));
        }
    }

    #[gpui::test]
    fn a_kept_copy_is_told_with_its_folder_and_what_to_do(cx: &mut gpui::TestAppContext) {
        let path = "/Library/Caches/com.evb.viewer.update/displaced-0.app";
        for origin in [Origin::Auto, Origin::Manual] {
            cx.update(|cx| {
                cx.set_global(Settings::load(None));
                test_support::install_mock(StateSummary::Idle, cx);
                test_support::simulate_event(
                    Event::CopyKept(path.into()),
                    StateSummary::Idle,
                    origin,
                    false,
                    false,
                    false,
                    cx,
                );
                let toast = toast(cx).expect("the user is told").kind;
                assert!(matches!(
                    toast,
                    UpdateToastKind::Error {
                        retry: Some(Command::Check),
                        ..
                    }
                ));
                let text = panel_status(cx).unwrap().text;
                assert!(text.contains(path) && !text.contains('{'), "{text}");
                assert!(text.contains("delete it"), "{text}");
            });
        }
    }

    #[test]
    fn an_evb_viewer_that_runs_leaves_the_move_one_click_away() {
        let ready = StateSummary::Ready {
            version: "0.1.700".into(),
        };
        let EventResolution::ShowToast { toast, .. } = resolve_event(
            &Event::Occupied,
            &ready,
            Origin::Manual,
            false,
            true,
            false,
            Some("0.1.700"),
            String::new(),
        ) else {
            panic!("the user is not told")
        };
        assert!(matches!(
            toast,
            UpdateToastKind::Error {
                key: "updates.successorOccupied",
                retry: Some(Command::Install),
                ..
            }
        ));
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

    #[test]
    fn stopping_download_presentation_offers_no_retry_until_idle() {
        let strings = Strings::new(0);
        let stopping = project_status(
            &StateSummary::Stopping,
            Origin::Manual,
            false,
            false,
            &strings,
        )
        .unwrap();
        assert_eq!(stopping.kind, StatusKind::Stopping);
        assert_eq!(stopping.label, strings.text("taskManager.jobStopping"));
        assert_eq!(stopping.action, None);
        assert!(!Command::Check.admitted_summary(&StateSummary::Stopping));
        assert!(!Command::Download.admitted_summary(&StateSummary::Stopping));
        assert!(Command::Check.admitted_summary(&StateSummary::Idle));
    }

    #[test]
    fn an_automatic_check_offers_check_in_the_status_bar() {
        let strings = Strings::new(0);
        let automatic = project_status(
            &StateSummary::Checking,
            Origin::Auto,
            false,
            false,
            &strings,
        )
        .unwrap();
        assert_eq!(automatic.kind, StatusKind::Checking);
        assert_eq!(automatic.action, Some(StatusAction::Check));
        let idle =
            project_status(&StateSummary::Idle, Origin::Auto, false, false, &strings).unwrap();
        assert!(Command::Check.admitted_summary(&StateSummary::Idle));
        assert_eq!(idle.action, Some(StatusAction::Check));
    }

    #[gpui::test]
    fn check_during_an_automatic_check_is_answered_with_its_result(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(StateSummary::Checking, cx);
            assert!(Command::Check.enabled(cx));
            check(Origin::Manual, cx);
            assert!(!Command::Check.enabled(cx), "one click is enough");
            let status = status_presentation(cx).unwrap();
            assert!(status.announcement.is_some(), "the check is now visible");
            // The next automatic poll does not make it quiet again.
            check(Origin::Auto, cx);
            let origin = cx.global::<Owner>().check_origin;
            assert_eq!(origin, Origin::Manual);
            test_support::simulate_event(
                Event::UpToDate(ReleaseTag::parse_version(APP_VERSION)),
                StateSummary::Idle,
                origin,
                false,
                false,
                false,
                cx,
            );
            assert!(toast(cx).is_some());
        });
    }

    #[gpui::test]
    fn quiet_automatic_check_completion_repaints_the_status_without_a_toast(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{Context, IntoElement, ParentElement, Render, Window, div};
        use std::{cell::Cell, rc::Rc};

        struct StatusView(Rc<Cell<Option<StatusKind>>>);
        impl Render for StatusView {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let status = status_presentation(cx).unwrap();
                self.0.set(Some(status.kind));
                div().child(status.label)
            }
        }

        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(StateSummary::Checking, cx);
            test_support::set_check_origin(Origin::Auto, cx);
        });
        let painted = Rc::new(Cell::new(None));
        let observed = painted.clone();
        let _window = cx.add_window(move |_, _| StatusView(observed));
        cx.run_until_parked();
        assert_eq!(painted.get(), Some(StatusKind::Checking));
        cx.update(|cx| {
            test_support::simulate_event(
                Event::UpToDate(ReleaseTag::parse_version(APP_VERSION)),
                StateSummary::Idle,
                Origin::Auto,
                false,
                false,
                false,
                cx,
            );
        });
        // Do not force a draw. GPUI's test effect flush must repaint the
        // previously drawn view after the quiet result, independently of input.
        assert_eq!(painted.get(), Some(StatusKind::Idle));
        assert_eq!(cx.read(toast), None);
    }

    #[test]
    fn status_projection_covers_every_state_and_preserves_version_on_idle() {
        let strings = Strings::new(0);
        let ver = format!("v{APP_VERSION}");

        // Disabled hides the status item completely.
        assert_eq!(
            project_status(
                &StateSummary::Disabled,
                Origin::Manual,
                false,
                false,
                &strings
            ),
            None
        );

        // Idle & Suppressed show the version button.
        for state in [StateSummary::Idle, StateSummary::Suppressed] {
            let item = project_status(&state, Origin::Manual, false, false, &strings).unwrap();
            assert_eq!(item.kind, StatusKind::Idle);
            assert_eq!(item.label, ver);
            assert_eq!(item.icon, "ph:arrows-clockwise");
            assert_eq!(item.action, Some(StatusAction::Check));
            assert_eq!(item.announcement, None);
        }

        // Only an explicit check replaces the version, is announced and takes no click.
        let auto_checking = project_status(
            &StateSummary::Checking,
            Origin::Auto,
            false,
            false,
            &strings,
        )
        .unwrap();
        assert_eq!(auto_checking.kind, StatusKind::Checking);
        assert_eq!(auto_checking.label, ver);
        assert_eq!(auto_checking.action, Some(StatusAction::Check));
        assert_eq!(auto_checking.announcement, None);

        let manual_checking = project_status(
            &StateSummary::Checking,
            Origin::Manual,
            false,
            false,
            &strings,
        )
        .unwrap();
        assert_eq!(manual_checking.kind, StatusKind::Checking);
        assert_eq!(
            manual_checking.label,
            strings.text("updates.checkingStatus")
        );
        assert_eq!(manual_checking.icon, "ph:circle-notch");
        assert_eq!(manual_checking.action, None);
        assert_eq!(
            manual_checking.announcement.as_deref(),
            Some(strings.text("updates.checkingStatus"))
        );

        // Available (fresh) vs Available (after retryable download failure).
        let avail = StateSummary::Available {
            version: "0.1.638".into(),
        };
        let offer = project_status(&avail, Origin::Auto, false, false, &strings).unwrap();
        assert_eq!(offer.kind, StatusKind::Available);
        assert_eq!(offer.label, strings.text("updates.availableTitle"));
        assert_eq!(offer.icon, "ph:download-simple");
        assert_eq!(offer.tone, StatusTone::Primary);
        assert_eq!(offer.action, Some(StatusAction::Download));
        assert!(offer.tooltip.contains("0.1.638"));

        let retry = project_status(&avail, Origin::Manual, true, false, &strings).unwrap();
        assert_eq!(retry.kind, StatusKind::DownloadFailed);
        assert_eq!(retry.label, strings.text("updates.retryStatus"));
        assert_eq!(retry.icon, "ph:warning");
        assert_eq!(retry.tone, StatusTone::Warning);
        assert_eq!(retry.action, Some(StatusAction::Download));
        assert!(retry.tooltip.contains("0.1.638"));

        // Preparing (0% before progress) vs Downloading (percentage ticks keep announcement stable).
        let prep = project_status(
            &StateSummary::Downloading {
                version: "0.1.638".into(),
                percent: 0,
            },
            Origin::Manual,
            false,
            false,
            &strings,
        )
        .unwrap();
        assert_eq!(prep.kind, StatusKind::Preparing);
        assert_eq!(prep.percent_label, None);
        assert_eq!(prep.action, None);

        let dl_12 = project_status(
            &StateSummary::Downloading {
                version: "0.1.638".into(),
                percent: 12,
            },
            Origin::Manual,
            false,
            true,
            &strings,
        )
        .unwrap();
        let dl_78 = project_status(
            &StateSummary::Downloading {
                version: "0.1.638".into(),
                percent: 78,
            },
            Origin::Manual,
            false,
            true,
            &strings,
        )
        .unwrap();
        assert_eq!(dl_12.kind, StatusKind::Downloading { percent: 12 });
        assert_eq!(dl_12.percent_label.as_deref(), Some("12%"));
        assert_eq!(dl_78.percent_label.as_deref(), Some("78%"));
        assert_eq!(dl_12.action, None);
        assert_eq!(
            dl_12.announcement, dl_78.announcement,
            "ARIA announcement must stay stage-level across percentage ticks"
        );

        // Ready & Held both show clickable Restart to update opening ready dialog.
        for state in [
            StateSummary::Ready {
                version: "0.1.638".into(),
            },
            StateSummary::Held {
                version: "0.1.638".into(),
                key: "updates.restartHeldDescription",
            },
        ] {
            let ready = project_status(&state, Origin::Manual, false, false, &strings).unwrap();
            assert_eq!(ready.kind, StatusKind::Ready);
            assert_eq!(ready.label, strings.text("updates.restartStatus"));
            assert_eq!(ready.tone, StatusTone::Primary);
            assert_eq!(ready.action, Some(StatusAction::OpenReady));
        }

        // Preserving / Rechecking / Exiting show non-clickable restarting status.
        for state in [
            StateSummary::Preserving {
                version: "0.1.638".into(),
            },
            StateSummary::Rechecking {
                version: "0.1.638".into(),
            },
            StateSummary::Exiting {
                version: "0.1.638".into(),
            },
        ] {
            let restarting =
                project_status(&state, Origin::Manual, false, false, &strings).unwrap();
            assert_eq!(restarting.kind, StatusKind::Restarting);
            assert_eq!(restarting.action, None);
        }
    }

    #[test]
    fn project_status_downloading_percent_label_uses_locale_percent_formatting() {
        let state = StateSummary::Downloading {
            version: "0.1.638".into(),
            percent: 78,
        };
        for (code, expected) in [
            ("en", "78%"),
            ("de", "78\u{a0}%"),
            ("es", "78\u{a0}%"),
            ("fr", "78\u{a0}%"),
            ("it", "78%"),
            ("nl", "78%"),
            ("pt", "78%"),
            ("pt-BR", "78%"),
            ("ru", "78\u{a0}%"),
        ] {
            let strings = Strings::new(crate::shell::catalog::language(code));
            let dl = project_status(&state, Origin::Manual, false, true, &strings).unwrap();
            assert_eq!(
                dl.percent_label.as_deref(),
                Some(expected),
                "{code} downloading percent label"
            );
        }
    }

    #[test]
    fn event_resolution_covers_manual_and_auto_outcomes() {
        let tag = ReleaseTag::parse_version("0.1.638").unwrap();
        let avail = StateSummary::Available {
            version: "0.1.638".into(),
        };
        let ready = StateSummary::Ready {
            version: "0.1.638".into(),
        };

        let ts = || "2026-12-23 11:00:00".to_owned();

        // Auto skipped offer is dismissed silently.
        assert_eq!(
            resolve_event(
                &Event::Available,
                &avail,
                Origin::Auto,
                false,
                false,
                true,
                None,
                ts()
            ),
            EventResolution::DismissSkippedOffer
        );
        // Auto non-skipped offer shows OfferAvailable toast without opening modal.
        assert_eq!(
            resolve_event(
                &Event::Available,
                &avail,
                Origin::Auto,
                false,
                false,
                false,
                None,
                ts()
            ),
            EventResolution::ShowToast {
                toast: UpdateToastKind::OfferAvailable {
                    version: "0.1.638".into(),
                },
                close_modal: false,
                mark_download_failed: false,
                mark_up_to_date: None,
            }
        );
        // Manual Available opens modal (falling back to toast if no window).
        assert_eq!(
            resolve_event(
                &Event::Available,
                &avail,
                Origin::Manual,
                false,
                false,
                true,
                None,
                ts()
            ),
            EventResolution::OpenModalOrToast(UpdateToastKind::OfferAvailable {
                version: "0.1.638".into(),
            })
        );
        // Both Auto and Manual Ready show ReadyToInstall toast without popping open the modal over the document.
        for origin in [Origin::Auto, Origin::Manual] {
            assert_eq!(
                resolve_event(
                    &Event::Ready,
                    &ready,
                    origin,
                    true,
                    false,
                    false,
                    None,
                    ts()
                ),
                EventResolution::ShowToast {
                    toast: UpdateToastKind::ReadyToInstall {
                        version: "0.1.638".into(),
                    },
                    close_modal: false,
                    mark_download_failed: false,
                    mark_up_to_date: None,
                }
            );
        }
        // Auto UpToDate clears a stale check error silently; auto errors stay silent.
        assert_eq!(
            resolve_event(
                &Event::UpToDate(None),
                &StateSummary::Idle,
                Origin::Auto,
                false,
                false,
                false,
                None,
                ts()
            ),
            EventResolution::QuietCheckSucceeded
        );
        assert_eq!(
            resolve_event(
                &Event::Refused(Refusal::Unavailable("offline".into())),
                &StateSummary::Idle,
                Origin::Auto,
                false,
                false,
                false,
                None,
                ts()
            ),
            EventResolution::Ignore
        );
        // Manual UpToDate distinguishes matching latest, lower fallback after withdrawal, and empty feed.
        let matching = ReleaseTag::parse_version(APP_VERSION).unwrap();
        assert_eq!(
            resolve_event(
                &Event::UpToDate(Some(matching)),
                &StateSummary::Idle,
                Origin::Manual,
                false,
                false,
                false,
                None,
                ts()
            ),
            EventResolution::ShowToast {
                toast: UpdateToastKind::UpToDate(UpToDateStatus::Current {
                    version: APP_VERSION.to_owned(),
                }),
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: Some(UpToDateStatus::Current {
                    version: APP_VERSION.to_owned(),
                }),
            }
        );
        let lower = ReleaseTag::parse_version("0.1.1").unwrap();
        assert_eq!(
            resolve_event(
                &Event::UpToDate(Some(lower)),
                &StateSummary::Idle,
                Origin::Manual,
                false,
                false,
                false,
                None,
                ts()
            ),
            EventResolution::ShowToast {
                toast: UpdateToastKind::UpToDate(UpToDateStatus::OlderPublished {
                    latest: "0.1.1".into(),
                }),
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: Some(UpToDateStatus::OlderPublished {
                    latest: "0.1.1".into(),
                }),
            }
        );
        assert_eq!(
            resolve_event(
                &Event::UpToDate(None),
                &StateSummary::Idle,
                Origin::Manual,
                false,
                false,
                false,
                None,
                ts()
            ),
            EventResolution::ShowToast {
                toast: UpdateToastKind::UpToDate(UpToDateStatus::NoPublished),
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: Some(UpToDateStatus::NoPublished),
            }
        );
        // Retryable download failure keeps State::Available and sets offers another download.
        assert_eq!(
            resolve_event(
                &Event::Refused(Refusal::Unavailable("drop".into())),
                &avail,
                Origin::Manual,
                true,
                false,
                false,
                Some("0.1.638"),
                ts()
            ),
            EventResolution::ShowToast {
                toast: UpdateToastKind::Error {
                    key: "updates.networkUnavailable",
                    version: Some("0.1.638".into()),
                    reason: "update service unavailable: drop".into(),
                    step: UpdateStep::Download,
                    occurred_at: ts(),
                    retry: Some(Command::Download),
                },
                close_modal: true,
                mark_download_failed: true,
                mark_up_to_date: None,
            }
        );
        // A failure that dropped the offer starts again with a check.
        assert_eq!(
            resolve_event(
                &Event::Refused(Refusal::Storage("disk".into())),
                &StateSummary::Idle,
                Origin::Manual,
                true,
                false,
                false,
                None,
                ts()
            ),
            EventResolution::ShowToast {
                toast: UpdateToastKind::Error {
                    key: "updates.downloadStorageFailed",
                    version: None,
                    reason: "staging failed: disk".into(),
                    step: UpdateStep::Download,
                    occurred_at: ts(),
                    retry: Some(Command::Check),
                },
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: None,
            }
        );
        // Verification refusal during download carries Verify step and exact reason.
        assert_eq!(
            resolve_event(
                &Event::Refused(Refusal::Publisher("team mismatch".into())),
                &StateSummary::Idle,
                Origin::Manual,
                true,
                false,
                false,
                Some("0.1.638"),
                ts()
            ),
            EventResolution::ShowToast {
                toast: UpdateToastKind::Error {
                    key: "updates.installUnverified",
                    version: Some("0.1.638".into()),
                    reason: "publisher refused: team mismatch".into(),
                    step: UpdateStep::Verify,
                    occurred_at: ts(),
                    retry: Some(Command::Check),
                },
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: None,
            }
        );
        // Check failure (network vs generic), NoFeed, Suppressed, InstallFailed, InstallPrep failure.
        assert_eq!(
            resolve_event(
                &Event::Refused(Refusal::Unavailable("offline".into())),
                &StateSummary::Idle,
                Origin::Manual,
                false,
                false,
                false,
                None,
                ts()
            ),
            EventResolution::ShowToast {
                toast: UpdateToastKind::Error {
                    key: "updates.networkUnavailable",
                    version: None,
                    reason: "update service unavailable: offline".into(),
                    step: UpdateStep::Check,
                    occurred_at: ts(),
                    retry: Some(Command::Check),
                },
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: None,
            }
        );
        assert_eq!(
            resolve_event(
                &Event::NoFeed(tag),
                &StateSummary::Idle,
                Origin::Manual,
                false,
                false,
                false,
                None,
                ts()
            ),
            EventResolution::ShowToast {
                toast: UpdateToastKind::Error {
                    key: "updates.feedUnavailable",
                    version: Some("0.1.638".into()),
                    reason: "no update feed published for release 0.1.638".into(),
                    step: UpdateStep::Check,
                    occurred_at: ts(),
                    retry: None,
                },
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: None,
            }
        );
        assert_eq!(
            resolve_event(
                &Event::Suppressed,
                &StateSummary::Suppressed,
                Origin::Manual,
                false,
                false,
                false,
                Some("0.1.638"),
                ts()
            ),
            EventResolution::ShowToast {
                toast: UpdateToastKind::Error {
                    key: "updates.installSuppressed",
                    version: Some("0.1.638".into()),
                    reason: "release 0.1.638 is suppressed after previous failed update attempts"
                        .into(),
                    step: UpdateStep::Install,
                    occurred_at: ts(),
                    retry: None,
                },
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: None,
            }
        );
        assert_eq!(
            resolve_event(
                &Event::InstallFailed("helper exited with code 9".into()),
                &StateSummary::Idle,
                Origin::Manual,
                false,
                true,
                false,
                Some("0.1.638"),
                ts()
            ),
            EventResolution::ShowToast {
                toast: UpdateToastKind::Error {
                    key: "updates.installFailed",
                    version: Some("0.1.638".into()),
                    reason: "helper exited with code 9".into(),
                    step: UpdateStep::Install,
                    occurred_at: ts(),
                    retry: Some(Command::Check),
                },
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: None,
            }
        );
        assert_eq!(
            resolve_event(
                &Event::Refused(Refusal::Busy),
                &StateSummary::Idle,
                Origin::Manual,
                false,
                true,
                false,
                None,
                ts()
            ),
            EventResolution::ShowToast {
                toast: UpdateToastKind::Error {
                    key: "updates.packagesBusy",
                    version: None,
                    reason: "another update is using the staging directory".into(),
                    step: UpdateStep::Install,
                    occurred_at: ts(),
                    retry: Some(Command::Check),
                },
                close_modal: true,
                mark_download_failed: false,
                mark_up_to_date: None,
            }
        );
    }

    #[test]
    fn manual_check_on_withdrawn_build_does_not_claim_running_version_is_latest() {
        let strings = Strings::new(0);
        let withdrawn_fallback = UpToDateStatus::OlderPublished {
            latest: "0.1.631-nightly.20261220.1".into(),
        };
        let panel = project_panel_status(
            &StateSummary::Idle,
            false,
            false,
            Some(&withdrawn_fallback),
            None,
            None,
            &strings,
        )
        .expect("panel status present");
        assert!(panel.text.contains("0.1.631-nightly.20261220.1"));
        assert!(
            !panel.text.contains(APP_VERSION),
            "must not name the withdrawn running build as latest: {}",
            panel.text
        );
        assert_ne!(
            format_up_to_date_title(&withdrawn_fallback, &strings),
            strings.text("updates.upToDateTitle")
        );

        let none = UpToDateStatus::NoPublished;
        let empty_panel = project_panel_status(
            &StateSummary::Idle,
            false,
            false,
            Some(&none),
            None,
            None,
            &strings,
        )
        .expect("empty-feed panel status present");
        assert!(!empty_panel.text.contains(APP_VERSION));
    }

    #[gpui::test]
    fn up_to_date_result_does_not_change_the_status_bar_label(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(StateSummary::Idle, cx);

            // 1. Clicking Check enters manual checking: status bar updates, NO toast emitted.
            perform(Command::Check, cx);
            assert_eq!(
                status_presentation(cx).map(|p| p.kind),
                Some(StatusKind::Checking)
            );
            assert_eq!(
                toast(cx),
                None,
                "manual check must not emit a checking toast"
            );

            // 2. Up-to-date result returns status bar to v{APP_VERSION} and emits UpToDate toast.
            test_support::simulate_event(
                Event::UpToDate(ReleaseTag::parse_version(APP_VERSION)),
                StateSummary::Idle,
                Origin::Manual,
                false,
                false,
                false,
                cx,
            );
            let bar = status_presentation(cx).expect("status item visible");
            assert_eq!(bar.kind, StatusKind::Idle);
            assert_eq!(
                bar.label,
                format!("v{APP_VERSION}"),
                "up-to-date result must never replace the version label in the status bar"
            );
            assert_eq!(bar.action, Some(StatusAction::Check));
            assert_eq!(
                toast(cx).map(|t| t.kind),
                Some(UpdateToastKind::UpToDate(UpToDateStatus::Current {
                    version: APP_VERSION.to_owned(),
                }))
            );
        });
    }

    #[gpui::test]
    fn held_restart_dismiss_cancels_hold_and_restores_ready(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(
                StateSummary::Held {
                    version: "0.1.638".into(),
                    key: "updates.restartHeldDescription",
                },
                cx,
            );
            test_support::emit_toast(
                UpdateToastKind::RestartHeld {
                    version: "0.1.638".into(),
                    key: "updates.restartHeldDescription",
                },
                cx,
            );
            assert!(held(cx));
            assert!(!accepting(cx));

            let seq = toast(cx).unwrap().seq;
            // Expiry must not cancel a held restart.
            expire_toast(seq, cx);
            assert!(held(cx));

            // Explicit dismissal acknowledges the refusal and returns to Ready.
            dismiss_toast(seq, cx);
            assert!(!held(cx));
            assert!(accepting(cx));
            assert_eq!(
                test_support::summary(cx),
                StateSummary::Ready {
                    version: "0.1.638".into(),
                }
            );
            assert_eq!(toast(cx), None);
        });
    }

    #[gpui::test]
    fn settings_keeps_update_error_after_toast_is_dismissed_or_expired(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(StateSummary::Idle, cx);
            let reason = "Run: sudo dpkg --configure -a".to_owned();
            test_support::emit_toast(
                UpdateToastKind::Error {
                    key: "updates.installIncomplete",
                    version: Some("0.2.0".into()),
                    reason: reason.clone(),
                    step: UpdateStep::Install,
                    occurred_at: "2026-12-26T00:00:00Z".into(),
                    retry: None,
                },
                cx,
            );
            let seq = toast(cx).expect("error toast").seq;
            dismiss_toast(seq, cx);
            assert_eq!(toast(cx), None);

            let status = panel_status(cx).expect("Settings must keep showing the dismissed error");
            assert!(status.error);
            assert_eq!(status.detail.as_deref(), Some(reason.as_str()));
            assert!(
                !status.text.contains("{version}"),
                "version placeholder must be expanded: {}",
                status.text
            );

            let dialog = dialog_presentation(cx);
            assert!(dialog.error);
            assert_eq!(dialog.detail.as_deref(), Some(reason.as_str()));

            // Expiring a non-install error also leaves Settings showing it until a new check.
            test_support::emit_toast(
                UpdateToastKind::Error {
                    key: "updates.checkFailed",
                    version: None,
                    reason: "network unreachable".into(),
                    step: UpdateStep::Check,
                    occurred_at: "2026-12-26T00:01:00Z".into(),
                    retry: Some(Command::Check),
                },
                cx,
            );
            let seq = toast(cx).expect("check error toast").seq;
            expire_toast(seq, cx);
            assert_eq!(toast(cx), None);
            let expired_status =
                panel_status(cx).expect("Settings must keep showing an expired update error");
            assert!(expired_status.error);
            assert_eq!(
                expired_status.detail.as_deref(),
                Some("network unreachable")
            );

            // Disabled state keeps a dismissed error in Settings too.
            test_support::install_mock(StateSummary::Disabled, cx);
            test_support::emit_toast(
                UpdateToastKind::Error {
                    key: "updates.installIncomplete",
                    version: Some("0.2.0".into()),
                    reason: reason.clone(),
                    step: UpdateStep::Install,
                    occurred_at: "2026-12-26T00:02:00Z".into(),
                    retry: None,
                },
                cx,
            );
            let seq = toast(cx).expect("disabled error toast").seq;
            dismiss_toast(seq, cx);
            assert_eq!(toast(cx), None);
            let disabled_status =
                panel_status(cx).expect("Disabled Settings keeps dismissed error");
            assert!(disabled_status.error);
            assert_eq!(disabled_status.detail.as_deref(), Some(reason.as_str()));
            let disabled_dialog = dialog_presentation(cx);
            assert!(disabled_dialog.error);
            assert_eq!(disabled_dialog.detail.as_deref(), Some(reason.as_str()));

            // Starting a fresh check from Idle clears the remembered error.
            test_support::install_mock(StateSummary::Idle, cx);
            test_support::emit_toast(
                UpdateToastKind::Error {
                    key: "updates.checkFailed",
                    version: None,
                    reason: "network unreachable".into(),
                    step: UpdateStep::Check,
                    occurred_at: "2026-12-26T00:03:00Z".into(),
                    retry: Some(Command::Check),
                },
                cx,
            );
            let seq = toast(cx).expect("fresh check error toast").seq;
            dismiss_toast(seq, cx);
            perform(Command::Check, cx);
            assert!(!panel_status(cx).unwrap().error);
        });
    }

    #[gpui::test]
    fn retryable_install_refusal_stays_visible_until_retry(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            let version = "0.2.1".to_owned();
            let ready = StateSummary::Ready {
                version: version.clone(),
            };
            test_support::install_mock(StateSummary::Rechecking { version }, cx);
            test_support::simulate_event(
                Event::Refused(Refusal::Unavailable("offline".into())),
                ready.clone(),
                Origin::Manual,
                false,
                true,
                false,
                cx,
            );
            dismiss_toast(toast(cx).unwrap().seq, cx);
            let panel = panel_status(cx).unwrap();
            let dialog = dialog_presentation(cx);
            assert!(panel.error && dialog.error);
            assert_eq!(panel.text, dialog.description);
            assert_eq!(panel.detail, dialog.detail);
            assert!(panel.detail.unwrap().contains("offline"));
            assert!(dialog.actions.iter().any(|item| {
                item.action == DialogAction::Command(Command::Install) && !item.disabled
            }));
            perform(Command::Install, cx);
            test_support::set_state(ready, cx);
            assert!(!panel_status(cx).unwrap().error);
            assert!(!dialog_presentation(cx).error);
        });
    }

    #[gpui::test]
    fn suppressed_poll_retires_only_a_failed_check(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            for installing in [false, true] {
                test_support::install_mock(StateSummary::Idle, cx);
                test_support::simulate_event(
                    Event::Refused(Refusal::Unavailable("offline".into())),
                    StateSummary::Idle,
                    Origin::Manual,
                    false,
                    installing,
                    false,
                    cx,
                );
                dismiss_toast(toast(cx).unwrap().seq, cx);
                assert!(panel_status(cx).unwrap().error);
                test_support::simulate_event(
                    Event::Suppressed,
                    StateSummary::Suppressed,
                    Origin::Auto,
                    false,
                    false,
                    false,
                    cx,
                );
                assert!(toast(cx).is_none());
                assert_eq!(panel_status(cx).is_some_and(|p| p.error), installing);
                assert_eq!(dialog_presentation(cx).error, installing);
            }
        });
    }

    #[gpui::test]
    fn automatic_up_to_date_clears_dismissed_check_error_but_keeps_install_error(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(StateSummary::Idle, cx);

            // 1. Manual check fails, user dismisses toast -> Settings shows the check error.
            test_support::emit_toast(
                UpdateToastKind::Error {
                    key: "updates.checkFailed",
                    version: None,
                    reason: "network unreachable".into(),
                    step: UpdateStep::Check,
                    occurred_at: "2026-12-26T00:00:00Z".into(),
                    retry: Some(Command::Check),
                },
                cx,
            );
            let seq = toast(cx).expect("check error toast").seq;
            dismiss_toast(seq, cx);
            assert_eq!(toast(cx), None);
            assert!(panel_status(cx).expect("dismissed check error").error);

            // 2. A failed automatic check keeps the dismissed check error visible.
            let auto_fail = resolve_event(
                &Event::Refused(Refusal::Unavailable("still offline".into())),
                &StateSummary::Idle,
                Origin::Auto,
                false,
                false,
                false,
                None,
                "2026-12-26T00:05:00Z".into(),
            );
            apply_resolution(auto_fail, cx);
            assert_eq!(toast(cx), None);
            assert!(panel_status(cx).expect("kept after auto fail").error);

            // 3. A later successful automatic UpToDate clears the old failed CHECK silently.
            let auto_ok = resolve_event(
                &Event::UpToDate(None),
                &StateSummary::Idle,
                Origin::Auto,
                false,
                false,
                false,
                None,
                "2026-12-26T00:10:00Z".into(),
            );
            apply_resolution(auto_ok, cx);
            assert_eq!(
                toast(cx),
                None,
                "automatic UpToDate must remain silent without popping a toast"
            );
            assert!(
                panel_status(cx).is_none(),
                "successful automatic check must clear old failed CHECK in Settings: {:?}",
                panel_status(cx)
            );

            // 4. Automatic DismissSkippedOffer also clears an old failed CHECK silently.
            test_support::emit_toast(
                UpdateToastKind::Error {
                    key: "updates.checkFailed",
                    version: None,
                    reason: "timeout".into(),
                    step: UpdateStep::Check,
                    occurred_at: "2026-12-26T00:11:00Z".into(),
                    retry: Some(Command::Check),
                },
                cx,
            );
            dismiss_toast(toast(cx).unwrap().seq, cx);
            let skipped_offer = resolve_event(
                &Event::Available,
                &StateSummary::Available {
                    version: "0.2.1".into(),
                },
                Origin::Auto,
                false,
                false,
                true,
                Some("0.2.1"),
                "2026-12-26T00:12:00Z".into(),
            );
            apply_resolution(skipped_offer, cx);
            assert!(
                panel_status(cx).is_none(),
                "successful automatic skipped-offer check must clear old failed CHECK"
            );

            // 5. An unfinished INSTALLATION error must STAY in Settings after automatic UpToDate.
            let install_reason = "Run: sudo dpkg --configure -a".to_owned();
            test_support::emit_toast(
                UpdateToastKind::Error {
                    key: "updates.installIncomplete",
                    version: Some("0.2.0".into()),
                    reason: install_reason.clone(),
                    step: UpdateStep::Install,
                    occurred_at: "2026-12-26T00:15:00Z".into(),
                    retry: None,
                },
                cx,
            );
            dismiss_toast(toast(cx).unwrap().seq, cx);
            let auto_ok_after_install = resolve_event(
                &Event::UpToDate(None),
                &StateSummary::Idle,
                Origin::Auto,
                false,
                false,
                false,
                None,
                "2026-12-26T00:20:00Z".into(),
            );
            apply_resolution(auto_ok_after_install, cx);
            let kept = panel_status(cx)
                .expect("unfinished installation error must remain after automatic UpToDate");
            assert!(kept.error);
            assert_eq!(kept.detail.as_deref(), Some(install_reason.as_str()));
        });
    }

    #[gpui::test]
    fn late_update_error_supersedes_up_to_date_status_in_settings(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(StateSummary::Idle, cx);

            let up_to_date = resolve_event(
                &Event::UpToDate(None),
                &StateSummary::Idle,
                Origin::Manual,
                false,
                false,
                false,
                None,
                "2026-12-26T00:00:00Z".into(),
            );
            apply_resolution(up_to_date, cx);
            assert!(!panel_status(cx).expect("up to date status").error);

            // A late error emitted via set_toast without going through check() must not be hidden
            // behind the lingering last_up_to_date status.
            test_support::emit_toast(
                UpdateToastKind::Error {
                    key: "updates.installFailed",
                    version: Some("0.2.0".into()),
                    reason: "handoff failed".into(),
                    step: UpdateStep::Install,
                    occurred_at: "2026-12-26T00:01:00Z".into(),
                    retry: Some(Command::Check),
                },
                cx,
            );
            let status = panel_status(cx).expect("Settings status");
            assert!(
                status.error,
                "late update error must supersede Up to date in Settings: {status:?}"
            );
            assert_eq!(status.detail.as_deref(), Some("handoff failed"));
            let dialog = dialog_presentation(cx);
            assert!(
                dialog.error,
                "late update error must supersede Up to date in dialog"
            );
        });
    }

    #[gpui::test]
    fn update_error_text_and_logs_redact_private_home_paths(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Settings::load(None));
            test_support::install_mock(StateSummary::Idle, cx);

            let raw_reason = "failed opening /Users/alice/Library/Application Support/EVB and /home/jane/.cache/evb and C:\\Users\\tester\\AppData\\Local\\EVB";
            test_support::emit_toast(
                UpdateToastKind::Error {
                    key: "updates.installFailed",
                    version: Some("0.2.0".into()),
                    reason: raw_reason.into(),
                    step: UpdateStep::Install,
                    occurred_at: "2026-12-26T00:00:00Z".into(),
                    retry: Some(Command::Check),
                },
                cx,
            );

            let check_no_private = |label: &str, text: &str| {
                for secret in [
                    "/Users/alice",
                    "/home/jane",
                    "C:\\Users\\tester",
                    "alice",
                    "jane",
                    "tester",
                ] {
                    assert!(
                        !text.contains(secret),
                        "{label} leaked private path `{secret}` in: {text}"
                    );
                }
            };

            let UpdateToastKind::Error { reason: toast_reason, .. } =
                toast(cx).expect("toast").kind
            else {
                panic!("expected error toast");
            };
            check_no_private("toast", &toast_reason);
            dismiss_toast(toast(cx).unwrap().seq, cx);

            let status = panel_status(cx).expect("Settings status");
            check_no_private("panel_status.text", &status.text);
            check_no_private("panel_status.detail", status.detail.as_deref().unwrap_or(""));

            let dialog = dialog_presentation(cx);
            check_no_private("dialog.description", &dialog.description);
            check_no_private("dialog.detail", dialog.detail.as_deref().unwrap_or(""));

            let details = format_error_details(
                raw_reason,
                Some("0.2.0"),
                UpdateStep::Install,
                "2026-12-26T00:00:00Z",
            );
            check_no_private("format_error_details", &details);

            // Event::CopyKept also collapses private user home prefix while keeping the suffix.
            let copy_res = resolve_event(
                &Event::CopyKept(PathBuf::from("/Users/alice/Applications/EVB Viewer.app")),
                &StateSummary::Idle,
                Origin::Auto,
                false,
                false,
                false,
                None,
                "2026-12-26T00:02:00Z".into(),
            );
            apply_resolution(copy_res, cx);
            let copy_status = panel_status(cx).expect("CopyKept status");
            check_no_private("copyKept.text", &copy_status.text);
            check_no_private(
                "copyKept.detail",
                copy_status.detail.as_deref().unwrap_or(""),
            );
            assert!(
                copy_status.text.contains("~/Applications/EVB Viewer.app"),
                "CopyKept must keep relative path under ~: {}",
                copy_status.text
            );

            // Logged failure lines also redact private home paths.
            let log_line = format_failure_log_line(
                Origin::Manual,
                UpdateStep::Install,
                Some("0.2.0"),
                raw_reason,
            );
            check_no_private("failure_log_line", &log_line);
            assert!(
                log_line.contains("~/Library/Application Support/EVB"),
                "failure log line should keep relative path under ~: {log_line}"
            );
        });
    }

    #[test]
    fn dialog_projection_matches_every_phase_and_action_set() {
        let strings = Strings::new(0);

        // Checking: indeterminate progress, Cancel + Close.
        let checking = project_dialog(
            &StateSummary::Checking,
            false,
            false,
            false,
            None,
            None,
            None,
            &strings,
        );
        assert_eq!(checking.title, strings.text("updates.checkingTitle"));
        assert_eq!(checking.progress, Some(None));
        assert_eq!(
            checking
                .actions
                .iter()
                .map(|a| (a.action, a.role))
                .collect::<Vec<_>>(),
            vec![
                (
                    DialogAction::Command(Command::Cancel),
                    DialogButtonRole::Ghost
                ),
                (DialogAction::Close, DialogButtonRole::Secondary),
            ]
        );

        // Available: Defer (ghost), Skip (ghost), Download (primary).
        let avail = project_dialog(
            &StateSummary::Available {
                version: "0.1.638".into(),
            },
            false,
            false,
            false,
            None,
            None,
            None,
            &strings,
        );
        assert!(avail.description.contains("0.1.638"));
        assert_eq!(avail.progress, None);
        assert_eq!(
            avail
                .actions
                .iter()
                .map(|a| (a.action, a.role))
                .collect::<Vec<_>>(),
            vec![
                (
                    DialogAction::Command(Command::Defer),
                    DialogButtonRole::Ghost
                ),
                (
                    DialogAction::Command(Command::Skip),
                    DialogButtonRole::Ghost
                ),
                (
                    DialogAction::Command(Command::Download),
                    DialogButtonRole::Primary
                ),
            ]
        );
        assert_eq!(
            avail.actions[2].label,
            strings.text("updates.downloadAction")
        );

        let error = LastError {
            key: "updates.networkUnavailable",
            version: None,
            reason: "update service unavailable: connection reset".to_owned(),
            step: UpdateStep::Download,
        };
        // Available after download failure: retry label, error tone, and failure reason.
        let retry = project_dialog(
            &StateSummary::Available {
                version: "0.1.638".into(),
            },
            false,
            true,
            false,
            None,
            Some(&error),
            None,
            &strings,
        );
        assert!(retry.error);
        assert_eq!(
            retry.detail.as_deref(),
            Some("update service unavailable: connection reset")
        );
        assert_eq!(retry.actions[2].label, strings.text("updates.retryStatus"));
        assert_eq!(
            retry.description,
            strings.text("updates.networkUnavailable")
        );
        assert_eq!(retry.actions[3].action, DialogAction::Details);

        // Settings panel status also shows the same failure reason.
        let retry_panel = project_panel_status(
            &StateSummary::Available {
                version: "0.1.638".into(),
            },
            true,
            false,
            None,
            Some(&error),
            None,
            &strings,
        )
        .expect("panel status");
        assert!(retry_panel.error);
        assert_eq!(
            retry_panel.detail.as_deref(),
            Some("update service unavailable: connection reset")
        );

        // Downloading: indeterminate before first byte, determinate once progress seen.
        let dl_prep = project_dialog(
            &StateSummary::Downloading {
                version: "0.1.638".into(),
                percent: 0,
            },
            false,
            false,
            false,
            None,
            None,
            None,
            &strings,
        );
        assert_eq!(dl_prep.progress, Some(None));
        let dl_half = project_dialog(
            &StateSummary::Downloading {
                version: "0.1.638".into(),
                percent: 42,
            },
            false,
            false,
            true,
            None,
            None,
            None,
            &strings,
        );
        assert_eq!(dl_half.progress, Some(Some(42)));
        assert!(dl_half.description.contains("42"));
        assert_eq!(
            dl_half.actions.iter().map(|a| a.action).collect::<Vec<_>>(),
            vec![DialogAction::Command(Command::Cancel), DialogAction::Close]
        );

        // Ready: Defer, Skip, Install.
        let ready = project_dialog(
            &StateSummary::Ready {
                version: "0.1.638".into(),
            },
            false,
            false,
            false,
            None,
            None,
            None,
            &strings,
        );
        assert!(ready.description.contains("0.1.638"));
        assert_eq!(ready.progress, None);
        assert_eq!(
            ready
                .actions
                .iter()
                .map(|a| (a.action, a.role))
                .collect::<Vec<_>>(),
            vec![
                (
                    DialogAction::Command(Command::Defer),
                    DialogButtonRole::Ghost
                ),
                (
                    DialogAction::Command(Command::Skip),
                    DialogButtonRole::Ghost
                ),
                (
                    DialogAction::Command(Command::Install),
                    DialogButtonRole::Primary
                ),
            ]
        );

        // Held: Cancel only, error tone.
        let held = project_dialog(
            &StateSummary::Held {
                version: "0.1.638".into(),
                key: "updates.restartHeldDescription",
            },
            false,
            false,
            false,
            None,
            None,
            None,
            &strings,
        );
        assert!(held.error);
        assert_eq!(
            held.actions.iter().map(|a| a.action).collect::<Vec<_>>(),
            vec![DialogAction::Command(Command::Cancel)]
        );

        // Idle: Close (secondary) + Check for Updates (primary).
        let idle = project_dialog(
            &StateSummary::Idle,
            false,
            false,
            false,
            None,
            None,
            None,
            &strings,
        );
        assert_eq!(
            idle.actions
                .iter()
                .map(|a| (a.action, a.role))
                .collect::<Vec<_>>(),
            vec![
                (DialogAction::Close, DialogButtonRole::Secondary),
                (
                    DialogAction::Command(Command::Check),
                    DialogButtonRole::Primary
                ),
            ]
        );

        // Disabled: Close only.
        let disabled = project_dialog(
            &StateSummary::Disabled,
            false,
            false,
            false,
            None,
            None,
            None,
            &strings,
        );
        assert_eq!(
            disabled
                .actions
                .iter()
                .map(|a| a.action)
                .collect::<Vec<_>>(),
            vec![DialogAction::Close]
        );
    }
}
