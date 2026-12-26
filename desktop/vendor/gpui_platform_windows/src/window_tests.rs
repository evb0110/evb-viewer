//! What a real window does with the messages Windows sends it.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use gpui::{
    Animation, AnimationExt as _, AppContext, Application, AsyncApp, Context, DispatchEventResult,
    Empty, IntoElement, PlatformInput, Render, Window, WindowHandle, WindowOptions, div,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::{
        Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute},
        Gdi::{GetUpdateRect, RDW_INVALIDATE, RedrawWindow},
    },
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

use crate::{WindowsPlatform, WindowsWindowInner, is_cloaked, set_window_long, window_from_hwnd};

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

async fn wait_until(cx: &AsyncApp, timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while !condition() {
        if Instant::now() >= deadline {
            return false;
        }
        cx.background_executor()
            .timer(Duration::from_millis(10))
            .await;
    }
    true
}

fn hwnd_of<V: 'static>(handle: &WindowHandle<V>, cx: &mut AsyncApp) -> HWND {
    handle
        .update(cx, |_, window, _| {
            let raw = HasWindowHandle::window_handle(window).unwrap().as_raw();
            let RawWindowHandle::Win32(raw) = raw else {
                unreachable!()
            };
            HWND(raw.hwnd.get() as _)
        })
        .unwrap()
}

fn set_cloaked(hwnd: HWND, cloaked: bool) {
    let value = u32::from(cloaked);
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&raw const value).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    }
    .unwrap();
}

/// A dirty window cloaked by DWM (as on an inactive virtual desktop) keeps its
/// pending frame request until uncloaked and paints on return without focus,
/// resize, or input — both when the vsync thread is otherwise parked and when
/// an unrelated peer window stays active.
#[test]
fn cloaked_dirty_window_paints_on_uncloak_when_parked_and_with_active_peer() {
    let renders_b = Rc::new(Cell::new(0));
    let (
        parked_during_cloak,
        parked_after_uncloak,
        parked_idle_extra,
        active_during_cloak,
        active_after_uncloak,
    ) = with_view(
        {
            let renders_b = renders_b.clone();
            move |_, _| FrameView {
                animating: false,
                blinking: false,
                renders: renders_b,
                blink_steps: Rc::new(Cell::new(0)),
            }
        },
        async move |hwnd_b, _, handle_b, cx| {
            let renders_a = Rc::new(Cell::new(0));
            let handle_a = cx
                .open_window(
                    WindowOptions {
                        show: false,
                        focus: false,
                        ..Default::default()
                    },
                    {
                        let renders_a = renders_a.clone();
                        move |_, cx| {
                            cx.new(|_| FrameView {
                                animating: false,
                                blinking: false,
                                renders: renders_a,
                                blink_steps: Rc::new(Cell::new(0)),
                            })
                        }
                    },
                )
                .await
                .unwrap();
            let hwnd_a = hwnd_of(&handle_a, cx);
            let _ = unsafe { ShowWindow(hwnd_a, SW_SHOWNOACTIVATE) };
            let _ = unsafe { ShowWindow(hwnd_b, SW_SHOWNOACTIVATE) };
            assert!(
                wait_until(cx, Duration::from_secs(2), || {
                    renders_a.get() >= 1 && renders_b.get() >= 1
                })
                .await,
                "both windows should render their initial frame"
            );
            // Let initial frames settle so the vsync thread is parked.
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;

            // 1. Totally parked thread: cloak B, dirty B, then uncloak B without input.
            set_cloaked(hwnd_b, true);
            assert!(is_cloaked(hwnd_b), "B should be cloaked by DWM");
            let before_parked = renders_b.get();
            handle_b.update(cx, |_, _, cx| cx.notify()).unwrap();
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let parked_during_cloak = renders_b.get() - before_parked;

            set_cloaked(hwnd_b, false);
            assert!(!is_cloaked(hwnd_b), "B should be uncloaked");
            assert!(
                wait_until(cx, Duration::from_secs(2), || renders_b.get()
                    > before_parked)
                .await,
                "uncloaked B did not paint its dirty frame when vsync was parked"
            );
            let parked_after_uncloak = renders_b.get() - before_parked;

            // Confirm B returns to idle after delivering the uncloaked frame.
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let settled_b = renders_b.get();
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let parked_idle_extra = renders_b.get() - settled_b;

            // 2. Unrelated active window A driving vsync passes while B is cloaked.
            handle_a
                .update(cx, |view, _, cx| {
                    view.animating = true;
                    cx.notify();
                })
                .unwrap();
            let a_start = renders_a.get();
            assert!(
                wait_until(cx, Duration::from_secs(2), || renders_a.get()
                    >= a_start + 3)
                .await,
                "peer window A should animate"
            );

            set_cloaked(hwnd_b, true);
            assert!(is_cloaked(hwnd_b), "B should be cloaked while A animates");
            let before_active = renders_b.get();
            handle_b.update(cx, |_, _, cx| cx.notify()).unwrap();
            let a_mid = renders_a.get();
            assert!(
                wait_until(cx, Duration::from_secs(2), || renders_a.get() >= a_mid + 5).await,
                "peer window A should keep scanning vsync while B is cloaked"
            );
            let active_during_cloak = renders_b.get() - before_active;

            set_cloaked(hwnd_b, false);
            assert!(!is_cloaked(hwnd_b), "B should be uncloaked");
            assert!(
                wait_until(cx, Duration::from_secs(2), || renders_b.get()
                    > before_active)
                .await,
                "uncloaked B did not paint its dirty frame with active peer A"
            );
            let active_after_uncloak = renders_b.get() - before_active;

            handle_a
                .update(cx, |view, _, cx| {
                    view.animating = false;
                    cx.notify();
                })
                .unwrap();
            (
                parked_during_cloak,
                parked_after_uncloak,
                parked_idle_extra,
                active_during_cloak,
                active_after_uncloak,
            )
        },
    );
    assert_eq!(parked_during_cloak, 0, "cloaked B must not paint");
    assert!(parked_after_uncloak >= 1, "B must paint after uncloak");
    assert_eq!(parked_idle_extra, 0, "B must settle idle after uncloak");
    assert_eq!(
        active_during_cloak, 0,
        "cloaked B must not paint while A runs"
    );
    assert!(
        active_after_uncloak >= 1,
        "B must paint after uncloak with active peer A"
    );
}

