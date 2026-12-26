//! One owner for default-app status, setting EVB Viewer Next as default for PDF and DjVu,
//! the non-intrusive offer toast policy, unregistering stale app copies (on macOS) and
//! removing the Explorer command that an older version left in this account (on Windows).
//!
//! All OS probes and registration calls run off the UI thread, never block the first window,
//! and never panic. Failures are logged to the application log and shown to the user in words.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod transfer;
#[cfg(windows)]
mod windows;

pub(crate) use transfer::DueTypes;

use crate::{
    shell::settings::{DefaultViewerPromptState, PreferenceEdit, Settings},
    version::Identity,
    workspace::session,
};
use gpui::{App, Global};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const OFFER_TOAST_ID: &str = "default-app-offer";

/// Minimum time before asking again after the user closes the offer toast with X (14 days).
pub const DISMISS_COOLDOWN_MS: i64 = 14 * 24 * 60 * 60 * 1000;
/// Total X dismissals before stopping permanently: 1 initial offer + 2 re-asks ("at most twice more").
pub const MAX_DISMISSALS_BEFORE_STOP: u32 = 3;
/// Offer may appear only from the second interactive start of this profile onward.
pub const MIN_STARTS_FOR_OFFER: u32 = 2;

/// Combined default-application status for PDF and DjVu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// EVB Viewer Next is the default application for both PDF and DjVu.
    Default,
    /// EVB Viewer Next has an installed identity and is not the default for PDF and DjVu together.
    NotDefault,
    /// Development build without installed identity, or OS status could not be determined.
    #[default]
    Unknown,
}

/// User response to the default-app offer toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferAnswer {
    /// Primary toast action: "Set as Default".
    SetAsDefault,
    /// Secondary toast action: "Don't Ask Again".
    DontAskAgain,
    /// Toast close X: "Not Now".
    NotNow,
}

/// Snapshot of runtime conditions evaluated by the pure offer rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OfferContext {
    pub status: Status,
    pub has_rested_document: bool,
    pub has_other_notice_or_dialog: bool,
    pub diagnostic: bool,
    pub offered_this_session: bool,
    pub writable_settings: bool,
    pub now_ms: i64,
}

/// Persisted policy state projected from `settings.json` (`suppressDefaultViewerPrompt` and
/// `defaultViewerPrompt`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PromptPolicyState {
    pub suppressed: bool,
    pub prompt: DefaultViewerPromptState,
}

impl PromptPolicyState {
    /// Records one interactive start of this profile. Returns `true` when the persisted
    /// state changed (only up to [`MIN_STARTS_FOR_OFFER`] to avoid needless writes on later starts).
    pub fn record_start(&mut self) -> bool {
        if self.prompt.starts < MIN_STARTS_FOR_OFFER {
            self.prompt.starts += 1;
            true
        } else {
            false
        }
    }

    /// Pure rule deciding whether the default-app offer toast may be shown right now.
    pub fn should_offer(&self, ctx: OfferContext) -> bool {
        if ctx.diagnostic
            || !ctx.writable_settings
            || ctx.offered_this_session
            || ctx.status != Status::NotDefault
            || !ctx.has_rested_document
            || ctx.has_other_notice_or_dialog
            || self.suppressed
            || self.prompt.starts < MIN_STARTS_FOR_OFFER
            || self.prompt.dismissals >= MAX_DISMISSALS_BEFORE_STOP
        {
            return false;
        }
        if let Some(last_ms) = self.prompt.last_dismissed_at_ms
            && ctx.now_ms.saturating_sub(last_ms) < DISMISS_COOLDOWN_MS
        {
            return false;
        }
        true
    }

    /// Updates persisted policy state after the user responds to the offer toast.
    pub fn apply_answer(&mut self, answer: OfferAnswer, now_ms: i64) {
        match answer {
            OfferAnswer::SetAsDefault | OfferAnswer::DontAskAgain => {
                self.suppressed = true;
            }
            OfferAnswer::NotNow => {
                self.prompt.dismissals = self.prompt.dismissals.saturating_add(1);
                self.prompt.last_dismissed_at_ms = Some(now_ms);
                if self.prompt.dismissals >= MAX_DISMISSALS_BEFORE_STOP {
                    self.suppressed = true;
                }
            }
        }
    }
}

/// Result of a platform `make_default()` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MakeDefaultOutcome {
    /// Request completed or opened the OS default-apps page.
    Done,
    /// User declined the system confirmation or the wait timed out: normal end, no error toast.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Cancelled(String),
}

