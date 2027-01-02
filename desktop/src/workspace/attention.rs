//! Single owner for bringing a quit, close, or update-restart question (or
//! blocking reason) to the front, falling back to OS attention when the system
//! refuses the front, and cancelling attention once answered or focused.
//!
//! Call this only in direct answer to a user-initiated quit, taskbar/window
//! close, update restart, or session end. The one background event allowed is
//! the end of a long job (`job_ended`): it gives the system's quiet sign and
//! never brings a window to the front or takes the keyboard.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use gpui::{App, Global, Window, WindowId};

#[cfg(not(test))]
use gpui::{AnyWindowHandle, Task};

/// How long to wait for the OS window server to deliver activation after we
/// ask for the front before escalating to OS attention (Dock bounce, flashing
/// taskbar button, or X11/Wayland urgency).
#[cfg(not(test))]
const ATTENTION_FALLBACK_DELAY: Duration = Duration::from_millis(250);

/// A job shorter than this ends without a sign.
const LONG_JOB: Duration = Duration::from_secs(30);

/// Which operation owns an attention entry so each operation cancels only its
/// own entries without clearing an unrelated window's question.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Reason {
    Close,
    Quit,
    UpdateRestart,
}

impl Reason {
    pub(crate) fn from_scope(scope: crate::workspace::close::Scope) -> Self {
        match scope {
            crate::workspace::close::Scope::Tab | crate::workspace::close::Scope::Window => {
                Self::Close
            }
            crate::workspace::close::Scope::Quit => Self::Quit,
            crate::workspace::close::Scope::UpdateRestart => Self::UpdateRestart,
        }
    }
}

#[cfg(all(not(test), windows))]
type NativeTarget = gpui_platform_windows::AttentionTarget;
#[cfg(all(not(test), target_os = "linux"))]
type NativeTarget = gpui_platform_linux::AttentionTarget;

struct Pending {
    generation: u64,
    requested: bool,
    #[cfg(all(not(test), any(windows, target_os = "linux")))]
    target: Option<NativeTarget>,
    #[cfg(not(test))]
    _fallback: Option<Task<()>>,
    #[cfg(test)]
    fallback_pending: bool,
}

#[derive(Default)]
struct Owner {
    next_generation: u64,
    entries: HashMap<(WindowId, Reason), Pending>,
    windowless: HashSet<Reason>,
    #[cfg(test)]
    recorder: Option<TestRecorder>,
}

impl Global for Owner {}

impl Owner {
    fn next_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        if self.next_generation == 0 {
            self.next_generation = 1;
        }
        self.next_generation
    }

    #[cfg(any(test, target_os = "macos"))]
    fn any_attention_requested(&self) -> bool {
        !self.windowless.is_empty() || self.entries.values().any(|pending| pending.requested)
    }

    fn has_window(&self, window_id: WindowId) -> bool {
        self.entries.keys().any(|&(id, _)| id == window_id)
    }
}

fn ensure(cx: &mut App) -> &mut Owner {
    if !cx.has_global::<Owner>() {
        cx.set_global(Owner::default());
    }
    cx.global_mut::<Owner>()
}

