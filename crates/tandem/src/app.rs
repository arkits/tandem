//! The main window: sidebar (devices + sections), conversation list, thread view,
//! notifications, pairing.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, TimeZone};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::prelude::*;
use gpui_kit::*;
use tandem_core::contacts::phone_key;
use tandem_core::{
    Conversation, Core, DeviceSnapshot, Event, PairState, PhoneNotification, SmsMessage,
};

use crate::images::ImageCache;
use crate::platform;
use crate::style::{Style, StyleKind};

actions!(tandem, [ShowMessages, ShowNotifications, NewMessage, ToggleStyle]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-1", ShowMessages, None),
        KeyBinding::new("cmd-2", ShowNotifications, None),
        KeyBinding::new("cmd-n", NewMessage, None),
        KeyBinding::new("cmd-shift-l", ToggleStyle, None),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Messages,
    Notifications,
}

/// Pre-computed row for the thread list.
struct Row {
    msg: SmsMessage,
    time_header: Option<SharedString>,
    group_start: bool,
    sender: Option<SharedString>,
    images: Vec<Arc<Image>>,
}

pub struct TandemApp {
    core: Core,
    devices: Vec<DeviceSnapshot>,
    device: Option<String>,
    section: Section,
    conversations: Vec<Conversation>,
    thread: Option<i64>,
    composing_new: bool,
    pending_new_to: Option<String>,
    rows: Rc<Vec<Row>>,
    thread_list: ListState,
    loading_older: bool,
    notifications: Vec<PhoneNotification>,
    composer: Entity<InputState>,
    search: Entity<InputState>,
    recipient: Entity<InputState>,
    reply: Entity<InputState>,
    query: String,
    replying_to: Option<String>,
    pair_prompt: Option<(String, String)>,
    toast: Option<(SharedString, Instant)>,
    images: ImageCache,
    connected_at: HashMap<String, Instant>,
    announced: HashSet<String>,
    focus: FocusHandle,
    auto_open_after: Option<Instant>,
    _subs: Vec<Subscription>,
}

fn st(cx: &App) -> Style {
    cx.global::<Style>().clone()
}

fn is_dark(a: WindowAppearance) -> bool {
    matches!(a, WindowAppearance::Dark | WindowAppearance::VibrantDark)
}

