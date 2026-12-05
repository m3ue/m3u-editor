<?php

use App\Jobs\QueueEpisodePrefetch;
use App\Jobs\RustWorker\EpisodePlaybackRequested;
use App\Models\Episode;
use App\Services\SeriesFailoverLinker;
use App\Settings\GeneralSettings;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;

function rustWorkerPlaybackQueueJob(): Job
{
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete')->once();

    return $queueJob;
}

it('repairs the failover links of an episode the Rust app streamed', function () {
    Bus::fake();
    $episode = Episode::factory()->create();
    $linker = Mockery::mock(SeriesFailoverLinker::class);
    $linker->shouldReceive('repairEpisode')->once()->withArgs(fn (Episode $repaired): bool => $repaired->is($episode));
    app()->instance(SeriesFailoverLinker::class, $linker);

    (new EpisodePlaybackRequested)->handle(rustWorkerPlaybackQueueJob(), ['action' => 'repair_failovers', 'episode_id' => $episode->id]);
});

it('prefetches the next episodes when the playlist prefetches', function () {
    Bus::fake();
    $episode = Episode::factory()->create();
    $episode->playlist->update(['cache_prefetch_episodes' => 2]);
    app(GeneralSettings::class)->fill(['enable_cache' => true])->save();

    (new EpisodePlaybackRequested)->handle(rustWorkerPlaybackQueueJob(), ['action' => 'prefetch', 'episode_id' => $episode->id]);

    Bus::assertDispatched(QueueEpisodePrefetch::class);
});

it('only deletes the job when the episode is gone', function () {
    Bus::fake();
    $linker = Mockery::mock(SeriesFailoverLinker::class);
    $linker->shouldNotReceive('repairEpisode');
    app()->instance(SeriesFailoverLinker::class, $linker);

    (new EpisodePlaybackRequested)->handle(rustWorkerPlaybackQueueJob(), ['action' => 'repair_failovers', 'episode_id' => 999999]);

    Bus::assertNothingDispatched();
});
