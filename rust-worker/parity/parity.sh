#!/usr/bin/env bash
# Rust worker parity suites: run a job in PHP and in the Rust worker on two copies of one
# database, against the api-tester's parity provider, and compare the rows they leave.
#
# Usage: rust-worker/parity/parity.sh <suite>...   (suites: xtream m3u complete vod-metadata
#        series-metadata find-replace scrubber epg-mapping xtream-account unmerge duplicate custom-playlist copy-attributes network-schedule dvr-retention media-server rules probes custom-sync merges strm tmdb dynamic-groups media-match epg-import epg-cache import-options media-library cached-content http post-process sync-pipeline phase-dispatch sync-listener, or all). See README.md for the settings.
set -uo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
EDITOR=$(cd "$HERE/../.." && pwd)
LIB=$HERE/lib
API_TESTER=${API_TESTER:-$(cd "$EDITOR/.." && pwd)/m3u-api-tester}
PORT=${PARITY_PORT:-18780}
PROVIDER=http://127.0.0.1:$PORT
PREFIX=${PARITY_DB_PREFIX:-m3ue_parity}
WORKER=${WORKER:-$EDITOR/rust-worker/target/release/m3ue-worker}
PHP=${PHP:-php}
OUT=${PARITY_OUT:-$(mktemp -d)}
export PARITY_DB_PREFIX=$PREFIX
# compare: run PHP and Rust and diff them. record: compare, and keep PHP's side (snapshots and
# the databases PHP-only steps leave) in $GOLDEN. check: run only Rust, against $GOLDEN.
MODE=${PARITY_MODE:-compare}
GOLDEN=${PARITY_GOLDEN:-$HERE/golden}
case $MODE in compare|record|check) ;; *) echo "PARITY_MODE must be compare, record or check"; exit 1 ;; esac
[ "$MODE" = record ] && mkdir -p "$GOLDEN"

dotenv() { grep "^$1=" "$EDITOR/.env" | head -1 | cut -d= -f2- | tr -d '"'; }
export PGHOST=${PGHOST:-$(dotenv DB_HOST)} PGPORT=${PGPORT:-$(dotenv DB_PORT)}
export PGUSER=${PGUSER:-$(dotenv DB_USERNAME)} PGPASSWORD=${PGPASSWORD:-$(dotenv DB_PASSWORD)}
pg() { "${PG_BIN:+$PG_BIN/}$1" "${@:2}"; }

# The Redis database the runners and the worker use in place of the editor's (0 and 1), so a job
# pushed outside the fakes never reaches the real queues: check_parity_queue() reports and clears it
PARITY_REDIS_DB=${PARITY_REDIS_DB:-12}
export PARITY_REDIS_DB

# The parity ffprobe (bin/ffprobe) answers from each URL's id, on both sides
php_on() { PATH="$HERE/bin:$PATH" DB_DATABASE=$1 REDIS_DB="$PARITY_REDIS_DB" REDIS_CACHE_DB="$PARITY_REDIS_DB" "$PHP" "$LIB/$2" "${@:3}"; }

# A step that runs the editor's PHP implementation on the PHP copy: skipped in check mode
php_side() { [ "$MODE" = check ] || php_on "${PREFIX}_php" "$@"; }

# Keeps a database a PHP-only step produced (record), or restores it (check)
golden_db() {
    local action=$1 db=$2 name=$3
    if [ "$action" = save ]; then
        pg pg_dump -Fc -O -x -d "$db" -f "$GOLDEN/$name.dump"
    else
        [ -f "$GOLDEN/$name.dump" ] || { echo "no golden database $name in $GOLDEN (PARITY_MODE=record first)"; exit 1; }
        pg dropdb --if-exists "$db" 2>/dev/null; pg createdb "$db"
        pg pg_restore -O -x -d "$db" "$GOLDEN/$name.dump" || exit 1
        (cd "$EDITOR" && DB_DATABASE="$db" REDIS_DB="$PARITY_REDIS_DB" CACHE_STORE=array "$PHP" artisan migrate --force --no-interaction > /dev/null) || exit 1
    fi
}

# A suite's setup on the PHP copy (some run PHP jobs to build their fixtures), or its golden
# result. Prints the setup's output.
php_setup() {
    local name=$1; shift
    if [ "$MODE" = check ]; then
        golden_db restore "${PREFIX}_php" "setup-$name"
        cat "$GOLDEN/setup-$name.out"
    else
        php_on "${PREFIX}_php" "$@" > "$OUT/setup.out"
        local status=$?
        if [ "$MODE" = record ]; then
            golden_db save "${PREFIX}_php" "setup-$name"
            cp "$OUT/setup.out" "$GOLDEN/setup-$name.out"
        fi
        cat "$OUT/setup.out"
        return $status
    fi
}

# PHP's side of a comparison, or its golden copy
php_snapshot() {
    local label=$1; shift
    if [ "$MODE" = check ]; then
        gunzip -c "$GOLDEN/$label.txt.gz" > "$OUT/$label-php.txt" 2>/dev/null || { echo "no golden snapshot $label"; FAILED=1; return 1; }
    else
        "$@" > "$OUT/$label-php.txt"
        [ "$MODE" = record ] && gzip -9c "$OUT/$label-php.txt" > "$GOLDEN/$label.txt.gz"
    fi
    return 0
}

# The worker reads .env from its working directory, so it runs from an empty one with only
# the connection settings. worker_log keeps its whole output; worker prints the last line.
worker_log() {
    local db=$1 dir
    dir=$(mktemp -d)
    (cd "$dir" && env -i PATH="$HERE/bin:/usr/bin:/bin" HOME="$HOME" TZ="$APP_TZ" \
        DB_CONNECTION=pgsql DB_HOST="$PGHOST" DB_PORT="$PGPORT" DB_DATABASE="$db" DB_USERNAME="$PGUSER" DB_PASSWORD="$PGPASSWORD" \
        REDIS_SERVER_PORT="$(dotenv REDIS_SERVER_PORT)" REDIS_DB="$PARITY_REDIS_DB" REDIS_CACHE_DB="$PARITY_REDIS_DB" APP_KEY="$(dotenv APP_KEY)" \
        ${WORKER_ENV:-} "$WORKER" "${@:2}" 2>&1 | grep -v WARN)
}
worker() { worker_log "$@" | tail -1; }

copy_db() { pg dropdb --if-exists "$2" 2>/dev/null; pg createdb -T "$1" "$2"; }

compare() {
    local kind=$1 playlist=$2 label=${3:-$1}
    php_snapshot "$label" php_on "${PREFIX}_php" snapshot.php "$kind" "$playlist" || return
    php_on "${PREFIX}_rust" snapshot.php "$kind" "$playlist" > "$OUT/$label-rust.txt"
    python3 -I "$LIB/diff.py" "$OUT/$label-php.txt" "$OUT/$label-rust.txt" || FAILED=1
    compare_notifications "$label"
}

# The Filament notifications each side sent (PHP's faked ones are recorded by bootstrap.php). In
# check mode PHP's side is a golden: PARITY_NOTIFICATIONS=record keeps the Rust copy's (sent by
# the PHP callbacks still running there) before a callback is ported; a label without one is
# not compared.
# Notification bodies report how long a run took ("in 0.83 seconds", "in 1.2s."), which no two
# runs share
mask_durations() { sed -E 's/[0-9]+(\.[0-9]+)? seconds/N seconds/g; s/ in [0-9]+(\.[0-9]+)?s\./ in Ns./g; s/[0-9]+ (minute|second)\(s\)/N \1(s)/g'; }

compare_notifications() {
    local label=$1 golden="$GOLDEN/$1-notifications.txt"
    php_on "${PREFIX}_rust" snapshot.php notifications 0 > "$OUT/$label-notifications-raw.txt"
    mask_durations < "$OUT/$label-notifications-raw.txt" > "$OUT/$label-notifications-rust.txt"
    if [ "$MODE" = check ]; then
        if [ "${PARITY_NOTIFICATIONS:-}" = record ]; then
            cp "$OUT/$label-notifications-raw.txt" "$golden"
        elif [ -f "$golden" ]; then
            mask_durations < "$golden" > "$OUT/$label-notifications-golden.txt"
            python3 -I "$LIB/diff.py" "$OUT/$label-notifications-golden.txt" "$OUT/$label-notifications-rust.txt" || FAILED=1
        fi
        return
    fi
    php_on "${PREFIX}_php" snapshot.php notifications 0 > "$OUT/$label-notifications-raw.txt"
    [ "$MODE" = record ] && cp "$OUT/$label-notifications-raw.txt" "$golden"
    mask_durations < "$OUT/$label-notifications-raw.txt" > "$OUT/$label-notifications-php.txt"
    python3 -I "$LIB/diff.py" "$OUT/$label-notifications-php.txt" "$OUT/$label-notifications-rust.txt" || FAILED=1
}

