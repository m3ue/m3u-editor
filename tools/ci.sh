#!/usr/bin/env bash
# Runs the checks CI runs (.github/workflows/ci.yml) on your machine, so a push doesn't find
# them first. Pick jobs by name, or run them all (the Docker build only when asked):
#
#   tools/ci.sh                 lint, security, ui and test
#   tools/ci.sh lint ui         only those
#   tools/ci.sh all docker      everything, with the Docker build
#   tools/ci.sh fix all         format the Rust and the UI first, then run every check
#
# Jobs:
#   fix       cargo fmt and npm run format: fixes what the lint and ui jobs' format checks find
#   lint      config/dev.php matches config/editor.json, cargo fmt --check, clippy
#   security  npm audit and cargo audit (cargo install cargo-audit --locked)
#   ui        the frontend format check (npm run format:check), the TypeScript check and the Vite build
#   test      the Rust tests, against the PostgreSQL and Redis that .env.testing names
#             (see docs/local-development.md). CI raises its test server's
#             max_locks_per_transaction to 256; on a server that still has the default, set
#             TEST_THREADS=4.
#   docker    builds the image as CI's Docker Build Validation does (amd64, no push)
#
# CARGO_PROFILE picks the Rust profile for clippy and the tests (default: dev, the one CI and
# local development share).

set -uo pipefail

editor_dir="$(cd "$(dirname "$0")/.." && pwd)"
app_dir="${editor_dir}"
profile_args=()
[[ -n "${CARGO_PROFILE:-}" ]] && profile_args=(--profile "${CARGO_PROFILE}")

failed=()

step() { printf '\n\033[1m==> %s\033[0m\n' "$1"; }
fail() { printf '\033[31m%s\033[0m\n' "$1" >&2; failed+=("$2"); }

need() {
    command -v "$1" >/dev/null 2>&1 && return 0
    fail "$1 isn't on the PATH. $2" "$3"
    return 1
}

lint() {
    step "Code Quality: legacy version file"
    local key json php ok=1
    for key in version dev_version experimental_version; do
        json="$(sed -nE "s/.*\"${key}\": *\"([^\"]*)\".*/\1/p" "${app_dir}/config/editor.json")"
        php="$(sed -nE "s/.*'${key}' *=> *'([^']*)'.*/\1/p" "${editor_dir}/config/dev.php")"
        if [[ "${json}" != "${php}" ]]; then
            fail "config/dev.php ${key} '${php}' does not match config/editor.json '${json}'" lint
            ok=0
        fi
    done
    [[ ${ok} == 1 ]] && echo "ok"

    need cargo "Install Rust (rustup.rs)." lint || return
    step "Code Quality: cargo fmt --check"
    (cd "${app_dir}" && cargo fmt --check) || fail "cargo fmt --check failed: run cargo fmt on the files it lists." lint
    step "Code Quality: clippy"
    (cd "${app_dir}" && cargo clippy ${profile_args[@]+"${profile_args[@]}"} --all-targets --locked -- -D warnings) || fail "clippy failed." lint
}

security() {
    need npm "Install Node.js 24." security || return
    step "Security Scan: npm audit"
    (cd "${app_dir}" && npm audit --audit-level=high) || fail "npm audit found high or critical advisories." security
    step "Security Scan: cargo audit"
    if cargo audit --version >/dev/null 2>&1; then
        (cd "${app_dir}" && cargo audit) || fail "cargo audit found advisories." security
    else
        fail "cargo-audit isn't installed: cargo install cargo-audit --locked" security
    fi
}

ui() {
    need npm "Install Node.js 24." ui || return
    step "UI: format check"
    (cd "${app_dir}" && npm run format:check) || fail "Some frontend files aren't formatted: run npm run format." ui
    step "UI: type check"
    (cd "${app_dir}" && npm run types:check) || fail "The TypeScript check failed." ui
    step "UI: build"
    (cd "${app_dir}" && npm run build) || fail "The Vite build failed." ui
}

test_job() {
    need cargo "Install Rust (rustup.rs)." test || return
    [[ -f "${app_dir}/.env.testing" ]] || {
        fail "No .env.testing: see docs/local-development.md for the test database and Redis." test
        return
    }
    step "Tests: cargo test"
    local threads=()
    [[ -n "${TEST_THREADS:-}" ]] && threads=(-- --test-threads="${TEST_THREADS}")
    (cd "${app_dir}" && cargo test ${profile_args[@]+"${profile_args[@]}"} --locked --no-fail-fast ${threads[@]+"${threads[@]}"}) || fail "Tests failed." test
}

fix() {
    need cargo "Install Rust (rustup.rs)." fix && {
        step "Fix: cargo fmt"
        (cd "${app_dir}" && cargo fmt) || fail "cargo fmt failed." fix
    }
    need npm "Install Node.js 24." fix && {
        step "Fix: npm run format"
        (cd "${app_dir}" && npm run format) || fail "npm run format failed." fix
    }
}

docker_job() {
    need docker "Install Docker." docker || return
    step "Docker Build Validation"
    (cd "${editor_dir}" && docker build --platform linux/amd64 -t m3u-editor:ci-local .) ||
        fail "The Docker build failed." docker
}

jobs=("$@")
[[ ${#jobs[@]} == 0 ]] && jobs=(lint security ui test)
expanded=()
for job in ${jobs[@]+"${jobs[@]}"}; do
    if [[ "${job}" == all ]]; then expanded+=(lint security ui test); else expanded+=("${job}"); fi
done

for job in "${expanded[@]}"; do
    case "${job}" in
        fix) fix ;;
        lint) lint ;;
        security) security ;;
        ui) ui ;;
        test) test_job ;;
        docker) docker_job ;;
        *) fail "Unknown job '${job}' (fix, lint, security, ui, test, docker, all)." "${job}" ;;
    esac
done

echo
if [[ ${#failed[@]} -gt 0 ]]; then
    printf '\033[31mFailed: %s\033[0m\n' "$(printf '%s\n' "${failed[@]}" | sort -u | paste -sd ' ' -)"
    exit 1
fi
printf '\033[32mAll checks passed: %s\033[0m\n' "${expanded[*]}"