/// Pure rule deciding whether window activation should re-query OS default-app status.
/// Avoids spawning OS helper processes on routine window switches.
pub fn should_refresh_on_activation(
    requested_make_default_this_session: bool,
    settings_page_shown: bool,
) -> bool {
    requested_make_default_this_session || settings_page_shown
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TakeoverOffer {
    receipts: Vec<String>,
    due: DueTypes,
}

pub struct DefaultApp {
    interactive: bool,
    status: Status,
    checking: bool,
    pending_recheck: bool,
    setting: bool,
    requested_make_default_this_session: bool,
    offered_this_session: bool,
    takeover_checked: bool,
    takeover_checking: bool,
    pending_takeover: Option<TakeoverOffer>,
    /// Receipt IDs whose Next removal advice is waiting for this session's takeover check/offer.
    advice_waiting_this_session: Vec<String>,
    #[cfg(test)]
    pinned_for_test: bool,
    #[cfg(test)]
    takeover_enabled_for_test: bool,
    #[cfg(test)]
    refresh_requests_for_test: usize,
}

impl Global for DefaultApp {}

impl DefaultApp {
    fn new(interactive: bool) -> Self {
        Self {
            interactive,
            status: Status::Unknown,
            checking: false,
            pending_recheck: false,
            setting: false,
            requested_make_default_this_session: false,
            offered_this_session: false,
            takeover_checked: false,
            takeover_checking: false,
            pending_takeover: None,
            advice_waiting_this_session: Vec::new(),
            #[cfg(test)]
            pinned_for_test: false,
            #[cfg(test)]
            takeover_enabled_for_test: false,
            #[cfg(test)]
            refresh_requests_for_test: 0,
        }
    }
}

fn takeover_enabled(state: &DefaultApp) -> bool {
    #[cfg(test)]
    {
        Identity::THIS_BUILD == Identity::Stable || state.takeover_enabled_for_test
    }
    #[cfg(not(test))]
    {
        let _ = state;
        Identity::THIS_BUILD == Identity::Stable
    }
}

/// True while Stable's one takeover default-app check/offer should hold back Next removal advice.
///
/// - While a takeover check is running, a takeover offer is pending, or a default-app change is
///   still running, removal advice waits.
/// - Once this session's check finishes with no offer due (or fails), removal advice shows at once.
/// - Before any document opens in this session, removal advice waits at most one session per
///   unhandled receipt (recorded in `nextTakeoverOffer.adviceWaited`) so if no document opens or
///   the check fails, the next start shows removal advice immediately as today.
pub(crate) fn takeover_blocks_removal_advice(marks: &[std::path::PathBuf], cx: &mut App) -> bool {
    let Some((interactive, enabled, checked, checking, pending, setting, waiting_now)) =
        cx.try_global::<DefaultApp>().map(|state| {
            (
                state.interactive,
                takeover_enabled(state),
                state.takeover_checked,
                state.takeover_checking,
                state.pending_takeover.is_some(),
                state.setting,
                state.advice_waiting_this_session.clone(),
            )
        })
    else {
        return false;
    };
    if !interactive || !enabled {
        return false;
    }
    if checking || pending || setting {
        return true;
    }
    if checked {
        return false;
    }
    let Some(mut saved) = cx
        .try_global::<Settings>()
        .filter(|settings| settings.can_persist())
        .map(|settings| settings.active.next_takeover_offer.clone())
    else {
        return false;
    };
    let receipt_ids = transfer::advice_receipt_ids(marks);
    if receipt_ids.is_empty() {
        return false;
    }
    let mut should_wait = false;
    let mut persisted_changed = false;
    let mut started_waiting = Vec::new();
    for id in receipt_ids {
        if transfer::is_receipt_done(&saved, &id) {
            continue;
        }
        if waiting_now.iter().any(|seen| seen == &id) {
            should_wait = true;
            continue;
        }
        let entry = saved.receipts.entry(id.clone()).or_default();
        if !entry.advice_waited {
            entry.advice_waited = true;
            started_waiting.push(id);
            persisted_changed = true;
            should_wait = true;
        }
    }
    if persisted_changed {
        Settings::set_preference(PreferenceEdit::NextTakeoverOffer(saved), cx);
    }
    if !started_waiting.is_empty() {
        cx.global_mut::<DefaultApp>()
            .advice_waiting_this_session
            .extend(started_waiting);
    }
    should_wait
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn policy_from_settings(cx: &App) -> (PromptPolicyState, bool) {
    let Some(settings) = cx.try_global::<Settings>() else {
        return (PromptPolicyState::default(), false);
    };
    (
        PromptPolicyState {
            suppressed: settings.active.suppress_default_viewer_prompt,
            prompt: settings.active.default_viewer_prompt,
        },
        settings.can_persist(),
    )
}

/// Installs the global default-app owner once during application startup.
/// Never blocks the first window: OS queries and macOS copy cleanup run off the UI thread.
pub fn install(interactive: bool, cx: &mut App) {
    cx.set_global(DefaultApp::new(interactive));
    if !interactive {
        return;
    }
    let (mut policy, writable) = policy_from_settings(cx);
    if writable && policy.record_start() {
        Settings::set_preference(PreferenceEdit::DefaultViewerPrompt(policy.prompt), cx);
    }
    refresh_status(cx);
    #[cfg(target_os = "macos")]
    spawn_macos_unregister_other_copies(cx);
    #[cfg(windows)]
    let _ = std::thread::Builder::new()
        .name("evb-old-combine".into())
        .spawn(windows::remove_old_combine_command);
}

#[cfg(target_os = "macos")]
fn spawn_macos_unregister_other_copies(cx: &App) {
    let _ = cx;
    let _ = std::thread::Builder::new()
        .name("evb-mac-lsregister".into())
        .spawn(macos::unregister_other_copies);
}

/// Current cached default-app status for PDF and DjVu.
pub fn status(cx: &App) -> Status {
    cx.try_global::<DefaultApp>()
        .map_or(Status::Unknown, |state| state.status)
}

/// Whether a `make_default()` request is currently in flight.
pub fn is_setting(cx: &App) -> bool {
    cx.try_global::<DefaultApp>().is_some_and(|s| s.setting)
}

/// Re-queries OS default-app status off the UI thread. Coalesces overlapping requests.
pub fn refresh_status(cx: &mut App) {
    if !cx.has_global::<DefaultApp>() {
        return;
    }
    let state = cx.global_mut::<DefaultApp>();
    if !state.interactive {
        return;
    }
    #[cfg(test)]
    {
        state.refresh_requests_for_test += 1;
        if state.pinned_for_test {
            return;
        }
    }
    if state.checking {
        state.pending_recheck = true;
        return;
    }
    state.checking = true;
    state.pending_recheck = false;

    let (tx, rx) = futures::channel::oneshot::channel();
    let spawn_result = std::thread::Builder::new()
        .name("evb-default-app-status".into())
        .spawn(move || {
            let result = std::panic::catch_unwind(platform_status).unwrap_or_else(|_| {
                crate::app_log::error("default-app status check panicked");
                Status::Unknown
            });
            let _ = tx.send(result);
        });
    if let Err(error) = spawn_result {
        crate::app_log::warn(&format!("cannot spawn default-app status worker: {error}"));
        if cx.has_global::<DefaultApp>() {
            cx.global_mut::<DefaultApp>().checking = false;
        }
        return;
    }

    cx.spawn(async move |cx| {
        let new_status = rx.await.unwrap_or(Status::Unknown);
        cx.update(|cx| {
            let (changed, recheck) = {
                if !cx.has_global::<DefaultApp>() {
                    return;
                }
                let state = cx.global_mut::<DefaultApp>();
                state.checking = false;
                let changed = state.status != new_status;
                state.status = new_status;
                let recheck = std::mem::take(&mut state.pending_recheck);
                (changed, recheck)
            };
            if new_status == Status::Default && cx.global::<DefaultApp>().pending_takeover.is_none()
            {
                session::remove_default_app_offer(cx);
            }
            if changed {
                cx.refresh_windows();
            }
            maybe_show_offer(cx);
            if recheck {
                refresh_status(cx);
            }
        });
    })
    .detach();
}

/// Called when a workspace window becomes active. Only re-queries OS status after
/// Set as Default was requested in this session or while a Settings page is shown.
pub fn refresh_on_activation(settings_page_shown: bool, cx: &mut App) {
    let requested = cx
        .try_global::<DefaultApp>()
        .is_some_and(|state| state.requested_make_default_this_session);
    if should_refresh_on_activation(requested, settings_page_shown) {
        refresh_status(cx);
    }
}

/// Called once when a Settings page opens so the General row reflects current OS defaults.
pub fn settings_page_opened(cx: &mut App) {
    refresh_status(cx);
}

/// Called (deferred after paint) when a document view comes to rest.
pub fn document_rested(cx: &mut App) {
    maybe_start_takeover_check(cx);
    maybe_show_offer(cx);
}

fn persist_takeover_state(
    cx: &mut App,
    update: impl FnOnce(&mut crate::shell::settings::NextTakeoverOfferState) -> bool,
) {
    let Some(mut state) = cx
        .try_global::<Settings>()
        .filter(|settings| settings.can_persist())
        .map(|settings| settings.active.next_takeover_offer.clone())
    else {
        return;
    };
    if update(&mut state) {
        Settings::set_preference(PreferenceEdit::NextTakeoverOffer(state), cx);
    }
}

/// Starts at most one background check per session after the first page has rested:
/// without an unhandled placed takeover receipt this spawns no OS process.
fn maybe_start_takeover_check(cx: &mut App) {
    if !cx.has_global::<DefaultApp>() || !takeover_enabled(cx.global::<DefaultApp>()) {
        return;
    }
    {
        let state = cx.global::<DefaultApp>();
        if !state.interactive || state.takeover_checked {
            return;
        }
        #[cfg(test)]
        if state.pinned_for_test {
            return;
        }
    }
    let Some(profile) = session::profile(cx) else {
        cx.global_mut::<DefaultApp>().takeover_checked = true;
        session::show_pending_next(cx);
        return;
    };
    let Some(saved_state) = cx
        .try_global::<Settings>()
        .filter(|settings| settings.can_persist())
        .map(|settings| settings.active.next_takeover_offer.clone())
    else {
        cx.global_mut::<DefaultApp>().takeover_checked = true;
        session::show_pending_next(cx);
        return;
    };
    let state = cx.global_mut::<DefaultApp>();
    state.takeover_checked = true;
    state.takeover_checking = true;

    let (tx, rx) = futures::channel::oneshot::channel();
    let spawn_result = std::thread::Builder::new()
        .name("evb-default-app-takeover".into())
        .spawn(move || {
            let result = std::panic::catch_unwind(|| {
                transfer::run_takeover_check(&profile, &saved_state, platform_probe_takeover)
            })
            .unwrap_or_else(|_| {
                crate::app_log::error("default-app takeover check panicked");
                None
            });
            let _ = tx.send(result);
        });
    if let Err(error) = spawn_result {
        crate::app_log::warn(&format!(
            "cannot spawn default-app takeover worker: {error}"
        ));
        cx.global_mut::<DefaultApp>().takeover_checking = false;
        session::show_pending_next(cx);
        return;
    }

    cx.spawn(async move |cx| {
        let result = rx.await.unwrap_or(None);
        cx.update(|cx| {
            if !cx.has_global::<DefaultApp>() {
                return;
            }
            cx.global_mut::<DefaultApp>().takeover_checking = false;
            if let Some((receipts, probe)) = result {
                let mut due = DueTypes::default();
                persist_takeover_state(cx, |saved| {
                    let (found_due, changed) =
                        transfer::record_probe_result(saved, &receipts, probe);
                    due = found_due;
                    changed
                });
                if due.any() {
                    cx.global_mut::<DefaultApp>().pending_takeover =
                        Some(TakeoverOffer { receipts, due });
                }
            }
            maybe_show_offer(cx);
            session::show_pending_next(cx);
        });
    })
    .detach();
}

/// Evaluates the offer policy and pushes the offer toast on the front window when eligible.
pub fn maybe_show_offer(cx: &mut App) {
    let Some((
        interactive,
        current_status,
        offered_this_session,
        takeover_checking,
        pending_takeover,
    )) = cx.try_global::<DefaultApp>().map(|s| {
        (
            s.interactive,
            s.status,
            s.offered_this_session,
            s.takeover_checking,
            s.pending_takeover.clone(),
        )
    })
    else {
        return;
    };
    if !interactive || offered_this_session {
        return;
    }
    let (policy, writable) = policy_from_settings(cx);
    let Some((target, has_rested_document, has_other_notice_or_dialog)) =
        session::default_app_offer_target(cx)
    else {
        return;
    };
    if let Some(offer) = pending_takeover {
        if !writable || !has_rested_document || has_other_notice_or_dialog || !offer.due.any() {
            return;
        }
        cx.global_mut::<DefaultApp>().offered_this_session = true;
        let _ = target.update(cx, |workspace, _, cx| {
            workspace.show_default_app_offer(Some(offer.due), cx);
        });
        return;
    }
    if takeover_checking || current_status != Status::NotDefault {
        return;
    }
    let ctx = OfferContext {
        status: current_status,
        has_rested_document,
        has_other_notice_or_dialog,
        diagnostic: !interactive,
        offered_this_session,
        writable_settings: writable,
        now_ms: now_epoch_ms(),
    };
    if !policy.should_offer(ctx) {
        return;
    }
    cx.global_mut::<DefaultApp>().offered_this_session = true;
    let _ = target.update(cx, |workspace, _, cx| {
        workspace.show_default_app_offer(None, cx);
    });
}

/// Records the user's answer from the takeover offer toast. `Not Now` is final for that
/// takeover receipt; `Set as Default` rechecks live handlers directly before acting and leaves
/// the receipt open for one later start if the change does not go through.
pub fn answer_takeover_offer(accept: bool, cx: &mut App) {
    if !cx.has_global::<DefaultApp>() {
        return;
    }
    let Some(offer) = cx.global_mut::<DefaultApp>().pending_takeover.take() else {
        cx.defer(session::show_pending_next);
        return;
    };
    if !accept {
        persist_takeover_state(cx, |saved| {
            transfer::record_not_now(saved, &offer.receipts, offer.due)
        });
        cx.defer(session::show_pending_next);
        return;
    }
    if cx.global::<DefaultApp>().setting {
        let result = transfer::ClickResult::all_not_completed(offer.due, None);
        persist_takeover_state(cx, |saved| {
            transfer::record_click_result(saved, &offer.receipts, &result)
        });
        return;
    }
    let state = cx.global_mut::<DefaultApp>();
    state.setting = true;
    state.requested_make_default_this_session = true;
    session::remove_default_app_offer(cx);
    cx.refresh_windows();

    let (tx, rx) = futures::channel::oneshot::channel();
    let due = offer.due;
    let spawn_result = std::thread::Builder::new()
        .name("evb-default-app-takeover-set".into())
        .spawn(move || {
            let result =
                std::panic::catch_unwind(|| platform_apply_takeover(due)).unwrap_or_else(|_| {
                    transfer::ClickResult::all_not_completed(
                        due,
                        Some("default-app takeover panicked".to_owned()),
                    )
                });
            let _ = tx.send(result);
        });
    if let Err(error) = spawn_result {
        let detail = format!("cannot spawn default-app takeover worker: {error}");
        crate::app_log::error(&detail);
        cx.global_mut::<DefaultApp>().setting = false;
        let result = transfer::ClickResult::all_not_completed(due, Some(detail.clone()));
        persist_takeover_state(cx, |saved| {
            transfer::record_click_result(saved, &offer.receipts, &result)
        });
        show_set_failed(detail, cx);
        cx.defer(session::show_pending_next);
        cx.refresh_windows();
        return;
    }

    let receipts = offer.receipts;
    cx.spawn(async move |cx| {
        let outcome = rx.await.unwrap_or_else(|_| {
            transfer::ClickResult::all_not_completed(
                due,
                Some("default-app takeover worker exited unexpectedly".into()),
            )
        });
        cx.update(|cx| {
            if !cx.has_global::<DefaultApp>() {
                return;
            }
            cx.global_mut::<DefaultApp>().setting = false;
            persist_takeover_state(cx, |saved| {
                transfer::record_click_result(saved, &receipts, &outcome)
            });
            if let Some(detail) = outcome.error {
                crate::app_log::warn(&format!("cannot set default app: {detail}"));
                show_set_failed(detail, cx);
            }
            refresh_status(cx);
            cx.defer(session::show_pending_next);
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Records the user's answer from the offer toast and runs `make_default` when chosen.
pub fn answer_offer(answer: OfferAnswer, cx: &mut App) {
    let (mut policy, writable) = policy_from_settings(cx);
    let prev_suppressed = policy.suppressed;
    let prev_prompt = policy.prompt;
    policy.apply_answer(answer, now_epoch_ms());
    if writable {
        if policy.prompt != prev_prompt {
            Settings::set_preference(PreferenceEdit::DefaultViewerPrompt(policy.prompt), cx);
        }
        if policy.suppressed != prev_suppressed {
            Settings::set_preference(
                PreferenceEdit::SuppressDefaultViewerPrompt(policy.suppressed),
                cx,
            );
        }
    }
    if answer == OfferAnswer::SetAsDefault {
        request_make_default(cx);
    }
}

/// Invoked by Settings > General "Set as Default" button (always available regardless of
/// previous toast answers) and by the offer toast's primary button.
pub fn request_make_default(cx: &mut App) {
    if !cx.has_global::<DefaultApp>() {
        return;
    }
    let state = cx.global_mut::<DefaultApp>();
    if state.setting {
        return;
    }
    state.setting = true;
    state.requested_make_default_this_session = true;
    state.pending_takeover = None;
    session::remove_default_app_offer(cx);
    cx.defer(session::show_pending_next);
    // Once the user explicitly chooses Set as Default (even from Settings), never nag again.
    let (policy, writable) = policy_from_settings(cx);
    if writable && !policy.suppressed {
        Settings::set_preference(PreferenceEdit::SuppressDefaultViewerPrompt(true), cx);
    }
    cx.refresh_windows();

    let (tx, rx) = futures::channel::oneshot::channel();
    let spawn_result = std::thread::Builder::new()
        .name("evb-default-app-set".into())
        .spawn(move || {
            let result = std::panic::catch_unwind(platform_make_default)
                .unwrap_or_else(|_| Err("default-app registration panicked".to_owned()));
            let _ = tx.send(result);
        });
    if let Err(error) = spawn_result {
        let detail = format!("cannot spawn default-app worker: {error}");
        crate::app_log::error(&detail);
        if cx.has_global::<DefaultApp>() {
            cx.global_mut::<DefaultApp>().setting = false;
        }
        show_set_failed(detail, cx);
        cx.defer(session::show_pending_next);
        cx.refresh_windows();
        return;
    }

    cx.spawn(async move |cx| {
        let result = rx
            .await
            .unwrap_or_else(|_| Err("default-app worker exited unexpectedly".to_owned()));
        cx.update(|cx| {
            if cx.has_global::<DefaultApp>() {
                cx.global_mut::<DefaultApp>().setting = false;
            }
            match result {
                Ok(MakeDefaultOutcome::Done) => {}
                Ok(MakeDefaultOutcome::Cancelled(reason)) => {
                    crate::app_log::info(&format!(
                        "default-app request did not complete: {reason}"
                    ));
                }
                Err(detail) => {
                    crate::app_log::warn(&format!("cannot set default app: {detail}"));
                    show_set_failed(detail, cx);
                }
            }
            refresh_status(cx);
            cx.defer(session::show_pending_next);
            cx.refresh_windows();
        });
    })
    .detach();
}

fn show_set_failed(detail: String, cx: &mut App) {
    let title = cx
        .try_global::<Settings>()
        .map(|s| {
            s.active
                .strings
                .text("dialogs.defaultViewer.setFailed")
                .to_owned()
        })
        .unwrap_or_else(|| {
            format!(
                "Could not set {} as the default app.",
                crate::version::product_name()
            )
        });
    session::add_error_notice(title, Some(detail), cx);
}

/// Platform query for combined PDF + DjVu default status.
pub fn platform_status() -> Status {
    #[cfg(target_os = "macos")]
    {
        macos::status()
    }
    #[cfg(target_os = "linux")]
    {
        linux::status()
    }
    #[cfg(windows)]
    {
        windows::status()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        Status::Unknown
    }
}

/// Platform action to make EVB Viewer Next the default app (or open OS default-apps settings).
pub fn platform_make_default() -> Result<MakeDefaultOutcome, String> {
    #[cfg(target_os = "macos")]
    {
        macos::make_default()
    }
    #[cfg(target_os = "linux")]
    {
        linux::make_default()
    }
    #[cfg(windows)]
    {
        windows::make_default()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        Err("default app registration is not supported on this platform".to_owned())
    }
}

fn platform_probe_takeover(requested: DueTypes) -> Option<transfer::ProbeResult> {
    #[cfg(target_os = "macos")]
    {
        macos::probe_takeover(requested)
    }
    #[cfg(target_os = "linux")]
    {
        linux::probe_takeover(requested)
    }
    #[cfg(windows)]
    {
        windows::probe_takeover(requested)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = requested;
        None
    }
}

fn platform_apply_takeover(due: DueTypes) -> transfer::ClickResult {
    #[cfg(target_os = "macos")]
    {
        macos::apply_takeover(due)
    }
    #[cfg(target_os = "linux")]
    {
        linux::apply_takeover(due)
    }
    #[cfg(windows)]
    {
        windows::apply_takeover(due)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        transfer::ClickResult::all_not_completed(due, None)
    }
}

#[cfg(test)]
pub(crate) fn set_status_for_test(status: Status, cx: &mut App) {
    if !cx.has_global::<DefaultApp>() {
        cx.set_global(DefaultApp::new(true));
    }
    let state = cx.global_mut::<DefaultApp>();
    state.status = status;
    state.pinned_for_test = true;
    cx.refresh_windows();
}

#[cfg(test)]
pub(crate) fn install_for_test(interactive: bool, status: Status, cx: &mut App) {
    let mut state = DefaultApp::new(interactive);
    state.status = status;
    state.pinned_for_test = true;
    cx.set_global(state);
}

#[cfg(test)]
pub(crate) fn enable_takeover_for_test(cx: &mut App) {
    let state = cx.global_mut::<DefaultApp>();
    state.takeover_enabled_for_test = true;
    state.takeover_checked = false;
    state.takeover_checking = false;
    state.pending_takeover = None;
    state.advice_waiting_this_session.clear();
    state.offered_this_session = false;
}

#[cfg(test)]
pub(crate) fn finish_takeover_check_for_test(offer: Option<(Vec<String>, DueTypes)>, cx: &mut App) {
    let state = cx.global_mut::<DefaultApp>();
    state.takeover_checked = true;
    state.takeover_checking = false;
    state.pending_takeover = offer
        .filter(|(_, due)| due.any())
        .map(|(receipts, due)| TakeoverOffer { receipts, due });
    maybe_show_offer(cx);
    session::show_pending_next(cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base_ctx(now_ms: i64) -> OfferContext {
        OfferContext {
            status: Status::NotDefault,
            has_rested_document: true,
            has_other_notice_or_dialog: false,
            diagnostic: false,
            offered_this_session: false,
            writable_settings: true,
            now_ms,
        }
    }

    #[test]
    fn offer_waits_for_second_start_and_requires_all_conditions() {
        let t0 = 1_760_000_000_000i64;
        let mut policy = PromptPolicyState::default();

        // Start 1: never offers.
        assert!(policy.record_start());
        assert_eq!(policy.prompt.starts, 1);
        assert!(!policy.should_offer(base_ctx(t0)));

        // Start 2: eligible once all conditions hold.
        assert!(policy.record_start());
        assert_eq!(policy.prompt.starts, 2);
        assert!(policy.should_offer(base_ctx(t0)));

        // Start 3+: does not dirty settings again.
        assert!(!policy.record_start());
        assert_eq!(policy.prompt.starts, 2);

        // Each negative condition blocks the offer.
        assert!(!policy.should_offer(OfferContext {
            status: Status::Default,
            ..base_ctx(t0)
        }));
        assert!(!policy.should_offer(OfferContext {
            status: Status::Unknown,
            ..base_ctx(t0)
        }));
        assert!(!policy.should_offer(OfferContext {
            has_rested_document: false,
            ..base_ctx(t0)
        }));
        assert!(!policy.should_offer(OfferContext {
            has_other_notice_or_dialog: true,
            ..base_ctx(t0)
        }));
        assert!(!policy.should_offer(OfferContext {
            diagnostic: true,
            ..base_ctx(t0)
        }));
        assert!(!policy.should_offer(OfferContext {
            offered_this_session: true,
            ..base_ctx(t0)
        }));
        assert!(!policy.should_offer(OfferContext {
            writable_settings: false,
            ..base_ctx(t0)
        }));
    }

    #[test]
    fn dismissing_with_x_waits_14_days_and_asks_at_most_twice_more() {
        let t0 = 1_760_000_000_000i64;
        let mut policy = PromptPolicyState {
            suppressed: false,
            prompt: DefaultViewerPromptState {
                starts: 2,
                dismissals: 0,
                last_dismissed_at_ms: None,
            },
        };

        // Initial offer -> X (Not Now).
        assert!(policy.should_offer(base_ctx(t0)));
        policy.apply_answer(OfferAnswer::NotNow, t0);
        assert!(!policy.suppressed);
        assert_eq!(policy.prompt.dismissals, 1);
        assert_eq!(policy.prompt.last_dismissed_at_ms, Some(t0));

        // Clock skew backwards or 1 ms short of 14 days must not offer.
        assert!(!policy.should_offer(base_ctx(t0 - 1_000)));
        assert!(!policy.should_offer(base_ctx(t0 + DISMISS_COOLDOWN_MS - 1)));

        // Exactly 14 days later -> 1st re-ask -> X.
        let t1 = t0 + DISMISS_COOLDOWN_MS;
        assert!(policy.should_offer(base_ctx(t1)));
        policy.apply_answer(OfferAnswer::NotNow, t1);
        assert!(!policy.suppressed);
        assert_eq!(policy.prompt.dismissals, 2);

        // 14 days minus 1 ms -> still blocked; at 14 days -> 2nd re-ask -> X.
        assert!(!policy.should_offer(base_ctx(t1 + DISMISS_COOLDOWN_MS - 1)));
        let t2 = t1 + DISMISS_COOLDOWN_MS;
        assert!(policy.should_offer(base_ctx(t2)));
        policy.apply_answer(OfferAnswer::NotNow, t2);
        assert!(policy.suppressed);
        assert_eq!(policy.prompt.dismissals, 3);

        // Never again after 2 extra offers (3 total X dismissals), even a year later.
        assert!(!policy.should_offer(base_ctx(t2 + 365 * 24 * 60 * 60 * 1000)));
    }

    #[test]
    fn dont_ask_again_and_set_as_default_suppress_forever() {
        let t0 = 1_760_000_000_000i64;
        for answer in [OfferAnswer::DontAskAgain, OfferAnswer::SetAsDefault] {
            let mut policy = PromptPolicyState {
                suppressed: false,
                prompt: DefaultViewerPromptState {
                    starts: 2,
                    dismissals: 0,
                    last_dismissed_at_ms: None,
                },
            };
            assert!(policy.should_offer(base_ctx(t0)));
            policy.apply_answer(answer, t0);
            assert!(policy.suppressed, "{answer:?} must set suppress flag");
            assert!(!policy.should_offer(base_ctx(t0 + 365 * 24 * 60 * 60 * 1000)));
        }
    }

    #[test]
    fn stable_import_suppression_does_not_suppress_next_offer() {
        let dir = tempfile::tempdir().unwrap();
        let stable = dir.path().join("EVB Viewer");
        let next = dir.path().join("EVB Viewer Next");
        std::fs::create_dir_all(&stable).unwrap();
        std::fs::write(
            stable.join("settings.json"),
            serde_json::to_vec(&json!({
                "version": 2,
                "theme": "dark",
                "suppressDefaultViewerPrompt": true,
                "defaultViewerPrompt": {
                    "starts": 5,
                    "dismissals": 3,
                    "lastDismissedAtMs": 1_760_000_000_000i64
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let _ = crate::stable_import::run_sync(&stable, &next);
        let loaded = Settings::load(Some(&next));
        assert!(loaded.active.dark, "normal Stable preference was imported");
        assert!(
            !loaded.active.suppress_default_viewer_prompt,
            "Stable's suppressDefaultViewerPrompt must not suppress Next's offer"
        );
        assert_eq!(
            loaded.active.default_viewer_prompt,
            DefaultViewerPromptState::default(),
            "Stable's defaultViewerPrompt must not be imported into Next"
        );

        let mut policy = PromptPolicyState {
            suppressed: loaded.active.suppress_default_viewer_prompt,
            prompt: loaded.active.default_viewer_prompt,
        };
        assert!(policy.record_start());
        assert!(!policy.should_offer(base_ctx(1_760_000_000_000)));
        assert!(policy.record_start());
        assert!(policy.should_offer(base_ctx(1_760_000_000_000)));
    }

    #[test]
    fn activation_refresh_rule_skips_routine_window_switches() {
        assert!(!should_refresh_on_activation(false, false));
        assert!(should_refresh_on_activation(true, false));
        assert!(should_refresh_on_activation(false, true));
        assert!(should_refresh_on_activation(true, true));
    }

    #[gpui::test]
    fn activation_and_settings_open_only_query_status_when_needed(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            install_for_test(true, Status::NotDefault, cx);
            assert_eq!(cx.global::<DefaultApp>().refresh_requests_for_test, 0);

            // Routine window switch with no Settings page and no prior Set as Default -> no query.
            refresh_on_activation(false, cx);
            assert_eq!(cx.global::<DefaultApp>().refresh_requests_for_test, 0);

            // Opening the Settings page checks once.
            settings_page_opened(cx);
            assert_eq!(cx.global::<DefaultApp>().refresh_requests_for_test, 1);

            // Returning while Settings is shown re-checks.
            refresh_on_activation(true, cx);
            assert_eq!(cx.global::<DefaultApp>().refresh_requests_for_test, 2);

            // Closing Settings returns to no queries on window switches.
            refresh_on_activation(false, cx);
            assert_eq!(cx.global::<DefaultApp>().refresh_requests_for_test, 2);

            // After requesting Set as Default in this session, activation re-checks even without Settings.
            cx.global_mut::<DefaultApp>()
                .requested_make_default_this_session = true;
            refresh_on_activation(false, cx);
            assert_eq!(cx.global::<DefaultApp>().refresh_requests_for_test, 3);
        });
    }

    #[gpui::test]
    fn takeover_offer_not_now_is_final_per_receipt_and_ignores_prior_suppression(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            cx.set_global(Settings::load(Some(dir.path())));
            Settings::set_preference(PreferenceEdit::SuppressDefaultViewerPrompt(true), cx);
            install_for_test(true, Status::NotDefault, cx);
            cx.global_mut::<DefaultApp>().pending_takeover = Some(TakeoverOffer {
                receipts: vec!["r1".to_owned()],
                due: DueTypes {
                    pdf: true,
                    djvu: false,
                },
            });
            answer_takeover_offer(false, cx);
            let saved = &cx.global::<Settings>().active.next_takeover_offer;
            assert!(
                saved.done.is_empty(),
                "answering PDF must not settle unknown DjVu"
            );
            let r1 = saved.receipts.get("r1").expect("open receipt state");
            assert!(r1.pdf_done);
            assert!(!r1.djvu_done);

            cx.global_mut::<DefaultApp>().pending_takeover = Some(TakeoverOffer {
                receipts: vec!["r1".to_owned()],
                due: DueTypes {
                    pdf: false,
                    djvu: true,
                },
            });
            answer_takeover_offer(false, cx);
            let saved = &cx.global::<Settings>().active.next_takeover_offer;
            assert_eq!(saved.done, vec!["r1"]);
            assert!(saved.receipts.is_empty());
        });
    }
}
