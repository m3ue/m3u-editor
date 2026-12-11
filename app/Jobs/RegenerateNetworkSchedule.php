<?php

namespace App\Jobs;

use App\Models\Network;
use App\Services\RustWorker;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Log;

/**
 * Generates a network's programme schedule: from the Generate Schedule actions and the
 * network commands (run inline), and after a content change (queueAfterContentChange()).
 * The Rust worker generates every schedule.
 */
class RegenerateNetworkSchedule
{
    use Queueable;

    /**
     * How long after a content change the schedule is generated, so a bulk add is in.
     */
    public const CONTENT_CHANGE_DELAY_SECONDS = 3;

    /**
     * @param  bool  $forceReset  Start the schedule fresh, instead of continuing after the programme airing now.
     * @param  bool  $requested  Asked for by a user or command: runs whatever the network's auto-regenerate setting.
     * @param  bool  $notify  Notify the network's owner when the schedule is generated (or failed).
     * @param  bool  $restartBroadcast  Restart the network's broadcast once the schedule is generated.
     */
    public function __construct(
        public readonly int $networkId,
        public readonly bool $forceReset = false,
        public readonly bool $requested = false,
        public readonly bool $notify = false,
        public readonly bool $restartBroadcast = false,
    ) {}

    public function handle(): void
    {
        $network = Network::find($this->networkId);

        if (! $network) {
            return;
        }

        if (! $this->requested) {
            if (! in_array($network->schedule_type, ['sequential', 'shuffle'])) {
                return;
            }

            if ($network->auto_regenerate_schedule === false) {
                return;
            }

            Log::info('Regenerating network schedule after content change', [
                'network_id' => $network->id,
                'network_name' => $network->name,
                'schedule_type' => $network->schedule_type,
            ]);
        }

        $this->pushToWorker();
    }

    /**
     * Generate the network's schedule a few seconds after its content changed. The model
     * events check the network's schedule type and auto-regenerate setting first. One
     * regeneration waits per network, so a bulk add generates the schedule once.
     */
    public static function queueAfterContentChange(Network $network): void
    {
        if (! Cache::add("network-schedule:regenerate:{$network->id}", true, self::CONTENT_CHANGE_DELAY_SECONDS)) {
            return;
        }

        Log::info('Regenerating network schedule after content change', [
            'network_id' => $network->id,
            'network_name' => $network->name,
            'schedule_type' => $network->schedule_type,
        ]);

        (new self($network->id))->pushToWorker(self::CONTENT_CHANGE_DELAY_SECONDS);
    }

    /**
     * Hand the schedule to the Rust worker, which also sends the notifications and restarts
     * the broadcast when asked to.
     */
    private function pushToWorker(int $delaySeconds = 0): void
    {
        app(RustWorker::class)->push('network.schedule', [
            'options' => ['network_id' => $this->networkId, 'force_reset' => $this->forceReset],
            'timezone' => date_default_timezone_get(),
            'context' => [
                'network_id' => $this->networkId,
                'force_reset' => $this->forceReset,
                'notify' => $this->notify,
                'restart_broadcast' => $this->restartBroadcast,
            ],
        ], delaySeconds: $delaySeconds);
    }
}