impl TandemApp {
    pub fn new(
        core: Core,
        events: async_channel::Receiver<Event>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(|cx| InputState::new(window, cx).placeholder("Text Message · SMS"));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let recipient = cx.new(|cx| InputState::new(window, cx).placeholder("Phone number"));
        let reply = cx.new(|cx| InputState::new(window, cx).placeholder("Reply…"));

        let mut subs = vec![];
        subs.push(cx.subscribe_in(&composer, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = ev {
                this.send_composer(window, cx);
            }
        }));
        subs.push(cx.subscribe_in(&search, window, |this, input, ev: &InputEvent, _, cx| {
            if let InputEvent::Change = ev {
                this.query = input.read(cx).value().to_string();
                cx.notify();
            }
        }));
        subs.push(cx.subscribe_in(&reply, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = ev {
                this.send_reply(window, cx);
            }
        }));
        subs.push(cx.observe_window_appearance(window, |this, window, cx| {
            this.apply_style(st(cx).kind, window, cx);
        }));

        let thread_list = ListState::new(0, ListAlignment::Bottom, px(600.));
        let weak = cx.entity().downgrade();
        thread_list.set_scroll_handler(move |ev, _window, cx| {
            if ev.visible_range.start == 0 && ev.is_scrolled {
                let _ = weak.update(cx, |this, cx| this.maybe_load_older(cx));
            }
        });

        // Bridge core events onto the UI thread.
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(e) = events.recv().await {
                if this.update_in(cx, |this, window, cx| this.on_event(e, window, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // Expire toasts; auto-open the newest thread once sync settles.
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let alive = this.update_in(cx, |this, window, cx| {
                if this.auto_open_after.is_some_and(|t| t.elapsed() > Duration::from_millis(1500)) {
                    this.auto_open_after = None;
                    if this.thread.is_none() && !this.composing_new {
                        if let Some(first) = this.conversations.first().map(|c| c.thread_id) {
                            this.open_thread(first, window, cx);
                        }
                    }
                }
                if this.toast.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(4)) {
                    this.toast = None;
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();

        let mut app = TandemApp {
            devices: core.devices(),
            core,
            device: None,
            section: Section::Messages,
            conversations: vec![],
            thread: None,
            composing_new: false,
            pending_new_to: None,
            rows: Rc::new(vec![]),
            thread_list,
            loading_older: false,
            notifications: vec![],
            composer,
            search,
            recipient,
            reply,
            query: String::new(),
            replying_to: None,
            pair_prompt: None,
            toast: None,
            images: ImageCache::default(),
            connected_at: HashMap::new(),
            announced: HashSet::new(),
            focus: cx.focus_handle(),
            auto_open_after: None,
            _subs: subs,
        };
        app.auto_select_device();
        app.apply_style(StyleKind::LiquidGlass, window, cx);
        window.focus(&app.focus, cx);
        app
    }

    fn apply_style(&mut self, kind: StyleKind, window: &mut Window, cx: &mut Context<Self>) {
        let dark = is_dark(window.appearance());
        let style = Style::new(kind, dark);
        window.set_background_appearance(style.window_background);
        Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, Some(window), cx);
        cx.set_global(style);
        cx.notify();
    }

    fn toast(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.toast = Some((msg.into(), Instant::now()));
        cx.notify();
    }

    fn current(&self) -> Option<&DeviceSnapshot> {
        let id = self.device.as_ref()?;
        self.devices.iter().find(|d| &d.id == id)
    }

    fn auto_select_device(&mut self) {
        if self.device.is_some() {
            return;
        }
        let pick = self
            .devices
            .iter()
            .find(|d| d.pair_state == PairState::Paired && d.reachable)
            .or_else(|| self.devices.iter().find(|d| d.pair_state == PairState::Paired))
            .or_else(|| self.devices.iter().find(|d| d.reachable && d.device_type != "desktop" && d.device_type != "laptop"))
            .or_else(|| self.devices.first());
        if let Some(d) = pick {
            self.select_device(d.id.clone());
        }
    }

    fn select_device(&mut self, id: String) {
        self.device = Some(id.clone());
        self.thread = None;
        self.rows = Rc::new(vec![]);
        self.thread_list.reset(0);
        self.conversations = self.core.conversations(&id);
        self.notifications = self.core.notifications(&id);
    }

    fn on_event(&mut self, e: Event, window: &mut Window, cx: &mut Context<Self>) {
        match e {
            Event::DeviceChanged(snap) => {
                if snap.reachable && !self.devices.iter().any(|d| d.id == snap.id && d.reachable) {
                    self.connected_at.insert(snap.id.clone(), Instant::now());
                }
                match self.devices.iter_mut().find(|d| d.id == snap.id) {
                    Some(d) => *d = snap,
                    None => self.devices.push(snap),
                }
                self.devices.sort_by(|a, b| {
                    (b.pair_state == PairState::Paired, b.reachable, &a.name)
                        .cmp(&(a.pair_state == PairState::Paired, a.reachable, &b.name))
                });
                // Prefer a paired device over an unpaired one we happened to select first.
                if let Some(cur) = self.current() {
                    if cur.pair_state != PairState::Paired || !cur.reachable {
                        if let Some(p) = self.devices.iter().find(|d| d.pair_state == PairState::Paired && d.reachable) {
                            let id = p.id.clone();
                            self.select_device(id);
                        }
                    }
                }
                self.auto_select_device();
            }
            Event::PairRequested { device_id, verification_key } => {
                let name = self.devices.iter().find(|d| d.id == device_id).map(|d| d.name.clone()).unwrap_or_default();
                platform::notify("Pairing request", &name, &format!("Code {verification_key}"));
                self.pair_prompt = Some((device_id, verification_key));
                cx.activate(true);
            }
            Event::Paired { device_id } => {
                self.pair_prompt = None;
                self.select_device(device_id);
                self.toast("Paired", cx);
            }
            Event::PairingFailed { reason, .. } => {
                self.pair_prompt = None;
                self.toast(format!("Pairing failed: {reason}"), cx);
            }
            Event::Unpaired { device_id } => {
                if self.device.as_deref() == Some(&device_id) {
                    self.conversations.clear();
                    self.notifications.clear();
                    self.thread = None;
                }
                self.toast("Unpaired", cx);
            }
            Event::Ping { device_id, message } => {
                let name = self.devices.iter().find(|d| d.id == device_id).map(|d| d.name.clone()).unwrap_or_default();
                platform::notify(&name, "Ping!", message.as_deref().unwrap_or(""));
                self.toast(format!("Ping from {name}"), cx);
            }
            Event::SmsChanged { device_id, thread_ids } => {
                if self.device.as_deref() == Some(&device_id) {
                    self.conversations = self.core.conversations(&device_id);
                    if let Some(to) = self.pending_new_to.clone() {
                        if let Some(c) = self.conversations.iter().find(|c| c.addresses.iter().any(|a| phone_key(a) == to)) {
                            let tid = c.thread_id;
                            self.pending_new_to = None;
                            self.open_thread(tid, window, cx);
                        }
                    }
                    if let Some(t) = self.thread {
                        if thread_ids.is_empty() || thread_ids.contains(&t) {
                            self.reload_thread(false);
                        }
                    } else if !self.composing_new {
                        // Like Messages.app: open the most recent conversation, once the
                        // initial sync has gone quiet.
                        self.auto_open_after = Some(Instant::now());
                    }
                }
            }
            Event::SmsReceived { device_id, message } => {
                let looking = window.is_window_active()
                    && self.section == Section::Messages
                    && self.thread == Some(message.thread_id);
                if !looking {
                    let who = message
                        .addresses
                        .first()
                        .map(|a| self.core.contact_name(&device_id, a))
                        .unwrap_or_default();
                    platform::notify(&who, "", &message.body);
                }
            }
            Event::ContactsChanged { device_id } => {
                if self.device.as_deref() == Some(&device_id) {
                    self.conversations = self.core.conversations(&device_id);
                    if self.thread.is_some() {
                        self.reload_thread(false);
                    }
                }
            }
            Event::NotificationPosted { device_id, notification } => {
                if self.device.as_deref() == Some(&device_id) {
                    self.notifications = self.core.notifications(&device_id);
                }
                let settled = self
                    .connected_at
                    .get(&device_id)
                    .is_some_and(|t| t.elapsed() > Duration::from_secs(5));
                let is_sms_app = notification.app_name.to_lowercase().contains("messag");
                if settled && !notification.silent && !is_sms_app && self.announced.insert(notification.id.clone()) {
                    platform::notify(&notification.app_name, &notification.title, &notification.text);
                }
            }
            Event::NotificationRemoved { device_id, .. } => {
                if self.device.as_deref() == Some(&device_id) {
                    self.notifications = self.core.notifications(&device_id);
                }
            }
            Event::Log(l) => tracing::debug!("{l}"),
        }
        cx.notify();
    }

    // ------------------------------------------------------------ messages

    fn open_thread(&mut self, thread_id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dev) = self.device.clone() else { return };
        self.composing_new = false;
        self.section = Section::Messages;
        self.thread = Some(thread_id);
        self.loading_older = false;
        self.reload_thread(true);
        self.core.request_thread(&dev, thread_id, None, 50);
        self.composer.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn maybe_load_older(&mut self, cx: &mut Context<Self>) {
        let (Some(dev), Some(t)) = (self.device.clone(), self.thread) else { return };
        if self.loading_older || self.rows.len() < 20 {
            return;
        }
        self.loading_older = true;
        self.core.load_older(&dev, t, 50);
        cx.notify();
    }

    fn reload_thread(&mut self, reset: bool) {
        let (Some(dev), Some(t)) = (self.device.clone(), self.thread) else { return };
        let msgs = self.core.thread(&dev, t);
        let group = msgs.iter().any(|m| m.is_group());
        let mut rows = Vec::with_capacity(msgs.len());
        let mut prev: Option<&SmsMessage> = None;
        for m in &msgs {
            let gap = prev.map_or(i64::MAX, |p| m.date - p.date);
            let time_header = (gap > 60 * 60 * 1000).then(|| SharedString::from(header_time(m.date)));
            let same_sender = prev.is_some_and(|p| {
                p.is_outgoing() == m.is_outgoing() && p.addresses.first() == m.addresses.first()
            });
            let group_start = time_header.is_some() || !same_sender || gap > 5 * 60 * 1000;
            let sender = (group && !m.is_outgoing() && group_start)
                .then(|| m.addresses.first().map(|a| SharedString::from(self.core.contact_name(&dev, a))))
                .flatten();
            let images = m
                .attachments
                .iter()
                .filter_map(|a| a.thumbnail.as_ref())
                .filter_map(|b| self.images.get(b))
                .collect();
            rows.push(Row { msg: m.clone(), time_header, group_start, sender, images });
            prev = Some(m);
        }
        let old_len = self.rows.len();
        let old_first = self.rows.first().map(|r| (r.msg.date, r.msg.uid));
        let new_len = rows.len();
        let new_first = rows.first().map(|r| (r.msg.date, r.msg.uid));
        self.rows = Rc::new(rows);
        if reset || old_len == 0 || new_len < old_len {
            self.thread_list.reset(new_len);
        } else if new_first != old_first {
            self.thread_list.splice(0..0, new_len - old_len);
        } else if new_len > old_len {
            self.thread_list.splice(old_len..old_len, new_len - old_len);
            self.thread_list.scroll_to_end();
        } else {
            self.thread_list.reset(new_len);
        }
        self.loading_older = false;
    }

    fn send_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dev) = self.device.clone() else { return };
        let text = self.composer.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let addresses: Vec<String> = if self.composing_new {
            let to = self.recipient.read(cx).value().trim().to_string();
            if to.is_empty() {
                self.toast("Add a recipient", cx);
                return;
            }
            self.pending_new_to = Some(phone_key(&to));
            vec![to]
        } else if let Some(c) = self.thread.and_then(|t| self.conversations.iter().find(|c| c.thread_id == t)) {
            c.addresses.clone()
        } else {
            return;
        };
        let sub_id = self.rows.last().map(|r| r.msg.sub_id);
        if self.core.send_sms(&dev, &addresses, &text, sub_id) {
            self.composer.update(cx, |s, cx| s.set_value("", window, cx));
        } else {
            self.toast("Phone is not reachable", cx);
        }
    }

    fn start_new_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.section = Section::Messages;
        self.composing_new = true;
        self.thread = None;
        self.rows = Rc::new(vec![]);
        self.thread_list.reset(0);
        self.recipient.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    // ------------------------------------------------------------ notifications

    fn send_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(dev), Some(id)) = (self.device.clone(), self.replying_to.clone()) else { return };
        let Some(n) = self.notifications.iter().find(|n| n.id == id) else { return };
        let Some(reply_id) = n.reply_id.clone() else { return };
        let text = self.reply.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        self.core.reply_notification(&dev, &reply_id, &text);
        self.reply.update(cx, |s, cx| s.set_value("", window, cx));
        self.replying_to = None;
        self.toast("Reply sent", cx);
    }

    // ------------------------------------------------------------ rendering helpers

    fn avatar(&mut self, name: &str, photo: Option<&Arc<Vec<u8>>>, size: Pixels, s: &Style) -> AnyElement {
        if let Some(img_) = photo.and_then(|p| self.images.get(p)) {
            return img(img_).size(size).flex_none().rounded_full().object_fit(ObjectFit::Cover).into_any_element();
        }
        let (a, b) = s.avatar_colors(name);
        let initials: String = name
            .split_whitespace()
            .filter_map(|w| w.chars().find(|c| c.is_alphanumeric()))
            .take(2)
            .collect::<String>()
            .to_uppercase();
        let initials = if initials.is_empty() || initials.chars().all(|c| c.is_ascii_digit()) {
            "#".to_string()
        } else {
            initials
        };
        div()
            .size(size)
            .flex_none()
            .rounded_full()
            .bg(linear_gradient(180., linear_color_stop(a, 0.), linear_color_stop(b, 1.)))
            .flex()
            .items_center()
            .justify_center()
            .text_color(white())
            .text_size(size * 0.4)
            .font_weight(FontWeight::SEMIBOLD)
            .child(initials)
            .into_any_element()
    }
}

