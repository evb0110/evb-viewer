use anyhow::{Context as _, anyhow};
use x11rb::connection::RequestConnection;

use crate::linux::{X11ClientStatePtr, graphics_fallback};
use gpui::{
    AnyWindowHandle, Bounds, Decorations, DevicePixels, ForegroundExecutor, GpuSpecs, Modifiers,
    Pixels, PlatformAtlas, PlatformDisplay, PlatformInput, PlatformInputHandler, PlatformWindow,
    Point, PromptButton, PromptLevel, RequestFrameOptions, ResizeEdge, ScaledPixels, Scene, Size,
    Tiling, WindowAppearance, WindowBackgroundAppearance, WindowBounds, WindowControlArea,
    WindowDecorations, WindowKind, WindowParams, WindowVisibility, point,
    popup::PopupNotSupportedError, px,
};
use gpui_renderer_wgpu::{CompositorGpuHint, WgpuRenderer, WgpuSurfaceConfig, wgpu};

use gpui_util::{ResultExt, collections::FxHashSet, maybe};
use raw_window_handle as rwh;
use x11rb::{
    connection::Connection,
    cookie::{Cookie, VoidCookie},
    errors::ConnectionError,
    properties::{WmHints, WmSizeHints, WmSizeHintsSpecification},
    protocol::{
        randr::ConnectionExt as _,
        sync,
        xinput::{self, ConnectionExt as _},
        xproto::{self, ClientMessageEvent, ConnectionExt, TranslateCoordinatesReply},
    },
    wrapper::ConnectionExt as _,
    xcb_ffi::XCBConnection,
};

use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    fmt::Display,
    num::NonZeroU32,
    ptr::NonNull,
    rc::{Rc, Weak},
    sync::Arc,
};

use super::{
    X11Display, XINPUT_ALL_DEVICE_GROUPS, XINPUT_ALL_DEVICES, compositing_manager_running,
};

x11rb::atom_manager! {
    pub XcbAtoms: AtomsCookie {
        XA_ATOM,
        XdndAware,
        XdndStatus,
        XdndEnter,
        XdndLeave,
        XdndPosition,
        XdndSelection,
        XdndDrop,
        XdndFinished,
        XdndTypeList,
        XdndActionCopy,
        TextUriList: b"text/uri-list",
        UTF8_STRING,
        TEXT,
        STRING,
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        TEXT_PLAIN: b"text/plain",
        XDND_DATA,
        INCR,
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        WM_CHANGE_STATE,
        WM_TRANSIENT_FOR,
        _NET_WM_PID,
        _NET_WM_NAME,
        _NET_WM_ICON,
        _NET_WM_STATE,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_FOCUSED,
        _NET_ACTIVE_WINDOW,
        _NET_WM_SYNC_REQUEST,
        _NET_WM_SYNC_REQUEST_COUNTER,
        _NET_WM_BYPASS_COMPOSITOR,
        _NET_WM_MOVERESIZE,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_NOTIFICATION,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_STATE_MODAL,
        _NET_WM_SYNC,
        _NET_SUPPORTED,
        _MOTIF_WM_HINTS,
        _GTK_SHOW_WINDOW_MENU,
        _GTK_FRAME_EXTENTS,
        _GTK_EDGE_CONSTRAINTS,
        _NET_CLIENT_LIST_STACKING,
        _NET_WORKAREA,
        _NET_FRAME_EXTENTS,
    }
}

fn query_render_extent(
    xcb: &Rc<XCBConnection>,
    x_window: xproto::Window,
) -> anyhow::Result<Size<DevicePixels>> {
    let reply = get_reply(|| "X11 GetGeometry failed.", xcb.get_geometry(x_window))?;
    Ok(Size {
        width: DevicePixels(reply.width as i32),
        height: DevicePixels(reply.height as i32),
    })
}

fn resize_edge_to_moveresize(edge: ResizeEdge) -> u32 {
    match edge {
        ResizeEdge::TopLeft => 0,
        ResizeEdge::Top => 1,
        ResizeEdge::TopRight => 2,
        ResizeEdge::Right => 3,
        ResizeEdge::BottomRight => 4,
        ResizeEdge::Bottom => 5,
        ResizeEdge::BottomLeft => 6,
        ResizeEdge::Left => 7,
    }
}

#[derive(Debug)]
struct EdgeConstraints {
    top_tiled: bool,
    #[allow(dead_code)]
    top_resizable: bool,

    right_tiled: bool,
    #[allow(dead_code)]
    right_resizable: bool,

    bottom_tiled: bool,
    #[allow(dead_code)]
    bottom_resizable: bool,

    left_tiled: bool,
    #[allow(dead_code)]
    left_resizable: bool,
}

impl EdgeConstraints {
    fn from_atom(atom: u32) -> Self {
        EdgeConstraints {
            top_tiled: (atom & (1 << 0)) != 0,
            top_resizable: (atom & (1 << 1)) != 0,
            right_tiled: (atom & (1 << 2)) != 0,
            right_resizable: (atom & (1 << 3)) != 0,
            bottom_tiled: (atom & (1 << 4)) != 0,
            bottom_resizable: (atom & (1 << 5)) != 0,
            left_tiled: (atom & (1 << 6)) != 0,
            left_resizable: (atom & (1 << 7)) != 0,
        }
    }

    fn to_tiling(&self) -> Tiling {
        Tiling {
            top: self.top_tiled,
            right: self.right_tiled,
            bottom: self.bottom_tiled,
            left: self.left_tiled,
        }
    }
}

#[derive(Copy, Clone, Debug)]
struct Visual {
    id: xproto::Visualid,
    colormap: u32,
    depth: u8,
}

struct VisualSet {
    inherit: Visual,
    opaque: Option<Visual>,
    transparent: Option<Visual>,
    root: u32,
    black_pixel: u32,
}

fn find_visuals(xcb: &XCBConnection, screen_index: usize) -> VisualSet {
    let screen = &xcb.setup().roots[screen_index];
    let mut set = VisualSet {
        inherit: Visual {
            id: screen.root_visual,
            colormap: screen.default_colormap,
            depth: screen.root_depth,
        },
        opaque: None,
        transparent: None,
        root: screen.root,
        black_pixel: screen.black_pixel,
    };

    for depth_info in screen.allowed_depths.iter() {
        for visual_type in depth_info.visuals.iter() {
            let visual = Visual {
                id: visual_type.visual_id,
                colormap: 0,
                depth: depth_info.depth,
            };
            log::debug!(
                "Visual id: {}, class: {:?}, depth: {}, bits_per_value: {}, masks: 0x{:x} 0x{:x} 0x{:x}",
                visual_type.visual_id,
                visual_type.class,
                depth_info.depth,
                visual_type.bits_per_rgb_value,
                visual_type.red_mask,
                visual_type.green_mask,
                visual_type.blue_mask,
            );

            if (
                visual_type.red_mask,
                visual_type.green_mask,
                visual_type.blue_mask,
            ) != (0xFF0000, 0xFF00, 0xFF)
            {
                continue;
            }
            let color_mask = visual_type.red_mask | visual_type.green_mask | visual_type.blue_mask;
            let alpha_mask = color_mask as usize ^ ((1usize << depth_info.depth) - 1);

            if alpha_mask == 0 {
                if set.opaque.is_none() {
                    set.opaque = Some(visual);
                }
            } else {
                if set.transparent.is_none() {
                    set.transparent = Some(visual);
                }
            }
        }
    }

    set
}

/// Whether a new window can let what is behind it show through. It takes a compositing manager,
/// and an adapter that draws into an ARGB window: Mesa's software renderer presents nothing there
/// before 24.0, so with a compositor the window is invisible, and without one it is black.
fn can_be_transparent(compositing: bool, adapter: Option<&wgpu::AdapterInfo>) -> bool {
    compositing
        && adapter.is_none_or(|adapter| {
            adapter.device_type != wgpu::DeviceType::Cpu
                || mesa_major(&adapter.driver_info).is_some_and(|major| major >= 24)
        })
}

/// 23 for "Mesa 23.2.1-1ubuntu3 (LLVM 15.0.7)", as Vulkan and OpenGL name the driver.
fn mesa_major(driver_info: &str) -> Option<u32> {
    let version = driver_info.split_once("Mesa ")?.1;
    version.split('.').next()?.parse().ok()
}

/// The visual for a new window: a 32-bit ARGB one only for a window that can be transparent.
fn pick_visual(set: &VisualSet, transparent: bool) -> Visual {
    let preferred = if transparent {
        set.transparent.or(set.opaque)
    } else {
        set.opaque.or(set.transparent)
    };
    preferred.unwrap_or_else(|| {
        log::warn!("Unable to find a TrueColor visual");
        set.inherit
    })
}

#[derive(Debug, Clone, Copy)]
struct RawWindow {
    connection: *mut c_void,
    screen_id: usize,
    window_id: u32,
    visual_id: u32,
}

// Safety: The raw pointers in RawWindow point to X11 connection
// which is valid for the window's lifetime. These are used only for
// passing to wgpu which needs Send+Sync for surface creation.
unsafe impl Send for RawWindow {}
unsafe impl Sync for RawWindow {}

#[derive(Default)]
pub struct Callbacks {
    pub(crate) request_frame: Option<Box<dyn FnMut(RequestFrameOptions)>>,
    pub(crate) input: Option<Box<dyn FnMut(PlatformInput) -> gpui::DispatchEventResult>>,
    pub(crate) active_status_change: Option<Box<dyn FnMut(bool)>>,
    pub(crate) visibility_change: Option<Box<dyn FnMut(WindowVisibility)>>,
    pub(crate) hovered_status_change: Option<Box<dyn FnMut(bool)>>,
    pub(crate) resize: Option<Box<dyn FnMut(Size<Pixels>, f32)>>,
    pub(crate) moved: Option<Box<dyn FnMut()>>,
    pub(crate) should_close: Option<Box<dyn FnMut() -> bool>>,
    pub(crate) close: Option<Box<dyn FnOnce()>>,
    pub(crate) appearance_changed: Option<Box<dyn FnMut()>>,
    pub(crate) button_layout_changed: Option<Box<dyn FnMut()>>,
}

pub struct X11WindowState {
    parent: Option<X11WindowStatePtr>,
    children: FxHashSet<xproto::Window>,
    client: X11ClientStatePtr,
    executor: ForegroundExecutor,
    atoms: XcbAtoms,
    x_root_window: xproto::Window,
    x_screen_index: usize,
    visual_id: u32,
    pub(crate) counter_id: sync::Counter,
    pub(crate) last_sync_counter: Option<sync::Int64>,
    bounds: Bounds<Pixels>,
    scale_factor: f32,
    /// The smallest size the app asked for, in device pixels. `size_hints` holds what the
    /// monitor leaves of it.
    min_size: Option<(i32, i32)>,
    size_hints: WmSizeHints,
    /// Taken when the window is dropped. Its GPU objects use the X connection, so they mustn't
    /// outlive the window, which a display mode switch relies on.
    renderer: Option<WgpuRenderer>,
    gpu_context: gpui_renderer_wgpu::GpuContext,
    display: Rc<dyn PlatformDisplay>,
    input_handler: Option<PlatformInputHandler>,
    appearance: WindowAppearance,
    background_appearance: WindowBackgroundAppearance,
    maximized_vertical: bool,
    maximized_horizontal: bool,
    active: bool,
    /// Owned by the client's `WindowRef`, which combines the mapped state with
    /// `VisibilityNotify`; this is the last value it reported.
    visibility: WindowVisibility,
    hovered: bool,
    fullscreen: bool,
    client_side_decorations_supported: bool,
    decorations: WindowDecorations,
    edge_constraints: Option<EdgeConstraints>,
    pub handle: AnyWindowHandle,
    last_insets: [u32; 4],
    mapped: bool,
    /// The shadow to announce once the window has appeared.
    awaited_inset: Option<Pixels>,
    appeared: bool,
    accesskit_adapter: Option<accesskit_unix::Adapter>,
}

