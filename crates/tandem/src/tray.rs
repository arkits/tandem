//! Menu bar extra: a template icon with the unread count, a native menu on
//! right-click and a glass popover on left-click.

use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::*;
use tandem_core::{Event, PairState};
use tray_icon::menu::{Menu as TrayMenu, MenuEvent, MenuItem as TrayMenuItem, PredefinedMenuItem};
use tray_icon::{
    MouseButton as TrayButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

use crate::app::{short_time, Section};
use crate::settings::{CoreHandle, Settings, SettingsView};
use crate::style::Style;
use crate::widgets::{self, avatar, device_tile, icon, Icon};

struct TrayState {
    icon: Option<TrayIcon>,
    status: TrayMenuItem,
    menu: TrayMenu,
    title: String,
    popover: Option<AnyWindowHandle>,
}

impl Global for TrayState {}

const ID_OPEN: &str = "open";
const ID_PING: &str = "ping";
const ID_FIND: &str = "find";
const ID_SEND_FILES: &str = "send-files";
const ID_SEND_CLIPBOARD: &str = "send-clipboard";
const ID_BROWSE: &str = "browse";
const ID_SETTINGS: &str = "settings";
const ID_QUIT: &str = "quit";

/// Render the tray glyph from our SVG icon set as a macOS template image.
fn tray_image() -> Option<tray_icon::Icon> {
    use resvg::{tiny_skia, usvg};
    let svg = crate::assets::icon_bytes("icons/smartphone.svg")?;
    let svg = String::from_utf8_lossy(&svg)
        .replace("currentColor", "#000")
        .replace("stroke-width=\"1.75\"", "stroke-width=\"2\"");
    let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).ok()?;
    let px = 36u32;
    let mut pixmap = tiny_skia::Pixmap::new(px, px)?;
    let scale = px as f32 / tree.size().width();
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    tray_icon::Icon::from_rgba_with_scale(pixmap.data().to_vec(), px, px, 2.0).ok()
}

fn build_menu() -> (TrayMenu, TrayMenuItem) {
    let menu = TrayMenu::new();
    let status = TrayMenuItem::with_id("status", "Looking for devices…", false, None);
    let _ = menu.append_items(&[
        &status,
        &PredefinedMenuItem::separator(),
        &TrayMenuItem::with_id(ID_OPEN, "Open Tandem", true, None),
        &TrayMenuItem::with_id(ID_PING, "Ping Phone", true, None),
        &TrayMenuItem::with_id(ID_FIND, "Find Phone", true, None),
        &TrayMenuItem::with_id(ID_SEND_FILES, "Send Files…", true, None),
        &TrayMenuItem::with_id(ID_SEND_CLIPBOARD, "Send Clipboard", true, None),
        &TrayMenuItem::with_id(ID_BROWSE, "Browse Phone", true, None),
        &PredefinedMenuItem::separator(),
        &TrayMenuItem::with_id(ID_SETTINGS, "Settings…", true, None),
        &TrayMenuItem::with_id(ID_QUIT, "Quit Tandem", true, None),
    ]);
    (menu, status)
}

fn create_icon(menu: &TrayMenu) -> Option<TrayIcon> {
    let mut b = TrayIconBuilder::new()
        .with_menu(Box::new(menu.clone()))
        .with_menu_on_left_click(false)
        .with_tooltip("Tandem");
    if let Some(i) = tray_image() {
        b = b.with_icon_templated(i);
    } else {
        b = b.with_title("T");
    }
    match b.build() {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::warn!("menu bar icon: {e}");
            None
        }
    }
}