fn pill(id: impl Into<ElementId>, label: impl Into<SharedString>, s: &Style, primary: bool) -> Stateful<Div> {
    let (bg, fg) = if primary { (s.accent, s.accent_text) } else { (s.control, s.text) };
    let hover = if primary { s.accent.opacity(0.85) } else { s.hover };
    div()
        .id(id.into())
        .px(px(12.))
        .py(px(5.))
        .rounded(if s.is_glass() { px(999.) } else { px(6.) })
        .bg(bg)
        .text_color(fg)
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .when(!primary && s.is_glass(), |d| d.border_1().border_color(s.hairline))
        .hover(move |d| d.bg(hover))
        .child(label.into())
}

fn icon_button(id: impl Into<ElementId>, glyph: &'static str, s: &Style) -> Stateful<Div> {
    div()
        .id(id.into())
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .text_size(px(15.))
        .text_color(s.text_muted)
        .cursor_pointer()
        .hover({
            let h = s.hover;
            move |d| d.bg(h)
        })
        .child(glyph)
}

fn short_time(ms: i64) -> String {
    let Some(t) = Local.timestamp_millis_opt(ms).single() else { return String::new() };
    let now = Local::now();
    let days = (now.date_naive() - t.date_naive()).num_days();
    match days {
        0 => t.format("%-I:%M %p").to_string(),
        1 => "Yesterday".into(),
        2..=6 => t.format("%A").to_string(),
        _ if t.year() == now.year() => t.format("%b %-d").to_string(),
        _ => t.format("%-m/%-d/%y").to_string(),
    }
}