impl X11WindowState {
    fn is_transparent(&self) -> bool {
        self.background_appearance != WindowBackgroundAppearance::Opaque
    }

    fn update_transparency(&mut self) {
        let is_transparent = self.is_transparent();
        if let Some(renderer) = &mut self.renderer {
            renderer.update_transparency(is_transparent);
        }
    }

    fn is_maximized(&self) -> bool {
        // Minimizing a maximized window adds `_NET_WM_STATE_HIDDEN` and keeps both of these.
        self.maximized_vertical && self.maximized_horizontal
    }
}

/// Result of attempting to draw a scene onto an X11 window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawOutcome {
    /// The GPU device was lost before drawing; recovery was attempted and the
    /// next frame must force a full re-render to rebuild stale atlas references.
    DeviceLost,
    /// `WgpuRenderer::draw` succeeded and presented a frame.
    Presented { needs_redraw: bool },
    /// `WgpuRenderer::draw` did not present (e.g. surface lost, outdated, or
    /// suboptimal) and may need a follow-up presentation attempt.
    DrawFailed { needs_redraw: bool },
}

const MAX_FAILED_DRAW_RETRIES: u8 = 3;

/// Demand-driven frame tracking for X11 windows, mirroring macOS's
/// `DisplayLinkFrames`. The periodic calloop refresh timer parks after any tick
/// in which GPUI neither presented nor requested another frame, so an idle X11
/// window wakes at 0 Hz instead of polling at the monitor's refresh rate.
#[derive(Default)]
pub(crate) struct FrameDemand {
    woken: Cell<bool>,
    presented: Cell<bool>,
    force_render_after_recovery: Cell<bool>,
    require_presentation: Cell<bool>,
    failed_draw_retries: Cell<u8>,
}

impl FrameDemand {
    pub(crate) fn wake(&self) {
        self.woken.set(true);
    }

    pub(crate) fn did_present(&self) {
        self.presented.set(true);
    }

    pub(crate) fn begin_frame(&self) {
        self.woken.set(false);
        self.presented.set(false);
    }

    pub(crate) fn take_force_render(&self) -> bool {
        self.force_render_after_recovery.replace(false)
    }

    pub(crate) fn take_require_presentation(&self) -> bool {
        self.require_presentation.replace(false)
    }

    pub(crate) fn complete_draw(&self, outcome: DrawOutcome, schedule_frame: impl FnOnce()) {
        match outcome {
            DrawOutcome::DeviceLost => {
                self.force_render_after_recovery.set(true);
                schedule_frame();
            }
            DrawOutcome::Presented { needs_redraw } => {
                self.did_present();
                self.failed_draw_retries.set(0);
                if needs_redraw {
                    self.force_render_after_recovery.set(true);
                    schedule_frame();
                }
            }
            DrawOutcome::DrawFailed { needs_redraw } => {
                if needs_redraw {
                    self.force_render_after_recovery.set(true);
                    schedule_frame();
                } else {
                    let retries = self.failed_draw_retries.get();
                    if retries < MAX_FAILED_DRAW_RETRIES {
                        self.failed_draw_retries.set(retries + 1);
                        self.require_presentation.set(true);
                        schedule_frame();
                    }
                }
            }
        }
    }

    pub(crate) fn should_park_after_frame(&self) -> bool {
        !self.presented.get()
            && !self.woken.get()
            && !self.force_render_after_recovery.get()
            && !self.require_presentation.get()
    }

    pub(crate) fn has_pending_wake(&self) -> bool {
        self.woken.get()
            || self.force_render_after_recovery.get()
            || self.require_presentation.get()
    }

    pub(crate) fn did_park(&self) {
        self.failed_draw_retries.set(0);
    }
}

#[derive(Clone)]
pub(crate) struct X11WindowStatePtr {
    pub state: Rc<RefCell<X11WindowState>>,
    pub(crate) callbacks: Rc<RefCell<Callbacks>>,
    client: X11ClientStatePtr,
    demand: Rc<FrameDemand>,
    xcb: Rc<XCBConnection>,
    pub(crate) x_window: xproto::Window,
}

/// Window state access needed to build GPUI's `frame_waker` callback.
pub(crate) trait FrameWakerOwner: 'static {
    type WakeClient: 'static;

    fn frame_demand(&self) -> &Rc<FrameDemand>;
    fn wake_client(&self) -> Self::WakeClient;
    fn x_window(&self) -> xproto::Window;
    fn wake_refresh_loop(client: &Self::WakeClient, x_window: xproto::Window);
}

/// Builds GPUI's `PlatformWindow::frame_waker` callback without retaining strong
/// references to window state, callbacks, or X11 handles.
///
/// GPUI stores this waker inside `WindowInvalidator`, which is captured by the
/// `request_frame` callback in `Callbacks`. Capturing `X11WindowStatePtr`
/// strongly here would form a reference cycle that leaks the window on close.
pub(crate) fn window_frame_waker<W: FrameWakerOwner>(window: &W) -> Rc<dyn Fn()> {
    let demand = Rc::downgrade(window.frame_demand());
    let client = window.wake_client();
    let x_window = window.x_window();
    Rc::new(move || {
        let Some(demand) = demand.upgrade() else {
            return;
        };
        demand.wake();
        W::wake_refresh_loop(&client, x_window);
    })
}

impl FrameWakerOwner for X11WindowStatePtr {
    type WakeClient = X11ClientStatePtr;

    fn frame_demand(&self) -> &Rc<FrameDemand> {
        &self.demand
    }

    fn wake_client(&self) -> Self::WakeClient {
        self.client.clone()
    }

    fn x_window(&self) -> xproto::Window {
        self.x_window
    }

    fn wake_refresh_loop(client: &Self::WakeClient, x_window: xproto::Window) {
        client.wake_refresh_loop(x_window);
    }
}

impl rwh::HasWindowHandle for RawWindow {
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let Some(non_zero) = NonZeroU32::new(self.window_id) else {
            log::error!("RawWindow.window_id zero when getting window handle.");
            return Err(rwh::HandleError::Unavailable);
        };
        let mut handle = rwh::XcbWindowHandle::new(non_zero);
        handle.visual_id = NonZeroU32::new(self.visual_id);
        Ok(unsafe { rwh::WindowHandle::borrow_raw(handle.into()) })
    }
}
impl rwh::HasDisplayHandle for RawWindow {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        let Some(non_zero) = NonNull::new(self.connection) else {
            log::error!("Null RawWindow.connection when getting display handle.");
            return Err(rwh::HandleError::Unavailable);
        };
        let handle = rwh::XcbDisplayHandle::new(Some(non_zero), self.screen_id as i32);
        Ok(unsafe { rwh::DisplayHandle::borrow_raw(handle.into()) })
    }
}

impl rwh::HasWindowHandle for X11Window {
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let Some(non_zero) = NonZeroU32::new(self.0.x_window) else {
            return Err(rwh::HandleError::Unavailable);
        };
        let handle = rwh::XcbWindowHandle::new(non_zero);
        Ok(unsafe { rwh::WindowHandle::borrow_raw(handle.into()) })
    }
}

impl rwh::HasDisplayHandle for X11Window {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        let connection =
            as_raw_xcb_connection::AsRawXcbConnection::as_raw_xcb_connection(&*self.0.xcb)
                as *mut _;
        let Some(non_zero) = NonNull::new(connection) else {
            return Err(rwh::HandleError::Unavailable);
        };
        let screen_id = {
            let state = self.0.state.borrow();
            u64::from(state.display.id()) as i32
        };
        let handle = rwh::XcbDisplayHandle::new(Some(non_zero), screen_id);
        Ok(unsafe { rwh::DisplayHandle::borrow_raw(handle.into()) })
    }
}

pub(crate) fn xcb_flush(xcb: &XCBConnection) {
    xcb.flush()
        .map_err(handle_connection_error)
        .context("X11 flush failed")
        .log_err();
}

pub(crate) fn check_reply<E, F, C>(
    failure_context: F,
    result: Result<VoidCookie<'_, C>, ConnectionError>,
) -> anyhow::Result<()>
where
    E: Display + Send + Sync + 'static,
    F: FnOnce() -> E,
    C: RequestConnection,
{
    result
        .map_err(handle_connection_error)
        .and_then(|response| response.check().map_err(|reply_error| anyhow!(reply_error)))
        .with_context(failure_context)
}

pub(crate) fn get_reply<E, F, C, O>(
    failure_context: F,
    result: Result<Cookie<'_, C, O>, ConnectionError>,
) -> anyhow::Result<O>
where
    E: Display + Send + Sync + 'static,
    F: FnOnce() -> E,
    C: RequestConnection,
    O: x11rb::x11_utils::TryParse,
{
    result
        .map_err(handle_connection_error)
        .and_then(|response| response.reply().map_err(|reply_error| anyhow!(reply_error)))
        .with_context(failure_context)
}

thread_local! {
    static URGENT_X11_WINDOWS: RefCell<Vec<(xproto::Window, Weak<XCBConnection>)>> =
        const { RefCell::new(Vec::new()) };
}

fn track_x11_urgency(x_window: xproto::Window, xcb: &Rc<XCBConnection>) {
    URGENT_X11_WINDOWS.with_borrow_mut(|windows| {
        windows.retain(|(id, conn)| *id != x_window && conn.strong_count() > 0);
        windows.push((x_window, Rc::downgrade(xcb)));
    });
}

fn untrack_x11_urgency(x_window: xproto::Window) {
    URGENT_X11_WINDOWS.with_borrow_mut(|windows| windows.retain(|(id, _)| *id != x_window));
}

pub(crate) fn cancel_x11_attention_for(x_window: xproto::Window) {
    let entry = URGENT_X11_WINDOWS.with_borrow_mut(|windows| {
        let pos = windows.iter().position(|(id, _)| *id == x_window)?;
        Some(windows.swap_remove(pos))
    });
    if let Some((x_window, weak_xcb)) = entry
        && let Some(xcb) = weak_xcb.upgrade()
    {
        set_wm_hints_urgency(&xcb, x_window, false);
    }
}

pub(crate) fn cancel_x11_attention() {
    let windows = URGENT_X11_WINDOWS.with_borrow_mut(std::mem::take);
    for (x_window, weak_xcb) in windows {
        if let Some(xcb) = weak_xcb.upgrade() {
            set_wm_hints_urgency(&xcb, x_window, false);
        }
    }
}

/// Sets or clears the ICCCM WM_HINTS urgency flag, preserving the other hints.
///
/// Clearing when the flag isn't set is skipped: writing it back would create a
/// WM_HINTS property on windows that never requested attention, and would add an
/// X round trip to every window state change.
fn set_wm_hints_urgency(xcb: &XCBConnection, x_window: xproto::Window, urgent: bool) {
    let mut hints = WmHints::new();
    match WmHints::get(xcb, x_window) {
        Ok(cookie) => match cookie.reply() {
            Ok(Some(existing_hints)) => hints = existing_hints,
            Ok(None) => {}
            Err(error) => {
                log::debug!("failed to read X11 WM_HINTS before setting urgency: {error}")
            }
        },
        Err(error) => {
            log::debug!("failed to request X11 WM_HINTS before setting urgency: {error}")
        }
    }

    if !urgent && !hints.urgent {
        return;
    }

    hints.urgent = urgent;
    check_reply(
        || "X11 ChangeProperty for WM_HINTS urgency failed.",
        hints.set(xcb, x_window),
    )
    .log_err();
    xcb_flush(xcb);
}

