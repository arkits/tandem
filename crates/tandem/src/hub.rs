//! App-wide event hub. Owns the core event stream so windows can come and go
//! (menu bar app), and handles things that must happen with no window open:
//! banners and the menu bar extra.

use gpui_kit::*;
use tandem_core::{CallState, Event, Shared, TransferState};

use crate::platform::{self, Response, Target};
use crate::settings::{CoreHandle, Settings};

pub struct Hub;

impl EventEmitter<Event> for Hub {}

#[derive(Clone)]
pub struct HubHandle(pub Entity<Hub>);
impl Global for HubHandle {}

/// The (device, thread) the main window is showing, if it is frontmost.
#[derive(Default, Clone)]
pub struct Viewing(pub Option<(String, i64)>);
impl Global for Viewing {}

pub fn start(events: async_channel::Receiver<Event>, cx: &mut App) {
    let hub = cx.new(|_| Hub);
    cx.set_global(HubHandle(hub.clone()));
    cx.set_global(Viewing::default());
    cx.spawn(async move |cx| {
        while let Ok(e) = events.recv().await {
            cx.update(|cx| {
                side_effects(&e, cx);
                hub.update(cx, |_, cx| cx.emit(e));
                crate::tray::refresh(cx);
            });
        }
    })
    .detach();
    // Banner clicks/replies arrive on the notification delegate; route them here.
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(100))
            .await;
        cx.update(handle_responses);
    })
    .detach();
}

fn side_effects(e: &Event, cx: &mut App) {
    let settings = cx.global::<Settings>().clone();
    let core = cx.global::<CoreHandle>().0.clone();
    match e {
        // No banners for spam while it is hidden.
        Event::SmsReceived { device_id, message }
            if settings.notify_messages
                && !(settings.hide_spam
                    && core
                        .conversations(device_id)
                        .iter()
                        .any(|c| c.thread_id == message.thread_id && c.spam)) =>
        {
            let viewing = cx.global::<Viewing>().0.clone();
            let main_active = crate::app::main_window_active(cx);
            if !(main_active && viewing == Some((device_id.clone(), message.thread_id))) {
                let who = message
                    .addresses
                    .first()
                    .map(|a| core.contact_name(device_id, a))
                    .unwrap_or_default();
                let body = if message.body.is_empty() {
                    "Attachment".to_string()
                } else {
                    message.body.clone()
                };
                // Group chats: the group's name as the title, the sender below it.
                let group = message
                    .is_group()
                    .then(|| {
                        core.conversations(device_id)
                            .into_iter()
                            .find(|c| c.thread_id == message.thread_id)
                    })
                    .flatten()
                    .map(|c| c.display_name);
                let (title, subtitle) = match group {
                    Some(g) => (g, who),
                    None => (who, String::new()),
                };
                platform::notify(
                    Target::Thread {
                        device: device_id.clone(),
                        thread: message.thread_id,
                    },
                    &title,
                    &subtitle,
                    &body,
                    &format!("sms-{}", message.thread_id),
                );
            }
        }
        Event::NotificationPosted {
            device_id,
            notification: n,
        } if settings.notify_phone => {
            let is_sms_app = n.app_name.to_lowercase().contains("messag");
            if !n.silent && !is_sms_app && crate::app::announce_once(&n.id, cx) {
                platform::notify(
                    Target::PhoneNotification {
                        device: device_id.clone(),
                        reply_id: n.reply_id.clone(),
                    },
                    &n.app_name,
                    &n.title,
                    &n.text,
                    &format!("app-{}", n.app_name),
                );
            }
        }
        Event::PairRequested {
            device_id,
            verification_key,
        } => {
            let name = core.device(device_id).map(|d| d.name).unwrap_or_default();
            platform::notify(
                Target::App,
                "Pairing request",
                &name,
                &format!("Code {verification_key}"),
                "pairing",
            );
            crate::app::open_main(cx);
        }
        Event::SendFailed { reason, .. } if !crate::app::main_window_active(cx) => {
            platform::notify(Target::App, "Message not sent", "", reason, "errors");
        }
        Event::Ping { device_id, message } => {
            let name = core.device(device_id).map(|d| d.name).unwrap_or_default();
            platform::notify(
                Target::App,
                &name,
                "Ping!",
                message.as_deref().unwrap_or(""),
                "ping",
            );
        }
        Event::ShareReceived { device_id, shared } => {
            let phone = core.device(device_id).map(|d| d.name).unwrap_or_default();
            match shared {
                Shared::File { path } => {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    platform::notify(
                        Target::File(path.clone()),
                        &format!("Received from {phone}"),
                        "",
                        &name,
                        "files",
                    );
                }
                Shared::Url(url) => {
                    // Only open web links by themselves; other schemes (file:, smb:,
                    // custom app URLs) could launch things on this Mac.
                    if settings.open_shared_links && is_web_url(url) {
                        cx.open_url(url);
                    }
                    platform::notify(Target::App, &format!("Link from {phone}"), "", url, "files");
                }
                Shared::Text(text) => {
                    crate::desktop::set_clipboard_text(text);
                    platform::notify(
                        Target::App,
                        &format!("Text from {phone}"),
                        "Copied to the clipboard",
                        text,
                        "files",
                    );
                }
            }
        }
        Event::TransferChanged(t) => {
            if let TransferState::Failed(reason) = &t.state {
                let what = if t.incoming {
                    "Couldn't receive"
                } else {
                    "Couldn't send"
                };
                platform::notify(
                    Target::App,
                    &format!("{what} {}", t.name),
                    "",
                    reason,
                    "files",
                );
            }
        }
        Event::Call { device_id, call } if settings.notify_calls => {
            let phone = core.device(device_id).map(|d| d.name).unwrap_or_default();
            let number = if call.name != call.number {
                call.number.clone()
            } else {
                String::new()
            };
            match call.state {
                CallState::Ringing => {
                    platform::notify(
                        Target::App,
                        &call.name,
                        &format!("Incoming call on {phone}"),
                        &number,
                        "calls",
                    );
                }
                CallState::Missed => {
                    platform::notify(Target::App, &call.name, "Missed call", &number, "calls");
                }
                _ => {}
            }
        }
        Event::FindMyDevice { device_id } => {
            let phone = core.device(device_id).map(|d| d.name).unwrap_or_default();
            platform::start_ringing();
            platform::notify(
                Target::StopRinging,
                "Find My Mac",
                &format!("{phone} is looking for this Mac"),
                "Click to stop the sound.",
                "ring",
            );
            crate::app::open_main(cx);
        }
        Event::SftpReady { device_id, result } => {
            let phone = core.device(device_id).map(|d| d.name).unwrap_or_default();
            match result.clone() {
                Ok(info) => {
                    let root = tandem_core::Config::default_data_dir()
                        .map(|d| d.join("Phones"))
                        .unwrap_or_else(|| std::env::temp_dir().join("Tandem Phones"));
                    let task = cx
                        .background_executor()
                        .spawn(async move { platform::open_phone_files(&info, &phone, &root) });
                    cx.spawn(async move |cx| {
                        let r = task.await;
                        cx.update(|cx| match r {
                            Ok(msg) => crate::app::toast_main(msg, cx),
                            Err(e) => {
                                crate::app::toast_main(e.clone(), cx);
                                platform::notify(
                                    Target::App,
                                    "Can't browse phone files",
                                    "",
                                    &e,
                                    "errors",
                                );
                            }
                        });
                    })
                    .detach();
                }
                Err(e) => {
                    platform::notify(
                        Target::App,
                        &format!("Can't browse {phone}"),
                        "",
                        &e,
                        "errors",
                    );
                }
            }
        }
        Event::AttachmentReady { path, .. } => cx.open_with_system(path),
        _ => {}
    }
}

