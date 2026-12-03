<?php

/**
 * Runs the editor's PHP VOD or series metadata fetch for a playlist, or feeds the Rust worker's
 * VOD result to its callback (which parses release years in PHP).
 *
 * Usage: DB_DATABASE=<copy> php metadata.php vod <playlist_id>
 *        DB_DATABASE=<copy> php metadata.php vod-callback <playlist_id> <worker_output>
 *        DB_DATABASE=<copy> php metadata.php series <playlist_id> <overwrite:0|1> <pipeline:0|1>
 */

use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\ProcessVodChannels;
use App\Jobs\RustWorker\VodMetadataFetched;
use App\Models\Playlist;
use App\Services\XtreamService;
use App\Settings\GeneralSettings;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;

require __DIR__.'/bootstrap.php';

Bus::fake();
[$_, $mode, $playlistId] = $argv;
$playlist = Playlist::findOrFail((int) $playlistId);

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
} elseif ($mode === 'vod-callback') {
    $output = file_get_contents($argv[3]);
    $result = json_decode(substr($output, strpos($output, '{')), true);
    $job = Mockery::mock(Job::class);
    $job->shouldReceive('delete');
    (new VodMetadataFetched)->handle($job, ['playlist_id' => $playlist->id, 'stage' => 'completed', 'result' => $result, 'context' => ['sync_run_id' => null]]);
    echo "  Rust vod metadata attempted={$result['attempted']} failed={$result['failed']} failed_chunks={$result['failed_chunks']}\n";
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