/// Convert X11 connection errors to `anyhow::Error` and panic for unrecoverable errors.
pub(crate) fn handle_connection_error(err: ConnectionError) -> anyhow::Error {
    match err {
        ConnectionError::UnknownError => anyhow!("X11 connection: Unknown error"),
        ConnectionError::UnsupportedExtension => anyhow!("X11 connection: Unsupported extension"),
        ConnectionError::MaximumRequestLengthExceeded => {
            anyhow!("X11 connection: Maximum request length exceeded")
        }
        ConnectionError::FdPassingFailed => {
            panic!("X11 connection: File descriptor passing failed")
        }
        ConnectionError::ParseError(parse_error) => {
            anyhow!(parse_error).context("Parse error in X11 response")
        }
        ConnectionError::InsufficientMemory => panic!("X11 connection: Insufficient memory"),
        ConnectionError::IoError(err) => anyhow!(err).context("X11 connection: IOError"),
        _ => anyhow!(err),
    }
}

impl X11WindowState {
    pub fn new(
        handle: AnyWindowHandle,
        client: X11ClientStatePtr,
        executor: ForegroundExecutor,
        gpu_context: gpui_renderer_wgpu::GpuContext,
        compositor_gpu: Option<CompositorGpuHint>,
        params: WindowParams,
        xcb: &Rc<XCBConnection>,
        client_side_decorations_supported: bool,
        x_main_screen_index: usize,
        x_window: xproto::Window,
        atoms: &XcbAtoms,
        scale_factor: f32,
        appearance: WindowAppearance,
        parent_window: Option<X11WindowStatePtr>,
        supports_xinput_gestures: bool,
        is_bgr: bool,
    ) -> anyhow::Result<Self> {
        // Native popups are not implemented on X11 yet. Rejecting lets callers fall back to
        // gpui's in-window popovers.
        if let WindowKind::AnchoredPopup(_) = params.kind {
            return Err(PopupNotSupportedError.into());
        }

        let x_screen_index = params
            .display_id
            .map_or(x_main_screen_index, |did| u64::from(did) as usize);

        let visual_set = find_visuals(xcb, x_screen_index);

        let compositing = compositing_manager_running(xcb, x_screen_index);
        let can_be_transparent = || {
            let gpu = gpu_context.borrow();
            let adapter = gpu.as_ref().map(|gpu| gpu.adapter.get_info());
            can_be_transparent(compositing, adapter.as_ref())
        };

        let mut bounds = params.bounds.to_device_pixels(scale_factor);
        if bounds.size.width.0 == 0 || bounds.size.height.0 == 0 {
            log::warn!(
                "Window bounds contain a zero value. height={}, width={}. Falling back to defaults.",
                bounds.size.height.0,
                bounds.size.width.0
            );
            bounds.size.width = 800.into();
            bounds.size.height = 600.into();
        }

        let destroy = || {
            check_reply(
                || "X11 DestroyWindow failed while setting up a window.",
                xcb.destroy_window(x_window),
            )
        };
        let open = |visual: Visual| -> anyhow::Result<WgpuRenderer> {
            log::info!("Using {:?}", visual);

            let colormap = if visual.colormap != 0 {
                visual.colormap
            } else {
                let id = xcb.generate_id()?;
                log::info!("Creating colormap {}", id);
                check_reply(
                    || format!("X11 CreateColormap failed. id: {}", id),
                    xcb.create_colormap(
                        xproto::ColormapAlloc::NONE,
                        id,
                        visual_set.root,
                        visual.id,
                    ),
                )?;
                id
            };

            let win_aux = xproto::CreateWindowAux::new()
                // https://stackoverflow.com/questions/43218127/x11-xlib-xcb-creating-a-window-requires-border-pixel-if-specifying-colormap-wh
                .border_pixel(visual_set.black_pixel)
                .colormap(colormap)
                .override_redirect((params.kind == WindowKind::PopUp) as u32)
                .event_mask(
                    xproto::EventMask::EXPOSURE
                        | xproto::EventMask::STRUCTURE_NOTIFY
                        | xproto::EventMask::FOCUS_CHANGE
                        | xproto::EventMask::KEY_PRESS
                        | xproto::EventMask::KEY_RELEASE
                        | xproto::EventMask::PROPERTY_CHANGE
                        | xproto::EventMask::VISIBILITY_CHANGE,
                );

            check_reply(
                || {
                    format!(
                        "X11 CreateWindow failed. depth: {}, x_window: {}, visual_set.root: {}, bounds.origin.x.0: {}, bounds.origin.y.0: {}, bounds.size.width.0: {}, bounds.size.height.0: {}",
                        visual.depth,
                        x_window,
                        visual_set.root,
                        bounds.origin.x.0,
                        bounds.origin.y.0,
                        bounds.size.width.0,
                        bounds.size.height.0
                    )
                },
                xcb.create_window(
                    visual.depth,
                    x_window,
                    visual_set.root,
                    bounds.origin.x.0 as i16,
                    bounds.origin.y.0 as i16,
                    bounds.size.width.0 as u16,
                    bounds.size.height.0 as u16,
                    0,
                    xproto::WindowClass::INPUT_OUTPUT,
                    visual.id,
                    &win_aux,
                ),
            )?;

            let renderer = maybe!({
                let raw_window = RawWindow {
                    connection: as_raw_xcb_connection::AsRawXcbConnection::as_raw_xcb_connection(
                        xcb,
                    ) as *mut _,
                    screen_id: x_screen_index,
                    window_id: x_window,
                    visual_id: visual.id,
                };
                let config = WgpuSurfaceConfig {
                    // Note: this has to be done after the GPU init, or otherwise
                    // the sizes are immediately invalidated.
                    size: query_render_extent(xcb, x_window)?,
                    // We set it to transparent by default, even if we have client-side
                    // decorations, since those seem to work on X11 even without `true` here.
                    // If the window appearance changes, then the renderer will get updated
                    // too
                    transparent: false,
                    preferred_present_mode: None,
                };
                WgpuRenderer::new(gpu_context.clone(), &raw_window, config, compositor_gpu)
            });
            if renderer.is_err() {
                destroy()?;
            }
            renderer
        };

        let transparent = can_be_transparent();
        let mut visual = pick_visual(&visual_set, transparent);
        let mut renderer = open(visual)?;
        // Only drawing into the first window finds the adapter for all of them. The adapter
        // stays, so another window of the right kind costs no second search.
        let transparent = if can_be_transparent() == transparent {
            transparent
        } else {
            drop(renderer);
            destroy()?;
            visual = pick_visual(&visual_set, !transparent);
            renderer = open(visual)?;
            !transparent
        };

        // Collect errors during setup, so that window can be destroyed on failure.
        let setup_result = maybe!({
            let pid = std::process::id();
            check_reply(
                || "X11 ChangeProperty for _NET_WM_PID failed.",
                xcb.change_property32(
                    xproto::PropMode::REPLACE,
                    x_window,
                    atoms._NET_WM_PID,
                    xproto::AtomEnum::CARDINAL,
                    &[pid],
                ),
            )?;

            let reply = get_reply(|| "X11 GetGeometry failed.", xcb.get_geometry(x_window))?;
            if reply.x == 0 && reply.y == 0 {
                bounds.origin.x.0 += 2;
                // Work around a bug where our rendered content appears
                // outside the window bounds when opened at the default position
                // (14px, 49px on X + Gnome + Ubuntu 22).
                let x = bounds.origin.x.0;
                let y = bounds.origin.y.0;
                check_reply(
                    || format!("X11 ConfigureWindow failed. x: {}, y: {}", x, y),
                    xcb.configure_window(x_window, &xproto::ConfigureWindowAux::new().x(x).y(y)),
                )?;
            }
            if let Some(titlebar) = params.titlebar
                && let Some(title) = titlebar.title
            {
                check_reply(
                    || "X11 ChangeProperty8 on WM_NAME failed.",
                    xcb.change_property8(
                        xproto::PropMode::REPLACE,
                        x_window,
                        xproto::AtomEnum::WM_NAME,
                        xproto::AtomEnum::STRING,
                        title.as_bytes(),
                    ),
                )?;
                check_reply(
                    || "X11 ChangeProperty8 on _NET_WM_NAME failed.",
                    xcb.change_property8(
                        xproto::PropMode::REPLACE,
                        x_window,
                        atoms._NET_WM_NAME,
                        atoms.UTF8_STRING,
                        title.as_bytes(),
                    ),
                )?;
            }

            if params.kind == WindowKind::PopUp {
                check_reply(
                    || "X11 ChangeProperty32 setting window type for pop-up failed.",
                    xcb.change_property32(
                        xproto::PropMode::REPLACE,
                        x_window,
                        atoms._NET_WM_WINDOW_TYPE,
                        xproto::AtomEnum::ATOM,
                        &[atoms._NET_WM_WINDOW_TYPE_NOTIFICATION],
                    ),
                )?;
            }

            if params.kind == WindowKind::Floating || params.kind == WindowKind::Dialog {
                if let Some(parent_window) = parent_window.as_ref().map(|w| w.x_window) {
                    // WM_TRANSIENT_FOR hint indicating the main application window. For floating windows, we set
                    // a parent window (WM_TRANSIENT_FOR) such that the window manager knows where to
                    // place the floating window in relation to the main window.
                    // https://specifications.freedesktop.org/wm-spec/1.4/ar01s05.html
                    check_reply(
                        || "X11 ChangeProperty32 setting WM_TRANSIENT_FOR for floating window failed.",
                        xcb.change_property32(
                            xproto::PropMode::REPLACE,
                            x_window,
                            atoms.WM_TRANSIENT_FOR,
                            xproto::AtomEnum::WINDOW,
                            &[parent_window],
                        ),
                    )?;
                }
            }

            let parent = if params.kind == WindowKind::Dialog
                && let Some(parent) = parent_window
            {
                parent.add_child(x_window);

                Some(parent)
            } else {
                None
            };

            if params.kind == WindowKind::Dialog {
                // _NET_WM_WINDOW_TYPE_DIALOG indicates that this is a dialog (floating) window
                // https://specifications.freedesktop.org/wm-spec/1.4/ar01s05.html
                check_reply(
                    || "X11 ChangeProperty32 setting window type for dialog window failed.",
                    xcb.change_property32(
                        xproto::PropMode::REPLACE,
                        x_window,
                        atoms._NET_WM_WINDOW_TYPE,
                        xproto::AtomEnum::ATOM,
                        &[atoms._NET_WM_WINDOW_TYPE_DIALOG],
                    ),
                )?;

                // We set the modal state for dialog windows, so that the window manager
                // can handle it appropriately (e.g., prevent interaction with the parent window
                // while the dialog is open).
                check_reply(
                    || "X11 ChangeProperty32 setting modal state for dialog window failed.",
                    xcb.change_property32(
                        xproto::PropMode::REPLACE,
                        x_window,
                        atoms._NET_WM_STATE,
                        xproto::AtomEnum::ATOM,
                        &[atoms._NET_WM_STATE_MODAL],
                    ),
                )?;
            }

            check_reply(
                || "X11 ChangeProperty32 setting protocols failed.",
                xcb.change_property32(
                    xproto::PropMode::REPLACE,
                    x_window,
                    atoms.WM_PROTOCOLS,
                    xproto::AtomEnum::ATOM,
                    &[atoms.WM_DELETE_WINDOW, atoms._NET_WM_SYNC_REQUEST],
                ),
            )?;

            get_reply(
                || "X11 sync protocol initialize failed.",
                sync::initialize(xcb, 3, 1),
            )?;
            let sync_request_counter = xcb.generate_id()?;
            check_reply(
                || "X11 sync CreateCounter failed.",
                sync::create_counter(xcb, sync_request_counter, sync::Int64 { lo: 0, hi: 0 }),
            )?;

            check_reply(
                || "X11 ChangeProperty32 setting sync request counter failed.",
                xcb.change_property32(
                    xproto::PropMode::REPLACE,
                    x_window,
                    atoms._NET_WM_SYNC_REQUEST_COUNTER,
                    xproto::AtomEnum::CARDINAL,
                    &[sync_request_counter],
                ),
            )?;

            let mut xi_event_mask = xinput::XIEventMask::MOTION
                | xinput::XIEventMask::BUTTON_PRESS
                | xinput::XIEventMask::BUTTON_RELEASE
                | xinput::XIEventMask::ENTER
                | xinput::XIEventMask::LEAVE;
            if supports_xinput_gestures {
                // x11rb 0.13 doesn't define XIEventMask constants for gesture
                // events, so we construct them from the event opcodes (each
                // XInput event type N maps to mask bit N).
                xi_event_mask |=
                    xinput::XIEventMask::from(1u32 << xinput::GESTURE_PINCH_BEGIN_EVENT)
                        | xinput::XIEventMask::from(1u32 << xinput::GESTURE_PINCH_UPDATE_EVENT)
                        | xinput::XIEventMask::from(1u32 << xinput::GESTURE_PINCH_END_EVENT);
            }
            check_reply(
                || "X11 XiSelectEvents failed.",
                xcb.xinput_xi_select_events(
                    x_window,
                    &[xinput::EventMask {
                        deviceid: XINPUT_ALL_DEVICE_GROUPS,
                        mask: vec![xi_event_mask],
                    }],
                ),
            )?;

            check_reply(
                || "X11 XiSelectEvents for device changes failed.",
                xcb.xinput_xi_select_events(
                    x_window,
                    &[xinput::EventMask {
                        deviceid: XINPUT_ALL_DEVICES,
                        mask: vec![
                            xinput::XIEventMask::HIERARCHY | xinput::XIEventMask::DEVICE_CHANGED,
                        ],
                    }],
                ),
            )?;

            xcb_flush(xcb);

            renderer.set_subpixel_layout(is_bgr);

            // Set max window size hints based on the GPU's maximum texture dimension.
            // This prevents the window from being resized larger than what the GPU can render.
            let max_texture_size = renderer.max_texture_size();
            let mut size_hints = WmSizeHints::new();
            let min_size = params
                .window_min_size
                .map(|size| scaled_min_size(size, scale_factor));
            size_hints.min_size =
                min_size.map(|size| limited_min_size(xcb, atoms, visual_set.root, x_window, size));
            size_hints.max_size = Some((max_texture_size as i32, max_texture_size as i32));
            if params.kind == WindowKind::Normal {
                // Without this hint the window manager places the window itself.
                size_hints.position = Some((
                    WmSizeHintsSpecification::UserSpecified,
                    bounds.origin.x.0,
                    bounds.origin.y.0,
                ));
            }
            check_reply(
                || {
                    format!(
                        "X11 change of WM_SIZE_HINTS failed. max_size: {:?}",
                        max_texture_size
                    )
                },
                size_hints.set_normal_hints(xcb, x_window),
            )?;

            if let Some(image) = params.icon {
                // https://specifications.freedesktop.org/wm-spec/1.4/ar01s05.html#id-1.6.13
                let property_size = 2 + (image.width() * image.height()) as usize;
                let mut property_data: Vec<u32> = Vec::with_capacity(property_size);
                property_data.push(image.width());
                property_data.push(image.height());
                property_data.extend(image.pixels().map(|px| {
                    let [r, g, b, a]: [u8; 4] = px.0;
                    u32::from_le_bytes([b, g, r, a])
                }));

                check_reply(
                    || "X11 ChangeProperty32 for _NET_ICON_NAME failed.",
                    xcb.change_property32(
                        xproto::PropMode::REPLACE,
                        x_window,
                        atoms._NET_WM_ICON,
                        xproto::AtomEnum::CARDINAL,
                        &property_data,
                    ),
                )?;
            }

            let display = Rc::new(X11Display::new(xcb, scale_factor, x_screen_index)?);

            Ok(Self {
                parent,
                children: FxHashSet::default(),
                client,
                executor,
                display,
                x_root_window: visual_set.root,
                x_screen_index,
                visual_id: visual.id,
                bounds: bounds.to_pixels(scale_factor),
                scale_factor,
                min_size,
                size_hints,
                renderer: Some(renderer),
                gpu_context,
                atoms: *atoms,
                input_handler: None,
                active: false,
                // The window is not mapped until the client sees `MapNotify`.
                visibility: WindowVisibility::Hidden,
                hovered: false,
                fullscreen: false,
                maximized_vertical: false,
                maximized_horizontal: false,
                appearance,
                handle,
                background_appearance: WindowBackgroundAppearance::Opaque,
                // The shadow and the round corners need a window that can be transparent.
                client_side_decorations_supported: client_side_decorations_supported && transparent,
                decorations: WindowDecorations::Server,
                last_insets: [0, 0, 0, 0],
                mapped: false,
                awaited_inset: None,
                appeared: params.kind != WindowKind::Normal,
                edge_constraints: None,
                accesskit_adapter: None,
                counter_id: sync_request_counter,
                last_sync_counter: None,
            })
        });

        if setup_result.is_err() {
            destroy()?;
            xcb_flush(xcb);
        }

        setup_result
    }

