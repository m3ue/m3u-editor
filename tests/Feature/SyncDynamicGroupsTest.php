<?php

use App\Enums\Status;
use App\Jobs\QueueDynamicGroupCacheDownloads;
use App\Jobs\RustWorker\PanelJobRequested;
use App\Jobs\SyncDynamicGroups;
use App\Models\DynamicGroup;
use App\Models\Playlist;
use App\Models\User;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\RateLimiter;

uses(RefreshDatabase::class);

beforeEach(function () {
    // The PlaylistUpdated listener dispatches into the sync pipeline, which
    // talks to Redis. We don't want any of that during these unit tests.
    Bus::fake();

    $this->user = User::factory()->create();
    // createQuietly avoids the Process* listeners that would otherwise fan
    // out a real sync pipeline and bypass the test's fakes.
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly([
        'status' => Status::Completed,
        'dynamic_groups_config' => null,
    ]);

    // Bind TmdbService via a singleton so the job's app() helper resolves
    // to a service that thinks it's configured. The constructor pulls from
    // GeneralSettings, so we set the api key on the singleton directly.
    $settings = new GeneralSettings;
    $settings->tmdb_api_key = 'fake-api-key';
    $settings->tmdb_language = 'en-US';
    $settings->tmdb_rate_limit = 40;
    $settings->tmdb_confidence_threshold = 80;

    $this->tmdb = new TmdbService($settings);
    app()->instance(GeneralSettings::class, $settings);
    app()->instance(TmdbService::class, $this->tmdb);

    // TmdbService::waitForRateLimit() touches RateLimiter — fake it so the
    // tests don't need a live Redis connection.
    RateLimiter::shouldReceive('tooManyAttempts')->andReturnFalse();
    RateLimiter::shouldReceive('hit')->andReturn(1);
});

it('creates a turned-off row for a disabled rule without calling TMDB', function () {
    Http::fake();

    $this->playlist->update(['dynamic_groups_config' => [[
        'enabled' => false,
        'type' => 'vod',
        'source' => 'trending',
        'name' => 'Paused',
        'tmdb_params' => [],
    ]]]);

    (new SyncDynamicGroups(playlistId: $this->playlist->id))->handle();

    $group = DynamicGroup::where('playlist_id', $this->playlist->id)->sole();
    expect($group->name)->toBe('Paused')
        ->and($group->enabled)->toBeFalse()
        ->and($group->last_synced_at)->toBeNull();
    Http::assertNothingSent();
});

it('queues a group\'s cache downloads when the Rust worker asks for them', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod',
        'source' => 'trending',
        'name' => 'Trending',
    ]);
    $job = Mockery::mock(Job::class);
    $job->shouldReceive('delete')->once();

    (new PanelJobRequested)->handle($job, ['job' => 'queue_dynamic_group_cache_downloads', 'data' => ['dynamic_group_id' => $group->id]]);

    Bus::assertDispatched(QueueDynamicGroupCacheDownloads::class, fn (QueueDynamicGroupCacheDownloads $queued) => $queued->dynamicGroupId === $group->id);
});
