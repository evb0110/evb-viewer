use anyhow::{Context as _, anyhow};
use ashpd::WindowIdentifier;
use calloop::{
    LoopHandle, RegistrationToken,
    generic::{FdWrapper, Generic},
    ping::{Ping, PingSource, make_ping},
};
use core::str;
use evb_pointer::{PointerSample, Source};
use gpui::{Capslock, GraphicalEnvironment};
use gpui_util::{
    ResultExt as _,
    collections::{FxHashMap, FxHashSet},
};
use http_client::Url;
use log::Level;
use smallvec::SmallVec;
use std::{
    cell::{RefCell, RefMut},
    collections::BTreeMap,
    ops::Deref,
    path::PathBuf,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use x11rb::{
    connection::{Connection, RequestConnection},
    cursor,
    errors::ConnectionError,
    protocol::randr::ConnectionExt as _,
    protocol::xinput::ConnectionExt,
    protocol::xkb::ConnectionExt as _,
    protocol::xproto::{
        AtomEnum, ChangeWindowAttributesAux, ClientMessageData, ClientMessageEvent,
        ConnectionExt as _, EventMask, Visibility,
    },
    protocol::{Event, dri3, randr, render, xinput, xkb, xproto},
    resource_manager::Database,
    wrapper::ConnectionExt as _,
    xcb_ffi::XCBConnection,
};
use xim::{AttributeName, Client, InputStyle, x11rb::X11rbClient};
use xkbc::x11::ffi::{XKB_X11_MIN_MAJOR_XKB_VERSION, XKB_X11_MIN_MINOR_XKB_VERSION};
use xkbcommon::xkb::{self as xkbc, STATE_LAYOUT_EFFECTIVE};

use super::{
    ButtonOrScroll, ScrollDirection, X11Display, X11WindowStatePtr, XcbAtoms, XimCallbackEvent,
    XimHandler, button_or_scroll_from_event_detail, check_reply,
    clipboard::{self, Clipboard},
    get_reply, get_valuator_axis_index, handle_connection_error, modifiers_from_state,
    pressed_button_from_mask, xcb_flush,
};

use crate::linux::{
    DEFAULT_CURSOR_ICON_NAME, capslock_from_xkb, cursor_style_to_icon_names, get_xkb_compose_state,
    is_within_click_distance, keystroke_from_xkb, keystroke_underlying_dead_key,
    log_cursor_icon_warning, modifiers_from_xkb, new_xkb_context, open_uri_internal,
    platform::{DOUBLE_CLICK_INTERVAL, SCROLL_LINES},
    reveal_path_internal,
    xdg_desktop_portal::{Event as XDPEvent, XDPEventSource},
};
use crate::linux::{LinuxCommon, LinuxKeyboardLayout, X11Window, modifiers_from_xinput_info};

use gpui::{
    AnyWindowHandle, Bounds, ClipboardItem, CursorStyle, FileDropEvent, FrameRequestSource,
    Keystroke, Modifiers, ModifiersChangedEvent, MouseButton, Pixels, PlatformDisplay,
    PlatformFrameSignal, PlatformInput, PlatformKeyboardLayout, PlatformWindow, Point,
    RequestFrameOptions, ScrollDelta, Size, TouchPhase, WindowButtonLayout, WindowParams,
    WindowVisibility, point, px,
};
use gpui_renderer_wgpu::{CompositorGpuHint, GpuContext};

/// Value for DeviceId parameters which selects all devices.
pub(crate) const XINPUT_ALL_DEVICES: xinput::DeviceId = 0;

/// Value for DeviceId parameters which selects all device groups. Events that
/// occur within the group are emitted by the group itself.
///
/// In XInput 2's interface, these are referred to as "master devices", but that
/// terminology is both archaic and unclear.
pub(crate) const XINPUT_ALL_DEVICE_GROUPS: xinput::DeviceId = 1;

const GPUI_X11_SCALE_FACTOR_ENV: &str = "GPUI_X11_SCALE_FACTOR";

pub(crate) struct WindowRef {
    window: X11WindowStatePtr,
    refresh_state: Option<RefreshState>,
    refresh_generation: u64,
    last_visibility: Visibility,
    is_mapped: bool,
}

impl WindowRef {
    pub fn handle(&self) -> AnyWindowHandle {
        self.window.state.borrow().handle
    }

    /// Whether the X server is presenting this window. Compositing window
    /// managers rarely report `FULLY_OBSCURED`, so under them this is the
    /// mapped state alone.
    fn visibility(&self) -> WindowVisibility {
        if self.is_mapped && !matches!(self.last_visibility, Visibility::FULLY_OBSCURED) {
            WindowVisibility::Visible
        } else {
            WindowVisibility::Hidden
        }
    }
}

impl Deref for WindowRef {
    type Target = X11WindowStatePtr;

    fn deref(&self) -> &Self::Target {
        &self.window
    }
}

enum RefreshState {
    Hidden {
        refresh_rate: Duration,
    },
    Parked {
        refresh_rate: Duration,
    },
    PeriodicRefresh {
        refresh_rate: Duration,
        event_loop_token: RegistrationToken,
        generation: u64,
    },
}

#[derive(Debug)]
#[non_exhaustive]
pub enum EventHandlerError {
    XCBConnectionError(ConnectionError),
    XIMClientError(xim::ClientError),
}

impl std::error::Error for EventHandlerError {}

impl std::fmt::Display for EventHandlerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EventHandlerError::XCBConnectionError(err) => err.fmt(f),
            EventHandlerError::XIMClientError(err) => err.fmt(f),
        }
    }
}

impl From<ConnectionError> for EventHandlerError {
    fn from(err: ConnectionError) -> Self {
        EventHandlerError::XCBConnectionError(err)
    }
}

impl From<xim::ClientError> for EventHandlerError {
    fn from(err: xim::ClientError) -> Self {
        EventHandlerError::XIMClientError(err)
    }
}

#[derive(Debug, Default)]
pub struct Xdnd {
    other_window: xproto::Window,
    drag_type: u32,
    list: DroppedList,
    dropped: bool,
    position: Point<Pixels>,
}

/// The file list of a drag. The source answers in its own time, so the drop can come first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DroppedList {
    #[default]
    NotAsked,
    Asked(xproto::Window, u32),
    Answered,
}

impl Xdnd {
    /// Whether the list must be asked for now: once for each drag.
    fn ask(&mut self, window: xproto::Window, time: u32) -> bool {
        let first = self.list == DroppedList::NotAsked;
        if first {
            self.list = DroppedList::Asked(window, time);
        }
        first
    }

    /// Records the drop. Returns whether it can be handed over, or must wait for the list.
    fn drop_now(&mut self) -> bool {
        self.dropped = true;
        !matches!(self.list, DroppedList::Asked(..))
    }

    /// Records the source's answer. Returns whether a drop was waiting for it, or `None` when the
    /// drag has left the window in the meantime.
    fn answer(&mut self, window: xproto::Window, time: u32) -> Option<bool> {
        // A late SelectionNotify can belong to a previous drag, even in this same window.
        if self.list != DroppedList::Asked(window, time) {
            return None;
        }
        self.list = DroppedList::Answered;
        Some(self.dropped)
    }
}

#[derive(Debug)]
struct PointerDeviceState {
    source: Source,
    horizontal: ScrollAxisState,
    vertical: ScrollAxisState,
}

#[derive(Debug, Default)]
struct ScrollAxisState {
    /// Valuator number for looking up this axis's scroll value.
    valuator_number: Option<u16>,
    /// Conversion factor from scroll units to lines.
    multiplier: f32,
    /// Last scroll value for calculating scroll delta.
    ///
    /// This gets set to `None` whenever it might be invalid - when devices change or when window focus changes.
    /// The logic errs on the side of invalidating this, since the consequence is just skipping the delta of one scroll event.
    /// The consequence of not invalidating it can be large invalid deltas, which are much more user visible.
    scroll_value: Option<f32>,
}

pub struct X11ClientState {
    /// A weak pointer to this state, for event-loop callbacks registered by its methods.
    this: X11ClientStatePtr,
    pub(crate) loop_handle: LoopHandle<'static, ()>,
    /// Long-lived sources this client registered on the loop, removed when its
    /// [`X11Connection`] drops.
    registrations: Vec<RegistrationToken>,
    /// The environment this connection was made in, without its activation token.
    graphical_environment: GraphicalEnvironment,

    pub(crate) last_click: Instant,
    pub(crate) last_mouse_button: Option<MouseButton>,
    pub(crate) last_location: Point<Pixels>,
    pub(crate) current_count: usize,
    pub(crate) pinch_scale: f32,

    pub(crate) gpu_context: GpuContext,
    pub(crate) compositor_gpu: Option<CompositorGpuHint>,

    pub(crate) scale_factor: f32,

    xkb_context: xkbc::Context,
    pub(crate) xcb_connection: Rc<XCBConnection>,
    xkb_device_id: i32,
    client_side_decorations_supported: bool,
    pub(crate) x_root_index: usize,
    pub(crate) resource_database: Database,
    pub(crate) atoms: XcbAtoms,
    pub(crate) windows: FxHashMap<xproto::Window, WindowRef>,
    pub(crate) mouse_focused_window: Option<xproto::Window>,
    pub(crate) keyboard_focused_window: Option<xproto::Window>,
    pub(crate) xkb: xkbc::State,
    keyboard_layout: LinuxKeyboardLayout,
    pub(crate) ximc: Option<X11rbClient<Rc<XCBConnection>>>,
    pub(crate) xim_handler: Option<XimHandler>,
    pub modifiers: Modifiers,
    pub capslock: Capslock,
    // TODO: Can the other updates to `modifiers` be removed so that this is unnecessary?
    // capslock logic was done analog to modifiers
    pub last_modifiers_changed_event: Modifiers,
    pub last_capslock_changed_event: Capslock,

    pub(crate) compose_state: Option<xkbc::compose::State>,
    pub(crate) pre_edit_text: Option<String>,
    pub(crate) composing: bool,
    pub(crate) pre_key_char_down: Option<Keystroke>,
    pub(crate) cursor_handle: cursor::Handle,
    pub(crate) cursor_styles: FxHashMap<xproto::Window, CursorStyle>,
    pub(crate) cursor_cache: FxHashMap<CursorStyle, Option<xproto::Cursor>>,
    pub(crate) invisible_cursor_cache: Option<xproto::Cursor>,
    pub(crate) cursor_hidden_window: Option<xproto::Window>,

    pointer_device_states: BTreeMap<xinput::DeviceId, PointerDeviceState>,

    pub(crate) supports_xinput_gestures: bool,

    pub(crate) common: Rc<RefCell<LinuxCommon>>,
    pub(crate) clipboard: Clipboard,
    pub(crate) clipboard_item: Option<ClipboardItem>,
    pub(crate) xdnd_state: Xdnd,
}

struct DeferredRefreshWakes {
    pending: RefCell<FxHashSet<xproto::Window>>,
    ping: Ping,
}

impl DeferredRefreshWakes {
    fn new(ping: Ping) -> Self {
        Self {
            pending: RefCell::new(FxHashSet::default()),
            ping,
        }
    }

    fn enqueue(&self, x_window: xproto::Window) {
        self.pending.borrow_mut().insert(x_window);
        self.ping.ping();
    }

    fn drain(&self) -> Vec<xproto::Window> {
        self.pending.borrow_mut().drain().collect()
    }
}

trait RefreshWindow: Clone + 'static {
    fn begin_frame(&self);
    fn refresh(&self, options: RequestFrameOptions);
    fn should_park_after_frame(&self) -> bool;
    fn has_pending_wake(&self) -> bool;
    fn did_park(&self);
}

impl RefreshWindow for X11WindowStatePtr {
    fn begin_frame(&self) {
        self.begin_frame();
    }

    fn refresh(&self, options: RequestFrameOptions) {
        self.refresh(options);
    }

    fn should_park_after_frame(&self) -> bool {
        self.should_park_after_frame()
    }

    fn has_pending_wake(&self) -> bool {
        self.has_pending_wake()
    }

    fn did_park(&self) {
        self.did_park();
    }
}

struct RefreshSlot<'a, W> {
    window: &'a W,
    refresh_state: &'a mut Option<RefreshState>,
    refresh_generation: &'a mut u64,
    is_visible: bool,
}

trait RefreshHost: Sized + 'static {
    type Window: RefreshWindow;

    fn weak_self(&self) -> Weak<RefCell<Self>>;
    fn loop_handle(&self) -> &LoopHandle<'static, ()>;
    fn refresh_slot(&mut self, x_window: xproto::Window) -> Option<RefreshSlot<'_, Self::Window>>;
    fn mapped_window(&self, x_window: xproto::Window) -> Option<Self::Window>;
    fn collect_events(host: &Rc<RefCell<Self>>);
}

impl RefreshHost for X11ClientState {
    type Window = X11WindowStatePtr;

    fn weak_self(&self) -> Weak<RefCell<Self>> {
        self.this.client.clone()
    }

    fn loop_handle(&self) -> &LoopHandle<'static, ()> {
        &self.loop_handle
    }

    fn refresh_slot(&mut self, x_window: xproto::Window) -> Option<RefreshSlot<'_, Self::Window>> {
        let window_ref = self.windows.get_mut(&x_window)?;
        let is_visible = window_ref.visibility().is_visible();
        Some(RefreshSlot {
            window: &window_ref.window,
            refresh_state: &mut window_ref.refresh_state,
            refresh_generation: &mut window_ref.refresh_generation,
            is_visible,
        })
    }

    fn mapped_window(&self, x_window: xproto::Window) -> Option<Self::Window> {
        self.windows
            .get(&x_window)
            .and_then(|window| window.is_mapped.then(|| window.window.clone()))
    }

    fn collect_events(host: &Rc<RefCell<Self>>) {
        let xcb_connection = host.borrow().xcb_connection.clone();
        X11Client(host.clone())
            .process_x11_events(&xcb_connection)
            .log_err();
    }
}

fn wake_refresh_loop_or_defer<H: RefreshHost>(
    host: &Weak<RefCell<H>>,
    deferred_wakes: &DeferredRefreshWakes,
    x_window: xproto::Window,
) {
    let Some(host) = host.upgrade() else {
        return;
    };
    let Ok(mut state) = host.try_borrow_mut() else {
        deferred_wakes.enqueue(x_window);
        return;
    };
    wake_parked_refresh_loop(&mut *state, x_window);
}

fn drain_deferred_refresh_wakes<H: RefreshHost>(
    host: &Weak<RefCell<H>>,
    deferred_wakes: &DeferredRefreshWakes,
) {
    let pending = deferred_wakes.drain();
    if pending.is_empty() {
        return;
    }
    let Some(host) = host.upgrade() else {
        return;
    };
    let Ok(mut state) = host.try_borrow_mut() else {
        for x_window in pending {
            deferred_wakes.enqueue(x_window);
        }
        return;
    };
    for x_window in pending {
        wake_parked_refresh_loop(&mut *state, x_window);
    }
}

fn register_deferred_wake_source<H: RefreshHost>(
    handle: &LoopHandle<'static, ()>,
    wake_ping_source: PingSource,
    host: Weak<RefCell<H>>,
    deferred_wakes: Rc<DeferredRefreshWakes>,
) -> anyhow::Result<RegistrationToken> {
    handle
        .insert_source(wake_ping_source, move |_, _, _| {
            drain_deferred_refresh_wakes(&host, &deferred_wakes);
        })
        .map_err(|err| anyhow!("Failed to initialize X11 refresh wake source: {err:?}"))
}

fn wake_parked_refresh_loop<H: RefreshHost>(host: &mut H, x_window: xproto::Window) {
    let (refresh_rate, generation) = {
        let Some(slot) = host.refresh_slot(x_window) else {
            return;
        };
        if !slot.is_visible || !slot.window.has_pending_wake() {
            return;
        }
        let Some(RefreshState::Parked { refresh_rate }) = *slot.refresh_state else {
            return;
        };
        *slot.refresh_generation = slot.refresh_generation.wrapping_add(1);
        (refresh_rate, *slot.refresh_generation)
    };

    let event_loop_token = install_refresh_timer(host, x_window, generation);
    if let Some(slot) = host.refresh_slot(x_window) {
        *slot.refresh_state = Some(RefreshState::PeriodicRefresh {
            refresh_rate,
            event_loop_token,
            generation,
        });
    } else {
        host.loop_handle().remove(event_loop_token);
    }
}

#[must_use]
fn install_refresh_timer<H: RefreshHost>(
    host: &H,
    x_window: xproto::Window,
    generation: u64,
) -> RegistrationToken {
    let weak_host = host.weak_self();
    host.loop_handle()
        .insert_source(
            calloop::timer::Timer::immediate(),
            move |mut instant, (), _| {
                let Some(host) = weak_host.upgrade() else {
                    return calloop::timer::TimeoutAction::Drop;
                };
                // The graphics driver's threads read input into xcb's queue without waking this loop.
                H::collect_events(&host);
                let window = {
                    let mut state = host.borrow_mut();
                    state.refresh_slot(x_window).and_then(|slot| {
                        matches!(
                            *slot.refresh_state,
                            Some(RefreshState::PeriodicRefresh {
                                generation: current,
                                ..
                            }) if current == generation
                        )
                        .then(|| slot.window.clone())
                    })
                };
                let Some(window) = window else {
                    return calloop::timer::TimeoutAction::Drop;
                };
                window.begin_frame();
                window.refresh(RequestFrameOptions {
                    require_presentation: false,
                    force_render: false,
                    signal_at: PlatformFrameSignal::capture(|| instant),
                    signal_source: FrameRequestSource::LocalSchedule,
                });
                // Drawing can queue events too, and a parked loop would not see them.
                H::collect_events(&host);

                let should_park = window.should_park_after_frame();
                let mut state = host.borrow_mut();
                let Some(slot) = state.refresh_slot(x_window) else {
                    return calloop::timer::TimeoutAction::Drop;
                };
                let current_rate = match *slot.refresh_state {
                    Some(RefreshState::PeriodicRefresh {
                        refresh_rate,
                        generation: current,
                        ..
                    }) if current == generation => refresh_rate,
                    _ => return calloop::timer::TimeoutAction::Drop,
                };
                if should_park {
                    *slot.refresh_state = Some(RefreshState::Parked {
                        refresh_rate: current_rate,
                    });
                    slot.window.did_park();
                    return calloop::timer::TimeoutAction::Drop;
                }

                // Take into account that some frames have been skipped
                let now = Instant::now();
                while instant < now {
                    instant += current_rate;
                }
                calloop::timer::TimeoutAction::ToInstant(instant)
            },
        )
        .expect("Failed to initialize window refresh timer")
}

fn refresh_exposed_window<H: RefreshHost>(host: &Rc<RefCell<H>>, x_window: xproto::Window) {
    let window = host.borrow().mapped_window(x_window);
    if let Some(window) = window {
        window.refresh(RequestFrameOptions {
            require_presentation: true,
            force_render: false,
            signal_at: PlatformFrameSignal::capture(Instant::now),
            signal_source: FrameRequestSource::NativeCallback,
        });
    }
}

#[derive(Clone)]
pub struct X11ClientStatePtr {
    client: Weak<RefCell<X11ClientState>>,
    deferred_wakes: Rc<DeferredRefreshWakes>,
}

impl X11ClientStatePtr {
    pub fn get_client(&self) -> Option<X11Client> {
        self.client.upgrade().map(X11Client)
    }

    pub(crate) fn wake_refresh_loop(&self, x_window: xproto::Window) {
        wake_refresh_loop_or_defer(&self.client, &self.deferred_wakes, x_window);
    }

    pub fn drop_window(&self, x_window: u32) {
        let Some(client) = self.get_client() else {
            return;
        };
        let mut state = client.0.borrow_mut();

        if let Some(window_ref) = state.windows.remove(&x_window)
            && let Some(RefreshState::PeriodicRefresh {
                event_loop_token, ..
            }) = window_ref.refresh_state
        {
            state.loop_handle.remove(event_loop_token);
        }
        if state.mouse_focused_window == Some(x_window) {
            state.mouse_focused_window = None;
        }
        if state.keyboard_focused_window == Some(x_window) {
            state.keyboard_focused_window = None;
        }
        if state.cursor_hidden_window == Some(x_window) {
            state.cursor_hidden_window = None;
        }
        state.cursor_styles.remove(&x_window);
    }

