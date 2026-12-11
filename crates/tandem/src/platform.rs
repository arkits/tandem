//! OS integration behind a small facade.
//!
//! Banners: when running as an app bundle (see `scripts/run-macos.sh`) Tandem
//! posts real UNUserNotificationCenter notifications, grouped per conversation,
//! with inline Reply. Clicks and replies come back through [`drain_responses`].
//! Unbundled (`cargo run`) falls back to `osascript`, which macOS attributes to
//! Script Editor.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// What a banner refers to, so a click or reply can be routed back.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// An SMS thread.
    Thread { device: String, thread: i64 },
    /// A mirrored phone notification; `reply_id` when it supports replies.
    PhoneNotification {
        device: String,
        reply_id: Option<String>,
    },
    /// A received file: clicking reveals it in Finder.
    File(PathBuf),
    /// "Your phone is ringing this Mac": clicking stops the sound.
    StopRinging,
    /// Anything else (pairing, ping).
    App,
}

#[derive(Debug, Clone)]
pub enum Response {
    Open(Target),
    Reply(Target, String),
}

static RESPONSES: Mutex<Vec<Response>> = Mutex::new(Vec::new());

pub fn drain_responses() -> Vec<Response> {
    std::mem::take(&mut *RESPONSES.lock().unwrap())
}

fn push_response(r: Response) {
    RESPONSES.lock().unwrap().push(r);
}

fn encode(t: &Target) -> String {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    match t {
        Target::Thread { device, thread } => format!("sms|{nonce}|{device}|{thread}"),
        Target::PhoneNotification { device, reply_id } => {
            format!("app|{nonce}|{device}|{}", reply_id.as_deref().unwrap_or(""))
        }
        Target::File(p) => format!("fil|{nonce}|{}", p.display()),
        Target::StopRinging => format!("rng|{nonce}"),
        Target::App => format!("gen|{nonce}"),
    }
}

fn decode(id: &str) -> Target {
    if let Some(rest) = id.strip_prefix("fil|") {
        if let Some((_, path)) = rest.split_once('|') {
            return Target::File(PathBuf::from(path));
        }
    }
    if id.starts_with("rng|") {
        return Target::StopRinging;
    }
    let parts: Vec<&str> = id.splitn(4, '|').collect();
    match parts.as_slice() {
        ["sms", _, device, thread] => match thread.parse() {
            Ok(thread) => Target::Thread {
                device: device.to_string(),
                thread,
            },
            Err(_) => Target::App,
        },
        ["app", _, device, reply] => Target::PhoneNotification {
            device: device.to_string(),
            reply_id: (!reply.is_empty()).then(|| reply.to_string()),
        },
        _ => Target::App,
    }
}

/// Post a banner. `group` collects banners into one stack (e.g. one per conversation).
pub fn notify(target: Target, title: &str, subtitle: &str, body: &str, group: &str) {
    #[cfg(target_os = "macos")]
    {
        if mac::is_bundled() {
            mac::post(&target, title, subtitle, body, group);
            return;
        }
        fn esc(s: &str) -> String {
            s.replace('\\', "\\\\").replace('"', "\\\"")
        }
        let script = format!(
            "display notification \"{}\" with title \"{}\" subtitle \"{}\"",
            esc(body),
            esc(title),
            esc(subtitle)
        );
        let _ = std::process::Command::new("osascript")
            .args(["-e", &script])
            .spawn();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (target, title, subtitle, body, group);
    }
}

