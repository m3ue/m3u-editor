<?php

/**
 * The scrubber suite: a Channel Scrubber run over the parity provider's live streams (which
 * answer by index: playing, 404, 500, redirected, redirect loop, too slow), in PHP or as the
 * options the editor hands the Rust worker.
 *
 * Usage: DB_DATABASE=<copy> php scrubber.php setup <playlist_id> <variant>   (prints the scrubber id)
 *        DB_DATABASE=<copy> php scrubber.php php <scrubber_id>
 *        DB_DATABASE=<copy> php scrubber.php options <scrubber_id> <out.json>
 *        DB_DATABASE=<copy> php scrubber.php callback <out.json> <worker_output>
 *
 * Variants: http (parallel checks, one chunk at a time), http-throttled (one check at a time
 * under the provider throttle, chunks in parallel), ffprobe, http-loose (live channels not
 * re-enabled, failovers unprotected, a title longer than the log's column) and empty (no
 * channels to scan, in parallel).
 */

use App\Jobs\ProcessChannelScrubber;
use App\Jobs\ProcessChannelScrubberChunk;
use App\Jobs\ProcessChannelScrubberComplete;
use App\Jobs\RustWorker\ChannelsScrubbed;
use App\Models\ChannelScrubber;
use App\Models\Playlist;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

Bus::fake();
$mode = $argv[1];

if ($mode === 'setup') {
    $playlist = Playlist::findOrFail((int) $argv[2]);
    $variant = $argv[3];
    $id = $playlist->id;

    // The scan covers the live channels left: the first 600 by id (120 for ffprobe), a quarter
    // of them disabled, a few without a URL, some failover-protected
    $keep = match ($variant) {
        'ffprobe' => 120,
        'empty' => 0,
        default => 600,
    };
    DB::statement("delete from channels where playlist_id = {$id} and not is_vod and id not in (select id from channels where playlist_id = {$id} and not is_vod order by id limit {$keep})");
    DB::statement("update channels set enabled = id % 4 <> 0, last_scrubber_live = null, last_scrubbed_at = null where playlist_id = {$id}");
    DB::statement("update channels set url_custom = '', url = '' where playlist_id = {$id} and id % 97 = 0");
    if ($variant === 'http-loose') {
        DB::statement("update channels set title = repeat('Long title ', 40) || id where playlist_id = {$id} and id % 50 = 3");
    }
    DB::table('channel_failovers')->delete();
    $ids = DB::table('channels')->where('playlist_id', $id)->where('is_vod', false)->orderBy('id')->pluck('id');
    foreach ($ids->filter(fn (int $channelId): bool => $channelId % 7 === 0)->values() as $index => $failoverId) {
        DB::table('channel_failovers')->insert(['user_id' => $playlist->user_id, 'channel_id' => $ids[$index], 'channel_failover_id' => $failoverId, 'sort' => 1]);
    }

    // The provider throttle (written to the settings table: the parity base's settings lack
    // properties a GeneralSettings::save() would require)
    foreach (['enable_provider_request_delay' => $variant === 'http-throttled', 'provider_request_delay_ms' => 0, 'provider_max_concurrent_requests' => 3] as $name => $value) {
        DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => $name], ['payload' => json_encode($value), 'locked' => false]);
    }

    $scrubber = ChannelScrubber::withoutEvents(fn () => ChannelScrubber::create([
        'name' => "Parity {$variant}",
        'user_id' => $playlist->user_id,
        'playlist_id' => $id,
        'check_method' => $variant === 'ffprobe' ? 'ffprobe' : 'http',
        'probe_timeout' => 1,
        'scan_all' => true,
        'use_batching' => in_array($variant, ['http-throttled', 'empty'], true),
        'disable_dead' => $variant !== 'ffprobe',
        'enable_live' => $variant !== 'http-loose',
        'protect_failover_channels' => $variant !== 'http-loose',
    ]));

    echo $scrubber->id, "\n";
} elseif ($mode === 'php') {
    $scrubberId = (int) $argv[2];
    (new ProcessChannelScrubber($scrubberId))->handle();
    // The batch or chain it queued, run in order (a chain ends with the completion)
    $batch = Bus::dispatchedBatches()[0] ?? null;
    if ($batch !== null) {
        $jobs = $batch->jobs->all();
    } else {
        $first = collect(Bus::dispatched(ProcessChannelScrubberChunk::class))->first();
        $jobs = $first ? [$first, ...array_map('unserialize', $first->chained)] : [];
    }
    foreach ($jobs as $queued) {
        $queued->handle();
    }
    // An empty parallel scan queues its completion directly
    foreach (Bus::dispatched(ProcessChannelScrubberComplete::class) as $complete) {
        $complete->handle();
    }
    if ($batch !== null) {
        // The batch's then()
        $scrubber = ChannelScrubber::findOrFail($scrubberId);
        (new ProcessChannelScrubberComplete($scrubber->id, $scrubber->logs()->latest('id')->value('id'), $scrubber->uuid, now()))->handle();
    }
    echo '  PHP chunks=', count($jobs), ' dead=', ChannelScrubber::find($scrubberId)->dead_count, "\n";
} elseif ($mode === 'options') {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->andReturnUsing(function (string $job, array $data) use ($argv): string {
        file_put_contents($argv[3], json_encode($data, JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));
        file_put_contents($argv[3].'.options', json_encode($data['options'], JSON_THROW_ON_ERROR | JSON_UNESCAPED_SLASHES));

        return 'parity';
    });
    app()->instance(RustWorker::class, $worker);
    $job = new ProcessChannelScrubber((int) $argv[2]);
    $job->setJob(Mockery::mock(Job::class));
    $job->handle();
} elseif ($mode === 'callback') {
    $data = json_decode(file_get_contents($argv[2]), true);
    $output = file_get_contents($argv[3]);
    $result = json_decode(substr($output, strrpos($output, '{"')), true);
    $job = Mockery::mock(Job::class);
    $job->shouldReceive('delete');
    (new ChannelsScrubbed)->handle($job, ['result' => $result, 'context' => $data['context']]);
    collect(Bus::dispatched(ProcessChannelScrubberComplete::class))->first()->handle();
    echo "  Rust dead={$result['dead']} disabled={$result['disabled']} live={$result['live']}\n";
}
