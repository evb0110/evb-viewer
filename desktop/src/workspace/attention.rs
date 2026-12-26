//! Single owner for bringing a quit, close, or update-restart question (or
//! blocking reason) to the front, falling back to OS attention when the system
//! refuses the front, and cancelling attention once answered or focused.
//!
//! Call this only in direct answer to a user-initiated quit, taskbar/window
//! close, update restart, or session end. Unsolicited background events must
//! never call it.

use std::collections::HashMap;

use gpui::{App, Global, Window, WindowId};

#[cfg(not(test))]
use gpui::{AnyWindowHandle, Task};
#[cfg(not(test))]
use std::time::Duration;

/// How long to wait for the OS window server to deliver activation after we
/// ask for the front before escalating to OS attention (Dock bounce, flashing
/// taskbar button, or X11/Wayland urgency).
#[cfg(not(test))]
const ATTENTION_FALLBACK_DELAY: Duration = Duration::from_millis(250);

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
    windows: HashMap<WindowId, Pending>,
    windowless: bool,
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

    fn any_attention_requested(&self) -> bool {
        self.windowless || self.windows.values().any(|pending| pending.requested)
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
/// persistent OS attention until the question is answered or the window activates.
pub(crate) fn present(window: &mut Window, cx: &mut App) {
    let handle = window.window_handle();
    let window_id = handle.window_id();

    #[cfg(test)]
    {
        let owner = ensure(cx);
        let (refuse, defer_fallback) = if let Some(recorder) = &mut owner.recorder {
            recorder.events.push(Event::ActivateApp);
            recorder.events.push(Event::ActivateWindow(window_id));
            (recorder.refuses_front, recorder.defer_fallback)
        } else {
            (false, false)
        };
        if window.is_window_active() {
            cancel_for(window_id, cx);
            return;
        }
        let generation = owner.next_generation();
        let was_requested = owner
            .windows
            .get(&window_id)
            .is_some_and(|pending| pending.requested);
        owner.windows.insert(
            window_id,
            Pending {
                generation,
                requested: was_requested,
                fallback_pending: true,
            },
        );
        if refuse {
            if !defer_fallback {
                request_attention_for_window(window, generation, cx);
            }
            return;
        }
        cx.activate(true);
        window.activate_window();
    }

    #[cfg(not(test))]
    {
        if is_front_window(window) {
            cancel_for(window_id, cx);
            return;
        }
        #[cfg(any(windows, target_os = "linux"))]
        let target = native_target(window);
        let owner = ensure(cx);
        let generation = owner.next_generation();
        let was_requested = owner
            .windows
            .get(&window_id)
            .is_some_and(|pending| pending.requested);
        owner.windows.insert(
            window_id,
            Pending {
                generation,
                requested: was_requested,
                #[cfg(any(windows, target_os = "linux"))]
                target,
                _fallback: None,
            },
        );
        #[cfg(target_os = "linux")]
        if let Some(target) = target {
            gpui_platform_linux::arm_attention(target, generation);
        }
        present_native_window(window, cx);
        let still_current = ensure(cx)
            .windows
            .get(&window_id)
            .is_some_and(|pending| pending.generation == generation);
        if !still_current {
            return;
        }
        let fallback = cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(ATTENTION_FALLBACK_DELAY)
                .await;
            cx.update(|cx| check_fallback(handle, generation, cx));
        });
        if let Some(pending) = ensure(cx).windows.get_mut(&window_id)
            && pending.generation == generation
        {
            pending._fallback = Some(fallback);
        }
    }
}

/// Requests persistent OS attention when no workspace window exists to bring to
/// the front (for example, a macOS Quit waiting on a background extraction after
/// all windows were closed).
pub(crate) fn present_windowless(cx: &mut App) {
    let owner = ensure(cx);
    let _ = owner.next_generation();
    owner.windowless = true;
    #[cfg(test)]
    if let Some(recorder) = &mut owner.recorder {
        recorder.events.push(Event::RequestAttention(None));
    }
    #[cfg(all(not(test), target_os = "macos"))]
    gpui_platform_macos::request_critical_attention();
}

/// Clears any pending fallback or active attention once the window holding the
/// question becomes active, leaving other waiting windows untouched.
pub(crate) fn window_activated(window_id: WindowId, cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    if cancel_window_entry(window_id, cx) {
        return;
    }
    let owner = cx.global_mut::<Owner>();
    if std::mem::take(&mut owner.windowless) {
        cancel_shared_attention_if_idle(cx);
    }
}

/// Cancels every pending fallback and every active OS attention request across
/// all windows.
pub(crate) fn cancel(cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let owner = cx.global_mut::<Owner>();
    let had_any = !owner.windows.is_empty();
    let had_requested = owner.any_attention_requested();
    #[cfg(test)]
    let cancelled: Vec<WindowId> = owner.windows.keys().copied().collect();
    owner.windows.clear();
    owner.windowless = false;
    if !had_any && !had_requested {
        return;
    }
    #[cfg(test)]
    if let Some(recorder) = &mut owner.recorder {
        recorder.cancelled_windows.extend(cancelled);
        if had_requested {
            recorder.events.push(Event::CancelAttention);
        }
    }
    #[cfg(all(not(test), target_os = "macos"))]
    if had_requested {
        gpui_platform_macos::cancel_attention();
    }
    #[cfg(all(not(test), windows))]
    gpui_platform_windows::cancel_attention();
    #[cfg(all(not(test), target_os = "linux"))]
    gpui_platform_linux::cancel_attention();
}

/// Cancels any pending fallback and any active OS attention for `window_id`
/// only, leaving other waiting windows untouched.
pub(crate) fn cancel_for(window_id: WindowId, cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let _ = cancel_window_entry(window_id, cx);
}

