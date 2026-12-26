//! Drawing in software after the graphics driver failed (EVB Viewer).
use std::cell::Cell;

use anyhow::Context as _;
use gpui_renderer_wgpu::{GpuContext, WgpuContext, WgpuRenderer, WgpuSurfaceConfig, wgpu};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

/// A driver that comes back after sleep needs a few tries. Each takes at least 350 ms.
const HARDWARE_TRIES: u32 = 5;

thread_local! {
    static FAILURES: Cell<u32> = const { Cell::new(0) };
}

/// Recovers a lost device. GPUI accepts only a real graphics card here and
/// asks forever, so a computer that draws in software, or whose driver is gone,
/// kept a dead window. After a few tries any adapter that draws will do.
pub(crate) fn recover<W>(
    renderer: &mut WgpuRenderer,
    context: &GpuContext,
    window: &W,
) -> anyhow::Result<()>
where
    W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + Clone + 'static,
{
    let result = if FAILURES.get() < HARDWARE_TRIES {
        renderer.recover(window)
    } else {
        // `recover` takes a working context as it finds it.
        any_adapter(renderer, window).and_then(|found| {
            context.replace(Some(found));
            renderer.recover(window)
        })
    };
    FAILURES.set(match result {
        Ok(()) => 0,
        Err(_) => FAILURES.get().saturating_add(1),
    });
    result
}

fn any_adapter<W>(renderer: &WgpuRenderer, window: &W) -> anyhow::Result<WgpuContext>
where
    W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + Clone + 'static,
{
    let instance = WgpuContext::instance(Some(Box::new(window.clone())));
    let target = wgpu::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: None,
        raw_window_handle: window.window_handle().context("window handle")?.as_raw(),
    };
    // SAFETY: The window outlives this call, and the surface is dropped before it returns.
    let surface = unsafe { instance.create_surface_unsafe(target) }?;
    let config = WgpuSurfaceConfig {
        size: renderer.viewport_size(),
        transparent: false,
        preferred_present_mode: None,
    };
    WgpuContext::new(instance.clone(), &surface, &config, None)
}
