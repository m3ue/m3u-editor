<?php

/**
 * Regression coverage for Xtream `cancel_dvr_recording` / `delete_dvr_recording`.
 *
 * Locks in:
 *   1. Cancelling a recording that never started (Scheduled, no footage) marks it
 *      Cancelled immediately — nothing for post-processing to do.
 *   2. Cancelling a recording that already captured footage (Recording, has a
 *      proxy_network_id) routes it through post-processing instead — it ends up
 *      PostProcessing, not Cancelled, so it can become a playable Completed
 *      recording (see DvrRecorderServiceTest for the service-level coverage).
 *   3. delete_dvr_recording accepts Completed/Failed/Cancelled/PostProcessing —
 *      PostProcessing is included because the TV app's "Delete recording" choice
 *      calls cancel_dvr_recording then delete_dvr_recording back-to-back, and a
 *      footage-having recording is already in PostProcessing by the time the
 *      delete call arrives.
 *   4. delete_dvr_recording still rejects Scheduled/Recording (nothing has told
 *      the proxy to stop yet).
 *   5. delete_dvr_recording releases the proxy broadcast itself when deleting a
 *      PostProcessing recording — post-processing (the Rust app's, which normally
 *      owns that cleanup) hasn't had a chance to run yet in the cancel-then-delete
 *      flow, so without this the proxy-side segment files would be orphaned.
 */

use App\Enums\DvrRecordingStatus;
use App\Models\Channel;
use App\Models\DvrRecording;
use App\Models\DvrSetting;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\PlaylistAuth;
use App\Models\User;
use App\Services\M3uProxyService;
use App\Services\RustWorker;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Str;

uses(RefreshDatabase::class);

beforeEach(function () {
    Queue::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create();
    $this->username = 'testuser_'.Str::random(5);
    $this->password = 'testpass';

    $this->playlistAuth = PlaylistAuth::create([
        'name' => 'Test Auth',
        'username' => $this->username,
        'password' => $this->password,
        'enabled' => true,
        'dvr_enabled' => true,
        'user_id' => $this->user->id,
    ]);

    $this->playlist->playlistAuths()->attach($this->playlistAuth);

    $this->group = Group::factory()->for($this->user)->create();
    $this->channel = Channel::factory()
        ->for($this->playlist)
        ->for($this->group)
        ->create(['enabled' => true, 'title_custom' => 'News 24']);

    $this->setting = DvrSetting::factory()
        ->enabled()
        ->for($this->user)
        ->for($this->playlist)
        ->create();

    $proxy = Mockery::mock(M3uProxyService::class);
    $proxy->shouldReceive('stopDvrBroadcast')->andReturn(true);
    $proxy->shouldReceive('cleanupDvrBroadcast')->andReturn(true);
    app()->instance(M3uProxyService::class, $proxy);
});

function xtreamActionUrl(string $username, string $password, string $action): string
{
    return route('xtream.api.player').'?'.http_build_query([
        'username' => $username,
        'password' => $password,
        'action' => $action,
    ]);
}

it('cancels a scheduled (never-started) recording immediately with no post-processing', function () {
    $recording = DvrRecording::factory()
        ->for($this->setting, 'dvrSetting')
        ->for($this->user)
        ->for($this->channel)
        ->for($this->playlistAuth, 'playlistAuth')
        ->create(['status' => DvrRecordingStatus::Scheduled, 'proxy_network_id' => null]);

    $response = $this->postJson(
        xtreamActionUrl($this->username, $this->password, 'cancel_dvr_recording'),
        ['recording_id' => $recording->uuid]
    );

    $response->assertOk()->assertJson(['success' => true]);
    expect($recording->fresh()->status)->toBe(DvrRecordingStatus::Cancelled);

    expect(collect(app(RustWorker::class)->pushed)->where('job', 'dvr.post_process'))->toBeEmpty();
});

it('cancels a recording with captured footage into PostProcessing, not Cancelled', function () {
    $recording = DvrRecording::factory()
        ->for($this->setting, 'dvrSetting')
        ->for($this->user)
        ->for($this->channel)
        ->for($this->playlistAuth, 'playlistAuth')
        ->create([
            'status' => DvrRecordingStatus::Recording,
            'proxy_network_id' => 'test-network-id',
        ]);

    $response = $this->postJson(
        xtreamActionUrl($this->username, $this->password, 'cancel_dvr_recording'),
        ['recording_id' => $recording->uuid]
    );

    $response->assertOk()->assertJson(['success' => true]);
    $fresh = $recording->fresh();
    expect($fresh->status)->toBe(DvrRecordingStatus::PostProcessing);
    expect($fresh->proxy_network_id)->toBe('test-network-id');
    expect($fresh->user_cancelled)->toBeTrue();

    expect(collect(app(RustWorker::class)->pushed)->where('job', 'dvr.post_process')->map(fn (array $push): array => [$push['data'], $push['delay_seconds']])->values()->all())
        ->toBe([[['recording_id' => $recording->id], 60]]);
});

