<?php

namespace App\Console\Commands;

use App\Enums\DvrRecordingStatus;
use App\Models\DvrRecording;
use App\Models\DvrRecordingRule;
use App\Services\RustWorker;
use Illuminate\Console\Command;

class DvrSchedulerTick extends Command
{
    /**
     * The name and signature of the console command.
     *
     * @var string
     */
    protected $signature = 'app:dvr-scheduler-tick';

    /**
     * The console command description.
     *
     * @var string
     */
    protected $description = 'Trigger and stop scheduled DVR recordings that are due';

    /**
     * Execute the console command.
     *
     * Runs within the scheduler process, mirroring app:refresh-playlist and app:refresh-epg,
     * so an idle tick (no enabled rules, no active recordings) never shows up as a job. Otherwise
     * the Rust app's `dvr.tick` starts due recordings, stops ended ones and resumes lost ones.
     */
    public function handle(RustWorker $worker): void
    {
        $hasRules = DvrRecordingRule::enabled()->exists();
        $hasActiveRecordings = DvrRecording::query()->whereIn('status', [
            DvrRecordingStatus::Scheduled,
            DvrRecordingStatus::Recording,
            DvrRecordingStatus::PostProcessing,
        ])->exists();

        if (! $hasRules && ! $hasActiveRecordings) {
            return;
        }

        $worker->tickDvrScheduler();
    }
}
