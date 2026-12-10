<?php

namespace App\Console\Commands;

use App\Services\RustWorker;
use App\Settings\GeneralSettings;
use Cron\CronExpression;
use Illuminate\Console\Command;

class RunScheduledBackups extends Command
{
    /**
     * The name and signature of the console command.
     *
     * @var string
     */
    protected $signature = 'app:run-scheduled-backups';

    /**
     * The console command description.
     *
     * @var string
     */
    protected $description = 'Run backups based on your settings';

    /**
     * Execute the console command.
     */
    public function handle(GeneralSettings $settings, RustWorker $worker): void
    {
        if ($settings->auto_backup_database) {
            // Check if due yet
            $isDue = (new CronExpression($settings->auto_backup_database_schedule))->isDue();
            if ($isDue) {
                $this->info('Running scheduled backups...');

                $max = $settings->auto_backup_database_max_backups;
                $deleteAfterDays = $settings->auto_backup_database_delete_after_days;

                // The worker creates the replacement backup first, then prunes to the
                // configured max/age limits once it exists, so a delayed or failed
                // backup can't leave zero backups available.
                $worker->push('backup.create', [
                    'include_files' => false,
                    'prune' => [
                        'max_backups' => $max,
                        'delete_after_days' => $deleteAfterDays,
                    ],
                ]);
            }
        }
    }
}
