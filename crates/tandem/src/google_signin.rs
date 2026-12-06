//! A small sign-in window for pairing Google Messages through a Google account.
//!
//! Newer Google Messages builds pair with computers through the Google account
//! instead of a QR code. Tandem opens messages.google.com in a WebKit window,
//! the user signs in there, and the Google cookies it ends up with are handed
//! to the `tandem-gm` helper, which then asks the phone to confirm an emoji.
//! The window uses a throwaway cookie store, so nothing stays behind.
//!
//! WebKit windows can't use google.com passkeys, so when Chrome (or another
//! Chromium browser) is installed the sign-in happens there instead; see
//! `chrome_signin` and `chrome_fresh`. This window is the fallback.

use std::collections::HashMap;

pub const START_URL: &str =
    "https://accounts.google.com/AccountChooser?continue=https://messages.google.com/web/config";

/// Cookies libgm needs, with the domain each one must come from.
const COOKIES: &[(&str, &str, bool)] = &[
    ("SID", ".google.com", true),
    ("HSID", ".google.com", true),
    ("SSID", ".google.com", true),
    ("APISID", ".google.com", true),
    ("SAPISID", ".google.com", true),
    ("OSID", "messages.google.com", true),
    ("__Secure-1PSIDTS", ".google.com", false),
];

pub enum Poll {
    /// The window is open and sign-in isn't finished.
    Pending,
    /// The user closed the window.
    Closed,
    /// Signed in; these are the cookies to pair with.
    Done(HashMap<String, String>),
}

/// Pick the cookies libgm wants from (name, value, domain) triples, or `None`
/// while a required one is still missing.
pub fn pick(all: &[(String, String, String)]) -> Option<HashMap<String, String>> {
    let mut out = HashMap::new();
    for (name, domain, required) in COOKIES {
        let want = domain.trim_start_matches('.');
        let found = all
            .iter()
            .filter(|(n, _, _)| n == name)
            .find(|(_, _, d)| d.trim_start_matches('.') == want)
            .map(|(_, v, _)| v.clone());
        match found {
            Some(v) => {
                out.insert(name.to_string(), v);
            }
            None if *required => return None,
            None => {}
        }
    }
    Some(out)
}

/// Where sign-in is happening.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The user's own browser profile (needs Full Disk Access).
    ExistingBrowser,
    /// A separate browser window with a temporary profile.
    FreshBrowser,
    /// Tandem's WebKit window (no passkeys).
    WebKit,
}

/// Start sign-in: reuse the browser's login if Tandem may read its profile,
/// else a separate browser window, else a WebKit window.
pub fn open() -> bool {
    if crate::chrome_signin::can_read() && crate::chrome_signin::open() {
        tracing::info!("google sign-in: reusing the browser's login");
        return true;
    }
    if crate::chrome_fresh::open() {
        tracing::info!("google sign-in: separate browser window (no Full Disk Access)");
        return true;
    }
    tracing::info!("google sign-in: WebKit window");
    webkit::open()
}

pub fn mode() -> Option<Mode> {
    if crate::chrome_signin::is_open() {
        Some(Mode::ExistingBrowser)
    } else if crate::chrome_fresh::is_open() {
        Some(Mode::FreshBrowser)
    } else if webkit::is_open() {
        Some(Mode::WebKit)
    } else {
        None
    }
}

pub fn is_open() -> bool {
    mode().is_some()
}

pub fn poll() -> Poll {
    for p in [crate::chrome_signin::poll, crate::chrome_fresh::poll, webkit::poll] {
        match p() {
            Poll::Closed => {}
            other => return other,
        }
    }
    Poll::Closed
}

pub fn close() {
    crate::chrome_signin::close();
    crate::chrome_fresh::close();
    webkit::close();
}

#[cfg(not(target_os = "macos"))]
mod webkit {
    pub fn open() -> bool {
        false
    }
    pub fn is_open() -> bool {
        false
    }
    pub fn poll() -> super::Poll {
        super::Poll::Closed
    }
    pub fn close() {}
}

