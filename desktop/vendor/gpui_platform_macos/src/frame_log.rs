//! The parts of the viewer's scroll log (`evb_pointer::frames`) that only this platform knows: when
//! a drawable came and when the display showed it.

use block2::RcBlock;
use evb_pointer::frames;
use gpui_platform_apple::display_link::CADisplayLink;
use objc2::{
    class, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, ClassBuilder, Sel},
    sel,
};
use std::{ptr::NonNull, sync::OnceLock};

/// The refresh `link` last fired for.
pub(crate) fn tick(link: Option<&Retained<CADisplayLink>>) -> Option<frames::Tick> {
    let link = &**link?;
    // SAFETY: Both are plain properties of a live link that return a `CFTimeInterval`.
    unsafe {
        Some(frames::Tick {
            at: msg_send![link, timestamp],
            target: msg_send![link, targetTimestamp],
        })
    }
}

/// Reports the drawables of `layer`, a `CAMetalLayer`, to a log that is on. The renderer that
/// takes and presents them is not vendored, so the layer itself tells.
///
/// # Safety
///
/// `layer` must be null or a live object that nothing else is using yet.
pub unsafe fn watch(layer: *mut AnyObject) {
    static WATCHED: OnceLock<&'static AnyClass> = OnceLock::new();

    // SAFETY: The caller guarantees a live object.
    let Some(layer) = (unsafe { layer.as_ref() }) else {
        return;
    };
    if !frames::on() || layer.class() != class!(CAMetalLayer) {
        return;
    }
    let watched = WATCHED.get_or_init(|| {
        let mut class = ClassBuilder::new(c"EVBWatchedMetalLayer", class!(CAMetalLayer))
            .expect("the class is registered once");
        // SAFETY: The signature is the overridden method's.
        unsafe {
            class.add_method(
                sel!(nextDrawable),
                next_drawable as extern "C" fn(_, Sel) -> *mut AnyObject,
            );
        }
        class.register()
    });
    // SAFETY: The subclass adds no storage to the class the object has.
    unsafe { AnyObject::set_class(layer, watched) };
}

extern "C" fn next_drawable(this: &AnyObject, _: Sel) -> *mut AnyObject {
    let started = frames::now();
    // SAFETY: Same signature. The autoreleased drawable goes on to the caller as it came.
    let drawable: *mut AnyObject =
        unsafe { msg_send![super(this, class!(CAMetalLayer)), nextDrawable] };
    let waited = frames::now() - started;
    if !drawable.is_null()
        && let Some(id) = frames::drawable(waited)
    {
        let handler = RcBlock::new(move |drawable: NonNull<AnyObject>| {
            // SAFETY: Metal passes the presented drawable. Its time is zero if it was dropped.
            let at: f64 = unsafe { msg_send![drawable.as_ref(), presentedTime] };
            frames::shown(id, (at > 0.).then_some(at));
        });
        // SAFETY: Metal copies the block, whose one capture is an integer, and calls it once.
        unsafe {
            let _: () = msg_send![drawable, addPresentedHandler: &*handler];
        }
    }
    drawable
}
