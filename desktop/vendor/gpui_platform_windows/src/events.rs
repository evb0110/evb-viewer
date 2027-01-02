use std::{cell::Cell, rc::Rc, sync::atomic::Ordering};

use anyhow::Context as _;
use evb_pointer::{PointerSample, Source};
use gpui_util::ResultExt;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::SystemServices::*,
        UI::{
            Controls::*,
            HiDpi::*,
            Input::{
                GetCurrentInputMessageSource, IMDT_TOUCH, INPUT_MESSAGE_DEVICE_TYPE,
                INPUT_MESSAGE_SOURCE, Ime::*, KeyboardAndMouse::*, Pointer::*,
            },
            WindowsAndMessaging::*,
        },
    },
    core::PCWSTR,
};

#[cfg(feature = "d3d11")]
use crate::graphics::GraphicsSession;
use crate::*;
use gpui::*;

pub(crate) const WM_GPUI_CURSOR_STYLE_CHANGED: u32 = WM_USER + 1;
pub(crate) const WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD: u32 = WM_GPUI_CURSOR_STYLE_CHANGED + 1;
pub(crate) const WM_GPUI_DOCK_MENU_ACTION: u32 = WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD + 1;
pub(crate) const WM_GPUI_FORCE_UPDATE_WINDOW: u32 = WM_GPUI_DOCK_MENU_ACTION + 1;
pub(crate) const WM_GPUI_KEYBOARD_LAYOUT_CHANGED: u32 = WM_GPUI_FORCE_UPDATE_WINDOW + 1;
pub(crate) const WM_GPUI_GPU_DEVICE_LOST: u32 = WM_GPUI_KEYBOARD_LAYOUT_CHANGED + 1;
pub(crate) const WM_GPUI_PRESENTABILITY_CHANGED: u32 = WM_GPUI_GPU_DEVICE_LOST + 1;

const SIZE_MOVE_LOOP_TIMER_ID: usize = 1;

/// The part of the window's monitor that the taskbar leaves free.
fn work_area(handle: HWND) -> Option<Size<DevicePixels>> {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a valid `MONITORINFO` with its size set.
    let known = unsafe {
        GetMonitorInfoW(
            MonitorFromWindow(handle, MONITOR_DEFAULTTONEAREST),
            &mut info,
        )
    };
    let area = info.rcWork;
    known.as_bool().then(|| {
        size(
            DevicePixels(area.right - area.left),
            DevicePixels(area.bottom - area.top),
        )
    })
}

/// Coordinates window draws on the UI thread. Owned by the platform and
/// shared with every window (like `WindowsPlatformState::cursor_visible`),
/// because the coordination is inherently cross-window: while window A is
/// drawing, a re-entrant paint request for window B must be deferred.
pub(crate) struct DrawCoordinator {
    /// Whether some window is currently inside `draw_window`. Win32 can
    /// re-enter the window procedure while a draw is in progress (e.g.
    /// cross-thread `SendMessage` dispatch during message pumping, or modal
    /// message loops entered by COM calls), and drawing re-entrantly would
    /// nest GPUI draws. Nested draws are wasted work whose output is
    /// immediately redrawn, so we defer them instead.
    drawing: Cell<bool>,
    /// Set by [`WindowsPlatform::thermal_state`] when GPUI's `on_request_frame`
    /// callback actually enters its non-deferred body. GPUI invokes
    /// `thermal_state()` on every non-deferred frame (including legitimate
    /// clean frames) and skips it only when `draw_in_progress()` causes an
    /// immediate early return, giving `draw_window` a definite deferral signal
    /// without retrying clean frames.
    frame_entered: Cell<bool>,
}

impl DrawCoordinator {
    pub(crate) fn new() -> Self {
        Self {
            drawing: Cell::new(false),
            frame_entered: Cell::new(false),
        }
    }

    pub(crate) fn clear_frame_entered(&self) {
        self.frame_entered.set(false);
    }

    pub(crate) fn mark_frame_entered(&self) {
        self.frame_entered.set(true);
    }

    pub(crate) fn frame_entered(&self) -> bool {
        self.frame_entered.get()
    }

    #[cfg(test)]
    pub(crate) fn is_drawing(&self) -> bool {
        self.drawing.get()
    }

    fn try_begin_draw(&self) -> Option<DrawWindowGuard<'_>> {
        // This only covers the `draw_window` span (which extends past the GPUI
        // draw, through presentation and IME updates). Requests that arrive
        // re-entrantly during GPUI-initiated draws (e.g. key dispatch or
        // opening a window draws synchronously) are deferred by GPUI's
        // `on_request_frame` callback itself, which no-ops in that case.
        if self.drawing.get() {
            None
        } else {
            self.drawing.set(true);
            Some(DrawWindowGuard { coordinator: self })
        }
    }
}

struct DrawWindowGuard<'a> {
    coordinator: &'a DrawCoordinator,
}

impl Drop for DrawWindowGuard<'_> {
    fn drop(&mut self) {
        self.coordinator.drawing.set(false);
    }
}

fn pen_sample(
    pen: &POINTER_PEN_INFO,
    history: &[POINTER_PEN_INFO],
    offset: POINT,
    scale: f32,
) -> (PointerSample, Point<Pixels>, MouseButton) {
    let position = |p: &POINTER_PEN_INFO| {
        let pt = p.pointerInfo.ptPixelLocation;
        logical_point((pt.x + offset.x) as f32, (pt.y + offset.y) as f32, scale)
    };
    let mut sample = PointerSample::new(
        if pen.penFlags & (PEN_FLAG_ERASER | PEN_FLAG_INVERTED) != 0 {
            Source::Eraser
        } else {
            Source::Pen
        },
    );
    let info = &pen.pointerInfo;
    let button = if pen.penFlags & PEN_FLAG_BARREL != 0
        || info.pointerFlags.contains(POINTER_FLAG_SECONDBUTTON)
        || info.ButtonChangeType == POINTER_CHANGE_SECONDBUTTON_UP
    {
        MouseButton::Right
    } else {
        MouseButton::Left
    };
    if pen.penMask & PEN_MASK_PRESSURE != 0 {
        sample.pressure = Some(pen.pressure as f32 / 1024.);
    }
    let tilt = PEN_MASK_TILT_X | PEN_MASK_TILT_Y;
    if pen.penMask & tilt == tilt {
        sample.tilt = Some([pen.tiltX as f32, pen.tiltY as f32]);
    }
    // GetPointerPenInfoHistory puts the most recent contact first.
    sample.coalesced = history
        .iter()
        .rev()
        .map(|h| {
            let p = position(h);
            [p.x.into(), p.y.into()]
        })
        .collect();
    (sample, position(pen), button)
}

fn mouse_source(device: INPUT_MESSAGE_DEVICE_TYPE) -> Source {
    if device == IMDT_TOUCH {
        Source::Touch
    } else {
        Source::Mouse
    }
}

fn mouse_sample() -> PointerSample {
    let mut source = INPUT_MESSAGE_SOURCE::default();
    let _ = unsafe { GetCurrentInputMessageSource(&mut source) };
    PointerSample::new(mouse_source(source.deviceType))
}

/// `SPI_GETWHEELSCROLLLINES` and `SPI_GETWHEELSCROLLCHARS` value for one screen per notch.
const WHEEL_PAGESCROLL: u32 = u32::MAX;

/// The scroll of `notches` wheel notches under the system's lines or characters per notch.
fn wheel_delta(
    notches: f32,
    amount: u32,
    window: Size<Pixels>,
    horizontal: bool,
    control: bool,
) -> ScrollDelta {
    // "One screen at a time" is a sentinel, not a count. Control-wheel zooms, so it keeps
    // the default of three whatever the scroll setting says.
    let page = amount == WHEEL_PAGESCROLL;
    if page && !control {
        let distance = |length: Pixels| length * notches;
        return ScrollDelta::Pixels(if horizontal {
            point(distance(window.width), px(0.0))
        } else {
            point(px(0.0), distance(window.height))
        });
    }
    let distance = notches * if page { 3.0 } else { amount as f32 };
    ScrollDelta::Lines(if horizontal {
        point(distance, 0.0)
    } else {
        point(0.0, distance)
    })
}

/// Tells the app the notches while it hears a wheel message that moves a screen for each.
fn with_screen_notches<T>(
    notches: f32,
    amount: u32,
    control: bool,
    deliver: impl FnOnce() -> T,
) -> T {
    let screens = (amount == WHEEL_PAGESCROLL && !control).then_some(notches);
    evb_pointer::SCREEN_NOTCHES.set(screens);
    let result = deliver();
    evb_pointer::SCREEN_NOTCHES.set(None);
    result
}

#[cfg(test)]
mod wheel_tests {
    use super::*;
    use std::prelude::v1::test;

    #[test]
    fn a_page_per_notch_scrolls_the_window_not_billions_of_lines() {
        let window = size(px(800.0), px(600.0));
        let delta = |amount, horizontal, control| {
            wheel_delta(-1.0, amount, window, horizontal, control).pixel_delta(px(20.0))
        };
        assert_eq!(
            delta(WHEEL_PAGESCROLL, false, false),
            point(px(0.0), px(-600.0))
        );
        assert_eq!(
            delta(WHEEL_PAGESCROLL, true, false),
            point(px(-800.0), px(0.0))
        );
        assert_eq!(
            delta(WHEEL_PAGESCROLL, false, true),
            point(px(0.0), px(-60.0))
        );
        assert_eq!(delta(5, false, false), point(px(0.0), px(-100.0)));
    }

    #[test]
    fn only_a_page_per_notch_tells_the_app_its_notches() {
        let told = |amount, control| {
            with_screen_notches(-2.0, amount, control, || evb_pointer::SCREEN_NOTCHES.get())
        };
        assert_eq!(told(WHEEL_PAGESCROLL, false), Some(-2.0));
        assert_eq!(told(WHEEL_PAGESCROLL, true), None);
        assert_eq!(told(3, false), None);
        assert_eq!(evb_pointer::SCREEN_NOTCHES.get(), None);
    }
}

#[cfg(test)]
mod pen_tests {
    use super::*;
    use std::prelude::v1::test;
    use windows::Win32::UI::Input::{IMDT_MOUSE, IMDT_TOUCHPAD};

