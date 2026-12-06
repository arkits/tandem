//! The main window: sidebar (device + sections), conversation list, thread view,
//! notifications, pairing.

use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, TimeZone};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use tandem_core::contacts::phone_key;
use tandem_core::{
    Attachment, Call, CallState, Conversation, Core, DeviceSnapshot, Event, MediaAction,
    MediaPlayer, PairState, PhoneNotification, SmsMessage, Transfer, TransferState,
};

use crate::hub::{HubHandle, Viewing};
use crate::settings::{self, CoreHandle, SettingsView};
use crate::style::Style;
use crate::widgets::{self, avatar, device_tile, icon, Icon};

actions!(
    tandem,
    [
        ShowMessages,
        ShowNotifications,
        ShowPhone,
        NewMessage,
        ToggleStyle,
        OpenSettings,
        Quit,
        CloseWindow
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-1", ShowMessages, None),
        KeyBinding::new("cmd-2", ShowNotifications, None),
        KeyBinding::new("cmd-3", ShowPhone, None),
        KeyBinding::new("cmd-n", NewMessage, None),
        KeyBinding::new("cmd-shift-l", ToggleStyle, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
    ]);
    cx.on_action(|_: &OpenSettings, cx| SettingsView::open(cx));
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &ToggleStyle, cx| settings::update(cx, |s| s.style = s.style.next()));
    cx.on_action(|_: &ShowMessages, cx| open_section(Section::Messages, cx));
    cx.on_action(|_: &ShowNotifications, cx| open_section(Section::Notifications, cx));
    cx.on_action(|_: &ShowPhone, cx| open_section(Section::Phone, cx));
    cx.on_action(|_: &NewMessage, cx| {
        open_main(cx);
        with_main(cx, |app, window, cx| app.start_new_message(window, cx));
    });
    cx.set_menus([
        Menu::new("Tandem").items([
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::action("Quit Tandem", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Message", NewMessage),
            MenuItem::action("Close Window", CloseWindow),
        ]),
        Menu::new("View").items([
            MenuItem::action("Messages", ShowMessages),
            MenuItem::action("Notifications", ShowNotifications),
            MenuItem::action("Phone", ShowPhone),
            MenuItem::separator(),
            MenuItem::action("Switch Style", ToggleStyle),
        ]),
    ]);
}

// ------------------------------------------------------------------ main window management

#[derive(Default)]
struct MainWindow {
    handle: Option<AnyWindowHandle>,
    view: Option<WeakEntity<TandemApp>>,
}
impl Global for MainWindow {}

#[derive(Default)]
struct Announced(HashSet<String>);
impl Global for Announced {}

/// True the first time a notification id is seen.
pub fn announce_once(id: &str, cx: &mut App) -> bool {
    cx.default_global::<Announced>().0.insert(id.to_string())
}

pub fn main_window_active(cx: &App) -> bool {
    let Some(h) = cx.try_global::<MainWindow>().and_then(|m| m.handle) else {
        return false;
    };
    cx.active_window() == Some(h)
}

fn with_main(cx: &mut App, f: impl FnOnce(&mut TandemApp, &mut Window, &mut Context<TandemApp>)) {
    let Some((handle, view)) = cx
        .try_global::<MainWindow>()
        .and_then(|m| Some((m.handle?, m.view.clone()?.upgrade()?)))
    else {
        return;
    };
    let _ = handle.update(cx, |_, window, cx| {
        view.update(cx, |app, cx| f(app, window, cx))
    });
}

/// Show the main window, creating it if it was closed.
pub fn open_main(cx: &mut App) {
    let alive = cx
        .try_global::<MainWindow>()
        .and_then(|m| m.handle)
        .is_some_and(|h| {
            h.update(cx, |_, window, _| window.activate_window())
                .is_ok()
        });
    if !alive {
        let style = cx.global::<Style>().clone();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1180.), px(780.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("Tandem".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(20.), px(22.))),
            }),
            window_background: style.window_background,
            window_min_size: Some(size(px(820.), px(520.))),
            app_id: Some("dev.tandem.Tandem".into()),
            ..Default::default()
        };
        if let Ok((handle, view)) = gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| TandemApp::new(window, cx))
        }) {
            cx.set_global(MainWindow {
                handle: Some(handle),
                view: Some(view.downgrade()),
            });
        }
    }
    cx.activate(true);
}

pub fn open_thread_external(thread_id: i64, cx: &mut App) {
    open_main(cx);
    with_main(cx, |app, window, cx| app.open_thread(thread_id, window, cx));
}

/// Show a short message in the main window, if it is open.
pub fn toast_main(msg: impl Into<SharedString>, cx: &mut App) {
    let msg = msg.into();
    with_main(cx, |app, _, cx| app.toast(msg, cx));
}

pub fn open_section(section: Section, cx: &mut App) {
    open_main(cx);
    with_main(cx, |app, window, cx| {
        app.section = section;
        if section == Section::Notifications {
            window.focus(&app.focus, cx);
        }
        cx.notify();
    });
}

// ------------------------------------------------------------------ view

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Messages,
    Notifications,
    Phone,
}

/// Pre-computed row for the thread list.
struct Row {
    msg: SmsMessage,
    time_header: Option<SharedString>,
    group_start: bool,
    sender: Option<SharedString>,
    images: Vec<(Arc<Image>, Attachment)>,
}

/// Row in the (virtualized) conversation column.
#[derive(Clone)]
enum ListRow {
    Conv(Conversation),
    Hit { who: String, msg: SmsMessage },
}

const CONV_ROW_H: f32 = 70.;

pub struct TandemApp {
    core: Core,
    devices: Vec<DeviceSnapshot>,
    device: Option<String>,
    pub section: Section,
    conversations: Rc<Vec<Conversation>>,
    convs_dirty: bool,
    list_rows: Rc<Vec<ListRow>>,
    list_key: Option<String>,
    conv_scroll: UniformListScrollHandle,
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
    expanded_notifications: HashSet<String>,
    pair_prompt: Option<(String, String)>,
    toast: Option<(SharedString, Instant)>,
    pub focus: FocusHandle,
    auto_open_after: Option<Instant>,
    /// Ringing or ongoing call, per device.
    call: Option<(String, Call)>,
    transfers: Vec<Transfer>,
    players: Vec<MediaPlayer>,
    /// Files staged in the composer, sent as MMS with the text.
    attachments: Vec<PathBuf>,
    was_ringing: bool,
    _subs: Vec<Subscription>,
}

