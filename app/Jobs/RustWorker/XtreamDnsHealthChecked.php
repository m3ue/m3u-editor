<?php

namespace App\Jobs\RustWorker;

use App\Jobs\CheckXtreamDnsHealth;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust worker once it checked a playlist's Xtream URLs
 * (`xtream.dns-health`): caches the results for the status panel, as CheckXtreamDnsHealth does.
 */
class XtreamDnsHealthChecked
{
    /**
     * @param  array{result: array<int, array<string, mixed>>, context: array{playlist_id: int}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        CheckXtreamDnsHealth::storeResults($data['context']['playlist_id'], $data['result']);
        $job->delete();
    }
}
