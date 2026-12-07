//! Dedicated panes for the KDE Connect features: Files, Clipboard, Media,
//! Calls and Remote. A child module of `app`, so it works on `TandemApp`
//! directly.

use super::*;

/// One clipboard entry, newest first. Kept in memory only.
pub(super) struct Clip {
    pub text: String,
    pub from_phone: bool,
    pub at: i64,
}

/// One call, newest first. Kept in memory only.
pub(super) struct CallEntry {
    pub device_id: String,
    pub call: Call,
    pub at: i64,
}

const CLIP_HISTORY: usize = 30;
const CALL_LOG: usize = 100;
/// A Ringing/Talking/Missed sequence for one number belongs to one entry if
/// it happens within this long.
const CALL_WINDOW_MS: i64 = 3 * 60 * 60 * 1000;

fn now_ms() -> i64 {
    Local::now().timestamp_millis()
}

fn mmss(ms: i64) -> String {
    let s = (ms.max(0) / 1000) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// First few lines of a clipboard entry, for display.
fn preview(text: &str) -> String {
    let mut out: String = text.lines().take(4).collect::<Vec<_>>().join("\n");
    if out.chars().count() > 280 {
        out = out.chars().take(280).collect::<String>() + "…";
    } else if text.lines().count() > 4 {
        out.push('…');
    }
    out
}

// ------------------------------------------------------------------ layout

fn header(title: &str, detail: String, s: &Style) -> Stateful<Div> {
    div()
        .id("pane-drag")
        .flex_none()
        .pt(px(22.))
        .pb(px(16.))
        .px(px(24.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
        .child(
            div()
                .text_size(px(20.))
                .font_weight(FontWeight::BOLD)
                .child(title.to_string()),
        )
        .child(
            div()
                .text_size(px(12.5))
                .text_color(s.text_muted)
                .child(detail),
        )
}

fn pane(id: &'static str, header: Stateful<Div>, body: Vec<AnyElement>) -> AnyElement {
    div()
        .id(id)
        .size_full()
        .overflow_y_scroll()
        .child(header)
        .child(
            div()
                .px(px(24.))
                .pb(px(28.))
                .flex()
                .flex_col()
                .gap(px(14.))
                .max_w(px(680.))
                .children(body),
        )
        .into_any_element()
}

fn card(id: impl Into<ElementId>, title: &str, s: &Style) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex()
        .flex_col()
        .gap(px(10.))
        .p(px(16.))
        .rounded(px(14.))
        .bg(s.control)
        .border_1()
        .border_color(s.hairline)
        .when(!title.is_empty(), |c| {
            c.child(
                div()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(s.text_muted)
                    .child(title.to_string()),
            )
        })
}

fn muted(t: impl Into<SharedString>, s: &Style) -> Div {
    div()
        .text_size(px(12.5))
        .text_color(s.text_muted)
        .child(t.into())
}

/// Label, optional detail, and a control on the right.
fn setting_row(label: &str, detail: &str, control: impl IntoElement, s: &Style) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(px(13.)).child(label.to_string()))
                .when(!detail.is_empty(), |c| {
                    c.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(s.text_muted)
                            .child(detail.to_string()),
                    )
                }),
        )
        .child(div().flex_none().child(control))
}

fn offline_note(d: &DeviceSnapshot, s: &Style) -> Option<AnyElement> {
    (!d.reachable).then(|| {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(10.))
            .bg(s.hover)
            .child(icon(Icon::Offline, px(14.), s.text_muted))
            .child(muted(
                format!("{} is offline. This comes back when it reconnects.", d.name),
                s,
            ))
            .into_any_element()
    })
}

fn input_field(input: &Entity<InputState>, s: &Style) -> Div {
    div()
        .h(px(30.))
        .px(px(8.))
        .rounded(px(7.))
        .bg(s.content)
        .border_1()
        .border_color(s.hairline)
        .flex()
        .items_center()
        .child(Input::new(input).appearance(false))
}

impl Section {
    /// Sections about the phone's KDE Connect features, in sidebar order.
    pub const FEATURES: [(Section, &'static str, Icon, &'static str); 5] = [
        (Section::Files, "Files", Icon::Folder, "nav-files"),
        (Section::Clipboard, "Clipboard", Icon::Clipboard, "nav-clip"),
        (Section::Media, "Media", Icon::Music, "nav-media"),
        (Section::Calls, "Calls", Icon::Call, "nav-calls"),
        (Section::Remote, "Remote", Icon::Pointer, "nav-remote"),
    ];