    fn pen(x: i32, flags: u32) -> POINTER_PEN_INFO {
        POINTER_PEN_INFO {
            pointerInfo: POINTER_INFO {
                ptPixelLocation: POINT { x, y: 300 },
                ..Default::default()
            },
            penFlags: flags,
            ..Default::default()
        }
    }

    #[test]
    fn an_inverted_tip_and_a_barrel_are_distinct_from_an_ordinary_tip() {
        let sample = |pen: POINTER_PEN_INFO| {
            let (sample, _, button) = pen_sample(&pen, &[], POINT::default(), 1.);
            (sample.source, button)
        };
        assert_eq!(
            sample(pen(0, PEN_FLAG_ERASER)),
            (Source::Eraser, MouseButton::Left)
        );
        assert_eq!(
            sample(pen(0, PEN_FLAG_INVERTED)),
            (Source::Eraser, MouseButton::Left)
        );
        assert_eq!(
            sample(pen(0, PEN_FLAG_NONE)),
            (Source::Pen, MouseButton::Left)
        );
        assert_eq!(
            sample(pen(0, PEN_FLAG_BARREL)),
            (Source::Pen, MouseButton::Right)
        );
        let mut lift = pen(0, PEN_FLAG_NONE);
        lift.pointerInfo.ButtonChangeType = POINTER_CHANGE_SECONDBUTTON_UP;
        assert_eq!(sample(lift), (Source::Pen, MouseButton::Right));
    }

    #[test]
    fn newest_first_screen_history_becomes_logical_client_positions() {
        let mut end = pen(260, PEN_FLAG_NONE);
        end.penMask = PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y;
        end.pressure = 512;
        end.tiltX = -23;
        end.tiltY = 41;
        let history = [end, pen(245, 0), pen(230, 0)];
        let (sample, pos, _) = pen_sample(&end, &history, POINT { x: -200, y: -90 }, 1.5);
        assert_eq!(pos, point(px(40.), px(140.)));
        assert_eq!(sample.pressure, Some(0.5));
        assert_eq!(sample.tilt, Some([-23., 41.]));
        assert_eq!(
            sample.positions([40., 140.]).collect::<Vec<_>>(),
            [[20., 140.], [30., 140.], [40., 140.]]
        );
    }

    #[test]
    fn promoted_touch_is_distinct_from_a_mouse_or_precision_touchpad() {
        assert_eq!(mouse_source(IMDT_TOUCH), Source::Touch);
        assert_eq!(mouse_source(IMDT_MOUSE), Source::Mouse);
        assert_eq!(mouse_source(IMDT_TOUCHPAD), Source::Mouse);
    }
}

fn should_suppress_syschar(wparam: WPARAM, is_iconic: bool) -> bool {
    let ch = wparam.0;
    if ch == VK_SPACE.0 as usize {
        return false;
    }
    if ch == VK_RETURN.0 as usize && is_iconic {
        return false;
    }
    true
}

fn should_suppress_syscommand(wparam: WPARAM, lparam: LPARAM) -> bool {
    let cmd = (wparam.0 & 0xFFF0) as u32;
    cmd == SC_KEYMENU && lparam.0 != VK_SPACE.0 as isize
}

impl WindowsWindowInner {
    pub(crate) fn handle_msg(
        self: &Rc<Self>,
        handle: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        match msg {
            // `DefWindowProc` answers `MA_NOACTIVATE` for a left click on `HTCAPTION`.
            // The activation is only triggered when `DefWindowProc` handles the following `WM_NCLBUTTONDOWN`.
            // The GPUI event is dispatched in between, so a click handler runs while `active_window` is still
            // whichever window was active before the click. If that handler consumes the
            // press, `DefWindowProc` never sees it, so the window is never activated at all.
            // So, let's eagerly activate the window.
            WM_MOUSEACTIVATE => Some(MA_ACTIVATE as isize),
            WM_ACTIVATE => self.handle_activate_msg(wparam),
            WM_CREATE => self.handle_create_msg(handle),
            WM_MOVE => self.handle_move_msg(handle, lparam),
            WM_SIZE => self.handle_size_msg(wparam, lparam),
            WM_GETMINMAXINFO => self.handle_get_min_max_info_msg(handle, lparam),
            WM_ENTERSIZEMOVE | WM_ENTERMENULOOP => self.handle_size_move_loop(handle),
            WM_EXITSIZEMOVE | WM_EXITMENULOOP => self.handle_size_move_loop_exit(handle),
            WM_TIMER => self.handle_timer_msg(handle, wparam),
            WM_NCCALCSIZE => self.handle_calc_client_size(handle, wparam, lparam),
            WM_DPICHANGED => self.handle_dpi_changed_msg(handle, wparam, lparam),
            WM_DISPLAYCHANGE => self.handle_display_change_msg(handle),
            WM_NCHITTEST => self.handle_hit_test_msg(handle, lparam),
            WM_PAINT => self.handle_paint_msg(handle),
            WM_CLOSE => self.handle_close_msg(),
            WM_DESTROY => self.handle_destroy_msg(),
            WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERLEAVE => {
                self.handle_pen_msg(handle, msg, u32::from(wparam.loword()))
            }
            WM_MOUSEMOVE => self.handle_mouse_move_msg(handle, lparam, wparam),
            WM_MOUSELEAVE | WM_NCMOUSELEAVE => self.handle_mouse_leave_msg(handle),
            WM_NCMOUSEMOVE => self.handle_nc_mouse_move_msg(handle, lparam),
            // Treat double click as a second single click, since we track the double clicks ourselves.
            // If you don't interact with any elements, this will fall through to the windows default
            // behavior of toggling whether the window is maximized.
            WM_NCLBUTTONDBLCLK | WM_NCLBUTTONDOWN => {
                self.handle_nc_mouse_down_msg(handle, MouseButton::Left, wparam, lparam)
            }
            WM_NCRBUTTONDOWN => {
                self.handle_nc_mouse_down_msg(handle, MouseButton::Right, wparam, lparam)
            }
            WM_NCMBUTTONDOWN => {
                self.handle_nc_mouse_down_msg(handle, MouseButton::Middle, wparam, lparam)
            }
            WM_NCLBUTTONUP => {
                self.handle_nc_mouse_up_msg(handle, MouseButton::Left, wparam, lparam)
            }
            WM_NCRBUTTONUP => {
                self.handle_nc_mouse_up_msg(handle, MouseButton::Right, wparam, lparam)
            }
            WM_NCMBUTTONUP => {
                self.handle_nc_mouse_up_msg(handle, MouseButton::Middle, wparam, lparam)
            }
            WM_LBUTTONDOWN => self.handle_mouse_down_msg(handle, MouseButton::Left, lparam),
            WM_RBUTTONDOWN => self.handle_mouse_down_msg(handle, MouseButton::Right, lparam),
            WM_MBUTTONDOWN => self.handle_mouse_down_msg(handle, MouseButton::Middle, lparam),
            WM_XBUTTONDOWN => {
                self.handle_xbutton_msg(handle, wparam, lparam, Self::handle_mouse_down_msg)
            }
            WM_LBUTTONUP => self.handle_mouse_up_msg(handle, MouseButton::Left, lparam),
            WM_RBUTTONUP => self.handle_mouse_up_msg(handle, MouseButton::Right, lparam),
            WM_MBUTTONUP => self.handle_mouse_up_msg(handle, MouseButton::Middle, lparam),
            WM_XBUTTONUP => {
                self.handle_xbutton_msg(handle, wparam, lparam, Self::handle_mouse_up_msg)
            }
            WM_MOUSEWHEEL => self.handle_mouse_wheel_msg(handle, wparam, lparam),
            WM_MOUSEHWHEEL => self.handle_mouse_horizontal_wheel_msg(handle, wparam, lparam),
            WM_SYSKEYUP => self.handle_syskeyup_msg(wparam, lparam),
            WM_KEYUP => self.handle_keyup_msg(wparam, lparam),
            WM_CHAR => self.handle_char_msg(wparam),
            WM_SYSCHAR => self.handle_syschar_msg(handle, wparam),
            WM_SYSCOMMAND => should_suppress_syscommand(wparam, lparam).then_some(0),
            WM_IME_STARTCOMPOSITION => self.handle_ime_position(handle),
            WM_IME_COMPOSITION => self.handle_ime_composition(handle, lparam),
            WM_SETCURSOR => self.handle_set_cursor(handle, lparam),
            WM_SETTINGCHANGE => self.handle_system_settings_changed(handle, wparam, lparam),
            WM_SYSCOLORCHANGE => self.handle_system_colors_changed(),
            WM_INPUTLANGCHANGE => self.handle_input_language_changed(),
            WM_SHOWWINDOW => self.handle_window_visibility_changed(handle, wparam),
            DM_POINTERHITTEST => self.handle_dm_pointer_hit_test(wparam),
            WM_GETOBJECT => self.handle_wm_getobject(wparam, lparam),
            WM_GPUI_PRESENTABILITY_CHANGED => self.handle_presentability_changed(wparam),
            WM_GPUI_CURSOR_STYLE_CHANGED | WM_GPUI_FORCE_UPDATE_WINDOW => {
                self.handle_gpui_events(handle, msg, wparam, lparam)
            }
            #[cfg(feature = "d3d11")]
            WM_GPUI_GPU_DEVICE_LOST => self.handle_gpui_events(handle, msg, wparam, lparam),
            _ => None,
        }
    }