    fn content_size(&self) -> Size<Pixels> {
        self.bounds.size
    }

    /// Follows the window to a monitor with more or less room.
    fn limit_min_size(
        &mut self,
        xcb: &Rc<XCBConnection>,
        x_window: xproto::Window,
    ) -> anyhow::Result<()> {
        let Some(min_size) = self.min_size else {
            return Ok(());
        };
        let limited = limited_min_size(xcb, &self.atoms, self.x_root_window, x_window, min_size);
        if self.size_hints.min_size == Some(limited) {
            return Ok(());
        }
        self.size_hints.min_size = Some(limited);
        check_reply(
            || "X11 change of WM_SIZE_HINTS failed.",
            self.size_hints.set_normal_hints(xcb, x_window),
        )
    }
}

pub(crate) struct X11Window(pub X11WindowStatePtr);

impl Drop for X11Window {
    fn drop(&mut self) {
        untrack_x11_urgency(self.0.x_window);
        let mut state = self.0.state.borrow_mut();

        if let Some(parent) = state.parent.as_ref() {
            parent.state.borrow_mut().children.remove(&self.0.x_window);
        }

        // The renderer's GPU objects use the X connection, and a display mode switch closes the
        // connection once no window is left in the client's window map, so both go now.
        state.renderer.take();

        maybe!({
            check_reply(
                || "X11 DestroyWindow failure.",
                self.0.xcb.destroy_window(self.0.x_window),
            )?;
            xcb_flush(&self.0.xcb);

            anyhow::Ok(())
        })
        .log_err();
        let client = state.client.clone();
        let executor = state.executor.clone();
        drop(state);

        client.drop_window(self.0.x_window);
        let this_ptr = self.0.clone();
        executor.spawn(async move { this_ptr.close() }).detach();
    }
}

enum WmHintPropertyState {
    // Remove = 0,
    // Add = 1,
    Toggle = 2,
}

impl X11Window {
    pub fn new(
        handle: AnyWindowHandle,
        client: X11ClientStatePtr,
        executor: ForegroundExecutor,
        gpu_context: gpui_renderer_wgpu::GpuContext,
        compositor_gpu: Option<CompositorGpuHint>,
        params: WindowParams,
        xcb: &Rc<XCBConnection>,
        client_side_decorations_supported: bool,
        x_main_screen_index: usize,
        x_window: xproto::Window,
        atoms: &XcbAtoms,
        scale_factor: f32,
        appearance: WindowAppearance,
        parent_window: Option<X11WindowStatePtr>,
        supports_xinput_gestures: bool,
        is_bgr: bool,
    ) -> anyhow::Result<Self> {
        let ptr = X11WindowStatePtr {
            state: Rc::new(RefCell::new(X11WindowState::new(
                handle,
                client.clone(),
                executor,
                gpu_context,
                compositor_gpu,
                params,
                xcb,
                client_side_decorations_supported,
                x_main_screen_index,
                x_window,
                atoms,
                scale_factor,
                appearance,
                parent_window,
                supports_xinput_gestures,
                is_bgr,
            )?)),
            callbacks: Rc::new(RefCell::new(Callbacks::default())),
            client,
            demand: Rc::new(FrameDemand::default()),
            xcb: xcb.clone(),
            x_window,
        };

        let state = ptr.state.borrow_mut();
        ptr.set_wm_properties(state)?;

        Ok(Self(ptr))
    }

    fn set_wm_hints<C: Display + Send + Sync + 'static, F: FnOnce() -> C>(
        &self,
        failure_context: F,
        wm_hint_property_state: WmHintPropertyState,
        prop1: u32,
        prop2: u32,
    ) -> anyhow::Result<()> {
        let state = self.0.state.borrow();
        if !state.mapped {
            // A window manager reads the property when the window appears and
            // ignores requests before that.
            let states = [prop1, prop2];
            let count = if prop2 == 0 { 1 } else { 2 };
            return check_reply(
                failure_context,
                self.0.xcb.change_property32(
                    xproto::PropMode::APPEND,
                    self.0.x_window,
                    state.atoms._NET_WM_STATE,
                    xproto::AtomEnum::ATOM,
                    &states[..count],
                ),
            );
        }
        let message = ClientMessageEvent::new(
            32,
            self.0.x_window,
            state.atoms._NET_WM_STATE,
            [wm_hint_property_state as u32, prop1, prop2, 1, 0],
        );
        check_reply(
            failure_context,
            self.0.xcb.send_event(
                false,
                state.x_root_window,
                xproto::EventMask::SUBSTRUCTURE_REDIRECT | xproto::EventMask::SUBSTRUCTURE_NOTIFY,
                message,
            ),
        )?;
        xcb_flush(&self.0.xcb);
        Ok(())
    }

    fn get_root_position(
        &self,
        position: Point<Pixels>,
    ) -> anyhow::Result<TranslateCoordinatesReply> {
        let state = self.0.state.borrow();
        get_reply(
            || "X11 TranslateCoordinates failed.",
            self.0.xcb.translate_coordinates(
                self.0.x_window,
                state.x_root_window,
                (f32::from(position.x) * state.scale_factor) as i16,
                (f32::from(position.y) * state.scale_factor) as i16,
            ),
        )
    }

    fn send_moveresize(&self, flag: u32) -> anyhow::Result<()> {
        let state = self.0.state.borrow();

        check_reply(
            || "X11 UngrabPointer before move/resize of window failed.",
            self.0.xcb.ungrab_pointer(x11rb::CURRENT_TIME),
        )?;

        let pointer = get_reply(
            || "X11 QueryPointer before move/resize of window failed.",
            self.0.xcb.query_pointer(self.0.x_window),
        )?;
        let message = ClientMessageEvent::new(
            32,
            self.0.x_window,
            state.atoms._NET_WM_MOVERESIZE,
            [
                pointer.root_x as u32,
                pointer.root_y as u32,
                flag,
                0, // Left mouse button
                0,
            ],
        );
        check_reply(
            || "X11 SendEvent to move/resize window failed.",
            self.0.xcb.send_event(
                false,
                state.x_root_window,
                xproto::EventMask::SUBSTRUCTURE_REDIRECT | xproto::EventMask::SUBSTRUCTURE_NOTIFY,
                message,
            ),
        )?;

        xcb_flush(&self.0.xcb);
        Ok(())
    }
}