    pub fn is_feature(self) -> bool {
        Self::FEATURES.iter().any(|(f, ..)| *f == self)
    }
}

impl TandemApp {
    // -------------------------------------------------------------- state

    /// Notice local copies (cheap: compares the pasteboard's change counter).
    pub(super) fn poll_clipboard(&mut self, cx: &mut Context<Self>) {
        let n = crate::desktop::clipboard_change_count();
        if n == self.clip_count {
            return;
        }
        self.clip_count = n;
        self.mac_clip = crate::desktop::clipboard_text().filter(|t| !t.trim().is_empty());
        if cx.global::<settings::Settings>().sync_clipboard {
            if let Some(t) = self.mac_clip.clone() {
                self.push_clip(t, false);
            }
        }
        if self.section == Section::Clipboard {
            cx.notify();
        }
    }

    pub(super) fn push_clip(&mut self, text: String, from_phone: bool) {
        if text.trim().is_empty() {
            return;
        }
        if let Some(top) = self.clips.first_mut().filter(|c| c.text == text) {
            // The phone's clipboard lands on the Mac's too; keep it labelled
            // as coming from the phone whichever is noticed first.
            top.from_phone |= from_phone;
            return;
        }
        self.clips.retain(|c| c.text != text);
        self.clips.insert(
            0,
            Clip {
                text,
                from_phone,
                at: now_ms(),
            },
        );
        self.clips.truncate(CLIP_HISTORY);
    }

    pub(super) fn log_call(&mut self, device_id: &str, call: &Call) {
        let now = now_ms();
        let key = phone_key(&call.number);
        let recent = self.call_log.iter_mut().find(|e| {
            e.device_id == device_id
                && phone_key(&e.call.number) == key
                && now - e.at < CALL_WINDOW_MS
        });
        let ringing = recent.filter(|e| e.call.state == CallState::Ringing);
        match (call.state, ringing) {
            (CallState::Ringing, Some(e)) => e.call = call.clone(),
            (CallState::Talking | CallState::Missed, Some(e)) => {
                e.call.state = call.state;
                if !call.name.is_empty() {
                    e.call.name = call.name.clone();
                }
            }
            // A cancelled ring that was never answered nor reported missed
            // (declined); the entry stays as an incoming call.
            (CallState::Ended, _) => {}
            (_, _) => {
                self.call_log.insert(
                    0,
                    CallEntry {
                        device_id: device_id.into(),
                        call: call.clone(),
                        at: now,
                    },
                );
                self.call_log.truncate(CALL_LOG);
            }
        }
    }

    /// Missed calls since the Calls section was last shown.
    pub(super) fn unseen_missed(&self) -> usize {
        self.call_log
            .iter()
            .filter(|e| {
                Some(&e.device_id) == self.device.as_ref()
                    && e.call.state == CallState::Missed
                    && e.at > self.calls_seen_at
            })
            .count()
    }

    /// Open the conversation with `number`, or start one.
    fn message_number(&mut self, number: String, window: &mut Window, cx: &mut Context<Self>) {
        let key = phone_key(&number);
        self.ensure_conversations();
        let thread = self
            .conversations
            .iter()
            .find(|c| c.addresses.len() == 1 && phone_key(&c.addresses[0]) == key)
            .map(|c| c.thread_id);
        match thread {
            Some(t) => self.open_thread(t, window, cx),
            None => {
                self.start_new_message(window, cx);
                self.recipient
                    .update(cx, |s, cx| s.set_value(number, window, cx));
                self.composer.update(cx, |s, cx| s.focus(window, cx));
            }
        }
        cx.notify();
    }

    // -------------------------------------------------------------- render

    pub(super) fn render_feature(&mut self, s: &Style, cx: &mut Context<Self>) -> AnyElement {
        let Some(d) = self.current().cloned() else {
            return div().into_any_element();
        };
        match self.section {
            Section::Files => self.render_files(&d, s, cx),
            Section::Clipboard => self.render_clipboard(&d, s, cx),
            Section::Media => self.render_media(&d, s, cx),
            Section::Calls => self.render_calls(&d, s, cx),
            _ => self.render_remote(&d, s, cx),
        }
    }

