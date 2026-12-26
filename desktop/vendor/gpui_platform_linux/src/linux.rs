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

/// EVB Viewer patch: clears any pending X11 `WM_HINTS` urgency flag requested
/// via `PlatformWindow::request_attention`. On Wayland, `xdg_activation_v1`
/// has no withdrawal request; compositors clear urgency when the surface gains focus.
pub fn cancel_attention() {
    #[cfg(feature = "x11")]
    x11::cancel_x11_attention();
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
