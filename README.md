# Tandem

A polished, KDE Connect–compatible client for your phone and desktop, built for **macOS** first, with **Linux** and **Windows** to follow.

It is written in Rust. The UI uses [GPUI](https://www.gpui.rs/) via [gpui-kit](https://github.com/longbridge/gpui-kit) / [gpui-component](https://github.com/longbridge/gpui-component). Tandem works with the stock **KDE Connect** and **Zorin Connect** Android apps over protocol v8, with no changes on the phone.

> **Status:** proof of concept. Messages, notifications, pairing, battery and signal work against a real Android phone. See [docs/PLAN.md](docs/PLAN.md).

| Liquid Glass | Classic |
|---|---|
| ![Liquid Glass](docs/screenshots/liquid-glass.png) | ![Classic](docs/screenshots/classic.png) |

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
cargo run -p tandem                         # the app
cargo run -p tandem-cli -- devices          # discover devices
cargo run -p tandem-cli -- pair "Pixel"     # pair from the terminal
cargo run -p tandem-cli -- sms "Pixel"      # list conversations
cargo test -p tandem-core                   # unit tests + loopback end-to-end tests
```

To develop the UI without a phone:

```sh
cargo run -p tandem-cli -- fake-phone --port 1760 --chatty 20 &
TANDEM_DATA_DIR=/tmp/tandem-dev TANDEM_NO_DISCOVERY=1 TANDEM_PEER=127.0.0.1:1760 cargo run -p tandem
```

Keyboard shortcuts: ⌘1 Messages, ⌘2 Notifications, ⌘N new message, ⌘⇧L switch style.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