/// Ask for notification permission and register the reply action. Call once at launch.
pub fn init_notifications() {
    #[cfg(target_os = "macos")]
    if mac::is_bundled() {
        mac::init();
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::sync::OnceLock;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
    use objc2::{define_class, msg_send, AllocAnyThread};
    use objc2_foundation::{NSArray, NSBundle, NSError, NSSet, NSString};
    use objc2_user_notifications::*;

    use super::{decode, encode, push_response, Response, Target};

    const CATEGORY_REPLY: &str = "tandem.reply";
    const CATEGORY_PLAIN: &str = "tandem.plain";
    const ACTION_REPLY: &str = "tandem.reply.action";

    pub fn is_bundled() -> bool {
        static BUNDLED: OnceLock<bool> = OnceLock::new();
        *BUNDLED.get_or_init(|| NSBundle::mainBundle().bundleIdentifier().is_some())
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "TandemNotificationDelegate"]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl UNUserNotificationCenterDelegate for Delegate {
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &UNUserNotificationCenter,
                _notification: &UNNotification,
                handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                // Show banners even while Tandem is frontmost; the app already
                // suppresses them for the conversation on screen.
                handler.call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List
                    | UNNotificationPresentationOptions::Sound,));
            }

            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(
                &self,
                _center: &UNUserNotificationCenter,
                response: &UNNotificationResponse,
                handler: &block2::DynBlock<dyn Fn()>,
            ) {
                let id = response.notification().request().identifier().to_string();
                let target = decode(&id);
                let action = response.actionIdentifier().to_string();
                if action == ACTION_REPLY {
                    let any: &AnyObject = response.as_ref();
                    if let Some(text) = any.downcast_ref::<UNTextInputNotificationResponse>() {
                        push_response(Response::Reply(target, text.userText().to_string()));
                    }
                } else if action == unsafe { UNNotificationDefaultActionIdentifier }.to_string() {
                    push_response(Response::Open(target));
                }
                handler.call(());
            }
        }
    );

    impl Delegate {
        fn new() -> Retained<Self> {
            unsafe { msg_send![Self::alloc(), init] }
        }
    }

    // The center holds its delegate weakly.
    static DELEGATE: OnceLock<usize> = OnceLock::new();

    pub fn init() {
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let delegate = Delegate::new();
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        DELEGATE.get_or_init(|| Retained::into_raw(delegate) as usize);

        let reply = UNTextInputNotificationAction::actionWithIdentifier_title_options_textInputButtonTitle_textInputPlaceholder(
            &NSString::from_str(ACTION_REPLY),
            &NSString::from_str("Reply"),
            UNNotificationActionOptions::empty(),
            &NSString::from_str("Send"),
            &NSString::from_str("Message"),
        );
        let reply_action: Retained<UNNotificationAction> = Retained::into_super(reply);
        let with_reply =
            UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
                &NSString::from_str(CATEGORY_REPLY),
                &NSArray::from_retained_slice(&[reply_action]),
                &NSArray::new(),
                UNNotificationCategoryOptions::empty(),
            );
        let plain =
            UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
                &NSString::from_str(CATEGORY_PLAIN),
                &NSArray::new(),
                &NSArray::new(),
                UNNotificationCategoryOptions::empty(),
            );
        center.setNotificationCategories(&NSSet::from_retained_slice(&[with_reply, plain]));

        let done = RcBlock::new(|granted: Bool, _err: *mut NSError| {
            if !granted.as_bool() {
                tracing::warn!("notification permission not granted");
            }
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert
                | UNAuthorizationOptions::Sound
                | UNAuthorizationOptions::Badge,
            &done,
        );
    }

    pub fn post(target: &Target, title: &str, subtitle: &str, body: &str, group: &str) {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        if !subtitle.is_empty() {
            content.setSubtitle(&NSString::from_str(subtitle));
        }
        content.setBody(&NSString::from_str(body));
        content.setThreadIdentifier(&NSString::from_str(group));
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        let replyable = matches!(
            target,
            Target::Thread { .. }
                | Target::PhoneNotification {
                    reply_id: Some(_),
                    ..
                }
        );
        content.setCategoryIdentifier(&NSString::from_str(if replyable {
            CATEGORY_REPLY
        } else {
            CATEGORY_PLAIN
        }));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&encode(target)),
            &content,
            None,
        );
        let done = RcBlock::new(|err: *mut NSError| {
            if let Some(e) = unsafe { err.as_ref() } {
                tracing::warn!("posting notification: {}", e.localizedDescription());
            }
        });
        UNUserNotificationCenter::currentNotificationCenter()
            .addNotificationRequest_withCompletionHandler(&request, Some(&done));
    }
}

// ------------------------------------------------------------------ find my Mac

static RINGING: AtomicBool = AtomicBool::new(false);

/// Play an alert sound over and over (for about a minute) until [`stop_ringing`].
pub fn start_ringing() {
    if RINGING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let started = std::time::Instant::now();
        while RINGING.load(Ordering::SeqCst)
            && started.elapsed() < std::time::Duration::from_secs(60)
        {
            #[cfg(target_os = "macos")]
            let played = std::process::Command::new("afplay")
                .args(["-v", "2", "/System/Library/Sounds/Sosumi.aiff"])
                .status()
                .is_ok();
            #[cfg(not(target_os = "macos"))]
            let played = false;
            if !played {
                std::thread::sleep(std::time::Duration::from_millis(800));
            }
        }
        RINGING.store(false, Ordering::SeqCst);
    });
}

