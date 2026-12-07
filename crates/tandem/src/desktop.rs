//! This computer's side of the plugins: clipboard, output volume, remote input
//! (pointer and keyboard), media players and battery. Implements
//! `tandem_core::Desktop`; each feature can be switched off in Settings.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tandem_core::{Battery, Desktop, InputEvent, MediaAction, MediaPlayer, Volume};

/// Feature switches, mirrored from Settings.
#[derive(Default)]
pub struct Flags {
    pub clipboard: AtomicBool,
    pub input: AtomicBool,
    pub media: AtomicBool,
}

impl Flags {
    pub fn set(&self, s: &crate::settings::Settings) {
        self.clipboard.store(s.sync_clipboard, Ordering::Relaxed);
        self.input.store(s.remote_input, Ordering::Relaxed);
        self.media.store(s.phone_controls_media, Ordering::Relaxed);
    }
}

pub struct MacDesktop {
    pub flags: Arc<Flags>,
    #[cfg(target_os = "macos")]
    pasteboard: std::sync::Mutex<(isize, Option<String>)>,
    #[cfg(target_os = "macos")]
    held: AtomicBool,
}

impl MacDesktop {
    pub fn new(flags: Arc<Flags>) -> Self {
        MacDesktop {
            flags,
            #[cfg(target_os = "macos")]
            pasteboard: std::sync::Mutex::new((-1, None)),
            #[cfg(target_os = "macos")]
            held: AtomicBool::new(false),
        }
    }
}

impl Desktop for MacDesktop {
    fn clipboard(&self) -> Option<String> {
        if !self.flags.clipboard.load(Ordering::Relaxed) {
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            let count = mac::pasteboard_change_count();
            let mut cache = self.pasteboard.lock().unwrap();
            if cache.0 != count {
                *cache = (count, mac::pasteboard_text());
            }
            cache.1.clone()
        }
        #[cfg(not(target_os = "macos"))]
        None
    }

    fn set_clipboard(&self, text: &str) {
        if self.flags.clipboard.load(Ordering::Relaxed) {
            set_clipboard_text(text);
        }
    }

    fn volume(&self) -> Option<Volume> {
        if !self.flags.media.load(Ordering::Relaxed) {
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            mac::volume()
        }
        #[cfg(not(target_os = "macos"))]
        None
    }

    fn set_volume(&self, level: i64) {
        #[cfg(target_os = "macos")]
        mac::osascript(&format!("set volume output volume {}", level.clamp(0, 100)));
        #[cfg(not(target_os = "macos"))]
        let _ = level;
    }

    fn set_muted(&self, muted: bool) {
        #[cfg(target_os = "macos")]
        mac::osascript(&format!("set volume output muted {muted}"));
        #[cfg(not(target_os = "macos"))]
        let _ = muted;
    }

    fn input(&self, event: &InputEvent) {
        if !self.flags.input.load(Ordering::Relaxed) {
            return;
        }
        #[cfg(target_os = "macos")]
        mac::input(event, &self.held);
        #[cfg(not(target_os = "macos"))]
        let _ = event;
    }

    fn media_players(&self) -> Vec<MediaPlayer> {
        if !self.flags.media.load(Ordering::Relaxed) {
            return Vec::new();
        }
        #[cfg(target_os = "macos")]
        {
            mac::media_players()
        }
        #[cfg(not(target_os = "macos"))]
        Vec::new()
    }

    fn media_control(&self, player: &str, action: MediaAction) {
        if !self.flags.media.load(Ordering::Relaxed) {
            return;
        }
        #[cfg(target_os = "macos")]
        mac::media_control(player, action);
        #[cfg(not(target_os = "macos"))]
        let _ = (player, action);
    }

    fn battery(&self) -> Option<Battery> {
        #[cfg(target_os = "macos")]
        {
            mac::battery()
        }
        #[cfg(not(target_os = "macos"))]
        None
    }
}

/// Put text on the clipboard.
pub fn set_clipboard_text(text: &str) {
    #[cfg(target_os = "macos")]
    mac::set_pasteboard_text(text);
    #[cfg(not(target_os = "macos"))]
    let _ = text;
}

/// Counter that changes whenever anything is copied; cheap to poll.
pub fn clipboard_change_count() -> isize {
    #[cfg(target_os = "macos")]
    {
        mac::pasteboard_change_count()
    }
    #[cfg(not(target_os = "macos"))]
    0
}

/// Read the clipboard's text.
pub fn clipboard_text() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        mac::pasteboard_text()
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// Whether macOS lets Tandem post input events (Privacy → Accessibility).
pub fn input_permitted() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::accessibility_trusted(false)
    }
    #[cfg(not(target_os = "macos"))]
    true
}