    pub fn update_ime_position(&self, bounds: Bounds<Pixels>) {
        let Some(client) = self.get_client() else {
            return;
        };
        let mut state = client.0.borrow_mut();
        if state.composing || state.ximc.is_none() {
            return;
        }

        let Some(mut ximc) = state.ximc.take() else {
            log::error!("bug: xim connection not set");
            return;
        };
        let Some(xim_handler) = state.xim_handler.take() else {
            log::error!("bug: xim handler not set");
            state.ximc = Some(ximc);
            return;
        };
        let scaled_bounds = bounds.scale(state.scale_factor);
        let ic_attributes = ximc
            .build_ic_attributes()
            .push(
                xim::AttributeName::InputStyle,
                xim::InputStyle::PREEDIT_CALLBACKS,
            )
            .push(xim::AttributeName::ClientWindow, xim_handler.window)
            .push(xim::AttributeName::FocusWindow, xim_handler.window)
            .nested_list(xim::AttributeName::PreeditAttributes, |b| {
                b.push(
                    xim::AttributeName::SpotLocation,
                    xim::Point {
                        x: u32::from(scaled_bounds.origin.x + scaled_bounds.size.width) as i16,
                        y: u32::from(scaled_bounds.origin.y + scaled_bounds.size.height) as i16,
                    },
                );
            })
            .build();
        let _ = ximc
            .set_ic_values(xim_handler.im_id, xim_handler.ic_id, ic_attributes)
            .log_err();
        state.ximc = Some(ximc);
        state.xim_handler = Some(xim_handler);
    }
}

/// A connection to an X server.
///
/// Not `Clone`: dropping it removes the connection's event-loop sources and forgets its windows.
/// The X connection itself closes once the last [`X11Client`] handle is gone.
pub(crate) struct X11Connection(X11Client);

impl std::ops::Deref for X11Connection {
    type Target = X11Client;

    fn deref(&self) -> &X11Client {
        &self.0
    }
}

impl Drop for X11Connection {
    fn drop(&mut self) {
        let mut state = self.0.0.borrow_mut();
        state.common.borrow_mut().after_runnable = None;
        for token in std::mem::take(&mut state.registrations) {
            state.loop_handle.remove(token);
        }
        let refresh_tokens = state
            .windows
            .values_mut()
            .filter_map(|window| match window.refresh_state.take() {
                Some(RefreshState::PeriodicRefresh {
                    event_loop_token, ..
                }) => Some(event_loop_token),
                _ => None,
            })
            .collect::<Vec<_>>();
        for token in refresh_tokens {
            state.loop_handle.remove(token);
        }
        let windows = std::mem::take(&mut state.windows);
        drop(state);
        drop(windows);
    }
}

impl X11Connection {
    /// Connects to the X server `environment` names and registers its event sources on
    /// `handle`.
    ///
    /// Dropping the connection removes those sources, leaving the loop and `common` usable
    /// without X11.
    pub(crate) fn attach(
        handle: LoopHandle<'static, ()>,
        common: Rc<RefCell<LinuxCommon>>,
        environment: &GraphicalEnvironment,
    ) -> anyhow::Result<Self> {
        let display = environment
            .x11_display
            .as_ref()
            .filter(|display| !display.is_empty())
            .context("DISPLAY is not set")?
            .to_str()
            .context("DISPLAY is not valid UTF-8")?;
        let display_name =
            std::ffi::CString::new(display).context("X display name contains a NUL byte")?;
        let (xcb_connection, x_root_index) = XCBConnection::connect(Some(&display_name))
            .with_context(|| format!("failed to connect to X server {display:?}"))?;
        xcb_connection.prefetch_extension_information(xkb::X11_EXTENSION_NAME)?;
        xcb_connection.prefetch_extension_information(randr::X11_EXTENSION_NAME)?;
        xcb_connection.prefetch_extension_information(render::X11_EXTENSION_NAME)?;
        xcb_connection.prefetch_extension_information(xinput::X11_EXTENSION_NAME)?;

        // Announce to X server that XInput up to 2.4 is supported.
        // Version 2.4 is needed for gesture events (GesturePinchBegin/Update/End).
        // The server responds with the highest version it supports; if < 2.4,
        // we must not request gesture event masks in XISelectEvents.
        let xinput_version = get_reply(
            || "XInput XiQueryVersion failed",
            xcb_connection.xinput_xi_query_version(2, 4),
        )?;
        anyhow::ensure!(
            xinput_version.major_version >= 2,
            "XInput version >= 2 required."
        );
        let supports_xinput_gestures = xinput_version.major_version > 2
            || (xinput_version.major_version == 2 && xinput_version.minor_version >= 4);
        log::info!(
            "XInput version: {}.{}, gesture support: {}",
            xinput_version.major_version,
            xinput_version.minor_version,
            supports_xinput_gestures,
        );

        let pointer_device_states =
            current_pointer_device_states(&xcb_connection, &BTreeMap::new()).unwrap_or_default();

        let atoms = XcbAtoms::new(&xcb_connection)
            .context("Failed to get XCB atoms")?
            .reply()
            .context("Failed to get XCB atoms")?;

        let root = xcb_connection.setup().roots[0].root;
        let compositor_present = check_compositor_present(&xcb_connection, root);
        let gtk_frame_extents_supported =
            check_gtk_frame_extents_supported(&xcb_connection, &atoms, root);
        let client_side_decorations_supported = compositor_present && gtk_frame_extents_supported;
        log::info!(
            "x11: compositor present: {}, gtk_frame_extents_supported: {}",
            compositor_present,
            gtk_frame_extents_supported
        );

        let xkb = get_reply(
            || "Failed to initialize XKB extension",
            xcb_connection
                .xkb_use_extension(XKB_X11_MIN_MAJOR_XKB_VERSION, XKB_X11_MIN_MINOR_XKB_VERSION),
        )?;
        anyhow::ensure!(xkb.supported, "X server does not support XKB");

        let events = xkb::EventType::STATE_NOTIFY
            | xkb::EventType::MAP_NOTIFY
            | xkb::EventType::NEW_KEYBOARD_NOTIFY;
        let map_notify_parts = xkb::MapPart::KEY_TYPES
            | xkb::MapPart::KEY_SYMS
            | xkb::MapPart::MODIFIER_MAP
            | xkb::MapPart::EXPLICIT_COMPONENTS
            | xkb::MapPart::KEY_ACTIONS
            | xkb::MapPart::KEY_BEHAVIORS
            | xkb::MapPart::VIRTUAL_MODS
            | xkb::MapPart::VIRTUAL_MOD_MAP;
        check_reply(
            || "Failed to select XKB events",
            xcb_connection.xkb_select_events(
                xkb::ID::USE_CORE_KBD.into(),
                0u8.into(),
                events,
                map_notify_parts,
                map_notify_parts,
                &xkb::SelectEventsAux::new(),
            ),
        )?;

        let xkb_context = new_xkb_context()?;
        let xkb_device_id = xkbc::x11::get_core_keyboard_device_id(&xcb_connection);
        let xkb_state = {
            let xkb_keymap = xkbc::x11::keymap_new_from_device(
                &xkb_context,
                &xcb_connection,
                xkb_device_id,
                xkbc::KEYMAP_COMPILE_NO_FLAGS,
            );
            xkbc::x11::state_new_from_device(&xkb_keymap, &xcb_connection, xkb_device_id)
        };
        let compose_state = get_xkb_compose_state(&xkb_context);
        let layout_idx = xkb_state.serialize_layout(STATE_LAYOUT_EFFECTIVE);
        let layout_name = xkb_state
            .get_keymap()
            .layout_get_name(layout_idx)
            .to_string();
        let keyboard_layout = LinuxKeyboardLayout::new(layout_name.into());

        let resource_database = x11rb::resource_manager::new_from_default(&xcb_connection)
            .context("Failed to create resource database")?;
        let scale_factor = get_scale_factor(&xcb_connection, &resource_database, x_root_index);
        let cursor_handle = cursor::Handle::new(&xcb_connection, x_root_index, &resource_database)
            .context("Failed to initialize cursor theme handler")?
            .reply()
            .context("Failed to initialize cursor theme handler")?;

        let clipboard = Clipboard::new(display).context("Failed to initialize clipboard")?;

        let screen = &xcb_connection.setup().roots[x_root_index];
        let compositor_gpu = detect_compositor_gpu(&xcb_connection, screen);

        let xcb_connection = Rc::new(xcb_connection);

        let ximc = X11rbClient::init(Rc::clone(&xcb_connection), x_root_index, None).ok();
        let xim_handler = if ximc.is_some() {
            Some(XimHandler::new())
        } else {
            None
        };

        let (wake_ping, wake_ping_source) =
            make_ping().context("Failed to create X11 refresh wake ping")?;
        let deferred_wakes = Rc::new(DeferredRefreshWakes::new(wake_ping));
        let background_executor = common.borrow().background_executor.clone();
        let connection = X11Connection(X11Client(Rc::new_cyclic(|this| {
            RefCell::new(X11ClientState {
                this: X11ClientStatePtr {
                    client: this.clone(),
                    deferred_wakes,
                },
                registrations: Vec::new(),
                graphical_environment: GraphicalEnvironment {
                    activation_token: None,
                    ..environment.clone()
                },
                modifiers: Modifiers::default(),
                capslock: Capslock::default(),
                last_modifiers_changed_event: Modifiers::default(),
                last_capslock_changed_event: Capslock::default(),
                loop_handle: handle.clone(),
                common,
                last_click: Instant::now(),
                last_mouse_button: None,
                last_location: Point::new(px(0.0), px(0.0)),
                current_count: 0,
                pinch_scale: 1.0,
                gpu_context: Rc::new(RefCell::new(None)),
                compositor_gpu,
                scale_factor,

                xkb_context,
                xcb_connection,
                xkb_device_id,
                client_side_decorations_supported,
                x_root_index,
                resource_database,
                atoms,
                windows: FxHashMap::default(),
                mouse_focused_window: None,
                keyboard_focused_window: None,
                xkb: xkb_state,
                keyboard_layout,
                ximc,
                xim_handler,

                compose_state,
                pre_edit_text: None,
                pre_key_char_down: None,
                composing: false,

                cursor_handle,
                cursor_styles: FxHashMap::default(),
                cursor_cache: FxHashMap::default(),
                cursor_hidden_window: None,
                invisible_cursor_cache: None,

                pointer_device_states,

                supports_xinput_gestures,

                clipboard,
                clipboard_item: None,
                xdnd_state: Xdnd::default(),
            })
        })));
        // From here on, `Drop` removes whatever was registered if a later step fails.
        connection.register_sources(&handle, wake_ping_source, background_executor)?;
        let xcb_connection = connection.0.0.borrow().xcb_connection.clone();
        xcb_flush(&xcb_connection);
        Ok(connection)
    }
}

#[derive(Clone)]
pub(crate) struct X11Client(pub(crate) Rc<RefCell<X11ClientState>>);

impl X11Client {
    fn register_sources(
        &self,
        handle: &LoopHandle<'static, ()>,
        wake_ping_source: PingSource,
        background_executor: gpui::BackgroundExecutor,
    ) -> anyhow::Result<()> {
        let this = self.0.borrow().this.clone();
        let xcb_connection = self.0.borrow().xcb_connection.clone();

        let token = register_deferred_wake_source(
            handle,
            wake_ping_source,
            this.client.clone(),
            this.deferred_wakes.clone(),
        )?;
        self.0.borrow_mut().registrations.push(token);

        // Safety: Safe if xcb::Connection always returns a valid fd
        let fd = unsafe { FdWrapper::new(Rc::clone(&xcb_connection)) };
        let token = handle
            .insert_source(
                Generic::new_with_error::<EventHandlerError>(
                    fd,
                    calloop::Interest::READ,
                    calloop::Mode::Level,
                ),
                {
                    let this = this.clone();
                    let xcb_connection = xcb_connection.clone();
                    move |_readiness, _, _| {
                        if let Some(client) = this.get_client() {
                            client.process_x11_events(&xcb_connection)?;
                        }
                        Ok(calloop::PostAction::Continue)
                    }
                },
            )
            .map_err(|err| anyhow!("Failed to initialize X11 event source: {err:?}"))?;
        self.0.borrow_mut().registrations.push(token);

        let token = handle
            .insert_source(XDPEventSource::new(&background_executor), {
                let this = this.clone();
                move |event, _, _| {
                    let Some(client) = this.get_client() else {
                        return;
                    };
                    match event {
                        XDPEvent::WindowAppearance(appearance) => {
                            client.with_common(|common| common.appearance = appearance);
                            for window in client.0.borrow_mut().windows.values_mut() {
                                window.window.set_appearance(appearance);
                            }
                        }
                        XDPEvent::ButtonLayout(layout_str) => {
                            let layout = WindowButtonLayout::parse(&layout_str)
                                .log_err()
                                .unwrap_or_else(WindowButtonLayout::linux_default);
                            client.with_common(|common| common.button_layout = layout);
                            for window in client.0.borrow_mut().windows.values_mut() {
                                window.window.set_button_layout();
                            }
                        }
                        XDPEvent::CursorTheme(_) | XDPEvent::CursorSize(_) => {
                            // noop, X11 manages this for us.
                        }
                        XDPEvent::TextScaleFactor(_) => {
                            // noop, the desktop already folds this into `Xft.dpi`, which
                            // the scale factor comes from.
                        }
                    }
                }
            })
            .map_err(|err| anyhow!("Failed to initialize XDP event source: {err:?}"))?;
        self.0.borrow_mut().registrations.push(token);

        // Runnables' requests can read events into xcb's queue, where they don't wake the loop.
        let common = self.0.borrow().common.clone();
        common.borrow_mut().after_runnable = Some(Rc::new(move || {
            if let Some(client) = this.get_client() {
                client.process_x11_events(&xcb_connection).log_err();
            }
        }));
        Ok(())
    }

    pub(crate) fn has_windows(&self) -> bool {
        !self.0.borrow().windows.is_empty()
    }

    pub(crate) fn graphical_environment(&self) -> GraphicalEnvironment {
        self.0.borrow().graphical_environment.clone()
    }

    pub fn process_x11_events(
        &self,
        xcb_connection: &XCBConnection,
    ) -> Result<(), EventHandlerError> {
        loop {
            let mut events = Vec::new();
            let mut windows_to_refresh = FxHashSet::default();

            let mut last_key_release = None;

            // event handlers for new keyboard / remapping refresh the state without using event
            // details, this deduplicates them.
            let mut last_keymap_change_event: Option<Event> = None;

            loop {
                match xcb_connection.poll_for_event() {
                    Ok(Some(event)) => {
                        match event {
                            Event::Expose(expose_event) => {
                                windows_to_refresh.insert(expose_event.window);
                            }
                            Event::KeyRelease(_) => {
                                if let Some(last_keymap_change_event) =
                                    last_keymap_change_event.take()
                                {
                                    if let Some(last_key_release) = last_key_release.take() {
                                        events.push(last_key_release);
                                    }
                                    events.push(last_keymap_change_event);
                                }

                                last_key_release = Some(event);
                            }
                            Event::KeyPress(key_press) => {
                                if let Some(last_keymap_change_event) =
                                    last_keymap_change_event.take()
                                {
                                    if let Some(last_key_release) = last_key_release.take() {
                                        events.push(last_key_release);
                                    }
                                    events.push(last_keymap_change_event);
                                }

                                if let Some(Event::KeyRelease(key_release)) =
                                    last_key_release.take()
                                {
                                    // We ignore that last KeyRelease if it's too close to this KeyPress,
                                    // suggesting that it's auto-generated by X11 as a key-repeat event.
                                    if key_release.detail != key_press.detail
                                        || key_press.time.saturating_sub(key_release.time) > 20
                                    {
                                        events.push(Event::KeyRelease(key_release));
                                    }
                                }
                                events.push(Event::KeyPress(key_press));
                            }
                            Event::XkbNewKeyboardNotify(_) | Event::XkbMapNotify(_) => {
                                if let Some(release_event) = last_key_release.take() {
                                    events.push(release_event);
                                }
                                last_keymap_change_event = Some(event);
                            }
                            _ => {
                                if let Some(release_event) = last_key_release.take() {
                                    events.push(release_event);
                                }
                                events.push(event);
                            }
                        }
                    }
                    Ok(None) => {
                        break;
                    }
                    Err(err @ ConnectionError::IoError(..)) => {
                        return Err(EventHandlerError::from(err));
                    }
                    Err(err) => {
                        let err = handle_connection_error(err);
                        log::warn!("error while polling for X11 events: {err:?}");
                        break;
                    }
                }
            }

            if let Some(release_event) = last_key_release.take() {
                events.push(release_event);
            }
            if let Some(keymap_change_event) = last_keymap_change_event.take() {
                events.push(keymap_change_event);
            }

            if events.is_empty() && windows_to_refresh.is_empty() {
                break;
            }

            for event in events.into_iter() {
                let mut state = self.0.borrow_mut();
                if !state.has_xim() {
                    drop(state);
                    self.handle_event(event);
                    continue;
                }

                let Some((mut ximc, mut xim_handler)) = state.take_xim() else {
                    continue;
                };
                let xim_connected = xim_handler.connected;
                drop(state);

                let xim_filtered = ximc.filter_event(&event, &mut xim_handler);
                let xim_callback_event = xim_handler.last_callback_event.take();

                let mut state = self.0.borrow_mut();
                state.restore_xim(ximc, xim_handler);
                drop(state);

                if let Some(event) = xim_callback_event {
                    self.handle_xim_callback_event(event);
                }

                match xim_filtered {
                    Ok(handled) => {
                        if handled {
                            continue;
                        }
                        if xim_connected {
                            self.xim_handle_event(event);
                        } else {
                            self.handle_event(event);
                        }
                    }
                    Err(err) => {
                        // this might happen when xim server crashes on one of the events
                        // we do lose 1-2 keys when crash happens since there is no reliable way to get that info
                        // luckily, x11 sends us window not found error when xim server crashes upon further key press
                        // hence we fall back to handle_event
                        log::error!("XIMClientError: {}", err);
                        let mut state = self.0.borrow_mut();
                        state.take_xim();
                        drop(state);
                        self.handle_event(event);
                    }
                }
            }

            for x_window in windows_to_refresh {
                refresh_exposed_window(&self.0, x_window);
            }
        }
        Ok(())
    }

    pub fn enable_ime(&self) {
        let mut state = self.0.borrow_mut();
        if !state.has_xim() {
            return;
        }

        let Some((mut ximc, xim_handler)) = state.take_xim() else {
            return;
        };
        let mut ic_attributes = ximc
            .build_ic_attributes()
            .push(AttributeName::InputStyle, InputStyle::PREEDIT_CALLBACKS)
            .push(AttributeName::ClientWindow, xim_handler.window)
            .push(AttributeName::FocusWindow, xim_handler.window);

        let window_id = state.keyboard_focused_window;
        drop(state);
        if let Some(window_id) = window_id {
            let Some(window) = self.get_window(window_id) else {
                log::error!("Failed to get window for IME positioning");
                let mut state = self.0.borrow_mut();
                state.ximc = Some(ximc);
                state.xim_handler = Some(xim_handler);
                return;
            };
            if let Some(scaled_area) = window.get_ime_area() {
                ic_attributes =
                    ic_attributes.nested_list(xim::AttributeName::PreeditAttributes, |b| {
                        b.push(
                            xim::AttributeName::SpotLocation,
                            xim::Point {
                                x: u32::from(scaled_area.origin.x + scaled_area.size.width) as i16,
                                y: u32::from(scaled_area.origin.y + scaled_area.size.height) as i16,
                            },
                        );
                    });
            }
        }
        ximc.create_ic(xim_handler.im_id, ic_attributes.build())
            .ok();
        let mut state = self.0.borrow_mut();
        state.restore_xim(ximc, xim_handler);
    }

    pub fn reset_ime(&self) {
        let mut state = self.0.borrow_mut();
        state.composing = false;
        if let Some(mut ximc) = state.ximc.take() {
            if let Some(xim_handler) = state.xim_handler.as_ref() {
                ximc.reset_ic(xim_handler.im_id, xim_handler.ic_id).ok();
            } else {
                log::error!("bug: xim handler not set in reset_ime");
            }
            state.ximc = Some(ximc);
        }
    }

    pub(crate) fn get_window(&self, win: xproto::Window) -> Option<X11WindowStatePtr> {
        let state = self.0.borrow();
        state
            .windows
            .get(&win)
            .map(|window_reference| window_reference.window.clone())
    }

    // XI2 delivers each motion separately. The source id, unlike the
    // shared master id, identifies the tool that produced this sample.
    fn pointer_input(
        &self,
        window: &X11WindowStatePtr,
        source_id: xinput::DeviceId,
        input: PlatformInput,
    ) {
        let source = self
            .0
            .borrow()
            .pointer_device_states
            .get(&source_id)
            .map(|device| device.source)
            .unwrap_or_default();
        PointerSample::new(source).dispatch(|| window.handle_input(input));
    }

    /// Hands the drop over and lets the source go. The source keeps the list until then.
    fn finish_xdnd_drop(&self, window: &X11WindowStatePtr) {
        let xdnd = std::mem::take(&mut self.0.borrow_mut().xdnd_state);
        let state = self.0.borrow();
        xdnd_send_finished(
            &state.xcb_connection,
            &state.atoms,
            window.x_window,
            xdnd.other_window,
        );
        drop(state);
        window.handle_input(PlatformInput::FileDrop(FileDropEvent::Submit {
            position: xdnd.position,
        }));
    }

