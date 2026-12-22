<?php

namespace App\Jobs;

use App\Models\User;
use App\Services\PostgresDumpBinaryResolver;
use DateTimeInterface;
use Exception;
use Filament\Notifications\Notification;
use Illuminate\Console\Command;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Queue\Middleware\WithoutOverlapping;
use Illuminate\Support\Facades\Artisan;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Str;

class CreateBackup implements ShouldQueue
{
    use Queueable;

    // Waiting for the overlap lock counts as an attempt, so retryUntil() bounds the
    // waiting and $maxExceptions bounds real failures (exceptions, timeouts).
    public $maxExceptions = 2;

    // Giving a timeout of 60 minutes to the Job to process the mapping.
    // Large database dumps (multi-GB) can take well beyond 10 minutes; a
    // timeout kill mid-dump orphans the partial file in storage/app/backup-temp
    // since it skips Spatie's own cleanup path.
    public $timeout = 60 * 60;

    /**
     * Create a new job instance.
     */
    public function __construct(public bool $includeFiles = false)
    {
        //
    }

    /**
     * Prevent concurrent backups. Spatie's BackupJob always uses a fixed temp
     * directory name ('temp') with force-recreate, so two overlapping runs will
     * delete each other's working directory mid-write, causing ZipArchive::close()
     * to fail with "Renaming temporary file failed: No such file or directory".
     *
     * @return array<int, WithoutOverlapping>
     */
    public function middleware(): array
    {
        return [(new WithoutOverlapping('create-backup'))->releaseAfter(15)->expireAfter($this->timeout + 60)];
    }

    /**
     * How long a backup may keep waiting for its turn. This job also runs ahead of
     * playlist imports, where failing it cancels the import chained after it.
     *
     * The wait must end before RefreshPlaylist treats the waiting playlist as stuck
     * (dev.stuck_processing_minutes) and dispatches a fresh import; otherwise the
     * original chain could later run alongside the new one.
     */
    public function retryUntil(): DateTimeInterface
    {
        $stuckMinutes = (int) config('dev.stuck_processing_minutes', 240);

        return now()->addMinutes(max($stuckMinutes - 30, 15));
    }

    /**
     * Execute the job.
     */
    public function handle(PostgresDumpBinaryResolver $dumpBinaryResolver): void
    {
        try {
            foreach (config('backup.backup.source.databases', []) as $connection) {
                $dumpBinaryResolver->configure($connection);
            }

            // Create a new backup. backup:run reports a failure (e.g. a pg_dump older than
            // the server) through its exit code and Spatie's BackupHasFailed event rather
            // than by throwing. The event's listener (App\Listeners\BackupFailed) already
            // tells the admin why, so a failed run just must not be announced as created.
            $exitCode = Artisan::call('backup:run', [
                '--only-db' => ! $this->includeFiles,
            ]);
            if ($exitCode !== Command::SUCCESS) {
                logger()->error('Failed to create backup', ['exit_code' => $exitCode, 'output' => trim(Artisan::output())]);

                return;
            }

            // Notify the admin that the backup was restored
            $user = User::where('is_admin', true)->first();
            if ($user) {
                $message = 'Backup created successfully';
                Notification::make()
                    ->success()
                    ->title('Backup created')
                    ->body($message)
                    ->broadcast($user);
                Notification::make()
                    ->success()
                    ->title('Backup created')
                    ->body($message)
                    ->sendToDatabase($user);
            }
        } catch (Exception $e) {
            // Log the error
            logger()->error('Failed to create backup', ['error' => $e->getMessage()]);

            // Notify the admin that the backup was restored
            $user = User::where('is_admin', true)->first();
            if ($user) {
                $message = "Backup create failed: {$e->getMessage()}";
                Notification::make()
                    ->danger()
                    ->title('Backup create failed')
                    ->body('Backup create failed, please check the error logs for details')
                    ->broadcast($user);
                Notification::make()
                    ->danger()
                    ->title('Backup create failed')
                    ->body(Str::limit($message, 500))
                    ->sendToDatabase($user);
            }
        }
    }

    /**
     * Handle a job failure.
     */
    public function failed(\Throwable $exception): void
    {
        Log::error("Backup creation failed: {$exception->getMessage()}");
    }
}
