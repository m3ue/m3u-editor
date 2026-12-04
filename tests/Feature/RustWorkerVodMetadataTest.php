<?php

/**
 * ProcessVodChannels' hand-off to the Rust worker (a playlist's due movies, or named channels),
 * and the callback it queues back. The Rust side's fetches are checked against the PHP jobs by the
 * recorded parity runs against a fake Xtream panel.
 */

use App\Jobs\FetchTmdbIds;
use App\Jobs\ProcessVodChannels;
use App\Jobs\ProcessVodChannelsComplete;
use App\Jobs\RustWorker\VodMetadataFetched;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\XtreamService;
use App\Settings\GeneralSettings;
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

it('hands the playlist due movies to the Rust worker in chunks', function () {
    $worker = app(RustWorker::class);

    (new ProcessVodChannels(playlist: $this->playlist, syncRunId: 9))->handle($worker);

    expect($worker->pushed)->toHaveCount(1)
        ->and($worker->pushed[0]['job'])->toBe('playlist.fetch-vod-metadata')
        ->and($worker->pushed[0]['data']['options']['chunks'])->toBe([$this->channels->pluck('id')->sort()->values()->all()])
        ->and($worker->pushed[0]['data']['options']['items'])->toBeFalse()
        ->and($worker->pushed[0]['data']['options']['refresh'])->toBeFalse()
        ->and($worker->pushed[0]['data']['context'])->toBe(['sync_run_id' => 9])
        ->and((int) $this->playlist->fresh()->vod_progress)->toBe(0);
});

it('finishes straight away when no movie is due', function () {
    Channel::query()->whereKey($this->channels->modelKeys())->update(['last_metadata_fetch' => now()]);
    $worker = app(RustWorker::class);

    (new ProcessVodChannels(playlist: $this->playlist, syncRunId: 9))->handle($worker);

    expect($worker->pushed)->toBe([]);
    Bus::assertDispatched(ProcessVodChannelsComplete::class, fn (ProcessVodChannelsComplete $job): bool => $job->syncRunId === 9);
});

it('fetches every enabled movie again when overwriting existing metadata', function () {
    Channel::query()->whereKey($this->channels->modelKeys())->update(['last_metadata_fetch' => now()]);
    $worker = app(RustWorker::class);

    (new ProcessVodChannels(playlist: $this->playlist, force: true))->handle($worker);

    expect($worker->pushed)->toHaveCount(1)
        ->and($worker->pushed[0]['data']['options']['chunks'])->toBe([$this->channels->pluck('id')->sort()->values()->all()])
        ->and($worker->pushed[0]['data']['options']['refresh'])->toBeTrue();
});

it('fetches named channels again only when overwriting existing metadata', function (bool $force) {
    $worker = app(RustWorker::class);

    (new ProcessVodChannels(force: $force, channelIds: $this->channels->modelKeys()))->handle($worker);

    expect($worker->pushed)->toHaveCount(1)
        ->and($worker->pushed[0]['data']['options']['items'])->toBeTrue()
        ->and($worker->pushed[0]['data']['options']['refresh'])->toBe($force);
})->with([true, false]);

it('hands named channels over in one run per playlist, skipping non-Xtream playlists', function () {
    $other = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'xtream' => true,
        'xtream_config' => ['url' => 'http://other.test', 'username' => 'u', 'password' => 'p'],
    ]));
    $m3u = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create(['xtream' => false]));
    $otherChannel = Channel::factory()->for($other)->create(['user_id' => $this->user->id, 'is_vod' => true, 'source_id' => '50']);
    $m3uChannel = Channel::factory()->for($m3u)->create(['user_id' => $this->user->id, 'is_vod' => true, 'source_id' => '60']);
    $worker = app(RustWorker::class);

    (new ProcessVodChannels(channelIds: [$m3uChannel->id, $otherChannel->id, ...$this->channels->modelKeys()]))->handle($worker);

    expect(collect($worker->pushed)->map(fn (array $pushed): array => [$pushed['data']['options']['playlist_id'], $pushed['data']['context']['channel_ids'], $pushed['data']['options']['items']])->all())
        ->toBe([
            [$this->playlist->id, $this->channels->pluck('id')->sort()->values()->all(), true],
            [$other->id, [$otherChannel->id], true],
        ]);
});

