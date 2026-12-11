//! Optional Google Messages link, for RCS.
//!
//! KDE Connect only sees the phone's SMS/MMS database, so RCS chats are
//! invisible to it. Google Messages for web can see everything (SMS, MMS and
//! RCS), relayed through Google's servers from the phone. The protocol is
//! implemented by libgm from mautrix-gmessages (Go, AGPL), which we run as a
//! separate helper, `tandem-gm`, speaking JSON lines over stdio
//! (see `sidecar/tandem-gm`).
//!
//! When linked, Google Messages becomes the message source for the phone it is
//! bound to: conversations, threads and sending go through it, while KDE
//! Connect still provides contacts, notifications, battery and so on.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::Core;
use crate::contacts::phone_key;
use crate::model::*;
use crate::sms::MessageStore;

/// Device key for Google Messages rows in the message cache.
pub const GM_DB_KEY: &str = "gmessages";
/// Incoming messages within this long after connecting are catch-up, not new.
const SETTLE_SECS: u64 = 8;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct GmParticipant {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    number: String,
    #[serde(default)]
    is_me: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct GmConv {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    is_group: bool,
    #[serde(default)]
    rcs: bool,
    #[serde(default)]
    unread: bool,
    #[serde(default)]
    last_ts: i64,
    #[serde(default)]
    latest_text: String,
    #[serde(default)]
    latest_from_me: bool,
    #[serde(default)]
    participants: Vec<GmParticipant>,
}

impl GmConv {
    fn others(&self) -> impl Iterator<Item = &GmParticipant> {
        self.participants.iter().filter(|p| !p.is_me)
    }

    fn numbers(&self) -> Vec<String> {
        self.others()
            .map(|p| p.number.clone())
            .filter(|n| !n.is_empty())
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GmCursor {
    id: String,
    ts: i64,
}

#[derive(Debug, Deserialize)]
struct GmMedia {
    #[serde(default)]
    mime: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    thumbnail: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GmMessage {
    id: String,
    conv: String,
    #[serde(default)]
    ts: i64,
    #[serde(default)]
    from_me: bool,
    #[serde(default)]
    sender: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    failed: bool,
    /// Google Messages' MessageStatusType.
    #[serde(default)]
    status: i32,
    #[serde(default)]
    media: Vec<GmMedia>,
}

impl GmMessage {
    /// System notices such as "Texting with … (SMS/MMS)" or "… joined". Google
    /// Messages reports them as sent by the user, so keeping them would make
    /// every thread look replied to (and show bubbles the user never sent).
    fn is_tombstone(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Persisted {
    bound: Option<String>,
    convs: Vec<GmConv>,
}

pub(super) struct Gm {
    tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    status: GmStatus,
    convs: HashMap<i64, GmConv>,
    store: MessageStore,
    /// Where to continue paging older messages; `None` once exhausted.
    cursors: HashMap<i64, Option<GmCursor>>,
    /// The KDE Connect device whose messages Google Messages replaces.
    bound: Option<String>,
    connected_at: Option<Instant>,
    listed: bool,
    file: Option<PathBuf>,
}

impl Default for Gm {
    fn default() -> Self {
        Gm {
            tx: None,
            status: GmStatus {
                state: GmState::Unavailable,
                detail: String::new(),
                qr: None,
                emoji: None,
            },
            convs: HashMap::new(),
            store: MessageStore::default(),
            cursors: HashMap::new(),
            bound: None,
            connected_at: None,
            listed: false,
            file: None,
        }
    }
}

/// Google conversation ids are decimal strings; keep them as thread ids when possible.
pub(super) fn thread_of(id: &str) -> i64 {
    id.parse::<i64>().unwrap_or_else(|_| hash_id(id))
}

fn hash_id(id: &str) -> i64 {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(id.as_bytes());
    // Negative, so it can't collide with real (positive) ids.
    -(i64::from_be_bytes(h[..8].try_into().unwrap()) & i64::MAX).max(1)
}

fn to_sms(m: &GmMessage, conv: Option<&GmConv>) -> SmsMessage {
    use base64::Engine;
    let addresses = if m.from_me {
        conv.map(GmConv::numbers).unwrap_or_default()
    } else if !m.sender.is_empty() {
        vec![m.sender.clone()]
    } else {
        vec![]
    };
    let attachments = m
        .media
        .iter()
        .enumerate()
        .map(|(i, a)| Attachment {
            part_id: i as i64,
            mime_type: a.mime.clone(),
            unique_identifier: a.name.clone(),
            thumbnail: a
                .thumbnail
                .as_deref()
                .and_then(|t| base64::engine::general_purpose::STANDARD.decode(t).ok())
                .map(std::sync::Arc::new),
        })
        .collect();
    let group = conv.is_some_and(|c| c.is_group || c.others().count() > 1);
    SmsMessage {
        uid: m.id.parse().unwrap_or_else(|_| hash_id(&m.id)),
        thread_id: thread_of(&m.conv),
        date: m.ts,
        body: m.text.clone(),
        addresses,
        kind: match (m.from_me, m.failed) {
            (true, true) => SMS_TYPE_FAILED,
            (true, false) => SMS_TYPE_SENT,
            _ => SMS_TYPE_INBOX,
        },
        read: true,
        event: if group {
            SMS_EVENT_TEXT | SMS_EVENT_MULTI_TARGET
        } else {
            SMS_EVENT_TEXT
        },
        sub_id: -1,
        attachments,
    }
}

fn parse_state(s: &str) -> GmState {
    match s {
        "logged_out" => GmState::LoggedOut,
        "pairing" => GmState::Pairing,
        "connecting" => GmState::Connecting,
        "connected" => GmState::Connected,
        "reconnecting" => GmState::Reconnecting,
        "phone_offline" => GmState::PhoneOffline,
        _ => GmState::Error,
    }
}

impl Core {
    fn gm_binary(&self) -> Option<PathBuf> {
        let candidates = [
            self.inner.config.gm_binary.clone(),
            std::env::var_os("TANDEM_GM_BIN").map(PathBuf::from),
            std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(|p| p.join("tandem-gm"))),
            // `cargo run` has no bundle to copy the helper into; use the one
            // `make sidecar` builds in the source tree.
            cfg!(debug_assertions).then(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../sidecar/tandem-gm/tandem-gm")
            }),
        ];
        candidates.into_iter().flatten().find(|p| p.is_file())
    }

    /// Load the cache and start the helper. Called from `Core::start`.
    pub(super) fn start_gm(&self) {
        let Some(dir) = self.inner.config.data_dir.clone() else {
            return;
        };
        let file = dir.join("gmessages.json");
        let persisted: Persisted = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let cached = self
            .inner
            .db
            .as_ref()
            .and_then(|db| db.load_messages(GM_DB_KEY).ok())
            .unwrap_or_default();
        {
            let mut gm = self.inner.gm.lock();
            gm.file = Some(file);
            gm.bound = persisted.bound;
            gm.convs = persisted
                .convs
                .into_iter()
                .map(|c| (thread_of(&c.id), c))
                .collect();
            gm.store.insert(cached);
        }
        let Some(bin) = self.gm_binary() else {
            tracing::info!("tandem-gm not found; RCS via Google Messages unavailable");
            return;
        };
        let mut cmd = tokio::process::Command::new(&bin);
        cmd.arg("-session").arg(dir.join("gmessages-session.json"));
        if self.inner.config.gm_fake {
            cmd.arg("-fake");
        }
        if tracing::enabled!(tracing::Level::DEBUG) {
            cmd.arg("-v");
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.log(format!("starting {}: {e}", bin.display()));
                return;
            }
        };
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return;
        };
        // The helper's own log goes into Tandem's.
        if let Some(stderr) = child.stderr.take() {
            self.inner.rt.spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::info!(target: "tandem_gm", "{line}");
                }
            });
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        {
            let mut gm = self.inner.gm.lock();
            gm.tx = Some(tx);
            gm.status.state = GmState::LoggedOut;
        }
        self.inner.rt.spawn(async move {
            while let Some(line) = rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                {
                    break;
                }
                let _ = stdin.flush().await;
            }
        });
        let core = self.clone();
        self.inner.rt.spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                match serde_json::from_str::<Value>(&line) {
                    Ok(v) => core.gm_event(v),
                    Err(e) => tracing::debug!("tandem-gm: bad line {e}: {line}"),
                }
            }
            let _ = child.wait().await;
            let mut gm = core.inner.gm.lock();
            gm.tx = None;
            gm.status = GmStatus {
                state: GmState::Unavailable,
                detail: "The Google Messages helper stopped.".into(),
                qr: None,
                emoji: None,
            };
            let s = gm.status.clone();
            drop(gm);
            core.emit(Event::GmChanged(s));
        });
    }

    fn gm_send(&self, cmd: Value) -> bool {
        let tx = self.inner.gm.lock().tx.clone();
        tx.is_some_and(|tx| tx.send(cmd.to_string()).is_ok())
    }

    fn gm_persist(&self) {
        let gm = self.inner.gm.lock();
        let Some(file) = gm.file.clone() else { return };
        let p = Persisted {
            bound: gm.bound.clone(),
            convs: gm.convs.values().cloned().collect(),
        };
        drop(gm);
        if let Ok(bytes) = serde_json::to_vec(&p) {
            let tmp = file.with_extension("json.tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(tmp, file);
            }
        }
    }

    /// The device Google Messages stands in for: the bound one if we still know
    /// it, otherwise the first paired phone.
    fn gm_target(&self) -> Option<String> {
        let (bound, active) = {
            let gm = self.inner.gm.lock();
            (gm.bound.clone(), gm.status.linked() || !gm.convs.is_empty())
        };
        if !active {
            return None;
        }
        let st = self.inner.state.lock();
        if let Some(b) = bound.filter(|b| st.devices.contains_key(b)) {
            return Some(b);
        }
        let mut paired: Vec<_> = st
            .devices
            .values()
            .filter(|d| d.pair_state == PairState::Paired)
            .collect();
        paired.sort_by_key(|d| (d.device_type != "phone", d.link.is_none(), d.id.clone()));
        paired.first().map(|d| d.id.clone())
    }

    /// Whether Google Messages is the message source for this device.
    pub fn gm_applies(&self, device_id: &str) -> bool {
        self.gm_target().as_deref() == Some(device_id)
    }

    pub fn gm_status(&self) -> GmStatus {
        self.inner.gm.lock().status.clone()
    }

    /// Start QR pairing; the QR arrives as `Event::GmChanged` with `qr` set.
    /// Binds Google Messages to `device_id` (the phone it belongs to).
    pub fn gm_link(&self, device_id: Option<&str>) -> bool {
        if let Some(d) = device_id {
            self.inner.gm.lock().bound = Some(d.to_string());
            self.gm_persist();
        }
        self.gm_send(json!({ "cmd": "login" }))
    }

    /// Pair through a Google account instead of a QR code, using cookies from
    /// a messages.google.com sign-in. The phone then asks to confirm an emoji,
    /// which arrives as `Event::GmChanged` with `emoji` set.
    pub fn gm_link_google(
        &self,
        device_id: Option<&str>,
        cookies: HashMap<String, String>,
    ) -> bool {
        if let Some(d) = device_id {
            self.inner.gm.lock().bound = Some(d.to_string());
            self.gm_persist();
        }
        self.gm_send(json!({ "cmd": "login_google", "cookies": cookies }))
    }

    pub fn gm_cancel_link(&self) -> bool {
        self.gm_send(json!({ "cmd": "cancel_login" }))
    }

    /// Unpair from Google Messages and drop its cached messages.
    pub fn gm_unlink(&self) -> bool {
        let sent = self.gm_send(json!({ "cmd": "logout" }));
        self.gm_clear();
        sent
    }

    fn gm_clear(&self) {
        let target = self.gm_target();
        {
            let mut gm = self.inner.gm.lock();
            gm.convs.clear();
            gm.store.clear();
            gm.cursors.clear();
            gm.listed = false;
        }
        if let Some(db) = &self.inner.db {
            let _ = db.forget_device(GM_DB_KEY);
        }
        self.gm_persist();
        if let Some(t) = target {
            self.emit(Event::SmsChanged {
                device_id: t,
                thread_ids: vec![],
            });
        }
    }

    fn gm_event(&self, v: Value) {
        let ev = v.get("ev").and_then(Value::as_str).unwrap_or_default();
        match ev {
            "status" => {
                let state = parse_state(v.get("state").and_then(Value::as_str).unwrap_or_default());
                let detail = v
                    .get("detail")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let (was_linked, status, fresh_connect) = {
                    let mut gm = self.inner.gm.lock();
                    // Cached chats with no session (unlinked while Tandem wasn't running) are stale too.
                    let was = gm.status.linked() || !gm.convs.is_empty();
                    let fresh = state == GmState::Connected && gm.connected_at.is_none();
                    if fresh {
                        gm.connected_at = Some(Instant::now());
                    }
                    if state == GmState::LoggedOut {
                        gm.connected_at = None;
                    }
                    let (qr, emoji) = if state == GmState::Pairing {
                        (gm.status.qr.clone(), gm.status.emoji.clone())
                    } else {
                        (None, None)
                    };
                    gm.status = GmStatus {
                        state,
                        detail,
                        qr,
                        emoji,
                    };
                    (was, gm.status.clone(), fresh)
                };
                if state == GmState::LoggedOut && was_linked {
                    self.gm_clear();
                }
                if fresh_connect {
                    self.gm_send(json!({ "cmd": "conversations", "count": 150 }));
                }
                self.emit(Event::GmChanged(status));
            }
            "qr" => {
                let url = v.get("url").and_then(Value::as_str).map(String::from);
                let status = {
                    let mut gm = self.inner.gm.lock();
                    gm.status.state = GmState::Pairing;
                    gm.status.qr = url;
                    gm.status.clone()
                };
                self.emit(Event::GmChanged(status));
            }
            "emoji" => {
                let emoji = v.get("emoji").and_then(Value::as_str).map(String::from);
                let status = {
                    let mut gm = self.inner.gm.lock();
                    gm.status.state = GmState::Pairing;
                    gm.status.qr = None;
                    gm.status.emoji = emoji;
                    gm.status.clone()
                };
                self.emit(Event::GmChanged(status));
            }
            "conversation" => {
                let Some(c) = v
                    .get("conversation")
                    .and_then(|c| serde_json::from_value::<GmConv>(c.clone()).ok())
                else {
                    return;
                };
                let t = thread_of(&c.id);
                let listed = {
                    let mut gm = self.inner.gm.lock();
                    gm.convs.insert(t, c);
                    gm.listed
                };
                if listed {
                    self.gm_persist();
                }
                if let Some(dev) = self.gm_target() {
                    self.emit(Event::SmsChanged {
                        device_id: dev,
                        thread_ids: vec![t],
                    });
                }
            }
            "conversations_done" => {
                self.inner.gm.lock().listed = true;
                self.gm_persist();
                if let Some(dev) = self.gm_target() {
                    self.emit(Event::SmsChanged {
                        device_id: dev,
                        thread_ids: vec![],
                    });
                }
            }
            "message" => {
                let Some(m) = v
                    .get("message")
                    .and_then(|m| serde_json::from_value::<GmMessage>(m.clone()).ok())
                else {
                    return;
                };
                let old = v.get("old").and_then(Value::as_bool).unwrap_or(false);
                self.gm_store(std::slice::from_ref(&m), None);
                let settled = self
                    .inner
                    .gm
                    .lock()
                    .connected_at
                    .is_some_and(|t| t.elapsed().as_secs() >= SETTLE_SECS);
                if !old && !m.from_me && settled {
                    let t = thread_of(&m.conv);
                    let sms = {
                        let gm = self.inner.gm.lock();
                        gm.store
                            .thread(t)
                            .into_iter()
                            .find(|x| x.uid == m.id.parse().unwrap_or_else(|_| hash_id(&m.id)))
                    };
                    if let (Some(dev), Some(message)) = (self.gm_target(), sms) {
                        self.emit(Event::SmsReceived {
                            device_id: dev,
                            message,
                        });
                    }
                }
            }
            "messages" => {
                let conv = v
                    .get("conv")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let msgs: Vec<GmMessage> = v
                    .get("messages")
                    .and_then(|m| serde_json::from_value(m.clone()).ok())
                    .unwrap_or_default();
                let cursor: Option<GmCursor> = v
                    .get("cursor")
                    .and_then(|c| serde_json::from_value(c.clone()).ok());
                self.gm_store(&msgs, Some((thread_of(&conv), cursor)));
            }
            "error" => {
                let err = v
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_string();
                let cmd = v.get("cmd").and_then(Value::as_str).unwrap_or_default();
                self.log(format!("google messages: {cmd}: {err}"));
                if matches!(cmd, "send" | "send_new") {
                    if let Some(dev) = self.gm_target() {
                        self.emit(Event::SendFailed {
                            device_id: dev,
                            reason: err,
                        });
                    }
                } else if cmd.is_empty() && self.gm_status().state == GmState::LoggedOut {
                    let status = {
                        let mut gm = self.inner.gm.lock();
                        gm.status.detail = err;
                        gm.status.clone()
                    };
                    self.emit(Event::GmChanged(status));
                }
            }
            _ => {}
        }
    }

    fn gm_store(&self, msgs: &[GmMessage], page: Option<(i64, Option<GmCursor>)>) {
        let (sms, changed) = {
            let mut gm = self.inner.gm.lock();
            let sms: Vec<SmsMessage> = msgs
                .iter()
                .filter(|m| !m.is_tombstone())
                .map(|m| to_sms(m, gm.convs.get(&thread_of(&m.conv))))
                .collect();
            // Keep the conversation preview in step with what we've seen.
            for m in &sms {
                if let Some(c) = gm.convs.get_mut(&m.thread_id) {
                    if m.date >= c.last_ts {
                        c.last_ts = m.date;
                        c.latest_text = if m.body.is_empty() && !m.attachments.is_empty() {
                            "Attachment".into()
                        } else {
                            m.body.clone()
                        };
                        c.latest_from_me = m.is_outgoing();
                    }
                }
            }
            let mut changed = gm.store.upsert(sms.clone());
            if let Some((t, cursor)) = page {
                gm.cursors.insert(t, cursor);
                if !changed.contains(&t) {
                    changed.push(t);
                }
            }
            (sms, changed)
        };
        if let Some(db) = &self.inner.db {
            if let Err(e) = db.replace_messages(GM_DB_KEY, &sms) {
                tracing::warn!("saving google messages: {e:#}");
            }
        }
        if !changed.is_empty() {
            if let Some(dev) = self.gm_target() {
                self.emit(Event::SmsChanged {
                    device_id: dev,
                    thread_ids: changed,
                });
            }
        }
    }

    // ------------------------------------------------------------ queries used by Core

    pub(super) fn gm_conversations(&self, device_id: &str) -> Vec<Conversation> {
        // (conversation, latest message, user replied, newest incoming text)
        type Item = (GmConv, Option<SmsMessage>, bool, Option<String>);
        let items: Vec<Item> = {
            let gm = self.inner.gm.lock();
            gm.convs
                .iter()
                .map(|(t, c)| {
                    (
                        c.clone(),
                        gm.store.latest(*t).cloned(),
                        c.latest_from_me || gm.store.has_outgoing(*t),
                        gm.store.last_incoming(*t).map(|m| m.body.clone()),
                    )
                })
                .collect()
        };
        let st = self.inner.state.lock();
        let contacts = st.devices.get(device_id).map(|d| &d.contacts);
        let mut out: Vec<Conversation> = items
            .into_iter()
            .map(|(c, latest, replied, incoming)| {
                let thread_id = thread_of(&c.id);
                let addresses = c.numbers();
                let one = (addresses.len() == 1 && !c.is_group).then(|| addresses[0].clone());
                let contact = one
                    .as_deref()
                    .and_then(|a| contacts.and_then(|b| b.lookup(a)));
                let display_name = match contact {
                    Some(k) => k.name.clone(),
                    None if !c.name.is_empty() => c.name.clone(),
                    None => addresses.join(", "),
                };
                let latest = match latest {
                    Some(m) if m.date + 1000 >= c.last_ts => m,
                    _ => SmsMessage {
                        uid: 0,
                        thread_id,
                        date: c.last_ts,
                        body: c.latest_text.clone(),
                        addresses: addresses.clone(),
                        kind: if c.latest_from_me {
                            SMS_TYPE_SENT
                        } else {
                            SMS_TYPE_INBOX
                        },
                        read: !c.unread,
                        event: SMS_EVENT_TEXT,
                        sub_id: -1,
                        attachments: vec![],
                    },
                };
                let incoming = incoming.unwrap_or_else(|| c.latest_text.clone());
                let spam = !c.is_group
                    && crate::spam::is_spam(&addresses, contact.is_some(), replied, &incoming);
                Conversation {
                    thread_id,
                    display_name,
                    unread: c.unread,
                    avatar: contact.and_then(|k| k.photo.clone()),
                    addresses,
                    latest,
                    rcs: c.rcs,
                    spam,
                }
            })
            .collect();
        out.sort_by_key(|c| std::cmp::Reverse(c.latest.date));
        out
    }

    pub(super) fn gm_with_store<R>(&self, f: impl FnOnce(&MessageStore) -> R) -> R {
        f(&self.inner.gm.lock().store)
    }

    /// Name Google Messages knows for an address, for numbers not in the phone's contacts.
    pub(super) fn gm_name(&self, address: &str) -> Option<String> {
        let key = phone_key(address);
        let gm = self.inner.gm.lock();
        gm.convs
            .values()
            .flat_map(|c| c.participants.iter())
            .find(|p| !p.name.is_empty() && phone_key(&p.number) == key)
            .map(|p| p.name.clone())
    }

    pub(super) fn gm_request_thread(&self, thread_id: i64, older: bool, count: i64) -> bool {
        let (conv, cursor) = {
            let gm = self.inner.gm.lock();
            let Some(c) = gm.convs.get(&thread_id) else {
                return false;
            };
            let cursor = gm.cursors.get(&thread_id).cloned();
            (c.id.clone(), cursor)
        };
        let mut cmd = json!({ "cmd": "messages", "conv": conv, "count": count });
        if older {
            match cursor {
                Some(Some(c)) => cmd["cursor"] = json!(c),
                // Exhausted, or never fetched: nothing older to ask for.
                Some(None) => return false,
                None => {}
            }
        }
        self.gm_send(cmd)
    }

    pub(super) fn gm_request_conversations(&self) -> bool {
        self.gm_send(json!({ "cmd": "conversations", "count": 150 }))
    }

    /// Send through Google Messages: into the conversation with exactly these
    /// recipients if there is one, otherwise a new one.
    pub(super) fn gm_send_text(&self, addresses: &[String], body: &str) -> bool {
        let mut want: Vec<String> = addresses.iter().map(|a| phone_key(a)).collect();
        want.sort();
        want.dedup();
        let conv = {
            let gm = self.inner.gm.lock();
            gm.convs
                .values()
                .filter(|c| {
                    let mut have: Vec<String> = c.numbers().iter().map(|a| phone_key(a)).collect();
                    have.sort();
                    have.dedup();
                    have == want
                })
                .max_by_key(|c| c.last_ts)
                .map(|c| c.id.clone())
        };
        match conv {
            Some(id) => self.gm_send(json!({ "cmd": "send", "conv": id, "text": body })),
            None => self.gm_send(json!({ "cmd": "send_new", "numbers": addresses, "text": body })),
        }
    }

    pub(super) fn gm_mark_read(&self, thread_id: i64) {
        let target = {
            let mut gm = self.inner.gm.lock();
            let latest = gm.store.latest(thread_id).map(|m| m.uid);
            match gm.convs.get_mut(&thread_id) {
                Some(c) if c.unread => {
                    c.unread = false;
                    latest.map(|uid| (c.id.clone(), uid))
                }
                _ => None,
            }
        };
        if let Some((conv, uid)) = target {
            self.gm_send(json!({ "cmd": "mark_read", "conv": conv, "msg": uid.to_string() }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_messages() {
        let conv: GmConv = serde_json::from_value(json!({
            "id": "102", "name": "Climbing crew", "is_group": true, "rcs": true,
            "participants": [
                {"id": "me", "number": "+14155550100", "is_me": true},
                {"id": "p2", "name": "Leo", "number": "+14155550102"},
                {"id": "p4", "name": "Sam", "number": "+14155550104"}
            ]
        }))
        .unwrap();
        let incoming: GmMessage = serde_json::from_value(json!({
            "id": "7", "conv": "102", "ts": 1000, "sender": "+14155550102", "text": "hi",
            "media": [{"mime": "image/png", "name": "a.png", "thumbnail": "iVBORw=="}]
        }))
        .unwrap();
        let m = to_sms(&incoming, Some(&conv));
        assert_eq!((m.uid, m.thread_id, m.kind), (7, 102, SMS_TYPE_INBOX));
        assert_eq!(m.addresses, vec!["+14155550102"]);
        assert!(m.is_group());
        assert_eq!(m.attachments[0].thumbnail.as_deref().map(Vec::len), Some(4));

        let outgoing: GmMessage = serde_json::from_value(json!({
            "id": "tmp_x", "conv": "102", "ts": 2000, "from_me": true, "failed": true, "text": "yo"
        }))
        .unwrap();
        let m = to_sms(&outgoing, Some(&conv));
        assert_eq!(m.kind, SMS_TYPE_FAILED);
        assert!(m.uid < 0);
        assert_eq!(m.addresses.len(), 2);

        // TOMBSTONE_ONE_ON_ONE_SMS_CREATED: "Texting with … (SMS/MMS)".
        let notice: GmMessage = serde_json::from_value(json!({
            "id": "9", "conv": "102", "ts": 500, "from_me": true, "status": 206,
            "text": "Texting with (415) 555-0102 (SMS/MMS)"
        }))
        .unwrap();
        assert!(notice.is_tombstone());
        assert!(!incoming.is_tombstone() && !outgoing.is_tombstone());
    }

    #[test]
    fn non_numeric_ids_hash_to_negative() {
        assert_eq!(thread_of("123"), 123);
        assert!(thread_of("abc") < 0);
        assert_eq!(thread_of("abc"), thread_of("abc"));
    }
}
