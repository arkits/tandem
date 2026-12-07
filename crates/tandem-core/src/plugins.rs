//! The plugins beyond messaging: clipboard, share (files, links, text),
//! telephony, find my device, media control in both directions, system
//! volume, remote input, run command, SFTP browsing, the computer's battery,
//! and full-size MMS attachments.
//!
//! Anything that touches the computer itself goes through [`Desktop`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail};
use base64::Engine;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::Core;
use crate::model::*;
use crate::packet::{now_ms, value_to_i64, Packet};

/// Largest file we accept from a phone.
const MAX_FILE_BYTES: i64 = 64 * 1024 * 1024 * 1024;
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

static NEXT_TRANSFER: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(super) struct PluginState {
    /// The phone's media players, per device.
    players: HashMap<String, BTreeMap<String, MediaPlayer>>,
    /// Ongoing call per device.
    calls: HashMap<String, Call>,
    transfers: Vec<Transfer>,
    /// Last clipboard text seen or set, and when (ms).
    clipboard: Option<String>,
    clipboard_ts: i64,
    /// Devices that asked for our media players / volume, and what they were last sent.
    mpris_subscribers: HashSet<String>,
    mpris_sent: HashMap<String, Vec<MediaPlayer>>,
    volume_subscribers: HashSet<String>,
    volume_sent: HashMap<String, Volume>,
    battery_sent: HashMap<String, Battery>,
    /// MIME types of attachments we asked for, by unique identifier.
    attachment_mime: HashMap<String, String>,
}

impl Core {
    // ---------------------------------------------------------------- dispatch

    /// Handle plugin packets. Returns false for packet types it doesn't know.
    pub(super) fn handle_plugin(&self, device_id: &str, addr: SocketAddr, p: &Packet) -> bool {
        match p.kind.as_str() {
            "kdeconnect.clipboard" | "kdeconnect.clipboard.connect" => {
                self.on_clipboard(device_id, p)
            }
            "kdeconnect.share.request" => self.on_share(device_id, addr, p),
            "kdeconnect.share.request.update" => {}
            "kdeconnect.telephony" => self.on_telephony(device_id, p),
            "kdeconnect.findmyphone.request" => self.emit(Event::FindMyDevice {
                device_id: device_id.into(),
            }),
            "kdeconnect.mpris" => self.on_mpris(device_id, addr, p),
            "kdeconnect.mpris.request" => self.on_mpris_request(device_id, p),
            "kdeconnect.systemvolume.request" => self.on_volume_request(device_id, p),
            "kdeconnect.mousepad.request" => self.on_mousepad(device_id, p),
            "kdeconnect.runcommand.request" => self.on_runcommand(device_id, p),
            "kdeconnect.sftp" => self.on_sftp(device_id, p),
            "kdeconnect.sms.attachment_file" => self.on_attachment(device_id, addr, p),
            _ => return false,
        }
        true
    }

    /// Plugin work when a paired device connects.
    pub(super) fn plugins_connected(&self, device_id: &str) {
        let Some(d) = self.device(device_id) else {
            return;
        };
        {
            let mut ps = self.inner.plugins.lock();
            ps.players.remove(device_id);
            ps.calls.remove(device_id);
            ps.mpris_sent.remove(device_id);
            ps.volume_sent.remove(device_id);
            ps.battery_sent.remove(device_id);
        }
        if d.accepts("kdeconnect.clipboard.connect") {
            let (text, ts) = {
                let ps = self.inner.plugins.lock();
                (ps.clipboard.clone(), ps.clipboard_ts)
            };
            if let Some(text) = text {
                self.send(
                    device_id,
                    "kdeconnect.clipboard.connect",
                    json!({ "content": text, "timestamp": ts }),
                );
            }
        }
        if d.sends("kdeconnect.mpris") {
            self.send(
                device_id,
                "kdeconnect.mpris.request",
                json!({ "requestPlayerList": true }),
            );
        }
        if d.accepts("kdeconnect.runcommand") {
            self.send_command_list(device_id);
        }
        if d.accepts("kdeconnect.mousepad.keyboardstate") {
            self.send(
                device_id,
                "kdeconnect.mousepad.keyboardstate",
                json!({ "state": true }),
            );
        }
        self.push_battery(device_id);
    }

