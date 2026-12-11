<?php

/**
 * The cache panel actions (App\Panel\Cache\...), run in-process as the SQLite tests do: the
 * Rust app serves the same contract (rust-worker/src/http/handlers/panel/cache.rs), held to it by the
 * http parity suite.
 */

use App\Jobs\QueueCachedContentDownloads;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Models\User;
use App\Panel\Cache\CacheNow;
use App\Panel\Cache\QueueCacheDownloads;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Notification;
use Illuminate\Validation\ValidationException;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly();
    $this->vod = Channel::factory()->for($this->user)->for($this->playlist)->createQuietly(['is_vod' => true]);
    $this->series = Series::factory()->for($this->user)->for($this->playlist)->createQuietly();
    $season = Season::factory()->for($this->user)->for($this->playlist)->for($this->series)->createQuietly();
    $this->episode = Episode::factory()->for($this->user)->for($this->playlist)->for($this->series)->for($season)->createQuietly();
});

it('queues the selected VODs, episodes or series, with only the chosen seasons of a series', function () {
    expect(QueueCacheDownloads::run(['type' => 'vod', 'ids' => [$this->vod->id]], $this->user))->toBe(['queued' => true])
        ->and(QueueCacheDownloads::run(['type' => 'series', 'ids' => [$this->series->id], 'seasons' => [2, '3']], $this->user))->toBe(['queued' => true]);

    Bus::assertDispatched(QueueCachedContentDownloads::class, fn (QueueCachedContentDownloads $job): bool => $job->type === 'vod'
        && $job->ids === [$this->vod->id] && $job->userId === $this->user->id && $job->seasons === null);
    Bus::assertDispatched(QueueCachedContentDownloads::class, fn (QueueCachedContentDownloads $job): bool => $job->type === 'series'
        && $job->ids === [$this->series->id] && $job->seasons === [2, 3]);
});

it('refuses seasons outside a series, an unknown type and another user\'s items', function () {
    $other = Channel::factory()->createQuietly(['is_vod' => true]);

    expect(fn () => QueueCacheDownloads::run(['type' => 'vod', 'ids' => [$this->vod->id], 'seasons' => [1]], $this->user))->toThrow(ValidationException::class)
        ->and(fn () => QueueCacheDownloads::run(['type' => 'channels', 'ids' => [$this->vod->id]], $this->user))->toThrow(ValidationException::class)
        ->and(fn () => QueueCacheDownloads::run(['type' => 'vod', 'ids' => [$other->id]], $this->user))->toThrow(HttpException::class, 'This action is unauthorized.')
        ->and(fn () => CacheNow::run(['type' => 'vod', 'id' => $other->id], $this->user))->toThrow(HttpException::class, 'This action is unauthorized.')
        ->and(fn () => CacheNow::run(['type' => 'episode', 'id' => $this->vod->id + 1000], $this->user))->toThrow(HttpException::class, 'Episode not found.');

    Bus::assertNotDispatched(QueueCachedContentDownloads::class);
});

it('caches one VOD or episode and tells its user how it went', function () {
    Notification::fake();

    expect(CacheNow::run(['type' => 'vod', 'id' => $this->vod->id], $this->user))->toBe(['queued' => true])
        ->and(CacheNow::run(['type' => 'episode', 'id' => $this->episode->id], $this->user))->toBe(['queued' => true])
        ->and(Notification::sent($this->user, DatabaseNotification::class)->map(fn (DatabaseNotification $sent): mixed => $sent->data['title'])->all())
        ->toBe(['Could not queue cache', 'Could not queue cache']);
});