/// Brings `window` and the application to the front for a waiting quit, close,
/// or update-restart question/reason. If the system refuses the front, asks for
/// persistent OS attention until the question is answered or the window truly
/// reaches the foreground.
pub(crate) fn present(window: &mut Window, reason: Reason, cx: &mut App) {
    let handle = window.window_handle();
    let window_id = handle.window_id();

    #[cfg(test)]
    {
        let (refuse, defer_fallback) = {
            let owner = ensure(cx);
            if let Some(recorder) = &mut owner.recorder {
                recorder.events.push(Event::ActivateApp);
                recorder.events.push(Event::ActivateWindow(window_id));
                (recorder.refuses_front, recorder.defer_fallback)
            } else {
                (false, false)
            }
        };
        if is_front_window(window, cx) {
            cancel_for(window_id, reason, cx);
            return;
        }
        let owner = ensure(cx);
        let generation = owner.next_generation();
        let was_requested = owner
            .entries
            .get(&(window_id, reason))
            .is_some_and(|pending| pending.requested);
        owner.entries.insert(
            (window_id, reason),
            Pending {
                generation,
                requested: was_requested,
                fallback_pending: true,
            },
        );
        if refuse {
            if !defer_fallback {
                request_attention_for_window(window, reason, generation, cx);
            }
            return;
        }
        cx.activate(true);
        window.activate_window();
    }

    #[cfg(not(test))]
    {
        if is_front_window(window, cx) {
            cancel_for(window_id, reason, cx);
            return;
        }
        #[cfg(any(windows, target_os = "linux"))]
        let target = native_target(window);
        let owner = ensure(cx);
        let generation = owner.next_generation();
        let previous = owner.entries.insert(
            (window_id, reason),
            Pending {
                generation,
                requested: false,
                #[cfg(any(windows, target_os = "linux"))]
                target,
                _fallback: None,
            },
        );
        if let Some(previous) = previous {
            if previous.requested
                && let Some(entry) = owner.entries.get_mut(&(window_id, reason))
            {
                entry.requested = true;
            }
            #[cfg(target_os = "linux")]
            if let Some(prev_target) = previous.target {
                gpui_platform_linux::cancel_attention_generation(prev_target, previous.generation);
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(target) = target {
            gpui_platform_linux::arm_attention(target, generation);
            gpui_platform_linux::with_attention_generation(target, generation, || {
                present_native_window(window, cx);
            });
        } else {
            present_native_window(window, cx);
        }
        #[cfg(not(target_os = "linux"))]
        present_native_window(window, cx);

        let still_current = ensure(cx)
            .entries
            .get(&(window_id, reason))
            .is_some_and(|pending| pending.generation == generation);
        if !still_current {
            return;
        }
        let fallback = cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(ATTENTION_FALLBACK_DELAY)
                .await;
            cx.update(|cx| check_fallback(handle, reason, generation, cx));
        });
        if let Some(pending) = ensure(cx).entries.get_mut(&(window_id, reason))
            && pending.generation == generation
        {
            pending._fallback = Some(fallback);
        }
    }
}

/// Gives one quiet sign that a job the reader asked for at `asked` is over, if it took long and
/// another program is in front. The system ends the sign when the reader comes back.
pub(crate) fn job_ended(asked: Instant, cx: &mut App) {
    #[cfg(test)]
    let threshold = cx
        .try_global::<Owner>()
        .and_then(|owner| owner.recorder.as_ref())
        .and_then(|recorder| recorder.long_job)
        .unwrap_or(LONG_JOB);
    #[cfg(not(test))]
    let threshold = LONG_JOB;
    if asked.elapsed() < threshold {
        return;
    }
    // Defer until any active window update releases its borrow so checking and
    // signalling windows work equally from `update` and `update_in` callbacks.
    cx.defer(move |cx| {
        if !app_in_front(cx)
            && let Some(front) = super::session::front(cx)
        {
            let _ = front.update(cx, |_, window, cx| quiet_sign(window, cx));
        }
    });
}

fn quiet_sign(window: &Window, cx: &mut App) {
    #[cfg(test)]
    if let Some(recorder) = &mut ensure(cx).recorder {
        let id = window.window_handle().window_id();
        recorder.events.push(Event::RequestAttention(Some(id)));
    }
    #[cfg(all(not(test), windows))]
    if let Some(target) = native_target(window) {
        cx.spawn(async move |_| gpui_platform_windows::flash_briefly(target))
            .detach();
    }
    #[cfg(all(not(test), not(windows)))]
    {
        let _ = cx;
        // Wayland has no such hint. Some compositors answer an activation request by raising the window.
        #[cfg(target_os = "linux")]
        if !matches!(native_target(window), Some(NativeTarget::X11(_))) {
            return;
        }
        window.request_attention();
    }
}

/// Requests persistent OS attention when no workspace window exists to bring to
/// the front (for example, a macOS Quit waiting on a background extraction after
/// all windows were closed).
pub(crate) fn present_windowless(reason: Reason, cx: &mut App) {
    let owner = ensure(cx);
    let _ = owner.next_generation();
    owner.windowless.insert(reason);
    #[cfg(test)]
    if let Some(recorder) = &mut owner.recorder {
        recorder.events.push(Event::RequestAttention(None));
    }
    #[cfg(all(not(test), target_os = "macos"))]
    gpui_platform_macos::request_critical_attention();
}

