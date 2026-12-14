<?php

/**
 * The media-server suite: a media server sync for Emby and Jellyfin against the api-tester's
 * parity media server (the API key `parity-{scenario}` picks the server's state), case after
 * case on the same database, checked against the goldens recorded from the editor's
 * SyncMediaServer. Each case writes the run the worker's `media-server:run` starts (the
 * integration, the sync's batch number and the clock, fixed per case as the goldens had them).
 *
 * Usage: DB_DATABASE=<copy> php media_server.php setup <provider_url>
 *        DB_DATABASE=<copy> php media_server.php cases
 *        DB_DATABASE=<copy> php media_server.php options <case> <run.json>
 *
 * "Parity Emby" syncs its selected movie and TV libraries: the base server, then (after rows
 * are TMDB-enriched, a channel disabled, a genre group trashed and a merged group named like a
 * genre) the changed server, then a flaky one whose failing series keep the stale series rows.
 * "Parity Jellyfin" syncs the whole server (the mixed library too) with primary genres only.
 */

use App\Models\MediaServerIntegration;
use Illuminate\Support\Carbon;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Str;
use Ramsey\Uuid\Uuid;

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];
$integration = fn (string $name): MediaServerIntegration => MediaServerIntegration::where('name', $name)->firstOrFail();

if ($mode === 'setup') {
    $provider = rtrim($argv[2], '/');
    $user = (int) DB::table('users')->orderBy('id')->value('id');
    Str::createUuidsUsing(fn () => Uuid::fromString('00000000-0000-4000-8000-000000000500'));
    foreach ([['Parity Emby', 'emby', ['lib-movies', 'lib-shows'], 'all'], ['Parity Jellyfin', 'jellyfin', [], 'primary']] as $index => [$name, $type, $libraries, $genres]) {
        Str::createUuidsUsing(fn () => Uuid::fromString("00000000-0000-4000-8000-00000000050{$index}"));
        $created = MediaServerIntegration::withoutEvents(fn () => MediaServerIntegration::create([
            'name' => $name, 'type' => $type, 'user_id' => $user, 'enabled' => true,
            'host' => parse_url($provider, PHP_URL_HOST), 'port' => parse_url($provider, PHP_URL_PORT), 'ssl' => false,
            'api_key' => 'parity-base',
            'import_movies' => true, 'import_series' => true, 'genre_handling' => $genres,
            'selected_library_ids' => $libraries,
            'available_libraries' => [
                ['id' => 'lib-movies', 'name' => 'Movies', 'type' => 'movies'],
                ['id' => 'lib-shows', 'name' => 'TV Shows', 'type' => 'tvshows'],
                ['id' => 'lib-mixed', 'name' => 'Home Videos', 'type' => 'mixed'],
            ],
        ]));
        $created->getOrCreatePlaylist();
    }
    Str::createUuidsNormally();

    return;
}

// [integration, scenario, seconds after the first case]
$cases = [
    'emby-base' => ['Parity Emby', 'base', 0],
    'emby-changed' => ['Parity Emby', 'changed', 86400],
    'emby-flaky' => ['Parity Emby', 'flaky', 2 * 86400],
    'jellyfin' => ['Parity Jellyfin', 'base', 3 * 86400],
    'jellyfin-again' => ['Parity Jellyfin', 'changed', 4 * 86400],
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

[$name, $scenario, $offset] = $cases[$argv[2]];
$now = Carbon::parse('2026-12-07 14:23:45')->addSeconds($offset);
Carbon::setTestNow($now);
$subject = $integration($name);
$subject->updateQuietly(['api_key' => "parity-{$scenario}"]);

// Before the changed sync: what users and TMDB do to synced rows in between
if ($argv[2] === 'emby-changed') {
    $playlist = $subject->playlist_id;
    DB::statement("update channels set info = info || '{\"related_tmdb\": [1], \"vote_count\": 40, \"cast\": \"TMDB Cast\", \"plot\": \"TMDB plot\"}'::jsonb, \"group\" = 'TMDB Genre', group_internal = 'TMDB Genre' where playlist_id = {$playlist} and id % 10 = 1");
    DB::statement("update channels set enabled = false where playlist_id = {$playlist} and id % 10 = 2");
    DB::statement("update series set metadata = metadata || '{\"related_tmdb\": [2], \"vote_count\": 9}'::jsonb, cover = 'https://image.tmdb.org/t/p/poster.jpg', genre = 'TMDB Drama' where playlist_id = {$playlist} and id % 4 = 1");
    DB::statement("update episodes set tmdb_id = 4242, cover = 'https://image.tmdb.org/t/p/still.jpg', info = info || '{\"vote_count\": 3, \"rating\": 9.1}'::jsonb where playlist_id = {$playlist} and id % 5 = 0");
    DB::statement("update groups set deleted_at = '2026-12-01 00:00:00' where playlist_id = {$playlist} and name = 'Comedy'");
    DB::table('groups')->insert(['name' => 'Western', 'name_internal' => 'Western', 'user_id' => $subject->user_id, 'playlist_id' => $playlist, 'type' => 'vod', 'is_merged' => true, 'custom' => true, 'import_batch_no' => 'parity', 'created_at' => $now, 'updated_at' => $now]);
}

// The run the worker starts: the integration, the sync's batch number (Str::orderedUuid() on the
// golden's PHP side) and the case's clock
file_put_contents($argv[3], json_encode([
    'integration_id' => $subject->id,
    'batch_no' => sprintf('00000000-0000-4000-8000-%012d', crc32($argv[2])),
    'now' => $now->format('Y-m-d\TH:i:s.uP'),
], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
