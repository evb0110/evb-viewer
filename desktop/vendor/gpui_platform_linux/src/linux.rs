mod dispatcher;
mod display_connection;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod graphics_fallback;
mod headless;
mod keyboard;
mod platform;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod power;
mod system_notifications;
#[cfg(any(feature = "wayland", feature = "x11"))]
mod text_system;
#[cfg(feature = "wayland")]
mod wayland;
#[cfg(feature = "x11")]
mod x11;

#[cfg(any(feature = "wayland", feature = "x11"))]
mod xdg_desktop_portal;

pub use dispatcher::*;
pub(crate) use display_connection::{Backend, DisplayConnection, select_backend};
pub(crate) use headless::*;
pub(crate) use keyboard::*;
pub(crate) use platform::*;
#[cfg(any(feature = "wayland", feature = "x11"))]
pub(crate) use text_system::*;
#[cfg(feature = "wayland")]
pub(crate) use wayland::*;
#[cfg(feature = "x11")]
pub(crate) use x11::*;

use std::rc::Rc;

use gpui::WindowingModes;

/// Returns the default platform implementation for the current OS.
///
/// A windowed platform connects to the display server the process environment names, or starts
/// headless when it names none, and can switch between those modes later. A headless platform
/// stays headless.
pub fn current_platform(headless: bool) -> Rc<dyn gpui::Platform> {
    if headless || std::env::var_os("GPUI_HEADLESS").is_some() {
        linux_platform(WindowingModes::HEADLESS)
    } else {
        linux_platform(WindowingModes::all())
    }
}

/// Returns a platform that may switch among `allowed_modes`.
///
/// It starts windowed in the process's own environment, or headless if that names no allowed
/// display server. Set another initial mode with [`gpui::Application::with_windowing`].
pub fn linux_platform(allowed_modes: WindowingModes) -> Rc<dyn gpui::Platform> {
    Rc::new(LinuxPlatform::new(allowed_modes))
}

/// EVB Viewer patch: opaque handle identifying a native Linux window for
/// per-window attention tracking without borrowing `gpui::Window`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttentionTarget {
    #[cfg(feature = "x11")]
    X11(u32),
    #[cfg(feature = "wayland")]
    Wayland(usize),
}

/// EVB Viewer patch: extracts the native X11 or Wayland target for `window`.
#[cfg(any(feature = "wayland", feature = "x11"))]
pub fn attention_target(window: &gpui::Window) -> Option<AttentionTarget> {
    let handle = raw_window_handle::HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        #[cfg(feature = "x11")]
        raw_window_handle::RawWindowHandle::Xcb(handle) => {
            Some(AttentionTarget::X11(handle.window.get()))
        }
        #[cfg(feature = "wayland")]
        raw_window_handle::RawWindowHandle::Wayland(handle) => {
            Some(AttentionTarget::Wayland(handle.surface.as_ptr() as usize))
        }
        _ => None,
    }
}

#[cfg(not(any(feature = "wayland", feature = "x11")))]
pub fn attention_target(_window: &gpui::Window) -> Option<AttentionTarget> {
    None
}

/// EVB Viewer patch: registers `generation` as live for Wayland attention
/// tokens on `target`. Only activations executed inside
/// [`with_attention_generation`] carry this generation; ordinary activations
/// (such as opening a file into a window) stay untagged (`None`) and remain
/// independent of question cancellation.
///
/// Urgency already issued to a Wayland compositor cannot be withdrawn by
/// `xdg_activation_v1`; compositors clear it when the surface gains focus.
pub fn arm_attention(target: AttentionTarget, _generation: u64) {
    match target {
        #[cfg(feature = "x11")]
        AttentionTarget::X11(_) => {}
        #[cfg(feature = "wayland")]
        AttentionTarget::Wayland(surface) => {
            wayland::arm_wayland_attention(surface, _generation);
        }
    }
}

/// EVB Viewer patch: runs `f` with `generation` bound to Wayland activation
/// tokens created for `target` (initial attention presentation and fallback),
/// leaving ordinary activations outside this scope untagged.
pub fn with_attention_generation<R>(
    target: AttentionTarget,
    _generation: u64,
    f: impl FnOnce() -> R,
) -> R {
    match target {
        #[cfg(feature = "x11")]
        AttentionTarget::X11(_) => f(),
        #[cfg(feature = "wayland")]
        AttentionTarget::Wayland(surface) => {
            wayland::with_wayland_attention_generation(surface, _generation, f)
        }
    }
}

