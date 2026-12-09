<?php

/**
 * Dumps what a parity suite compares, one row per line (ordered, timestamps of the run left out).
 *
 * Usage: DB_DATABASE=<copy> php snapshot.php <kind> <playlist_id>
 *   import           channels, groups, categories, source groups/categories and series
 *   sync-logs        the latest sync status and its log entries
 *   vod-metadata     fetched VOD channels (info and movie_data hashed)
 *   series-metadata  fetched series, their seasons and episodes (JSON hashed)
 *   find-replace     the columns Find & Replace edits: channels, series, groups, categories, EPG channels
 *   scrubber         live channels' scrub state, the scrubbers, their logs and dead channels
 *   epg-mapping      the mappable channels' EPG channel and logo type (with custom playlists'
 *                    own channels and mappable movies), and the EPG maps
 *   epg-candidates   EPG maps' review candidates (alternatives JSON as stored)
 *   epg-start-map    the EPG maps as a started run leaves them (name, status, progress, counts)
 *   xtream-account   the playlist's xtream_status, its profiles' provider info and its series
 *   unmerge          failover links and the enabled flags of the playlist's channels and episodes
 *   duplicate        the newest playlist and every row copied for it
 *   custom-playlist  custom playlist pivots, tags and taggables
 *   custom-sync      the same, and the playlist's Custom Playlist Sync rules
 *   merges           the "Parity Merge" playlists' channels, series and episodes (enabled), and
 *                    every channel, series and episode failover link
 *   strm             the STRM file mappings and every file under the side's directory
 *                    (PARITY_STRM_DIR/<database>, written as <root>), with its contents' hash
 *   copy-attributes  the "Parity Target" playlist's channels and groups, custom playlist links and
 *                    tags, and each run's results and migration report
 *   network-schedule every network programme, and the networks' generation stamps
 *   dvr-retention    DVR recordings' state, and the files left in the side's DVR disk
 *                    (PARITY_DVR_DIR/<database>)
 *   cached-content   cached content rows (clocks and rate as set/null) and every file under the
 *                    side's cache directory (PARITY_CACHE_DIR/<database>), with its hash
 *   media-server     the media server playlists' channels, groups, categories, series, seasons
 *                    and episodes, the integrations' sync state and the playlists' status
 *   dynamic-groups   the playlist's dynamic groups (when synced, as set or not) and their members
 *   media-match      the playlist's media source matches
 *   tmdb             every VOD channel's, series', episode's and season's TMDB ids and metadata
 *                    (when episodes were last checked masked), and every group and category
 *   probes           the playlist's channels' and episodes' stream stats (keys sorted), when
 *                    they were probed (never, in this run, earlier) and what an episode's stats
 *                    were inferred from
 *   epg-cache        the channels.json and every programmes.sqlite row under the side's cache root
 *                    (PARITY_EPG_CACHE_DIR/<database>/<PARITY_EPG_CASE>), and the "Parity Cache EPG"'s DVR
 *                    epg_programmes rows; the playlist id is ignored
 *   notifications    every Filament notification in the bell (data as stored, ordered by
 *                    recipient and text, ids and clocks left out); the playlist id is ignored
 *   epg-import       the "Parity EPG"'s channels and its status, counts and error (a malformed
 *                    file's parser detail masked); the playlist id is ignored
 */

use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

[$_, $kind, $playlistId] = $argv;
$id = (int) $playlistId;
$hash = fn ($value) => $value === null ? 'NULL' : md5((string) $value);
$json = fn ($value) => json_encode($value, JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE);

