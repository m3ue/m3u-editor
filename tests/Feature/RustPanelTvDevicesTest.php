<?php

/**
 * The TV device panel actions (App\Panel\TvDevices\...), run in-process as the SQLite tests do:
 * the Rust app serves the same contract (rust-worker/src/http/handlers/panel/tv_devices.rs), held to it
 * by the http parity suite.
 */

use App\Events\DeviceDeregisteredEvent;
use App\Models\Playlist;
use App\Models\TvDevice;
use App\Models\User;
use App\Panel\TvDevices\LogOutTvDevices;
use App\Panel\TvDevices\RestoreTvDevices;
use App\Panel\TvDevices\RevokeTvDevices;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Event;
use Illuminate\Support\Facades\Http;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    Event::fake([DeviceDeregisteredEvent::class]);
    $this->admin = User::factory()->admin()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->admin)->create());
    $this->device = fn (array $attributes = []) => TvDevice::factory()->for($this->playlist, 'notifiable')->create($attributes);
});

it('is for admins only', function () {
    $device = ($this->device)();

    expect(fn () => LogOutTvDevices::run(['ids' => [$device->id]], User::factory()->create()))
        ->toThrow(HttpException::class, 'This action is unauthorized.')
        ->and(fn () => LogOutTvDevices::run(['ids' => [999999]], $this->admin))
        ->toThrow(HttpException::class, 'TvDevice not found.');
});

it('skips revoked devices and apps too old for the remote sign out', function () {
    $current = ($this->device)(['app_version' => '1.2.0']);
    $old = ($this->device)(['app_version' => '1.1.1']);
    $unknown = ($this->device)(['app_version' => null]);
    $revoked = ($this->device)(['revoked_at' => now()]);
    $ids = ['ids' => [$current->id, $old->id, $unknown->id, $revoked->id]];

    expect(LogOutTvDevices::run($ids, $this->admin))
        ->toBe(['signed_out' => [$current->id], 'skipped' => [$old->id, $unknown->id, $revoked->id]])
        ->and($current->fresh()->revoked_at)->toBeNull()
        ->and(RevokeTvDevices::run($ids, $this->admin))
        ->toBe(['revoked' => [$current->id], 'skipped' => [$old->id, $unknown->id, $revoked->id]])
        ->and($current->fresh()->revoked_at)->not->toBeNull();
    Event::assertDispatchedTimes(DeviceDeregisteredEvent::class, 2);

    expect(RestoreTvDevices::run($ids, $this->admin))
        ->toBe(['restored' => [$current->id, $revoked->id], 'skipped' => [$old->id, $unknown->id]])
        ->and($revoked->fresh()->revoked_at)->toBeNull();
});
