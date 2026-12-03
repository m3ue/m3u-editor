<?php

/**
 * The xtream-account suite: provider account calls outside an import (UpdateXtreamStats,
 * RefreshPlaylistProfiles, SyncXtreamSeries), in PHP or as the job the editor hands the Rust
 * worker, then the worker's callback.
 *
 * Usage: DB_DATABASE=<copy> php xtream_account.php setup <playlist_id>
 *        DB_DATABASE=<copy> php xtream_account.php php <playlist_id> <case>
 *        DB_DATABASE=<copy> php xtream_account.php options <playlist_id> <case> <out.json>
 *        DB_DATABASE=<copy> php xtream_account.php callback <out.json> <worker_output>
 *
 * Cases: stats, profiles, series-selected, series-all, series-rate-limited, dns (the playlist's URLs: the provider,
 * a refused port and a 404 path; the cached results printed, timings and connection error text
 * left out). The series cases print the series
 * whose episodes they queue.
 */

use App\Jobs\CheckXtreamDnsHealth;
use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\RefreshPlaylistProfiles;
use App\Jobs\RustWorker\PlaylistProfilesRefreshed;
use App\Jobs\RustWorker\XtreamDnsHealthChecked;
use App\Jobs\RustWorker\XtreamSeriesSynced;
use App\Jobs\RustWorker\XtreamStatsFetched;
use App\Jobs\SyncXtreamSeries;
use App\Jobs\UpdateXtreamStats;
use App\Models\Playlist;
use App\Services\RustWorker;
use App\Services\XtreamService;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];

if ($mode === 'setup') {
    $playlist = Playlist::findOrFail((int) $argv[2]);
    // Two profiles on other scenarios' accounts, one with its streams set by the user, and one
    // whose credentials the provider rejects
    $playlist->updateQuietly(['profiles_enabled' => true]);
    foreach ([['changed', 0], ['faulty', 3], ['nope', 0]] as $index => [$password, $maxStreams]) {
        DB::table('playlist_profiles')->insert([
            'playlist_id' => $playlist->id,
            'user_id' => $playlist->user_id,
            'name' => "Profile {$index}",
            'username' => 'parity',
            'password' => $password,
            'max_streams' => $maxStreams,
            'priority' => $index,
            'enabled' => true,
            'is_primary' => $index === 0,
            'created_at' => now(),
            'updated_at' => now(),
        ]);
    }
    // URLs for the health check: one refusing connections, one answering 404
    $playlist->updateQuietly(['xtream_fallback_urls' => ['http://127.0.0.1:9', rtrim($playlist->xtream_config['url'], '/').'/nope/']]);
    // Series the import will create again: every fifth one of the first category
    DB::statement("delete from series where playlist_id = {$playlist->id} and source_category_id = 2001 and (id % 5 = 0 or source_series_id in (300012, 300024))");

    return;
}

$job = function (Playlist $playlist, string $case): object {
    return match ($case) {
        'stats' => new UpdateXtreamStats($playlist),
        'dns' => new CheckXtreamDnsHealth($playlist->id),
        'profiles' => new RefreshPlaylistProfiles(playlistId: $playlist->id),
        // Existing and removed series of category 2001, one the provider doesn't have, and one
        // that isn't an id at all
        'series-selected' => new SyncXtreamSeries(
            playlist: $playlist->id,
            catId: 2001,
            catName: 'Shows | Drama',
            series: [...DB::table('series')->where('playlist_id', $playlist->id)->where('source_category_id', 2001)->orderBy('id')->limit(6)->pluck('source_series_id')->all(), 300012, 300024, 300036, 999999, 'abc'],
        ),
        'series-all' => new SyncXtreamSeries(playlist: $playlist->id, catId: 2001, catName: 'Shows | Drama', series: [], importAll: true),
        // The "limited" account answers 429 for series 300024: the batch stops there
        'series-rate-limited' => (function () use ($playlist): SyncXtreamSeries {
            $playlist->updateQuietly(['xtream_config' => [...$playlist->xtream_config, 'password' => 'limited']]);

            return new SyncXtreamSeries(playlist: $playlist->id, catId: 2001, catName: 'Shows | Drama', series: [300006, 300012, 300024, 300036, 300048]);
        })(),
    };
};

$printHealth = function (int $playlistId): void {
    foreach (Cache::get("xtream_dns_health:{$playlistId}", []) as $check) {
        $error = str_starts_with((string) $check['error'], 'HTTP ') ? $check['error'] : ($check['error'] === null ? 'none' : 'connection error');
        echo 'dns ', $check['url'], ' ', var_export($check['reachable'], true), ' ', var_export($check['is_primary'], true), " {$error}\n";
    }
};

$printQueued = function (): void {
    $ids = collect(Bus::dispatched(ProcessM3uImportSeriesEpisodes::class))->map(fn ($queued) => $queued->playlistSeries?->source_series_id)->all();
    echo '  episodes queued for ', count($ids), ' series: ', md5(implode(',', $ids)), "\n";
};

if ($mode === 'php') {
    $playlist = Playlist::findOrFail((int) $argv[2]);
    $queued = $job($playlist, $argv[3]);
    $queued instanceof UpdateXtreamStats ? $queued->handle() : ($queued instanceof SyncXtreamSeries ? $queued->handle(app(XtreamService::class)) : $queued->handle());
    if (str_starts_with($argv[3], 'series')) {
        $printQueued();
    }
    if ($argv[3] === 'dns') {
        $printHealth($playlist->id);
    }
} elseif ($mode === 'options') {
    $playlist = Playlist::findOrFail((int) $argv[2]);
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $name, array $data) use ($argv): string {
        file_put_contents($argv[4], json_encode(['job' => $name, 'data' => $data], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
        if (isset($data['options'])) {
            file_put_contents($argv[4].'.options', json_encode($data['options'], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
        }

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $queued = $job($playlist, $argv[3]);
    $queued->setJob(Mockery::mock(Job::class));
    $queued instanceof SyncXtreamSeries ? $queued->handle(app(XtreamService::class)) : $queued->handle();
} elseif ($mode === 'callback') {
    $pushed = json_decode(file_get_contents($argv[2]), true);
    $output = file_get_contents($argv[3]);
    // The command's last line: an object, or the DNS checks' list
    $result = json_decode(trim($output), true) ?? json_decode(substr($output, strpos($output, '{')), true);
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete');
    $context = $pushed['data']['context'] ?? [];
    match ($pushed['job']) {
        'xtream.stats' => (new XtreamStatsFetched)->handle($queueJob, ['result' => $result, 'context' => $context]),
        'xtream.refresh-profiles' => (new PlaylistProfilesRefreshed)->handle($queueJob, ['result' => $result, 'context' => $context]),
        'xtream.sync-series' => (new XtreamSeriesSynced)->handle($queueJob, ['result' => $result, 'context' => $context]),
        'xtream.dns-health' => (new XtreamDnsHealthChecked)->handle($queueJob, ['result' => $result, 'context' => ['playlist_id' => $pushed['data']['playlist_id']]]),
    };
    if ($pushed['job'] === 'xtream.dns-health') {
        $printHealth($pushed['data']['playlist_id']);
    }
    if ($pushed['job'] === 'xtream.sync-series') {
        $printQueued();
    }
}
