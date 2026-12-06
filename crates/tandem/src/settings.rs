//! User preferences (persisted as JSON) and the Settings window.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use tandem_core::{Core, GmState, PairState};

use crate::style::{Style, StyleKind};
use crate::widgets::{self, device_tile, icon, segment, segmented, toggle, Icon};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Appearance {
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub style: StyleKind,
    pub appearance: Appearance,
    pub show_in_dock: bool,
    pub show_menu_bar: bool,
    pub notify_messages: bool,
    pub notify_phone: bool,
    /// Overrides the computer's name as seen by phones. Applies on restart.
    pub device_name: Option<String>,
    /// Share the clipboard with the phone, both ways.
    pub sync_clipboard: bool,
    /// Let the phone move the pointer and type (Remote input).
    pub remote_input: bool,
    /// Let the phone control music and the volume on this Mac.
    pub phone_controls_media: bool,
    /// Open links shared from the phone right away.
    pub open_shared_links: bool,
    /// Banners for calls on the phone.
    pub notify_calls: bool,
    #[serde(skip)]
    pub path: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            style: StyleKind::LiquidGlass,
            appearance: Appearance::System,
            show_in_dock: true,
            show_menu_bar: true,
            notify_messages: true,
            notify_phone: true,
            device_name: None,
            sync_clipboard: true,
            remote_input: true,
            phone_controls_media: true,
            open_shared_links: true,
            notify_calls: true,
            path: None,
        }
    }
}

impl Global for Settings {}

impl Settings {
    pub fn load(path: PathBuf) -> Self {
        let mut s: Settings = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        s.path = Some(path);
        s
    }

    pub fn save(&self) {
        if let Some(p) = &self.path {
            if let Ok(b) = serde_json::to_vec_pretty(self) {
                let _ = std::fs::write(p, b);
            }
        }
    }
}

/// The engine handle, shared by every window.
#[derive(Clone)]
pub struct CoreHandle(pub Core);
impl Global for CoreHandle {}

/// Feature switches read by the engine's desktop integration.
#[derive(Clone)]
pub struct DesktopFlags(pub std::sync::Arc<crate::desktop::Flags>);
impl Global for DesktopFlags {}

struct SettingsWindow(Option<AnyWindowHandle>);
impl Global for SettingsWindow {}

pub fn is_dark(cx: &App) -> bool {
    match cx.global::<Settings>().appearance {
        Appearance::Light => false,
        Appearance::Dark => true,
        Appearance::System => matches!(
            cx.window_appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ),
    }
}

/// Recompute the style from settings and push it to every open window.
pub fn apply(cx: &mut App) {
    let settings = cx.global::<Settings>().clone();
    let dark = is_dark(cx);
    let style = Style::new(settings.style, dark);
    let bg = style.window_background;
    cx.set_global(style);
    Theme::change(
        if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        None,
        cx,
    );
    for w in cx.windows() {
        let _ = w.update(cx, |_, window, _| window.set_background_appearance(bg));
    }
    if let Some(f) = cx.try_global::<DesktopFlags>() {
        f.0.set(&settings);
    }
    crate::platform::set_dock_visible(settings.show_in_dock);
    crate::tray::set_visible(settings.show_menu_bar, cx);
    cx.refresh_windows();
}

pub fn update(cx: &mut App, f: impl FnOnce(&mut Settings)) {
    let mut s = cx.global::<Settings>().clone();
    f(&mut s);
    s.save();
    cx.set_global(s);
    apply(cx);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    General,
    Appearance,
    Notifications,
    Features,
    Devices,
    Rcs,
    About,
}

impl Tab {
    const ALL: [Tab; 7] = [
        Tab::General,
        Tab::Appearance,
        Tab::Notifications,
        Tab::Features,
        Tab::Devices,
        Tab::Rcs,
        Tab::About,
    ];
    fn label(self) -> &'static str {
        match self {
            Tab::General => "General",
            Tab::Appearance => "Appearance",
            Tab::Notifications => "Notifications",
            Tab::Features => "Features",
            Tab::Devices => "Devices",
            Tab::Rcs => "RCS",
            Tab::About => "About",
        }
    }
    fn icon(self) -> Icon {
        match self {
            Tab::General => Icon::Settings,
            Tab::Appearance => Icon::Palette,
            Tab::Notifications => Icon::Bell,
            Tab::Features => Icon::Bolt,
            Tab::Devices => Icon::Phone,
            Tab::Rcs => Icon::Messages,
            Tab::About => Icon::Info,
        }
    }
}