start_provider() {
    [ -x "$API_TESTER/.venv/bin/uvicorn" ] || { echo "api-tester not found at $API_TESTER (set API_TESTER)"; exit 1; }
    (cd "$API_TESTER" && BASE_URL=$PROVIDER exec .venv/bin/uvicorn app.main:app --host 127.0.0.1 --port "$PORT" --log-level warning) &
    PROVIDER_PID=$!
    trap 'kill $PROVIDER_PID 2>/dev/null' EXIT
    for _ in $(seq 50); do curl -sf "$PROVIDER/health" > /dev/null && return; sleep 0.2; done
    echo "parity provider did not start"; exit 1
}

# <prefix>_base: migrated and seeded; <prefix>_imported: base after a full PHP import of the
# Xtream playlist (the starting point of the metadata suites)
make_base() {
    pg dropdb --if-exists "${PREFIX}_base" 2>/dev/null
    pg createdb "${PREFIX}_base"
    (cd "$EDITOR" && DB_DATABASE="${PREFIX}_base" REDIS_DB="$PARITY_REDIS_DB" CACHE_STORE=array "$PHP" artisan migrate --force --no-interaction > /dev/null) || exit 1
    local ids
    ids=$(php_on "${PREFIX}_base" seed.php "$PROVIDER") || exit 1
    XTREAM=$(python3 -c "import json,sys;print(json.loads(sys.argv[1])['xtream'])" "$ids")
    M3U=$(python3 -c "import json,sys;print(json.loads(sys.argv[1])['m3u'])" "$ids")
    APP_TZ=$(php_on "${PREFIX}_base" options.php timezone)
    IMPORTED=
}

# The imported playlist, from its golden database in every mode: the PHP import that recorded
# it is gone (import.php only runs on an editor checkout from before the cut)
imported_db() {
    if [ -z "$IMPORTED" ]; then
        golden_db restore "${PREFIX}_imported" imported
        IMPORTED=1
    fi
}

on_both() { for db in "${PREFIX}_php" "${PREFIX}_rust"; do php_on "$db" "$@"; done; }

suite_xtream() {
    echo "### xtream: live, VOD and series categories and streams (series listings included)"
    copy_db "${PREFIX}_base" "${PREFIX}_php"; copy_db "${PREFIX}_base" "${PREFIX}_rust"
    local scenario step=0
    for scenario in base base changed; do
        echo "== $scenario"
        on_both scenario.php "$scenario"
        php_side import.php "$XTREAM" --stop-before-complete | tail -1
        php_on "${PREFIX}_rust" start.php "$XTREAM"
        php_on "${PREFIX}_rust" options.php xtream "$XTREAM" "$OUT/xtream.json"
        worker_log "${PREFIX}_rust" playlist:import-xtream --series "$OUT/xtream.json" > "$OUT/xtream-out.txt"
        tail -1 "$OUT/xtream-out.txt" | cut -c1-200
        php_on "${PREFIX}_rust" deferred.php "$XTREAM" "$OUT/xtream-out.txt"
        step=$((step + 1)); compare import "$XTREAM" "xtream-$step-$scenario"
    done
}

suite_m3u() {
    echo "### m3u: an m3u_plus playlist (parsing, collision source ids, groups)"
    copy_db "${PREFIX}_base" "${PREFIX}_php"; copy_db "${PREFIX}_base" "${PREFIX}_rust"
    local scenario step=0
    for scenario in base changed base; do
        echo "== $scenario"
        on_both scenario.php "$scenario"
        php_side import.php "$M3U" --stop-before-series | tail -1
        php_on "${PREFIX}_rust" start.php "$M3U"
        php_on "${PREFIX}_rust" options.php m3u "$M3U" "$OUT/m3u.json"
        worker "${PREFIX}_rust" playlist:import-m3u "$OUT/m3u.json" | cut -c1-200
        step=$((step + 1)); compare import "$M3U" "m3u-$step-$scenario"
    done
}

# The completion after a changed sync: removals, the invalidation thresholds and the sync log
suite_complete() {
    echo "### complete: removals, invalidation and the sync log after a changed sync (and a live-only one, and an empty one)"
    imported_db
    local variant
    # partial: an import of live channels only. empty: a provider blip that lists no live or VOD
    # streams, whose import must keep the streams already there
    for variant in completed canceled partial empty; do
        echo "== $variant"
        local group_threshold=100000
        [ "$variant" = canceled ] && group_threshold=1
        export INVALIDATE_IMPORT=true INVALIDATE_IMPORT_THRESHOLD=100000 INVALIDATE_IMPORT_SERIES_THRESHOLD=100000
        export INVALIDATE_IMPORT_GROUP_THRESHOLD=$group_threshold
        if [ "$MODE" = check ]; then
            golden_db restore "${PREFIX}_rust" "complete-$variant-staged"
            cp "$GOLDEN/complete-$variant.ser" "$OUT/complete.ser"
        else
            copy_db "${PREFIX}_imported" "${PREFIX}_php"
            php_on "${PREFIX}_php" scenario.php "$([ "$variant" = empty ] && echo empty || echo changed)"
            [ "$variant" = partial ] && php_on "${PREFIX}_php" scenario.php changed \
                "update playlists set xtream_config = jsonb_set(xtream_config, '{import_options}', '[\"live\"]') where id = $XTREAM"
            php_on "${PREFIX}_php" import.php "$XTREAM" "--stop-before-complete=$OUT/complete.ser" | tail -1
            copy_db "${PREFIX}_php" "${PREFIX}_rust"
            if [ "$MODE" = record ]; then
                golden_db save "${PREFIX}_rust" "complete-$variant-staged"
                cp "$OUT/complete.ser" "$GOLDEN/complete-$variant.ser"
            fi
            php_on "${PREFIX}_php" complete.php "$OUT/complete.ser"
        fi
        php_on "${PREFIX}_rust" options.php complete "$OUT/complete.ser" "$OUT/complete.json"
        worker_log "${PREFIX}_rust" playlist:import-complete "$OUT/complete.json" > "$OUT/complete-out.txt"
        tail -1 "$OUT/complete-out.txt" | cut -c1-200
        php_on "${PREFIX}_rust" completed.php "$OUT/complete.ser" "$OUT/complete-out.txt"
        compare import "$XTREAM" "complete-$variant"
        compare sync-logs "$XTREAM" "complete-$variant-logs"
        unset INVALIDATE_IMPORT INVALIDATE_IMPORT_THRESHOLD INVALIDATE_IMPORT_SERIES_THRESHOLD INVALIDATE_IMPORT_GROUP_THRESHOLD
    done
}

suite_vod_metadata() {
    echo "### vod-metadata: get_vod_info for due movies (base, then failures and a rate limit)"
    # PHP's ProcessVodChannels is gone, so its side is the golden (but items-refresh), whatever the run's mode
    local MODE=check
    imported_db
    local scenario offset
    for scenario in base faulty; do
        echo "== $scenario"
        # A different window per scenario; the rate-limited title (stream 100037) is always due
        offset=0; [ "$scenario" = faulty ] && offset=300
        copy_db "${PREFIX}_imported" "${PREFIX}_php"; copy_db "${PREFIX}_imported" "${PREFIX}_rust"
        on_both scenario.php "$scenario" \
            "update channels set last_metadata_fetch = now() where playlist_id = $XTREAM and is_vod" \
            "update channels set enabled = true, last_metadata_fetch = null where id in (select id from channels where playlist_id = $XTREAM and is_vod and source_id is not null order by id offset $offset limit 300) or (playlist_id = $XTREAM and is_vod and source_id = '100037')" \
            "update channels set year = null where playlist_id = $XTREAM and is_vod and id % 2 = 0"
        php_side metadata.php vod "$XTREAM"
        worker "${PREFIX}_rust" playlist:metadata-plan vod "$XTREAM" "$OUT/vod.json"
        worker "${PREFIX}_rust" playlist:fetch-vod-metadata "$OUT/vod.json" > "$OUT/vod-out.txt"
        worker "${PREFIX}_rust" playlist:vod-metadata-fetched "$XTREAM" "$OUT/vod-out.txt"
        compare vod-metadata "$XTREAM" "vod-$scenario"
    done
    echo "== items (the fetch actions' named channels)"
    copy_db "${PREFIX}_imported" "${PREFIX}_php"; copy_db "${PREFIX}_imported" "${PREFIX}_rust"
    on_both scenario.php base \
        "update channels set last_metadata_fetch = now() where playlist_id = $XTREAM and is_vod" \
        "update channels set last_metadata_fetch = null where id in (select id from channels where playlist_id = $XTREAM and is_vod and source_id is not null order by id offset 700 limit 30)" \
        "update channels set year = null where playlist_id = $XTREAM and is_vod and id % 2 = 0"
    php_side metadata.php vod-items "$XTREAM"
    worker "${PREFIX}_rust" playlist:metadata-plan vod-items "$XTREAM" "$OUT/vod-items.json" "$(php_on "${PREFIX}_rust" metadata.php named-channels "$XTREAM" | tail -1)" 0
    worker "${PREFIX}_rust" playlist:fetch-vod-metadata "$OUT/vod-items.json" > "$OUT/vod-items-out.txt"
    worker "${PREFIX}_rust" playlist:vod-metadata-fetched "$XTREAM" "$OUT/vod-items-out.txt" "$OUT/vod-items.json.context"
    compare vod-metadata "$XTREAM" "vod-items"
    # Its PHP reference (Channel::fetchMetadata(refresh: true)) is still there: run live in every mode
    echo "== items-refresh (Overwrite Existing Metadata: every named channel fetched again)"
    copy_db "${PREFIX}_imported" "${PREFIX}_php"; copy_db "${PREFIX}_imported" "${PREFIX}_rust"
    on_both scenario.php changed \
        "update channels set last_metadata_fetch = now() - interval '1 day' where playlist_id = $XTREAM and is_vod" \
        "update channels set year = null where playlist_id = $XTREAM and is_vod and id % 2 = 0"
    php_on "${PREFIX}_php" metadata.php vod-items-refresh "$XTREAM"
    worker "${PREFIX}_rust" playlist:metadata-plan vod-items "$XTREAM" "$OUT/vod-items.json" "$(php_on "${PREFIX}_rust" metadata.php named-channels "$XTREAM" | tail -1)" 1
    worker "${PREFIX}_rust" playlist:fetch-vod-metadata "$OUT/vod-items.json" > "$OUT/vod-items-out.txt"
    worker "${PREFIX}_rust" playlist:vod-metadata-fetched "$XTREAM" "$OUT/vod-items-out.txt" "$OUT/vod-items.json.context"
    php_on "${PREFIX}_php" snapshot.php vod-metadata "$XTREAM" > "$OUT/vod-items-refresh-php.txt"
    php_on "${PREFIX}_rust" snapshot.php vod-metadata "$XTREAM" > "$OUT/vod-items-refresh-rust.txt"
    python3 -I "$LIB/diff.py" "$OUT/vod-items-refresh-php.txt" "$OUT/vod-items-refresh-rust.txt" || FAILED=1
}