impl TandemApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let core = cx.global::<CoreHandle>().0.clone();
        let hub = cx.global::<HubHandle>().0.clone();
        let composer = cx.new(|cx| InputState::new(window, cx).placeholder("Text Message · SMS"));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let recipient = cx.new(|cx| InputState::new(window, cx).placeholder("Phone number"));
        let reply = cx.new(|cx| InputState::new(window, cx).placeholder("Reply…"));

        let subs = vec![
            cx.subscribe_in(&hub, window, |this, _, e: &Event, window, cx| {
                this.on_event(e.clone(), window, cx)
            }),
            cx.subscribe_in(&composer, window, |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { shift: false, .. } = ev {
                    this.send_composer(window, cx);
                }
            }),
            cx.subscribe_in(&search, window, |this, input, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev {
                    this.query = input.read(cx).value().to_string();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&reply, window, |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { shift: false, .. } = ev {
                    this.send_reply(window, cx);
                }
            }),
            cx.observe_window_appearance(window, |_, _, cx| settings::apply(cx)),
            cx.observe_window_activation(window, |this, window, cx| {
                this.update_viewing(window.is_window_active(), cx)
            }),
        ];

        let thread_list = ListState::new(0, ListAlignment::Bottom, px(800.));
        let weak = cx.entity().downgrade();
        thread_list.set_scroll_handler(move |ev, _window, cx| {
            if ev.visible_range.start == 0 && ev.is_scrolled {
                let _ = weak.update(cx, |this, cx| this.maybe_load_older(cx));
            }
        });

        // Toast expiry; open the newest thread once the initial sync settles.
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let alive = this.update_in(cx, |this, window, cx| {
                if this
                    .auto_open_after
                    .is_some_and(|t| t.elapsed() > Duration::from_millis(1200))
                {
                    this.auto_open_after = None;
                    if this.thread.is_none() && !this.composing_new {
                        this.ensure_conversations();
                        if let Some(first) = this.conversations.first().map(|c| c.thread_id) {
                            this.open_thread(first, window, cx);
                        }
                    }
                }
                if this.was_ringing != crate::platform::is_ringing() {
                    this.was_ringing = !this.was_ringing;
                    cx.notify();
                }
                if this
                    .toast
                    .as_ref()
                    .is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(4))
                {
                    this.toast = None;
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();

        let devices = core.devices();
        let pair_prompt = devices
            .iter()
            .find(|d| d.pair_state == PairState::RequestedByPeer)
            .map(|d| (d.id.clone(), d.verification_key.clone().unwrap_or_default()));
        let mut app = TandemApp {
            devices,
            core,
            device: None,
            section: Section::Messages,
            conversations: Rc::new(vec![]),
            convs_dirty: true,
            list_rows: Rc::new(vec![]),
            list_key: None,
            conv_scroll: UniformListScrollHandle::new(),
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
            expanded_notifications: HashSet::new(),
            pair_prompt,
            toast: None,
            focus: cx.focus_handle(),
            auto_open_after: Some(Instant::now()),
            call: None,
            transfers: vec![],
            players: vec![],
            attachments: vec![],
            was_ringing: false,
            _subs: subs,
        };
        app.auto_select_device();
        window.focus(&app.focus, cx);
        app
    }

    fn update_viewing(&self, active: bool, cx: &mut App) {
        let v = match (
            &self.device,
            self.thread,
            active && self.section == Section::Messages,
        ) {
            (Some(d), Some(t), true) => Some((d.clone(), t)),
            _ => None,
        };
        cx.set_global(Viewing(v));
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
            .or_else(|| {
                self.devices
                    .iter()
                    .find(|d| d.pair_state == PairState::Paired)
            })
            .or_else(|| {
                self.devices.iter().find(|d| {
                    d.reachable && d.device_type != "desktop" && d.device_type != "laptop"
                })
            })
            .or_else(|| self.devices.first());
        if let Some(d) = pick {
            self.select_device(d.id.clone());
        }
    }

    fn select_device(&mut self, id: String) {
        self.device = Some(id.clone());
        self.thread = None;
        self.auto_open_after = Some(Instant::now());
        self.rows = Rc::new(vec![]);
        self.thread_list.reset(0);
        self.convs_dirty = true;
        self.notifications = self.core.notifications(&id);
        self.players = self.core.media_players(&id);
        self.transfers = self.core.transfers();
        self.call = self.core.current_call(&id).map(|c| (id.clone(), c));
        self.attachments.clear();
    }

    /// Conversations are recomputed lazily (at most once per frame), so bursts of
    /// sync packets do not each rebuild the list.
    fn ensure_conversations(&mut self) {
        if self.convs_dirty {
            self.conversations = Rc::new(
                self.device
                    .as_ref()
                    .map(|d| self.core.conversations(d))
                    .unwrap_or_default(),
            );
            self.convs_dirty = false;
            self.list_key = None;
        }
    }

    fn ensure_list_rows(&mut self) {
        self.ensure_conversations();
        let q = self.query.trim().to_lowercase();
        if self.list_key.as_deref() == Some(q.as_str()) {
            return;
        }
        let rows: Vec<ListRow> = if q.is_empty() {
            self.conversations
                .iter()
                .cloned()
                .map(ListRow::Conv)
                .collect()
        } else {
            let mut rows: Vec<ListRow> = self
                .conversations
                .iter()
                .filter(|c| {
                    c.display_name.to_lowercase().contains(&q)
                        || c.addresses.iter().any(|a| a.contains(&q))
                        || c.latest.body.to_lowercase().contains(&q)
                })
                .cloned()
                .map(ListRow::Conv)
                .collect();
            if q.len() >= 2 {
                if let Some(d) = &self.device {
                    for m in self.core.search_messages(d, &q, 50) {
                        let who = m
                            .addresses
                            .first()
                            .map(|a| self.core.contact_name(d, a))
                            .unwrap_or_default();
                        rows.push(ListRow::Hit { who, msg: m });
                    }
                }
            }
            rows
        };
        self.list_rows = Rc::new(rows);
        self.list_key = Some(q);
    }

    fn on_event(&mut self, e: Event, window: &mut Window, cx: &mut Context<Self>) {
        match e {
            Event::DeviceChanged(snap) => {
                match self.devices.iter_mut().find(|d| d.id == snap.id) {
                    Some(d) => *d = snap,
                    None => self.devices.push(snap),
                }
                self.devices.sort_by(|a, b| {
                    (b.pair_state == PairState::Paired, b.reachable, &a.name).cmp(&(
                        a.pair_state == PairState::Paired,
                        a.reachable,
                        &b.name,
                    ))
                });
                if let Some(cur) = self.current() {
                    if cur.pair_state != PairState::Paired || !cur.reachable {
                        if let Some(p) = self
                            .devices
                            .iter()
                            .find(|d| d.pair_state == PairState::Paired && d.reachable)
                        {
                            let id = p.id.clone();
                            if Some(&id) != self.device.as_ref() {
                                self.select_device(id);
                            }
                        }
                    }
                }
                if let Some(d) = self
                    .devices
                    .iter()
                    .find(|d| d.pair_state == PairState::RequestedByPeer)
                {
                    if self.pair_prompt.is_none() {
                        self.pair_prompt =
                            Some((d.id.clone(), d.verification_key.clone().unwrap_or_default()));
                    }
                }
                self.auto_select_device();
            }
            Event::DeviceRemoved { device_id } => {
                self.devices.retain(|d| d.id != device_id);
                if self.device.as_deref() == Some(&device_id) {
                    self.device = None;
                    self.auto_select_device();
                }
            }
            Event::PairRequested {
                device_id,
                verification_key,
            } => {
                self.pair_prompt = Some((device_id, verification_key));
            }
            Event::Paired { device_id } => {
                self.pair_prompt = None;
                self.select_device(device_id);
                self.auto_open_after = Some(Instant::now());
                self.toast("Paired", cx);
            }
            Event::PairingFailed { reason, .. } => {
                self.pair_prompt = None;
                self.toast(format!("Pairing failed: {reason}"), cx);
            }
            Event::Unpaired { device_id } => {
                if self.device.as_deref() == Some(&device_id) {
                    self.convs_dirty = true;
                    self.notifications.clear();
                    self.thread = None;
                }
                self.toast("Unpaired", cx);
            }
            Event::Ping { device_id, .. } => {
                let name = self
                    .devices
                    .iter()
                    .find(|d| d.id == device_id)
                    .map(|d| d.name.clone())
                    .unwrap_or_default();
                self.toast(format!("Ping from {name}"), cx);
            }
            Event::SmsChanged {
                device_id,
                thread_ids,
            } => {
                if self.device.as_deref() == Some(&device_id) {
                    self.convs_dirty = true;
                    if let Some(to) = self.pending_new_to.clone() {
                        self.ensure_conversations();
                        if let Some(c) = self
                            .conversations
                            .iter()
                            .find(|c| c.addresses.iter().any(|a| phone_key(a) == to))
                        {
                            let tid = c.thread_id;
                            self.pending_new_to = None;
                            self.open_thread(tid, window, cx);
                        }
                    }
                    match self.thread {
                        Some(t) if thread_ids.is_empty() || thread_ids.contains(&t) => {
                            self.reload_thread(false, cx)
                        }
                        None if !self.composing_new => self.auto_open_after = Some(Instant::now()),
                        _ => {}
                    }
                }
            }
            Event::ContactsChanged { device_id } => {
                if self.device.as_deref() == Some(&device_id) {
                    self.convs_dirty = true;
                    if self.thread.is_some() {
                        self.reload_thread(false, cx);
                    }
                }
            }
            Event::NotificationPosted { device_id, .. }
            | Event::NotificationRemoved { device_id, .. } => {
                if self.device.as_deref() == Some(&device_id) {
                    self.notifications = self.core.notifications(&device_id);
                }
            }
            Event::SendFailed { device_id, reason } => {
                if self.device.as_deref() == Some(&device_id) {
                    self.toast(format!("Message not sent: {reason}"), cx);
                }
            }
            Event::Call { device_id, call } => match call.state {
                CallState::Ringing | CallState::Talking => self.call = Some((device_id, call)),
                CallState::Missed | CallState::Ended => {
                    if call.state == CallState::Missed && self.device.as_deref() == Some(&device_id)
                    {
                        self.toast(format!("Missed call from {}", call.name), cx);
                    }
                    if self.call.as_ref().is_some_and(|(d, _)| *d == device_id) {
                        self.call = None;
                    }
                }
            },
            Event::TransferChanged(t) => {
                self.transfers = self.core.transfers();
                if !t.incoming
                    && t.state == TransferState::Finished
                    && self.device.as_deref() == Some(&t.device_id)
                {
                    self.toast(format!("Sent {}", t.name), cx);
                }
            }
            Event::MediaChanged { device_id } => {
                if self.device.as_deref() != Some(&device_id) {
                    return;
                }
                self.players = self.core.media_players(&device_id);
            }
            Event::CommandRun { name, .. } => self.toast(format!("Ran “{name}”"), cx),
            Event::FindMyDevice { .. } => {}
            Event::SmsReceived { .. }
            | Event::GmChanged(_)
            | Event::Log(_)
            | Event::ShareReceived { .. }
            | Event::ClipboardReceived { .. }
            | Event::SftpReady { .. }
            | Event::AttachmentReady { .. } => return,
        }
        cx.notify();
    }

    // ------------------------------------------------------------ messages

    pub fn open_thread(&mut self, thread_id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dev) = self.device.clone() else {
            return;
        };
        self.composing_new = false;
        self.section = Section::Messages;
        self.thread = Some(thread_id);
        self.loading_older = false;
        self.reload_thread(true, cx);
        self.core.request_thread(&dev, thread_id, None, 50);
        let rcs = self
            .core
            .conversations(&dev)
            .iter()
            .any(|c| c.thread_id == thread_id && c.rcs);
        let hint = if rcs {
            "RCS Message"
        } else {
            "Text Message · SMS"
        };
        self.composer.update(cx, |s, cx| {
            s.set_placeholder(hint, window, cx);
            s.focus(window, cx)
        });
        self.update_viewing(window.is_window_active(), cx);
        cx.notify();
    }

    fn maybe_load_older(&mut self, cx: &mut Context<Self>) {
        let (Some(dev), Some(t)) = (self.device.clone(), self.thread) else {
            return;
        };
        if self.loading_older || self.rows.len() < 20 {
            return;
        }
        self.loading_older = true;
        self.core.load_older(&dev, t, 50);
        cx.notify();
    }

    fn reload_thread(&mut self, reset: bool, cx: &mut App) {
        let (Some(dev), Some(t)) = (self.device.clone(), self.thread) else {
            return;
        };
        let msgs = self.core.thread(&dev, t);
        let group = msgs.iter().any(|m| m.is_group());
        let mut rows = Vec::with_capacity(msgs.len());
        let mut prev: Option<&SmsMessage> = None;
        for m in &msgs {
            let gap = prev.map_or(i64::MAX, |p| m.date - p.date);
            let time_header =
                (gap > 60 * 60 * 1000).then(|| SharedString::from(header_time(m.date)));
            let same_sender = prev.is_some_and(|p| {
                p.is_outgoing() == m.is_outgoing() && p.addresses.first() == m.addresses.first()
            });
            let group_start = time_header.is_some() || !same_sender || gap > 5 * 60 * 1000;
            let sender = (group && !m.is_outgoing() && group_start)
                .then(|| {
                    m.addresses
                        .first()
                        .map(|a| SharedString::from(self.core.contact_name(&dev, a)))
                })
                .flatten();
            let images = m
                .attachments
                .iter()
                .filter_map(|a| Some((crate::images::image(a.thumbnail.as_ref()?, cx)?, a.clone())))
                .collect();
            rows.push(Row {
                msg: m.clone(),
                time_header,
                group_start,
                sender,
                images,
            });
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
        let Some(dev) = self.device.clone() else {
            return;
        };
        let text = self.composer.read(cx).value().trim().to_string();
        if text.is_empty() && self.attachments.is_empty() {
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
        } else if let Some(c) = self
            .thread
            .and_then(|t| self.conversations.iter().find(|c| c.thread_id == t))
        {
            c.addresses.clone()
        } else {
            return;
        };
        let sub_id = self.rows.last().map(|r| r.msg.sub_id);
        if !self.attachments.is_empty() {
            match self
                .core
                .send_mms(&dev, &addresses, &text, &self.attachments, sub_id)
            {
                Ok(()) => {
                    self.attachments.clear();
                    self.composer
                        .update(cx, |s, cx| s.set_value("", window, cx));
                }
                Err(e) => self.toast(format!("Not sent: {e}"), cx),
            }
            return;
        }
        if self.core.send_sms(&dev, &addresses, &text, sub_id) {
            self.composer
                .update(cx, |s, cx| s.set_value("", window, cx));
        } else {
            self.toast("Phone is not reachable", cx);
        }
    }

    pub fn start_new_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.section = Section::Messages;
        self.composing_new = true;
        self.thread = None;
        self.rows = Rc::new(vec![]);
        self.thread_list.reset(0);
        self.recipient.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        self.update_viewing(false, cx);
        cx.notify();
    }

    fn pick_attachments(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    this.attachments.extend(paths);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn open_attachment(&mut self, a: &Attachment, cx: &mut Context<Self>) {
        let Some(dev) = self.device.clone() else {
            return;
        };
        if self
            .core
            .attachment_path(&dev, &a.unique_identifier, &a.mime_type)
            .is_none()
        {
            self.toast("Downloading…", cx);
        }
        if !self
            .core
            .request_attachment(&dev, a.part_id, &a.unique_identifier, &a.mime_type)
        {
            self.toast("Phone is not reachable", cx);
        }
    }

    // ------------------------------------------------------------ phone

    fn send_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(dev) = self.device.clone() else {
            return;
        };
        let n = paths.len();
        if self.core.send_files(&dev, paths) {
            self.toast(
                if n == 1 {
                    "Sending 1 file…".to_string()
                } else {
                    format!("Sending {n} files…")
                },
                cx,
            );
        } else {
            self.toast("Phone is not reachable", cx);
        }
    }

    fn pick_files_to_send(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Send".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |this, cx| this.send_files(paths, cx));
            }
        })
        .detach();
    }

    fn send_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(dev) = self.device.clone() else {
            return;
        };
        match crate::desktop::clipboard_text().filter(|t| !t.is_empty()) {
            Some(text) if self.core.send_clipboard(&dev, &text) => self.toast("Clipboard sent", cx),
            Some(_) => self.toast("Phone is not reachable", cx),
            None => self.toast("The clipboard has no text", cx),
        }
    }

    fn browse_phone(&mut self, cx: &mut Context<Self>) {
        let Some(dev) = self.device.clone() else {
            return;
        };
        if self.core.browse_files(&dev) {
            self.toast("Opening your phone's files…", cx);
        } else {
            self.toast("Phone is not reachable", cx);
        }
    }

    // ------------------------------------------------------------ notifications

    fn send_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(dev), Some(id)) = (self.device.clone(), self.replying_to.clone()) else {
            return;
        };
        let Some(n) = self.notifications.iter().find(|n| n.id == id) else {
            return;
        };
        let Some(reply_id) = n.reply_id.clone() else {
            return;
        };
        let text = self.reply.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        self.core.reply_notification(&dev, &reply_id, &text);
        self.reply.update(cx, |s, cx| s.set_value("", window, cx));
        self.replying_to = None;
        self.toast("Reply sent", cx);
    }
}

