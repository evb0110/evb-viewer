//! Single owner for bringing a quit, close, or update-restart question (or
//! blocking reason) to the front, falling back to OS attention when the system
//! refuses the front, and cancelling attention once answered or focused.
//!
//! Call this only in direct answer to a user-initiated quit, taskbar/window
//! close, update restart, or session end. Unsolicited background events must
//! never call it.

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

#[derive(Default)]
struct Owner {
    generation: u64,
    window: Option<WindowId>,
    requested: bool,
    #[cfg(not(test))]
    _fallback: Option<Task<()>>,
    #[cfg(test)]
    recorder: Option<TestRecorder>,
}

impl Global for Owner {}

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
    let owner = ensure(cx);
    owner.generation = owner.generation.wrapping_add(1);
    #[cfg(not(test))]
    let generation = owner.generation;
    owner.window = Some(window_id);
    #[cfg(not(test))]
    {
        owner._fallback = None;
    }

    #[cfg(test)]
    {
        let refuse = if let Some(recorder) = &mut owner.recorder {
            recorder.events.push(Event::ActivateApp);
            recorder.events.push(Event::ActivateWindow(window_id));
            recorder.refuses_front
        } else {
            false
        };
        if window.is_window_active() {
            cancel_active_attention(cx);
            return;
        }
        if refuse {
            request_attention_for_window(window, cx);
            return;
        }
        cx.activate(true);
        window.activate_window();
    }

    #[cfg(not(test))]
    {
        if is_front_window(window) {
            cancel_active_attention(cx);
            return;
        }
        present_native_window(window, cx);
        let fallback = cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(ATTENTION_FALLBACK_DELAY)
                .await;
            cx.update(|cx| check_fallback(handle, generation, cx));
        });
        ensure(cx)._fallback = Some(fallback);
    }
}

/// Requests persistent OS attention when no workspace window exists to bring to
/// the front (for example, a macOS Quit waiting on a background extraction after
/// all windows were closed).
pub(crate) fn present_windowless(cx: &mut App) {
    let owner = ensure(cx);
    owner.generation = owner.generation.wrapping_add(1);
    owner.window = None;
    #[cfg(not(test))]
    {
        owner._fallback = None;
    }
    owner.requested = true;
    #[cfg(test)]
    if let Some(recorder) = &mut owner.recorder {
        recorder.events.push(Event::RequestAttention(None));
    }
    #[cfg(all(not(test), target_os = "macos"))]
    gpui_platform_macos::request_critical_attention();
}

/// Clears any pending fallback or active attention once the window holding the
/// question becomes active.
pub(crate) fn window_activated(window_id: WindowId, cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let owner = cx.global_mut::<Owner>();
    let matches = owner.window == Some(window_id) || (owner.window.is_none() && owner.requested);
    if !matches {
        return;
    }
    owner.generation = owner.generation.wrapping_add(1);
    owner.window = None;
    #[cfg(not(test))]
    {
        owner._fallback = None;
    }
    cancel_active_attention(cx);
}

/// Cancels any pending fallback and any active OS attention request.
pub(crate) fn cancel(cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    let owner = cx.global_mut::<Owner>();
    owner.generation = owner.generation.wrapping_add(1);
    owner.window = None;
    #[cfg(not(test))]
    {
        owner._fallback = None;
    }
    cancel_active_attention(cx);
}

/// Cancels attention only when `window_id` is the window currently tracked.
pub(crate) fn cancel_for(window_id: WindowId, cx: &mut App) {
    if !cx.has_global::<Owner>() {
        return;
    }
    if cx.global::<Owner>().window == Some(window_id) {
        cancel(cx);
    }
}

fn cancel_active_attention(cx: &mut App) {
    let owner = ensure(cx);
    if !std::mem::take(&mut owner.requested) {
        return;
    }
    #[cfg(test)]
    if let Some(recorder) = &mut owner.recorder {
        recorder.events.push(Event::CancelAttention);
    }
    #[cfg(all(not(test), target_os = "macos"))]
    gpui_platform_macos::cancel_attention();
    #[cfg(all(not(test), windows))]
    gpui_platform_windows::cancel_attention();
    #[cfg(all(not(test), target_os = "linux"))]
    gpui_platform_linux::cancel_attention();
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
    let owner = cx.global_mut::<Owner>();
    if owner.generation != generation {
        return;
    }
    owner._fallback = None;
    let still_inactive = handle
        .update(cx, |_, window, cx| {
            if is_front_window(window) {
                false
            } else {
                request_attention_for_window(window, cx);
                true
            }
        })
        .unwrap_or(false);
    if !still_inactive {
        window_activated(handle.window_id(), cx);
    }
}

fn request_attention_for_window(window: &Window, cx: &mut App) {
    #[cfg(test)]
    let window_id = window.window_handle().window_id();
    let owner = ensure(cx);
    owner.requested = true;
    #[cfg(test)]
    if let Some(recorder) = &mut owner.recorder {
        recorder
            .events
            .push(Event::RequestAttention(Some(window_id)));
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
    events: Vec<Event>,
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

    pub(crate) fn attention_active(cx: &App) -> bool {
        cx.try_global::<Owner>()
            .is_some_and(|owner| owner.requested)
    }
}
