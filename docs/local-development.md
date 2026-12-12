# Local Development

M3U Editor is moving from Laravel (PHP) to [Laravel for Rust](https://github.com/laravel/rust). While the move is under way, it runs as two apps that share one PostgreSQL database, one Redis and the `storage/` folder:

- **The Rust app** (`rust-worker/`): the UI (Inertia, React and shadcn/ui), the public routes (playlists, EPGs, the Xtream API, HDHomeRun, streams), the panel API, Reverb and most queued jobs.
- **The PHP app** (this folder): the database migrations, settings, the scheduler and the jobs not ported yet. Its old Filament panel (under `/prev`) is kept only as a reference while its pages move to the UI.

In the Docker image, nginx sits in front of both and sends each path to the right app (`docker/8.4/nginx/laravel.conf`). Locally, `tools/Caddyfile.dev` does the same job with FrankenPHP, so one address serves both apps.

See [Port status](#port-status) for what has moved so far.

## Prerequisites

- PHP 8.4 and Composer
- Node.js 22+ and npm
- Rust stable, from [rustup](https://rustup.rs)
- PostgreSQL 15+. The Rust app only supports PostgreSQL, so SQLite won't work here. Its tests also need `psql`, `createdb` and `dropdb` on the `PATH`.
- Redis
- [FrankenPHP](https://frankenphp.dev), to serve both apps on one address. Flock and Herd both ship it. Without it, see [Without FrankenPHP](#without-frankenphp).
- Optional: [m3u-proxy](https://github.com/sparkison/m3u-proxy) on `127.0.0.1:8085`, for proxied streams.

> If `cargo` fails with "Rust is not installed", another tool's shim is shadowing rustup's. Put `~/.rustup/toolchains/stable-<your-target>/bin` (or `~/.cargo/bin`) first on your `PATH`.

## First-time setup

From the editor's folder (`m3u-editor/`):

```sh
# PHP app
composer install
cp .env.example .env            # then set DB_CONNECTION=pgsql and the DB_* and REDIS_* values
php artisan key:generate
php artisan migrate
npm install && npm run build    # the Filament panel's assets

# Rust app
cd rust-worker
npm install && npm run build    # the UI's assets (rust-worker/public/build)
cargo build --profile fastdev   # rust-worker/target/fastdev/m3ue-worker
cd ..
```

`fastdev` is an optimized profile that builds much faster than `--release`. Docker ships `--release`. The PHP app owns the schema, so run `php artisan migrate` after pulling migrations. The Rust app has no migrations of its own.

## Running it

The Rust app reads its configuration from the environment, but it expects different values than PHP for some shared names (`DB_CONNECTION`, `CACHE_STORE`, `QUEUE_CONNECTION` and more). `tools/dev-rust.sh` runs it with only the variables it reads, taken from your `.env`, as `docker/8.4/rust-worker.sh` does in the container.

Run each process in its own terminal, from the editor's folder:

| Command | What it's for |
| --- | --- |
| `tools/dev-rust.sh serve --host 127.0.0.1 --port 36402` | **Required.** The UI, the public routes and the panel API. The PHP app calls the panel API at `RUST_HTTP_URL` (default `http://127.0.0.1:36402`). |
| `tools/dev-rust.sh horizon` | The Rust app's queued jobs (imports, EPGs, DVR and more). |
| `tools/dev-rust.sh reverb:start --host=127.0.0.1 --port=6005` | Websockets (live notifications and progress). Use your `.env`'s `REVERB_PORT`. |
| `tools/dev-rust.sh schedule:work` | The Rust app's scheduled tasks (playlist syncs). |
| `tools/dev-rust.sh network:broadcast` | Optional. Network broadcasts (the daemon that starts, transitions and heals live network streams). Only needed when working on networks. |
| `php artisan horizon` | The PHP app's queued jobs, including the callbacks the Rust app hands back. |
| `php artisan schedule:work` | The PHP app's scheduled tasks (EPG syncs, cleanups and the rest not moved yet). |
| `frankenphp run --config tools/Caddyfile.dev --adapter caddyfile` | Serves both apps on `http://127.0.0.1:8899` (see below). |

Then open `http://127.0.0.1:8899`, or the local domain you proxy to it. Set `APP_URL` in `.env` to the address you use, because both apps build links from it.

For frontend work on the UI, run `npm run dev` in `rust-worker/` instead of `npm run build`. It writes `rust-worker/public/hot`, and the UI loads its assets from Vite with hot reload. Delete `public/hot` (or stop Vite) to go back to the build.

After a Rust change, rebuild (`cargo build --profile fastdev`) and restart `serve`. Restart `horizon` too if job code changed, and `schedule:work` if the schedule did.

### Serving both apps (`tools/Caddyfile.dev`)

`tools/Caddyfile.dev` mirrors the container's nginx routing:

- UI pages, the public routes and the Xtream API go to the Rust app.
- `/prev`, Livewire and everything else go to PHP, which runs inside FrankenPHP.
- `/app` and `/apps` go to Reverb, and `/m3u-proxy/` goes to m3u-proxy.
- When the Rust app hands a request back (`X-Accel-Redirect: /@php`), PHP answers it.

Run FrankenPHP from the editor's folder, with your PHP's `php.ini` if you need its extensions or settings (`PHPRC=/path/to/php/8.4`). These variables change its ports:

| Variable | Default | |
| --- | --- | --- |
| `DEV_HTTP_PORT` | `8899` | where it listens |
| `RUST_HTTP_PORT` | `36402` | the Rust app's `serve` port |
| `REVERB_PORT` | `6005` | Reverb's port |
| `M3U_PROXY_DEV_TARGET` | `127.0.0.1:8085` | m3u-proxy's address |
| `LOGIN_PATH` | `login` | match the `.env` value if you changed it |

To use a local domain, point it at port 8899 with your environment's proxy feature. For example, Flock: `flock proxy m3ueditor 8899`. Herd: `herd proxy m3ueditor http://127.0.0.1:8899`. Valet: `valet proxy m3ueditor http://127.0.0.1:8899`.

When nginx's routing changes (`docker/8.4/nginx/laravel.conf`), make the same change in `tools/Caddyfile.dev`.

### Without FrankenPHP

You can serve PHP any other way (Herd, Valet, `php artisan serve`) and open the Rust app directly at `http://127.0.0.1:36402`. Two things don't work that way:

- Requests the Rust app hands back to PHP. These are some playlist and EPG URLs.
- Signing out of both apps at once, because they are on different addresses.

## Testing

Run only the tests your change touches, never the whole suite.

**PHP** (Pest):

```sh
php artisan test --compact tests/Feature/SomeTest.php
vendor/bin/pint --dirty
vendor/bin/phpstan analyse --memory-limit=2G
```

**Rust** (from `rust-worker/`):

```sh
cargo fmt
cargo clippy --profile fastdev --all-targets -- -D warnings
cargo test --profile fastdev --lib                 # unit tests (filter: --lib epg)
cargo test --profile fastdev --test <name>         # one integration test file (tests/<name>.rs)
```

The integration tests need a PostgreSQL user that can create databases, plus Redis. Configure both in `rust-worker/.env.testing`:

```ini
DB_HOST=127.0.0.1
DB_PORT=5432
DB_USERNAME=postgres
DB_PASSWORD=
REDIS_SERVER_PORT=6379
```

Each test gets its own copy of a database built from `rust-worker/database/schema/postgres-schema.sql`. Redis tests use database 15. After the PHP app's migrations change, refresh the schema dump as `rust-worker/AGENTS.md` describes.

**Parity** (PHP against Rust): `rust-worker/parity/parity.sh` runs both sides on the same data and compares the results. From the editor's folder:

```sh
mkdir -p /path/to/out
WORKER=$PWD/rust-worker/target/fastdev/m3ue-worker PARITY_OUT=/path/to/out PARITY_MODE=compare rust-worker/parity/parity.sh http
```

`WORKER` defaults to the release build, so point it at the build you just made. Suites whose PHP side is gone run with `PARITY_MODE=check` instead. Never `record` those, because that would overwrite their golden files. Most suites need the provider fakes from m3u-api-tester. See `rust-worker/parity/README.md` for the suites and their setup.

## Port status

What runs where today. Update this section as work moves from PHP to Rust.

**Rust** (`rust-worker/`):

- The UI: the dashboard, sign-in (over `laravel-fortify`, with the two-factor challenge; secrets set up in the panel carry over, recovery codes don't), the profile (name and email, password, two-factor setup and recovery codes), the user menu's language switcher (kept on the user, as the panel's was) and the forced password change, API Tokens (the user's Sanctum tokens: create, shown once, edit and delete), Assets (the cached logos, uploads and placeholders, indexed as the page opens, with their stats, preview, upload, rescan, the logo repository's refresh and the deletes), the API docs (`/docs/api`, over `laravel-openapi`: the routes Scramble documented, by path, tag and security; request and response schemas aren't declared yet), Backup & Restore, Users (with impersonation), and Sources (the list, with its actions, delete and switches, and the edit form's General, Auth, Type (with Provider Profiles and the connection tests) and Scheduling tabs, and Processing (import preferences, stream probing, auto-enable, series, VOD and media server options, Dynamic Groups (TMDB), the find & replace, enable/disable and sort rules, Auto-Merge and Auto-Add to Custom Playlist; with the regex tester and the Dynamic Groups preview), Output, and the DVR, Requests and AIOStreams tabs the playlist forms share), the create form, which queues the new source's first import, the edit page's Playlist Actions menu, Copy Changes, Migrate Provider (its preview, match review and apply), the TMDB fetches and Create Merged Playlist with Local Media)), and EPGs (the list, with its process, cache, reset, download and delete actions and the Auto Sync switch, and the create and edit form, with the SchedulesDirect connection test, lineup search, Manage SD Lineups and the delete action's lineup removal, and the view page: its progress, information and the guide viewer, with its channel edit dialog), Merged EPGs (the list, with its actions and the Auto Sync switch, the create and edit form, whose source EPGs are ranked in order, and the view page with the guide viewer), and EPG Maps (the list, Map EPG to Playlist, Undo EPG Map, the edit form, the Override and Recurring switches, Run Now, Restart Now and delete, and the review page: its last run, Build and Reset Candidates, the candidate review (apply, change to an alternative or any of the EPG's channels, skip, and the bulk actions) and the mapped channels, with Unmap), and EPG Channels (the list with its EPG filter, the editable name cells and edit form, and Find & Replace and its undo), and Groups and VOD Groups (the lists, one tab per playlist, with the editable name and sort order cells, the Auto Enable switch, New group and New Merged Group, Find & Replace and its undo, the actions on a group's channels: move, stream profile, renumber, sort, enable and disable, Add to Custom Playlist and Add to Bouquet, the merged groups' Manage Groups and Add to Merged Group, a live group's Merge Same ID and Unmerge, and a VOD group's Fetch Provider Metadata, Fetch TMDB Metadata, Reclassify to TMDB Genres (now a Rust job) and Sync VOD .strm file), and Categories (the list, one tab per playlist, with the editable name and sort order cells, the Auto Enable switch, New Merged Category, Find & Replace and its undo, and the actions on a category's series: Add to Custom Playlist and Add to Bouquet, Manage Categories and Add to Merged Category, move, Sort by Date, Reclassify to TMDB Genres, Fetch Provider Metadata, Fetch TMDB Metadata, Sync Series .strm files, enable and disable; and the Groups' and VOD Groups' edit page: the header actions, the name, sort order, enabled and profile settings, and the group's channels (or a merged group's child groups, with detach); and the edit page: the header actions, the name, sort order, enabled and stream file settings, and the category's series (or a merged category's child categories, with detach)), and Live Channels (the list, one tab per playlist, with the status, EPG, AED and probe filters, the editable cells, switches and Preferred Icon select, Merge and Unmerge Same ID, Map EPG to Playlist and its undo, and Find & Replace and its undo, and the bulk actions: Add to Custom Playlist, Move to Group, Renumber, the preferred icon, logo override and logo cache, Map EPG to selected and its undo, EPG mapping, AED profile, timeshift, EPG shift and TVG ID, Find & Replace and its undo, stream profile, TVG type, merge, Add as failover, probing, Probe Streams, enable and disable, and the custom channel create page and the edit page, with its EPG channel, catchup channel and ranked failover searches, and a custom channel's delete; the view, play, import and export aren't ported yet), and VOD (the list, one tab per playlist, with the status, metadata, TMDB, EPG and probe filters, the editable cells, switches and Preferred Icon select, Merge and Unmerge Same ID, Fetch Provider Metadata, Fetch TMDB Metadata, Sync VOD .strm files, Sort by Release Date, and Find & Replace and its undo, and the bulk actions: Add to Custom Playlist, Move to Group, Renumber, the preferred icon, logo override and logo cache, Fetch Provider Metadata, Fetch TMDB Metadata and Sync VOD .strm files on the selection, Find & Replace and its undo, stream profile, merge, Add as failover, probing, Probe Streams, enable, disable and delete, and the row actions: Fetch TMDB Metadata, Fetch Provider Metadata, Sync VOD .strm file, Probe Stream and delete; and the custom channel create page and the edit page, with its VOD Settings (the metadata) and stream file settings; the Cached and Radarr Cleanup columns, Manual TMDB Search, Cache Now, the view, play, import and export aren't ported yet), and Series (the list, one tab per playlist, with the status, TMDB/TVDB and probe filters, the season, episode and probe counts, the editable sort order cell and the enabled switch, Merge and Unmerge Series, Fetch Provider Metadata, Fetch TMDB Metadata, Sync Series .strm files, Sort by Date, and Find & Replace, and the bulk actions: Add to Custom Playlist, move, the poster URL and poster cache, Fetch Provider Metadata, Fetch TMDB Metadata, Sync Series .strm files, Find & Replace, the episodes' probing, Probe Streams, enable, disable and delete, and the row actions: move, Fetch TMDB Metadata, Fetch Provider Metadata, Sync Series .strm files, Probe Episode Streams and delete, and the edit page: the details, stream file settings and ranked failover series (whose episodes it links), with Fetch Provider Metadata, Sync Series .strm files, enable and disable all episodes, and delete, and its episodes (by season, with the enabled and probing switches and the bulk enable, disable, probing and Probe Streams); Add Series, Manual TMDB Search, the cache actions, the view page, and an episode's play, details and rescan aren't ported yet), and Media Servers (the list, with the type and enabled filters, the Enabled switch, Sync Now, Test Connection and Refresh Libraries (the services' `testConnection()` and `fetchLibraries()`), Cleanup Duplicates, Flush Library, Reset status and delete, which takes the media server's playlist with it, and the bulk sync, reset and delete, and the create and edit form: the connection (with Emby and Jellyfin's user sign-in and the connection, WebDAV, AIOStreams and local scan buttons that discover libraries and catalogs), import settings, library and catalog selection, stream selection, schedule, sync status, Plex Management (the server info, DVR sync check, tuners, libraries and recordings, with the Plex DVR menu that registers and removes tuners, removes the DVR, refreshes the guide, forces a channel sync and scans the libraries), Networks and Requests tabs, and its Movies and Series tables (the VOD and Series lists scoped to its playlist; for AIOStreams, its added titles with their resolution status and the automatic Rescan), and an Emby server's Managed Libraries (publishing groups, categories, Dynamic Groups and custom playlists into new or existing Emby libraries through the companion plugin, with the mapping edit form, the switches, reconcile and delete), and an AIOStreams server's Browse Catalog (its catalog rows, the search, a title's details, seasons and episodes, and Add to Library for a title, its picked episodes or a selection); the AIOStreams manual stream picker, and the catalog's watching (its source picker and Continue Watching, which wait for the in-app player) aren't ported yet), and Stream Profiles (the list with its All, Transcoding and Adaptive tabs, Generate Default Profiles, Copy to User and the deletes an adaptive profile's references hold back, and the create and edit form: the backend's arguments and format, a resolver's cookies file check and connection limit, and an adaptive profile's rules; the rule cards are titled by their profile rather than their conditions, and the docs link doesn't follow the backend), and the VOD and Series Dynamic Groups (the listings, one tab per playlist, with the create and edit form, which writes the rule into its playlist's Dynamic Groups (TMDB) configuration and makes or renames its group at once, the delete, which takes the rule with it, and the group's page: its details, what its last sync added and removed, and its members in their TMDB order (a simple table rather than the VOD and Series tables, without Cache Now); the listings show without the TMDB check the sidebar made, and search by name only), and Stream File Settings (the list with its type filter, assignment counts, Enabled switch, Copy to User and the deletes, and the create and edit form: the sync location check, the type's path structure, metadata, Trash Guide naming, filename cleansing, name filtering, NFO and media server scan options, and the Path Preview, opened from a button rather than drawn as the form changes), and Merged Playlists (the list with its group and content counts, the Proxy switch, links and deletes, and the create and edit form: General, Auth, Output and the DVR, Requests and AIOStreams tabs, with its source playlists below, attached, detached and their content types edited; the view page isn't ported yet), and Custom Playlists (the list with its stream and content counts, the Proxy switch (held on while the playlist has channels from pooled Provider Profiles), links, Duplicate and deletes, and the create and edit form: General, Auth, Processing (the sort and renumber configs run after each sync), Output and the DVR, Requests and AIOStreams tabs, and its Live Channels, VOD Channels, Series, Groups and Categories below, a tab each: the channels and series attached (searched, once each), detached, alone or queued for a selection, their pivot channel number and sort order edited, renumbered and sorted inside the playlist only, added to a custom group or category, filtered by it (or Uncategorized, in place of the panel's tab per group) and searched and sorted by it, with Create Custom Channel and the channels' and series' own actions; the groups and categories created, renamed and deleted; the view page isn't ported yet, and rows and tags can't be reordered by dragging), and Playlist Aliases (the list with each alias's target, bouquets, streams and filtered content counts, the Proxy switch, links, Duplicate and deletes, and the create and edit form: General (with its source playlist), Auth, Providers (filled from the source playlist's provider URLs with a button, with each entry's connection test), Channel Filter (the bouquets, the live, VOD and series pickers over the target's groups (per source for a merged playlist, with a standard playlist's own groups beside them), and the custom live group order) and Output; the Channel Filter shows once the alias is saved and follows the saved target (a new target clears it when saved), a newly picked group joins the order on save, the bouquet select can't create a bouquet, and the view page isn't ported yet), and Networks (the list with each network's schedule, content count, media server, transcoding and broadcast status, its filters, the Enabled switch (which stops a running broadcast), Generate Schedule (continue or fresh start), Start and Stop Broadcast, and the bulk schedules, broadcasts, logo URL, logo cache and deletes, the create form (the wizard's steps as tabs) and the edit form: Media Server, Network Details, Schedule Settings, EPG and Stream Output (with copyable URLs) and Broadcast Settings (with transcoding and its status), whose saves keep the network's projected channel on its output playlist, and its content below: Add Movies and Add Episodes from the media server's playlist, the edit form (order, weight and pin), the Weight cell, Track Preferences (the item's real audio and subtitle tracks), Link as Chain, Unlink Chain and the deletes; the Manual Schedule Builder isn't ported yet, rows can't be reordered by dragging, the output playlist select can't create a playlist, the logo has no asset picker, and the pickers have no filters), and Playlist Auths (the list with each auth's assigned playlist, recordings and DVR storage, the Enabled switch and the deletes, and the create and edit form: the login (whose username is unique across auths and aliases), its expiry and connection limits, the playlist it's assigned to, and the proxy, content requests, DVR, AIOStreams, library publishing and M3U TV access, whose new Settings Profile tells the auth's signed-in devices; a page each rather than the panel's dialogs), and Playlist Viewers (the list of the viewers on your playlists with their type filter and watch record counts, Clear Watch Progress, the deletes (admin viewers stay), and Preview Relink and Relink Watch Progress over all of your playlists or one (PHP's swept every user's rows when no playlist was picked); the viewer's page, with its watch history, isn't ported yet), and AED Profiles (the list with each profile's channel and group counts, Copy to User, Refresh Games (for a profile matching sports games) and the deletes, and the create and edit form: the Sports API game matching, the title, time and date patterns, the output formats, and Test Extraction over sample titles loaded from a group or channel, with the results as a list; the AI regex builder waits for the Copilot chat, and the logo has no asset picker), and DVR Recordings (the list, every user's for an admin, live while one records, with its status, owner, guest, error and file filters, Retry Post-Processing, Cancel, Reprocess Comskip, Download, Generate NFO files and the deletes, and the recording's page with its artwork, show information, timing and file details; Watch waits for the in-app player, the Channel and Owner columns don't sort, and the series poster doesn't fall back to the show metadata lookup), and Recording Rules (the list with its type filter, the Enabled switch, which schedules a re-enabled rule at once, and the deletes, and the create and edit form, a page each rather than the panel's slide-overs: the DVR setting, the rule type and its manual window, the channel (or From Original Source), the series title and mode, the sports dedup window, comskip, the padding, Keep Last and priority, and a series rule's upcoming airings over the next 14 days, opened from a button and marked Will Record or Skipped without the panel's reason; picking New Episodes Only now sticks, where PHP's saving hook reset it to All Episodes), and Browse Shows (the upcoming programmes of your guides, searched by title, category and description and narrowed to the DVR setting's channels, its group or one channel, grouped into show cards with their posters (series covers, then TMDB, then TVmaze, loaded after the page as the panel did), New (TVmaze's air dates too), Premiere, Series and Scheduled badges, a show's airings in a slide-over with Record, Quick Record Next Airing, Record Series with the setting's defaults, and the Advanced options' series rule; a card's Record Series (defaults) now follows that show's own channel, where the panel used whichever show's slide-over was opened last), and Post Processing (the list with each post process's assignment count, the Enabled switch and the deletes, and the create and edit form: the event, the URL, local script (admins only) or email it runs, the request, script and email options and the conditions, with what it's assigned to (assign a playlist or EPG, and remove) and its logs below, a tab each; the header and variable fields aren't grouped under their own headings), and Channel Scrubbers (the list with each scrubber's last run, the Recurring switch, Run Now, Cancel, Restart Now and the deletes, the create and edit form, a page each rather than the panel's dialogs, whose new scrubber runs at once, and the scrubber's page: its details and run logs, and a run's summary and dead channels; privacy mode starts the dead channels' URL column hidden rather than blurred), and Release Logs (the saved GitHub releases by kind, with their notes and Refresh; the filter starts on All Releases for a build whose branch isn't a release kind, where the panel listed none), and System Health (admins only: the health checks, container services, application, operating system, database (with the embedded PostgreSQL upgrade result and Delete PostgreSQL rollback copy, now a Rust job), cache and queue, and M3U Proxy sections, about the Rust app rather than PHP, with Refresh; the PHP and PHP extensions sections and the Laravel, Filament and Livewire versions are left out, as the PHP app is going away, and the hostname, URL and hosts aren't blurred in privacy mode), and Debug Logs (admins only: the editor's daily log files under `LOG_DIR`, parsed into entries with their context and stack trace, filtered by level and text and paged, with Download and Clear log; the Rust app's own logs go to standard error, so they aren't listed), and the Job Monitor (admins only: the Rust jobs' attempts, which `listeners::queue_monitor` now records in `queue_monitor` as each attempt ends (the queue events have no start, so a row is written once the attempt finishes, with its start worked back from its duration), with the stats, the All, Running, Succeeded and Failed tabs, the queue filter, Retry (through `queue:retry` and the Rust failed jobs table) and the deletes, and Clear History; the Running tab lists the jobs Horizon has reserved now, the stats have no sparklines, a retried attempt's error is only kept once the job fails for good, and the active batches widget and Reset Queue aren't ported yet), and Watch History (the sessions the proxy streamed for your playlists, with the poster, what and who, the player, stream flags and how long, the playlist auth, watching now and transcoded filters, a session's page in place of the panel's slide-over, and the deletes; the date range filter and Play aren't ported yet), and Watch Tracking (the Trakt, SIMKL and MDBList accounts the server sends Playlist Auth watch progress to, with the service filter, the Enabled and Send Progress switches, Add Account and Edit (dialogs, with the Playlist Auths), Connect (the device sign-in, a page rather than the panel's modal, whose code is kept while it's approved, with Get a new code), Test Connection, Import / Export, Disconnect and the deletes, which revoke the sign-in first; the Playlist Auths column doesn't sort), and Devices (Registered Devices, admins only while the push relay is on: every M3U TV install with its owner, playlist, platform, app version and push registration, the platform, revoked and stale filters, Log out, Revoke and Restore access (alone or on a selection) and the deletes, and a device's uploaded logs, on a page rather than the panel's slide-over, with Download; and Device Pairing, for every user while pairing is on, which approves a TV's code with the user's own Playlist Auths in order; Settings Profiles, admins only while the enhanced Xtream API output is on: the managed app settings, each Not managed, a default or enforced, one default per owner, whose saves and deletes tell the profile's signed-in devices; and Home Screens: a playlist's section order, nav and Home toggles and its category and sports rows, with Duplicate to another playlist, whose saves tell the playlist's devices; stale devices aren't colored, the app version doesn't warn about an app too old to sign out, Home Screens' category rows are added once it's saved (the create page has no playlist's categories yet), and its leagues aren't grouped by sport), and Actor Filmography (an actor's TMDB photo, biography and credits, by id or name; scoped to a playlist, only the movies and series it has, each opening its edit page, as the new UI has no view pages; a credit the playlist doesn't have can't be requested through the Arr integrations from it yet), and Sports (a day's games of the picked leagues for one playlist, while Sports is on: the playlist, date (a week back to two weeks ahead) and league picker (a table dialog, the picks kept in the session, at most 30, the defaults on a first visit), the Live Now group with its 30 second refresh and the leagues' groups, each game's channel count, Rematch channels, and a game's slide-over with its score, the playlist's channels showing it, the score by period, key moments, team stats, leaders and game info; the league table has no sport filter, and a channel can't be played from it yet, as the new UI has no player), and the Download Queue (each enabled Sonarr and Radarr integration's downloads, the webhook events merged with the live queue, refreshed every 10 seconds, live items that leave the queue kept as completed (the last poll's items held in the session rather than the page's state), Dismiss, and Approve and Reject for the requests waiting for approval, an episode request adding its series to Sonarr and handing the episode to the `RequestArrEpisode` job, now Rust's; there's no Reverb push from the webhooks yet, and a refused movie or series add says only "Unknown error"), and Cached Downloads (the cached movies and episodes with their stats, status and type filters, progress, size and ETA, the details and error dialogs, and Retry, Cancel, Keep and delete, alone or on a selection), and the Stream Monitor (the m3u-proxy's streams on your playlists and your network and DVR broadcasts, with their clients, media info, failover state and the programme on now, the auto-refresh and URL hiding, Trigger Failover and Remove Stream), and Settings (the cluster's navigation, the General page, with Test WebSocket, and the Proxy page, with the proxy's connection test, API key, the resolver and webhook tests and Clear failed playlists, and the TV App page, with the web app's install, update, rollback and removal, the test notification and test push, device pairing and the notification channels, and Sync Options (its header's Reset Queue, which restarts and clears both apps' queues, isn't ported yet), and Assets (the logo cache and repository, image optimization's sizes, the placeholder images, and the clear expired and clear all logo cache actions), Backups (the automated backups' schedule and limits), SMTP (with its test email, sent with the entered values, as an inline button rather than the header's dialog) API (the API docs switch), Cache (cached content, its retention and the volume callout) and Integrations (TMDB, AIOStreams, MediaFlow Proxy and the Sports APIs, with their connection tests; the league limit offers the saved providers' leagues, refreshed on save rather than as the switches change), AI Copilot (its settings; the Copilot chat itself isn't ported yet) and Alerts (Discord, Slack, Telegram and email, with their test alerts, and the extra notifications); Navigation, which arranges the old panel's sidebar, isn't ported yet, and the new UI doesn't apply the panel-only layout settings: navigation position, content width and breadcrumbs). Pages not ported yet say that they aren't available yet. New list pages start from `m3ue-worker make:resource` (see `rust-worker/AGENTS.md`).
- The public routes: playlists (M3U), EPGs, the Xtream API, HDHomeRun, streams and media proxies, artwork, short URLs, a network's live HLS broadcast, and the M3U TV web app.
- Network broadcasts: the `network:broadcast` daemon (with `network:broadcast:ensure` and `network:broadcast:heal`), the panel's start and stop, and m3u-proxy's broadcast callbacks.
- The panel API (`/internal/panel/*`), which the Filament panel calls for its actions.
- Reverb (websockets).
- The scheduler (`schedule:work`, `rust-worker/src/console/schedule.rs`): playlist, EPG and media server syncs (`app:refresh-playlist`, `app:refresh-epg`, `app:refresh-media-server-integrations`), scheduled backups (`app:run-scheduled-backups`), the sports AED refresh, EPG cache health check and provider profile refresh (every 15 minutes), the m3u-proxy webhook registration (every 5 minutes), the hourly AIOStreams pending resolve, watch history cleanup and network schedule regeneration, the daily Dynamic Groups refresh, logo cleanup, notification and model pruning (`model:prune`) and subscription expiry alerts (at their times in the app timezone), the DVR scheduler tick (`app:dvr-scheduler-tick`) and the hourly DVR retention cleanup, and the cached content cleanups (`cache:cleanup` at 03:00, `cache:cleanup-orphans` at 03:30) and Arr cache failback sweep (every 10 minutes), the daily prune of the worker's failed jobs (`queue:flush --hours=48`, `rust_failed_jobs`), and the hourly update check (`app:update-check`).
- Queued jobs:
  - imports: playlists (Xtream and M3U), series, and EPGs, including Schedules Direct
  - EPG cache, mapping and DVR programmes
  - the sync pipeline phases: find & replace, sorting, channel merge, custom playlist sync, stream probes and STRM files
  - metadata (VOD, series and TMDB)
  - DVR scheduling and post-processing
  - media server syncs, cached content and network schedules
  - sports AED game refreshes
  - backups: creating (including the scheduled backup's prune and the backup a playlist takes before it syncs), restoring, uploading, downloading and deleting them
  - the M3U TV web app's install (downloading, verifying and switching to the latest web build)
  - an episode stream's side effects: prefetching the next episodes into the cache and repairing series failover links
  - watch history accounts (Trakt, SIMKL and MDBList): pushing a viewer's progress once it goes quiet, and the panel's imports and exports (signing in, testing and disconnecting an account stay in the panel)
  - AIOStreams resolution: a movie or episode's best streams stored behind the media proxy with its failover chain (match profiles and manual picks honored), on its own `rust-aiostreams-queue` (`HORIZON_AIOSTREAMS_MAX_PROCESSES`), the summary once a batch settles, and the browse page's bulk "Add to Library" (the panel's manual picker and profile tester stay in PHP)

**PHP** (this folder):

- The old Filament panel under `/prev`, as a reference for porting its pages. The UI doesn't link to it.
- The database migrations and settings.
- The scheduler (`schedule:run`) for the tasks not yet in the Rust app's schedule, and Horizon for the jobs not yet ported.
- The callbacks the Rust app still hands back: resuming (or failing) a PHP job chain that a Rust run took over. Chains come from panel actions and go away as those actions move to the UI.

**Next:**

1. The remaining PHP callbacks and jobs, so every background job runs in Rust.
2. The UI pages that still say they aren't available yet.
3. Removing PHP, nginx's PHP routes, and PHP's Horizon.
