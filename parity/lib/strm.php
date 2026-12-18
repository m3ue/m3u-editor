<?php

/**
 * The strm suite: SyncVodStrmFiles and SyncSeriesStrmFiles, case after case on the same database
 * and the same files (each side writes under its own directory, PARITY_STRM_DIR/<database>), in
 * PHP (the batch chains run on the sync queue) or as the options the editor hands the Rust
 * worker. A whole playlist, a selection (channel or series ids) and a single item.
 *
 * Usage: DB_DATABASE=<copy> php strm.php setup <playlist_id>
 *        DB_DATABASE=<copy> php strm.php cases
 *        DB_DATABASE=<copy> php strm.php php <playlist_id> <case>
 *        DB_DATABASE=<copy> php strm.php options <playlist_id> <case> <out.json>   (prints the worker command)
 *
 * The setup keeps 60 movies and 10 series (with episodes), adds stream file settings (a movie
 * one with filename metadata, NFOs and a name filter; a group override with TRaSH naming; a
 * series one with category, series and season folders; a category override), a channel with a
 * location override and movies left to the legacy General Settings. Locations are written under
 * a placeholder root that each case points at its side's directory.
 */

use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Channel;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\Series;
use App\Services\MediaSourceMatchService;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

const STRM_PLACEHOLDER = '/parity-strm-root';

$mode = $argv[1];