if ($kind === 'epg-cache') {
    $root = getenv('PARITY_EPG_CACHE_DIR').'/'.DB::connection()->getDatabaseName().'/'.getenv('PARITY_EPG_CASE');
    $files = [];
    foreach (new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS)) as $file) {
        $files[$file->getFilename()] = $file->getPathname();
    }
    $channels = (string) @file_get_contents($files['channels.json'] ?? '/nonexistent');
    echo "channels.json\t", md5($channels), "\n";
    foreach (json_decode($channels, true) ?? [] as $key => $channel) {
        echo "channel\t", $json([$key, $channel]), "\n";
    }
    if (isset($files['programmes.sqlite'])) {
        $store = new PDO('sqlite:'.$files['programmes.sqlite']);
        foreach ($store->query("select name from sqlite_master where type = 'table' order by name")->fetchAll(PDO::FETCH_COLUMN) as $table) {
            foreach ($store->query("select * from \"{$table}\" order by rowid", PDO::FETCH_ASSOC) as $row) {
                echo $table, "\t", $json($row), "\n";
            }
        }
    }
    $epg = DB::table('epgs')->where('name', 'Parity Cache EPG')->value('id');
    foreach (DB::table('epg_programmes')->where('epg_id', $epg)->orderBy('id')->cursor() as $row) {
        echo "epg_programmes\t", $json(array_diff_key((array) $row, array_flip(['created_at', 'updated_at']))), "\n";
    }

    return;
}

if ($kind === 'epg-import') {
    $epg = DB::table('epgs')->where('name', 'Parity EPG')->first();
    $skip = array_flip(['created_at', 'updated_at', 'import_batch_no']);
    foreach (DB::table('epg_channels')->where('epg_id', $epg->id)->orderBy('id')->cursor() as $row) {
        echo "epg_channels\t", $json(array_diff_key((array) $row, $skip)), "\n";
    }
    $errors = $epg->errors === null ? null : preg_replace('/(ended early or is malformed).*?(\. The existing)/s', '$1 <detail>$2', $epg->errors);
    echo "epg\t", $json(['status' => $epg->status, 'channel_count' => $epg->channel_count, 'programme_count' => $epg->programme_count, 'progress' => $epg->progress, 'processing' => $epg->processing, 'errors' => $errors, 'synced' => $epg->synced !== null]), "\n";

    return;
}