    /// Background work: clipboard watching, and pushing our media, volume and
    /// battery state to devices that care. Runs for the engine's lifetime.
    pub(super) async fn plugins_loop(self) {
        let mut tick: u64 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            tick += 1;
            let core = self.clone();
            let work = tokio::task::spawn_blocking(move || {
                core.poll_clipboard();
                if tick.is_multiple_of(3) {
                    core.poll_media();
                    core.poll_volume();
                }
                if tick.is_multiple_of(60) {
                    for d in core.connected_paired() {
                        core.push_battery(&d.id);
                    }
                }
            });
            let _ = work.await;
        }
    }

    fn connected_paired(&self) -> Vec<DeviceSnapshot> {
        self.devices()
            .into_iter()
            .filter(|d| d.reachable && d.pair_state == PairState::Paired)
            .collect()
    }

    // ---------------------------------------------------------------- clipboard

    fn on_clipboard(&self, device_id: &str, p: &Packet) {
        let Some(text) = p.string("content") else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let ts = p.int("timestamp");
        {
            let mut ps = self.inner.plugins.lock();
            // On connect, only take the phone's clipboard if it is newer than ours.
            if p.kind == "kdeconnect.clipboard.connect" && ts.unwrap_or(0) <= ps.clipboard_ts {
                return;
            }
            if ps.clipboard.as_deref() == Some(text.as_str()) {
                return;
            }
            ps.clipboard = Some(text.clone());
            ps.clipboard_ts = ts.filter(|t| *t > 0).unwrap_or_else(now_ms);
        }
        let desktop = self.inner.desktop.clone();
        let t = text.clone();
        self.inner
            .rt
            .spawn_blocking(move || desktop.set_clipboard(&t));
        self.emit(Event::ClipboardReceived {
            device_id: device_id.into(),
            text,
        });
    }

    fn poll_clipboard(&self) {
        let Some(text) = self.inner.desktop.clipboard() else {
            return;
        };
        if text.is_empty() {
            return;
        }
        {
            let mut ps = self.inner.plugins.lock();
            if ps.clipboard.as_deref() == Some(text.as_str()) {
                return;
            }
            let first = ps.clipboard.is_none();
            ps.clipboard = Some(text.clone());
            if first {
                // What was on the clipboard at launch: remember it, don't push it.
                return;
            }
            ps.clipboard_ts = now_ms();
        }
        self.broadcast_clipboard(&text);
    }

    fn broadcast_clipboard(&self, text: &str) {
        for d in self.connected_paired() {
            if d.accepts("kdeconnect.clipboard") {
                self.send(&d.id, "kdeconnect.clipboard", json!({ "content": text }));
            }
        }
    }

    /// Send text to a device's clipboard.
    pub fn send_clipboard(&self, device_id: &str, text: &str) -> bool {
        {
            let mut ps = self.inner.plugins.lock();
            ps.clipboard = Some(text.to_string());
            ps.clipboard_ts = now_ms();
        }
        self.send(
            device_id,
            "kdeconnect.clipboard",
            json!({ "content": text }),
        )
    }

    // ---------------------------------------------------------------- share

    fn on_share(&self, device_id: &str, addr: SocketAddr, p: &Packet) {
        if let Some(url) = p.string("url") {
            self.emit(Event::ShareReceived {
                device_id: device_id.into(),
                shared: Shared::Url(url),
            });
            return;
        }
        if let Some(text) = p.string("text") {
            self.emit(Event::ShareReceived {
                device_id: device_id.into(),
                shared: Shared::Text(text),
            });
            return;
        }
        let (Some(port), Some(size)) = (p.payload_port(), p.payload_size) else {
            self.log(format!("share.request without payload from {device_id}"));
            return;
        };
        let name = sanitize_file_name(&p.string("filename").unwrap_or_else(|| "file".into()));
        let modified = p.int("lastModified").filter(|t| *t > 0);
        let dir = self.downloads_dir();
        let core = self.clone();
        let device_id = device_id.to_string();
        self.inner.rt.spawn(async move {
            let mut t = core.new_transfer(&device_id, &name, true, size.max(0) as u64);
            let result = async {
                tokio::fs::create_dir_all(&dir).await?;
                // Claim the name now, so two files with the same name received at
                // the same time don't overwrite each other.
                let dest = reserve_path(&dir, &name)?;
                let part = dest.with_file_name(format!(
                    ".{}.part",
                    dest.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("download")
                ));
                let r = core
                    .download_to_file(&device_id, addr.ip(), port, size, &part, t.id)
                    .await;
                if let Err(e) = r {
                    let _ = tokio::fs::remove_file(&part).await;
                    let _ = tokio::fs::remove_file(&dest).await;
                    return Err(e);
                }
                tokio::fs::rename(&part, &dest).await?;
                if let Some(ms) = modified {
                    if let Ok(f) = std::fs::File::options().write(true).open(&dest) {
                        let _ = f
                            .set_modified(std::time::UNIX_EPOCH + Duration::from_millis(ms as u64));
                    }
                }
                anyhow::Ok(dest)
            }
            .await;
            match result {
                Ok(path) => {
                    t.done = t.total;
                    t.state = TransferState::Finished;
                    t.path = Some(path.clone());
                    core.update_transfer(t);
                    core.emit(Event::ShareReceived {
                        device_id,
                        shared: Shared::File { path },
                    });
                }
                Err(e) => {
                    t.state = TransferState::Failed(format!("{e:#}"));
                    core.update_transfer(t);
                }
            }
        });
    }

    /// Where received files go.
    pub fn downloads_dir(&self) -> PathBuf {
        if let Some(d) = &self.inner.config.downloads_dir {
            return d.clone();
        }
        directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(Path::to_path_buf))
            .or_else(|| {
                self.inner
                    .config
                    .data_dir
                    .as_ref()
                    .map(|d| d.join("Downloads"))
            })
            .unwrap_or_else(std::env::temp_dir)
    }

    /// Send files to a device, one after another. Progress arrives as
    /// `TransferChanged` events.
    pub fn send_files(&self, device_id: &str, paths: Vec<PathBuf>) -> bool {
        if self.device(device_id).is_none_or(|d| !d.reachable) {
            return false;
        }
        let files: Vec<(PathBuf, u64)> = paths
            .into_iter()
            .filter_map(|p| {
                let m = std::fs::metadata(&p).ok()?;
                m.is_file().then_some((p, m.len()))
            })
            .collect();
        if files.is_empty() {
            return false;
        }
        let total: u64 = files.iter().map(|f| f.1).sum();
        self.send(
            device_id,
            "kdeconnect.share.request.update",
            json!({ "numberOfFiles": files.len(), "totalPayloadSize": total }),
        );
        let core = self.clone();
        let device_id = device_id.to_string();
        let count = files.len();
        self.inner.rt.spawn(async move {
            for (path, size) in files {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_string();
                let mut t = core.new_transfer(&device_id, &name, false, size);
                t.path = Some(path.clone());
                let modified = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as i64);
                let p = Packet::new(
                    "kdeconnect.share.request",
                    json!({
                        "filename": name,
                        "lastModified": modified,
                        "numberOfFiles": count,
                        "totalPayloadSize": total,
                    }),
                );
                match core.serve_file(&device_id, p, &path, size, t.id).await {
                    Ok(()) => {
                        t.done = size;
                        t.state = TransferState::Finished;
                    }
                    Err(e) => t.state = TransferState::Failed(format!("{e:#}")),
                }
                core.update_transfer(t);
            }
        });
        true
    }

    pub fn share_url(&self, device_id: &str, url: &str) -> bool {
        self.send(device_id, "kdeconnect.share.request", json!({ "url": url }))
    }

    pub fn share_text(&self, device_id: &str, text: &str) -> bool {
        self.send(
            device_id,
            "kdeconnect.share.request",
            json!({ "text": text }),
        )
    }

    /// Recent transfers, newest first.
    pub fn transfers(&self) -> Vec<Transfer> {
        let mut v = self.inner.plugins.lock().transfers.clone();
        v.reverse();
        v
    }

    /// Forget finished and failed transfers.
    pub fn clear_transfers(&self) {
        self.inner
            .plugins
            .lock()
            .transfers
            .retain(|t| t.state == TransferState::Running);
    }

    fn new_transfer(&self, device_id: &str, name: &str, incoming: bool, total: u64) -> Transfer {
        let t = Transfer {
            id: NEXT_TRANSFER.fetch_add(1, Ordering::SeqCst),
            device_id: device_id.into(),
            name: name.into(),
            incoming,
            done: 0,
            total,
            state: TransferState::Running,
            path: None,
        };
        self.update_transfer(t.clone());
        t
    }

    fn update_transfer(&self, t: Transfer) {
        {
            let mut ps = self.inner.plugins.lock();
            match ps.transfers.iter_mut().find(|x| x.id == t.id) {
                Some(x) => *x = t.clone(),
                None => ps.transfers.push(t.clone()),
            }
            let excess = ps.transfers.len().saturating_sub(50);
            ps.transfers.drain(..excess);
        }
        self.emit(Event::TransferChanged(t));
    }

    fn transfer_progress(&self, id: u64, done: u64) {
        let t = {
            let mut ps = self.inner.plugins.lock();
            ps.transfers.iter_mut().find(|x| x.id == id).map(|x| {
                x.done = done;
                x.clone()
            })
        };
        if let Some(t) = t {
            self.emit(Event::TransferChanged(t));
        }
    }

    /// Stream a payload into a file, reporting progress.
    async fn download_to_file(
        &self,
        device_id: &str,
        ip: IpAddr,
        port: u16,
        size: i64,
        dest: &Path,
        transfer: u64,
    ) -> anyhow::Result<()> {
        if !(0..=MAX_FILE_BYTES).contains(&size) {
            bail!("file size {size} out of range");
        }
        let mut tls = self
            .connect_payload(device_id, ip, port, Duration::from_secs(10))
            .await?;
        let mut file = tokio::fs::File::create(dest).await?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut done: u64 = 0;
        let mut last = Instant::now();
        while done < size as u64 {
            let want = buf.len().min((size as u64 - done) as usize);
            let n =
                tokio::time::timeout(Duration::from_secs(60), tls.read(&mut buf[..want])).await??;
            if n == 0 {
                bail!("connection closed after {done} of {size} bytes");
            }
            file.write_all(&buf[..n]).await?;
            done += n as u64;
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                self.transfer_progress(transfer, done);
            }
        }
        file.flush().await?;
        Ok(())
    }

    /// Offer a file as a packet payload and stream it to the device when it connects.
    async fn serve_file(
        &self,
        device_id: &str,
        mut p: Packet,
        path: &Path,
        size: u64,
        transfer: u64,
    ) -> anyhow::Result<()> {
        let listener = bind_payload_listener()?;
        let port = listener.local_addr()?.port();
        p.payload_size = Some(size as i64);
        let mut info = serde_json::Map::new();
        info.insert("port".into(), json!(port));
        p.payload_transfer_info = Some(info);
        if !self.send_packet(device_id, p) {
            bail!("device not reachable");
        }
        let mut tls = tokio::time::timeout(
            Duration::from_secs(60),
            self.accept_payload(device_id, &listener),
        )
        .await
        .map_err(|_| anyhow!("the device didn't fetch the file"))??;
        let mut file = tokio::fs::File::open(path).await?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut done: u64 = 0;
        let mut last = Instant::now();
        loop {
            let n = file.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            tokio::time::timeout(Duration::from_secs(60), tls.write_all(&buf[..n])).await??;
            done += n as u64;
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                self.transfer_progress(transfer, done);
            }
        }
        if done != size {
            bail!("file changed while sending");
        }
        tls.shutdown().await.ok();
        Ok(())
    }

    // ---------------------------------------------------------------- telephony

    fn on_telephony(&self, device_id: &str, p: &Packet) {
        let event = p.string("event").unwrap_or_default();
        let cancel = p.bool("isCancel").unwrap_or(false);
        let state = match (event.as_str(), cancel) {
            (_, true) => CallState::Ended,
            ("ringing", _) => CallState::Ringing,
            ("talking", _) => CallState::Talking,
            ("missedCall", _) => CallState::Missed,
            _ => return, // "sms" is the old SMS notification, handled by the SMS plugin.
        };
        let number = p.string("phoneNumber").unwrap_or_default();
        let name = p
            .string("contactName")
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| {
                if number.is_empty() {
                    "Unknown caller".into()
                } else {
                    self.contact_name(device_id, &number)
                }
            });
        let photo = p
            .str("phoneThumbnail")
            .filter(|s| !s.is_empty())
            .and_then(|s| {
                base64::engine::general_purpose::STANDARD
                    .decode(s.trim())
                    .ok()
            })
            .map(Arc::new)
            .or_else(|| self.contact_photo(device_id, &number));
        let call = Call {
            state,
            number,
            name,
            photo,
        };
        {
            let mut ps = self.inner.plugins.lock();
            match state {
                CallState::Ringing | CallState::Talking => {
                    ps.calls.insert(device_id.into(), call.clone());
                }
                _ => {
                    ps.calls.remove(device_id);
                }
            }
        }
        self.emit(Event::Call {
            device_id: device_id.into(),
            call,
        });
    }

    /// The call currently ringing or in progress on a device.
    pub fn current_call(&self, device_id: &str) -> Option<Call> {
        self.inner.plugins.lock().calls.get(device_id).cloned()
    }

    /// Silence the ringer on the phone.
    pub fn mute_ringer(&self, device_id: &str) -> bool {
        self.send(device_id, "kdeconnect.telephony.request_mute", json!({}))
    }

    // ---------------------------------------------------------------- media: the phone's players

    fn on_mpris(&self, device_id: &str, addr: SocketAddr, p: &Packet) {
        let mut want_now_playing = Vec::new();
        let mut want_art = None;
        let mut request_art = None;
        {
            let mut ps = self.inner.plugins.lock();
            let players = ps.players.entry(device_id.to_string()).or_default();
            if let Some(list) = p.body.get("playerList").and_then(Value::as_array) {
                let names: Vec<String> = list
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect();
                players.retain(|k, _| names.contains(k));
                for n in names {
                    if !players.contains_key(&n) {
                        players.insert(
                            n.clone(),
                            MediaPlayer {
                                name: n.clone(),
                                ..Default::default()
                            },
                        );
                        want_now_playing.push(n);
                    }
                }
            }
            if let Some(name) = p.string("player") {
                let m = players.entry(name.clone()).or_insert_with(|| MediaPlayer {
                    name: name.clone(),
                    ..Default::default()
                });
                let b = &p.body;
                let s = |k: &str| b.get(k).and_then(Value::as_str).map(String::from);
                let i = |k: &str| b.get(k).and_then(value_to_i64);
                let f = |k: &str| p.bool(k);
                if let Some(v) = s("title") {
                    m.title = v;
                }
                if let Some(v) = s("artist") {
                    m.artist = v;
                }
                if let Some(v) = s("album") {
                    m.album = v;
                }
                if m.title.is_empty() {
                    if let Some(v) = s("nowPlaying") {
                        m.title = v;
                    }
                }
                if let Some(v) = f("isPlaying") {
                    m.playing = v;
                }
                if let Some(v) = i("pos") {
                    m.position_ms = v;
                }
                if let Some(v) = i("length") {
                    m.length_ms = v;
                }
                if let Some(v) = i("volume") {
                    m.volume = v;
                }
                if let Some(v) = f("canPlay") {
                    m.can_play = v;
                }
                if let Some(v) = f("canPause") {
                    m.can_pause = v;
                }
                if let Some(v) = f("canGoNext") {
                    m.can_next = v;
                }
                if let Some(v) = f("canGoPrevious") {
                    m.can_previous = v;
                }
                if let Some(v) = f("canSeek") {
                    m.can_seek = v;
                }
                let transferring = p.bool("transferringAlbumArt").unwrap_or(false);
                if let Some(url) = s("albumArtUrl") {
                    if transferring {
                        if url == m.art_url {
                            if let (Some(port), Some(size)) = (p.payload_port(), p.payload_size) {
                                want_art = Some((name.clone(), url, port, size));
                            }
                        }
                    } else if url != m.art_url {
                        m.art_url = url.clone();
                        m.art = None;
                        if !url.is_empty() {
                            request_art = Some(json!({ "player": name, "albumArtUrl": url }));
                        }
                    }
                }
            }
        }
        if let Some(body) = request_art {
            self.send(device_id, "kdeconnect.mpris.request", body);
        }
        for n in want_now_playing {
            self.send(
                device_id,
                "kdeconnect.mpris.request",
                json!({ "player": n, "requestNowPlaying": true, "requestVolume": true }),
            );
        }
        if let Some((name, url, port, size)) = want_art {
            let core = self.clone();
            let device_id = device_id.to_string();
            self.inner.rt.spawn(async move {
                match core
                    .download_payload(&device_id, addr.ip(), port, size)
                    .await
                {
                    Ok(bytes) => {
                        let bytes = Arc::new(bytes);
                        let ok = {
                            let mut ps = core.inner.plugins.lock();
                            match ps
                                .players
                                .get_mut(&device_id)
                                .and_then(|p| p.get_mut(&name))
                            {
                                Some(m) if m.art_url == url => {
                                    m.art = Some(bytes);
                                    true
                                }
                                _ => false,
                            }
                        };
                        if ok {
                            core.emit(Event::MediaChanged { device_id });
                        }
                    }
                    Err(e) => core.log(format!("album art download failed: {e:#}")),
                }
            });
        }
        self.emit(Event::MediaChanged {
            device_id: device_id.into(),
        });
    }

    /// Media players on a phone, playing ones first.
    pub fn media_players(&self, device_id: &str) -> Vec<MediaPlayer> {
        let mut v: Vec<MediaPlayer> = self
            .inner
            .plugins
            .lock()
            .players
            .get(device_id)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        v.sort_by_key(|p| (!p.playing, p.title.is_empty()));
        v
    }

    /// Control a media player on the phone.
    pub fn media_control(&self, device_id: &str, player: &str, action: MediaAction) -> bool {
        let body = match action {
            MediaAction::SetVolume(v) => json!({ "player": player, "setVolume": v.clamp(0, 100) }),
            // KDE Connect's Seek is in microseconds.
            MediaAction::Seek(ms) => json!({ "player": player, "Seek": ms * 1000 }),
            MediaAction::SetPosition(ms) => json!({ "player": player, "SetPosition": ms.max(0) }),
            a => json!({ "player": player, "action": a.name().unwrap_or("PlayPause") }),
        };
        // Optimistic update so the UI responds before the phone confirms.
        {
            let mut ps = self.inner.plugins.lock();
            if let Some(m) = ps
                .players
                .get_mut(device_id)
                .and_then(|p| p.get_mut(player))
            {
                match action {
                    MediaAction::Play => m.playing = true,
                    MediaAction::Pause | MediaAction::Stop => m.playing = false,
                    MediaAction::PlayPause => m.playing = !m.playing,
                    MediaAction::SetVolume(v) => m.volume = v.clamp(0, 100),
                    _ => {}
                }
            }
        }
        self.send(device_id, "kdeconnect.mpris.request", body)
    }

    // ---------------------------------------------------------------- media: this computer's players

    fn on_mpris_request(&self, device_id: &str, p: &Packet) {
        let desktop = self.inner.desktop.clone();
        let core = self.clone();
        let device_id = device_id.to_string();
        let p = p.clone();
        self.inner.rt.spawn_blocking(move || {
            if p.bool("requestPlayerList").unwrap_or(false) {
                let players = desktop.media_players();
                core.inner
                    .plugins
                    .lock()
                    .mpris_subscribers
                    .insert(device_id.clone());
                core.send(
                    &device_id,
                    "kdeconnect.mpris",
                    json!({
                        "playerList": players.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
                        "supportAlbumArtPayload": false,
                    }),
                );
            }
            let Some(player) = p.string("player") else {
                return;
            };
            let mut acted = false;
            if let Some(a) = p.string("action").and_then(|a| MediaAction::from_name(&a)) {
                desktop.media_control(&player, a);
                acted = true;
            }
            if let Some(v) = p.int("setVolume") {
                desktop.media_control(&player, MediaAction::SetVolume(v));
                acted = true;
            }
            if let Some(us) = p.int("Seek") {
                desktop.media_control(&player, MediaAction::Seek(us / 1000));
                acted = true;
            }
            if let Some(ms) = p.int("SetPosition") {
                desktop.media_control(&player, MediaAction::SetPosition(ms));
                acted = true;
            }
            if acted
                || p.bool("requestNowPlaying").unwrap_or(false)
                || p.bool("requestVolume").unwrap_or(false)
            {
                if acted {
                    std::thread::sleep(Duration::from_millis(150));
                }
                if let Some(m) = desktop
                    .media_players()
                    .into_iter()
                    .find(|m| m.name == player)
                {
                    core.send(&device_id, "kdeconnect.mpris", mpris_body(&m));
                }
            }
        });
    }

    fn poll_media(&self) {
        let subs: Vec<String> = {
            let ps = self.inner.plugins.lock();
            ps.mpris_subscribers.iter().cloned().collect()
        };
        let live: Vec<String> = subs
            .into_iter()
            .filter(|d| self.device(d).is_some_and(|d| d.reachable))
            .collect();
        if live.is_empty() {
            return;
        }
        let players = self.inner.desktop.media_players();
        for d in live {
            let before = self
                .inner
                .plugins
                .lock()
                .mpris_sent
                .get(&d)
                .cloned()
                .unwrap_or_default();
            let names = |v: &[MediaPlayer]| v.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
            if names(&before) != names(&players) {
                self.send(
                    &d,
                    "kdeconnect.mpris",
                    json!({ "playerList": names(&players), "supportAlbumArtPayload": false }),
                );
            }
            for m in &players {
                let old = before.iter().find(|b| b.name == m.name);
                // Position moves on its own while playing; only resend on real changes.
                let changed = old.is_none_or(|o| {
                    let mut a = o.clone();
                    a.position_ms = m.position_ms;
                    a != *m || (o.position_ms - m.position_ms).abs() > 5000 && !m.playing
                });
                if changed {
                    self.send(&d, "kdeconnect.mpris", mpris_body(m));
                }
            }
            self.inner
                .plugins
                .lock()
                .mpris_sent
                .insert(d, players.clone());
        }
    }

    // ---------------------------------------------------------------- system volume

    fn on_volume_request(&self, device_id: &str, p: &Packet) {
        let desktop = self.inner.desktop.clone();
        let core = self.clone();
        let device_id = device_id.to_string();
        let p = p.clone();
        self.inner.rt.spawn_blocking(move || {
            if p.bool("requestSinks").unwrap_or(false) {
                let Some(v) = desktop.volume() else { return };
                {
                    let mut ps = core.inner.plugins.lock();
                    ps.volume_subscribers.insert(device_id.clone());
                    ps.volume_sent.insert(device_id.clone(), v);
                }
                core.send(
                    &device_id,
                    "kdeconnect.systemvolume",
                    json!({ "sinkList": [{
                        "name": "default",
                        "description": "Output",
                        "muted": v.muted,
                        "volume": v.level,
                        "maxVolume": 100,
                        "enabled": true,
                    }] }),
                );
                return;
            }
            if desktop.volume().is_none() {
                return;
            }
            let mut changed = false;
            if let Some(level) = p.int("volume") {
                desktop.set_volume(level.clamp(0, 100));
                changed = true;
            }
            if let Some(muted) = p.bool("muted") {
                desktop.set_muted(muted);
                changed = true;
            }
            if changed {
                core.push_volume(&device_id, true);
            }
        });
    }

    fn poll_volume(&self) {
        let subs: Vec<String> = self
            .inner
            .plugins
            .lock()
            .volume_subscribers
            .iter()
            .cloned()
            .collect();
        for d in subs {
            if self.device(&d).is_some_and(|d| d.reachable) {
                self.push_volume(&d, false);
            }
        }
    }

    fn push_volume(&self, device_id: &str, force: bool) {
        let Some(v) = self.inner.desktop.volume() else {
            return;
        };
        let prev = self
            .inner
            .plugins
            .lock()
            .volume_sent
            .insert(device_id.to_string(), v);
        if force || prev != Some(v) {
            self.send(
                device_id,
                "kdeconnect.systemvolume",
                json!({ "name": "default", "volume": v.level, "muted": v.muted }),
            );
        }
    }

    // ---------------------------------------------------------------- remote input

    fn on_mousepad(&self, device_id: &str, p: &Packet) {
        for ev in input_events(p) {
            self.inner.desktop.input(&ev);
        }
        if p.bool("sendAck").unwrap_or(false) {
            let mut body = Value::Object(p.body.clone());
            body["isAck"] = json!(true);
            if let Some(o) = body.as_object_mut() {
                o.remove("sendAck");
            }
            self.send(device_id, "kdeconnect.mousepad.echo", body);
        }
    }

    // ---------------------------------------------------------------- run command

    fn commands_path(&self) -> Option<PathBuf> {
        self.inner
            .config
            .data_dir
            .as_ref()
            .map(|d| d.join("commands.json"))
    }

    /// Commands the phone can run here, by key.
    pub fn commands(&self) -> BTreeMap<String, Command> {
        self.commands_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Replace the command list and tell connected phones.
    pub fn set_commands(&self, commands: &BTreeMap<String, Command>) -> anyhow::Result<()> {
        let path = self
            .commands_path()
            .ok_or_else(|| anyhow!("no data directory"))?;
        std::fs::write(path, serde_json::to_vec_pretty(commands)?)?;
        for d in self.connected_paired() {
            if d.accepts("kdeconnect.runcommand") {
                self.send_command_list(&d.id);
            }
        }
        Ok(())
    }

    /// Add a command; returns its key.
    pub fn add_command(&self, name: &str, command: &str) -> anyhow::Result<String> {
        let mut all = self.commands();
        let key = uuid::Uuid::new_v4().simple().to_string();
        all.insert(
            key.clone(),
            Command {
                name: name.into(),
                command: command.into(),
            },
        );
        self.set_commands(&all)?;
        Ok(key)
    }

    pub fn remove_command(&self, key: &str) -> anyhow::Result<()> {
        let mut all = self.commands();
        all.remove(key);
        self.set_commands(&all)
    }

    fn send_command_list(&self, device_id: &str) {
        let list = serde_json::to_string(&self.commands()).unwrap_or_else(|_| "{}".into());
        self.send(
            device_id,
            "kdeconnect.runcommand",
            json!({ "commandList": list, "canAddCommand": false }),
        );
    }

    fn on_runcommand(&self, device_id: &str, p: &Packet) {
        if p.bool("requestCommandList").unwrap_or(false) {
            self.send_command_list(device_id);
        }
        let Some(key) = p.string("key") else { return };
        let Some(cmd) = self.commands().remove(&key) else {
            self.log(format!("unknown command {key}"));
            return;
        };
        self.log(format!("running command {:?}", cmd.name));
        let shell = if cfg!(windows) {
            ("cmd", "/C")
        } else {
            ("/bin/sh", "-c")
        };
        match std::process::Command::new(shell.0)
            .args([shell.1, &cmd.command])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                // Reap it without blocking the link.
                std::thread::spawn(move || child.wait());
                self.emit(Event::CommandRun {
                    device_id: device_id.into(),
                    name: cmd.name,
                });
            }
            Err(e) => self.log(format!("command {:?} failed: {e}", cmd.name)),
        }
    }

    // ---------------------------------------------------------------- sftp

    /// Ask the phone to start its SFTP server. The answer arrives as `SftpReady`.
    pub fn browse_files(&self, device_id: &str) -> bool {
        self.send(
            device_id,
            "kdeconnect.sftp.request",
            json!({ "startBrowsing": true }),
        )
    }

    fn on_sftp(&self, device_id: &str, p: &Packet) {
        let result = if let Some(err) = p.string("errorMessage") {
            Err(err)
        } else {
            // These end up as arguments to sshfs and in an sftp:// URL, so only
            // accept well-formed values (a user like "-oProxyCommand=…" would
            // otherwise be read by ssh as an option).
            let ip = p.string("ip").filter(|ip| ip.parse::<IpAddr>().is_ok());
            let user = p.string("user").filter(|u| valid_sftp_user(u));
            let path = p
                .string("path")
                .filter(|s| s.starts_with('/') && !s.chars().any(char::is_control))
                .unwrap_or_else(|| "/".into());
            match (ip, p.int("port").and_then(|v| u16::try_from(v).ok()), user) {
                (Some(ip), Some(port), Some(user)) => {
                    let paths = p.string_list("multiPaths");
                    let names = p.string_list("pathNames");
                    Ok(SftpInfo {
                        ip,
                        port,
                        user,
                        password: p.string("password").unwrap_or_default(),
                        path,
                        roots: paths
                            .iter()
                            .enumerate()
                            .map(|(i, path)| {
                                (
                                    path.clone(),
                                    names.get(i).cloned().unwrap_or_else(|| path.clone()),
                                )
                            })
                            .collect(),
                    })
                }
                _ => Err("The phone sent incomplete or invalid connection details.".into()),
            }
        };
        self.emit(Event::SftpReady {
            device_id: device_id.into(),
            result,
        });
    }

    // ---------------------------------------------------------------- battery (ours)

    fn push_battery(&self, device_id: &str) {
        let accepts = self
            .device(device_id)
            .is_some_and(|d| d.accepts("kdeconnect.battery"));
        if !accepts {
            return;
        }
        let Some(b) = self.inner.desktop.battery() else {
            return;
        };
        let prev = self
            .inner
            .plugins
            .lock()
            .battery_sent
            .insert(device_id.to_string(), b.clone());
        if prev.as_ref() != Some(&b) {
            let threshold = i64::from(b.charge <= 15 && !b.charging);
            self.send(
                device_id,
                "kdeconnect.battery",
                json!({ "currentCharge": b.charge, "isCharging": b.charging, "thresholdEvent": threshold }),
            );
        }
    }

    // ---------------------------------------------------------------- MMS attachments

    fn attachments_dir(&self, device_id: &str) -> PathBuf {
        self.inner
            .config
            .data_dir
            .clone()
            .unwrap_or_else(std::env::temp_dir)
            .join("attachments")
            .join(device_id)
    }

    /// Where a downloaded attachment lives, if it has been fetched before.
    pub fn attachment_path(
        &self,
        device_id: &str,
        unique_identifier: &str,
        mime: &str,
    ) -> Option<PathBuf> {
        let p = self
            .attachments_dir(device_id)
            .join(attachment_file_name(unique_identifier, mime));
        p.exists().then_some(p)
    }

    /// Fetch a full-size MMS attachment. Emits `AttachmentReady` (right away if cached).
    pub fn request_attachment(
        &self,
        device_id: &str,
        part_id: i64,
        unique_identifier: &str,
        mime: &str,
    ) -> bool {
        if let Some(path) = self.attachment_path(device_id, unique_identifier, mime) {
            self.emit(Event::AttachmentReady {
                device_id: device_id.into(),
                unique_identifier: unique_identifier.into(),
                path,
            });
            return true;
        }
        self.inner
            .plugins
            .lock()
            .attachment_mime
            .insert(unique_identifier.to_string(), mime.to_string());
        self.send(
            device_id,
            "kdeconnect.sms.request_attachment",
            json!({ "part_id": part_id, "unique_identifier": unique_identifier }),
        )
    }

    fn on_attachment(&self, device_id: &str, addr: SocketAddr, p: &Packet) {
        let Some(uid) = p.string("filename") else {
            return;
        };
        let (Some(port), Some(size)) = (p.payload_port(), p.payload_size) else {
            return;
        };
        let mime = self
            .inner
            .plugins
            .lock()
            .attachment_mime
            .remove(&uid)
            .unwrap_or_default();
        let dir = self.attachments_dir(device_id);
        let dest = dir.join(attachment_file_name(&uid, &mime));
        let core = self.clone();
        let device_id = device_id.to_string();
        self.inner.rt.spawn(async move {
            let r = async {
                tokio::fs::create_dir_all(&dir).await?;
                let bytes = core
                    .download_payload(&device_id, addr.ip(), port, size)
                    .await?;
                tokio::fs::write(&dest, bytes).await?;
                anyhow::Ok(())
            }
            .await;
            match r {
                Ok(()) => core.emit(Event::AttachmentReady {
                    device_id,
                    unique_identifier: uid,
                    path: dest,
                }),
                Err(e) => core.log(format!("attachment download failed: {e:#}")),
            }
        });
    }

    /// Send an SMS/MMS with file attachments (always over KDE Connect).
    pub fn send_mms(
        &self,
        device_id: &str,
        addresses: &[String],
        body: &str,
        files: &[PathBuf],
        sub_id: Option<i64>,
    ) -> anyhow::Result<()> {
        let mut attachments = Vec::new();
        for f in files {
            let data = std::fs::read(f)?;
            if data.len() > 10 * 1024 * 1024 {
                bail!("{} is too large for a text message", f.display());
            }
            attachments.push(json!({
                "fileName": f.file_name().and_then(|n| n.to_str()).unwrap_or("attachment"),
                "base64EncodedFile": base64::engine::general_purpose::STANDARD.encode(&data),
                "mimeType": mime_for(f),
            }));
        }
        let addrs: Vec<Value> = addresses.iter().map(|a| json!({ "address": a })).collect();
        let mut b = json!({ "version": 2, "addresses": addrs, "messageBody": body, "attachments": attachments });
        if let Some(s) = sub_id.filter(|s| *s >= 0) {
            b["subID"] = json!(s);
            b["sub_id"] = json!(s);
        }
        if !self.send(device_id, "kdeconnect.sms.request", b) {
            bail!("device not reachable");
        }
        Ok(())
    }
}

