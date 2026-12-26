<?php

use App\Jobs\ResolveAioStreamsChannel;
use App\Models\Channel;
use App\Models\ChannelFailover;
use App\Models\CustomPlaylist;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Services\M3uProxyService;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Redis;

/**
 * Attach backups to the primary channel in order, each from its own playlist unless one is given.
 *
 * @param  array<string, Playlist|null>  $backups  URL name => playlist (null for a new playlist)
 * @return array<string, Playlist>
 */
function attachLiveBackups(Channel $primary, array $backups): array
{
    $playlists = [];
    foreach (array_keys($backups) as $sort => $name) {
        $playlists[$name] = $backups[$name]
            ?? Playlist::factory()->create(['user_id' => $primary->user_id, 'available_streams' => 0]);
        $backup = Channel::factory()->create([
            'user_id' => $primary->user_id,
            'playlist_id' => $playlists[$name]->id,
            'enabled' => false,
            'url' => "https://example.test/{$name}.ts",
        ]);
        ChannelFailover::query()->forceCreate([
            'user_id' => $primary->user_id,
            'channel_id' => $primary->id,
            'channel_failover_id' => $backup->id,
            'sort' => $sort,
        ]);
    }

    return $playlists;
}

function enableFailConditions(array $conditions = ['429']): void
{
    $settings = app(GeneralSettings::class);
    $settings->failover_fail_conditions_enabled = true;
    $settings->failover_fail_conditions = $conditions;
    app()->instance(GeneralSettings::class, $settings);
}

it('bounds playlist queries when the first live failover skips blocked sources', function () {
    enableFailConditions();
    $primary = Channel::factory()->create(['is_vod' => false, 'url' => 'https://example.test/a.ts']);
    $blocked = Playlist::factory()->create(['user_id' => $primary->user_id, 'available_streams' => 0]);
    $backups = array_fill_keys(array_map(fn ($i) => "backup-{$i}", range(0, 9)), $blocked);
    attachLiveBackups($primary, $backups + ['available' => null]);
    Redis::shouldReceive('hget')->with('playlist_invalid', Mockery::any())
        ->andReturnUsing(fn ($key, $uuid) => $uuid === $blocked->uuid ? now()->addMinute()->timestamp : null);

    DB::flushQueryLog();
    DB::enableQueryLog();
    try {
        $result = app(M3uProxyService::class)->resolveFailoverUrl($primary->id, '', 'https://example.test/a.ts', -1);
        $queries = count(DB::getQueryLog());
    } finally {
        DB::disableQueryLog();
        DB::flushQueryLog();
    }

    expect($result['next_url'])->toBe('https://example.test/available.ts');
    expect($queries)->toBeLessThanOrEqual(4);
});

it('advances from the backup that is actually playing after skipped backups', function (string $current, int $index, int $status, string $expected) {
    enableFailConditions();
    $primary = Channel::factory()->create(['url' => 'https://example.test/a.ts', 'is_vod' => false]);
    $playlists = attachLiveBackups($primary, ['busy' => null, 'b' => null, 'c' => null, 'd' => null]);
    Redis::shouldReceive('hget')->with('playlist_invalid', Mockery::any())
        ->andReturnUsing(fn ($key, $uuid) => $uuid === $playlists['busy']->uuid ? now()->addMinute()->timestamp : null);
    if ($status === 429) {
        Redis::shouldReceive('hset')->once()->with('playlist_invalid', $playlists[$current]->uuid, Mockery::any());
    } else {
        Redis::shouldReceive('hset')->never();
    }

    $result = app(M3uProxyService::class)->resolveFailoverUrl(
        $primary->id, '', "https://example.test/{$current}.ts", $index, $status
    );

    expect($result['next_url'])->toBe("https://example.test/{$expected}.ts");
})->with([
    'does not revisit B after C fails' => ['c', 1, 503, 'd'],
    'cools down B, not the original playlist' => ['b', 0, 429, 'c'],
]);

it('treats a URL-less custom master as playing its first backup', function () {
    enableFailConditions();
    $primary = Channel::factory()->create(['url' => '', 'is_custom' => true, 'is_vod' => false]);
    $playlists = attachLiveBackups($primary, ['b' => null, 'c' => null]);
    Redis::shouldReceive('hget')->with('playlist_invalid', Mockery::any())->andReturn(null);
    Redis::shouldReceive('hset')->once()->with('playlist_invalid', $playlists['b']->uuid, Mockery::any());

    $result = app(M3uProxyService::class)->resolveFailoverUrl(
        $primary->id, '', 'https://example.test/b.ts', -1, 429
    );

    expect($result['next_url'])->toBe('https://example.test/c.ts');
});

