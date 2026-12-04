<?php

/**
 * The dynamic-groups suite: SyncDynamicGroups' TMDB collection, case after case on the same
 * playlist, in PHP (the job run inline, its TMDB requests sent to the api-tester's parity TMDB)
 * or as the Rust worker's collection (`playlist.dynamic-group-ids`) fed to the editor's
 * DynamicGroupIdsCollected, which writes the groups and their members.
 *
 * Usage: DB_DATABASE=<copy> php dynamic_groups.php setup <playlist_id>
 *        DB_DATABASE=<copy> php dynamic_groups.php cases
 *        DB_DATABASE=<copy> php dynamic_groups.php php <playlist_id> <case> <provider>
 *        DB_DATABASE=<copy> php dynamic_groups.php options <playlist_id> <case> <provider> <out.json>
 *        DB_DATABASE=<copy> php dynamic_groups.php callback <playlist_id> <worker_output>
 *
 * The setup gives the playlist's movies and series TMDB ids in the range the parity TMDB lists.
 * The rules cover every source for both types (paged lists, discover filters whose page counts
 * stop paging early, sources that don't apply to a type), a disabled rule and an unknown source.
 */

use App\Jobs\RustWorker\DynamicGroupIdsCollected;
use App\Jobs\SyncDynamicGroups;
use App\Models\Playlist;
use App\Services\RustWorker;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];

$rule = fn (string $type, string $source, string $name, array $params = [], bool $enabled = true): array => [
    'type' => $type, 'source' => $source, 'name' => $name, 'enabled' => $enabled, 'tmdb_params' => $params,
];
$rules = [
    $rule('vod', 'trending', 'Trending Movies', ['time_window' => 'week', 'pages' => 2]),
    $rule('vod', 'popular', 'Popular Movies'),
    $rule('vod', 'now_playing', 'In Theaters', ['pages' => 1]),
    $rule('vod', 'upcoming', 'Coming Soon', ['pages' => 2]),
    $rule('vod', 'top_genre', 'Top Action', ['genre_id' => 28, 'pages' => 5]),
    $rule('vod', 'provider', 'On Netflix', ['provider_id' => 8, 'region' => 'us', 'pages' => 4]),
    $rule('series', 'trending', 'Trending Shows', ['time_window' => 'day']),
    $rule('series', 'popular', 'Popular Shows', ['pages' => 1]),
    $rule('series', 'tmdb_network', 'HBO', ['network_id' => 49, 'pages' => 5]),
    $rule('series', 'top_genre', 'Top Drama', ['genre_id' => 18]),
    $rule('series', 'provider', 'On Max', ['provider_id' => 1899, 'region' => 'GB']),
    // Movie-only sources on a series rule collect nothing
    $rule('series', 'now_playing', 'Shows In Theaters'),
    $rule('vod', 'tmdb_network', 'Movie Network', ['network_id' => 49]),
    $rule('vod', 'trending', 'Disabled Trending', [], false),
    $rule('vod', 'mystery', 'Unknown Source'),
];
$cases = [
    'rules' => $rules,
    // More pages, a rule switched off, a rule removed, another window
    'changed' => [
        $rule('vod', 'trending', 'Trending Movies', ['time_window' => 'day', 'pages' => 3]),
        $rule('vod', 'popular', 'Popular Movies', [], false),
        ...array_slice($rules, 3, 7),
        $rule('vod', 'trending', 'Disabled Trending', ['pages' => 1]),
    ],
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

Bus::fake();
$playlist = Playlist::findOrFail((int) $argv[2]);
$id = $playlist->id;

if ($mode === 'setup') {
    DB::statement("update channels set tmdb_id = (900000 + id % 90)::text where playlist_id = {$id} and is_vod");
    DB::statement("update series set tmdb_id = (900000 + id % 90)::text where playlist_id = {$id}");

    return;
}

$settings = app(GeneralSettings::class);
$settings->tmdb_api_key = 'parity';
$settings->tmdb_language = 'en-US';
$settings->tmdb_rate_limit = 1000;
app()->instance(GeneralSettings::class, $settings);
app()->instance(TmdbService::class, new TmdbService($settings));

if ($mode === 'callback') {
    $output = file_get_contents($argv[3]);
    $ids = json_decode(substr($output, strpos($output, '{')), true, 512, JSON_THROW_ON_ERROR);
    $job = Mockery::mock(Job::class);
    $job->shouldReceive('delete');
    (new DynamicGroupIdsCollected)->handle($job, ['playlist_id' => $id, 'stage' => 'completed', 'result' => ['ids' => $ids], 'context' => ['sync_run_id' => null]]);

    return;
}

$playlist->updateQuietly(['dynamic_groups_config' => $cases[$argv[3]]]);
$provider = $argv[4];

if ($mode === 'options') {
    $tmdb = [...app(TmdbService::class)->rustConfig(), 'base_url' => "{$provider}/tmdb/3"];
    file_put_contents($argv[5], json_encode(['tmdb' => $tmdb, 'rules' => SyncDynamicGroups::rustRules($playlist)], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

    return;
}

// The PHP collection, its TMDB requests sent to the parity TMDB
Http::fake(function ($request) use ($provider) {
    $curl = curl_init(str_replace('https://api.themoviedb.org', "{$provider}/tmdb", $request->url()));
    curl_setopt($curl, CURLOPT_RETURNTRANSFER, true);
    $body = curl_exec($curl);

    return Http::response($body, curl_getinfo($curl, CURLINFO_HTTP_CODE), ['Content-Type' => 'application/json']);
});
$worker = Mockery::mock(RustWorker::class)->makePartial();
$worker->shouldReceive('canHandOff')->andReturnFalse();
app()->instance(RustWorker::class, $worker);
(new SyncDynamicGroups($id))->handle();
echo "  PHP dynamic groups {$argv[3]} done\n";