    fn handle_move_msg(self: &Rc<Self>, handle: HWND, lparam: LPARAM) -> Option<isize> {
        // WM_MOVE can precede the deferred visibility report. A minimized
        // window's parking position is not a change to its restore frame.
        if unsafe { IsIconic(handle) }.as_bool() {
            return Some(0);
        }
        let origin = logical_point(
            lparam.signed_loword() as f32,
            lparam.signed_hiword() as f32,
            self.state.scale_factor.get(),
        );
        self.state.origin.set(origin);
        // WM_MOVE can precede WM_SIZE, as when restoring a maximized window, so
        // the previous client size can't tell whether the window changed monitor.
        // SAFETY: `handle` is the live HWND receiving WM_MOVE on its UI thread.
        let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONULL) };
        if !monitor.is_invalid() && self.state.display.get().handle != monitor {
            self.set_display(WindowsDisplay::new(
                WindowsDisplay::display_id_for_monitor(monitor),
            )?);
        }
        if let Some(mut callback) = self.state.callbacks.moved.take() {
            callback();
            self.state.callbacks.moved.set(Some(callback));
        }
        Some(0)
    }

    /// Windows asks at every move and resize, so the answer follows the window to another monitor
    /// or scale. A minimum larger than the work area would keep a part of the window out of reach.
    fn handle_get_min_max_info_msg(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        let scale_factor = self.state.scale_factor.get();
        let mut min_size = self.state.min_size?.to_device_pixels(scale_factor);
        if let Some(work_area) = work_area(handle) {
            min_size = min_size.min(&work_area);
        }
        let boarder_offset = &self.state.border_offset;

        unsafe {
            let minmax_info = &mut *(lparam.0 as *mut MINMAXINFO);
            minmax_info.ptMinTrackSize.x = min_size.width.0 + boarder_offset.width_offset.get();
            minmax_info.ptMinTrackSize.y = min_size.height.0 + boarder_offset.height_offset.get();
        }
        Some(0)
    }

    fn handle_size_msg(self: &Rc<Self>, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        // Minimizing and restoring both arrive as `WM_SIZE`; the deferred report
        // reads `IsIconic` at delivery, so one call covers both directions.
        self.report_visibility();

        // A minimized window draws no frames and keeps its swap chain. The frame callback waits
        // here until the next size, which need not be the one it was minimized with.
        if wparam.0 == SIZE_MINIMIZED as usize {
            self.state.frame_requested.store(false, Ordering::Release);
            self.state
                .restore_from_minimized
                .set(self.state.callbacks.request_frame.take());
            return Some(0);
        }

        let width = lparam.loword().max(1) as i32;
        let height = lparam.hiword().max(1) as i32;
        let new_size = size(DevicePixels(width), DevicePixels(height));

        let scale_factor = self.state.scale_factor.get();
        if let Some(restore_from_minimized) = self.state.restore_from_minimized.take() {
            self.state
                .callbacks
                .request_frame
                .set(Some(restore_from_minimized));
        }

        self.handle_size_change(new_size, scale_factor);
        Some(0)
    }

    fn handle_size_change(&self, device_size: Size<DevicePixels>, scale_factor: f32) {
        let new_logical_size = device_size.to_pixels(scale_factor);

        self.state.logical_size.set(new_logical_size);
        self.state.renderer.borrow_mut().resize(device_size);
        if let Some(mut callback) = self.state.callbacks.resize.take() {
            callback(new_logical_size, scale_factor);
            self.state.callbacks.resize.set(Some(callback));
        }
        self.request_frame();
    }

    fn handle_size_move_loop(&self, handle: HWND) -> Option<isize> {
        unsafe {
            let ret = SetTimer(
                Some(handle),
                SIZE_MOVE_LOOP_TIMER_ID,
                USER_TIMER_MINIMUM,
                None,
            );
            if ret == 0 {
                log::error!(
                    "unable to create timer: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
        None
    }

    fn handle_size_move_loop_exit(&self, handle: HWND) -> Option<isize> {
        unsafe {
            KillTimer(Some(handle), SIZE_MOVE_LOOP_TIMER_ID).log_err();
        }
        None
    }

    fn handle_timer_msg(&self, handle: HWND, wparam: WPARAM) -> Option<isize> {
        if wparam.0 == SIZE_MOVE_LOOP_TIMER_ID {
            let mut runnables = self.main_receiver.clone().try_iter();
            while let Some(Ok(runnable)) = runnables.next() {
                WindowsDispatcher::execute_runnable(runnable);
            }
            self.handle_paint_msg(handle)
        } else {
            None
        }
    }

    fn handle_paint_msg(&self, handle: HWND) -> Option<isize> {
        self.draw_window(handle, false)
    }

    fn handle_close_msg(&self) -> Option<isize> {
        if let Some(mut callback) = self.state.callbacks.should_close.take() {
            let should_close = callback();
            self.state.callbacks.should_close.set(Some(callback));
            if !should_close {
                return Some(0);
            }
        }

        // DefWindowProcW would destroy the HWND before GPUI processes the close.
        // Leave native destruction to WindowsWindow::drop.
        if let Some(callback) = self.state.callbacks.close.take() {
            callback();
        }
        Some(0)
    }

    fn handle_destroy_msg(&self) -> Option<isize> {
        self.destroyed.set(true);
        self.untrack_attention(true);
        // Windows also destroys owned windows when their owner is destroyed.
        self.unregister();
        let callback = { self.state.callbacks.close.take() };
        // Re-enable parent window if this was a modal dialog
        if let Some(parent_hwnd) = self.parent_hwnd {
            unsafe {
                let _ = EnableWindow(parent_hwnd, true);
                let _ = SetForegroundWindow(parent_hwnd);
            }
        }

        if let Some(callback) = callback {
            callback();
        }
        Some(0)
    }

    fn handle_pen_msg(&self, handle: HWND, msg: u32, id: u32) -> Option<isize> {
        let mut pen = POINTER_PEN_INFO::default();
        // Non-pen pointers retain the normal Windows routing and mouse promotion.
        unsafe { GetPointerPenInfo(id, &mut pen).ok()? };
        let mut count = pen.pointerInfo.historyCount;
        let mut history = Vec::new();
        if count > 1 {
            history.resize(count as usize, POINTER_PEN_INFO::default());
            if unsafe { GetPointerPenInfoHistory(id, &mut count, Some(history.as_mut_ptr())) }
                .is_ok()
            {
                history.truncate(count as usize);
            } else {
                history.clear();
            }
        }

        let mut offset = POINT::default();
        unsafe { ScreenToClient(handle, &mut offset).ok().log_err()? };
        let (sample, position, button) =
            pen_sample(&pen, &history, offset, self.state.scale_factor.get());
        let modifiers = current_modifiers();
        let pressed_button = pen
            .pointerInfo
            .pointerFlags
            .contains(POINTER_FLAG_INCONTACT)
            .then_some(button);
        let input = match msg {
            WM_POINTERDOWN => {
                let pt = pen.pointerInfo.ptPixelLocation;
                let physical = point(DevicePixels(pt.x + offset.x), DevicePixels(pt.y + offset.y));
                PlatformInput::MouseDown(MouseDownEvent {
                    position,
                    button,
                    modifiers,
                    click_count: self.state.click_state.update(button, physical),
                    first_mouse: false,
                })
            }
            WM_POINTERUP => PlatformInput::MouseUp(MouseUpEvent {
                position,
                button,
                modifiers,
                click_count: self.state.click_state.current_count.get(),
            }),
            WM_POINTERLEAVE => PlatformInput::MouseExited(MouseExitEvent {
                position,
                pressed_button,
                modifiers,
            }),
            _ => PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button,
                modifiers,
            }),
        };
        if msg != WM_POINTERLEAVE {
            self.start_tracking_mouse(handle, TME_LEAVE);
            self.restore_cursor_after_hide();
            self.state.mouse_position.set(position);
        }
        if let Some(mut func) = self.state.callbacks.input.take() {
            sample.dispatch(|| func(input));
            self.state.callbacks.input.set(Some(func));
        }
        if msg == WM_POINTERLEAVE {
            self.pointer_left();
        }
        // DefWindowProc would promote the same pen contact to a mouse event.
        Some(0)
    }

    fn handle_mouse_move_msg(&self, handle: HWND, lparam: LPARAM, wparam: WPARAM) -> Option<isize> {
        self.start_tracking_mouse(handle, TME_LEAVE);
        self.restore_cursor_after_hide();

        let x = lparam.signed_loword() as f32;
        let y = lparam.signed_hiword() as f32;
        let scale_factor = self.state.scale_factor.get();
        let new_position = logical_point(x, y, scale_factor);

        let pressed_button = match MODIFIERKEYS_FLAGS(wparam.loword() as u32) {
            flags if flags.contains(MK_LBUTTON) => Some(MouseButton::Left),
            flags if flags.contains(MK_RBUTTON) => Some(MouseButton::Right),
            flags if flags.contains(MK_MBUTTON) => Some(MouseButton::Middle),
            flags if flags.contains(MK_XBUTTON1) => {
                Some(MouseButton::Navigate(NavigationDirection::Back))
            }
            flags if flags.contains(MK_XBUTTON2) => {
                Some(MouseButton::Navigate(NavigationDirection::Forward))
            }
            _ => None,
        };

        // Suppress synthetic WM_MOUSEMOVE events that Windows fires when a window
        // repaints under the cursor (e.g. command palette opening). These are not
        // real mouse movements and should not move the editor cursor or clobber
        // selections. A real move always has a different position OR a button held.
        if pressed_button.is_none() && new_position == self.state.mouse_position.get() {
            return Some(1);
        }
        self.state.mouse_position.set(new_position);

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };

        let input = PlatformInput::MouseMove(MouseMoveEvent {
            position: new_position,
            pressed_button,
            modifiers: current_modifiers(),
        });
        let handled = !mouse_sample().dispatch(|| func(input)).propagate;
        self.state.callbacks.input.set(Some(func));
        if handled { Some(0) } else { Some(1) }
    }

    fn handle_mouse_leave_msg(&self, handle: HWND) -> Option<isize> {
        self.state.mouse_tracking.set(false);
        // WM_MOUSELEAVE is sent when the mouse moves between the client and non-client area.
        // GPUI handles input in both, so it shouldn't count as leaving the window.
        let mut cursor = POINT::default();
        if unsafe { GetCursorPos(&mut cursor) }.is_ok()
            && unsafe { WindowFromPoint(cursor) } == handle
        {
            return Some(0);
        }
        self.pointer_left();
        if let Some(mut func) = self.state.callbacks.input.take() {
            func(PlatformInput::MouseExited(MouseExitEvent {
                position: self.state.mouse_position.get(),
                pressed_button: None,
                modifiers: current_modifiers(),
            }));
            self.state.callbacks.input.set(Some(func));
        }

        Some(0)
    }

    /// Clears the hover state. A pen that is lifted leaves too, with the cursor still over the
    /// window, and `handle_pen_msg` sends its `MouseExited` itself.
    fn pointer_left(&self) {
        self.state.mouse_tracking.set(false);
        self.state.hovered.set(false);
        // The next window's `WM_SETCURSOR` picks its own cursor, so we just clear
        // the flag for tight `is_cursor_visible()` semantics.
        self.state.cursor_visible.store(true, Ordering::Relaxed);
        if let Some(mut callback) = self.state.callbacks.hovered_status_change.take() {
            callback(false);
            self.state
                .callbacks
                .hovered_status_change
                .set(Some(callback));
        }
    }

    fn handle_syskeyup_msg(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        if is_synthetic_activate_alt(wparam) {
            return Some(0);
        }
        let virtual_key = VIRTUAL_KEY(wparam.loword());
        let suppress_system_menu = matches!(virtual_key, VK_MENU | VK_LMENU | VK_RMENU | VK_F10);

        let Some(input) = handle_key_event(wparam, lparam, &self.state, |keystroke, _| {
            PlatformInput::KeyUp(KeyUpEvent { keystroke })
        }) else {
            return suppress_system_menu.then_some(0);
        };
        let Some(mut func) = self.state.callbacks.input.take() else {
            return suppress_system_menu.then_some(0);
        };

        func(input);
        self.state.callbacks.input.set(Some(func));

        // Always return 0 to indicate that the message was handled, so we could properly handle `ModifiersChanged` event.
        Some(0)
    }

    // It's a known bug that you can't trigger `ctrl-shift-0`. See:
    // https://superuser.com/questions/1455762/ctrl-shift-number-key-combination-has-stopped-working-for-a-few-numbers
    pub(crate) fn handle_keydown_msg(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        if is_synthetic_activate_alt(wparam) {
            return Some(0);
        }
        let Some(input) = handle_key_event(
            wparam,
            lparam,
            &self.state,
            |keystroke, prefer_character_input| {
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke,
                    is_held: lparam.0 & (0x1 << 30) > 0,
                    prefer_character_input,
                })
            },
        ) else {
            return Some(1);
        };

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };

        let handled = !func(input).propagate;

        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_keyup_msg(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        let Some(input) = handle_key_event(wparam, lparam, &self.state, |keystroke, _| {
            PlatformInput::KeyUp(KeyUpEvent { keystroke })
        }) else {
            return Some(1);
        };

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };

        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_syschar_msg(&self, handle: HWND, wparam: WPARAM) -> Option<isize> {
        // SAFETY: `handle` is this window, live while its own message is dispatched; `IsIconic`
        // only reads its state.
        let is_iconic = unsafe { IsIconic(handle).as_bool() };
        should_suppress_syschar(wparam, is_iconic).then_some(0)
    }

    fn handle_char_msg(&self, wparam: WPARAM) -> Option<isize> {
        let input = self.parse_char_message(wparam)?;
        self.with_input_handler(|input_handler| {
            input_handler.replace_text_in_range(None, &input);
        });

        Some(0)
    }

    fn handle_mouse_down_msg(
        &self,
        handle: HWND,
        button: MouseButton,
        lparam: LPARAM,
    ) -> Option<isize> {
        unsafe { SetCapture(handle) };

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };
        let x = lparam.signed_loword();
        let y = lparam.signed_hiword();
        let physical_point = point(DevicePixels(x as i32), DevicePixels(y as i32));
        let click_count = self.state.click_state.update(button, physical_point);
        let scale_factor = self.state.scale_factor.get();

        let input = PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: logical_point(x as f32, y as f32, scale_factor),
            modifiers: current_modifiers(),
            click_count,
            first_mouse: false,
        });
        let handled = !mouse_sample().dispatch(|| func(input)).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_mouse_up_msg(
        &self,
        _handle: HWND,
        button: MouseButton,
        lparam: LPARAM,
    ) -> Option<isize> {
        unsafe { ReleaseCapture().log_err() };

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };
        let x = lparam.signed_loword() as f32;
        let y = lparam.signed_hiword() as f32;
        let click_count = self.state.click_state.current_count.get();
        let scale_factor = self.state.scale_factor.get();

        let input = PlatformInput::MouseUp(MouseUpEvent {
            button,
            position: logical_point(x, y, scale_factor),
            modifiers: current_modifiers(),
            click_count,
        });
        let handled = !mouse_sample().dispatch(|| func(input)).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_xbutton_msg(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
        handler: impl Fn(&Self, HWND, MouseButton, LPARAM) -> Option<isize>,
    ) -> Option<isize> {
        let nav_dir = match wparam.hiword() {
            XBUTTON1 => NavigationDirection::Back,
            XBUTTON2 => NavigationDirection::Forward,
            _ => return Some(1),
        };
        handler(self, handle, MouseButton::Navigate(nav_dir), lparam)
    }

    fn handle_mouse_wheel_msg(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        let modifiers = current_modifiers();

        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };
        let scale_factor = self.state.scale_factor.get();
        let wheel_scroll_amount = match modifiers.shift {
            true => self
                .system_settings()
                .mouse_wheel_settings
                .wheel_scroll_chars
                .get(),
            false => self
                .system_settings()
                .mouse_wheel_settings
                .wheel_scroll_lines
                .get(),
        };

        let notches = wparam.signed_hiword() as f32 / WHEEL_DELTA as f32;
        let mut cursor_point = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
        let input = PlatformInput::Scroll(ScrollEvent {
            position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
            delta: wheel_delta(
                notches,
                wheel_scroll_amount,
                self.state.logical_size.get(),
                modifiers.shift,
                modifiers.control,
            ),
            modifiers,
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        let handled = !with_screen_notches(notches, wheel_scroll_amount, modifiers.control, || {
            func(input)
        })
        .propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn handle_mouse_horizontal_wheel_msg(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        let Some(mut func) = self.state.callbacks.input.take() else {
            return Some(1);
        };
        let scale_factor = self.state.scale_factor.get();
        let wheel_scroll_chars = self
            .system_settings()
            .mouse_wheel_settings
            .wheel_scroll_chars
            .get();

        let notches = -wparam.signed_hiword() as f32 / WHEEL_DELTA as f32;
        let mut cursor_point = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
        let event = PlatformInput::Scroll(ScrollEvent {
            position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
            delta: wheel_delta(
                notches,
                wheel_scroll_chars,
                self.state.logical_size.get(),
                true,
                current_modifiers().control,
            ),
            modifiers: current_modifiers(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        let handled = !with_screen_notches(
            notches,
            wheel_scroll_chars,
            current_modifiers().control,
            || func(event),
        )
        .propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { Some(1) }
    }

    fn retrieve_caret_position(&self) -> Option<POINT> {
        self.with_input_handler_and_scale_factor(|input_handler, scale_factor| {
            let caret_range = input_handler.selected_text_range(false)?;
            let caret_position = input_handler.bounds_for_range(caret_range.range)?;
            Some(POINT {
                // logical to physical
                x: (caret_position.origin.x.as_f32() * scale_factor) as i32,
                y: (caret_position.origin.y.as_f32() * scale_factor) as i32
                    + ((caret_position.size.height.as_f32() * scale_factor) as i32 / 2),
            })
        })
    }

    fn handle_ime_position(&self, handle: HWND) -> Option<isize> {
        if let Some(caret_position) = self.retrieve_caret_position() {
            self.update_ime_position(handle, caret_position);
        }
        Some(0)
    }

    pub(crate) fn update_ime_position(&self, handle: HWND, caret_position: POINT) {
        let Some(ctx) = ImeContext::get(handle) else {
            return;
        };
        unsafe {
            ImmSetCompositionWindow(
                *ctx,
                &COMPOSITIONFORM {
                    dwStyle: CFS_POINT,
                    ptCurrentPos: caret_position,
                    ..Default::default()
                },
            )
            .ok()
            .log_err();

            ImmSetCandidateWindow(
                *ctx,
                &CANDIDATEFORM {
                    dwStyle: CFS_CANDIDATEPOS,
                    ptCurrentPos: caret_position,
                    ..Default::default()
                },
            )
            .ok()
            .log_err();
        }
    }

    fn update_ime_enabled(&self, handle: HWND) {
        let ime_enabled = self
            .with_input_handler(|input_handler| input_handler.query_accepts_text_input())
            .unwrap_or(false);
        if ime_enabled == self.state.ime_enabled.get() {
            return;
        }
        self.state.ime_enabled.set(ime_enabled);
        unsafe {
            if ime_enabled {
                ImmAssociateContextEx(handle, HIMC::default(), IACE_DEFAULT)
                    .ok()
                    .log_err();
            } else {
                // The IME context is per-thread, so without this check a change in this
                // window's text input state could commit an IME composition happening in another window.
                if GetFocus() == handle
                    && let Some(ctx) = ImeContext::get(handle)
                {
                    ImmNotifyIME(*ctx, NI_COMPOSITIONSTR, CPS_COMPLETE, 0)
                        .ok()
                        .log_err();
                }
                ImmAssociateContextEx(handle, HIMC::default(), 0)
                    .ok()
                    .log_err();
            }
        }
    }

    fn handle_ime_composition(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        let ctx = ImeContext::get(handle)?;
        self.handle_ime_composition_inner(*ctx, lparam)
    }

    fn handle_ime_composition_inner(&self, ctx: HIMC, lparam: LPARAM) -> Option<isize> {
        let lparam = lparam.0 as u32;
        if lparam == 0 {
            // Japanese IME may send this message with lparam = 0, which indicates that
            // there is no composition string.
            self.with_input_handler(|input_handler| {
                input_handler.replace_text_in_range(None, "");
            })?;
            Some(0)
        } else {
            if lparam & GCS_RESULTSTR.0 > 0 {
                let comp_result = parse_ime_composition_string(ctx, GCS_RESULTSTR)?;
                self.with_input_handler(|input_handler| {
                    input_handler
                        .replace_text_in_range(None, &String::from_utf16_lossy(&comp_result));
                })?;
            }
            if lparam & GCS_COMPSTR.0 > 0 {
                let comp_string = parse_ime_composition_string(ctx, GCS_COMPSTR)?;
                let caret_pos =
                    (!comp_string.is_empty() && lparam & GCS_CURSORPOS.0 > 0).then(|| {
                        let cursor_pos = retrieve_composition_cursor_position(ctx);
                        let pos = if should_use_ime_cursor_position(ctx, cursor_pos) {
                            cursor_pos
                        } else {
                            comp_string.len()
                        };
                        pos..pos
                    });
                self.with_input_handler(|input_handler| {
                    input_handler.replace_and_mark_text_in_range(
                        None,
                        &String::from_utf16_lossy(&comp_string),
                        caret_pos,
                    );
                })?;
            }
            if lparam & (GCS_RESULTSTR.0 | GCS_COMPSTR.0) > 0 {
                return Some(0);
            }

            // currently, we don't care other stuff
            None
        }
    }

    fn handle_calc_client_size(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if !self.hide_title_bar || self.state.is_fullscreen() || wparam.0 == 0 {
            return None;
        }

        unsafe {
            let params = lparam.0 as *mut NCCALCSIZE_PARAMS;
            let saved_top = (*params).rgrc[0].top;
            let result = DefWindowProcW(handle, WM_NCCALCSIZE, wparam, lparam);
            (*params).rgrc[0].top = saved_top;
            if self.state.is_maximized() {
                let dpi = GetDpiForWindow(handle);
                (*params).rgrc[0].top += get_frame_thicknessx(dpi);
            }
            Some(result.0 as isize)
        }
    }

    fn handle_activate_msg(self: &Rc<Self>, wparam: WPARAM) -> Option<isize> {
        let activated = wparam.loword() > 0;

        let events = self
            .state
            .a11y
            .try_borrow_mut()
            .ok()
            .and_then(|mut a11y| a11y.as_mut()?.adapter.update_window_focus_state(activated));
        if let Some(events) = events {
            events.raise();
        }

        let this = self.clone();

        if !activated {
            this.state.cursor_visible.store(true, Ordering::Relaxed);
        }

        // When the window is activated (gains focus), reset the modifier tracking state.
        // This fixes the issue where Alt-Tab away and back leaves stale modifier state
        // (especially the Alt key) because Windows doesn't always send key-up events to
        // windows that have lost focus.
        if activated {
            this.on_window_activated();
            this.state.last_reported_modifiers.set(None);
            this.state.last_reported_capslock.set(None);

            if let Some(mut func) = this.state.callbacks.input.take() {
                let input = PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers: current_modifiers(),
                    capslock: current_capslock(),
                });
                func(input);
                this.state.callbacks.input.set(Some(func));
            }
        }

        self.executor
            .spawn(async move {
                if let Some(mut func) = this.state.callbacks.active_status_change.take() {
                    func(activated);
                    this.state.callbacks.active_status_change.set(Some(func));
                }
            })
            .detach();

        None
    }

    fn handle_wm_getobject(&self, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        let result = {
            let mut a11y = self.state.a11y.borrow_mut();
            let a11y = a11y.as_mut()?;
            a11y.adapter.handle_wm_getobject(
                accesskit_windows::WPARAM(wparam.0),
                accesskit_windows::LPARAM(lparam.0),
                &mut a11y.activation_handler,
            )?
        };
        // The borrow above must be dropped before calling `.into()`, because
        // it calls `UiaReturnRawElementProvider` which may send a nested
        // `WM_GETOBJECT` back into this window procedure.
        let lresult: accesskit_windows::LRESULT = result.into();
        Some(lresult.0)
    }

    fn handle_create_msg(&self, handle: HWND) -> Option<isize> {
        if self.hide_title_bar {
            notify_frame_changed(handle);
            Some(0)
        } else {
            None
        }
    }

    fn handle_dpi_changed_msg(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        let new_dpi = wparam.loword() as f32;

        let is_maximized = self.state.is_maximized();
        let new_scale_factor = new_dpi / USER_DEFAULT_SCREEN_DPI as f32;
        self.state.scale_factor.set(new_scale_factor);
        self.state.border_offset.update(handle).log_err();

        self.state
            .direct_manipulation
            .set_scale_factor(new_scale_factor);

        if is_maximized {
            // Get the monitor and its work area at the new DPI
            let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONEAREST) };
            let mut monitor_info: MONITORINFO = unsafe { std::mem::zeroed() };
            monitor_info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if unsafe { GetMonitorInfoW(monitor, &mut monitor_info) }.as_bool() {
                let work_area = monitor_info.rcWork;
                let width = work_area.right - work_area.left;
                let height = work_area.bottom - work_area.top;

                // Update the window size to match the new monitor work area
                // This will trigger WM_SIZE which will handle the size change
                unsafe {
                    SetWindowPos(
                        handle,
                        None,
                        work_area.left,
                        work_area.top,
                        width,
                        height,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    )
                    .context("unable to set maximized window position after dpi has changed")
                    .log_err();
                }

                // SetWindowPos may not send WM_SIZE for maximized windows in some cases,
                // so we manually update the size to ensure proper rendering
                let device_size = size(DevicePixels(width), DevicePixels(height));
                self.handle_size_change(device_size, new_scale_factor);
            }
        } else {
            // For non-maximized windows, use the suggested RECT from the system
            let rect = unsafe { &*(lparam.0 as *const RECT) };
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            // this will emit `WM_SIZE` and `WM_MOVE` right here
            // even before this function returns
            // the new size is handled in `WM_SIZE`
            unsafe {
                SetWindowPos(
                    handle,
                    None,
                    rect.left,
                    rect.top,
                    width,
                    height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
                .context("unable to set window position after dpi has changed")
                .log_err();
            }
        }

        Some(0)
    }

    fn handle_display_change_msg(self: &Rc<Self>, handle: HWND) -> Option<isize> {
        let new_monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONULL) };
        if new_monitor.is_invalid() {
            log::error!("No monitor detected!");
            return None;
        }
        let new_display = WindowsDisplay::new(WindowsDisplay::display_id_for_monitor(new_monitor))?;
        self.set_display(new_display);
        Some(0)
    }

    // Windows can deliver `WM_DISPLAYCHANGE` and `WM_MOVE` while GPUI is
    // updating a window (e.g. a clipboard read during a draw pumps sent
    // messages), so report the change after that update completes.
    fn set_display(self: &Rc<Self>, display: WindowsDisplay) {
        self.state.display.set(display);
        let this = self.clone();
        self.executor
            .spawn(async move {
                if let Some(mut callback) = this.state.callbacks.display_changed.take() {
                    callback();
                    this.state.callbacks.display_changed.set(Some(callback));
                }
            })
            .detach();
    }

    fn handle_hit_test_msg(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        if self.state.is_fullscreen() {
            return None;
        }

        let callback = self.state.callbacks.hit_test_window_control.take();
        let drag_area = if let Some(mut callback) = callback {
            let area = callback();
            self.state
                .callbacks
                .hit_test_window_control
                .set(Some(callback));
            area.and_then(|area| match area {
                WindowControlArea::Drag if self.is_movable => Some(HTCAPTION as _),
                WindowControlArea::Drag => None,
                WindowControlArea::Close => Some(HTCLOSE as _),
                WindowControlArea::Max if self.is_resizable => Some(HTMAXBUTTON as _),
                WindowControlArea::Max if self.is_movable => Some(HTCAPTION as _),
                WindowControlArea::Max => Some(HTNOWHERE as _),
                WindowControlArea::Min if self.is_minimizable => Some(HTMINBUTTON as _),
                WindowControlArea::Min if self.is_movable => Some(HTCAPTION as _),
                WindowControlArea::Min => Some(HTNOWHERE as _),
            })
        } else {
            None
        };

        if !self.hide_title_bar {
            // If the OS draws the title bar, we don't need to handle hit test messages.
            return drag_area;
        }

        let dpi = unsafe { GetDpiForWindow(handle) };
        // We do not use the OS title bar, so the default `DefWindowProcW` will only register a 1px edge for resizes
        // We need to calculate the frame thickness ourselves and do the hit test manually.
        let frame_y = get_frame_thicknessx(dpi);
        let frame_x = get_frame_thicknessy(dpi);
        let mut cursor_point = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };

        unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
        resolve_hidden_titlebar_hit_test(
            drag_area,
            self.is_resizable,
            self.state.is_maximized(),
            (cursor_point.x, cursor_point.y),
            (frame_x, frame_y),
            || {
                let mut rect = Default::default();
                unsafe { GetWindowRect(handle, &mut rect) }.log_err();
                // right and bottom bounds of RECT are exclusive, thus `-1`
                rect.right - rect.left - 1
            },
        )
    }

    fn handle_nc_mouse_move_msg(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        self.start_tracking_mouse(handle, TME_LEAVE | TME_NONCLIENT);
        self.restore_cursor_after_hide();

        let mut func = self.state.callbacks.input.take()?;
        let scale_factor = self.state.scale_factor.get();

        let mut cursor_point = POINT {
            x: lparam.signed_loword().into(),
            y: lparam.signed_hiword().into(),
        };
        unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
        let input = PlatformInput::MouseMove(MouseMoveEvent {
            position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
            pressed_button: None,
            modifiers: current_modifiers(),
        });
        let handled = !func(input).propagate;
        self.state.callbacks.input.set(Some(func));

        if handled { Some(0) } else { None }
    }

    fn handle_nc_mouse_down_msg(
        &self,
        handle: HWND,
        button: MouseButton,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if let Some(mut func) = self.state.callbacks.input.take() {
            let scale_factor = self.state.scale_factor.get();
            let mut cursor_point = POINT {
                x: lparam.signed_loword().into(),
                y: lparam.signed_hiword().into(),
            };
            unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
            let physical_point = point(DevicePixels(cursor_point.x), DevicePixels(cursor_point.y));
            let click_count = self.state.click_state.update(button, physical_point);

            let input = PlatformInput::MouseDown(MouseDownEvent {
                button,
                position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
                modifiers: current_modifiers(),
                click_count,
                first_mouse: false,
            });
            let handled = !func(input).propagate;
            self.state.callbacks.input.set(Some(func));

            if handled {
                return Some(0);
            }
        } else {
        };

        // Since these are handled in handle_nc_mouse_up_msg we must prevent the default window proc
        if button == MouseButton::Left {
            match wparam.0 as u32 {
                HTMINBUTTON => self.state.nc_button_pressed.set(Some(HTMINBUTTON)),
                HTMAXBUTTON => self.state.nc_button_pressed.set(Some(HTMAXBUTTON)),
                HTCLOSE => self.state.nc_button_pressed.set(Some(HTCLOSE)),
                _ => return None,
            };
            Some(0)
        } else {
            None
        }
    }

    fn handle_nc_mouse_up_msg(
        &self,
        handle: HWND,
        button: MouseButton,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if let Some(mut func) = self.state.callbacks.input.take() {
            let scale_factor = self.state.scale_factor.get();

            let mut cursor_point = POINT {
                x: lparam.signed_loword().into(),
                y: lparam.signed_hiword().into(),
            };
            unsafe { ScreenToClient(handle, &mut cursor_point).ok().log_err() };
            let input = PlatformInput::MouseUp(MouseUpEvent {
                button,
                position: logical_point(cursor_point.x as f32, cursor_point.y as f32, scale_factor),
                modifiers: current_modifiers(),
                click_count: 1,
            });
            let handled = !func(input).propagate;
            self.state.callbacks.input.set(Some(func));

            if handled {
                return Some(0);
            }
        } else {
        }

        let last_pressed = self.state.nc_button_pressed.take();
        if button == MouseButton::Left
            && let Some(last_pressed) = last_pressed
        {
            let handled = match (wparam.0 as u32, last_pressed) {
                (HTMINBUTTON, HTMINBUTTON) if self.is_minimizable => {
                    unsafe { ShowWindowAsync(handle, SW_MINIMIZE).ok().log_err() };
                    true
                }
                (HTMINBUTTON, HTMINBUTTON) => true,
                (HTMAXBUTTON, HTMAXBUTTON) if self.is_resizable => {
                    if self.state.is_maximized() {
                        unsafe { ShowWindowAsync(handle, SW_NORMAL).ok().log_err() };
                    } else {
                        unsafe { ShowWindowAsync(handle, SW_MAXIMIZE).ok().log_err() };
                    }
                    true
                }
                (HTMAXBUTTON, HTMAXBUTTON) => true,
                (HTCLOSE, HTCLOSE) => {
                    unsafe {
                        PostMessageW(Some(handle), WM_CLOSE, WPARAM::default(), LPARAM::default())
                            .log_err()
                    };
                    true
                }
                _ => false,
            };
            if handled {
                return Some(0);
            }
        }

        None
    }

    fn handle_cursor_changed(&self, lparam: LPARAM) -> Option<isize> {
        let had_cursor = self.state.current_cursor.get().is_some();

        self.state.current_cursor.set(if lparam.0 == 0 {
            None
        } else {
            Some(HCURSOR(lparam.0 as _))
        });

        if had_cursor != self.state.current_cursor.get().is_some() {
            unsafe { SetCursor(self.state.current_cursor.get()) };
        }

        Some(0)
    }

    fn handle_set_cursor(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        if unsafe { !IsWindowEnabled(handle).as_bool() }
            || matches!(
                lparam.loword() as u32,
                HTLEFT
                    | HTRIGHT
                    | HTTOP
                    | HTTOPLEFT
                    | HTTOPRIGHT
                    | HTBOTTOM
                    | HTBOTTOMLEFT
                    | HTBOTTOMRIGHT
            )
        {
            return None;
        }
        let cursor = if self.state.cursor_visible.load(Ordering::Relaxed) {
            self.state.current_cursor.get()
        } else {
            None
        };
        unsafe {
            SetCursor(cursor);
        };
        Some(0)
    }

    fn handle_system_settings_changed(
        &self,
        handle: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if wparam.0 == SPI_SETHIGHCONTRAST.0 as usize {
            self.handle_system_colors_changed();
        }
        if wparam.0 != 0 {
            self.state.click_state.system_update(wparam.0);
            self.state.border_offset.update(handle).log_err();
            // system settings may emit a window message which wants to take the refcell self.state, so drop it

            self.system_settings().update(wparam.0);
        } else {
            self.handle_system_theme_changed(handle, lparam)?;
        };

        Some(0)
    }

    fn handle_system_theme_changed(&self, handle: HWND, lparam: LPARAM) -> Option<isize> {
        // lParam is a pointer to a string that indicates the area containing the system parameter
        // that was changed.
        let parameter = PCWSTR::from_raw(lparam.0 as _);
        if unsafe { !parameter.is_null() && !parameter.is_empty() }
            && let Some(parameter_string) = unsafe { parameter.to_string() }.log_err()
        {
            log::info!("System settings changed: {}", parameter_string);
            if parameter_string.as_str() == "ImmersiveColorSet" {
                let new_appearance = system_appearance()
                    .context("unable to get system appearance when handling ImmersiveColorSet")
                    .log_err()?;

                if new_appearance != self.state.appearance.get() {
                    self.state.appearance.set(new_appearance);
                    let mut callback = self.state.callbacks.appearance_changed.take()?;

                    callback();
                    self.state.callbacks.appearance_changed.set(Some(callback));
                    configure_dwm_dark_mode(handle, new_appearance);
                }
            }
        }
        Some(0)
    }

    /// A contrast theme came, changed or left. Light or dark may stay as it was, so the observers
    /// are told either way. `None` lets the default procedure see the message too.
    fn handle_system_colors_changed(&self) -> Option<isize> {
        let mut callback = self.state.callbacks.appearance_changed.take()?;
        callback();
        self.state.callbacks.appearance_changed.set(Some(callback));
        None
    }

    fn handle_input_language_changed(&self) -> Option<isize> {
        unsafe {
            PostMessageW(
                Some(self.platform_window_handle),
                WM_GPUI_KEYBOARD_LAYOUT_CHANGED,
                WPARAM(self.validation_number),
                LPARAM(0),
            )
            .log_err();
        }
        Some(0)
    }

    fn handle_window_visibility_changed(
        self: &Rc<Self>,
        handle: HWND,
        wparam: WPARAM,
    ) -> Option<isize> {
        self.report_visibility();
        if wparam.0 == 1 {
            self.draw_window(handle, false);
        }
        None
    }

    /// The vsync thread saw the window become presentable or stop being so.
    /// Cloaking, e.g. switching virtual desktops, sends the window no message
    /// of its own.
    fn handle_presentability_changed(self: &Rc<Self>, wparam: WPARAM) -> Option<isize> {
        if wparam.0 != self.validation_number {
            return None;
        }
        self.report_visibility();
        Some(0)
    }

    // The window procedure can run while GPUI is updating this window (e.g.
    // `ShowWindow` from an action handler), so deliver observers after that
    // update completes, as activation does. The state is read at delivery so
    // a burst of messages collapses to the final value.
    fn report_visibility(self: &Rc<Self>) {
        if self.state.last_visibility.get().is_none() {
            return;
        }
        let this = self.clone();
        self.executor
            .spawn(async move {
                let visibility = this.visibility();
                if this.state.last_visibility.get() == Some(visibility) {
                    return;
                }
                this.state.last_visibility.set(Some(visibility));
                if let Some(mut callback) = this.state.callbacks.visibility_change.take() {
                    callback(visibility);
                    this.state.callbacks.visibility_change.set(Some(callback));
                }
            })
            .detach();
    }

    fn handle_gpui_events(
        &self,
        handle: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        if wparam.0 != self.validation_number {
            return None;
        }
        match message {
            WM_GPUI_CURSOR_STYLE_CHANGED => self.handle_cursor_changed(lparam),
            WM_GPUI_FORCE_UPDATE_WINDOW => self.draw_window(handle, true),
            #[cfg(feature = "d3d11")]
            WM_GPUI_GPU_DEVICE_LOST => self.handle_device_lost(lparam),
            _ => unreachable!(),
        }
    }

    #[cfg(feature = "d3d11")]
    fn handle_device_lost(&self, lparam: LPARAM) -> Option<isize> {
        if lparam.0 == 0 {
            return None;
        }
        let graphics = lparam.0 as *const GraphicsSession;
        // The sender keeps the graphics handle alive for the synchronous message.
        let graphics = unsafe { &*graphics };
        if let Err(err) = graphics.recover_renderer(&mut self.state.renderer.borrow_mut()) {
            // The window stays open and blank, and the frame thread tries again.
            log::error!("Device lost: {err:#}");
            self.request_frame();
        }
        // Make sure the first `draw_window` after recovery (whether it comes
        // from the forced WM_GPUI_FORCE_UPDATE_WINDOW or a stray WM_PAINT in
        // between) is treated as a forced render so it both clears
        // `skip_draws` and bypasses the view cache.
        self.state.force_render_pending.set(true);
        Some(0)
    }

    fn handle_dm_pointer_hit_test(&self, wparam: WPARAM) -> Option<isize> {
        if self.state.direct_manipulation.on_pointer_hit_test(wparam) {
            self.request_frame();
        }
        None
    }

    #[inline]
    fn draw_window(&self, handle: HWND, force_render: bool) -> Option<isize> {
        let Some(_guard) = self.state.draw_coordinator.try_begin_draw() else {
            log::debug!("deferring re-entrant draw of window {handle:?}");
            if force_render {
                self.state.force_render_pending.set(true);
            }
            // Validate the region so a nested message pump doesn't keep
            // re-dispatching WM_PAINT for the still-invalid region in a busy
            // loop until the in-progress draw unwinds, and ask the vsync thread
            // for one follow-up pass once this draw finishes.
            unsafe { ValidateRect(Some(handle), None).ok().log_err() };
            self.request_frame();
            return Some(0);
        };
        let mut request_frame = self.state.callbacks.request_frame.take()?;

        // Consume the current paint region before frame work and the IME tail
        // so any `RedrawWindow(..., RDW_INVALIDATE)` posted by the vsync thread
        // during `request_frame` or `update_ime_enabled` remains pending for a
        // follow-up `WM_PAINT` instead of being cleared on return.
        unsafe { ValidateRect(Some(handle), None).ok().log_err() };

        self.state.direct_manipulation.update();

        let events = self.state.direct_manipulation.drain_events();
        if !events.is_empty() {
            if let Some(mut func) = self.state.callbacks.input.take() {
                for event in events {
                    func(event);
                }
                self.state.callbacks.input.set(Some(func));
            }
        }
        if self.state.direct_manipulation.is_active() {
            self.request_frame();
        }

        let force_render = force_render || self.state.force_render_pending.take();
        if force_render {
            // Re-enable drawing after a device loss recovery. The forced render
            // will rebuild the scene with fresh atlas textures.
            self.state.renderer.borrow_mut().mark_drawable();
        }
        let (signal_at, signal_source) = self.state.frame_signal.take().map_or(
            (None, FrameRequestSource::NativeCallback),
            |(at, source)| (Some(at), source),
        );
        self.state.draw_coordinator.clear_frame_entered();
        request_frame(RequestFrameOptions {
            require_presentation: false,
            force_render,
            signal_at,
            signal_source,
        });

        self.state.callbacks.request_frame.set(Some(request_frame));
        if !self.state.draw_coordinator.frame_entered() && !self.destroyed.get() {
            // GPUI returned early on `draw_in_progress()` without entering its
            // frame body; re-arm vsync for a fresh pass once the outer draw unwinds.
            if force_render {
                self.state.force_render_pending.set(true);
            }
            self.request_frame();
        }
        #[cfg(test)]
        if let Some(hook) = self.state.before_ime_tail_for_test.take() {
            hook();
        }
        self.update_ime_enabled(handle);

        Some(0)
    }

    #[inline]
    fn parse_char_message(&self, wparam: WPARAM) -> Option<String> {
        let code_point = wparam.loword();

        // https://www.unicode.org/versions/Unicode16.0.0/core-spec/chapter-3/#G2630
        match code_point {
            0xD800..=0xDBFF => {
                // High surrogate, wait for low surrogate
                self.state.pending_surrogate.set(Some(code_point));
                None
            }
            0xDC00..=0xDFFF => {
                if let Some(high_surrogate) = self.state.pending_surrogate.take() {
                    // Low surrogate, combine with pending high surrogate
                    String::from_utf16(&[high_surrogate, code_point]).ok()
                } else {
                    // Invalid low surrogate without a preceding high surrogate
                    log::warn!(
                        "Received low surrogate without a preceding high surrogate: {code_point:x}"
                    );
                    None
                }
            }
            _ => {
                self.state.pending_surrogate.set(None);
                char::from_u32(code_point as u32)
                    .filter(|c| !c.is_control())
                    .map(|c| c.to_string())
            }
        }
    }

    /// Clear the hidden flag and restore the cursor immediately
    fn restore_cursor_after_hide(&self) {
        if !self.state.cursor_visible.swap(true, Ordering::Relaxed) {
            unsafe {
                SetCursor(self.state.current_cursor.get());
            }
        }
    }

    fn start_tracking_mouse(&self, handle: HWND, flags: TRACKMOUSEEVENT_FLAGS) {
        if !self.state.mouse_tracking.replace(true) {
            unsafe {
                TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: flags,
                    hwndTrack: handle,
                    dwHoverTime: HOVER_DEFAULT,
                })
                .log_err()
            };
        }
        if !self.state.hovered.replace(true) {
            if let Some(mut callback) = self.state.callbacks.hovered_status_change.take() {
                callback(true);
                self.state
                    .callbacks
                    .hovered_status_change
                    .set(Some(callback));
            }
        }
    }

    fn with_input_handler<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&mut PlatformInputHandler) -> R,
    {
        let mut input_handler = self.state.input_handler.take()?;
        let result = f(&mut input_handler);
        self.state.input_handler.set(Some(input_handler));
        Some(result)
    }

    fn with_input_handler_and_scale_factor<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&mut PlatformInputHandler, f32) -> Option<R>,
    {
        let mut input_handler = self.state.input_handler.take()?;
        let scale_factor = self.state.scale_factor.get();

        let result = f(&mut input_handler, scale_factor);
        self.state.input_handler.set(Some(input_handler));
        result
    }
}