$cases = [
    'vod-playlist' => ['vod', 'playlist', null],
    'vod-again' => ['vod', 'playlist', null],
    // Movies renamed, disabled, moved to the overridden group
    'vod-changed' => ['vod', 'playlist', 'vod-changes'],
    // A selection: a disabled movie (its files go), renamed ones, untouched ones
    'vod-selected' => ['vod', 'selected', 'vod-select'],
    // One movie, re-enabled under a new name
    'vod-single' => ['vod', 'single', 'vod-reenable'],
    // No movie enabled any more: the playlist sync removes every movie file
    'vod-none-enabled' => ['vod', 'playlist', 'vod-disable-all'],
    'series-playlist' => ['series', 'playlist', null],
    'series-again' => ['series', 'playlist', null],
    // Episodes renamed, a series disabled, every episode of another disabled
    'series-changed' => ['series', 'playlist', 'series-changes'],
    'series-selected' => ['series', 'selected', 'series-select'],
    // One series, disabled: its files go
    'series-single' => ['series', 'single', 'series-disable'],
    // No series enabled any more: the playlist sync removes every episode file
    'series-none-enabled' => ['series', 'playlist', 'series-disable-all'],
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

$playlist = Playlist::findOrFail((int) $argv[2]);
$id = $playlist->id;
$setting = function (string $name, string $type, array $attributes) use ($playlist): int {
    return DB::table('stream_file_settings')->insertGetId([
        'name' => $name, 'type' => $type, 'user_id' => $playlist->user_id, 'enabled' => true, 'url_type' => 'proxy',
        'created_at' => now(), 'updated_at' => now(), ...$attributes,
    ]);
};

if ($mode === 'setup') {
    $keep = DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->orderBy('id')->limit(60)->pluck('id');
    DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->whereNotIn('id', $keep)->delete();
    DB::table('channels')->where('playlist_id', $id)->where('is_vod', false)->delete();
    DB::statement("update channels set enabled = true, tmdb_id = case when id % 3 = 0 then 600000 + id end where playlist_id = {$id}");

    $movies = $setting('Parity Movies', 'vod', [
        'location' => STRM_PLACEHOLDER.'/movies', 'path_structure' => json_encode(['group']),
        'filename_metadata' => json_encode(['year', 'tmdb_id']), 'tmdb_id_format' => 'curly', 'generate_nfo' => true,
        'name_filter_enabled' => true, 'name_filter_patterns' => json_encode(['^EN - ']), 'clean_special_chars' => true,
    ]);
    $trash = $setting('Parity TRaSH', 'vod', [
        'location' => STRM_PLACEHOLDER.'/trash', 'path_structure' => json_encode([]), 'trash_guide_naming_enabled' => true,
        'trash_movie_components' => json_encode(['title', 'year']), 'generate_nfo' => false, 'replace_char' => 'dash',
    ]);
    $vodGroups = DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->distinct()->orderBy('group_id')->pluck('group_id')->all();
    // A second VOD group for the override: fifteen of the movies move to it
    $vodGroups[1] = DB::table('groups')->where('playlist_id', $id)->where('type', 'vod')->whereNotIn('id', $vodGroups)->orderBy('id')->value('id');
    DB::table('channels')->whereIn('id', $keep->slice(30, 15))->update(['group_id' => $vodGroups[1], 'group' => DB::table('groups')->where('id', $vodGroups[1])->value('name')]);
    // The first group uses the movie setting, the second the TRaSH override, the rest the legacy General Settings
    DB::table('groups')->where('id', $vodGroups[0])->update(['stream_file_setting_id' => $movies]);
    DB::table('groups')->where('id', $vodGroups[1] ?? 0)->update(['stream_file_setting_id' => $trash]);
    DB::table('channels')->where('group_id', $vodGroups[1] ?? 0)->update(['tmdb_id' => DB::raw('650000 + id')]);
    // A movie with its own location
    DB::table('channels')->where('id', $keep[5])->update(['sync_location' => STRM_PLACEHOLDER.'/override']);
    // Names the filter and the cleanup change
    DB::table('channels')->whereIn('id', $keep->slice(0, 4))->update(['title' => DB::raw("'EN - ' || title")]);
    DB::table('channels')->where('id', $keep[7])->update(['title' => 'Movie: The "Sequel" / Part 2?']);

    // Series with episodes: a series setting and a category override
    $shows = $setting('Parity Shows', 'series', [
        'location' => STRM_PLACEHOLDER.'/shows', 'path_structure' => json_encode(['category', 'series', 'season']),
        'filename_metadata' => json_encode(['tmdb_id']), 'tmdb_id_format' => 'square', 'generate_nfo' => true,
    ]);
    $showsTrash = $setting('Parity Shows TRaSH', 'series', [
        'location' => STRM_PLACEHOLDER.'/shows-trash', 'path_structure' => json_encode(['series', 'season']), 'trash_guide_naming_enabled' => true,
        'trash_episode_components' => json_encode(['series', 'season_episode', 'title']),
    ]);
    $series = DB::table('series')->where('playlist_id', $id)->orderBy('id')->limit(10)->get(['id', 'category_id']);
    DB::table('series')->where('playlist_id', $id)->whereNotIn('id', $series->pluck('id'))->delete();
    DB::table('series')->whereIn('id', $series->pluck('id'))->update(['enabled' => true, 'tmdb_id' => DB::raw('700000 + id')]);
    DB::table('categories')->where('id', $series[0]->category_id)->update(['stream_file_setting_id' => $showsTrash]);
    foreach ($series as $index => $row) {
        foreach ([1, 2] as $seasonNumber) {
            $seasonId = DB::table('seasons')->insertGetId(['name' => "Season {$seasonNumber}", 'season_number' => $seasonNumber, 'import_batch_no' => 'parity', 'user_id' => $playlist->user_id, 'playlist_id' => $id, 'series_id' => $row->id, 'category_id' => $row->category_id]);
            foreach (range(1, 3) as $number) {
                DB::table('episodes')->insert([
                    'title' => "Episode {$number}".($index % 3 === 0 ? ': A Title' : ''), 'import_batch_no' => 'parity', 'user_id' => $playlist->user_id,
                    'playlist_id' => $id, 'series_id' => $row->id, 'season_id' => $seasonId, 'season' => $seasonNumber, 'episode_num' => $number,
                    'container_extension' => $number === 3 ? 'mp4' : 'mkv', 'enabled' => true, 'source_episode_id' => 900000 + $row->id * 10 + $seasonNumber * 3 + $number,
                    'url' => "http://parity.test/series/{$row->id}/{$seasonNumber}/{$number}.mkv",
                ]);
            }
        }
    }

    // A media server library holding some of the movies (by TMDB id) and episodes (by series
    // TMDB id, season and number): the TRaSH setting writes original URLs, and the playlist
    // prefers the media server's
    DB::table('stream_file_settings')->where('id', $trash)->update(['url_type' => 'original']);
    DB::table('stream_file_settings')->where('id', $showsTrash)->update(['url_type' => 'original']);
    $playlist->forceFill(['prefer_media_server_sources' => true])->saveQuietly();
    $media = Playlist::withoutEvents(fn () => Playlist::factory()->create(['name' => 'Parity Media Library', 'user_id' => $playlist->user_id]));
    MediaServerIntegration::withoutEvents(fn () => MediaServerIntegration::create([
        'name' => 'Parity Library', 'type' => 'emby', 'user_id' => $playlist->user_id, 'enabled' => true,
        'host' => '127.0.0.1', 'port' => 9, 'ssl' => false, 'api_key' => 'parity', 'playlist_id' => $media->id,
    ]));
    $mediaGroup = DB::table('groups')->insertGetId(['name' => 'Library', 'name_internal' => 'Library', 'user_id' => $playlist->user_id, 'playlist_id' => $media->id, 'type' => 'vod', 'import_batch_no' => 'parity', 'created_at' => now(), 'updated_at' => now()]);
    foreach (DB::table('channels')->where('playlist_id', $id)->whereNotNull('tmdb_id')->orderBy('id')->pluck('tmdb_id') as $index => $tmdb) {
        if ($index % 2 === 0) {
            DB::table('channels')->insert(['title' => "Library {$tmdb}", 'name' => "Library {$tmdb}", 'url' => "http://parity.test/media-server/stream/{$tmdb}.mkv", 'is_vod' => true, 'enabled' => true, 'tmdb_id' => $tmdb, 'user_id' => $playlist->user_id, 'playlist_id' => $media->id, 'group_id' => $mediaGroup, 'group' => 'Library', 'created_at' => now(), 'updated_at' => now()]);
        }
    }
    $mediaCategory = DB::table('categories')->insertGetId(['name' => 'Library Shows', 'name_internal' => 'Library Shows', 'user_id' => $playlist->user_id, 'playlist_id' => $media->id, 'created_at' => now(), 'updated_at' => now()]);
    foreach ($series->take(4) as $row) {
        $mediaSeries = DB::table('series')->insertGetId(['name' => "Library {$row->id}", 'user_id' => $playlist->user_id, 'playlist_id' => $media->id, 'category_id' => $mediaCategory, 'enabled' => true, 'tmdb_id' => 700000 + $row->id, 'import_batch_no' => 'parity', 'created_at' => now(), 'updated_at' => now()]);
        $mediaSeason = DB::table('seasons')->insertGetId(['name' => 'Season 1', 'season_number' => 1, 'import_batch_no' => 'parity', 'user_id' => $playlist->user_id, 'playlist_id' => $media->id, 'series_id' => $mediaSeries]);
        foreach ([1, 2] as $number) {
            DB::table('episodes')->insert(['title' => "Library E{$number}", 'import_batch_no' => 'parity', 'user_id' => $playlist->user_id, 'playlist_id' => $media->id, 'series_id' => $mediaSeries, 'season_id' => $mediaSeason, 'season' => 1, 'episode_num' => $number, 'enabled' => true, 'url' => "http://parity.test/media-server/episode/{$row->id}/{$number}.mkv"]);
        }
    }
    app(MediaSourceMatchService::class)->rebuildForPlaylist($playlist->fresh());

    // The defaults: no global settings (so the legacy ones apply), legacy VOD sync on
    foreach ([
        'default_vod_stream_file_setting_id' => null, 'default_series_stream_file_setting_id' => $shows,
        'vod_stream_file_sync_enabled' => true, 'vod_stream_file_sync_location' => STRM_PLACEHOLDER.'/legacy',
        'vod_stream_file_sync_path_structure' => ['group'], 'vod_stream_file_sync_filename_metadata' => ['year'],
        'vod_stream_file_sync_generate_nfo' => false,
    ] as $name => $value) {
        DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => $name], ['payload' => json_encode($value), 'locked' => false]);
    }

    return;
}

