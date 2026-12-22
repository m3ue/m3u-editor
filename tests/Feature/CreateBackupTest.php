<?php

use App\Jobs\CreateBackup;
use App\Listeners\BackupFailed;
use App\Models\User;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Queue\Middleware\WithoutOverlapping;
use Illuminate\Support\Facades\Artisan;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Notification as NotificationFacade;
use Spatie\Backup\Events\BackupHasFailed;

beforeEach(function () {
    // The job notifies the first admin, which may be one the migrations created.
    User::factory()->admin()->create();
    $this->admin = User::where('is_admin', true)->first();
    NotificationFacade::fake();
});

it('does not announce a failed backup:run as created', function () {
    // backup:run signals failure through its exit code (and the BackupHasFailed event)
    // rather than by throwing.
    Artisan::shouldReceive('call')->once()->with('backup:run', ['--only-db' => true])->andReturn(1);
    Artisan::shouldReceive('output')->andReturn("Backup failed because: pg_dump: error: aborting because of server version mismatch.\n");

    dispatch_sync(new CreateBackup);

    NotificationFacade::assertNotSentTo($this->admin, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['title'] === 'Backup created');
});

it('announces a successful backup:run as created', function () {
    Artisan::shouldReceive('call')->once()->with('backup:run', ['--only-db' => false])->andReturn(0);

    dispatch_sync(new CreateBackup(includeFiles: true));

    NotificationFacade::assertSentTo($this->admin, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['title'] === 'Backup created');
});

it('tells the admin why a backup failed', function () {
    (new BackupFailed)->handle(new BackupHasFailed(new Exception('pg_dump: error: aborting because of server version mismatch')));

    NotificationFacade::assertSentTo($this->admin, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['title'] === 'Backup failed'
        && str_contains($notification->data['body'], 'server version mismatch'));
});

it('keeps waiting for a running backup instead of failing the chained import', function () {
    // The database driver counts attempts across releases like a real worker; sync does not.
    config(['queue.default' => 'database']);

    $backupRuns = 0;
    Artisan::command('backup:run {--only-db}', function () use (&$backupRuns): int {
        $backupRuns++;

        return 0;
    });

    Cache::forget('backup-chain-continued');
    Cache::forget('backup-chain-failed');

    // Another backup holds the overlap lock
    $overlapping = new WithoutOverlapping('create-backup');
    $lock = Cache::lock($overlapping->getLockKey(new CreateBackup), 3600);
    expect($lock->get())->toBeTrue();

    Bus::chain([
        new CreateBackup,
        fn () => Cache::put('backup-chain-continued', true),
    ])->catch(fn (Throwable $e) => Cache::put('backup-chain-failed', $e->getMessage()))->dispatch();

    // Collide more often than the two attempts the job used to be limited to
    foreach (range(1, 5) as $collision) {
        $this->artisan('queue:work', ['--once' => true]);
        $this->travel(61)->seconds();
    }

    expect(Cache::get('backup-chain-failed'))->toBeNull()
        ->and($backupRuns)->toBe(0);

    $lock->release();

    // The waiting backup, then the job chained after it
    $this->artisan('queue:work', ['--once' => true]);
    $this->artisan('queue:work', ['--once' => true]);

    expect($backupRuns)->toBe(1)
        ->and(Cache::get('backup-chain-continued'))->toBeTrue()
        ->and(Cache::get('backup-chain-failed'))->toBeNull();
});

it('stops waiting for its turn before the playlist would be reset as stuck', function () {
    config(['dev.stuck_processing_minutes' => 240]);
    $this->freezeTime();

    expect((new CreateBackup)->retryUntil())
        ->toBeLessThan(now()->addMinutes(240))
        ->toBeGreaterThan(now()->addHour());
});