struct ImeContext {
    hwnd: HWND,
    himc: HIMC,
}

impl ImeContext {
    fn get(hwnd: HWND) -> Option<Self> {
        let himc = unsafe { ImmGetContext(hwnd) };
        if himc.is_invalid() {
            return None;
        }
        Some(Self { hwnd, himc })
    }
}

impl std::ops::Deref for ImeContext {
    type Target = HIMC;
    fn deref(&self) -> &HIMC {
        &self.himc
    }
}

impl Drop for ImeContext {
    fn drop(&mut self) {
        unsafe {
            ImmReleaseContext(self.hwnd, self.himc).ok().log_err();
        }
    }
}

fn is_synthetic_activate_alt(wparam: WPARAM) -> bool {
    matches!(VIRTUAL_KEY(wparam.loword()), VK_MENU | VK_LMENU | VK_RMENU)
        && unsafe { GetMessageExtraInfo().0 as usize }
            == crate::window::SYNTHETIC_ACTIVATE_ALT_EXTRA_INFO
}

fn handle_key_event<F>(
    wparam: WPARAM,
    lparam: LPARAM,
    state: &WindowsWindowState,
    f: F,
) -> Option<PlatformInput>
where
    F: FnOnce(Keystroke, bool) -> PlatformInput,
{
    let virtual_key = VIRTUAL_KEY(wparam.loword());
    let modifiers = current_modifiers();

    match virtual_key {
        VK_SHIFT | VK_CONTROL | VK_MENU | VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN => {
            if state
                .last_reported_modifiers
                .get()
                .is_some_and(|prev_modifiers| prev_modifiers == modifiers)
            {
                return None;
            }
            state.last_reported_modifiers.set(Some(modifiers));
            Some(PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                modifiers,
                capslock: current_capslock(),
            }))
        }
        VK_PACKET => None,
        VK_CAPITAL => {
            let capslock = current_capslock();
            if state
                .last_reported_capslock
                .get()
                .is_some_and(|prev_capslock| prev_capslock == capslock)
            {
                return None;
            }
            state.last_reported_capslock.set(Some(capslock));
            Some(PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                modifiers,
                capslock,
            }))
        }
        vkey => {
            let keystroke = parse_normal_key(vkey, lparam, modifiers)?;
            Some(f(keystroke.0, keystroke.1))
        }
    }
}

