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
        self.sends("kdeconnect.sms.messages")
    }

    /// The device sends packets of this type.
    pub fn sends(&self, kind: &str) -> bool {
        self.outgoing_capabilities.iter().any(|c| c == kind)
    }

    /// The device accepts packets of this type.
    pub fn accepts(&self, kind: &str) -> bool {
        self.incoming_capabilities.iter().any(|c| c == kind)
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
            .and_then(|s| {
                base64::engine::general_purpose::STANDARD
                    .decode(s.trim())
                    .ok()
            })
            .map(Arc::new);
        Some(Attachment {
            part_id: o.get("part_id").and_then(value_to_i64)?,
            mime_type: o
                .get("mime_type")
                .and_then(value_to_string)
                .unwrap_or_default(),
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
    /// Looks like spam: unknown sender, never replied to, junk content (see `spam`).
    pub spam: bool,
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
    DeviceRemoved {
        device_id: String,
    },
    /// The peer wants to pair. Show `verification_key` and ask the user.
    PairRequested {
        device_id: String,
        verification_key: String,
    },
    PairingFailed {
        device_id: String,
        reason: String,
    },
    Paired {
        device_id: String,
    },
    Unpaired {
        device_id: String,
    },
    Ping {
        device_id: String,
        message: Option<String>,
    },
    /// Conversation list or thread contents changed.
    SmsChanged {
        device_id: String,
        thread_ids: Vec<i64>,
    },
    /// A new incoming message arrived after the initial sync.
    SmsReceived {
        device_id: String,
        message: SmsMessage,
    },
    ContactsChanged {
        device_id: String,
    },
    NotificationPosted {
        device_id: String,
        notification: PhoneNotification,
    },
    NotificationRemoved {
        device_id: String,
        id: String,
    },
    /// Google Messages link state changed.
    GmChanged(GmStatus),
    /// A message could not be sent.
    SendFailed {
        device_id: String,
        reason: String,
    },
    /// The phone shared a file, link or text. Files are already saved.
    ShareReceived {
        device_id: String,
        shared: Shared,
    },
    /// Progress or completion of a file transfer.
    TransferChanged(Transfer),
    /// Incoming or ongoing call on the phone.
    Call {
        device_id: String,
        call: Call,
    },
    /// The phone asked this computer to ring.
    FindMyDevice {
        device_id: String,
    },
    /// The phone's media players changed.
    MediaChanged {
        device_id: String,
    },
    /// The phone sent its clipboard (already applied through `Desktop`).
    ClipboardReceived {
        device_id: String,
        text: String,
    },
    /// Answer to `Core::browse_files`.
    SftpReady {
        device_id: String,
        result: Result<SftpInfo, String>,
    },
    /// A full-size MMS attachment was downloaded (see `Core::request_attachment`).
    AttachmentReady {
        device_id: String,
        unique_identifier: String,
        path: std::path::PathBuf,
    },
    /// The phone ran one of this computer's commands.
    CommandRun {
        device_id: String,
        name: String,
    },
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
            GmState::Connecting
                | GmState::Connected
                | GmState::Reconnecting
                | GmState::PhoneOffline
                | GmState::Error
        )
    }
}

// ------------------------------------------------------------------ plugins

/// Something the phone shared with this computer.
#[derive(Debug, Clone, PartialEq)]
pub enum Shared {
    /// A file, already saved to the downloads folder.
    File {
        path: std::path::PathBuf,
    },
    Url(String),
    Text(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TransferState {
    Running,
    Finished,
    Failed(String),
}

/// A file being sent to or received from a device.
#[derive(Debug, Clone, PartialEq)]
pub struct Transfer {
    pub id: u64,
    pub device_id: String,
    pub name: String,
    pub incoming: bool,
    pub done: u64,
    pub total: u64,
    pub state: TransferState,
    /// Where a received file was saved, or the file being sent.
    pub path: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallState {
    Ringing,
    Talking,
    Missed,
    /// The call ended or was rejected.
    Ended,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub state: CallState,
    pub number: String,
    /// Contact name from the phone, falling back to the number.
    pub name: String,
    pub photo: Option<Arc<Vec<u8>>>,
}

/// A media player, either on the phone (controlled from here) or on this
/// computer (controlled from the phone).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaPlayer {
    pub name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub playing: bool,
    pub position_ms: i64,
    pub length_ms: i64,
    /// 0-100.
    pub volume: i64,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_next: bool,
    pub can_previous: bool,
    pub can_seek: bool,
    pub art_url: String,
    pub art: Option<Arc<Vec<u8>>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaAction {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    /// 0-100.
    SetVolume(i64),
    /// Relative, in milliseconds.
    Seek(i64),
    /// Absolute, in milliseconds.
    SetPosition(i64),
}

impl MediaAction {
    pub fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "Play" => Self::Play,
            "Pause" => Self::Pause,
            "PlayPause" => Self::PlayPause,
            "Stop" => Self::Stop,
            "Next" => Self::Next,
            "Previous" => Self::Previous,
            _ => return None,
        })
    }

    pub fn name(self) -> Option<&'static str> {
        Some(match self {
            Self::Play => "Play",
            Self::Pause => "Pause",
            Self::PlayPause => "PlayPause",
            Self::Stop => "Stop",
            Self::Next => "Next",
            Self::Previous => "Previous",
            _ => return None,
        })
    }
}

/// Output volume of this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Volume {
    /// 0-100.
    pub level: i64,
    pub muted: bool,
}

/// Credentials for the phone's SFTP server (the "Browse files" feature).
#[derive(Debug, Clone, PartialEq)]
pub struct SftpInfo {
    pub ip: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub path: String,
    /// Storage roots offered by the phone, with display names.
    pub roots: Vec<(String, String)>,
}

/// A shell command the phone can run on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub name: String,
    pub command: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// Super / Windows / Command.
    pub meta: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecialKey {
    Backspace,
    Tab,
    Return,
    Left,
    Up,
    Right,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Delete,
    Escape,
    /// F1-F12.
    F(u8),
}

impl SpecialKey {
    /// KDE Connect's `specialKey` numbering.
    pub fn from_code(code: i64) -> Option<Self> {
        Some(match code {
            1 => Self::Backspace,
            2 => Self::Tab,
            3 | 12 => Self::Return,
            4 => Self::Left,
            5 => Self::Up,
            6 => Self::Right,
            7 => Self::Down,
            8 => Self::PageUp,
            9 => Self::PageDown,
            10 => Self::Home,
            11 => Self::End,
            13 => Self::Delete,
            14 => Self::Escape,
            21..=32 => Self::F((code - 20) as u8),
            _ => return None,
        })
    }
}

/// Remote input from the phone (touchpad and keyboard).
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    Move { dx: f64, dy: f64 },
    Scroll { dx: f64, dy: f64 },
    Click(PointerButton),
    DoubleClick,
    Press(PointerButton),
    Release(PointerButton),
    Text { text: String, mods: Modifiers },
    Key { key: SpecialKey, mods: Modifiers },
}