suite_series_metadata() {
    echo "### series-metadata: get_series_info (cumulative: base, changed, failures with and without the pipeline's abort)"
    # PHP's ProcessM3uImportSeriesEpisodes is gone, so its side is always the golden, whatever the run's mode
    local MODE=check
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"; copy_db "${PREFIX}_imported" "${PREFIX}_rust"
    local step scenario overwrite pipeline count
    for step in "base 0 1 120" "changed 0 1 60" "changed 1 0 0" "faulty 0 0 150" "faulty 0 1 480"; do
        read -r scenario overwrite pipeline count <<< "$step"
        echo "== $scenario overwrite=$overwrite pipeline=$pipeline"
        on_both scenario.php "$scenario" \
            "update series set enabled = true, last_metadata_fetch = null where id in (select id from series where playlist_id = $XTREAM and source_series_id is not null order by id limit $count)"
        php_side metadata.php series "$XTREAM" "$overwrite" "$pipeline"
        worker "${PREFIX}_rust" playlist:metadata-plan series "$XTREAM" "$OUT/series.json" - "$overwrite" "$pipeline"
        worker "${PREFIX}_rust" playlist:fetch-series-metadata "$OUT/series.json" | cut -c1-200
        compare series-metadata "$XTREAM" "series-$scenario-$overwrite-$pipeline"
    done
    # The fetch actions' named series (fetched, due and disabled ones), then all of them again
    on_both scenario.php base \
        "update series set enabled = false where id in (select id from series where playlist_id = $XTREAM order by id offset 140 limit 5)" \
        "update series set enabled = false where id in (select id from series where playlist_id = $XTREAM order by id offset 155 limit 5)"
    for overwrite in 0 1; do
        echo "== items overwrite=$overwrite"
        php_side metadata.php series-items "$XTREAM" "$overwrite"
        worker "${PREFIX}_rust" playlist:metadata-plan series-items "$XTREAM" "$OUT/series-items.json" "$(php_on "${PREFIX}_rust" metadata.php named-series "$XTREAM" | tail -1)" "$overwrite"
        worker "${PREFIX}_rust" playlist:fetch-series-metadata "$OUT/series-items.json" | cut -c1-200
        compare series-metadata "$XTREAM" "series-items-$overwrite"
    done
}

# The Find & Replace jobs and their resets, one after another on the same rows (each case reads
# what the cases before it wrote)
suite_find_replace() {
    echo "### find-replace: Find & Replace jobs and resets (channels, VOD metadata, series, groups, categories, EPG channels)"
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup find-replace find_replace.php setup "$XTREAM"
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case
    for case in $(php_on "${PREFIX}_php" find_replace.php cases); do
        echo "== $case"
        php_side find_replace.php php "$XTREAM" "$case"
        php_on "${PREFIX}_rust" find_replace.php options "$XTREAM" "$case" "$OUT/find-replace.json"
        worker "${PREFIX}_rust" find-replace "$OUT/find-replace.json" | cut -c1-200
        compare find-replace "$XTREAM" "find-replace-$case"
    done
}

# A Channel Scrubber run against the provider's live streams (playing, 404, 500, redirected,
# redirect loop, too slow for the 1-second timeout)
suite_scrubber() {
    echo "### scrubber: Channel Scrubber runs (HTTP parallel and throttled, ffprobe)"
    # PHP's scrubber jobs are gone, so its side is always the golden, whatever the run's mode
    local MODE=check
    imported_db
    local variant scrubber
    for variant in http http-throttled ffprobe http-loose empty; do
        echo "== $variant"
        copy_db "${PREFIX}_imported" "${PREFIX}_php"
        scrubber=$(php_setup "scrubber-$variant" scrubber.php setup "$XTREAM" "$variant" | tail -1)
        copy_db "${PREFIX}_php" "${PREFIX}_rust"
        worker "${PREFIX}_rust" channel-scrubber:run "$scrubber" | cut -c1-200
        compare scrubber "$XTREAM" "scrubber-$variant"
    done
}

# An EPG map run: exact channel id, name and callsign lookups, then the similarity search
suite_epg_mapping() {
    echo "### epg-mapping: EPG map runs (exact lookups, callsigns, similarity search, merged EPGs, trigram, hand-picked and custom channels, groups) and review candidates"
    # PHP's side is a golden since the map run and candidate build moved to the worker
    local MODE=check
    imported_db
    local variant
    for variant in default tuned merged selected groups; do
        echo "== $variant"
        copy_db "${PREFIX}_imported" "${PREFIX}_php"
        php_setup "epg-mapping-$variant" epg_mapping.php setup "$XTREAM"
        copy_db "${PREFIX}_php" "${PREFIX}_rust"
        php_side epg_mapping.php php "$XTREAM" "$variant" | grep -v "\] local\.INFO"
        php_on "${PREFIX}_rust" epg_mapping.php options "$XTREAM" "$variant" "$OUT/epg-mapping.json" | grep -v "\] local\.INFO"
        worker_log "${PREFIX}_rust" epg:map-channels "$OUT/epg-mapping.json" > "$OUT/epg-mapping-out.txt"
        compare epg-mapping "$XTREAM" "epg-mapping-$variant"
        # The review candidates for the channels the run left unmapped
        php_on "${PREFIX}_rust" epg_mapping.php candidates-options "$OUT/epg-candidates.json" | grep -v "\] local\.INFO"
        worker_log "${PREFIX}_rust" epg:build-map-candidates "$OUT/epg-candidates.json" > "$OUT/epg-candidates-out.txt"
        compare epg-candidates "$XTREAM" "epg-candidates-$variant"
        # The panel's run of the same map, started by the editor's job and by the worker's
        # StartEpgMap on copies of what the run left: the mapping each queues and the map row
        copy_db "${PREFIX}_rust" "${PREFIX}_start_php"
        copy_db "${PREFIX}_rust" "${PREFIX}_start_rust"
        php_on "${PREFIX}_start_php" epg_mapping.php start-options "$OUT/epg-start-php.json" "$OUT/epg-start.json" | grep -v "\] local\.INFO"
        worker_log "${PREFIX}_start_rust" epg:start-map "$OUT/epg-start.json" | grep '^{' > "$OUT/epg-start-rust.json"
        for side in php rust; do
            python3 -I "$LIB/epg_start.py" "$OUT/epg-start-$side.json" > "$OUT/epg-start-$side.txt"
            php_on "${PREFIX}_start_$side" snapshot.php epg-start-map "$XTREAM" >> "$OUT/epg-start-$side.txt"
        done
        python3 -I "$LIB/diff.py" "$OUT/epg-start-php.txt" "$OUT/epg-start-rust.txt" || FAILED=1
    done
}

