//! Small, style-aware building blocks shared by all windows.

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::style::Style;

/// Icon names map to `assets/icons/<name>.svg` (Lucide).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Messages,
    Bell,
    BellRing,
    Phone,
    Tablet,
    Laptop,
    Desktop,
    Tv,
    Search,
    Compose,
    Send,
    Settings,
    Bolt,
    Ping,
    Refresh,
    Radar,
    Offline,
    Palette,
    Info,
    Power,
    Person,
    ChevronDown,
    ChevronUp,
    Play,
    Pause,
    Next,
    Previous,
    Upload,
    Download,
    Call,
    BellOff,
    Paperclip,
    Close,
    Music,
    Folder,
    Clipboard,
    Terminal,
    Pointer,
    Copy,
    PhoneMissed,
    PhoneIncoming,
}

impl Icon {
    pub fn path(self) -> &'static str {
        match self {
            Icon::Messages => "icons/message-circle.svg",
            Icon::Bell => "icons/bell.svg",
            Icon::BellRing => "icons/bell-ring.svg",
            Icon::Phone => "icons/smartphone.svg",
            Icon::Tablet => "icons/tablet-smartphone.svg",
            Icon::Laptop => "icons/laptop.svg",
            Icon::Desktop => "icons/monitor.svg",
            Icon::Tv => "icons/tv.svg",
            Icon::Search => "icons/search.svg",
            Icon::Compose => "icons/square-pen.svg",
            Icon::Send => "icons/arrow-up.svg",
            Icon::Settings => "icons/settings.svg",
            Icon::Bolt => "icons/zap.svg",
            Icon::Ping => "icons/radio.svg",
            Icon::Refresh => "icons/refresh-cw.svg",
            Icon::Radar => "icons/radar.svg",
            Icon::Offline => "icons/wifi-off.svg",
            Icon::Palette => "icons/palette.svg",
            Icon::Info => "icons/info.svg",
            Icon::Power => "icons/power.svg",
            Icon::Person => "icons/user.svg",
            Icon::ChevronDown => "icons/chevron-down.svg",
            Icon::ChevronUp => "icons/chevron-up.svg",
            Icon::Play => "icons/play.svg",
            Icon::Pause => "icons/pause.svg",
            Icon::Next => "icons/skip-forward.svg",
            Icon::Previous => "icons/skip-back.svg",
            Icon::Upload => "icons/upload.svg",
            Icon::Download => "icons/download.svg",
            Icon::Call => "icons/phone-call.svg",
            Icon::BellOff => "icons/bell-off.svg",
            Icon::Paperclip => "icons/paperclip.svg",
            Icon::Close => "icons/x.svg",
            Icon::Music => "icons/music.svg",
            Icon::Folder => "icons/folder.svg",
            Icon::Clipboard => "icons/clipboard.svg",
            Icon::Terminal => "icons/terminal.svg",
            Icon::Pointer => "icons/mouse-pointer.svg",
            Icon::Copy => "icons/copy.svg",
            Icon::PhoneMissed => "icons/phone-missed.svg",
            Icon::PhoneIncoming => "icons/phone-incoming.svg",
        }
    }

    pub fn for_device(kind: &str) -> Icon {
        match kind {
            "phone" => Icon::Phone,
            "tablet" => Icon::Tablet,
            "laptop" => Icon::Laptop,
            "tv" => Icon::Tv,
            _ => Icon::Desktop,
        }
    }
}

pub fn icon(i: Icon, size: Pixels, color: Hsla) -> Svg {
    svg()
        .path(i.path())
        .size(size)
        .flex_none()
        .text_color(color)
}

/// A rounded tile with a device icon, like System Settings.
pub fn device_tile(kind: &str, size: Pixels, s: &Style) -> Div {
    div()
        .size(size)
        .flex_none()
        .rounded(size * 0.28)
        .bg(linear_gradient(
            180.,
            linear_color_stop(s.accent.opacity(0.95), 0.),
            linear_color_stop(s.accent.opacity(0.75), 1.),
        ))
        .flex()
        .items_center()
        .justify_center()
        .child(icon(Icon::for_device(kind), size * 0.58, s.accent_text))
}

