//! `tandem-cli`: headless KDE Connect client for testing and scripting.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context};
use clap::{Parser, Subcommand};
use tandem_core::fakephone::FakePhone;
use tandem_core::{Config, Core, Event, PairState};

#[derive(Parser)]
#[command(
    name = "tandem-cli",
    about = "Tandem — KDE Connect compatible client (CLI)"
)]
struct Cli {
    /// Data directory (identity + paired devices). Defaults to the app's.
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    /// Connect directly to a peer at ip:port in addition to discovery.
    #[arg(long, global = true)]
    peer: Option<SocketAddr>,
    /// Seconds to wait for discovery/sync.
    #[arg(long, global = true, default_value_t = 6)]
    wait: u64,
    /// Disable UDP/mDNS discovery (use with --peer).
    #[arg(long, global = true)]
    no_discovery: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print our identity.
    Whoami,
    /// Discover devices and list them.
    Devices,
    /// Request pairing and wait for the phone to accept.
    Pair {
        device: String,
    },
    Unpair {
        device: String,
    },
    Ping {
        device: String,
        message: Option<String>,
    },
    /// Make the phone ring.
    Ring {
        device: String,
    },
    /// List conversations.
    Sms {
        device: String,
    },
    /// Show messages in a thread.
    Thread {
        device: String,
        thread_id: i64,
        #[arg(long, default_value_t = 30)]
        count: i64,
    },
    /// Send an SMS.
    Send {
        device: String,
        to: String,
        text: String,
    },
    /// List phone notifications.
    Notifications {
        device: String,
    },
    /// Send files to the device.
    SendFile {
        device: String,
        #[arg(required = true)]
        files: Vec<std::path::PathBuf>,
    },
    /// Share a link (opens on the phone).
    ShareUrl {
        device: String,
        url: String,
    },
    /// Put text on the device's clipboard.
    Clipboard {
        device: String,
        text: String,
    },
    /// Show what is playing on the device, or send play-pause/next/previous/play/pause.
    Media {
        device: String,
        action: Option<String>,
    },
    /// Get SFTP details for browsing the phone's storage.
    Browse {
        device: String,
    },
    /// Run and print every event.
    Watch,
    /// Run a simulated phone (auto-accepts pairing). Discovery is off; connect with --peer.
    FakePhone {
        #[arg(long, default_value_t = 1760)]
        port: u16,
        /// Push a new incoming SMS every N seconds.
        #[arg(long)]
        chatty: Option<u64>,
    },
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("TANDEM_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(run(cli))
}

fn resolve(core: &Core, needle: &str) -> anyhow::Result<String> {
    let devs = core.devices();
    devs.iter()
        .find(|d| d.id == needle || d.name.eq_ignore_ascii_case(needle) || d.id.starts_with(needle))
        .map(|d| d.id.clone())
        .with_context(|| format!("no device matching {needle:?}; run `tandem-cli devices`"))
}

async fn drain_until(
    rx: &async_channel::Receiver<Event>,
    secs: u64,
    mut f: impl FnMut(&Event) -> bool,
) -> bool {
    tokio::time::timeout(Duration::from_secs(secs), async {
        while let Ok(e) = rx.recv().await {
            if let Event::Log(l) = &e {
                tracing::info!("{l}");
            }
            if f(&e) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false)
}

async fn wait_reachable(
    core: &Core,
    rx: &async_channel::Receiver<Event>,
    needle: &str,
    secs: u64,
) -> anyhow::Result<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        if let Ok(id) = resolve(core, needle) {
            if core.device(&id).is_some_and(|d| d.reachable) {
                return Ok(id);
            }
        }
        if tokio::time::Instant::now() > deadline {
            bail!("{needle} not reachable");
        }
        let _ = tokio::time::timeout(Duration::from_millis(250), rx.recv()).await;
    }
}

fn fmt_time(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%b %d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    if let Cmd::FakePhone { port, chatty } = cli.cmd {
        return fake_phone(port, chatty).await;
    }
    let data_dir = cli
        .data_dir
        .clone()
        .or_else(Config::default_data_dir)
        .context("no data dir")?;
    let (core, rx) = Core::start(Config {
        data_dir: Some(data_dir),
        enable_udp: !cli.no_discovery,
        enable_mdns: !cli.no_discovery,
        ..Config::default()
    })?;
    if let Some(p) = cli.peer {
        core.connect_to(p, None);
    }
    let wait = cli.wait;

    match cli.cmd {
        Cmd::Whoami => {
            let i = core.identity();
            println!("id:          {}\nname:        {}\ntype:        {}\ntcp port:    {}\nfingerprint: {}", i.device_id, i.name, i.device_type, core.tcp_port(), core.fingerprint());
        }
        Cmd::Devices => {
            drain_until(&rx, wait, |_| false).await;
            for d in core.devices() {
                let state = match d.pair_state {
                    PairState::Paired => "paired",
                    PairState::NotPaired => "not paired",
                    PairState::Requested => "pair requested",
                    PairState::RequestedByPeer => "wants to pair",
                };
                let batt = d
                    .battery
                    .as_ref()
                    .map(|b| format!(" {}%{}", b.charge, if b.charging { "+" } else { "" }))
                    .unwrap_or_default();
                println!(
                    "{:<34} {:<24} {:<8} {:<14} {}{}",
                    d.id,
                    d.name,
                    d.device_type,
                    state,
                    if d.reachable {
                        d.address.clone().unwrap_or_default()
                    } else {
                        "offline".into()
                    },
                    batt
                );
            }
        }
        Cmd::Pair { device } => {
            let id = wait_reachable(&core, &rx, &device, wait).await?;
            if core
                .device(&id)
                .is_some_and(|d| d.pair_state == PairState::Paired)
            {
                println!("already paired");
                return Ok(());
            }
            core.request_pair(&id);
            if let Some(k) = core.device(&id).and_then(|d| d.verification_key) {
                println!(
                    "Pair request sent. Verification code: {k}\nAccept it on the phone (30s)..."
                );
            }
            let mut result = None;
            drain_until(&rx, 35, |e| match e {
                Event::Paired { device_id } if *device_id == id => {
                    result = Some(Ok(()));
                    true
                }
                Event::PairingFailed { device_id, reason } if *device_id == id => {
                    result = Some(Err(reason.clone()));
                    true
                }
                _ => false,
            })
            .await;
            match result {
                Some(Ok(())) => println!("Paired!"),
                Some(Err(r)) => bail!("pairing failed: {r}"),
                None => bail!("pairing timed out"),
            }
        }
        Cmd::Unpair { device } => {
            let id = resolve(&core, &device)?;
            let _ = wait_reachable(&core, &rx, &device, wait).await;
            core.unpair(&id);
            tokio::time::sleep(Duration::from_millis(300)).await;
            println!("unpaired");
        }
        Cmd::Ping { device, message } => {
            let id = wait_reachable(&core, &rx, &device, wait).await?;
            core.ping(&id, message.as_deref());
            tokio::time::sleep(Duration::from_millis(300)).await;
            println!("pinged");
        }
        Cmd::Ring { device } => {
            let id = wait_reachable(&core, &rx, &device, wait).await?;
            core.find_my_phone(&id);
            tokio::time::sleep(Duration::from_millis(300)).await;
            println!("ringing");
        }
        Cmd::Sms { device } => {
            let id = wait_reachable(&core, &rx, &device, wait).await?;
            // Let conversations and contacts stream in until quiet.
            let mut last = 0usize;
            loop {
                drain_until(&rx, 2, |_| false).await;
                let n = core.conversations(&id).len();
                if n == last && n > 0 {
                    break;
                }
                last = n;
                if n == 0
                    && !drain_until(&rx, wait, |e| matches!(e, Event::SmsChanged { .. })).await
                {
                    break;
                }
            }
            for c in core.conversations(&id) {
                let body: String = c.latest.body.replace('\n', " ").chars().take(60).collect();
                println!(
                    "{:>6} {} {:<24} {:<13} {}{}",
                    c.thread_id,
                    if c.unread { "●" } else { " " },
                    c.display_name.chars().take(24).collect::<String>(),
                    fmt_time(c.latest.date),
                    if c.latest.is_outgoing() { "You: " } else { "" },
                    body
                );
            }
            println!(
                "{} conversations, {} contacts",
                core.conversations(&id).len(),
                core.contacts(&id).len()
            );
        }
        Cmd::Thread {
            device,
            thread_id,
            count,
        } => {
            let id = wait_reachable(&core, &rx, &device, wait).await?;
            core.request_thread(&id, thread_id, None, count);
            drain_until(&rx, wait, |e| matches!(e, Event::SmsChanged { thread_ids, .. } if thread_ids.contains(&thread_id))).await;
            drain_until(&rx, 1, |_| false).await;
            for m in core.thread(&id, thread_id) {
                let who = if m.is_outgoing() {
                    "You".to_string()
                } else {
                    core.contact_name(&id, m.addresses.first().map(String::as_str).unwrap_or("?"))
                };
                let att = if m.attachments.is_empty() {
                    String::new()
                } else {
                    format!(" [{} attachment(s)]", m.attachments.len())
                };
                println!("{} {:>20}: {}{}", fmt_time(m.date), who, m.body, att);
            }
        }
        Cmd::Send { device, to, text } => {
            let id = wait_reachable(&core, &rx, &device, wait).await?;
            core.send_sms(&id, &[to], &text, None);
            drain_until(&rx, 5, |e| matches!(e, Event::SmsChanged { .. })).await;
            println!("sent");
        }
        Cmd::Notifications { device } => {
            let id = wait_reachable(&core, &rx, &device, wait).await?;
            drain_until(&rx, wait, |_| false).await;
            for n in core.notifications(&id) {
                println!(
                    "[{}] {}: {} — {}{}",
                    n.app_name,
                    n.id.chars().take(16).collect::<String>(),
                    n.title,
                    n.text.replace('\n', " "),
                    if n.reply_id.is_some() {
                        " (replyable)"
                    } else {
                        ""
                    }
                );
            }
        }
        Cmd::SendFile { device, files } => {
            let id = wait_reachable(&core, &rx, &device, wait).await?;
            let n = files.len();
            if !core.send_files(&id, files) {
                anyhow::bail!("nothing to send, or the device is not reachable");
            }
            let mut finished = 0;
            let mut failed = 0;
            drain_until(&rx, 3600, |e| {
                if let Event::TransferChanged(t) = e {
                    match &t.state {
                        tandem_core::TransferState::Finished => {
                            finished += 1;
                            println!("sent {}", t.name);
                        }
                        tandem_core::TransferState::Failed(why) => {
                            failed += 1;
                            println!("failed {}: {why}", t.name);
                        }
                        tandem_core::TransferState::Running => {}
                    }
                }
                finished + failed == n
            })
            .await;
            if failed > 0 {
                anyhow::bail!("{failed} of {n} files failed");
            }
        }
        Cmd::ShareUrl { device, url } => {
            let id = wait_reachable(&core, &rx, &device, wait).await?;
            core.share_url(&id, &url);
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Cmd::Clipboard { device, text } => {
            let id = wait_reachable(&core, &rx, &device, wait).await?;
            core.send_clipboard(&id, &text);
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Cmd::Media { device, action } => {
            let id = wait_reachable(&core, &rx, &device, wait).await?;
            drain_until(&rx, 3, |_| false).await;
            let players = core.media_players(&id);
            if let Some(a) = action {
                let action = match a.to_lowercase().as_str() {
                    "play-pause" | "playpause" | "toggle" => tandem_core::MediaAction::PlayPause,
                    "play" => tandem_core::MediaAction::Play,
                    "pause" => tandem_core::MediaAction::Pause,
                    "next" => tandem_core::MediaAction::Next,
                    "previous" | "prev" => tandem_core::MediaAction::Previous,
                    other => anyhow::bail!("unknown action {other}"),
                };
                let p = players
                    .first()
                    .ok_or_else(|| anyhow::anyhow!("no media players on the device"))?;
                core.media_control(&id, &p.name, action);
                tokio::time::sleep(Duration::from_millis(300)).await;
            } else if players.is_empty() {
                println!("nothing playing");
            }
            for p in core.media_players(&id) {
                println!(
                    "{}: {} — {} [{}]",
                    p.name,
                    p.artist,
                    p.title,
                    if p.playing { "playing" } else { "paused" }
                );
            }
        }
        Cmd::Browse { device } => {
            let id = wait_reachable(&core, &rx, &device, wait).await?;
            core.browse_files(&id);
            let mut out = None;
            drain_until(&rx, 15, |e| match e {
                Event::SftpReady { result, .. } => {
                    out = Some(result.clone());
                    true
                }
                _ => false,
            })
            .await;
            match out {
                Some(Ok(i)) => {
                    println!(
                        "sftp://{}@{}:{}{}  password: {}",
                        i.user, i.ip, i.port, i.path, i.password
                    );
                    for (path, name) in i.roots {
                        println!("  {name}: {path}");
                    }
                }
                Some(Err(e)) => anyhow::bail!("{e}"),
                None => anyhow::bail!("the device didn't answer"),
            }
        }
        Cmd::Watch => {
            println!(
                "watching as {} ({}) on port {}",
                core.identity().name,
                core.identity().device_id,
                core.tcp_port()
            );
            while let Ok(e) = rx.recv().await {
                match e {
                    Event::PairRequested {
                        device_id,
                        verification_key,
                    } => {
                        println!("pair request from {device_id}, code {verification_key} — auto-rejecting in watch mode");
                    }
                    other => println!("{other:?}"),
                }
            }
        }
        Cmd::FakePhone { .. } => unreachable!(),
    }
    Ok(())
}

async fn fake_phone(port: u16, chatty: Option<u64>) -> anyhow::Result<()> {
    let sim = FakePhone::new();
    let mut cfg = sim.config("Fake Pixel")?;
    cfg.enable_mdns = false;
    cfg.enable_udp = false;
    cfg.tcp_ports = (port, port);
    let (core, rx) = Core::start(cfg)?;
    println!(
        "Fake phone {} listening on 127.0.0.1:{}",
        core.identity().device_id,
        core.tcp_port()
    );
    println!(
        "Run the app with TANDEM_PEER=127.0.0.1:{} to connect.",
        core.tcp_port()
    );
    let mut peers: Vec<String> = Vec::new();
    let mut tick = tokio::time::interval(Duration::from_secs(chatty.unwrap_or(3600)));
    tick.tick().await;
    let mut n = 0;
    loop {
        tokio::select! {
            e = rx.recv() => {
                let Ok(e) = e else { break };
                match &e {
                    Event::PairRequested { device_id, verification_key } => {
                        println!("auto-accepting pairing from {device_id} (code {verification_key})");
                        core.accept_pair(device_id);
                    }
                    Event::Paired { device_id } => peers.push(device_id.clone()),
                    Event::DeviceChanged(d) if d.reachable && d.pair_state == PairState::Paired && !peers.contains(&d.id) => peers.push(d.id.clone()),
                    Event::Log(l) => println!("· {l}"),
                    _ => {}
                }
            }
            _ = tick.tick(), if chatty.is_some() => {
                n += 1;
                for p in &peers {
                    sim.receive_sms(&core, p, &format!("Ping #{n} from the fake phone"));
                    sim.post_notification(&core, p, &format!("live{n}"), "Maya Patel", &format!("Ping #{n} from the fake phone"));
                }
            }
        }
    }
    Ok(())
}