fn parse_immutable(vkey: VIRTUAL_KEY) -> Option<String> {
    Some(
        match vkey {
            VK_SPACE => "space",
            VK_BACK => "backspace",
            VK_RETURN => "enter",
            VK_TAB => "tab",
            VK_UP => "up",
            VK_DOWN => "down",
            VK_RIGHT => "right",
            VK_LEFT => "left",
            VK_HOME => "home",
            VK_END => "end",
            VK_PRIOR => "pageup",
            VK_NEXT => "pagedown",
            VK_BROWSER_BACK => "back",
            VK_BROWSER_FORWARD => "forward",
            VK_ESCAPE => "escape",
            VK_INSERT => "insert",
            VK_DELETE => "delete",
            VK_APPS => "menu",
            VK_F1 => "f1",
            VK_F2 => "f2",
            VK_F3 => "f3",
            VK_F4 => "f4",
            VK_F5 => "f5",
            VK_F6 => "f6",
            VK_F7 => "f7",
            VK_F8 => "f8",
            VK_F9 => "f9",
            VK_F10 => "f10",
            VK_F11 => "f11",
            VK_F12 => "f12",
            VK_F13 => "f13",
            VK_F14 => "f14",
            VK_F15 => "f15",
            VK_F16 => "f16",
            VK_F17 => "f17",
            VK_F18 => "f18",
            VK_F19 => "f19",
            VK_F20 => "f20",
            VK_F21 => "f21",
            VK_F22 => "f22",
            VK_F23 => "f23",
            VK_F24 => "f24",
            _ => return None,
        }
        .to_string(),
    )
}

