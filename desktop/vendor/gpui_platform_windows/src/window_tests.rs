//! What a real window does with the messages Windows sends it.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use gpui::{
    Animation, AnimationExt as _, AppContext, Application, AsyncApp, Context, DispatchEventResult,
    Empty, IntoElement, PlatformInput, Render, Window, WindowHandle, WindowOptions, div,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    UI::{
        Input::KeyboardAndMouse::VK_SPACE,
        WindowsAndMessaging::{
            CallWindowProcW, GWLP_WNDPROC, GetWindowRect, PostMessageW, PostQuitMessage,
            SC_KEYMENU, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
            SWP_NOZORDER, SendMessageW, SetWindowPos, ShowWindow, WM_CANCELMODE, WM_ENTERMENULOOP,
            WM_MOUSEMOVE, WM_PAINT, WM_SYSCHAR, WM_SYSCOMMAND,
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

/// Opens a hidden window with a custom root view and runs `inspect` outside any update of the app.
fn with_view<V: Render + 'static, T: 'static>(
    build: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static,
    inspect: impl AsyncFnOnce(HWND, Rc<WindowsWindowInner>, WindowHandle<V>, &mut AsyncApp) -> T
    + 'static,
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
            let window = cx.open_window(options, |window, cx| cx.new(|cx| build(window, cx)));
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
                outcome.set(Some(inspect(hwnd, inner, handle, cx).await));
                unsafe { PostQuitMessage(0) };
            })
            .detach();
        }
    });
    outcome.take().unwrap()
}

/// Opens a hidden window and runs `inspect` outside any update of the app.
fn with_window<T: 'static>(
    inspect: impl AsyncFnOnce(HWND, Rc<WindowsWindowInner>, &mut AsyncApp) -> T + 'static,
) -> T {
    with_view(
        |_, _| Empty,
        async move |hwnd, inner, _, cx| inspect(hwnd, inner, cx).await,
    )
}

struct FrameView {
    animating: bool,
    blinking: bool,
    renders: Rc<Cell<usize>>,
    blink_steps: Rc<Cell<usize>>,
}

impl Render for FrameView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        if self.animating {
            window.request_animation_frame();
        }
        if self.blinking {
            let steps = self.blink_steps.clone();
            div()
                .with_animation(
                    "blink",
                    Animation::new(Duration::from_millis(120))
                        .repeat()
                        .with_steps(2),
                    move |el, _| {
                        steps.set(steps.get() + 1);
                        el
                    },
                )
                .into_any_element()
        } else {
            div().into_any_element()
        }
    }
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
    let (shown, minimized) = with_view(
        |_, _| FrameView {
            animating: true,
            blinking: false,
            renders: Rc::new(Cell::new(0)),
            blink_steps: Rc::new(Cell::new(0)),
        },
        async move |hwnd, _, _, cx| {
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
        },
    );
    assert!(shown > 5, "{shown} paints in a second while shown");
    assert_eq!(minimized, 0, "{shown} paints in a second while shown");
}

/// An idle window renders its first frame and then receives no further paints.
#[test]
fn an_idle_window_stops_painting_after_its_first_frame() {
    let renders = Rc::new(Cell::new(0));
    let (first_renders, idle_paints, after_renders) = with_view(
        {
            let renders = renders.clone();
            move |_, _| FrameView {
                animating: false,
                blinking: false,
                renders,
                blink_steps: Rc::new(Cell::new(0)),
            }
        },
        async move |hwnd, _, _, cx| {
            let timer =
                |cx: &AsyncApp, time| cx.background_executor().timer(Duration::from_millis(time));
            let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
            timer(cx, 250).await;
            let first_renders = renders.get();
            forget_seen();
            timer(cx, 1000).await;
            (first_renders, seen(WM_PAINT).len(), renders.get())
        },
    );
    assert!(first_renders >= 1, "expected first frame to render");
    assert_eq!(
        idle_paints, 0,
        "idle window received {idle_paints} WM_PAINTs in 1s"
    );
    assert_eq!(after_renders, first_renders);
}

/// Resizing, continuous animation, and a stepped blink (like the text caret)
/// each wake the demand-driven frame thread, which then parks again when idle.
#[test]
fn resize_animation_and_stepped_blink_wake_the_frame_thread() {
    let renders = Rc::new(Cell::new(0));
    let blink_steps = Rc::new(Cell::new(0));
    let (baseline, after_resize, after_anim, idle_after_anim, steps_seen, idle_after_blink) =
        with_view(
            {
                let renders = renders.clone();
                let blink_steps = blink_steps.clone();
                move |_, _| FrameView {
                    animating: false,
                    blinking: false,
                    renders,
                    blink_steps,
                }
            },
            async move |hwnd, _, handle, cx| {
                let timer = |cx: &AsyncApp, time| {
                    cx.background_executor().timer(Duration::from_millis(time))
                };
                let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
                timer(cx, 250).await;
                let baseline = renders.get();

                let mut rect = RECT::default();
                unsafe { GetWindowRect(hwnd, &mut rect) }.unwrap();
                let width = (rect.right - rect.left).max(200) + 40;
                let height = (rect.bottom - rect.top).max(160) + 20;
                unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        width,
                        height,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                }
                .unwrap();
                timer(cx, 250).await;
                let after_resize = renders.get();

                handle
                    .update(cx, |view, _, cx| {
                        view.animating = true;
                        cx.notify();
                    })
                    .unwrap();
                timer(cx, 500).await;
                let after_anim = renders.get();

                handle
                    .update(cx, |view, _, cx| {
                        view.animating = false;
                        cx.notify();
                    })
                    .unwrap();
                timer(cx, 250).await;
                forget_seen();
                timer(cx, 400).await;
                let idle_after_anim = seen(WM_PAINT).len();

                handle
                    .update(cx, |view, _, cx| {
                        view.blinking = true;
                        cx.notify();
                    })
                    .unwrap();
                timer(cx, 600).await;
                let steps_seen = blink_steps.get();

                handle
                    .update(cx, |view, _, cx| {
                        view.blinking = false;
                        cx.notify();
                    })
                    .unwrap();
                timer(cx, 250).await;
                forget_seen();
                timer(cx, 400).await;
                let idle_after_blink = seen(WM_PAINT).len();

                (
                    baseline,
                    after_resize,
                    after_anim,
                    idle_after_anim,
                    steps_seen,
                    idle_after_blink,
                )
            },
        );
    assert!(baseline >= 1, "first frame did not render");
    assert!(
        after_resize > baseline,
        "resize did not wake frame thread ({baseline} -> {after_resize})"
    );
    assert!(
        after_anim >= after_resize + 3,
        "animation did not sustain frames ({after_resize} -> {after_anim})"
    );
    assert_eq!(idle_after_anim, 0, "did not return to idle after animation");
    assert!(
        steps_seen >= 3,
        "stepped blink did not wake frame thread ({steps_seen} steps)"
    );
    assert_eq!(idle_after_blink, 0, "did not return to idle after blink");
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