    /// The files of the drag, or `None` when the source refused or sent only a part.
    fn dropped_paths(
        &self,
        event: &xproto::SelectionNotifyEvent,
    ) -> Option<SmallVec<[PathBuf; 2]>> {
        if event.property == x11rb::NONE {
            return None;
        }
        let state = self.0.borrow();
        let reply = get_reply(
            || "Failed to get XDND_DATA",
            state.xcb_connection.get_property(
                false,
                event.requestor,
                state.atoms.XDND_DATA,
                AtomEnum::ANY,
                0,
                u32::MAX / 4,
            ),
        )
        .log_err()?;
        // A list that only arrives in part (INCR) is refused, never opened as if it were whole.
        if reply.bytes_after != 0 || reply.type_ == state.atoms.INCR {
            log::error!("Refused a file drop whose list did not arrive in one piece");
            return None;
        }
        let paths = str::from_utf8(&reply.value)
            .ok()?
            .lines()
            .filter_map(|path| Url::parse(path).log_err())
            .filter_map(|url| match url.to_file_path() {
                Ok(url) => Some(url),
                Err(()) => {
                    log::error!("Failed turn {url:?} into a file path");
                    None
                }
            })
            .collect();
        Some(paths)
    }

    fn handle_event(&self, event: Event) -> Option<()> {
        match event {
            Event::UnmapNotify(event) => {
                let mut state = self.0.borrow_mut();
                if let Some(window_ref) = state.windows.get_mut(&event.window) {
                    window_ref.is_mapped = false;
                }
                handle_visibility_changed(state, event.window);
            }
            Event::MapNotify(event) => {
                let mut state = self.0.borrow_mut();
                let window = state.windows.get_mut(&event.window).map(|window_ref| {
                    window_ref.is_mapped = true;
                    window_ref.window.clone()
                });
                handle_visibility_changed(state, event.window);
                if let Some(window) = window {
                    window.set_appeared();
                }
            }
            Event::VisibilityNotify(event) => {
                let mut state = self.0.borrow_mut();
                if let Some(window_ref) = state.windows.get_mut(&event.window) {
                    window_ref.last_visibility = event.state;
                }
                handle_visibility_changed(state, event.window);
            }
            Event::ClientMessage(event) => {
                let window = self.get_window(event.window)?;
                let [atom, _, arg2, arg3, arg4] = event.data.as_data32();
                let delete_window_atom = self.0.borrow().atoms.WM_DELETE_WINDOW;

                if atom == delete_window_atom {
                    if window.should_close() {
                        // window "x" button clicked by user
                        // Rest of the close logic is handled in drop_window()
                        window.close();
                    }
                    return Some(());
                }

                let mut state = self.0.borrow_mut();
                if atom == state.atoms._NET_WM_SYNC_REQUEST {
                    window.state.borrow_mut().last_sync_counter =
                        Some(x11rb::protocol::sync::Int64 {
                            lo: arg2,
                            hi: arg3 as i32,
                        })
                }

                if event.type_ == state.atoms.XdndEnter {
                    let atoms = &state.atoms;
                    let supported_text = [
                        atoms.TEXT_PLAIN_UTF8,
                        atoms.TEXT_PLAIN,
                        atoms.UTF8_STRING,
                        atoms.TEXT,
                        atoms.STRING,
                    ];
                    let drag_type =
                        xdnd_enter_atom(event.data, atoms.TextUriList, &supported_text, |source| {
                            get_reply(
                                || "Failed to get XDnD supported atoms",
                                state.xcb_connection.get_property(
                                    false,
                                    source,
                                    atoms.XdndTypeList,
                                    AtomEnum::ANY,
                                    0,
                                    1024,
                                ),
                            )
                            .log_with_level(Level::Warn)
                        });
                    state.xdnd_state = Xdnd {
                        other_window: atom,
                        drag_type,
                        ..Xdnd::default()
                    };
                } else if event.type_ == state.atoms.XdndLeave {
                    let position = state.xdnd_state.position;
                    drop(state);
                    window
                        .handle_input(PlatformInput::FileDrop(FileDropEvent::Pending { position }));
                    window.handle_input(PlatformInput::FileDrop(FileDropEvent::Exited {}));
                    self.0.borrow_mut().xdnd_state = Xdnd::default();
                } else if event.type_ == state.atoms.XdndPosition {
                    // The root coordinates the source reported. The pointer may have moved on.
                    let root = state.xcb_connection.setup().roots[state.x_root_index].root;
                    if let Ok(pos) = get_reply(
                        || "Failed to translate XDnD position",
                        state.xcb_connection.translate_coordinates(
                            root,
                            event.window,
                            (arg2 >> 16) as i16,
                            arg2 as i16,
                        ),
                    ) {
                        state.xdnd_state.position = Point::new(
                            px(pos.dst_x as f32 / state.scale_factor),
                            px(pos.dst_y as f32 / state.scale_factor),
                        );
                    }
                    if state.xdnd_state.drag_type != x11rb::NONE
                        && state.xdnd_state.ask(event.window, arg3)
                    {
                        check_reply(
                            || "Failed to convert selection for drag and drop",
                            state.xcb_connection.convert_selection(
                                event.window,
                                state.atoms.XdndSelection,
                                state.xdnd_state.drag_type,
                                state.atoms.XDND_DATA,
                                arg3,
                            ),
                        )
                        .log_err();
                    }
                    xdnd_send_status(
                        &state.xcb_connection,
                        &state.atoms,
                        event.window,
                        state.xdnd_state.other_window,
                        arg4,
                    );
                    let position = state.xdnd_state.position;
                    drop(state);
                    window
                        .handle_input(PlatformInput::FileDrop(FileDropEvent::Pending { position }));
                } else if event.type_ == state.atoms.XdndDrop {
                    let ready = state.xdnd_state.drop_now();
                    drop(state);
                    if ready {
                        self.finish_xdnd_drop(&window);
                    }
                }
            }
            Event::SelectionNotify(event) => {
                let window = self.get_window(event.requestor)?;
                let mut state = self.0.borrow_mut();
                if event.selection != state.atoms.XdndSelection
                    || event.target != state.xdnd_state.drag_type
                {
                    return None;
                }
                let dropped = state.xdnd_state.answer(event.requestor, event.time)?;
                let position = state.xdnd_state.position;
                drop(state);
                if let Some(paths) = self.dropped_paths(&event) {
                    window.handle_input(PlatformInput::FileDrop(FileDropEvent::Entered {
                        position,
                        paths: gpui::ExternalPaths(paths),
                    }));
                }
                if dropped {
                    self.finish_xdnd_drop(&window);
                }
            }
            Event::ConfigureNotify(event) => {
                let bounds = Bounds {
                    origin: Point {
                        x: event.x.into(),
                        y: event.y.into(),
                    },
                    size: Size {
                        width: event.width.into(),
                        height: event.height.into(),
                    },
                };
                let window = self.get_window(event.window)?;
                window
                    .set_bounds(bounds)
                    .context("X11: Failed to set window bounds")
                    .log_err();
            }
            Event::PropertyNotify(event) => {
                let window = self.get_window(event.window)?;
                window
                    .property_notify(event)
                    .context("X11: Failed to handle property notify")
                    .log_err();
            }
            Event::FocusIn(event) => {
                let window = self.get_window(event.event)?;
                window.set_active(true);
                let mut state = self.0.borrow_mut();
                state.keyboard_focused_window = Some(event.event);
                if let Some(handler) = state.xim_handler.as_mut() {
                    handler.window = event.event;
                }
                drop(state);
                self.enable_ime();
            }
            Event::FocusOut(event) => {
                let window = self.get_window(event.event)?;
                window.set_active(false);
                let mut state = self.0.borrow_mut();
                // Set last scroll values to `None` so that a large delta isn't created if scrolling is done outside the window (the valuator is global)
                reset_all_pointer_device_scroll_positions(&mut state.pointer_device_states);
                state.keyboard_focused_window = None;
                if let Some(compose_state) = state.compose_state.as_mut() {
                    compose_state.reset();
                }
                state.pre_edit_text.take();
                state.restore_cursor_after_hide();
                drop(state);
                self.reset_ime();
                window.handle_ime_delete();
            }
            Event::XkbNewKeyboardNotify(_) | Event::XkbMapNotify(_) => {
                let mut state = self.0.borrow_mut();
                let xkb_state = {
                    let xkb_keymap = xkbc::x11::keymap_new_from_device(
                        &state.xkb_context,
                        &state.xcb_connection,
                        state.xkb_device_id,
                        xkbc::KEYMAP_COMPILE_NO_FLAGS,
                    );
                    xkbc::x11::state_new_from_device(
                        &xkb_keymap,
                        &state.xcb_connection,
                        state.xkb_device_id,
                    )
                };
                state.xkb = xkb_state;
                drop(state);
                self.handle_keyboard_layout_change();
            }
            Event::XkbStateNotify(event) => {
                let mut state = self.0.borrow_mut();
                let old_layout = state.xkb.serialize_layout(STATE_LAYOUT_EFFECTIVE);
                let new_layout = u32::from(event.group);
                state.xkb.update_mask(
                    event.base_mods.into(),
                    event.latched_mods.into(),
                    event.locked_mods.into(),
                    event.base_group as u32,
                    event.latched_group as u32,
                    event.locked_group.into(),
                );
                let modifiers = modifiers_from_xkb(&state.xkb);
                let capslock = capslock_from_xkb(&state.xkb);
                if state.last_modifiers_changed_event == modifiers
                    && state.last_capslock_changed_event == capslock
                {
                    drop(state);
                } else {
                    let focused_window_id = state.keyboard_focused_window?;
                    state.modifiers = modifiers;
                    state.last_modifiers_changed_event = modifiers;
                    state.capslock = capslock;
                    state.last_capslock_changed_event = capslock;
                    drop(state);

                    let focused_window = self.get_window(focused_window_id)?;
                    focused_window.handle_input(PlatformInput::ModifiersChanged(
                        ModifiersChangedEvent {
                            modifiers,
                            capslock,
                        },
                    ));
                }

                if new_layout != old_layout {
                    self.handle_keyboard_layout_change();
                }
            }
            Event::KeyPress(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();

                let modifiers = modifiers_from_state(event.state);
                state.modifiers = modifiers;
                state.pre_key_char_down.take();
                let key_event_state = xkb_state_for_key_event(&state.xkb, event.state);

                let keystroke = {
                    let code = event.detail.into();
                    let mut keystroke = keystroke_from_xkb(&key_event_state, modifiers, code);
                    let keysym = key_event_state.key_get_one_sym(code);

                    if keysym.is_modifier_key() {
                        return Some(());
                    }

                    if let Some(mut compose_state) = state.compose_state.take() {
                        compose_state.feed(keysym);
                        match compose_state.status() {
                            xkbc::Status::Composed => {
                                state.pre_edit_text.take();
                                keystroke.key_char = compose_state.utf8();
                                if let Some(keysym) = compose_state.keysym() {
                                    keystroke.key = xkbc::keysym_get_name(keysym);
                                }
                            }
                            xkbc::Status::Composing => {
                                keystroke.key_char = None;
                                state.pre_edit_text = compose_state
                                    .utf8()
                                    .or(keystroke_underlying_dead_key(keysym));
                                let pre_edit =
                                    state.pre_edit_text.clone().unwrap_or(String::default());
                                drop(state);
                                window.handle_ime_preedit(pre_edit);
                                state = self.0.borrow_mut();
                            }
                            xkbc::Status::Cancelled => {
                                let pre_edit = state.pre_edit_text.take();
                                drop(state);
                                if let Some(pre_edit) = pre_edit {
                                    window.handle_ime_commit(pre_edit);
                                }
                                if let Some(current_key) = keystroke_underlying_dead_key(keysym) {
                                    window.handle_ime_preedit(current_key);
                                }
                                state = self.0.borrow_mut();
                                compose_state.feed(keysym);
                            }
                            _ => {}
                        }
                        state.compose_state = Some(compose_state);
                    }
                    keystroke
                };
                drop(state);
                window.handle_input(PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke,
                    is_held: false,
                    prefer_character_input: false,
                }));
            }
            Event::KeyRelease(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();

                let modifiers = modifiers_from_state(event.state);
                state.modifiers = modifiers;
                let key_event_state = xkb_state_for_key_event(&state.xkb, event.state);

                let keystroke = {
                    let code = event.detail.into();
                    let keystroke = keystroke_from_xkb(&key_event_state, modifiers, code);
                    let keysym = key_event_state.key_get_one_sym(code);

                    if keysym.is_modifier_key() {
                        return Some(());
                    }

                    keystroke
                };
                drop(state);
                window.handle_input(PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }));
            }
            Event::XinputButtonPress(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();

                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;

                let position = point(
                    px(event.event_x as f32 / u16::MAX as f32 / state.scale_factor),
                    px(event.event_y as f32 / u16::MAX as f32 / state.scale_factor),
                );

                if state.composing && state.ximc.is_some() {
                    drop(state);
                    self.reset_ime();
                    window.handle_ime_unmark();
                    state = self.0.borrow_mut();
                } else if let Some(text) = state.pre_edit_text.take() {
                    if let Some(compose_state) = state.compose_state.as_mut() {
                        compose_state.reset();
                    }
                    drop(state);
                    window.handle_ime_commit(text);
                    state = self.0.borrow_mut();
                }
                match button_or_scroll_from_event_detail(event.detail) {
                    Some(ButtonOrScroll::Button(button)) => {
                        let click_elapsed = state.last_click.elapsed();
                        if click_elapsed < DOUBLE_CLICK_INTERVAL
                            && state
                                .last_mouse_button
                                .is_some_and(|prev_button| prev_button == button)
                            && is_within_click_distance(state.last_location, position)
                        {
                            state.current_count += 1;
                        } else {
                            state.current_count = 1;
                        }

                        state.last_click = Instant::now();
                        state.last_mouse_button = Some(button);
                        state.last_location = position;
                        let current_count = state.current_count;

                        drop(state);
                        self.pointer_input(
                            &window,
                            event.sourceid,
                            PlatformInput::MouseDown(gpui::MouseDownEvent {
                                button,
                                position,
                                modifiers,
                                click_count: current_count,
                                first_mouse: false,
                            }),
                        );
                    }
                    Some(ButtonOrScroll::Scroll(direction)) => {
                        drop(state);
                        // Emulated scroll button presses are sent simultaneously with smooth scrolling XinputMotion events.
                        // Since handling those events does the scrolling, they are skipped here.
                        if !event
                            .flags
                            .contains(xinput::PointerEventFlags::POINTER_EMULATED)
                        {
                            let scroll_delta = match direction {
                                ScrollDirection::Up => Point::new(0.0, SCROLL_LINES),
                                ScrollDirection::Down => Point::new(0.0, -SCROLL_LINES),
                                ScrollDirection::Left => Point::new(SCROLL_LINES, 0.0),
                                ScrollDirection::Right => Point::new(-SCROLL_LINES, 0.0),
                            };
                            window.handle_input(PlatformInput::Scroll(make_scroll_wheel_event(
                                position,
                                scroll_delta,
                                modifiers,
                            )));
                        }
                    }
                    None => {
                        log::error!("Unknown x11 button: {}", event.detail);
                    }
                }
            }
            Event::XinputButtonRelease(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();
                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;

                let position = point(
                    px(event.event_x as f32 / u16::MAX as f32 / state.scale_factor),
                    px(event.event_y as f32 / u16::MAX as f32 / state.scale_factor),
                );
                match button_or_scroll_from_event_detail(event.detail) {
                    Some(ButtonOrScroll::Button(button)) => {
                        let click_count = state.current_count;
                        drop(state);
                        self.pointer_input(
                            &window,
                            event.sourceid,
                            PlatformInput::MouseUp(gpui::MouseUpEvent {
                                button,
                                position,
                                modifiers,
                                click_count,
                            }),
                        );
                    }
                    Some(ButtonOrScroll::Scroll(_)) => {}
                    None => {}
                }
            }
            Event::XinputMotion(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();
                state.restore_cursor_after_hide();
                if window.is_blocked() {
                    // We want to set the cursor to the default arrow
                    // when the window is blocked
                    let style = CursorStyle::Arrow;

                    let current_style = state
                        .cursor_styles
                        .get(&window.x_window)
                        .unwrap_or(&CursorStyle::Arrow);
                    if *current_style != style
                        && let Some(cursor) = state.get_cursor_icon(style)
                    {
                        state.cursor_styles.insert(window.x_window, style);
                        check_reply(
                            || "Failed to set cursor style",
                            state.xcb_connection.change_window_attributes(
                                window.x_window,
                                &ChangeWindowAttributesAux {
                                    cursor: Some(cursor),
                                    ..Default::default()
                                },
                            ),
                        )
                        .log_err();
                        state.xcb_connection.flush().log_err();
                    };
                }
                let pressed_button = pressed_button_from_mask(event.button_mask[0]);
                let position = point(
                    px(event.event_x as f32 / u16::MAX as f32 / state.scale_factor),
                    px(event.event_y as f32 / u16::MAX as f32 / state.scale_factor),
                );
                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;
                drop(state);

                if event.valuator_mask[0] & 3 != 0 {
                    self.pointer_input(
                        &window,
                        event.sourceid,
                        PlatformInput::MouseMove(gpui::MouseMoveEvent {
                            position,
                            pressed_button,
                            modifiers,
                        }),
                    );
                }

                state = self.0.borrow_mut();
                if let Some(pointer) = state.pointer_device_states.get_mut(&event.sourceid) {
                    let scroll_delta = get_scroll_delta_and_update_state(pointer, &event);
                    drop(state);
                    if let Some(scroll_delta) = scroll_delta {
                        window.handle_input(PlatformInput::Scroll(make_scroll_wheel_event(
                            position,
                            scroll_delta,
                            modifiers,
                        )));
                    }
                }
            }
            Event::XinputEnter(event) if event.mode == xinput::NotifyMode::NORMAL => {
                let window = self.get_window(event.event)?;
                window.set_hovered(true);
                let mut state = self.0.borrow_mut();
                state.mouse_focused_window = Some(event.event);
                state.restore_cursor_after_hide();
            }
            Event::XinputLeave(event) if event.mode == xinput::NotifyMode::NORMAL => {
                let mut state = self.0.borrow_mut();

                // Set last scroll values to `None` so that a large delta isn't created if scrolling is done outside the window (the valuator is global)
                reset_all_pointer_device_scroll_positions(&mut state.pointer_device_states);
                state.mouse_focused_window = None;
                let pressed_button = pressed_button_from_mask(event.buttons[0]);
                let position = point(
                    px(event.event_x as f32 / u16::MAX as f32 / state.scale_factor),
                    px(event.event_y as f32 / u16::MAX as f32 / state.scale_factor),
                );
                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;
                drop(state);

                let window = self.get_window(event.event)?;
                self.pointer_input(
                    &window,
                    event.sourceid,
                    PlatformInput::MouseExited(gpui::MouseExitEvent {
                        pressed_button,
                        position,
                        modifiers,
                    }),
                );
                window.set_hovered(false);
            }
            Event::XinputHierarchy(event) => {
                let mut state = self.0.borrow_mut();
                // Temporarily use `state.pointer_device_states` to only store pointers that still have valid scroll values.
                // Any change to a device invalidates its scroll values.
                for info in event.infos {
                    if is_pointer_device(info.type_) {
                        state.pointer_device_states.remove(&info.deviceid);
                    }
                }
                if let Some(pointer_device_states) = current_pointer_device_states(
                    &state.xcb_connection,
                    &state.pointer_device_states,
                ) {
                    state.pointer_device_states = pointer_device_states;
                }
            }
            Event::XinputDeviceChanged(event) => {
                let mut state = self.0.borrow_mut();
                if let Some(pointer) = state.pointer_device_states.get_mut(&event.sourceid) {
                    reset_pointer_device_scroll_positions(pointer);
                }
            }
            Event::XinputGesturePinchBegin(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();
                state.pinch_scale = 1.0;
                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;
                let position = point(
                    px(event.event_x as f32 / u16::MAX as f32 / state.scale_factor),
                    px(event.event_y as f32 / u16::MAX as f32 / state.scale_factor),
                );
                drop(state);
                window.handle_input(PlatformInput::Pinch(gpui::PinchEvent {
                    position,
                    delta: 0.0,
                    modifiers,
                    phase: gpui::TouchPhase::Started,
                }));
            }
            Event::XinputGesturePinchUpdate(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();
                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;
                let position = point(
                    px(event.event_x as f32 / u16::MAX as f32 / state.scale_factor),
                    px(event.event_y as f32 / u16::MAX as f32 / state.scale_factor),
                );
                // scale is in FP16.16 format: divide by 65536 to get the float value
                let new_absolute_scale = event.scale as f32 / 65536.0;
                let previous_scale = state.pinch_scale;
                let zoom_delta = crate::linux::pinch_delta(previous_scale, new_absolute_scale);
                state.pinch_scale = new_absolute_scale;
                drop(state);
                window.handle_input(PlatformInput::Pinch(gpui::PinchEvent {
                    position,
                    delta: zoom_delta,
                    modifiers,
                    phase: gpui::TouchPhase::Moved,
                }));
            }
            Event::XinputGesturePinchEnd(event) => {
                let window = self.get_window(event.event)?;
                let mut state = self.0.borrow_mut();
                state.pinch_scale = 1.0;
                let modifiers = modifiers_from_xinput_info(event.mods);
                state.modifiers = modifiers;
                let position = point(
                    px(event.event_x as f32 / u16::MAX as f32 / state.scale_factor),
                    px(event.event_y as f32 / u16::MAX as f32 / state.scale_factor),
                );
                drop(state);
                window.handle_input(PlatformInput::Pinch(gpui::PinchEvent {
                    position,
                    delta: 0.0,
                    modifiers,
                    phase: gpui::TouchPhase::Ended,
                }));
            }
            _ => {}
        };

        Some(())
    }

    fn handle_xim_callback_event(&self, event: XimCallbackEvent) {
        match event {
            XimCallbackEvent::XimXEvent(event) => {
                self.handle_event(event);
            }
            XimCallbackEvent::XimCommitEvent(window, text) => {
                self.xim_handle_commit(window, text);
            }
            XimCallbackEvent::XimPreeditEvent(window, text) => {
                self.xim_handle_preedit(window, text);
            }
        };
    }

    fn xim_handle_event(&self, event: Event) -> Option<()> {
        match event {
            Event::KeyPress(event) | Event::KeyRelease(event) => {
                let mut state = self.0.borrow_mut();
                state.pre_key_char_down = Some(keystroke_from_xkb(
                    &state.xkb,
                    state.modifiers,
                    event.detail.into(),
                ));
                let (mut ximc, mut xim_handler) = state.take_xim()?;
                drop(state);
                xim_handler.window = event.event;
                ximc.forward_event(
                    xim_handler.im_id,
                    xim_handler.ic_id,
                    xim::ForwardEventFlag::empty(),
                    &event,
                )
                .context("X11: Failed to forward XIM event")
                .log_err();
                let mut state = self.0.borrow_mut();
                state.restore_xim(ximc, xim_handler);
                drop(state);
            }
            event => {
                self.handle_event(event);
            }
        }
        Some(())
    }

    fn xim_handle_commit(&self, window: xproto::Window, text: String) -> Option<()> {
        let Some(window) = self.get_window(window) else {
            log::error!("bug: Failed to get window for XIM commit");
            return None;
        };
        let mut state = self.0.borrow_mut();
        state.composing = false;
        drop(state);
        window.handle_ime_commit(text);
        Some(())
    }

    fn xim_handle_preedit(&self, window: xproto::Window, text: String) -> Option<()> {
        let Some(window) = self.get_window(window) else {
            log::error!("bug: Failed to get window for XIM preedit");
            return None;
        };

        let mut state = self.0.borrow_mut();
        let (mut ximc, xim_handler) = state.take_xim()?;
        state.composing = !text.is_empty();
        drop(state);
        window.handle_ime_preedit(text);

        if let Some(scaled_area) = window.get_ime_area() {
            let ic_attributes = ximc
                .build_ic_attributes()
                .push(
                    xim::AttributeName::InputStyle,
                    xim::InputStyle::PREEDIT_CALLBACKS,
                )
                .push(xim::AttributeName::ClientWindow, xim_handler.window)
                .push(xim::AttributeName::FocusWindow, xim_handler.window)
                .nested_list(xim::AttributeName::PreeditAttributes, |b| {
                    b.push(
                        xim::AttributeName::SpotLocation,
                        xim::Point {
                            x: u32::from(scaled_area.origin.x + scaled_area.size.width) as i16,
                            y: u32::from(scaled_area.origin.y + scaled_area.size.height) as i16,
                        },
                    );
                })
                .build();
            ximc.set_ic_values(xim_handler.im_id, xim_handler.ic_id, ic_attributes)
                .ok();
        }
        let mut state = self.0.borrow_mut();
        state.restore_xim(ximc, xim_handler);
        drop(state);
        Some(())
    }

    fn handle_keyboard_layout_change(&self) {
        let mut state = self.0.borrow_mut();
        let layout_idx = state.xkb.serialize_layout(STATE_LAYOUT_EFFECTIVE);
        let keymap = state.xkb.get_keymap();
        let layout_name = keymap.layout_get_name(layout_idx);
        if layout_name != state.keyboard_layout.name() {
            state.keyboard_layout = LinuxKeyboardLayout::new(layout_name.to_string().into());
            let callback = state
                .common
                .borrow_mut()
                .callbacks
                .keyboard_layout_change
                .take();
            if let Some(mut callback) = callback {
                drop(state);
                callback();
                state = self.0.borrow_mut();
                state.common.borrow_mut().callbacks.keyboard_layout_change = Some(callback);
            }
        }
    }
}