fn parse_normal_key(
    vkey: VIRTUAL_KEY,
    lparam: LPARAM,
    mut modifiers: Modifiers,
) -> Option<(Keystroke, bool)> {
    let (key_char, prefer_character_input) = process_key(vkey, lparam.hiword());

    let key = parse_immutable(vkey).or_else(|| {
        let scan_code = lparam.hiword() & 0xFF;
        get_keystroke_key(vkey, scan_code as u32, &mut modifiers)
    })?;

    Some((
        Keystroke {
            modifiers,
            key,
            key_char,
        },
        prefer_character_input,
    ))
}

fn process_key(vkey: VIRTUAL_KEY, scan_code: u16) -> (Option<String>, bool) {
    let mut keyboard_state = [0u8; 256];
    unsafe {
        if GetKeyboardState(&mut keyboard_state).is_err() {
            return (None, false);
        }
    }

    let mut buffer_c = [0u16; 8];
    let result_c = unsafe {
        ToUnicode(
            vkey.0 as u32,
            scan_code as u32,
            Some(&keyboard_state),
            &mut buffer_c,
            0x4,
        )
    };

    if result_c == 0 {
        return (None, false);
    }

    let c = &buffer_c[..result_c.unsigned_abs() as usize];
    let key_char = String::from_utf16(c)
        .ok()
        .filter(|s| !s.is_empty() && !s.chars().next().unwrap().is_control());

    if result_c < 0 {
        return (key_char, true);
    }

    if key_char.is_none() {
        return (None, false);
    }

    // Workaround for some bug that makes the compiler think keyboard_state is still zeroed out
    let keyboard_state = std::hint::black_box(keyboard_state);
    let ctrl_down = (keyboard_state[VK_CONTROL.0 as usize] & 0x80) != 0;
    let alt_down = (keyboard_state[VK_MENU.0 as usize] & 0x80) != 0;
    let win_down = (keyboard_state[VK_LWIN.0 as usize] & 0x80) != 0
        || (keyboard_state[VK_RWIN.0 as usize] & 0x80) != 0;

    let has_modifiers = ctrl_down || alt_down || win_down;
    if !has_modifiers {
        return (key_char, false);
    }

    let mut state_no_modifiers = keyboard_state;
    state_no_modifiers[VK_CONTROL.0 as usize] = 0;
    state_no_modifiers[VK_LCONTROL.0 as usize] = 0;
    state_no_modifiers[VK_RCONTROL.0 as usize] = 0;
    state_no_modifiers[VK_MENU.0 as usize] = 0;
    state_no_modifiers[VK_LMENU.0 as usize] = 0;
    state_no_modifiers[VK_RMENU.0 as usize] = 0;
    state_no_modifiers[VK_LWIN.0 as usize] = 0;
    state_no_modifiers[VK_RWIN.0 as usize] = 0;

    let mut buffer_c_no_modifiers = [0u16; 8];
    let result_c_no_modifiers = unsafe {
        ToUnicode(
            vkey.0 as u32,
            scan_code as u32,
            Some(&state_no_modifiers),
            &mut buffer_c_no_modifiers,
            0x4,
        )
    };

    let c_no_modifiers = &buffer_c_no_modifiers[..result_c_no_modifiers.unsigned_abs() as usize];
    (
        key_char,
        result_c != result_c_no_modifiers || c != c_no_modifiers,
    )
}