pub struct SettingsView {
    tab: Tab,
    name: Entity<InputState>,
    cmd_name: Entity<InputState>,
    cmd_line: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let current = cx
            .global::<Settings>()
            .device_name
            .clone()
            .unwrap_or_else(|| cx.global::<CoreHandle>().0.identity().name.clone());
        let name = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Computer name");
            s.set_value(current, window, cx);
            s
        });
        let subs = vec![
            cx.subscribe_in(&name, window, |_, input, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change | InputEvent::Blur) {
                    let v = input.read(cx).value().trim().to_string();
                    update(cx, |s| s.device_name = (!v.is_empty()).then_some(v));
                }
            }),
        ];
        // Device list changes come from the network; refresh while open.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        })
        .detach();
        let cmd_name =
            cx.new(|cx| InputState::new(window, cx).placeholder("Name, e.g. Lock screen"));
        let cmd_line = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Shell command, e.g. pmset displaysleepnow")
        });
        SettingsView {
            tab: Tab::General,
            name,
            cmd_name,
            cmd_line,
            _subs: subs,
        }
    }

    pub fn open(cx: &mut App) {
        // Reuse an open settings window.
        if let Some(h) = cx.try_global::<SettingsWindow>().and_then(|w| w.0) {
            if h.update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                cx.activate(true);
                return;
            }
        }
        let style = cx.global::<Style>().clone();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(680.), px(500.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("Tandem Settings".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(18.), px(18.))),
            }),
            window_background: style.window_background,
            is_resizable: false,
            is_minimizable: false,
            ..Default::default()
        };
        if let Ok((h, _)) = gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| SettingsView::new(window, cx))
        }) {
            cx.set_global(SettingsWindow(Some(h)));
        }
        cx.activate(true);
    }

    fn row(label: &str, detail: Option<&str>, control: impl IntoElement, s: &Style) -> Div {
        div()
            .px(px(14.))
            .py(px(10.))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text_size(px(13.)).child(label.to_string()))
                    .children(detail.map(|d| {
                        div()
                            .text_size(px(11.))
                            .text_color(s.text_muted)
                            .child(d.to_string())
                    })),
            )
            .child(div().flex_none().child(control))
    }

    fn group(title: &str, rows: Vec<AnyElement>, s: &Style) -> Div {
        let mut body = div()
            .flex()
            .flex_col()
            .rounded(px(10.))
            .bg(s.control)
            .border_1()
            .border_color(s.hairline);
        let n = rows.len();
        for (i, r) in rows.into_iter().enumerate() {
            body = body.child(r);
            if i + 1 < n {
                body = body.child(div().mx(px(14.)).h(px(1.)).bg(s.hairline));
            }
        }
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .px(px(4.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(s.text_muted)
                    .child(title.to_string()),
            )
            .child(body)
    }

    fn render_tab(&mut self, s: &Style, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let st = cx.global::<Settings>().clone();
        match self.tab {
            Tab::General => vec![
                Self::group(
                    "THIS COMPUTER",
                    vec![Self::row(
                        "Name",
                        Some("How phones see this Mac. Applies after restarting Tandem."),
                        div()
                            .w(px(170.))
                            .flex_none()
                            .h(px(28.))
                            .px(px(8.))
                            .rounded(px(6.))
                            .bg(s.content)
                            .border_1()
                            .border_color(s.hairline)
                            .flex()
                            .items_center()
                            .child(Input::new(&self.name).appearance(false)),
                        s,
                    )
                    .into_any_element()],
                    s,
                )
                .into_any_element(),
                Self::group(
                    "APP",
                    vec![
                        Self::row(
                            "Show in Dock",
                            None,
                            toggle("dock", st.show_in_dock, s).on_click(cx.listener(
                                |_, _, _, cx| update(cx, |s| s.show_in_dock = !s.show_in_dock),
                            )),
                            s,
                        )
                        .into_any_element(),
                        Self::row(
                            "Show in menu bar",
                            Some("Battery, recent messages and quick actions."),
                            toggle("menubar", st.show_menu_bar, s).on_click(cx.listener(
                                |_, _, _, cx| update(cx, |s| s.show_menu_bar = !s.show_menu_bar),
                            )),
                            s,
                        )
                        .into_any_element(),
                    ],
                    s,
                )
                .into_any_element(),
            ],
            Tab::Appearance => {
                let styles: Vec<AnyElement> = [StyleKind::LiquidGlass, StyleKind::Classic]
                    .into_iter()
                    .map(|k| {
                        segment(
                            SharedString::from(format!("st-{}", k.label())),
                            k.label(),
                            st.style == k,
                            s,
                        )
                        .on_click(cx.listener(move |_, _, _, cx| update(cx, |s| s.style = k)))
                        .into_any_element()
                    })
                    .collect();
                let modes: Vec<AnyElement> = [
                    (Appearance::System, "Auto"),
                    (Appearance::Light, "Light"),
                    (Appearance::Dark, "Dark"),
                ]
                .into_iter()
                .map(|(a, l)| {
                    segment(
                        SharedString::from(format!("ap-{l}")),
                        l,
                        st.appearance == a,
                        s,
                    )
                    .on_click(cx.listener(move |_, _, _, cx| update(cx, |s| s.appearance = a)))
                    .into_any_element()
                })
                .collect();
                vec![Self::group(
                    "LOOK",
                    vec![
                        Self::row(
                            "Style",
                            Some("Liquid Glass uses translucent, layered surfaces."),
                            segmented(styles, s),
                            s,
                        )
                        .into_any_element(),
                        Self::row("Appearance", None, segmented(modes, s), s).into_any_element(),
                    ],
                    s,
                )
                .into_any_element()]
            }
            Tab::Notifications => vec![Self::group(
                "BANNERS ON THIS MAC",
                vec![
                    Self::row(
                        "New text messages",
                        None,
                        toggle("n-sms", st.notify_messages, s).on_click(cx.listener(
                            |_, _, _, cx| update(cx, |s| s.notify_messages = !s.notify_messages),
                        )),
                        s,
                    )
                    .into_any_element(),
                    Self::row(
                        "Phone notifications",
                        Some("Mirrors notifications from apps on your phone."),
                        toggle("n-phone", st.notify_phone, s).on_click(cx.listener(
                            |_, _, _, cx| update(cx, |s| s.notify_phone = !s.notify_phone),
                        )),
                        s,
                    )
                    .into_any_element(),
                    Self::row(
                        "Calls",
                        Some("Incoming and missed calls on your phone."),
                        toggle("n-calls", st.notify_calls, s).on_click(cx.listener(
                            |_, _, _, cx| update(cx, |s| s.notify_calls = !s.notify_calls),
                        )),
                        s,
                    )
                    .into_any_element(),
                ],
                s,
            )
            .into_any_element()],
            Tab::Features => self.render_features(s, cx),
            Tab::Devices => {
                let core = cx.global::<CoreHandle>().0.clone();
                let rows: Vec<AnyElement> = core
                    .devices()
                    .into_iter()
                    .map(|d| {
                        let status = match (d.pair_state, d.reachable) {
                            (PairState::Paired, true) => "Paired · Connected",
                            (PairState::Paired, false) => "Paired · Offline",
                            (_, true) => "Available",
                            (_, false) => "Offline",
                        };
                        let id = d.id.clone();
                        let action: AnyElement = match (d.pair_state, d.reachable) {
                            (PairState::Paired, true) => crate::app::pill(
                                SharedString::from(format!("unpair-{id}")),
                                "Unpair",
                                s,
                                false,
                            )
                            .on_click({
                                let core = core.clone();
                                let id = id.clone();
                                move |_, _, _| core.unpair(&id)
                            })
                            .into_any_element(),
                            (PairState::NotPaired, true) => crate::app::pill(
                                SharedString::from(format!("pair-{id}")),
                                "Pair",
                                s,
                                true,
                            )
                            .on_click({
                                let core = core.clone();
                                let id = id.clone();
                                move |_, _, _| core.request_pair(&id)
                            })
                            .into_any_element(),
                            _ => crate::app::pill(
                                SharedString::from(format!("forget-{id}")),
                                "Forget",
                                s,
                                false,
                            )
                            .on_click({
                                let core = core.clone();
                                let id = id.clone();
                                move |_, _, _| core.remove_device(&id)
                            })
                            .into_any_element(),
                        };
                        div()
                            .px(px(14.))
                            .py(px(10.))
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(device_tile(&d.device_type, px(30.), s))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div().text_size(px(13.)).truncate().child(d.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(s.text_muted)
                                            .child(status),
                                    ),
                            )
                            .when_some(d.battery.clone().filter(|_| d.reachable), |e, b| {
                                e.child(widgets::battery(b.charge, b.charging, s))
                            })
                            .child(action)
                            .into_any_element()
                    })
                    .collect();
                let empty = rows.is_empty();
                vec![Self::group(
                    "DEVICES",
                    if empty {
                        vec![div()
                            .p(px(14.))
                            .text_size(px(12.5))
                            .text_color(s.text_muted)
                            .child("No devices found yet.")
                            .into_any_element()]
                    } else {
                        rows
                    },
                    s,
                )
                .into_any_element()]
            }
            Tab::Rcs => self.render_rcs(s, cx),
            Tab::About => {
                let core = cx.global::<CoreHandle>().0.clone();
                let id = core.identity();
                let mono = |t: String| {
                    div()
                        .text_size(px(11.))
                        .font_family("Menlo")
                        .text_color(s.text_muted)
                        .child(t)
                };
                vec![
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.))
                        .py(px(10.))
                        .child(device_tile("phone", px(56.), s))
                        .child(
                            div()
                                .text_size(px(20.))
                                .font_weight(FontWeight::BOLD)
                                .child("Tandem"),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(s.text_muted)
                                .child(format!("Version {}", env!("CARGO_PKG_VERSION"))),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(s.text_muted)
                                .child("KDE Connect–compatible · protocol v8"),
                        )
                        .into_any_element(),
                    Self::group(
                        "IDENTITY",
                        vec![
                            Self::row("Device ID", None, mono(id.device_id.clone()), s)
                                .into_any_element(),
                            Self::row("Listening port", None, mono(core.tcp_port().to_string()), s)
                                .into_any_element(),
                            div()
                                .px(px(14.))
                                .py(px(10.))
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .child("Certificate fingerprint (SHA-256)"),
                                )
                                .child(mono(core.fingerprint()))
                                .into_any_element(),
                        ],
                        s,
                    )
                    .into_any_element(),
                ]
            }
        }
    }
}

