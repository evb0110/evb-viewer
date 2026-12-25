//! What a real window does with the messages Windows sends it.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use gpui::{
    AppContext, Application, AsyncApp, DispatchEventResult, Empty, PlatformInput, WindowOptions,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Input::KeyboardAndMouse::VK_SPACE,
        WindowsAndMessaging::{
            CallWindowProcW, GWLP_WNDPROC, PostMessageW, PostQuitMessage, SC_KEYMENU,
            SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SendMessageW, ShowWindow, WM_CANCELMODE,
            WM_ENTERMENULOOP, WM_MOUSEMOVE, WM_PAINT, WM_SYSCHAR, WM_SYSCOMMAND,
        },
    },
};

use crate::{WindowsPlatform, WindowsWindowInner, set_window_long, window_from_hwnd};

thread_local! {
    static SEEN: RefCell<Vec<(u32, usize)>> = const { RefCell::new(Vec::new()) };
    static WINDOW_PROCEDURE: Cell<isize> = const { Cell::new(0) };
}

/// Notes each message before the window's own procedure gets it, and leaves a menu loop at once.
unsafe extern "system" fn recording_procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Windows still sends messages while the thread ends, after its list is gone.
    let _ = SEEN.try_with(|seen| seen.borrow_mut().push((message, wparam.0)));
    if message == WM_ENTERMENULOOP {
        unsafe { PostMessageW(Some(hwnd), WM_CANCELMODE, WPARAM(0), LPARAM(0)) }.unwrap();
    }
    // SAFETY: the value `SetWindowLongPtrW` returned for this window's previous procedure.
    unsafe {
        CallWindowProcW(
            std::mem::transmute::<isize, windows::Win32::UI::WindowsAndMessaging::WNDPROC>(
                WINDOW_PROCEDURE.get(),
            ),
            hwnd,
            message,
            wparam,
            lparam,
        )
    }
}

fn seen(message: u32) -> Vec<usize> {
    SEEN.with_borrow(|seen| {
        seen.iter()
            .filter(|(id, _)| *id == message)
            .map(|(_, wparam)| *wparam)
            .collect()
    })
}

fn forget_seen() {
    SEEN.with_borrow_mut(Vec::clear);
}

/// Opens a hidden window and runs `inspect` outside any update of the app.
fn with_window<T: 'static>(
    inspect: impl AsyncFnOnce(HWND, Rc<WindowsWindowInner>, &mut AsyncApp) -> T + 'static,
) -> T {
    let outcome = Rc::new(Cell::new(None));
    Application::with_platform(Rc::new(WindowsPlatform::new(false).unwrap())).run({
        let outcome = outcome.clone();
        move |cx| {
            let options = WindowOptions {
                show: false,
                focus: false,
                ..Default::default()
            };
            let window = cx.open_window(options, |_, cx| cx.new(|_| Empty));
            cx.spawn(async move |cx| {
                let handle = window.await.unwrap();
                let hwnd = handle
                    .update(cx, |_, window, _| {
                        let raw = HasWindowHandle::window_handle(window).unwrap().as_raw();
                        let RawWindowHandle::Win32(raw) = raw else {
                            unreachable!()
                        };
                        HWND(raw.hwnd.get() as _)
                    })
                    .unwrap();
                let procedure = recording_procedure as *const () as isize;
                WINDOW_PROCEDURE.set(unsafe { set_window_long(hwnd, GWLP_WNDPROC, procedure) });
                let inner = window_from_hwnd(hwnd).unwrap();
                outcome.set(Some(inspect(hwnd, inner, cx).await));
                unsafe { PostQuitMessage(0) };
            })
            .detach();
        }
    });
    outcome.take().unwrap()
}

fn send(hwnd: HWND, message: u32, wparam: usize, lparam: isize) {
    unsafe { SendMessageW(hwnd, message, Some(WPARAM(wparam)), Some(LPARAM(lparam))) };
}

