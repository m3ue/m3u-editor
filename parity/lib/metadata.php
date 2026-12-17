<?php

/**
 * Runs the editor's PHP VOD or series metadata fetch for a playlist (`vod-items-refresh` still
 * live; the rest are goldens since the fetches moved to the worker), or names the fetch
 * actions' channels and series for the worker's `playlist:metadata-plan`.
 *
 * Usage: DB_DATABASE=<copy> php metadata.php vod <playlist_id>
 *        DB_DATABASE=<copy> php metadata.php vod-items <playlist_id>
 *        DB_DATABASE=<copy> php metadata.php vod-items-refresh <playlist_id>
 *        DB_DATABASE=<copy> php metadata.php named-channels <playlist_id>
 *        DB_DATABASE=<copy> php metadata.php series <playlist_id> <overwrite:0|1> <pipeline:0|1>
 *        DB_DATABASE=<copy> php metadata.php series-items <playlist_id> <overwrite:0|1>
 *        DB_DATABASE=<copy> php metadata.php named-series <playlist_id>
 */

use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\ProcessVodChannels;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\Series;
use App\Services\XtreamService;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Bus;

require __DIR__.'/bootstrap.php';

Bus::fake();
[$_, $mode, $playlistId] = $argv;
$playlist = Playlist::findOrFail((int) $playlistId);

/**
 * The fetch actions' channels: 40 movies in id order past the suites' windows (some fetched
 * already, some due, half without a year) and one live channel.
 *
 * @return array<int>
 */
/**
 * The series fetch actions' series: 40 in id order across the end of the suite's fourth window
 * (fetched and due ones, some disabled).
 *
 * @return array<int>
 */
$namedSeries = fn (): array => Series::query()->where('playlist_id', $playlist->id)->orderBy('id')->offset(130)->limit(40)->pluck('id')->all();

$namedChannels = fn (): array => [
    ...Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', true)->whereNotNull('source_id')->orderBy('id')->offset(700)->limit(40)->pluck('id')->all(),
    Channel::query()->where('playlist_id', $playlist->id)->where('is_vod', false)->orderBy('id')->value('id'),
];

if ($mode === 'vod') {
    (new ProcessVodChannels(playlist: $playlist))->handle(app(XtreamService::class));
    $jobs = Bus::dispatchedBatches()[0]?->jobs?->all() ?? [];
    $failed = 0;
    foreach ($jobs as $job) {
        try {
            $job->handle(app(XtreamService::class));
        } catch (Throwable) {
            // The batch is cancelled: the remaining chunks return
            $failed++;
            break;
        }
    }
    echo '  PHP vod metadata chunks='.count($jobs)." failed_chunks={$failed}\n";
} elseif ($mode === 'vod-items') {
    // One ProcessVodChannels job per channel, as the fetch actions queue them
    foreach ($namedChannels() as $channelId) {
        (new ProcessVodChannels(channel: Channel::findOrFail($channelId)))->handle(app(XtreamService::class));
    }
    echo '  PHP vod metadata items='.count($namedChannels())."\n";
} elseif ($mode === 'vod-items-refresh') {
    // Overwrite Existing Metadata: what the chunk job ran per channel, had it passed the flag
    $xtream = app(XtreamService::class)->init(playlist: $playlist, retryLimit: 5);
    foreach ($namedChannels() as $channelId) {
        Channel::findOrFail($channelId)->fetchMetadata($xtream, refresh: true, skipTmdb: true);
    }
    echo '  PHP vod metadata refreshed items='.count($namedChannels())."\n";
} elseif ($mode === 'named-channels') {
    // The worker's playlist:metadata-plan takes them
    echo implode(',', $namedChannels()), "\n";
} elseif ($mode === 'named-series') {
    echo implode(',', $namedSeries()), "\n";
} elseif ($mode === 'series-items') {
    // One ProcessM3uImportSeriesEpisodes job per series, as the fetch actions queue them
    foreach ($namedSeries() as $seriesId) {
        try {
            (new ProcessM3uImportSeriesEpisodes(playlistSeries: Series::findOrFail($seriesId), overwrite_existing: (bool) $argv[3]))->handle(app(GeneralSettings::class));
        } catch (Throwable $e) {
            echo '  PHP series failed: '.substr($e->getMessage(), 0, 120)."\n";
            break;
        }
    }
    echo '  PHP series metadata items='.count($namedSeries())."\n";
} elseif ($mode === 'series') {
    $overwrite = (bool) $argv[3];
    $pipeline = (bool) $argv[4];
    $total = ProcessM3uImportSeriesEpisodes::eligibleSeriesQuery($playlist->user_id, $playlist->id, $overwrite)->count();
    $after = 0;
    for ($offset = 0; $offset < $total; $offset += ProcessM3uImportSeriesEpisodes::BATCH_SIZE) {
        $batch = ProcessM3uImportSeriesEpisodes::planBatches($playlist->user_id, $playlist->id, $overwrite, $after, 1)->first();
        if ($batch === null) {
            break;
        }
        try {
            (new ProcessM3uImportSeriesEpisodes(
                notify: false,
                playlist_id: $playlist->id,
                overwrite_existing: $overwrite,
                user_id: $playlist->user_id,
                sync_stream_files: false,
                batchOffset: $offset,
                totalBatches: 1,
                currentBatch: 1,
                syncRunId: $pipeline ? 1 : null,
                batchAfterId: $after,
            ))->handle(app(GeneralSettings::class));
        } catch (Throwable $e) {
            echo '  PHP batch failed: '.substr($e->getMessage(), 0, 120)."\n";
            break;
        }
        $after = $batch->last();
    }
    echo "  PHP series metadata total={$total}\n";
}
