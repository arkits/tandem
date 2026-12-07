# Tandem

A polished, KDE Connect–compatible client for your phone and desktop, built for **macOS** first, with **Linux** and **Windows** to follow.

It is written in Rust. The UI uses [GPUI](https://www.gpui.rs/) via [gpui-kit](https://github.com/longbridge/gpui-kit) / [gpui-component](https://github.com/longbridge/gpui-component). Tandem works with the stock **KDE Connect** and **Zorin Connect** Android apps over protocol v8, with no changes on the phone.

> **Status:** proof of concept. Messages, notifications, pairing, battery and signal work against a real Android phone. Clipboard, file and link sharing, calls, find my phone/Mac, media and volume control, remote input, run command, phone file browsing and full-size MMS attachments are implemented and covered by loopback tests. See [docs/PLAN.md](docs/PLAN.md).

![Tandem](docs/screenshots/liquid-glass.png)

| Menu bar | Settings |
|---|---|
| ![Menu bar](docs/screenshots/menu-bar.png) | ![Settings](docs/screenshots/settings.png) |

![Notifications](docs/screenshots/notifications.png)


## Layout

```
crates/tandem-core   protocol v8: discovery (UDP + mDNS), inverted-role mutual TLS,
                     pairing, SMS/MMS, contacts (vCard), notifications, payloads
crates/tandem        the GPUI desktop app, with composable styles (src/style.rs)
crates/tandem-cli    headless client, plus a fake phone for UI work without hardware
```

## Run

You need Rust (pinned in `rust-toolchain.toml`) and, on macOS, Xcode (for Metal).

```sh
scripts/run-macos.sh                        # build, bundle and launch Tandem.app (recommended)
cargo run -p tandem                         # run unbundled (no native notifications)
cargo run -p tandem-cli -- devices          # discover devices
cargo run -p tandem-cli -- pair "Pixel"     # pair from the terminal
cargo run -p tandem-cli -- sms "Pixel"      # list conversations
cargo test -p tandem-core                   # unit tests + loopback end-to-end tests
```

`scripts/bundle-macos.sh release --universal` builds an arm64 + x86_64 app (and `tandem-cli`).

### CI and nightlies

GitHub Actions (`.github/workflows/ci.yml`) runs `cargo fmt --check`, clippy, the build and the tests on macOS, plus gofmt, `go vet` and build for `tandem-gm`, on every push to `main` and every pull request. `nightly.yml` runs daily at 08:00 UTC: if `main` has changed since the last nightly, it runs CI and then republishes the **nightly** pre-release on GitHub with a universal, ad-hoc-signed `Tandem.app` zip and `tandem-cli`. Start it by hand from the Actions tab (tick *force* to rebuild an unchanged `main`).

To develop the UI without a phone:

```sh
cargo run -p tandem-cli -- fake-phone --port 1760 --chatty 20 &
TANDEM_DATA_DIR=/tmp/tandem-dev TANDEM_NO_DISCOVERY=1 TANDEM_PEER=127.0.0.1:1760 cargo run -p tandem
```

Run it as an app bundle (`scripts/run-macos.sh`, or `scripts/bundle-macos.sh release`) to get native notifications. They're grouped per conversation; clicking one opens the thread, and you can reply right from the banner. Run unbundled, macOS attributes banners to Script Editor.

### RCS (optional)

KDE Connect can't see RCS chats: the Android app only reads the phone's SMS/MMS database. Tandem can also pair with Google Messages the way messages.google.com does. In Settings → RCS, choose **Sign In with Google…** (newer Google Messages builds pair through your Google account: sign in in the browser window Tandem opens, then tap the matching emoji on the phone) or **Use QR Code** (scan it in Google Messages → Device pairing). Sign-in uses a separate Chrome (or Chromium, Brave, Edge, Vivaldi) window with a temporary profile, so passkeys work. Google refuses sign-in in a browser started with a DevTools port, so that window is a plain browser; Tandem watches its cookie database until the Google Messages cookies appear, quits it, reopens the profile headless with DevTools to read the decrypted cookies (`--use-mock-keychain` avoids a keychain prompt), then deletes the profile. Without a Chromium browser it falls back to a WebKit window (no passkeys). Logs go to `tandem.log` in the data folder when Tandem isn't run from a terminal. Only the cookies libgm needs are passed to the helper and kept in its session file. Once linked, conversations, history and sending for that phone go through Google Messages, so SMS, MMS and RCS appear together. Contacts, notifications and battery still come over KDE Connect.

This runs `tandem-gm` (`sidecar/tandem-gm`), a small Go helper built on libgm from [mautrix-gmessages](https://github.com/mautrix/gmessages). It talks JSON lines over stdio to Tandem. Because it links libgm it is AGPL-3.0-or-later, and it ships as a separate program. `scripts/bundle-macos.sh` builds it when Go is installed. The protocol is unofficial, relays through Google's servers, and needs the phone online. `TANDEM_GM_FAKE=1` (plus `TANDEM_GM_FAKE_PAIRED=1`) serves sample RCS chats without contacting Google.

### Phone features

The sidebar's **Phone** group has a section for each feature: **Files** (⌘3), **Clipboard** (⌘4, with a history of copied text), **Media** (⌘5), **Calls** (⌘6, recent calls with a button to text the caller) and **Remote** (⌘7, touchpad, music control and run commands). The menu bar extra covers the common actions too:

- **Files**: drop files on the Files section (or use Send Files…) to send them; files, links and text shared from the phone are saved to Downloads, opened, or copied to the clipboard.
- **Clipboard** sync in both directions (Android only shares its clipboard when you send it from KDE Connect's notification or tile).
- **Calls**: banners for incoming and missed calls, and a button to mute the ringer.
- **Media**: control what is playing on the phone. The phone can also control Music or Spotify and the volume on this Mac.
- **Remote input**: use the phone as a touchpad and keyboard. macOS asks for Accessibility access the first time.
- **Run command**: commands you add in the Remote section (or Settings → Features) can be run from the phone.
- **Browse Phone** mounts the phone's storage with sshfs (macFUSE) when installed, otherwise opens it in an SFTP app such as Cyberduck.
- **Find my Mac**: the phone can make this Mac ring.
- **MMS**: click a picture to fetch the full-size file; the paperclip in the composer attaches images.

Each piece can be switched off in Settings → Features. The CLI can drive them too: `send-file`, `share-url`, `clipboard`, `media`, `browse`.

Keyboard shortcuts: ⌘1 Messages, ⌘2 Notifications, ⌘3–⌘7 the Phone sections (Files, Clipboard, Media, Calls, Remote), ⌘N new message, ⌘, Settings, ⌘⇧L switch style.

History and contacts are cached in SQLite (`~/Library/Application Support/dev.Tandem.Tandem/tandem.db`), so launches are instant and contacts sync incrementally.

`TANDEM_SHOW_POPOVER=1` opens the menu bar popover at launch, which is handy for UI work.

Icons are [Lucide](https://lucide.dev) (ISC; see `crates/tandem/assets/LICENSE-LUCIDE`).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE). The `sidecar/tandem-gm` helper is AGPL-3.0-or-later (see its LICENSE).
