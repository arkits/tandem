//! Google sign-in in a separate Chrome window (or another Chromium browser).
//!
//! Embedded WebKit windows can't use google.com passkeys, and macOS protects
//! the user's own browser profile, so Tandem starts the browser with a fresh,
//! temporary profile and lets the user sign in there (passkeys work).
//!
//! Google refuses sign-in in a browser started with a DevTools port, so the
//! window is a plain browser. Tandem watches the profile's cookie database
//! (cookie names are stored in the clear) until the Google Messages cookies
//! appear, quits the browser, then reopens the same profile headless with a
//! DevTools port, where nothing is signing in any more, and asks it for the
//! decrypted cookies. `--use-mock-keychain` keeps the profile's encryption key
//! out of the login keychain, so there's no keychain prompt. The temporary
//! profile is deleted afterwards.

use std::collections::HashMap;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tungstenite::{Message, WebSocket};

use crate::google_signin::{pick, Poll, START_URL};

pub struct Browser {
    /// Display name.
    pub app: &'static str,
    /// Executable inside /Applications (or ~/Applications).
    bin: &'static str,
}

const BROWSERS: &[Browser] = &[
    Browser {
        app: "Google Chrome",
        bin: "Google Chrome.app/Contents/MacOS/Google Chrome",
    },
    Browser {
        app: "Chromium",
        bin: "Chromium.app/Contents/MacOS/Chromium",
    },
    Browser {
        app: "Brave",
        bin: "Brave Browser.app/Contents/MacOS/Brave Browser",
    },
    Browser {
        app: "Microsoft Edge",
        bin: "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    },
    Browser {
        app: "Vivaldi",
        bin: "Vivaldi.app/Contents/MacOS/Vivaldi",
    },
];

/// Give up if sign-in hasn't finished by then.
const TIMEOUT: Duration = Duration::from_secs(15 * 60);

fn locate(b: &Browser) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Applications").join(b.bin));
    [Some(Path::new("/Applications").join(b.bin)), home]
        .into_iter()
        .flatten()
        .find(|p| p.exists())
}

/// The first installed Chromium-based browser.
pub fn browser() -> Option<&'static Browser> {
    BROWSERS.iter().find(|b| locate(b).is_some())
}

enum State {
    Running,
    Closed,
    Done(HashMap<String, String>),
}

struct Session {
    state: Arc<Mutex<State>>,
    cancel: Arc<AtomicBool>,
}

static CURRENT: Mutex<Option<Session>> = Mutex::new(None);
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// Why the last sign-in didn't finish, if it failed.
pub fn last_error() -> Option<String> {
    LAST_ERROR.lock().unwrap().clone()
}

/// Start the browser on the sign-in page. Returns false if there's no
/// Chromium browser or it couldn't be started.
pub fn open() -> bool {
    let mut cur = CURRENT.lock().unwrap();
    if let Some(s) = cur.as_ref() {
        if matches!(*s.state.lock().unwrap(), State::Running) {
            return true;
        }
    }
    let Some(bin) = browser().and_then(locate) else {
        return false;
    };
    *LAST_ERROR.lock().unwrap() = None;
    let state = Arc::new(Mutex::new(State::Running));
    let cancel = Arc::new(AtomicBool::new(false));
    std::thread::spawn({
        let state = state.clone();
        let cancel = cancel.clone();
        move || {
            let profile =
                std::env::temp_dir().join(format!("tandem-google-signin-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&profile);
            let result = std::fs::create_dir_all(&profile)
                .map_err(|e| e.to_string())
                .and_then(|_| sign_in(&bin, &profile, &cancel));
            let _ = std::fs::remove_dir_all(&profile);
            if let Err(e) = &result {
                if !cancel.load(Ordering::Relaxed) {
                    tracing::warn!("google sign-in: {e}");
                    *LAST_ERROR.lock().unwrap() = Some(e.clone());
                }
            }
            *state.lock().unwrap() = match result {
                Ok(c) => State::Done(c),
                Err(_) => State::Closed,
            };
        }
    });
    *cur = Some(Session { state, cancel });
    true
}

pub fn is_open() -> bool {
    CURRENT
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|s| matches!(*s.state.lock().unwrap(), State::Running))
}

pub fn poll() -> Poll {
    let mut cur = CURRENT.lock().unwrap();
    let Some(s) = cur.as_ref() else {
        return Poll::Closed;
    };
    let finished = {
        let mut st = s.state.lock().unwrap();
        if matches!(*st, State::Running) {
            return Poll::Pending;
        }
        match std::mem::replace(&mut *st, State::Closed) {
            State::Done(c) => Poll::Done(c),
            _ => Poll::Closed,
        }
    };
    *cur = None;
    finished
}

/// Stop signing in; the worker quits the browser and cleans up.
pub fn close() {
    if let Some(s) = CURRENT.lock().unwrap().as_ref() {
        s.cancel.store(true, Ordering::Relaxed);
    }
}

fn launch(bin: &Path, profile: &Path, extra: &[&str]) -> Result<Child, String> {
    Command::new(bin)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--use-mock-keychain",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-sync",
        ])
        .args(extra)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Couldn't start {}: {e}", bin.display()))
}