if ($kind === 'import') {
    $skip = array_flip(['created_at', 'updated_at', 'import_batch_no', 'uuid', 'last_metadata_fetch']);
    foreach (['channels', 'groups', 'source_groups', 'categories', 'source_categories', 'series'] as $table) {
        foreach (DB::table($table)->where('playlist_id', $id)->orderBy('id')->cursor() as $row) {
            $row = array_diff_key((array) $row, $skip);
            // Soft deletes stamp the run's clock time: compare whether a row is trashed
            if (array_key_exists('deleted_at', $row)) {
                $row['deleted_at'] = $row['deleted_at'] !== null;
            }
            echo $table, "\t", $json($row), "\n";
        }
    }
    echo "playlist\t", $json(DB::table('playlists')->where('id', $id)->first(['import_prefs', 'progress', 'vod_progress', 'series_progress', 'processing'])), "\n";
} elseif ($kind === 'sync-logs') {
    $status = DB::table('playlist_sync_statuses')->where('playlist_id', $id)->orderByDesc('id')->first();
    if (! $status) {
        echo "no status\n";

        return;
    }
    $stats = json_decode($status->sync_stats, true);
    unset($stats['time'], $stats['time_rounded']);
    ksort($stats);
    echo 'status ', $status->name, ' ', $json($stats), "\n";
    $rows = DB::table('playlist_sync_status_logs')->where('playlist_sync_status_id', $status->id)->get()
        ->map(function ($log) use ($json) {
            $meta = json_decode($log->meta, true);
            ksort($meta);

            return implode("\t", [$log->type, $log->status, $log->content_type, $log->name, $log->playlist_id, $log->user_id, $json($meta)]);
        })->sort()->values();
    echo implode("\n", $rows->all()), "\n";
} elseif ($kind === 'vod-metadata') {
    foreach (DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->whereNotNull('last_metadata_fetch')->orderBy('id')->get(['id', 'year', DB::raw('info::text as i'), DB::raw('movie_data::text as m')]) as $row) {
        echo "{$row->id}\t".var_export($row->year, true)."\t".$hash($row->i)."\t".$hash($row->m)."\n";
    }
    echo 'vod_progress '.DB::table('playlists')->where('id', $id)->value('vod_progress')."\n";
} elseif ($kind === 'series-metadata') {
    foreach (DB::table('series')->where('playlist_id', $id)->whereNotNull('last_metadata_fetch')->orderBy('id')->get(['id', 'last_modified', DB::raw('metadata::text as m')]) as $row) {
        // now()->addDay() for a series without last_modified differs by the seconds between runs
        $modified = $row->last_modified > now()->addHours(12)->toDateTimeString() ? 'now+1d' : $row->last_modified;
        echo "series\t{$row->id}\t{$modified}\t".$hash($row->m)."\n";
    }
    foreach (DB::table('seasons')->where('playlist_id', $id)->orderBy('series_id')->orderBy('season_number')->get(['id', 'series_id', 'season_number', 'name', 'source_season_id', 'episode_count', 'cover', 'category_id', 'new', DB::raw('metadata::text as m')]) as $row) {
        echo "season\t{$row->id}\t{$row->series_id}\t{$row->season_number}\t{$row->name}\t".var_export($row->source_season_id, true)."\t{$row->episode_count}\t".var_export($row->cover, true)."\t{$row->category_id}\t".var_export($row->new, true)."\t".$hash($row->m)."\n";
    }
    foreach (DB::table('episodes')->where('playlist_id', $id)->orderBy('series_id')->orderBy('source_episode_id')->orderBy('id')->get(['id', 'series_id', 'season_id', 'source_episode_id', 'title', 'season', 'episode_num', 'container_extension', 'custom_sid', 'added', 'url', DB::raw('info::text as i')]) as $row) {
        echo "episode\t{$row->id}\t{$row->series_id}\t{$row->season_id}\t{$row->source_episode_id}\t{$row->title}\t{$row->season}\t{$row->episode_num}\t".var_export($row->container_extension, true)."\t".var_export($row->custom_sid, true)."\t{$row->added}\t".$hash($row->url)."\t".$hash($row->i)."\n";
    }
} elseif ($kind === 'probes') {
    $canonical = function (mixed $value) use (&$canonical): mixed {
        if (! is_array($value)) {
            return $value;
        }
        if (! array_is_list($value)) {
            ksort($value);
        }

        return array_map($canonical, $value);
    };
    $stats = fn (?string $json): string => $json === null ? 'NULL' : json_encode($canonical(json_decode($json, true)), JSON_UNESCAPED_SLASHES);
    $when = fn (?string $at): string => $at === null ? 'never' : (strtotime($at) >= now()->subHour()->getTimestamp() ? 'this run' : 'earlier');
    foreach (DB::table('channels')->where('playlist_id', $id)->orderBy('id')->get(['id', 'is_vod', 'stream_stats', 'stream_stats_probed_at']) as $row) {
        echo "channel\t{$row->id}\t".var_export($row->is_vod, true)."\t".$when($row->stream_stats_probed_at)."\t".$stats($row->stream_stats)."\n";
    }
    foreach (DB::table('episodes')->where('playlist_id', $id)->orderBy('id')->get(['id', 'stream_stats', 'stream_stats_probed_at', 'stream_stats_inferred_from_id']) as $row) {
        echo "episode\t{$row->id}\t".$when($row->stream_stats_probed_at)."\t".var_export($row->stream_stats_inferred_from_id, true)."\t".$stats($row->stream_stats)."\n";
    }
} elseif ($kind === 'merges') {
    $playlists = DB::table('playlists')->where('name', 'like', 'Parity Merge %')->pluck('id');
    foreach (['channels', 'series', 'episodes'] as $table) {
        foreach (DB::table($table)->whereIn('playlist_id', $playlists)->orderBy('id')->get(['id', 'enabled']) as $row) {
            echo $table, "\t{$row->id}\t", var_export($row->enabled, true), "\n";
        }
    }
    foreach (['channel_failovers' => ['channel_id', 'channel_failover_id'], 'series_failovers' => ['series_id', 'series_failover_id'], 'episode_failovers' => ['episode_id', 'episode_failover_id']] as $table => [$master, $failover]) {
        foreach (DB::table($table)->orderBy($master)->orderBy('sort')->orderBy($failover)->get([$master, $failover, 'sort', 'user_id']) as $row) {
            echo $table, "\t", $json($row), "\n";
        }
    }
} elseif ($kind === 'strm') {
    $root = getenv('PARITY_STRM_DIR').'/'.DB::connection()->getDatabaseName();
    $relative = fn (?string $value): ?string => $value === null ? null : str_replace($root, '<root>', $value);
    foreach (DB::table('strm_file_mappings')->orderBy('syncable_type')->orderBy('syncable_id')->orderBy('sync_location')->get() as $row) {
        echo "mapping\t", $json([
            'syncable' => class_basename($row->syncable_type).':'.$row->syncable_id,
            'sync_location' => $relative($row->sync_location),
            'current_path' => $relative($row->current_path),
            'current_url' => $row->current_url,
            'path_options' => $relative($row->path_options),
            'nfo_hash' => $row->nfo_hash,
        ]), "\n";
    }
    if (is_dir($root)) {
        $files = [];
        foreach (new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::SELF_FIRST) as $path => $info) {
            $files[] = $relative($path).($info->isDir() ? "\tdir" : "\t".md5(str_replace($root, '<root>', (string) file_get_contents($path))));
        }
        sort($files);
        foreach ($files as $file) {
            echo "file\t{$file}\n";
        }
    }
} elseif ($kind === 'find-replace') {
    $tables = [
        'channels' => ['id', 'is_vod', 'title_custom', 'name_custom', 'logo', 'url_custom', DB::raw('info::text as info')],
        'series' => ['id', 'name', 'plot', 'genre'],
        'groups' => ['id', 'type', 'name', 'name_internal'],
        'categories' => ['id', 'name', 'name_internal'],
    ];
    foreach ($tables as $table => $columns) {
        foreach (DB::table($table)->where('playlist_id', $id)->orderBy('id')->get($columns) as $row) {
            echo $table, "\t", $json($row), "\n";
        }
    }
    foreach (DB::table('epg_channels')->orderBy('id')->get(['id', 'name_custom', 'display_name_custom', 'icon_custom']) as $row) {
        echo "epg_channels\t", $json($row), "\n";
    }
} elseif ($kind === 'scrubber') {
    foreach (DB::table('channels')->where('playlist_id', $id)->where('is_vod', false)->orderBy('id')->get(['id', 'enabled', 'last_scrubber_live', DB::raw('last_scrubbed_at is not null as scrubbed')]) as $row) {
        echo "channel\t", $json($row), "\n";
    }
    foreach (DB::table('channel_scrubbers')->orderBy('id')->get(['id', 'status', 'progress', 'processing', 'channel_count', 'dead_count', 'errors']) as $row) {
        echo "scrubber\t", $json($row), "\n";
    }
    foreach (DB::table('channel_scrubber_logs')->orderBy('id')->get(['id', 'status', 'channel_count', 'dead_count', 'disabled_count', 'live_count']) as $row) {
        echo "log\t", $json($row), "\n";
    }
    // Parallel chunks log their dead channels in any order
    foreach (DB::table('channel_scrubber_log_channels')->orderBy('channel_scrubber_log_id')->orderBy('channel_id')->get(['channel_scrubber_log_id', 'channel_id', 'title', 'url']) as $row) {
        echo "dead\t", $json($row), "\n";
    }
} elseif ($kind === 'epg-mapping') {
    // The playlist's mappable channels, custom playlists' own channels and mappable movies
    $channels = DB::table('channels')
        ->where(fn ($query) => $query->where(fn ($query) => $query->where('playlist_id', $id)->where('is_vod', false))
            ->orWhere(fn ($query) => $query->whereNull('playlist_id')->whereNotNull('custom_playlist_id'))
            ->orWhere('is_vod', true))
        ->where('epg_map_enabled', true);
    foreach ($channels->orderBy('id')->get(['id', 'epg_channel_id', 'logo_type']) as $row) {
        echo "channel\t", $json($row), "\n";
    }
    foreach (DB::table('epg_maps')->orderBy('id')->get(['id', 'epg_id', 'status', 'progress', 'processing', 'channel_count', 'mapped_count', 'total_channel_count', 'current_mapped_count', 'errors']) as $row) {
        echo "map\t", $json($row), "\n";
    }
    echo 'staged jobs ', DB::table('jobs')->count(), "\n";
} elseif ($kind === 'epg-candidates') {
    foreach (DB::table('epg_map_candidates')->orderBy('epg_map_id')->orderBy('channel_id')->get() as $row) {
        $row = (array) $row;
        unset($row['id'], $row['created_at'], $row['updated_at']);
        echo "candidate\t", $json($row), "\n";
    }
    foreach (DB::table('epg_maps')->orderBy('id')->get(['id', 'candidates_building', 'candidates_progress', DB::raw('candidates_built_at is not null as built')]) as $row) {
        echo "map\t", $json($row), "\n";
    }
} elseif ($kind === 'epg-start-map') {
    // The batch uuid and the clock columns differ between runs
    foreach (DB::table('epg_maps')->orderBy('id')->get(['id', 'name', 'status', 'progress', 'processing', 'total_channel_count', 'current_mapped_count', 'errors', DB::raw('mapped_at is not null as mapped')]) as $row) {
        echo "map\t", $json($row), "\n";
    }
} elseif ($kind === 'xtream-account') {
    // The provider's clock fields differ by the second between runs
    $account = function (?string $info) use ($json): string {
        $info = json_decode((string) $info, true);
        if (is_array($info)) {
            unset($info['server_info']['timestamp_now'], $info['server_info']['time_now']);
        }

        return $json($info);
    };
    echo 'playlist ', $account(DB::table('playlists')->where('id', $id)->value('xtream_status')), "\n";
    foreach (DB::table('playlist_profiles')->where('playlist_id', $id)->orderBy('id')->get() as $row) {
        echo "profile\t{$row->id}\t{$row->max_streams}\t", var_export($row->enabled, true), "\t", var_export($row->provider_info_updated_at !== null, true), "\t", $account($row->provider_info), "\n";
    }
    $skip = array_flip(['created_at', 'updated_at', 'import_batch_no']);
    foreach (DB::table('series')->where('playlist_id', $id)->orderBy('id')->get() as $row) {
        echo "series\t", $json(array_diff_key((array) $row, $skip)), "\n";
    }
} elseif ($kind === 'unmerge') {
    foreach (['channel_failovers' => ['channel_id', 'channel_failover_id'], 'series_failovers' => ['series_id', 'series_failover_id'], 'episode_failovers' => ['episode_id', 'episode_failover_id']] as $table => $columns) {
        foreach (DB::table($table)->orderBy('id')->get(['id', 'user_id', ...$columns]) as $row) {
            echo "{$table}\t", $json($row), "\n";
        }
    }
    foreach (DB::table('channels')->where('playlist_id', $id)->where('is_vod', false)->orderBy('id')->get(['id', 'enabled', 'is_aio_failover_clone']) as $row) {
        echo "channel\t", $json($row), "\n";
    }
    foreach (DB::table('episodes')->where('playlist_id', $id)->orderBy('id')->get(['id', 'enabled']) as $row) {
        echo "episode\t", $json($row), "\n";
    }
} elseif ($kind === 'duplicate') {
    // The copy: the newest playlist, and every row copied for it (uuids and timestamps aside)
    $copy = (int) DB::table('playlists')->max('id');
    $skip = array_flip(['uuid', 'created_at', 'updated_at']);
    $row = fn (object $row): string => $json(array_diff_key((array) $row, $skip));
    echo 'playlist ', $row(DB::table('playlists')->find($copy)), "\n";
    foreach (['source_groups', 'source_categories', 'groups', 'channels', 'bouquets', 'categories', 'series', 'seasons', 'episodes'] as $table) {
        foreach (DB::table($table)->where('playlist_id', $copy)->orderBy('id')->get() as $copied) {
            echo "{$table}\t", $row($copied), "\n";
        }
    }
    foreach (DB::table('channel_failovers')->whereIn('channel_id', DB::table('channels')->where('playlist_id', $copy)->select('id'))->orderBy('id')->get() as $copied) {
        echo "channel_failovers\t", $row($copied), "\n";
    }
} elseif ($kind === 'custom-playlist' || $kind === 'custom-sync') {
    foreach (DB::table('channel_custom_playlist')->orderBy('custom_playlist_id')->orderBy('channel_id')->get() as $row) {
        echo "channel_custom_playlist\t", $json(array_diff_key((array) $row, ['id' => 1, 'created_at' => 1, 'updated_at' => 1])), "\n";
    }
    foreach (DB::table('series_custom_playlist')->orderBy('custom_playlist_id')->orderBy('series_id')->get() as $row) {
        echo "series_custom_playlist\t", $json(array_diff_key((array) $row, ['id' => 1, 'created_at' => 1, 'updated_at' => 1])), "\n";
    }
    // A duplicate's uuid differs by side: name tag types by their custom playlist instead
    $uuids = DB::table('custom_playlists')->pluck('id', 'uuid')->all();
    foreach (DB::table('tags')->orderBy('id')->get(['id', 'name', 'slug', 'type', 'order_column']) as $row) {
        foreach ($uuids as $uuid => $customId) {
            $row->type = str_replace((string) $uuid, "custom:{$customId}", (string) $row->type);
        }
        echo "tag\t", $json($row), "\n";
    }
    foreach (DB::table('taggables')->orderBy('taggable_type')->orderBy('taggable_id')->orderBy('tag_id')->get(['tag_id', 'taggable_type', 'taggable_id']) as $row) {
        echo "taggable\t", $json($row), "\n";
    }
    if ($kind === 'custom-sync') {
        // The rules after the sync (a soft-deleted group pruned)
        echo "rules\t", DB::table('playlists')->where('id', $id)->value('auto_sync_to_custom_config'), "\n";
    }
} elseif ($kind === 'copy-attributes') {
    // The target ("Parity Target"): its channels and groups, and the custom playlist links
    $target = (int) DB::table('playlists')->where('name', 'Parity Target')->value('id');
    $skip = array_flip(['uuid', 'created_at', 'updated_at']);
    foreach (DB::table('channels')->where('playlist_id', $target)->orderBy('id')->get() as $row) {
        echo "channel\t", $json(array_diff_key((array) $row, $skip)), "\n";
    }
    foreach (DB::table('groups')->where('playlist_id', $target)->orderBy('id')->get(['id', 'name', 'sort_order', 'user_id', 'type', 'deleted_at']) as $row) {
        echo "group\t", $json($row), "\n";
    }
    foreach (DB::table('channel_custom_playlist')->orderBy('custom_playlist_id')->orderBy('channel_id')->get() as $row) {
        echo "custom\t", $json($row), "\n";
    }
    foreach (DB::table('taggables')->orderBy('taggable_id')->orderBy('tag_id')->get() as $row) {
        echo "taggable\t", $json($row), "\n";
    }
    // Each run's results and migration report, as the suite kept them
    foreach (DB::table('cache')->where('key', 'like', 'parity-copy-report-%')->orderBy('key')->get(['key', 'value']) as $row) {
        echo "report\t", $row->key, "\t", $row->value, "\n";
    }
} elseif ($kind === 'network-schedule') {
    foreach (DB::table('network_programmes')->orderBy('id')->get() as $row) {
        echo "programme\t", $json($row), "\n";
    }
    foreach (DB::table('networks')->orderBy('id')->get(['id', 'name', 'schedule_generated_at', 'updated_at']) as $row) {
        echo "network\t", $json($row), "\n";
    }
} elseif ($kind === 'dvr-retention') {
    foreach (DB::table('dvr_recordings')->orderBy('id')->get(['id', 'title', 'status', 'file_path', 'file_missing_since', 'updated_at']) as $row) {
        echo "recording\t", $json($row), "\n";
    }
    $root = getenv('PARITY_DVR_DIR').'/'.DB::connection()->getDatabaseName();
    $files = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::SELF_FIRST);
    $listing = [];
    foreach ($files as $path => $info) {
        $listing[] = substr($path, strlen($root) + 1).($info->isDir() ? '/' : ' '.$info->getSize());
    }
    sort($listing);
    foreach ($listing as $entry) {
        echo "file\t{$entry}\n";
    }
} elseif ($kind === 'cached-content') {
    // The rows (their clocks and the transfer rate vary by run: compare that they were set)
    foreach (DB::table('cached_content_files')->orderBy('id')->get() as $row) {
        $row = (array) $row;
        unset($row['created_at'], $row['updated_at']);
        foreach (['last_progress_at', 'last_verified_at', 'last_failed_at', 'bytes_per_second'] as $column) {
            $row[$column] = $row[$column] === null ? null : 'set';
        }
        echo "row\t", $json($row), "\n";
    }
    // The files under the side's cache directory, with their contents' hash
    $root = getenv('PARITY_CACHE_DIR').'/'.DB::connection()->getDatabaseName();
    $listing = [];
    if (is_dir($root)) {
        $files = new RecursiveIteratorIterator(new RecursiveDirectoryIterator($root, FilesystemIterator::SKIP_DOTS), RecursiveIteratorIterator::SELF_FIRST);
        foreach ($files as $path => $info) {
            $listing[] = substr($path, strlen($root) + 1).($info->isDir() ? '/' : ' '.$info->getSize().' '.md5_file($path));
        }
    }
    sort($listing);
    foreach ($listing as $entry) {
        echo "file\t{$entry}\n";
    }
} elseif ($kind === 'media-server') {
    $playlists = DB::table('media_server_integrations')->orderBy('id')->pluck('playlist_id')->all();
    foreach (['channels', 'groups', 'categories', 'series', 'seasons', 'episodes'] as $table) {
        foreach (DB::table($table)->whereIn('playlist_id', $playlists)->orderBy('id')->get() as $row) {
            $row = (array) $row;
            // Random per side: compare that one was set
            if (array_key_exists('uuid', $row)) {
                $row['uuid'] = $row['uuid'] === null ? null : 'set';
            }
            foreach (['info', 'metadata', 'backdrop_path', 'movie_data'] as $column) {
                if (isset($row[$column])) {
                    $row[$column] = json_decode($row[$column], true);
                }
            }
            echo "{$table}\t", $json($row), "\n";
        }
    }
    foreach (DB::table('media_server_integrations')->orderBy('id')->get(['id', 'status', 'progress', 'movie_progress', 'series_progress', 'total_movies', 'total_series', 'last_synced_at', 'sync_stats']) as $row) {
        $row->sync_stats = json_decode($row->sync_stats, true);
        echo "integration\t", $json($row), "\n";
    }
    foreach (DB::table('playlists')->whereIn('id', $playlists)->orderBy('id')->get(['id', 'status', 'synced', 'errors', 'processing']) as $row) {
        echo "playlist\t", $json($row), "\n";
    }
} elseif ($kind === 'tmdb') {
    // When a series' episodes were last checked is the run's clock time
    $mask = fn ($value) => $value === null ? 'NULL' : preg_replace('/"tmdb_episodes_checked_at": "[^"]*"/', '"tmdb_episodes_checked_at": "TS"', (string) $value);
    foreach (DB::table('channels')->where('is_vod', true)->orderBy('id')->get(['id', 'enabled', 'tmdb_id', 'imdb_id', 'year', 'logo', 'logo_internal', 'group', 'group_internal', 'group_id', DB::raw('info::text as i'), DB::raw('last_metadata_fetch is not null as f')]) as $row) {
        echo "channel\t{$row->id}\t".var_export($row->enabled, true)."\t{$row->tmdb_id}\t{$row->imdb_id}\t{$row->year}\t".$hash($row->logo)."\t".$hash($row->logo_internal)."\t{$row->group}\t{$row->group_internal}\t{$row->group_id}\t".var_export($row->f, true)."\t".$mask($row->i)."\n";
    }
    foreach (DB::table('series')->orderBy('id')->get(['id', 'tmdb_id', 'tvdb_id', 'imdb_id', 'cover', 'plot', 'genre', 'release_date', 'rating', 'cast', 'director', 'youtube_trailer', 'category_id', 'source_category_id', DB::raw('backdrop_path::text as b'), DB::raw('metadata::text as m'), DB::raw('last_metadata_fetch is not null as f')]) as $row) {
        echo "series\t".implode("\t", array_map(fn ($value) => var_export($value, true), array_slice((array) $row, 0, 15)))."\t".$mask($row->m)."\t".var_export($row->f, true)."\n";
    }
    foreach (DB::table('episodes')->orderBy('id')->get(['id', 'title', 'tmdb_id', 'plot', 'cover', DB::raw('info::text as i')]) as $row) {
        echo "episode\t{$row->id}\t{$row->title}\t{$row->tmdb_id}\t{$row->plot}\t{$row->cover}\t".$mask($row->i)."\n";
    }
    foreach (DB::table('seasons')->orderBy('id')->get(['id', 'cover', 'cover_big', DB::raw('metadata::text as m')]) as $row) {
        echo "season\t{$row->id}\t{$row->cover}\t{$row->cover_big}\t".$mask($row->m)."\n";
    }
    foreach (DB::table('groups')->orderBy('id')->get(['id', 'playlist_id', 'name', 'name_internal', 'type', 'user_id']) as $row) {
        echo "group\t".implode("\t", (array) $row)."\n";
    }
    foreach (DB::table('categories')->orderBy('id')->get(['id', 'playlist_id', 'name', 'name_internal', 'user_id']) as $row) {
        echo "category\t".implode("\t", (array) $row)."\n";
    }
} elseif ($kind === 'dynamic-groups') {
    foreach (DB::table('dynamic_groups')->where('playlist_id', $id)->orderBy('id')->get() as $row) {
        echo "group\t{$row->id}\t{$row->type}\t{$row->source}\t{$row->name}\t{$row->tmdb_params}\t{$row->sort_order}\t".var_export($row->enabled, true)."\t".var_export($row->last_synced_at !== null, true)."\n";
    }
    foreach (DB::table('dynamic_group_items')->join('dynamic_groups', 'dynamic_groups.id', '=', 'dynamic_group_items.dynamic_group_id')->where('dynamic_groups.playlist_id', $id)->orderBy('dynamic_group_items.dynamic_group_id')->orderBy('dynamic_group_items.item_type')->orderBy('dynamic_group_items.item_id')->get(['dynamic_group_items.dynamic_group_id', 'dynamic_group_items.item_type', 'dynamic_group_items.item_id', 'dynamic_group_items.position']) as $row) {
        echo "item\t{$row->dynamic_group_id}\t{$row->item_type}\t{$row->item_id}\t{$row->position}\n";
    }
} elseif ($kind === 'media-match') {
    foreach (DB::table('media_source_matches')->where('playlist_id', $id)->orderBy('channel_id')->orderBy('episode_id')->get(['media_server_integration_id', 'channel_id', 'episode_id', 'media_channel_id', 'media_episode_id', 'match_key']) as $row) {
        echo "match\t", $json($row), "\n";
    }
} elseif ($kind === 'post-process') {
    foreach (DB::table('post_process_logs')->join('post_processes', 'post_processes.id', '=', 'post_process_logs.post_process_id')->orderBy('post_process_logs.id')->get(['post_processes.name as post_process', 'post_process_logs.name', 'post_process_logs.type', 'post_process_logs.status', 'post_process_logs.message']) as $row) {
        // The missing script's message names the parity checkout's path
        echo "log\t", str_replace(dirname(__DIR__), '<parity>', $json($row)), "\n";
    }
} elseif ($kind === 'sync-runs') {
    // When a phase was marked doesn't matter, only that it was
    foreach (DB::table('sync_runs')->where('playlist_id', $id)->orderBy('id')->get() as $row) {
        $statuses = collect(json_decode($row->phase_statuses, true))
            ->map(fn ($status) => is_array($status) ? [...$status, 'at' => isset($status['at'])] : $status);
        echo "run\t", $json([
            $row->trigger, $row->status, $row->current_phase, json_decode($row->phases, true), $statuses->sortKeys()->all(),
            $row->progress_message, $row->finished_at !== null,
        ]), "\n";
    }
} elseif ($kind === 'notifications') {
    $rows = DB::table('notifications')->get(['notifiable_type', 'notifiable_id', 'type', 'read_at', 'data'])
        ->map(fn (object $row): string => $json([$row->notifiable_type, $row->notifiable_id, $row->type, $row->read_at, json_decode($row->data, true)]))
        ->sort()
        ->values();
    foreach ($rows as $row) {
        echo "notification\t", str_replace(dirname(__DIR__), '<parity>', $row), "\n";
    }
}
