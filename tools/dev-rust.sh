#!/usr/bin/env bash
# Runs the app (app/) for local development, as docker/app.sh runs it in the
# container: with only the variables it reads, taken from the editor's .env, so anything else
# in that file (or your shell) can't change its settings.
#
#   tools/dev-rust.sh serve --host 127.0.0.1 --port 36402
#   tools/dev-rust.sh app:horizon
#   tools/dev-rust.sh schedule:work
#   tools/dev-rust.sh reverb:start --host=127.0.0.1 --port=6005
#
# A leading --bin=PATH picks the binary (default: the fastdev build).
# See docs/local-development.md.

set -euo pipefail

editor_dir="$(cd "$(dirname "$0")/.." && pwd)"
env_file="${editor_dir}/.env"
worker_bin="${editor_dir}/app/target/fastdev/m3ue-worker"
if [[ "${1:-}" == --bin=* ]]; then
    worker_bin="${1#--bin=}"
    shift
fi

[[ -f "${env_file}" ]] || { echo "No .env in ${editor_dir}" >&2; exit 1; }
[[ -x "${worker_bin}" ]] || { echo "Not built: ${worker_bin} (cd app && cargo build --profile fastdev)" >&2; exit 1; }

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
    LOG_LEVEL="${LOG_LEVEL:-info}"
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
while read -r name; do
    if [[ -n "${name}" ]] && has "${name}"; then
        vars+=("${name}=$(dotenv "${name}")")
    fi
done < <(sed 's/#.*//' "${editor_dir}/docker/app-env.list")

# The UI's public/ (Vite's build, or public/hot under `npm run dev`) is read from the working
# directory. app/ has no .env of its own, so nothing else is picked up from it.
cd "${editor_dir}/app"
exec env -i "${vars[@]}" "${worker_bin}" "$@"