# Provider account calls outside an import: account status, profile refresh, series import
suite_xtream_account() {
    echo "### xtream-account: UpdateXtreamStats, RefreshPlaylistProfiles, SyncXtreamSeries"
    imported_db
    local case
    for case in stats profiles series-selected series-all series-rate-limited dns; do
        echo "== $case"
        copy_db "${PREFIX}_imported" "${PREFIX}_php"
        php_setup "xtream-account-$case" xtream_account.php setup "$XTREAM"
        copy_db "${PREFIX}_php" "${PREFIX}_rust"
        php_side xtream_account.php php "$XTREAM" "$case" | grep -v "\] local\." | tee "$OUT/account-php-out.txt" | grep -v "^dns "
        php_on "${PREFIX}_rust" xtream_account.php options "$XTREAM" "$case" "$OUT/account.json" | grep -v "\] local\."
        if [ "${case#series}" != "$case" ]; then
            worker_log "${PREFIX}_rust" xtream:sync-series "$OUT/account.json.options" > "$OUT/account-out.txt"
        else
            worker_log "${PREFIX}_rust" xtream:account-calls "$OUT/account.json" > "$OUT/account-out.txt"
        fi
        tail -1 "$OUT/account-out.txt" > "$OUT/account-result.txt"
        php_on "${PREFIX}_rust" xtream_account.php callback "$OUT/account.json" "$OUT/account-result.txt" | grep -v "\] local\." | tee "$OUT/account-rust-out.txt" | grep -v "^dns "
        if [ "$case" = dns ]; then
            # The checks are cached, not stored: compare what each side cached
            php_snapshot dns-checks grep "^dns " "$OUT/account-php-out.txt" || continue
            grep "^dns " "$OUT/account-rust-out.txt" > "$OUT/dns-checks-rust.txt"
            python3 -I "$LIB/diff.py" "$OUT/dns-checks-php.txt" "$OUT/dns-checks-rust.txt" || FAILED=1
        fi
        compare xtream-account "$XTREAM" "xtream-account-$case"
    done
}

# Failover links removed (and the merge's disabled failovers re-enabled) by playlist, group or user
suite_unmerge() {
    echo "### unmerge: UnmergeChannels and UnmergeEpisodes"
    imported_db
    local case
    for case in channels-playlist channels-group channels-all episodes-playlist episodes-all; do
        echo "== $case"
        copy_db "${PREFIX}_imported" "${PREFIX}_php"
        php_setup "unmerge-$case" unmerge.php setup "$XTREAM"
        copy_db "${PREFIX}_php" "${PREFIX}_rust"
        php_side unmerge.php php "$XTREAM" "$case" | grep -v "\] local\."
        php_on "${PREFIX}_rust" unmerge.php options "$XTREAM" "$case" "$OUT/unmerge.json" | grep -v "\] local\."
        worker "${PREFIX}_rust" unmerge "$OUT/unmerge.json" > "$OUT/unmerge-out.txt"
        compare unmerge "$XTREAM" "unmerge-$case"
    done
}

# Post processes run for a synced playlist and its sync log, and for EPGs: webhooks against the
# provider's echo endpoints (private URLs allowed, then guarded), local scripts and conditions.
# Both sides build URLs on the editor's APP_URL and APP_PORT.
suite_post_process() {
    echo "### post-process: RunPostProcess"
    local scripts="$HERE/scripts/post-process"
    copy_db "${PREFIX}_base" "${PREFIX}_php"
    php_setup post-process post_process.php setup "$XTREAM" "$PROVIDER" "$scripts"
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local cases allow
    for cases in open guarded; do
        allow=$([ "$cases" = open ] && echo true || echo false)
        php_side post_process.php php "$XTREAM" "$cases" | grep -v "\] local\."
        php_on "${PREFIX}_rust" post_process.php options "$XTREAM" "$cases" "$OUT/post-process.json" | grep -v "\] local\."
        WORKER_ENV="APP_URL=$(dotenv APP_URL) APP_PORT=$(dotenv APP_PORT) ALLOW_PRIVATE_WEBHOOK_URLS=$allow" \
            worker "${PREFIX}_rust" post-process:run "$OUT/post-process.json"
    done
    compare post-process "$XTREAM"
}

# SyncPipelineService::completePhase() over seeded sync runs: the phase each moves to, the runs
# it finishes and fails, and the completions it ignores
suite_sync_pipeline() {
    echo "### sync-pipeline: completePhase"
    copy_db "${PREFIX}_base" "${PREFIX}_php"
    php_setup sync-pipeline sync_pipeline.php setup "$XTREAM"
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    php_side sync_pipeline.php php "$XTREAM" | grep -v "\] local\."
    php_on "${PREFIX}_rust" sync_pipeline.php options "$XTREAM" "$OUT/sync-pipeline.json" | grep -v "\] local\."
    worker_log "${PREFIX}_rust" sync:complete-phase "$OUT/sync-pipeline.json" > "$OUT/sync-pipeline-out.txt"
    compare sync-runs "$XTREAM" sync-pipeline
}

# SyncPipelineService::dispatchPhase() for the phases the worker dispatches itself: the jobs
# each side queues, as JSON lines (keys sorted, null fields dropped: PHP leaves them out)
suite_phase_dispatch() {
    echo "### phase-dispatch: dispatchPhase"
    # The rate-limit failure names the time the cooldown ends
    local PARITY_NOW=2026-12-01T14:23:45Z
    # Genre reclassify reads TMDB's genre lists from the api-tester
    local PARITY_PROVIDER=$PROVIDER
    export PARITY_NOW PARITY_PROVIDER
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup phase-dispatch phase_dispatch.php setup "$XTREAM"
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    php_snapshot phase-dispatch php_on "${PREFIX}_php" phase_dispatch.php php "$XTREAM" || return
    php_on "${PREFIX}_rust" phase_dispatch.php options "$XTREAM" "$OUT/phase-dispatch.json" | grep -v "\] local\."
    # The STRM passes build proxy URLs from APP_URL
    WORKER_ENV="APP_URL=$(dotenv APP_URL) APP_PORT=$(dotenv APP_PORT) PARITY_NOW=$PARITY_NOW TMDB_BASE_URL=$PROVIDER/tmdb/3" \
        worker_log "${PREFIX}_rust" sync:dispatch-phase "$OUT/phase-dispatch.json" > "$OUT/phase-dispatch-rust-worker.txt"
    # The editor callbacks the worker queued, run on its copy as the editor's queue would
    php_on "${PREFIX}_rust" phase_dispatch.php callbacks "$XTREAM" "$OUT/phase-dispatch-rust-worker.txt" > "$OUT/phase-dispatch-rust-raw.txt"
    local side
    for side in php rust; do
        python3 -I -c '
import json, sys
def clean(value):
    if isinstance(value, dict):
        return {key: clean(item) for key, item in value.items() if item is not None}
    return [clean(item) for item in value] if isinstance(value, list) else value
for line in open(sys.argv[1]):
    if line.startswith("{"):
        print(json.dumps(clean(json.loads(line)), sort_keys=True))
' "$OUT/phase-dispatch-$([ $side = php ] && echo php || echo rust-raw).txt" > "$OUT/phase-dispatch-$side-canonical.txt"
    done
    python3 -I "$LIB/diff.py" "$OUT/phase-dispatch-php-canonical.txt" "$OUT/phase-dispatch-rust-canonical.txt" || FAILED=1
    # What the phases left on the playlists, and the notifications they sent
    php_snapshot phase-dispatch-status php_on "${PREFIX}_php" phase_dispatch.php status "$XTREAM" || return
    php_on "${PREFIX}_rust" phase_dispatch.php status "$XTREAM" > "$OUT/phase-dispatch-status-rust.txt"
    python3 -I "$LIB/diff.py" "$OUT/phase-dispatch-status-php.txt" "$OUT/phase-dispatch-status-rust.txt" || FAILED=1
    compare_notifications phase-dispatch
}

# SyncListener for finished playlist, custom playlist and EPG syncs: the jobs, chains, editor
# requests and plugin hooks each side fires, as JSON lines (keys sorted, null fields dropped)
# sorted within each case
suite_sync_listener() {
    echo "### sync-listener: SyncListener"
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup sync-listener sync_listener.php setup "$XTREAM"
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    php_snapshot sync-listener php_on "${PREFIX}_php" sync_listener.php php "$XTREAM" || return
    php_on "${PREFIX}_rust" sync_listener.php cases "$XTREAM" "$OUT/sync-listener.json" | grep -v "\] local\."
    worker_log "${PREFIX}_rust" sync:completed "$OUT/sync-listener.json" > "$OUT/sync-listener-rust-raw.txt"
    local side
    for side in php rust; do
        python3 -I -c '
import json, sys
def clean(value):
    if isinstance(value, dict):
        return {key: clean(item) for key, item in value.items() if item is not None}
    return [clean(item) for item in value] if isinstance(value, list) else value
lines = []
def flush():
    print("\n".join(sorted(lines))) if lines else None
    lines.clear()
for line in open(sys.argv[1]):
    if not line.startswith("{"):
        continue
    row = json.loads(line)
    if "case" in row:
        flush()
        print(json.dumps(row))
    else:
        lines.append(json.dumps(clean(row), sort_keys=True))
flush()
' "$OUT/sync-listener-$([ $side = php ] && echo php || echo rust-raw).txt" > "$OUT/sync-listener-$side-canonical.txt"
    done
    python3 -I "$LIB/diff.py" "$OUT/sync-listener-php-canonical.txt" "$OUT/sync-listener-rust-canonical.txt" || FAILED=1
    # What the EPG cache rebuild left on the EPGs, and the tags the custom playlist rules resolved
    php_snapshot sync-listener-status php_on "${PREFIX}_php" sync_listener.php status "$XTREAM" || return
    php_on "${PREFIX}_rust" sync_listener.php status "$XTREAM" > "$OUT/sync-listener-status-rust.txt"
    python3 -I "$LIB/diff.py" "$OUT/sync-listener-status-php.txt" "$OUT/sync-listener-status-rust.txt" || FAILED=1
}