/// Act on banner clicks and inline replies.
fn handle_responses(cx: &mut App) {
    let core = cx.global::<CoreHandle>().0.clone();
    for r in platform::drain_responses() {
        match r {
            Response::Open(Target::Thread { thread, .. }) => {
                crate::app::open_thread_external(thread, cx)
            }
            Response::Open(Target::PhoneNotification { .. }) => {
                crate::app::open_section(crate::app::Section::Notifications, cx)
            }
            Response::Open(Target::App) => crate::app::open_main(cx),
            Response::Open(Target::File(path)) => cx.reveal_path(&path),
            Response::Open(Target::StopRinging) => {
                platform::stop_ringing();
                cx.refresh_windows();
            }
            Response::Reply(Target::Thread { device, thread }, text) => {
                let conv = core
                    .conversations(&device)
                    .into_iter()
                    .find(|c| c.thread_id == thread);
                if let Some(c) = conv {
                    let sub_id = core.thread(&device, thread).last().map(|m| m.sub_id);
                    if !core.send_sms(&device, &c.addresses, &text, sub_id) {
                        platform::notify(
                            Target::App,
                            "Reply not sent",
                            "",
                            "Your phone is not reachable.",
                            "errors",
                        );
                    }
                }
            }
            Response::Reply(
                Target::PhoneNotification {
                    device,
                    reply_id: Some(id),
                },
                text,
            ) => {
                core.reply_notification(&device, &id, &text);
            }
            Response::Reply(..) => {}
        }
    }
}

/// An http(s) link, safe to open in the browser without asking.
fn is_web_url(url: &str) -> bool {
    url.trim_start()
        .split_once("://")
        .is_some_and(|(scheme, rest)| {
            matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") && !rest.is_empty()
        })
}

#[cfg(test)]
mod tests {
    use super::is_web_url;

    #[test]
    fn only_web_links_open() {
        assert!(is_web_url("https://example.com/a"));
        assert!(is_web_url("HTTP://example.com"));
        assert!(!is_web_url("file:///Applications/Calculator.app"));
        assert!(!is_web_url("smb://host/share"));
        assert!(!is_web_url("javascript:alert(1)"));
        assert!(!is_web_url("https://"));
    }
}
