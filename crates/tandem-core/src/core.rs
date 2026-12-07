//! The engine: discovery, links, pairing and plugin packet handling.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio_rustls::{TlsAcceptor, TlsConnector};

#[path = "gm.rs"]
mod gm;
#[path = "plugins.rs"]
mod plugins;

use crate::contacts::parse_vcard;
use crate::db::Db;
use crate::desktop::{Desktop, NoDesktop};
use crate::identity::{is_valid_device_id, Identity};
use crate::model::*;
use crate::packet::{now_secs, Packet, PROTOCOL_VERSION};
use crate::sms::{ContactBook, MessageStore};
use crate::store::{TrustStore, TrustedDevice};
use crate::tls;

pub const UDP_PORT: u16 = 1716;
pub const MIN_TCP_PORT: u16 = 1716;
pub const MAX_TCP_PORT: u16 = 1764;
const PAIR_TIMEOUT: Duration = Duration::from_secs(30);
const ALLOWED_CLOCK_SKEW_SECS: i64 = 1800;
const MAX_PACKET_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PAYLOAD_BYTES: i64 = 64 * 1024 * 1024;
const MDNS_SERVICE: &str = "_kdeconnect._udp.local.";

/// A handler that sees every packet from a paired device before the built-in plugins.
/// Return `true` to mark the packet as handled. Used by the fake phone.
pub type PacketHook = Arc<dyn Fn(&Core, &str, &Packet) -> bool + Send + Sync>;

pub struct Config {
    /// Where identity and trusted devices are stored. `None` keeps everything in memory.
    pub data_dir: Option<PathBuf>,
    /// Overrides the identity (tests, fake peers).
    pub identity: Option<Identity>,
    pub name: Option<String>,
    pub device_type: Option<String>,
    pub udp_port: u16,
    pub tcp_ports: (u16, u16),
    pub enable_udp: bool,
    pub enable_mdns: bool,
    /// Request battery, notifications, contacts and conversations when a paired device connects.
    pub auto_sync: bool,
    pub incoming_capabilities: Vec<String>,
    pub outgoing_capabilities: Vec<String>,
    pub hook: Option<PacketHook>,
    /// After connecting, messages that arrive within this window are treated as
    /// catch-up sync, not live messages (no `SmsReceived`).
    pub sync_settle: Duration,
    /// Path to the `tandem-gm` helper (Google Messages / RCS). Defaults to
    /// `$TANDEM_GM_BIN` or `tandem-gm` next to the executable.
    pub gm_binary: Option<PathBuf>,
    /// Run the helper with sample data instead of contacting Google.
    pub gm_fake: bool,
    /// The computer's clipboard, volume, input and media (see `desktop.rs`).
    pub desktop: Option<Arc<dyn Desktop>>,
    /// Where files from phones are saved. Defaults to the Downloads folder.
    pub downloads_dir: Option<PathBuf>,
}