impl X11WindowStatePtr {
    pub fn should_close(&self) -> bool {
        let mut cb = self.callbacks.borrow_mut();
        if let Some(mut should_close) = cb.should_close.take() {
            let result = (should_close)();
            cb.should_close = Some(should_close);
            result
        } else {
            true
        }
    }

    pub fn property_notify(&self, event: xproto::PropertyNotifyEvent) -> anyhow::Result<()> {
        let state = self.state.borrow_mut();
        if event.atom == state.atoms._NET_WM_STATE {
            let was_fullscreen = state.fullscreen;
            self.set_wm_properties(state)?;
            if self.state.borrow().fullscreen != was_fullscreen {
                self.notify_resize();
            }
        } else if event.atom == state.atoms._GTK_EDGE_CONSTRAINTS {
            self.set_edge_constraints(state)?;
        }
        Ok(())
    }

    fn set_edge_constraints(
        &self,
        mut state: std::cell::RefMut<X11WindowState>,
    ) -> anyhow::Result<()> {
        let reply = get_reply(
            || "X11 GetProperty for _GTK_EDGE_CONSTRAINTS failed.",
            self.xcb.get_property(
                false,
                self.x_window,
                state.atoms._GTK_EDGE_CONSTRAINTS,
                xproto::AtomEnum::CARDINAL,
                0,
                4,
            ),
        )?;

        if reply.value_len != 0 {
            if let Ok(bytes) = reply.value[0..4].try_into() {
                let atom = u32::from_ne_bytes(bytes);
                let edge_constraints = EdgeConstraints::from_atom(atom);
                state.edge_constraints.replace(edge_constraints);
            } else {
                log::error!("Failed to parse GTK_EDGE_CONSTRAINTS");
            }
        }

        Ok(())
    }

    fn set_wm_properties(
        &self,
        mut state: std::cell::RefMut<X11WindowState>,
    ) -> anyhow::Result<()> {
        let reply = get_reply(
            || "X11 GetProperty for _NET_WM_STATE failed.",
            self.xcb.get_property(
                false,
                self.x_window,
                state.atoms._NET_WM_STATE,
                xproto::AtomEnum::ATOM,
                0,
                u32::MAX,
            ),
        )?;

        let atoms = reply
            .value
            .chunks_exact(4)
            .map(|chunk| u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));

        let was_active = state.active;
        let was_maximized = state.is_maximized();
        state.active = false;
        state.fullscreen = false;
        state.maximized_vertical = false;
        state.maximized_horizontal = false;

        for atom in atoms {
            if atom == state.atoms._NET_WM_STATE_FOCUSED {
                state.active = true;
            } else if atom == state.atoms._NET_WM_STATE_FULLSCREEN {
                state.fullscreen = true;
            } else if atom == state.atoms._NET_WM_STATE_MAXIMIZED_VERT {
                state.maximized_vertical = true;
            } else if atom == state.atoms._NET_WM_STATE_MAXIMIZED_HORZ {
                state.maximized_horizontal = true;
            }
        }

        // The urgency hint has no withdrawal signal of its own; ICCCM leaves that to
        // the client, and focus is the conventional means for the user to zero it.
        if state.active && !was_active {
            set_wm_hints_urgency(&self.xcb, self.x_window, false);
            untrack_x11_urgency(self.x_window);
        }

        // Maximized changes without a geometry change get no ConfigureNotify, so report them as a move.
        let maximized_changed = state.is_maximized() != was_maximized;
        drop(state);
        if maximized_changed {
            let callback = self.callbacks.borrow_mut().moved.take();
            if let Some(mut fun) = callback {
                fun();
                self.callbacks.borrow_mut().moved = Some(fun);
            }
        }

        Ok(())
    }

    pub fn add_child(&self, child: xproto::Window) {
        let mut state = self.state.borrow_mut();
        state.children.insert(child);
    }

    pub fn is_blocked(&self) -> bool {
        let state = self.state.borrow();
        !state.children.is_empty()
    }

    pub fn close(&self) {
        untrack_x11_urgency(self.x_window);
        let state = self.state.borrow();
        let client = state.client.clone();
        let children = state.children.clone();
        drop(state);

        if let Some(client) = client.get_client() {
            for child in children {
                if let Some(child_window) = client.get_window(child) {
                    child_window.close();
                }
            }
        }

        let mut callbacks = self.callbacks.borrow_mut();
        if let Some(fun) = callbacks.close.take() {
            fun()
        }
    }

    pub(crate) fn schedule_frame(&self) {
        self.demand.wake();
        self.client.wake_refresh_loop(self.x_window);
    }

    pub(crate) fn begin_frame(&self) {
        self.demand.begin_frame();
    }

    pub(crate) fn should_park_after_frame(&self) -> bool {
        self.demand.should_park_after_frame()
    }

    pub(crate) fn has_pending_wake(&self) -> bool {
        self.demand.has_pending_wake()
    }

    pub(crate) fn did_park(&self) {
        self.demand.did_park();
    }

    pub fn refresh(&self, mut request_frame_options: RequestFrameOptions) {
        let callback = self.callbacks.borrow_mut().request_frame.take();
        if let Some(mut fun) = callback {
            // Expose events can present a frame before the refresh timer runs,
            // so every frame request must rebuild stale atlas references after recovery
            // or retry presentation after a failed draw.
            request_frame_options.force_render |= self.demand.take_force_render();
            request_frame_options.require_presentation |= self.demand.take_require_presentation();
            fun(request_frame_options);
            self.callbacks.borrow_mut().request_frame = Some(fun);
        }
    }

    pub fn handle_input(&self, input: PlatformInput) {
        if self.is_blocked() {
            return;
        }
        let callback = self.callbacks.borrow_mut().input.take();
        if let Some(mut fun) = callback {
            let result = fun(input.clone());
            self.callbacks.borrow_mut().input = Some(fun);
            if !result.propagate {
                return;
            }
        }
        if let PlatformInput::KeyDown(event) = input {
            // only allow shift modifier when inserting text
            if event.keystroke.modifiers.is_subset_of(&Modifiers::shift()) {
                let mut state = self.state.borrow_mut();
                if let Some(mut input_handler) = state.input_handler.take() {
                    if let Some(key_char) = &event.keystroke.key_char {
                        drop(state);
                        input_handler.replace_text_in_range(None, key_char);
                        state = self.state.borrow_mut();
                    }
                    state.input_handler = Some(input_handler);
                }
            }
        }
    }

    pub fn handle_ime_commit(&self, text: String) {
        if self.is_blocked() {
            return;
        }
        let mut state = self.state.borrow_mut();
        if let Some(mut input_handler) = state.input_handler.take() {
            drop(state);
            input_handler.replace_text_in_range(None, &text);
            let mut state = self.state.borrow_mut();
            state.input_handler = Some(input_handler);
        }
    }

    pub fn handle_ime_preedit(&self, text: String) {
        if self.is_blocked() {
            return;
        }
        let mut state = self.state.borrow_mut();
        if let Some(mut input_handler) = state.input_handler.take() {
            drop(state);
            show_preedit(&mut input_handler, &text);
            let mut state = self.state.borrow_mut();
            state.input_handler = Some(input_handler);
        }
    }

    pub fn handle_ime_unmark(&self) {
        if self.is_blocked() {
            return;
        }
        let mut state = self.state.borrow_mut();
        if let Some(mut input_handler) = state.input_handler.take() {
            drop(state);
            input_handler.unmark_text();
            let mut state = self.state.borrow_mut();
            state.input_handler = Some(input_handler);
        }
    }

    pub fn handle_ime_delete(&self) {
        if self.is_blocked() {
            return;
        }
        let mut state = self.state.borrow_mut();
        if let Some(mut input_handler) = state.input_handler.take() {
            drop(state);
            if let Some(marked) = input_handler.marked_text_range() {
                input_handler.replace_text_in_range(Some(marked), "");
            }
            let mut state = self.state.borrow_mut();
            state.input_handler = Some(input_handler);
        }
    }

    pub fn get_ime_area(&self) -> Option<Bounds<ScaledPixels>> {
        let mut state = self.state.borrow_mut();
        let scale_factor = state.scale_factor;
        let mut bounds: Option<Bounds<Pixels>> = None;
        if let Some(mut input_handler) = state.input_handler.take() {
            drop(state);
            if let Some(selection) = input_handler.selected_text_range(true) {
                bounds = input_handler.bounds_for_range(selection.range);
            }
            let mut state = self.state.borrow_mut();
            state.input_handler = Some(input_handler);
        };
        bounds.map(|b| b.scale(scale_factor))
    }

    pub fn set_bounds(&self, bounds: Bounds<i32>) -> anyhow::Result<()> {
        let (is_resize, content_size, scale_factor) = {
            let mut state = self.state.borrow_mut();
            let bounds = bounds.map(|f| px(f as f32 / state.scale_factor));

            let is_resize = bounds.size.width != state.bounds.size.width
                || bounds.size.height != state.bounds.size.height;

            // If it's a resize event (only width/height changed), we ignore `bounds.origin`
            // because it contains wrong values.
            if is_resize {
                state.bounds.size = bounds.size;
            } else {
                state.bounds = bounds;
            }

            state.limit_min_size(&self.xcb, self.x_window)?;

            let gpu_size = query_render_extent(&self.xcb, self.x_window)?;
            if let Some(renderer) = &mut state.renderer {
                renderer.update_drawable_size(gpu_size);
            }
            let result = (is_resize, state.content_size(), state.scale_factor);
            if let Some(value) = state.last_sync_counter.take() {
                check_reply(
                    || "X11 sync SetCounter failed.",
                    sync::set_counter(&self.xcb, state.counter_id, value),
                )?;
            }
            result
        };

        let mut callbacks = self.callbacks.borrow_mut();
        if let Some(ref mut fun) = callbacks.resize {
            fun(content_size, scale_factor)
        }

        if !is_resize && let Some(ref mut fun) = callbacks.moved {
            fun();
        }

        Ok(())
    }

    fn notify_resize(&self) {
        let (content_size, scale_factor) = {
            let state = self.state.borrow();
            (state.content_size(), state.scale_factor)
        };
        let callback = self.callbacks.borrow_mut().resize.take();
        if let Some(mut fun) = callback {
            fun(content_size, scale_factor);
            self.callbacks.borrow_mut().resize = Some(fun);
        }
    }

    pub fn set_active(&self, focus: bool) {
        let callback = self.callbacks.borrow_mut().active_status_change.take();
        if let Some(mut fun) = callback {
            fun(focus);
            self.callbacks.borrow_mut().active_status_change = Some(fun);
        }
        if let Some(adapter) = self.state.borrow_mut().accesskit_adapter.as_mut() {
            adapter.update_window_focus_state(focus);
        }
    }

    pub fn set_hovered(&self, focus: bool) {
        let callback = self.callbacks.borrow_mut().hovered_status_change.take();
        if let Some(mut fun) = callback {
            fun(focus);
            self.callbacks.borrow_mut().hovered_status_change = Some(fun);
        }
    }

    /// The opening bounds are the visible frame. The window manager keeps that
    /// frame when the shadow is announced after it took over the window, but
    /// cuts the shadow out of the window when it reads the shadow at takeover.
    /// It has read the window's properties once the window is mapped.
    pub fn set_appeared(&self) {
        let awaited = {
            let mut state = self.state.borrow_mut();
            state.appeared = true;
            state.awaited_inset.take()
        };
        if let Some(inset) = awaited {
            self.set_client_inset(inset);
        }
    }

    fn set_client_inset(&self, inset: Pixels) {
        let mut state = self.state.borrow_mut();
        if !state.appeared {
            state.awaited_inset = Some(inset);
            return;
        }

        let dp = (f32::from(inset) * state.scale_factor) as u32;

        let insets = if state.fullscreen {
            [0, 0, 0, 0]
        } else if let Some(edge_constraints) = &state.edge_constraints {
            let left = if edge_constraints.left_tiled { 0 } else { dp };
            let top = if edge_constraints.top_tiled { 0 } else { dp };
            let right = if edge_constraints.right_tiled { 0 } else { dp };
            let bottom = if edge_constraints.bottom_tiled { 0 } else { dp };

            [left, right, top, bottom]
        } else {
            let (left, right) = if state.maximized_horizontal {
                (0, 0)
            } else {
                (dp, dp)
            };
            let (top, bottom) = if state.maximized_vertical {
                (0, 0)
            } else {
                (dp, dp)
            };
            [left, right, top, bottom]
        };

        if state.last_insets != insets {
            state.last_insets = insets;

            check_reply(
                || "X11 ChangeProperty for _GTK_FRAME_EXTENTS failed.",
                self.xcb.change_property(
                    xproto::PropMode::REPLACE,
                    self.x_window,
                    state.atoms._GTK_FRAME_EXTENTS,
                    xproto::AtomEnum::CARDINAL,
                    size_of::<u32>() as u8 * 8,
                    4,
                    bytemuck::cast_slice::<u32, u8>(&insets),
                ),
            )
            .log_err();
        }
    }

    pub fn set_visibility(&self, visibility: WindowVisibility) {
        if std::mem::replace(&mut self.state.borrow_mut().visibility, visibility) == visibility {
            return;
        }
        let callback = self.callbacks.borrow_mut().visibility_change.take();
        if let Some(mut fun) = callback {
            fun(visibility);
            self.callbacks.borrow_mut().visibility_change = Some(fun);
        }
    }

    pub fn set_appearance(&mut self, appearance: WindowAppearance) {
        let mut state = self.state.borrow_mut();
        state.appearance = appearance;
        state.update_transparency();
        state.appearance = appearance;
        drop(state);
        let callback = self.callbacks.borrow_mut().appearance_changed.take();
        if let Some(mut fun) = callback {
            fun();
            self.callbacks.borrow_mut().appearance_changed = Some(fun);
        }
    }

    pub fn set_button_layout(&self) {
        let callback = self.callbacks.borrow_mut().button_layout_changed.take();
        if let Some(mut fun) = callback {
            fun();
            self.callbacks.borrow_mut().button_layout_changed = Some(fun);
        }
    }
}

