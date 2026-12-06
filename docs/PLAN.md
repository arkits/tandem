# Tandem — Plan

A polished, KDE Connect–compatible client. macOS first, then Linux and Windows.

Status: draft v0.1 (2026-12-05). Open questions are at the bottom.

---

## 1. Goals and non-goals

**Goals**
- Works with the stock **KDE Connect Android app** (and iOS / Linux peers) with no changes on the phone side.
- Feels like a first-class Mac app: menu bar presence, a real main window, native notifications, Share menu, Finder integration, Shortcuts, Spotlight-quality search.
- **Messages is the flagship feature**: a full conversation browser (threads, history, search, MMS images, group chats, reply, new message), as good as Messages.app for a phone that isn't an iPhone.
- The core is written once and shared across platforms. Only the UI layer is per-platform.

**Non-goals (for v1)**
- Bluetooth transport (LAN only; add it later).
- Shipping our own Android app. We stay compatible with upstream. We may propose upstream protocol extensions later.
- Driving the phone's screen (scrcpy-style mirroring). That's out of scope.

---

## 2. Protocol summary (protocol v8)

Sources: `kdeconnect-kde/core/**`, `kdeconnect-android`, and Soduto's `protocol.md` (the best written spec available).

### 2.1 Framing
- Each packet is one compact JSON object followed by `\n`:
  `{"id": <ms epoch>, "type": "kdeconnect.<plugin>[.<sub>]", "body": {...}, "payloadSize"?: n, "payloadTransferInfo"?: {"port": p}}`
- Binary payloads (files, MMS attachments, album art) are **never sent inline**. The sender opens a TLS listener on **1739–1764** and puts the port in `payloadTransferInfo`. The receiver connects, reads exactly `payloadSize` bytes, and closes.

### 2.2 Identity
- `deviceId`: a UUIDv4 with dashes removed, lowercase, matching `^[a-zA-Z0-9_-]{32,38}$`. It must also be the certificate's CN.
- The certificate is self-signed. The KDE desktop now uses **EC P-256** (older peers used RSA-2048). Subject: `CN=<deviceId>, O=KDE, OU=Kde connect`. Validity runs from now−1y to now+10y. Signed with SHA-512.
- `deviceName` is at most 32 characters, stripped of `"',;:.!?()[]<>`. `deviceType` is one of: `desktop | laptop | phone | tablet | tv`.

### 2.3 Discovery (LAN)
- **UDP broadcast** to port **1716**: `kdeconnect.identity` with `{deviceId, deviceName, protocolVersion: 8, tcpPort}`.
- **mDNS**: service `_kdeconnect._udp`, instance name = deviceId, TXT records `id`, `name`, `type`, `protocol=8`. We browse and advertise with Bonjour (`NWBrowser` / `NWListener`) on macOS, and with an mdns crate on other platforms.
- The device listens for TCP on the first free port in **1716–1764**.
- Required: a rate limit per IP and per deviceId, and a downgrade guard (refuse a paired device whose protocol version went down).

### 2.4 Connection handshake (the tricky part)
1. Discovery tells A about B. A opens a **TCP** connection to B.
2. A sends a plaintext `kdeconnect.identity` containing `{deviceId, deviceName, protocolVersion, targetDeviceId, targetProtocolVersion}`. B rejects it if the target fields don't match B.
3. **The TLS roles are inverted.** The TCP *client* (A) acts as the **TLS server**, and the TCP server (B) acts as the TLS client. Both sides present certificates (mutual TLS).
   - Unpaired peers: any certificate is accepted (TOFU).
   - Paired peers: the certificate must equal the pinned one byte for byte.
4. Over TLS, both sides send the full `kdeconnect.identity` with `incomingCapabilities` / `outgoingCapabilities`. `deviceId` and `protocolVersion` must match the plaintext step. The certificate CN must equal `deviceId`.
5. A peer that isn't paired may only send `kdeconnect.pair` packets. Drop everything else.

### 2.5 Pairing
- Request: `kdeconnect.pair {pair: true, timestamp: <unix secs>}`. Accept: `{pair: true}`. Reject or unpair: `{pair: false}`. Timeout is about 30s. Clocks may differ by at most a small window.
- **Verification code** (shown on both screens):
  `SHA256( max(pubA_DER, pubB_DER) || min(pubA_DER, pubB_DER) || ascii(timestamp) )` → first 8 hex characters, uppercase.
- On success, pin the peer's certificate plus its protocol version.

### 2.6 Plugin surface (packet types)

