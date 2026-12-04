<?php

/**
 * The media-library suite: SyncMediaServer for Plex, local media and WebDAV, case after case on
 * the same database, in PHP or as the options the editor hands the Rust worker (and its
 * MediaServerSynced callback). Plex and WebDAV are the api-tester's parity servers (the Plex
 * token `parity-{scenario}`, the WebDAV password the scenario); the local library is the WebDAV
 * tree written to disk under PARITY_MEDIA_DIR. The clock and the batch number are fixed per case.
 *
 * Usage: DB_DATABASE=<copy> php media_library.php setup <provider_url> <media_dir>
 *        DB_DATABASE=<copy> php media_library.php cases
 *        DB_DATABASE=<copy> php media_library.php tree <case> <provider_url> <media_dir>
 *        DB_DATABASE=<copy> php media_library.php php <case>
 *        DB_DATABASE=<copy> php media_library.php options <case> <out.json>
 *        DB_DATABASE=<copy> php media_library.php callback <out.json> <worker_output>
 *
 * "Parity Plex" syncs its selected movie and TV sections (a second movie section and a music
 * one left out): the base server, the changed one, then a flaky one whose failing show keeps its
 * stale rows; "Parity Plex All" syncs every section with primary genres. "Parity Local" scans
 * a movie, a TV and a "both" folder (recursively); "Parity WebDAV" the same folders over WebDAV;
 * "Parity WebDAV Torrent" a torrent-named movie and TV tree with the torrent parser.
 */

use App\Jobs\RustWorker\MediaServerSynced;
use App\Jobs\SyncMediaServer;
use App\Models\MediaServerIntegration;
use App\Services\MediaServerService;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Carbon;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\File;
use Illuminate\Support\Str;
use Ramsey\Uuid\Uuid;

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];
$integration = fn (string $name): MediaServerIntegration => MediaServerIntegration::where('name', $name)->firstOrFail();