impl SettingsView {
    fn render_features(&mut self, s: &Style, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let st = cx.global::<Settings>().clone();
        let core = cx.global::<CoreHandle>().0.clone();
        let field = |input: &Entity<InputState>, w: f32| {
            div()
                .w(px(w))
                .flex_none()
                .h(px(28.))
                .px(px(8.))
                .rounded(px(6.))
                .bg(s.content)
                .border_1()
                .border_color(s.hairline)
                .flex()
                .items_center()
                .child(Input::new(input).appearance(false))
        };
        let downloads = core.downloads_dir();
        let needs_access = st.remote_input && !crate::desktop::input_permitted();

        let mut commands: Vec<AnyElement> = core
            .commands()
            .into_iter()
            .map(|(key, c)| {
                let core = core.clone();
                Self::row(
                    &c.name,
                    Some(&c.command),
                    crate::app::pill(SharedString::from(format!("rm-{key}")), "Remove", s, false)
                        .on_click(move |_, _, cx| {
                            if let Err(e) = core.remove_command(&key) {
                                tracing::warn!("removing command: {e:#}");
                            }
                            cx.refresh_windows();
                        }),
                    s,
                )
                .into_any_element()
            })
            .collect();
        commands.push(
            div()
                .px(px(14.))
                .py(px(10.))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(field(&self.cmd_name, 130.))
                .child(div().flex_1().min_w_0().child(field(&self.cmd_line, 210.)))
                .child(
                    crate::app::pill("add-cmd", "Add", s, true).on_click(cx.listener(
                        |this, _, window, cx| {
                            let name = this.cmd_name.read(cx).value().trim().to_string();
                            let line = this.cmd_line.read(cx).value().trim().to_string();
                            if name.is_empty() || line.is_empty() {
                                return;
                            }
                            let core = cx.global::<CoreHandle>().0.clone();
                            if let Err(e) = core.add_command(&name, &line) {
                                tracing::warn!("adding command: {e:#}");
                            }
                            this.cmd_name
                                .update(cx, |s, cx| s.set_value("", window, cx));
                            this.cmd_line
                                .update(cx, |s, cx| s.set_value("", window, cx));
                            cx.notify();
                        },
                    )),
                )
                .into_any_element(),
        );

        vec![
            Self::group(
                "SHARING",
                vec![
                    Self::row(
                        "Sync clipboard",
                        Some("Text you copy on this Mac goes to your phone, and the other way round."),
                        toggle("f-clip", st.sync_clipboard, s).on_click(cx.listener(|_, _, _, cx| update(cx, |s| s.sync_clipboard = !s.sync_clipboard))),
                        s,
                    )
                    .into_any_element(),
                    Self::row(
                        "Open shared links",
                        Some("Links shared from your phone open in your browser right away."),
                        toggle("f-links", st.open_shared_links, s).on_click(cx.listener(|_, _, _, cx| update(cx, |s| s.open_shared_links = !s.open_shared_links))),
                        s,
                    )
                    .into_any_element(),
                    Self::row(
                        "Received files",
                        Some(&downloads.display().to_string()),
                        crate::app::pill("show-dl", "Show", s, false).on_click(move |_, _, cx| cx.open_with_system(&downloads)),
                        s,
                    )
                    .into_any_element(),
                ],
                s,
            )
            .into_any_element(),
            Self::group(
                "CONTROL FROM YOUR PHONE",
                vec![
                    Self::row(
                        "Remote input",
                        Some(if needs_access {
                            "Needs Accessibility access: allow Tandem in System Settings → Privacy & Security → Accessibility."
                        } else {
                            "Use your phone as a touchpad and keyboard for this Mac."
                        }),
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .when(needs_access, |d| {
                                d.child(crate::app::pill("ax", "Grant Access…", s, false).on_click(|_, _, cx| {
                                    crate::desktop::request_input_permission();
                                    cx.refresh_windows();
                                }))
                            })
                            .child(toggle("f-input", st.remote_input, s).on_click(cx.listener(|_, _, _, cx| update(cx, |s| s.remote_input = !s.remote_input)))),
                        s,
                    )
                    .into_any_element(),
                    Self::row(
                        "Music and volume",
                        Some("Your phone can play, pause and skip in Music or Spotify, and change this Mac's volume."),
                        toggle("f-media", st.phone_controls_media, s)
                            .on_click(cx.listener(|_, _, _, cx| update(cx, |s| s.phone_controls_media = !s.phone_controls_media))),
                        s,
                    )
                    .into_any_element(),
                ],
                s,
            )
            .into_any_element(),
            Self::group("COMMANDS YOUR PHONE CAN RUN", commands, s).into_any_element(),
        ]
    }