impl X11Client {
    pub(crate) fn compositor_name(&self) -> &'static str {
        "X11"
    }

    pub(crate) fn with_common<R>(&self, f: impl FnOnce(&mut LinuxCommon) -> R) -> R {
        let common = self.0.borrow().common.clone();
        f(&mut common.borrow_mut())
    }

    pub(crate) fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        let state = self.0.borrow();
        Box::new(state.keyboard_layout.clone())
    }

    pub(crate) fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        let state = self.0.borrow();
        let setup = state.xcb_connection.setup();
        setup
            .roots
            .iter()
            .enumerate()
            .filter_map(|(root_id, _)| {
                Some(Rc::new(
                    X11Display::new(&state.xcb_connection, state.scale_factor, root_id).ok()?,
                ) as Rc<dyn PlatformDisplay>)
            })
            .collect()
    }

    pub(crate) fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        let state = self.0.borrow();
        X11Display::new(
            &state.xcb_connection,
            state.scale_factor,
            state.x_root_index,
        )
        .log_err()
        .map(|display| Rc::new(display) as Rc<dyn PlatformDisplay>)
    }

    #[cfg(feature = "screen-capture")]
    pub(crate) fn is_screen_capture_supported(&self) -> bool {
        true
    }

    #[cfg(feature = "screen-capture")]
    pub(crate) fn screen_capture_sources(
        &self,
    ) -> futures::channel::oneshot::Receiver<anyhow::Result<Vec<Rc<dyn gpui::ScreenCaptureSource>>>>
    {
        let foreground_executor = self.0.borrow().common.borrow().foreground_executor.clone();
        gpui::scap_screen_capture::scap_screen_sources(&foreground_executor)
    }

    pub(crate) fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> anyhow::Result<Box<dyn PlatformWindow>> {
        let mut state = self.0.borrow_mut();
        let parent_window = state
            .keyboard_focused_window
            .and_then(|focused_window| state.windows.get(&focused_window))
            .map(|w| w.window.clone());
        let x_window = state
            .xcb_connection
            .generate_id()
            .context("X11: Failed to generate window ID")?;

        let xcb_connection = state.xcb_connection.clone();
        let client_side_decorations_supported = state.client_side_decorations_supported;
        let x_root_index = state.x_root_index;
        let atoms = state.atoms;
        let scale_factor = state.scale_factor;
        let appearance = state.common.borrow().appearance;
        let compositor_gpu = state.compositor_gpu.take();
        let supports_xinput_gestures = state.supports_xinput_gestures;
        let is_bgr = state
            .resource_database
            .get_string("Xft.rgba", "Xft.Rgba")
            .is_some_and(|v| v.eq_ignore_ascii_case("bgr"));
        let window = X11Window::new(
            handle,
            state.this.clone(),
            state.common.borrow().foreground_executor.clone(),
            state.gpu_context.clone(),
            compositor_gpu,
            params,
            &xcb_connection,
            client_side_decorations_supported,
            x_root_index,
            x_window,
            &atoms,
            scale_factor,
            appearance,
            parent_window,
            supports_xinput_gestures,
            is_bgr,
        )?;
        check_reply(
            || "Failed to set XdndAware property",
            state.xcb_connection.change_property32(
                xproto::PropMode::REPLACE,
                x_window,
                state.atoms.XdndAware,
                state.atoms.XA_ATOM,
                &[5],
            ),
        )
        .log_err();
        xcb_flush(&state.xcb_connection);

        let window_ref = WindowRef {
            window: window.0.clone(),
            refresh_state: None,
            refresh_generation: 0,
            last_visibility: Visibility::UNOBSCURED,
            is_mapped: false,
        };

        state.windows.insert(x_window, window_ref);
        Ok(Box::new(window))
    }

    pub(crate) fn set_cursor_style(&self, style: CursorStyle) {
        let mut state = self.0.borrow_mut();
        let Some(focused_window) = state.mouse_focused_window else {
            return;
        };
        let current_style = state
            .cursor_styles
            .get(&focused_window)
            .unwrap_or(&CursorStyle::Arrow);

        let window = state
            .mouse_focused_window
            .and_then(|w| state.windows.get(&w));

        let should_change = *current_style != style
            && (window.is_none() || window.is_some_and(|w| !w.is_blocked()));

        if !should_change {
            return;
        }

        state.cursor_styles.insert(focused_window, style);

        // Don't clobber the invisible cursor; restore reads back from `cursor_styles`.
        if state.cursor_hidden_window == Some(focused_window) {
            return;
        }

        let Some(cursor) = state.get_cursor_icon(style) else {
            return;
        };

        check_reply(
            || "Failed to set cursor style",
            state.xcb_connection.change_window_attributes(
                focused_window,
                &ChangeWindowAttributesAux {
                    cursor: Some(cursor),
                    ..Default::default()
                },
            ),
        )
        .log_err();
        state.xcb_connection.flush().log_err();
    }

    pub(crate) fn hide_cursor_until_mouse_moves(&self) {
        self.0.borrow_mut().hide_cursor_until_mouse_moves();
    }

    pub(crate) fn is_cursor_visible(&self) -> bool {
        self.0.borrow().cursor_hidden_window.is_none()
    }

    pub(crate) fn open_uri(&self, uri: &str) {
        open_uri_internal(
            self.with_common(|c| c.background_executor.clone()),
            uri,
            None,
            self.graphical_environment(),
        );
    }

    pub(crate) fn reveal_path(&self, path: PathBuf) {
        reveal_path_internal(
            self.with_common(|c| c.background_executor.clone()),
            path,
            None,
            self.graphical_environment(),
        );
    }

    pub(crate) fn write_to_primary(&self, item: gpui::ClipboardItem) {
        let state = self.0.borrow_mut();
        state
            .clipboard
            .set_text(
                std::borrow::Cow::Owned(item.text().unwrap_or_default()),
                None,
                clipboard::ClipboardKind::Primary,
                clipboard::WaitConfig::None,
            )
            .context("X11 Failed to write to clipboard (primary)")
            .log_with_level(log::Level::Debug);
    }

    pub(crate) fn write_to_clipboard(&self, item: gpui::ClipboardItem) {
        let mut state = self.0.borrow_mut();
        state
            .clipboard
            .set_text(
                std::borrow::Cow::Owned(item.text().unwrap_or_default()),
                item.metadata(),
                clipboard::ClipboardKind::Clipboard,
                clipboard::WaitConfig::None,
            )
            .context("X11: Failed to write to clipboard (clipboard)")
            .log_with_level(log::Level::Debug);
        state.clipboard_item.replace(item);
    }

    pub(crate) fn read_from_primary(&self) -> Option<gpui::ClipboardItem> {
        let state = self.0.borrow_mut();
        state
            .clipboard
            .get_any(clipboard::ClipboardKind::Primary)
            .context("X11: Failed to read from clipboard (primary)")
            .log_with_level(log::Level::Debug)
    }

    pub(crate) fn read_from_clipboard(&self) -> Option<gpui::ClipboardItem> {
        let state = self.0.borrow_mut();
        // if the last copy was from this app, return our cached item
        // which has metadata attached.
        if state
            .clipboard
            .is_owner(clipboard::ClipboardKind::Clipboard)
        {
            return state.clipboard_item.clone();
        }
        state
            .clipboard
            .get_any(clipboard::ClipboardKind::Clipboard)
            .context("X11: Failed to read from clipboard (clipboard)")
            .log_with_level(log::Level::Debug)
    }

    pub(crate) fn active_window(&self) -> Option<AnyWindowHandle> {
        let state = self.0.borrow();
        state.keyboard_focused_window.and_then(|focused_window| {
            state
                .windows
                .get(&focused_window)
                .map(|window| window.handle())
        })
    }

    pub(crate) fn window_stack(&self) -> Option<Vec<AnyWindowHandle>> {
        let state = self.0.borrow();
        let root = state.xcb_connection.setup().roots[state.x_root_index].root;

        let reply = state
            .xcb_connection
            .get_property(
                false,
                root,
                state.atoms._NET_CLIENT_LIST_STACKING,
                xproto::AtomEnum::WINDOW,
                0,
                u32::MAX,
            )
            .ok()?
            .reply()
            .ok()?;

        let window_ids = reply
            .value
            .chunks_exact(4)
            .filter_map(|chunk| chunk.try_into().ok().map(u32::from_ne_bytes))
            .collect::<Vec<xproto::Window>>();

        let mut handles = Vec::new();

        // We need to reverse, since _NET_CLIENT_LIST_STACKING has
        // a back-to-front order.
        // See: https://specifications.freedesktop.org/wm-spec/1.3/ar01s03.html
        for window_ref in window_ids
            .iter()
            .rev()
            .filter_map(|&win| state.windows.get(&win))
        {
            handles.push(window_ref.handle());
        }

        Some(handles)
    }

    pub(crate) fn window_identifier(
        &self,
    ) -> impl Future<Output = Option<WindowIdentifier>> + Send + 'static {
        let state = self.0.borrow();
        state
            .keyboard_focused_window
            .and_then(|focused_window| state.windows.get(&focused_window))
            .map(|window| window.window.x_window as u64)
            .map(|x_window| std::future::ready(Some(WindowIdentifier::from_xid(x_window))))
            .unwrap_or(std::future::ready(None))
    }
}

impl X11ClientState {
    fn has_xim(&self) -> bool {
        self.ximc.is_some() && self.xim_handler.is_some()
    }

    fn take_xim(&mut self) -> Option<(X11rbClient<Rc<XCBConnection>>, XimHandler)> {
        let ximc = self
            .ximc
            .take()
            .ok_or(anyhow!("bug: XIM connection not set"))
            .log_err()?;
        if let Some(xim_handler) = self.xim_handler.take() {
            Some((ximc, xim_handler))
        } else {
            self.ximc = Some(ximc);
            log::error!("bug: XIM handler not set");
            None
        }
    }

    fn restore_xim(&mut self, ximc: X11rbClient<Rc<XCBConnection>>, xim_handler: XimHandler) {
        self.ximc = Some(ximc);
        self.xim_handler = Some(xim_handler);
    }

    fn update_refresh_loop(&mut self, x_window: xproto::Window) {
        let Some(window_ref) = self.windows.get_mut(&x_window) else {
            return;
        };
        let is_visible = window_ref.visibility().is_visible();
        match (is_visible, window_ref.refresh_state.take()) {
            (false, refresh_state @ Some(RefreshState::Hidden { .. }))
            | (false, refresh_state @ None)
            | (true, refresh_state @ Some(RefreshState::PeriodicRefresh { .. })) => {
                window_ref.refresh_state = refresh_state;
            }
            (false, Some(RefreshState::Parked { refresh_rate })) => {
                window_ref.refresh_state = Some(RefreshState::Hidden { refresh_rate });
            }
            (true, Some(RefreshState::Parked { refresh_rate })) => {
                window_ref.refresh_state = Some(RefreshState::Parked { refresh_rate });
                wake_parked_refresh_loop(self, x_window);
            }
            (
                false,
                Some(RefreshState::PeriodicRefresh {
                    refresh_rate,
                    event_loop_token,
                    ..
                }),
            ) => {
                self.loop_handle.remove(event_loop_token);
                window_ref.refresh_state = Some(RefreshState::Hidden { refresh_rate });
            }
            (true, Some(RefreshState::Hidden { refresh_rate })) => {
                window_ref.refresh_generation = window_ref.refresh_generation.wrapping_add(1);
                let generation = window_ref.refresh_generation;
                let event_loop_token = install_refresh_timer(self, x_window, generation);
                let Some(window_ref) = self.windows.get_mut(&x_window) else {
                    return;
                };
                window_ref.refresh_state = Some(RefreshState::PeriodicRefresh {
                    refresh_rate,
                    event_loop_token,
                    generation,
                });
            }
            (true, None) => {
                let Some(screen_resources) = get_reply(
                    || "Failed to get screen resources",
                    self.xcb_connection
                        .randr_get_screen_resources_current(x_window),
                )
                .log_err() else {
                    return;
                };

                // Ideally this would be re-queried when the window changes screens, but there
                // doesn't seem to be an efficient / straightforward way to do this. Should also be
                // updated when screen configurations change.
                let mode_info = screen_resources.crtcs.iter().find_map(|crtc| {
                    let crtc_info = self
                        .xcb_connection
                        .randr_get_crtc_info(*crtc, x11rb::CURRENT_TIME)
                        .ok()?
                        .reply()
                        .ok()?;

                    screen_resources
                        .modes
                        .iter()
                        .find(|m| m.id == crtc_info.mode)
                });
                let refresh_rate = match mode_info {
                    Some(mode_info) => mode_refresh_rate(mode_info),
                    None => {
                        log::error!(
                            "Failed to get screen mode info from xrandr, \
                            defaulting to 60hz refresh rate."
                        );
                        Duration::from_micros(1_000_000 / 60)
                    }
                };

                let Some(window_ref) = self.windows.get_mut(&x_window) else {
                    return;
                };
                window_ref.refresh_generation = window_ref.refresh_generation.wrapping_add(1);
                let generation = window_ref.refresh_generation;
                let event_loop_token = install_refresh_timer(self, x_window, generation);
                let Some(window_ref) = self.windows.get_mut(&x_window) else {
                    return;
                };
                window_ref.refresh_state = Some(RefreshState::PeriodicRefresh {
                    refresh_rate,
                    event_loop_token,
                    generation,
                });
            }
        }
    }

    fn get_cursor_icon(&mut self, style: CursorStyle) -> Option<xproto::Cursor> {
        if let Some(cursor) = self.cursor_cache.get(&style) {
            return *cursor;
        }

        let result = 'outer: {
            let mut errors = String::new();
            let cursor_icon_names = cursor_style_to_icon_names(style);
            for cursor_icon_name in cursor_icon_names {
                match self
                    .cursor_handle
                    .load_cursor(&self.xcb_connection, cursor_icon_name)
                {
                    Ok(loaded_cursor) => {
                        if loaded_cursor != x11rb::NONE {
                            break 'outer Ok(loaded_cursor);
                        }
                    }
                    Err(err) => {
                        errors.push_str(&err.to_string());
                        errors.push('\n');
                    }
                }
            }
            if errors.is_empty() {
                Err(anyhow!(
                    "errors while loading cursor icons {:?}:\n{}",
                    cursor_icon_names,
                    errors
                ))
            } else {
                Err(anyhow!("did not find cursor icons {:?}", cursor_icon_names))
            }
        };

        let cursor = match result {
            Ok(cursor) => Some(cursor),
            Err(err) => {
                match self
                    .cursor_handle
                    .load_cursor(&self.xcb_connection, DEFAULT_CURSOR_ICON_NAME)
                {
                    Ok(default) => {
                        log_cursor_icon_warning(err.context(format!(
                            "X11: error loading cursor icon, falling back on default icon '{}'",
                            DEFAULT_CURSOR_ICON_NAME
                        )));
                        Some(default)
                    }
                    Err(default_err) => {
                        log_cursor_icon_warning(err.context(default_err).context(format!(
                            "X11: error loading default cursor fallback '{}'",
                            DEFAULT_CURSOR_ICON_NAME
                        )));
                        None
                    }
                }
            }
        };

