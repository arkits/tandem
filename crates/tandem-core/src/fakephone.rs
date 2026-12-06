//! A simulated Android phone, answering requests the way KDE Connect for Android does.
//! Used by integration tests and `tandem-cli fake-phone` for UI work without hardware.

use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::core::{Config, Core, PacketHook};
use crate::packet::{now_ms, Packet};

#[derive(Clone)]
struct Msg {
    uid: i64,
    thread: i64,
    date: i64,
    body: String,
    address: String,
    sent: bool,
    read: bool,
}

impl Msg {
    fn json(&self) -> Value {
        json!({
            "_id": self.uid,
            "thread_id": self.thread,
            "date": self.date,
            "body": self.body,
            "addresses": [{ "address": self.address }],
            "type": if self.sent { 2 } else { 1 },
            "read": if self.read { 1 } else { 0 },
            "event": 1,
            "sub_id": 1,
        })
    }
}

pub struct FakePhone {
    msgs: Mutex<Vec<Msg>>,
    /// Every packet the phone received from the computer, oldest first.
    received: Mutex<Vec<Packet>>,
    playing: Mutex<bool>,
}

const CONTACTS: &[(&str, &str, &str)] = &[
    ("1", "Maya Patel", "+1 415-555-0101"),
    ("2", "Leo Martins", "+1 415-555-0102"),
    ("3", "Mom", "+1 415-555-0103"),
    ("4", "Sam Okafor", "+1 415-555-0104"),
];

impl FakePhone {
    pub fn new() -> Arc<Self> {
        let now = now_ms();
        let min = 60_000;
        let mut msgs = Vec::new();
        let mut uid = 100;
        let mut push = |thread: i64, ago_min: i64, addr: &str, body: &str, sent: bool| {
            uid += 1;
            msgs.push(Msg {
                uid,
                thread,
                date: now - ago_min * min,
                body: body.into(),
                address: addr.into(),
                sent,
                read: sent || ago_min > 30,
            });
        };
        let maya = CONTACTS[0].2;
        push(
            1,
            300,
            maya,
            "Are we still on for climbing tomorrow?",
            false,
        );
        push(1, 295, maya, "Yes! 7pm at the usual place", true);
        push(
            1,
            290,
            maya,
            "Perfect. I'll bring the extra chalk bag",
            false,
        );
        push(1, 12, maya, "Running 10 min late, sorry!", false);
        let leo = CONTACTS[1].2;
        push(
            2,
            2000,
            leo,
            "Did you see the new Rust release notes?",
            false,
        );
        push(
            2,
            1990,
            leo,
            "Yeah, async closures finally feel natural",
            true,
        );
        push(2, 60, leo, "Lunch Friday?", false);
        let mom = CONTACTS[2].2;
        push(3, 5000, mom, "Call me when you land", false);
        push(3, 4990, mom, "Landed safe ❤️", true);
        push(
            3,
            45,
            mom,
            "Don't forget Grandma's birthday on Sunday",
            false,
        );
        push(4, 9000, "72975", "Your verification code is 482913", false);
        for i in 0..60 {
            push(
                5,
                20000 - i * 60,
                CONTACTS[3].2,
                &format!("Message {i} in a long thread"),
                i % 3 == 0,
            );
        }
        Arc::new(FakePhone {
            msgs: Mutex::new(msgs),
            received: Mutex::new(Vec::new()),
            playing: Mutex::new(true),
        })
    }

