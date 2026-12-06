#!/usr/bin/env bash
# Build, bundle and launch Tandem.app (needed for native notifications).
# Extra TANDEM_* environment variables are passed through.
set -euo pipefail
cd "$(dirname "$0")/.."
APP=$(scripts/bundle-macos.sh "${1:-debug}" | tail -1)
pkill -x Tandem 2>/dev/null || true
ENV_ARGS=()
while IFS='=' read -r k v; do ENV_ARGS+=(--env "$k=$v"); done < <(env | grep '^TANDEM_' || true)
open -n "$APP" ${ENV_ARGS[@]+"${ENV_ARGS[@]}"}