fn parse_ime_composition_string(ctx: HIMC, comp_type: IME_COMPOSITION_STRING) -> Option<Vec<u16>> {
    let bytes = read_ime_composition(ctx, comp_type)?;
    Some(utf16_from_bytes(&bytes))
}

fn read_ime_composition(ctx: HIMC, comp_type: IME_COMPOSITION_STRING) -> Option<Vec<u8>> {
    read_sized(|buffer| {
        let (ptr, len) = match buffer {
            Some(buffer) => (Some(buffer.as_mut_ptr().cast()), buffer.len() as u32),
            None => (None, 0),
        };
        // SAFETY: `ptr` is either null with a length of 0, or points to `len` writable bytes
        // that outlive the call.
        unsafe { ImmGetCompositionStringW(ctx, comp_type, ptr, len) }
    })
}

/// Asks `read` for a size in bytes, then calls it again with a buffer of that size.
///
/// `read` returns what `ImmGetCompositionStringW` does: a number of bytes, or a negative
/// `IMM_ERROR_*` code, for which this returns `None`.
fn read_sized(mut read: impl FnMut(Option<&mut [u8]>) -> i32) -> Option<Vec<u8>> {
    let size = usize::try_from(read(None)).ok()?;
    let mut bytes = vec![0; size];
    if size > 0 {
        let written = usize::try_from(read(Some(&mut bytes))).ok()?;
        bytes.truncate(written);
    }
    Some(bytes)
}

