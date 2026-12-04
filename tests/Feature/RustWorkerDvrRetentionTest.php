<?php

/**
 * The hourly DVR retention run hands its work to the Rust worker with the enabled settings'
 * local disks (the dvr-retention parity suite checks the run); the worker's
 * DvrRetentionEnforced callback sends the "recordings missing" notifications.
 */

use App\Jobs\DvrRetentionCleanup;
use App\Jobs\RustWorker\DvrRetentionEnforced;
use App\Models\DvrSetting;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Notification;
use Illuminate\Support\Facades\Storage;

beforeEach(function () {
    Bus::fake();
    Notification::fake();
    $this->user = User::factory()->create();
});

it('hands the run to the Rust worker with the settings\' local disk roots', function () {
    DvrSetting::factory()->create(['user_id' => $this->user->id, 'enabled' => true, 'storage_disk' => 'dvr']);
    $root = rtrim(Storage::disk('dvr')->path(''), '/');

    (new DvrRetentionCleanup)->handle();

    expect(app(RustWorker::class)->pushed)->toHaveCount(1)
        ->and(app(RustWorker::class)->pushed[0]['job'])->toBe('dvr.retention')
        ->and(app(RustWorker::class)->pushed[0]['data']['options'])->toBe(['default_disk' => config('dvr.storage_disk'), 'disks' => ['dvr' => $root]]);
});

it('leaves out a disk that isn\'t local, so the worker skips its settings', function () {
    config(['filesystems.disks.remote' => ['driver' => 's3', 'bucket' => 'recordings']]);
    DvrSetting::factory()->create(['user_id' => $this->user->id, 'enabled' => true, 'storage_disk' => 'remote']);
    Log::spy();

    (new DvrRetentionCleanup)->handle();

    expect(app(RustWorker::class)->pushed[0]['data']['options']['disks'])->toBe(['dvr' => rtrim(Storage::disk('dvr')->path(''), '/')]);
    Log::shouldHaveReceived('warning')->with("DVR retention: skipping the recordings on disk [remote], which isn't a local disk");
});

it('tells the owner when files went missing during the worker\'s run', function () {
    $setting = DvrSetting::factory()->create(['user_id' => $this->user->id, 'enabled' => true]);
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new DvrRetentionEnforced)->handle($queueJob, ['result' => ['missing' => [['setting_id' => $setting->id, 'count' => 3]]], 'context' => []]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains($notification->data['body'], 'Files for 3 recordings are missing'));
});
