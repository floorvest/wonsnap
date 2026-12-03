//! macOS-specific integration. This is the ONLY module allowed to contain `unsafe` code
//! (Objective-C / CoreGraphics interop); every block is documented with a `SAFETY:` note.

use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSScreenSaverWindowLevel, NSView,
    NSWindowCollectionBehavior,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

/// Run as a menu-bar–only app: no Dock icon, no app menu.
pub fn set_accessory_policy() {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::error!("set_accessory_policy must run on the main thread");
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    if !app.setActivationPolicy(NSApplicationActivationPolicy::Accessory) {
        tracing::warn!("failed to set NSApplicationActivationPolicyAccessory");
    }
}

/// Accessory apps don't get activated automatically when they open a window.
pub fn activate_app() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    #[allow(deprecated)] // `activate` is macOS 14+; this works on every supported version.
    app.activateIgnoringOtherApps(true);
}

/// Put the overlay above the menu bar & Dock and let it appear on every Space, including
/// over fullscreen apps.
pub fn raise_overlay_window(window: &winit::window::Window) {
    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    // SAFETY: winit guarantees `ns_view` points to a live `NSView` for as long as the
    // `Window` is alive, and we only borrow it for the duration of this call on the
    // main thread (winit windows are main-thread-only on macOS).
    let view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
    let Some(ns_window) = view.window() else {
        return;
    };
    ns_window.setLevel(NSScreenSaverWindowLevel);
    ns_window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
    ns_window.makeKeyAndOrderFront(None);
    activate_app();
}

/// Checks the Screen Recording (TCC) permission. If missing, triggers the system prompt
/// and returns `false`; captures would otherwise silently contain only the wallpaper.
pub fn ensure_screen_capture_permission() -> bool {
    // SAFETY: plain C function from CoreGraphics (macOS 10.15+) with no arguments and no
    // preconditions; it only queries TCC state.
    if unsafe { CGPreflightScreenCaptureAccess() } {
        return true;
    }
    tracing::warn!("Screen Recording permission missing; requesting it");
    // SAFETY: as above; this may show a system dialog and returns immediately.
    unsafe { CGRequestScreenCaptureAccess() }
}
