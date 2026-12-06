//! Composable visual styles. Views never hard-code colors or radii; they ask the
//! active [`Style`] for tokens and surface treatments. Add a style by adding a
//! constructor here; nothing else changes.

use gpui_kit::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum StyleKind {
    /// Translucent, layered surfaces over a blurred window (macOS 26 look).
    LiquidGlass,
    /// Opaque, flat surfaces with hairline separators.
    Classic,
}

impl StyleKind {
    pub fn next(self) -> Self {
        match self {
            StyleKind::LiquidGlass => StyleKind::Classic,
            StyleKind::Classic => StyleKind::LiquidGlass,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            StyleKind::LiquidGlass => "Liquid Glass",
            StyleKind::Classic => "Classic",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Style {
    pub kind: StyleKind,
    pub dark: bool,
    pub font: SharedString,
    pub window_background: WindowBackgroundAppearance,
    /// Fills the whole window behind every panel.
    pub canvas: Hsla,
    /// Floating chrome (sidebar).
    pub chrome: Hsla,
    /// Reading surface (thread view).
    pub content: Hsla,
    /// Controls sitting on a surface (search field, composer).
    pub control: Hsla,
    /// Notification-style cards sitting on the content surface.
    pub card: Hsla,
    pub hairline: Hsla,
    /// Top-edge specular highlight for glass.
    pub highlight: Hsla,
    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_faint: Hsla,
    pub accent: Hsla,
    pub accent_text: Hsla,
    pub selection: Hsla,
    pub selection_text: Hsla,
    pub hover: Hsla,
    pub bubble_out: Hsla,
    pub bubble_out_text: Hsla,
    pub bubble_in: Hsla,
    pub bubble_in_text: Hsla,
    pub danger: Hsla,
    pub success: Hsla,
    /// Gap between floating panels and the window edge.
    pub inset: Pixels,
    pub radius_panel: Pixels,
    pub radius_control: Pixels,
    pub radius_row: Pixels,
    pub radius_bubble: Pixels,
}

impl Global for Style {}

fn c(hex: u32, alpha: f32) -> Hsla {
    let mut h: Hsla = rgb(hex).into();
    h.a = alpha;
    h
}

impl Style {
    pub fn new(kind: StyleKind, dark: bool) -> Self {
        let accent = if dark {
            c(0x0a84ff, 1.0)
        } else {
            c(0x007aff, 1.0)
        };
        let base = Style {
            kind,
            dark,
            font: ".SystemUIFont".into(),
            window_background: WindowBackgroundAppearance::Opaque,
            canvas: if dark {
                c(0x1c1c1e, 1.0)
            } else {
                c(0xf5f5f7, 1.0)
            },
            chrome: if dark {
                c(0x232326, 1.0)
            } else {
                c(0xececef, 1.0)
            },
            content: if dark {
                c(0x1c1c1e, 1.0)
            } else {
                c(0xffffff, 1.0)
            },
            control: if dark {
                c(0xffffff, 0.08)
            } else {
                c(0x000000, 0.05)
            },
            card: if dark {
                c(0x2a2d33, 1.0)
            } else {
                c(0xf1f3f6, 1.0)
            },
            hairline: if dark {
                c(0xffffff, 0.09)
            } else {
                c(0x000000, 0.1)
            },
            highlight: c(0xffffff, 0.0),
            text: if dark {
                c(0xf5f5f7, 1.0)
            } else {
                c(0x1d1d1f, 1.0)
            },
            text_muted: if dark {
                c(0xebebf5, 0.6)
            } else {
                c(0x3c3c43, 0.6)
            },
            text_faint: if dark {
                c(0xebebf5, 0.3)
            } else {
                c(0x3c3c43, 0.3)
            },
            accent,
            accent_text: c(0xffffff, 1.0),
            selection: accent,
            selection_text: c(0xffffff, 1.0),
            hover: if dark {
                c(0xffffff, 0.06)
            } else {
                c(0x000000, 0.04)
            },
            bubble_out: accent,
            bubble_out_text: c(0xffffff, 1.0),
            bubble_in: if dark {
                c(0x3a3a3c, 1.0)
            } else {
                c(0xe9e9eb, 1.0)
            },
            bubble_in_text: if dark {
                c(0xffffff, 1.0)
            } else {
                c(0x000000, 1.0)
            },
            danger: c(0xff453a, 1.0),
            success: c(0x30d158, 1.0),
            inset: px(0.),
            radius_panel: px(0.),
            radius_control: px(7.),
            radius_row: px(6.),
            radius_bubble: px(17.),
        };
        match kind {
            StyleKind::Classic => base,
            StyleKind::LiquidGlass => Style {
                window_background: WindowBackgroundAppearance::Blurred,
                canvas: if dark {
                    c(0x101014, 0.62)
                } else {
                    c(0xf2f2f7, 0.58)
                },
                chrome: if dark {
                    c(0xffffff, 0.07)
                } else {
                    c(0xffffff, 0.5)
                },
                content: if dark {
                    c(0x1a1a1e, 0.78)
                } else {
                    c(0xffffff, 0.82)
                },
                control: if dark {
                    c(0xffffff, 0.09)
                } else {
                    c(0xffffff, 0.75)
                },
                card: if dark {
                    c(0xffffff, 0.075)
                } else {
                    c(0xffffff, 0.78)
                },
                hairline: if dark {
                    c(0xffffff, 0.12)
                } else {
                    c(0xffffff, 0.7)
                },
                highlight: if dark {
                    c(0xffffff, 0.16)
                } else {
                    c(0xffffff, 0.95)
                },
                selection: if dark {
                    c(0x0a84ff, 0.85)
                } else {
                    c(0x007aff, 0.88)
                },
                hover: if dark {
                    c(0xffffff, 0.07)
                } else {
                    c(0xffffff, 0.55)
                },
                inset: px(8.),
                radius_panel: px(20.),
                radius_control: px(999.),
                radius_row: px(14.),
                radius_bubble: px(19.),
                ..base
            },
        }
    }

    pub fn is_glass(&self) -> bool {
        self.kind == StyleKind::LiquidGlass
    }

    /// A floating panel surface (sidebar, content pane).
    pub fn panel(&self, fill: Hsla) -> Div {
        let d = div().bg(fill).rounded(self.radius_panel);
        if self.is_glass() {
            d.border_1()
                .border_color(self.hairline)
                .shadow(vec![BoxShadow {
                    color: hsla(0., 0., 0., if self.dark { 0.35 } else { 0.12 }),
                    offset: point(px(0.), px(8.)),
                    blur_radius: px(28.),
                    spread_radius: px(0.),
                    inset: false,
                }])
        } else {
            d
        }
    }

    /// A capsule/field surface for inputs and segmented controls.
    pub fn field(&self) -> Div {
        let d = div().bg(self.control).rounded(self.radius_control);
        if self.is_glass() {
            d.border_1()
                .border_color(self.hairline)
                .shadow(vec![BoxShadow {
                    color: hsla(0., 0., 0., if self.dark { 0.25 } else { 0.06 }),
                    offset: point(px(0.), px(2.)),
                    blur_radius: px(8.),
                    spread_radius: px(0.),
                    inset: false,
                }])
        } else {
            d
        }
    }

    /// Thin top sheen that sells the "glass" on panels.
    pub fn sheen(&self) -> Option<Div> {
        self.is_glass().then(|| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(48.))
                .rounded_t(self.radius_panel)
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(self.highlight.opacity(0.35), 0.),
                    linear_color_stop(self.highlight.opacity(0.), 1.),
                ))
        })
    }

    /// Stable avatar color for a name.
    pub fn avatar_colors(&self, seed: &str) -> (Hsla, Hsla) {
        let mut h: u32 = 2166136261;
        for b in seed.bytes() {
            h = (h ^ b as u32).wrapping_mul(16777619);
        }
        let hue = (h % 360) as f32 / 360.;
        (
            hsla(hue, 0.55, 0.62, 1.),
            hsla((hue + 0.06) % 1., 0.6, 0.48, 1.),
        )
    }
}
