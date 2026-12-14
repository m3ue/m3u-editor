#!/usr/bin/env bash
# Serves the app on one address for local development, with the container's own web server
# config (docker/8.4/Caddyfile): static files from public/, Reverb at /app and /apps, m3u-proxy
# at /m3u-proxy/, and everything else to the app's HTTP server (tools/dev-rust.sh serve).
#
#   tools/dev-caddy.sh
#
# Any Caddy works, FrankenPHP included (Flock and Herd ship it): CADDY_BIN picks the binary
# (default: `caddy` on the PATH, else `frankenphp`). These change the ports:
#
#   DEV_HTTP_PORT (8899)        the address to open
#   RUST_HTTP_PORT (36402)      tools/dev-rust.sh serve --port
#   REVERB_PORT (6005)          tools/dev-rust.sh reverb:start --port
#   M3U_PROXY_DEV_TARGET        m3u-proxy (127.0.0.1:8085)
#
# See docs/local-development.md.

set -euo pipefail

editor_dir="$(cd "$(dirname "$0")/.." && pwd)"
caddy_bin="${CADDY_BIN:-$(command -v caddy || command -v frankenphp || true)}"
[[ -n "${caddy_bin}" ]] || { echo "No caddy or frankenphp on the PATH (set CADDY_BIN)" >&2; exit 1; }

cd "${editor_dir}"
export APP_PORT="${DEV_HTTP_PORT:-8899}"
export RUST_HTTP_PORT="${RUST_HTTP_PORT:-36402}"
export REVERB_PORT="${REVERB_PORT:-6005}"
export M3U_PROXY_UPSTREAM="${M3U_PROXY_DEV_TARGET:-127.0.0.1:8085}"
export PUBLIC_ROOT="${editor_dir}/public"
export STORAGE_PUBLIC_ROOT="${editor_dir}/storage/app/public"
exec "${caddy_bin}" run --config docker/8.4/Caddyfile --adapter caddyfile
