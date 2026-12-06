#!/usr/bin/env bash
# Build Tandem.app (ad-hoc signed) into target/<profile>/Tandem.app.
# Usage: scripts/bundle-macos.sh [debug|release] [--universal]
#   --universal  build for arm64 and x86_64 and merge them with lipo
# TANDEM_BUNDLE_VERSION, if set, becomes CFBundleVersion (e.g. a nightly stamp).
set -euo pipefail
cd "$(dirname "$0")/.."
PROFILE="${1:-debug}"
UNIVERSAL=0
[ "${2:-}" = --universal ] && UNIVERSAL=1
CARGO_FLAGS=()
[ "$PROFILE" = release ] && CARGO_FLAGS+=(--release)
OUT="target/$PROFILE"

if [ "$UNIVERSAL" = 1 ]; then
  TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
  rustup target add "${TARGETS[@]}" >/dev/null
  for t in "${TARGETS[@]}"; do
    cargo build -p tandem -p tandem-cli ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --target "$t"
  done
  mkdir -p "$OUT"
  for bin in tandem tandem-cli; do
    lipo -create -output "$OUT/$bin" "target/${TARGETS[0]}/$PROFILE/$bin" "target/${TARGETS[1]}/$PROFILE/$bin"
  done
else
  cargo build -p tandem ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"}
fi

# Google Messages helper (RCS). Optional: needs Go.
if command -v go >/dev/null; then
  if [ "$UNIVERSAL" = 1 ]; then
    for arch in arm64 amd64; do
      (cd sidecar/tandem-gm && CGO_ENABLED=0 GOOS=darwin GOARCH=$arch go build -trimpath -ldflags="-s -w" -o "../../$OUT/tandem-gm-$arch" .)
    done
    lipo -create -output "$OUT/tandem-gm" "$OUT/tandem-gm-arm64" "$OUT/tandem-gm-amd64"
    rm "$OUT/tandem-gm-arm64" "$OUT/tandem-gm-amd64"
  else
    (cd sidecar/tandem-gm && go build -trimpath -ldflags="-s -w" -o "../../$OUT/tandem-gm" .)
  fi
else
  echo "go not found; building without the Google Messages helper" >&2
fi

APP="$OUT/Tandem.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$OUT/tandem" "$APP/Contents/MacOS/Tandem"
cp packaging/macos/Info.plist "$APP/Contents/Info.plist"
if [ -n "${TANDEM_BUNDLE_VERSION:-}" ]; then
  plutil -replace CFBundleVersion -string "$TANDEM_BUNDLE_VERSION" "$APP/Contents/Info.plist"
fi
cp packaging/macos/Tandem.icns "$APP/Contents/Resources/Tandem.icns"
if [ -f "$OUT/tandem-gm" ]; then
  cp "$OUT/tandem-gm" "$APP/Contents/MacOS/tandem-gm"
  codesign --force --sign - "$APP/Contents/MacOS/tandem-gm" >/dev/null
fi
codesign --force --sign - "$APP" >/dev/null
echo "$APP"