/// Clears any pending fallback or active attention once `window` genuinely
/// reaches the system foreground, leaving other waiting windows untouched.
/// Local activation without foreground (for example Windows `WM_ACTIVATE` while
/// another app holds foreground) is ignored so the fallback/flash stays intact.
pub(crate) fn window_activated(window: &Window, cx: &mut App) {
    if !cx.has_global::<Owner>() || !is_front_window(window, cx) {
        return;
    }
    let window_id = window.window_handle().window_id();
    if clear_window(window_id, cx) {
        return;
    }
    let owner = cx.global_mut::<Owner>();
    if !owner.windowless.is_empty() {
        owner.windowless.clear();
        cancel_shared_attention_if_idle(cx);
    }
}

/// Clears every attention entry belonging to `window_id` when that window
/// closes, leaving other windows untouched.
pub(crate) fn window_closed(window_id: WindowId, cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let _ = clear_window(window_id, cx);
}

/// Cancels any pending fallback and any active OS attention for `(window_id, reason)`
/// only, leaving other reasons and other windows untouched.
pub(crate) fn cancel_for(window_id: WindowId, reason: Reason, cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let Some(entry) = cx
        .global_mut::<Owner>()
        .entries
        .remove(&(window_id, reason))
    else {
        return;
    };
    let window_still_tracked = cx.global::<Owner>().has_window(window_id);
    #[cfg(all(not(test), target_os = "linux"))]
    if let Some(target) = entry.target {
        gpui_platform_linux::cancel_attention_generation(target, entry.generation);
    }
    if !window_still_tracked {
        #[cfg(test)]
        if let Some(recorder) = &mut cx.global_mut::<Owner>().recorder {
            recorder.cancelled_windows.push(window_id);
        }
        #[cfg(all(not(test), windows))]
        if let Some(target) = entry.target {
            gpui_platform_windows::cancel_attention_for(target);
        }
        #[cfg(all(not(test), target_os = "linux"))]
        if let Some(target) = entry.target {
            gpui_platform_linux::cancel_attention_for(target);
        }
    }
    if entry.requested {
        cancel_shared_attention_if_idle(cx);
    }
}

/// Cancels every pending fallback and active OS attention belonging to `reason`
/// only, leaving entries for other reasons untouched.
pub(crate) fn cancel_reason(reason: Reason, cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let matching_windows: Vec<WindowId> = cx
        .global::<Owner>()
        .entries
        .keys()
        .filter_map(|&(window_id, entry_reason)| (entry_reason == reason).then_some(window_id))
        .collect();
    for window_id in matching_windows {
        cancel_for(window_id, reason, cx);
    }
    let removed_windowless = cx.global_mut::<Owner>().windowless.remove(&reason);
    if removed_windowless {
        cancel_shared_attention_if_idle(cx);
    }
}

fn clear_window(window_id: WindowId, cx: &mut App) -> bool {
    let keys: Vec<(WindowId, Reason)> = cx
        .global::<Owner>()
        .entries
        .keys()
        .copied()
        .filter(|&(id, _)| id == window_id)
        .collect();
    if keys.is_empty() {
        return false;
    }
    let mut had_requested = false;
    #[cfg(all(not(test), any(windows, target_os = "linux")))]
    let mut target = None;
    {
        let owner = cx.global_mut::<Owner>();
        for key in keys {
            if let Some(entry) = owner.entries.remove(&key) {
                had_requested |= entry.requested;
                #[cfg(all(not(test), any(windows, target_os = "linux")))]
                if target.is_none() {
                    target = entry.target;
                }
            }
        }
    }
    #[cfg(test)]
    if let Some(recorder) = &mut cx.global_mut::<Owner>().recorder {
        recorder.cancelled_windows.push(window_id);
    }
    #[cfg(all(not(test), windows))]
    if let Some(target) = target {
        gpui_platform_windows::cancel_attention_for(target);
    }
    #[cfg(all(not(test), target_os = "linux"))]
    if let Some(target) = target {
        gpui_platform_linux::cancel_attention_for(target);
    }
    if had_requested {
        cancel_shared_attention_if_idle(cx);
    }
    true
}

fn cancel_shared_attention_if_idle(cx: &mut App) {
    #[cfg(any(test, target_os = "macos"))]
    {
        let owner = ensure(cx);
        if owner.any_attention_requested() {
            return;
        }
        #[cfg(test)]
        if let Some(recorder) = &mut owner.recorder {
            recorder.events.push(Event::CancelAttention);
        }
        #[cfg(all(not(test), target_os = "macos"))]
        gpui_platform_macos::cancel_attention();
    }
    #[cfg(not(any(test, target_os = "macos")))]
    {
        let _ = cx;
    }
}

