<?php

use App\Jobs\ResolveAioStreamsChannel;
use App\Models\Channel;
use App\Models\ChannelFailover;
use App\Models\MediaServerIntegration;
use App\Models\MergedPlaylist;
use App\Models\Playlist;
use App\Services\M3uProxyService;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Redis;

it('bounds playlist queries when the first live failover skips blocked sources', function () {
    $settings = app(GeneralSettings::class);
    $settings->failover_fail_conditions_enabled = true;
    app()->instance(GeneralSettings::class, $settings);

    $primary = Channel::factory()->create(['is_vod' => false, 'url' => 'https://example.test/a.ts']);
    $available = Playlist::factory()->create(['user_id' => $primary->user_id, 'available_streams' => 0]);
    $blocked = Playlist::factory()->create(['user_id' => $primary->user_id, 'available_streams' => 0]);
    foreach (range(0, 10) as $sort) {
        $backup = Channel::factory()->create([
            'user_id' => $primary->user_id,
            'playlist_id' => $sort === 10 ? $available->id : $blocked->id,
            'enabled' => false,
            'url' => "https://example.test/backup-{$sort}.ts",
        ]);
        ChannelFailover::query()->forceCreate([
            'user_id' => $primary->user_id,
            'channel_id' => $primary->id,
            'channel_failover_id' => $backup->id,
            'sort' => $sort,
        ]);
    }
    Redis::shouldReceive('hget')->with('playlist_invalid', Mockery::any())
        ->andReturnUsing(fn ($key, $uuid) => $uuid === $blocked->uuid ? now()->addMinute()->timestamp : null);

    $service = app(M3uProxyService::class);
    DB::flushQueryLog();
    DB::enableQueryLog();
    try {
        $result = $service->resolveFailoverUrl($primary->id, '', 'https://example.test/a.ts', -1);
        $queries = count(DB::getQueryLog());
    } finally {
        DB::disableQueryLog();
        DB::flushQueryLog();
    }
    expect($result['next_url'])->toBe('https://example.test/backup-10.ts');
    expect($queries)->toBeLessThanOrEqual(4);
});

