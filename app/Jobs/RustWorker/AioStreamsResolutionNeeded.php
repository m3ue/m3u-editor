<?php

namespace App\Jobs\RustWorker;

use App\Jobs\ResolveAioStreamsChannel;
use App\Jobs\ResolveAioStreamsEpisode;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust app when the m3u-proxy failover resolver ran out
 * of failovers for an AIOStreams-backed channel or episode (M3uProxyService::resolveFailoverUrl()
 * and resolveEpisodeFailoverUrl()): fresh candidates are resolved for the next playback attempt.
 */
class AioStreamsResolutionNeeded
{
    /**
     * @param  array{type: 'channel'|'episode', id: int}  $data
     */
    public function handle(Job $job, array $data): void
    {
        match ($data['type']) {
            'episode' => ResolveAioStreamsEpisode::dispatch((int) $data['id']),
            default => ResolveAioStreamsChannel::dispatch((int) $data['id']),
        };

        $job->delete();
    }
}