| Feature | We receive | We send | Priority |
|---|---|---|---|
| Ping | `ping` | `ping` | M1 |
| Battery | `battery` | `battery`, `battery.request` | M1 |
| Connectivity (signal) | `connectivity_report` | `.request` | M1 |
| Clipboard | `clipboard`, `clipboard.connect` | same | M2 |
| Share (files/URLs/text) | `share.request` | `share.request`, `share.request.update` | M2 |
| Notifications mirror | `notification` | `notification.request/.reply/.action` | M2 |
| **SMS / MMS** | `sms.messages`, `sms.attachment_file` | `sms.request`, `sms.request_conversations`, `sms.request_conversation`, `sms.request_attachment` | **M3** |
| Contacts | `contacts.response_uids_timestamps`, `contacts.response_vcards` | `contacts.request_all_uids_timestamps`, `contacts.request_vcards_by_uid` | **M3** |
| Telephony (calls) | `telephony` | `telephony.request_mute` | M3 |
| Find my phone | — | `findmyphone.request` | M2 |
| Media control (both ways) | `mpris`, `mpris.request` | same | M4 |
| Remote input (phone as trackpad) | `mousepad.request` | `mousepad.echo`, `mousepad.keyboardstate` | M4 |
| Presenter | `presenter` | — | M4 |
| Run command | `runcommand.request` | `runcommand` | M4 |
| System volume | `systemvolume.request` | `systemvolume` | M4 |
| SFTP browse phone | `sftp` | `sftp.request` | M5 |
| Lock, digitizer, virtualmonitor | … | … | later |

**SMS protocol notes**
- `request_conversations` → the phone sends one `sms.messages` per thread, containing that thread's latest message.
- `request_conversation {threadID, rangeStartTimestamp?, numberToRequest?}` gives paginated history.
- Message fields: `event`, `body`, `addresses[]`, `date`, `type`, `thread_id`, `read`, `sub_id`, `attachments[{part_id, mime_type, encoded_thumbnail, unique_identifier}]`.
- Sending: `sms.request {version: 2, addresses, messageBody, attachments?[{fileName, base64EncodedFile, mimeType}], sub_id?}`.
- Full attachments come from `request_attachment {part_id, unique_identifier}` and arrive as `attachment_file` with a payload.
- Contact names and avatars come from vCards (the contacts plugin), cached by UID and timestamp.
- Gotchas: a heavy SMS user can have tens of thousands of threads, and stock Android sends all of them unbounded. Fetch lazily, persist locally, and update incrementally.

---

## 3. Architecture — all Rust, UI in GPUI (via `gpui-kit` / `gpui-component`)

```
┌──────────────────────── app (single Rust binary per OS) ─────────────────────┐
│ ui        : GPUI + gpui-component (sidebar, lists, chat bubbles, theming)     │
│ platform  : thin per-OS glue — macOS via objc2: NSStatusItem menu bar,        │
│             UNUserNotifications (inline reply), Keychain, SMAppService login, │
│             NSPasteboard, NSSharingService; Linux: ksni tray, notify-rust,    │
│             libsecret; Windows: tray, WinRT toasts, Credential Manager        │
├──────────────────────────── core crate (no UI deps) ─────────────────────────┤
│ transport : UDP + mDNS discovery, TCP, rustls (inverted roles, TOFU+pinning)  │
│ session   : identity, pairing state machine, capability negotiation           │
│ payloads  : upload/download jobs on 1739-1764 with progress                   │
│ plugins   : typed packet structs (serde) + per-plugin state machines          │
│ store     : SQLite (devices, pinned certs, SMS cache + FTS5, contacts)        │
│ api       : async command/event channel consumed by the UI                    │
└──────────────────────────────────────────────────────────────────────────────┘
  + `cli` crate (headless daemon / debug / scripting) + `testpeer` conformance harness
  + (later, optional) tiny Swift targets only where Apple requires an app extension:
    Share extension, Finder Quick Action, App Intents — they talk to the app over XPC/socket.
```

**Workspace layout**
```
crates/core       protocol, crypto, storage, plugins (pure Rust, heavily tested)
crates/platform   trait PlatformServices + mac/linux/windows impls
crates/app        GPUI app: windows, views, state
crates/cli        headless tool (pair, send, sms dump, packet log)
crates/testpeer   fake KDE Connect peer + golden JSON transcripts
macos/            bundle Info.plist, entitlements, icons, (later) Swift extensions
```

**Why GPUI**: one UI codebase for all three OSes, GPU-rendered, and fast. Zed proves it ships well on macOS, Linux, and Windows. gpui-component gives us 60+ components (virtualized lists, inputs, theming) instead of building widgets from scratch.

