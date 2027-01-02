#![cfg(target_os = "windows")]

mod directx_atlas;
mod directx_devices;
mod directx_renderer;
mod software;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use anyhow::{Context, Result};
use windows::Win32::Foundation::HWND;

pub use directx_devices::driver_versions;
use directx_devices::{DirectXDevices, try_to_recover_from_device_lost};
pub use directx_renderer::D3D11Renderer;
use software::driver_failed;
pub use software::{
    Drill, draw_in_software, draws_in_software, on_adapter_driver, on_driver_failure,
    on_first_present, simulate,
};

/// Text rendering preferences used by the D3D11 glyph shaders.
#[derive(Clone, Copy)]
pub struct FontRenderingParams {
    pub gamma_ratios: [f32; 4],
    pub grayscale_enhanced_contrast: f32,
    pub subpixel_enhanced_contrast: f32,
    pub is_bgr: bool,
}

/// Shared D3D11 devices for windows in one graphics session.
#[derive(Clone)]
pub struct D3D11Session {
    devices: DirectXDevices,
    disable_direct_composition: bool,
    invalidate_devices: Arc<AtomicBool>,
}

impl D3D11Session {
    /// Creates the device set shared by the windows of a platform instance.
    pub fn new(disable_direct_composition: bool) -> Result<Self> {
        Ok(Self {
            devices: DirectXDevices::new().context("Creating DirectX devices")?,
            disable_direct_composition,
            invalidate_devices: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Whether windows need a DirectComposition presentation target.
    pub fn uses_direct_composition(&self) -> bool {
        !self.disable_direct_composition
    }

    /// Creates the renderer for a window with the platform's font preferences.
    pub fn create_renderer(
        &self,
        hwnd: HWND,
        font_params: FontRenderingParams,
    ) -> Result<D3D11Renderer> {
        let create = |devices: &DirectXDevices| {
            software::check_drill()?;
            D3D11Renderer::new(
                hwnd,
                devices,
                self.disable_direct_composition,
                font_params,
                self.invalidate_devices.clone(),
            )
            .context("Creating DirectX renderer")
        };
        create(&self.devices).or_else(|error| {
            // Another window may have given the driver up while this session
            // still holds its device.
            if !driver_failed(&error) && self.devices.software {
                return Err(error);
            }
            // This window starts on its own software device. The frame thread
            // then moves every window to one shared software device.
            let renderer = create(&DirectXDevices::new()?)?;
            self.invalidate_devices.store(true, Ordering::Release);
            Ok(renderer)
        })
    }

    /// Rebuilds one window's resources using the recovered session's devices.
    /// After an error the window stays blank, and the frame thread calls again
    /// with a new software device.
    pub fn recover_renderer(&self, renderer: &mut D3D11Renderer) -> Result<()> {
        let recovered =
            software::check_drill().and_then(|()| renderer.handle_device_lost(&self.devices));
        if let Err(error) = &recovered {
            driver_failed(error);
            self.invalidate_devices.store(true, Ordering::Release);
        }
        recovered
    }

    /// True for snapshots of the same session, including after device replacement.
    pub fn same_session(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.invalidate_devices, &other.invalidate_devices)
    }

    /// Returns a check for the frame thread. On device loss the callback receives
    /// the replacement session snapshot to install before drawing again.
    pub fn device_monitor(
        &self,
        on_recovered: impl Fn(&D3D11Session) + Send + 'static,
    ) -> impl FnMut() -> Result<()> + Send + 'static {
        let mut graphics = self.clone();
        let mut losses = software::Losses::default();
        move || {
            let device_lost = unsafe { graphics.devices.device.GetDeviceRemovedReason() }
                .map_err(anyhow::Error::from)
                .and_then(|()| software::check_loss_drill());
            let asked = graphics.invalidate_devices.swap(false, Ordering::AcqRel);
            if let Err(error) = device_lost {
                log::error!("DirectX device lost detected: {error:?}");
                if losses.repeated(std::time::Instant::now()) {
                    driver_failed(&error);
                }
            } else if !asked {
                return Ok(());
            }

            // Recreating the device too soon after loss can leave windows blank.
            std::thread::sleep(Duration::from_millis(350));
            graphics.devices = try_to_recover_from_device_lost(|| {
                DirectXDevices::new()
                    .context("Failed to recreate new DirectX devices after device lost")
            })
            .inspect_err(|_| {
                // The old device can be healthy, so only the request tells the
                // next pass to try again.
                if asked {
                    graphics.invalidate_devices.store(true, Ordering::Release);
                }
            })?;
            losses.replaced();
            log::info!("DirectX devices successfully recreated.");

            on_recovered(&graphics);
            Ok(())
        }
    }
}