        self.cursor_cache.insert(style, cursor);
        cursor
    }

    fn get_or_create_invisible_cursor(&mut self) -> Option<xproto::Cursor> {
        if let Some(cursor) = self.invisible_cursor_cache {
            return Some(cursor);
        }
        let cursor = create_invisible_cursor(&self.xcb_connection)
            .context("X11: error while creating invisible cursor")
            .log_err()?;
        self.invisible_cursor_cache = Some(cursor);
        Some(cursor)
    }

    fn hide_cursor_until_mouse_moves(&mut self) {
        if self.cursor_hidden_window.is_some() {
            return;
        }
        let Some(focused_window) = self.mouse_focused_window else {
            // No window to apply the per-window invisible cursor to.
            return;
        };
        let Some(invisible_cursor) = self.get_or_create_invisible_cursor() else {
            return;
        };
        check_reply(
            || "Failed to hide cursor",
            self.xcb_connection.change_window_attributes(
                focused_window,
                &ChangeWindowAttributesAux {
                    cursor: Some(invisible_cursor),
                    ..Default::default()
                },
            ),
        )
        .log_err();
        self.xcb_connection.flush().log_err();
        self.cursor_hidden_window = Some(focused_window);
    }

    fn restore_cursor_after_hide(&mut self) {
        let Some(hidden_window) = self.cursor_hidden_window.take() else {
            return;
        };
        let style = self
            .cursor_styles
            .get(&hidden_window)
            .copied()
            .unwrap_or(CursorStyle::Arrow);
        let Some(cursor) = self.get_cursor_icon(style) else {
            log::warn!(
                "X11: no cursor icon available to restore {:?} after hide; cursor may stay invisible",
                style
            );
            return;
        };
        check_reply(
            || "Failed to restore cursor style after hide",
            self.xcb_connection.change_window_attributes(
                hidden_window,
                &ChangeWindowAttributesAux {
                    cursor: Some(cursor),
                    ..Default::default()
                },
            ),
        )
        .log_err();
        self.xcb_connection.flush().log_err();
    }
}

// Adapted from:
// https://docs.rs/winit/0.29.11/src/winit/platform_impl/linux/x11/monitor.rs.html#103-111
pub fn mode_refresh_rate(mode: &randr::ModeInfo) -> Duration {
    if mode.dot_clock == 0 || mode.htotal == 0 || mode.vtotal == 0 {
        return Duration::from_millis(16);
    }

    let millihertz = mode.dot_clock as u64 * 1_000 / (mode.htotal as u64 * mode.vtotal as u64);
    let micros = 1_000_000_000 / millihertz;
    log::info!("Refreshing every {}ms", micros / 1_000);
    Duration::from_micros(micros)
}

/// Applies a mapped/obscured change to the refresh loop and reports the
/// resulting visibility to the window. Consumes the client borrow because the
/// visibility callback re-enters GPUI.
fn handle_visibility_changed(mut state: RefMut<'_, X11ClientState>, x_window: xproto::Window) {
    state.update_refresh_loop(x_window);
    let Some(window_ref) = state.windows.get(&x_window) else {
        return;
    };
    let visibility = window_ref.visibility();
    let window = window_ref.window.clone();
    drop(state);
    window.set_visibility(visibility);
}

fn fp3232_to_f32(value: xinput::Fp3232) -> f32 {
    value.integral as f32 + value.frac as f32 / u32::MAX as f32
}

fn detect_compositor_gpu(
    xcb_connection: &XCBConnection,
    screen: &xproto::Screen,
) -> Option<CompositorGpuHint> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    xcb_connection
        .extension_information(dri3::X11_EXTENSION_NAME)
        .ok()??;

    let reply = dri3::open(xcb_connection, screen.root, 0)
        .ok()?
        .reply()
        .ok()?;
    let fd = reply.device_fd;

    let path = format!("/proc/self/fd/{}", fd.as_raw_fd());
    let metadata = std::fs::metadata(&path).ok()?;

    crate::linux::compositor_gpu_hint_from_dev_t(metadata.rdev())
}

/// Whether a compositing manager runs on X screen `screen_index`: it owns the
/// `_NET_WM_CM_S<screen number>` selection (EWMH, "Compositing Managers").
pub(crate) fn compositing_manager_running(
    xcb_connection: &XCBConnection,
    screen_index: usize,
) -> bool {
    let atom_name = format!("_NET_WM_CM_S{screen_index}");
    let atom = get_reply(
        || format!("Failed to intern {atom_name}"),
        xcb_connection.intern_atom(false, atom_name.as_bytes()),
    );
    match atom.log_with_level(Level::Debug) {
        Some(reply) if reply.atom != x11rb::NONE => get_reply(
            || format!("Failed to get {atom_name} owner"),
            xcb_connection.get_selection_owner(reply.atom),
        )
        .map(|reply| reply.owner != 0)
        .log_with_level(Level::Debug)
        .unwrap_or(false),
        _ => false,
    }
}

fn check_compositor_present(xcb_connection: &XCBConnection, root: xproto::Window) -> bool {
    // Method 1: the compositing manager selection of screen 0, whose root this is
    let method1 = compositing_manager_running(xcb_connection, 0);

    // Method 2: Check for _NET_WM_CM_OWNER
    let atom_name = "_NET_WM_CM_OWNER";
    let atom2 = get_reply(
        || format!("Failed to intern {atom_name}"),
        xcb_connection.intern_atom(false, atom_name.as_bytes()),
    );
    let method2 = match atom2.log_with_level(Level::Debug) {
        Some(reply) if reply.atom != x11rb::NONE => {
            let atom = reply.atom;
            get_reply(
                || format!("Failed to get {atom_name}"),
                xcb_connection.get_property(false, root, atom, xproto::AtomEnum::WINDOW, 0, 1),
            )
            .map(|reply| reply.value_len > 0)
            .unwrap_or(false)
        }
        _ => return false,
    };

    // Method 3: Check for _NET_SUPPORTING_WM_CHECK
    let atom_name = "_NET_SUPPORTING_WM_CHECK";
    let atom3 = get_reply(
        || format!("Failed to intern {atom_name}"),
        xcb_connection.intern_atom(false, atom_name.as_bytes()),
    );
    let method3 = match atom3.log_with_level(Level::Debug) {
        Some(reply) if reply.atom != x11rb::NONE => {
            let atom = reply.atom;
            get_reply(
                || format!("Failed to get {atom_name}"),
                xcb_connection.get_property(false, root, atom, xproto::AtomEnum::WINDOW, 0, 1),
            )
            .map(|reply| reply.value_len > 0)
            .unwrap_or(false)
        }
        _ => return false,
    };

    log::debug!(
        "Compositor detection: _NET_WM_CM_S?={}, _NET_WM_CM_OWNER={}, _NET_SUPPORTING_WM_CHECK={}",
        method1,
        method2,
        method3
    );

    method1 || method2 || method3
}

fn check_gtk_frame_extents_supported(
    xcb_connection: &XCBConnection,
    atoms: &XcbAtoms,
    root: xproto::Window,
) -> bool {
    let Some(supported_atoms) = get_reply(
        || "Failed to get _NET_SUPPORTED",
        xcb_connection.get_property(
            false,
            root,
            atoms._NET_SUPPORTED,
            xproto::AtomEnum::ATOM,
            0,
            1024,
        ),
    )
    .log_with_level(Level::Debug) else {
        return false;
    };

    let supported_atom_ids: Vec<u32> = supported_atoms
        .value
        .chunks_exact(4)
        .filter_map(|chunk| chunk.try_into().ok().map(u32::from_ne_bytes))
        .collect();

    supported_atom_ids.contains(&atoms._GTK_FRAME_EXTENTS)
}

/// The type to ask a drag source for. GPUI #533.
fn xdnd_enter_atom(
    data: ClientMessageData,
    uri_list: xproto::Atom,
    supported_text: &[xproto::Atom],
    read_type_list: impl FnOnce(xproto::Window) -> Option<xproto::GetPropertyReply>,
) -> xproto::Atom {
    let [source, flags, first, second, third] = data.as_data32();
    if flags & 1 != 0 {
        let reply = read_type_list(source);
        let offered = reply.as_ref().and_then(|reply| reply.value32());
        xdnd_preferred_atom(offered.into_iter().flatten(), uri_list, supported_text)
    } else {
        xdnd_preferred_atom([first, second, third], uri_list, supported_text)
    }
}

fn xdnd_preferred_atom(
    offered: impl IntoIterator<Item = xproto::Atom>,
    uri_list: xproto::Atom,
    supported_text: &[xproto::Atom],
) -> xproto::Atom {
    let mut fallback = None;
    for atom in offered {
        // File drops need URLs; a plain-text offer may contain only bare paths.
        if atom == uri_list {
            return atom;
        }
        if fallback.is_none() && supported_text.contains(&atom) {
            fallback = Some(atom);
        }
    }
    fallback.unwrap_or(x11rb::NONE)
}

fn xdnd_send_finished(
    xcb_connection: &XCBConnection,
    atoms: &XcbAtoms,
    source: xproto::Window,
    target: xproto::Window,
) {
    let message = ClientMessageEvent {
        format: 32,
        window: target,
        type_: atoms.XdndFinished,
        data: ClientMessageData::from([source, 1, atoms.XdndActionCopy, 0, 0]),
        sequence: 0,
        response_type: xproto::CLIENT_MESSAGE_EVENT,
    };
    check_reply(
        || "Failed to send XDnD finished event",
        xcb_connection.send_event(false, target, EventMask::default(), message),
    )
    .log_err();
    xcb_connection.flush().log_err();
}

fn xdnd_send_status(
    xcb_connection: &XCBConnection,
    atoms: &XcbAtoms,
    source: xproto::Window,
    target: xproto::Window,
    action: u32,
) {
    let message = ClientMessageEvent {
        format: 32,
        window: target,
        type_: atoms.XdndStatus,
        data: ClientMessageData::from([source, 1, 0, 0, action]),
        sequence: 0,
        response_type: xproto::CLIENT_MESSAGE_EVENT,
    };
    check_reply(
        || "Failed to send XDnD status event",
        xcb_connection.send_event(false, target, EventMask::default(), message),
    )
    .log_err();
    xcb_connection.flush().log_err();
}

/// Recomputes `pointer_device_states` by querying all pointer devices.
/// When a device is present in `scroll_values_to_preserve`, its value for `ScrollAxisState.scroll_value` is used.
fn current_pointer_device_states(
    xcb_connection: &XCBConnection,
    scroll_values_to_preserve: &BTreeMap<xinput::DeviceId, PointerDeviceState>,
) -> Option<BTreeMap<xinput::DeviceId, PointerDeviceState>> {
    let devices_query_result = get_reply(
        || "Failed to query XInput devices",
        xcb_connection.xinput_xi_query_device(XINPUT_ALL_DEVICES),
    )
    .log_err()?;

    let pointer_device_states =
        pointer_states(&devices_query_result.infos, scroll_values_to_preserve);
    if pointer_device_states.is_empty() {
        log::error!("Found no xinput mouse pointers.");
    }
    Some(pointer_device_states)
}

fn pointer_states(
    devices: &[xinput::XIDeviceInfo],
    scroll_values_to_preserve: &BTreeMap<xinput::DeviceId, PointerDeviceState>,
) -> BTreeMap<xinput::DeviceId, PointerDeviceState> {
    let mut pointer_device_states = BTreeMap::new();
    pointer_device_states.extend(
        devices
            .iter()
            .filter(|info| is_pointer_device(info.type_))
            .filter_map(|info| {
                let scroll_data = info
                    .classes
                    .iter()
                    .filter_map(|class| class.data.as_scroll())
                    .copied()
                    .rev()
                    .collect::<Vec<_>>();
                let old_state = scroll_values_to_preserve.get(&info.deviceid);
                let old_horizontal = old_state.map(|state| &state.horizontal);
                let old_vertical = old_state.map(|state| &state.vertical);
                let horizontal = scroll_data
                    .iter()
                    .find(|data| data.scroll_type == xinput::ScrollType::HORIZONTAL)
                    .map(|data| scroll_data_to_axis_state(data, old_horizontal));
                let vertical = scroll_data
                    .iter()
                    .find(|data| data.scroll_type == xinput::ScrollType::VERTICAL)
                    .map(|data| scroll_data_to_axis_state(data, old_vertical));
                let source = pointer_source(info);
                if source == Source::Mouse && horizontal.is_none() && vertical.is_none() {
                    None
                } else {
                    Some((
                        info.deviceid,
                        PointerDeviceState {
                            source,
                            horizontal: horizontal.unwrap_or_else(Default::default),
                            vertical: vertical.unwrap_or_else(Default::default),
                        },
                    ))
                }
            }),
    );
    pointer_device_states
}

fn pointer_source(device: &xinput::XIDeviceInfo) -> Source {
    if let Some(touch) = device
        .classes
        .iter()
        .find_map(|class| class.data.as_touch())
    {
        return if touch.mode == xinput::TouchMode::DIRECT {
            Source::Touch
        } else {
            Source::Mouse // a touchpad
        };
    }
    // XI2 has no tablet class. Xwayland uses "xwayland-tablet stylus:N"
    // and "... eraser:N". Xorg tablet drivers use the same tool suffixes.
    let name = String::from_utf8_lossy(&device.name);
    match name
        .split(':')
        .next()
        .and_then(|name| name.split_ascii_whitespace().next_back())
    {
        Some(tool) if tool.eq_ignore_ascii_case("eraser") => Source::Eraser,
        Some(tool) if tool.eq_ignore_ascii_case("stylus") || tool.eq_ignore_ascii_case("pen") => {
            Source::Pen
        }
        _ => Source::Mouse,
    }
}

/// Returns true if the device is a pointer device. Does not include pointer device groups.
fn is_pointer_device(type_: xinput::DeviceType) -> bool {
    type_ == xinput::DeviceType::SLAVE_POINTER
}

fn scroll_data_to_axis_state(
    data: &xinput::DeviceClassDataScroll,
    old_axis_state_with_valid_scroll_value: Option<&ScrollAxisState>,
) -> ScrollAxisState {
    ScrollAxisState {
        valuator_number: Some(data.number),
        multiplier: SCROLL_LINES / fp3232_to_f32(data.increment),
        scroll_value: old_axis_state_with_valid_scroll_value.and_then(|state| state.scroll_value),
    }
}

fn reset_all_pointer_device_scroll_positions(
    pointer_device_states: &mut BTreeMap<xinput::DeviceId, PointerDeviceState>,
) {
    pointer_device_states
        .iter_mut()
        .for_each(|(_, device_state)| reset_pointer_device_scroll_positions(device_state));
}

fn reset_pointer_device_scroll_positions(pointer: &mut PointerDeviceState) {
    pointer.horizontal.scroll_value = None;
    pointer.vertical.scroll_value = None;
}

/// Returns the scroll delta for a smooth scrolling motion event, or `None` if no scroll data is present.
fn get_scroll_delta_and_update_state(
    pointer: &mut PointerDeviceState,
    event: &xinput::MotionEvent,
) -> Option<Point<f32>> {
    let delta_x = get_axis_scroll_delta_and_update_state(event, &mut pointer.horizontal);
    let delta_y = get_axis_scroll_delta_and_update_state(event, &mut pointer.vertical);
    if delta_x.is_some() || delta_y.is_some() {
        Some(Point::new(delta_x.unwrap_or(0.0), delta_y.unwrap_or(0.0)))
    } else {
        None
    }
}

fn get_axis_scroll_delta_and_update_state(
    event: &xinput::MotionEvent,
    axis: &mut ScrollAxisState,
) -> Option<f32> {
    let axis_index = get_valuator_axis_index(&event.valuator_mask, axis.valuator_number?)?;
    if let Some(axis_value) = event.axisvalues.get(axis_index) {
        let new_scroll = fp3232_to_f32(*axis_value);
        let delta_scroll = axis
            .scroll_value
            .map(|old_scroll| (old_scroll - new_scroll) * axis.multiplier);
        axis.scroll_value = Some(new_scroll);
        delta_scroll
    } else {
        log::error!("Encountered invalid XInput valuator_mask, scrolling may not work properly.");
        None
    }
}

fn make_scroll_wheel_event(
    position: Point<Pixels>,
    scroll_delta: Point<f32>,
    modifiers: Modifiers,
) -> gpui::ScrollEvent {
    // When shift is held down, vertical scrolling turns into horizontal scrolling.
    let delta = if modifiers.shift {
        Point {
            x: scroll_delta.y,
            y: 0.0,
        }
    } else {
        scroll_delta
    };
    gpui::ScrollEvent {
        position,
        delta: ScrollDelta::Lines(delta),
        modifiers,
        touch_phase: TouchPhase::default(),
        source: gpui::ScrollSource::Pointer,
    }
}

fn create_invisible_cursor(
    connection: &XCBConnection,
) -> anyhow::Result<crate::linux::x11::client::xproto::Cursor> {
    let empty_pixmap = connection.generate_id()?;
    let root = connection.setup().roots[0].root;
    connection.create_pixmap(1, empty_pixmap, root, 1, 1)?;

    let cursor = connection.generate_id()?;
    connection.create_cursor(cursor, empty_pixmap, empty_pixmap, 0, 0, 0, 0, 0, 0, 0, 0)?;

    connection.free_pixmap(empty_pixmap)?;

    xcb_flush(connection);
    Ok(cursor)
}

enum DpiMode {
    Randr,
    Scale(f32),
    NotSet,
}

fn get_scale_factor(
    connection: &XCBConnection,
    resource_database: &Database,
    screen_index: usize,
) -> f32 {
    let env_dpi = std::env::var(GPUI_X11_SCALE_FACTOR_ENV)
        .ok()
        .map(|var| {
            if var.to_lowercase() == "randr" {
                DpiMode::Randr
            } else if let Ok(scale) = var.parse::<f32>() {
                if valid_scale_factor(scale) {
                    DpiMode::Scale(scale)
                } else {
                    panic!(
                        "`{}` must be a positive normal number or `randr`. Got `{}`",
                        GPUI_X11_SCALE_FACTOR_ENV, var
                    );
                }
            } else if var.is_empty() {
                DpiMode::NotSet
            } else {
                panic!(
                    "`{}` must be a positive number or `randr`. Got `{}`",
                    GPUI_X11_SCALE_FACTOR_ENV, var
                );
            }
        })
        .unwrap_or(DpiMode::NotSet);

    match env_dpi {
        DpiMode::Scale(scale) => {
            log::info!(
                "Using scale factor from {}: {}",
                GPUI_X11_SCALE_FACTOR_ENV,
                scale
            );
            return scale;
        }
        DpiMode::Randr => {
            if let Some(scale) = get_randr_scale_factor(connection, screen_index) {
                log::info!(
                    "Using RandR scale factor from {}=randr: {}",
                    GPUI_X11_SCALE_FACTOR_ENV,
                    scale
                );
                return scale;
            }
            log::warn!("Failed to calculate RandR scale factor, falling back to default");
            return 1.0;
        }
        DpiMode::NotSet => {}
    }

    // TODO: Use scale factor from XSettings here

    if let Some(dpi) = resource_database
        .get_value::<f32>("Xft.dpi", "Xft.dpi")
        .ok()
        .flatten()
    {
        let scale = dpi / 96.0; // base dpi
        log::info!("Using scale factor from Xft.dpi: {}", scale);
        return scale;
    }

    if let Some(scale) = get_randr_scale_factor(connection, screen_index) {
        log::info!("Using RandR scale factor: {}", scale);
        return scale;
    }

    log::info!("Using default scale factor: 1.0");
    1.0
}

fn get_randr_scale_factor(connection: &XCBConnection, screen_index: usize) -> Option<f32> {
    let root = connection.setup().roots.get(screen_index)?.root;

    let version_cookie = connection.randr_query_version(1, 6).ok()?;
    let version_reply = version_cookie.reply().ok()?;
    if version_reply.major_version < 1
        || (version_reply.major_version == 1 && version_reply.minor_version < 5)
    {
        return legacy_get_randr_scale_factor(connection, root); // for randr <1.5
    }

    let monitors_cookie = connection.randr_get_monitors(root, true).ok()?; // true for active only
    let monitors_reply = monitors_cookie.reply().ok()?;

    let mut fallback_scale: Option<f32> = None;
    for monitor in monitors_reply.monitors {
        if monitor.width_in_millimeters == 0 || monitor.height_in_millimeters == 0 {
            continue;
        }
        let scale_factor = get_dpi_factor(
            (monitor.width as u32, monitor.height as u32),
            (
                monitor.width_in_millimeters as u64,
                monitor.height_in_millimeters as u64,
            ),
        );
        if monitor.primary {
            return Some(scale_factor);
        } else if fallback_scale.is_none() {
            fallback_scale = Some(scale_factor);
        }
    }

    fallback_scale
}