fn mpris_body(m: &MediaPlayer) -> Value {
    let now_playing = match (m.artist.is_empty(), m.title.is_empty()) {
        (false, false) => format!("{} - {}", m.artist, m.title),
        _ => m.title.clone(),
    };
    json!({
        "player": m.name,
        "title": m.title,
        "artist": m.artist,
        "album": m.album,
        "nowPlaying": now_playing,
        "isPlaying": m.playing,
        "pos": m.position_ms,
        "length": m.length_ms,
        "volume": m.volume,
        "canPlay": m.can_play,
        "canPause": m.can_pause,
        "canGoNext": m.can_next,
        "canGoPrevious": m.can_previous,
        "canSeek": m.can_seek,
    })
}

/// Translate a `mousepad.request` into input events.
pub(crate) fn input_events(p: &Packet) -> Vec<InputEvent> {
    let f = |k: &str| p.body.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let b = |k: &str| p.bool(k).unwrap_or(false);
    let mods = Modifiers {
        ctrl: b("ctrl"),
        alt: b("alt"),
        shift: b("shift"),
        meta: b("super"),
    };
    let mut out = Vec::new();
    if let Some(key) = p.string("key").filter(|k| !k.is_empty()) {
        out.push(InputEvent::Text { text: key, mods });
    } else if let Some(key) = p
        .int("specialKey")
        .filter(|k| *k != 0)
        .and_then(SpecialKey::from_code)
    {
        out.push(InputEvent::Key { key, mods });
    } else if b("singleclick") {
        out.push(InputEvent::Click(PointerButton::Left));
    } else if b("doubleclick") {
        out.push(InputEvent::DoubleClick);
    } else if b("middleclick") {
        out.push(InputEvent::Click(PointerButton::Middle));
    } else if b("rightclick") {
        out.push(InputEvent::Click(PointerButton::Right));
    } else if b("backclick") {
        out.push(InputEvent::Click(PointerButton::Back));
    } else if b("forwardclick") {
        out.push(InputEvent::Click(PointerButton::Forward));
    } else if b("singlehold") {
        out.push(InputEvent::Press(PointerButton::Left));
    } else if b("singlerelease") {
        out.push(InputEvent::Release(PointerButton::Left));
    } else {
        let (dx, dy) = (f("dx"), f("dy"));
        if dx != 0.0 || dy != 0.0 {
            out.push(if b("scroll") {
                InputEvent::Scroll { dx, dy }
            } else {
                InputEvent::Move { dx, dy }
            });
        }
    }
    out
}

