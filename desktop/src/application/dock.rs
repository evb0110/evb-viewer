//! The Dock can keep a previous build's tile across upgrades and restarts.
//! Read this bundle's artwork directly, bypassing the system icon cache.
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage};
use objc2_foundation::{NSBundle, ns_string};

pub(super) fn refresh() {
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let Some(path) = NSBundle::mainBundle()
        .pathForResource_ofType(Some(ns_string!("icon")), Some(ns_string!("icns")))
    else {
        return; // An unbundled development binary has no application icon.
    };
    if let Some(icon) = NSImage::initWithContentsOfFile(NSImage::alloc(), &path)
        && icon.isValid()
    {
        // SAFETY: GPUI has launched AppKit on the main thread and the image is non-null.
        unsafe { NSApplication::sharedApplication(main).setApplicationIconImage(Some(&icon)) };
    }
}