/// Alt with a letter no command uses: Windows would beep and look for a menu this window has not got.
/// Alt+Space still opens the window's own menu.
#[test]
fn unused_alt_letters_never_reach_the_system_menu() {
    let (letter, menu, space) = with_window(async |hwnd, _, _| {
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        let alt_held = 0x2000_0001;
        forget_seen();
        send(hwnd, WM_SYSCHAR, 'v' as usize, alt_held);
        let letter = seen(WM_SYSCOMMAND);
        send(hwnd, WM_SYSCOMMAND, SC_KEYMENU as usize, 0);
        let menu = seen(WM_ENTERMENULOOP);
        forget_seen();
        send(hwnd, WM_SYSCHAR, VK_SPACE.0 as usize, alt_held);
        (letter, menu, seen(WM_SYSCOMMAND))
    });
    assert!(
        letter.is_empty(),
        "the letter asked for a menu: {letter:x?}"
    );
    assert!(menu.is_empty(), "a menu loop started");
    assert_eq!(space, [SC_KEYMENU as usize]);
}

/// The window is hidden, so the pointer cannot really be over it.
#[test]
fn a_pointer_that_leaves_the_window_is_reported() {
    const WM_MOUSELEAVE: u32 = 0x02A3;
    let exits = with_window(async |hwnd, inner, _| {
        let exits = Rc::new(Cell::new(0));
        inner.state.callbacks.input.set(Some(Box::new({
            let exits = exits.clone();
            move |input| {
                if matches!(input, PlatformInput::MouseExited(_)) {
                    exits.set(exits.get() + 1);
                }
                DispatchEventResult::default()
            }
        })));
        send(hwnd, WM_MOUSEMOVE, 0, (20 << 16) | 20);
        send(hwnd, WM_MOUSELEAVE, 0, 0);
        exits.get()
    });
    assert_eq!(exits, 1);
}

/// The frame thread used to send a minimized window a paint for each refresh of the screen.
#[test]
fn a_minimized_window_is_not_painted() {
    let (shown, minimized) = with_window(async |hwnd, _, cx| {
        let timer =
            |cx: &AsyncApp, time| cx.background_executor().timer(Duration::from_millis(time));
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        forget_seen();
        timer(cx, 1000).await;
        let shown = seen(WM_PAINT).len();
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWMINNOACTIVE) };
        timer(cx, 300).await;
        forget_seen();
        timer(cx, 1000).await;
        (shown, seen(WM_PAINT).len())
    });
    assert!(shown > 5, "{shown} paints in a second while shown");
    assert_eq!(minimized, 0, "{shown} paints in a second while shown");
}

/// "Maximize" in the taskbar menu of a minimized window: it comes back at another size.
#[cfg(feature = "test-support")]
#[test]
fn a_window_minimized_at_one_size_and_shown_at_another_draws_at_the_new_one() {
    use gpui::{Scene, WindowBackgroundAppearance};
    use windows::Win32::{
        Foundation::RECT,
        UI::WindowsAndMessaging::{GetClientRect, SW_MAXIMIZE},
    };

    let (before, client, drawn) = with_window(async |hwnd, inner, _| {
        let drawn = || {
            inner
                .state
                .renderer
                .borrow_mut()
                .render_to_image(&Scene::default(), WindowBackgroundAppearance::Opaque)
                .unwrap()
                .dimensions()
        };
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        let before = drawn();
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWMINNOACTIVE) };
        let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
        let mut client = RECT::default();
        unsafe { GetClientRect(hwnd, &mut client) }.unwrap();
        (before, (client.right as u32, client.bottom as u32), drawn())
    });
    assert_ne!(before, client);
    assert_eq!(drawn, client);
}

/// Minimizing a minimized window must not lose the callback that draws it once it is back.
#[test]
fn minimizing_twice_keeps_the_window_drawing() {
    use windows::Win32::UI::WindowsAndMessaging::{SW_FORCEMINIMIZE, SW_MINIMIZE, SW_RESTORE};
    let (sizes, draws) = with_window(async |hwnd, inner, cx| {
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        forget_seen();
        for how in [SW_SHOWMINNOACTIVE, SW_MINIMIZE, SW_FORCEMINIMIZE] {
            let _ = unsafe { ShowWindow(hwnd, how) };
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
        }
        let sizes = seen(windows::Win32::UI::WindowsAndMessaging::WM_SIZE);
        let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
        let request_frame = inner.state.callbacks.request_frame.take();
        let draws = request_frame.is_some();
        inner.state.callbacks.request_frame.set(request_frame);
        (sizes, draws)
    });
    assert!(draws, "WM_SIZE while minimizing: {sizes:?}");
}