# A playlist duplicated with everything it carries
suite_duplicate() {
    echo "### duplicate: DuplicatePlaylist"
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup duplicate duplicate.php setup "$XTREAM"
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    php_side duplicate.php php "$XTREAM" | grep -v "\] local\."
    php_on "${PREFIX}_rust" duplicate.php options "$XTREAM" "$OUT/duplicate.json" | grep -v "\] local\."
    worker "${PREFIX}_rust" playlist:duplicate "$OUT/duplicate.json.options" | cut -c1-200
    compare duplicate "$XTREAM" duplicate
}

# Custom playlist add/detach jobs, one after another on the same custom playlist
suite_custom_playlist() {
    echo "### custom-playlist: the custom playlist add/detach jobs, processing rules and duplicate"
    # PHP's chunk jobs are gone (8b8e29d26), so its side is always the golden, whatever the run's mode
    local MODE=check
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup custom-playlist custom_playlist.php setup "$XTREAM"
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case
    for case in $(php_on "${PREFIX}_php" custom_playlist.php cases | tail -1); do
        echo "== $case"
        php_on "${PREFIX}_rust" custom_playlist.php options "$XTREAM" "$case" "$OUT/custom-playlist.json" | grep -v "\] local\."
        if [ "$case" = processing ]; then
            worker "${PREFIX}_rust" custom-playlist:processing "$OUT/custom-playlist.json" | cut -c1-200
        elif [ "$case" = duplicate ]; then
            worker "${PREFIX}_rust" custom-playlist:duplicate "$OUT/custom-playlist.json" | cut -c1-200
        else
            worker "${PREFIX}_rust" custom-playlist:edit "$OUT/custom-playlist.json" | cut -c1-200
        fi
        compare custom-playlist "$XTREAM" "custom-playlist-$case"
    done
}

# Attributes copied from the imported playlist onto a changed duplicate of it
suite_copy_attributes() {
    echo "### copy-attributes: CopyAttributesToPlaylist (attribute copy, creating missing channels, provider migrations)"
    imported_db
    local case run runs
    for case in overwrite create migration resolved repeat; do
        echo "== $case"
        copy_db "${PREFIX}_imported" "${PREFIX}_php"
        if [ "$MODE" != check ]; then
            php_on "${PREFIX}_php" copy_attributes.php duplicate-options "$XTREAM" "$OUT/copy-duplicate.json" | grep -v "\] local\."
            worker "${PREFIX}_php" playlist:duplicate "$OUT/copy-duplicate.json" > /dev/null
        fi
        php_setup "copy-attributes-$case" copy_attributes.php setup "$XTREAM" > /dev/null
        copy_db "${PREFIX}_php" "${PREFIX}_rust"
        php_side copy_attributes.php php "$XTREAM" "$case" | grep -v "\] local\."
        runs=1; [ "$case" = repeat ] && runs=2
        for run in $(seq "$runs"); do
            php_on "${PREFIX}_rust" copy_attributes.php options "$XTREAM" "$case" "$OUT/copy-attributes.json" | grep -v "\] local\."
            worker_log "${PREFIX}_rust" playlist:copy-attributes "$OUT/copy-attributes.json.options" > "$OUT/copy-attributes-out.txt"
            php_on "${PREFIX}_rust" copy_attributes.php callback "$OUT/copy-attributes.json" "$OUT/copy-attributes-out.txt" | grep -v "\] local\."
        done
        compare copy-attributes "$XTREAM" "copy-attributes-$case"
    done
}

# Network schedules generated case after case (fresh, continued, between programmes, reset;
# sequential, shuffled, without loop, pins only) with the clock frozen at each case's time
suite_network_schedule() {
    echo "### network-schedule: RegenerateNetworkSchedule (NetworkScheduleService::generateSchedule)"
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup network-schedule network_schedule.php setup "$XTREAM" | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case
    for case in $(php_on "${PREFIX}_php" network_schedule.php cases | tail -1); do
        echo "== $case"
        php_side network_schedule.php php "$case" | grep -v "\] local\."
        php_on "${PREFIX}_rust" network_schedule.php options "$case" "$OUT/network-schedule.json" | grep -v "\] local\."
        worker "${PREFIX}_rust" network:schedule "$OUT/network-schedule.json" | cut -c1-200
        compare network-schedule 0 "network-schedule-$case"
    done
}

# DVR retention over two settings' recordings, each side with its own copy of the files (in
# a new directory per run)
suite_dvr_retention() {
    echo "### dvr-retention: DvrRetentionCleanup (DvrRetentionService::runAll)"
    PARITY_DVR_DIR=$(mktemp -d "$OUT/dvr.XXXXXX")
    export PARITY_DVR_DIR
    local php_root=$PARITY_DVR_DIR/${PREFIX}_php rust_root=$PARITY_DVR_DIR/${PREFIX}_rust user case
    copy_db "${PREFIX}_base" "${PREFIX}_php"
    user=$(pg psql -d "${PREFIX}_php" -Atc "select id from users order by id limit 1")
    php_on "${PREFIX}_php" dvr_retention.php setup "$user" "$php_root" "$rust_root" | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    for case in unmounted partial first later; do
        echo "== $case"
        php_side dvr_retention.php php "$case" "$php_root" | grep -v "\] local\."
        php_on "${PREFIX}_rust" dvr_retention.php options "$case" "$rust_root" "$OUT/dvr-retention.json" | grep -v "\] local\."
        worker "${PREFIX}_rust" dvr:retention "$OUT/dvr-retention.json" | cut -c1-200
        compare dvr-retention 0 "dvr-retention-$case"
    done
}

# Emby and Jellyfin syncs against the parity media server, case after case on one database
suite_media_server() {
    echo "### media-server: SyncMediaServer (Emby/Jellyfin)"
    # The editor's SyncMediaServer is gone: the goldens are its runs
    local MODE=check
    copy_db "${PREFIX}_base" "${PREFIX}_php"
    php_setup media-server media_server.php setup "$PROVIDER" | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case
    for case in $(php_on "${PREFIX}_php" media_server.php cases | tail -1); do
        echo "== $case"
        php_on "${PREFIX}_rust" media_server.php options "$case" "$OUT/media-server.json" | grep -v "\] local\."
        # The proxy URLs build on the console root (APP_URL and APP_PORT)
        WORKER_ENV="APP_URL=$(dotenv APP_URL) APP_PORT=$(dotenv APP_PORT)" \
            worker_log "${PREFIX}_rust" media-server:run "$OUT/media-server.json" > "$OUT/media-server-out.txt"
        compare media-server 0 "media-server-$case"
    done
}

# A playlist's saved rules one kind after another: Find & Replace, Sort Alpha, Channel
# Enable/Disable
suite_rules() {
    echo "### rules: RunPlaylistFindReplaceRules, RunPlaylistSortAlpha, RunPlaylistChannelEnableDisableRules"
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup rules rules.php setup "$XTREAM" | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case user
    user=$(pg psql -d "${PREFIX}_rust" -Atc "select user_id from playlists where id = $XTREAM")
    for case in $(php_on "${PREFIX}_php" rules.php cases | tail -1); do
        echo "== $case"
        php_side rules.php php "$XTREAM" "$case" | grep -v "\] local\."
        php_on "${PREFIX}_rust" rules.php options "$XTREAM" "$case" "$OUT/rules.json" | grep -v "\] local\."
        case $case in
            find-replace) worker "${PREFIX}_rust" playlist:find-replace "$XTREAM" "$user" "$OUT/rules.json" | cut -c1-200 ;;
            sort-alpha) worker "${PREFIX}_rust" playlist:sort-alpha "$XTREAM" "$OUT/rules.json" | cut -c1-200 ;;
            enable-rules) worker "${PREFIX}_rust" playlist:enable-rules "$XTREAM" "$OUT/rules.json" | cut -c1-200 ;;
        esac
        compare import "$XTREAM" "rules-$case"
    done
}

