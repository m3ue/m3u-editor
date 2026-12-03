<?php

namespace App\Jobs\RustWorker;

use App\Models\DvrSetting;
use App\Services\DvrRetentionService;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `default` queue by the Rust worker once it enforced the DVR retention
 * policies (`dvr.retention`): tells each owner whose recordings' files newly went missing.
 */
class DvrRetentionEnforced
{
    /**
     * @param  array{result: array{missing: list<array{setting_id: int, count: int}>}, context: array<string, mixed>}  $data
     */
    public function handle(Job $job, array $data): void
    {
        foreach ($data['result']['missing'] as $missing) {
            $setting = DvrSetting::find($missing['setting_id']);
            if ($setting !== null) {
                DvrRetentionService::notifyFilesMissing($setting, $missing['count']);
            }
        }

        $job->delete();
    }

    /**
     * @param  array{result: array{message: string}, context: array<string, mixed>}  $data
     */
    public function failed(Job $job, array $data): void
    {
        Log::error("DVR retention failed: {$data['result']['message']}");

        $job->delete();
    }
}