/// Ask macOS for the Accessibility permission (shows the system prompt).
pub fn request_input_permission() {
    #[cfg(target_os = "macos")]
    {
        mac::accessibility_trusted(true);
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};

    use core_graphics::display::CGDisplay;
    use core_graphics::event::{
        CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGKeyCode, CGMouseButton,
        EventField, ScrollEventUnit,
    };
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGPoint;
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
    use objc2_foundation::NSString;
    use tandem_core::{
        Battery, InputEvent, MediaAction, MediaPlayer, Modifiers, PointerButton, SpecialKey, Volume,
    };

    // ------------------------------------------------------------ clipboard

    pub fn pasteboard_change_count() -> isize {
        NSPasteboard::generalPasteboard().changeCount()
    }

    pub fn pasteboard_text() -> Option<String> {
        let pb = NSPasteboard::generalPasteboard();
        let s = pb.stringForType(unsafe { NSPasteboardTypeString })?;
        Some(s.to_string())
    }

    pub fn set_pasteboard_text(text: &str) {
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        pb.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
    }

    // ------------------------------------------------------------ AppleScript

    pub fn osascript(script: &str) -> Option<String> {
        let out = Command::new("osascript")
            .args(["-e", script])
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    // ------------------------------------------------------------ volume

    pub fn volume() -> Option<Volume> {
        // "output volume:50, input volume:75, alert volume:100, output muted:false"
        let s = osascript("get volume settings")?;
        let field = |k: &str| {
            s.split(", ")
                .find_map(|kv| kv.strip_prefix(k))
                .map(|v| v.trim().to_string())
        };
        let level = field("output volume:")?.parse().ok()?;
        let muted = field("output muted:").is_some_and(|v| v == "true");
        Some(Volume { level, muted })
    }

    // ------------------------------------------------------------ media

    /// Players Tandem knows how to drive, and whether each is installed.
    fn known_players() -> Vec<&'static str> {
        let home = std::env::var("HOME").unwrap_or_default();
        let mut v = vec!["Music"];
        if std::path::Path::new("/Applications/Spotify.app").exists()
            || std::path::Path::new(&format!("{home}/Applications/Spotify.app")).exists()
        {
            v.push("Spotify");
        }
        v
    }

    fn running(app: &str) -> bool {
        Command::new("pgrep")
            .args(["-xq", app])
            .status()
            .is_ok_and(|s| s.success())
    }

    pub fn media_players() -> Vec<MediaPlayer> {
        known_players()
            .into_iter()
            .filter(|p| running(p))
            .filter_map(player_state)
            .collect()
    }

    fn player_state(app: &str) -> Option<MediaPlayer> {
        // Spotify reports duration in ms, Music in seconds.
        let duration = if app == "Spotify" {
            "(duration of t) as integer"
        } else {
            "((duration of t) * 1000) as integer"
        };
        let script = format!(
            r#"tell application "{app}"
                set st to player state as string
                set v to sound volume
                if st is "stopped" then return st & tab & tab & tab & tab & "0" & tab & "0" & tab & v
                set t to current track
                return st & tab & (name of t) & tab & (artist of t) & tab & (album of t) & tab & (((player position) * 1000) as integer) & tab & {duration} & tab & v
            end tell"#
        );
        let out = osascript(&script)?;
        let f: Vec<&str> = out.split('\t').collect();
        if f.len() < 7 {
            return None;
        }
        let playing = f[0] == "playing";
        let has_track = f[0] != "stopped";
        Some(MediaPlayer {
            name: app.to_string(),
            title: f[1].into(),
            artist: f[2].into(),
            album: f[3].into(),
            playing,
            position_ms: f[4].parse().unwrap_or(0),
            length_ms: f[5].parse().unwrap_or(0),
            volume: f[6].parse().unwrap_or(100),
            can_play: true,
            can_pause: has_track,
            can_next: has_track,
            can_previous: has_track,
            can_seek: has_track,
            art_url: String::new(),
            art: None,
        })
    }

    pub fn media_control(player: &str, action: MediaAction) {
        if !known_players().contains(&player) {
            return;
        }
        let cmd = match action {
            MediaAction::Play => "play".to_string(),
            MediaAction::Pause => "pause".into(),
            MediaAction::PlayPause => "playpause".into(),
            MediaAction::Stop => {
                if player == "Spotify" {
                    "pause".into()
                } else {
                    "stop".into()
                }
            }
            MediaAction::Next => "next track".into(),
            MediaAction::Previous => "previous track".into(),
            MediaAction::SetVolume(v) => format!("set sound volume to {}", v.clamp(0, 100)),
            MediaAction::Seek(ms) => {
                format!("set player position to (player position + ({ms} / 1000))")
            }
            MediaAction::SetPosition(ms) => {
                format!("set player position to ({} / 1000)", ms.max(0))
            }
        };
        osascript(&format!("tell application \"{player}\" to {cmd}"));
    }

    // ------------------------------------------------------------ battery

    pub fn battery() -> Option<Battery> {
        // " -InternalBattery-0 (id=1234)	87%; discharging; 4:12 remaining present: true"
        let out = Command::new("pmset").args(["-g", "batt"]).output().ok()?;
        let s = String::from_utf8_lossy(&out.stdout);
        let line = s.lines().find(|l| l.contains("InternalBattery"))?;
        let pct = line
            .split('\t')
            .nth(1)?
            .split('%')
            .next()?
            .trim()
            .parse()
            .ok()?;
        let charging = !line.contains("discharging");
        Some(Battery {
            charge: pct,
            charging,
        })
    }

    // ------------------------------------------------------------ input

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXIsProcessTrustedWithOptions(
            options: core_foundation::dictionary::CFDictionaryRef,
        ) -> bool;
    }

    pub fn accessibility_trusted(prompt: bool) -> bool {
        use core_foundation::base::TCFType;
        use core_foundation::boolean::CFBoolean;
        use core_foundation::dictionary::CFDictionary;
        use core_foundation::string::CFString;
        if !prompt {
            return unsafe { AXIsProcessTrusted() };
        }
        let opts = CFDictionary::from_CFType_pairs(&[(
            CFString::new("AXTrustedCheckOptionPrompt"),
            CFBoolean::true_value(),
        )]);
        unsafe { AXIsProcessTrustedWithOptions(opts.as_concrete_TypeRef()) }
    }

    fn source() -> Option<CGEventSource> {
        CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()
    }

    fn cursor() -> Option<CGPoint> {
        Some(CGEvent::new(source()?).ok()?.location())
    }

    /// Keep the pointer on some display.
    fn clamp(p: CGPoint) -> CGPoint {
        let displays = CGDisplay::active_displays().unwrap_or_default();
        let inside = displays.iter().any(|&d| {
            let b = CGDisplay::new(d).bounds();
            p.x >= b.origin.x
                && p.x < b.origin.x + b.size.width
                && p.y >= b.origin.y
                && p.y < b.origin.y + b.size.height
        });
        if inside || displays.is_empty() {
            return p;
        }
        // Clamp to the display whose bounds are nearest.
        let mut best = p;
        let mut best_d = f64::MAX;
        for &d in &displays {
            let b = CGDisplay::new(d).bounds();
            let x = p.x.clamp(b.origin.x, b.origin.x + b.size.width - 1.0);
            let y = p.y.clamp(b.origin.y, b.origin.y + b.size.height - 1.0);
            let dist = (x - p.x).powi(2) + (y - p.y).powi(2);
            if dist < best_d {
                best_d = dist;
                best = CGPoint::new(x, y);
            }
        }
        best
    }

    fn mouse(
        kind: CGEventType,
        at: CGPoint,
        button: CGMouseButton,
        clicks: i64,
        number: Option<i64>,
    ) {
        let Some(src) = source() else { return };
        if let Ok(e) = CGEvent::new_mouse_event(src, kind, at, button) {
            e.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, clicks);
            if let Some(n) = number {
                e.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, n);
            }
            e.post(CGEventTapLocation::HID);
        }
    }

    fn button_parts(b: PointerButton) -> (CGEventType, CGEventType, CGMouseButton, Option<i64>) {
        match b {
            PointerButton::Left => (
                CGEventType::LeftMouseDown,
                CGEventType::LeftMouseUp,
                CGMouseButton::Left,
                None,
            ),
            PointerButton::Right => (
                CGEventType::RightMouseDown,
                CGEventType::RightMouseUp,
                CGMouseButton::Right,
                None,
            ),
            PointerButton::Middle => (
                CGEventType::OtherMouseDown,
                CGEventType::OtherMouseUp,
                CGMouseButton::Center,
                Some(2),
            ),
            PointerButton::Back => (
                CGEventType::OtherMouseDown,
                CGEventType::OtherMouseUp,
                CGMouseButton::Center,
                Some(3),
            ),
            PointerButton::Forward => (
                CGEventType::OtherMouseDown,
                CGEventType::OtherMouseUp,
                CGMouseButton::Center,
                Some(4),
            ),
        }
    }

    fn flags(m: Modifiers) -> CGEventFlags {
        let mut f = CGEventFlags::CGEventFlagNull;
        if m.ctrl {
            f |= CGEventFlags::CGEventFlagControl;
        }
        if m.alt {
            f |= CGEventFlags::CGEventFlagAlternate;
        }
        if m.shift {
            f |= CGEventFlags::CGEventFlagShift;
        }
        if m.meta {
            f |= CGEventFlags::CGEventFlagCommand;
        }
        f
    }

    fn key(code: CGKeyCode, text: Option<&str>, f: CGEventFlags) {
        for down in [true, false] {
            let Some(src) = source() else { return };
            if let Ok(e) = CGEvent::new_keyboard_event(src, code, down) {
                if let Some(t) = text {
                    e.set_string(t);
                }
                e.set_flags(f);
                e.post(CGEventTapLocation::HID);
            }
        }
    }

    fn special_code(k: SpecialKey) -> CGKeyCode {
        match k {
            SpecialKey::Backspace => 0x33,
            SpecialKey::Tab => 0x30,
            SpecialKey::Return => 0x24,
            SpecialKey::Left => 0x7B,
            SpecialKey::Right => 0x7C,
            SpecialKey::Down => 0x7D,
            SpecialKey::Up => 0x7E,
            SpecialKey::PageUp => 0x74,
            SpecialKey::PageDown => 0x79,
            SpecialKey::Home => 0x73,
            SpecialKey::End => 0x77,
            SpecialKey::Delete => 0x75,
            SpecialKey::Escape => 0x35,
            SpecialKey::F(n) => [
                0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F,
            ]
            .get(n.saturating_sub(1) as usize)
            .copied()
            .unwrap_or(0x7A),
        }
    }

    /// ANSI (US) key codes, for shortcuts such as Ctrl+C where the key must be real.
    fn ansi_code(c: char) -> Option<CGKeyCode> {
        const LETTERS: [CGKeyCode; 26] = [
            0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D,
            0x1F, 0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06,
        ];
        const DIGITS: [CGKeyCode; 10] =
            [0x1D, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19];
        let c = c.to_ascii_lowercase();
        Some(match c {
            'a'..='z' => LETTERS[(c as u8 - b'a') as usize],
            '0'..='9' => DIGITS[(c as u8 - b'0') as usize],
            ' ' => 0x31,
            '-' => 0x1B,
            '=' => 0x18,
            '[' => 0x21,
            ']' => 0x1E,
            '\\' => 0x2A,
            ';' => 0x29,
            '\'' => 0x27,
            ',' => 0x2B,
            '.' => 0x2F,
            '/' => 0x2C,
            '`' => 0x32,
            _ => return None,
        })
    }

    pub fn input(ev: &InputEvent, held: &AtomicBool) {
        match ev {
            InputEvent::Move { dx, dy } => {
                let Some(at) = cursor() else { return };
                let to = clamp(CGPoint::new(at.x + dx, at.y + dy));
                let kind = if held.load(Ordering::Relaxed) {
                    CGEventType::LeftMouseDragged
                } else {
                    CGEventType::MouseMoved
                };
                mouse(kind, to, CGMouseButton::Left, 0, None);
            }
            InputEvent::Scroll { dx, dy } => {
                let Some(src) = source() else { return };
                if let Ok(e) = CGEvent::new_scroll_event(
                    src,
                    ScrollEventUnit::PIXEL,
                    2,
                    *dy as i32,
                    *dx as i32,
                    0,
                ) {
                    e.post(CGEventTapLocation::HID);
                }
            }
            InputEvent::Click(b) => {
                let Some(at) = cursor() else { return };
                let (down, up, button, n) = button_parts(*b);
                mouse(down, at, button, 1, n);
                mouse(up, at, button, 1, n);
            }
            InputEvent::DoubleClick => {
                let Some(at) = cursor() else { return };
                for clicks in [1, 2] {
                    mouse(
                        CGEventType::LeftMouseDown,
                        at,
                        CGMouseButton::Left,
                        clicks,
                        None,
                    );
                    mouse(
                        CGEventType::LeftMouseUp,
                        at,
                        CGMouseButton::Left,
                        clicks,
                        None,
                    );
                }
            }
            InputEvent::Press(b) => {
                let Some(at) = cursor() else { return };
                let (down, _, button, n) = button_parts(*b);
                if *b == PointerButton::Left {
                    held.store(true, Ordering::Relaxed);
                }
                mouse(down, at, button, 1, n);
            }
            InputEvent::Release(b) => {
                let Some(at) = cursor() else { return };
                let (_, up, button, n) = button_parts(*b);
                if *b == PointerButton::Left {
                    held.store(false, Ordering::Relaxed);
                }
                mouse(up, at, button, 1, n);
            }
            InputEvent::Key { key: k, mods } => key(special_code(*k), None, flags(*mods)),
            InputEvent::Text { text, mods } => {
                let shortcut = mods.ctrl || mods.alt || mods.meta;
                for c in text.chars() {
                    match (shortcut, ansi_code(c)) {
                        (true, Some(code)) => key(code, None, flags(*mods)),
                        _ => {
                            let mut buf = [0u8; 4];
                            key(
                                0,
                                Some(c.encode_utf8(&mut buf)),
                                CGEventFlags::CGEventFlagNull,
                            );
                        }
                    }
                }
            }
        }
    }
}