# Stream probes, case after case on one database, against the parity ffprobe (bin/ffprobe)
suite_probes() {
    echo "### probes: ProbeChannelStreams and the VOD channel and series episode probes"
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup probes probes.php setup "$XTREAM" | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case command
    for case in $(php_on "${PREFIX}_php" probes.php cases | tail -1); do
        echo "== $case"
        php_side probes.php php "$XTREAM" "$case" | grep -v "\] local\."
        command=$(php_on "${PREFIX}_rust" probes.php options "$XTREAM" "$case" "$OUT/probes.json" | grep -v "\] local\." | tail -1)
        worker "${PREFIX}_rust" "$command" "$OUT/probes.json" | cut -c1-200
        compare probes "$XTREAM" "probes-$case"
    done
}

# Custom Playlist Sync rules, case after case on one database
suite_custom_sync() {
    echo "### custom-sync: AutoSyncGroupsToCustomPlaylist (add only, full sync, siblings, filters, series)"
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup custom-sync custom_sync.php setup "$XTREAM" "$M3U" | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case
    for case in $(php_on "${PREFIX}_php" custom_sync.php cases | tail -1); do
        echo "== $case"
        php_side custom_sync.php php "$XTREAM" "$case" | grep -v "\] local\."
        php_on "${PREFIX}_rust" custom_sync.php options "$XTREAM" "$case" "$OUT/custom-sync.json" | grep -v "\] local\."
        worker "${PREFIX}_rust" playlist:custom-sync "$OUT/custom-sync.json.options" | cut -c1-200
        # The rule's finish, as the worker runs it once its sync ran
        worker "${PREFIX}_rust" playlist:custom-sync-finish "$OUT/custom-sync.json" | cut -c1-200
        compare custom-sync "$XTREAM" "custom-sync-$case"
    done
}

# Channel and series merges over three seeded playlists, case after case on one database
suite_merges() {
    echo "### merges: MergeChannels (live, VOD) and MergeEpisodes"
    copy_db "${PREFIX}_base" "${PREFIX}_php"
    php_setup merges merges.php setup | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case command
    for case in $(php_on "${PREFIX}_php" merges.php cases | tail -1); do
        echo "== $case"
        php_side merges.php php "$case" | grep -v "\] local\."
        command=$(php_on "${PREFIX}_rust" merges.php options "$case" "$OUT/merges.json" | grep -v "\] local\." | tail -1)
        worker "${PREFIX}_rust" "$command" "$OUT/merges.json" | cut -c1-200
        compare merges 0 "merges-$case"
    done
}

# VOD and series STRM file syncs, case after case on one database and one directory per side
suite_strm() {
    echo "### strm: SyncVodStrmFiles and SyncSeriesStrmFiles (playlist, selection, single item)"
    PARITY_STRM_DIR=$(mktemp -d "$OUT/strm.XXXXXX")
    export PARITY_STRM_DIR
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup strm strm.php setup "$XTREAM" | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case command
    for case in $(php_on "${PREFIX}_php" strm.php cases | tail -1); do
        echo "== $case"
        php_side strm.php php "$XTREAM" "$case" | grep -v "\] local\."
        command=$(php_on "${PREFIX}_rust" strm.php options "$XTREAM" "$case" "$OUT/strm.json" | grep -v "\] local\." | tail -1)
        worker "${PREFIX}_rust" "$command" "$OUT/strm.json" | cut -c1-200
        compare strm "$XTREAM" "strm-$case"
    done
}

# FetchTmdbIds against the api-tester's parity TMDB, case after case on one database
suite_tmdb() {
    echo "### tmdb: FetchTmdbIds (playlists, named items, groups and categories, every playlist)"
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    [ "$MODE" = check ] || php_on "${PREFIX}_php" scenario.php base > /dev/null
    php_setup tmdb tmdb.php setup "$XTREAM" | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case
    for case in $(php_on "${PREFIX}_php" tmdb.php cases | tail -1); do
        echo "== $case"
        php_side tmdb.php php "$XTREAM" "$case" "$PROVIDER" | grep -v "\] local\."
        php_on "${PREFIX}_rust" tmdb.php options "$XTREAM" "$case" "$PROVIDER" "$OUT/tmdb.json" | grep -v "\] local\."
        worker "${PREFIX}_rust" playlist:lookup-tmdb-ids "$OUT/tmdb.json" | cut -c1-200
        compare tmdb "$XTREAM" "tmdb-$case"
    done
}

# SyncDynamicGroups' TMDB collection against the api-tester's parity TMDB, case after case
suite_dynamic_groups() {
    echo "### dynamic-groups: SyncDynamicGroups (every source for both types, then changed rules)"
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup dynamic-groups dynamic_groups.php setup "$XTREAM" | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case
    for case in $(php_on "${PREFIX}_php" dynamic_groups.php cases | tail -1); do
        echo "== $case"
        php_side dynamic_groups.php php "$XTREAM" "$case" "$PROVIDER" | grep -v "\] local\."
        php_on "${PREFIX}_rust" dynamic_groups.php options "$XTREAM" "$case" "$PROVIDER" "$OUT/dynamic-groups.json" | grep -v "\] local\."
        worker "${PREFIX}_rust" playlist:dynamic-group-ids "$OUT/dynamic-groups.json" > "$OUT/dynamic-groups-out.txt"
        worker "${PREFIX}_rust" playlist:sync-dynamic-groups "$XTREAM" "$OUT/dynamic-groups-out.txt"
        compare dynamic-groups "$XTREAM" "dynamic-groups-$case"
    done
}

# MatchMediaServerSources' rebuild, case after case on one database
suite_media_match() {
    echo "### media-match: MatchMediaServerSources (rebuild, unchanged, changed ids and libraries, toggle off)"
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup media-match media_match.php setup "$XTREAM" | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case
    for case in $(php_on "${PREFIX}_php" media_match.php cases | tail -1); do
        echo "== $case"
        on_both media_match.php prepare "$XTREAM" "$case"
        php_side media_match.php php "$XTREAM" | grep -v "\] local\."
        worker "${PREFIX}_rust" playlist:media-source-match "$XTREAM" | cut -c1-200
        compare media-match "$XTREAM" "media-match-$case"
    done
}

# The worker's XMLTV channel import, case after case on one EPG, against ProcessEpgImport's goldens
suite_epg_import() {
    echo "### epg-import: the worker's EPG channel import (feeds, failures that keep the guide, the channel limit)"
    # PHP's import is gone (7cec2e2b4), so its side is always the golden, whatever the run's mode
    local MODE=check
    copy_db "${PREFIX}_base" "${PREFIX}_php"
    php_setup epg-import epg_import.php setup | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case epg
    epg=$(pg psql -d "${PREFIX}_rust" -Atc "select id from epgs where name = 'Parity EPG'")
    for case in $(php_on "${PREFIX}_php" epg_import.php cases | tail -1); do
        echo "== $case"
        php_on "${PREFIX}_rust" epg_import.php write "$case" "$OUT/epg-$case.xml"
        on_both epg_import.php prepare "$case"
        worker_log "${PREFIX}_rust" epg:import "$epg" --file "$OUT/epg-$case.xml" > "$OUT/epg-import-out.txt" 2>&1
        php_on "${PREFIX}_rust" epg_import.php rust-finish "$OUT/epg-import-out.txt" "$OUT/epg-import-synced.json" | grep -v "\] local\."
        # The completed sync's listener (the EPG's cache rebuild), its queue and requests faked
        worker_log "${PREFIX}_rust" sync:completed "$OUT/epg-import-synced.json" > "$OUT/epg-import-synced.txt"
        compare epg-import 0 "epg-import-$case"
    done
}

# GenerateEpgCache's cache build and the DVR rows read back from it, case after case on one EPG
suite_epg_cache() {
    echo "### epg-cache: GenerateEpgCache's cache build and DVR programmes (golden fixtures, XMLTV signals around a pinned day)"
    PARITY_EPG_CACHE_DIR=$(mktemp -d "$OUT/epg-cache.XXXXXX")
    export PARITY_EPG_CACHE_DIR
    copy_db "${PREFIX}_base" "${PREFIX}_php"
    php_setup epg-cache epg_cache.php setup | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    local case epg php_root rust_root now
    epg=$(pg psql -d "${PREFIX}_rust" -Atc "select id from epgs where name = 'Parity Cache EPG'")
    now=$(php_on "${PREFIX}_rust" epg_cache.php now | tail -1)
    for case in $(php_on "${PREFIX}_php" epg_cache.php cases | tail -1); do
        echo "== $case"
        php_root=$PARITY_EPG_CACHE_DIR/${PREFIX}_php/$case rust_root=$PARITY_EPG_CACHE_DIR/${PREFIX}_rust/$case
        mkdir -p "$php_root" "$rust_root"
        php_on "${PREFIX}_rust" epg_cache.php write "$case" "$OUT/epg-cache-$case.xml"
        php_side epg_cache.php php "$OUT/epg-cache-$case.xml" "$php_root" | grep -v "\] local\."
        worker "${PREFIX}_rust" epg:cache "$OUT/epg-cache-$case.xml" "$rust_root" --timezone "$APP_TZ" | cut -c1-200
        worker "${PREFIX}_rust" epg:populate-dvr "$epg" "$rust_root/programmes.sqlite" --timezone "$APP_TZ" --now "$now" | cut -c1-200
        PARITY_EPG_CASE=$case compare epg-cache 0 "epg-cache-$case"
    done
}