it('deletes a PostProcessing recording — the state a cancelled in-progress recording is in when "Delete recording" chains cancel then delete', function () {
    $recording = DvrRecording::factory()
        ->for($this->setting, 'dvrSetting')
        ->for($this->user)
        ->for($this->channel)
        ->for($this->playlistAuth, 'playlistAuth')
        ->create([
            'status' => DvrRecordingStatus::PostProcessing,
            'user_cancelled' => true,
        ]);

    $response = $this->postJson(
        xtreamActionUrl($this->username, $this->password, 'delete_dvr_recording'),
        ['recording_id' => $recording->uuid]
    );

    $response->assertOk()->assertJson(['success' => true]);
    expect(DvrRecording::find($recording->id))->toBeNull();
});

it('releases the proxy broadcast when deleting a PostProcessing recording that still holds a proxy_network_id', function () {
    $recording = DvrRecording::factory()
        ->for($this->setting, 'dvrSetting')
        ->for($this->user)
        ->for($this->channel)
        ->for($this->playlistAuth, 'playlistAuth')
        ->create([
            'status' => DvrRecordingStatus::PostProcessing,
            'proxy_network_id' => 'test-network-id',
            'user_cancelled' => true,
        ]);

    $proxy = Mockery::mock(M3uProxyService::class);
    $proxy->shouldNotReceive('stopDvrBroadcast');
    $proxy->shouldReceive('cleanupDvrBroadcast')->once()->with('test-network-id')->andReturn(true);
    app()->instance(M3uProxyService::class, $proxy);

    $response = $this->postJson(
        xtreamActionUrl($this->username, $this->password, 'delete_dvr_recording'),
        ['recording_id' => $recording->uuid]
    );

    $response->assertOk()->assertJson(['success' => true]);
    expect(DvrRecording::find($recording->id))->toBeNull();
});

it('reproduces the TV app "Delete recording" flow — cancel then immediate delete releases the proxy broadcast exactly once, before post-processing ever runs', function () {
    $recording = DvrRecording::factory()
        ->for($this->setting, 'dvrSetting')
        ->for($this->user)
        ->for($this->channel)
        ->for($this->playlistAuth, 'playlistAuth')
        ->create([
            'status' => DvrRecordingStatus::Recording,
            'proxy_network_id' => 'test-network-id',
        ]);

    $proxy = Mockery::mock(M3uProxyService::class);
    $proxy->shouldReceive('stopDvrBroadcast')->once()->with('test-network-id')->andReturn(true);
    $proxy->shouldReceive('cleanupDvrBroadcast')->once()->with('test-network-id')->andReturn(true);
    app()->instance(M3uProxyService::class, $proxy);

    // AppShell._cancelAndDeleteRecording: cancel_dvr_recording immediately
    // followed by delete_dvr_recording, well before the queue worker could
    // ever pick up the delayed/callback-triggered post-processing job.
    $this->postJson(
        xtreamActionUrl($this->username, $this->password, 'cancel_dvr_recording'),
        ['recording_id' => $recording->uuid]
    )->assertOk();

    $this->postJson(
        xtreamActionUrl($this->username, $this->password, 'delete_dvr_recording'),
        ['recording_id' => $recording->uuid]
    )->assertOk()->assertJson(['success' => true]);

    expect(DvrRecording::find($recording->id))->toBeNull();

    // The safety-net post-processing was queued by cancel()'s finalizeStop(), but the row is
    // already gone: the Rust app's run finds no recording and releases nothing again
    // (rust-worker/tests/dvr_post_process.rs).
    expect(collect(app(RustWorker::class)->pushed)->where('job', 'dvr.post_process')->pluck('data')->all())
        ->toBe([['recording_id' => $recording->id]]);
});

it('rejects deleting a Scheduled or Recording recording — nothing has told the proxy to stop yet', function (DvrRecordingStatus $status) {
    $recording = DvrRecording::factory()
        ->for($this->setting, 'dvrSetting')
        ->for($this->user)
        ->for($this->channel)
        ->for($this->playlistAuth, 'playlistAuth')
        ->create(['status' => $status]);

    $response = $this->postJson(
        xtreamActionUrl($this->username, $this->password, 'delete_dvr_recording'),
        ['recording_id' => $recording->uuid]
    );

    $response->assertNotFound();
    expect(DvrRecording::find($recording->id))->not->toBeNull();
})->with([DvrRecordingStatus::Scheduled, DvrRecordingStatus::Recording]);
