# Rust worker parity suites

The Rust worker replaces PHP jobs one at a time, and each port must leave exactly the rows the
PHP job leaves. These suites check that: they run a job in PHP and in the worker on two copies
of one database, against the same provider, and compare what each copy holds afterwards.

The provider is the **parity provider** of [m3u-api-tester](https://github.com/m3ue/m3u-api-tester)
(username `parity`, the password naming the scenario): a large, deterministic Xtream catalogue
(3,000 live channels, 2,400 movies, 480 series) and an `m3u_plus` playlist, with a `changed`
scenario (renames, removals, moves, additions, newer `last_modified`), a `faulty` one
(HTTP 500s and a rate-limited title), an `empty` one (no live or VOD streams, as a provider
blip answers) and a `reshuffled` one (categories reordered, streams and series moved, listed
twice or under an emptied category, movies reusing live ids). Its live stream URLs answer
channel checks by index. See its README.

## Requirements

- A checkout of `m3u-api-tester` with its virtualenv (`python -m venv .venv && .venv/bin/pip
  install -r requirements.txt`), next to this repository or at `API_TESTER`.
- The worker built in release mode: `cargo build --release` in `rust-worker/`. For a quicker edit-and-rerun loop, build with `cargo build --profile fastdev` (the release profile without LTO, so incremental rebuilds take seconds) and run with `WORKER=rust-worker/target/fastdev/m3ue-worker`.
- PostgreSQL client tools (`createdb`, `dropdb`) on the `PATH` or in `PG_BIN`. The connection
  comes from the editor's `.env`; the suites create and drop `m3ue_parity_*` databases there.
- `php` on the `PATH` (or `PHP`), and `python3` and `curl`.

## Running

```bash
rust-worker/parity/parity.sh                    # every suite
rust-worker/parity/parity.sh xtream m3u         # some of them
PG_BIN=/Library/PostgreSQL/18/bin rust-worker/parity/parity.sh complete
```

Each comparison prints `identical (<n> rows)`, or the first differing lines. The script exits
non-zero when any comparison differs, and keeps every snapshot in the directory it prints last.

| Suite | What it runs | Scenarios |
|-------|--------------|-----------|
| `xtream` | `ProcessM3uImport` for the Xtream playlist up to its completion: categories, groups, live/VOD channels, series listings | `base`, `base` again, `changed` |
| `m3u` | `ProcessM3uImport` for the M3U playlist: parsing, collision source ids, groups, channels | `base`, `changed`, `base` |
| `complete` | `ProcessM3uImportComplete` after a `changed` sync: removals, invalidation, the sync status and its log | completed, canceled (group threshold 1), partial (a live-only import), empty (the `empty` provider: live and VOD kept) |
| `vod-metadata` | `ProcessVodChannels`' `get_vod_info` for 300 due movies, and for named channels (the fetch actions) | `base`, `faulty` (500s, the rate limit cancelling the batch); 40 named movies (due and fetched ones) and a live channel; the same channels with Overwrite Existing Metadata, every one fetched again (run live in every mode: `Channel::fetchMetadata(refresh: true)` is still there) |
| `series-metadata` | `ProcessM3uImportSeriesEpisodes`' `get_series_info` (seasons, episodes, removals), cumulative | `base`; `changed`; `changed` with overwrite outside the pipeline; `faulty` outside the pipeline (failures skipped) and in it (the first failure aborts); named series (fetched, due and disabled ones) without and with overwrite |
| `find-replace` | The Find & Replace jobs and their resets (channels, VOD metadata JSON, series, groups, categories, EPG channels), cumulative: playlist and all-playlist filters, selections and collections, blanked values, an invalid regex | 26 cases after one Xtream import, with seeded VOD metadata, series plots, EPG channels, failover clones and trashed groups |
| `scrubber` | A Channel Scrubber run (`ProcessChannelScrubber`, its chunks and completion) against the provider's live streams, which answer by index: playing, 404, 500, redirected, a redirect loop, too slow for a 1-second timeout | HTTP checks in parallel (one chunk at a time), HTTP under the provider throttle (chunks in parallel), ffprobe, HTTP with live channels left disabled, failovers unprotected and an over-long title, an empty parallel scan |
| `epg-mapping` | An EPG map run (`MapPlaylistChannelsToEpg`: exact channel id, name and callsign lookups, the similarity search, the channel updates and completion), then the review candidates for the channels it left (`BuildEpgMapCandidatesJob`, alternatives JSON as stored), over 1,200 channels named like a provider's, against seeded EPG sources with typos, number decoys, callsigns, alternate names and noise | default settings; tuned (quality indicators removed, name matches first, EPG icons, prefix cleanup, looser thresholds); a merged EPG with a preferred region, regex cleanup, trigram matching and override |
| `xtream-account` | Provider account calls outside an import: `UpdateXtreamStats` (the playlist's status), `RefreshPlaylistProfiles` (three profiles: other scenarios' accounts, user-set streams, rejected credentials) and `SyncXtreamSeries` (selected series, with removed, unknown and invalid ids; a whole category), with the episodes each queues, and `CheckXtreamDnsHealth` (the provider, a refused port and a 404 path; the cached checks without timings or connection error text) | `stats`, `profiles`, `series-selected`, `series-all`, `series-rate-limited` (the `limited` account answers 429 for one series: the batch stops there), `dns` |
| `unmerge` | `UnmergeChannels` and `UnmergeEpisodes` over seeded failover links (failovers the merge disabled, a failover clone, another user's links) | channels by playlist, group and user; episodes by playlist and user |
| `duplicate` | `DuplicatePlaylist`: every row copied for the new playlist, ids included (merged groups and categories, a trashed group, failover clones, failover links, a group stream profile inherited by its channels, seasons and episodes, bouquets) | one copy of the imported Xtream playlist |
| `custom-playlist` | The custom playlist add/detach jobs and processing rules (`AddItemsToCustomPlaylist`, `AddGroupsToCustomPlaylist`, `DetachItemsFromCustomPlaylist`) one after another on one custom playlist: pivots, tags and taggables | a new shared tag; items' own groups; whole series categories; untagged series; `RunCustomPlaylistProcessing` (a tag's channels sorted by title, live channels by number, renumbered); `DuplicateCustomPlaylist` (links and tags copied to the copy's tags); channels and series detached |
| `copy-attributes` | `CopyAttributesToPlaylist` from the imported playlist onto a changed duplicate of it (dropped channels, renamed groups, its own values and provider ids), with a custom playlist curating source channels | selected attributes by stream id with overwrite; every attribute by name and channel number, creating the missing channels; a provider migration (the planner's pairs, EPG kept, target-only channels disabled, the custom playlist repointed) |
| `network-schedule` | `RegenerateNetworkSchedule` (`NetworkScheduleService::generateSchedule()`) with the clock frozen at each case's time, over networks of the imported VOD channels and new episodes (durations, titles, descriptions and images in every form the service reads) | sequential with sort ties and pins (one colliding), continued while a programme airs, continued between programmes, reset; a weighted shuffle with chains and a missing item, continued a day on, reset; no loop, continued; pins only |
| `dvr-retention` | `DvrRetentionCleanup` (`DvrRetentionService::runAll()`) with the clock frozen, each side deleting from its own copy of the recordings' files (compared with the rows) | keep-last per series key (two limits, an unlimited veto, a keyed-out rule), ghost rows, age, the disk quota with a shared file, a file a disabled setting uses and one that can't be deleted, files newly missing, missing within and past the grace period; eight days on, after a missing file returned |
| `media-server` | `SyncMediaServer` for Emby and Jellyfin against the api-tester's parity media server (its API key `parity-{scenario}` picks the server's state), with the clock and batch number fixed per case, the PHP finish run on the worker's result | an Emby integration's selected movie and TV libraries (460 movies, paged): the base server; the changed server after TMDB enrichment, a disabled channel, a trashed genre group and a merged group named like a genre; a flaky server whose failing series keep their stale rows. A Jellyfin integration over the whole server (mixed library included) with primary genres, then changed |
| `rules` | A playlist's saved rules on the imported Xtream playlist, cumulative: `RunPlaylistFindReplaceRules` (every target, a literal "0" Find, a blanked value, a disabled rule, an empty Find), `RunPlaylistSortAlpha` (live groups by title and name, VOD groups by release date, rating and title, series categories by rating, release date and recent activity; all groups and selections; release dates and ratings in every stored form) and `RunPlaylistChannelEnableDisableRules` (in order, the last match winning, custom titles, names, VOD, a disabled rule, an invalid regex; custom channels untouched) | `find-replace`, `sort-alpha`, `enable-rules` |
| `probes` | `ProbeChannelStreams` (live) and `ProbeStreams` (VOD channels, series episodes) against the parity ffprobe, cumulative: probe-enabled and selected channels (the opt-out bypassed), incremental runs with a retry window over old and recent failures, a re-probe where measured titles start failing (the last good stats kept), a failure threshold tripping early, series sampled one regular episode per series (specials never the sample), then per season, new episodes inheriting a season's measurement, then every episode | `live-playlist`, `live-selected`, `live-unprobed`, `vod-incremental`, `vod-reprobe`, `vod-breaker`, `series-per-series`, `series-per-season`, `series-new-episodes`, `series-all` |
| `custom-sync` | A playlist's Custom Playlist Sync rules (`AutoSyncGroupsToCustomPlaylist`), cumulative on two custom playlists, with channels attached by hand (a groupless custom channel among them) and a second source playlist sharing a group tag: a sibling rule, a "New Groups Only" rule, the main rule add-only then full sync after channels moved to an unselected group (#1695) and were deleted, a soft-deleted group (pruned from the rules), a group renamed "0", a VOD rule creating its tag, a series rule before and after series were deleted and moved, a filtered rule (picked channels and name patterns, one invalid) before and after its filter narrows | `sibling`, `new-groups-only`, `main-add-only`, `main-full`, `main-soft-deleted`, `main-zero-name`, `vod-create`, `series-original`, `series-removed`, `filtered`, `filtered-narrowed` |
| `merges` | `MergeChannels` and `MergeEpisodes` over three seeded playlists (shared stream ids, duplicate URLs, catch-up, resolutions and codecs, scrubber results, disabled channels and a disabled group, channels without a stream id, regex candidates, VOD by stream id and TMDB id; series by TMDB and TVDB id, episodes paired by TMDB id or season and number, a wrong series TMDB id, an AIOStreams series, a disabled backup series), cumulative | live: defaults, again, deactivating failovers with catch-up preferred, weighted (resolution, codec, keywords, disabled groups), scrubber-aware, name and alias fallback, regex on new channels then all, one group, another playlist as primary; VOD by stream id and by TMDB id; series: defaults, again, deactivating failovers, another playlist as primary |
| `strm` | `SyncVodStrmFiles` and `SyncSeriesStrmFiles`, cumulative on one database and one directory per side (`PARITY_STRM_DIR/<database>`): the mappings and every file written (contents hashed), over stream file settings (filename metadata, NFOs, a name filter, TRaSH naming, category/series/season folders, group and category overrides), a channel location override, the legacy General Settings, and original URLs from a matched media server library (the playlist preferring media server sources) | VOD: a playlist, again, after renames, disables and a group move, a selection, one re-enabled movie, nothing enabled; series: a playlist, again, after renamed episodes and disabled series and episodes, a selection, one disabled series, nothing enabled |
| `tmdb` | `FetchTmdbIds` against the api-tester's parity TMDB (`/tmdb/3`), cumulative: 160 movies and 40 series with TMDB ids already set, provider plots and covers, an earlier failed search, DVR fallback metadata, no year, numbered titles with name filter tags, "Uncategorized" groups and categories, new flags, and series whose episodes were fetched from the provider (episode enrichment) | a VOD playlist, a series playlist, the VOD playlist again (skips); named channels and series with overwrite and backfill; groups and categories under the `both` scope; every playlist of the user's under the `new` scope |
| `dynamic-groups` | `SyncDynamicGroups`' TMDB collection against the api-tester's parity TMDB list endpoints (trending, popular, now playing, upcoming, discover), the Rust side's ids written by `DynamicGroupIdsCollected`: the groups and their ranked members | every source for both types (paged lists, discover filters that stop paging early, sources that don't apply to a type), a disabled rule and an unknown source; then more pages, another window, a rule switched off and rules removed |
| `media-match` | `MatchMediaServerSources` (`MediaSourceMatchService::rebuildForPlaylist()`), cumulative: 80 movies and 8 series with episodes keyed by TMDB and IMDb ids (columns, info and movie_data JSON, upper-case IMDb ids) and series TMDB/TVDB/IMDb ids, against an Emby and a Jellyfin library holding some of the same ids (the first indexed wins), a disabled and an unsupported integration, another user's, a Plex one and one on the provider itself, with disabled items and episodes missing their numbers | a rebuild; the same rebuild unchanged; lost and gained ids, disabled and deleted library items and a disabled integration; the toggle off |
| `import-options` | The Xtream and M3U imports (`ProcessM3uImport` and its chunk jobs) under the playlist settings they read, case after case on one database, both playlists per case | enable defaults with mapping, merge and probe flags and auto sort; URL find & replace rules; enabled and renamed groups and categories; preprocessing with selected groups, prefixes and regex prefixes; import via category; live and VOD only with ignored M3U file types; the user's edits between syncs (moved and deleted channels, custom groups, channels and categories, a soft-deleted group, local series, edited titles and enabled flags, movie details kept by `preserve_vod_metadata`, group stream profiles new channels take); the `reshuffled` catalogue on top of them, then back to `base` |
| `media-library` | `SyncMediaServer` for Plex (the api-tester's parity Plex server, token `parity-{scenario}`), local media (the parity WebDAV tree written to disk at `PARITY_MEDIA_DIR`, by default `$TMPDIR/m3ue-parity-media`, a fixed path since local item ids are built from it) and WebDAV (the api-tester's parity WebDAV tree, password the scenario), with the clock and batch number fixed per case | Plex: selected sections (base, changed, flaky: a failing show's seasons and a season's episodes keep their rows), then every section with primary genres; local: a movie, TV, "both" and missing folder, base then changed; WebDAV: the same folders, base then changed; WebDAV with the torrent name parser (episode folders with an NFO title, season packs, a pack merged into a show it prefixes, a multi-season pack, a movie folder, a garbled title), base then changed |
| `epg-import` | `ProcessEpgImport`'s XMLTV channel import (the reader, its chunk jobs and `ProcessEpgImportComplete`), case after case on one EPG, finished on the Rust side as `EpgChannelsImported` / `EpgChannelsImportFailed` finish it: duplicate ids, the id "0", an empty id, whitespace, several display-names, a name past 500 characters, missing lang and icon, entities and non-ASCII text | a feed; the same feed; dropped, renamed, re-iconed and added channels; an HTML error page, a truncated file and an empty guide (each fails and keeps the channels); a cut off file for an EPG without channels; 50,010 channels (the limit) |
| `epg-cache` | `GenerateEpgCache`'s cache build (`EpgCacheService::cacheEpgData()`: channels.json and every programmes.sqlite row) and the DVR `epg_programmes` rows read back from it (`writeDvrProgrammes()`), against `epg:cache` and `epg:populate-dvr`, with the DVR window pinned to one day on both sides | the golden fixtures (`tests/Fixtures/epg-cache-parity` guide and batches, `epg-dvr-parity`); a generated guide with the XMLTV signals the PHP unit tests checked: episode-num systems and malformed values, safe and unsafe URLs, previously-shown, premiere, new, years, minute-precision and negative-offset times, artwork icons and images, credits, ratings, categories, duplicates, the id "0", unknown channels and bad times |
| `cached-content` | `DownloadCachedContentFile` against the api-tester's parity cache sources (`/parity/cache/{kind}/{name}`), each side downloading into its own directory (`PARITY_CACHE_DIR/<database>`): the rows (clocks and the transfer rate as set or not) and every file written (contents hashed). Both sides treat the provider's 127.0.0.1 as public to the private network guard; the PHP side runs the job's PHP transfer from git (`PARITY_PHP_REV`) | a movie and an episode, a body without a Content-Length, three redirects (absolute and relative), past the redirect limit, a redirect to a link-local address and to `file://`, an HLS manifest, an empty body, a 404, a 503 every time, a source that answers only the playlist's User-Agent, a URL override, a URL without an extension, a private source URL |
| `http` | The public routes the worker's `serve` answers, against the editor's own responses: the same requests (`lib/http_requests.tsv`) to the editor under PHP's built-in server (`lib/http_router.php`: the web code path, cache and session in memory) and to the worker, both on one copy of the imported database with the fixtures `lib/http.php` adds (channel variety on the Xtream playlist: custom titles and logos, EPG icons, catch-up and linked catch-up, numbers and sub-channels, VLC and Kodi options, a merged group, a custom channel playing its failover; enabled series with episodes over three keyset pages, some sorts tied or missing; small copies with each numbering, proxy, profile, raw URL and login setting; a custom playlist with pivot numbers and group tags; a merged playlist with per-source toggles; aliases of each kind with provider entries, filters, a block bouquet and a URL template; Playlist Auths; networks; cached EPGs (programme stores written under the pinned clock, one of them Schedules Direct), dummy EPG playlists, network channels with schedules, networks with programmes of every kind of content, an uncached EPG and an AED channel). Both servers run at one pinned instant (`PARITY_NOW`, before any file the run writes) on their own copy of the fixtures' local disk (kept as `golden/http-disk.tar.gz`). Each response is compared as its status, the headers a client acts on (content type, disposition, cache, CORS, location, `X-EPG-Cache`) and its body (gzipped bodies unzipped), once with default settings and once with `DISABLE_M3U_XTREAM_FORMAT`, `PROXY_URL_OVERRIDE` (logos excluded) and `TVGID_REGEX` set on both sides. A request marked `@editor` must be handed back to the editor (`X-Accel-Redirect: /@php`) | each fixture's M3U; logins (none, the owner's custom password, a Playlist Auth, expired, disabled, an array-valued username, an alias's own and expired login); `?proxy` true, false and empty; forwarded headers; HDHomeRun device.xml, discover.json, lineup.json (path and query logins) and lineup status; each fixture's EPG and `.gz` (generated, cached, a planted fresh file, a stale one; artwork roles and geometry, episode numbers, shifted and open-ended programmes, logo proxy, Schedules Direct images, dummy titles by fallback order, network schedules); network playlist guides (full and empty) and network guides by uuid or id, plain (the whole schedule) and `.gz` (from a day back), with credits, artwork fallbacks and localhost URLs; EPGs handed back (uncached EPG, AED; a missing, disabled or malformed network); unknown and disabled playlists |
| `post-process` | `RunPostProcess` for a synced playlist (its sync log's own duration and added and removed groups, categories and channels) and two EPGs, against the api-tester's webhook echo (`/parity/webhook/{kind}`, which answers with the request it got): the logs and notifications. Both sides build URLs on the editor's `APP_URL` and `APP_PORT`, and allow private webhook URLs (the provider is local) before a guarded pass. Emails aren't compared (no shared mail server) | GET with every variable over the URL's own query string; form, JSON (an object and a list) and empty POSTs; a body-less POST; headers differing in case; a long answer, a 204, 500s with and without a body; redirects (302 chain, 303 turning a POST into a GET, 307 keeping it); conditions met, unmet and unknown; an EPG's guide URL; a failed EPG skipped and sent; scripts with exports, stderr on success, silent and loud failures, long output, a missing file and a non-admin owner; a private URL and an unresolvable host while guarded |
| `sync-pipeline` | `SyncPipelineService::completePhase()` over seeded sync runs, as the worker's `sync:complete-phase` (the next phase's dispatch left out on both sides: PHP's jobs are faked, the worker only checks the playlist). PHP's side is a golden since the progression moved to the worker | an Import then VOD Metadata completion moving on; the last phase finishing the run, with and without a closing Sync Completed phase; a skipped phase counted as done; a duplicate completion, a phase outside the plan, completed and cancelled runs ignored; statuses stored as a JSON list; a playlist gone (the run fails) and gone at the finish |
| `phase-dispatch` | `SyncPipelineService::dispatchPhase()` for the phases the worker dispatches itself, against its `sync:dispatch-phase` (the queue faked): a summary of each job queued (the provider account and TMDB key hashed; the editor callbacks the worker queues run on its copy and print their pushes), as JSON lines with sorted keys and without null fields, then each playlist's and run's status and the notifications sent, the clock pinned | Find & Replace with enabled rules and with none enabled (the phase completes); Channel Enable Rules; the VOD and Series probes over customized settings (a negative retry window, a season scope, the provider throttle) and a playlist's defaults; Media Source Match; the VOD and Series STRM passes and their post-probe passes (no notification), over a fully set and a mostly null stream file setting, the legacy General Settings, and both internal and UUID login; Channel and Series Merge over a full auto-merge config (mixed failover shapes, a string preferred playlist, weighted options), edge cases (an unknown merge key, falsy options, a zero preferred playlist) and none (the phase completes); VOD Metadata with 250 due movies and none, and its finish over a fetch that succeeded (with release years), partly failed (a stopped chunk), wholly failed, and a failed run; Series Metadata with 150 due series and none, and its finish over a fetch that completed (with and without the toast), stopped on a series, hit a rate limit, and a failed run (its error over 255 characters); VOD and Series TMDB lookups large enough to batch, and empty ones (completed by the editor's `TmdbIdsFetched`); Live Probe with customized settings and recurring and one-off scrubbers, and with probing off (the phase completes, the recurring scrubber still runs) |

## Golden snapshots (after the PHP jobs are gone)

The PHP implementations of the ported jobs are removed, so PHP's side of each comparison comes
from golden copies instead. `PARITY_MODE=record` runs the suites as usual and keeps, in
`parity/golden/` (gitignored): PHP's snapshots, the databases PHP-only steps leave (the imported
playlist, each suite's setup, the staged completion) and their outputs. `PARITY_MODE=check` runs
only the Rust side against them, and migrates the restored databases first.

```bash
PARITY_MODE=check rust-worker/parity/parity.sh            # the usual run from now on
```

To record a suite's goldens again, check out the last commit that still had its PHP job (the
commit before the one that removed it) in a worktree, and record from there into this
repository's goldens:

