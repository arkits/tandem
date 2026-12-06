//! Plain data types shared with UIs.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::packet::{value_to_bool, value_to_i64, value_to_string};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairState {
    NotPaired,
    /// We asked; waiting for the peer.
    Requested,
    /// The peer asked; waiting for the user.
    RequestedByPeer,
    Paired,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Battery {
    pub charge: i64,
    pub charging: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceSnapshot {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub reachable: bool,
    pub pair_state: PairState,
    pub verification_key: Option<String>,
    pub battery: Option<Battery>,
    /// Signal strength 0-4 and network type ("LTE", "5G"...), first SIM.
    pub signal: Option<(i64, String)>,
    pub address: Option<String>,
    pub incoming_capabilities: Vec<String>,
    pub outgoing_capabilities: Vec<String>,
}

impl DeviceSnapshot {
    pub fn supports_sms(&self) -> bool {
        self.outgoing_capabilities.iter().any(|c| c == "kdeconnect.sms.messages")
    }
}

/// Android `Telephony.TextBasedSmsColumns.MESSAGE_TYPE_*`.
pub const SMS_TYPE_INBOX: i64 = 1;
pub const SMS_TYPE_SENT: i64 = 2;
pub const SMS_TYPE_OUTBOX: i64 = 4;
pub const SMS_TYPE_FAILED: i64 = 5;
pub const SMS_TYPE_QUEUED: i64 = 6;

pub const SMS_EVENT_TEXT: i64 = 0x1;
pub const SMS_EVENT_MULTI_TARGET: i64 = 0x2;

#[derive(Debug, Clone, PartialEq)]
pub struct Attachment {
    pub part_id: i64,
    pub mime_type: String,
    pub unique_identifier: String,
    /// Decoded thumbnail bytes (usually JPEG), when the phone sent one.
    pub thumbnail: Option<Arc<Vec<u8>>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SmsMessage {
    pub uid: i64,
    pub thread_id: i64,
    pub date: i64,
    pub body: String,
    pub addresses: Vec<String>,
    pub kind: i64,
    pub read: bool,
    pub event: i64,
    pub sub_id: i64,
    pub attachments: Vec<Attachment>,
}

impl SmsMessage {
    pub fn is_outgoing(&self) -> bool {
        matches!(
            self.kind,
            SMS_TYPE_SENT | SMS_TYPE_OUTBOX | SMS_TYPE_FAILED | SMS_TYPE_QUEUED
        )
    }

    pub fn is_group(&self) -> bool {
        self.event & SMS_EVENT_MULTI_TARGET != 0 || self.addresses.len() > 1
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let o = v.as_object()?;
        let get_i = |k: &str| o.get(k).and_then(value_to_i64);
        let addresses = o
            .get("addresses")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get("address").and_then(value_to_string))
                    .collect()
            })
            .unwrap_or_default();
        let attachments = o
            .get("attachments")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Attachment::from_json).collect())
            .unwrap_or_default();
        Some(SmsMessage {
            uid: get_i("_id").unwrap_or(0),
            thread_id: get_i("thread_id")?,
            date: get_i("date").unwrap_or(0),
            body: o.get("body").and_then(value_to_string).unwrap_or_default(),
            addresses,
            kind: get_i("type").unwrap_or(SMS_TYPE_INBOX),
            read: o.get("read").and_then(value_to_bool).unwrap_or(true),
            event: get_i("event").unwrap_or(SMS_EVENT_TEXT),
            sub_id: get_i("sub_id").unwrap_or(-1),
            attachments,
        })
    }
}

impl Attachment {
    fn from_json(v: &Value) -> Option<Self> {
        use base64::Engine;
        let o = v.as_object()?;
        let thumbnail = o
            .get("encoded_thumbnail")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s.trim()).ok())
            .map(Arc::new);
        Some(Attachment {
            part_id: o.get("part_id").and_then(value_to_i64)?,
            mime_type: o.get("mime_type").and_then(value_to_string).unwrap_or_default(),
            unique_identifier: o
                .get("unique_identifier")
                .and_then(value_to_string)
                .unwrap_or_default(),
            thumbnail,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Conversation {
    pub thread_id: i64,
    pub addresses: Vec<String>,
    /// Contact names for the addresses, falling back to the address itself.
    pub display_name: String,
    pub latest: SmsMessage,
    pub unread: bool,
    pub avatar: Option<Arc<Vec<u8>>>,
    /// Came from Google Messages and is an RCS chat.
    pub rcs: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Contact {
    pub uid: String,
    pub name: String,
    pub phones: Vec<String>,
    pub photo: Option<Arc<Vec<u8>>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NotificationAction {
    pub key: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PhoneNotification {
    pub id: String,
    pub app_name: String,
    pub title: String,
    pub text: String,
    pub ticker: String,
    pub time: i64,
    pub dismissable: bool,
    pub silent: bool,
    pub reply_id: Option<String>,
    pub actions: Vec<String>,
    pub icon: Option<Arc<Vec<u8>>>,
}

#[derive(Debug, Clone)]
pub enum Event {
    /// A device appeared, changed, or became unreachable.
    DeviceChanged(DeviceSnapshot),
    /// A device was removed from the list.
    DeviceRemoved { device_id: String },
    /// The peer wants to pair. Show `verification_key` and ask the user.
    PairRequested { device_id: String, verification_key: String },
    PairingFailed { device_id: String, reason: String },
    Paired { device_id: String },
    Unpaired { device_id: String },
    Ping { device_id: String, message: Option<String> },
    /// Conversation list or thread contents changed.
    SmsChanged { device_id: String, thread_ids: Vec<i64> },
    /// A new incoming message arrived after the initial sync.
    SmsReceived { device_id: String, message: SmsMessage },
    ContactsChanged { device_id: String },
    NotificationPosted { device_id: String, notification: PhoneNotification },
    NotificationRemoved { device_id: String, id: String },
    /// Google Messages link state changed.
    GmChanged(GmStatus),
    /// A message could not be sent.
    SendFailed { device_id: String, reason: String },
    /// Free-form diagnostics.
    Log(String),
}

/// State of the optional Google Messages link (RCS), see `gm.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GmState {
    /// The `tandem-gm` helper is not installed.
    Unavailable,
    LoggedOut,
    /// Showing a QR code; waiting for the phone to scan it.
    Pairing,
    Connecting,
    Connected,
    Reconnecting,
    /// Linked, but the phone isn't answering.
    PhoneOffline,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GmStatus {
    pub state: GmState,
    /// Human-readable detail for the current state, if any.
    pub detail: String,
    /// Pairing URL to show as a QR code while `Pairing`.
    pub qr: Option<String>,
    /// Emoji to tap on the phone while pairing through a Google account.
    pub emoji: Option<String>,
}

impl GmStatus {
    /// A session exists (it may be temporarily offline).
    pub fn linked(&self) -> bool {
        matches!(
            self.state,
            GmState::Connecting | GmState::Connected | GmState::Reconnecting | GmState::PhoneOffline | GmState::Error
        )
    }
}