/// A plain user name: letters, digits, `_`, `-` and `.`, not starting with `-`.
fn valid_sftp_user(u: &str) -> bool {
    !u.is_empty()
        && u.len() <= 64
        && !u.starts_with('-')
        && u.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn bind_payload_listener() -> anyhow::Result<TcpListener> {
    for port in 1739..=1764u16 {
        if let Ok(l) = std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)) {
            l.set_nonblocking(true)?;
            return Ok(TcpListener::from_std(l)?);
        }
    }
    bail!("no free payload port")
}

/// Keep only the last path component and drop characters that are unsafe in file names.
fn sanitize_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = base
        .chars()
        .map(|c| if c.is_control() || c == ':' { '_' } else { c })
        .collect();
    let clean = clean.trim().trim_start_matches('.').to_string();
    if clean.is_empty() {
        "file".into()
    } else {
        clean
    }
}

/// Create an empty `dir/name`, or `dir/name (2).ext` etc. if taken, and return
/// its path. Creating the file claims the name atomically.
fn reserve_path(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let p = Path::new(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = p.extension().and_then(|s| s.to_str());
    for i in 1..10_000 {
        let candidate = match (i, ext) {
            (1, _) => dir.join(name),
            (_, Some(e)) => dir.join(format!("{stem} ({i}).{e}")),
            (_, None) => dir.join(format!("{stem} ({i})")),
        };
        match std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("no free name for {name}"),
    ))
}

