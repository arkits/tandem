//! Google sign-in in a separate Chrome window (or another Chromium browser).
//!
//! Used when macOS won't let Tandem read the browser's own profile (see
//! `chrome_signin`; that needs Full Disk Access). WebKit windows inside an app
//! can't use passkeys for google.com, so Tandem starts Chrome with a fresh,
//! temporary profile and a local DevTools port, opens the Google Messages sign-in there,
//! and reads the cookies over the DevTools protocol once sign-in is done. The
//! temporary profile is deleted afterwards; the user's normal Chrome profile is
//! never touched.

use std::collections::HashMap;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tungstenite::{Message, WebSocket};

use crate::google_signin::{pick, Poll, START_URL};

const BROWSERS: &[&str] = &[
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "/Applications/Vivaldi.app/Contents/MacOS/Vivaldi",
];

/// The first installed Chromium-based browser.
pub fn browser() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    BROWSERS.iter().find_map(|b| {
        let global = PathBuf::from(b);
        let user = home.as_ref().map(|h| h.join(b.trim_start_matches('/')));
        [Some(global), user].into_iter().flatten().find(|p| p.exists())
    })
}

enum State {
    Running,
    Closed,
    Done(HashMap<String, String>),
}

struct Session {
    state: Arc<Mutex<State>>,
    child: Arc<Mutex<Option<Child>>>,
}

static CURRENT: Mutex<Option<Session>> = Mutex::new(None);

/// Start Chrome on the sign-in page. Returns false if no browser was found or
/// it couldn't be started.
pub fn open() -> bool {
    let mut cur = CURRENT.lock().unwrap();
    if let Some(s) = cur.as_ref() {
        if matches!(*s.state.lock().unwrap(), State::Running) {
            return true;
        }
    }
    let Some(bin) = browser() else {
        return false;
    };
    let profile = std::env::temp_dir().join(format!("tandem-google-signin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&profile);
    if std::fs::create_dir_all(&profile).is_err() {
        return false;
    }
    let child = Command::new(&bin)
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("--remote-debugging-port=0")
        .arg("--remote-allow-origins=http://127.0.0.1")
        .args(["--no-first-run", "--no-default-browser-check", "--disable-sync", "--new-window"])
        .arg(START_URL)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let child = match child {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("starting {}: {e}", bin.display());
            let _ = std::fs::remove_dir_all(&profile);
            return false;
        }
    };
    let state = Arc::new(Mutex::new(State::Running));
    let child = Arc::new(Mutex::new(Some(child)));
    std::thread::spawn({
        let state = state.clone();
        let child = child.clone();
        move || {
            let result = watch(&profile, &child);
            if let Some(mut c) = child.lock().unwrap().take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            let _ = std::fs::remove_dir_all(&profile);
            *state.lock().unwrap() = match result {
                Some(cookies) => State::Done(cookies),
                None => State::Closed,
            };
        }
    });
    *cur = Some(Session { state, child });
    true
}

pub fn is_open() -> bool {
    CURRENT.lock().unwrap().as_ref().is_some_and(|s| matches!(*s.state.lock().unwrap(), State::Running))
}

pub fn poll() -> Poll {
    let mut cur = CURRENT.lock().unwrap();
    let Some(s) = cur.as_ref() else {
        return Poll::Closed;
    };
    let finished = {
        let mut st = s.state.lock().unwrap();
        match &*st {
            State::Running => return Poll::Pending,
            State::Closed => Poll::Closed,
            State::Done(_) => match std::mem::replace(&mut *st, State::Closed) {
                State::Done(c) => Poll::Done(c),
                _ => unreachable!(),
            },
        }
    };
    *cur = None;
    finished
}

/// Quit the sign-in browser; the watcher thread cleans up.
pub fn close() {
    if let Some(s) = CURRENT.lock().unwrap().as_ref() {
        if let Some(c) = s.child.lock().unwrap().as_mut() {
            let _ = c.kill();
        }
    }
}

/// Wait for sign-in to finish. `None` if the browser was closed first.
fn watch(profile: &Path, child: &Mutex<Option<Child>>) -> Option<HashMap<String, String>> {
    let exited = || match child.lock().unwrap().as_mut() {
        Some(c) => !matches!(c.try_wait(), Ok(None)),
        None => true,
    };
    // Chrome writes "<port>\n<browser ws path>" once DevTools is listening.
    let started = Instant::now();
    let (port, path) = loop {
        if exited() || started.elapsed() > Duration::from_secs(30) {
            return None;
        }
        if let Ok(s) = std::fs::read_to_string(profile.join("DevToolsActivePort")) {
            let mut lines = s.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                break (port.trim().to_string(), path.trim().to_string());
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let mut ws = connect(&port, &path)?;
    let mut id = 0;
    let mut seen_page = false;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        if exited() {
            return None;
        }
        let targets = call(&mut ws, &mut id, "Target.getTargets")?;
        let pages = targets["targetInfos"].as_array().map_or(0, |t| t.iter().filter(|t| t["type"] == "page").count());
        // The user closed the window (Chrome keeps running on macOS).
        if pages == 0 && seen_page {
            return None;
        }
        seen_page |= pages > 0;
        let res = call(&mut ws, &mut id, "Storage.getCookies")?;
        let all: Vec<(String, String, String)> = res["cookies"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                let s = |k: &str| c[k].as_str().unwrap_or_default().to_string();
                (s("name"), s("value"), s("domain"))
            })
            .collect();
        if let Some(cookies) = pick(&all) {
            let _ = call(&mut ws, &mut id, "Browser.close");
            return Some(cookies);
        }
    }
}

fn connect(port: &str, path: &str) -> Option<WebSocket<TcpStream>> {
    let stream = TcpStream::connect(("127.0.0.1", port.parse::<u16>().ok()?)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    let (ws, _) = tungstenite::client(format!("ws://127.0.0.1:{port}{path}"), stream).ok()?;
    Some(ws)
}

/// Send a DevTools command and wait for its result.
fn call(ws: &mut WebSocket<TcpStream>, id: &mut u64, method: &str) -> Option<Value> {
    *id += 1;
    ws.send(Message::text(json!({ "id": *id, "method": method }).to_string())).ok()?;
    loop {
        let Message::Text(text) = ws.read().ok()? else {
            continue;
        };
        let v: Value = serde_json::from_str(&text).ok()?;
        if v["id"].as_u64() == Some(*id) {
            return Some(v["result"].clone());
        }
    }
}