    pub fn config(self: &Arc<Self>, name: &str) -> anyhow::Result<Config> {
        let me = self.clone();
        let hook: PacketHook = Arc::new(move |core, dev, p| me.handle(core, dev, p));
        Ok(Config {
            identity: Some(crate::identity::Identity::ephemeral(name, "phone")?),
            auto_sync: false,
            incoming_capabilities: [
                "kdeconnect.ping",
                "kdeconnect.battery.request",
                "kdeconnect.sms.request",
                "kdeconnect.sms.request_conversations",
                "kdeconnect.sms.request_conversation",
                "kdeconnect.contacts.request_all_uids_timestamps",
                "kdeconnect.contacts.request_vcards_by_uid",
                "kdeconnect.notification.request",
                "kdeconnect.notification.reply",
                "kdeconnect.notification.action",
                "kdeconnect.findmyphone.request",
                "kdeconnect.battery",
                "kdeconnect.clipboard",
                "kdeconnect.clipboard.connect",
                "kdeconnect.share.request",
                "kdeconnect.share.request.update",
                "kdeconnect.telephony.request_mute",
                "kdeconnect.mpris",
                "kdeconnect.mpris.request",
                "kdeconnect.systemvolume",
                "kdeconnect.mousepad.echo",
                "kdeconnect.mousepad.keyboardstate",
                "kdeconnect.runcommand",
                "kdeconnect.sftp.request",
            ]
            .map(String::from)
            .to_vec(),
            outgoing_capabilities: [
                "kdeconnect.ping",
                "kdeconnect.battery",
                "kdeconnect.connectivity_report",
                "kdeconnect.sms.messages",
                "kdeconnect.contacts.response_uids_timestamps",
                "kdeconnect.contacts.response_vcards",
                "kdeconnect.notification",
                "kdeconnect.clipboard",
                "kdeconnect.clipboard.connect",
                "kdeconnect.share.request",
                "kdeconnect.telephony",
                "kdeconnect.findmyphone.request",
                "kdeconnect.mpris",
                "kdeconnect.mpris.request",
                "kdeconnect.systemvolume.request",
                "kdeconnect.mousepad.request",
                "kdeconnect.runcommand.request",
                "kdeconnect.sftp",
            ]
            .map(String::from)
            .to_vec(),
            hook: Some(hook),
            // Files sent to the fake phone stay out of the real Downloads folder.
            downloads_dir: Some(std::env::temp_dir().join("tandem-fake-phone")),
            ..Config::default()
        })
    }

    fn messages_packet(msgs: &[Msg]) -> Packet {
        Packet::new(
            "kdeconnect.sms.messages",
            json!({ "version": 2, "messages": msgs.iter().map(Msg::json).collect::<Vec<_>>() }),
        )
    }

    /// Simulate a new incoming SMS on thread 1.
    pub fn receive_sms(&self, core: &Core, device_id: &str, body: &str) {
        let m = {
            let mut msgs = self.msgs.lock();
            let uid = msgs.iter().map(|m| m.uid).max().unwrap_or(0) + 1;
            let m = Msg {
                uid,
                thread: 1,
                date: now_ms(),
                body: body.into(),
                address: CONTACTS[0].2.into(),
                sent: false,
                read: false,
            };
            msgs.push(m.clone());
            m
        };
        core.send_packet(device_id, Self::messages_packet(&[m]));
    }

