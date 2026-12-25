# Local Development

M3U Editor is a [Laravel for Rust](https://github.com/laravel/rust) app: the UI (Inertia, React and shadcn/ui), the public routes (playlists, EPGs, the Xtream API, HDHomeRun, streams), the token API, Reverb, the scheduler and the queued jobs. It uses PostgreSQL and Redis. It's laid out as a `laravel new` app is, with its `.env`, `lang/*.json`, `public/` and `storage/` in the project's folder, so the [Laravel CLI](https://laravel.com/rust/docs) runs its commands from anywhere in it: `laravel migrate`, `laravel route:list`, `laravel help dvr:seed-demo`.

`AGENTS.md` covers the code's layout and conventions, and `docs/dvr.md` the DVR's internals. User-facing docs (installing, configuring, every feature) are on the [docs site](https://m3ue.sparkison.dev) (its source is the `m3u-editor-docs-v2` repository), not here.

## Prerequisites

- Node.js 24 and npm
- Rust stable, from [rustup](https://rustup.rs)
- The [Laravel CLI](https://laravel.com/rust/docs/installation)
- PostgreSQL 15+ (the only database the app supports). The tests also need `psql`, `createdb` and `dropdb` on the `PATH`.
- Redis
- Optional: [m3u-proxy](https://github.com/m3ue/m3u-proxy), for proxied streams.

> If `cargo` fails with "Rust is not installed", another tool's shim is shadowing rustup's. Put `~/.rustup/toolchains/stable-<your-target>/bin` (or `~/.cargo/bin`) first on your `PATH`.

## First-time setup

From the project's folder:

```sh
cp .env.example .env                       # then set the values below
npm install
npx vp hooks enable                        # the pre-commit hook, which formats the staged UI files
ln -s ../storage/app/public public/storage # uploads (logos, placeholders) under /storage
laravel migrate
```

In `.env`, set:

- `DB_*` and `REDIS_*` for your PostgreSQL and Redis.
- `APP_KEY`: `base64:` followed by the output of `openssl rand -base64 32`.
- `SERVER_PORT`: the port the app listens on (8000 when unset), and `APP_URL` to the address you open it at (`http://127.0.0.1:8000`, or a local domain you proxy to that port), since the app builds its links from it.
- `REVERB_APP_ID` and `REVERB_APP_SECRET` (any values) for websockets, and `VITE_REVERB_PORT` to the same port as `REVERB_PORT`, so the browser reaches Reverb directly.

`migrate` loads `database/schema/postgres-schema.sql` into an empty database, then runs the app's migrations. To move an old SQLite install into PostgreSQL, run `laravel db:import-sqlite path/to/database.sqlite` on a migrated, empty database (`--force` replaces what's there).

## Running it

```sh
laravel dev
```

That runs the `dev` script in `package.json`: the app's HTTP server (`serve`), the queued jobs (`app:horizon`), Reverb (`reverb:start`, on `REVERB_PORT`) and Vite, in one terminal with each line prefixed by its process's name. Ctrl+C stops them all. Saving a file in `src/`, the migrations, the mail and error views, `Cargo.toml`, `Cargo.lock` or `.env` rebuilds the app and restarts its processes (`nodemon.json` lists what it watches), and UI changes hot-reload through Vite.

Everything local builds one profile, `dev` (`target/debug`): `laravel dev`, other commands through the Laravel CLI (`laravel <command>`), the tests, clippy and CI. Its dependencies are fully optimized (compiled once, then cached) and the app's own code isn't, so the heavy work runs near release speed and a change rebuilds in about half a minute. Docker builds `--release`.

To run a process on its own, use its script:

| Command | What it's for |
| --- | --- |
| `npm run dev:server` | The UI, the public routes and the token API. |
| `npm run dev:horizon` | The queued jobs. The optional queues' workers (DVR, downloads, AIOStreams, SchedulesDirect) start once their queue gets a job. |
| `npm run dev:reverb` | Websockets (notifications and live progress). |
| `npm run dev:schedule` | The scheduled tasks (`src/console/schedule.rs`). Not part of `laravel dev`: run it beside it when you need them. |
| `npm run dev:vite` | Vite, for the UI. Without it, the UI loads the last `npm run build` (`public/build`). |
| `laravel network:broadcast` | Optional. The daemon that starts, transitions and heals network broadcasts. |

The container's boot commands run the same way: `app:create-default-admin` (the first administrator, `admin` / `admin`, while there are no users), `app:reset-sync-process`, `app:cleanup-stale-files`, `app:update-check` and, on an external database, `app:configure-pg-trgm`. Thirty seconds after start, `m3u-proxy:register-webhook --force` registers the editor's webhook with m3u-proxy (`docker/supervisord.conf`'s `proxy-webhook`), which the schedule keeps registered.

In the Docker image, Caddy sits in front of these processes on one port (`docker/Caddyfile`), routing `/app` to Reverb and `/m3u-proxy/` to m3u-proxy. Locally there's no proxy in front: the app serves `public/` (and `/storage` through the link above) itself, the browser reaches Reverb on `VITE_REVERB_PORT`, and m3u-proxy is reached at its own address (Settings > Proxy).

When the app reads a new environment variable, add it to `docker/app-env.list`, which the container's `docker/app.sh` passes through (`cargo test --test suite app_env_list::` fails until you do), and document it in `.env.example`.

## Testing

Run the tests your change touches, not the whole suite:

```sh
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test --lib                                   # unit tests (filter: --lib epg)
cargo test --test suite <name>::                   # one integration test file (tests/suite/<name>.rs)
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

The integration tests are one binary (`tests/suite/main.rs` declares a module per file), so the app links once and every test runs side by side in one process. A test therefore never sets process environment variables or other process-wide state: one that needs a setting starts an application of its own (`#[laravel::test(app = ...)]` with `app::testing::configure().with_env(...)`), and fakes and container services (`app.swap(...)`) are per application. Each test gets its own copy of a database built from the schema, and Redis tests use database 15, under key prefixes of their own (`src/testing.rs`), since their records' ids repeat from one test database to the next. Files a test writes go in a folder of its own for the same reason. The copies rebuild after every compile, many at once, which overflows PostgreSQL's default lock table ("out of shared memory"). Raise the test server's limit once, as CI does (`ALTER SYSTEM SET max_locks_per_transaction = 256;` as a superuser, then restart it), or run tests with `-- --test-threads=4`.

**Before pushing**, `tools/ci.sh` runs what CI runs (`.github/workflows/ci.yml`):

```sh
tools/ci.sh                          # lint, security, ui and test (the whole suite)
tools/ci.sh fix all                  # format the Rust and the UI first, then run them all
tools/ci.sh lint ui                  # only those jobs
TEST_THREADS=4 tools/ci.sh test      # a test server with the default lock limit
tools/ci.sh all docker               # with CI's Docker build too
```

`fix` runs `cargo fmt` and `npm run format`. `lint` checks that `config/dev.php` matches `config/editor.json`, then runs `cargo fmt --check` and clippy. `security` runs `npm audit` and `cargo audit` (`cargo install cargo-audit --locked` once). `ui` runs the TypeScript check and the build. `test` runs every Rust test. It ends by listing the jobs that failed.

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
- Plugin API endpoints (a plugin answering HTTP requests). The old panel's malware scan, installs from a server path and plugin-owned tables are dropped: a plugin keeps its records in `ctx.store`. Plugins are JavaScript now (`api_version` 2). Official plugins install and update from their GitHub releases (`src/plugins/official.rs`), any other from an uploaded zip or a GitHub release an admin reviews (`src/plugins/installs.rs`); plugins built for the PHP API are retired at boot and not listed. Scheduled runs are the manifest's `schedules` (an action, an optional on/off setting and a cron or cron setting), queued by `plugins:run-scheduled` every minute; a plugin's yt-dlp lookups (`ctx.youtube`) go through the proxy's `/ytdlp/metadata` while the proxy integration is on, else the local `yt-dlp`.

Remove an entry here when its port lands.
