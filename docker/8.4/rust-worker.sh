#!/bin/sh
# Starts the opt-in Rust worker (rust-worker/, RUST_WORKER_ENABLED=true) with only the variables
# it reads. Laravel for Rust also reads DB_CONNECTION, CACHE_STORE, QUEUE_CONNECTION and more,
# but expects different values than the PHP app does (postgres vs pgsql, memory vs array), so the
# container's environment must not leak into it. Its config (rust-worker/src/config/) maps the
# editor's DB_* and REDIS_* variables itself.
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
    TZ="${TZ:-UTC}" \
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
    "${RUST_WORKER_BIN:-/usr/local/bin/m3ue-worker}" queue:work --concurrency="${RUST_WORKER_CONCURRENCY:-2}" "$@"