fn legacy_get_randr_scale_factor(connection: &XCBConnection, root: u32) -> Option<f32> {
    let primary_cookie = connection.randr_get_output_primary(root).ok()?;
    let primary_reply = primary_cookie.reply().ok()?;
    let primary_output = primary_reply.output;

    let primary_output_cookie = connection
        .randr_get_output_info(primary_output, x11rb::CURRENT_TIME)
        .ok()?;
    let primary_output_info = primary_output_cookie.reply().ok()?;

    // try primary
    if primary_output_info.connection == randr::Connection::CONNECTED
        && primary_output_info.mm_width > 0
        && primary_output_info.mm_height > 0
        && primary_output_info.crtc != 0
    {
        let crtc_cookie = connection
            .randr_get_crtc_info(primary_output_info.crtc, x11rb::CURRENT_TIME)
            .ok()?;
        let crtc_info = crtc_cookie.reply().ok()?;

        if crtc_info.width > 0 && crtc_info.height > 0 {
            let scale_factor = get_dpi_factor(
                (crtc_info.width as u32, crtc_info.height as u32),
                (
                    primary_output_info.mm_width as u64,
                    primary_output_info.mm_height as u64,
                ),
            );
            return Some(scale_factor);
        }
    }

    // fallback: full scan
    let resources_cookie = connection.randr_get_screen_resources_current(root).ok()?;
    let screen_resources = resources_cookie.reply().ok()?;

    let mut crtc_cookies = Vec::with_capacity(screen_resources.crtcs.len());
    for &crtc in &screen_resources.crtcs {
        if let Ok(cookie) = connection.randr_get_crtc_info(crtc, x11rb::CURRENT_TIME) {
            crtc_cookies.push((crtc, cookie));
        }
    }

    let mut crtc_infos: FxHashMap<randr::Crtc, randr::GetCrtcInfoReply> = FxHashMap::default();
    let mut valid_outputs: FxHashSet<randr::Output> = FxHashSet::default();
    for (crtc, cookie) in crtc_cookies {
        if let Ok(reply) = cookie.reply()
            && reply.width > 0
            && reply.height > 0
            && !reply.outputs.is_empty()
        {
            crtc_infos.insert(crtc, reply.clone());
            valid_outputs.extend(&reply.outputs);
        }
    }

    if valid_outputs.is_empty() {
        return None;
    }

    let mut output_cookies = Vec::with_capacity(valid_outputs.len());
    for &output in &valid_outputs {
        if let Ok(cookie) = connection.randr_get_output_info(output, x11rb::CURRENT_TIME) {
            output_cookies.push((output, cookie));
        }
    }
    let mut output_infos: FxHashMap<randr::Output, randr::GetOutputInfoReply> =
        FxHashMap::default();
    for (output, cookie) in output_cookies {
        if let Ok(reply) = cookie.reply() {
            output_infos.insert(output, reply);
        }
    }

    let mut fallback_scale: Option<f32> = None;
    for crtc_info in crtc_infos.values() {
        for &output in &crtc_info.outputs {
            if let Some(output_info) = output_infos.get(&output) {
                if output_info.connection != randr::Connection::CONNECTED {
                    continue;
                }

                if output_info.mm_width == 0 || output_info.mm_height == 0 {
                    continue;
                }

                let scale_factor = get_dpi_factor(
                    (crtc_info.width as u32, crtc_info.height as u32),
                    (output_info.mm_width as u64, output_info.mm_height as u64),
                );

                if output != primary_output && fallback_scale.is_none() {
                    fallback_scale = Some(scale_factor);
                }
            }
        }
    }

    fallback_scale
}

fn get_dpi_factor((width_px, height_px): (u32, u32), (width_mm, height_mm): (u64, u64)) -> f32 {
    let ppmm = ((width_px as f64 * height_px as f64) / (width_mm as f64 * height_mm as f64)).sqrt(); // pixels per mm

    const MM_PER_INCH: f64 = 25.4;
    const BASE_DPI: f64 = 96.0;
    const QUANTIZE_STEP: f64 = 12.0; // e.g. 1.25 = 15/12, 1.5 = 18/12, 1.75 = 21/12, 2.0 = 24/12
    const MIN_SCALE: f64 = 1.0;
    const MAX_SCALE: f64 = 20.0;

    let dpi_factor =
        ((ppmm * (QUANTIZE_STEP * MM_PER_INCH / BASE_DPI)).round() / QUANTIZE_STEP).max(MIN_SCALE);

    let validated_factor = if dpi_factor <= MAX_SCALE {
        dpi_factor
    } else {
        MIN_SCALE
    };

    if valid_scale_factor(validated_factor as f32) {
        validated_factor as f32
    } else {
        log::warn!(
            "Calculated DPI factor {} is invalid, using 1.0",
            validated_factor
        );
        1.0
    }
}

#[inline]
fn valid_scale_factor(scale_factor: f32) -> bool {
    scale_factor.is_sign_positive() && scale_factor.is_normal()
}