it('cools down the live source rather than its custom playlist', function (bool $hasOtherSource) {
    enableFailConditions();
    $primary = Channel::factory()->create(['is_custom' => false, 'is_vod' => false, 'url' => 'https://example.test/a.ts']);
    $wrapper = CustomPlaylist::factory()->create(['user_id' => $primary->user_id]);
    attachLiveBackups($primary, ['same' => $primary->playlist] + ($hasOtherSource ? ['other' => null] : []));
    Redis::shouldReceive('hset')->once()->with('playlist_invalid', $primary->playlist->uuid, Mockery::any());
    Redis::shouldReceive('hget')->with('playlist_invalid', Mockery::any())
        ->andReturnUsing(fn ($key, $uuid) => $uuid === $primary->playlist->uuid ? now()->addMinute()->timestamp : null);

    $result = app(M3uProxyService::class)->resolveFailoverUrl(
        $primary->id, $wrapper->uuid, 'https://example.test/a.ts', 0, 429
    );

    expect($result['next_url'])->toBe($hasOtherSource ? 'https://example.test/other.ts' : null);
})->with([true, false]);

it('does not infer a live source from a mismatched custom playlist callback', function () {
    enableFailConditions();
    $primary = Channel::factory()->create(['is_custom' => false, 'is_vod' => false, 'url' => 'https://example.test/a.ts']);
    $wrapper = CustomPlaylist::factory()->create(['user_id' => $primary->user_id]);
    attachLiveBackups($primary, ['other' => null]);
    Redis::shouldReceive('hset')->once()->with('playlist_invalid', $wrapper->uuid, Mockery::any());
    Redis::shouldReceive('hget')->with('playlist_invalid', Mockery::any())->andReturn(null);

    $result = app(M3uProxyService::class)->resolveFailoverUrl(
        $primary->id, $wrapper->uuid, 'https://example.test/stale.ts', 0, 429
    );

    expect($result['next_url'])->toBe('https://example.test/other.ts');
});

it('cools down the original playlist when the primary fails on a profile URL', function () {
    enableFailConditions();
    $primary = Channel::factory()->create(['is_custom' => false, 'is_vod' => false, 'url' => 'https://example.test/a.ts']);
    attachLiveBackups($primary, ['b' => null]);
    Redis::shouldReceive('hget')->with('playlist_invalid', Mockery::any())->andReturn(null);
    Redis::shouldReceive('hset')->once()->with('playlist_invalid', $primary->playlist->uuid, Mockery::any());

    $result = app(M3uProxyService::class)->resolveFailoverUrl(
        $primary->id, $primary->playlist->uuid, 'https://profile.test/a.ts', -1, 429
    );

    expect($result['next_url'])->toBe('https://example.test/b.ts');
});

it('keeps the switch-count behavior when the current URL is not a backup', function (int $status) {
    enableFailConditions(['429']);
    $primary = Channel::factory()->create(['url' => 'https://example.test/a.ts', 'is_vod' => false]);
    $playlists = attachLiveBackups($primary, ['x' => null, 'b' => null, 'c' => null]);
    Redis::shouldReceive('hget')->with('playlist_invalid', Mockery::any())->andReturn(null);
    if ($status === 429) {
        Redis::shouldReceive('hset')->once()->with('playlist_invalid', $playlists['x']->uuid, Mockery::any());
    }

    $result = app(M3uProxyService::class)->resolveFailoverUrl(
        $primary->id, '', 'https://example.test/expired.ts', 1, $status
    );

    expect($result['next_url'])->toBe('https://example.test/b.ts');
})->with([
    'without a fail condition' => [503],
    'with a rate limit' => [429],
]);

it('refreshes exhausted live candidates even if the failed clone was removed', function () {
    Bus::fake([ResolveAioStreamsChannel::class]);
    config(['services.aiostreams.enabled' => true]);
    enableFailConditions(['503']);
    $primary = Channel::factory()->create(['url' => 'https://example.test/a.ts', 'is_vod' => false]);
    $integration = MediaServerIntegration::create([
        'user_id' => $primary->user_id,
        'name' => 'Test AIOStreams',
        'type' => 'aiostreams',
        'enabled' => true,
        'manifest_url' => 'https://aiostreams.test/manifest.json',
    ]);
    $primary->forceFill(['aio_integration_id' => $integration->id])->saveQuietly();
    Redis::shouldReceive('hset')->never();

    $result = app(M3uProxyService::class)->resolveFailoverUrl(
        $primary->id, '', 'https://example.test/removed.ts', 1, 503
    );

    expect($result)->toBe(['next_url' => null]);
    Bus::assertDispatched(ResolveAioStreamsChannel::class, fn ($job) => $job->channelId === $primary->id);
});
