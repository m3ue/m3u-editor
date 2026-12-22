<?php

use App\Jobs\RestoreBackup;
use App\Listeners\DropPostgresFunctionsAfterBackupReset;
use App\Listeners\StripExtensionCommentsFromBackupDumps;
use App\Models\User;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Support\Facades\Artisan;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Event;
use Illuminate\Support\Facades\Notification as NotificationFacade;
use Illuminate\Support\Facades\Storage;
use Spatie\Backup\Tasks\Backup\DbDumperFactory;
use Wnx\LaravelBackupRestore\Events\DatabaseReset;
use Wnx\LaravelBackupRestore\PendingRestore;

beforeEach(function () {
    // The job notifies the first admin, which may be one the migrations created.
    User::factory()->admin()->create();
    $this->admin = User::where('is_admin', true)->first();
    NotificationFacade::fake();
});

it('reports a failed backup:restore instead of announcing it as restored', function () {
    // backup:restore (laravel-backup-restore v2) signals failure through its
    // exit code rather than by throwing.
    $calledCommands = [];
    Artisan::shouldReceive('call')->andReturnUsing(function (string $command) use (&$calledCommands): int {
        $calledCommands[] = $command;

        return $command === 'backup:restore' ? 1 : 0;
    });
    Artisan::shouldReceive('output')->andReturn("Import failed: psql exited with code 3.\n");

    dispatch_sync(new RestoreBackup('m3u-editor-backups/2026-11-18-08-00-00.zip'));

    expect($calledCommands)->toContain('backup:restore')
        ->not->toContain('migrate')
        ->toContain('up');

    NotificationFacade::assertNotSentTo($this->admin, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['title'] === 'Backup restored successfully');
    NotificationFacade::assertSentTo($this->admin, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['title'] === 'Backup restore failed'
        && str_contains($notification->data['body'], 'psql exited with code 3'));
});

it('registers the listener that drops app SQL functions after a backup reset', function () {
    expect(Event::hasListeners(DatabaseReset::class))->toBeTrue();
});

it('leaves non-pgsql connections alone after a backup reset', function () {
    // Use an explicit SQLite connection: CI runs the suite against Postgres, where
    // the default connection is pgsql and the listener would (correctly) query it.
    $connection = DB::connection('sqlite_testing');
    $connection->enableQueryLog();

    (new DropPostgresFunctionsAfterBackupReset)->handle(new DatabaseReset(
        PendingRestore::make(disk: 'local', backup: 'backup.zip', connection: 'sqlite_testing'),
    ));

    expect($connection->getQueryLog())->toBeEmpty();
});

it('still reports a failed restore when the users table is gone', function () {
    Artisan::shouldReceive('call')->andReturnUsing(fn (string $command): int => $command === 'backup:restore' ? 1 : 0);
    Artisan::shouldReceive('output')->andReturn('Restore failed.');

    // Simulate a restore that wiped the database before failing. Renaming
    // (rather than dropping) works on Postgres despite foreign keys to users.
    DB::connection()->getSchemaBuilder()->rename('users', 'users_before_restore');

    dispatch_sync(new RestoreBackup('m3u-editor-backups/2026-11-18-08-00-00.zip'));

    NotificationFacade::assertNothingSent();
});

it('strips extension comments from a plain-SQL dump without touching table data', function () {
    $dump = implode("\n", [
        'CREATE EXTENSION IF NOT EXISTS fuzzystrmatch WITH SCHEMA public;',
        "COMMENT ON EXTENSION fuzzystrmatch IS 'determine similarities and distance between strings';",
        "COMMENT ON EXTENSION pg_trgm IS 'text similarity measurement and index searching based on trigrams';",
        "COMMENT ON TABLE public.channels IS 'kept';",
        'COPY public.notes (id, body) FROM stdin;',
        "1\tCOMMENT ON EXTENSION pg_trgm IS 'row data';",
        '\.',
        '',
    ]);

    $path = tempnam(sys_get_temp_dir(), 'dump');
    file_put_contents($path, $dump);

    (new StripExtensionCommentsFromBackupDumps)->stripExtensionComments($path);

    expect(file_get_contents($path))->toBe(implode("\n", [
        'CREATE EXTENSION IF NOT EXISTS fuzzystrmatch WITH SCHEMA public;',
        "COMMENT ON TABLE public.channels IS 'kept';",
        'COPY public.notes (id, body) FROM stdin;',
        "1\tCOMMENT ON EXTENSION pg_trgm IS 'row data';",
        '\.',
        '',
    ]))->and(file_exists($path.'.tmp'))->toBeFalse();

    unlink($path);
});

it('leaves custom-format dumps untouched', function () {
    $path = tempnam(sys_get_temp_dir(), 'dump');
    file_put_contents($path, "PGDMP\x01\x0fCOMMENT ON EXTENSION pg_trgm IS 'x';\n");

    (new StripExtensionCommentsFromBackupDumps)->stripExtensionComments($path);

    expect(file_get_contents($path))->toBe("PGDMP\x01\x0fCOMMENT ON EXTENSION pg_trgm IS 'x';\n");

    unlink($path);
});

it('strips extension comments from unpacked pgsql dumps after a backup reset', function () {
    Storage::fake('local');

    $pendingRestore = PendingRestore::make(disk: 'local', backup: 'backup.zip', connection: 'pgsql');
    $dumpPath = $pendingRestore->getPathToLocalDecompressedBackup().'/db-dumps/postgresql-m3ue.sql';
    Storage::disk('local')->put($dumpPath, "COMMENT ON EXTENSION fuzzystrmatch IS 'x';\nSELECT 1;\n");

    (new StripExtensionCommentsFromBackupDumps)->handle(new DatabaseReset($pendingRestore));

    expect(Storage::disk('local')->get($dumpPath))->toBe("SELECT 1;\n");
});

it('leaves dumps alone for non-pgsql connections after a backup reset', function () {
    Storage::fake('local');

    $pendingRestore = PendingRestore::make(disk: 'local', backup: 'backup.zip', connection: 'sqlite_testing');
    $dumpPath = $pendingRestore->getPathToLocalDecompressedBackup().'/db-dumps/sqlite-database.sql';
    Storage::disk('local')->put($dumpPath, "COMMENT ON EXTENSION fuzzystrmatch IS 'x';\n");

    (new StripExtensionCommentsFromBackupDumps)->handle(new DatabaseReset($pendingRestore));

    expect(Storage::disk('local')->get($dumpPath))->toBe("COMMENT ON EXTENSION fuzzystrmatch IS 'x';\n");
});

it('dumps pgsql backups without comments', function () {
    $dumper = DbDumperFactory::createFromConnection('pgsql');

    expect($dumper->getDumpCommand('dump.sql'))->toContain('--no-comments');
});