/// Battery glyph drawn like the macOS menu bar battery.
pub fn battery(charge: i64, charging: bool, s: &Style) -> Div {
    let charge = charge.clamp(0, 100);
    let (w, h) = (px(22.), px(11.));
    let inner_w = (w - px(4.)) * (charge as f32 / 100.);
    let fill = if charging {
        s.success
    } else if charge <= 20 {
        s.danger
    } else {
        s.text
    };
    div()
        .flex()
        .items_center()
        .gap(px(1.))
        .child(
            div()
                .relative()
                .w(w)
                .h(h)
                .rounded(px(3.5))
                .border_1()
                .border_color(s.text_muted)
                .child(
                    div()
                        .absolute()
                        .left(px(1.))
                        .top(px(1.))
                        .h(h - px(4.))
                        .w(inner_w)
                        .rounded(px(1.5))
                        .bg(fill),
                )
                .when(charging, |d| {
                    d.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(Icon::Bolt, px(9.), s.text)),
                    )
                }),
        )
        .child(
            div()
                .w(px(1.5))
                .h(px(4.))
                .rounded_r(px(1.))
                .bg(s.text_muted),
        )
}

/// Four-bar cellular signal glyph.
pub fn signal(strength: i64, s: &Style) -> Div {
    let mut d = div().flex().items_end().gap(px(1.5)).h(px(11.));
    for i in 0..4 {
        let on = (i as i64) < strength.clamp(0, 4);
        d = d.child(
            div()
                .w(px(3.))
                .h(px(4.) + px(2.5) * i as f32)
                .rounded(px(1.))
                .bg(if on { s.text } else { s.text_faint }),
        );
    }
    d
}

/// macOS-style switch.
pub fn toggle(id: impl Into<ElementId>, on: bool, s: &Style) -> Stateful<Div> {
    let (w, h) = (px(34.), px(20.));
    div()
        .id(id.into())
        .w(w)
        .h(h)
        .flex_none()
        .rounded_full()
        .bg(if on { s.accent } else { s.control })
        .border_1()
        .border_color(if on { s.accent } else { s.hairline })
        .cursor_pointer()
        .relative()
        .child(
            div()
                .absolute()
                .top(px(1.))
                .left(if on { w - h + px(1.) } else { px(1.) })
                .size(h - px(4.))
                .rounded_full()
                .bg(white())
                .shadow_sm(),
        )
}

/// Segmented control. Returns one stateful segment per option; caller attaches clicks.
pub fn segment(id: impl Into<ElementId>, label: &str, active: bool, s: &Style) -> Stateful<Div> {
    div()
        .id(id.into())
        .px(px(12.))
        .py(px(4.))
        .rounded(px(6.))
        .text_size(px(12.5))
        .cursor_pointer()
        .when(active, |d| {
            d.bg(s.content)
                .text_color(s.text)
                .shadow_sm()
                .font_weight(FontWeight::MEDIUM)
        })
        .when(!active, |d| d.text_color(s.text_muted))
        .child(label.to_string())
}

pub fn segmented(children: Vec<AnyElement>, s: &Style) -> Div {
    div()
        .flex()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(8.))
        .bg(s.control)
        .border_1()
        .border_color(s.hairline)
        .children(children)
}

/// Contact photo, or initials on a stable gradient.
pub fn avatar(
    name: &str,
    photo: Option<&std::sync::Arc<Vec<u8>>>,
    size: Pixels,
    s: &Style,
    cx: &mut App,
) -> AnyElement {
    if let Some(i) = photo.and_then(|p| crate::images::image(p, cx)) {
        return img(i)
            .size(size)
            .flex_none()
            .rounded_full()
            .object_fit(ObjectFit::Cover)
            .into_any_element();
    }
    let (a, b) = s.avatar_colors(name);
    let initials: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().find(|c| c.is_alphabetic()))
        .take(2)
        .collect::<String>()
        .to_uppercase();
    let inner: AnyElement = if initials.is_empty() {
        // Numbers and short codes: a person glyph like Contacts.app.
        icon(Icon::Person, size * 0.55, white().opacity(0.92)).into_any_element()
    } else {
        div().child(initials).into_any_element()
    };
    div()
        .size(size)
        .flex_none()
        .rounded_full()
        .bg(linear_gradient(
            180.,
            linear_color_stop(a, 0.),
            linear_color_stop(b, 1.),
        ))
        .flex()
        .items_center()
        .justify_center()
        .text_color(white())
        .text_size(size * 0.4)
        .font_weight(FontWeight::SEMIBOLD)
        .child(inner)
        .into_any_element()
}
