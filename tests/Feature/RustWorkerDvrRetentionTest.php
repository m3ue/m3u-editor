<?php

/**
 * The hourly DVR retention run hands its work to the Rust worker with the enabled settings'
 * local disks (the dvr-retention parity suite checks the run), and the worker sends the
 * "recordings missing" notifications itself (rust-worker/src/dvr/retention.rs).
 */

use App\Models\DvrSetting;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;

beforeEach(function () {
    Bus::fake();
    $this->user = User::factory()->create();
});

it('hands the run to the Rust worker with the settings\' local disk roots', function () {
    DvrSetting::factory()->create(['user_id' => $this->user->id, 'enabled' => true, 'storage_disk' => 'dvr']);
    $root = rtrim(Storage::disk('dvr')->path(''), '/');

    // Only what the code under test hands the worker, not the fixture playlists' imports
    app(RustWorker::class)->pushed = [];
    app(RustWorker::class)->enforceDvrRetention();

    expect(app(RustWorker::class)->pushed)->toHaveCount(1)
        ->and(app(RustWorker::class)->pushed[0]['job'])->toBe('dvr.retention')
        ->and(app(RustWorker::class)->pushed[0]['data']['options'])->toBe(['default_disk' => config('dvr.storage_disk'), 'disks' => ['dvr' => $root]]);
});

it('leaves out a disk that isn\'t local, so the worker skips its settings', function () {
    config(['filesystems.disks.remote' => ['driver' => 's3', 'bucket' => 'recordings']]);
    DvrSetting::factory()->create(['user_id' => $this->user->id, 'enabled' => true, 'storage_disk' => 'remote']);
    Log::spy();

    // Only what the code under test hands the worker, not the fixture playlists' imports
    app(RustWorker::class)->pushed = [];
    app(RustWorker::class)->enforceDvrRetention();

    expect(app(RustWorker::class)->pushed[0]['data']['options']['disks'])->toBe(['dvr' => rtrim(Storage::disk('dvr')->path(''), '/')]);
    Log::shouldHaveReceived('warning')->with("DVR retention: skipping the recordings on disk [remote], which isn't a local disk");
});