/// EVB Viewer patch: ends one Wayland attention generation for `target` without
/// clearing other live reasons on the same window.
pub fn cancel_attention_generation(target: AttentionTarget, _generation: u64) {
    match target {
        #[cfg(feature = "x11")]
        AttentionTarget::X11(_) => {}
        #[cfg(feature = "wayland")]
        AttentionTarget::Wayland(surface) => {
            wayland::clear_wayland_attention_generation(surface, _generation);
        }
    }
}

/// EVB Viewer patch: cancels pending attention for one native window.
///
/// On X11, clears that window's `WM_HINTS` urgency flag without touching other
/// windows. On Wayland, ends every armed generation for the window so any
/// in-flight attention `xdg_activation_v1` token arriving later is dropped
/// without affecting ordinary activations; urgency already issued to the
/// compositor cannot be withdrawn by `xdg_activation_v1` and clears when the
/// surface gains focus.
pub fn cancel_attention_for(target: AttentionTarget) {
    match target {
        #[cfg(feature = "x11")]
        AttentionTarget::X11(x_window) => x11::cancel_x11_attention_for(x_window),
        #[cfg(feature = "wayland")]
        AttentionTarget::Wayland(surface) => wayland::clear_wayland_attention(surface),
    }
}

/// EVB Viewer patch: clears all pending X11 `WM_HINTS` urgency flags and ends
/// all armed Wayland activation-token generations. Urgency already issued to a
/// Wayland compositor cannot be withdrawn by `xdg_activation_v1`; compositors
/// clear it when the surface gains focus.
pub fn cancel_attention() {
    #[cfg(feature = "x11")]
    x11::cancel_x11_attention();
    #[cfg(feature = "wayland")]
    wayland::clear_all_wayland_attention();
}

/// EVB Viewer patch: returns the generation that a Wayland activation token
/// created right now for `target` would carry (`Some(gen)` only inside
/// [`with_attention_generation`], `None` for ordinary activations).
#[cfg(feature = "wayland")]
pub fn wayland_token_generation(target: AttentionTarget) -> Option<u64> {
    match target {
        AttentionTarget::Wayland(surface) => wayland::wayland_token_generation(surface),
        #[cfg(feature = "x11")]
        AttentionTarget::X11(_) => None,
    }
}

/// EVB Viewer patch: whether an `xdg_activation_token_v1` tagged with
/// `generation` is still live for `target` when `Event::Done` arrives.
#[cfg(feature = "wayland")]
pub fn accepts_wayland_token(target: AttentionTarget, generation: Option<u64>) -> bool {
    match target {
        AttentionTarget::Wayland(surface) => {
            wayland::wayland_attention_accepts(surface, generation)
        }
        #[cfg(feature = "x11")]
        AttentionTarget::X11(_) => false,
    }
}

/// A pinch update as GPUI reports it: the change relative to the previous scale of the gesture,
/// so that the app's product of `1 + delta` follows the fingers' absolute scale.
#[cfg(any(feature = "wayland", feature = "x11"))]
pub(crate) fn pinch_delta(previous_scale: f32, scale: f32) -> f32 {
    if previous_scale > 0.0 {
        scale / previous_scale - 1.0
    } else {
        0.0
    }
}

#[cfg(all(test, any(feature = "wayland", feature = "x11")))]
mod pinch_tests {
    use super::pinch_delta;

    #[test]
    fn pinching_out_and_back_returns_to_the_starting_zoom() {
        let mut zoom = 1.0_f32;
        let mut previous = 1.0;
        for scale in [1.1, 1.4, 1.7, 2.0] {
            zoom *= 1.0 + pinch_delta(previous, scale);
            previous = scale;
        }
        assert!((zoom - 2.0).abs() < 1e-5, "{zoom}");
        for scale in [1.6, 1.2, 1.0] {
            zoom *= 1.0 + pinch_delta(previous, scale);
            previous = scale;
        }
        assert!((zoom - 1.0).abs() < 1e-5, "{zoom}");
        assert_eq!(pinch_delta(0.0, 1.5), 0.0);
        assert_eq!(pinch_delta(-1.0, 1.5), 0.0);
    }
}