/// Ask the browser to quit (so it writes everything out), then make sure.
fn quit(child: &mut Child) {
    let _ = Command::new("/bin/kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn sign_in(
    bin: &Path,
    profile: &Path,
    cancel: &AtomicBool,
) -> Result<HashMap<String, String>, String> {
    // 1. A plain browser window for the user to sign in.
    let mut child = launch(bin, profile, &["--new-window", START_URL])?;
    let started = Instant::now();
    let cookies_db = profile.join("Default").join("Cookies");
    loop {
        std::thread::sleep(Duration::from_secs(1));
        if cancel.load(Ordering::Relaxed) {
            quit(&mut child);
            return Err("cancelled".into());
        }
        if !matches!(child.try_wait(), Ok(None)) {
            return Err("The sign-in window was closed before Google Messages opened.".into());
        }
        if started.elapsed() > TIMEOUT {
            quit(&mut child);
            return Err("Sign-in timed out. Try again.".into());
        }
        if has_google_messages_cookies(&cookies_db) {
            break;
        }
    }
    quit(&mut child);
    tracing::info!(
        "google sign-in: cookies present after {:?}, reading them",
        started.elapsed()
    );

    // 2. Reopen the profile headless with DevTools and read the cookies.
    let _ = std::fs::remove_file(profile.join("DevToolsActivePort"));
    let mut child = launch(
        bin,
        profile,
        &["--headless=new", "--remote-debugging-port=0", "about:blank"],
    )?;
    let result = read_cookies(profile, &mut child);
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// Whether the cookie database lists every cookie libgm needs. Names and
/// hosts are stored unencrypted. The database is copied first because the
/// browser holds it open.
fn has_google_messages_cookies(db: &Path) -> bool {
    if !db.exists() {
        return false;
    }
    let tmp = std::env::temp_dir().join(format!("tandem-cookies-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let copy = tmp.join("Cookies");
    let ok = std::fs::copy(db, &copy).is_ok() && {
        let journal = db.with_file_name("Cookies-journal");
        if journal.exists() {
            let _ = std::fs::copy(&journal, tmp.join("Cookies-journal"));
        }
        names_in(&copy).is_some_and(|rows| pick(&rows).is_some())
    };
    let _ = std::fs::remove_dir_all(&tmp);
    ok
}

fn names_in(db: &Path) -> Option<Vec<(String, String, String)>> {
    let conn = rusqlite::Connection::open(db).ok()?;
    let mut stmt = conn
        .prepare("SELECT name, host_key FROM cookies WHERE host_key IN ('.google.com', 'messages.google.com')")
        .ok()?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                String::new(),
                r.get::<_, String>(1)?,
            ))
        })
        .ok()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .ok()?;
    Some(rows)
}

fn read_cookies(profile: &Path, child: &mut Child) -> Result<HashMap<String, String>, String> {
    let failed =
        || "Couldn't read the Google sign-in back from the browser. Try again.".to_string();
    // The browser writes "<port>\n<browser ws path>" once DevTools is listening.
    let started = Instant::now();
    let (port, path) = loop {
        if !matches!(child.try_wait(), Ok(None)) || started.elapsed() > Duration::from_secs(20) {
            return Err(failed());
        }
        if let Ok(s) = std::fs::read_to_string(profile.join("DevToolsActivePort")) {
            let mut lines = s.lines();
            if let (Some(port), Some(path)) = (lines.next(), lines.next()) {
                break (port.trim().to_string(), path.trim().to_string());
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut ws = connect(&port, &path).ok_or_else(failed)?;
    let mut id = 0;
    let res = call(&mut ws, &mut id, "Storage.getCookies").ok_or_else(failed)?;
    let _ = call(&mut ws, &mut id, "Browser.close");
    let all: Vec<(String, String, String)> = res["cookies"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let s = |k: &str| c[k].as_str().unwrap_or_default().to_string();
            (s("name"), s("value"), s("domain"))
        })
        .collect();
    pick(&all).ok_or_else(failed)
}

fn connect(port: &str, path: &str) -> Option<WebSocket<TcpStream>> {
    let stream = TcpStream::connect(("127.0.0.1", port.parse::<u16>().ok()?)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let (ws, _) = tungstenite::client(format!("ws://127.0.0.1:{port}{path}"), stream).ok()?;
    Some(ws)
}

/// Send a DevTools command and wait for its result.
fn call(ws: &mut WebSocket<TcpStream>, id: &mut u64, method: &str) -> Option<Value> {
    *id += 1;
    ws.send(Message::text(
        json!({ "id": *id, "method": method }).to_string(),
    ))
    .ok()?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_reports_progress_without_deadlocking() {
        let state = Arc::new(Mutex::new(State::Running));
        *CURRENT.lock().unwrap() = Some(Session {
            state: state.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
        });
        assert!(matches!(poll(), Poll::Pending));
        assert!(matches!(poll(), Poll::Pending));
        assert!(is_open());
        *state.lock().unwrap() = State::Done(HashMap::from([("SID".to_string(), "s".to_string())]));
        assert!(matches!(poll(), Poll::Done(c) if c["SID"] == "s"));
        assert!(matches!(poll(), Poll::Closed));
        assert!(!is_open());
    }
}
