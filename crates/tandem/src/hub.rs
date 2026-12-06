//! App-wide event hub. Owns the core event stream so windows can come and go
//! (menu bar app), and handles things that must happen with no window open:
//! banners and the menu bar extra.

use gpui_kit::*;
use tandem_core::Event;

use crate::platform;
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
                platform::notify(&who, "", &message.body);
            }
        }
        Event::NotificationPosted { notification: n, .. } if settings.notify_phone => {
            let is_sms_app = n.app_name.to_lowercase().contains("messag");
            if !n.silent && !is_sms_app && crate::app::announce_once(&n.id, cx) {
                platform::notify(&n.app_name, &n.title, &n.text);
            }
        }
        Event::PairRequested { device_id, verification_key } => {
            let name = core.device(device_id).map(|d| d.name).unwrap_or_default();
            platform::notify("Pairing request", &name, &format!("Code {verification_key}"));
            crate::app::open_main(cx);
        }
        Event::Ping { device_id, message } => {
            let name = core.device(device_id).map(|d| d.name).unwrap_or_default();
            platform::notify(&name, "Ping!", message.as_deref().unwrap_or(""));
        }
        _ => {}
    }
}
