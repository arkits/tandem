//! OS integration behind a small facade. The POC uses `osascript` for banners;
//! the bundled app will use UNUserNotificationCenter (inline reply) via objc2.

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
