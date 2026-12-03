<?php

/**
 * Provider account calls outside an import (account status, profile refresh, a category's
 * series import) hand their calls to the Rust worker when it's enabled; the callbacks store
 * what came back as the PHP jobs do.
 */

use App\Jobs\CheckXtreamDnsHealth;
use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\RefreshPlaylistProfiles;
use App\Jobs\RustWorker\PlaylistProfilesRefreshed;
use App\Jobs\RustWorker\XtreamDnsHealthChecked;
use App\Jobs\RustWorker\XtreamSeriesSynced;
use App\Jobs\RustWorker\XtreamStatsFetched;
use App\Jobs\SyncXtreamSeries;
use App\Jobs\UpdateXtreamStats;
use App\Models\Playlist;
use App\Models\PlaylistProfile;
use App\Models\Series;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\XtreamService;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Http;

beforeEach(function () {
    Bus::fake();
    Http::fake();
    config(['cache.default' => 'array']);

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'xtream' => true,
        'profiles_enabled' => true,
        'xtream_config' => ['url' => 'http://provider.test', 'username' => 'user', 'password' => 'pass', 'output' => 'ts'],
    ]));
    $this->worker = function (string $name, Closure $check) {
        $mock = Mockery::mock(RustWorker::class)->makePartial();
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('push')->once()->withArgs(fn (string $job, array $data): bool => $job === $name && $check($data))->andReturn('id');
        app()->instance(RustWorker::class, $mock);
    };
    $this->queued = function (object $job): object {
        $job->setJob(Mockery::mock(QueueJob::class));

        return $job;
    };
    $this->callbackJob = function (): QueueJob {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        return $job;
    };
});

it('hands a playlist\'s status fetch to the Rust worker and stores what it returns', function () {
    ($this->worker)('xtream.stats', fn (array $data): bool => $data['unique_id'] === "p_{$this->playlist->id}"
        && $data['xtream']['username'] === 'user'
        && $data['context'] === ['type' => 'playlist', 'id' => $this->playlist->id]);
    ($this->queued)(new UpdateXtreamStats($this->playlist))->handle();

    (new XtreamStatsFetched)->handle(($this->callbackJob)(), [
        'result' => ['info' => ['user_info' => ['status' => 'Active']], 'error' => null, 'cooldown_started' => false, 'promoted_url' => null],
        'context' => ['type' => 'playlist', 'id' => $this->playlist->id],
    ]);

    expect($this->playlist->fresh()->xtream_status)->toBe(['user_info' => ['status' => 'Active']])
        ->and(Cache::has("p:{$this->playlist->id}:xtream_status"))->toBeTrue();
});

it('hands a playlist\'s profile refresh to the Rust worker and stores each profile\'s info', function () {
    $profile = PlaylistProfile::create(['playlist_id' => $this->playlist->id, 'user_id' => $this->user->id, 'username' => 'second', 'password' => 'secret', 'max_streams' => 0]);
    ($this->worker)('xtream.refresh-profiles', fn (array $data): bool => $data['pause'] === true
        && $data['profiles'][0]['profile_id'] === $profile->id
        && $data['profiles'][0]['xtream']['username'] === 'second');
    ($this->queued)(new RefreshPlaylistProfiles(playlistId: $this->playlist->id))->handle();

    (new PlaylistProfilesRefreshed)->handle(($this->callbackJob)(), ['result' => ['profiles' => [[
        'profile_id' => $profile->id,
        'outcome' => ['info' => ['user_info' => ['auth' => 1, 'max_connections' => '4']], 'error' => null, 'cooldown_started' => false, 'promoted_url' => null],
    ]]]]);

    expect($profile->fresh())
        ->max_streams->toBe(4)
        ->provider_info_updated_at->not->toBeNull();
});

it('hands a category\'s series import to the Rust worker and queues the enabled series\' episodes', function () {
    $series = Series::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'enabled' => true]);
    $xtream = Mockery::mock(XtreamService::class);
    $xtream->shouldReceive('init')->andReturnSelf();
    $xtream->shouldReceive('rustConnection')->andReturn(['server' => 'http://provider.test', 'username' => 'user', 'password' => 'pass']);
    $xtream->shouldReceive('isRateLimited')->andReturnFalse();
    ($this->worker)('xtream.sync-series', fn (array $data): bool => $data['options']['source_category_id'] === 7
        && $data['options']['series'] === [11, 12]
        && $data['options']['import_all'] === false
        && $data['options']['category_id'] !== null);
    ($this->queued)(new SyncXtreamSeries(playlist: $this->playlist->id, catId: 7, catName: 'Drama | Shows', series: [11, 12]))->handle($xtream);

    (new XtreamSeriesSynced)->handle(($this->callbackJob)(), [
        'result' => ['enabled_series_ids' => [$series->id], 'rate_limited' => false, 'cooldown_started' => false, 'promoted_url' => null],
        'context' => ['playlist_id' => $this->playlist->id, 'category_id' => 7],
    ]);

    Bus::assertDispatched(ProcessM3uImportSeriesEpisodes::class, fn (ProcessM3uImportSeriesEpisodes $job): bool => $job->playlistSeries?->is($series));
});

it('hands a URL health check to the Rust worker and caches the results', function () {
    $this->playlist->updateQuietly(['xtream_fallback_urls' => ['http://backup.test/']]);
    ($this->worker)('xtream.dns-health', fn (array $data): bool => $data['playlist_id'] === $this->playlist->id
        && $data['options']['urls'] === ['http://provider.test', 'http://backup.test']
        && $data['options']['primary_url'] === 'http://provider.test');
    ($this->queued)(new CheckXtreamDnsHealth($this->playlist->id))->handle();

    $results = [['reachable' => true, 'response_time_ms' => 12, 'error' => null, 'url' => 'http://provider.test', 'is_primary' => true]];
    (new XtreamDnsHealthChecked)->handle(($this->callbackJob)(), ['result' => $results, 'context' => ['playlist_id' => $this->playlist->id]]);

    expect(Cache::get("xtream_dns_health:{$this->playlist->id}"))->toBe($results);
});