impl PlatformWindow for X11Window {
    fn bounds(&self) -> Bounds<Pixels> {
        self.0.state.borrow().bounds
    }

    fn is_maximized(&self) -> bool {
        self.0.state.borrow().is_maximized()
    }

    fn window_bounds(&self) -> WindowBounds {
        let state = self.0.state.borrow();
        if state.fullscreen {
            WindowBounds::Fullscreen(state.bounds)
        } else {
            drop(state);
            self.inner_window_bounds()
        }
    }

    fn inner_window_bounds(&self) -> WindowBounds {
        let state = self.0.state.borrow();
        if self.is_maximized() {
            WindowBounds::Maximized(state.bounds)
        } else {
            let mut bounds = state.bounds;
            // A resize event carries no usable origin.
            if let Some(origin) = self.get_root_position(Point::default()).log_err() {
                bounds.origin = point(
                    px(f32::from(origin.dst_x) / state.scale_factor),
                    px(f32::from(origin.dst_y) / state.scale_factor),
                );
            }
            let [left, right, top, bottom] = state.last_insets;

            let [left, right, top, bottom] = [
                px((left as f32) / state.scale_factor),
                px((right as f32) / state.scale_factor),
                px((top as f32) / state.scale_factor),
                px((bottom as f32) / state.scale_factor),
            ];

            bounds.origin.x += left;
            bounds.origin.y += top;
            bounds.size.width -= left + right;
            bounds.size.height -= top + bottom;

            WindowBounds::Windowed(bounds)
        }
    }

    fn content_size(&self) -> Size<Pixels> {
        // After the wgpu migration, X11WindowState::content_size() returns logical pixels
        // (bounds.size is already divided by scale_factor in set_bounds), so no further
        // division is needed here. This matches the Wayland implementation.
        self.0.state.borrow().content_size()
    }

    fn resize(&mut self, size: Size<Pixels>) {
        let state = self.0.state.borrow();
        let size = size.to_device_pixels(state.scale_factor);
        let width = size.width.0 as u32;
        let height = size.height.0 as u32;

        check_reply(
            || {
                format!(
                    "X11 ConfigureWindow failed. width: {}, height: {}",
                    width, height
                )
            },
            self.0.xcb.configure_window(
                self.0.x_window,
                &xproto::ConfigureWindowAux::new()
                    .width(width)
                    .height(height),
            ),
        )
        .log_err();
        xcb_flush(&self.0.xcb);
    }

    fn scale_factor(&self) -> f32 {
        self.0.state.borrow().scale_factor
    }

    fn appearance(&self) -> WindowAppearance {
        self.0.state.borrow().appearance
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(self.0.state.borrow().display.clone())
    }

    fn mouse_position(&self) -> Point<Pixels> {
        get_reply(
            || "X11 QueryPointer failed.",
            self.0.xcb.query_pointer(self.0.x_window),
        )
        .log_err()
        .map_or(Point::new(Pixels::ZERO, Pixels::ZERO), |reply| {
            let scale_factor = self.0.state.borrow().scale_factor;
            Point::new(
                px(reply.win_x as f32 / scale_factor),
                px(reply.win_y as f32 / scale_factor),
            )
        })
    }

    fn modifiers(&self) -> Modifiers {
        self.0
            .state
            .borrow()
            .client
            .get_client()
            .map(|client| client.0.borrow().modifiers)
            .unwrap_or_default()
    }

    fn capslock(&self) -> gpui::Capslock {
        self.0
            .state
            .borrow()
            .client
            .get_client()
            .map(|client| client.0.borrow().capslock)
            .unwrap_or_default()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.0.state.borrow_mut().input_handler = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.0.state.borrow_mut().input_handler.take()
    }

    fn prompt(
        &self,
        _level: PromptLevel,
        _msg: &str,
        _detail: Option<&str>,
        _answers: &[PromptButton],
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        None
    }

    fn activate(&self) {
        let data = [1, xproto::Time::CURRENT_TIME.into(), 0, 0, 0];
        let message = xproto::ClientMessageEvent::new(
            32,
            self.0.x_window,
            self.0.state.borrow().atoms._NET_ACTIVE_WINDOW,
            data,
        );
        self.0
            .xcb
            .send_event(
                false,
                self.0.state.borrow().x_root_window,
                xproto::EventMask::SUBSTRUCTURE_REDIRECT | xproto::EventMask::SUBSTRUCTURE_NOTIFY,
                message,
            )
            .log_err();
        xcb_flush(&self.0.xcb);
    }

    fn request_attention(&self) {
        if self.is_active() {
            return;
        }

        set_wm_hints_urgency(&self.0.xcb, self.0.x_window, true);
        track_x11_urgency(self.0.x_window, &self.0.xcb);
    }

    fn is_active(&self) -> bool {
        self.0.state.borrow().active
    }

    fn visibility(&self) -> WindowVisibility {
        self.0.state.borrow().visibility
    }

    fn is_hovered(&self) -> bool {
        self.0.state.borrow().hovered
    }

    fn set_title(&mut self, title: &str) {
        check_reply(
            || "X11 ChangeProperty8 on WM_NAME failed.",
            self.0.xcb.change_property8(
                xproto::PropMode::REPLACE,
                self.0.x_window,
                xproto::AtomEnum::WM_NAME,
                xproto::AtomEnum::STRING,
                title.as_bytes(),
            ),
        )
        .log_err();

        check_reply(
            || "X11 ChangeProperty8 on _NET_WM_NAME failed.",
            self.0.xcb.change_property8(
                xproto::PropMode::REPLACE,
                self.0.x_window,
                self.0.state.borrow().atoms._NET_WM_NAME,
                self.0.state.borrow().atoms.UTF8_STRING,
                title.as_bytes(),
            ),
        )
        .log_err();
        xcb_flush(&self.0.xcb);
    }

    fn set_app_id(&mut self, app_id: &str) {
        let mut data = Vec::with_capacity(app_id.len() * 2 + 2);
        data.extend(app_id.bytes()); // instance https://unix.stackexchange.com/a/494170
        data.push(b'\0');
        data.extend(app_id.bytes()); // class
        data.push(b'\0');

        check_reply(
            || "X11 ChangeProperty8 for WM_CLASS failed.",
            self.0.xcb.change_property8(
                xproto::PropMode::REPLACE,
                self.0.x_window,
                xproto::AtomEnum::WM_CLASS,
                xproto::AtomEnum::STRING,
                &data,
            ),
        )
        .log_err();
    }

    fn map_window(&mut self) -> anyhow::Result<()> {
        check_reply(
            || "X11 MapWindow failed.",
            self.0.xcb.map_window(self.0.x_window),
        )?;
        self.0.state.borrow_mut().mapped = true;
        Ok(())
    }

    fn set_background_appearance(&self, background_appearance: WindowBackgroundAppearance) {
        let mut state = self.0.state.borrow_mut();
        state.background_appearance = background_appearance;
        state.update_transparency();
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.0.state.borrow().background_appearance
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        self.0
            .state
            .borrow()
            .client
            .get_client()
            .map(|client| {
                let state = client.0.borrow();
                state
                    .gpu_context
                    .borrow()
                    .as_ref()
                    .is_some_and(|ctx| ctx.supports_dual_source_blending())
            })
            .unwrap_or_default()
    }

    fn minimize(&self) {
        let state = self.0.state.borrow();
        const WINDOW_ICONIC_STATE: u32 = 3;
        let message = ClientMessageEvent::new(
            32,
            self.0.x_window,
            state.atoms.WM_CHANGE_STATE,
            [WINDOW_ICONIC_STATE, 0, 0, 0, 0],
        );
        check_reply(
            || "X11 SendEvent to minimize window failed.",
            self.0.xcb.send_event(
                false,
                state.x_root_window,
                xproto::EventMask::SUBSTRUCTURE_REDIRECT | xproto::EventMask::SUBSTRUCTURE_NOTIFY,
                message,
            ),
        )
        .log_err();
    }

    fn zoom(&self) {
        let state = self.0.state.borrow();
        self.set_wm_hints(
            || "X11 SendEvent to maximize a window failed.",
            WmHintPropertyState::Toggle,
            state.atoms._NET_WM_STATE_MAXIMIZED_VERT,
            state.atoms._NET_WM_STATE_MAXIMIZED_HORZ,
        )
        .log_err();
    }