it('hands a single channel over as a named channel', function () {
    $channel = $this->channels->first();
    $worker = app(RustWorker::class);

    (new ProcessVodChannels(channel: $channel))->handle($worker);

    expect($worker->pushed)->toHaveCount(1)
        ->and($worker->pushed[0]['data']['context'])->toBe(['sync_run_id' => null, 'items' => true, 'notify_user_id' => $this->user->id, 'channel_ids' => [$channel->id]]);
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

it('sends named channels as one run without playlist progress', function () {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $name === 'playlist.fetch-vod-metadata'
        && $data['options']['items'] === true
        && $data['options']['chunks'] === [$this->channels->pluck('id')->sort()->values()->all()]
        && $data['context'] === ['sync_run_id' => null, 'items' => true, 'notify_user_id' => $this->user->id, 'channel_ids' => $this->channels->pluck('id')->sort()->values()->all()])
        ->andReturn('id');

    $worker->fetchVodMetadataItems($this->playlist, $this->channels->pluck('id')->reverse()->all(), $this->user->id);
});

describe('named channels', function () {
    beforeEach(function () {
        $this->itemsCallback = function (array $channelIds, array $result): void {
            $job = Mockery::mock(QueueJob::class);
            $job->shouldReceive('delete')->once();

            (new VodMetadataFetched)->handle($job, [
                'playlist_id' => $this->playlist->id,
                'stage' => 'completed',
                'result' => $result + ['attempted' => count($channelIds), 'failed' => 0, 'total_chunks' => 1, 'failed_chunks' => 0, 'cooldown_started' => false, 'promoted_url' => null, 'release_dates' => []],
                'context' => ['sync_run_id' => null, 'items' => true, 'notify_user_id' => $this->user->id, 'channel_ids' => $channelIds],
            ]);
        };
    });

    it('notifies about a single channel and looks its TMDB id up without finishing a playlist run', function () {
        GeneralSettings::fake(['tmdb_auto_lookup_on_import' => true]);
        $channel = $this->channels->first();

        ($this->itemsCallback)([$channel->id], ['succeeded_ids' => [$channel->id]]);

        Bus::assertNotDispatched(ProcessVodChannelsComplete::class);
        Bus::assertDispatched(FetchTmdbIds::class, fn (FetchTmdbIds $job): bool => $job->vodChannelIds === [$channel->id]);
        Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Successfully processed VOD data for channel: '.$channel->name));
    });

    it('summarizes several channels and skips TMDB for disabled ones', function () {
        GeneralSettings::fake(['tmdb_auto_lookup_on_import' => true]);
        [$first, $second, $third] = $this->channels->all();
        $third->updateQuietly(['enabled' => false]);

        ($this->itemsCallback)([$first->id, $second->id, $third->id], ['succeeded_ids' => [$first->id, $third->id]]);

        Bus::assertDispatched(FetchTmdbIds::class, fn (FetchTmdbIds $job): bool => $job->vodChannelIds === [$first->id]);
        Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Processed VOD data for 3 channels.'));
    });

    it('reports a rate limit as an error', function () {
        GeneralSettings::fake(['tmdb_auto_lookup_on_import' => false]);

        ($this->itemsCallback)($this->channels->pluck('id')->all(), ['succeeded_ids' => [], 'failed_chunks' => 1, 'cooldown_started' => true]);

        Bus::assertNotDispatched(FetchTmdbIds::class);
        expect(app(XtreamService::class)->init(playlist: $this->playlist)->isRateLimited())->toBeTrue();
        Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'processed for 0 of 3 channels'));
    });
});