// ------------------------------------------------------------------ shared helpers

pub fn pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    s: &Style,
    primary: bool,
) -> Stateful<Div> {
    let (bg, fg) = if primary {
        (s.accent, s.accent_text)
    } else {
        (s.control, s.text)
    };
    let hover = if primary {
        s.accent.opacity(0.85)
    } else {
        s.hover
    };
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
        .when(!primary && s.is_glass(), |d| {
            d.border_1().border_color(s.hairline)
        })
        .hover(move |d| d.bg(hover))
        .child(label.into())
}

pub fn icon_button(id: impl Into<ElementId>, i: Icon, s: &Style) -> Stateful<Div> {
    let h = s.hover;
    div()
        .id(id.into())
        .size(px(28.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .hover(move |d| d.bg(h))
        .child(icon(i, px(16.), s.text_muted))
}

pub fn short_time(ms: i64) -> String {
    let Some(t) = Local.timestamp_millis_opt(ms).single() else {
        return String::new();
    };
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

/// Android-style relative time: "now", "5m", "3h", "2d", then a date.
pub fn rel_time(ms: i64) -> String {
    let secs = (chrono::Utc::now().timestamp_millis() - ms).max(0) / 1000;
    match secs {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        86_400..=604_799 => format!("{}d", secs / 86_400),
        _ => short_time(ms),
    }
}

fn human_size(bytes: u64) -> String {
    let b = bytes as f64;
    if b < 1024.0 {
        format!("{bytes} B")
    } else if b < 1024.0 * 1024.0 {
        format!("{:.0} KB", b / 1024.0)
    } else if b < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", b / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", b / (1024.0 * 1024.0 * 1024.0))
    }
}

fn header_time(ms: i64) -> String {
    let Some(t) = Local.timestamp_millis_opt(ms).single() else {
        return String::new();
    };
    let now = Local::now();
    let days = (now.date_naive() - t.date_naive()).num_days();
    match days {
        0 => format!("Today {}", t.format("%-I:%M %p")),
        1 => format!("Yesterday {}", t.format("%-I:%M %p")),
        2..=6 => t.format("%A %-I:%M %p").to_string(),
        _ => t.format("%a, %b %-d at %-I:%M %p").to_string(),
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
        .child(
            code.chars()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join(" "),
        )
}

fn empty_state(i: Icon, title: &str, detail: &str, s: &Style) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(10.))
        .text_color(s.text_muted)
        .child(
            div()
                .size(px(64.))
                .rounded_full()
                .bg(s.control)
                .flex()
                .items_center()
                .justify_center()
                .child(icon(i, px(30.), s.text_muted)),
        )
        .child(
            div()
                .text_size(px(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(s.text)
                .child(title.to_string()),
        )
        .when(!detail.is_empty(), |d| {
            d.child(div().text_size(px(13.)).child(detail.to_string()))
        })
}

type OpenAttachment = Rc<dyn Fn(&Attachment, &mut App)>;

fn render_row(r: &Row, s: &Style, open: &OpenAttachment) -> AnyElement {
    let out = r.msg.is_outgoing();
    let failed = r.msg.kind == tandem_core::SMS_TYPE_FAILED;
    let (bg, fg) = if out {
        (
            if failed { s.danger } else { s.bubble_out },
            s.bubble_out_text,
        )
    } else {
        (s.bubble_in, s.bubble_in_text)
    };
    let mut col = div()
        .w_full()
        .px(px(18.))
        .pt(if r.group_start { px(8.) } else { px(2.) })
        .flex()
        .flex_col();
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
        col = col.child(
            div()
                .pl(px(12.))
                .pb(px(2.))
                .text_size(px(11.))
                .text_color(s.text_muted)
                .child(name.clone()),
        );
    }
    let mut stack = div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .max_w(px(460.))
        .when(out, |d| d.items_end())
        .when(!out, |d| d.items_start());
    for (ix, (i, a)) in r.images.iter().enumerate() {
        let (open, a) = (open.clone(), a.clone());
        stack = stack.child(
            div()
                .id(SharedString::from(format!(
                    "att-{}-{}-{ix}",
                    r.msg.uid, r.msg.date
                )))
                .cursor_pointer()
                .on_click(move |_, _, cx| open(&a, cx))
                .child(
                    img(i.clone())
                        .w(px(220.))
                        .h(px(220.))
                        .rounded(px(16.))
                        .object_fit(ObjectFit::Cover),
                ),
        );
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
        stack = stack.child(
            div()
                .text_size(px(10.5))
                .text_color(s.danger)
                .child("Not delivered"),
        );
    }
    col.child(
        div()
            .w_full()
            .flex()
            .when(out, |d| d.justify_end())
            .child(stack),
    )
    .into_any_element()
}

// ------------------------------------------------------------------ rendering

impl TandemApp {
    fn render_sidebar(&mut self, s: &Style, cx: &mut Context<Self>) -> impl IntoElement {
        let cur = self.current().cloned();
        let unread = self.conversations.iter().filter(|c| c.unread).count();
        let notif_count = self.notifications.len();
        let active_transfers = self
            .transfers
            .iter()
            .filter(|t| {
                t.state == TransferState::Running && Some(&t.device_id) == self.device.as_ref()
            })
            .count();
        let call = self
            .call
            .clone()
            .filter(|(d, _)| Some(d) == self.device.as_ref())
            .map(|(_, c)| c);

        let device_card = match &cur {
            None => div()
                .mx(px(8.))
                .p(px(12.))
                .flex()
                .items_center()
                .gap(px(10.))
                .text_color(s.text_muted)
                .text_size(px(12.5))
                .child(icon(Icon::Radar, px(18.), s.text_muted))
                .child("Looking for devices…")
                .into_any_element(),
            Some(d) => {
                let paired_live = d.reachable && d.pair_state == PairState::Paired;
                let status = if !d.reachable {
                    "Offline"
                } else if d.pair_state != PairState::Paired {
                    "Not paired"
                } else {
                    "Connected"
                };
                let dot = if paired_live { s.success } else { s.text_faint };
                let id = d.id.clone();
                let id2 = d.id.clone();
                div()
                    .mx(px(8.))
                    .p(px(12.))
                    .rounded(if s.is_glass() { px(16.) } else { px(8.) })
                    .bg(s.control)
                    .when(s.is_glass(), |d| d.border_1().border_color(s.hairline))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(device_tile(&d.device_type, px(34.), s))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_size(px(13.5))
                                            .truncate()
                                            .child(d.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(5.))
                                            .child(div().size(px(6.)).rounded_full().bg(dot))
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(s.text_muted)
                                                    .child(status),
                                            ),
                                    ),
                            ),
                    )
                    .when(
                        paired_live && (d.battery.is_some() || d.signal.is_some()),
                        |c| {
                            c.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_size(px(11.5))
                                    .text_color(s.text_muted)
                                    .when_some(d.battery.clone(), |e, b| {
                                        e.child(widgets::battery(b.charge, b.charging, s))
                                            .child(div().mr(px(8.)).child(format!("{}%", b.charge)))
                                    })
                                    .when_some(d.signal.clone(), |e, (sig, net)| {
                                        e.child(widgets::signal(sig, s)).child(net)
                                    }),
                            )
                        },
                    )
                    .when(paired_live, |c| {
                        c.child(
                            div()
                                .flex()
                                .gap(px(6.))
                                .child(pill("ping", "Ping", s, false).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.core.ping(&id, Some("Hello from Tandem"));
                                        this.toast("Ping sent", cx);
                                    },
                                )))
                                .child(pill("ring", "Find phone", s, false).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.core.find_my_phone(&id2);
                                        this.toast("Ringing your phone", cx);
                                    },
                                ))),
                        )
                    })
                    .when_some(call.filter(|_| paired_live), |c, call| {
                        let id = d.id.clone();
                        let ringing = call.state == CallState::Ringing;
                        c.child(
                            div()
                                .pt(px(8.))
                                .border_t_1()
                                .border_color(s.hairline)
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(icon(Icon::Call, px(15.), s.success))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .truncate()
                                                .child(call.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(s.text_muted)
                                                .child(if ringing {
                                                    "Incoming call"
                                                } else {
                                                    "On a call"
                                                }),
                                        ),
                                )
                                .when(ringing, |r| {
                                    r.child(icon_button("mute-ringer", Icon::BellOff, s).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.core.mute_ringer(&id);
                                            this.toast("Ringer muted", cx);
                                        }),
                                    ))
                                }),
                        )
                    })
                    .into_any_element()
            }
        };

        let nav = |id: &'static str,
                   label: &'static str,
                   i: Icon,
                   count: usize,
                   section: Section,
                   cx: &mut Context<Self>| {
            let active = self.section == section;
            let h = s.hover;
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
                .hover(move |d| d.bg(h))
                .child(icon(i, px(17.), s.accent))
                .child(div().flex_1().text_size(px(13.5)).child(label))
                .when(count > 0, |d| {
                    let primary = section == Section::Messages;
                    d.child(
                        div()
                            .px(px(7.))
                            .py(px(1.))
                            .rounded_full()
                            .bg(if primary { s.accent } else { s.control })
                            .text_color(if primary { s.accent_text } else { s.text_muted })
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(count.to_string()),
                    )
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.section = section;
                    window.focus(&this.focus, cx);
                    this.update_viewing(window.is_window_active(), cx);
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
                    (true, PairState::Paired) => "Connected",
                    (true, _) => "Available",
                    (false, _) => "Offline",
                };
                let h = s.hover;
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
                    .hover(move |d| d.bg(h))
                    .child(icon(
                        Icon::for_device(&d.device_type),
                        px(16.),
                        s.text_muted,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .flex_1()
                            .child(div().text_size(px(12.5)).truncate().child(d.name.clone()))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(s.text_muted)
                                    .child(state),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_device(id.clone());
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();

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
            .child(nav(
                "nav-msgs",
                "Messages",
                Icon::Messages,
                unread,
                Section::Messages,
                cx,
            ))
            .child(nav(
                "nav-notifs",
                "Notifications",
                Icon::Bell,
                notif_count,
                Section::Notifications,
                cx,
            ))
            .child(nav(
                "nav-phone",
                "Phone",
                Icon::Phone,
                active_transfers,
                Section::Phone,
                cx,
            ))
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
                    .p(px(10.))
                    .pl(px(16.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(icon(Icon::Laptop, px(13.), s.text_faint))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(s.text_faint)
                            .child(self.core.identity().name.clone()),
                    )
                    .child(
                        icon_button("settings", Icon::Settings, s)
                            .on_click(|_, _, cx| SettingsView::open(cx)),
                    ),
            )
    }

    fn render_list_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let s = cx.global::<Style>().clone();
        let rows = self.list_rows.clone();
        let selected = if self.composing_new {
            None
        } else {
            self.thread
        };
        range
            .filter_map(|ix| rows.get(ix).map(|r| (ix, r)))
            .map(|(ix, r)| {
                let (tid, name, photo, time, snippet, unread, outgoing) = match r {
                    ListRow::Conv(c) => {
                        let snippet =
                            if c.latest.body.is_empty() && !c.latest.attachments.is_empty() {
                                "Attachment".to_string()
                            } else {
                                c.latest.body.replace('\n', " ")
                            };
                        (
                            c.thread_id,
                            c.display_name.clone(),
                            c.avatar.clone(),
                            c.latest.date,
                            snippet,
                            c.unread,
                            c.latest.is_outgoing(),
                        )
                    }
                    ListRow::Hit { who, msg } => (
                        msg.thread_id,
                        who.clone(),
                        None,
                        msg.date,
                        msg.body.replace('\n', " "),
                        false,
                        msg.is_outgoing(),
                    ),
                };
                let sel = matches!(r, ListRow::Conv(_)) && selected == Some(tid);
                let (fg, muted) = if sel {
                    (s.selection_text, s.selection_text.opacity(0.8))
                } else {
                    (s.text, s.text_muted)
                };
                let av = avatar(&name, photo.as_ref(), px(42.), &s, cx);
                let h = s.hover;
                div()
                    .id(("row", ix as u64))
                    .h(px(CONV_ROW_H))
                    .px(px(8.))
                    .py(px(2.))
                    .child(
                        div()
                            .size_full()
                            .px(px(10.))
                            .rounded(s.radius_row)
                            .flex()
                            .gap(px(10.))
                            .items_center()
                            .cursor_pointer()
                            .when(sel, |d| d.bg(s.selection))
                            .when(!sel, |d| d.hover(move |d| d.bg(h)))
                            .child(div().w(px(8.)).flex_none().child(
                                div().size(px(8.)).rounded_full().when(unread, |d| {
                                    d.bg(if sel { s.selection_text } else { s.accent })
                                }),
                            ))
                            .child(av)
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
                                            .when(matches!(r, ListRow::Hit { .. }), |d| {
                                                d.child(icon(Icon::Search, px(11.), muted))
                                            })
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(13.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(fg)
                                                    .child(name),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_size(px(11.5))
                                                    .text_color(muted)
                                                    .child(short_time(time)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .line_height(px(16.))
                                            .text_color(muted)
                                            .line_clamp(2)
                                            .child(format!(
                                                "{}{}",
                                                if outgoing { "You: " } else { "" },
                                                snippet
                                            )),
                                    ),
                            ),
                    )
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_thread(tid, window, cx)),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn render_conversation_list(&mut self, s: &Style, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_list_rows();
        let n = self.list_rows.len();
        let paired = self
            .current()
            .is_some_and(|d| d.pair_state == PairState::Paired);
        let searching = !self.query.trim().is_empty();

        div()
            .w(px(320.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .when(!s.is_glass(), |d| {
                d.bg(s.content).border_r_1().border_color(s.hairline)
            })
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
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .child("Messages"),
                    )
                    .child(icon_button("compose", Icon::Compose, s).on_click(
                        cx.listener(|this, _, window, cx| this.start_new_message(window, cx)),
                    )),
            )
            .child(
                div().px(px(12.)).py(px(10.)).child(
                    s.field()
                        .px(px(10.))
                        .h(px(30.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(icon(Icon::Search, px(14.), s.text_faint))
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.search).appearance(false).cleanable(true)),
                        ),
                ),
            )
            .child(if n == 0 {
                div()
                    .flex_1()
                    .p(px(24.))
                    .text_size(px(12.5))
                    .text_color(s.text_muted)
                    .child(if !paired {
                        "Pair with your phone to see messages."
                    } else if searching {
                        "No results"
                    } else {
                        "Syncing conversations…"
                    })
                    .into_any_element()
            } else {
                uniform_list(
                    "conv-list",
                    n,
                    cx.processor(|this, range: Range<usize>, _window, cx| {
                        this.render_list_rows(range, cx)
                    }),
                )
                .track_scroll(&self.conv_scroll)
                .flex_1()
                .pb(px(10.))
                .into_any_element()
            })
    }

    fn render_thread(&mut self, s: &Style, cx: &mut Context<Self>) -> AnyElement {
        let conv = self
            .thread
            .and_then(|t| self.conversations.iter().find(|c| c.thread_id == t))
            .cloned();
        if conv.is_none() && !self.composing_new {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(14.))
                .child(empty_state(
                    Icon::Messages,
                    "No conversation selected",
                    "",
                    s,
                ))
                .child(pill("new-empty", "New Message", s, true).on_click(
                    cx.listener(|this, _, window, cx| this.start_new_message(window, cx)),
                ))
                .into_any_element();
        }
        let header = if self.composing_new {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .child(
                    div()
                        .text_color(s.text_muted)
                        .text_size(px(13.))
                        .child("To:"),
                )
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&self.recipient).appearance(false)),
                )
                .into_any_element()
        } else {
            let c = conv.clone().unwrap();
            let av = avatar(&c.display_name, c.avatar.as_ref(), px(30.), s, cx);
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(av)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(c.display_name.clone()),
                                )
                                .when(c.rcs, |d| {
                                    d.child(
                                        div()
                                            .px(px(5.))
                                            .rounded(px(4.))
                                            .border_1()
                                            .border_color(s.accent.opacity(0.5))
                                            .text_color(s.accent)
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child("RCS"),
                                    )
                                }),
                        )
                        .when(c.display_name != c.addresses.join(", "), |d| {
                            d.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(s.text_muted)
                                    .child(c.addresses.join(", ")),
                            )
                        }),
                )
                .into_any_element()
        };

        let rows = self.rows.clone();
        let weak = cx.entity().downgrade();
        let open: OpenAttachment = Rc::new(move |a, cx| {
            let _ = weak.update(cx, |this, cx| this.open_attachment(a, cx));
        });
        let list_el = list(self.thread_list.clone(), move |ix, _window, cx| {
            let s = cx.global::<Style>().clone();
            let Some(r) = rows.get(ix) else {
                return div().into_any_element();
            };
            render_row(r, &s, &open)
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
            .child(div().flex_1().min_h_0().relative().child(list_el).when(
                self.loading_older,
                |d| {
                    d.child(
                        div()
                            .absolute()
                            .top(px(8.))
                            .left_0()
                            .right_0()
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .px(px(10.))
                                    .py(px(3.))
                                    .rounded_full()
                                    .bg(s.control)
                                    .text_size(px(11.))
                                    .text_color(s.text_muted)
                                    .child("Loading earlier messages…"),
                            ),
                    )
                },
            ))
            .when(!self.attachments.is_empty(), |d| {
                d.child(
                    div()
                        .px(px(12.))
                        .pt(px(8.))
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .children(self.attachments.iter().enumerate().map(|(ix, p)| {
                            let name = p
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default();
                            div()
                                .id(SharedString::from(format!("staged-{ix}")))
                                .px(px(10.))
                                .py(px(4.))
                                .rounded_full()
                                .bg(s.control)
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_size(px(12.))
                                .child(icon(Icon::Paperclip, px(12.), s.text_muted))
                                .child(name)
                                .child(icon(Icon::Close, px(12.), s.text_muted))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if ix < this.attachments.len() {
                                        this.attachments.remove(ix);
                                    }
                                    cx.notify();
                                }))
                        })),
                )
            })
            .child(
                div()
                    .p(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        icon_button("attach", Icon::Paperclip, s)
                            .on_click(cx.listener(|this, _, _, cx| this.pick_attachments(cx))),
                    )
                    .child(
                        s.field()
                            .flex_1()
                            .min_h(px(34.))
                            .px(px(14.))
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.composer).appearance(false)),
                            ),
                    )
                    .child({
                        let a = s.accent.opacity(0.85);
                        div()
                            .id("send")
                            .size(px(30.))
                            .flex_none()
                            .rounded_full()
                            .bg(s.accent)
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |d| d.bg(a))
                            .child(icon(Icon::Send, px(16.), s.accent_text))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.send_composer(window, cx)),
                            )
                    }),
            )
            .into_any_element()
    }

    fn render_notifications(&mut self, s: &Style, cx: &mut Context<Self>) -> AnyElement {
        // Group like Android: conversations (replyable) by sender, everything else per notification.
        let mut convo_groups: Vec<(String, Vec<PhoneNotification>)> = Vec::new();
        let mut other_groups: Vec<(String, Vec<PhoneNotification>)> = Vec::new();
        for n in &self.notifications {
            let (groups, key) = if n.reply_id.is_some() {
                (
                    &mut convo_groups,
                    format!("c\u{1}{}\u{1}{}", n.app_name, n.title),
                )
            } else {
                (&mut other_groups, format!("n\u{1}{}", n.id))
            };
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => v.push(n.clone()),
                None => groups.push((key, vec![n.clone()])),
            }
        }
        for groups in [&mut convo_groups, &mut other_groups] {
            for (_, v) in groups.iter_mut() {
                v.sort_by_key(|n| std::cmp::Reverse(n.time));
            }
            groups.sort_by_key(|(_, v)| std::cmp::Reverse(v[0].time));
        }
        let photos: std::collections::HashMap<String, Arc<Vec<u8>>> = self
            .device
            .as_ref()
            .map(|d| self.core.contacts(d))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|c| Some((c.name.to_lowercase(), c.photo?)))
            .collect();

        let mut sections: Vec<AnyElement> = Vec::new();
        for groups in [convo_groups, other_groups] {
            if groups.is_empty() {
                continue;
            }
            let n_groups = groups.len();
            let cards: Vec<AnyElement> = groups
                .into_iter()
                .enumerate()
                .map(|(i, (key, items))| {
                    let photo = photos.get(&items[0].title.to_lowercase()).cloned();
                    self.render_notification_card(
                        key,
                        items,
                        photo,
                        i == 0,
                        i + 1 == n_groups,
                        s,
                        cx,
                    )
                })
                .collect();
            sections.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(cards)
                    .into_any_element(),
            );
        }

        let empty = sections.is_empty();
        let dismissable = self.notifications.iter().any(|n| n.dismissable);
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
                    .child(icon_button("refresh-n", Icon::Refresh, s).on_click(cx.listener(|this, _, _, cx| {
                        if let Some(d) = this.device.clone() {
                            this.core.request_notifications(&d);
                        }
                        cx.notify();
                    }))),
            )
            .child(if empty {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(40.))
                    .child(empty_state(
                        Icon::Bell,
                        "No notifications",
                        "On your phone, enable Notification sync for this Mac and allow notification access.",
                        s,
                    ))
                    .into_any_element()
            } else {
                div()
                    .id("notif-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .max_w(px(680.))
                            .w_full()
                            .mx_auto()
                            .px(px(18.))
                            .pt(px(8.))
                            .pb(px(20.))
                            .flex()
                            .flex_col()
                            .gap(px(14.))
                            .children(sections)
                            .when(dismissable, |d| {
                                d.child(
                                    div().flex().justify_end().child(pill("clear-all", "Clear all", s, false).on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(d) = this.device.clone() {
                                            let ids: Vec<String> = this.notifications.iter().filter(|n| n.dismissable).map(|n| n.id.clone()).collect();
                                            for id in ids {
                                                this.core.dismiss_notification(&d, &id);
                                            }
                                        }
                                        cx.notify();
                                    }))),
                                )
                            }),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }

    /// One Android-style card: avatar with app badge, "Title · 2m", text, expand chevron.
    #[allow(clippy::too_many_arguments)]
    fn render_notification_card(
        &mut self,
        key: String,
        items: Vec<PhoneNotification>,
        photo: Option<Arc<Vec<u8>>>,
        first: bool,
        last: bool,
        s: &Style,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let n = items[0].clone();
        let expanded = self.expanded_notifications.contains(&key);
        let conversation = n.reply_id.is_some();
        let big = px(44.);
        let icon_img = n.icon.as_ref().and_then(|b| crate::images::image(b, cx));

        // Avatar: contact photo (or the notification's large icon) with the app as a badge.
        let avatar_el: AnyElement = if conversation {
            // The sender, like Android conversation notifications; the app is the badge.
            let base = avatar(&n.title, photo.as_ref(), big, s, cx);
            let badge: AnyElement = match &icon_img {
                Some(i) => img(i.clone())
                    .size(px(20.))
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                None => icon(Icon::Messages, px(11.), s.accent_text).into_any_element(),
            };
            div()
                .relative()
                .size(big)
                .flex_none()
                .child(base)
                .child(
                    div()
                        .absolute()
                        .right(px(-3.))
                        .bottom(px(-3.))
                        .size(px(20.))
                        .rounded_full()
                        .bg(s.accent)
                        .border_2()
                        .border_color(s.card)
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .child(badge),
                )
                .into_any_element()
        } else {
            match &icon_img {
                Some(i) => div()
                    .size(big)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(img(i.clone()).size(px(30.)).rounded(px(8.)))
                    .into_any_element(),
                None => div()
                    .size(big)
                    .flex_none()
                    .rounded_full()
                    .bg(s.accent)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(Icon::Bell, px(20.), s.accent_text))
                    .into_any_element(),
            }
        };

        let header = div()
            .flex()
            .items_baseline()
            .gap(px(6.))
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(14.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if n.title.is_empty() {
                        n.app_name.clone()
                    } else {
                        n.title.clone()
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(s.text_muted)
                    .child(format!("· {}", rel_time(n.time))),
            )
            .when(!conversation && !n.title.is_empty(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(s.text_faint)
                        .child(format!("· {}", n.app_name)),
                )
            });

        let body: AnyElement = if expanded && items.len() > 1 {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .children(items.iter().rev().map(|m| {
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(13.5))
                                .text_color(s.text_muted)
                                .child(m.text.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(s.text_faint)
                                .child(rel_time(m.time)),
                        )
                }))
                .into_any_element()
        } else {
            div()
                .text_size(px(13.5))
                .text_color(s.text_muted)
                .when(!expanded, |d| d.line_clamp(1))
                .child(n.text.clone())
                .into_any_element()
        };

        let toggle_key = key.clone();
        let chevron: AnyElement = {
            let k = toggle_key.clone();
            let h = s.hover;
            let inner: AnyElement = if items.len() > 1 {
                div()
                    .h(px(26.))
                    .px(px(9.))
                    .rounded_full()
                    .bg(s.accent.opacity(0.22))
                    .flex()
                    .items_center()
                    .gap(px(3.))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(s.text)
                    .child(items.len().to_string())
                    .child(icon(
                        if expanded {
                            Icon::ChevronUp
                        } else {
                            Icon::ChevronDown
                        },
                        px(14.),
                        s.text,
                    ))
                    .into_any_element()
            } else {
                div()
                    .size(px(28.))
                    .rounded_full()
                    .bg(s.control)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(
                        if expanded {
                            Icon::ChevronUp
                        } else {
                            Icon::ChevronDown
                        },
                        px(15.),
                        s.text,
                    ))
                    .into_any_element()
            };
            div()
                .id(SharedString::from(format!("chev-{k}")))
                .flex_none()
                .cursor_pointer()
                .rounded_full()
                .hover(move |d| d.bg(h))
                .child(inner)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.expanded_notifications.remove(&k) {
                        this.expanded_notifications.insert(k.clone());
                    }
                    cx.notify();
                }))
                .into_any_element()
        };

        // Expanded: actions row like Android (Reply, app actions, Dismiss).
        let actions: Option<AnyElement> = expanded.then(|| {
            let mut buttons: Vec<AnyElement> = Vec::new();
            if conversation {
                let id = n.id.clone();
                buttons.push(
                    pill(SharedString::from(format!("r-{key}")), "Reply", s, true)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.replying_to = Some(id.clone());
                            this.reply.update(cx, |s, cx| s.focus(window, cx));
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            for (i, a) in n.actions.iter().enumerate() {
                let (id, a2) = (n.id.clone(), a.clone());
                buttons.push(
                    pill(
                        SharedString::from(format!("a{i}-{key}")),
                        a.clone(),
                        s,
                        false,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(d) = this.device.clone() {
                            this.core.notification_action(&d, &id, &a2);
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
                );
            }
            if items.iter().any(|m| m.dismissable) {
                let ids: Vec<String> = items
                    .iter()
                    .filter(|m| m.dismissable)
                    .map(|m| m.id.clone())
                    .collect();
                buttons.push(
                    pill(SharedString::from(format!("d-{key}")), "Dismiss", s, false)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.device.clone() {
                                for id in &ids {
                                    this.core.dismiss_notification(&d, id);
                                }
                            }
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            let replying = self.replying_to.as_deref() == Some(n.id.as_str());
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .pt(px(8.))
                .child(div().flex().flex_wrap().gap(px(6.)).children(buttons))
                .when(replying, |d| {
                    d.child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .items_center()
                            .child(
                                s.field()
                                    .flex_1()
                                    .h(px(32.))
                                    .px(px(12.))
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .child(Input::new(&self.reply).appearance(false)),
                                    ),
                            )
                            .child(pill("send-reply", "Send", s, true).on_click(
                                cx.listener(|this, _, window, cx| this.send_reply(window, cx)),
                            )),
                    )
                })
                .into_any_element()
        });

        let (big_r, small_r) = (px(26.), px(6.));
        let k2 = toggle_key;
        div()
            .id(SharedString::from(format!("card-{key}")))
            .bg(s.card)
            .rounded_tl(if first { big_r } else { small_r })
            .rounded_tr(if first { big_r } else { small_r })
            .rounded_bl(if last { big_r } else { small_r })
            .rounded_br(if last { big_r } else { small_r })
            .px(px(16.))
            .py(px(14.))
            .flex()
            .gap(px(14.))
            .items_start()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.expanded_notifications.contains(&k2) {
                    this.expanded_notifications.insert(k2.clone());
                    cx.notify();
                }
            }))
            .child(avatar_el)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .pt(px(2.))
                    .child(header)
                    .child(body)
                    .children(actions),
            )
            .child(div().pt(px(8.)).child(chevron))
            .into_any_element()
    }

    fn render_phone(&mut self, s: &Style, cx: &mut Context<Self>) -> AnyElement {
        let Some(d) = self.current().cloned() else {
            return div().into_any_element();
        };
        let live = d.reachable;
        let card = |id: &'static str, title: &'static str| {
            div()
                .id(id)
                .flex()
                .flex_col()
                .gap(px(10.))
                .p(px(16.))
                .rounded(px(14.))
                .bg(s.control)
                .border_1()
                .border_color(s.hairline)
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(s.text_muted)
                        .child(title),
                )
        };
        let muted = |t: &str| {
            div()
                .text_size(px(12.5))
                .text_color(s.text_muted)
                .child(t.to_string())
        };

        // Media on the phone.
        let media = d.sends("kdeconnect.mpris").then(|| {
            let mut c = card("card-media", "NOW PLAYING ON YOUR PHONE");
            if self.players.is_empty() {
                c = c.child(muted("Nothing is playing."));
            }
            for (ix, p) in self.players.iter().take(3).enumerate() {
                let art = p.art.as_ref().and_then(|b| crate::images::image(b, cx));
                let sub = [p.artist.as_str(), p.name.as_str()]
                    .iter()
                    .filter(|x| !x.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join(" · ");
                let ctl = |id: String, i: Icon, action: MediaAction, cx: &mut Context<Self>| {
                    let (dev, player) = (d.id.clone(), p.name.clone());
                    icon_button(SharedString::from(id), i, s).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.core.media_control(&dev, &player, action);
                            this.players = this.core.media_players(&dev);
                            cx.notify();
                        },
                    ))
                };
                c = c.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(match art {
                            Some(a) => img(a)
                                .size(px(48.))
                                .rounded(px(8.))
                                .object_fit(ObjectFit::Cover)
                                .into_any_element(),
                            None => div()
                                .size(px(48.))
                                .rounded(px(8.))
                                .bg(s.hover)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(Icon::Music, px(20.), s.text_muted))
                                .into_any_element(),
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .truncate()
                                        .child(if p.title.is_empty() {
                                            p.name.clone()
                                        } else {
                                            p.title.clone()
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(s.text_muted)
                                        .truncate()
                                        .child(sub),
                                ),
                        )
                        .child(ctl(
                            format!("prev-{ix}"),
                            Icon::Previous,
                            MediaAction::Previous,
                            cx,
                        ))
                        .child(ctl(
                            format!("pp-{ix}"),
                            if p.playing { Icon::Pause } else { Icon::Play },
                            MediaAction::PlayPause,
                            cx,
                        ))
                        .child(ctl(format!("next-{ix}"), Icon::Next, MediaAction::Next, cx)),
                );
            }
            c
        });

        // Files.
        let transfers: Vec<Transfer> = self
            .transfers
            .iter()
            .filter(|t| t.device_id == d.id)
            .take(8)
            .cloned()
            .collect();
        let accent = s.accent;
        let mut files =
            card("card-files", "FILES")
                .child(
                    div()
                        .id("drop-zone")
                        .p(px(18.))
                        .rounded(px(10.))
                        .border_1()
                        .border_dashed()
                        .border_color(s.hairline)
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.))
                        .drag_over::<ExternalPaths>(move |st, _, _, _| {
                            st.border_color(accent).bg(accent.opacity(0.08))
                        })
                        .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                            let files: Vec<PathBuf> = paths
                                .paths()
                                .iter()
                                .filter(|p| p.is_file())
                                .cloned()
                                .collect();
                            if files.is_empty() {
                                this.toast("Folders can't be sent; drop files instead", cx);
                            } else {
                                this.send_files(files, cx);
                            }
                        }))
                        .child(icon(Icon::Upload, px(22.), s.text_muted))
                        .child(muted(&format!(
                            "Drop files here to send them to {}",
                            d.name
                        ))),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .when(live && d.accepts("kdeconnect.share.request"), |r| {
                            r.child(pill("send-files", "Send Files…", s, true).on_click(
                                cx.listener(|this, _, _, cx| this.pick_files_to_send(cx)),
                            ))
                        })
                        .when(live && d.sends("kdeconnect.sftp"), |r| {
                            r.child(
                                pill("browse", "Browse Phone", s, false)
                                    .on_click(cx.listener(|this, _, _, cx| this.browse_phone(cx))),
                            )
                        })
                        .child(pill("downloads", "Show Received Files", s, false).on_click(
                            cx.listener(|this, _, _, cx| {
                                let dir = this.core.downloads_dir();
                                cx.open_with_system(&dir);
                            }),
                        ))
                        .when(
                            transfers.iter().any(|t| t.state != TransferState::Running),
                            |r| {
                                r.child(pill("clear-transfers", "Clear", s, false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.core.clear_transfers();
                                        this.transfers = this.core.transfers();
                                        cx.notify();
                                    }),
                                ))
                            },
                        ),
                );
        for t in transfers {
            let frac = if t.total == 0 {
                1.0
            } else {
                (t.done as f32 / t.total as f32).clamp(0.0, 1.0)
            };
            let status = match &t.state {
                TransferState::Running => {
                    format!("{} of {}", human_size(t.done), human_size(t.total))
                }
                TransferState::Finished if t.incoming => "Received".into(),
                TransferState::Finished => "Sent".into(),
                TransferState::Failed(e) => e.clone(),
            };
            let failed = matches!(t.state, TransferState::Failed(_));
            let path = t
                .path
                .clone()
                .filter(|_| t.incoming && t.state == TransferState::Finished);
            let h = s.hover;
            files = files.child(
                div()
                    .id(SharedString::from(format!("transfer-{}", t.id)))
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .when(path.is_some(), |r| {
                        r.cursor_pointer().hover(move |r| r.bg(h))
                    })
                    .on_click(move |_, _, cx| {
                        if let Some(p) = &path {
                            cx.reveal_path(p);
                        }
                    })
                    .child(icon(
                        if t.incoming {
                            Icon::Download
                        } else {
                            Icon::Upload
                        },
                        px(16.),
                        s.text_muted,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .child(div().text_size(px(12.5)).truncate().child(t.name.clone()))
                            .when(t.state == TransferState::Running, |c| {
                                c.child(
                                    div()
                                        .h(px(4.))
                                        .w_full()
                                        .rounded_full()
                                        .bg(s.hairline)
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative(frac))
                                                .rounded_full()
                                                .bg(s.accent),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(if failed { s.danger } else { s.text_muted })
                                    .truncate()
                                    .child(status),
                            ),
                    ),
            );
        }

        // Clipboard.
        let sync_on = cx.global::<settings::Settings>().sync_clipboard;
        let clipboard = card("card-clip", "CLIPBOARD")
            .child(muted(if sync_on {
                "Copying on either device updates the other. Android only shares its clipboard when you send it from the KDE Connect notification or tile."
            } else {
                "Clipboard sync is off. Turn it on in Settings → Features."
            }))
            .when(live && d.accepts("kdeconnect.clipboard"), |c| {
                c.child(div().flex().child(pill("send-clip", "Send Clipboard to Phone", s, false).on_click(cx.listener(|this, _, _, cx| this.send_clipboard(cx)))))
            });

        // What the phone can do here.
        let st = cx.global::<settings::Settings>().clone();
        let needs_access = st.remote_input && !crate::desktop::input_permitted();
        let commands = self.core.commands().len();
        let this_mac = card("card-mac", "FROM YOUR PHONE")
            .child(muted(&format!(
                "Remote input {}. Music & volume control {}. {} command{} available to run.",
                if st.remote_input { "is on" } else { "is off" },
                if st.phone_controls_media {
                    "is on"
                } else {
                    "is off"
                },
                commands,
                if commands == 1 { "" } else { "s" }
            )))
            .when(needs_access, |c| {
                c.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(12.))
                                .text_color(s.danger)
                                .child("Remote input needs Accessibility access for Tandem."),
                        )
                        .child(
                            pill("grant-ax", "Grant Access…", s, false).on_click(|_, _, cx| {
                                crate::desktop::request_input_permission();
                                cx.refresh_windows();
                            }),
                        ),
                )
            })
            .child(
                div().flex().child(
                    pill("open-features", "Settings…", s, false)
                        .on_click(|_, _, cx| SettingsView::open(cx)),
                ),
            );

        div()
            .id("phone-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(
                div()
                    .id("phone-drag")
                    .h(px(56.))
                    .px(px(24.))
                    .flex()
                    .items_center()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
                    .child(
                        div()
                            .text_size(px(17.))
                            .font_weight(FontWeight::BOLD)
                            .child(d.name.clone()),
                    ),
            )
            .child(
                div()
                    .px(px(24.))
                    .pb(px(24.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .max_w(px(640.))
                    .when(!live, |c| {
                        c.child(muted(
                            "Your phone is offline. These actions come back when it reconnects.",
                        ))
                    })
                    .children(media)
                    .child(files)
                    .child(clipboard)
                    .child(this_mac),
            )
            .into_any_element()
    }

    fn render_unpaired(
        &mut self,
        d: &DeviceSnapshot,
        s: &Style,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = d.id.clone();
        let body = match (d.reachable, d.pair_state) {
            (false, _) => div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_color(s.text_muted)
                .child(icon(Icon::Offline, px(16.), s.text_muted))
                .child("Offline. Open KDE Connect on it, on the same Wi-Fi.")
                .into_any_element(),
            (true, PairState::Requested) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .text_color(s.text_muted)
                        .child("Accept the request on your phone. Make sure it shows this code:"),
                )
                .child(code_display(
                    d.verification_key.as_deref().unwrap_or("········"),
                    s,
                ))
                .into_any_element(),
            (true, _) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .text_color(s.text_muted)
                        .child("Pair to sync messages, notifications and more."),
                )
                .child(pill("pair-btn", "Pair", s, true).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.core.request_pair(&id);
                        cx.notify();
                    },
                )))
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
            .child(device_tile(&d.device_type, px(72.), s))
            .child(
                div()
                    .text_size(px(22.))
                    .font_weight(FontWeight::BOLD)
                    .child(d.name.clone()),
            )
            .child(body)
            .into_any_element()
    }
}