    fn toggle_fullscreen(&self) {
        let state = self.0.state.borrow();
        self.set_wm_hints(
            || "X11 SendEvent to fullscreen a window failed.",
            WmHintPropertyState::Toggle,
            state.atoms._NET_WM_STATE_FULLSCREEN,
            xproto::AtomEnum::NONE.into(),
        )
        .log_err();
    }

    fn is_fullscreen(&self) -> bool {
        self.0.state.borrow().fullscreen
    }

    fn frame_waker(&self) -> Option<Rc<dyn Fn()>> {
        Some(window_frame_waker(&self.0))
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.0.callbacks.borrow_mut().request_frame = Some(callback);
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> gpui::DispatchEventResult>) {
        self.0.callbacks.borrow_mut().input = Some(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.callbacks.borrow_mut().active_status_change = Some(callback);
    }

    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        self.0.callbacks.borrow_mut().visibility_change = Some(callback);
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.callbacks.borrow_mut().hovered_status_change = Some(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.0.callbacks.borrow_mut().resize = Some(callback);
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.borrow_mut().moved = Some(callback);
    }

    // A GPUI display on X11 is an X screen, which spans every monitor, and a
    // window never changes screen.
    fn on_display_changed(&self, _callback: Box<dyn FnMut()>) {}

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.0.callbacks.borrow_mut().should_close = Some(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.0.callbacks.borrow_mut().close = Some(callback);
    }

    fn on_hit_test_window_control(&self, _callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.borrow_mut().appearance_changed = Some(callback);
    }

    fn on_button_layout_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.callbacks.borrow_mut().button_layout_changed = Some(callback);
    }

    fn draw(&self, scene: &Scene) {
        let outcome = {
            let mut inner = self.0.state.borrow_mut();
            let inner = &mut *inner;
            let Some(renderer) = &mut inner.renderer else {
                return;
            };

            if renderer.device_lost() {
                let raw_window = RawWindow {
                    connection: as_raw_xcb_connection::AsRawXcbConnection::as_raw_xcb_connection(
                        &*self.0.xcb,
                    ) as *mut _,
                    screen_id: inner.x_screen_index,
                    window_id: self.0.x_window,
                    visual_id: inner.visual_id,
                };
                if let Err(err) =
                    graphics_fallback::recover(renderer, &inner.gpu_context, &raw_window)
                {
                    log::warn!("GPU recovery failed, will retry on next frame: {err}");
                }
                DrawOutcome::DeviceLost
            } else {
                let presented = renderer.draw(scene);
                let needs_redraw = renderer.needs_redraw() || renderer.device_lost();
                if presented {
                    DrawOutcome::Presented { needs_redraw }
                } else {
                    DrawOutcome::DrawFailed { needs_redraw }
                }
            }
        };

        self.0
            .demand
            .complete_draw(outcome, || self.0.schedule_frame());
    }

    fn schedule_frame(&self) {
        self.0.schedule_frame();
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.0
            .state
            .borrow()
            .renderer
            .as_ref()
            .expect("the renderer is only taken when the window is dropped")
            .sprite_atlas()
            .clone()
    }

    fn show_window_menu(&self, position: Point<Pixels>) {
        let state = self.0.state.borrow();

        check_reply(
            || "X11 UngrabPointer failed.",
            self.0.xcb.ungrab_pointer(x11rb::CURRENT_TIME),
        )
        .log_err();

        let Some(coords) = self.get_root_position(position).log_err() else {
            return;
        };
        let message = ClientMessageEvent::new(
            32,
            self.0.x_window,
            state.atoms._GTK_SHOW_WINDOW_MENU,
            [
                XINPUT_ALL_DEVICE_GROUPS as u32,
                coords.dst_x as u32,
                coords.dst_y as u32,
                0,
                0,
            ],
        );
        check_reply(
            || "X11 SendEvent to show window menu failed.",
            self.0.xcb.send_event(
                false,
                state.x_root_window,
                xproto::EventMask::SUBSTRUCTURE_REDIRECT | xproto::EventMask::SUBSTRUCTURE_NOTIFY,
                message,
            ),
        )
        .log_err();
    }

    fn start_window_move(&self) {
        const MOVERESIZE_MOVE: u32 = 8;
        self.send_moveresize(MOVERESIZE_MOVE).log_err();
    }

    fn start_window_resize(&self, edge: ResizeEdge) {
        self.send_moveresize(resize_edge_to_moveresize(edge))
            .log_err();
    }

    fn window_decorations(&self) -> gpui::Decorations {
        let state = self.0.state.borrow();

        // Client window decorations require a window that can be transparent
        if !state.client_side_decorations_supported {
            return Decorations::Server;
        }

        match state.decorations {
            WindowDecorations::Server => Decorations::Server,
            WindowDecorations::Client => {
                let tiling = if state.fullscreen {
                    Tiling::tiled()
                } else if let Some(edge_constraints) = &state.edge_constraints {
                    edge_constraints.to_tiling()
                } else {
                    // https://source.chromium.org/chromium/chromium/src/+/main:ui/ozone/platform/x11/x11_window.cc;l=2519;drc=1f14cc876cc5bf899d13284a12c451498219bb2d
                    Tiling {
                        top: state.maximized_vertical,
                        bottom: state.maximized_vertical,
                        left: state.maximized_horizontal,
                        right: state.maximized_horizontal,
                    }
                };
                Decorations::Client { tiling }
            }
        }
    }

    fn set_client_inset(&self, inset: Pixels) {
        self.0.set_client_inset(inset);
    }

    fn request_decorations(&self, mut decorations: gpui::WindowDecorations) {
        let mut state = self.0.state.borrow_mut();

        if matches!(decorations, gpui::WindowDecorations::Client)
            && !state.client_side_decorations_supported
        {
            log::info!(
                "x11: no transparent windows, falling back to server-side window decorations"
            );
            decorations = gpui::WindowDecorations::Server;
        }

        // https://github.com/rust-windowing/winit/blob/master/src/platform_impl/linux/x11/util/hint.rs#L53-L87
        let hints_data: [u32; 5] = match decorations {
            WindowDecorations::Server => [1 << 1, 0, 1, 0, 0],
            WindowDecorations::Client => [1 << 1, 0, 0, 0, 0],
        };

        let success = check_reply(
            || "X11 ChangeProperty for _MOTIF_WM_HINTS failed.",
            self.0.xcb.change_property(
                xproto::PropMode::REPLACE,
                self.0.x_window,
                state.atoms._MOTIF_WM_HINTS,
                state.atoms._MOTIF_WM_HINTS,
                size_of::<u32>() as u8 * 8,
                5,
                bytemuck::cast_slice::<u32, u8>(&hints_data),
            ),
        )
        .log_err();

        let Some(()) = success else {
            return;
        };

        match decorations {
            WindowDecorations::Server => {
                state.decorations = WindowDecorations::Server;
                state.update_transparency();
            }
            WindowDecorations::Client => {
                state.decorations = WindowDecorations::Client;
                state.update_transparency();
            }
        }

        drop(state);
        let mut callbacks = self.0.callbacks.borrow_mut();
        if let Some(appearance_changed) = callbacks.appearance_changed.as_mut() {
            appearance_changed();
        }
    }

    fn update_ime_position(&self, bounds: Bounds<Pixels>) {
        let state = self.0.state.borrow();
        let client = state.client.clone();
        drop(state);
        client.update_ime_position(bounds);
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.0.state.borrow().renderer.as_ref()?.gpu_specs()
    }

    fn play_system_bell(&self) {
        // Volume 0% means don't increase or decrease from system volume
        let _ = self.0.xcb.bell(0);
    }

    fn a11y_init(&self, callbacks: gpui::A11yCallbacks) {
        let activation_handler = TrivialActivationHandler {
            callback: callbacks.activation,
        };
        let action_handler = TrivialActionHandler(callbacks.action);
        let deactivation_handler = TrivialDeactivationHandler {
            callback: callbacks.deactivation,
        };

        let adapter =
            accesskit_unix::Adapter::new(activation_handler, action_handler, deactivation_handler);

        self.0.state.borrow_mut().accesskit_adapter = Some(adapter);
    }

    fn a11y_tree_update(&self, tree_update: accesskit::TreeUpdate) {
        let mut state = self.0.state.borrow_mut();
        if let Some(adapter) = state.accesskit_adapter.as_mut() {
            adapter.update_if_active(|| tree_update);
        }
    }

    fn a11y_update_window_bounds(&self) {
        let mut state = self.0.state.borrow_mut();
        let scale = state.scale_factor;
        let bounds = state.bounds;
        let [left, right, top, bottom] = state.last_insets;

        let x = f32::from(bounds.origin.x);
        let y = f32::from(bounds.origin.y);
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);

        let outer = accesskit::Rect {
            x0: (x * scale) as f64,
            y0: (y * scale) as f64,
            x1: ((x + width) * scale) as f64,
            y1: ((y + height) * scale) as f64,
        };

        let inner = accesskit::Rect {
            x0: (x * scale) as f64 + left as f64,
            y0: (y * scale) as f64 + top as f64,
            x1: ((x + width) * scale) as f64 - right as f64,
            y1: ((y + height) * scale) as f64 - bottom as f64,
        };

        if let Some(adapter) = state.accesskit_adapter.as_mut() {
            adapter.set_root_window_bounds(outer, inner);
        }
    }
}

struct TrivialActivationHandler {
    callback: Box<dyn Fn() -> Option<accesskit::TreeUpdate> + Send + 'static>,
}

impl accesskit::ActivationHandler for TrivialActivationHandler {
    fn request_initial_tree(&mut self) -> Option<accesskit::TreeUpdate> {
        (self.callback)()
    }
}

