#![cfg(target_os = "windows")]

mod clipboard;
mod clipboard_data;
mod destination_list;
mod dialog;
mod direct_manipulation;
mod direct_write;
mod dispatcher;
mod display;
mod events;
mod graphics;
mod keyboard;
mod platform;
mod system_notifications;
mod system_settings;
mod util;
mod vsync;
mod vsync_wake;
mod window;
#[cfg(test)]
mod window_tests;
mod wrapper;

pub(crate) use clipboard::*;
pub(crate) use destination_list::*;
pub(crate) use direct_write::*;
pub(crate) use dispatcher::*;
pub(crate) use display::*;
pub(crate) use events::*;
pub(crate) use keyboard::*;
pub(crate) use platform::*;
pub(crate) use system_notifications::*;
pub(crate) use system_settings::*;
pub(crate) use util::*;
pub(crate) use vsync::*;
pub(crate) use vsync_wake::*;
pub(crate) use window::*;
pub(crate) use wrapper::*;

pub use platform::{WindowsPlatform, defer_end_session};
pub use window::{
    AttentionTarget, attention_target, cancel_attention, cancel_attention_for, flash_briefly,
    is_window_in_front, restore_in_background,
};

/// Drawing without the graphics driver, after it failed.
#[cfg(feature = "d3d11")]
pub mod graphics_fallback {
    pub use gpui_renderer_d3d11::{
        Drill, draw_in_software, draws_in_software, driver_versions, on_adapter_driver,
        on_driver_failure, on_first_present, simulate,
    };
}

pub(crate) use windows::Win32::Foundation::HWND;
