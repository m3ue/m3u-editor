#!/usr/bin/env bash
# Runs the app's dev processes in one terminal: the HTTP server, Horizon, Reverb and Vite, each
# line prefixed with its process's name. Ctrl+C stops them all. When `cargo build` replaces the
# worker binary, the Rust processes restart on the new build by themselves (Vite keeps running).
#
#   tools/dev.sh                 serve, app:horizon, reverb:start and npm run dev
#   tools/dev.sh --schedule      also schedule:work
#   tools/dev.sh --caddy         also tools/dev-caddy.sh
#   tools/dev.sh --no-vite       without npm run dev (the UI loads public/build)
#   tools/dev.sh --port=N        serve on port N (36402, where tools/dev-caddy.sh proxies)
#   tools/dev.sh --bin=PATH      run this binary (default: the fastdev build)
#
# Reverb listens on the .env's REVERB_PORT (6005), or DEV_REVERB_PORT.
# Needs only bash, which macOS ships (3.2 is enough). See docs/local-development.md.

set -uo pipefail

editor_dir="$(cd "$(dirname "$0")/.." && pwd)"
env_file="${editor_dir}/.env"
worker_bin="${editor_dir}/app/target/fastdev/m3ue-worker"
http_port=36402

with_schedule=false
with_caddy=false
with_vite=true
for argument in "$@"; do
    case "${argument}" in
        --schedule) with_schedule=true ;;
        --caddy) with_caddy=true ;;
        --no-vite) with_vite=false ;;
        --port=*) http_port="${argument#--port=}" ;;
        --bin=*) worker_bin="${argument#--bin=}" ;;
        -h | --help)
            sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "Unknown option: ${argument} (see --help)" >&2
            exit 1
            ;;
    esac
done

dev_rust="${editor_dir}/tools/dev-rust.sh"

[[ -x "${worker_bin}" ]] || { echo "Not built: ${worker_bin} (cd app && cargo build --profile fastdev)" >&2; exit 1; }

dotenv() {
    local value
    value="$(grep "^$1=" "${env_file}" 2>/dev/null | head -1 | cut -d= -f2- | sed 's/[[:space:]]#.*$//')" || true
    value="${value#\"}"
    value="${value%\"}"
    printf '%s' "${value:-$2}"
}
reverb_port="${DEV_REVERB_PORT:-$(dotenv REVERB_PORT 6005)}"

# The processes, by position: name, color, whether it runs the worker binary, and its command
names=()
colors=()
rust=()
commands=()
add() {
    names+=("$1")
    colors+=("$2")
    rust+=("$3")
    commands+=("$4")
}
add serve 36 true "exec '${dev_rust}' --bin='${worker_bin}' serve --host 127.0.0.1 --port ${http_port}"
add horizon 35 true "exec '${dev_rust}' --bin='${worker_bin}' app:horizon"
add reverb 33 true "exec '${dev_rust}' --bin='${worker_bin}' reverb:start --host=127.0.0.1 --port=${reverb_port}"
${with_schedule} && add schedule 34 true "exec '${dev_rust}' --bin='${worker_bin}' schedule:work"
${with_vite} && add vite 32 false "cd '${editor_dir}/app' && exec npm run dev"
${with_caddy} && add caddy 37 false "exec '${editor_dir}/tools/dev-caddy.sh'"

width=0
for name in "${names[@]}"; do
    (( ${#name} > width )) && width=${#name}
done

pids=()

# Starts process `index` with each line of its output prefixed. Each command ends in an `exec`,
# so its pid is the process itself, which stop() signals.
start() {
    local index=$1
    local label
    label="$(printf "\033[1;%sm%-${width}s\033[0m |" "${colors[index]}" "${names[index]}")"
    bash -c "${commands[index]}" > >(sed -u "s/^/${label} /") 2>&1 &
    pids[index]=$!
}

# Stops process `index`: SIGTERM, then SIGKILL after 10 seconds (Horizon drains its workers).
stop() {
    local pid=${pids[$1]:-}
    [[ -n "${pid}" ]] || return 0
    kill -TERM "${pid}" 2>/dev/null || return 0
    for _ in $(seq 1 20); do
        kill -0 "${pid}" 2>/dev/null || return 0
        sleep 0.5
    done
    kill -KILL "${pid}" 2>/dev/null || true
}

note() {
    printf "\033[1;37m%-${width}s\033[0m | %s\n" dev "$1"
}

shutdown() {
    trap - INT TERM EXIT
    note "stopping..."
    for index in "${!names[@]}"; do
        stop "${index}" &
    done
    wait
    exit 0
}
trap shutdown INT TERM EXIT

modified() {
    stat -f %m "${worker_bin}" 2>/dev/null || stat -c %Y "${worker_bin}" 2>/dev/null || echo 0
}

for index in "${!names[@]}"; do
    start "${index}"
done
note "started ${names[*]} (serve on 127.0.0.1:${http_port}, reverb on 127.0.0.1:${reverb_port}). Ctrl+C stops them all."

# Restart the Rust processes once a rebuild has finished writing the binary
built="$(modified)"
while true; do
    sleep 2
    current="$(modified)"
    [[ "${current}" == "${built}" ]] && continue
    sleep 2
    [[ "$(modified)" == "${current}" && -x "${worker_bin}" ]] || continue
    built="${current}"
    note "new build, restarting the Rust processes..."
    stoppers=()
    for index in "${!names[@]}"; do
        if [[ "${rust[index]}" == true ]]; then
            stop "${index}" &
            stoppers+=($!)
        fi
    done
    wait "${stoppers[@]}"
    for index in "${!names[@]}"; do
        [[ "${rust[index]}" == true ]] && start "${index}"
    done
done