#[cfg(target_os = "macos")]
mod webkit {
    use std::cell::RefCell;
    use std::ptr::NonNull;
    use std::rc::Rc;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowStyleMask};
    use objc2_foundation::{
        NSArray, NSHTTPCookie, NSPoint, NSRect, NSSize, NSString, NSURLRequest, NSURL,
    };
    use objc2_web_kit::{WKWebView, WKWebViewConfiguration, WKWebsiteDataStore};

    use super::{pick, Poll, START_URL as START};
    // Google refuses sign-in from browsers it doesn't recognise; WKWebView's
    // default user agent lacks the Safari version token.
    const USER_AGENT: &str =
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

    type Jar = Rc<RefCell<Vec<(String, String, String)>>>;

    struct SignIn {
        window: Retained<NSWindow>,
        web: Retained<WKWebView>,
        jar: Jar,
    }

    thread_local! {
        static CURRENT: RefCell<Option<SignIn>> = const { RefCell::new(None) };
    }

    /// Open the sign-in window (or bring the open one forward).
    pub fn open() -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        CURRENT.with(|cur| {
            let mut cur = cur.borrow_mut();
            if let Some(s) = cur.as_ref() {
                if s.window.isVisible() {
                    s.window.makeKeyAndOrderFront(None);
                    return true;
                }
            }
            unsafe {
                let config = WKWebViewConfiguration::new(mtm);
                config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
                let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(480., 640.));
                let web =
                    WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config);
                web.setCustomUserAgent(Some(&NSString::from_str(USER_AGENT)));
                let Some(url) = NSURL::URLWithString(&NSString::from_str(START)) else {
                    return false;
                };
                web.loadRequest(&NSURLRequest::requestWithURL(&url));

                let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm),
                    frame,
                    NSWindowStyleMask::Titled
                        | NSWindowStyleMask::Closable
                        | NSWindowStyleMask::Resizable,
                    NSBackingStoreType::Buffered,
                    false,
                );
                window.setReleasedWhenClosed(false);
                window.setTitle(&NSString::from_str("Sign in to Google Messages"));
                window.setContentView(Some(&web));
                window.center();
                window.makeKeyAndOrderFront(None);
                *cur = Some(SignIn {
                    window,
                    web,
                    jar: Jar::default(),
                });
            }
            true
        })
    }

    pub fn is_open() -> bool {
        CURRENT.with(|cur| cur.borrow().as_ref().is_some_and(|s| s.window.isVisible()))
    }

    /// Check on the sign-in. Cookies are read asynchronously, so a result
    /// shows up on a later call.
    pub fn poll() -> Poll {
        CURRENT.with(|cur| {
            let mut cur = cur.borrow_mut();
            let Some(s) = cur.as_ref() else {
                return Poll::Closed;
            };
            if !s.window.isVisible() {
                *cur = None;
                return Poll::Closed;
            }
            let on_messages = unsafe { s.web.URL() }
                .and_then(|u| u.host())
                .is_some_and(|h| h.to_string() == "messages.google.com");
            let picked = if on_messages {
                pick(&s.jar.borrow())
            } else {
                None
            };
            if let Some(cookies) = picked {
                s.window.close();
                *cur = None;
                return Poll::Done(cookies);
            }
            let jar = s.jar.clone();
            let done = RcBlock::new(move |cookies: NonNull<NSArray<NSHTTPCookie>>| {
                let cookies = unsafe { cookies.as_ref() };
                *jar.borrow_mut() = cookies
                    .iter()
                    .map(|c| {
                        (
                            c.name().to_string(),
                            c.value().to_string(),
                            c.domain().to_string(),
                        )
                    })
                    .collect();
            });
            unsafe {
                s.web
                    .configuration()
                    .websiteDataStore()
                    .httpCookieStore()
                    .getAllCookies(&done)
            };
            Poll::Pending
        })
    }

    pub fn close() {
        CURRENT.with(|cur| {
            if let Some(s) = cur.borrow_mut().take() {
                s.window.close();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(n: &str, v: &str, d: &str) -> (String, String, String) {
        (n.into(), v.into(), d.into())
    }

    #[test]
    fn picks_cookies_by_domain() {
        let mut all = vec![
            c("SID", "s", ".google.com"),
            c("HSID", "h", ".google.com"),
            c("SSID", "ss", ".google.com"),
            c("APISID", "a", ".google.com"),
            c("SAPISID", "sa", ".google.com"),
            c("OSID", "wrong", "myaccount.google.com"),
        ];
        assert!(
            pick(&all).is_none(),
            "OSID must come from messages.google.com"
        );
        all.push(c("OSID", "o", "messages.google.com"));
        let got = pick(&all).unwrap();
        assert_eq!(got["OSID"], "o");
        assert_eq!(got["SID"], "s");
        assert!(!got.contains_key("__Secure-1PSIDTS"));
    }
}