fn attachment_file_name(unique_identifier: &str, mime: &str) -> String {
    let base = sanitize_file_name(unique_identifier);
    if Path::new(&base).extension().is_some() {
        return base;
    }
    let ext = match mime {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/heic" => "heic",
        "video/mp4" => "mp4",
        "video/3gpp" => "3gp",
        "audio/mpeg" => "mp3",
        "audio/amr" => "amr",
        "audio/mp4" => "m4a",
        "text/x-vcard" | "text/vcard" => "vcf",
        "text/plain" => "txt",
        _ => return base,
    };
    format!("{base}.{ext}")
}

fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("heic") => "image/heic",
        Some("mp4" | "m4v") => "video/mp4",
        Some("3gp") => "video/3gpp",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("vcf") => "text/x-vcard",
        Some("txt") => "text/plain",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_sanitized() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("C:\\x\\photo.jpg"), "photo.jpg");
        assert_eq!(sanitize_file_name(".hidden"), "hidden");
        assert_eq!(sanitize_file_name(""), "file");
        assert_eq!(sanitize_file_name("a:b"), "a_b");
    }

    #[test]
    fn reserved_paths_are_unique() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        assert_eq!(reserve_path(d, "a.txt").unwrap(), d.join("a.txt"));
        // The first call claimed the name, so the next one gets a new one.
        assert_eq!(reserve_path(d, "a.txt").unwrap(), d.join("a (2).txt"));
        assert_eq!(reserve_path(d, "a.txt").unwrap(), d.join("a (3).txt"));
        assert_eq!(reserve_path(d, "b").unwrap(), d.join("b"));
        assert_eq!(reserve_path(d, "b").unwrap(), d.join("b (2)"));
    }

    #[test]
    fn mousepad_packets() {
        let pk = |v: Value| Packet::new("kdeconnect.mousepad.request", v);
        assert_eq!(
            input_events(&pk(json!({"dx": 3.5, "dy": -1.0}))),
            vec![InputEvent::Move { dx: 3.5, dy: -1.0 }]
        );
        assert_eq!(
            input_events(&pk(json!({"dx": 0.0, "dy": 4.0, "scroll": true}))),
            vec![InputEvent::Scroll { dx: 0.0, dy: 4.0 }]
        );
        assert_eq!(
            input_events(&pk(json!({"singleclick": true}))),
            vec![InputEvent::Click(PointerButton::Left)]
        );
        assert_eq!(
            input_events(&pk(json!({"rightclick": true}))),
            vec![InputEvent::Click(PointerButton::Right)]
        );
        assert_eq!(
            input_events(&pk(json!({"key": "c", "ctrl": true}))),
            vec![InputEvent::Text {
                text: "c".into(),
                mods: Modifiers {
                    ctrl: true,
                    ..Default::default()
                }
            }]
        );
        assert_eq!(
            input_events(&pk(json!({"specialKey": 12}))),
            vec![InputEvent::Key {
                key: SpecialKey::Return,
                mods: Modifiers::default()
            }]
        );
        assert_eq!(
            input_events(&pk(json!({"specialKey": 21}))),
            vec![InputEvent::Key {
                key: SpecialKey::F(1),
                mods: Modifiers::default()
            }]
        );
        assert!(input_events(&pk(json!({}))).is_empty());
    }

    #[test]
    fn sftp_users() {
        assert!(valid_sftp_user("kdeconnect"));
        assert!(valid_sftp_user("u0_a123"));
        assert!(!valid_sftp_user(""));
        assert!(!valid_sftp_user("-oProxyCommand=touch /tmp/x"));
        assert!(!valid_sftp_user("a b"));
        assert!(!valid_sftp_user("a@b"));
    }

    #[test]
    fn attachment_names() {
        assert_eq!(
            attachment_file_name("PART_123", "image/jpeg"),
            "PART_123.jpg"
        );
        assert_eq!(
            attachment_file_name("PART_123.png", "image/jpeg"),
            "PART_123.png"
        );
        assert_eq!(attachment_file_name("x", "application/zip"), "x");
    }
}
