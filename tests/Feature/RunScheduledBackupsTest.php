<?php

use App\Services\RustWorker;
use App\Settings\GeneralSettings;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Tests\Support\RecordingRustWorker;

uses(RefreshDatabase::class);

function runScheduledBackupsSettings(bool $enabled): void
{
    $settings = new GeneralSettings;
    $settings->auto_backup_database = $enabled;
    $settings->auto_backup_database_schedule = '* * * * *';
    $settings->auto_backup_database_max_backups = 3;
    $settings->auto_backup_database_delete_after_days = 7;
    app()->instance(GeneralSettings::class, $settings);
}

it('queues a backup that prunes to the configured limits once it exists', function () {
    runScheduledBackupsSettings(enabled: true);

    $this->artisan('app:run-scheduled-backups')->assertExitCode(0);

    $worker = app(RustWorker::class);
    assert($worker instanceof RecordingRustWorker);
    expect($worker->pushedData('backup.create'))->toBe([[
        'include_files' => false,
        'prune' => ['max_backups' => 3, 'delete_after_days' => 7],
    ]]);
});

it('queues nothing when scheduled backups are off', function () {
    runScheduledBackupsSettings(enabled: false);

    $this->artisan('app:run-scheduled-backups')->assertExitCode(0);

    $worker = app(RustWorker::class);
    assert($worker instanceof RecordingRustWorker);
    expect($worker->pushedData('backup.create'))->toBe([]);
});