struct TrivialActionHandler(Box<dyn Fn(accesskit::ActionRequest) + Send + 'static>);

impl accesskit::ActionHandler for TrivialActionHandler {
    fn do_action(&mut self, request: accesskit::ActionRequest) {
        (self.0)(request);
    }
}

struct TrivialDeactivationHandler {
    callback: Box<dyn Fn() + Send + 'static>,
}

impl accesskit::DeactivationHandler for TrivialDeactivationHandler {
    fn deactivate_accessibility(&mut self) {
        (self.callback)();
    }
}

/// An empty preedit can arrive after a press has ended the composition. The field may have a
/// selection by then, which replacing it with nothing would delete. GPUI #944.
fn show_preedit(input_handler: &mut PlatformInputHandler, text: &str) {
    if !text.is_empty() || input_handler.marked_text_range().is_some() {
        input_handler.replace_and_mark_text_in_range(None, text, None);
    }
}

fn scaled_min_size(size: Size<Pixels>, scale_factor: f32) -> (i32, i32) {
    let min_size = size.to_device_pixels(scale_factor);
    (min_size.width.0, min_size.height.0)
}

/// `min_size`, or the room the window's monitor has when that is less. A larger minimum would keep
/// a part of the window out of reach.
fn limited_min_size(
    xcb: &XCBConnection,
    atoms: &XcbAtoms,
    root: xproto::Window,
    x_window: xproto::Window,
    min_size: (i32, i32),
) -> (i32, i32) {
    match free_area(xcb, atoms, root, x_window) {
        Ok(Some(area)) => (min_size.0.min(area.0), min_size.1.min(area.1)),
        Ok(None) => min_size,
        Err(error) => {
            log::debug!("the monitor of the window is unknown: {error:#}");
            min_size
        }
    }
}

/// The size a window can have on its monitor, without panels and the window manager's frame.
fn free_area(
    xcb: &XCBConnection,
    atoms: &XcbAtoms,
    root: xproto::Window,
    x_window: xproto::Window,
) -> anyhow::Result<Option<(i32, i32)>> {
    let property =
        |window, atom| xcb.get_property(false, window, atom, xproto::AtomEnum::CARDINAL, 0, 4);
    // Sent together, so that they cost one wait.
    let position = xcb.translate_coordinates(x_window, root, 0, 0)?;
    let geometry = xcb.get_geometry(x_window)?;
    let monitors = xcb.randr_get_monitors(root, true)?;
    let work_area = property(root, atoms._NET_WORKAREA)?;
    let frame = property(x_window, atoms._NET_FRAME_EXTENTS)?;

    let numbers = |reply: xproto::GetPropertyReply| -> Option<[i32; 4]> {
        let values: Vec<_> = reply.value32()?.map(|value| value as i32).collect();
        values.try_into().ok()
    };
    let (position, geometry) = (position.reply()?, geometry.reply()?);
    let monitors: Vec<_> = monitors
        .reply()?
        .monitors
        .iter()
        .map(|m| [m.x.into(), m.y.into(), m.width.into(), m.height.into()])
        .collect();
    Ok(room(
        [
            position.dst_x.into(),
            position.dst_y.into(),
            geometry.width.into(),
            geometry.height.into(),
        ],
        &monitors,
        numbers(work_area.reply()?),
        numbers(frame.reply()?).unwrap_or_default(),
    ))
}

/// All rectangles are `[x, y, width, height]`, `frame` is `[left, right, top, bottom]`.
fn room(
    window: [i32; 4],
    monitors: &[[i32; 4]],
    work_area: Option<[i32; 4]>,
    frame: [i32; 4],
) -> Option<(i32, i32)> {
    let shared = |a: [i32; 4], b: [i32; 4]| {
        let length = |i: usize| (a[i] + a[i + 2]).min(b[i] + b[i + 2]) - a[i].max(b[i]);
        (length(0).max(0), length(1).max(0))
    };
    let monitor = *monitors.iter().max_by_key(|monitor| {
        let (width, height) = shared(window, **monitor);
        i64::from(width) * i64::from(height)
    })?;
    // One work area spans all monitors, so only its part on this one counts.
    let (width, height) = work_area
        .map(|area| shared(monitor, area))
        .filter(|(width, height)| *width > 0 && *height > 0)
        .unwrap_or((monitor[2], monitor[3]));
    let [left, right, top, bottom] = frame;
    Some((
        (width - left - right).max(1),
        (height - top - bottom).max(1),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A field that counts the edits an input method makes.
    #[derive(Clone, Default)]
    struct Field {
        marked: Rc<Cell<bool>>,
        edits: Rc<Cell<usize>>,
    }

    impl gpui::InputHandler for Field {
        fn selected_text_range(
            &mut self,
            _: bool,
            _: &mut gpui::Window,
            _: &mut gpui::App,
        ) -> Option<gpui::UTF16Selection> {
            None
        }

        fn marked_text_range(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::App,
        ) -> Option<std::ops::Range<usize>> {
            self.marked.get().then_some(0..1)
        }

        fn text_for_range(
            &mut self,
            _: std::ops::Range<usize>,
            _: &mut Option<std::ops::Range<usize>>,
            _: &mut gpui::Window,
            _: &mut gpui::App,
        ) -> Option<String> {
            None
        }

        fn replace_text_in_range(
            &mut self,
            _: Option<std::ops::Range<usize>>,
            _: &str,
            _: &mut gpui::Window,
            _: &mut gpui::App,
        ) {
            self.edits.update(|edits| edits + 1);
        }

        fn replace_and_mark_text_in_range(
            &mut self,
            _: Option<std::ops::Range<usize>>,
            text: &str,
            _: Option<std::ops::Range<usize>>,
            _: &mut gpui::Window,
            _: &mut gpui::App,
        ) {
            self.edits.update(|edits| edits + 1);
            self.marked.set(!text.is_empty());
        }

        fn unmark_text(&mut self, _: &mut gpui::Window, _: &mut gpui::App) {
            self.marked.set(false);
        }

        fn bounds_for_range(
            &mut self,
            _: std::ops::Range<usize>,
            _: &mut gpui::Window,
            _: &mut gpui::App,
        ) -> Option<Bounds<Pixels>> {
            None
        }

        fn character_index_for_point(
            &mut self,
            _: Point<Pixels>,
            _: &mut gpui::Window,
            _: &mut gpui::App,
        ) -> Option<usize> {
            None
        }
    }

    #[gpui::test]
    fn an_empty_preedit_only_clears_a_composition(cx: &mut gpui::TestAppContext) {
        let field = Field::default();
        let window = cx.add_window(|_, _| gpui::Empty);
        let cx = window
            .update(cx, |_, window, cx| window.to_async(cx))
            .unwrap();
        let mut handler = PlatformInputHandler::new(cx, Box::new(field.clone()));

        show_preedit(&mut handler, "k");
        assert_eq!((field.marked.get(), field.edits.get()), (true, 1));
        show_preedit(&mut handler, "");
        assert_eq!((field.marked.get(), field.edits.get()), (false, 2));
        // The input method answers late, when the field may have a selection.
        show_preedit(&mut handler, "");
        assert_eq!(field.edits.get(), 2);
    }

    #[test]
    fn scaled_min_size_converts_logical_to_device_pixels() {
        let logical = gpui::size(px(480.), px(320.));
        assert_eq!(scaled_min_size(logical, 1.0), (480, 320));
        assert_eq!(scaled_min_size(logical, 1.5), (720, 480));
        assert_eq!(scaled_min_size(logical, 2.0), (960, 640));
    }

    #[test]
    fn a_window_has_the_room_of_the_monitor_it_is_on() {
        let small = [0, 0, 1366, 768];
        let large = [1366, 0, 2560, 1440];
        let both = [small, large];
        let work_area = Some([0, 0, 3926, 1400]);
        let on = |window, work_area| room(window, &both, work_area, [0; 4]);
        assert_eq!(on([10, 10, 900, 600], work_area), Some((1366, 768)));
        assert_eq!(on([1300, 0, 900, 600], work_area), Some((2560, 1400)));
        assert_eq!(on([1300, 0, 900, 600], None), Some((2560, 1440)));
        // A panel at the bottom and a title bar of the window manager.
        assert_eq!(
            room([0; 4], &[small], Some([0, 0, 1366, 728]), [1, 1, 30, 1]),
            Some((1364, 697))
        );
        assert_eq!(room([0; 4], &[], work_area, [0; 4]), None);
    }

    #[test]
    fn transparent_visual_only_where_it_is_composited_and_drawn() {
        let visual = |id| Visual {
            id,
            colormap: 0,
            depth: 24,
        };
        let set = |opaque, transparent| VisualSet {
            inherit: visual(1),
            opaque,
            transparent,
            root: 0,
            black_pixel: 0,
        };
        let both = set(Some(visual(2)), Some(visual(3)));
        let picked = |compositing, adapter: Option<(wgpu::DeviceType, &str)>| {
            let adapter = adapter.map(|(device_type, driver_info)| wgpu::AdapterInfo {
                driver_info: driver_info.into(),
                ..wgpu::AdapterInfo::new(device_type, wgpu::Backend::Vulkan)
            });
            pick_visual(&both, can_be_transparent(compositing, adapter.as_ref())).id
        };
        let card = wgpu::DeviceType::IntegratedGpu;
        let software = wgpu::DeviceType::Cpu;
        // the adapter is unknown until the first window has one
        for adapter in [
            None,
            Some((card, "Mesa 23.2.1-1ubuntu3.1~22.04.4")),
            Some((software, "Mesa 24.0.5-1ubuntu1 (LLVM 17.0.6)")),
        ] {
            assert_eq!(picked(true, adapter), 3);
            assert_eq!(picked(false, adapter), 2);
        }
        for driver in [
            "Mesa 23.2.1-1ubuntu3.1~22.04.4 (LLVM 15.0.7)",
            "4.5 (Core Profile) Mesa 22.3.6",
            "",
        ] {
            assert_eq!(picked(true, Some((software, driver))), 2);
        }
        // whichever there is, else the root window's
        assert_eq!(pick_visual(&set(Some(visual(2)), None), true).id, 2);
        assert_eq!(pick_visual(&set(None, Some(visual(3))), false).id, 3);
        assert_eq!(pick_visual(&set(None, None), true).id, 1);
    }

    #[test]
    fn frame_demand_parks_only_when_gpui_neither_presents_nor_requests_again() {
        let demand = FrameDemand::default();

        demand.begin_frame();
        demand.did_present();
        assert!(
            !demand.should_park_after_frame(),
            "a frame that presented keeps the refresh timer alive for a follow-up tick"
        );

        demand.begin_frame();
        demand.wake();
        assert!(
            !demand.should_park_after_frame(),
            "a frame wake during the tick keeps the refresh timer alive"
        );

        demand.wake();
        demand.begin_frame();
        assert!(
            demand.should_park_after_frame(),
            "an idle tick with no presentation and no new wake parks the timer"
        );

        let schedules = Cell::new(0usize);
        let schedule = || {
            schedules.set(schedules.get() + 1);
            demand.wake();
        };

        // Device loss forces a full re-render and schedules a follow-up frame.
        demand.begin_frame();
        demand.complete_draw(DrawOutcome::DeviceLost, schedule);
        assert_eq!(schedules.get(), 1);
        assert!(demand.has_pending_wake());
        assert!(!demand.should_park_after_frame());
        assert!(demand.take_force_render());
        assert!(!demand.take_force_render());

        // Presenting with needs_redraw also schedules a forced follow-up render.
        demand.begin_frame();
        demand.complete_draw(DrawOutcome::Presented { needs_redraw: true }, schedule);
        assert_eq!(schedules.get(), 2);
        assert!(demand.has_pending_wake());
        assert!(!demand.should_park_after_frame());
        assert!(demand.take_force_render());

        // Transient failed draws retry with require_presentation up to the cap,
        // then park instead of spinning forever; parking or presenting resets retries.
        for retry in 1..=usize::from(MAX_FAILED_DRAW_RETRIES) {
            demand.begin_frame();
            demand.complete_draw(
                DrawOutcome::DrawFailed {
                    needs_redraw: false,
                },
                schedule,
            );
            assert_eq!(schedules.get(), 2 + retry);
            assert!(demand.take_require_presentation());
        }
        demand.begin_frame();
        demand.complete_draw(
            DrawOutcome::DrawFailed {
                needs_redraw: false,
            },
            schedule,
        );
        assert_eq!(schedules.get(), 2 + usize::from(MAX_FAILED_DRAW_RETRIES));
        assert!(!demand.take_require_presentation());
        assert!(demand.should_park_after_frame());
        demand.did_park();

        // After parking, a fresh failed draw gets retries again, and a failed draw
        // that also signals needs_redraw forces a recovery render without capping.
        demand.begin_frame();
        demand.complete_draw(
            DrawOutcome::DrawFailed {
                needs_redraw: false,
            },
            schedule,
        );
        assert_eq!(schedules.get(), 3 + usize::from(MAX_FAILED_DRAW_RETRIES));
        assert!(demand.take_require_presentation());

        demand.begin_frame();
        demand.complete_draw(DrawOutcome::DrawFailed { needs_redraw: true }, schedule);
        assert_eq!(schedules.get(), 4 + usize::from(MAX_FAILED_DRAW_RETRIES));
        assert!(demand.take_force_render());
    }
}
