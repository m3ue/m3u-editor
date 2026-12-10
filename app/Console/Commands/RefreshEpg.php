<?php

namespace App\Console\Commands;

use App\Enums\EpgSourceType;
use App\Enums\Status;
use App\Models\Epg;
use App\Services\RustWorker;
use App\Settings\GeneralSettings;
use Cron\CronExpression;
use Illuminate\Console\Command;

class RefreshEpg extends Command
{
    /**
     * Shortest gap between scheduled Schedules Direct syncs. SD asks clients not to
     * sync more often than hourly; with MD5 change detection more gains nothing.
     */
    public const SCHEDULES_DIRECT_MIN_SYNC_MINUTES = 60;

    /**
     * The name and signature of the console command.
     *
     * @var string
     */
    protected $signature = 'app:refresh-epg {epg?} {force?}';

    /**
     * The console command description.
     *
     * @var string
     */
    protected $description = 'Refresh EPGs in batch (or specific EPG when ID provided)';

    /**
     * Execute the console command.
     */
    public function handle()
    {
        $epgId = $this->argument('epg');
        if ($epgId) {
            $force = $this->argument('force') ?? false;
            $this->info("Refreshing EPG with ID: {$epgId}");
            $epg = Epg::findOrFail($epgId);
            app(RustWorker::class)->processEpgImport($epg, (bool) $force);
            $this->info('Dispatched EPG for refresh');
        } else {
            $this->info('Refreshing all EPGs');
            // Auto-reset stuck EPGs (processing for too long).
            //
            // Use processing_started_at rather than updated_at because import jobs
            // continuously refresh updated_at via progress updates, preventing the
            // updated_at check from ever triggering on actively-running stuck jobs.
            // Fall back to updated_at when processing_started_at is null (legacy runs).
            $stuckMinutes = (int) config('dev.stuck_processing_minutes', 240);
            $stuckThreshold = now()->subMinutes($stuckMinutes);

            Epg::query()
                ->where('status', Status::Processing)
                ->where(function ($query) use ($stuckThreshold) {
                    $query
                        ->where('processing_started_at', '<', $stuckThreshold)
                        ->orWhere(function ($q) use ($stuckThreshold) {
                            $q->whereNull('processing_started_at')
                                ->where('updated_at', '<', $stuckThreshold);
                        });
                })
                ->each(function (Epg $epg) {
                    $epg->update([
                        'status' => Status::Pending,
                        'synced' => null,
                        'processing' => false,
                        'processing_started_at' => null,
                    ]);
                });

            // Next, let's get all EPGs that are not currently processing and check if they are due for a sync
            $epgs = Epg::query()->where([
                ['status', '!=', Status::Processing],
                ['auto_sync', '=', true],
            ]);

            $totalEpgs = $epgs->count();
            if ($totalEpgs === 0) {
                $this->info('No EPGs ready refresh');

                return;
            }

            $count = 0;
            $failedRetryCooldown = app(GeneralSettings::class)->failedRetryCooldownMinutes();
            $epgs->get()->each(function (Epg $epg) use (&$count, $failedRetryCooldown) {
                $interval = $epg->sync_interval === '24hr' ? '0 0 * * *' : $epg->sync_interval;
                $cronExpression = new CronExpression($interval);

                // Skip Schedules Direct EPGs while SchedulesDirect is disabled.
                if ($epg->isSchedulesDirectDisabled()) {
                    return;
                }

                // Skip Schedules Direct EPGs that are in a provider login-limit
                // (4009/4010) cooldown or server-error backoff: dispatching would
                // just re-trigger a /token request and keep the account
                // rate-limited. It resumes on its own once the cooldown clears.
                if ($epg->isInSchedulesDirectLoginCooldown()) {
                    return;
                }

                // Skip Schedules Direct EPGs whose login was permanently rejected
                // (expired, invalid user, disabled or inactive account). Retrying
                // cannot succeed; they resume once the user updates the
                // credentials or uses "Retry SchedulesDirect Login".
                if ($epg->isSchedulesDirectAuthBlocked()) {
                    return;
                }

                // Gate failed retries behind a cooldown to prevent CPU runaway
                $isFailed = $epg->status === Status::Failed;
                $cooldownPassed = $epg->updated_at->diffInMinutes(now()) >= $failedRetryCooldown;

                // Enforce Schedules Direct's minimum sync gap whatever the cron says.
                // Failed syncs also stamp `synced`, so only a successful one starts
                // the wait: retries keep the failed-retry cooldown and SD's backoff.
                if (! $isFailed
                    && $epg->source_type === EpgSourceType::SCHEDULES_DIRECT
                    && $epg->synced?->isAfter(now()->subMinutes(self::SCHEDULES_DIRECT_MIN_SYNC_MINUTES))) {
                    return;
                }

                if ($isFailed && ! $cooldownPassed) {
                    return;
                }

                $force = $isFailed;
                $lastRun = $force ? now()->subYears(1) : ($epg->synced ?? now()->subYears(1));
                $nextDue = $cronExpression->getNextRunDate($lastRun->toDateTimeImmutable());

                if (now() >= $nextDue) {
                    $count++;
                    app(RustWorker::class)->processEpgImport($epg, (bool) $force);
                }
            });
            $this->info('Dispatched '.$count.' epgs for refresh');
        }
    }
}