// [integration, server scenario (Plex token, WebDAV password, local tree), seconds after the first case]
$cases = [
    'plex-base' => ['Parity Plex', 'base', 0],
    'plex-changed' => ['Parity Plex', 'changed', 3600],
    'plex-flaky' => ['Parity Plex', 'flaky', 7200],
    'plex-all' => ['Parity Plex All', 'base', 10800],
    // The first movie section's listing fails: the whole sync fails and keeps every row
    'plex-down' => ['Parity Plex', 'down', 12600],
    'local-base' => ['Parity Local', 'base', 14400],
    'local-changed' => ['Parity Local', 'changed', 18000],
    'webdav-base' => ['Parity WebDAV', 'base', 21600],
    'webdav-changed' => ['Parity WebDAV', 'changed', 25200],
    'torrent-base' => ['Parity WebDAV Torrent', 'base', 28800],
    'torrent-changed' => ['Parity WebDAV Torrent', 'changed', 32400],
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

if ($mode === 'setup') {
    $provider = rtrim($argv[2], '/');
    $media = rtrim($argv[3], '/');
    $user = (int) DB::table('users')->orderBy('id')->value('id');
    $server = ['host' => parse_url($provider, PHP_URL_HOST), 'port' => parse_url($provider, PHP_URL_PORT), 'ssl' => false];
    $integrations = [
        ['Parity Plex', 'plex', $server + [
            'api_key' => 'parity-base', 'genre_handling' => 'all', 'selected_library_ids' => ['1', '2'],
            'available_libraries' => [
                ['id' => '1', 'name' => 'Movies', 'type' => 'movies'],
                ['id' => '2', 'name' => 'TV Shows', 'type' => 'tvshows'],
                ['id' => '3', 'name' => 'Kids Movies', 'type' => 'movies'],
            ],
        ]],
        ['Parity Plex All', 'plex', $server + ['api_key' => 'parity-base', 'genre_handling' => 'primary']],
        ['Parity Local', 'local', [
            'genre_handling' => 'all', 'scan_recursive' => true,
            'local_media_paths' => [
                ['path' => "{$media}/Movies", 'name' => 'Films', 'type' => 'movies'],
                ['path' => "{$media}/TV/", 'type' => 'tvshows'],
                ['path' => "{$media}/Mixed", 'name' => 'Mixed', 'type' => 'both'],
                ['path' => "{$media}/Missing", 'name' => 'Missing', 'type' => 'movies'],
            ],
        ]],
        ['Parity WebDAV', 'webdav', $server + [
            'genre_handling' => 'all', 'scan_recursive' => true, 'webdav_username' => 'parity', 'webdav_password' => 'base',
            'local_media_paths' => [
                ['path' => 'Movies', 'name' => 'Films', 'type' => 'movies'],
                ['path' => '/TV', 'type' => 'tvshows'],
                ['path' => 'Mixed/', 'name' => 'Mixed', 'type' => 'both'],
            ],
        ]],
        ['Parity WebDAV Torrent', 'webdav', $server + [
            'genre_handling' => 'primary', 'scan_recursive' => true, 'use_torrent_parser' => true,
            'webdav_username' => 'parity', 'webdav_password' => 'base',
            'local_media_paths' => [
                ['path' => 'TorrentMovies', 'name' => 'Torrent Films', 'type' => 'movies'],
                ['path' => 'Torrent', 'name' => 'Torrent TV', 'type' => 'tvshows'],
            ],
        ]],
    ];
    foreach ($integrations as $index => [$name, $type, $attributes]) {
        Str::createUuidsUsing(fn () => Uuid::fromString(sprintf('00000000-0000-4000-8000-%012d', 600 + $index)));
        $created = MediaServerIntegration::withoutEvents(fn () => MediaServerIntegration::create([
            'name' => $name, 'type' => $type, 'user_id' => $user, 'enabled' => true,
            'import_movies' => true, 'import_series' => true, ...$attributes,
        ]));
        $created->getOrCreatePlaylist();
    }
    Str::createUuidsNormally();
    echo '  setup: ', count($integrations), " integrations\n";

    return;
}

if ($mode === 'tree') {
    // The local library: the WebDAV tree of the case's scenario, written to disk
    [$name, $scenario] = $cases[$argv[2]];
    if (! str_starts_with($argv[2], 'local-')) {
        return;
    }
    $media = rtrim($argv[4], '/');
    File::deleteDirectory($media);
    foreach (json_decode(file_get_contents(rtrim($argv[3], '/')."/parity/webdav-tree/{$scenario}"), true) as $file) {
        $path = "{$media}/{$file['path']}";
        File::ensureDirectoryExists(dirname($path));
        file_put_contents($path, str_repeat("\0", $file['size']));
    }

    return;
}

if ($mode === 'callback') {
    $data = json_decode(file_get_contents($argv[2]), true);
    $options = json_decode(file_get_contents($argv[2].'.options'), true);
    Carbon::setTestNow(Carbon::parse($options['now'])->setTimezone(config('app.timezone')));
    $output = file_get_contents($argv[3]);
    $at = strrpos($output, '{"stats"');
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete');
    if ($at === false) {
        (new MediaServerSynced)->failed($queueJob, ['result' => ['message' => trim($output)], 'context' => $data['context']]);
        echo "  Rust failed\n";

        return;
    }
    $result = json_decode(strtok(substr($output, $at), "\n"), true);
    (new MediaServerSynced)->handle($queueJob, ['result' => $result, 'context' => $data['context']]);
    echo '  Rust movies=', $result['stats']['movies_synced'], ' series=', $result['stats']['series_synced'], ' episodes=', $result['stats']['episodes_synced'], ' errors=', count($result['stats']['errors']), "\n";

    return;
}

[$name, $scenario, $offset] = $cases[$argv[2]];
$now = Carbon::parse('2026-12-08 09:15:30')->addSeconds($offset);
Carbon::setTestNow($now);
$subject = $integration($name);
match ($subject->type) {
    'plex' => $subject->updateQuietly(['api_key' => "parity-{$scenario}"]),
    'webdav' => $subject->updateQuietly(['webdav_password' => $scenario]),
    default => null,
};

// Before the changed local sync: rows the user created, which no sync removes
if ($argv[2] === 'local-changed') {
    $playlist = $subject->playlist_id;
    $user = $subject->user_id;
    DB::table('channels')->insert(['title' => 'My Movie', 'name' => 'My Movie', 'url' => 'http://mine.test/movie.mkv', 'is_vod' => true, 'is_custom' => true, 'enabled' => true, 'user_id' => $user, 'playlist_id' => $playlist, 'import_batch_no' => 'mine', 'created_at' => $now, 'updated_at' => $now]);
    $series = DB::table('series')->insertGetId(['name' => 'My Show', 'is_custom' => true, 'enabled' => true, 'new' => false, 'import_batch_no' => 'mine', 'user_id' => $user, 'playlist_id' => $playlist, 'created_at' => $now, 'updated_at' => $now]);
    $season = DB::table('seasons')->insertGetId(['name' => 'Season 1', 'season_number' => 1, 'is_custom' => true, 'import_batch_no' => 'mine', 'user_id' => $user, 'playlist_id' => $playlist, 'series_id' => $series]);
    DB::table('episodes')->insert(['title' => 'My Episode', 'season' => 1, 'episode_num' => 1, 'import_batch_no' => 'mine', 'user_id' => $user, 'playlist_id' => $playlist, 'series_id' => $series, 'season_id' => $season, 'is_custom' => true, 'url' => 'http://mine.test/episode.mkv']);
}

// Str::orderedUuid() (the batch number) is the same on both sides
Str::createUuidsUsing(fn () => Uuid::fromString(sprintf('00000000-0000-4000-8000-%012d', crc32($argv[2]))));
$job = new SyncMediaServer($subject->id);
Str::createUuidsNormally();

if ($mode === 'php') {
    // SyncMediaServer::handle() as it ran before every library type went to the worker: the
    // same checks, then the PHP library sync (recorded before that sync was removed)
    Str::createUuidsUsing(fn () => Uuid::fromString(sprintf('00000000-0000-4000-8000-%012d', crc32($argv[2]))));
    $job = new class($subject->id) extends SyncMediaServer
    {
        public function runPhp(): void
        {
            $integration = MediaServerIntegration::findOrFail($this->integrationId);
            $integration->update(['status' => 'processing', 'progress' => 0, 'movie_progress' => 0, 'series_progress' => 0]);
            try {
                $playlist = $this->ensurePlaylist($integration);
                $service = MediaServerService::make($integration);
                $connectionTest = $service->testConnection();
                if (! $connectionTest['success']) {
                    throw new Exception('Connection failed: '.$connectionTest['message']);
                }
                $this->validateSelectedLibraries($integration, $service);
                $integration->update(['progress' => 10]);
                if ($integration->import_movies) {
                    $this->syncMovies($integration, $playlist, $service);
                    if ($this->syncTargetDeleted) {
                        return;
                    }
                    $integration->update(['progress' => 50]);
                }
                if ($integration->import_series) {
                    $this->syncSeries($integration, $playlist, $service);
                    if ($this->syncTargetDeleted) {
                        return;
                    }
                }
                $this->cleanupStaleRecords($integration, $playlist);
                $this->completed($integration, $playlist, $service);
            } catch (Throwable $e) {
                if (isset($playlist) && $this->syncTargetWasDeleted($playlist)) {
                    return;
                }
                $this->stats['errors'][] = $e->getMessage();
                $this->syncFailed($integration, $playlist ?? null, $e->getMessage(), $e->getTraceAsString());
            }
        }
    };
    Str::createUuidsNormally();
    $job->runPhp();
    $stats = $subject->fresh()->sync_stats ?? [];
    echo '  PHP movies=', $stats['movies_synced'] ?? '-', ' series=', $stats['series_synced'] ?? '-', ' episodes=', $stats['episodes_synced'] ?? '-', ' errors=', count($stats['errors'] ?? []), "\n";
} elseif ($mode === 'options') {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $name, array $data) use ($argv, $now): string {
        file_put_contents($argv[3], json_encode($data, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
        $options = $data['options'] + ['now' => $now->format('Y-m-d\TH:i:s.uP')];
        file_put_contents($argv[3].'.options', json_encode($options, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $job->setJob(Mockery::mock(Job::class));
    $job->handle();
}