fn header_time(ms: i64) -> String {
    let Some(t) = Local.timestamp_millis_opt(ms).single() else { return String::new() };
    let now = Local::now();
    let days = (now.date_naive() - t.date_naive()).num_days();
    match days {
        0 => format!("Today {}", t.format("%-I:%M %p")),
        1 => format!("Yesterday {}", t.format("%-I:%M %p")),
        2..=6 => t.format("%A %-I:%M %p").to_string(),
        _ => t.format("%a, %b %-d at %-I:%M %p").to_string(),
    }
}

fn battery_glyph(charge: i64, charging: bool) -> String {
    let bars = match charge {
        x if x >= 88 => "▰▰▰▰",
        x if x >= 63 => "▰▰▰▱",
        x if x >= 38 => "▰▰▱▱",
        x if x >= 13 => "▰▱▱▱",
        _ => "▱▱▱▱",
    };
    format!("{bars} {charge}%{}", if charging { " ⚡" } else { "" })
}

fn signal_glyph(strength: i64) -> &'static str {
    match strength {
        x if x >= 4 => "▂▄▆█",
        3 => "▂▄▆_",
        2 => "▂▄__",
        1 => "▂___",
        _ => "____",
    }
}

fn device_glyph(kind: &str) -> &'static str {
    match kind {
        "phone" => "📱",
        "tablet" => "📱",
        "laptop" => "💻",
        "tv" => "📺",
        _ => "🖥",
    }
}