pub fn install(cx: &mut App) {
    let (menu, status) = build_menu();
    let icon = cx
        .global::<Settings>()
        .show_menu_bar
        .then(|| create_icon(&menu))
        .flatten();
    cx.set_global(TrayState {
        icon,
        status,
        menu,
        title: String::new(),
        popover: None,
    });
    refresh(cx);

    if std::env::var_os("TANDEM_SHOW_POPOVER").is_some() {
        // Dev aid: open the popover where the menu bar extra usually sits.
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            cx.update(|cx| {
                if let Some(d) = cx.primary_display() {
                    let b = d.bounds();
                    open_popover(
                        point(b.origin.x + b.size.width - px(420.), b.origin.y + px(34.)),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    // tray-icon delivers events on global channels; drain them on the UI thread.
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(60))
            .await;
        cx.update(|cx| {
            while let Ok(e) = TrayIconEvent::receiver().try_recv() {
                if let TrayIconEvent::Click {
                    button: TrayButton::Left,
                    button_state: MouseButtonState::Up,
                    rect,
                    ..
                } = e
                {
                    toggle_popover(rect, cx);
                }
            }
            while let Ok(e) = MenuEvent::receiver().try_recv() {
                handle_menu(e.id.0.as_str(), cx);
            }
        });
    })
    .detach();
}

fn first_device(cx: &App) -> Option<tandem_core::DeviceSnapshot> {
    let core = &cx.global::<CoreHandle>().0;
    core.devices()
        .into_iter()
        .find(|d| d.pair_state == PairState::Paired && d.reachable)
}

fn handle_menu(id: &str, cx: &mut App) {
    let core = cx.global::<CoreHandle>().0.clone();
    match id {
        ID_OPEN => crate::app::open_main(cx),
        ID_PING => {
            if let Some(d) = first_device(cx) {
                core.ping(&d.id, Some("Hello from Tandem"));
            }
        }
        ID_FIND => {
            if let Some(d) = first_device(cx) {
                core.find_my_phone(&d.id);
            }
        }
        ID_SEND_FILES => {
            if let Some(d) = first_device(cx) {
                let rx = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: true,
                    prompt: Some("Send".into()),
                });
                cx.spawn(async move |_| {
                    if let Ok(Ok(Some(paths))) = rx.await {
                        core.send_files(&d.id, paths);
                    }
                })
                .detach();
            }
        }
        ID_SEND_CLIPBOARD => {
            if let (Some(d), Some(text)) = (first_device(cx), crate::desktop::clipboard_text()) {
                core.send_clipboard(&d.id, &text);
            }
        }
        ID_BROWSE => {
            if let Some(d) = first_device(cx) {
                core.browse_files(&d.id);
            }
        }
        ID_SETTINGS => SettingsView::open(cx),
        ID_QUIT => cx.quit(),
        _ => {}
    }
}

pub fn set_visible(visible: bool, cx: &mut App) {
    if !cx.has_global::<TrayState>() {
        return;
    }
    let menu = cx.global::<TrayState>().menu.clone();
    let has = cx.global::<TrayState>().icon.is_some();
    if visible && !has {
        let icon = create_icon(&menu);
        cx.global_mut::<TrayState>().icon = icon;
        cx.global_mut::<TrayState>().title.clear();
        refresh(cx);
    } else if !visible && has {
        cx.global_mut::<TrayState>().icon = None;
    }
}

/// Update the unread badge and status line. Cheap; called after every event.
pub fn refresh(cx: &mut App) {
    if !cx.has_global::<TrayState>() {
        return;
    }
    let core = cx.global::<CoreHandle>().0.clone();
    let dev = core
        .devices()
        .into_iter()
        .find(|d| d.pair_state == PairState::Paired && d.reachable)
        .or_else(|| {
            core.devices()
                .into_iter()
                .find(|d| d.pair_state == PairState::Paired)
        });
    let (status, unread) = match &dev {
        Some(d) if d.reachable => {
            let mut s = d.name.clone();
            if let Some(b) = &d.battery {
                s.push_str(&format!(
                    " — {}%{}",
                    b.charge,
                    if b.charging { " charging" } else { "" }
                ));
            }
            (
                s,
                core.conversations(&d.id)
                    .iter()
                    .filter(|c| c.unread && !(c.spam && cx.global::<Settings>().hide_spam))
                    .count(),
            )
        }
        Some(d) => (format!("{} — offline", d.name), 0),
        None => ("No paired devices".into(), 0),
    };
    let title = if unread > 0 {
        unread.to_string()
    } else {
        String::new()
    };
    let st = cx.global_mut::<TrayState>();
    st.status.set_text(status);
    if st.title != title {
        if let Some(i) = &st.icon {
            i.set_title(if title.is_empty() {
                None
            } else {
                Some(title.clone())
            });
        }
        st.title = title;
    }
    if let Some(p) = st.popover {
        let _ = p.update(cx, |_, _, cx| cx.refresh_windows());
    }
}