#[inline]
fn xkb_state_for_key_event(xkb: &xkbc::State, event_state: xproto::KeyButMask) -> xkbc::State {
    let keymap = xkb.get_keymap();
    let mut key_event_state = xkbc::State::new(&keymap);

    let latched_modifiers = xkb.serialize_mods(xkbc::STATE_MODS_LATCHED);
    let locked_modifiers = xkb.serialize_mods(xkbc::STATE_MODS_LOCKED);
    let active_modifier_mask: xkbc::ModMask = u16::from(
        event_state
            & (xproto::KeyButMask::SHIFT
                | xproto::KeyButMask::LOCK
                | xproto::KeyButMask::CONTROL
                | xproto::KeyButMask::MOD1
                | xproto::KeyButMask::MOD2
                | xproto::KeyButMask::MOD3
                | xproto::KeyButMask::MOD4
                | xproto::KeyButMask::MOD5),
    )
    .into();
    let depressed_modifiers = active_modifier_mask & !(latched_modifiers | locked_modifiers);

    key_event_state.update_mask(
        depressed_modifiers,
        latched_modifiers,
        locked_modifiers,
        xkb.serialize_layout(xkbc::STATE_LAYOUT_DEPRESSED),
        xkb.serialize_layout(xkbc::STATE_LAYOUT_LATCHED),
        xkb.serialize_layout(xkbc::STATE_LAYOUT_LOCKED),
    );

    key_event_state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdnd_enter_prefers_uri_list_for_inline_and_property_offers() {
        let (source, plain, plain_utf8, uri_list) = (100, 10, 11, 12);
        let supported_text = [plain_utf8, plain];
        let inline = ClientMessageData::from([source, 5 << 24, plain, plain_utf8, uri_list]);
        let property = ClientMessageData::from([source, (5 << 24) | 1, 0, 0, 0]);
        let reply = xproto::GetPropertyReply {
            format: 32,
            type_: AtomEnum::ATOM.into(),
            value_len: 3,
            value: [plain, plain_utf8, uri_list]
                .into_iter()
                .flat_map(u32::to_ne_bytes)
                .collect(),
            ..Default::default()
        };
        let inline = xdnd_enter_atom(inline, uri_list, &supported_text, |_| {
            panic!("an inline offer has no type list to read")
        });
        let property = xdnd_enter_atom(property, uri_list, &supported_text, |window| {
            assert_eq!(window, source);
            Some(reply)
        });
        assert_eq!([inline, property], [uri_list, uri_list]);
    }

    #[test]
    fn xdnd_drop_waits_for_the_list_it_asked_for() {
        // The usual order: the list is there before the button is released.
        let mut drag = Xdnd::default();
        assert!(drag.ask(1, 100));
        assert!(!drag.ask(1, 100), "asked again while the pointer moved");
        assert_eq!(drag.answer(1, 100), Some(false));
        assert!(drag.drop_now());

        // A busy window or a slow source: the drop is first.
        let mut drag = Xdnd::default();
        assert!(drag.ask(1, 100));
        assert!(!drag.drop_now(), "handed over without its files");
        assert_eq!(drag.answer(2, 100), None, "another window's list");
        assert_eq!(drag.answer(1, 99), None, "the last drag's list");
        assert_eq!(
            drag.answer(1, 100),
            Some(true),
            "the waiting drop was forgotten"
        );

        // The drag left before the source answered: nothing would end the drag it starts.
        assert_eq!(Xdnd::default().answer(1, 100), None);
    }

    #[test]
    fn tablet_devices_without_scroll_axes_keep_their_own_source() {
        let device = |deviceid, name: &str| xinput::XIDeviceInfo {
            deviceid,
            type_: xinput::DeviceType::SLAVE_POINTER,
            attachment: 2,
            enabled: true,
            name: name.as_bytes().to_vec(),
            classes: vec![],
        };
        let devices = [
            device(10, "xwayland-tablet stylus:10"),
            device(11, "xwayland-tablet eraser:10"),
        ];
        let states = pointer_states(&devices, &BTreeMap::new());
        assert_eq!(states[&10].source, Source::Pen);
        assert_eq!(states[&11].source, Source::Eraser);
        assert_eq!(
            pointer_source(&device(12, "xwayland-tablet cursor:10")),
            Source::Mouse
        );
        assert_eq!(
            pointer_source(&device(13, "Tablet Pen eraser")),
            Source::Eraser
        );
        assert_eq!(pointer_source(&device(14, "Tablet Pen")), Source::Pen);
        assert_eq!(pointer_source(&device(15, "USB Mouse")), Source::Mouse);

        for (mode, source) in [
            (xinput::TouchMode::DIRECT, Source::Touch),
            (xinput::TouchMode::DEPENDENT, Source::Mouse),
        ] {
            let mut touch = device(16, "touch");
            touch.classes.push(xinput::DeviceClass {
                len: 2,
                sourceid: 16,
                data: xinput::DeviceClassData::Touch(xinput::DeviceClassDataTouch {
                    mode,
                    num_touches: 4,
                }),
            });
            assert_eq!(pointer_source(&touch), source);
        }
    }

    fn test_keymap(layouts: &str) -> xkbc::Keymap {
        test_keymap_with_variant(layouts, "")
    }

    fn test_keymap_with_variant(layouts: &str, variant: &str) -> xkbc::Keymap {
        // These fixtures compile layout names from local files, unlike server keymaps.
        let context = xkbc::Context::new(xkbc::CONTEXT_NO_FLAGS);
        assert!(!context.get_raw_ptr().is_null());
        xkbc::Keymap::new_from_names(
            &context,
            "",
            "pc105",
            layouts,
            variant,
            None,
            xkbc::COMPILE_NO_FLAGS,
        )
        .expect("test keymap should compile")
    }

    // Returns a state where the second layout is active via a temporary
    // mechanism (holding a key down or one-shot), not a permanent toggle.
    fn state_with_non_locked_layout(keymap: &xkbc::Keymap) -> xkbc::State {
        let mut depressed_layout_state = xkbc::State::new(keymap);
        depressed_layout_state.update_mask(0, 0, 0, 1, 0, 0);
        if depressed_layout_state.serialize_layout(STATE_LAYOUT_EFFECTIVE) == 1 {
            return depressed_layout_state;
        }

        let mut latched_layout_state = xkbc::State::new(keymap);
        latched_layout_state.update_mask(0, 0, 0, 0, 1, 0);
        if latched_layout_state.serialize_layout(STATE_LAYOUT_EFFECTIVE) == 1 {
            return latched_layout_state;
        }

        panic!("test keymap should support a non-locked secondary layout");
    }

    #[test]
    fn key_event_state_uses_event_modifiers_without_mutating_server_state() {
        let keymap = test_keymap("us");
        let server_state = xkbc::State::new(&keymap);
        // The "9" key on a US keyboard.
        let keycode = keymap
            .key_by_name("AE09")
            .expect("test key should exist in the keymap");

        // Simulate pressing Shift+9 (which should produce "(").
        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::SHIFT);
        let keystroke = keystroke_from_xkb(
            &key_event_state,
            modifiers_from_state(xproto::KeyButMask::SHIFT),
            keycode,
        );

        // Assert Shift+9 produces "(" on US layout.
        assert_eq!(keystroke.key, "(");
        assert_eq!(keystroke.key_char.as_deref(), Some("("));
        // Assert the long-lived server state was not mutated by the key event.
        assert_eq!(server_state.key_get_utf8(keycode), "9");
    }

    #[test]
    fn key_event_state_ignores_pointer_button_bits() {
        let keymap = test_keymap("us");
        let server_state = xkbc::State::new(&keymap);
        // The "9" key on a US keyboard.
        let keycode = keymap
            .key_by_name("AE09")
            .expect("test key should exist in the keymap");

        // Simulate Shift held down.
        let shifted_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::SHIFT);
        // Simulate Shift held down while also clicking the left mouse button.
        let shifted_with_button_state = xkb_state_for_key_event(
            &server_state,
            xproto::KeyButMask::SHIFT | xproto::KeyButMask::BUTTON1,
        );

        // Assert the mouse button has no effect on modifier state.
        assert_eq!(
            shifted_with_button_state.serialize_mods(xkbc::STATE_MODS_EFFECTIVE),
            shifted_state.serialize_mods(xkbc::STATE_MODS_EFFECTIVE)
        );
        // Assert both cases produce the same character.
        assert_eq!(
            shifted_with_button_state.key_get_utf8(keycode),
            shifted_state.key_get_utf8(keycode)
        );
    }

    #[test]
    fn key_event_state_preserves_non_locked_layout_components() {
        // US + Russian dual-layout keyboard.
        let keymap = test_keymap("us,ru");
        // Simulate the Russian layout being active via a temporary layout
        // switch (holding a key), not a permanent toggle.
        let server_state = state_with_non_locked_layout(&keymap);
        // The "Q" key position, which produces a Cyrillic character in Russian layout.
        let keycode = keymap
            .key_by_name("AD01")
            .expect("test key should exist in the keymap");

        let expected_text = server_state.key_get_utf8(keycode);
        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::default());

        // Assert the temporary layout switch is preserved.
        assert_eq!(
            key_event_state.serialize_layout(STATE_LAYOUT_EFFECTIVE),
            server_state.serialize_layout(STATE_LAYOUT_EFFECTIVE)
        );
        // Assert the key produces the same character as expected from the
        // Russian layout.
        assert_eq!(key_event_state.key_get_utf8(keycode), expected_text);
    }

    // https://github.com/zed-industries/zed/issues/14282
    #[test]
    fn capslock_toggle_produces_uppercase() {
        let keymap = test_keymap("us");
        let mut server_state = xkbc::State::new(&keymap);
        // The "A" key position on a US keyboard.
        let keycode = keymap
            .key_by_name("AC01")
            .expect("'a' key should exist in the keymap");

        // Simulate the user having toggled CapsLock on (it's now permanently
        // active until pressed again).
        let lock_mod = u16::from(xproto::KeyButMask::LOCK) as xkbc::ModMask;
        server_state.update_mask(0, 0, lock_mod, 0, 0, 0);

        // Simulate pressing the "a" key while CapsLock is on.
        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::LOCK);

        // Assert CapsLock is treated as a toggle (locked), not as a held key
        // (depressed). This distinction matters because XKB only applies
        // capitalization when CapsLock is in the "locked" state.
        assert_eq!(
            key_event_state.serialize_mods(xkbc::STATE_MODS_LOCKED) & lock_mod,
            lock_mod,
        );
        // Assert typing "a" with CapsLock on produces "A".
        assert_eq!(key_event_state.key_get_utf8(keycode), "A");
    }

    // https://github.com/zed-industries/zed/issues/14282
    #[test]
    fn neo2_level3_via_capslock_produces_ellipsis() {
        // Neo 2 is a German keyboard layout that repurposes CapsLock as a
        // "level 3" modifier key for accessing additional characters.
        let keymap = test_keymap_with_variant("de", "neo");
        let server_state = xkbc::State::new(&keymap);
        // The key in the "Q" position, which produces "x" on Neo 2 base layer.
        let keycode = keymap
            .key_by_name("AD01")
            .expect("test key should exist in the keymap");

        // Simulate holding CapsLock, which in Neo 2 activates the "level 3"
        // layer (mapped to the Mod5 modifier internally).
        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::MOD5);

        // Assert holding CapsLock + pressing the "x" key produces "..."
        // (ellipsis), which is the level 3 character on that key in Neo 2.
        assert_eq!(key_event_state.key_get_utf8(keycode), "\u{2026}");
    }

    // https://github.com/zed-industries/zed/issues/14282
    #[test]
    fn neo2_latched_mod5_preserved() {
        // Neo 2 also supports "latching" the level 3 modifier (via Caps+Tab),
        // which activates it for only the next keypress and then deactivates.
        let keymap = test_keymap_with_variant("de", "neo");
        let mut server_state = xkbc::State::new(&keymap);
        let keycode = keymap
            .key_by_name("AD01")
            .expect("test key should exist in the keymap");

        // Simulate the level 3 modifier being latched (one-shot active).
        let mod5 = u16::from(xproto::KeyButMask::MOD5) as xkbc::ModMask;
        server_state.update_mask(0, mod5, 0, 0, 0, 0);

        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::MOD5);

        // Assert the modifier stays classified as "latched" (one-shot) rather
        // than being reclassified as "depressed" (held down). This matters
        // because latched modifiers auto-deactivate after one keypress.
        assert_eq!(
            key_event_state.serialize_mods(xkbc::STATE_MODS_LATCHED) & mod5,
            mod5,
        );
        // Assert the latched level 3 still produces the ellipsis character.
        assert_eq!(key_event_state.key_get_utf8(keycode), "\u{2026}");
    }

    // https://github.com/zed-industries/zed/pull/31193
    #[test]
    fn german_layout_correct_key_resolution() {
        // Standard German keyboard layout.
        let keymap = test_keymap("de");
        let server_state = xkbc::State::new(&keymap);
        // The "7" key on the number row.
        let keycode = keymap
            .key_by_name("AE07")
            .expect("'7' key should exist in the keymap");

        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::default());

        // Assert pressing the "7" key on a German layout produces "7".
        assert_eq!(key_event_state.key_get_utf8(keycode), "7");
    }

    #[test]
    fn ctrl_reaches_the_digits_a_french_layout_types_with_shift() {
        let keymap = test_keymap("fr");
        let server_state = xkbc::State::new(&keymap);
        let key = |name, held| {
            let keycode = keymap
                .key_by_name(name)
                .expect("test key should exist in the keymap");
            let state = xkb_state_for_key_event(&server_state, held);
            keystroke_from_xkb(&state, modifiers_from_state(held), keycode).key
        };
        let control = xproto::KeyButMask::CONTROL;
        assert_eq!(key("AE01", control), "1");
        assert_eq!(key("AE02", control), "2");
        assert_eq!(key("AE10", control), "0");
        // Ctrl and minus zooms out, and typing is not changed.
        assert_eq!(key("AE06", control), "-");
        assert_eq!(key("AE01", xproto::KeyButMask::default()), "&");
    }

    // https://github.com/zed-industries/zed/issues/26468
    // https://github.com/zed-industries/zed/issues/16667
    #[test]
    fn space_works_with_cyrillic_layout_active() {
        // US + Russian dual-layout keyboard.
        let keymap = test_keymap("us,ru");
        let mut server_state = xkbc::State::new(&keymap);
        let space = keymap
            .key_by_name("SPCE")
            .expect("space key should exist in the keymap");

        // Simulate the user having switched to the Russian layout
        // (e.g. via a keyboard shortcut like Super+Space).
        server_state.update_mask(0, 0, 0, 0, 0, 1);

        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::default());

        // Assert the Russian layout is still active after constructing the
        // key event state (not accidentally reset to US).
        assert_eq!(key_event_state.serialize_layout(STATE_LAYOUT_EFFECTIVE), 1);
        // Assert pressing space while on the Russian layout still types a space.
        assert_eq!(key_event_state.key_get_utf8(space), " ");
    }

    // https://github.com/zed-industries/zed/issues/40678
    #[test]
    fn macro_shift_bracket_produces_brace() {
        let keymap = test_keymap("us");
        let server_state = xkbc::State::new(&keymap);
        // The "]" key on a US keyboard.
        let bracket = keymap
            .key_by_name("AD12")
            .expect("']' key should exist in the keymap");

        // Simulate a keyboard macro (e.g. from a ZMK/QMK firmware keyboard)
        // that sends Shift + "]" very rapidly. The modifier state notification
        // for Shift hasn't reached us yet, so the server state has no
        // modifiers. But the key event itself carries the correct Shift state.
        assert_eq!(server_state.serialize_mods(xkbc::STATE_MODS_EFFECTIVE), 0);
        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::SHIFT);

        // Assert Shift+"]" produces "}" even when the Shift notification
        // arrived late.
        assert_eq!(key_event_state.key_get_utf8(bracket), "}");
    }

    // https://github.com/zed-industries/zed/issues/49329
    #[test]
    fn sequential_key_events_do_not_corrupt_state() {
        let keymap = test_keymap("us");
        let server_state = xkbc::State::new(&keymap);

        // Simulate typing "a s d" with spaces in between, all without any
        // modifier keys held.
        let keys: &[(&str, &str)] = &[
            ("AC01", "a"),
            ("SPCE", " "),
            ("AC02", "s"),
            ("SPCE", " "),
            ("AC03", "d"),
        ];

        for &(key_name, expected_utf8) in keys {
            let keycode = keymap
                .key_by_name(key_name)
                .expect("test key should exist in the keymap");

            let key_event_state =
                xkb_state_for_key_event(&server_state, xproto::KeyButMask::default());

            // Assert each key in the sequence produces the expected character
            // (no dropped or garbled input from state corruption).
            assert_eq!(
                key_event_state.key_get_utf8(keycode),
                expected_utf8,
                "key {key_name} should produce {expected_utf8:?}",
            );
        }

        // Assert the server state is completely untouched after processing
        // all key events.
        assert_eq!(server_state.serialize_mods(xkbc::STATE_MODS_EFFECTIVE), 0);
        assert_eq!(server_state.serialize_layout(STATE_LAYOUT_EFFECTIVE), 0);
    }

    // https://github.com/zed-industries/zed/issues/26468
    #[test]
    fn space_works_with_czech_layout_active() {
        // US + Czech dual-layout keyboard.
        let keymap = test_keymap("us,cz");
        let mut server_state = xkbc::State::new(&keymap);
        let space = keymap
            .key_by_name("SPCE")
            .expect("space key should exist in the keymap");

        // Simulate the user having switched to the Czech layout.
        server_state.update_mask(0, 0, 0, 0, 0, 1);

        let key_event_state = xkb_state_for_key_event(&server_state, xproto::KeyButMask::default());

        // Assert pressing space while on the Czech layout still types a space.
        assert_eq!(key_event_state.key_get_utf8(space), " ");
    }

    type TestRefreshCallback = Box<dyn FnMut(&TestRefreshWindow, RequestFrameOptions)>;

    #[derive(Clone)]
    struct TestRefreshWindow {
        x_window: xproto::Window,
        demand: Rc<super::super::FrameDemand>,
        host: Weak<RefCell<TestRefreshHost>>,
        deferred_wakes: Rc<DeferredRefreshWakes>,
        on_refresh: Rc<RefCell<Option<TestRefreshCallback>>>,
    }

    impl TestRefreshWindow {
        fn schedule_frame(&self) {
            self.demand.wake();
            wake_refresh_loop_or_defer(&self.host, &self.deferred_wakes, self.x_window);
        }

        fn complete_draw(&self, outcome: super::super::DrawOutcome) {
            self.demand.complete_draw(outcome, || self.schedule_frame());
        }
    }

    impl RefreshWindow for TestRefreshWindow {
        fn begin_frame(&self) {
            self.demand.begin_frame();
        }

        fn refresh(&self, mut options: RequestFrameOptions) {
            let callback = self.on_refresh.borrow_mut().take();
            if let Some(mut callback) = callback {
                options.force_render |= self.demand.take_force_render();
                options.require_presentation |= self.demand.take_require_presentation();
                callback(self, options);
                *self.on_refresh.borrow_mut() = Some(callback);
            }
        }

        fn should_park_after_frame(&self) -> bool {
            self.demand.should_park_after_frame()
        }

        fn has_pending_wake(&self) -> bool {
            self.demand.has_pending_wake()
        }

        fn did_park(&self) {
            self.demand.did_park();
        }
    }

    struct TestWindowEntry {
        window: TestRefreshWindow,
        refresh_state: Option<RefreshState>,
        refresh_generation: u64,
        is_visible: bool,
        is_mapped: bool,
    }

    struct TestRefreshHost {
        this: Weak<RefCell<Self>>,
        loop_handle: LoopHandle<'static, ()>,
        windows: FxHashMap<xproto::Window, TestWindowEntry>,
        on_collect: Rc<dyn Fn()>,
    }

    impl RefreshHost for TestRefreshHost {
        type Window = TestRefreshWindow;

        fn weak_self(&self) -> Weak<RefCell<Self>> {
            self.this.clone()
        }

        fn loop_handle(&self) -> &LoopHandle<'static, ()> {
            &self.loop_handle
        }

        fn refresh_slot(
            &mut self,
            x_window: xproto::Window,
        ) -> Option<RefreshSlot<'_, Self::Window>> {
            let entry = self.windows.get_mut(&x_window)?;
            Some(RefreshSlot {
                window: &entry.window,
                refresh_state: &mut entry.refresh_state,
                refresh_generation: &mut entry.refresh_generation,
                is_visible: entry.is_visible,
            })
        }

        fn mapped_window(&self, x_window: xproto::Window) -> Option<Self::Window> {
            self.windows
                .get(&x_window)
                .and_then(|entry| entry.is_mapped.then(|| entry.window.clone()))
        }

        fn collect_events(host: &Rc<RefCell<Self>>) {
            let on_collect = host.borrow().on_collect.clone();
            on_collect();
        }
    }

    fn setup_parked_test_window(
        on_refresh: impl FnMut(&TestRefreshWindow, RequestFrameOptions) + 'static,
    ) -> (
        calloop::EventLoop<'static, ()>,
        Rc<RefCell<TestRefreshHost>>,
        TestRefreshWindow,
    ) {
        let event_loop: calloop::EventLoop<'static, ()> = calloop::EventLoop::try_new().unwrap();
        let handle = event_loop.handle();
        let (wake_ping, wake_ping_source) = make_ping().unwrap();
        let deferred_wakes = Rc::new(DeferredRefreshWakes::new(wake_ping));
        let x_window = 42;
        let host = Rc::new_cyclic(|this| {
            let window = TestRefreshWindow {
                x_window,
                demand: Rc::new(super::super::FrameDemand::default()),
                host: this.clone(),
                deferred_wakes: deferred_wakes.clone(),
                on_refresh: Rc::new(RefCell::new(Some(Box::new(on_refresh)))),
            };
            let mut windows = FxHashMap::default();
            windows.insert(
                x_window,
                TestWindowEntry {
                    window,
                    refresh_state: Some(RefreshState::Parked {
                        refresh_rate: Duration::from_millis(2),
                    }),
                    refresh_generation: 0,
                    is_visible: true,
                    is_mapped: true,
                },
            );
            RefCell::new(TestRefreshHost {
                this: this.clone(),
                loop_handle: handle.clone(),
                windows,
                on_collect: Rc::new(|| {}),
            })
        });
        register_deferred_wake_source(
            &handle,
            wake_ping_source,
            Rc::downgrade(&host),
            deferred_wakes,
        )
        .unwrap();
        let window = host.borrow().windows.get(&x_window).unwrap().window.clone();
        (event_loop, host, window)
    }

    fn is_parked(host: &Rc<RefCell<TestRefreshHost>>, x_window: xproto::Window) -> bool {
        matches!(
            host.borrow()
                .windows
                .get(&x_window)
                .and_then(|entry| entry.refresh_state.as_ref()),
            Some(RefreshState::Parked { .. })
        )
    }

    fn dispatch_until_parked(
        event_loop: &mut calloop::EventLoop<'static, ()>,
        host: &Rc<RefCell<TestRefreshHost>>,
        x_window: xproto::Window,
    ) {
        for _ in 0..20 {
            event_loop
                .dispatch(Some(Duration::from_millis(5)), &mut ())
                .unwrap();
            if is_parked(host, x_window) {
                return;
            }
        }
        panic!("refresh loop did not re-park within 20 dispatches");
    }

    #[test]
    fn a_tick_draws_the_input_that_was_already_waiting() {
        let (waiting, handled) = (std::cell::Cell::new(1), Rc::new(std::cell::Cell::new(0)));
        let drawn = Rc::new(RefCell::new(Vec::new()));
        let (mut event_loop, host, window) = setup_parked_test_window({
            let (handled, drawn) = (handled.clone(), drawn.clone());
            move |window, _| {
                drawn.borrow_mut().push(handled.get());
                window.complete_draw(super::super::DrawOutcome::Presented {
                    needs_redraw: false,
                });
            }
        });
        host.borrow_mut().on_collect = Rc::new(move || handled.set(handled.get() + waiting.take()));

        window.schedule_frame();
        dispatch_until_parked(&mut event_loop, &host, 42);
        assert_eq!(drawn.borrow().first(), Some(&1));
    }

    #[test]
    fn parked_direct_expose_device_lost_recovers_and_reparks_without_input() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut phase = 0u8;
        let (mut event_loop, host, _window) = {
            let seen = seen.clone();
            setup_parked_test_window(move |window, options| {
                seen.borrow_mut().push(options);
                match phase {
                    0 => {
                        // Direct Expose hits a lost GPU device and first recovery attempt fails.
                        phase = 1;
                        window.complete_draw(super::super::DrawOutcome::DeviceLost);
                    }
                    1 => {
                        // First timer retry still observes device loss until recovery succeeds.
                        phase = 2;
                        window.complete_draw(super::super::DrawOutcome::DeviceLost);
                    }
                    2 => {
                        // Second timer retry runs with force_render=true and presents cleanly.
                        phase = 3;
                        window.complete_draw(super::super::DrawOutcome::Presented {
                            needs_redraw: false,
                        });
                    }
                    _ => {}
                }
            })
        };

        assert!(is_parked(&host, 42));
        refresh_exposed_window(&host, 42);
        assert!(
            !is_parked(&host, 42),
            "device loss on a parked direct Expose must re-arm the refresh timer"
        );

        dispatch_until_parked(&mut event_loop, &host, 42);
        let frames = seen.borrow();
        assert_eq!(frames.len(), 4);
        assert!(frames[0].require_presentation && !frames[0].force_render);
        assert!(frames[1].force_render);
        assert!(frames[2].force_render);
        assert!(!frames[3].force_render && !frames[3].require_presentation);
        drop(frames);

        event_loop
            .dispatch(Some(Duration::from_millis(10)), &mut ())
            .unwrap();
        assert_eq!(
            seen.borrow().len(),
            4,
            "once recovered and re-parked, idle dispatches must fire zero frames"
        );
    }

    #[test]
    fn parked_direct_expose_needs_redraw_rerenders_and_reparks_without_input() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut phase = 0u8;
        let (mut event_loop, host, _window) = {
            let seen = seen.clone();
            setup_parked_test_window(move |window, options| {
                seen.borrow_mut().push(options);
                match phase {
                    0 => {
                        phase = 1;
                        window.complete_draw(super::super::DrawOutcome::Presented {
                            needs_redraw: true,
                        });
                    }
                    1 => {
                        phase = 2;
                        window.complete_draw(super::super::DrawOutcome::Presented {
                            needs_redraw: false,
                        });
                    }
                    _ => {}
                }
            })
        };

        refresh_exposed_window(&host, 42);
        assert!(
            !is_parked(&host, 42),
            "needs_redraw on a parked direct Expose must re-arm the refresh timer"
        );

        dispatch_until_parked(&mut event_loop, &host, 42);
        let frames = seen.borrow();
        assert_eq!(frames.len(), 3);
        assert!(frames[0].require_presentation && !frames[0].force_render);
        assert!(frames[1].force_render);
        assert!(!frames[2].force_render);
        drop(frames);

        event_loop
            .dispatch(Some(Duration::from_millis(10)), &mut ())
            .unwrap();
        assert_eq!(seen.borrow().len(), 3);
    }

    #[test]
    fn parked_direct_expose_failed_draw_retries_presentation_and_reparks_without_input() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut phase = 0u8;
        let (mut event_loop, host, _window) = {
            let seen = seen.clone();
            setup_parked_test_window(move |window, options| {
                seen.borrow_mut().push(options);
                match phase {
                    0 => {
                        phase = 1;
                        window.complete_draw(super::super::DrawOutcome::DrawFailed {
                            needs_redraw: false,
                        });
                    }
                    1 => {
                        phase = 2;
                        window.complete_draw(super::super::DrawOutcome::Presented {
                            needs_redraw: false,
                        });
                    }
                    _ => {}
                }
            })
        };

        refresh_exposed_window(&host, 42);
        assert!(
            !is_parked(&host, 42),
            "a failed draw on a parked direct Expose must re-arm the refresh timer"
        );

        dispatch_until_parked(&mut event_loop, &host, 42);
        let frames = seen.borrow();
        assert_eq!(frames.len(), 3);
        assert!(frames[0].require_presentation && !frames[0].force_render);
        assert!(frames[1].require_presentation && !frames[1].force_render);
        assert!(!frames[2].require_presentation && !frames[2].force_render);
        drop(frames);

        event_loop
            .dispatch(Some(Duration::from_millis(10)), &mut ())
            .unwrap();
        assert_eq!(seen.borrow().len(), 3);
    }

    #[test]
    fn busy_client_borrow_defers_wake_via_ping_without_losing_recovery() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut phase = 0u8;
        let (mut event_loop, host, window) = {
            let seen = seen.clone();
            setup_parked_test_window(move |window, options| {
                seen.borrow_mut().push(options);
                if phase == 0 {
                    phase = 1;
                    window.complete_draw(super::super::DrawOutcome::Presented {
                        needs_redraw: false,
                    });
                }
            })
        };

        {
            let _busy = host.borrow_mut();
            window.complete_draw(super::super::DrawOutcome::DeviceLost);
        }
        assert!(
            is_parked(&host, 42),
            "a wake while the client state is mutably borrowed must defer via calloop ping"
        );

        dispatch_until_parked(&mut event_loop, &host, 42);
        let frames = seen.borrow();
        assert_eq!(frames.len(), 2);
        assert!(frames[0].force_render);
        assert!(!frames[1].force_render);
        drop(frames);

        event_loop
            .dispatch(Some(Duration::from_millis(10)), &mut ())
            .unwrap();
        assert_eq!(seen.borrow().len(), 2);
    }

    mod gpui_window_lifecycle {
        use std::{
            cell::{Cell, RefCell},
            ffi::OsString,
            path::{Path, PathBuf},
            rc::{Rc, Weak},
            sync::Arc,
            time::{Duration, Instant},
        };

        use calloop::{LoopHandle, ping::make_ping};
        use futures::channel::oneshot;
        use gpui::{
            Action, ActivityGuard, AnyWindowHandle, AppContext as _, Application, AsyncApp,
            BackgroundExecutor, Bounds, Capslock, ClipboardItem, Context, CursorStyle,
            DispatchEventResult, Entity, ForegroundExecutor, GpuSpecs, HeadlessAtlas, IntoElement,
            Keymap, Menu, MenuItem, Modifiers, NoopTextSystem, PathPromptOptions, Pixels, Platform,
            PlatformAtlas, PlatformDisplay, PlatformInfo, PlatformInput, PlatformInputHandler,
            PlatformKeyboardLayout, PlatformKeyboardMapper, PlatformTextSystem, PlatformWindow,
            Point, PromptButton, PromptLevel, QuitMode, Render, RequestFrameOptions, Result, Scene,
            Size, Task, ThermalState, Window, WindowAppearance, WindowBackgroundAppearance,
            WindowBounds, WindowButtonLayout, WindowControlArea, WindowOptions, WindowParams,
            WindowVisibility, WindowingModes, WindowingRequest, point, px, size,
        };
        use gpui_util::collections::FxHashMap;
        use x11rb::protocol::xproto;

        use crate::linux::LinuxPlatform;

        use super::super::super::{
            Callbacks, DrawOutcome, FrameDemand, FrameWakerOwner, window_frame_waker,
        };
        use super::super::{
            DeferredRefreshWakes, RefreshHost, RefreshSlot, RefreshState, RefreshWindow,
            install_refresh_timer, register_deferred_wake_source, wake_refresh_loop_or_defer,
        };

        #[derive(Clone)]
        struct TestClientPtr {
            host: Weak<RefCell<TestLifecycleHost>>,
            deferred_wakes: Rc<DeferredRefreshWakes>,
        }

        impl TestClientPtr {
            fn wake_refresh_loop(&self, x_window: xproto::Window) {
                wake_refresh_loop_or_defer(&self.host, &self.deferred_wakes, x_window);
            }

            fn drop_window(&self, x_window: xproto::Window) {
                let Some(host) = self.host.upgrade() else {
                    return;
                };
                let mut state = host.borrow_mut();
                if let Some(entry) = state.windows.remove(&x_window)
                    && let Some(RefreshState::PeriodicRefresh {
                        event_loop_token, ..
                    }) = entry.refresh_state
                {
                    state.loop_handle.remove(event_loop_token);
                }
            }
        }

        struct TestLifecycleWindowState {
            bounds: Bounds<Pixels>,
            executor: ForegroundExecutor,
            input_handler: Option<PlatformInputHandler>,
            title: Option<String>,
            is_fullscreen: bool,
            draws: usize,
        }

        #[derive(Clone)]
        struct TestLifecycleWindowPtr {
            state: Rc<RefCell<TestLifecycleWindowState>>,
            callbacks: Rc<RefCell<Callbacks>>,
            client: TestClientPtr,
            demand: Rc<FrameDemand>,
            x_window: xproto::Window,
        }

        impl FrameWakerOwner for TestLifecycleWindowPtr {
            type WakeClient = TestClientPtr;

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

        impl TestLifecycleWindowPtr {
            fn close(&self) {
                let mut callbacks = self.callbacks.borrow_mut();
                if let Some(fun) = callbacks.close.take() {
                    fun();
                }
            }

            fn schedule_frame(&self) {
                self.demand.wake();
                self.client.wake_refresh_loop(self.x_window);
            }
        }

        impl RefreshWindow for TestLifecycleWindowPtr {
            fn begin_frame(&self) {
                self.demand.begin_frame();
            }

            fn refresh(&self, mut options: RequestFrameOptions) {
                let callback = self.callbacks.borrow_mut().request_frame.take();
                if let Some(mut fun) = callback {
                    options.force_render |= self.demand.take_force_render();
                    options.require_presentation |= self.demand.take_require_presentation();
                    fun(options);
                    self.callbacks.borrow_mut().request_frame = Some(fun);
                }
            }

            fn should_park_after_frame(&self) -> bool {
                self.demand.should_park_after_frame()
            }

            fn has_pending_wake(&self) -> bool {
                self.demand.has_pending_wake()
            }

            fn did_park(&self) {
                self.demand.did_park();
            }
        }

        struct TestLifecycleWindow(TestLifecycleWindowPtr);

        impl Drop for TestLifecycleWindow {
            fn drop(&mut self) {
                let executor = self.0.state.borrow().executor.clone();
                self.0.client.drop_window(self.0.x_window);
                let this_ptr = self.0.clone();
                executor.spawn(async move { this_ptr.close() }).detach();
            }
        }

        impl raw_window_handle::HasWindowHandle for TestLifecycleWindow {
            fn window_handle(
                &self,
            ) -> std::result::Result<
                raw_window_handle::WindowHandle<'_>,
                raw_window_handle::HandleError,
            > {
                Err(raw_window_handle::HandleError::NotSupported)
            }
        }

        impl raw_window_handle::HasDisplayHandle for TestLifecycleWindow {
            fn display_handle(
                &self,
            ) -> std::result::Result<
                raw_window_handle::DisplayHandle<'_>,
                raw_window_handle::HandleError,
            > {
                Err(raw_window_handle::HandleError::NotSupported)
            }
        }

        impl PlatformWindow for TestLifecycleWindow {
            fn bounds(&self) -> Bounds<Pixels> {
                self.0.state.borrow().bounds
            }

            fn is_maximized(&self) -> bool {
                false
            }

            fn window_bounds(&self) -> WindowBounds {
                WindowBounds::Windowed(self.bounds())
            }

            fn content_size(&self) -> Size<Pixels> {
                self.bounds().size
            }

            fn resize(&mut self, size: Size<Pixels>) {
                self.0.state.borrow_mut().bounds.size = size;
            }

            fn scale_factor(&self) -> f32 {
                1.0
            }

            fn appearance(&self) -> WindowAppearance {
                WindowAppearance::Light
            }

            fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
                None
            }

            fn mouse_position(&self) -> Point<Pixels> {
                Point::default()
            }

            fn modifiers(&self) -> Modifiers {
                Modifiers::default()
            }

            fn capslock(&self) -> Capslock {
                Capslock::default()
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
            ) -> Option<oneshot::Receiver<usize>> {
                None
            }

            fn activate(&self) {}

            fn is_active(&self) -> bool {
                true
            }

            fn visibility(&self) -> WindowVisibility {
                WindowVisibility::Visible
            }

            fn is_hovered(&self) -> bool {
                false
            }

            fn background_appearance(&self) -> WindowBackgroundAppearance {
                WindowBackgroundAppearance::Opaque
            }

            fn set_title(&mut self, title: &str) {
                self.0.state.borrow_mut().title = Some(title.to_owned());
            }

            fn get_title(&self) -> String {
                self.0.state.borrow().title.clone().unwrap_or_default()
            }

            fn set_background_appearance(&self, _background: WindowBackgroundAppearance) {}

            fn minimize(&self) {}

            fn zoom(&self) {}

            fn toggle_fullscreen(&self) {
                let mut state = self.0.state.borrow_mut();
                state.is_fullscreen = !state.is_fullscreen;
            }

            fn is_fullscreen(&self) -> bool {
                self.0.state.borrow().is_fullscreen
            }

            fn frame_waker(&self) -> Option<Rc<dyn Fn()>> {
                Some(window_frame_waker(&self.0))
            }

            fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
                self.0.callbacks.borrow_mut().request_frame = Some(callback);
            }

            fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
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

            fn on_display_changed(&self, _callback: Box<dyn FnMut()>) {}

            fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
                self.0.callbacks.borrow_mut().should_close = Some(callback);
            }

            fn on_close(&self, callback: Box<dyn FnOnce()>) {
                self.0.callbacks.borrow_mut().close = Some(callback);
            }

            fn on_hit_test_window_control(
                &self,
                _callback: Box<dyn FnMut() -> Option<WindowControlArea>>,
            ) {
            }

            fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
                self.0.callbacks.borrow_mut().appearance_changed = Some(callback);
            }

            fn on_button_layout_changed(&self, callback: Box<dyn FnMut()>) {
                self.0.callbacks.borrow_mut().button_layout_changed = Some(callback);
            }

            fn draw(&self, _scene: &Scene) {
                self.0.state.borrow_mut().draws += 1;
                self.0.demand.complete_draw(
                    DrawOutcome::Presented {
                        needs_redraw: false,
                    },
                    || self.0.schedule_frame(),
                );
            }

            fn schedule_frame(&self) {
                self.0.schedule_frame();
            }

            fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
                Arc::new(HeadlessAtlas::default())
            }

            fn is_subpixel_rendering_supported(&self) -> bool {
                false
            }

            fn update_ime_position(&self, _bounds: Bounds<Pixels>) {}

            fn gpu_specs(&self) -> Option<GpuSpecs> {
                None
            }
        }

        struct WindowProbe {
            x_window: xproto::Window,
            state: Weak<RefCell<TestLifecycleWindowState>>,
            callbacks: Weak<RefCell<Callbacks>>,
            demand: Weak<FrameDemand>,
        }

        struct TestLifecycleWindowEntry {
            window: TestLifecycleWindowPtr,
            refresh_state: Option<RefreshState>,
            refresh_generation: u64,
            is_visible: bool,
            is_mapped: bool,
        }

        struct TestLifecycleHost {
            this: Weak<RefCell<Self>>,
            loop_handle: LoopHandle<'static, ()>,
            next_x_window: xproto::Window,
            windows: FxHashMap<xproto::Window, TestLifecycleWindowEntry>,
            probes: Vec<WindowProbe>,
        }

        impl RefreshHost for TestLifecycleHost {
            type Window = TestLifecycleWindowPtr;

            fn weak_self(&self) -> Weak<RefCell<Self>> {
                self.this.clone()
            }

            fn loop_handle(&self) -> &LoopHandle<'static, ()> {
                &self.loop_handle
            }

            fn refresh_slot(
                &mut self,
                x_window: xproto::Window,
            ) -> Option<RefreshSlot<'_, Self::Window>> {
                let entry = self.windows.get_mut(&x_window)?;
                Some(RefreshSlot {
                    window: &entry.window,
                    refresh_state: &mut entry.refresh_state,
                    refresh_generation: &mut entry.refresh_generation,
                    is_visible: entry.is_visible,
                })
            }

            fn mapped_window(&self, x_window: xproto::Window) -> Option<Self::Window> {
                self.windows
                    .get(&x_window)
                    .and_then(|entry| entry.is_mapped.then(|| entry.window.clone()))
            }

            fn collect_events(_host: &Rc<RefCell<Self>>) {}
        }

        struct TestGpuiPlatform {
            inner: LinuxPlatform,
            host: Rc<RefCell<TestLifecycleHost>>,
            deferred_wakes: Rc<DeferredRefreshWakes>,
            text_system: Arc<dyn PlatformTextSystem>,
        }

        impl Platform for TestGpuiPlatform {
            fn platform_info(&self) -> PlatformInfo {
                self.inner.platform_info()
            }

            fn background_executor(&self) -> BackgroundExecutor {
                self.inner.background_executor()
            }

            fn foreground_executor(&self) -> ForegroundExecutor {
                self.inner.foreground_executor()
            }

            fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
                self.text_system.clone()
            }

            fn run(&self, on_finish_launching: Box<dyn FnOnce()>) {
                self.inner.run(on_finish_launching);
            }

            fn quit(&self) {
                self.inner.quit();
            }

            fn set_initial_windowing(&self, request: WindowingRequest) {
                self.inner.set_initial_windowing(request);
            }

            fn request_windowing(&self, request: WindowingRequest) -> Task<Result<()>> {
                self.inner.request_windowing(request)
            }

            fn restart(&self, binary_path: Option<PathBuf>, arguments: Vec<OsString>) {
                self.inner.restart(binary_path, arguments);
            }

            fn activate(&self, ignoring_other_apps: bool) {
                self.inner.activate(ignoring_other_apps);
            }

            fn hide(&self) {
                self.inner.hide();
            }

            fn hide_other_apps(&self) {
                self.inner.hide_other_apps();
            }

            fn unhide_other_apps(&self) {
                self.inner.unhide_other_apps();
            }

            fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
                self.inner.displays()
            }

            fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
                self.inner.primary_display()
            }

            fn on_displays_changed(&self, callback: Box<dyn FnMut()>) {
                self.inner.on_displays_changed(callback);
            }

            fn active_window(&self) -> Option<AnyWindowHandle> {
                self.inner.active_window()
            }

            fn window_stack(&self) -> Option<Vec<AnyWindowHandle>> {
                self.inner.window_stack()
            }

            fn open_window(
                &self,
                _handle: AnyWindowHandle,
                options: WindowParams,
            ) -> Result<Box<dyn PlatformWindow>> {
                let mut host = self.host.borrow_mut();
                let x_window = host.next_x_window;
                host.next_x_window += 1;

                let ptr = TestLifecycleWindowPtr {
                    state: Rc::new(RefCell::new(TestLifecycleWindowState {
                        bounds: options.bounds,
                        executor: self.inner.foreground_executor(),
                        input_handler: None,
                        title: None,
                        is_fullscreen: false,
                        draws: 0,
                    })),
                    callbacks: Rc::new(RefCell::new(Callbacks::default())),
                    client: TestClientPtr {
                        host: host.this.clone(),
                        deferred_wakes: self.deferred_wakes.clone(),
                    },
                    demand: Rc::new(FrameDemand::default()),
                    x_window,
                };
                let event_loop_token = install_refresh_timer(&*host, x_window, 0);
                host.probes.push(WindowProbe {
                    x_window,
                    state: Rc::downgrade(&ptr.state),
                    callbacks: Rc::downgrade(&ptr.callbacks),
                    demand: Rc::downgrade(&ptr.demand),
                });
                host.windows.insert(
                    x_window,
                    TestLifecycleWindowEntry {
                        window: ptr.clone(),
                        refresh_state: Some(RefreshState::PeriodicRefresh {
                            refresh_rate: Duration::from_millis(2),
                            event_loop_token,
                            generation: 0,
                        }),
                        refresh_generation: 0,
                        is_visible: true,
                        is_mapped: true,
                    },
                );
                Ok(Box::new(TestLifecycleWindow(ptr)))
            }

            fn window_appearance(&self) -> WindowAppearance {
                self.inner.window_appearance()
            }

            fn button_layout(&self) -> Option<WindowButtonLayout> {
                self.inner.button_layout()
            }

            fn text_scale_factor(&self) -> f32 {
                self.inner.text_scale_factor()
            }

            fn on_text_scale_factor_change(&self, callback: Box<dyn FnMut()>) {
                self.inner.on_text_scale_factor_change(callback);
            }

            fn open_url(&self, url: &str) {
                self.inner.open_url(url);
            }

            fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>) {
                self.inner.on_open_urls(callback);
            }

            fn register_url_scheme(&self, url: &str) -> Task<Result<()>> {
                self.inner.register_url_scheme(url)
            }

            fn prompt_for_paths(
                &self,
                options: PathPromptOptions,
            ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
                self.inner.prompt_for_paths(options)
            }

            fn prompt_for_new_path(
                &self,
                directory: &Path,
                suggested_name: Option<&str>,
            ) -> oneshot::Receiver<Result<Option<PathBuf>>> {
                self.inner.prompt_for_new_path(directory, suggested_name)
            }

            fn can_select_mixed_files_and_dirs(&self) -> bool {
                self.inner.can_select_mixed_files_and_dirs()
            }

            fn reveal_path(&self, path: &Path) {
                self.inner.reveal_path(path);
            }

            fn open_with_system(&self, path: &Path) {
                self.inner.open_with_system(path);
            }

            fn on_quit(&self, callback: Box<dyn FnMut() -> bool>) {
                self.inner.on_quit(callback);
            }

            fn on_reopen(&self, callback: Box<dyn FnMut()>) {
                self.inner.on_reopen(callback);
            }

            fn on_system_sleep(&self, callback: Box<dyn FnMut()>) {
                self.inner.on_system_sleep(callback);
            }

            fn on_system_wake(&self, callback: Box<dyn FnMut()>) {
                self.inner.on_system_wake(callback);
            }

            fn set_menus(&self, menus: Vec<Menu>, keymap: &Keymap) {
                self.inner.set_menus(menus, keymap);
            }

            fn set_dock_menu(&self, menu: Vec<MenuItem>, keymap: &Keymap) {
                self.inner.set_dock_menu(menu, keymap);
            }

            fn on_app_menu_action(&self, callback: Box<dyn FnMut(&dyn Action)>) {
                self.inner.on_app_menu_action(callback);
            }

            fn on_will_open_app_menu(&self, callback: Box<dyn FnMut()>) {
                self.inner.on_will_open_app_menu(callback);
            }

            fn on_validate_app_menu_command(&self, callback: Box<dyn FnMut(&dyn Action) -> bool>) {
                self.inner.on_validate_app_menu_command(callback);
            }

            fn thermal_state(&self) -> ThermalState {
                self.inner.thermal_state()
            }

            fn on_thermal_state_change(&self, callback: Box<dyn FnMut()>) {
                self.inner.on_thermal_state_change(callback);
            }

            fn prevent_idle_sleep(&self, reason: &str) -> Task<Result<ActivityGuard>> {
                self.inner.prevent_idle_sleep(reason)
            }

            fn app_path(&self) -> Result<PathBuf> {
                self.inner.app_path()
            }

            fn path_for_auxiliary_executable(&self, name: &str) -> Result<PathBuf> {
                self.inner.path_for_auxiliary_executable(name)
            }

            fn set_cursor_style(&self, style: CursorStyle) {
                self.inner.set_cursor_style(style);
            }

            fn hide_cursor_until_mouse_moves(&self) {
                self.inner.hide_cursor_until_mouse_moves();
            }

            fn is_cursor_visible(&self) -> bool {
                self.inner.is_cursor_visible()
            }

            fn should_auto_hide_scrollbars(&self) -> bool {
                self.inner.should_auto_hide_scrollbars()
            }

            fn read_from_clipboard(&self) -> Option<ClipboardItem> {
                self.inner.read_from_clipboard()
            }

            fn write_to_clipboard(&self, item: ClipboardItem) {
                self.inner.write_to_clipboard(item);
            }

            fn read_from_primary(&self) -> Option<ClipboardItem> {
                self.inner.read_from_primary()
            }

            fn write_to_primary(&self, item: ClipboardItem) {
                self.inner.write_to_primary(item);
            }

            fn write_credentials(
                &self,
                url: &str,
                username: &str,
                password: &[u8],
            ) -> Task<Result<()>> {
                self.inner.write_credentials(url, username, password)
            }

            fn read_credentials(&self, url: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
                self.inner.read_credentials(url)
            }

            fn delete_credentials(&self, url: &str) -> Task<Result<()>> {
                self.inner.delete_credentials(url)
            }

            fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
                self.inner.keyboard_layout()
            }

            fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
                self.inner.keyboard_mapper()
            }

            fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>) {
                self.inner.on_keyboard_layout_change(callback);
            }
        }

        struct LifecycleTestView {
            revision: usize,
            renders: Rc<Cell<usize>>,
            last_rendered_revision: Rc<Cell<usize>>,
        }

        impl Render for LifecycleTestView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                self.last_rendered_revision.set(self.revision);
                gpui::Empty
            }
        }

        fn test_window_options() -> WindowOptions {
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.0), px(0.0)),
                    size(px(320.0), px(240.0)),
                ))),
                ..WindowOptions::default()
            }
        }

        fn window_is_parked(
            host: &Rc<RefCell<TestLifecycleHost>>,
            x_window: xproto::Window,
        ) -> bool {
            matches!(
                host.borrow()
                    .windows
                    .get(&x_window)
                    .and_then(|entry| entry.refresh_state.as_ref()),
                Some(RefreshState::Parked { .. })
            )
        }

        async fn drain_foreground_turns(cx: &AsyncApp, turns: usize) {
            for _ in 0..turns {
                let (tx, rx) = oneshot::channel::<()>();
                cx.foreground_executor()
                    .spawn(async move {
                        let _ = tx.send(());
                    })
                    .detach();
                let _ = rx.await;
            }
        }

        async fn wait_until(
            cx: &AsyncApp,
            timeout: Duration,
            mut condition: impl FnMut() -> bool,
        ) -> bool {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if condition() {
                    return true;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(2))
                    .await;
            }
            condition()
        }

        #[test]
        fn closing_gpui_window_releases_state_and_callbacks_while_other_window_stays_usable() {
            let inner = LinuxPlatform::new(WindowingModes::HEADLESS);
            inner.set_initial_windowing(WindowingRequest::Headless);
            let loop_handle = inner.loop_handle();
            let (wake_ping, wake_ping_source) = make_ping().unwrap();
            let deferred_wakes = Rc::new(DeferredRefreshWakes::new(wake_ping));
            let host = Rc::new_cyclic(|this| {
                RefCell::new(TestLifecycleHost {
                    this: this.clone(),
                    loop_handle,
                    next_x_window: 1,
                    windows: FxHashMap::default(),
                    probes: Vec::new(),
                })
            });
            register_deferred_wake_source(
                &host.borrow().loop_handle,
                wake_ping_source,
                Rc::downgrade(&host),
                deferred_wakes.clone(),
            )
            .unwrap();

            let platform = Rc::new(TestGpuiPlatform {
                inner,
                host: host.clone(),
                deferred_wakes: deferred_wakes.clone(),
                text_system: Arc::new(NoopTextSystem::new()),
            });
            let completed = Rc::new(Cell::new(false));
            let host_for_app = host;
            let deferred_for_app = deferred_wakes;
            let completed_for_app = completed.clone();

            Application::with_platform(platform)
                .with_quit_mode(QuitMode::Explicit)
                .run(move |cx| {
                    cx.spawn(async move |cx| {
                        let renders_a = Rc::new(Cell::new(0usize));
                        let last_revision_a = Rc::new(Cell::new(0usize));
                        let entity_a_slot: Rc<RefCell<Option<Entity<LifecycleTestView>>>> =
                            Rc::new(RefCell::new(None));

                        let window_a = cx
                            .open_window(test_window_options(), {
                                let renders_a = renders_a.clone();
                                let last_revision_a = last_revision_a.clone();
                                let entity_a_slot = entity_a_slot.clone();
                                move |_, cx| {
                                    let entity = cx.new(|_| LifecycleTestView {
                                        revision: 0,
                                        renders: renders_a,
                                        last_rendered_revision: last_revision_a,
                                    });
                                    *entity_a_slot.borrow_mut() = Some(entity.clone());
                                    entity
                                }
                            })
                            .await
                            .expect("open window A");

                        let window_b = cx
                            .open_window(test_window_options(), |_, cx| {
                                cx.new(|_| LifecycleTestView {
                                    revision: 0,
                                    renders: Rc::new(Cell::new(0)),
                                    last_rendered_revision: Rc::new(Cell::new(0)),
                                })
                            })
                            .await
                            .expect("open window B");

                        let _window_c = cx
                            .open_window(test_window_options(), |_, cx| {
                                cx.new(|_| LifecycleTestView {
                                    revision: 0,
                                    renders: Rc::new(Cell::new(0)),
                                    last_rendered_revision: Rc::new(Cell::new(0)),
                                })
                            })
                            .await
                            .expect("open window C");

                        let probes = std::mem::take(&mut host_for_app.borrow_mut().probes);
                        assert_eq!(probes.len(), 3);
                        let [probe_a, probe_b, probe_c]: [WindowProbe; 3] = probes
                            .try_into()
                            .unwrap_or_else(|_| panic!("expected 3 window probes"));

                        // Wait until all three GPUI windows have rendered at least once and parked.
                        assert!(
                            wait_until(cx, Duration::from_secs(2), || {
                                renders_a.get() >= 1
                                    && window_is_parked(&host_for_app, probe_a.x_window)
                                    && window_is_parked(&host_for_app, probe_b.x_window)
                                    && window_is_parked(&host_for_app, probe_c.x_window)
                            })
                            .await,
                            "opened GPUI windows should render and park when idle"
                        );

                        // App-driven close of window B (with no extra external waker clone held):
                        // GPUI's registered request_frame callback and frame_waker must not keep
                        // window B's state, callbacks, or demand alive after close.
                        cx.update(|cx| {
                            window_b
                                .update(cx, |_, window, _| window.remove_window())
                                .expect("close window B via GPUI")
                        });
                        drain_foreground_turns(cx, 8).await;

                        assert!(
                            !host_for_app.borrow().windows.contains_key(&probe_b.x_window),
                            "closed window B must be removed from the X11 window map"
                        );
                        assert!(
                            probe_b.state.upgrade().is_none(),
                            "window B state leaked after GPUI close"
                        );
                        assert!(
                            probe_b.callbacks.upgrade().is_none(),
                            "window B callbacks leaked after GPUI close"
                        );
                        assert!(
                            probe_b.demand.upgrade().is_none(),
                            "window B frame demand leaked after GPUI close"
                        );

                        // WM-driven close of window C (mirroring WM_DELETE_WINDOW -> window.close()),
                        // while holding an external stale waker clone beyond close.
                        let stale_waker_c = {
                            let c_ptr = host_for_app
                                .borrow()
                                .windows
                                .get(&probe_c.x_window)
                                .expect("window C should exist before WM close")
                                .window
                                .clone();
                            let waker = window_frame_waker(&c_ptr);
                            c_ptr.close();
                            waker
                        };
                        drain_foreground_turns(cx, 8).await;

                        assert!(
                            !host_for_app.borrow().windows.contains_key(&probe_c.x_window),
                            "WM-closed window C must be removed from the X11 window map"
                        );
                        assert!(
                            probe_c.state.upgrade().is_none(),
                            "window C state leaked after WM close"
                        );
                        assert!(
                            probe_c.callbacks.upgrade().is_none(),
                            "window C callbacks leaked after WM close"
                        );
                        assert!(
                            probe_c.demand.upgrade().is_none(),
                            "window C frame demand leaked after WM close"
                        );

                        // Invoking a stale waker after close must be a harmless no-op.
                        stale_waker_c();
                        drain_foreground_turns(cx, 4).await;
                        assert!(!host_for_app.borrow().windows.contains_key(&probe_c.x_window));
                        assert!(deferred_for_app.pending.borrow().is_empty());

                        // Remaining window A is still parked and stays usable: notifying its
                        // view wakes its refresh loop via GPUI's real frame_waker, redraws the
                        // new revision, and re-parks cleanly.
                        let draws_before = probe_a
                            .state
                            .upgrade()
                            .expect("window A state should remain alive")
                            .borrow()
                            .draws;
                        let renders_before = renders_a.get();
                        assert!(window_is_parked(&host_for_app, probe_a.x_window));

                        let entity_a = entity_a_slot
                            .borrow_mut()
                            .take()
                            .expect("window A root entity should be recorded");
                        cx.update(|cx| {
                            entity_a.update(cx, |view, cx| {
                                view.revision = 1;
                                cx.notify();
                            });
                        });

                        assert!(
                            wait_until(cx, Duration::from_secs(2), || {
                                last_revision_a.get() == 1
                                    && renders_a.get() > renders_before
                                    && probe_a
                                        .state
                                        .upgrade()
                                        .is_some_and(|state| state.borrow().draws > draws_before)
                                    && window_is_parked(&host_for_app, probe_a.x_window)
                            })
                            .await,
                            "remaining window A should wake via GPUI's frame_waker, redraw, and re-park"
                        );

                        // Closing window A releases it as well.
                        cx.update(|cx| {
                            window_a
                                .update(cx, |_, window, _| window.remove_window())
                                .expect("close window A via GPUI")
                        });
                        drain_foreground_turns(cx, 8).await;

                        assert!(probe_a.state.upgrade().is_none());
                        assert!(probe_a.callbacks.upgrade().is_none());
                        assert!(probe_a.demand.upgrade().is_none());

                        completed_for_app.set(true);
                        cx.update(|cx| cx.quit());
                    })
                    .detach();
                });

            assert!(completed.get(), "lifecycle test scenario did not complete");
        }
    }
}