fn utf16_from_bytes(bytes: &[u8]) -> Vec<u16> {
    let (units, _) = bytes.as_chunks();
    units.iter().copied().map(u16::from_ne_bytes).collect()
}

#[inline]
fn retrieve_composition_cursor_position(ctx: HIMC) -> usize {
    unsafe { ImmGetCompositionStringW(ctx, GCS_CURSORPOS, None, 0) as usize }
}

fn should_use_ime_cursor_position(ctx: HIMC, cursor_pos: usize) -> bool {
    let Some(attrs) = read_ime_composition(ctx, GCS_COMPATTR) else {
        return false;
    };

    // Keep the cursor adjacent to the inserted text by only using the suggested position
    // if it's adjacent to unconverted text.
    let at_cursor_is_input = cursor_pos < attrs.len() && attrs[cursor_pos] == (ATTR_INPUT as u8);
    let before_cursor_is_input = cursor_pos > 0
        && (cursor_pos - 1) < attrs.len()
        && attrs[cursor_pos - 1] == (ATTR_INPUT as u8);

    at_cursor_is_input || before_cursor_is_input
}

#[inline]
fn is_virtual_key_pressed(vkey: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vkey.0 as i32) < 0 }
}

#[inline]
pub(crate) fn current_modifiers() -> Modifiers {
    Modifiers {
        control: is_virtual_key_pressed(VK_CONTROL),
        alt: is_virtual_key_pressed(VK_MENU),
        shift: is_virtual_key_pressed(VK_SHIFT),
        platform: is_virtual_key_pressed(VK_LWIN) || is_virtual_key_pressed(VK_RWIN),
        function: false,
    }
}

#[inline]
pub(crate) fn current_capslock() -> Capslock {
    let on = unsafe { GetKeyState(VK_CAPITAL.0 as i32) & 1 } > 0;
    Capslock { on }
}

// there is some additional non-visible space when talking about window
// borders on Windows:
// - SM_CXSIZEFRAME: The resize handle.
// - SM_CXPADDEDBORDER: Additional border space that isn't part of the resize handle.
fn get_frame_thicknessx(dpi: u32) -> i32 {
    let resize_frame_thickness = unsafe { GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) };
    let padding_thickness = unsafe { GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) };
    resize_frame_thickness + padding_thickness
}

fn get_frame_thicknessy(dpi: u32) -> i32 {
    let resize_frame_thickness = unsafe { GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) };
    let padding_thickness = unsafe { GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) };
    resize_frame_thickness + padding_thickness
}

fn notify_frame_changed(handle: HWND) {
    unsafe {
        SetWindowPos(
            handle,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED
                | SWP_NOACTIVATE
                | SWP_NOCOPYBITS
                | SWP_NOMOVE
                | SWP_NOOWNERZORDER
                | SWP_NOREPOSITION
                | SWP_NOSENDCHANGING
                | SWP_NOSIZE
                | SWP_NOZORDER,
        )
        .log_err();
    }
}

/// Resolves `WM_NCHITTEST` for a hidden-titlebar window (GPUI #4598).
/// Caption buttons (`HTCLOSE`, `HTMAXBUTTON`, `HTMINBUTTON`) win over the
/// manual top resize band so their top edge stays clickable and Windows 11
/// snap layouts trigger on `HTMAXBUTTON`, while free drag space (`HTCAPTION`)
/// and client content still yield to `HTTOP`/`HTTOPLEFT`/`HTTOPRIGHT` in the
/// top resize band.
fn resolve_hidden_titlebar_hit_test(
    drag_area: Option<isize>,
    is_resizable: bool,
    is_maximized: bool,
    (cursor_x, cursor_y): (i32, i32),
    (frame_x, frame_y): (i32, i32),
    window_right: impl FnOnce() -> i32,
) -> Option<isize> {
    if matches!(
        drag_area,
        Some(hit)
            if hit == HTCLOSE as isize
                || hit == HTMAXBUTTON as isize
                || hit == HTMINBUTTON as isize
    ) {
        return drag_area;
    }

    if is_resizable && !is_maximized && 0 <= cursor_y && cursor_y <= frame_y {
        // x-axis actually goes from -frame_x to 0
        return Some(if cursor_x <= 0 {
            HTTOPLEFT
        } else {
            let right = window_right();
            // the bounds include the padding frames, so accommodate for both of them
            if right - 2 * frame_x <= cursor_x {
                HTTOPRIGHT
            } else {
                HTTOP
            }
        } as _);
    }

    drag_area
}

#[cfg(test)]
mod hit_test_tests {
    use super::*;
    use std::prelude::v1::test;

    #[test]
    fn caption_buttons_win_over_top_resize_band() {
        let right = || 999;
        // Close button sits in the top-right corner where HTTOPRIGHT used to win.
        assert_eq!(
            resolve_hidden_titlebar_hit_test(
                Some(HTCLOSE as _),
                true,
                false,
                (990, 2),
                (8, 8),
                right
            ),
            Some(HTCLOSE as _),
        );
        // Maximize and Minimize buttons sit inside the top resize band (y <= frame_y).
        assert_eq!(
            resolve_hidden_titlebar_hit_test(
                Some(HTMAXBUTTON as _),
                true,
                false,
                (930, 4),
                (8, 8),
                right
            ),
            Some(HTMAXBUTTON as _),
        );
        assert_eq!(
            resolve_hidden_titlebar_hit_test(
                Some(HTMINBUTTON as _),
                true,
                false,
                (884, 0),
                (8, 8),
                right
            ),
            Some(HTMINBUTTON as _),
        );
    }

    #[test]
    fn free_caption_and_edges_keep_top_resize_band_and_drag() {
        let right = || 999;
        // Top resize band over free drag space still resizes.
        assert_eq!(
            resolve_hidden_titlebar_hit_test(
                Some(HTCAPTION as _),
                true,
                false,
                (500, 4),
                (8, 8),
                right
            ),
            Some(HTTOP as _),
        );
        assert_eq!(
            resolve_hidden_titlebar_hit_test(None, true, false, (0, 2), (8, 8), right),
            Some(HTTOPLEFT as _),
        );
        assert_eq!(
            resolve_hidden_titlebar_hit_test(None, true, false, (990, 2), (8, 8), right),
            Some(HTTOPRIGHT as _),
        );
        // Below the top resize band, free drag space returns HTCAPTION.
        assert_eq!(
            resolve_hidden_titlebar_hit_test(
                Some(HTCAPTION as _),
                true,
                false,
                (500, 18),
                (8, 8),
                right
            ),
            Some(HTCAPTION as _),
        );
        // When maximized, the top band is not a resize edge.
        assert_eq!(
            resolve_hidden_titlebar_hit_test(
                Some(HTCAPTION as _),
                true,
                true,
                (500, 2),
                (8, 8),
                right
            ),
            Some(HTCAPTION as _),
        );
    }
}

#[cfg(test)]
mod ime_tests {
    use super::{read_sized, utf16_from_bytes};
    use windows::Win32::UI::Input::Ime::{IMM_ERROR_GENERAL, IMM_ERROR_NODATA};

    #[test]
    fn test_ime_composition_errors_are_not_sizes() {
        for error in [IMM_ERROR_NODATA, IMM_ERROR_GENERAL] {
            assert_eq!(read_sized(|_| error), None);
            assert_eq!(
                read_sized(|buffer| if buffer.is_some() { error } else { 4 }),
                None
            );
        }

        // An empty composition is still reported, so that it clears the marked text.
        assert_eq!(read_sized(|_| 0), Some(Vec::new()));
    }

    #[test]
    fn test_ime_composition_keeps_only_the_bytes_written() {
        let read = read_sized(|buffer| {
            let Some(buffer) = buffer else {
                return 6;
            };
            buffer[..2].copy_from_slice(&[1, 2]);
            2
        });
        assert_eq!(read, Some(vec![1, 2]));
    }

    #[test]
    fn test_ime_composition_text_decodes_from_unaligned_bytes() {
        let mut bytes = vec![0xff];
        bytes.extend("にほ".encode_utf16().flat_map(u16::to_ne_bytes));
        let text = utf16_from_bytes(&bytes[1..]);
        assert_eq!(String::from_utf16(&text).unwrap(), "にほ");
    }
}
