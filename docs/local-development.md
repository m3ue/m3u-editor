# Local Development

M3U Editor is a [Laravel for Rust](https://github.com/laravel/rust) app: the UI (Inertia, React and shadcn/ui), the public routes (playlists, EPGs, the Xtream API, HDHomeRun, streams), the token API, Reverb, the scheduler and the queued jobs. It uses PostgreSQL and Redis. It's laid out as a `laravel new` app is, with its `.env`, `lang/*.json`, `public/` and `storage/` in the project's folder, so the [Laravel CLI](https://laravel.com/rust/docs) runs its commands from anywhere in it: `laravel route:list`, `laravel help dvr:seed-demo`. The CLI builds and runs the `dev` profile (`target/debug`), so its first command after a change compiles it.

In the Docker image, Caddy serves static files and proxies everything else to the app (`docker/Caddyfile`). Locally, `tools/dev-caddy.sh` runs the same Caddyfile, so one address serves the whole app.

`AGENTS.md` covers the code's layout and conventions, and `docs/dvr.md` the DVR's internals. User-facing docs (installing, configuring, every feature) are on the [docs site](https://m3ue.sparkison.dev) (its source is the `m3u-editor-docs-v2` repository), not here.

## Prerequisites

- Node.js 22+ and npm
- Rust stable, from [rustup](https://rustup.rs)
- PostgreSQL 15+ (the only database the app supports). The tests also need `psql`, `createdb` and `dropdb` on the `PATH`.
- Redis
- [Caddy](https://caddyserver.com), or [FrankenPHP](https://frankenphp.dev) (a Caddy build), to serve the app on one address. Without it, see [Without Caddy](#without-caddy).
- Optional: [m3u-proxy](https://github.com/m3ue/m3u-proxy) on `127.0.0.1:8085`, for proxied streams.

> If `cargo` fails with "Rust is not installed", another tool's shim is shadowing rustup's. Put `~/.rustup/toolchains/stable-<your-target>/bin` (or `~/.cargo/bin`) first on your `PATH`.

## First-time setup

From the project's folder:

```sh
cp .env.example .env            # set the DB_* and REDIS_* values, and APP_KEY (base64:$(openssl rand -base64 32))
npm install && npm run build    # the UI's assets (public/build)
npx vp hooks enable             # the pre-commit hook, which formats the staged UI files
cargo build --profile fastdev   # target/fastdev/m3ue-worker
tools/dev-rust.sh migrate
```

`fastdev` is an optimized profile that builds much faster than `--release`, which Docker uses. `migrate` loads `database/schema/postgres-schema.sql` into an empty database, then runs the app's migrations. To move an old SQLite install into PostgreSQL, run `tools/dev-rust.sh db:import-sqlite path/to/database.sqlite` on a migrated, empty database (`--force` replaces what's there).

## Running it

`tools/dev-rust.sh` runs the app with only the environment variables it reads, taken from your `.env`, as `docker/app.sh` does in the container. Both pass the names in `docker/app-env.list`: when the app reads a new variable, add it there (`cargo test --test app_env_list` fails until you do) and document it in `.env.example`.

`tools/dev.sh` runs the usual set in one terminal: `serve` (on port 36402, where `tools/dev-caddy.sh` proxies; `--port=N` picks another), `app:horizon`, `reverb:start` (on your `.env`'s `REVERB_PORT`) and `npm run dev`, each line prefixed with its process's name. Ctrl+C stops them all. When `cargo build --profile fastdev` replaces the binary, it restarts the Rust processes on the new build by itself. `--schedule` adds `schedule:work`, `--caddy` adds `tools/dev-caddy.sh`, `--no-vite` leaves Vite out, and `--bin=PATH` runs another build (`tools/dev-rust.sh` takes it too, as its first argument).

To run a process on its own, run it from the project's folder:

| Command | What it's for |
| --- | --- |
| `tools/dev-rust.sh serve --host 127.0.0.1 --port 36402` | **Required.** The UI, the public routes and the token API. |
| `tools/dev-rust.sh app:horizon` | The queued jobs. The optional queues' workers (DVR, downloads, AIOStreams, SchedulesDirect) start once their queue gets a job. |
| `tools/dev-rust.sh reverb:start --host=127.0.0.1 --port=6005` | Websockets (notifications and live progress). Use your `.env`'s `REVERB_PORT`. |
| `tools/dev-rust.sh schedule:work` | The scheduled tasks (`src/console/schedule.rs`). |
| `tools/dev-rust.sh network:broadcast` | Optional. The daemon that starts, transitions and heals network broadcasts. |
| `tools/dev-caddy.sh` | Serves the app on `http://127.0.0.1:8899` (see below). |

Open `http://127.0.0.1:8899`, or the local domain you proxy to it, and set `APP_URL` in `.env` to that address, since the app builds links from it.

For UI work, run `npm run dev` instead of `npm run build`: it writes `public/hot`, and the UI loads its assets from Vite with hot reload. Delete `public/hot` (or stop Vite) to go back to the build.

After a Rust change, rebuild (`cargo build --profile fastdev`). `tools/dev.sh` restarts its Rust processes on the new build; processes you started yourself need restarting (`serve`, plus `app:horizon` if job code changed and `schedule:work` if the schedule did).

The container's boot commands run the same way: `app:create-default-admin` (the first administrator, `admin` / `admin`, while there are no users), `app:reset-sync-process`, `app:cleanup-stale-files`, `app:update-check` and, on an external database, `app:configure-pg-trgm`. Thirty seconds after start, `m3u-proxy:register-webhook --force` registers the editor's webhook with m3u-proxy (`docker/supervisord.conf`'s `proxy-webhook`), which the schedule keeps registered.

### Serving the app (`tools/dev-caddy.sh`)

`tools/dev-caddy.sh` runs the container's `docker/Caddyfile`:

- Files under `public/` and `storage/app/public/` (at `/storage/`) are served as they are.
- `/app` and `/apps` go to Reverb, and `/m3u-proxy/` to m3u-proxy.
- `/internal/*` and dotfiles are refused.
- Everything else goes to the app's `serve`.

| Variable | Default | |
| --- | --- | --- |
| `DEV_HTTP_PORT` | `8899` | where it listens |
| `REVERB_PORT` | `6005` | Reverb's port |
| `M3U_PROXY_DEV_TARGET` | `127.0.0.1:8085` | m3u-proxy's address |
| `CADDY_BIN` | `caddy`, else `frankenphp` | the binary |

To use a local domain, proxy it to the `tools/dev-caddy.sh` port, never to the app's own port: Caddy is what routes `/m3u-proxy/` and Reverb's `/app`, as in the container. For example `herd proxy m3ueditor http://127.0.0.1:8899`, `valet proxy m3ueditor http://127.0.0.1:8899` or `flock proxy m3ueditor 8899`.

### Without Caddy

Open the app at `http://127.0.0.1:36402`. It serves its own build and pages, but not `public/` images, `/storage/` files, Reverb at `/app` (so no live notifications) or `/m3u-proxy/`.

## Testing

Run the tests your change touches, not the whole suite:

```sh
cargo fmt
cargo clippy --profile fastdev --all-targets -- -D warnings
cargo test --profile fastdev --lib                 # unit tests (filter: --lib epg)
cargo test --profile fastdev --test <name>         # one integration test file (tests/<name>.rs)
npm run types:check                                # the UI's TypeScript
npm run format                                     # format the UI (CI runs npm run format:check)
```

The UI is formatted by Vite+'s formatter (`vp fmt`, Oxfmt, configured in `vite.config.ts`'s `fmt`), and the pre-commit hook (`.vite-hooks/pre-commit`, installed by `npx vp hooks enable`) formats the staged files with `vp staged`. `vp hooks enable` skips a clone whose `core.hooksPath` is already set: unset it first (`git config --unset core.hooksPath`) if nothing else uses it.

The integration tests need a PostgreSQL user that can create databases, and Redis, both set in `.env.testing`:

```ini
DB_HOST=127.0.0.1
DB_PORT=5432
DB_USERNAME=postgres
DB_PASSWORD=
REDIS_SERVER_PORT=6379
```

Each test gets its own copy of a database built from the schema, and Redis tests use database 15. The copies rebuild after every compile, many at once, which overflows PostgreSQL's default lock table ("out of shared memory"). Raise the test server's limit once, as CI does (`ALTER SYSTEM SET max_locks_per_transaction = 256;` as a superuser, then restart it), or run tests with `-- --test-threads=4`.

**Before pushing**, `tools/ci.sh` runs what CI runs (`.github/workflows/ci.yml`):

```sh
tools/ci.sh                          # lint, security, ui and test (the whole suite)
tools/ci.sh lint ui                  # only those jobs
CARGO_PROFILE=fastdev tools/ci.sh    # reuse the local development build
TEST_THREADS=4 tools/ci.sh test      # a test server with the default lock limit
tools/ci.sh all docker               # with CI's Docker build too
```

`lint` checks that `config/dev.php` matches `config/editor.json`, then runs `cargo fmt --check` and clippy. `security` runs `npm audit` and `cargo audit` (`cargo install cargo-audit --locked` once). `ui` runs the TypeScript check and the build. `test` runs every Rust test. It ends by listing the jobs that failed.

## Building the image

```sh
docker build -t m3u-editor:local .
```

The image bundles m3u-proxy, cloned while it builds. These build arguments change what goes in:

| Argument | Default | |
| --- | --- | --- |
| `M3U_PROXY_REPO`, `M3U_PROXY_BRANCH` | `m3ue/m3u-proxy`, `master` | the proxy's repository and branch |
| `M3U_PROXY_COMMIT` | the branch's tip | a full SHA to pin the proxy to (the release workflows pin it) |
| `M3U_PROXY_LOCAL_DIR` | none | a local proxy checkout instead, relative to the build context |
| `CARGO_CODEGEN_UNITS`, `BUILD_JOBS` | `16`, one per CPU | lower `BUILD_JOBS` on a host short of memory |
| `GIT_BRANCH`, `GIT_COMMIT`, `GIT_TAG` | none | the build's version details, which CI sets; the update check reads `GIT_BRANCH` |

To build with the monorepo's own m3u-proxy, build from the monorepo's root:

```sh
docker build -f m3u-editor/Dockerfile --build-arg M3U_PROXY_LOCAL_DIR=m3u-proxy -t m3u-editor:local ..
```

In a running container, `m3ue` runs the app's commands with the settings its own processes use (`docker/m3ue`, over the environment `start-container` saves to `/run/m3ue/env`). Running `m3ue-worker` directly misses that environment:

```sh
docker exec -it m3u-editor m3ue app:reset-password
docker exec m3u-editor m3ue list
```

## Not ported yet

The app replaced a Laravel (PHP) app with a Filament panel. What it doesn't have yet:

- The pages whose paths still say they aren't available yet (`src/http/handlers/ui/not_ported.rs` lists the ported ones).
- The rest of the plugin system: installs from an uploaded archive or any GitHub release and their reviews, the malware scan, plugin-owned tables, plugin API endpoints, uninstall, and the Overview and Create Plugin pages. Plugins are JavaScript now (`api_version` 2). Official plugins install and update from their GitHub releases (`src/plugins/official.rs`); plugins built for the PHP API are retired at boot and not listed. Scheduled runs are the manifest's `schedules` (an action, an optional on/off setting and a cron or cron setting), queued by `plugins:run-scheduled` every minute; a plugin's yt-dlp lookups (`ctx.youtube`) go through the proxy's `/ytdlp/metadata` while the proxy integration is on, else the local `yt-dlp`.

Remove an entry here when its port lands.
