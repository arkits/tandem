#!/usr/bin/env bash
# Build Tandem.app (ad-hoc signed) into target/<profile>/Tandem.app.
# Usage: scripts/bundle-macos.sh [debug|release]
set -euo pipefail
cd "$(dirname "$0")/.."
PROFILE="${1:-debug}"
if [ "$PROFILE" = release ]; then cargo build -p tandem --release; else cargo build -p tandem; fi
APP="target/$PROFILE/Tandem.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "target/$PROFILE/tandem" "$APP/Contents/MacOS/Tandem"
cp packaging/macos/Info.plist "$APP/Contents/Info.plist"
cp packaging/macos/Tandem.icns "$APP/Contents/Resources/Tandem.icns"
codesign --force --sign - "$APP" >/dev/null
echo "$APP"
