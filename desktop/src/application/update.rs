//! One update owner per interactive profile. Only the foreground thread
//! changes offers, preferences, shutdown admission and the install marker.
use super::Workspace;
use crate::shell::settings::{Settings, UpdateEdit};
use crate::workspace::session;
use evb_desktop::updates::{
    self, Disabled, Event, InstallStep, Job, Launch, PreviousHandoff, State, Updates,
};
use evb_updater::{
    APP_VERSION, Channel, Refusal, ReleaseTag,
    health::{CandidateHealth, CandidateStatus},
};
use gpui::{App, Global};
use std::{path::PathBuf, time::Duration};

struct Owner {
    updates: Box<Updates>,
    notice: Option<Notice>,
    changing: bool,
    launched: bool,
}

impl Global for Owner {}

pub(super) fn start(profile: Option<PathBuf>, preferences: &Settings) -> Option<Launch> {
    let profile_dir = profile?;
    // No controls, timers, network or health I/O in Next, diagnostic,
    // Store and package-manager builds.
    if !cfg!(any(windows, target_os = "macos"))
        || option_env!("EVB_APP_DISTRIBUTION") != Some("direct")
    {
        return None;
    }
    let build = ReleaseTag::this_build()?;
    Some(Updates::start(updates::Settings {
        profile_dir,
        channel: preferences.channel(build.channel()),
        cohort: preferences.cohort().map(str::to_owned),
    }))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Notice {
    key: &'static str,
    version: Option<String>,
    error: bool,
}

impl Notice {
    fn label(key: &'static str) -> Self {
        Self {
            key,
            version: None,
            error: false,
        }
    }

    fn error(key: &'static str) -> Self {
        Self {
            error: true,
            ..Self::label(key)
        }
    }

    fn version(key: &'static str, version: &str) -> Self {
        Self {
            version: Some(version.to_owned()),
            ..Self::label(key)
        }
    }
}

fn startup_notice(updates: &Updates) -> Option<Notice> {
    if matches!(
        updates.state(),
        State::Disabled(Disabled::Health(_) | Disabled::Handoff(_))
    ) {
        return Some(Notice::error("updates.installPreparationFailed"));
    }
    let report = updates.startup_report()?;
    let failed = match &report.previous_handoff {
        Some(PreviousHandoff::Windows {
            outcome,
            relaunched,
        }) => outcome != "installed" || *relaunched == Some(false),
        #[cfg(target_os = "macos")]
        Some(PreviousHandoff::Mac(outcome)) => {
            !matches!(outcome, evb_updater::macos::Outcome::Installed { .. })
        }
        None | Some(PreviousHandoff::Finalizing) => false,
    };
    if failed
        || report
            .legacy
            .as_ref()
            .is_some_and(|legacy| !legacy.installation_applied)
    {
        return Some(Notice::error("updates.installFailed"));
    }
    match report.candidate {
        CandidateStatus::Unreadable | CandidateStatus::Tracked(CandidateHealth::Failing { .. }) => {
            Some(Notice::error("updates.installPreparationFailed"))
        }
        _ => None,
    }
}

pub(super) fn install(updates: Box<Updates>, cx: &mut App) {
    let notice = startup_notice(&updates);
    let recovery = updates.startup_report().is_some_and(|report| {
        matches!(
            report.candidate,
            CandidateStatus::Tracked(CandidateHealth::Failing { .. })
        )
    });
    cx.set_global(Owner {
        updates,
        notice,
        changing: false,
        launched: false,
    });
    // GPUI has committed to exiting. A dismissed prompt or a cancelled
    // restart never reaches this observer.
    cx.on_app_quit(|cx| {
        if let Some(Err(error)) = cx.global::<Owner>().updates.record_clean_shutdown() {
            eprintln!("Cannot record clean update shutdown: {error}");
        }
        std::future::ready(())
    })
    .detach();
    if !supported(cx) {
        return;
    }
    // Match the two-minute startup delay and six-hour poll with ±12% jitter.
    // Failed candidates need a forward repair immediately.
    cx.spawn(async move |cx| {
        let mut delay = if recovery {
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
                    && matches!(owner.updates.state(), State::Idle | State::Suppressed(_))
                {
                    check(false, cx);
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
            if let Ok(documents) = u32::try_from(inspected.documents)
                && let Some(Err(error)) = owner.updates.record_session_inspected(documents)
            {
                eprintln!("Cannot record update session inspection: {error}");
                owner.notice = Some(Notice::error("updates.installPreparationFailed"));
                cx.refresh_windows();
            }
        },
        cx,
    );
}

/// Called after a nonempty current tile plan painted successfully. Merely
/// creating a window or receiving the Mac launch acknowledgement is insufficient.
pub(crate) fn page_ready(cx: &mut App) {
    if cx.try_global::<Owner>().is_none_or(|owner| owner.launched) {
        return;
    }
    cx.global_mut::<Owner>().launched = true;
    cx.defer(|cx| {
        let owner = cx.global_mut::<Owner>();
        match owner.updates.record_launch() {
            Some(Err(_)) => owner.notice = Some(Notice::error("updates.installPreparationFailed")),
            Some(Ok(report)) if report.legacy_cleared && owner.notice.is_none() => {
                owner.notice = Some(Notice::version("updates.appliedTitle", APP_VERSION));
            }
            _ => return,
        }
        cx.refresh_windows();
    });
}

pub(crate) fn supported(cx: &App) -> bool {
    cx.try_global::<Owner>()
        .is_some_and(|owner| owner.updates.channel().is_some())
}

pub(crate) fn accepting(cx: &App) -> bool {
    cx.try_global::<Owner>()
        .is_none_or(|owner| owner.updates.accepts_mutations())
}

pub(crate) fn notice(cx: &App) -> Option<(String, bool)> {
    let notice = cx.try_global::<Owner>()?.notice.as_ref()?;
    let text = cx.global::<Settings>().active.strings.text(notice.key);
    Some((
        match &notice.version {
            Some(version) => text.replace("{version}", version),
            None => text.to_owned(),
        },
        notice.error,
    ))
}

pub(crate) fn dismiss(cx: &mut App) {
    if held(cx) {
        perform(Command::Cancel, cx);
    } else {
        cx.global_mut::<Owner>().notice = None;
        cx.refresh_windows();
    }
}

/// Closing a refusal is a decision to stay. Hiding a progress notice or
/// closing the panel during a download or recheck does not cancel it.
pub(crate) fn held(cx: &App) -> bool {
    matches!(cx.global::<Owner>().updates.state(), State::Held { .. })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Check,
    Channel,
    Download,
    Skip,
    Install,
    Cancel,
}

impl Command {
    // Stable positions prevent a delayed click or Enter from consenting to
    // installation just as a download completes.
    pub(crate) const ALL: [Self; 6] = [
        Self::Check,
        Self::Channel,
        Self::Download,
        Self::Skip,
        Self::Install,
        Self::Cancel,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Check => "settings.checkForUpdates",
            Self::Channel => "updates.channel",
            Self::Download => "updates.downloadAction",
            Self::Skip => "updates.skipAction",
            Self::Install => "updates.installAction",
            Self::Cancel => "common.cancel",
        }
    }

    pub(crate) fn value(self, cx: &App) -> String {
        let owner = cx.global::<Owner>();
        match (self, owner.updates.state()) {
            (Self::Channel, _) => {
                let key = match owner.updates.channel() {
                    Some(Channel::Stable) => "updates.stable",
                    Some(Channel::Nightly) => "updates.nightly",
                    None => return String::new(),
                };
                cx.global::<Settings>().active.strings.text(key).to_owned()
            }
            (Self::Download | Self::Skip, State::Available(offer)) => {
                offer.tag.version().to_owned()
            }
            (Self::Install, State::Ready(tag)) => tag.version().to_owned(),
            (Self::Check, _) => APP_VERSION.to_owned(),
            _ => String::new(),
        }
    }

    pub(crate) fn enabled(self, cx: &App) -> bool {
        cx.try_global::<Owner>()
            .is_some_and(|owner| !owner.changing && self.admitted(owner.updates.state()))
    }

    fn admitted(self, state: &State) -> bool {
        use State::*;
        match self {
            Self::Check => matches!(state, Idle | Available(_) | Suppressed(_)),
            Self::Channel => matches!(state, Idle | Available(_) | Suppressed(_) | Ready(_)),
            Self::Download | Self::Skip => matches!(state, Available(_)),
            Self::Install => matches!(state, Ready(_)),
            Self::Cancel => matches!(
                state,
                Checking | Downloading(_) | Preserving(_) | Held { .. } | Rechecking(_)
            ),
        }
    }
}

pub(crate) fn perform(command: Command, cx: &mut App) {
    if !command.enabled(cx) {
        return;
    }
    let owner = cx.global_mut::<Owner>();
    match command {
        Command::Check => check(true, cx),
        Command::Channel => {
            let edit = match owner.updates.channel() {
                Some(Channel::Stable) => UpdateEdit::Channel(Channel::Nightly),
                Some(Channel::Nightly) => UpdateEdit::Channel(Channel::Stable),
                None => return,
            };
            change(edit, cx);
        }
        Command::Skip => {
            let State::Available(offer) = owner.updates.state() else {
                return;
            };
            let edit = UpdateEdit::Skip(offer.tag.clone());
            change(edit, cx);
        }
        Command::Download => {
            if let Some(job) = owner.updates.download() {
                owner.notice = Some(Notice::label("updates.downloadingTitle"));
                run(job, true, cx);
            }
        }
        Command::Install => begin_install(cx),
        Command::Cancel => {
            if owner.updates.cancel_check() || owner.updates.cancel_install() {
                owner.notice = None;
            }
        }
    }
    cx.refresh_windows();
}

fn check(manual: bool, cx: &mut App) {
    let owner = cx.global_mut::<Owner>();
    if let Some(job) = owner.updates.check() {
        if manual {
            owner.notice = Some(Notice::label("updates.checkingStatus"));
        }
        run(job, manual, cx);
    }
}

fn change(edit: UpdateEdit, cx: &mut App) {
    let owner = cx.global_mut::<Owner>();
    let probe = if matches!(edit, UpdateEdit::Channel(Channel::Nightly)) {
        let Some(probe) = owner.updates.probe_nightly() else {
            return;
        };
        owner.notice = Some(Notice::label("updates.checkingStatus"));
        Some(cx.background_executor().spawn(async move { probe() }))
    } else {
        None
    };
    cx.global_mut::<Owner>().changing = true;
    cx.spawn(async move |cx| {
        let verified = match probe {
            Some(probe) => match probe.await {
                Ok(Some(result)) => Some(result),
                _ => {
                    cx.update(|cx| {
                        let owner = cx.global_mut::<Owner>();
                        owner.changing = false;
                        owner.notice = Some(Notice::error("updates.nightlyUnavailable"));
                        cx.refresh_windows();
                    });
                    return;
                }
            },
            None => None,
        };
        let result = if let Some(done) = cx.update(|cx| Settings::save_update(edit.clone(), cx))
            && done.await == Ok(true)
        {
            Ok(())
        } else {
            Err(match edit {
                UpdateEdit::Channel(_) => "updates.channelSaveFailed",
                UpdateEdit::Skip(_) => "errors.settings.save",
            })
        };
        cx.update(|cx| {
            let owner = cx.global_mut::<Owner>();
            owner.changing = false;
            owner.notice = None;
            match result {
                Err(key) => owner.notice = Some(Notice::error(key)),
                Ok(()) => match edit {
                    UpdateEdit::Channel(channel) => {
                        owner.updates.set_channel(channel);
                        if let Some(job) = owner.updates.check_with(verified) {
                            owner.notice = Some(Notice::label("updates.checkingStatus"));
                            run(job, true, cx);
                        }
                    }
                    UpdateEdit::Skip(_) => owner.updates.dismiss_offer(),
                },
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

pub(super) fn interrupt_install(cx: &mut App) {
    if !accepting(cx) {
        perform(Command::Cancel, cx);
    }
}

fn begin_install(cx: &mut App) {
    let owner = cx.global_mut::<Owner>();
    let Some(ticket) = owner.updates.begin_install() else {
        return;
    };
    owner.notice = Some(Notice::label("updates.preparingStatus"));
    // Leave the initiating viewer's update before reading every window.
    cx.defer(move |cx| {
        let workspace = cx.global::<Workspace>();
        // Check the whole window graph, including background tabs and
        // provisional transfers. Keep a busy workspace usable on refusal.
        let settled = cx.global::<Settings>().settled()
            && !workspace.presenting
            && workspace.queue.active == 0
            && workspace.queue.items.is_empty()
            && session::can_restart(cx);
        let owner = cx.global_mut::<Owner>();
        let result = settled
            .then_some(())
            .ok_or_else(|| "workspace is still in use".to_owned());
        match owner.updates.preservation_finished(ticket, result) {
            InstallStep::Stale => return,
            // Keep Cancel actionable until the user acknowledges the refusal.
            InstallStep::Held => {
                owner.notice = Some(Notice::error("updates.restartHeldDescription"))
            }
            InstallStep::Recheck(job) => run(job, true, cx),
        }
        cx.refresh_windows();
    });
}

fn run(job: Job, manual: bool, cx: &mut App) {
    let work = cx.background_executor().spawn(async move { job.run() });
    cx.spawn(async move |cx| {
        let completion = work.await;
        cx.update(|cx| {
            let owner = cx.global_mut::<Owner>();
            let download = matches!(owner.updates.state(), State::Downloading(_));
            let installing = matches!(owner.updates.state(), State::Rechecking(_));
            let event = owner.updates.finish(completion);
            if event == Event::Stale {
                return;
            }
            if event == Event::Exit {
                cx.quit();
                return;
            }
            if let Some(cohort) = owner.updates.cohort().map(str::to_owned) {
                Settings::remember_cohort(&cohort, cx);
            }
            let current = cx.global::<Owner>();
            let preferences = cx.global::<Settings>();
            let message = match event {
                Event::Available => {
                    let State::Available(offer) = current.updates.state() else {
                        return;
                    };
                    if !manual && preferences.skipped(&offer.tag) {
                        cx.global_mut::<Owner>().updates.dismiss_offer();
                        return;
                    }
                    Notice::version("updates.offerDescription", offer.tag.version())
                }
                Event::Ready => {
                    let State::Ready(tag) = current.updates.state() else {
                        return;
                    };
                    Notice::version("updates.readyDescription", tag.version())
                }
                _ if !manual => return,
                Event::UpToDate(_)
                    if current.updates.channel() == Some(Channel::Stable)
                        && ReleaseTag::this_build()
                            .is_some_and(|tag| tag.channel() == Channel::Nightly) =>
                {
                    Notice::version("updates.waitForStable", APP_VERSION)
                }
                Event::UpToDate(_) => Notice::version("updates.upToDateDescription", APP_VERSION),
                Event::NoFeed(tag) => Notice::version("updates.feedUnavailable", tag.version()),
                Event::Suppressed | Event::InstallFailed(_) => {
                    Notice::error("updates.installFailed")
                }
                Event::Refused(_) if installing => {
                    Notice::error("updates.installPreparationFailed")
                }
                Event::Refused(_) if download => Notice::error("updates.downloadFailed"),
                Event::Refused(Refusal::Unavailable(_)) => {
                    Notice::error("updates.networkUnavailable")
                }
                Event::Refused(_) => Notice::error("updates.checkFailed"),
                Event::Stale | Event::Exit => return,
            };
            cx.global_mut::<Owner>().notice = Some(message);
            cx.refresh_windows();
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::catalog::{LANGUAGES, Strings};

    #[test]
    fn install_is_only_armed_for_a_verified_download() {
        let version = ReleaseTag::parse_version("0.1.631").unwrap();
        let allowed = |state| {
            Command::ALL
                .into_iter()
                .filter(|command| command.admitted(&state))
                .collect::<Vec<_>>()
        };
        assert_eq!(allowed(State::Idle), [Command::Check, Command::Channel]);
        assert_eq!(allowed(State::Checking), [Command::Cancel]);
        assert_eq!(
            allowed(State::Downloading(version.clone())),
            [Command::Cancel]
        );
        assert_eq!(
            allowed(State::Ready(version.clone())),
            [Command::Channel, Command::Install]
        );
        assert_eq!(
            allowed(State::Preserving(version.clone())),
            [Command::Cancel]
        );
        assert_eq!(
            allowed(State::Held {
                tag: version.clone(),
                reason: "note".into()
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
            for key in Command::ALL.into_iter().map(Command::label).chain([
                "settings.updates",
                "menu.checkForUpdates",
                "updates.channelHelp",
                "updates.stable",
                "updates.nightly",
                "updates.installPreparationFailed",
                "updates.installFailed",
                "updates.appliedTitle",
                "updates.downloadingTitle",
                "updates.checkingStatus",
                "updates.nightlyUnavailable",
                "updates.channelSaveFailed",
                "errors.settings.save",
                "updates.preparingStatus",
                "updates.restartHeldDescription",
                "updates.offerDescription",
                "updates.readyDescription",
                "updates.waitForStable",
                "updates.upToDateDescription",
                "updates.feedUnavailable",
                "updates.downloadFailed",
                "updates.networkUnavailable",
                "updates.checkFailed",
                "scanCleanup.settingsBadges.values.disabled",
            ]) {
                let text = strings.text(key);
                assert!(text != key && !text.trim().is_empty(), "{code} {key}");
                assert!(
                    !text.replace("{version}", APP_VERSION).contains('{'),
                    "{code} {key}"
                );
            }
        }
    }

    #[test]
    fn diagnostic_sessions_cannot_activate_any_profile() {
        assert!(start(None, &Settings::load(None)).is_none());
        if option_env!("EVB_APP_DISTRIBUTION") != Some("direct") || cfg!(target_os = "linux") {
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
}
