#![cfg(any(target_os = "linux", target_os = "freebsd"))]
mod linux;

pub use linux::{
    AttentionTarget, arm_attention, attention_target, cancel_attention, cancel_attention_for,
    current_platform, linux_platform,
};
#[cfg(feature = "wayland")]
pub use linux::{accepts_wayland_token, armed_wayland_generation};