impl Render for TandemApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = cx.global::<Style>().clone();
        self.ensure_conversations();
        let sidebar = self.render_sidebar(&s, cx).into_any_element();
        let cur = self.current().cloned();

        let main: AnyElement = match &cur {
            Some(d) if d.pair_state != PairState::Paired => s
                .panel(s.content)
                .relative()
                .flex_1()
                .h_full()
                .children(s.sheen())
                .child(self.render_unpaired(d, &s, cx))
                .into_any_element(),
            None => s
                .panel(s.content)
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(14.))
                .child(empty_state(
                    Icon::Radar,
                    "Looking for your phone",
                    "Open KDE Connect (or Zorin Connect) on your phone, on the same Wi-Fi.",
                    &s,
                ))
                .child(
                    pill("refresh", "Search Again", &s, false).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.core.refresh_discovery();
                            this.toast("Searching…", cx);
                        },
                    )),
                )
                .into_any_element(),
            Some(_) if self.section == Section::Phone => s
                .panel(s.content)
                .relative()
                .flex_1()
                .h_full()
                .overflow_hidden()
                .children(s.sheen())
                .child(self.render_phone(&s, cx))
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
                    .child(
                        s.panel(s.content)
                            .relative()
                            .flex_1()
                            .h_full()
                            .overflow_hidden()
                            .children(s.sheen())
                            .child(thread),
                    )
                    .into_any_element()
            }
        };

        let pair_modal = self.pair_prompt.clone().map(|(id, code)| {
            let name = self
                .devices
                .iter()
                .find(|d| d.id == id)
                .map(|d| d.name.clone())
                .unwrap_or_default();
            let kind = self
                .devices
                .iter()
                .find(|d| d.id == id)
                .map(|d| d.device_type.clone())
                .unwrap_or_default();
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
                    s.panel(s.content)
                        .w(px(380.))
                        .p(px(24.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(12.))
                        .when(!s.is_glass(), |d| {
                            d.rounded(px(12.)).border_1().border_color(s.hairline)
                        })
                        .child(device_tile(&kind, px(48.), &s))
                        .child(
                            div()
                                .text_size(px(17.))
                                .font_weight(FontWeight::BOLD)
                                .child(format!("Pair with {name}?")),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(s.text_muted)
                                .child("Check that your phone shows the same code."),
                        )
                        .child(code_display(&code, &s))
                        .child(
                            div()
                                .flex()
                                .gap(px(8.))
                                .pt(px(6.))
                                .child(pill("reject", "Reject", &s, false).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.core.reject_pair(&r);
                                        this.pair_prompt = None;
                                        cx.notify();
                                    },
                                )))
                                .child(pill("accept", "Accept", &s, true).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.core.accept_pair(&a);
                                        this.pair_prompt = None;
                                        cx.notify();
                                    },
                                ))),
                        ),
                )
        });

        let ring_modal = crate::platform::is_ringing().then(|| {
            div()
                .absolute()
                .inset_0()
                .bg(hsla(0., 0., 0., 0.35))
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .child(
                    s.panel(s.content)
                        .w(px(340.))
                        .p(px(24.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(12.))
                        .when(!s.is_glass(), |d| {
                            d.rounded(px(12.)).border_1().border_color(s.hairline)
                        })
                        .child(icon(Icon::BellRing, px(40.), s.accent))
                        .child(
                            div()
                                .text_size(px(17.))
                                .font_weight(FontWeight::BOLD)
                                .child("Your phone is looking for this Mac"),
                        )
                        .child(pill("stop-ring", "Stop", &s, true).on_click(cx.listener(
                            |this, _, _, cx| {
                                crate::platform::stop_ringing();
                                this.was_ringing = false;
                                cx.notify();
                            },
                        ))),
                )
        });

        let toast = self.toast.as_ref().map(|(t, _)| {
            div()
                .absolute()
                .bottom(px(24.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(px(14.))
                        .py(px(7.))
                        .rounded_full()
                        .bg(if s.dark {
                            hsla(0., 0., 0.18, 0.92)
                        } else {
                            hsla(0., 0., 0.1, 0.85)
                        })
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
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
                this.update_viewing(false, cx);
                window.remove_window();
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
            .children(ring_modal)
            .children(toast)
    }
}