# The Xtream and M3U imports under the playlist settings they read, case after case on one database
suite_import_options() {
    echo "### import-options: the Xtream and M3U imports under their playlist settings"
    copy_db "${PREFIX}_base" "${PREFIX}_php"; copy_db "${PREFIX}_base" "${PREFIX}_rust"
    local case scenario
    for case in $(php_on "${PREFIX}_php" import_options.php cases | tail -1); do
        scenario=$(php_on "${PREFIX}_php" import_options.php scenario "$case" | tail -1)
        echo "== $case ($scenario)"
        on_both scenario.php "$scenario"
        on_both import_options.php prepare "$case" > /dev/null
        php_side import.php "$XTREAM" --stop-before-complete | tail -1
        php_on "${PREFIX}_rust" start.php "$XTREAM"
        php_on "${PREFIX}_rust" options.php xtream "$XTREAM" "$OUT/xtream.json"
        worker_log "${PREFIX}_rust" playlist:import-xtream --series "$OUT/xtream.json" > "$OUT/xtream-out.txt"
        tail -1 "$OUT/xtream-out.txt" | cut -c1-200
        php_on "${PREFIX}_rust" deferred.php "$XTREAM" "$OUT/xtream-out.txt"
        compare import "$XTREAM" "import-options-$case-xtream"
        php_side import.php "$M3U" --stop-before-series | tail -1
        php_on "${PREFIX}_rust" start.php "$M3U"
        php_on "${PREFIX}_rust" options.php m3u "$M3U" "$OUT/m3u.json"
        worker "${PREFIX}_rust" playlist:import-m3u "$OUT/m3u.json" | cut -c1-200
        compare import "$M3U" "import-options-$case-m3u"
    done
}

# Plex, local media and WebDAV syncs, case after case on one database. The local library is
# written to a fixed path (its item ids are built from it), the same for the PHP and Rust runs.
suite_media_library() {
    echo "### media-library: SyncMediaServer (Plex, local media, WebDAV)"
    # The editor's SyncMediaServer is gone: the goldens are its runs
    local MODE=check
    local media=${PARITY_MEDIA_DIR:-${TMPDIR:-/tmp}/m3ue-parity-media} case
    copy_db "${PREFIX}_base" "${PREFIX}_php"
    php_setup media-library media_library.php setup "$PROVIDER" "$media" | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    for case in $(php_on "${PREFIX}_php" media_library.php cases | tail -1); do
        echo "== $case"
        php_on "${PREFIX}_rust" media_library.php tree "$case" "$PROVIDER" "$media"
        rm -f "$OUT/media-library.json"
        php_on "${PREFIX}_rust" media_library.php options "$case" "$OUT/media-library.json" | grep -v "\] local\."
        # The proxy URLs build on the console root (APP_URL and APP_PORT)
        WORKER_ENV="APP_URL=$(dotenv APP_URL) APP_PORT=$(dotenv APP_PORT)" \
            worker_log "${PREFIX}_rust" media-server:run "$OUT/media-library.json" > "$OUT/media-library-out.txt"
        compare media-server 0 "media-library-$case"
    done
}

# Cached content downloads from the parity provider, each side into its own cache directory
suite_cached_content() {
    echo "### cached-content: DownloadCachedContentFile (redirects, guard, HLS, empty, errors, User-Agent, URL override)"
    imported_db
    PARITY_CACHE_DIR=$(mktemp -d "$OUT/cache.XXXXXX")
    export PARITY_CACHE_DIR
    local id
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup cached-content cached_content.php setup "$XTREAM" "$PROVIDER" | grep -v "\] local\."
    copy_db "${PREFIX}_php" "${PREFIX}_rust"
    php_side cached_content.php php "$PARITY_CACHE_DIR/${PREFIX}_php" | grep -v "\] local\."
    # One row at a time: the playlist's download lock is held from the claim to the transfer's end
    for id in $(php_on "${PREFIX}_rust" cached_content.php rows | tail -1); do
        printf '{"cached_content_file_id": %s, "guard_exempt_ips": ["127.0.0.1"]}' "$id" > "$OUT/cache-$id.attempt"
        WORKER_ENV="CACHE_STORAGE_PATH=$PARITY_CACHE_DIR/${PREFIX}_rust" \
            worker_log "${PREFIX}_rust" cache:attempt "$OUT/cache-$id.attempt" > "$OUT/cache-$id.out"
        echo "  Rust row $id: $(tail -1 "$OUT/cache-$id.out")"
    done
    compare cached-content 0 cached-content
}

# The http suite's servers: the editor under PHP's built-in server, and the worker's `serve`
# (each takes the database, the port, then any NAME=value settings to start it with)
start_http_php() {
    # The parity ffprobe first, as the worker's PATH has it
    (cd "$EDITOR/public" && exec env PATH="$HERE/bin:$PATH" DB_DATABASE="$1" "${@:3}" "$PHP" -S "127.0.0.1:$2" "$LIB/http_router.php" > "$OUT/${HTTP_PHP_LOG:-http-php}.log" 2>&1) &
    HTTP_PIDS="${HTTP_PIDS:-} $!"
}
start_http_rust() {
    local dir
    dir=$(mktemp -d)
    (cd "$dir" && exec env -i PATH="$HERE/bin:/usr/bin:/bin" HOME="$HOME" TZ="$APP_TZ" \
        DB_HOST="$PGHOST" DB_PORT="$PGPORT" DB_DATABASE="$1" DB_USERNAME="$PGUSER" DB_PASSWORD="$PGPASSWORD" \
        REDIS_SERVER_PORT="$(dotenv REDIS_SERVER_PORT)" APP_KEY="$(dotenv APP_KEY)" \
        APP_URL="$(dotenv APP_URL)" APP_PORT="$(dotenv APP_PORT)" "${@:3}" \
        "$WORKER" serve --host 127.0.0.1 --port "$2" > "$OUT/http-rust.log" 2>&1) &
    HTTP_PIDS="${HTTP_PIDS:-} $!"
}
wait_http() {
    for _ in $(seq 100); do curl -s -o /dev/null "http://127.0.0.1:$1/" && return; sleep 0.2; done
    echo "server on port $1 did not start"; exit 1
}
# By address as well: the php on PATH can be a shim that runs the server as its child
stop_http() {
    [ -n "${HTTP_PIDS:-}" ] && kill $HTTP_PIDS 2>/dev/null
    pkill -f -- "-S 127.0.0.1:${PARITY_HTTP_PHP_PORT:-18781} " 2>/dev/null
    pkill -f -- "-S 127.0.0.1:${PARITY_HTTP_EDITOR_PORT:-18783} " 2>/dev/null
    HTTP_PIDS=
    return 0
}

# The public routes Rust serves: the same requests to PHP and to the worker, on one database,
# once with the default settings and once with the environment overrides the outputs read
# (raw provider URLs everywhere, a URL override without logos, another tvg-id pattern)
HTTP_OVERRIDES=(DISABLE_M3U_XTREAM_FORMAT=true PROXY_URL_OVERRIDE=https://override.test/m3u/
    PROXY_URL_OVERRIDE_INCLUDE_LOGOS=false "TVGID_REGEX=/[^a-z0-9]/")
