//! Google sign-in through the user's own Chrome (or another Chromium browser).
//!
//! Tandem opens the Google Messages sign-in page in the user's browser, where
//! they're usually already signed in to Google and passkeys work. Once that
//! page reaches messages.google.com, the browser's cookie store holds the
//! Google cookies libgm needs. Tandem reads them from the profile's `Cookies`
//! database and decrypts them with the browser's "Safe Storage" key from the
//! login keychain (macOS asks the user to allow this).
//!
//! Chrome profiles can't be driven over DevTools any more (Chrome 136+ refuses
//! remote debugging on the default profile), so reading the store is the only
//! way to reuse an existing sign-in.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::google_signin::{pick, Poll, START_URL};

pub struct Browser {
    /// Name for `open -a`.
    pub app: &'static str,
    /// Profile root under ~/Library/Application Support.
    dir: &'static str,
    /// Keychain service holding the cookie encryption password.
    keychain: &'static str,
}

const BROWSERS: &[Browser] = &[
    Browser {
        app: "Google Chrome",
        dir: "Google/Chrome",
        keychain: "Chrome Safe Storage",
    },
    Browser {
        app: "Arc",
        dir: "Arc/User Data",
        keychain: "Arc Safe Storage",
    },
    Browser {
        app: "Brave Browser",
        dir: "BraveSoftware/Brave-Browser",
        keychain: "Brave Safe Storage",
    },
    Browser {
        app: "Microsoft Edge",
        dir: "Microsoft Edge",
        keychain: "Microsoft Edge Safe Storage",
    },
    Browser {
        app: "Vivaldi",
        dir: "Vivaldi",
        keychain: "Vivaldi Safe Storage",
    },
    Browser {
        app: "Chromium",
        dir: "Chromium",
        keychain: "Chromium Safe Storage",
    },
];

/// How long to wait for the sign-in to land in the cookie store. Chrome
/// writes cookies to disk in batches, up to ~30 seconds after they change.
const TIMEOUT: Duration = Duration::from_secs(300);

fn app_support() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
}

fn installed(app: &str) -> bool {
    let name = format!("{app}.app");
    let home = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Applications").join(&name));
    Path::new("/Applications").join(&name).exists() || home.is_some_and(|p| p.exists())
}

/// Whether macOS lets Tandem read the browser's profile. Chrome's data folder
/// is protected; reading it needs Full Disk Access.
pub fn can_read() -> bool {
    match (browser(), app_support()) {
        (Some(b), Some(support)) => std::fs::File::open(support.join(b.dir).join("Local State")).is_ok(),
        _ => false,
    }
}

/// The first installed Chromium browser that has a profile on disk.
pub fn browser() -> Option<&'static Browser> {
    let support = app_support()?;
    BROWSERS
        .iter()
        .find(|b| installed(b.app) && support.join(b.dir).exists())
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