/// A regular `WM_PAINT` pumped to dirty window B during a synchronous GPUI draw
/// of window A (where `DrawCoordinator` is free but GPUI's `draw_in_progress()`
/// returns early) re-arms B for a follow-up paint; a legitimate clean `WM_PAINT`
/// on idle B never retries or spins.
#[test]
fn paint_pumped_during_synchronous_draw_gets_followup_and_clean_frame_does_not_spin() {
    struct PumpBOnRender {
        pumped: Cell<bool>,
        hwnd_b: HWND,
        inner_b: Rc<WindowsWindowInner>,
        renders_b: Rc<Cell<usize>>,
        coordinator_free: Rc<Cell<bool>>,
        renders_during_pump: Rc<Cell<usize>>,
        rearmed_after_pump: Rc<Cell<bool>>,
    }

    impl Render for PumpBOnRender {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            if !self.pumped.replace(true) {
                self.coordinator_free
                    .set(!self.inner_b.state.draw_coordinator.is_drawing());
                // Mirror the vsync thread consuming B's request and invalidating B
                // right before this nested WM_PAINT is pumped.
                self.inner_b
                    .state
                    .frame_requested
                    .store(false, Ordering::Release);
                unsafe { RedrawWindow(Some(self.hwnd_b), None, None, RDW_INVALIDATE) }
                    .ok()
                    .unwrap();
                send(self.hwnd_b, WM_PAINT, 0, 0);
                self.renders_during_pump.set(self.renders_b.get());
                self.rearmed_after_pump.set(
                    self.inner_b.state.frame_requested.load(Ordering::Acquire)
                        || unsafe { GetUpdateRect(self.hwnd_b, None, false) }.as_bool(),
                );
            }
            div()
        }
    }

    let renders_b = Rc::new(Cell::new(0));
    let coordinator_free = Rc::new(Cell::new(false));
    let renders_during_pump = Rc::new(Cell::new(0));
    let rearmed_after_pump = Rc::new(Cell::new(false));

    let (before_b, after_followup_b, clean_rearmed, clean_paints, clean_renders_delta) = with_view(
        {
            let renders_b = renders_b.clone();
            move |_, _| FrameView {
                animating: false,
                blinking: false,
                renders: renders_b,
                blink_steps: Rc::new(Cell::new(0)),
            }
        },
        {
            let coordinator_free = coordinator_free.clone();
            let renders_during_pump = renders_during_pump.clone();
            let rearmed_after_pump = rearmed_after_pump.clone();
            async move |hwnd_b, inner_b, handle_b, cx| {
                let _ = unsafe { ShowWindow(hwnd_b, SW_SHOWNOACTIVATE) };
                assert!(
                    wait_until(cx, Duration::from_secs(2), || renders_b.get() >= 1).await,
                    "window B should render its initial frame"
                );
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let before_b = renders_b.get();

                // Opening window A calls `window.draw(cx)` synchronously inside
                // `open_window_sync` with `DrawCoordinator` free and GPUI's
                // `draw_in_progress()` true. Dirty B synchronously right before
                // A draws so B's pumped WM_PAINT hits the deferral path.
                let _handle_a = cx
                    .open_window(
                        WindowOptions {
                            show: false,
                            focus: false,
                            ..Default::default()
                        },
                        {
                            let inner_b = inner_b.clone();
                            let renders_b = renders_b.clone();
                            move |_, cx| {
                                handle_b
                                    .update(cx, |_, window, _| window.refresh())
                                    .unwrap();
                                cx.new(|_| PumpBOnRender {
                                    pumped: Cell::new(false),
                                    hwnd_b,
                                    inner_b,
                                    renders_b,
                                    coordinator_free,
                                    renders_during_pump,
                                    rearmed_after_pump,
                                })
                            }
                        },
                    )
                    .await
                    .unwrap();

                assert!(
                    wait_until(cx, Duration::from_secs(2), || renders_b.get() > before_b).await,
                    "deferred WM_PAINT for dirty B never received a follow-up frame"
                );
                let after_followup_b = renders_b.get();

                // Let B settle completely clean, then send one synthetic WM_PAINT:
                // GPUI enters its frame body on a clean frame and must NOT re-arm vsync.
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let clean_before = renders_b.get();
                forget_seen();
                send(hwnd_b, WM_PAINT, 0, 0);
                let clean_rearmed = inner_b.state.frame_requested.load(Ordering::Acquire);
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                (
                    before_b,
                    after_followup_b,
                    clean_rearmed,
                    seen(WM_PAINT).len(),
                    renders_b.get() - clean_before,
                )
            }
        },
    );

    assert!(
        coordinator_free.get(),
        "test must exercise a GPUI-initiated draw with DrawCoordinator free"
    );
    assert_eq!(
        renders_during_pump.get(),
        before_b,
        "pumped WM_PAINT during synchronous draw must be deferred by GPUI"
    );
    assert!(
        rearmed_after_pump.get(),
        "deferred WM_PAINT must immediately re-arm follow-up delivery"
    );
    assert!(
        after_followup_b > before_b,
        "dirty B must render once the synchronous draw unwinds"
    );
    assert!(
        !clean_rearmed,
        "a legitimate clean WM_PAINT must not re-arm frame_requested"
    );
    assert_eq!(
        clean_paints, 1,
        "a clean WM_PAINT must not spin ({clean_paints} paints seen)"
    );
    assert_eq!(clean_renders_delta, 0);
}

