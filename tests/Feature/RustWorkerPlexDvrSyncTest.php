<?php

/**
 * Channel, group and playlist changes ask the Rust app for a Plex DVR channel map sync
 * (`media-server.plex-dvr-sync`, half a minute out, unique per integration) only while a Plex
 * integration manages a DVR. The sync itself is covered by rust-worker/tests/plex_dvr_sync.rs.
 */

use App\Models\MediaServerIntegration;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Cache;

uses(RefreshDatabase::class);

beforeEach(function () {
    $this->user = User::factory()->create();
    // The unique locks live in the shared cache and outlive a test
    Cache::lock('laravel_unique_job:App\Jobs\SyncPlexDvrJob:sync-plex-dvr-all')->forceRelease();
});

/**
 * A Plex DVR integration of this user, managed and mapped unless `$attributes` say otherwise.
 *
 * @param  array<string, mixed>  $attributes
 */
function plexDvrSyncIntegration(User $user, array $attributes = []): MediaServerIntegration
{
    return MediaServerIntegration::withoutEvents(fn () => MediaServerIntegration::create([
        'name' => 'Plex',
        'type' => 'plex',
        'host' => 'plex.example.com',
        'port' => 32400,
        'ssl' => false,
        'api_key' => 'test-token',
        'enabled' => true,
        'user_id' => $user->id,
        'plex_management_enabled' => true,
        'plex_dvr_id' => 1,
        'plex_dvr_tuners' => [['device_key' => 'dev1', 'playlist_uuid' => 'uuid1']],
        ...$attributes,
    ]));
}

/**
 * @return list<array{job: string, data: array<string, mixed>, queue_suffix: string, delay_seconds: int}>
 */
function plexDvrSyncPushes(): array
{
    return collect(app(RustWorker::class)->pushed)->where('job', 'media-server.plex-dvr-sync')->values()->all();
}

it('asks for a sync half a minute out when a managed Plex DVR exists', function () {
    plexDvrSyncIntegration($this->user);

    expect(app(RustWorker::class)->syncPlexDvr(trigger: 'channel_toggle'))->toBeTrue()
        ->and(plexDvrSyncPushes())->toBe([[
            'job' => 'media-server.plex-dvr-sync',
            'data' => ['integration_id' => null, 'trigger' => 'channel_toggle'],
            'queue_suffix' => '',
            'delay_seconds' => 30,
        ]]);
});

it('collapses a burst of changes into the one waiting sync', function () {
    plexDvrSyncIntegration($this->user);

    expect(app(RustWorker::class)->syncPlexDvr(trigger: 'group_enable'))->toBeTrue()
        ->and(app(RustWorker::class)->syncPlexDvr(trigger: 'group_disable'))->toBeTrue()
        ->and(plexDvrSyncPushes())->toHaveCount(1);
});

it('scopes the sync to an integration when one is given', function () {
    $target = plexDvrSyncIntegration($this->user);
    Cache::lock("laravel_unique_job:App\\Jobs\\SyncPlexDvrJob:sync-plex-dvr-{$target->id}")->forceRelease();

    expect(app(RustWorker::class)->syncPlexDvr($target->id, 'test'))->toBeTrue()
        ->and(plexDvrSyncPushes()[0]['data'])->toBe(['integration_id' => $target->id, 'trigger' => 'test']);
});

it('does not ask without an eligible Plex DVR integration', function (array $attributes) {
    plexDvrSyncIntegration($this->user, $attributes);

    expect(app(RustWorker::class)->syncPlexDvr(trigger: 'test'))->toBeFalse()
        ->and(plexDvrSyncPushes())->toBe([]);
})->with([
    'disabled' => [['enabled' => false]],
    'not managed' => [['plex_management_enabled' => false]],
    'not Plex' => [['type' => 'jellyfin', 'host' => 'jellyfin.example.com', 'port' => 8096]],
    'no DVR' => [['plex_dvr_id' => null]],
]);

it('does not ask when the given integration is not eligible', function () {
    plexDvrSyncIntegration($this->user);

    expect(app(RustWorker::class)->syncPlexDvr(99999, 'test'))->toBeFalse()
        ->and(plexDvrSyncPushes())->toBe([]);
});