    fn render_files(
        &mut self,
        d: &DeviceSnapshot,
        s: &Style,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let live = d.reachable;
        let can_send = live && d.accepts("kdeconnect.share.request");
        let accent = s.accent;
        let drop = div()
            .id("drop-zone")
            .py(px(34.))
            .px(px(18.))
            .rounded(px(14.))
            .border_2()
            .border_dashed()
            .border_color(s.hairline)
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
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
            .child(icon(Icon::Upload, px(28.), s.text_muted))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("Drop files to send them to {}", d.name)),
            )
            .child(div().flex().gap(px(6.)).pt(px(4.)).when(can_send, |r| {
                r.child(
                    pill("send-files", "Choose Files…", s, true)
                        .on_click(cx.listener(|this, _, _, cx| this.pick_files_to_send(cx))),
                )
            }));

        let actions = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .when(live && d.sends("kdeconnect.sftp"), |r| {
                r.child(
                    pill("browse", "Browse Phone", s, false)
                        .on_click(cx.listener(|this, _, _, cx| this.browse_phone(cx))),
                )
            })
            .child(
                pill("downloads", "Show Received Files", s, false).on_click(cx.listener(
                    |this, _, _, cx| {
                        let dir = this.core.downloads_dir();
                        cx.open_with_system(&dir);
                    },
                )),
            );

        let transfers: Vec<Transfer> = self
            .transfers
            .iter()
            .filter(|t| t.device_id == d.id)
            .cloned()
            .collect();
        let mut list =
            card("card-transfers", "", s).child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(s.text_muted)
                            .child("TRANSFERS"),
                    )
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
        if transfers.is_empty() {
            list = list.child(muted(
                "Files you send or receive show up here. Files from the phone are saved to your Downloads folder.",
                s,
            ));
        }
        for t in transfers {
            list = list.child(transfer_row(&t, s));
        }

        let body = offline_note(d, s)
            .into_iter()
            .chain([
                drop.into_any_element(),
                actions.into_any_element(),
                list.into_any_element(),
            ])
            .collect();
        pane(
            "files-scroll",
            header(
                "Files",
                format!(
                    "Send files to {} and see what it shares with this Mac.",
                    d.name
                ),
                s,
            ),
            body,
        )
    }

    fn render_clipboard(
        &mut self,
        d: &DeviceSnapshot,
        s: &Style,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sync_on = cx.global::<settings::Settings>().sync_clipboard;
        let can_send = d.reachable && d.accepts("kdeconnect.clipboard");

        let current = card("card-mac-clip", "ON THIS MAC NOW", s)
            .child(match &self.mac_clip {
                Some(t) => div()
                    .p(px(12.))
                    .rounded(px(10.))
                    .bg(s.content)
                    .text_size(px(13.))
                    .child(preview(t))
                    .into_any_element(),
                None => muted("The clipboard has no text.", s).into_any_element(),
            })
            .when(can_send && self.mac_clip.is_some(), |c| {
                c.child(
                    div().flex().child(
                        pill("send-clip", format!("Send to {}", d.name), s, true)
                            .on_click(cx.listener(|this, _, _, cx| this.send_clipboard(cx))),
                    ),
                )
            });

        let sync = card("card-clip-sync", "", s).child(setting_row(
            "Sync clipboard",
            "Copying on either device updates the other. Android only shares its clipboard when you send it from KDE Connect's notification or tile.",
            widgets::toggle("clip-sync", sync_on, s).on_click(|_, _, cx| {
                settings::update(cx, |s| s.sync_clipboard = !s.sync_clipboard)
            }),
            s,
        ));

        let dev_clips: Vec<(usize, &Clip)> = self.clips.iter().enumerate().collect();
        let mut history = card("card-clip-history", "", s).child(
            div()
                .flex()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(s.text_muted)
                        .child("HISTORY"),
                )
                .when(!dev_clips.is_empty(), |r| {
                    r.child(pill("clear-clips", "Clear", s, false).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.clips.clear();
                            cx.notify();
                        },
                    )))
                }),
        );
        if dev_clips.is_empty() {
            history = history.child(muted(
                if sync_on {
                    "Text copied on this Mac or received from the phone shows up here. It is kept only until Tandem quits."
                } else {
                    "Text received from the phone shows up here. Turn on sync to also list what you copy on this Mac."
                },
                s,
            ));
        }
        let h = s.hover;
        for (ix, c) in dev_clips {
            let (copy_text, send_text) = (c.text.clone(), c.text.clone());
            history = history.child(
                div()
                    .id(SharedString::from(format!("clip-{ix}")))
                    .px(px(8.))
                    .py(px(8.))
                    .rounded(px(10.))
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .hover(move |r| r.bg(h))
                    .child(div().pt(px(2.)).child(icon(
                        if c.from_phone {
                            Icon::for_device(&d.device_type)
                        } else {
                            Icon::Laptop
                        },
                        px(15.),
                        s.text_muted,
                    )))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(div().text_size(px(13.)).child(preview(&c.text)))
                            .child(div().text_size(px(10.5)).text_color(s.text_faint).child(
                                format!(
                                    "{} · {}",
                                    if c.from_phone {
                                        format!("From {}", d.name)
                                    } else {
                                        "Copied on this Mac".to_string()
                                    },
                                    rel_time(c.at)
                                ),
                            )),
                    )
                    .child(
                        icon_button(SharedString::from(format!("clip-copy-{ix}")), Icon::Copy, s)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                crate::desktop::set_clipboard_text(&copy_text);
                                this.toast("Copied", cx);
                            })),
                    )
                    .when(can_send, |r| {
                        r.child(
                            icon_button(
                                SharedString::from(format!("clip-send-{ix}")),
                                Icon::Upload,
                                s,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    let Some(dev) = this.device.clone() else {
                                        return;
                                    };
                                    if this.core.send_clipboard(&dev, &send_text) {
                                        this.toast("Sent to phone", cx);
                                    } else {
                                        this.toast("Phone is not reachable", cx);
                                    }
                                },
                            )),
                        )
                    }),
            );
        }

        let body = offline_note(d, s)
            .into_iter()
            .chain([
                current.into_any_element(),
                sync.into_any_element(),
                history.into_any_element(),
            ])
            .collect();
        pane(
            "clip-scroll",
            header(
                "Clipboard",
                format!("Share copied text between this Mac and {}.", d.name),
                s,
            ),
            body,
        )
    }

    fn render_media(
        &mut self,
        d: &DeviceSnapshot,
        s: &Style,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = cx.global::<settings::Settings>().clone();
        let mut body: Vec<AnyElement> = offline_note(d, s).into_iter().collect();

        if !d.sends("kdeconnect.mpris") {
            body.push(
                card("card-no-media", "", s)
                    .child(muted(
                        format!(
                            "{} doesn't share its media. Turn on Media control in the KDE Connect app.",
                            d.name
                        ),
                        s,
                    ))
                    .into_any_element(),
            );
        } else if self.players.is_empty() {
            body.push(
                card("card-no-media", "", s)
                    .items_center()
                    .py(px(30.))
                    .child(icon(Icon::Music, px(28.), s.text_faint))
                    .child(muted(format!("Nothing is playing on {}.", d.name), s))
                    .into_any_element(),
            );
        }

        for (ix, p) in self.players.clone().into_iter().enumerate() {
            let art = p.art.as_ref().and_then(|b| crate::images::image(b, cx));
            let sub = [p.artist.as_str(), p.album.as_str()]
                .iter()
                .filter(|x| !x.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(" — ");
            let ctl = |id: String, i: Icon, action: MediaAction, cx: &mut Context<Self>| {
                let (dev, player) = (d.id.clone(), p.name.clone());
                div()
                    .id(SharedString::from(id))
                    .size(px(40.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover({
                        let h = s.hover;
                        move |d| d.bg(h)
                    })
                    .child(icon(i, px(20.), s.text))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.core.media_control(&dev, &player, action);
                        this.players = this.core.media_players(&dev);
                        cx.notify();
                    }))
            };
            let frac = if p.length_ms > 0 {
                (p.position_ms as f32 / p.length_ms as f32).clamp(0., 1.)
            } else {
                0.
            };
            let vol = p.volume;
            let set_vol = |id: String, label: &'static str, to: i64, cx: &mut Context<Self>| {
                let (dev, player) = (d.id.clone(), p.name.clone());
                pill(SharedString::from(id), label, s, false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.core.media_control(
                            &dev,
                            &player,
                            MediaAction::SetVolume(to.clamp(0, 100)),
                        );
                        this.players = this.core.media_players(&dev);
                        cx.notify();
                    },
                ))
            };
            let seek = |id: String, label: &'static str, by: i64, cx: &mut Context<Self>| {
                let (dev, player) = (d.id.clone(), p.name.clone());
                pill(SharedString::from(id), label, s, false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.core
                            .media_control(&dev, &player, MediaAction::Seek(by));
                        this.players = this.core.media_players(&dev);
                        cx.notify();
                    },
                ))
            };
            body.push(
                card(SharedString::from(format!("player-{ix}")), "", s)
                    .gap(px(14.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(16.))
                            .child(match art {
                                Some(a) => img(a)
                                    .size(px(104.))
                                    .rounded(px(12.))
                                    .object_fit(ObjectFit::Cover)
                                    .into_any_element(),
                                None => div()
                                    .size(px(104.))
                                    .rounded(px(12.))
                                    .bg(s.hover)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon(Icon::Music, px(36.), s.text_muted))
                                    .into_any_element(),
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(s.text_muted)
                                            .child(p.name.to_uppercase()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(17.))
                                            .font_weight(FontWeight::BOLD)
                                            .truncate()
                                            .child(if p.title.is_empty() {
                                                "Unknown title".to_string()
                                            } else {
                                                p.title.clone()
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .text_color(s.text_muted)
                                            .truncate()
                                            .child(sub),
                                    ),
                            ),
                    )
                    .when(p.length_ms > 0, |c| {
                        c.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .text_size(px(11.))
                                .text_color(s.text_muted)
                                .child(mmss(p.position_ms))
                                .child(
                                    div()
                                        .flex_1()
                                        .h(px(4.))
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
                                .child(mmss(p.length_ms)),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(14.))
                            .when(p.can_seek, |r| {
                                r.child(seek(format!("back-{ix}"), "−15s", -15_000, cx))
                            })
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
                            .child(ctl(format!("next-{ix}"), Icon::Next, MediaAction::Next, cx))
                            .when(p.can_seek, |r| {
                                r.child(seek(format!("fwd-{ix}"), "+15s", 15_000, cx))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_size(px(12.))
                            .text_color(s.text_muted)
                            .child("Volume")
                            .child(set_vol(format!("vol-down-{ix}"), "−", vol - 10, cx))
                            .child(
                                div()
                                    .w(px(36.))
                                    .flex()
                                    .justify_center()
                                    .child(format!("{vol}%")),
                            )
                            .child(set_vol(format!("vol-up-{ix}"), "+", vol + 10, cx)),
                    )
                    .into_any_element(),
            );
        }

        body.push(
            card("card-mac-media", "THIS MAC", s)
                .child(setting_row(
                    &format!("Let {} control this Mac's music and volume", d.name),
                    "Play, pause and skip in Music or Spotify, and change the volume from the phone's Multimedia control.",
                    widgets::toggle("media-ctl", st.phone_controls_media, s).on_click(|_, _, cx| {
                        settings::update(cx, |s| s.phone_controls_media = !s.phone_controls_media)
                    }),
                    s,
                ))
                .into_any_element(),
        );

        pane(
            "media-scroll",
            header("Media", format!("Control what's playing on {}.", d.name), s),
            body,
        )
    }

    fn render_calls(
        &mut self,
        d: &DeviceSnapshot,
        s: &Style,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.calls_seen_at = now_ms();
        let st = cx.global::<settings::Settings>().clone();
        let mut body: Vec<AnyElement> = offline_note(d, s).into_iter().collect();

        if let Some((_, call)) = self.call.clone().filter(|(dev, _)| *dev == d.id) {
            let ringing = call.state == CallState::Ringing;
            let id = d.id.clone();
            let number = call.number.clone();
            body.push(
                card("card-current-call", "", s)
                    .flex_row()
                    .items_center()
                    .gap(px(14.))
                    .border_color(s.success)
                    .child(
                        div()
                            .size(px(44.))
                            .rounded_full()
                            .bg(s.success.opacity(0.15))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(Icon::Call, px(20.), s.success)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .font_weight(FontWeight::BOLD)
                                    .truncate()
                                    .child(call.name.clone()),
                            )
                            .child(muted(
                                if ringing {
                                    "Incoming call…"
                                } else {
                                    "On a call"
                                },
                                s,
                            )),
                    )
                    .when(ringing, |r| {
                        r.child(
                            pill("call-mute", "Mute Ringer", s, false).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.core.mute_ringer(&id);
                                    this.toast("Ringer muted", cx);
                                },
                            )),
                        )
                    })
                    .when(!number.is_empty(), |r| {
                        r.child(pill("call-msg", "Message", s, true).on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.message_number(number.clone(), window, cx)
                            },
                        )))
                    })
                    .into_any_element(),
            );
        }

        let current = self
            .call
            .as_ref()
            .map(|(dev, c)| (dev.clone(), c.number.clone()));
        let entries: Vec<(usize, &CallEntry)> = self
            .call_log
            .iter()
            .filter(|e| e.device_id == d.id)
            .enumerate()
            .collect();
        let mut log = card("card-calls", "RECENT CALLS", s);
        if entries.is_empty() {
            log = log.child(muted(
                if d.sends("kdeconnect.telephony") {
                    "Calls on your phone are listed here while Tandem is running."
                } else {
                    "Your phone doesn't share calls. Turn on Telephony integration in the KDE Connect app."
                },
                s,
            ));
        }
        let h = s.hover;
        for (ix, e) in entries {
            let is_current = current
                .as_ref()
                .is_some_and(|(dev, n)| *dev == e.device_id && *n == e.call.number);
            let (i, color, label) = match e.call.state {
                CallState::Missed => (Icon::PhoneMissed, s.danger, "Missed"),
                CallState::Ringing if is_current => (Icon::PhoneIncoming, s.success, "Ringing…"),
                CallState::Ringing => (Icon::PhoneIncoming, s.text_muted, "Incoming"),
                CallState::Talking if is_current => (Icon::Call, s.success, "On a call"),
                CallState::Talking => (Icon::Call, s.text_muted, "Answered"),
                CallState::Ended => (Icon::Call, s.text_muted, "Ended"),
            };
            let show_number = !e.call.number.is_empty() && e.call.name != e.call.number;
            let number = e.call.number.clone();
            log = log.child(
                div()
                    .id(SharedString::from(format!("call-{ix}")))
                    .px(px(8.))
                    .py(px(7.))
                    .rounded(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .hover(move |r| r.bg(h))
                    .child(icon(i, px(16.), color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if e.call.state == CallState::Missed {
                                        s.danger
                                    } else {
                                        s.text
                                    })
                                    .truncate()
                                    .child(if e.call.name.is_empty() {
                                        "Unknown caller".to_string()
                                    } else {
                                        e.call.name.clone()
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(s.text_muted)
                                    .truncate()
                                    .child(if show_number {
                                        format!("{label} · {}", e.call.number)
                                    } else {
                                        label.to_string()
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(s.text_faint)
                            .child(short_time(e.at)),
                    )
                    .when(!number.is_empty(), |r| {
                        r.child(
                            icon_button(
                                SharedString::from(format!("call-msg-{ix}")),
                                Icon::Messages,
                                s,
                            )
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.message_number(number.clone(), window, cx)
                                },
                            )),
                        )
                    }),
            );
        }
        body.push(log.into_any_element());

        body.push(
            card("card-call-settings", "", s)
                .child(setting_row(
                    "Show call banners",
                    "Notify on this Mac when a call comes in or is missed.",
                    widgets::toggle("call-banners", st.notify_calls, s).on_click(|_, _, cx| {
                        settings::update(cx, |s| s.notify_calls = !s.notify_calls)
                    }),
                    s,
                ))
                .into_any_element(),
        );

        pane(
            "calls-scroll",
            header(
                "Calls",
                format!("Incoming and missed calls on {}.", d.name),
                s,
            ),
            body,
        )
    }

    fn render_remote(
        &mut self,
        d: &DeviceSnapshot,
        s: &Style,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let st = cx.global::<settings::Settings>().clone();
        let needs_access = st.remote_input && !crate::desktop::input_permitted();
        let mut body: Vec<AnyElement> = offline_note(d, s).into_iter().collect();

        body.push(
            card("card-input", "TOUCHPAD & KEYBOARD", s)
                .child(setting_row(
                    &format!("Let {} control the pointer and keyboard", d.name),
                    "Use Remote input in the KDE Connect app to move the pointer, click, scroll and type on this Mac.",
                    widgets::toggle("remote-input", st.remote_input, s).on_click(|_, _, cx| {
                        settings::update(cx, |s| s.remote_input = !s.remote_input)
                    }),
                    s,
                ))
                .when(needs_access, |c| {
                    c.child(
                        div()
                            .p(px(10.))
                            .rounded(px(10.))
                            .bg(s.danger.opacity(0.1))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(12.))
                                    .text_color(s.danger)
                                    .child("macOS needs to allow Tandem in Privacy & Security → Accessibility."),
                            )
                            .child(pill("grant-ax", "Grant Access…", s, false).on_click(
                                |_, _, cx| {
                                    crate::desktop::request_input_permission();
                                    cx.refresh_windows();
                                },
                            )),
                    )
                })
                .into_any_element(),
        );

        body.push(
            card("card-remote-media", "MUSIC & VOLUME", s)
                .child(setting_row(
                    &format!("Let {} control music and volume", d.name),
                    "Music or Spotify, and the output volume.",
                    widgets::toggle("remote-media", st.phone_controls_media, s).on_click(
                        |_, _, cx| {
                            settings::update(cx, |s| {
                                s.phone_controls_media = !s.phone_controls_media
                            })
                        },
                    ),
                    s,
                ))
                .into_any_element(),
        );

        let mut cmds = card("card-commands", "COMMANDS", s).child(muted(
            format!(
                "{} can run these from Run command in the KDE Connect app. They run in a shell as you.",
                d.name
            ),
            s,
        ));
        let h = s.hover;
        for (key, c) in self.core.commands() {
            let k = key.clone();
            cmds = cmds.child(
                div()
                    .id(SharedString::from(format!("cmd-{key}")))
                    .px(px(8.))
                    .py(px(7.))
                    .rounded(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .hover(move |r| r.bg(h))
                    .child(icon(Icon::Terminal, px(16.), s.text_muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(c.name),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_family("Menlo")
                                    .text_color(s.text_muted)
                                    .truncate()
                                    .child(c.command),
                            ),
                    )
                    .child(
                        icon_button(SharedString::from(format!("rm-{key}")), Icon::Close, s)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Err(e) = this.core.remove_command(&k) {
                                    this.toast(format!("Couldn't remove: {e}"), cx);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        cmds = cmds.child(
            div()
                .pt(px(4.))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .w(px(150.))
                        .flex_none()
                        .child(input_field(&self.cmd_name, s)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(input_field(&self.cmd_line, s)),
                )
                .child(
                    pill("add-cmd", "Add", s, true)
                        .on_click(cx.listener(|this, _, window, cx| this.add_command(window, cx))),
                ),
        );
        body.push(cmds.into_any_element());

        pane(
            "remote-scroll",
            header("Remote", format!("What {} can do on this Mac.", d.name), s),
            body,
        )
    }

    pub(super) fn add_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.cmd_name.read(cx).value().trim().to_string();
        let line = self.cmd_line.read(cx).value().trim().to_string();
        if name.is_empty() || line.is_empty() {
            self.toast("Give the command a name and a shell command", cx);
            return;
        }
        match self.core.add_command(&name, &line) {
            Ok(_) => {
                self.cmd_name
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.cmd_line
                    .update(cx, |s, cx| s.set_value("", window, cx));
            }
            Err(e) => self.toast(format!("Couldn't add: {e}"), cx),
        }
        cx.notify();
    }
}

fn transfer_row(t: &Transfer, s: &Style) -> Stateful<Div> {
    let frac = if t.total == 0 {
        1.0
    } else {
        (t.done as f32 / t.total as f32).clamp(0.0, 1.0)
    };
    let status = match &t.state {
        TransferState::Running => format!("{} of {}", human_size(t.done), human_size(t.total)),
        TransferState::Finished if t.incoming => format!("Received · {}", human_size(t.total)),
        TransferState::Finished => format!("Sent · {}", human_size(t.total)),
        TransferState::Failed(e) => e.clone(),
    };
    let failed = matches!(t.state, TransferState::Failed(_));
    let path = t
        .path
        .clone()
        .filter(|_| t.incoming && t.state == TransferState::Finished);
    let h = s.hover;
    div()
        .id(SharedString::from(format!("transfer-{}", t.id)))
        .px(px(8.))
        .py(px(6.))
        .rounded(px(10.))
        .flex()
        .items_center()
        .gap(px(12.))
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
            px(17.),
            if failed { s.danger } else { s.text_muted },
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .child(div().text_size(px(13.)).truncate().child(t.name.clone()))
                .when(t.state == TransferState::Running, |c| {
                    c.child(
                        div()
                            .h(px(4.))
                            .w_full()
                            .rounded_full()
                            .bg(s.hairline)
                            .child(div().h_full().w(relative(frac)).rounded_full().bg(s.accent)),
                    )
                })
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(if failed { s.danger } else { s.text_muted })
                        .truncate()
                        .child(status),
                ),
        )
}