#[cfg(all(not(test), any(windows, target_os = "linux")))]
fn native_target(window: &Window) -> Option<NativeTarget> {
    #[cfg(windows)]
    {
        gpui_platform_windows::attention_target(window)
    }
    #[cfg(target_os = "linux")]
    {
        gpui_platform_linux::attention_target(window)
    }
}

/// Whether `window` itself has the keys in front of everything else.
pub(super) fn is_front_window(window: &Window, cx: &App) -> bool {
    #[cfg(test)]
    {
        let window_id = window.window_handle().window_id();
        let blocked_foreground = cx
            .try_global::<Owner>()
            .and_then(|owner| owner.recorder.as_ref())
            .is_some_and(|recorder| recorder.not_foreground.contains(&window_id));
        window.is_window_active() && !blocked_foreground
    }
    #[cfg(all(not(test), target_os = "macos"))]
    {
        let _ = cx;
        gpui_platform_macos::is_window_in_front(window)
    }
    #[cfg(all(not(test), windows))]
    {
        let _ = cx;
        gpui_platform_windows::is_window_in_front(window)
    }
    #[cfg(all(not(test), not(any(target_os = "macos", windows))))]
    {
        let _ = cx;
        window.is_window_active()
    }
}

/// Whether the reader works in this app, whichever of its windows has the keys. On the Mac
/// another app can hold them meanwhile, as a screenshot tool does. Call it outside of an update
/// of a window.
pub(super) fn app_in_front(cx: &mut App) -> bool {
    cx.windows().into_iter().any(|handle| {
        let front = handle.update(cx, |_, window, cx| {
            #[cfg(all(not(test), target_os = "macos"))]
            {
                let _ = cx;
                gpui_platform_macos::is_window_in_front_app(window)
            }
            #[cfg(not(all(not(test), target_os = "macos")))]
            is_front_window(window, cx)
        });
        front.unwrap_or(false)
    })
}