```bash
git worktree add --detach ../m3ue-golden <commit>
cd ../m3ue-golden
cp -R ../m3u-editor/vendor vendor && composer dump-autoload   # its own autoloader: a symlinked
                                                             # vendor loads this checkout's app/
cp ../m3u-editor/.env .env && touch database/jobs.sqlite
cp -R ../m3u-editor/rust-worker/parity/{bin,parity.sh,lib} rust-worker/parity/   # today's harness
WORKER=../m3u-editor/rust-worker/target/release/m3ue-worker \
PARITY_GOLDEN=../m3u-editor/rust-worker/parity/golden PARITY_MODE=record \
    rust-worker/parity/parity.sh <suite>
```

Record only suites whose PHP job that commit still has. The harness puts `bin/ffprobe` first on
the `PATH` of both sides: a stand-in that answers from each URL's id (see the script), so probes
and ffprobe checks see the same media whether or not ffmpeg is installed.

## Settings

| Variable | Default | |
|----------|---------|-|
| `API_TESTER` | `../m3u-api-tester` next to this repository | the api-tester checkout |
| `PARITY_PORT` | `18780` | the port the provider is started on (and stopped after) |
| `PARITY_DB_PREFIX` | `m3ue_parity` | database names: `<prefix>_base`, `_imported`, `_php`, `_rust` |
| `PG_BIN` | (the `PATH`) | directory of the PostgreSQL client tools |
| `WORKER` | `rust-worker/target/release/m3ue-worker` | the worker binary |
| `PHP` | `php` | the PHP binary |
| `PARITY_OUT` | a new temporary directory | where snapshots and worker output go |
| `PARITY_MODE` | `compare` | `compare` (PHP and Rust), `record` (and keep PHP's side as goldens), `check` (Rust against the goldens) |
| `PARITY_NOTIFICATIONS` | unset | `record` (check mode): keep the notifications the PHP callbacks send on the Rust copy as goldens (`<label>-notifications.txt`), before those callbacks move to the worker. Later check runs compare the worker's against them |
| `PARITY_GOLDEN` | `rust-worker/parity/golden` | where goldens are kept |
| `PARITY_PHP_REV` | `HEAD` | for recording `cached-content`: a commit from before its PHP transfer was removed |
| `PARITY_HTTP_PHP_PORT`, `PARITY_HTTP_RUST_PORT` | `18781`, `18782` | the ports the `http` suite serves the editor and the worker on (both stopped after) |

## How a run works

1. Starts the provider, migrates `<prefix>_base` and seeds a user with an Xtream and an M3U
   playlist pointed at it ([lib/seed.php](lib/seed.php)). Suites that need content first
   import the Xtream playlist in PHP into `<prefix>_imported`.
2. For each scenario: points the playlists at it ([lib/scenario.php](lib/scenario.php)), runs
   the PHP job on `<prefix>_php` (the queue faked, each queued job run in order), writes the
   options the editor would send the worker ([lib/options.php](lib/options.php)), runs the
   worker's console command on `<prefix>_rust`, then the editor-side steps of its callback
   where the snapshot depends on them ([lib/deferred.php](lib/deferred.php),
   [lib/completed.php](lib/completed.php)).
3. Snapshots both copies ([lib/snapshot.php](lib/snapshot.php)) and compares them
   ([lib/diff.py](lib/diff.py)). Snapshots leave out what differs by the clock alone
   (`created_at`, `updated_at`, batch numbers, `deleted_at` beyond whether it is set).

The runners refuse any database whose name doesn't start with the parity prefix.

## Adding a suite

Add a `suite_<name>` function to `parity.sh` that copies a prepared database to
`<prefix>_php` and `<prefix>_rust`, runs both sides, and calls `compare <snapshot kind>
<playlist id> <label>`; add a snapshot kind to `lib/snapshot.php` when the job writes tables
the existing ones don't cover. When the provider needs a new case, add it to the parity
provider in `m3u-api-tester` (`app/parity.py`) rather than to a local mock, so the case stays
reproducible.