it('advances from the actual live source after skipped backups', function (bool $borrowed, int $index, int $status) {
    $settings = app(GeneralSettings::class);
    $settings->failover_fail_conditions_enabled = true;
    $settings->failover_fail_conditions = ['429'];
    app()->instance(GeneralSettings::class, $settings);

    $primary = Channel::factory()->create([
        'url' => $borrowed ? '' : 'https://example.test/a.ts',
        'enabled' => true,
        'is_custom' => $borrowed,
        'is_vod' => false,
    ]);
    $sources = [];
    foreach ($borrowed ? ['b', 'c'] : ['busy', 'b', 'c', 'd'] as $sort => $name) {
        $sources[$name] = Playlist::factory()->create(['user_id' => $primary->user_id, 'available_streams' => 0]);
        $backup = Channel::factory()->create([
            'user_id' => $primary->user_id,
            'playlist_id' => $sources[$name]->id,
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

    Redis::shouldReceive('hget')->with('playlist_invalid', Mockery::any())
        ->andReturnUsing(fn ($key, $uuid) => $uuid === ($sources['busy']->uuid ?? null) ? now()->addMinute()->timestamp : null);
    if ($status === 429) {
        Redis::shouldReceive('hset')->once()->with('playlist_invalid', $sources['b']->uuid, Mockery::any());
    } else {
        Redis::shouldReceive('hset')->never();
    }

    $current = $index === 0 ? 'b' : 'c';
    $expected = $index === 0 ? 'c' : 'd';
    $result = app(M3uProxyService::class)->resolveFailoverUrl(
        $primary->id, '', "https://example.test/{$current}.ts", $index, $status
    );
    expect($result['next_url'])->toBe("https://example.test/{$expected}.ts");
})->with([
    'do not revisit B after C fails' => [false, 1, 503],
    'cool down B, not the original playlist' => [false, 0, 429],
    'a URL-less custom master borrows B' => [true, 0, 429],
]);

it('identifies the initial live source independently of the profile URL', function (string $scope, string $url, ?string $expected) {
    $settings = app(GeneralSettings::class);
    $settings->failover_fail_conditions_enabled = true;
    $settings->failover_fail_conditions = ['429'];
    app()->instance(GeneralSettings::class, $settings);
    $primary = Channel::factory()->create(['is_custom' => false, 'is_vod' => false, 'url' => 'https://example.test/a.ts']);
    $source = Playlist::factory()->create(['user_id' => $primary->user_id, 'available_streams' => 0]);
    $backup = Channel::factory()->create([
        'user_id' => $primary->user_id,
        'playlist_id' => $source->id,
        'url' => 'https://example.test/b.ts',
    ]);
    ChannelFailover::query()->forceCreate([
        'user_id' => $primary->user_id,
        'channel_id' => $primary->id,
        'channel_failover_id' => $backup->id,
        'sort' => 0,
    ]);
    $context = $primary->playlist;
    if ($scope !== 'direct') {
        $context = MergedPlaylist::factory()->create(['user_id' => $primary->user_id]);
        $context->playlists()->attach($scope === 'merged' ? $primary->playlist_id : $source->id);
    }
    if ($scope === 'removed' && $expected === null) {
        Redis::shouldReceive('hset')->never();
    } else {
        Redis::shouldReceive('hset')->once()->with('playlist_invalid', $primary->playlist->uuid, Mockery::any());
    }
    Redis::shouldReceive('hget')->with('playlist_invalid', $source->uuid)->andReturn(null);
    $result = app(M3uProxyService::class)->resolveFailoverUrl(
        $primary->id, $context->uuid, $url, -1, 429
    );
    expect($result['next_url'])->toBe($expected);
})->with([
    'direct' => ['direct', 'https://profile.test/a.ts', 'https://example.test/b.ts'],
    'merged' => ['merged', 'https://profile.test/a.ts', 'https://example.test/b.ts'],
    'merged profile matches backup URL' => ['merged', 'https://example.test/b.ts', null],
    'removed source' => ['removed', 'https://profile.test/a.ts', null],
    'removed source matches backup URL' => ['removed', 'https://example.test/b.ts', null],
    'removed source matches primary URL' => ['removed', 'https://example.test/a.ts', 'https://example.test/b.ts'],
]);

it('respects rate limits without penalizing an unidentified source', function (bool $shared, int $status) {
    $settings = app(GeneralSettings::class);
    $settings->failover_fail_conditions_enabled = true;
    $settings->failover_fail_conditions = ['503', '429'];
    app()->instance(GeneralSettings::class, $settings);
    $primary = Channel::factory()->create(['url' => 'https://example.test/a.ts', 'is_vod' => false]);
    foreach (['a', 'b', 'c'] as $sort => $name) {
        $source = Playlist::factory()->create(['user_id' => $primary->user_id, 'available_streams' => 0]);
        $backup = Channel::factory()->create([
            'user_id' => $primary->user_id,
            'playlist_id' => $source->id,
            'url' => "https://example.test/{$name}.ts",
        ]);
        ChannelFailover::query()->forceCreate([
            'user_id' => $primary->user_id,
            'channel_id' => $primary->id,
            'channel_failover_id' => $backup->id,
            'sort' => $sort,
        ]);
    }
    Redis::shouldReceive('hset')->never();
    Redis::shouldReceive('hget')->with('playlist_invalid', Mockery::any())->andReturn(null);
    $current = $shared ? 'a' : 'expired';
    $result = app(M3uProxyService::class)->resolveFailoverUrl(
        $primary->id, '', "https://example.test/{$current}.ts", $shared ? 0 : 1, $status
    );
    expect($result)->toBe(['next_url' => $status === 429 ? null : 'https://example.test/b.ts']);
})->with([
    'shared URL' => [true, 503],
    'expired URL' => [false, 503],
    'rate-limited shared URL' => [true, 429],
    'rate-limited expired URL' => [false, 429],
]);

it('refreshes exhausted live candidates even if the failed clone was removed', function () {
    Bus::fake([ResolveAioStreamsChannel::class]);
    config(['services.aiostreams.enabled' => true]);
    $settings = app(GeneralSettings::class);
    $settings->failover_fail_conditions_enabled = true;
    $settings->failover_fail_conditions = ['503'];
    app()->instance(GeneralSettings::class, $settings);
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