/// After an update restart on macOS the windows lie among those of other apps as before it. Which
/// app is in front was decided when this one was started, and by the reader since then. Windows
/// shows an app that starts behind another one directly below it, and on Linux the desktop decides.
pub(super) fn put_back(cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        // They were opened in the order of their last use. The messages of the system about which
        // one is active may still be under way, so the live order is not reliable yet.
        let mut windows = Vec::new();
        for handle in super::session::workspaces(cx) {
            let below = handle.update(cx, |workspace, _, _| workspace.below.take());
            windows.extend(below.ok().flatten().map(|below| (below, handle)));
        }
        // The reader came here during the restart: nothing may go behind another app again.
        if windows.last().is_some_and(|(below, _)| *below != 0)
            && !gpui_platform_macos::restore_in_background()
        {
            return;
        }
        for (below, handle) in windows {
            let _ = handle.update(cx, |_, window, _| {
                gpui_platform_macos::place_window(window, below)
            });
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = cx;
}

#[cfg(not(test))]
fn present_native_window(window: &mut Window, cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        if !gpui_platform_macos::present_window(window) {
            cx.activate(true);
            window.activate_window();
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = cx;
        window.activate_window();
    }
}

#[cfg(not(test))]
fn check_fallback(handle: AnyWindowHandle, reason: Reason, generation: u64, cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let window_id = handle.window_id();
    let Some(pending) = cx
        .global_mut::<Owner>()
        .entries
        .get_mut(&(window_id, reason))
    else {
        return;
    };
    if pending.generation != generation {
        return;
    }
    pending._fallback = None;
    let still_inactive = handle
        .update(cx, |_, window, cx| {
            if is_front_window(window, cx) {
                false
            } else {
                request_attention_for_window(window, reason, generation, cx);
                true
            }
        })
        .unwrap_or(false);
    if !still_inactive {
        let _ = clear_window(window_id, cx);
    }
}

fn request_attention_for_window(window: &Window, reason: Reason, generation: u64, cx: &mut App) {
    let window_id = window.window_handle().window_id();
    #[cfg(all(not(test), target_os = "linux"))]
    let target = {
        let owner = ensure(cx);
        let Some(pending) = owner.entries.get_mut(&(window_id, reason)) else {
            return;
        };
        if pending.generation != generation {
            return;
        }
        pending.requested = true;
        pending.target
    };
    #[cfg(not(all(not(test), target_os = "linux")))]
    {
        let owner = ensure(cx);
        let Some(pending) = owner.entries.get_mut(&(window_id, reason)) else {
            return;
        };
        if pending.generation != generation {
            return;
        }
        pending.requested = true;
        #[cfg(test)]
        {
            pending.fallback_pending = false;
            if let Some(recorder) = &mut owner.recorder {
                recorder
                    .events
                    .push(Event::RequestAttention(Some(window_id)));
            }
        }
    }
    #[cfg(all(not(test), target_os = "macos"))]
    {
        let _ = window;
        gpui_platform_macos::request_critical_attention();
    }
    #[cfg(all(not(test), target_os = "linux"))]
    if let Some(target) = target {
        gpui_platform_linux::with_attention_generation(target, generation, || {
            window.request_attention();
        });
    } else {
        window.request_attention();
    }
    #[cfg(all(not(test), not(any(target_os = "macos", target_os = "linux"))))]
    {
        window.request_attention();
    }
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    ActivateApp,
    ActivateWindow(WindowId),
    RequestAttention(Option<WindowId>),
    CancelAttention,
}

#[cfg(test)]
#[derive(Default)]
struct TestRecorder {
    refuses_front: bool,
    defer_fallback: bool,
    long_job: Option<Duration>,
    not_foreground: HashSet<WindowId>,
    events: Vec<Event>,
    cancelled_windows: Vec<WindowId>,
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// Starts recording activation and attention events on the test platform.
    pub(crate) fn record(cx: &mut App) {
        let owner = ensure(cx);
        owner.recorder = Some(TestRecorder::default());
    }

    /// Overrides the minimum duration for `job_ended` in caller tests.
    pub(crate) fn set_long_job(threshold: Duration, cx: &mut App) {
        let owner = ensure(cx);
        let recorder = owner.recorder.get_or_insert_with(TestRecorder::default);
        recorder.long_job = Some(threshold);
    }

    /// Simulates a system that refuses front activation (macOS cooperative
    /// activation, Windows foreground lock, or Wayland).
    pub(crate) fn set_refuse_front(refuse: bool, cx: &mut App) {
        let owner = ensure(cx);
        let recorder = owner.recorder.get_or_insert_with(TestRecorder::default);
        recorder.refuses_front = refuse;
    }

    /// Simulates Windows local activation (`window.is_window_active() == true`)
    /// without true system foreground (`GetForegroundWindow() != hwnd`).
    pub(crate) fn set_not_foreground(window_id: WindowId, not_foreground: bool, cx: &mut App) {
        let owner = ensure(cx);
        let recorder = owner.recorder.get_or_insert_with(TestRecorder::default);
        if not_foreground {
            recorder.not_foreground.insert(window_id);
        } else {
            recorder.not_foreground.remove(&window_id);
        }
    }

    /// Holds attention fallback requests pending instead of firing immediately
    /// inside `present`, simulating the 250ms timer window deterministically.
    pub(crate) fn set_defer_fallback(defer: bool, cx: &mut App) {
        let owner = ensure(cx);
        let recorder = owner.recorder.get_or_insert_with(TestRecorder::default);
        recorder.defer_fallback = defer;
    }

    /// Returns the currently armed generation for `window_id`, if any.
    pub(crate) fn generation_for(window_id: WindowId, cx: &App) -> Option<u64> {
        cx.try_global::<Owner>().and_then(|owner| {
            owner
                .entries
                .iter()
                .find(|((id, _), _)| *id == window_id)
                .map(|(_, pending)| pending.generation)
        })
    }

    /// Whether `window_id` still has an unfired fallback waiting.
    pub(crate) fn has_pending_fallback(window_id: WindowId, cx: &App) -> bool {
        cx.try_global::<Owner>().is_some_and(|owner| {
            owner
                .entries
                .iter()
                .any(|(&(id, _), pending)| id == window_id && pending.fallback_pending)
        })
    }

    /// Fires a deferred fallback for `window` if `generation` is still live.
    pub(crate) fn fire_fallback(window: &Window, generation: u64, cx: &mut App) {
        let window_id = window.window_handle().window_id();
        let reason = cx.try_global::<Owner>().and_then(|owner| {
            owner.entries.iter().find_map(|(&(id, reason), pending)| {
                (id == window_id && pending.generation == generation && pending.fallback_pending)
                    .then_some(reason)
            })
        });
        let Some(reason) = reason else {
            return;
        };
        if is_front_window(window, cx) {
            let _ = clear_window(window_id, cx);
            return;
        }
        request_attention_for_window(window, reason, generation, cx);
    }

    pub(crate) fn events(cx: &App) -> Vec<Event> {
        cx.try_global::<Owner>()
            .and_then(|owner| owner.recorder.as_ref())
            .map(|recorder| recorder.events.clone())
            .unwrap_or_default()
    }

    pub(crate) fn take_events(cx: &mut App) -> Vec<Event> {
        if !cx.has_global::<Owner>() {
            return Vec::new();
        }
        cx.global_mut::<Owner>()
            .recorder
            .as_mut()
            .map(|recorder| std::mem::take(&mut recorder.events))
            .unwrap_or_default()
    }

    pub(crate) fn take_cancelled_windows(cx: &mut App) -> Vec<WindowId> {
        if !cx.has_global::<Owner>() {
            return Vec::new();
        }
        cx.global_mut::<Owner>()
            .recorder
            .as_mut()
            .map(|recorder| std::mem::take(&mut recorder.cancelled_windows))
            .unwrap_or_default()
    }

    pub(crate) fn attention_active(cx: &App) -> bool {
        cx.try_global::<Owner>()
            .is_some_and(Owner::any_attention_requested)
    }

    pub(crate) fn attention_active_for(window_id: WindowId, cx: &App) -> bool {
        cx.try_global::<Owner>().is_some_and(|owner| {
            owner
                .entries
                .iter()
                .any(|(&(id, _), pending)| id == window_id && pending.requested)
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod wayland_token_tests {
    use gpui_platform_linux::{
        AttentionTarget, accepts_wayland_token, arm_attention, cancel_attention,
        cancel_attention_for, cancel_attention_generation, wayland_token_generation,
        with_attention_generation,
    };

    #[test]
    fn late_wayland_activation_token_is_dropped_while_ordinary_activation_outlives_cancel() {
        let surface_a = AttentionTarget::Wayland(0x1001);
        let surface_b = AttentionTarget::Wayland(0x2002);
        cancel_attention();

        // Arm questions on A and B.
        arm_attention(surface_a, 11);
        arm_attention(surface_b, 12);

        // Attention-scoped initial presentation (`activate`) and 250ms fallback
        // (`request_attention`) capture that question's generation.
        let initial_a =
            with_attention_generation(surface_a, 11, || wayland_token_generation(surface_a));
        let fallback_a =
            with_attention_generation(surface_a, 11, || wayland_token_generation(surface_a));
        let initial_b =
            with_attention_generation(surface_b, 12, || wayland_token_generation(surface_b));
        assert_eq!(initial_a, Some(11));
        assert_eq!(fallback_a, Some(11));
        assert_eq!(initial_b, Some(12));

        // Ordinary activation (opening a file into window A while a close
        // question is armed) stays untagged (`None`).
        let ordinary_a = wayland_token_generation(surface_a);
        assert_eq!(ordinary_a, None);
        assert!(accepts_wayland_token(surface_a, initial_a));
        assert!(accepts_wayland_token(surface_a, ordinary_a));

        // Cancelling B drops B's late token while leaving A live.
        cancel_attention_for(surface_b);
        assert!(!accepts_wayland_token(surface_b, initial_b));
        assert!(accepts_wayland_token(surface_a, initial_a));
        assert!(accepts_wayland_token(surface_a, fallback_a));

        // Cancelling A's question drops A's late attention tokens, while the
        // ordinary activation token still activates when `Done` arrives later.
        cancel_attention_generation(surface_a, 11);
        assert!(!accepts_wayland_token(surface_a, initial_a));
        assert!(!accepts_wayland_token(surface_a, fallback_a));
        assert!(accepts_wayland_token(surface_a, ordinary_a));

        // Re-presenting A supersedes generation 13 with generation 14.
        arm_attention(surface_a, 13);
        let gen13 =
            with_attention_generation(surface_a, 13, || wayland_token_generation(surface_a));
        cancel_attention_generation(surface_a, 13);
        arm_attention(surface_a, 14);
        let gen14 =
            with_attention_generation(surface_a, 14, || wayland_token_generation(surface_a));
        assert!(!accepts_wayland_token(surface_a, gen13));
        assert!(accepts_wayland_token(surface_a, gen14));

        // Global cancel clears armed generations without affecting ordinary tokens.
        cancel_attention();
        assert!(!accepts_wayland_token(surface_a, gen14));
        assert!(accepts_wayland_token(surface_a, ordinary_a));
    }
}