fn cancel_window_entry(window_id: WindowId, cx: &mut App) -> bool {
    let Some(entry) = cx.global_mut::<Owner>().windows.remove(&window_id) else {
        return false;
    };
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
    if entry.requested {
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

#[cfg(not(test))]
fn is_front_window(window: &Window) -> bool {
    #[cfg(target_os = "macos")]
    {
        gpui_platform_macos::is_window_in_front(window)
    }
    #[cfg(windows)]
    {
        gpui_platform_windows::is_window_in_front(window)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        window.is_window_active()
    }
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
fn check_fallback(handle: AnyWindowHandle, generation: u64, cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let window_id = handle.window_id();
    let Some(pending) = cx.global_mut::<Owner>().windows.get_mut(&window_id) else {
        return;
    };
    if pending.generation != generation {
        return;
    }
    pending._fallback = None;
    let still_inactive = handle
        .update(cx, |_, window, cx| {
            if is_front_window(window) {
                false
            } else {
                request_attention_for_window(window, generation, cx);
                true
            }
        })
        .unwrap_or(false);
    if !still_inactive {
        window_activated(window_id, cx);
    }
}

fn request_attention_for_window(window: &Window, generation: u64, cx: &mut App) {
    let window_id = window.window_handle().window_id();
    let owner = ensure(cx);
    let Some(pending) = owner.windows.get_mut(&window_id) else {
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
    #[cfg(all(not(test), target_os = "macos"))]
    {
        let _ = window;
        gpui_platform_macos::request_critical_attention();
    }
    #[cfg(all(not(test), not(target_os = "macos")))]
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

    /// Simulates a system that refuses front activation (macOS cooperative
    /// activation, Windows foreground lock, or Wayland).
    pub(crate) fn set_refuse_front(refuse: bool, cx: &mut App) {
        let owner = ensure(cx);
        let recorder = owner.recorder.get_or_insert_with(TestRecorder::default);
        recorder.refuses_front = refuse;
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
        cx.try_global::<Owner>()
            .and_then(|owner| owner.windows.get(&window_id))
            .map(|pending| pending.generation)
    }

    /// Whether `window_id` still has an unfired fallback waiting.
    pub(crate) fn has_pending_fallback(window_id: WindowId, cx: &App) -> bool {
        cx.try_global::<Owner>()
            .and_then(|owner| owner.windows.get(&window_id))
            .is_some_and(|pending| pending.fallback_pending)
    }

    /// Fires a deferred fallback for `window` if `generation` is still live.
    pub(crate) fn fire_fallback(window: &Window, generation: u64, cx: &mut App) {
        let window_id = window.window_handle().window_id();
        let live = cx
            .try_global::<Owner>()
            .and_then(|owner| owner.windows.get(&window_id))
            .is_some_and(|pending| pending.generation == generation && pending.fallback_pending);
        if !live {
            return;
        }
        if window.is_window_active() {
            window_activated(window_id, cx);
            return;
        }
        request_attention_for_window(window, generation, cx);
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
        cx.try_global::<Owner>()
            .and_then(|owner| owner.windows.get(&window_id))
            .is_some_and(|pending| pending.requested)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod wayland_token_tests {
    use gpui_platform_linux::{
        AttentionTarget, accepts_wayland_token, arm_attention, armed_wayland_generation,
        cancel_attention, cancel_attention_for,
    };

    #[test]
    fn late_wayland_activation_token_is_dropped_for_initial_presentation_and_fallback() {
        let surface_a = AttentionTarget::Wayland(0x1001);
        let surface_b = AttentionTarget::Wayland(0x2002);
        cancel_attention();

        // Non-attention activation carries no generation and stays accepted.
        assert_eq!(armed_wayland_generation(surface_a), None);
        assert!(accepts_wayland_token(surface_a, None));

        // Both initial presentation (`activate`) and 250ms fallback
        // (`request_attention`) capture the armed generation for that window.
        arm_attention(surface_a, 11);
        arm_attention(surface_b, 12);
        let initial_a = armed_wayland_generation(surface_a);
        let fallback_a = armed_wayland_generation(surface_a);
        let initial_b = armed_wayland_generation(surface_b);
        assert_eq!(initial_a, Some(11));
        assert_eq!(fallback_a, Some(11));
        assert_eq!(initial_b, Some(12));
        assert!(accepts_wayland_token(surface_a, initial_a));
        assert!(accepts_wayland_token(surface_b, initial_b));

        // Answering or activating B drops B's late token while leaving A live.
        cancel_attention_for(surface_b);
        assert!(!accepts_wayland_token(surface_b, initial_b));
        assert!(accepts_wayland_token(surface_a, initial_a));
        assert!(accepts_wayland_token(surface_a, fallback_a));

        // Re-presenting A supersedes generation 11 with generation 13.
        arm_attention(surface_a, 13);
        let newer_a = armed_wayland_generation(surface_a);
        assert_eq!(newer_a, Some(13));
        assert!(!accepts_wayland_token(surface_a, initial_a));
        assert!(!accepts_wayland_token(surface_a, fallback_a));
        assert!(accepts_wayland_token(surface_a, newer_a));

        // Answering A drops generation 13's late token as well.
        cancel_attention_for(surface_a);
        assert!(!accepts_wayland_token(surface_a, newer_a));

        // Global cancel clears all armed surfaces.
        arm_attention(surface_a, 14);
        arm_attention(surface_b, 15);
        cancel_attention();
        assert!(!accepts_wayland_token(surface_a, Some(14)));
        assert!(!accepts_wayland_token(surface_b, Some(15)));
    }
}
