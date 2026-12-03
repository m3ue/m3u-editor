<?php

/**
 * The hourly DVR retention run hands its work to the Rust worker when every enabled setting
 * keeps its recordings on a local disk; the worker's DvrRetentionEnforced callback sends the
 * "recordings missing" notifications.
 */

use App\Jobs\DvrRetentionCleanup;
use App\Jobs\RustWorker\DvrRetentionEnforced;
use App\Models\DvrSetting;
use App\Models\User;
use App\Services\DvrRetentionService;
use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;
use Illuminate\Support\Facades\Storage;

beforeEach(function () {
    Bus::fake();
    Notification::fake();
    $this->user = User::factory()->create();
});

function rustDvrRetentionWorker(): RustWorker
{
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    app()->instance(RustWorker::class, $worker);

    return $worker;
}

it('hands the run to the Rust worker with the settings\' local disk roots', function () {
    DvrSetting::factory()->create(['user_id' => $this->user->id, 'enabled' => true, 'storage_disk' => 'dvr']);
    $root = rtrim(Storage::disk('dvr')->path(''), '/');

    $worker = rustDvrRetentionWorker();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $name === 'dvr.retention'
        && $data['options'] === ['default_disk' => config('dvr.storage_disk'), 'disks' => ['dvr' => $root]])
        ->andReturn('id');
    $this->mock(DvrRetentionService::class, fn ($mock) => $mock->shouldNotReceive('runAll'));

    $job = new DvrRetentionCleanup;
    $job->setJob(Mockery::mock(QueueJob::class));
    $job->handle(app(DvrRetentionService::class));
});

it('keeps the run in PHP when a setting stores recordings on a disk that isn\'t local', function () {
    config(['filesystems.disks.remote' => ['driver' => 's3', 'bucket' => 'recordings']]);
    DvrSetting::factory()->create(['user_id' => $this->user->id, 'enabled' => true, 'storage_disk' => 'remote']);

    rustDvrRetentionWorker()->shouldNotReceive('push');
    $this->mock(DvrRetentionService::class, fn ($mock) => $mock->shouldReceive('runAll')->once());

    $job = new DvrRetentionCleanup;
    $job->setJob(Mockery::mock(QueueJob::class));
    $job->handle(app(DvrRetentionService::class));
});

it('tells the owner when files went missing during the worker\'s run', function () {
    $setting = DvrSetting::factory()->create(['user_id' => $this->user->id, 'enabled' => true]);
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new DvrRetentionEnforced)->handle($queueJob, ['result' => ['missing' => [['setting_id' => $setting->id, 'count' => 3]]], 'context' => []]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains($notification->data['body'], 'Files for 3 recordings are missing'));
});
