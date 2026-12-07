//! Plugins over loopback: a paired desktop engine and the fake phone exchange
//! clipboard, files, calls, media, volume, input, commands and SFTP details.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::json;
use tandem_core::fakephone::FakePhone;
use tandem_core::*;

async fn wait_for<T>(
    rx: &async_channel::Receiver<Event>,
    mut f: impl FnMut(&Event) -> Option<T>,
) -> T {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let e = rx.recv().await.expect("event channel closed");
            if let Some(t) = f(&e) {
                return t;
            }
        }
    })
    .await
    .expect("timed out waiting for event")
}

async fn poll(mut f: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "condition not met in time"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Records what the engine asked the computer to do.
#[derive(Default)]
struct FakeDesktop {
    clipboard: Mutex<Option<String>>,
    volume: Mutex<Option<Volume>>,
    input: Mutex<Vec<InputEvent>>,
    media: Mutex<Vec<(String, MediaAction)>>,
}

impl Desktop for FakeDesktop {
    fn clipboard(&self) -> Option<String> {
        self.clipboard.lock().clone()
    }
    fn set_clipboard(&self, text: &str) {
        *self.clipboard.lock() = Some(text.into());
    }
    fn volume(&self) -> Option<Volume> {
        *self.volume.lock()
    }
    fn set_volume(&self, level: i64) {
        if let Some(v) = self.volume.lock().as_mut() {
            v.level = level;
        }
    }
    fn set_muted(&self, muted: bool) {
        if let Some(v) = self.volume.lock().as_mut() {
            v.muted = muted;
        }
    }
    fn input(&self, event: &InputEvent) {
        self.input.lock().push(event.clone());
    }
    fn media_players(&self) -> Vec<MediaPlayer> {
        vec![MediaPlayer {
            name: "Music".into(),
            title: "Song".into(),
            playing: true,
            can_pause: true,
            ..Default::default()
        }]
    }
    fn media_control(&self, player: &str, action: MediaAction) {
        self.media.lock().push((player.into(), action));
    }
    fn battery(&self) -> Option<Battery> {
        Some(Battery {
            charge: 42,
            charging: false,
        })
    }
}

struct Rig {
    mac: Core,
    mrx: async_channel::Receiver<Event>,
    phone: Core,
    prx: async_channel::Receiver<Event>,
    sim: Arc<FakePhone>,
    desk: Arc<FakeDesktop>,
    mac_id: String,
    phone_id: String,
    mac_dir: tempfile::TempDir,
    phone_dir: tempfile::TempDir,
}

async fn paired(port: u16) -> Rig {
    let sim = FakePhone::new();
    let phone_dir = tempfile::tempdir().unwrap();
    let mut pcfg = sim.config("Fake Pixel").unwrap();
    pcfg.enable_udp = false;
    pcfg.enable_mdns = false;
    pcfg.tcp_ports = (port, port + 9);
    pcfg.downloads_dir = Some(phone_dir.path().join("Download"));
    let (phone, prx) = Core::start(pcfg).unwrap();

    let desk = Arc::new(FakeDesktop::default());
    *desk.volume.lock() = Some(Volume {
        level: 50,
        muted: false,
    });
    let mac_dir = tempfile::tempdir().unwrap();
    let mcfg = Config {
        identity: Some(tandem_core::identity::Identity::ephemeral("Test Mac", "laptop").unwrap()),
        data_dir: Some(mac_dir.path().to_path_buf()),
        downloads_dir: Some(mac_dir.path().join("Downloads")),
        enable_udp: false,
        enable_mdns: false,
        tcp_ports: (port + 1000, port + 1009),
        sync_settle: Duration::ZERO,
        auto_sync: false,
        desktop: Some(desk.clone()),
        ..Config::default()
    };
    let (mac, mrx) = Core::start(mcfg).unwrap();
    let phone_id = phone.identity().device_id.clone();
    let mac_id = mac.identity().device_id.clone();
    mac.connect_to(
        SocketAddr::from(([127, 0, 0, 1], phone.tcp_port())),
        Some(phone_id.clone()),
    );
    wait_for(&mrx, |e| {
        matches!(e, Event::DeviceChanged(d) if d.id == phone_id && d.reachable).then_some(())
    })
    .await;
    mac.request_pair(&phone_id);
    wait_for(&prx, |e| {
        matches!(e, Event::PairRequested { .. }).then_some(())
    })
    .await;
    phone.accept_pair(&mac_id);
    wait_for(&mrx, |e| matches!(e, Event::Paired { .. }).then_some(())).await;
    Rig {
        mac,
        mrx,
        phone,
        prx,
        sim,
        desk,
        mac_id,
        phone_id,
        mac_dir,
        phone_dir,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn clipboard_both_ways() {
    let r = paired(52716).await;
    // Phone -> computer.
    r.phone.send_clipboard(&r.mac_id, "from the phone");
    let got = wait_for(&r.mrx, |e| match e {
        Event::ClipboardReceived { text, .. } => Some(text.clone()),
        _ => None,
    })
    .await;
    assert_eq!(got, "from the phone");
    poll(|| r.desk.clipboard.lock().as_deref() == Some("from the phone")).await;

    // Computer -> phone, picked up by the clipboard watcher.
    *r.desk.clipboard.lock() = Some("copied on the mac".into());
    let got = wait_for(&r.prx, |e| match e {
        Event::ClipboardReceived { text, .. } => Some(text.clone()),
        _ => None,
    })
    .await;
    assert_eq!(got, "copied on the mac");
}

#[tokio::test(flavor = "multi_thread")]
async fn share_files_links_and_text() {
    let r = paired(53716).await;
    let src = r.phone_dir.path().join("holiday photo.jpg");
    let data: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&src, &data).unwrap();

    // Phone -> computer.
    assert!(r.phone.send_files(&r.mac_id, vec![src.clone()]));
    let path = wait_for(&r.mrx, |e| match e {
        Event::ShareReceived {
            shared: Shared::File { path },
            ..
        } => Some(path.clone()),
        _ => None,
    })
    .await;
    assert_eq!(
        path,
        r.mac_dir.path().join("Downloads").join("holiday photo.jpg")
    );
    assert_eq!(std::fs::read(&path).unwrap(), data);
    poll(|| {
        r.mac
            .transfers()
            .first()
            .is_some_and(|t| t.incoming && t.state == TransferState::Finished)
    })
    .await;

    // Same name again gets a fresh name instead of overwriting.
    r.phone.send_files(&r.mac_id, vec![src.clone()]);
    let path2 = wait_for(&r.mrx, |e| match e {
        Event::ShareReceived {
            shared: Shared::File { path },
            ..
        } => Some(path.clone()),
        _ => None,
    })
    .await;
    assert_eq!(path2.file_name().unwrap(), "holiday photo (2).jpg");

    // Computer -> phone, with progress events.
    let doc = r.mac_dir.path().join("notes.txt");
    std::fs::write(&doc, b"hello phone").unwrap();
    assert!(r.mac.send_files(&r.phone_id, vec![doc]));
    let got = wait_for(&r.prx, |e| match e {
        Event::ShareReceived {
            shared: Shared::File { path },
            ..
        } => Some(path.clone()),
        _ => None,
    })
    .await;
    assert_eq!(std::fs::read(got).unwrap(), b"hello phone");
    poll(|| {
        r.mac
            .transfers()
            .first()
            .is_some_and(|t| !t.incoming && t.state == TransferState::Finished && t.done == 11)
    })
    .await;

    r.phone.share_url(&r.mac_id, "https://kde.org");
    let url = wait_for(&r.mrx, |e| match e {
        Event::ShareReceived {
            shared: Shared::Url(u),
            ..
        } => Some(u.clone()),
        _ => None,
    })
    .await;
    assert_eq!(url, "https://kde.org");
    r.phone.share_text(&r.mac_id, "some text");
    let text = wait_for(&r.mrx, |e| match e {
        Event::ShareReceived {
            shared: Shared::Text(t),
            ..
        } => Some(t.clone()),
        _ => None,
    })
    .await;
    assert_eq!(text, "some text");
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_and_find_my_device() {
    let r = paired(54716).await;
    r.sim.call(&r.phone, &r.mac_id, "ringing", false);
    let call = wait_for(&r.mrx, |e| match e {
        Event::Call { call, .. } => Some(call.clone()),
        _ => None,
    })
    .await;
    assert_eq!(call.state, CallState::Ringing);
    assert_eq!(call.name, "Mom");
    assert_eq!(
        r.mac.current_call(&r.phone_id).unwrap().state,
        CallState::Ringing
    );
    assert!(r.mac.mute_ringer(&r.phone_id));
    poll(|| {
        !r.sim
            .received("kdeconnect.telephony.request_mute")
            .is_empty()
    })
    .await;

    r.sim.call(&r.phone, &r.mac_id, "ringing", true);
    wait_for(&r.mrx, |e| {
        matches!(e, Event::Call { call, .. } if call.state == CallState::Ended).then_some(())
    })
    .await;
    assert!(r.mac.current_call(&r.phone_id).is_none());

    r.phone.find_my_phone(&r.mac_id);
    wait_for(&r.mrx, |e| {
        matches!(e, Event::FindMyDevice { .. }).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn media_control_both_ways() {
    let r = paired(55716).await;
    // The phone's players show up after connecting.
    poll(|| {
        r.mac
            .media_players(&r.phone_id)
            .first()
            .is_some_and(|p| p.title == "Weightless" && p.playing)
    })
    .await;
    r.mac
        .media_control(&r.phone_id, "Spotify", MediaAction::PlayPause);
    poll(|| {
        r.sim
            .received("kdeconnect.mpris.request")
            .iter()
            .any(|p| p.str("action") == Some("PlayPause"))
    })
    .await;
    poll(|| {
        r.mac
            .media_players(&r.phone_id)
            .first()
            .is_some_and(|p| !p.playing)
    })
    .await;

    // The phone controls this computer's players.
    r.phone.send_packet(
        &r.mac_id,
        Packet::new(
            "kdeconnect.mpris.request",
            json!({ "requestPlayerList": true }),
        ),
    );
    poll(|| {
        r.phone
            .media_players(&r.mac_id)
            .iter()
            .any(|p| p.name == "Music")
    })
    .await;
    r.phone.media_control(&r.mac_id, "Music", MediaAction::Next);
    poll(|| {
        r.desk
            .media
            .lock()
            .contains(&("Music".to_string(), MediaAction::Next))
    })
    .await;
    poll(|| {
        r.phone
            .media_players(&r.mac_id)
            .iter()
            .any(|p| p.title == "Song")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn volume_input_and_battery() {
    let r = paired(56716).await;
    r.phone.send_packet(
        &r.mac_id,
        Packet::new(
            "kdeconnect.systemvolume.request",
            json!({ "requestSinks": true }),
        ),
    );
    poll(|| {
        r.sim
            .received("kdeconnect.systemvolume")
            .iter()
            .any(|p| p.body.contains_key("sinkList"))
    })
    .await;
    r.phone.send_packet(
        &r.mac_id,
        Packet::new(
            "kdeconnect.systemvolume.request",
            json!({ "name": "default", "volume": 30 }),
        ),
    );
    poll(|| r.desk.volume.lock().is_some_and(|v| v.level == 30)).await;
    poll(|| {
        r.sim
            .received("kdeconnect.systemvolume")
            .iter()
            .any(|p| p.int("volume") == Some(30))
    })
    .await;

    r.phone.send_packet(
        &r.mac_id,
        Packet::new(
            "kdeconnect.mousepad.request",
            json!({ "dx": 5.0, "dy": 2.0, "sendAck": true }),
        ),
    );
    r.phone.send_packet(
        &r.mac_id,
        Packet::new(
            "kdeconnect.mousepad.request",
            json!({ "key": "a", "shift": true }),
        ),
    );
    poll(|| r.desk.input.lock().len() == 2).await;
    assert_eq!(
        r.desk.input.lock()[0],
        InputEvent::Move { dx: 5.0, dy: 2.0 }
    );
    poll(|| {
        r.sim
            .received("kdeconnect.mousepad.echo")
            .iter()
            .any(|p| p.bool("isAck") == Some(true))
    })
    .await;
    assert!(!r
        .sim
        .received("kdeconnect.mousepad.keyboardstate")
        .is_empty());

    // The computer's battery is pushed on connect.
    poll(|| {
        r.phone
            .device(&r.mac_id)
            .and_then(|d| d.battery)
            .is_some_and(|b| b.charge == 42)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn run_commands() {
    let r = paired(57716).await;
    let marker = r.mac_dir.path().join("ran");
    let key = r
        .mac
        .add_command("Touch", &format!("touch '{}'", marker.display()))
        .unwrap();
    poll(|| {
        r.sim
            .received("kdeconnect.runcommand")
            .iter()
            .any(|p| p.str("commandList").is_some_and(|l| l.contains(&key)))
    })
    .await;
    r.phone.send_packet(
        &r.mac_id,
        Packet::new("kdeconnect.runcommand.request", json!({ "key": key })),
    );
    let name = wait_for(&r.mrx, |e| match e {
        Event::CommandRun { name, .. } => Some(name.clone()),
        _ => None,
    })
    .await;
    assert_eq!(name, "Touch");
    poll(|| marker.exists()).await;
    r.mac.remove_command(&key).unwrap();
    assert!(r.mac.commands().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_and_attachments() {
    let r = paired(58716).await;
    assert!(r.mac.browse_files(&r.phone_id));
    let info = wait_for(&r.mrx, |e| match e {
        Event::SftpReady { result, .. } => Some(result.clone()),
        _ => None,
    })
    .await
    .unwrap();
    assert_eq!(info.user, "kdeconnect");
    assert_eq!(info.roots.len(), 2);
    assert_eq!(info.roots[1].1, "Camera pictures");

    assert!(r
        .mac
        .request_attachment(&r.phone_id, 7, "PART_77", "image/png"));
    let path = wait_for(&r.mrx, |e| match e {
        Event::AttachmentReady { path, .. } => Some(path.clone()),
        _ => None,
    })
    .await;
    assert_eq!(path.extension().unwrap(), "png");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        tandem_core::fakephone::TINY_PNG
    );
    // Cached: answered without asking the phone again.
    let asked = r.sim.received("kdeconnect.sms.request_attachment").len();
    r.mac
        .request_attachment(&r.phone_id, 7, "PART_77", "image/png");
    wait_for(&r.mrx, |e| {
        matches!(e, Event::AttachmentReady { .. }).then_some(())
    })
    .await;
    assert_eq!(
        r.sim.received("kdeconnect.sms.request_attachment").len(),
        asked
    );

    // MMS with an image attachment.
    let img = r.mac_dir.path().join("pic.png");
    std::fs::write(&img, tandem_core::fakephone::TINY_PNG).unwrap();
    r.mac
        .send_mms(&r.phone_id, &["+14155550101".into()], "look", &[img], None)
        .unwrap();
    poll(|| {
        r.sim.received("kdeconnect.sms.request").iter().any(|p| {
            p.body["attachments"][0]["mimeType"] == "image/png"
                && p.body["attachments"][0]["fileName"] == "pic.png"
        })
    })
    .await;
}

/// A payload is only handed to the device it was offered to: someone else on
/// the network who connects to the payload port first gets nothing.
#[tokio::test(flavor = "multi_thread")]
async fn payload_refuses_strangers() {
    use tokio::io::AsyncReadExt;

    let r = paired(59716).await;
    let secret = b"for the phone only".to_vec();
    r.mac
        .send_with_payload(
            &r.phone_id,
            Packet::new("kdeconnect.test.payload", json!({})),
            secret.clone(),
        )
        .unwrap();
    let mut offer = None;
    poll(|| {
        offer = r.sim.received("kdeconnect.test.payload").pop();
        offer.is_some()
    })
    .await;
    let port = offer.unwrap().payload_port().unwrap();

    let stranger = tandem_core::identity::Identity::ephemeral("Stranger", "laptop").unwrap();
    let connector = tokio_rustls::TlsConnector::from(tls::client_config(&stranger).unwrap());
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let mut got = Vec::new();
    if let Ok(mut s) = connector
        .connect(
            rustls::pki_types::ServerName::IpAddress(std::net::IpAddr::from([127, 0, 0, 1]).into()),
            tcp,
        )
        .await
    {
        let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut got)).await;
    }
    assert!(got.is_empty(), "stranger received the payload");
}
