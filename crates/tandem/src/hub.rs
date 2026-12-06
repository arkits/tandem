//! App-wide event hub. Owns the core event stream so windows can come and go
//! (menu bar app), and handles things that must happen with no window open:
//! banners and the menu bar extra.

use gpui_kit::*;
use tandem_core::Event;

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
        cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
        cx.update(handle_responses);
    })
    .detach();
}

fn side_effects(e: &Event, cx: &mut App) {
    let settings = cx.global::<Settings>().clone();
    let core = cx.global::<CoreHandle>().0.clone();
    match e {
        Event::SmsReceived { device_id, message } if settings.notify_messages => {
            let viewing = cx.global::<Viewing>().0.clone();
            let main_active = crate::app::main_window_active(cx);
            if !(main_active && viewing == Some((device_id.clone(), message.thread_id))) {
                let who = message.addresses.first().map(|a| core.contact_name(device_id, a)).unwrap_or_default();
                let body = if message.body.is_empty() { "Attachment".to_string() } else { message.body.clone() };
                // Group chats: the group's name as the title, the sender below it.
                let group = message
                    .is_group()
                    .then(|| core.conversations(device_id).into_iter().find(|c| c.thread_id == message.thread_id))
                    .flatten()
                    .map(|c| c.display_name);
                let (title, subtitle) = match group {
                    Some(g) => (g, who),
                    None => (who, String::new()),
                };
                platform::notify(
                    Target::Thread { device: device_id.clone(), thread: message.thread_id },
                    &title,
                    &subtitle,
                    &body,
                    &format!("sms-{}", message.thread_id),
                );
            }
        }
        Event::NotificationPosted { device_id, notification: n } if settings.notify_phone => {
            let is_sms_app = n.app_name.to_lowercase().contains("messag");
            if !n.silent && !is_sms_app && crate::app::announce_once(&n.id, cx) {
                platform::notify(
                    Target::PhoneNotification { device: device_id.clone(), reply_id: n.reply_id.clone() },
                    &n.app_name,
                    &n.title,
                    &n.text,
                    &format!("app-{}", n.app_name),
                );
            }
        }
        Event::PairRequested { device_id, verification_key } => {
            let name = core.device(device_id).map(|d| d.name).unwrap_or_default();
            platform::notify(Target::App, "Pairing request", &name, &format!("Code {verification_key}"), "pairing");
            crate::app::open_main(cx);
        }
        Event::SendFailed { reason, .. } if !crate::app::main_window_active(cx) => {
            platform::notify(Target::App, "Message not sent", "", reason, "errors");
        }
        Event::Ping { device_id, message } => {
            let name = core.device(device_id).map(|d| d.name).unwrap_or_default();
            platform::notify(Target::App, &name, "Ping!", message.as_deref().unwrap_or(""), "ping");
        }
        _ => {}
    }
}

/// Act on banner clicks and inline replies.
fn handle_responses(cx: &mut App) {
    let core = cx.global::<CoreHandle>().0.clone();
    for r in platform::drain_responses() {
        match r {
            Response::Open(Target::Thread { thread, .. }) => crate::app::open_thread_external(thread, cx),
            Response::Open(Target::PhoneNotification { .. }) => crate::app::open_section(crate::app::Section::Notifications, cx),
            Response::Open(Target::App) => crate::app::open_main(cx),
            Response::Reply(Target::Thread { device, thread }, text) => {
                let conv = core.conversations(&device).into_iter().find(|c| c.thread_id == thread);
                if let Some(c) = conv {
                    let sub_id = core.thread(&device, thread).last().map(|m| m.sub_id);
                    if !core.send_sms(&device, &c.addresses, &text, sub_id) {
                        platform::notify(Target::App, "Reply not sent", "", "Your phone is not reachable.", "errors");
                    }
                }
            }
            Response::Reply(Target::PhoneNotification { device, reply_id: Some(id) }, text) => {
                core.reply_notification(&device, &id, &text);
            }
            Response::Reply(..) => {}
        }
    }
}
