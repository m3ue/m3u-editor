#!/bin/sh
# Runs the app's binary (app/) with only the variables it reads: `serve` (the HTTP
# server), `app:horizon` (the queue's master and its workers), `reverb:start` (the websocket
# server), `schedule:work`, `network:broadcast` (the network broadcast daemon) and the app's
# commands. The container's environment holds more than the app's settings (supervisord's,
# m3u-proxy's, Postgres'), so it doesn't leak in. Its config (app/src/config/) maps the
# DB_* and REDIS_* variables itself.
#
# The fixed variables below are always set; the rest (app-env.list beside this script) are
# passed only when they're set.
#
# RUST_WORKER_BIN and RUST_WORKER_DIR are only for running this script outside the image.

worker_dir="${RUST_WORKER_DIR:-/opt/m3ue-worker}"

script_dir="$(cd "$(dirname "$0")" && pwd)"

# The binary, then each listed variable that's set, ahead of the command's own arguments
set -- "${RUST_WORKER_BIN:-/usr/local/bin/m3ue-worker}" "$@"
for name in $(sed 's/#.*//' "${script_dir}/app-env.list"); do
    eval "is_set=\${${name}+set}"
    if [ "${is_set}" = set ]; then
        eval "set -- \"${name}=\${${name}}\" \"\$@\""
    fi
done

# The app reads .env from its working directory; this one has none
mkdir -p "${worker_dir}"
cd "${worker_dir}" || exit 1

exec env -i \
    PATH="/usr/local/bin:/usr/bin:/bin" \
    HOME="${worker_dir}" \
    APP_ENV="${APP_ENV:-production}" \
    APP_KEY="${APP_KEY}" \
    LOG_CHANNEL=stderr \
    LOG_LEVEL="${RUST_WORKER_LOG_LEVEL:-info}" \
    APP_TIMEZONE="${APP_TIMEZONE:-${TZ:-UTC}}" \
    DB_HOST="${DB_HOST:-127.0.0.1}" \
    DB_PORT="${DB_PORT:-5432}" \
    DB_DATABASE="${DB_DATABASE}" \
    DB_USERNAME="${DB_USERNAME}" \
    DB_PASSWORD="${DB_PASSWORD}" \
    REDIS_URL="${REDIS_URL}" \
    REDIS_HOST="${REDIS_HOST:-127.0.0.1}" \
    REDIS_SERVER_PORT="${REDIS_SERVER_PORT:-36790}" \
    REDIS_PASSWORD="${REDIS_PASSWORD}" \
    REDIS_DB="${REDIS_DB:-0}" \
    RUST_WORKER_QUEUE="${RUST_WORKER_QUEUE:-rust}" \
    RUST_WORKER_MAX_PROCESSES="${RUST_WORKER_MAX_PROCESSES:-2}" \
    RUST_WORKER_MEMORY="${RUST_WORKER_MEMORY:-512}" \
    APP_NAME="${APP_NAME:-M3U Editor}" \
    STORAGE_PATH=/var/www/html/storage \
    REVERB_APP_ID="${REVERB_APP_ID}" \
    REVERB_APP_SECRET="${REVERB_APP_SECRET}" \
    "$@"
