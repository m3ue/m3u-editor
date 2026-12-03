<?php

namespace App\Jobs\RustWorker;

use App\Jobs\RegenerateNetworkSchedule;
use App\Models\Network;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust worker once it generated a network's schedule
 * (`network.schedule`): finishes RegenerateNetworkSchedule (log, broadcast restart,
 * notifications). A failed generation was rolled back, as the PHP service's transaction is.
 */
class NetworkScheduleGenerated
{
    /**
     * @param  array{result: array{programmes: int}, context: array{network_id: int, force_reset: bool, notify: bool, restart_broadcast: bool}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        $network = Network::find($context['network_id']);
        if ($network !== null) {
            RegenerateNetworkSchedule::generated($network, (int) $data['result']['programmes'], $context['force_reset'], $context['notify'], $context['restart_broadcast']);
        }

        $job->delete();
    }

    /**
     * @param  array{result: array{message: string}, context: array{network_id: int, notify: bool}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        $network = Network::find($data['context']['network_id']);
        if ($network !== null) {
            RegenerateNetworkSchedule::generationFailed($network, $data['result']['message'], $data['context']['notify']);
        }

        $job->delete();
    }
}