pub fn stop_ringing() {
    RINGING.store(false, Ordering::SeqCst);
}

pub fn is_ringing() -> bool {
    RINGING.load(Ordering::SeqCst)
}

// ------------------------------------------------------------------ phone files (SFTP)

fn find_tool(name: &str) -> Option<PathBuf> {
    ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"]
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| p.exists())
}

fn is_mounted(dir: &Path) -> bool {
    std::process::Command::new("mount")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&format!(" on {} ", dir.display())))
        .unwrap_or(false)
}

/// Open the phone's storage in Finder. Mounts it with sshfs (macFUSE) when
/// available, otherwise hands an sftp:// link to whatever app handles it
/// (Cyberduck, Transmit, ForkLift…). Blocking; run it off the UI thread.
pub fn open_phone_files(
    info: &tandem_core::SftpInfo,
    phone_name: &str,
    mount_root: &Path,
) -> Result<String, String> {
    let safe: String = phone_name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = if safe.trim().is_empty() {
        "Phone".to_string()
    } else {
        safe.trim().to_string()
    };
    if let Some(sshfs) = find_tool("sshfs") {
        let dir = mount_root.join(&safe);
        if !is_mounted(&dir) {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let mut child = std::process::Command::new(sshfs)
                .arg(format!("{}@{}:{}", info.user, info.ip, info.path))
                .arg(&dir)
                .args(["-p", &info.port.to_string()])
                .args([
                    "-o",
                    "password_stdin",
                    "-o",
                    "StrictHostKeyChecking=no",
                    "-o",
                    "UserKnownHostsFile=/dev/null",
                ])
                .args(["-o", "reconnect", "-o", &format!("volname={safe}")])
                .stdin(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write;
                let _ = writeln!(stdin, "{}", info.password);
            }
            let out = child.wait_with_output().map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "Couldn't mount the phone: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
        let _ = std::process::Command::new("open").arg(&dir).status();
        return Ok(format!("{safe} is open in Finder"));
    }
    let enc = |s: &str| -> String {
        s.bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect()
    };
    let url = format!(
        "sftp://{}:{}@{}:{}{}",
        enc(&info.user),
        enc(&info.password),
        info.ip,
        info.port,
        info.path
    );
    let opened = std::process::Command::new("open")
        .arg(&url)
        .status()
        .is_ok_and(|s| s.success());
    if opened {
        Ok("Opened your phone's files in your SFTP app".into())
    } else {
        Err(
            "To browse your phone, install macFUSE and sshfs, or an SFTP app such as Cyberduck."
                .into(),
        )
    }
}

/// Set the Dock icon from the bundled artwork. A packaged .app gets it from
/// Tandem.icns, but a bare binary (`cargo run`) has no bundle, so macOS would
/// show a generic executable icon.
pub fn set_app_icon() {
    #[cfg(target_os = "macos")]
    {
        use objc2::AllocAnyThread;
        use objc2_app_kit::{NSApplication, NSImage};
        use objc2_foundation::{MainThreadMarker, NSData};
        static ICON: &[u8] = include_bytes!("../../../packaging/macos/icon.png");
        if let Some(mtm) = MainThreadMarker::new() {
            let data = NSData::with_bytes(ICON);
            if let Some(img) = NSImage::initWithData(NSImage::alloc(), &data) {
                let app = NSApplication::sharedApplication(mtm);
                unsafe { app.setApplicationIconImage(Some(&img)) };
            }
        }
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
    if visible {
        set_app_icon();
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_roundtrip() {
        for t in [
            Target::Thread {
                device: "abc_123".into(),
                thread: 42,
            },
            Target::PhoneNotification {
                device: "d".into(),
                reply_id: Some("r|with|pipes".into()),
            },
            Target::PhoneNotification {
                device: "d".into(),
                reply_id: None,
            },
            Target::File("/Users/me/Downloads/a|b.jpg".into()),
            Target::StopRinging,
            Target::App,
        ] {
            assert_eq!(decode(&encode(&t)), t);
        }
    }
}