fn toggle_popover(rect: tray_icon::Rect, cx: &mut App) {
    if let Some(h) = cx.global_mut::<TrayState>().popover.take() {
        if h.update(cx, |_, window, _| window.remove_window()).is_ok() {
            return;
        }
    }
    let scale = crate::platform::scale_factor() as f32;
    let w = px(360.);
    let ix = rect.position.x as f32 / scale;
    let iy = rect.position.y as f32 / scale;
    let iw = rect.size.width as f32 / scale;
    let ih = rect.size.height as f32 / scale;
    let origin = point(px(ix + iw / 2.) - w / 2., px(iy + ih + 4.));
    open_popover(origin, cx);
}

fn open_popover(origin: Point<Pixels>, cx: &mut App) {
    let (w, h) = (px(360.), px(500.));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin,
            size: size(w, h),
        })),
        titlebar: None,
        kind: WindowKind::PopUp,
        focus: true,
        is_movable: false,
        is_resizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    if let Ok((handle, _)) = gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| Popover::new(window, cx))
    }) {
        cx.global_mut::<TrayState>().popover = Some(handle);
        cx.activate(true);
    }
}

fn close_popover(cx: &mut App) {
    if let Some(h) = cx.global_mut::<TrayState>().popover.take() {
        let _ = h.update(cx, |_, window, _| window.remove_window());
    }
}

pub struct Popover {
    _subs: Vec<Subscription>,
}

impl Popover {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hub = cx.global::<crate::hub::HubHandle>().0.clone();
        let subs = vec![
            cx.observe_window_activation(window, |_, window, cx| {
                if !window.is_window_active() {
                    // Defer: closing a window inside its own activation callback is unsafe.
                    cx.defer(close_popover);
                }
            }),
            cx.subscribe(&hub, |_, _, _: &Event, cx| cx.notify()),
        ];
        Popover { _subs: subs }
    }
}

impl Render for Popover {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = cx.global::<Style>().clone();
        let core = cx.global::<CoreHandle>().0.clone();
        let dev = core
            .devices()
            .into_iter()
            .find(|d| d.pair_state == PairState::Paired && d.reachable)
            .or_else(|| {
                core.devices()
                    .into_iter()
                    .find(|d| d.pair_state == PairState::Paired)
            });