/// Consuming the current paint region before frame work preserves a follow-up
/// `RedrawWindow` arriving before the IME tail finishes, delivering a single
/// final animation frame and then returning cleanly to idle.
#[test]
fn invalidation_arriving_before_ime_tail_delivers_final_animation_frame() {
    struct FinalFrameView {
        remaining_animation_frames: Cell<usize>,
        renders: Rc<Cell<usize>>,
    }

    impl Render for FinalFrameView {
        fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let remaining = self.remaining_animation_frames.get();
            if remaining > 0 {
                self.remaining_animation_frames.set(remaining - 1);
                window.request_animation_frame();
            }
            div()
        }
    }

    let renders = Rc::new(Cell::new(0));
    let saw_invalidation_before_ime = Rc::new(Cell::new(false));
    let (before, after, idle_paints) = with_view(
        {
            let renders = renders.clone();
            move |_, _| FinalFrameView {
                remaining_animation_frames: Cell::new(0),
                renders,
            }
        },
        {
            let saw_invalidation_before_ime = saw_invalidation_before_ime.clone();
            async move |hwnd, inner, handle, cx| {
                let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
                assert!(
                    wait_until(cx, Duration::from_secs(2), || renders.get() >= 1).await,
                    "initial frame should render"
                );
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let before = renders.get();

                // Block once in the IME tail until the vsync thread consumes the
                // final animation frame's request and calls `RedrawWindow`.
                let frame_requested = inner.state.frame_requested.clone();
                inner
                    .state
                    .before_ime_tail_for_test
                    .set(Some(Box::new(move || {
                        let deadline = Instant::now() + Duration::from_secs(1);
                        while frame_requested.load(Ordering::Acquire)
                            || !unsafe { GetUpdateRect(hwnd, None, false) }.as_bool()
                        {
                            if Instant::now() >= deadline {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        saw_invalidation_before_ime.set(
                            !frame_requested.load(Ordering::Acquire)
                                && unsafe { GetUpdateRect(hwnd, None, false) }.as_bool(),
                        );
                    })));

                handle
                    .update(cx, |view, _, cx| {
                        view.remaining_animation_frames.set(1);
                        cx.notify();
                    })
                    .unwrap();

                assert!(
                    wait_until(cx, Duration::from_secs(2), || renders.get() >= before + 2).await,
                    "final animation frame invalidated before IME tail was lost ({} -> {})",
                    before,
                    renders.get()
                );
                let after = renders.get();

                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                forget_seen();
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                (before, after, seen(WM_PAINT).len())
            }
        },
    );

    assert!(
        saw_invalidation_before_ime.get(),
        "vsync invalidation should arrive before the IME tail finishes"
    );
    assert_eq!(
        after,
        before + 2,
        "expected frame N plus its single final animation frame"
    );
    assert_eq!(idle_paints, 0, "window must settle idle after final frame");
}
