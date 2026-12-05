<?php

namespace App\Jobs\RustWorker;

use App\Models\Network;
use App\Services\NetworkBroadcastService;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;
use Throwable;

/**
 * Pushed onto the `default` queue by the Rust app when m3u-proxy reports a network broadcast's
 * FFmpeg exited (the broadcast callback route): the next programme starts, or the broadcast
 * recovers with backoff (NetworkBroadcastService::handleProgrammeEnded() and
 * handleBroadcastFailed()).
 */
class NetworkBroadcastCallbackReceived
{
    /**
     * @param  array{network_id: int, event: 'programme_ended'|'broadcast_failed', data: array<string, mixed>}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $network = Network::find((int) $data['network_id']);

        if ($network) {
            $service = app(NetworkBroadcastService::class);

            try {
                match ($data['event']) {
                    'programme_ended' => $service->handleProgrammeEnded($network, (array) $data['data']),
                    'broadcast_failed' => $service->handleBroadcastFailed($network, (array) $data['data']),
                };
            } catch (Throwable $e) {
                Log::error('Error handling broadcast callback', [
                    'network_id' => $network->id,
                    'event' => $data['event'],
                    'exception_class' => $e::class,
                    'exception_code' => $e->getCode(),
                ]);
            }
        }

        $job->delete();
    }
}