    fn render_rcs(&mut self, s: &Style, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let core = cx.global::<CoreHandle>().0.clone();
        let gm = core.gm_status();
        let text = |t: &str| {
            div()
                .text_size(px(12.))
                .text_color(s.text_muted)
                .child(t.to_string())
        };
        let signing_in = crate::google_signin::is_open();
        let (label, detail): (&str, String) = match gm.state {
            GmState::Unavailable => ("Not installed", "The tandem-gm helper wasn't found next to Tandem. Build the app with scripts/bundle-macos.sh.".into()),
            GmState::LoggedOut if signing_in => (
                "Signing in…",
                match (crate::google_signin::mode(), crate::chrome_signin::browser()) {
                    (Some(crate::google_signin::Mode::ExistingBrowser), Some(b)) => format!("Finish signing in to Google in {}. Tandem picks it up once Google Messages opens there, which can take up to 30 seconds.", b.app),
                    (Some(crate::google_signin::Mode::FreshBrowser), _) => "Sign in to Google in the browser window that opened (passkeys work there). It closes by itself once Google Messages opens.".into(),
                    _ => "Finish signing in to Google in the window that opened.".into(),
                },
            ),
            GmState::LoggedOut => (
                "Not linked",
                crate::chrome_signin::last_error().unwrap_or_else(|| "Link Google Messages to see RCS chats.".into()),
            ),
            GmState::Pairing if gm.emoji.is_some() => ("Confirm on your phone", "Tap the matching emoji in Google Messages.".into()),
            GmState::Pairing if gm.qr.is_some() => ("Waiting for your phone", "Scan the code below.".into()),
            GmState::Pairing => ("Contacting your phone…", "Open Google Messages on your phone.".into()),
            GmState::Connecting => ("Connecting…", String::new()),
            GmState::Connected => ("Linked", "SMS, MMS and RCS come from Google Messages.".into()),
            GmState::Reconnecting => ("Reconnecting…", String::new()),
            GmState::PhoneOffline => ("Phone not responding", "Linked, but your phone isn't answering. Check that it's online.".into()),
            GmState::Error => ("Problem", String::new()),
        };
        let detail = if gm.detail.is_empty() || signing_in {
            detail
        } else {
            gm.detail.clone()
        };
        let device = core
            .devices()
            .into_iter()
            .find(|d| d.pair_state == PairState::Paired && d.device_type == "phone")
            .map(|d| d.id);
        let action: AnyElement = match gm.state {
            GmState::Unavailable => div().into_any_element(),
            GmState::LoggedOut if signing_in => {
                crate::app::pill("gm-signin-cancel", "Cancel", s, false)
                    .on_click(|_, _, _| crate::google_signin::close())
                    .into_any_element()
            }
            GmState::LoggedOut => div()
                .flex()
                .gap(px(8.))
                .child(
                    crate::app::pill("gm-qr", "Use QR Code", s, false).on_click({
                        let core = core.clone();
                        let device = device.clone();
                        move |_, _, _| {
                            core.gm_link(device.as_deref());
                        }
                    }),
                )
                .child(
                    crate::app::pill("gm-google", "Sign In with Google…", s, true).on_click({
                        let core = core.clone();
                        move |_, _, cx| sign_in_with_google(core.clone(), device.clone(), cx)
                    }),
                )
                .into_any_element(),
            GmState::Pairing => crate::app::pill("gm-cancel", "Cancel", s, false)
                .on_click({
                    let core = core.clone();
                    move |_, _, _| {
                        core.gm_cancel_link();
                    }
                })
                .into_any_element(),
            _ => crate::app::pill("gm-unlink", "Unlink", s, false)
                .on_click({
                    let core = core.clone();
                    move |_, _, _| {
                        core.gm_unlink();
                    }
                })
                .into_any_element(),
        };
        let mut out = vec![Self::group(
            "GOOGLE MESSAGES",
            vec![Self::row(
                label,
                (!detail.is_empty()).then_some(detail.as_str()),
                action,
                s,
            )
            .into_any_element()],
            s,
        )
        .into_any_element()];
        if gm.state == GmState::LoggedOut && !signing_in && !crate::chrome_signin::can_read() {
            if let Some(b) = crate::chrome_signin::browser() {
                let note = format!(
                    "Sign-in opens a separate {} window. To reuse the Google login already in {} instead, give Tandem Full Disk Access; macOS protects the browser's data otherwise.",
                    b.app, b.app
                );
                out.push(
                    Self::group(
                        "USE YOUR BROWSER LOGIN",
                        vec![Self::row(
                            "Full Disk Access",
                            Some(note.as_str()),
                            crate::app::pill("gm-fda", "Open Settings", s, false)
                                .on_click(|_, _, _| {
                                    let _ = std::process::Command::new("open")
                                        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")
                                        .spawn();
                                })
                                .into_any_element(),
                            s,
                        )
                        .into_any_element()],
                        s,
                    )
                    .into_any_element(),
                );
            }
        }
        if let (GmState::Pairing, Some(emoji)) = (gm.state, gm.emoji.as_deref()) {
            out.push(
                div()
                    .flex()
                    .gap(px(18.))
                    .items_center()
                    .child(
                        div()
                            .flex_none()
                            .size(px(96.))
                            .rounded(px(20.))
                            .bg(s.card)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(56.))
                            .child(emoji.to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child("On your phone"))
                            .child(text("Google Messages shows a few emoji. Tap the one shown here to finish linking."))
                            .child(text("If nothing appears, open Google Messages and check the phone is online.")),
                    )
                    .into_any_element(),
            );
        }
        if let (GmState::Pairing, Some(url)) = (gm.state, gm.qr.as_deref()) {
            out.push(
                div()
                    .flex()
                    .gap(px(18.))
                    .items_center()
                    .child(qr_code(url))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("On your phone"),
                            )
                            .child(text("1. Open Google Messages"))
                            .child(text("2. Tap your profile picture, then Device pairing"))
                            .child(text("3. Tap QR code scanner and point it at this code"))
                            .child(text("The code refreshes every 30 seconds.")),
                    )
                    .into_any_element(),
            );
        }
        out.push(
            Self::group(
                "HOW IT WORKS",
                vec![div()
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(text("KDE Connect only sees the phone's SMS and MMS, so RCS chats never reach it. Tandem can instead pair with Google Messages the way messages.google.com does, which shows SMS, MMS and RCS together and sends RCS when your phone would."))
                    .child(text("Messages are relayed from your phone through Google's servers, so your phone needs to be online. Contacts, notifications and battery still come over KDE Connect."))
                    .child(text("This uses Google's unofficial web protocol via libgm from mautrix-gmessages and may break when Google changes it. Unlinking also removes Tandem from Device pairing on the phone."))
                    .into_any_element()],
                s,
            )
            .into_any_element(),
        );
        out
    }
}