    pub fn post_notification(
        &self,
        core: &Core,
        device_id: &str,
        id: &str,
        title: &str,
        text: &str,
    ) {
        self.post_app_notification(core, device_id, id, "Messages", title, text, true);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn post_app_notification(
        &self,
        core: &Core,
        device_id: &str,
        id: &str,
        app: &str,
        title: &str,
        text: &str,
        replyable: bool,
    ) {
        let mut body = json!({
            "id": id, "appName": app, "title": title, "text": text,
            "ticker": format!("{title}: {text}"), "isClearable": true,
            "time": now_ms().to_string(), "silent": false,
            "actions": if replyable { vec!["Mark as read"] } else { vec![] },
        });
        if replyable {
            body["requestReplyId"] = json!(format!("reply-{id}"));
        }
        let p = Packet::new("kdeconnect.notification", body);
        // A tiny PNG as the icon payload.
        let icon = TINY_PNG.to_vec();
        if let Err(e) = core.send_with_payload(device_id, p, icon) {
            tracing::warn!("fake phone notification: {e}");
        }
    }

    /// Packets of a type the phone has received, oldest first.
    pub fn received(&self, kind: &str) -> Vec<Packet> {
        self.received
            .lock()
            .iter()
            .filter(|p| p.kind == kind)
            .cloned()
            .collect()
    }

    /// Simulate a call: `event` is "ringing", "talking" or "missedCall";
    /// `cancel` ends it.
    pub fn call(&self, core: &Core, device_id: &str, event: &str, cancel: bool) {
        let mut body =
            json!({ "event": event, "phoneNumber": CONTACTS[2].2, "contactName": CONTACTS[2].1 });
        if cancel {
            body["isCancel"] = json!(true);
        }
        core.send_packet(device_id, Packet::new("kdeconnect.telephony", body));
    }

    fn now_playing(&self) -> Packet {
        Packet::new(
            "kdeconnect.mpris",
            json!({
                "player": "Spotify",
                "title": "Weightless",
                "artist": "Marconi Union",
                "album": "Weightless",
                "isPlaying": *self.playing.lock(),
                "pos": 61_000,
                "length": 480_000,
                "volume": 70,
                "canPlay": true, "canPause": true, "canGoNext": true, "canGoPrevious": true, "canSeek": true,
            }),
        )
    }

    fn handle(&self, core: &Core, dev: &str, p: &Packet) -> bool {
        self.received.lock().push(p.clone());
        match p.kind.as_str() {
            "kdeconnect.mpris.request" => {
                if p.bool("requestPlayerList") == Some(true) {
                    core.send_packet(
                        dev,
                        Packet::new(
                            "kdeconnect.mpris",
                            json!({ "playerList": ["Spotify"], "supportAlbumArtPayload": true }),
                        ),
                    );
                }
                if p.string("player").as_deref() == Some("Spotify") {
                    match p.string("action").as_deref() {
                        Some("PlayPause") => {
                            let mut playing = self.playing.lock();
                            *playing = !*playing;
                        }
                        Some("Play") => *self.playing.lock() = true,
                        Some("Pause") => *self.playing.lock() = false,
                        _ => {}
                    }
                    core.send_packet(dev, self.now_playing());
                }
                true
            }
            "kdeconnect.sftp.request" => {
                core.send_packet(
                    dev,
                    Packet::new(
                        "kdeconnect.sftp",
                        json!({
                            "ip": "127.0.0.1", "port": 1739, "user": "kdeconnect", "password": "hunter2",
                            "path": "/storage/emulated/0",
                            "multiPaths": ["/storage/emulated/0", "/storage/emulated/0/DCIM/Camera"],
                            "pathNames": ["All files", "Camera pictures"],
                        }),
                    ),
                );
                true
            }
            "kdeconnect.sms.request_attachment" => {
                let uid = p.string("unique_identifier").unwrap_or_default();
                let pk = Packet::new("kdeconnect.sms.attachment_file", json!({ "filename": uid }));
                if let Err(e) = core.send_with_payload(dev, pk, TINY_PNG.to_vec()) {
                    tracing::warn!("fake phone attachment: {e}");
                }
                true
            }
            "kdeconnect.telephony.request_mute"
            | "kdeconnect.systemvolume"
            | "kdeconnect.mousepad.echo"
            | "kdeconnect.mousepad.keyboardstate"
            | "kdeconnect.runcommand" => true,
            "kdeconnect.sms.request_conversations" => {
                let msgs = self.msgs.lock().clone();
                let mut threads: Vec<i64> = msgs.iter().map(|m| m.thread).collect();
                threads.sort();
                threads.dedup();
                for t in threads {
                    if let Some(latest) =
                        msgs.iter().filter(|m| m.thread == t).max_by_key(|m| m.date)
                    {
                        core.send_packet(dev, Self::messages_packet(std::slice::from_ref(latest)));
                    }
                }
                true
            }
            "kdeconnect.sms.request_conversation" => {
                let thread = p.int("threadID").unwrap_or(-1);
                let n = p.int("numberToRequest").unwrap_or(i64::MAX) as usize;
                let before = p
                    .int("rangeStartTimestamp")
                    .filter(|b| *b >= 0)
                    .unwrap_or(i64::MAX);
                let mut msgs: Vec<Msg> = self
                    .msgs
                    .lock()
                    .iter()
                    .filter(|m| m.thread == thread && m.date < before)
                    .cloned()
                    .collect();
                msgs.sort_by_key(|m| std::cmp::Reverse(m.date));
                msgs.truncate(n);
                core.send_packet(dev, Self::messages_packet(&msgs));
                true
            }
            "kdeconnect.sms.request" => {
                let body = p.string("messageBody").unwrap_or_default();
                let addr = p
                    .body
                    .get("addresses")
                    .and_then(|a| a.get(0))
                    .and_then(|a| a.get("address"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let m = {
                    let mut msgs = self.msgs.lock();
                    let uid = msgs.iter().map(|m| m.uid).max().unwrap_or(0) + 1;
                    let key = crate::contacts::phone_key(&addr);
                    let thread = msgs
                        .iter()
                        .find(|m| crate::contacts::phone_key(&m.address) == key)
                        .map(|m| m.thread)
                        .unwrap_or(uid);
                    let m = Msg {
                        uid,
                        thread,
                        date: now_ms(),
                        body,
                        address: addr,
                        sent: true,
                        read: true,
                    };
                    msgs.push(m.clone());
                    m
                };
                core.send_packet(dev, Self::messages_packet(&[m]));
                true
            }
            "kdeconnect.contacts.request_all_uids_timestamps" => {
                let mut body = json!({ "uids": CONTACTS.iter().map(|c| c.0).collect::<Vec<_>>() });
                for c in CONTACTS {
                    body[c.0] = json!(1_700_000_000_000i64);
                }
                core.send_packet(
                    dev,
                    Packet::new("kdeconnect.contacts.response_uids_timestamps", body),
                );
                true
            }
            "kdeconnect.contacts.request_vcards_by_uid" => {
                let uids = p.string_list("uids");
                let mut body = json!({ "uids": uids });
                for c in CONTACTS.iter().filter(|c| uids.iter().any(|u| u == c.0)) {
                    body[c.0] = json!(format!(
                        "BEGIN:VCARD\nVERSION:2.1\nFN:{}\nTEL;CELL:{}\nX-KDECONNECT-ID-DEV-xyz:{}\nEND:VCARD",
                        c.1, c.2, c.0
                    ));
                }
                core.send_packet(
                    dev,
                    Packet::new("kdeconnect.contacts.response_vcards", body),
                );
                true
            }
            "kdeconnect.battery.request" => {
                core.send_packet(
                    dev,
                    Packet::new(
                        "kdeconnect.battery",
                        json!({ "currentCharge": 76, "isCharging": true, "thresholdEvent": 0 }),
                    ),
                );
                core.send_packet(
                    dev,
                    Packet::new(
                        "kdeconnect.connectivity_report",
                        json!({ "signalStrengths": { "1": { "networkType": "5G", "signalStrength": 3 } } }),
                    ),
                );
                true
            }
            "kdeconnect.notification.request" => {
                if p.bool("request") == Some(true) {
                    self.post_notification(core, dev, "n0", "Maya Patel", "Are you close?");
                    self.post_notification(
                        core,
                        dev,
                        "n1",
                        "Maya Patel",
                        "Running 10 min late, sorry!",
                    );
                    self.post_notification(core, dev, "n3", "Leo Martins", "Lunch Friday?");
                    self.post_app_notification(
                        core,
                        dev,
                        "n2",
                        "Calendar",
                        "Standup",
                        "Starts in 15 minutes · Room 4",
                        false,
                    );
                    self.post_app_notification(
                        core,
                        dev,
                        "n4",
                        "Photos",
                        "New photos added",
                        "Weekend getaway",
                        false,
                    );
                }
                true
            }
            _ => false,
        }
    }
}

/// A small app-icon-like PNG used for fake notification icons.
pub const TINY_PNG: &[u8] = include_bytes!("fake_icon.png");