**Trade-offs we accept**
- GPUI is custom-rendered, not AppKit. Mac polish comes from design discipline: SF fonts, vibrancy-like materials, native traffic lights, and system accent colors. AppKit widgets won't do it for us.
- The menu bar popover, notifications, and app extensions are outside GPUI. We write them per OS against the `platform` trait.
- The GPUI API still churns. We pin a git rev or version and upgrade deliberately.

**Key crates**: `gpui-kit`/`gpui-component`, `tokio` (bridged to GPUI's executor), `rustls` + custom verifiers, `rcgen` (P-256 self-signed cert), `serde_json`, `mdns-sd`, `rusqlite` (FTS5), `objc2` + `objc2-app-kit`/`objc2-user-notifications`, `keyring`.

**Distribution (macOS)**: a `.app` bundle built with cargo-bundle or a custom script, not sandboxed (broadcast UDP, synthetic input), Developer ID signed and notarized, auto-updated through a Sparkle-equivalent (e.g. `self_update`, or Sparkle via a small framework embed).

## 4. macOS UX (what "highly polished" means here)

- **Menu bar extra**: devices with battery and signal, quick actions (Ping, Find phone, Send file, Send clipboard), and recent notifications.
- **Main window** (sidebar layout):
  - **Messages**: thread list with avatars and unread badges, chat bubbles, inline MMS thumbnails with a full-size Quick Look, group-chat participants, SIM picker, drag-and-drop images to send, ⌘F full-text search across all threads, and pinned threads.
  - **Notifications**: the phone's notification feed, grouped by app, with inline reply and actions.
  - **Files**: transfer history, a drop zone, and (later) phone storage browsing over SFTP.
  - **Device**: battery, signal, media now-playing, a remote-input pad, and plugin toggles.
- Native **UNUserNotifications** for SMS, with *inline reply from the banner*, calls, and mirrored notifications.
- (later, Swift) **Share extension** and **Finder Quick Action**: "Send to Pixel".
- (later, Swift) **Shortcuts / App Intents**: Send SMS, Ping, Find my phone, Send file, Get battery.
- **Onboarding**: a guided first run (Local Network permission → discover → pair with the verification code shown big on both screens) plus a QR or manual-IP fallback for networks that block broadcast.
- Diagnostics pane: live packet log, discovery status, and a "why can't I see my phone" checklist.

---

## 5. Milestones

| # | Milestone | Exit criteria |
|---|---|---|
| **M0** | Repo, CI, skeleton | Cargo workspace + Xcode project; GitHub Actions (cargo test, clippy, xcodebuild); license; README |
| **M1** | Core link | Discover → connect → pair with stock Android KDE Connect from the CLI; ping, battery, and connectivity working; integration tests against a fake peer |
| **M2** | Mac app MVP | GPUI main window + objc2 menu bar; clipboard, share (send and receive files), notification mirroring, find my phone; signed DMG |
| **M3** | **Messages** | Conversation list, paginated history, SQLite cache + FTS, contacts and avatars, send SMS and MMS, attachments, notification reply, telephony |
| **M4** | Breadth | Media control (both directions), remote input, presenter, run command, system volume, App Intents, Share extension |
| **M5** | Phone files + 1.0 polish | SFTP browser, accessibility pass, localization scaffolding, Sparkle, website |
| **M6** | Linux | same GPUI app + Linux platform impl (tray, notifications, libsecret), Flatpak/AppImage |
| **M7** | Windows | same GPUI app + Windows platform impl, MSIX/installer |

Testing strategy:
- A **protocol conformance harness**: a fake peer in Rust that replays recorded packet transcripts (golden JSON fixtures).
- Interop CI against the `kdeconnect-kde` daemon running in a Linux container (Linux↔our-core over loopback).
- Manual matrix: Android stock app, Soduto, GSConnect/Valent, and KDE desktop.

---

## 6. Risks

- **Inverted-role mutual TLS with self-signed certs.** rustls needs custom verifiers. We'll spike it first in M1.
- **Android limitations**: clipboard sync from phone to Mac is blocked on Android 10+ unless done manually; notification contents are hidden for sensitive apps on Android 15+; storage access is restricted on Android 11+. These are upstream limits we can only document.
- **Unbounded SMS sync** on big inboxes: lazy loading plus a local cache. We might propose an upstream pagination extension, as Soduto did.
- **Local Network privacy prompts and firewalls**: onboarding plus a manual-IP fallback.
- **License**: see Q1. Copying KDE or Soduto code makes the project GPL. A clean-room implementation from the protocol spec leaves the license choice open.
- **GPUI maturity**: the API churns, accessibility (VoiceOver) is limited, and there are few non-Zed apps to learn from. Mitigation: keep `core` UI-agnostic so a UI swap is possible.

---

## Decisions (2026-12-05)

| Topic | Decision |
|---|---|
| Phone side | Stock **KDE Connect** and **Zorin Connect** Android apps only. No protocol extensions and no companion app for now. |
| Distribution | Deferred. |
| Minimum macOS | 14+ |
| Look & feel | macOS-native with Liquid Glass. Styles are **composable**: views read tokens from `style.rs`, and switching styles (Liquid Glass ↔ Classic) is live. |
| Focus | **Messages + notification sync** come first. Other plugins come later. |
| UI toolkit | gpui-kit 0.12 (Longbridge). The toolchain is pinned to Rust 1.100. |

### Answers to open questions

- **Bluetooth is not needed for Messages.** The SMS plugin doesn't depend on the transport, and LAN carries everything. Bluetooth would only matter when there's no shared Wi-Fi, so it stays out of v1.
- **RCS / reactions are not possible today.** The Android app reads only the system `Telephony` SMS/MMS provider. Google Messages keeps RCS chats in its own private database, so **RCS conversations will not appear**. Tapbacks/reactions show up only as the plain-text fallback SMS. Supporting RCS would require a phone-side change, which we're avoiding for now. MMS (pictures, group chats) is supported.
  - *Update 2026-12-05:* RCS now works without a phone-side change by pairing with Google Messages for web through the `tandem-gm` helper (libgm from mautrix-gmessages, AGPL, run as a separate process). When linked, it becomes the message source for that phone. See the README's RCS section.
- **Coexistence with Soduto / the KDE daemon:** it works. The UDP port 1716 is bound with `SO_REUSEPORT`, and TCP takes the next free port in 1716–1764. Each app has its own device ID, so the phone sees **two separate computers**. The cost is duplicate notifications on the Mac if both apps are paired. Plan: detect another KDE Connect client on the same host (an mDNS entry that resolves to us) and warn in onboarding.
- **Android rate limits** connections per IP (1s). Simultaneous dial-ins get reset. The core retries once.

## POC status

Done:
- Protocol core with 13 tests, including loopback end-to-end tests (pairing, SMS sync and pagination, contacts, notification icon payloads, send, certificate-pinning rejection).
- Real-device interop: TLS and identity exchange with a Pixel running stock KDE Connect.
- GPUI app: sidebar (device, battery, signal, Ping, Find phone), conversation list (contacts, avatars, unread, search including message bodies), thread (bubbles, grouping, time headers, MMS thumbnails, paging to older messages on scroll-up), composer/send, new message, notifications (icons, reply, actions, dismiss), pairing (code display, accept/reject), and live switching between Liquid Glass and Classic.

Done since:
- SQLite cache: history and contacts load instantly, contacts sync incrementally, and catch-up after a reconnect does not trigger banners.
- Menu bar extra: template icon with an unread count, a glass popover (device vitals, recent threads, notifications, quick actions) and a native right-click menu. The app keeps running with no windows open, and the Dock icon is optional.
- Settings window: name, Dock and menu bar, style and appearance, banners, devices (pair, unpair, forget stale identities), about.
- Lucide icons, drawn battery and signal glyphs, a virtualized conversation list, lazy list recomputation, and optimized dependencies in dev builds.

Done since (plugins):
- Clipboard (both ways, with `clipboard.connect` timestamps), share (files streamed both ways with progress, links, text; safe file names, no overwrites), telephony (ringing/talking/missed, mute ringer), find my Mac, MPRIS both ways (control the phone's players with album art; the phone controls Music/Spotify), system volume, remote input (pointer, scroll, clicks, text and special keys via CGEvent), run command (`commands.json`, KDE format), SFTP browsing (sshfs or an SFTP app), the Mac's battery, full-size MMS attachments, sending MMS with attachments.
- Host integration goes through the `Desktop` trait (`tandem-core/src/desktop.rs`); the macOS implementation is `crates/tandem/src/desktop.rs`. Loopback tests cover every plugin (`tests/plugins.rs`).
- Not done: presenter, lock, sending Mac notifications to the phone, pausing media during calls, Bluetooth.

Next:
1. FTS5 search over the cache (search is in-memory today).
2. Native notifications through UNUserNotificationCenter with inline reply. This needs an app bundle; the POC uses `osascript`.
3. App bundle (cargo-bundle) with an icon, plus the private key in the Keychain.
4. Bundle and sign (cargo-bundle), plus a Keychain-stored private key.
5. Try the new plugins against a real phone (remote input scroll direction, Android's album art and SFTP replies).
