#!/bin/sh
# Runs the Rust worker's binary (rust-worker/) with only the variables it reads: `horizon` (the
# Rust queue's master and its workers), `reverb:start` (the websocket server) and `serve` (the
# public routes that have moved from PHP). Laravel for Rust also reads DB_CONNECTION, CACHE_STORE, QUEUE_CONNECTION and more,
# but expects different values than the PHP app does (postgres vs pgsql, memory vs array), so the
# container's environment must not leak into it. Its config (rust-worker/src/config/) maps the
# editor's DB_* and REDIS_* variables itself.
#
# A switch set to an empty string is false to PHP's env(), but unset to Laravel for Rust, so the
# empty ones are passed as false.
#
# RUST_WORKER_BIN and RUST_WORKER_DIR are only for running this script outside the image.

worker_dir="${RUST_WORKER_DIR:-/opt/m3ue-worker}"

# Laravel for Rust reads .env from its working directory; this one has none
mkdir -p "${worker_dir}"
cd "${worker_dir}" || exit 1

exec env -i \
    PATH="/usr/local/bin:/usr/bin:/bin" \
    HOME="${worker_dir}" \
    APP_ENV="${APP_ENV:-production}" \
    APP_KEY="${APP_KEY}" \
    LOG_CHANNEL=stderr \
    LOG_LEVEL="${RUST_WORKER_LOG_LEVEL:-info}" \
    ${TZ+TZ="${TZ}"} \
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
    ${REDIS_PREFIX+REDIS_PREFIX="${REDIS_PREFIX}"} \
    RUST_WORKER_QUEUE="${RUST_WORKER_QUEUE:-rust}" \
    RUST_WORKER_MAX_PROCESSES="${RUST_WORKER_MAX_PROCESSES:-2}" \
    RUST_WORKER_MEMORY="${RUST_WORKER_MEMORY:-512}" \
    ${CACHED_CONTENT_ENABLED+CACHED_CONTENT_ENABLED="${CACHED_CONTENT_ENABLED}"} \
    ${SCHEDULES_DIRECT_ENABLED+SCHEDULES_DIRECT_ENABLED="${SCHEDULES_DIRECT_ENABLED}"} \
    ${HORIZON_CACHE_MAX_PROCESSES+HORIZON_CACHE_MAX_PROCESSES="${HORIZON_CACHE_MAX_PROCESSES}"} \
    APP_NAME="${APP_NAME:-M3U Editor}" \
    ${APP_PORT+APP_PORT="${APP_PORT}"} \
    ${EDITOR_HTTP_URL+EDITOR_HTTP_URL="${EDITOR_HTTP_URL}"} \
    ${APP_LOCALE+APP_LOCALE="${APP_LOCALE}"} \
    STORAGE_PATH=/var/www/html/storage \
    ${DEFAULT_EPG_DAYS+DEFAULT_EPG_DAYS="${DEFAULT_EPG_DAYS}"} \
    ${M3U_PROXY_INTEGRATION_ENABLED+M3U_PROXY_INTEGRATION_ENABLED="${M3U_PROXY_INTEGRATION_ENABLED:-false}"} \
    ${PROXY_URL_OVERRIDE+PROXY_URL_OVERRIDE="${PROXY_URL_OVERRIDE}"} \
    ${PROXY_URL_OVERRIDE_INCLUDE_LOGOS+PROXY_URL_OVERRIDE_INCLUDE_LOGOS="${PROXY_URL_OVERRIDE_INCLUDE_LOGOS:-false}"} \
    ${DISABLE_M3U_XTREAM_FORMAT+DISABLE_M3U_XTREAM_FORMAT="${DISABLE_M3U_XTREAM_FORMAT}"} \
    ${TVGID_REGEX+TVGID_REGEX="${TVGID_REGEX}"} \
    ${M3U_PROXY_HOST+M3U_PROXY_HOST="${M3U_PROXY_HOST}"} \
    ${M3U_PROXY_PORT+M3U_PROXY_PORT="${M3U_PROXY_PORT}"} \
    ${M3U_PROXY_TOKEN+M3U_PROXY_TOKEN="${M3U_PROXY_TOKEN}"} \
    ${DVR_ENABLED+DVR_ENABLED="${DVR_ENABLED:-false}"} \
    ${AIOSTREAMS_ENABLED+AIOSTREAMS_ENABLED="${AIOSTREAMS_ENABLED}"} \
    ${GIT_BRANCH+GIT_BRANCH="${GIT_BRANCH}"} \
    ${HORIZON_PREFIX+HORIZON_PREFIX="${HORIZON_PREFIX}"} \
    REVERB_APP_ID="${REVERB_APP_ID}" \
    REVERB_APP_SECRET="${REVERB_APP_SECRET}" \
    ${REVERB_APP_ALLOWED_ORIGINS+REVERB_APP_ALLOWED_ORIGINS="${REVERB_APP_ALLOWED_ORIGINS}"} \
    ${REVERB_APP_PING_INTERVAL+REVERB_APP_PING_INTERVAL="${REVERB_APP_PING_INTERVAL}"} \
    ${REVERB_APP_ACTIVITY_TIMEOUT+REVERB_APP_ACTIVITY_TIMEOUT="${REVERB_APP_ACTIVITY_TIMEOUT}"} \
    ${REVERB_APP_MAX_MESSAGE_SIZE+REVERB_APP_MAX_MESSAGE_SIZE="${REVERB_APP_MAX_MESSAGE_SIZE}"} \
    ${REVERB_MAX_REQUEST_SIZE+REVERB_MAX_REQUEST_SIZE="${REVERB_MAX_REQUEST_SIZE}"} \
    "${RUST_WORKER_BIN:-/usr/local/bin/m3ue-worker}" "$@"
