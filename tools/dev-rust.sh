#!/usr/bin/env bash
# Runs the Rust app (rust-worker/) for local development, as docker/8.4/rust-worker.sh runs it in
# the container: with only the variables it reads, taken from the editor's .env. Laravel for Rust
# also reads DB_CONNECTION, CACHE_STORE, QUEUE_CONNECTION and more, but expects different values
# than PHP does, so the editor's .env must not leak into it.
#
#   tools/dev-rust.sh serve --host 127.0.0.1 --port 36402
#   tools/dev-rust.sh horizon
#   tools/dev-rust.sh reverb:start --host=127.0.0.1 --port=6005
#
# RUST_WORKER_BIN picks the binary (default: the fastdev build).
# See docs/local-development.md.

set -euo pipefail

editor_dir="$(cd "$(dirname "$0")/.." && pwd)"
env_file="${editor_dir}/.env"
worker_bin="${RUST_WORKER_BIN:-${editor_dir}/rust-worker/target/fastdev/m3ue-worker}"

[[ -f "${env_file}" ]] || { echo "No .env in ${editor_dir}" >&2; exit 1; }
[[ -x "${worker_bin}" ]] || { echo "Not built: ${worker_bin} (cd rust-worker && cargo build --profile fastdev)" >&2; exit 1; }

# Whether the editor's .env sets a variable, and its value (first match, quotes removed)
has() { grep -q "^$1=" "${env_file}"; }
dotenv() {
    local value
    value="$(grep "^$1=" "${env_file}" | head -1 | cut -d= -f2-)" || true
    value="${value#\"}"
    value="${value%\"}"
    printf '%s' "${value:-${2:-}}"
}

vars=(
    PATH="/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin"
    HOME="${HOME}"
    APP_ENV=local
    APP_DEBUG=true
    APP_NAME="$(dotenv APP_NAME 'M3U Editor')"
    APP_KEY="$(dotenv APP_KEY)"
    APP_TIMEZONE="$(dotenv APP_TIMEZONE "${TZ:-UTC}")"
    LOG_CHANNEL=stderr
    LOG_LEVEL="${RUST_WORKER_LOG_LEVEL:-info}"
    DB_HOST="$(dotenv DB_HOST 127.0.0.1)"
    DB_PORT="$(dotenv DB_PORT 5432)"
    DB_DATABASE="$(dotenv DB_DATABASE)"
    DB_USERNAME="$(dotenv DB_USERNAME)"
    DB_PASSWORD="$(dotenv DB_PASSWORD)"
    REDIS_HOST="$(dotenv REDIS_HOST 127.0.0.1)"
    REDIS_SERVER_PORT="$(dotenv REDIS_SERVER_PORT 6379)"
    REDIS_PASSWORD="$(dotenv REDIS_PASSWORD)"
    REDIS_DB="$(dotenv REDIS_DB 0)"
    REVERB_APP_ID="$(dotenv REVERB_APP_ID)"
    REVERB_APP_SECRET="$(dotenv REVERB_APP_SECRET)"
    STORAGE_PATH="${editor_dir}/storage"
)

# Passed only when the .env sets them, as the container passes them only when set
optional=(
    APP_URL APP_LOCALE REDIS_PREFIX HORIZON_PREFIX
    RUST_WORKER_QUEUE RUST_WORKER_MAX_PROCESSES RUST_WORKER_MEMORY
    CACHED_CONTENT_ENABLED SCHEDULES_DIRECT_ENABLED AIOSTREAMS_ENABLED PLAYLIST_TMDB_DYNAMIC_GROUPS
    HORIZON_AIOSTREAMS_MAX_PROCESSES HORIZON_CACHE_MAX_PROCESSES HORIZON_DVR_MAX_PROCESSES
    AUTO_LOGIN AUTO_LOGIN_EMAIL LOGIN_PATH REDIRECT_GUEST_TO_LOGIN API_VERSION
    OIDC_ENABLED OIDC_CLIENT_ID OIDC_CLIENT_SECRET OIDC_ISSUER_URL OIDC_SCOPES OIDC_AUTO_REDIRECT
    OIDC_AUTO_CREATE_USERS OIDC_BUTTON_LABEL OIDC_HIDE_LOGIN_FORM
    DEFAULT_EPG_DAYS M3U_PROXY_INTEGRATION_ENABLED M3U_PROXY_HOST M3U_PROXY_PORT M3U_PROXY_TOKEN
    PROXY_URL_OVERRIDE PROXY_URL_OVERRIDE_INCLUDE_LOGOS DISABLE_M3U_XTREAM_FORMAT TVGID_REGEX
    DVR_ENABLED DVR_STORAGE_DISK DVR_STORAGE_PATH DVR_FFMPEG_PATH DVR_COMSKIP_PATH DVR_COMSKIP_INI
    DVR_TMDB_API_KEY DVR_STREAM_BASE_URL
    BROADCAST_ON_DEMAND_DISCONNECT_SECONDS BROADCAST_ON_DEMAND_OVERLAP_SECONDS
    BROADCAST_ON_DEMAND_STARTUP_GRACE_SECONDS BROADCAST_ON_DEMAND_STARTUP_WAIT_SECONDS
    BROADCAST_ON_DEMAND_STARTUP_POLL_MS BROADCAST_ON_DEMAND_STARTUP_MIN_SEGMENTS
    TRAKT_CLIENT_ID SIMKL_CLIENT_ID MDBLIST_CLIENT_ID FAILED_RETRY_COOLDOWN_MINUTES STUCK_PROCESSING_MINUTES LOGO_CACHE_EXPIRY_DAYS PUSH_RELAY_STALE_DAYS PLUGIN_RUN_RETENTION_DAYS PLUGINS_ENABLED PLUGIN_INSTALL_MODE PLUGIN_DEV_DIRECTORIES
    ALLOWED_PLAYLIST_DOMAINS SHOW_WAN_DETAILS PUSH_RELAY_STATUS_MONITOR_URL
    BACKUP_ARCHIVE_PASSWORD PG_CLIENT_VERSION PHP_BINARY GIT_COMMIT LOG_DIR NGINX_ENABLED NETWORK_BROADCAST_ENABLED
)
for name in "${optional[@]}"; do
    if has "${name}"; then
        vars+=("${name}=$(dotenv "${name}")")
    fi
done

# The UI's public/ (Vite's build, or public/hot under `npm run dev`) is read from the working
# directory. rust-worker/ has no .env of its own, so nothing else is picked up from it.
cd "${editor_dir}/rust-worker"
exec env -i "${vars[@]}" "${worker_bin}" "$@"
