//! One owner for default-app status, setting EVB Viewer Next as default for PDF and DjVu,
//! the non-intrusive offer toast policy, unregistering stale app copies (on macOS) and
//! removing the Explorer command that an older version left in this account (on Windows).
//!
//! All OS probes and registration calls run off the UI thread, never block the first window,
//! and never panic. Failures are logged to the application log and shown to the user in words.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
mod transfer;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

use crate::{
    shell::settings::{DefaultFileTypes, DefaultViewerPromptState, PreferenceEdit, Settings},
    version::Identity,
    workspace::session,
};
use gpui::{App, Global};
use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use transfer::TransferOutcome;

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

fn status_from_types(types: Option<DefaultFileTypes>) -> Status {
    match types {
        Some(t) if t.pdf && t.djvu && (!cfg!(target_os = "linux") || t.djvu_multipage) => {
            Status::Default
        }
        Some(_) => Status::NotDefault,
        None => Status::Unknown,
    }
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
    pub transfer_offer: DefaultFileTypes,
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
            || !ctx.has_rested_document
            || ctx.has_other_notice_or_dialog
        {
            return false;
        }
        if self.transfer_offer.any() {
            return ctx.status != Status::Unknown;
        }
        if ctx.status != Status::NotDefault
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

pub struct DefaultApp {
    interactive: bool,
    status: Status,
    checking: bool,
    pending_recheck: bool,
    setting: bool,
    requested_make_default_this_session: bool,
    offered_this_session: bool,
    transfer_checked: bool,
    #[cfg(test)]
    pinned_for_test: bool,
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
            transfer_checked: false,
            #[cfg(test)]
            pinned_for_test: false,
            #[cfg(test)]
            refresh_requests_for_test: 0,
        }
    }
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
            transfer_offer: settings.active.default_app_transfer.next_transfer_offer,
        },
        settings.can_persist(),
    )
}

pub(crate) fn transfer_offer_message_key(due: DefaultFileTypes) -> &'static str {
    transfer::transfer_offer_message_key(due)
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
    {
        let _ = std::thread::Builder::new()
            .name("evb-old-combine".into())
            .spawn(windows::remove_old_combine_command);
        if Identity::THIS_BUILD == Identity::Store {
            spawn_store_removed_next_check(cx);
        }
    }
}

/// Runs the one-time per-type default-app transfer from EVB Viewer Next after the join.
pub fn transfer_from_next_if_joined(profile: PathBuf, next_ready_this_start: bool, cx: &mut App) {
    if !next_ready_this_start
        || !cx
            .try_global::<DefaultApp>()
            .is_some_and(|s| s.interactive && !s.transfer_checked)
    {
        return;
    }
    cx.global_mut::<DefaultApp>().transfer_checked = true;
    let Some(t) = cx
        .try_global::<Settings>()
        .filter(|s| s.can_persist())
        .map(|s| s.active.default_app_transfer)
    else {
        return;
    };
    if !platform::ALL_TYPES.subtract(t.next_transfer_settled).any() {
        return;
    }
    let next_profile = profile
        .parent()
        .map(|p| p.join(Identity::Next.product_name()));
    spawn_transfer_task(
        "evb-default-app-transfer",
        move || {
            let has_receipt = next_profile.as_deref().is_some_and(|next| {
                transfer::has_placed_next_receipt(&profile, next, next_ready_this_start)
            });
            let next_exists = next_profile
                .as_deref()
                .is_some_and(|next| next.symlink_metadata().is_ok());
            platform::transfer_from_next(
                has_receipt,
                next_exists,
                t.next_transfer_settled,
                t.next_observed_default_types,
            )
        },
        cx,
    );
}

#[cfg(windows)]
fn spawn_store_removed_next_check(cx: &mut App) {
    let Some(settled) = cx
        .try_global::<Settings>()
        .filter(|s| s.can_persist())
        .map(|s| s.active.default_app_transfer.next_transfer_settled)
    else {
        return;
    };
    if !windows::ALL_TYPES.subtract(settled).any() {
        return;
    }
    spawn_transfer_task(
        "evb-store-default-transfer",
        move || windows::store_removed_next_transfer(settled),
        cx,
    );
}

fn spawn_transfer_task(
    name: &'static str,
    work: impl FnOnce() -> TransferOutcome + Send + 'static,
    cx: &mut App,
) {
    let (tx, rx) = futures::channel::oneshot::channel();
    if let Err(error) = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                .unwrap_or_else(|_| {
                    crate::app_log::error(&format!("{name} panicked"));
                    TransferOutcome::default()
                });
            let _ = tx.send(outcome);
        })
    {
        crate::app_log::warn(&format!("cannot spawn {name}: {error}"));
        return;
    }
    cx.spawn(async move |cx| {
        if let Ok(outcome) = rx.await {
            cx.update(|cx| apply_transfer_outcome(outcome, cx));
        }
    })
    .detach();
}

