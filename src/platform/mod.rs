//! OS integration: tray icon, global hotkeys and macOS specifics.

pub mod hotkey;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod tray;

/// Called once the event loop is running (required on macOS before creating the tray).
pub fn init_platform() {
    #[cfg(target_os = "macos")]
    macos::set_accessory_policy();
}

/// Bring the application to the foreground so a newly created window gets key focus.
/// Needed on macOS because accessory (menu bar) apps are never auto-activated.
pub fn activate_app() {
    #[cfg(target_os = "macos")]
    macos::activate_app();
}

/// Make a capture overlay window float above everything (menu bar, Dock, fullscreen apps).
pub fn raise_overlay(window: &winit::window::Window) {
    #[cfg(target_os = "macos")]
    macos::raise_overlay_window(window);
    #[cfg(not(target_os = "macos"))]
    let _ = window;
}

/// Ensure we are allowed to capture the screen. Returns `false` if permission is missing
/// (the OS prompt has been shown in that case).
pub fn ensure_capture_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::ensure_screen_capture_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}