suite_http() {
    echo "### http: the public routes the worker serves (responses compared with PHP's)"
    local php_port=${PARITY_HTTP_PHP_PORT:-18781} rust_port=${PARITY_HTTP_RUST_PORT:-18782} editor_port=${PARITY_HTTP_EDITOR_PORT:-18783} pass settings
    # Both servers (and the fixtures) run at one pinned instant, before any file the run writes,
    # so a guide cached on disk is fresh for its six hours unless the setup aged it. Each server
    # gets its own local disk, a copy of the fixtures' (the EPG caches and planted guides).
    export PARITY_NOW=2026-12-01T14:23:45Z PARITY_HTTP_DISK="$OUT/http-fixture-disk"
    local php_disk="$OUT/http-php-storage/app/private" rust_storage="$OUT/http-rust-storage"
    imported_db
    copy_db "${PREFIX}_imported" "${PREFIX}_php"
    php_setup http http.php setup "$PROVIDER" | grep -v "\\] local\\."
    grep -q "http fixtures ready" "$OUT/setup.out" 2>/dev/null || [ "$MODE" = check ] || { echo "http fixtures failed"; FAILED=1; return; }
    if [ "$MODE" = record ]; then
        tar -czf "$GOLDEN/http-disk.tar.gz" -C "$PARITY_HTTP_DISK" .
    elif [ "$MODE" = check ]; then
        mkdir -p "$PARITY_HTTP_DISK"
        tar -xzf "$GOLDEN/http-disk.tar.gz" -C "$PARITY_HTTP_DISK" || { echo "no golden http disk"; FAILED=1; return; }
    fi
    trap 'stop_http; kill $PROVIDER_PID 2>/dev/null' EXIT
    # Some actions write (on-demand metadata fetches), so each server starts from a pristine
    # copy of the fixtures' database
    copy_db "${PREFIX}_php" "${PREFIX}_http"
    mkdir -p "$OUT/http-php" "$OUT/http-rust"
    [ "$MODE" = check ] && { tar -xzf "$GOLDEN/http.tar.gz" -C "$OUT/http-php" || { echo "no golden http responses"; FAILED=1; return; }; }
    for pass in default overrides; do
        settings=()
        [ "$pass" = overrides ] && settings=("${HTTP_OVERRIDES[@]}")
        mkdir -p "$OUT/http-php/$pass" "$OUT/http-rust/$pass"
        if [ "$MODE" != check ]; then
            http_disk "$php_disk"
            copy_db "${PREFIX}_http" "${PREFIX}_php"
            # Redis the editor still reaches (its rate limiter, resolved before the router
            # moves the cache into memory) goes to the suite's own databases too
            http_redis_reset
            m3u_proxy_reset
            start_http_php "${PREFIX}_php" "$php_port" PARITY_LOCAL_DISK="$php_disk" PARITY_NOW="$PARITY_NOW" PARITY_TMDB_URL="$PROVIDER/tmdb" DVR_STORAGE_PATH="$php_disk/dvr-disk" REVERB_APP_SECRET=parity-secret \
                REDIS_DB="$HTTP_REDIS_DB" REDIS_CACHE_DB="$HTTP_REDIS_CACHE_DB" "${HTTP_STREMIO[@]}" ${settings[@]+"${settings[@]}"}
            wait_http "$php_port"
            PARITY_HTTP_DB="${PREFIX}_php" python3 -I "$LIB/http_fetch.py" "$php_port" "$LIB/http_requests.tsv" "$OUT/http-php/$pass"
            stop_http
        fi
        http_disk "$rust_storage/app/private"
        copy_db "${PREFIX}_http" "${PREFIX}_rust"
        # Its Redis writes (the cache, queued callbacks and broadcasts) go to databases of their
        # own, emptied first, so nothing reaches the editor's queues
        http_redis_reset
        m3u_proxy_reset
        start_http_rust "${PREFIX}_rust" "$rust_port" STORAGE_PATH="$rust_storage" EDITOR_BASE_PATH="$EDITOR" PARITY_NOW="$PARITY_NOW" TMDB_BASE_URL="$PROVIDER/tmdb/3" \
            DVR_STORAGE_PATH="$rust_storage/app/private/dvr-disk" REVERB_APP_SECRET=parity-secret \
            REDIS_DB="$HTTP_REDIS_DB" REDIS_CACHE_DB="$HTTP_REDIS_CACHE_DB" "${HTTP_STREMIO[@]}" ${settings[@]+"${settings[@]}"}
        wait_http "$rust_port"
        # The editor beside it, on its copy: runs the editor jobs the worker hands back after
        # each request, as the editor's queue would (the PHP side ran them in its request)
        HTTP_PHP_LOG=http-editor start_http_php "${PREFIX}_rust" "$editor_port" PARITY_EDITOR_JOBS=1 PARITY_LOCAL_DISK="$rust_storage/app/private" PARITY_NOW="$PARITY_NOW" PARITY_TMDB_URL="$PROVIDER/tmdb" DVR_STORAGE_PATH="$rust_storage/app/private/dvr-disk" REVERB_APP_SECRET=parity-secret \
            REDIS_DB="$HTTP_REDIS_DB" REDIS_CACHE_DB="$HTTP_REDIS_CACHE_DB" "${HTTP_STREMIO[@]}" ${settings[@]+"${settings[@]}"}
        wait_http "$editor_port"
        PARITY_EDITOR_JOBS_PORT="$editor_port" PARITY_REDIS_PORT="$(dotenv REDIS_SERVER_PORT)" PARITY_REDIS_DB="$HTTP_REDIS_DB" PARITY_REDIS_PREFIX="$(dotenv REDIS_PREFIX)" \
            PARITY_HTTP_DB="${PREFIX}_rust" python3 -I "$LIB/http_fetch.py" "$rust_port" "$LIB/http_requests.tsv" "$OUT/http-rust/$pass"
        stop_http
        echo "== $pass"
        python3 -I "$LIB/http_compare.py" "$OUT/http-php/$pass" "$OUT/http-rust/$pass" "$LIB/http_requests.tsv" || FAILED=1
    done
    http_redis_reset
    [ "$MODE" = record ] && tar -czf "$GOLDEN/http.tar.gz" -C "$OUT/http-php" .
}

# The public Stremio meta addons AIOStreams falls back to: the provider's (app/aiostreams.py),
# and its stand-in m3u-proxy (app/m3u_proxy.py) the stream routes create streams on
HTTP_STREMIO=(STREMIO_CINEMETA_URL="$PROVIDER/cinemeta" STREMIO_KITSU_URL="$PROVIDER/kitsu" STREMIO_TMDB_ADDON_URL=
    M3U_PROXY_HOST="$PROVIDER/m3u-proxy-api" M3U_PROXY_PORT= M3U_PROXY_TOKEN=parity-token
    M3U_PROXY_PUBLIC_URL=https://proxy.test M3U_PROXY_FAILOVER_RESOLVER_URL=)
export PARITY_PROVIDER_PORT=$PORT
# The app key the http suite's signed URLs (`@sign`) are signed with
export PARITY_APP_KEY="$(dotenv APP_KEY)"
# Forgets the stand-in m3u-proxy's streams and call log, before each server runs
m3u_proxy_reset() { curl -s -X POST -o /dev/null "$PROVIDER/m3u-proxy-api/_reset"; }
# The Redis databases the http suite's Rust server uses (the editor's are 0 and 1)
HTTP_REDIS_DB=${PARITY_HTTP_REDIS_DB:-13}
HTTP_REDIS_CACHE_DB=${PARITY_HTTP_REDIS_CACHE_DB:-14}
http_redis_reset() {
    local database
    for database in "$HTTP_REDIS_DB" "$HTTP_REDIS_CACHE_DB"; do
        redis-cli -p "$(dotenv REDIS_SERVER_PORT)" -n "$database" flushdb > /dev/null
    done
}

# The jobs a suite pushed onto the parity Redis database's queues (the editor's or the worker's)
# instead of a fake: each one listed by name, the suite failed, the database cleared
check_parity_queue() {
    local port leaked
    port=$(dotenv REDIS_SERVER_PORT)
    leaked=$(redis-cli -p "$port" -n "$PARITY_REDIS_DB" --scan --pattern '*queues:*' | python3 -I -c '
import json, subprocess, sys
port, database = sys.argv[1:3]
def redis(*args):
    return subprocess.run(["redis-cli", "-p", port, "-n", database, *args], capture_output=True, text=True).stdout.splitlines()
for key in sorted(line.strip() for line in sys.stdin):
    kind = redis("type", key)[0]
    # The worker keeps payloads in a hash beside its id lists; the editor keeps them in its lists
    if kind == "hash" and key.endswith(":payloads"):
        payloads = redis("hvals", key)
    elif kind == "list" and not key.endswith(":notify") and not key.endswith("}"):
        payloads = redis("lrange", key, "0", "-1")
    else:
        continue
    for payload in payloads:
        try:
            job = json.loads(payload)
        except ValueError:
            continue
        name = job.get("displayName") or job.get("job")
        if isinstance(name, str):
            print(f"  {key}: {name}")
' "$port" "$PARITY_REDIS_DB")
    if [ -n "$leaked" ]; then
        echo "  LEAKED: jobs pushed outside the fakes (onto Redis database $PARITY_REDIS_DB, not the real queues)"
        echo "$leaked"
        FAILED=1
    fi
    redis-cli -p "$port" -n "$PARITY_REDIS_DB" flushdb > /dev/null
}

# A server's local disk, reset to a copy of the fixtures' (file times kept)
http_disk() {
    python3 -I -c 'import shutil, sys; shutil.rmtree(sys.argv[1], ignore_errors=True); shutil.copytree(sys.argv[2], sys.argv[1])' "$1" "$PARITY_HTTP_DISK"
}

[ $# -gt 0 ] || set -- all
[ "$1" = all ] && set -- xtream m3u complete vod-metadata series-metadata find-replace scrubber epg-mapping xtream-account unmerge duplicate custom-playlist copy-attributes network-schedule dvr-retention media-server rules probes custom-sync merges strm tmdb dynamic-groups media-match epg-import epg-cache import-options media-library cached-content http post-process sync-pipeline phase-dispatch sync-listener
[ -x "$WORKER" ] || { echo "worker not built: $WORKER (cargo build --release, or cargo build --profile fastdev and WORKER=$EDITOR/rust-worker/target/fastdev/m3ue-worker)"; exit 1; }

FAILED=0
start_provider
make_base
check_parity_queue > /dev/null
for suite in "$@"; do
    "suite_${suite//-/_}"
    check_parity_queue
done
echo "snapshots in $OUT"
exit $FAILED
