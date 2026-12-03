<?php

namespace App\Jobs;

use App\Models\Network;
use App\Services\NetworkBroadcastService;
use App\Services\NetworkScheduleService;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Log;
use Throwable;

/**
 * Generates a network's programme schedule: after a content change, from the Generate
 * Schedule actions, and from the network commands. Every caller queues this job, so the
 * Rust worker (when enabled) generates every schedule.
 */
class RegenerateNetworkSchedule implements ShouldQueue
{
    use Queueable;

    public int $tries = 1;

    /**
     * @param  bool  $forceReset  Start the schedule fresh (see NetworkScheduleService::generateSchedule()).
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

    public function handle(NetworkScheduleService $scheduleService): void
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

        // The Rust worker generates the schedule; App\Jobs\RustWorker\NetworkScheduleGenerated
        // finishes it (notifications, broadcast restart)
        $rustWorker = app(RustWorker::class);
        if ($rustWorker->canHandOff($this)) {
            $rustWorker->push('network.schedule', [
                'options' => ['network_id' => $network->id, 'force_reset' => $this->forceReset],
                'timezone' => date_default_timezone_get(),
                'context' => [
                    'network_id' => $network->id,
                    'force_reset' => $this->forceReset,
                    'notify' => $this->notify,
                    'restart_broadcast' => $this->restartBroadcast,
                ],
            ]);

            return;
        }

        try {
            $programmes = $scheduleService->generateSchedule($network, forceReset: $this->forceReset);
        } catch (Throwable $e) {
            self::generationFailed($network, $e->getMessage(), $this->notify);

            return;
        }

        self::generated($network, $programmes, $this->forceReset, $this->notify, $this->restartBroadcast);
    }

    /**
     * After the schedule is generated (also run by App\Jobs\RustWorker\NetworkScheduleGenerated):
     * the log, the broadcast restart and the owner's notification.
     */
    public static function generated(Network $network, int $programmes, bool $forceReset, bool $notify, bool $restartBroadcast): void
    {
        $network->refresh();

        Log::info('Regenerated network schedule', [
            'network_id' => $network->id,
            'network_name' => $network->name,
            'programmes' => $programmes,
        ]);

        if ($restartBroadcast) {
            try {
                app(NetworkBroadcastService::class)->restart($network);
            } catch (Throwable $e) {
                Log::error('Failed to restart broadcast after schedule generation', [
                    'network_id' => $network->id,
                    'error' => $e->getMessage(),
                ]);
            }
        }

        if (! $notify || ! $network->user) {
            return;
        }

        $body = $forceReset
            ? __('Fresh schedule generated for :name.', ['name' => $network->name])
            : __('Schedule generated for :name.', ['name' => $network->name]);
        Notification::make()
            ->success()
            ->title(__('Schedule Generated'))
            ->body($body)
            ->broadcast($network->user);
        Notification::make()
            ->success()
            ->title(__('Schedule Generated'))
            ->body($body)
            ->sendToDatabase($network->user);
    }

    /**
     * The failure log and, when asked for, the owner's notification (also sent by
     * App\Jobs\RustWorker\NetworkScheduleGenerated).
     */
    public static function generationFailed(Network $network, string $message, bool $notify): void
    {
        Log::error('Failed to regenerate network schedule', [
            'network_id' => $network->id,
            'network_name' => $network->name,
            'error' => $message,
        ]);

        if (! $notify || ! $network->user) {
            return;
        }

        Notification::make()
            ->danger()
            ->title(__('Schedule generation failed'))
            ->body(__('Please view your notifications for details.'))
            ->broadcast($network->user);
        Notification::make()
            ->danger()
            ->title(__('Schedule generation failed'))
            ->body("{$network->name}: {$message}")
            ->sendToDatabase($network->user);
    }
}
