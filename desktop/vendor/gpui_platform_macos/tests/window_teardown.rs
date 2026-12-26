#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use std::cell::{Cell, RefCell};
    use std::ptr;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use gpui::{
        A11yCallbacks, AnyWindowHandle, Bounds, DispatchEventResult, Empty, Platform,
        PlatformWindow, Scene, TitlebarOptions, WindowBackgroundAppearance, WindowHandle, WindowId,
        WindowKind, WindowParams, point, px, size,
    };
    use gpui_platform_macos::MacPlatform;
    use objc2::{
        MainThreadMarker, class, msg_send,
        rc::{Retained, Weak as ObjcWeak, autoreleasepool},
        runtime::{AnyObject, Bool},
    };
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSEventModifierFlags, NSEventType,
    };
    use objc2_foundation::{
        NSDate, NSDefaultRunLoopMode, NSInteger, NSPoint, NSRunLoop, NSString, NSUInteger,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let marker = MainThreadMarker::new().expect("harness=false runs on macOS main thread");
    let app = NSApplication::sharedApplication(marker);
    // Keep the process hidden with no Dock icon and never order any window front.
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);

    let platform = MacPlatform::new(false);

    let drain_foreground = || {
        let done = Rc::new(Cell::new(false));
        let done_task = done.clone();
        platform
            .foreground_executor()
            .spawn(async move {
                done_task.set(true);
            })
            .detach();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done.get() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for foreground window teardown"
            );
            let until = NSDate::dateWithTimeIntervalSinceNow(0.01);
            unsafe {
                let _ = NSRunLoop::mainRunLoop().runMode_beforeDate(NSDefaultRunLoopMode, &until);
            }
        }
    };

    let retain_count = |weak: &ObjcWeak<AnyObject>| -> Option<NSUInteger> {
        autoreleasepool(|_| {
            weak.load().map(|obj| {
                let rc: NSUInteger = unsafe { msg_send![&*obj, retainCount] };
                rc.saturating_sub(1)
            })
        })
    };

    let tracked_objects = |window: &dyn PlatformWindow| -> (
        ObjcWeak<AnyObject>,
        ObjcWeak<AnyObject>,
        ObjcWeak<AnyObject>,
        *mut AnyObject,
        NSInteger,
    ) {
        autoreleasepool(|_| {
            let raw = HasWindowHandle::window_handle(window)
                .expect("window handle")
                .as_raw();
            let RawWindowHandle::AppKit(h) = raw else {
                panic!("expected AppKit handle");
            };
            let view_ptr = h.ns_view.as_ptr().cast::<AnyObject>();
            unsafe {
                let win_ptr: *mut AnyObject = msg_send![view_ptr, window];
                let layer_ptr: *mut AnyObject = msg_send![view_ptr, layer];
                assert!(!view_ptr.is_null(), "GPUIView is null");
                assert!(!win_ptr.is_null(), "GPUIWindow is null");
                assert!(!layer_ptr.is_null(), "CAMetalLayer is null");
                let win_num: NSInteger = msg_send![win_ptr, windowNumber];
                let win_cls = (&*win_ptr).class().name().to_str().unwrap_or("?");
                let view_cls = (&*view_ptr).class().name().to_str().unwrap_or("?");
                let layer_cls = (&*layer_ptr).class().name().to_str().unwrap_or("?");
                assert!(
                    win_cls == "GPUIWindow" || win_cls == "GPUIPanel",
                    "unexpected window class {win_cls}"
                );
                assert_eq!(view_cls, "GPUIView");
                assert_eq!(layer_cls, "CAMetalLayer");
                (
                    ObjcWeak::new(&*win_ptr),
                    ObjcWeak::new(&*view_ptr),
                    ObjcWeak::new(&*layer_ptr),
                    view_ptr,
                    win_num,
                )
            }
        })
    };

    let assert_released = |case: &str,
                           win: &ObjcWeak<AnyObject>,
                           view: &ObjcWeak<AnyObject>,
                           layer: &ObjcWeak<AnyObject>| {
        assert_eq!(
            (retain_count(win), retain_count(view), retain_count(layer)),
            (None, None, None),
            "{case}: closed window retained GPUIWindow/GPUIView/CAMetalLayer"
        );
    };

    let make_params = |kind: WindowKind, titlebar: Option<TitlebarOptions>| WindowParams {
        bounds: Bounds::new(point(px(0.), px(0.)), size(px(320.), px(240.))),
        titlebar,
        kind,
        is_movable: true,
        app_owns_titlebar_drag: false,
        is_resizable: true,
        is_minimizable: true,
        focus: false,
        show: false,
        icon: None,
        display_id: None,
        app_id: None,
        window_min_size: None,
        tabbing_identifier: None,
        use_display_p3: false,
    };

    let mut next_id = 1u64;
    let mut alloc_handle = || -> AnyWindowHandle {
        let id = next_id;
        next_id += 1;
        WindowHandle::<Empty>::new(WindowId::from(id)).into()
    };

    // 1. Unpooled drop after pooled draw: MacWindow::drop runs setDelegate:nil
    //    and spawns `[window close]; [window autorelease];` on the foreground
    //    executor without an AppKit event pool. Without autoreleasepool around
    //    both sides of MacWindow::drop, all three objects remain alive.
    {
        let window = platform
            .open_window(alloc_handle(), make_params(WindowKind::Normal, None))
            .expect("open hidden MacWindow");
        let (w_win, w_view, w_layer, _, _) = tracked_objects(window.as_ref());
        autoreleasepool(|_| window.draw(&Scene::default()));
        drop(window);
        drain_foreground();
        assert_released("unpooled_drop_after_pooled_draw", &w_win, &w_view, &w_layer);
    }

    // 2. Unpooled a11y_init, draw, and drop: MacWindow::draw acquires Metal
    //    drawables/command buffers that retain CAMetalLayer, and a11y_init
    //    queries NSWindow.contentView. Neither may leak into the caller's pool.
    {
        let window = platform
            .open_window(alloc_handle(), make_params(WindowKind::Normal, None))
            .expect("open hidden MacWindow");
        let (w_win, w_view, w_layer, _, _) = tracked_objects(window.as_ref());
        let layer_before_draw = retain_count(&w_layer).expect("layer alive before draw");
        window.a11y_init(A11yCallbacks {
            activation: Box::new(|| None),
            action: Box::new(|_| {}),
            deactivation: Box::new(|| {}),
        });
        window.draw(&Scene::default());
        assert_eq!(
            retain_count(&w_layer),
            Some(layer_before_draw),
            "unpooled MacWindow::draw leaked autoreleased retains on CAMetalLayer"
        );
        drop(window);
        drain_foreground();
        assert_released("unpooled_a11y_draw_and_drop", &w_win, &w_view, &w_layer);
    }

    // 3. Full window lifecycle variants: titlebar, activated AccessKit tree,
    //    CADisplayLink, blurred visual effect view, and GPUIPanel.
    {
        let mut window = platform
            .open_window(
                alloc_handle(),
                make_params(
                    WindowKind::Normal,
                    Some(TitlebarOptions {
                        title: Some("hidden".into()),
                        appears_transparent: true,
                        traffic_light_position: Some(point(px(9.), px(9.))),
                    }),
                ),
            )
            .expect("open hidden titled MacWindow");
        window.set_title("updated");
        window.set_document_path(Some(std::path::Path::new("hidden.pdf")));
        let root_id = accesskit::NodeId(1);
        window.a11y_init(A11yCallbacks {
            activation: Box::new(move || {
                let mut root = accesskit::Node::new(accesskit::Role::Window);
                root.set_label("hidden");
                Some(accesskit::TreeUpdate {
                    nodes: vec![(root_id, root)],
                    tree: Some(accesskit::Tree::new(root_id)),
                    tree_id: accesskit::TreeId::ROOT,
                    focus: root_id,
                })
            }),
            action: Box::new(|_| {}),
            deactivation: Box::new(|| {}),
        });
        window.set_background_appearance(WindowBackgroundAppearance::Blurred);
        if let Some(waker) = window.frame_waker() {
            waker();
        }
        window.schedule_frame();
        window.draw(&Scene::default());
        let (w_win, w_view, w_layer, view_ptr, _) = tracked_objects(window.as_ref());
        let w_content = autoreleasepool(|_| unsafe {
            let win_ptr: *mut AnyObject = msg_send![view_ptr, window];
            let content_ptr: *mut AnyObject = msg_send![win_ptr, contentView];
            let children: *mut AnyObject = msg_send![content_ptr, accessibilityChildren];
            assert!(
                !children.is_null(),
                "accessibilityChildren should activate tree"
            );
            ObjcWeak::new(&*content_ptr)
        });
        window.a11y_tree_update(accesskit::TreeUpdate {
            nodes: vec![(root_id, accesskit::Node::new(accesskit::Role::Window))],
            tree: None,
            tree_id: accesskit::TreeId::ROOT,
            focus: root_id,
        });
        drop(window);
        drain_foreground();
        assert_released("full_titlebar_a11y_link_blurred", &w_win, &w_view, &w_layer);
        assert_eq!(
            retain_count(&w_content),
            None,
            "activated AccessKit contentView stayed alive after close"
        );
    }

    // 4. GPUIPanel (WindowKind::PopUp) + LeftMouseDown without LeftMouseUp.
    {
        let window = platform
            .open_window(alloc_handle(), make_params(WindowKind::PopUp, None))
            .expect("open hidden GPUIPanel");
        let (w_win, w_view, w_layer, view_ptr, win_num) = tracked_objects(window.as_ref());
        autoreleasepool(|_| {
            let ev: Option<Retained<AnyObject>> = unsafe {
                msg_send![
                    class!(NSEvent),
                    mouseEventWithType: NSEventType::LeftMouseDown,
                    location: NSPoint::new(10.0, 10.0),
                    modifierFlags: NSEventModifierFlags::empty(),
                    timestamp: 0.0f64,
                    windowNumber: win_num,
                    context: ptr::null_mut::<AnyObject>(),
                    eventNumber: 1isize,
                    clickCount: 1isize,
                    pressure: 1.0f32
                ]
            };
            let ev = ev.expect("synthetic mouseDown NSEvent");
            unsafe {
                let _: () = msg_send![view_ptr, mouseDown: &*ev];
            }
        });
        drop(window);
        drain_foreground();
        assert_released("popup_and_left_mouse_down", &w_win, &w_view, &w_layer);
    }

    // 5. Re-entrant close inside keyDown: (Cmd+W) and displayLayer:, and native [window close].
    {
        let cb_sentinel = Rc::new(());
        let w_cb = Rc::downgrade(&cb_sentinel);
        let window = Rc::new(RefCell::new(Some(
            platform
                .open_window(alloc_handle(), make_params(WindowKind::Normal, None))
                .expect("open hidden MacWindow"),
        )));
        let (w_win, w_view, w_layer, view_ptr, win_num) =
            tracked_objects(window.borrow().as_ref().unwrap().as_ref());
        let win_cell = window.clone();
        let s = cb_sentinel.clone();
        window
            .borrow()
            .as_ref()
            .unwrap()
            .on_input(Box::new(move |_| {
                let _ = &s;
                let _ = win_cell.borrow_mut().take();
                DispatchEventResult {
                    propagate: false,
                    default_prevented: true,
                }
            }));
        drop(cb_sentinel);
        autoreleasepool(|_| {
            let chars = NSString::from_str("w");
            let ev: Option<Retained<AnyObject>> = unsafe {
                msg_send![
                    class!(NSEvent),
                    keyEventWithType: NSEventType::KeyDown,
                    location: NSPoint::new(0.0, 0.0),
                    modifierFlags: NSEventModifierFlags::Command,
                    timestamp: 0.0f64,
                    windowNumber: win_num,
                    context: ptr::null_mut::<AnyObject>(),
                    characters: &*chars,
                    charactersIgnoringModifiers: &*chars,
                    isARepeat: Bool::NO,
                    keyCode: 13u16
                ]
            };
            let ev = ev.expect("synthetic keyDown NSEvent");
            unsafe {
                let _: () = msg_send![view_ptr, keyDown: &*ev];
            }
        });
        assert!(window.borrow().is_none(), "keyDown should drop window");
        drain_foreground();
        assert_released("reentrant_key_down_close", &w_win, &w_view, &w_layer);
        assert_eq!(w_cb.strong_count(), 0, "input callback stayed alive");
    }

    {
        let cb_sentinel = Rc::new(());
        let w_cb = Rc::downgrade(&cb_sentinel);
        let window = Rc::new(RefCell::new(Some(
            platform
                .open_window(alloc_handle(), make_params(WindowKind::Normal, None))
                .expect("open hidden MacWindow"),
        )));
        let (w_win, w_view, w_layer, view_ptr, _) =
            tracked_objects(window.borrow().as_ref().unwrap().as_ref());
        let win_cell = window.clone();
        let s = cb_sentinel.clone();
        window
            .borrow()
            .as_ref()
            .unwrap()
            .on_request_frame(Box::new(move |_| {
                let _ = &s;
                let _ = win_cell.borrow_mut().take();
            }));
        drop(cb_sentinel);
        autoreleasepool(|_| unsafe {
            let layer_ptr: *mut AnyObject = msg_send![view_ptr, layer];
            let _: () = msg_send![view_ptr, displayLayer: layer_ptr];
        });
        assert!(window.borrow().is_none(), "displayLayer should drop window");
        drain_foreground();
        assert_released("reentrant_display_layer_close", &w_win, &w_view, &w_layer);
        assert_eq!(w_cb.strong_count(), 0, "frame callback stayed alive");
    }

    {
        let window = Rc::new(RefCell::new(Some(
            platform
                .open_window(alloc_handle(), make_params(WindowKind::Normal, None))
                .expect("open hidden MacWindow"),
        )));
        let (w_win, w_view, w_layer, view_ptr, _) =
            tracked_objects(window.borrow().as_ref().unwrap().as_ref());
        let win_cell = window.clone();
        window
            .borrow()
            .as_ref()
            .unwrap()
            .on_close(Box::new(move || {
                let _ = win_cell.borrow_mut().take();
            }));
        autoreleasepool(|_| unsafe {
            let win_ptr: *mut AnyObject = msg_send![view_ptr, window];
            let _: () = msg_send![win_ptr, close];
        });
        assert!(window.borrow().is_none(), "on_close should drop window");
        drain_foreground();
        assert_released("native_close_selector", &w_win, &w_view, &w_layer);
    }
}
