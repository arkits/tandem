<p align="center">
  <img src="packaging/macos/icon.png" width="128" height="128" alt="Tandem icon">
</p>

<h1 align="center">Tandem</h1>

<p align="center">A KDE Connect–compatible phone companion for the desktop. macOS first, with Linux and Windows to follow.</p>

Tandem is written in Rust, with a [GPUI](https://www.gpui.rs/) UI built on [gpui-component](https://github.com/longbridge/gpui-component). It works with the stock **KDE Connect** and **Zorin Connect** Android apps over protocol v8, with nothing extra to install on the phone.

> **Status: early alpha.** Messages (SMS, MMS and, optionally, RCS), notifications, pairing, battery and signal work against a real Android phone. Clipboard, file and link sharing, calls, find my phone/Mac, media and volume control, remote input, run command, phone file browsing and full-size MMS attachments are implemented and covered by loopback tests, but haven't had much real-device testing yet. See [docs/PLAN.md](docs/PLAN.md) for the roadmap.

![Tandem](docs/screenshots/liquid-glass.png)

| Menu bar | Settings |
|---|---|
| ![Menu bar](docs/screenshots/menu-bar.png) | ![Settings](docs/screenshots/settings.png) |

![Notifications](docs/screenshots/notifications.png)

## Features

- **Messages**: conversation list with contacts, avatars and search; threads with MMS pictures (click for full size); send SMS and attach images.
- **Spam filter**: texts from unknown numbers you've never replied to that look like spam (promos, polls, phishing) are hidden by default, with no banners or unread badges. Show them from the message list.
- **Notifications**: phone notifications as cards in the app and as native macOS banners, grouped per conversation, with reply and actions.
- **RCS** (optional): link Google Messages so RCS chats appear alongside SMS and MMS. See [RCS](#rcs-optional).
- **Phone sections** in the sidebar:
  - **Files** (⌘3): drop files to send them; files, links and text shared from the phone are saved to Downloads, opened, or copied.
  - **Clipboard** (⌘4): sync in both directions, with a history of copied text.
  - **Media** (⌘5): control what's playing on the phone. The phone can also control Music or Spotify and the volume on this Mac.
  - **Calls** (⌘6): banners for incoming and missed calls, mute the ringer, recent calls with a button to text the caller.
  - **Remote** (⌘7): use the phone as a touchpad and keyboard, music control, and commands the phone can run on this Mac.
- **Browse Phone**: mount the phone's storage with sshfs (macFUSE), or open it in an SFTP app such as Cyberduck.
- **Find my phone / Find my Mac**: ring either device from the other.
- **Menu bar extra** with device vitals, recent threads, notifications and quick actions. Tandem keeps running with no windows open, and the Dock icon is optional.
- **Two styles**, Liquid Glass and Classic, switchable live (⌘⇧L).

Each feature can be turned off in Settings → Features. History and contacts are cached in SQLite, so launches are instant.

Keyboard shortcuts: ⌘1 Messages, ⌘2 Notifications, ⌘3–⌘7 the Phone sections, ⌘N new message, ⌘, Settings, ⌘⇧L switch style.

### Android limits

Android only shares its clipboard when you send it from KDE Connect's notification or tile. Remote input needs Accessibility access on the Mac, which macOS asks for the first time.

## Install

The nightly workflow publishes a **nightly** pre-release on [Releases](https://github.com/arkits/tandem/releases) with a universal `Tandem.app` (ad-hoc signed) and `tandem-cli`. Because it isn't notarized, right-click the app and choose Open the first time. Until then, [build it yourself](#build-and-run).

## Build and run

You need Rust (pinned in `rust-toolchain.toml`) and Xcode (for Metal). Go is optional and only needed for RCS.

```sh
scripts/run-macos.sh                        # build, bundle and launch Tandem.app (recommended)
cargo run -p tandem                         # run unbundled (no native notifications)
cargo test -p tandem-core                   # unit tests + loopback end-to-end tests
scripts/bundle-macos.sh release --universal # arm64 + x86_64 app and tandem-cli
```

Or use `make`: `make run`, `make test`, `make check` (everything CI runs), `make help` for the rest.

Native notifications need the app bundle. Run unbundled, macOS attributes banners to Script Editor.

### CLI

`tandem-cli` is a headless client:

```sh
cargo run -p tandem-cli -- devices          # discover devices
cargo run -p tandem-cli -- pair "Pixel"     # pair
cargo run -p tandem-cli -- sms "Pixel"      # list conversations
```

It also has `send`, `notifications`, `send-file`, `share-url`, `clipboard`, `media`, `browse`, `ring` and more (`--help` lists them).

### Developing without a phone

```sh
cargo run -p tandem-cli -- fake-phone --port 1760 --chatty 20 &
TANDEM_DATA_DIR=/tmp/tandem-dev TANDEM_NO_DISCOVERY=1 TANDEM_PEER=127.0.0.1:1760 cargo run -p tandem
```

`TANDEM_SHOW_POPOVER=1` opens the menu bar popover at launch. `TANDEM_GM_FAKE=1` (plus `TANDEM_GM_FAKE_PAIRED=1`) serves sample RCS chats without contacting Google.

### CI and nightlies

Every push to `main` and every pull request runs `cargo fmt --check`, clippy, the build and the tests on macOS, plus gofmt, `go vet` and a build of `tandem-gm`. The nightly workflow runs daily at 08:00 UTC and, when `main` has changed, republishes the **nightly** pre-release. Run it by hand from the Actions tab (tick *force* to rebuild an unchanged `main`).

## RCS (optional)

KDE Connect can't see RCS chats, because the Android app only reads the phone's SMS/MMS database. Tandem can also pair with Google Messages the way messages.google.com does. In Settings → RCS, choose:

- **Sign In with Google…**: sign in in the browser window Tandem opens, then tap the matching emoji on the phone. This uses a temporary Chrome (or Chromium, Brave, Edge, Vivaldi) profile so passkeys work, and falls back to a WebKit window without one.
- **Use QR Code**: scan it in Google Messages → Device pairing.

Once linked, conversations, history and sending for that phone go through Google Messages, so SMS, MMS and RCS appear together. Contacts, notifications and battery still come over KDE Connect.

This runs `tandem-gm` (`sidecar/tandem-gm`), a small Go helper built on libgm from [mautrix-gmessages](https://github.com/mautrix/gmessages) that talks to Tandem over stdio. The protocol is unofficial, relays through Google's servers, and needs the phone online.

## Layout

```
crates/tandem-core   protocol v8: discovery (UDP + mDNS), mutual TLS, pairing,
                     SMS/MMS, contacts, notifications, plugins, payloads
crates/tandem        the GPUI desktop app
crates/tandem-cli    headless client and a fake phone for UI work
sidecar/tandem-gm    Go helper for RCS via Google Messages
packaging/macos      Info.plist and app icon
scripts              bundling and launch scripts
```

Data lives in `~/Library/Application Support/dev.Tandem.Tandem/` (`tandem.db`, and `tandem.log` when Tandem isn't run from a terminal).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE). `sidecar/tandem-gm` links libgm and is AGPL-3.0-or-later; it ships as a separate program (see its LICENSE). Icons are [Lucide](https://lucide.dev) (ISC; see `crates/tandem/assets/LICENSE-LUCIDE`).
