<?php

/**
 * The opt-in hand-off of ProcessVodChannels' metadata chunks to the Rust worker, and the
 * callback it queues back. The Rust side's fetches are checked against the PHP jobs by the
 * recorded parity runs against a fake Xtream panel.
 */

use App\Jobs\ProcessVodChannels;
use App\Jobs\ProcessVodChannelsChunk;
use App\Jobs\ProcessVodChannelsComplete;
use App\Jobs\RustWorker\VodMetadataFetched;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\XtreamService;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'xtream' => true,
        'xtream_config' => ['url' => 'http://provider.test', 'username' => 'user', 'password' => 'pass'],
    ]));
    $this->channels = Channel::factory()->count(3)->for($this->playlist)->sequence(
        ['source_id' => '41'],
        ['source_id' => '42'],
        ['source_id' => '43'],
    )->create([
        'user_id' => $this->user->id,
        'is_vod' => true,
        'enabled' => true,
        'last_metadata_fetch' => null,
    ]);
    $this->callback = function (array $result): void {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        (new VodMetadataFetched)->handle($job, [
            'playlist_id' => $this->playlist->id,
            'stage' => 'completed',
            'result' => $result + ['attempted' => 3, 'failed' => 1, 'total_chunks' => 1, 'failed_chunks' => 0, 'cooldown_started' => false, 'promoted_url' => null, 'release_dates' => []],
            'context' => ['sync_run_id' => 7],
        ]);
    };
});

it('hands the metadata chunks to the Rust worker instead of a batch', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('fetchVodMetadata')->once()->withArgs(
            fn (Playlist $playlist, array $chunks, array $context): bool => $chunks === [$this->channels->pluck('id')->sort()->values()->all()]
                && $context === ['sync_run_id' => 9]
        );
    });

    (new ProcessVodChannels(playlist: $this->playlist, syncRunId: 9))->handle(app(XtreamService::class));

    Bus::assertNothingBatched();
});

it('keeps the PHP batch when a completion job must follow', function () {
    $this->mock(RustWorker::class, fn ($mock) => $mock->shouldReceive('isEnabled')->andReturnTrue());

    (new ProcessVodChannels(playlist: $this->playlist, completionJob: new ProcessVodChannelsChunk($this->playlist, [], 0, 1)))->handle(app(XtreamService::class));

    Bus::assertBatched(fn ($batch): bool => $batch->jobs->count() === 1);
});

it('sends the resolved provider connection and cooldown state', function () {
    $xtream = app(XtreamService::class)->init(playlist: $this->playlist, retryLimit: 5);

    expect($xtream->rustConnection())->toMatchArray([
        'server' => 'http://provider.test',
        'username' => 'user',
        'password' => 'pass',
        'retry_limit' => 5,
        'verify_tls' => true,
    ])->and($xtream->isRateLimited())->toBeFalse();
});

it('sets release-date years and runs ProcessVodChannelsComplete with the counts', function () {
    $channel = $this->channels->first();
    $channel->updateQuietly(['year' => null]);

    ($this->callback)(['release_dates' => [(string) $channel->id => 'May 31, 2019']]);

    expect($channel->fresh()->year)->toBe(2019);
    Bus::assertDispatched(ProcessVodChannelsComplete::class, fn (ProcessVodChannelsComplete $job): bool => $job->syncRunId === 7
        && $job->metadataAttempted === 3
        && $job->metadataFailed === 1);
});

it('records the cooldown and warns about the chunk a rate limit stopped', function () {
    ($this->callback)(['cooldown_started' => true, 'failed_chunks' => 1, 'total_chunks' => 4]);

    expect(app(XtreamService::class)->init(playlist: $this->playlist)->isRateLimited())->toBeTrue();
    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), '1 of 4 VOD chunk(s) failed'));
});

it('promotes the fallback URL that answered', function () {
    $this->playlist->updateQuietly(['xtream_fallback_urls' => ['http://backup.test']]);

    ($this->callback)(['promoted_url' => 'http://backup.test']);

    expect($this->playlist->fresh()->xtream_config['url'])->toBe('http://backup.test');
});