/// Open the sign-in page in the user's browser and start watching its
/// cookie store. Returns false if no Chromium browser is set up.
pub fn open() -> bool {
    let mut cur = CURRENT.lock().unwrap();
    if let Some(s) = cur.as_ref() {
        if matches!(*s.state.lock().unwrap(), State::Running) {
            open_in(browser().map_or("Google Chrome", |b| b.app));
            return true;
        }
    }
    let Some(b) = browser() else {
        return false;
    };
    if !open_in(b.app) {
        return false;
    }
    *LAST_ERROR.lock().unwrap() = None;
    let state = Arc::new(Mutex::new(State::Running));
    let cancel = Arc::new(AtomicBool::new(false));
    std::thread::spawn({
        let state = state.clone();
        let cancel = cancel.clone();
        move || {
            let result = watch(b, &cancel);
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

/// Open the sign-in page in `app` without waiting on the UI thread.
fn open_in(app: &str) -> bool {
    match Command::new("open").args(["-a", app, START_URL]).spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
            true
        }
        Err(e) => {
            tracing::warn!("opening {app}: {e}");
            false
        }
    }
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

pub fn close() {
    if let Some(s) = CURRENT.lock().unwrap().as_ref() {
        s.cancel.store(true, Ordering::Relaxed);
    }
}

/// Wait until a profile has the Google Messages cookies, then decrypt them.
fn watch(b: &Browser, cancel: &AtomicBool) -> Result<HashMap<String, String>, String> {
    let root = app_support().ok_or("no home folder")?.join(b.dir);
    let started = Instant::now();
    let mut unreadable = None;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        if started.elapsed() > TIMEOUT {
            return Err(unreadable.unwrap_or_else(|| {
                format!("Didn't see a Google Messages sign-in in {} after 5 minutes. Make sure messages.google.com opened, then try again.", b.app)
            }));
        }
        let mut best: Option<(i64, Vec<Row>)> = None;
        for profile in profiles(&root) {
            match read_rows(&profile.join("Cookies")) {
                Ok((rows, _)) => {
                    let plain: Vec<_> = rows
                        .iter()
                        .map(|r| (r.name.clone(), String::new(), r.host.clone()))
                        .collect();
                    if pick(&plain).is_none() {
                        continue;
                    }
                    let osid = rows
                        .iter()
                        .filter(|r| r.name == "OSID")
                        .map(|r| r.updated)
                        .max()
                        .unwrap_or(0);
                    if best.as_ref().is_none_or(|(t, _)| osid > *t) {
                        best = Some((osid, rows));
                    }
                }
                Err(e) => unreadable = Some(e),
            }
        }
        if let Some((_, rows)) = best {
            let key = keychain_key(b)?;
            let all: Vec<(String, String, String)> = rows
                .into_iter()
                .filter_map(|r| Some((r.name.clone(), r.decrypt(&key)?, r.host)))
                .collect();
            return pick(&all).ok_or_else(|| {
                "Couldn't decrypt the Google cookies from the browser.".to_string()
            });
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Profile folders: Default, Profile 1, … as listed in "Local State".
fn profiles(root: &Path) -> Vec<PathBuf> {
    let state: serde_json::Value = std::fs::read_to_string(root.join("Local State"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if let Some(cache) = state["profile"]["info_cache"].as_object() {
        return cache.keys().map(|k| root.join(k)).filter(|p| p.join("Cookies").exists()).collect();
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            (name == "Default" || name.starts_with("Profile ")) && p.join("Cookies").exists()
        })
        .collect()
}

struct Row {
    host: String,
    name: String,
    value: String,
    encrypted: Vec<u8>,
    /// Chrome time (µs since 1601) the cookie was last set.
    updated: i64,
    /// Newer databases prefix the plaintext with SHA-256(host).
    hashed: bool,
}

impl Row {
    fn decrypt(&self, key: &[u8; 16]) -> Option<String> {
        use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
        if self.encrypted.is_empty() {
            return (!self.value.is_empty()).then(|| self.value.clone());
        }
        let data = self.encrypted.strip_prefix(b"v10")?;
        let mut buf = data.to_vec();
        let plain = cbc::Decryptor::<aes::Aes128>::new(key.into(), &[b' '; 16].into())
            .decrypt_padded_mut::<Pkcs7>(&mut buf)
            .ok()?;
        let plain = if self.hashed && plain.len() >= 32 {
            &plain[32..]
        } else {
            plain
        };
        String::from_utf8(plain.to_vec()).ok()
    }
}

/// Read the Google cookies from a copy of a profile's cookie database (the
/// browser keeps the original locked).
fn read_rows(db: &Path) -> Result<(Vec<Row>, i64), String> {
    let tmp = std::env::temp_dir().join(format!("tandem-cookies-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let copy = tmp.join("Cookies");
    let denied = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            "macOS didn't let Tandem read the browser's cookies. Allow it when asked, or give Tandem Full Disk Access in System Settings → Privacy & Security.".to_string()
        } else {
            e.to_string()
        }
    };
    std::fs::copy(db, &copy).map_err(denied)?;
    for ext in ["-journal", "-wal"] {
        let side = db.with_file_name(format!("Cookies{ext}"));
        let dst = tmp.join(format!("Cookies{ext}"));
        let _ = std::fs::remove_file(&dst);
        if side.exists() {
            let _ = std::fs::copy(&side, &dst);
        }
    }
    let result = (|| -> rusqlite::Result<(Vec<Row>, i64)> {
        let conn = rusqlite::Connection::open(&copy)?;
        let version: i64 = conn
            .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
                r.get::<_, String>(0)
            })
            .map(|v| v.parse().unwrap_or(0))
            .unwrap_or(0);
        let mut stmt = conn.prepare(
            "SELECT host_key, name, value, encrypted_value, MAX(creation_utc, last_update_utc) FROM cookies
             WHERE host_key IN ('.google.com', 'messages.google.com')",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Row {
                    host: r.get(0)?,
                    name: r.get(1)?,
                    value: r.get(2)?,
                    encrypted: r.get(3)?,
                    updated: r.get(4)?,
                    hashed: version >= 24,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((rows, version))
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result.map_err(|e| format!("Couldn't read the browser's cookies: {e}"))
}

/// The browser's cookie key, from its "Safe Storage" keychain password.
fn keychain_key(b: &Browser) -> Result<[u8; 16], String> {
    let out = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-w", "-s", b.keychain])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("Tandem needs access to \"{}\" in your keychain to read the Google sign-in. Try again and click Allow.", b.keychain));
    }
    let password = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password.as_bytes(), b"saltysalt", 1003, &mut key);
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
    use sha1::Digest;

    #[test]
    fn poll_reports_progress_without_deadlocking() {
        let state = Arc::new(Mutex::new(State::Running));
        *CURRENT.lock().unwrap() = Some(Session { state: state.clone(), cancel: Arc::new(AtomicBool::new(false)) });
        assert!(matches!(poll(), Poll::Pending));
        assert!(matches!(poll(), Poll::Pending));
        assert!(is_open());
        *state.lock().unwrap() = State::Done(HashMap::from([("SID".to_string(), "s".to_string())]));
        assert!(matches!(poll(), Poll::Done(c) if c["SID"] == "s"));
        assert!(matches!(poll(), Poll::Closed));
        assert!(!is_open());
    }

    #[test]
    fn decrypts_chrome_cookie_values() {
        let mut key = [0u8; 16];
        pbkdf2::pbkdf2_hmac::<sha1::Sha1>(b"peanuts", b"saltysalt", 1003, &mut key);
        let host_hash = sha1::Sha1::digest(b"x"); // any 32 bytes stand in for SHA-256(host)
        let mut plain = [host_hash.as_slice(), &[0u8; 12]].concat();
        plain.extend_from_slice(b"secret");
        let len = plain.len();
        let mut buf = plain.clone();
        buf.resize(len + 16, 0);
        let enc = cbc::Encryptor::<aes::Aes128>::new(&key.into(), &[b' '; 16].into())
            .encrypt_padded_mut::<Pkcs7>(&mut buf, len)
            .unwrap()
            .to_vec();
        let row = Row {
            host: ".google.com".into(),
            name: "SID".into(),
            value: String::new(),
            encrypted: [b"v10".as_slice(), &enc].concat(),
            updated: 0,
            hashed: true,
        };
        assert_eq!(row.decrypt(&key).as_deref(), Some("secret"));
    }
}