/// Open the Google sign-in window and pair once it has the cookies.
fn sign_in_with_google(core: Core, device: Option<String>, cx: &mut App) {
    if !crate::google_signin::open() {
        return;
    }
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(500))
            .await;
        let result = cx.update(|_| crate::google_signin::poll());
        match result {
            crate::google_signin::Poll::Pending => {}
            crate::google_signin::Poll::Done(cookies) => {
                tracing::info!("google sign-in finished ({} cookies), pairing", cookies.len());
                core.gm_link_google(device.as_deref(), cookies);
                break;
            }
            crate::google_signin::Poll::Closed => {
                tracing::info!("google sign-in closed: {:?}", crate::chrome_signin::last_error());
                break;
            }
        }
    })
    .detach();
}

/// A QR code drawn as runs of dark modules, on white so phones can read it in dark mode.
fn qr_code(data: &str) -> AnyElement {
    let Ok(code) = qrcode::QrCode::new(data.as_bytes()) else {
        return div().into_any_element();
    };
    let n = code.width();
    let colors = code.to_colors();
    let m = px(3.5);
    let mut grid = div().flex().flex_col();
    for y in 0..n {
        let mut row = div().flex().h(m);
        let mut x = 0;
        while x < n {
            let dark = colors[y * n + x] == qrcode::Color::Dark;
            let start = x;
            while x < n && (colors[y * n + x] == qrcode::Color::Dark) == dark {
                x += 1;
            }
            let w = m * (x - start) as f32;
            row = row.child(div().w(w).h(m).when(dark, |d| d.bg(black())));
        }
        grid = grid.child(row);
    }
    div()
        .flex_none()
        .p(px(14.))
        .rounded(px(12.))
        .bg(white())
        .child(grid)
        .into_any_element()
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = cx.global::<Style>().clone();
        let tabs: Vec<AnyElement> = Tab::ALL
            .into_iter()
            .map(|t| {
                let active = t == self.tab;
                div()
                    .id(SharedString::from(format!("tab-{}", t.label())))
                    .mx(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .cursor_pointer()
                    .when(active, |d| d.bg(s.selection).text_color(s.selection_text))
                    .when(!active, |d| {
                        let h = s.hover;
                        d.hover(move |d| d.bg(h))
                    })
                    .child(icon(
                        t.icon(),
                        px(15.),
                        if active { s.selection_text } else { s.accent },
                    ))
                    .child(div().text_size(px(13.)).child(t.label()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = t;
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let content = self.render_tab(&s, cx);
        div()
            .size_full()
            .flex()
            .font_family(s.font.clone())
            .text_color(s.text)
            .bg(s.canvas)
            .child(
                div()
                    .w(px(190.))
                    .h_full()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .bg(s.chrome)
                    .border_r_1()
                    .border_color(s.hairline)
                    .child(
                        div()
                            .id("settings-drag")
                            .h(px(48.))
                            .on_mouse_down(MouseButton::Left, |_, w, _| w.start_window_move()),
                    )
                    .children(tabs),
            )
            .child(
                div()
                    .id("settings-content")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .bg(s.content)
                    .child(
                        div()
                            .id("settings-title")
                            .h(px(48.))
                            .px(px(24.))
                            .flex()
                            .items_center()
                            .text_size(px(15.))
                            .font_weight(FontWeight::BOLD)
                            .on_mouse_down(MouseButton::Left, |_, w, _| w.start_window_move())
                            .child(self.tab.label()),
                    )
                    .child(
                        div()
                            .px(px(24.))
                            .pb(px(24.))
                            .flex()
                            .flex_col()
                            .gap(px(18.))
                            .children(content),
                    ),
            )
    }
}
