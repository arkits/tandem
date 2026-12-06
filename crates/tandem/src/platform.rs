//! OS integration behind a small facade.
//! Banners use `osascript` until the app is bundled (UNUserNotificationCenter
//! requires a bundle identifier).

pub fn notify(title: &str, subtitle: &str, body: &str) {
    #[cfg(target_os = "macos")]
    {
        fn esc(s: &str) -> String {
            s.replace('\\', "\\\\").replace('"', "\\\"")
        }
        let script = format!(
            "display notification \"{}\" with title \"{}\" subtitle \"{}\"",
            esc(body),
            esc(title),
            esc(subtitle)
        );
        let _ = std::process::Command::new("osascript").args(["-e", &script]).spawn();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (title, subtitle, body);
    }
}

/// Show or hide the Dock icon (regular vs accessory app).
pub fn set_dock_visible(visible: bool) {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
        use objc2_foundation::MainThreadMarker;
        if let Some(mtm) = MainThreadMarker::new() {
            let app = NSApplication::sharedApplication(mtm);
            let policy = if visible {
                NSApplicationActivationPolicy::Regular
            } else {
                NSApplicationActivationPolicy::Accessory
            };
            app.setActivationPolicy(policy);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = visible;
}

/// Backing scale factor of the main screen.
pub fn scale_factor() -> f64 {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::NSScreen;
        use objc2_foundation::MainThreadMarker;
        if let Some(mtm) = MainThreadMarker::new() {
            if let Some(screen) = NSScreen::mainScreen(mtm) {
                return screen.backingScaleFactor();
            }
        }
    }
    1.0
}
