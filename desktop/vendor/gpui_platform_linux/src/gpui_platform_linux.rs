#![cfg(any(target_os = "linux", target_os = "freebsd"))]
mod linux;

pub use linux::{
    AttentionTarget, arm_attention, attention_target, cancel_attention, cancel_attention_for,
    cancel_attention_generation, current_platform, linux_platform, with_attention_generation,
};
#[cfg(feature = "wayland")]
pub use linux::{accepts_wayland_token, wayland_token_generation};