pub fn desktop_incoming_capabilities() -> Vec<String> {
    [
        "kdeconnect.ping",
        "kdeconnect.battery",
        "kdeconnect.connectivity_report",
        "kdeconnect.notification",
        "kdeconnect.sms.messages",
        "kdeconnect.sms.attachment_file",
        "kdeconnect.contacts.response_uids_timestamps",
        "kdeconnect.contacts.response_vcards",
        "kdeconnect.clipboard",
        "kdeconnect.clipboard.connect",
        "kdeconnect.share.request",
        "kdeconnect.share.request.update",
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
    .to_vec()
}

pub fn desktop_outgoing_capabilities() -> Vec<String> {
    [
        "kdeconnect.ping",
        "kdeconnect.battery.request",
        "kdeconnect.connectivity_report.request",
        "kdeconnect.findmyphone.request",
        "kdeconnect.notification.request",
        "kdeconnect.notification.reply",
        "kdeconnect.notification.action",
        "kdeconnect.sms.request",
        "kdeconnect.sms.request_conversations",
        "kdeconnect.sms.request_conversation",
        "kdeconnect.sms.request_attachment",
        "kdeconnect.contacts.request_all_uids_timestamps",
        "kdeconnect.contacts.request_vcards_by_uid",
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
    .to_vec()
}

impl Default for Config {
    fn default() -> Self {
        Config {
            data_dir: None,
            identity: None,
            name: None,
            device_type: None,
            udp_port: UDP_PORT,
            tcp_ports: (MIN_TCP_PORT, MAX_TCP_PORT),
            enable_udp: true,
            enable_mdns: true,
            auto_sync: true,
            incoming_capabilities: desktop_incoming_capabilities(),
            outgoing_capabilities: desktop_outgoing_capabilities(),
            hook: None,
            sync_settle: Duration::from_secs(10),
            gm_binary: None,
            gm_fake: false,
            desktop: None,
            downloads_dir: None,
        }
    }
}

impl Config {
    pub fn default_data_dir() -> Option<PathBuf> {
        directories::ProjectDirs::from("dev", "Tandem", "Tandem")
            .map(|d| d.data_dir().to_path_buf())
    }
}

trait AsyncIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncIo for T {}

struct Link {
    id: u64,
    tx: mpsc::UnboundedSender<Packet>,
    addr: SocketAddr,
}

struct Dev {
    id: String,
    name: String,
    device_type: String,
    protocol_version: i64,
    incoming: Vec<String>,
    outgoing: Vec<String>,
    link: Option<Link>,
    cert_der: Vec<u8>,
    pair_state: PairState,
    pair_timestamp: i64,
    /// Bumped on every pairing attempt, so a stale timeout can't cancel a newer one.
    pair_gen: u64,
    battery: Option<Battery>,
    signal: Option<(i64, String)>,
    messages: MessageStore,
    contacts: ContactBook,
    notifications: Vec<PhoneNotification>,
    /// Phone-side contact timestamps from the last uid listing.
    contact_ts: HashMap<String, i64>,
    /// When the initial sync for the current link was requested.
    synced_at: Option<std::time::Instant>,
}

impl Dev {
    fn new(id: &str) -> Self {
        Dev {
            id: id.to_string(),
            name: String::new(),
            device_type: "phone".into(),
            protocol_version: PROTOCOL_VERSION,
            incoming: vec![],
            outgoing: vec![],
            link: None,
            cert_der: vec![],
            pair_state: PairState::NotPaired,
            pair_timestamp: 0,
            pair_gen: 0,
            battery: None,
            signal: None,
            messages: MessageStore::default(),
            contacts: ContactBook::default(),
            notifications: vec![],
            contact_ts: HashMap::new(),
            synced_at: None,
        }
    }
}

struct State {
    devices: HashMap<String, Dev>,
    trust: TrustStore,
    connecting: HashSet<String>,
    /// Addresses learned from mDNS/UDP, for unicast re-discovery.
    known_addrs: HashMap<String, SocketAddr>,
}

struct Inner {
    identity: Identity,
    config: Config,
    rt: tokio::runtime::Handle,
    state: Mutex<State>,
    events: async_channel::Sender<Event>,
    server_tls: Arc<rustls::ServerConfig>,
    client_tls: Arc<rustls::ClientConfig>,
    tcp_port: AtomicU16,
    next_link: AtomicU64,
    udp: Mutex<Option<Arc<UdpSocket>>>,
    mdns: Mutex<Option<mdns_sd::ServiceDaemon>>,
    db: Option<Db>,
    gm: Mutex<gm::Gm>,
    desktop: Arc<dyn Desktop>,
    plugins: Mutex<plugins::PluginState>,
}

/// Cheap to clone handle to the engine. All methods are non-blocking.
#[derive(Clone)]
pub struct Core {
    inner: Arc<Inner>,
}

impl Core {
    /// Start the engine. Uses the current tokio runtime if there is one,
    /// otherwise spawns a runtime on a background thread.
    pub fn start(mut config: Config) -> anyhow::Result<(Core, async_channel::Receiver<Event>)> {
        let rt = match tokio::runtime::Handle::try_current() {
            Ok(h) => h,
            Err(_) => {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .thread_name("tandem-core")
                    .build()?;
                let handle = rt.handle().clone();
                std::thread::Builder::new()
                    .name("tandem-runtime".into())
                    .spawn(move || rt.block_on(std::future::pending::<()>()))?;
                handle
            }
        };
        let _guard = rt.enter();

        let (default_name, default_type) = crate::identity::default_name_and_type();
        let identity = match config.identity.take() {
            Some(i) => i,
            None => {
                let dir = config
                    .data_dir
                    .clone()
                    .ok_or_else(|| anyhow!("either data_dir or identity is required"))?;
                Identity::load_or_create(
                    &dir,
                    config.name.as_deref().unwrap_or(&default_name),
                    config.device_type.as_deref().unwrap_or(&default_type),
                )?
            }
        };
        let trust = TrustStore::load(
            config
                .data_dir
                .as_ref()
                .map(|d| d.join("trusted_devices.json")),
        );

        let (tx, rx) = async_channel::unbounded();
        let mut devices = HashMap::new();
        for (id, t) in &trust.devices {
            let mut d = Dev::new(id);
            d.name = t.name.clone();
            d.device_type = t.device_type.clone();
            d.protocol_version = t.protocol_version;
            d.cert_der = t.cert_der();
            d.pair_state = PairState::Paired;
            devices.insert(id.clone(), d);
        }

        let db = match &config.data_dir {
            Some(dir) => match Db::open(&dir.join("tandem.db")) {
                Ok(db) => Some(db),
                Err(e) => {
                    tracing::warn!("message cache unavailable: {e:#}");
                    None
                }
            },
            None => None,
        };
        if let Some(db) = &db {
            for (id, d) in devices.iter_mut() {
                if let Ok(msgs) = db.load_messages(id) {
                    d.messages.insert(msgs);
                }
                if let Ok(contacts) = db.load_contacts(id) {
                    for (c, ts) in contacts {
                        d.contact_ts.insert(c.uid.clone(), ts);
                        d.contacts.insert(c);
                    }
                }
            }
        }

        let desktop = config
            .desktop
            .clone()
            .unwrap_or_else(|| Arc::new(NoDesktop));
        let inner = Arc::new(Inner {
            server_tls: tls::server_config(&identity)?,
            client_tls: tls::client_config(&identity)?,
            identity,
            rt: rt.clone(),
            state: Mutex::new(State {
                devices,
                trust,
                connecting: HashSet::new(),
                known_addrs: HashMap::new(),
            }),
            events: tx,
            tcp_port: AtomicU16::new(0),
            next_link: AtomicU64::new(1),
            udp: Mutex::new(None),
            mdns: Mutex::new(None),
            db,
            config,
            gm: Mutex::new(gm::Gm::default()),
            desktop,
            plugins: Mutex::new(plugins::PluginState::default()),
        });
        let core = Core { inner };

        // TCP listener on the first free port of the range.
        let (lo, hi) = core.inner.config.tcp_ports;
        let mut listener = None;
        for port in lo..=hi {
            if let Ok(l) = std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)) {
                l.set_nonblocking(true)?;
                listener = Some(TcpListener::from_std(l)?);
                break;
            }
        }
        let listener = listener.ok_or_else(|| anyhow!("no free TCP port in {lo}-{hi}"))?;
        let port = listener.local_addr()?.port();
        core.inner.tcp_port.store(port, Ordering::SeqCst);
        tracing::info!(device_id = %core.inner.identity.device_id, port, "listening");
        rt.spawn(core.clone().accept_loop(listener));

        if core.inner.config.enable_udp {
            match bind_udp(core.inner.config.udp_port) {
                Ok(sock) => {
                    let sock = Arc::new(sock);
                    *core.inner.udp.lock() = Some(sock.clone());
                    rt.spawn(core.clone().udp_loop(sock));
                    rt.spawn(core.clone().broadcast_loop());
                }
                Err(e) => core.log(format!("UDP discovery unavailable: {e}")),
            }
        }
        if core.inner.config.enable_mdns {
            if let Err(e) = core.start_mdns(port) {
                core.log(format!("mDNS unavailable: {e}"));
            }
        }

        core.start_gm();
        rt.spawn(core.clone().plugins_loop());

        // Announce known paired devices so UIs can list them right away.
        for snap in core.devices() {
            core.emit(Event::DeviceChanged(snap));
        }
        Ok((core, rx))
    }

    pub fn identity(&self) -> &Identity {
        &self.inner.identity
    }

    pub fn tcp_port(&self) -> u16 {
        self.inner.tcp_port.load(Ordering::SeqCst)
    }

    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.inner.rt
    }

    fn emit(&self, e: Event) {
        let _ = self.inner.events.try_send(e);
    }

    fn log(&self, msg: impl Into<String>) {
        let msg = msg.into();
        tracing::debug!("{msg}");
        self.emit(Event::Log(msg));
    }

    // ---------------------------------------------------------------- discovery

    fn udp_identity(&self) -> Packet {
        let id = &self.inner.identity;
        Packet::new(
            "kdeconnect.identity",
            json!({
                "deviceId": id.device_id,
                "deviceName": id.name,
                "deviceType": id.device_type,
                "protocolVersion": PROTOCOL_VERSION,
                "tcpPort": self.tcp_port(),
            }),
        )
    }

    fn full_identity(&self) -> Packet {
        let id = &self.inner.identity;
        Packet::new(
            "kdeconnect.identity",
            json!({
                "deviceId": id.device_id,
                "deviceName": id.name,
                "deviceType": id.device_type,
                "protocolVersion": PROTOCOL_VERSION,
                "incomingCapabilities": self.inner.config.incoming_capabilities,
                "outgoingCapabilities": self.inner.config.outgoing_capabilities,
            }),
        )
    }

    /// Broadcast our identity and poke every address we know about.
    pub fn refresh_discovery(&self) {
        let Some(sock) = self.inner.udp.lock().clone() else {
            return;
        };
        let line = self.udp_identity().to_line();
        let port = self.inner.config.udp_port;
        let targets: Vec<SocketAddr> = {
            let st = self.inner.state.lock();
            st.known_addrs
                .values()
                .map(|a| SocketAddr::new(a.ip(), port))
                .collect()
        };
        self.inner.rt.spawn(async move {
            let _ = sock.send_to(&line, (Ipv4Addr::BROADCAST, port)).await;
            for t in targets {
                let _ = sock.send_to(&line, t).await;
            }
        });
    }

    async fn broadcast_loop(self) {
        self.refresh_discovery();
        loop {
            tokio::time::sleep(Duration::from_secs(120)).await;
            // Android re-dials on every broadcast; only announce when a paired
            // device is missing or nothing is connected yet.
            let needed = {
                let st = self.inner.state.lock();
                st.devices.values().all(|d| d.link.is_none())
                    || st
                        .devices
                        .values()
                        .any(|d| d.pair_state == PairState::Paired && d.link.is_none())
            };
            if needed {
                self.refresh_discovery();
            }
        }
    }

    async fn udp_loop(self, sock: Arc<UdpSocket>) {
        let mut buf = vec![0u8; 65536];
        loop {
            let (n, from) = match sock.recv_from(&mut buf).await {
                Ok(x) => x,
                Err(e) => {
                    tracing::warn!("udp recv: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            let Ok(p) = Packet::parse(&buf[..n]) else {
                continue;
            };
            if p.kind != "kdeconnect.identity" {
                continue;
            }
            let Some(id) = p.string("deviceId") else {
                continue;
            };
            if id == self.inner.identity.device_id || !is_valid_device_id(&id) {
                continue;
            }
            if p.int("protocolVersion").unwrap_or(0) < 8 {
                continue;
            }
            let Some(port) = p.int("tcpPort").and_then(|p| u16::try_from(p).ok()) else {
                continue;
            };
            self.connect_to(SocketAddr::new(from.ip(), port), Some(id));
        }
    }

    fn start_mdns(&self, port: u16) -> anyhow::Result<()> {
        let daemon = mdns_sd::ServiceDaemon::new()?;
        let id = &self.inner.identity;
        let props = [
            ("id", id.device_id.as_str()),
            ("name", id.name.as_str()),
            ("type", id.device_type.as_str()),
            ("protocol", "8"),
        ];
        let info = mdns_sd::ServiceInfo::new(
            MDNS_SERVICE,
            &id.device_id,
            &format!("{}.local.", id.device_id),
            "",
            port,
            &props[..],
        )?
        .enable_addr_auto();
        daemon.register(info)?;
        let rx = daemon.browse(MDNS_SERVICE)?;
        *self.inner.mdns.lock() = Some(daemon);
        let core = self.clone();
        self.inner.rt.spawn(async move {
            while let Ok(ev) = rx.recv_async().await {
                if let mdns_sd::ServiceEvent::ServiceResolved(svc) = ev {
                    let Some(peer) = svc.get_property_val_str("id").map(str::to_string) else {
                        continue;
                    };
                    if peer == core.inner.identity.device_id || !is_valid_device_id(&peer) {
                        continue;
                    }
                    let proto: i64 = svc
                        .get_property_val_str("protocol")
                        .and_then(|p| p.parse().ok())
                        .unwrap_or(0);
                    if proto < 8 {
                        continue;
                    }
                    if let Some(ip) = svc.get_addresses_v4().into_iter().next() {
                        core.connect_to(
                            SocketAddr::new(IpAddr::V4(ip), svc.get_port()),
                            Some(peer),
                        );
                    }
                }
            }
        });
        Ok(())
    }

    // ---------------------------------------------------------------- links

    /// Open a connection to a peer (from discovery or a manually entered address).
    pub fn connect_to(&self, addr: SocketAddr, device_id: Option<String>) {
        if let Some(id) = &device_id {
            let mut st = self.inner.state.lock();
            st.known_addrs.insert(id.clone(), addr);
            let connected = st.devices.get(id).is_some_and(|d| d.link.is_some());
            if connected || !st.connecting.insert(id.clone()) {
                return;
            }
        }
        let core = self.clone();
        self.inner.rt.spawn(async move {
            let mut r = core.connect_outgoing(addr, device_id.as_deref()).await;
            if r.is_err() {
                // Android rate-limits connections per IP for 1s; the peer may also be
                // dialing us at the same moment. Retry once if still not connected.
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let connected = device_id.as_ref().is_some_and(|id| {
                    core.inner
                        .state
                        .lock()
                        .devices
                        .get(id)
                        .is_some_and(|d| d.link.is_some())
                });
                if !connected {
                    r = core.connect_outgoing(addr, device_id.as_deref()).await;
                } else {
                    r = Ok(());
                }
            }
            if let Some(id) = &device_id {
                core.inner.state.lock().connecting.remove(id);
            }
            if let Err(e) = r {
                core.log(format!("connect to {addr} failed: {e:#}"));
            }
        });
    }

    async fn connect_outgoing(
        &self,
        addr: SocketAddr,
        expected: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
            .await
            .context("connect timeout")??;
        tcp.set_nodelay(true).ok();
        // The plaintext hello names who we expect to reach.
        let id = &self.inner.identity;
        let mut body = json!({
            "deviceId": id.device_id,
            "deviceName": id.name,
            "deviceType": id.device_type,
            "protocolVersion": PROTOCOL_VERSION,
        });
        if let Some(target) = expected {
            body["targetDeviceId"] = json!(target);
            body["targetProtocolVersion"] = json!(PROTOCOL_VERSION);
        }
        tcp.write_all(&Packet::new("kdeconnect.identity", body).to_line())
            .await?;

        // Inverted roles: the TCP client is the TLS server.
        let acceptor = TlsAcceptor::from(self.inner.server_tls.clone());
        let tls = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp))
            .await
            .context("TLS timeout")??;
        let cert = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|c| c.first())
            .map(|c| c.to_vec())
            .ok_or_else(|| anyhow!("peer sent no certificate"))?;
        let peer_id = tls::cert_common_name(&cert)?;
        if let Some(e) = expected {
            if e != peer_id {
                bail!("certificate is for {peer_id}, expected {e}");
            }
        }
        self.finish_link(Box::new(tls), addr, peer_id, PROTOCOL_VERSION, cert)
            .await
    }

    async fn accept_loop(self, listener: TcpListener) {
        loop {
            match listener.accept().await {
                Ok((tcp, addr)) => {
                    let core = self.clone();
                    self.inner.rt.spawn(async move {
                        if let Err(e) = core.handle_incoming(tcp, addr).await {
                            core.log(format!("incoming from {addr} failed: {e:#}"));
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!("accept: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }

    async fn handle_incoming(&self, mut tcp: TcpStream, addr: SocketAddr) -> anyhow::Result<()> {
        tcp.set_nodelay(true).ok();
        let line =
            tokio::time::timeout(Duration::from_secs(5), read_plain_line(&mut tcp, 16 * 1024))
                .await
                .context("identity timeout")??;
        let hello = Packet::parse(&line)?;
        if hello.kind != "kdeconnect.identity" {
            bail!("expected identity, got {}", hello.kind);
        }
        let peer_id = hello.string("deviceId").unwrap_or_default();
        if !is_valid_device_id(&peer_id) || peer_id == self.inner.identity.device_id {
            bail!("invalid device id {peer_id:?}");
        }
        if let Some(target) = hello.str("targetDeviceId") {
            if target != self.inner.identity.device_id {
                bail!("connection meant for {target}");
            }
        }
        let pv = hello.int("protocolVersion").unwrap_or(0);
        if pv < 8 {
            bail!("protocol version {pv} is too old");
        }
        {
            let st = self.inner.state.lock();
            if let Some(t) = st.trust.devices.get(&peer_id) {
                if t.protocol_version > pv {
                    bail!("refusing protocol downgrade from {}", t.protocol_version);
                }
            }
        }
        let connector = TlsConnector::from(self.inner.client_tls.clone());
        let name = rustls::pki_types::ServerName::IpAddress(addr.ip().into());
        let tls = tokio::time::timeout(Duration::from_secs(10), connector.connect(name, tcp))
            .await
            .context("TLS timeout")??;
        let cert = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|c| c.first())
            .map(|c| c.to_vec())
            .ok_or_else(|| anyhow!("peer sent no certificate"))?;
        self.finish_link(Box::new(tls), addr, peer_id, pv, cert)
            .await
    }

    async fn finish_link(
        &self,
        stream: Box<dyn AsyncIo>,
        addr: SocketAddr,
        peer_id: String,
        pv: i64,
        cert: Vec<u8>,
    ) -> anyhow::Result<()> {
        let cn = tls::cert_common_name(&cert)?;
        if cn != peer_id {
            bail!("certificate CN {cn} does not match device id {peer_id}");
        }
        let trusted = self.inner.state.lock().trust.devices.get(&peer_id).cloned();
        if let Some(t) = &trusted {
            if t.cert_der() != cert {
                bail!(
                    "certificate of paired device {peer_id} changed; refusing (unpair to re-pair)"
                );
            }
        }

        let (r, mut w) = tokio::io::split(stream);
        let mut reader = BufReader::new(r);
        w.write_all(&self.full_identity().to_line()).await?;
        let line = tokio::time::timeout(Duration::from_secs(10), read_line(&mut reader, 64 * 1024))
            .await
            .context("encrypted identity timeout")??
            .ok_or_else(|| anyhow!("closed before identity"))?;
        let ident = Packet::parse(&line)?;
        if ident.kind != "kdeconnect.identity"
            || ident.string("deviceId").as_deref() != Some(&peer_id)
        {
            bail!("encrypted identity does not match");
        }
        let their_pv = ident.int("protocolVersion").unwrap_or(0);
        if their_pv != pv && pv != PROTOCOL_VERSION {
            bail!("protocol version changed mid-handshake");
        }

        let (tx, mut rx) = mpsc::unbounded_channel::<Packet>();
        let link_id = self.inner.next_link.fetch_add(1, Ordering::SeqCst);
        let paired_now;
        {
            let mut st = self.inner.state.lock();
            st.known_addrs.insert(peer_id.clone(), addr);
            let is_trusted = st.trust.devices.contains_key(&peer_id);
            let dev = st
                .devices
                .entry(peer_id.clone())
                .or_insert_with(|| Dev::new(&peer_id));
            dev.name =
                crate::identity::filter_name(&ident.string("deviceName").unwrap_or_default());
            if dev.name.is_empty() {
                dev.name = peer_id.clone();
            }
            dev.device_type = ident.string("deviceType").unwrap_or_else(|| "phone".into());
            dev.protocol_version = their_pv;
            dev.incoming = ident.string_list("incomingCapabilities");
            dev.outgoing = ident.string_list("outgoingCapabilities");
            dev.cert_der = cert.clone();
            dev.link = Some(Link {
                id: link_id,
                tx,
                addr,
            });
            dev.pair_state = if is_trusted {
                PairState::Paired
            } else {
                PairState::NotPaired
            };
            paired_now = is_trusted;
            if let Some(t) = st.trust.devices.get_mut(&peer_id) {
                t.last_address = Some(addr.ip().to_string());
            }
        }
        self.log(format!("connected to {peer_id} at {addr}"));
        self.emit_device(&peer_id);

        // Writer.
        self.inner.rt.spawn(async move {
            while let Some(p) = rx.recv().await {
                if w.write_all(&p.to_line()).await.is_err() {
                    break;
                }
            }
            let _ = w.shutdown().await;
        });

        if paired_now {
            self.on_paired_connected(&peer_id);
        }

        // Reader.
        loop {
            match read_line(&mut reader, MAX_PACKET_BYTES).await {
                Ok(Some(line)) => match Packet::parse(&line) {
                    Ok(p) => self.handle_packet(&peer_id, addr, p),
                    Err(e) => self.log(format!("bad packet from {peer_id}: {e}")),
                },
                Ok(None) => break,
                Err(e) => {
                    self.log(format!("link to {peer_id} broke: {e}"));
                    break;
                }
            }
        }

        let was_current = {
            let mut st = self.inner.state.lock();
            match st.devices.get_mut(&peer_id) {
                Some(d) if d.link.as_ref().is_some_and(|l| l.id == link_id) => {
                    d.link = None;
                    if matches!(
                        d.pair_state,
                        PairState::Requested | PairState::RequestedByPeer
                    ) {
                        d.pair_state = PairState::NotPaired;
                    }
                    true
                }
                _ => false,
            }
        };
        if !was_current {
            // Replaced by a newer link to the same device.
            return Ok(());
        }
        self.log(format!("disconnected from {peer_id}"));
        self.emit_device(&peer_id);
        Ok(())
    }

    // ---------------------------------------------------------------- packets

    /// Send a packet to a connected device. Returns false if it is not reachable.
    pub fn send_packet(&self, device_id: &str, p: Packet) -> bool {
        let st = self.inner.state.lock();
        st.devices
            .get(device_id)
            .and_then(|d| d.link.as_ref())
            .is_some_and(|l| l.tx.send(p).is_ok())
    }

    fn send(&self, device_id: &str, kind: &str, body: Value) -> bool {
        self.send_packet(device_id, Packet::new(kind, body))
    }

    fn is_paired(&self, device_id: &str) -> bool {
        self.inner
            .state
            .lock()
            .devices
            .get(device_id)
            .is_some_and(|d| d.pair_state == PairState::Paired)
    }

    fn handle_packet(&self, device_id: &str, addr: SocketAddr, p: Packet) {
        tracing::trace!(device_id, kind = %p.kind, "packet");
        if p.kind == "kdeconnect.pair" {
            self.handle_pair(device_id, &p);
            return;
        }
        if !self.is_paired(device_id) {
            self.log(format!("ignoring {} from unpaired {device_id}", p.kind));
            return;
        }
        if let Some(hook) = self.inner.config.hook.clone() {
            if hook(self, device_id, &p) {
                return;
            }
        }
        match p.kind.as_str() {
            "kdeconnect.ping" => self.emit(Event::Ping {
                device_id: device_id.into(),
                message: p.string("message"),
            }),
            "kdeconnect.battery" => {
                let b = Battery {
                    charge: p.int("currentCharge").unwrap_or(-1),
                    charging: p.bool("isCharging").unwrap_or(false),
                };
                self.with_dev(device_id, |d| d.battery = Some(b));
                self.emit_device(device_id);
            }
            "kdeconnect.connectivity_report" => {
                let sig = p
                    .body
                    .get("signalStrengths")
                    .and_then(Value::as_object)
                    .and_then(|m| m.values().next())
                    .map(|v| {
                        (
                            v.get("signalStrength")
                                .and_then(crate::packet::value_to_i64)
                                .unwrap_or(0),
                            v.get("networkType")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                        )
                    });
                self.with_dev(device_id, |d| d.signal = sig);
                self.emit_device(device_id);
            }
            "kdeconnect.sms.messages" => self.handle_sms(device_id, &p),
            "kdeconnect.contacts.response_uids_timestamps" => {
                // Only fetch vCards that are new or changed since our cache.
                let uids = p.string_list("uids");
                let listed: HashMap<String, i64> = uids
                    .iter()
                    .map(|u| (u.clone(), p.int(u).unwrap_or(0)))
                    .collect();
                let (wanted, removed) = self
                    .with_dev(device_id, |d| {
                        let wanted: Vec<String> = listed
                            .iter()
                            .filter(|(u, ts)| {
                                d.contact_ts.get(*u) != Some(ts)
                                    || !d.contacts.contacts.contains_key(*u)
                            })
                            .map(|(u, _)| u.clone())
                            .collect();
                        let removed: Vec<String> = d
                            .contact_ts
                            .keys()
                            .filter(|u| !listed.contains_key(*u))
                            .cloned()
                            .collect();
                        for u in &removed {
                            d.contacts.remove(u);
                        }
                        d.contact_ts.retain(|u, _| listed.contains_key(u));
                        for (u, ts) in &listed {
                            d.contact_ts.entry(u.clone()).or_insert(*ts);
                        }
                        (wanted, removed)
                    })
                    .unwrap_or_default();
                if let Some(db) = &self.inner.db {
                    let _ = db.delete_contacts(device_id, &removed);
                }
                self.log(format!(
                    "contacts: {} listed, {} to fetch, {} removed",
                    listed.len(),
                    wanted.len(),
                    removed.len()
                ));
                if !wanted.is_empty() {
                    // Remember the new timestamps for when the vCards arrive.
                    self.with_dev(device_id, |d| {
                        for u in &wanted {
                            d.contact_ts.insert(u.clone(), listed[u]);
                        }
                    });
                    self.send(
                        device_id,
                        "kdeconnect.contacts.request_vcards_by_uid",
                        json!({ "uids": wanted }),
                    );
                }
            }
            "kdeconnect.contacts.response_vcards" => {
                let contacts: Vec<Contact> = p
                    .string_list("uids")
                    .iter()
                    .filter_map(|uid| p.str(uid).map(|v| parse_vcard(uid, v)))
                    .collect();
                let n = contacts.len();
                let rows = self
                    .with_dev(device_id, |d| {
                        let rows: Vec<(Contact, i64)> = contacts
                            .iter()
                            .map(|c| (c.clone(), d.contact_ts.get(&c.uid).copied().unwrap_or(0)))
                            .collect();
                        for c in contacts {
                            d.contacts.insert(c);
                        }
                        rows
                    })
                    .unwrap_or_default();
                if let Some(db) = &self.inner.db {
                    if let Err(e) = db.save_contacts(device_id, &rows) {
                        tracing::warn!("saving contacts: {e:#}");
                    }
                }
                self.log(format!("received {n} contacts"));
                self.emit(Event::ContactsChanged {
                    device_id: device_id.into(),
                });
                self.emit(Event::SmsChanged {
                    device_id: device_id.into(),
                    thread_ids: vec![],
                });
            }
            "kdeconnect.notification" => self.handle_notification(device_id, addr, &p),
            _ if self.handle_plugin(device_id, addr, &p) => {}
            other => self.log(format!("unhandled packet {other}")),
        }
    }

    fn with_dev<R>(&self, device_id: &str, f: impl FnOnce(&mut Dev) -> R) -> Option<R> {
        self.inner.state.lock().devices.get_mut(device_id).map(f)
    }

    fn handle_sms(&self, device_id: &str, p: &Packet) {
        let raw = p
            .body
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let msgs: Vec<SmsMessage> = raw.iter().filter_map(SmsMessage::from_json).collect();
        if msgs.len() != raw.len() {
            let keys: Vec<String> = raw
                .iter()
                .filter(|v| SmsMessage::from_json(v).is_none())
                .take(3)
                .map(|v| {
                    v.as_object()
                        .map(|o| o.keys().cloned().collect::<Vec<_>>().join(","))
                        .unwrap_or_default()
                })
                .collect();
            self.log(format!(
                "sms: dropped {} of {} messages; keys: {keys:?}",
                raw.len() - msgs.len(),
                raw.len()
            ));
        }
        tracing::debug!(count = msgs.len(), threads = ?msgs.iter().map(|m| m.thread_id).collect::<std::collections::BTreeSet<_>>(), "sms packet");
        if msgs.is_empty() {
            return;
        }
        let (changed, fresh) = self
            .with_dev(device_id, |d| {
                let had_any = !d.messages.is_empty();
                let newest_before: HashMap<i64, i64> = msgs
                    .iter()
                    .map(|m| {
                        (
                            m.thread_id,
                            d.messages.thread(m.thread_id).last().map_or(0, |x| x.date),
                        )
                    })
                    .collect();
                let changed = d.messages.insert(msgs.clone());
                // A single message newer than everything in its thread, after the initial
                // sync has settled, is a live incoming message.
                let settled = d
                    .synced_at
                    .is_some_and(|t| t.elapsed() >= self.inner.config.sync_settle);
                let fresh: Vec<SmsMessage> = if had_any && settled && msgs.len() == 1 {
                    msgs.iter()
                        .filter(|m| {
                            !m.is_outgoing()
                                && m.date > newest_before[&m.thread_id]
                                && !changed.is_empty()
                        })
                        .cloned()
                        .collect()
                } else {
                    vec![]
                };
                (changed, fresh)
            })
            .unwrap_or_default();
        if !changed.is_empty() {
            if let Some(db) = &self.inner.db {
                if let Err(e) = db.save_messages(device_id, &msgs) {
                    tracing::warn!("saving messages: {e:#}");
                }
            }
            self.emit(Event::SmsChanged {
                device_id: device_id.into(),
                thread_ids: changed,
            });
        }
        if !fresh.is_empty() && self.gm_applies(device_id) {
            // Google Messages announces new messages for this phone itself.
            return;
        }
        for m in fresh {
            self.emit(Event::SmsReceived {
                device_id: device_id.into(),
                message: m,
            });
        }
    }

    fn handle_notification(&self, device_id: &str, addr: SocketAddr, p: &Packet) {
        let Some(id) = p.string("id") else { return };
        if p.bool("isCancel").unwrap_or(false) {
            self.with_dev(device_id, |d| d.notifications.retain(|n| n.id != id));
            self.emit(Event::NotificationRemoved {
                device_id: device_id.into(),
                id,
            });
            return;
        }
        let actions = p
            .body
            .get("actions")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let n = PhoneNotification {
            id: id.clone(),
            app_name: p.string("appName").unwrap_or_default(),
            title: p.string("title").unwrap_or_default(),
            text: p.string("text").unwrap_or_default(),
            ticker: p.string("ticker").unwrap_or_default(),
            time: p.int("time").unwrap_or_else(crate::packet::now_ms),
            dismissable: p.bool("isClearable").unwrap_or(true),
            silent: p.bool("silent").unwrap_or(false),
            reply_id: p.string("requestReplyId").filter(|s| !s.is_empty()),
            actions,
            icon: None,
        };
        let existing_icon = self
            .with_dev(device_id, |d| {
                let icon = d
                    .notifications
                    .iter()
                    .find(|x| x.id == id)
                    .and_then(|x| x.icon.clone());
                d.notifications.retain(|x| x.id != id);
                let mut n = n.clone();
                n.icon = icon.clone();
                d.notifications.insert(0, n);
                icon
            })
            .flatten();
        let mut posted = n.clone();
        posted.icon = existing_icon.clone();
        self.emit(Event::NotificationPosted {
            device_id: device_id.into(),
            notification: posted,
        });

        if existing_icon.is_none() {
            if let (Some(port), Some(size)) = (p.payload_port(), p.payload_size) {
                let core = self.clone();
                let device_id = device_id.to_string();
                self.inner.rt.spawn(async move {
                    match core
                        .download_payload(&device_id, addr.ip(), port, size)
                        .await
                    {
                        Ok(bytes) => {
                            let icon = Arc::new(bytes);
                            let updated = core
                                .with_dev(&device_id, |d| {
                                    d.notifications.iter_mut().find(|x| x.id == id).map(|x| {
                                        x.icon = Some(icon.clone());
                                        x.clone()
                                    })
                                })
                                .flatten();
                            if let Some(mut n) = updated {
                                // Icon-only update: mark silent so UIs do not re-alert.
                                n.silent = true;
                                core.emit(Event::NotificationPosted {
                                    device_id,
                                    notification: n,
                                });
                            }
                        }
                        Err(e) => core.log(format!("icon download failed: {e:#}")),
                    }
                });
            }
        }
    }

    /// The certificate a device proved it owns on its link (pinned once paired).
    fn device_cert(&self, device_id: &str) -> anyhow::Result<Vec<u8>> {
        self.with_dev(device_id, |d| d.cert_der.clone())
            .filter(|c| !c.is_empty())
            .ok_or_else(|| anyhow!("no certificate for {device_id}"))
    }

    /// Connect to a payload a device offers, checking that the server is that device.
    async fn connect_payload(
        &self,
        device_id: &str,
        ip: IpAddr,
        port: u16,
        connect_timeout: Duration,
    ) -> anyhow::Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let expected = self.device_cert(device_id)?;
        let tcp = tokio::time::timeout(connect_timeout, TcpStream::connect((ip, port))).await??;
        let connector = TlsConnector::from(self.inner.client_tls.clone());
        let tls = tokio::time::timeout(
            Duration::from_secs(10),
            connector.connect(rustls::pki_types::ServerName::IpAddress(ip.into()), tcp),
        )
        .await
        .context("TLS timeout")??;
        if !peer_is(tls.get_ref().1.peer_certificates(), &expected) {
            bail!("payload server is not {device_id}");
        }
        Ok(tls)
    }

    /// Wait for `device_id` to connect to a payload listener. Connections from
    /// anyone else (who can't present the device's certificate) are dropped.
    pub(crate) async fn accept_payload(
        &self,
        device_id: &str,
        listener: &TcpListener,
    ) -> anyhow::Result<tokio_rustls::server::TlsStream<TcpStream>> {
        let expected = self.device_cert(device_id)?;
        let acceptor = TlsAcceptor::from(self.inner.server_tls.clone());
        loop {
            let (tcp, from) = listener.accept().await?;
            match tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await {
                Ok(Ok(tls)) if peer_is(tls.get_ref().1.peer_certificates(), &expected) => {
                    return Ok(tls)
                }
                Ok(Ok(_)) => self.log(format!("payload fetch from {from} is not {device_id}")),
                Ok(Err(e)) => self.log(format!("payload TLS from {from} failed: {e}")),
                Err(_) => self.log(format!("payload TLS from {from} timed out")),
            }
        }
    }

    async fn download_payload(
        &self,
        device_id: &str,
        ip: IpAddr,
        port: u16,
        size: i64,
    ) -> anyhow::Result<Vec<u8>> {
        if !(0..=MAX_PAYLOAD_BYTES).contains(&size) {
            bail!("payload size {size} out of range");
        }
        let mut tls = self
            .connect_payload(device_id, ip, port, Duration::from_secs(5))
            .await?;
        let mut buf = Vec::with_capacity(size as usize);
        tokio::time::timeout(
            Duration::from_secs(60),
            (&mut tls).take(size as u64).read_to_end(&mut buf),
        )
        .await??;
        if buf.len() as i64 != size {
            bail!("short payload: {} of {size}", buf.len());
        }
        Ok(buf)
    }

    /// Send a packet with a binary payload. Opens a TLS listener on 1739-1764
    /// and serves `data` once to the receiver.
    pub fn send_with_payload(
        &self,
        device_id: &str,
        mut p: Packet,
        data: Vec<u8>,
    ) -> anyhow::Result<()> {
        let _g = self.inner.rt.enter();
        let mut listener = None;
        for port in 1739..=1764u16 {
            if let Ok(l) = std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)) {
                l.set_nonblocking(true)?;
                listener = Some(TcpListener::from_std(l)?);
                break;
            }
        }
        let listener = listener.ok_or_else(|| anyhow!("no free payload port"))?;
        let port = listener.local_addr()?.port();
        p.payload_size = Some(data.len() as i64);
        let mut info = serde_json::Map::new();
        info.insert("port".into(), json!(port));
        p.payload_transfer_info = Some(info);
        let core = self.clone();
        let device = device_id.to_string();
        self.inner.rt.spawn(async move {
            let serve = async {
                let mut tls = core.accept_payload(&device, &listener).await?;
                tls.write_all(&data).await?;
                tls.shutdown().await?;
                anyhow::Ok(())
            };
            if let Err(e) = tokio::time::timeout(Duration::from_secs(30), serve).await {
                tracing::debug!("payload not fetched: {e}");
            }
        });
        if !self.send_packet(device_id, p) {
            bail!("device not reachable");
        }
        Ok(())
    }

    // ---------------------------------------------------------------- pairing

    fn handle_pair(&self, device_id: &str, p: &Packet) {
        let wants = p.bool("pair").unwrap_or(false);
        let state = self
            .with_dev(device_id, |d| d.pair_state)
            .unwrap_or(PairState::NotPaired);
        if wants {
            match state {
                PairState::Requested => self.pairing_done(device_id),
                PairState::RequestedByPeer => {}
                PairState::Paired if p.int("timestamp").is_none() => {}
                PairState::Paired | PairState::NotPaired => {
                    if state == PairState::Paired {
                        self.forget(device_id);
                        self.emit(Event::Unpaired {
                            device_id: device_id.into(),
                        });
                    }
                    let Some(ts) = p.int("timestamp") else { return };
                    if (ts - now_secs()).abs() > ALLOWED_CLOCK_SKEW_SECS {
                        self.emit(Event::PairingFailed {
                            device_id: device_id.into(),
                            reason: "Device clocks are out of sync".into(),
                        });
                        return;
                    }
                    let key = self.with_dev(device_id, |d| {
                        d.pair_state = PairState::RequestedByPeer;
                        d.pair_timestamp = ts;
                        tls::verification_key(&self.inner.identity.cert_der, &d.cert_der, ts).ok()
                    });
                    self.emit_device(device_id);
                    self.emit(Event::PairRequested {
                        device_id: device_id.into(),
                        verification_key: key.flatten().unwrap_or_default(),
                    });
                    self.start_pair_timeout(device_id, PairState::RequestedByPeer);
                }
            }
        } else {
            match state {
                PairState::NotPaired => {}
                PairState::Requested | PairState::RequestedByPeer => {
                    self.with_dev(device_id, |d| d.pair_state = PairState::NotPaired);
                    self.emit(Event::PairingFailed {
                        device_id: device_id.into(),
                        reason: "Canceled by the other device".into(),
                    });
                    self.emit_device(device_id);
                }
                PairState::Paired => {
                    self.forget(device_id);
                    self.emit(Event::Unpaired {
                        device_id: device_id.into(),
                    });
                    self.emit_device(device_id);
                }
            }
        }
    }

    fn start_pair_timeout(&self, device_id: &str, expect: PairState) {
        let Some(gen) = self.with_dev(device_id, |d| {
            d.pair_gen += 1;
            d.pair_gen
        }) else {
            return;
        };
        let core = self.clone();
        let id = device_id.to_string();
        self.inner.rt.spawn(async move {
            tokio::time::sleep(PAIR_TIMEOUT).await;
            let timed_out = core
                .with_dev(&id, |d| {
                    if d.pair_state == expect && d.pair_gen == gen {
                        d.pair_state = PairState::NotPaired;
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if timed_out {
                core.emit(Event::PairingFailed {
                    device_id: id.clone(),
                    reason: "Timed out".into(),
                });
                core.emit_device(&id);
            }
        });
    }

    fn pairing_done(&self, device_id: &str) {
        {
            let mut st = self.inner.state.lock();
            let Some(d) = st.devices.get_mut(device_id) else {
                return;
            };
            d.pair_state = PairState::Paired;
            let t = TrustedDevice {
                name: d.name.clone(),
                device_type: d.device_type.clone(),
                protocol_version: d.protocol_version,
                certificate: TrustedDevice::encode_cert(&d.cert_der),
                last_address: d.link.as_ref().map(|l| l.addr.ip().to_string()),
            };
            st.trust.devices.insert(device_id.to_string(), t);
            st.trust.save();
        }
        self.emit(Event::Paired {
            device_id: device_id.into(),
        });
        self.emit_device(device_id);
        self.on_paired_connected(device_id);
    }

    fn forget(&self, device_id: &str) {
        let mut st = self.inner.state.lock();
        st.trust.devices.remove(device_id);
        st.trust.save();
        if let Some(d) = st.devices.get_mut(device_id) {
            d.pair_state = PairState::NotPaired;
            d.messages = MessageStore::default();
            d.contacts = ContactBook::default();
            d.contact_ts.clear();
            d.notifications.clear();
        }
        drop(st);
        if let Some(db) = &self.inner.db {
            let _ = db.forget_device(device_id);
        }
    }

    /// Unpair (if needed) and drop a device from the list entirely, e.g. a stale
    /// identity left behind after the phone app was reinstalled.
    pub fn remove_device(&self, device_id: &str) {
        if self.with_dev(device_id, |d| d.pair_state) == Some(PairState::Paired) {
            self.send(device_id, "kdeconnect.pair", json!({ "pair": false }));
        }
        self.forget(device_id);
        self.inner.state.lock().devices.remove(device_id);
        self.emit(Event::DeviceRemoved {
            device_id: device_id.into(),
        });
    }

    fn on_paired_connected(&self, device_id: &str) {
        self.plugins_connected(device_id);
        if !self.inner.config.auto_sync {
            return;
        }
        self.with_dev(device_id, |d| d.synced_at = Some(std::time::Instant::now()));
        let outgoing = self
            .with_dev(device_id, |d| d.outgoing.clone())
            .unwrap_or_default();
        let has = |c: &str| outgoing.iter().any(|x| x == c);
        if has("kdeconnect.battery") {
            self.send(
                device_id,
                "kdeconnect.battery.request",
                json!({ "request": true }),
            );
        }
        if has("kdeconnect.connectivity_report") {
            self.send(
                device_id,
                "kdeconnect.connectivity_report.request",
                json!({}),
            );
        }
        if has("kdeconnect.notification") {
            self.send(
                device_id,
                "kdeconnect.notification.request",
                json!({ "request": true }),
            );
        }
        if has("kdeconnect.contacts.response_uids_timestamps") {
            self.send(
                device_id,
                "kdeconnect.contacts.request_all_uids_timestamps",
                json!({}),
            );
        }
        if has("kdeconnect.sms.messages") {
            self.send(device_id, "kdeconnect.sms.request_conversations", json!({}));
        }
    }

    pub fn request_pair(&self, device_id: &str) {
        let state = self.with_dev(device_id, |d| d.pair_state);
        match state {
            Some(PairState::RequestedByPeer) => return self.accept_pair(device_id),
            Some(PairState::NotPaired) => {}
            _ => return,
        }
        let ts = now_secs();
        if !self.send(
            device_id,
            "kdeconnect.pair",
            json!({ "pair": true, "timestamp": ts }),
        ) {
            self.emit(Event::PairingFailed {
                device_id: device_id.into(),
                reason: "Device not reachable".into(),
            });
            return;
        }
        self.with_dev(device_id, |d| {
            d.pair_state = PairState::Requested;
            d.pair_timestamp = ts;
        });
        self.emit_device(device_id);
        self.start_pair_timeout(device_id, PairState::Requested);
    }

    pub fn accept_pair(&self, device_id: &str) {
        if self.with_dev(device_id, |d| d.pair_state) != Some(PairState::RequestedByPeer) {
            return;
        }
        if self.send(device_id, "kdeconnect.pair", json!({ "pair": true })) {
            self.pairing_done(device_id);
        }
    }

    pub fn reject_pair(&self, device_id: &str) {
        self.send(device_id, "kdeconnect.pair", json!({ "pair": false }));
        self.with_dev(device_id, |d| d.pair_state = PairState::NotPaired);
        self.emit_device(device_id);
    }

    pub fn unpair(&self, device_id: &str) {
        self.send(device_id, "kdeconnect.pair", json!({ "pair": false }));
        self.forget(device_id);
        self.emit(Event::Unpaired {
            device_id: device_id.into(),
        });
        self.emit_device(device_id);
    }

    // ---------------------------------------------------------------- commands

    pub fn ping(&self, device_id: &str, message: Option<&str>) -> bool {
        let body = match message {
            Some(m) => json!({ "message": m }),
            None => json!({}),
        };
        self.send(device_id, "kdeconnect.ping", body)
    }

    pub fn find_my_phone(&self, device_id: &str) -> bool {
        self.send(device_id, "kdeconnect.findmyphone.request", json!({}))
    }

    pub fn request_conversations(&self, device_id: &str) -> bool {
        if self.gm_applies(device_id) {
            return self.gm_request_conversations();
        }
        self.send(device_id, "kdeconnect.sms.request_conversations", json!({}))
    }

    /// Request messages of a thread. With `before`, asks for messages older than that timestamp.
    pub fn request_thread(
        &self,
        device_id: &str,
        thread_id: i64,
        before: Option<i64>,
        count: i64,
    ) -> bool {
        if self.gm_applies(device_id) {
            if before.is_none() {
                self.gm_mark_read(thread_id);
            }
            return self.gm_request_thread(thread_id, before.is_some(), count);
        }
        let mut body = json!({ "threadID": thread_id, "numberToRequest": count });
        if let Some(ts) = before {
            body["rangeStartTimestamp"] = json!(ts);
        }
        self.send(device_id, "kdeconnect.sms.request_conversation", body)
    }

    /// Request older history for a thread, based on what we already have.
    pub fn load_older(&self, device_id: &str, thread_id: i64, count: i64) -> bool {
        if self.gm_applies(device_id) {
            return self.gm_request_thread(thread_id, true, count);
        }
        let oldest = self
            .with_dev(device_id, |d| d.messages.oldest_date(thread_id))
            .flatten();
        self.request_thread(device_id, thread_id, oldest, count)
    }

    /// Send a text. Goes through Google Messages (SMS or RCS, as the phone decides)
    /// when that is linked for this device, otherwise KDE Connect SMS.
    pub fn send_sms(
        &self,
        device_id: &str,
        addresses: &[String],
        body: &str,
        sub_id: Option<i64>,
    ) -> bool {
        if self.gm_applies(device_id) {
            return self.gm_send_text(addresses, body);
        }
        let addrs: Vec<Value> = addresses.iter().map(|a| json!({ "address": a })).collect();
        let mut b = json!({ "version": 2, "addresses": addrs, "messageBody": body });
        if let Some(s) = sub_id.filter(|s| *s >= 0) {
            b["subID"] = json!(s);
            b["sub_id"] = json!(s);
        }
        self.send(device_id, "kdeconnect.sms.request", b)
    }

    pub fn request_notifications(&self, device_id: &str) -> bool {
        self.send(
            device_id,
            "kdeconnect.notification.request",
            json!({ "request": true }),
        )
    }

    pub fn dismiss_notification(&self, device_id: &str, id: &str) -> bool {
        self.with_dev(device_id, |d| d.notifications.retain(|n| n.id != id));
        self.emit(Event::NotificationRemoved {
            device_id: device_id.into(),
            id: id.into(),
        });
        self.send(
            device_id,
            "kdeconnect.notification.request",
            json!({ "cancel": id }),
        )
    }

    pub fn reply_notification(&self, device_id: &str, reply_id: &str, message: &str) -> bool {
        self.send(
            device_id,
            "kdeconnect.notification.reply",
            json!({ "requestReplyId": reply_id, "message": message }),
        )
    }

    pub fn notification_action(&self, device_id: &str, id: &str, action: &str) -> bool {
        self.send(
            device_id,
            "kdeconnect.notification.action",
            json!({ "key": id, "action": action }),
        )
    }

    // ---------------------------------------------------------------- queries

    fn snapshot(&self, d: &Dev) -> DeviceSnapshot {
        let verification_key = match d.pair_state {
            PairState::Requested | PairState::RequestedByPeer => {
                tls::verification_key(&self.inner.identity.cert_der, &d.cert_der, d.pair_timestamp)
                    .ok()
            }
            _ => None,
        };
        DeviceSnapshot {
            id: d.id.clone(),
            name: d.name.clone(),
            device_type: d.device_type.clone(),
            reachable: d.link.is_some(),
            pair_state: d.pair_state,
            verification_key,
            battery: d.battery.clone(),
            signal: d.signal.clone(),
            address: d.link.as_ref().map(|l| l.addr.to_string()),
            incoming_capabilities: d.incoming.clone(),
            outgoing_capabilities: d.outgoing.clone(),
        }
    }

    fn emit_device(&self, device_id: &str) {
        let snap = {
            let st = self.inner.state.lock();
            st.devices.get(device_id).map(|d| self.snapshot(d))
        };
        if let Some(s) = snap {
            self.emit(Event::DeviceChanged(s));
        }
    }

    pub fn devices(&self) -> Vec<DeviceSnapshot> {
        let st = self.inner.state.lock();
        let mut v: Vec<_> = st.devices.values().map(|d| self.snapshot(d)).collect();
        v.sort_by(|a, b| {
            (b.pair_state == PairState::Paired, b.reachable, &a.name).cmp(&(
                a.pair_state == PairState::Paired,
                a.reachable,
                &b.name,
            ))
        });
        v
    }

    pub fn device(&self, device_id: &str) -> Option<DeviceSnapshot> {
        let st = self.inner.state.lock();
        st.devices.get(device_id).map(|d| self.snapshot(d))
    }

    pub fn conversations(&self, device_id: &str) -> Vec<Conversation> {
        if self.gm_applies(device_id) {
            return self.gm_conversations(device_id);
        }
        let st = self.inner.state.lock();
        st.devices
            .get(device_id)
            .map(|d| d.messages.conversations(&d.contacts))
            .unwrap_or_default()
    }

    pub fn thread(&self, device_id: &str, thread_id: i64) -> Vec<SmsMessage> {
        if self.gm_applies(device_id) {
            return self.gm_with_store(|s| s.thread(thread_id));
        }
        self.with_dev(device_id, |d| d.messages.thread(thread_id))
            .unwrap_or_default()
    }

    pub fn thread_len(&self, device_id: &str, thread_id: i64) -> usize {
        if self.gm_applies(device_id) {
            return self.gm_with_store(|s| s.thread_len(thread_id));
        }
        self.with_dev(device_id, |d| d.messages.thread_len(thread_id))
            .unwrap_or(0)
    }

    pub fn search_messages(&self, device_id: &str, query: &str, limit: usize) -> Vec<SmsMessage> {
        if self.gm_applies(device_id) {
            return self.gm_with_store(|s| s.search(query, limit));
        }
        self.with_dev(device_id, |d| d.messages.search(query, limit))
            .unwrap_or_default()
    }

    pub fn contact_name(&self, device_id: &str, address: &str) -> String {
        let known = self
            .with_dev(device_id, |d| {
                d.contacts.lookup(address).map(|c| c.name.clone())
            })
            .flatten()
            .filter(|n| !n.is_empty());
        known
            .or_else(|| self.gm_name(address))
            .unwrap_or_else(|| address.to_string())
    }

    pub fn contact_photo(&self, device_id: &str, address: &str) -> Option<Arc<Vec<u8>>> {
        self.with_dev(device_id, |d| {
            d.contacts.lookup(address).and_then(|c| c.photo.clone())
        })
        .flatten()
    }

    pub fn contacts(&self, device_id: &str) -> Vec<Contact> {
        self.with_dev(device_id, |d| {
            let mut v: Vec<Contact> = d.contacts.contacts.values().cloned().collect();
            v.sort_by_key(|a| a.name.to_lowercase());
            v
        })
        .unwrap_or_default()
    }

    pub fn notifications(&self, device_id: &str) -> Vec<PhoneNotification> {
        self.with_dev(device_id, |d| d.notifications.clone())
            .unwrap_or_default()
    }

    pub fn fingerprint(&self) -> String {
        tls::fingerprint(&self.inner.identity.cert_der)
    }
}

/// Whether a TLS peer presented exactly this certificate.
fn peer_is(certs: Option<&[rustls::pki_types::CertificateDer<'_>]>, expected: &[u8]) -> bool {
    certs
        .and_then(|c| c.first())
        .is_some_and(|c| c.as_ref() == expected)
}

fn bind_udp(port: u16) -> anyhow::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(unix)]
    s.set_reuse_port(true)?;
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port).into())?;
    Ok(UdpSocket::from_std(s.into())?)
}

/// Read one line without buffering past it (TLS starts right after).
async fn read_plain_line(tcp: &mut TcpStream, max: usize) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut b = [0u8; 1];
    loop {
        let n = tcp.read(&mut b).await?;
        if n == 0 {
            bail!("closed");
        }
        if b[0] == b'\n' {
            return Ok(out);
        }
        out.push(b[0]);
        if out.len() > max {
            bail!("identity too long");
        }
    }
}

async fn read_line<R: AsyncBufReadExt + Unpin>(
    r: &mut R,
    max: u64,
) -> anyhow::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    let n = r.take(max).read_until(b'\n', &mut buf).await?;
    if n == 0 {
        return Ok(None);
    }
    if buf.last() != Some(&b'\n') {
        if n as u64 >= max {
            bail!("packet exceeds {max} bytes");
        }
        // EOF without newline: treat what we have as the last packet.
    } else {
        buf.pop();
    }
    if buf.iter().all(|c| c.is_ascii_whitespace()) {
        return Box::pin(read_line(r, max)).await;
    }
    Ok(Some(buf))
}