        let header = match &dev {
            None => div()
                .p(px(14.))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(icon(Icon::Radar, px(22.), s.text_muted))
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(s.text_muted)
                        .child("No paired phone yet"),
                )
                .into_any_element(),
            Some(d) => {
                let id1 = d.id.clone();
                let id2 = d.id.clone();
                div()
                    .p(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(device_tile(&d.device_type, px(36.), &s))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(d.name.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .text_size(px(11.))
                                    .text_color(s.text_muted)
                                    .when(!d.reachable, |e| e.child("Offline"))
                                    .when_some(d.battery.clone().filter(|_| d.reachable), |e, b| {
                                        e.child(widgets::battery(b.charge, b.charging, &s))
                                            .child(format!("{}%", b.charge))
                                    })
                                    .when_some(
                                        d.signal.clone().filter(|_| d.reachable),
                                        |e, (sig, net)| {
                                            e.child(widgets::signal(sig, &s)).child(net)
                                        },
                                    ),
                            ),
                    )
                    .child(
                        crate::app::icon_button("pop-ping", Icon::Ping, &s).on_click(
                            move |_, _, cx| {
                                cx.global::<CoreHandle>()
                                    .0
                                    .ping(&id1, Some("Hello from Tandem"));
                            },
                        ),
                    )
                    .child(
                        crate::app::icon_button("pop-find", Icon::BellRing, &s).on_click(
                            move |_, _, cx| {
                                cx.global::<CoreHandle>().0.find_my_phone(&id2);
                            },
                        ),
                    )
                    .into_any_element()
            }
        };

        let mut convs: Vec<AnyElement> = Vec::new();
        let mut notifs: Vec<AnyElement> = Vec::new();
        if let Some(d) = dev.as_ref().filter(|d| d.pair_state == PairState::Paired) {
            let hide_spam = cx.global::<Settings>().hide_spam;
            let recent = core.conversations(&d.id).into_iter();
            for c in recent.filter(|c| !(hide_spam && c.spam)).take(5) {
                let tid = c.thread_id;
                let av = avatar(&c.display_name, c.avatar.as_ref(), px(30.), &s, cx);
                convs.push(
                    div()
                        .id(("pop-conv", tid as u64))
                        .mx(px(6.))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(10.))
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .cursor_pointer()
                        .hover({
                            let h = s.hover;
                            move |d| d.bg(h)
                        })
                        .child(av)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(c.display_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(s.text_muted)
                                                .child(short_time(c.latest.date)),
                                        ),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(s.text_muted)
                                        .child(c.latest.body.replace('\n', " ")),
                                ),
                        )
                        .when(c.unread, |e| {
                            e.child(div().size(px(7.)).rounded_full().bg(s.accent))
                        })
                        .on_click(move |_, _, cx| {
                            close_popover(cx);
                            crate::app::open_thread_external(tid, cx);
                        })
                        .into_any_element(),
                );
            }
            for n in core.notifications(&d.id).into_iter().take(3) {
                let ic = match n.icon.as_ref().and_then(|b| crate::images::image(b, cx)) {
                    Some(i) => img(i).size(px(22.)).rounded(px(5.)).into_any_element(),
                    None => icon(Icon::Bell, px(18.), s.text_muted).into_any_element(),
                };
                notifs.push(
                    div()
                        .mx(px(6.))
                        .px(px(8.))
                        .py(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .child(ic)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(format!("{} · {}", n.app_name, n.title)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.5))
                                        .text_color(s.text_muted)
                                        .child(n.text.replace('\n', " ")),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }

        let section = |title: &str| {
            div()
                .px(px(16.))
                .pt(px(10.))
                .pb(px(4.))
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(s.text_faint)
                .child(title.to_string())
        };
        let has_convs = !convs.is_empty();
        let has_notifs = !notifs.is_empty();

        div()
            .size_full()
            .p(px(1.))
            .font_family(s.font.clone())
            .text_color(s.text)
            .child(
                div()
                    .size_full()
                    .rounded(px(14.))
                    .bg(if s.dark {
                        hsla(0., 0., 0.13, 0.97)
                    } else {
                        hsla(0., 0., 0.98, 0.97)
                    })
                    .border_1()
                    .border_color(s.hairline)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(div().h(px(1.)).bg(s.hairline))
                    .child(
                        div()
                            .id("pop-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .when(has_convs, |d| d.child(section("MESSAGES")).children(convs))
                            .when(has_notifs, |d| {
                                d.child(section("NOTIFICATIONS")).children(notifs)
                            }),
                    )
                    .child(div().h(px(1.)).bg(s.hairline))
                    .child(
                        div()
                            .p(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                crate::app::pill("pop-open", "Open Tandem", &s, true).on_click(
                                    |_, _, cx| {
                                        close_popover(cx);
                                        crate::app::open_main(cx);
                                    },
                                ),
                            )
                            .child(
                                crate::app::pill("pop-notifs", "Notifications", &s, false)
                                    .on_click(|_, _, cx| {
                                        close_popover(cx);
                                        crate::app::open_section(Section::Notifications, cx);
                                    }),
                            )
                            .child(div().flex_1())
                            .child(
                                crate::app::icon_button("pop-settings", Icon::Settings, &s)
                                    .on_click(|_, _, cx| {
                                        close_popover(cx);
                                        SettingsView::open(cx);
                                    }),
                            )
                            .child(
                                crate::app::icon_button("pop-quit", Icon::Power, &s)
                                    .on_click(|_, _, cx| cx.quit()),
                            ),
                    ),
            )
    }
}