// This side's directory in place of the placeholder (and of the root the setup's copy had)
$root = getenv('PARITY_STRM_DIR').'/'.DB::connection()->getDatabaseName();
foreach ([['stream_file_settings', 'location'], ['channels', 'sync_location'], ['series', 'sync_location']] as [$table, $column]) {
    DB::table($table)->whereNotNull($column)->update([$column => DB::raw("replace({$column}, '".STRM_PLACEHOLDER."', '{$root}')")]);
}
DB::table('settings')->where('group', 'general')->where('name', 'vod_stream_file_sync_location')->update(['payload' => json_encode($root.'/legacy')]);
app()->forgetInstance(GeneralSettings::class);

[$kind, $scope, $prep] = $cases[$argv[3]];
$vod = DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->orderBy('id')->pluck('id')->all();
$seriesIds = DB::table('series')->where('playlist_id', $id)->orderBy('id')->pluck('id')->all();

match ($prep) {
    'vod-changes' => (function () use ($vod): void {
        DB::table('channels')->whereIn('id', array_slice($vod, 10, 5))->update(['title_custom' => DB::raw("'Renamed ' || id")]);
        DB::table('channels')->whereIn('id', array_slice($vod, 20, 5))->update(['enabled' => false]);
        $override = DB::table('groups')->whereNotNull('stream_file_setting_id')->orderByDesc('stream_file_setting_id')->value('id');
        DB::table('channels')->whereIn('id', array_slice($vod, 30, 3))->update(['group_id' => $override]);
    })(),
    'vod-select' => DB::table('channels')->whereIn('id', [$vod[40], $vod[41]])->update(['title_custom' => 'Selected Rename', 'enabled' => DB::raw('id <> '.$vod[41])]),
    'vod-reenable' => DB::table('channels')->where('id', $vod[20])->update(['enabled' => true, 'title_custom' => 'Back Again']),
    'series-changes' => (function () use ($seriesIds): void {
        DB::table('episodes')->where('series_id', $seriesIds[2])->update(['title' => DB::raw("title || ' (Renamed)'")]);
        DB::table('series')->where('id', $seriesIds[3])->update(['enabled' => false]);
        DB::table('episodes')->where('series_id', $seriesIds[4])->update(['enabled' => false]);
    })(),
    'series-select' => DB::table('series')->where('id', $seriesIds[5])->update(['name' => 'Selected Show']),
    'series-disable' => DB::table('series')->where('id', $seriesIds[6])->update(['enabled' => false]),
    'vod-disable-all' => DB::table('channels')->where('playlist_id', $id)->where('is_vod', true)->update(['enabled' => false]),
    'series-disable-all' => DB::table('series')->where('playlist_id', $id)->update(['enabled' => false]),
    default => null,
};