impl TandemApp {
    fn render_sidebar(&mut self, s: &Style, cx: &mut Context<Self>) -> impl IntoElement {
        let cur = self.current().cloned();
        let unread = self.conversations.iter().filter(|c| c.unread).count();
        let notif_count = self.notifications.len();

        let device_card = match &cur {
            None => div()
                .px(px(14.))
                .py(px(12.))
                .text_color(s.text_muted)
                .text_size(px(12.5))
                .child("Looking for devices…")
                .into_any_element(),
            Some(d) => {
                let status: SharedString = if !d.reachable {
                    "Offline".into()
                } else if d.pair_state != PairState::Paired {
                    "Not paired".into()
                } else {
                    "Connected".into()
                };
                let mut vitals = vec![];
                if d.reachable {
                    if let Some(b) = &d.battery {
                        vitals.push(battery_glyph(b.charge, b.charging));
                    }
                    if let Some((sig, net)) = &d.signal {
                        vitals.push(format!("{} {net}", signal_glyph(*sig)));
                    }
                }
                let vitals = vitals.join("   ");
                let dot = if d.reachable && d.pair_state == PairState::Paired { s.success } else { s.text_faint };
                div()
                    .mx(px(8.))
                    .p(px(12.))
                    .rounded(if s.is_glass() { px(16.) } else { px(8.) })
                    .bg(s.control)
                    .when(s.is_glass(), |d| d.border_1().border_color(s.hairline))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().text_size(px(20.)).child(device_glyph(&d.device_type)))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .child(div().font_weight(FontWeight::SEMIBOLD).text_size(px(14.)).truncate().child(d.name.clone()))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(5.))
                                            .child(div().size(px(7.)).rounded_full().bg(dot))
                                            .child(div().text_size(px(11.)).text_color(s.text_muted).truncate().child(status)),
                                    ),
                            ),
                    )
                    .when(!vitals.is_empty(), |c| {
                        c.child(div().pl(px(28.)).text_size(px(11.)).text_color(s.text_muted).child(vitals))
                    })
                    .when(d.reachable && d.pair_state == PairState::Paired, |c| {
                        let id = d.id.clone();
                        let id2 = d.id.clone();
                        c.child(
                            div()
                                .flex()
                                .gap(px(6.))
                                .pt(px(6.))
                                .child(pill("ping", "Ping", s, false).on_click(cx.listener(move |this, _, _, cx| {
                                    this.core.ping(&id, Some("Hello from Tandem"));
                                    this.toast("Ping sent", cx);
                                })))
                                .child(pill("ring", "Find phone", s, false).on_click(cx.listener(move |this, _, _, cx| {
                                    this.core.find_my_phone(&id2);
                                    this.toast("Ringing your phone", cx);
                                }))),
                        )
                    })
                    .into_any_element()
            }
        };

        let nav = |id: &'static str, label: &'static str, glyph: &'static str, count: usize, section: Section, cx: &mut Context<Self>| {
            let active = self.section == section;
            div()
                .id(id)
                .mx(px(8.))
                .px(px(10.))
                .py(px(7.))
                .rounded(s.radius_row.min(px(10.)))
                .flex()
                .items_center()
                .gap(px(10.))
                .cursor_pointer()
                .when(active, |d| d.bg(s.hover).font_weight(FontWeight::SEMIBOLD))
                .hover({
                    let h = s.hover;
                    move |d| d.bg(h)
                })
                .child(div().w(px(18.)).text_color(s.accent).child(glyph))
                .child(div().flex_1().text_size(px(13.5)).child(label))
                .when(count > 0, |d| {
                    d.child(
                        div()
                            .px(px(7.))
                            .py(px(1.))
                            .rounded_full()
                            .bg(if section == Section::Messages { s.accent } else { s.control })
                            .text_color(if section == Section::Messages { s.accent_text } else { s.text_muted })
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(count.to_string()),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.section = section;
                    window.focus(&this.focus, cx);
                    cx.notify();
                }))
        };

        let other_devices: Vec<AnyElement> = self
            .devices
            .iter()
            .filter(|d| Some(&d.id) != self.device.as_ref())
            .map(|d| {
                let id = d.id.clone();
                let state = match (d.reachable, d.pair_state) {
                    (_, PairState::Paired) if d.reachable => "Connected",
                    (_, PairState::Paired) => "Offline",
                    (true, _) => "Available",
                    (false, _) => "Offline",
                };
                div()
                    .id(SharedString::from(format!("dev-{id}")))
                    .mx(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .hover({
                        let h = s.hover;
                        move |d| d.bg(h)
                    })
                    .child(div().text_size(px(14.)).child(device_glyph(&d.device_type)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .flex_1()
                            .child(div().text_size(px(12.5)).truncate().child(d.name.clone()))
                            .child(div().text_size(px(10.5)).text_color(s.text_muted).child(state)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_device(id.clone());
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();

        let style_kind = s.kind;
        s.panel(s.chrome)
            .relative()
            .w(px(236.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .when(!s.is_glass(), |d| d.border_r_1().border_color(s.hairline))
            .children(s.sheen())
            .child(
                div()
                    .id("sidebar-drag")
                    .h(px(46.))
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move()),
            )
            .child(device_card)
            .child(div().h(px(14.)))
            .child(nav("nav-msgs", "Messages", "💬", unread, Section::Messages, cx))
            .child(nav("nav-notifs", "Notifications", "🔔", notif_count, Section::Notifications, cx))
            .when(!other_devices.is_empty(), |d| {
                d.child(
                    div()
                        .px(px(18.))
                        .pt(px(18.))
                        .pb(px(4.))
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(s.text_faint)
                        .child("OTHER DEVICES"),
                )
                .children(other_devices)
            })
            .child(div().flex_1())
            .child(
                div()
                    .p(px(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(10.5)).text_color(s.text_faint).child(self.core.identity().name.clone()))
                    .child(pill("style", style_kind.label(), s, false).on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_style(style_kind.next(), window, cx);
                    }))),
            )
    }

    fn render_conversation_list(&mut self, s: &Style, cx: &mut Context<Self>) -> impl IntoElement {
        let q = self.query.trim().to_lowercase();
        let convs: Vec<Conversation> = if q.is_empty() {
            self.conversations.clone()
        } else {
            self.conversations
                .iter()
                .filter(|c| {
                    c.display_name.to_lowercase().contains(&q)
                        || c.addresses.iter().any(|a| a.contains(&q))
                        || c.latest.body.to_lowercase().contains(&q)
                })
                .cloned()
                .collect()
        };
        let hits = match (&self.device, q.len() >= 2) {
            (Some(d), true) => self.core.search_messages(d, &q, 30),
            _ => vec![],
        };
        let selected = self.thread;
        let mut rows: Vec<AnyElement> = Vec::new();
        for c in &convs {
            let sel = selected == Some(c.thread_id) && !self.composing_new;
            let avatar = self.avatar(&c.display_name, c.avatar.as_ref(), px(42.), s);
            let tid = c.thread_id;
            let snippet = if c.latest.body.is_empty() && !c.latest.attachments.is_empty() {
                "Attachment".to_string()
            } else {
                c.latest.body.replace('\n', " ")
            };
            let (fg, muted) = if sel { (s.selection_text, s.selection_text.opacity(0.8)) } else { (s.text, s.text_muted) };
            rows.push(
                div()
                    .id(("conv", tid as u64))
                    .mx(px(8.))
                    .px(px(10.))
                    .py(px(9.))
                    .rounded(s.radius_row)
                    .flex()
                    .gap(px(10.))
                    .items_center()
                    .cursor_pointer()
                    .when(sel, |d| d.bg(s.selection))
                    .when(!sel, |d| {
                        let h = s.hover;
                        d.hover(move |d| d.bg(h))
                    })
                    .child(
                        div()
                            .w(px(8.))
                            .flex_none()
                            .child(div().size(px(8.)).rounded_full().when(c.unread, |d| d.bg(if sel { s.selection_text } else { s.accent }))),
                    )
                    .child(avatar)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(fg)
                                            .child(c.display_name.clone()),
                                    )
                                    .child(div().flex_none().text_size(px(11.5)).text_color(muted).child(short_time(c.latest.date))),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(muted)
                                    .line_clamp(2)
                                    .child(format!("{}{}", if c.latest.is_outgoing() { "You: " } else { "" }, snippet)),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| this.open_thread(tid, window, cx)))
                    .into_any_element(),
            );
        }
        if !hits.is_empty() {
            rows.push(
                div()
                    .px(px(18.))
                    .pt(px(14.))
                    .pb(px(4.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(s.text_faint)
                    .child("MESSAGES")
                    .into_any_element(),
            );
            let dev = self.device.clone().unwrap_or_default();
            for (i, m) in hits.iter().enumerate() {
                let tid = m.thread_id;
                let who = m.addresses.first().map(|a| self.core.contact_name(&dev, a)).unwrap_or_default();
                rows.push(
                    div()
                        .id(("hit", i as u64))
                        .mx(px(8.))
                        .px(px(12.))
                        .py(px(7.))
                        .rounded(s.radius_row)
                        .cursor_pointer()
                        .hover({
                            let h = s.hover;
                            move |d| d.bg(h)
                        })
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).child(who))
                                .child(div().text_size(px(11.)).text_color(s.text_muted).child(short_time(m.date))),
                        )
                        .child(div().text_size(px(12.)).text_color(s.text_muted).line_clamp(2).child(m.body.clone()))
                        .on_click(cx.listener(move |this, _, window, cx| this.open_thread(tid, window, cx)))
                        .into_any_element(),
                );
            }
        }
        let empty = rows.is_empty();
        let paired = self.current().is_some_and(|d| d.pair_state == PairState::Paired);

        div()
            .w(px(320.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .when(!s.is_glass(), |d| d.bg(s.content).border_r_1().border_color(s.hairline))
            .child(
                div()
                    .id("convs-drag")
                    .h(px(46.))
                    .flex_none()
                    .px(px(18.))
                    .flex()
                    .items_end()
                    .justify_between()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
                    .child(div().text_size(px(20.)).font_weight(FontWeight::BOLD).child("Messages"))
                    .child(icon_button("compose", "✎", s).on_click(cx.listener(|this, _, window, cx| this.start_new_message(window, cx)))),
            )
            .child(
                div().px(px(12.)).py(px(10.)).child(
                    s.field()
                        .px(px(10.))
                        .h(px(30.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().text_color(s.text_faint).text_size(px(12.)).child("🔍"))
                        .child(div().flex_1().child(Input::new(&self.search).appearance(false).cleanable(true))),
                ),
            )
            .child(
                div()
                    .id("conv-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .pb(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .children(rows)
                    .when(empty, |d| {
                        d.child(
                            div()
                                .p(px(24.))
                                .text_size(px(12.5))
                                .text_color(s.text_muted)
                                .child(if !paired {
                                    "Pair with your phone to see messages."
                                } else if q.is_empty() {
                                    "Syncing conversations…"
                                } else {
                                    "No results"
                                }),
                        )
                    }),
            )
    }

    fn render_thread(&mut self, s: &Style, cx: &mut Context<Self>) -> AnyElement {
        let conv = self.thread.and_then(|t| self.conversations.iter().find(|c| c.thread_id == t)).cloned();
        let header = if self.composing_new {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .child(div().text_color(s.text_muted).text_size(px(13.)).child("To:"))
                .child(div().flex_1().child(Input::new(&self.recipient).appearance(false)))
                .into_any_element()
        } else if let Some(c) = &conv {
            let avatar = self.avatar(&c.display_name, c.avatar.as_ref(), px(30.), s);
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(avatar)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child(c.display_name.clone()))
                        .when(c.display_name != c.addresses.join(", "), |d| {
                            d.child(div().text_size(px(11.)).text_color(s.text_muted).child(c.addresses.join(", ")))
                        }),
                )
                .into_any_element()
        } else {
            div().into_any_element()
        };

        if conv.is_none() && !self.composing_new {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .text_color(s.text_muted)
                .child(div().text_size(px(40.)).child("💬"))
                .child(div().text_size(px(14.)).child("Select a conversation"))
                .child(pill("new-empty", "New Message", s, true).on_click(cx.listener(|this, _, window, cx| this.start_new_message(window, cx))))
                .into_any_element();
        }

        let rows = self.rows.clone();
        let list_el = list(self.thread_list.clone(), move |ix, _window, cx| {
            let s = cx.global::<Style>().clone();
            let Some(r) = rows.get(ix) else { return div().into_any_element() };
            render_row(r, &s)
        })
        .size_full();

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("thread-drag")
                    .h(px(56.))
                    .flex_none()
                    .px(px(18.))
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(s.hairline)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
                    .child(header),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(list_el)
                    .when(self.loading_older, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top(px(8.))
                                .left_0()
                                .right_0()
                                .flex()
                                .justify_center()
                                .child(div().px(px(10.)).py(px(3.)).rounded_full().bg(s.control).text_size(px(11.)).text_color(s.text_muted).child("Loading earlier messages…")),
                        )
                    }),
            )
            .child(
                div().p(px(12.)).flex().items_center().gap(px(8.)).child(
                    s.field()
                        .flex_1()
                        .min_h(px(34.))
                        .px(px(14.))
                        .flex()
                        .items_center()
                        .child(div().flex_1().child(Input::new(&self.composer).appearance(false))),
                ).child(
                    div()
                        .id("send")
                        .size(px(30.))
                        .flex_none()
                        .rounded_full()
                        .bg(s.accent)
                        .text_color(s.accent_text)
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_weight(FontWeight::BOLD)
                        .cursor_pointer()
                        .hover({
                            let a = s.accent.opacity(0.85);
                            move |d| d.bg(a)
                        })
                        .child("↑")
                        .on_click(cx.listener(|this, _, window, cx| this.send_composer(window, cx))),
                ),
            )
            .into_any_element()
    }

    fn render_notifications(&mut self, s: &Style, cx: &mut Context<Self>) -> AnyElement {
        let mut cards: Vec<AnyElement> = Vec::new();
        let notifications = self.notifications.clone();
        for n in &notifications {
            let id = n.id.clone();
            let icon = match n.icon.as_ref().and_then(|b| self.images.get(b)) {
                Some(i) => img(i).size(px(32.)).rounded(px(8.)).into_any_element(),
                None => self.avatar(&n.app_name, None, px(32.), s),
            };
            let replying = self.replying_to.as_deref() == Some(&n.id);
            let mut buttons: Vec<AnyElement> = Vec::new();
            if n.reply_id.is_some() {
                let id = id.clone();
                buttons.push(
                    pill(SharedString::from(format!("r-{id}")), "Reply", s, true)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.replying_to = Some(id.clone());
                            this.reply.update(cx, |s, cx| s.focus(window, cx));
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            for (i, a) in n.actions.iter().enumerate() {
                let (id, a2) = (id.clone(), a.clone());
                buttons.push(
                    pill(SharedString::from(format!("a{i}-{id}")), a.clone(), s, false)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.device.clone() {
                                this.core.notification_action(&d, &id, &a2);
                            }
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            if n.dismissable {
                let id = id.clone();
                buttons.push(
                    pill(SharedString::from(format!("d-{id}")), "Dismiss", s, false)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.device.clone() {
                                this.core.dismiss_notification(&d, &id);
                            }
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            cards.push(
                s.panel(s.content)
                    .relative()
                    .p(px(14.))
                    .flex()
                    .gap(px(12.))
                    .when(!s.is_glass(), |d| d.border_1().border_color(s.hairline).rounded(px(10.)))
                    .child(icon)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .child(div().text_size(px(11.5)).text_color(s.text_muted).font_weight(FontWeight::MEDIUM).child(n.app_name.to_uppercase()))
                                    .child(div().text_size(px(11.)).text_color(s.text_faint).child(short_time(n.time))),
                            )
                            .when(!n.title.is_empty(), |d| d.child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child(n.title.clone())))
                            .when(!n.text.is_empty(), |d| d.child(div().text_size(px(13.)).text_color(s.text_muted).line_clamp(4).child(n.text.clone())))
                            .when(!buttons.is_empty(), |d| d.child(div().pt(px(6.)).flex().flex_wrap().gap(px(6.)).children(buttons)))
                            .when(replying, |d| {
                                d.child(
                                    div().pt(px(6.)).flex().gap(px(6.)).items_center().child(
                                        s.field().flex_1().h(px(30.)).px(px(12.)).flex().items_center().child(div().flex_1().child(Input::new(&self.reply).appearance(false))),
                                    ).child(pill("send-reply", "Send", s, true).on_click(cx.listener(|this, _, window, cx| this.send_reply(window, cx)))),
                                )
                            }),
                    )
                    .into_any_element(),
            );
        }
        let empty = cards.is_empty();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("notif-drag")
                    .h(px(46.))
                    .flex_none()
                    .px(px(20.))
                    .flex()
                    .items_end()
                    .justify_between()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
                    .child(div().text_size(px(20.)).font_weight(FontWeight::BOLD).child("Notifications"))
                    .child(pill("refresh-n", "Refresh", s, false).on_click(cx.listener(|this, _, _, cx| {
                        if let Some(d) = this.device.clone() {
                            this.core.request_notifications(&d);
                        }
                        cx.notify();
                    }))),
            )
            .child(
                div()
                    .id("notif-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p(px(16.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .children(cards)
                    .when(empty, |d| {
                        d.child(
                            div()
                                .p(px(24.))
                                .text_color(s.text_muted)
                                .text_size(px(13.))
                                .child("No notifications. On your phone, grant KDE Connect notification access and enable the Notification sync plugin for this computer."),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_unpaired(&mut self, d: &DeviceSnapshot, s: &Style, cx: &mut Context<Self>) -> AnyElement {
        let id = d.id.clone();
        let body = match (d.reachable, d.pair_state) {
            (false, _) => div()
                .text_color(s.text_muted)
                .child("This device is offline. Open KDE Connect on it and make sure both are on the same Wi-Fi.")
                .into_any_element(),
            (true, PairState::Requested) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.))
                .child(div().text_color(s.text_muted).child("Accept the request on your phone. Make sure it shows this code:"))
                .child(code_display(d.verification_key.as_deref().unwrap_or("········"), s))
                .into_any_element(),
            (true, _) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(12.))
                .child(div().text_color(s.text_muted).child("Pair to sync messages, notifications and more."))
                .child(pill("pair-btn", "Pair", s, true).on_click(cx.listener(move |this, _, _, cx| {
                    this.core.request_pair(&id);
                    cx.notify();
                })))
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(14.))
            .px(px(40.))
            .child(div().text_size(px(48.)).child(device_glyph(&d.device_type)))
            .child(div().text_size(px(22.)).font_weight(FontWeight::BOLD).child(d.name.clone()))
            .child(body)
            .into_any_element()
    }
}

fn code_display(code: &str, s: &Style) -> Div {
    div()
        .px(px(18.))
        .py(px(10.))
        .rounded(px(14.))
        .bg(s.control)
        .border_1()
        .border_color(s.hairline)
        .text_size(px(30.))
        .font_weight(FontWeight::BOLD)
        .font_family("Menlo")
        .child(code.chars().map(|c| c.to_string()).collect::<Vec<_>>().join(" "))
}

fn render_row(r: &Row, s: &Style) -> AnyElement {
    let out = r.msg.is_outgoing();
    let failed = r.msg.kind == tandem_core::SMS_TYPE_FAILED;
    let (bg, fg) = if out {
        (if failed { s.danger } else { s.bubble_out }, s.bubble_out_text)
    } else {
        (s.bubble_in, s.bubble_in_text)
    };
    let mut col = div().w_full().px(px(18.)).pt(if r.group_start { px(8.) } else { px(2.) }).flex().flex_col();
    if let Some(t) = &r.time_header {
        col = col.child(
            div()
                .w_full()
                .flex()
                .justify_center()
                .pt(px(10.))
                .pb(px(6.))
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(s.text_muted)
                .child(t.clone()),
        );
    }
    if let Some(name) = &r.sender {
        col = col.child(div().pl(px(12.)).pb(px(2.)).text_size(px(11.)).text_color(s.text_muted).child(name.clone()));
    }
    let mut stack = div().flex().flex_col().gap(px(3.)).max_w(px(460.)).when(out, |d| d.items_end()).when(!out, |d| d.items_start());
    for i in &r.images {
        stack = stack.child(img(i.clone()).w(px(220.)).h(px(220.)).rounded(px(16.)).object_fit(ObjectFit::Cover));
    }
    if !r.msg.body.is_empty() {
        stack = stack.child(
            div()
                .px(px(12.))
                .py(px(7.))
                .rounded(s.radius_bubble)
                .bg(bg)
                .text_color(fg)
                .text_size(px(14.))
                .line_height(px(19.))
                .child(r.msg.body.clone()),
        );
    }
    if failed {
        stack = stack.child(div().text_size(px(10.5)).text_color(s.danger).child("Not delivered"));
    }
    col.child(div().w_full().flex().when(out, |d| d.justify_end()).child(stack)).into_any_element()
}

impl Render for TandemApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = st(cx);
        let sidebar = self.render_sidebar(&s, cx).into_any_element();
        let cur = self.current().cloned();

        let main: AnyElement = match &cur {
            Some(d) if d.pair_state != PairState::Paired => s.panel(s.content).relative().flex_1().h_full().children(s.sheen()).child(self.render_unpaired(d, &s, cx)).into_any_element(),
            None => s
                .panel(s.content)
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .text_color(s.text_muted)
                .child(div().text_size(px(44.)).child("📡"))
                .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(s.text).child("Looking for your phone"))
                .child(div().text_size(px(13.)).child("Open KDE Connect (or Zorin Connect) on your phone, on the same Wi-Fi."))
                .child(pill("refresh", "Refresh", &s, false).on_click(cx.listener(|this, _, _, cx| {
                    this.core.refresh_discovery();
                    this.toast("Searching…", cx);
                })))
                .into_any_element(),
            Some(_) if self.section == Section::Notifications => s
                .panel(s.content)
                .relative()
                .flex_1()
                .h_full()
                .overflow_hidden()
                .children(s.sheen())
                .child(self.render_notifications(&s, cx))
                .into_any_element(),
            Some(_) => {
                let list = self.render_conversation_list(&s, cx).into_any_element();
                let thread = self.render_thread(&s, cx);
                div()
                    .flex_1()
                    .h_full()
                    .flex()
                    .gap(s.inset)
                    .child(list)
                    .child(s.panel(s.content).relative().flex_1().h_full().overflow_hidden().children(s.sheen()).child(thread))
                    .into_any_element()
            }
        };

        let pair_modal = self.pair_prompt.clone().map(|(id, code)| {
            let name = self.devices.iter().find(|d| d.id == id).map(|d| d.name.clone()).unwrap_or_default();
            let (a, r) = (id.clone(), id.clone());
            div()
                .absolute()
                .inset_0()
                .bg(hsla(0., 0., 0., 0.35))
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .child(
                    s.panel(if s.is_glass() { s.content.opacity(1.0) } else { s.content })
                        .w(px(380.))
                        .p(px(24.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(12.))
                        .when(!s.is_glass(), |d| d.rounded(px(12.)).border_1().border_color(s.hairline))
                        .child(div().text_size(px(17.)).font_weight(FontWeight::BOLD).child(format!("Pair with {name}?")))
                        .child(div().text_size(px(12.5)).text_color(s.text_muted).child("Check that your phone shows the same code."))
                        .child(code_display(&code, &s))
                        .child(
                            div()
                                .flex()
                                .gap(px(8.))
                                .pt(px(6.))
                                .child(pill("reject", "Reject", &s, false).on_click(cx.listener(move |this, _, _, cx| {
                                    this.core.reject_pair(&r);
                                    this.pair_prompt = None;
                                    cx.notify();
                                })))
                                .child(pill("accept", "Accept", &s, true).on_click(cx.listener(move |this, _, _, cx| {
                                    this.core.accept_pair(&a);
                                    this.pair_prompt = None;
                                    cx.notify();
                                }))),
                        ),
                )
        });

        let toast = self.toast.as_ref().map(|(t, _)| {
            div().absolute().bottom(px(24.)).left_0().right_0().flex().justify_center().child(
                div()
                    .px(px(14.))
                    .py(px(7.))
                    .rounded_full()
                    .bg(if s.dark { hsla(0., 0., 0.18, 0.92) } else { hsla(0., 0., 0.1, 0.85) })
                    .text_color(white())
                    .text_size(px(12.5))
                    .shadow_lg()
                    .child(t.clone()),
            )
        });

        div()
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &ShowMessages, window, cx| {
                this.section = Section::Messages;
                if this.thread.is_some() {
                    this.composer.update(cx, |s, cx| s.focus(window, cx));
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ShowNotifications, window, cx| {
                this.section = Section::Notifications;
                window.focus(&this.focus, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &NewMessage, window, cx| this.start_new_message(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleStyle, window, cx| {
                let next = st(cx).kind.next();
                this.apply_style(next, window, cx);
            }))
            .font_family(s.font.clone())
            .text_color(s.text)
            .bg(s.canvas)
            .child(
                div()
                    .size_full()
                    .flex()
                    .p(s.inset)
                    .gap(s.inset)
                    .child(sidebar)
                    .child(main),
            )
            .children(pair_modal)
            .children(toast)
    }
}
