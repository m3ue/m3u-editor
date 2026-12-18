<?php

/**
 * The tmdb suite: FetchTmdbIds, case after case on the same database, in PHP (the lookup run
 * inline, its TMDB requests sent to the api-tester's parity TMDB) or as the scope and options
 * the editor hands the Rust worker, which resolves the scope. A playlist's VOD channels or series
 * (the sync pipeline's phases), named
 * channels and series, groups and categories, and every playlist of the user's.
 *
 * Usage: DB_DATABASE=<copy> php tmdb.php setup <playlist_id>
 *        DB_DATABASE=<copy> php tmdb.php cases
 *        DB_DATABASE=<copy> php tmdb.php php <playlist_id> <case> <provider>
 *        DB_DATABASE=<copy> php tmdb.php options <playlist_id> <case> <provider> <out.json>
 *
 * The setup keeps 160 movies and 40 series enabled, with what the lookup must handle: TMDB ids
 * already set, a provider plot and cover, an earlier failed search, DVR fallback metadata, no
 * year, numbered titles with a name filter tag, "Uncategorized" groups and categories, items
 * flagged new, and series whose episodes were fetched from the provider.
 */

use App\Jobs\FetchTmdbIds;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];

$cases = [
    'vod-playlist' => ['vodPlaylistId' => true],
    'series-playlist' => ['seriesPlaylistId' => true],
    // Already matched movies are skipped
    'vod-again' => ['vodPlaylistId' => true],
    // Named channels and series, overwritten and held to the on-demand bar
    'named' => ['named' => true, 'overwriteExisting' => true, 'backfillEnrichment' => true],
    'groups' => ['groups' => true, 'lookupScope' => 'both'],
    'all-new' => ['allVodPlaylists' => true, 'allSeriesPlaylists' => true, 'lookupScope' => 'new'],
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

Bus::fake();
$playlist = Playlist::findOrFail((int) $argv[2]);
$id = $playlist->id;

if ($mode === 'setup') {
    // 160 movies and 40 series enabled, the rest disabled
    DB::statement("update channels set enabled = (id in (select id from channels where playlist_id = {$id} and is_vod order by id limit 160)) where playlist_id = {$id} and is_vod");
    DB::statement("update channels set tmdb_id = null, imdb_id = null, info = null, last_metadata_fetch = null, new = (id % 9 = 0) where playlist_id = {$id} and is_vod");
    DB::statement("update channels set info = '{\"plot\": \"Has plot\", \"cover_big\": \"http://c/x.jpg\", \"tmdb_id\": 4242, \"genre\": \"Comedy\"}'::jsonb where playlist_id = {$id} and is_vod and enabled and id % 5 = 0");
    DB::statement("update channels set info = '{\"tmdb_search_failed\": true}'::jsonb where playlist_id = {$id} and is_vod and enabled and id % 7 = 0");
    DB::statement("update channels set info = '{\"plot\": \"DVR plot\", \"cover_big\": \"http://dvr/c.jpg\", \"dvr_fallback\": [\"plot\", \"cover_big\", \"logo\"], \"genre\": \"Uncategorized\"}'::jsonb, logo = null where playlist_id = {$id} and is_vod and enabled and id % 11 = 0");
    DB::statement("update channels set year = null where playlist_id = {$id} and is_vod and enabled and id % 3 = 0");
    DB::statement("update channels set title_custom = '1. ' || title || ' [MULTI]' where playlist_id = {$id} and is_vod and enabled and id % 4 = 1");
    DB::statement("update channels set \"group\" = 'Uncategorized', group_internal = 'Uncategorized' where playlist_id = {$id} and is_vod and enabled and id % 6 = 0");
    DB::statement("update channels set tmdb_id = '7007' where playlist_id = {$id} and is_vod and enabled and id % 13 = 0");

    DB::statement("update series set enabled = (id in (select id from series where playlist_id = {$id} order by id limit 40)) where playlist_id = {$id}");
    DB::statement("update series set tmdb_id = null, tvdb_id = null, imdb_id = null, metadata = null, last_metadata_fetch = null, new = (id % 4 = 0) where playlist_id = {$id}");
    DB::statement("update series set metadata = '{\"related_tmdb\": [], \"tmdb_id\": 5555}'::jsonb, tmdb_id = '5555', plot = 'p', genre = 'Kids' where playlist_id = {$id} and enabled and id % 3 = 0");
    DB::statement("update series set genre = 'Uncategorized', release_date = null where playlist_id = {$id} and enabled and id % 4 = 0");

    // Episodes for every other enabled series, from the provider
    $fetched = 0;
    foreach (Series::query()->where('playlist_id', $id)->where('enabled', true)->orderBy('id')->get() as $index => $series) {
        if ($index % 2 === 0 && $series->fetchMetadata(refresh: true, sync: false, dispatchTmdb: false)) {
            $fetched++;
        }
    }
    DB::statement("update episodes set tmdb_id = null where playlist_id = {$id}");
    echo "  setup: series fetched={$fetched}\n";

    return;
}

$case = $cases[$argv[3]];
$provider = $argv[4];

$settings = app(GeneralSettings::class);
$settings->tmdb_api_key = 'parity';
$settings->tmdb_language = 'en-US';
$settings->tmdb_rate_limit = 1000;
$settings->tmdb_confidence_threshold = 70;
$settings->tmdb_auto_create_groups = true;
$settings->vod_stream_file_sync_name_filter_enabled = true;
$settings->vod_stream_file_sync_name_filter_patterns = ['[MULTI]'];
$settings->stream_file_sync_name_filter_enabled = true;
$settings->stream_file_sync_name_filter_patterns = ['(US)'];
app()->instance(GeneralSettings::class, $settings);
$tmdb = new TmdbService($settings);

$movies = fn () => DB::table('channels')->where('playlist_id', $id)->where('is_vod', true);
$arguments = [
    'vodChannelIds' => ($case['named'] ?? false) ? $movies()->orderBy('id')->offset(20)->limit(30)->pluck('id')->all() : null,
    'seriesIds' => ($case['named'] ?? false) ? DB::table('series')->where('playlist_id', $id)->orderBy('id')->offset(10)->limit(8)->pluck('id')->all() : null,
    'vodPlaylistId' => ($case['vodPlaylistId'] ?? false) ? $id : null,
    'seriesPlaylistId' => ($case['seriesPlaylistId'] ?? false) ? $id : null,
    'allVodPlaylists' => $case['allVodPlaylists'] ?? false,
    'allSeriesPlaylists' => $case['allSeriesPlaylists'] ?? false,
    'overwriteExisting' => $case['overwriteExisting'] ?? false,
    'lookupScope' => $case['lookupScope'] ?? 'enabled',
    'user' => User::findOrFail($playlist->user_id),
    'sendCompletionNotification' => false,
    'vodGroupIds' => ($case['groups'] ?? false) ? $movies()->whereNotNull('group_id')->orderBy('group_id')->distinct()->limit(2)->pluck('group_id')->all() : null,
    'seriesCategoryIds' => ($case['groups'] ?? false) ? DB::table('series')->where('playlist_id', $id)->whereNotNull('category_id')->orderBy('category_id')->distinct()->limit(1)->pluck('category_id')->all() : null,
    'backfillEnrichment' => $case['backfillEnrichment'] ?? false,
];
// The PHP side (recorded before the PHP lookup went) ran it inline as a chunk job
if ($mode === 'php') {
    $arguments['isChunkJob'] = true;
}
$job = new FetchTmdbIds(...$arguments);

if ($mode === 'options') {
    $options = $job->rustOptions($tmdb);
    $options['tmdb']['base_url'] = "{$provider}/tmdb/3";
    file_put_contents($argv[5], json_encode(['scope' => $job->rustScope(), 'options' => $options], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

    return;
}

// The PHP lookup, its TMDB requests sent to the parity TMDB
Http::fake(function ($request) use ($provider) {
    $curl = curl_init(str_replace('https://api.themoviedb.org', "{$provider}/tmdb", $request->url()));
    curl_setopt($curl, CURLOPT_RETURNTRANSFER, true);
    $body = curl_exec($curl);

    return Http::response($body, curl_getinfo($curl, CURLINFO_HTTP_CODE), ['Content-Type' => 'application/json']);
});
$job->handle($tmdb);
echo "  PHP tmdb {$argv[3]} done\n";