$settings = app(GeneralSettings::class);
$selected = match (true) {
    $kind === 'vod' && $scope === 'selected' => [$vod[40], $vod[41], $vod[42], $vod[0]],
    $kind === 'vod' && $scope === 'single' => [$vod[20]],
    $kind === 'series' && $scope === 'selected' => [$seriesIds[5], $seriesIds[3], $seriesIds[0]],
    $kind === 'series' && $scope === 'single' => [$seriesIds[6]],
    default => null,
};

if ($mode === 'php') {
    // The batch chains (and their cleanup job) run on the sync queue, as a worker would run them
    config(['queue.default' => 'sync']);
    $job = match (true) {
        $kind === 'vod' && $scope === 'playlist' => new SyncVodStrmFiles(notify: false, playlist: $playlist),
        $kind === 'vod' && $scope === 'selected' => new SyncVodStrmFiles(user_id: $playlist->user_id, channel_ids: $selected),
        $kind === 'vod' => new SyncVodStrmFiles(channel: Channel::findOrFail($selected[0])),
        $scope === 'playlist' => new SyncSeriesStrmFiles(notify: false, playlist_id: $id, user_id: $playlist->user_id),
        $scope === 'selected' => new SyncSeriesStrmFiles(user_id: $playlist->user_id, series_ids: $selected),
        default => new SyncSeriesStrmFiles(series: Series::findOrFail($selected[0])),
    };
    $job->handle($settings);
} elseif ($mode === 'options') {
    // What RustWorker hands over for the playlist (with the selection's ids, the playlist being
    // the one they belong to)
    $options = $kind === 'vod'
        ? (new SyncVodStrmFiles(notify: false, playlist: $playlist))->rustOptions($settings) + ($selected !== null ? ['channel_ids' => $selected] : [])
        : (new SyncSeriesStrmFiles(notify: false, playlist_id: $id, user_id: $playlist->user_id))->rustOptions($settings) + ($selected !== null ? ['series_ids' => $selected] : []);
    file_put_contents($argv[4], json_encode($options, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
    echo $kind === 'vod' ? 'playlist:sync-vod-strm' : 'playlist:sync-series-strm', "\n";
}
