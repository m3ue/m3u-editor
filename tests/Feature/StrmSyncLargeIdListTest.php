<?php

/**
 * A bulk "Sync .strm files" over a very large selection passes every selected id to the
 * job. Bound as query parameters, those ids exceeded the driver's placeholder limit
 * (65535 on Postgres, 32766 on SQLite) and the job failed before writing any file.
 */

use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;

uses(RefreshDatabase::class);

beforeEach(function () {
    Bus::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create();
});

it('syncs VOD with more selected ids than the database parameter limit', function () {
    $channel = Channel::factory()->for($this->playlist)->for($this->user)->create([
        'enabled' => true,
        'is_vod' => true,
    ]);

    $channelIds = [$channel->id, ...range(10_000_000, 10_070_000)];

    // Only what the code under test hands the worker, not the fixture playlists' imports
    app(RustWorker::class)->pushed = [];
    (new SyncVodStrmFiles(user_id: $this->user->id, channel_ids: $channelIds))->handle();

    // One Rust run for the playlist, with the selected ids that exist
    expect(app(RustWorker::class)->pushed)->toHaveCount(1)
        ->and(app(RustWorker::class)->pushed[0]['data']['options']['channel_ids'])->toBe([$channel->id]);
});

it('syncs series with more selected ids than the database parameter limit', function () {
    $series = Series::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'enabled' => true,
    ]);

    $seriesIds = [$series->id, ...range(10_000_000, 10_070_000)];

    // Only what the code under test hands the worker, not the fixture playlists' imports
    app(RustWorker::class)->pushed = [];
    (new SyncSeriesStrmFiles(user_id: $this->user->id, series_ids: $seriesIds))->handle();

    expect(app(RustWorker::class)->pushed)->toHaveCount(1)
        ->and(app(RustWorker::class)->pushed[0]['data']['options']['series_ids'])->toBe([$series->id]);
});