fn apply_transfer_outcome(outcome: TransferOutcome, cx: &mut App) {
    let mut updated_offer = false;
    if let Some(settings) = cx.try_global::<Settings>()
        && settings.can_persist()
    {
        let mut t = settings.active.default_app_transfer;
        let settled = t.next_transfer_settled.union(outcome.settled);
        let offer = t.next_transfer_offer.union(outcome.offer);
        if settled != t.next_transfer_settled || offer != t.next_transfer_offer {
            updated_offer = offer.any();
            t.next_transfer_settled = settled;
            t.next_transfer_offer = offer;
            Settings::set_preference(PreferenceEdit::DefaultAppTransfer(t), cx);
        }
    }
    if outcome.changed {
        refresh_status(cx);
    } else if updated_offer {
        maybe_show_offer(cx);
    }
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
            let result = std::panic::catch_unwind(platform_status_types).unwrap_or_else(|_| {
                crate::app_log::error("default-app status check panicked");
                None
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
        let observed = rx.await.ok().flatten();
        let new_status = status_from_types(observed);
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
            if let Some(types) = observed
                && let Some(settings) = cx.try_global::<Settings>()
                && settings.can_persist()
            {
                let mut transfer = settings.active.default_app_transfer;
                if Identity::THIS_BUILD == Identity::Next {
                    if transfer.observed_default_types != types {
                        transfer.observed_default_types = types;
                        Settings::set_preference(PreferenceEdit::DefaultAppTransfer(transfer), cx);
                    }
                } else if transfer.next_transfer_offer.any() {
                    let remaining = transfer.next_transfer_offer.subtract(types);
                    if remaining != transfer.next_transfer_offer {
                        transfer.next_transfer_offer = remaining;
                        Settings::set_preference(PreferenceEdit::DefaultAppTransfer(transfer), cx);
                        if !remaining.any() {
                            session::remove_default_app_offer(cx);
                        }
                    }
                }
            }
            let has_transfer_offer = cx
                .try_global::<Settings>()
                .is_some_and(|s| s.active.default_app_transfer.next_transfer_offer.any());
            if new_status == Status::Default && !has_transfer_offer {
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
    maybe_show_offer(cx);
}

/// Evaluates the offer policy and pushes the offer toast on the front window when eligible.
pub fn maybe_show_offer(cx: &mut App) {
    let Some((interactive, current_status, offered_this_session)) = cx
        .try_global::<DefaultApp>()
        .map(|s| (s.interactive, s.status, s.offered_this_session))
    else {
        return;
    };
    if !interactive || offered_this_session {
        return;
    }
    let (policy, writable) = policy_from_settings(cx);
    let transfer_offer = policy.transfer_offer.any().then_some(policy.transfer_offer);
    if transfer_offer.is_none() && current_status != Status::NotDefault {
        return;
    }
    let Some((target, has_rested_document, has_other_notice_or_dialog)) =
        session::default_app_offer_target(cx)
    else {
        return;
    };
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
        workspace.show_default_app_offer(transfer_offer, cx);
    });
}

pub fn answer_transfer_offer(accept: bool, due: DefaultFileTypes, cx: &mut App) {
    if let Some(settings) = cx.try_global::<Settings>()
        && settings.can_persist()
        && settings
            .active
            .default_app_transfer
            .next_transfer_offer
            .any()
    {
        let mut t = settings.active.default_app_transfer;
        t.next_transfer_offer = DefaultFileTypes::default();
        Settings::set_preference(PreferenceEdit::DefaultAppTransfer(t), cx);
    }
    if accept {
        request_make_default_with(move || platform::set_default_for_transfer(due), cx);
    }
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
    request_make_default_with(platform_make_default, cx);
}

fn request_make_default_with(
    action: impl FnOnce() -> Result<MakeDefaultOutcome, String> + Send + 'static,
    cx: &mut App,
) {
    if !cx.has_global::<DefaultApp>() {
        return;
    }
    let state = cx.global_mut::<DefaultApp>();
    if state.setting {
        return;
    }
    state.setting = true;
    state.requested_make_default_this_session = true;
    session::remove_default_app_offer(cx);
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
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(action))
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

fn platform_status_types() -> Option<DefaultFileTypes> {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    {
        platform::status()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        None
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
            transfer_offer: DefaultFileTypes::default(),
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
                transfer_offer: DefaultFileTypes::default(),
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
            transfer_offer: DefaultFileTypes::default(),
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
}
