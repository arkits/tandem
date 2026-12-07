//! Two engines talk over loopback: connect, pair, sync SMS/contacts/notifications.

use std::net::SocketAddr;
use std::time::Duration;

use tandem_core::fakephone::FakePhone;
use tandem_core::{Config, Core, Event, PairState};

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

fn desktop(port: u16) -> Config {
    Config {
        identity: Some(tandem_core::identity::Identity::ephemeral("Test Mac", "laptop").unwrap()),
        enable_udp: false,
        enable_mdns: false,
        tcp_ports: (port, port + 9),
        sync_settle: Duration::ZERO,
        ..Config::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pair_and_sync() {
    let phone_sim = FakePhone::new();
    let mut pcfg = phone_sim.config("Fake Pixel").unwrap();
    pcfg.enable_udp = false;
    pcfg.enable_mdns = false;
    pcfg.tcp_ports = (42716, 42725);
    let (phone, prx) = Core::start(pcfg).unwrap();
    let (mac, mrx) = Core::start(desktop(43716)).unwrap();
    let phone_id = phone.identity().device_id.clone();
    let mac_id = mac.identity().device_id.clone();

    // Desktop discovers phone and connects (desktop is TCP client => TLS server).
    mac.connect_to(
        SocketAddr::from(([127, 0, 0, 1], phone.tcp_port())),
        Some(phone_id.clone()),
    );
    wait_for(&mrx, |e| match e {
        Event::DeviceChanged(d) if d.id == phone_id && d.reachable => Some(()),
        _ => None,
    })
    .await;
    let snap = mac.device(&phone_id).unwrap();
    assert_eq!(snap.name, "Fake Pixel");
    assert_eq!(snap.pair_state, PairState::NotPaired);
    assert!(snap.supports_sms());

    // Unpaired: non-pair packets are dropped.
    assert!(mac.ping(&phone_id, None));

    // Pair, with matching verification keys on both sides.
    mac.request_pair(&phone_id);
    let phone_key = wait_for(&prx, |e| match e {
        Event::PairRequested {
            device_id,
            verification_key,
        } if *device_id == mac_id => Some(verification_key.clone()),
        _ => None,
    })
    .await;
    let mac_key = mac.device(&phone_id).unwrap().verification_key.unwrap();
    assert_eq!(phone_key, mac_key);
    phone.accept_pair(&mac_id);
    wait_for(&mrx, |e| {
        matches!(e, Event::Paired { device_id } if *device_id == phone_id).then_some(())
    })
    .await;

    // Auto-sync: conversations + contacts arrive.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let convs = mac.conversations(&phone_id);
        if convs.len() == 5 && convs.iter().any(|c| c.display_name == "Maya Patel") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "sync timed out: {convs:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let convs = mac.conversations(&phone_id);
    assert_eq!(convs[0].display_name, "Maya Patel");
    assert!(convs[0].unread);
    assert_eq!(mac.device(&phone_id).unwrap().battery.unwrap().charge, 76);

    // Thread history, paginated.
    mac.request_thread(&phone_id, 5, None, 20);
    poll(|| mac.thread_len(&phone_id, 5) == 20).await;
    mac.load_older(&phone_id, 5, 20);
    poll(|| mac.thread_len(&phone_id, 5) == 40).await;

    // Notifications with icon payloads. Payload transfers finish in any
    // order, so wait for a specific repliable one rather than the first.
    let n = wait_for(&mrx, |e| match e {
        Event::NotificationPosted { notification, .. }
            if notification.id == "n0" && notification.icon.is_some() =>
        {
            Some(notification.clone())
        }
        _ => None,
    })
    .await;
    assert_eq!(
        n.icon.as_deref().map(|v| v.as_slice()),
        Some(tandem_core::fakephone::TINY_PNG)
    );
    assert!(n.reply_id.is_some());

    // Send an SMS; the phone echoes it back into the thread.
    mac.send_sms(&phone_id, &["+14155550102".into()], "See you Friday", None);
    poll(|| {
        mac.thread(&phone_id, 2)
            .last()
            .is_some_and(|m| m.body == "See you Friday")
    })
    .await;
    assert_eq!(
        mac.thread(&phone_id, 2).last().unwrap().body,
        "See you Friday"
    );

    // Live incoming message.
    phone_sim.receive_sms(&phone, &mac_id, "Here now!");
    let got = wait_for(&mrx, |e| match e {
        Event::SmsReceived { message, .. } => Some(message.clone()),
        _ => None,
    })
    .await;
    assert_eq!(got.body, "Here now!");

    // Unpair from the phone side.
    phone.unpair(&mac_id);
    wait_for(&mrx, |e| matches!(e, Event::Unpaired { .. }).then_some(())).await;
    assert_eq!(
        mac.device(&phone_id).unwrap().pair_state,
        PairState::NotPaired
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnect_requires_pinned_cert() {
    // A paired device that comes back with a different certificate is refused.
    let dir = tempfile::tempdir().unwrap();
    let phone_sim = FakePhone::new();
    let mut pcfg = phone_sim.config("Fake Pixel").unwrap();
    pcfg.enable_udp = false;
    pcfg.enable_mdns = false;
    pcfg.tcp_ports = (44716, 44725);
    let phone_ident = pcfg.identity.clone().unwrap();
    let (phone, prx) = Core::start(pcfg).unwrap();

    let mut mcfg = desktop(45716);
    mcfg.identity = None;
    mcfg.data_dir = Some(dir.path().to_path_buf());
    let (mac, mrx) = Core::start(mcfg).unwrap();
    let phone_id = phone_ident.device_id.clone();
    mac.connect_to(
        SocketAddr::from(([127, 0, 0, 1], phone.tcp_port())),
        Some(phone_id.clone()),
    );
    wait_for(&mrx, |e| {
        matches!(e, Event::DeviceChanged(d) if d.reachable).then_some(())
    })
    .await;
    mac.request_pair(&phone_id);
    wait_for(&prx, |e| {
        matches!(e, Event::PairRequested { .. }).then_some(())
    })
    .await;
    phone.accept_pair(&mac.identity().device_id);
    wait_for(&mrx, |e| matches!(e, Event::Paired { .. }).then_some(())).await;
    assert!(dir.path().join("trusted_devices.json").exists());

    // An impostor with the same device id but a new key.
    let (cert, key) = tandem_core::identity::generate_cert(&phone_id).unwrap();
    let mut impostor_ident = phone_ident.clone();
    impostor_ident.cert_der = cert;
    impostor_ident.key_der = key;
    let impostor_cfg = Config {
        identity: Some(impostor_ident),
        enable_udp: false,
        enable_mdns: false,
        tcp_ports: (46716, 46725),
        ..Config::default()
    };
    let (impostor, _irx) = Core::start(impostor_cfg).unwrap();
    // Impostor dials the mac.
    impostor.connect_to(
        SocketAddr::from(([127, 0, 0, 1], mac.tcp_port())),
        Some(mac.identity().device_id.clone()),
    );
    let log = wait_for(&mrx, |e| match e {
        Event::Log(l) if l.contains("certificate of paired device") => Some(l.clone()),
        _ => None,
    })
    .await;
    assert!(log.contains(&phone_id));
}

#[tokio::test(flavor = "multi_thread")]
async fn history_persists_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let phone_sim = FakePhone::new();
    let mut pcfg = phone_sim.config("Fake Pixel").unwrap();
    pcfg.enable_udp = false;
    pcfg.enable_mdns = false;
    pcfg.tcp_ports = (47716, 47725);
    let (phone, prx) = Core::start(pcfg).unwrap();
    let phone_id = phone.identity().device_id.clone();

    let cfg = |port| Config {
        data_dir: Some(dir.path().to_path_buf()),
        enable_udp: false,
        enable_mdns: false,
        tcp_ports: (port, port + 9),
        ..Config::default()
    };
    {
        let (mac, mrx) = Core::start(cfg(48716)).unwrap();
        mac.connect_to(
            SocketAddr::from(([127, 0, 0, 1], phone.tcp_port())),
            Some(phone_id.clone()),
        );
        wait_for(&mrx, |e| {
            matches!(e, Event::DeviceChanged(d) if d.reachable).then_some(())
        })
        .await;
        mac.request_pair(&phone_id);
        wait_for(&prx, |e| {
            matches!(e, Event::PairRequested { .. }).then_some(())
        })
        .await;
        phone.accept_pair(&mac.identity().device_id);
        poll(|| mac.conversations(&phone_id).len() == 5 && mac.contacts(&phone_id).len() == 4)
            .await;
    }
    // A second engine on the same data dir sees the history before connecting.
    let (mac2, _rx2) = Core::start(cfg(49716)).unwrap();
    let convs = mac2.conversations(&phone_id);
    assert_eq!(convs.len(), 5);
    assert_eq!(convs[0].display_name, "Maya Patel");
    assert_eq!(mac2.contacts(&phone_id).len(), 4);
    assert!(!mac2.device(&phone_id).unwrap().reachable);
}
