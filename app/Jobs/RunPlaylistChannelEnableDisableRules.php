<?php

namespace App\Jobs;

use App\Models\Channel;
use App\Models\Playlist;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

class RunPlaylistChannelEnableDisableRules implements ShouldQueue
{
    use Queueable;

    /**
     * The number of seconds the job can run before timing out.
     */
    public int $timeout = 900;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public Playlist $playlist,
    ) {
        //
    }

    /**
     * Execute the job.
     *
     * Re-evaluates every non-custom channel of the playlist against the saved
     * enable/disable rules. Rules run in order and the last matching rule wins;
     * channels that match no rule keep their current enabled state. This runs
     * on every sync so channels whose provider renames them between syncs
     * (e.g. "LIVE EVENT 01 | NO EVENT TODAY" placeholders) flip automatically.
     */
    public function handle(): void
    {
        $rules = collect($this->playlist->channel_enable_rules ?? [])
            ->filter(fn (array $rule): bool => ($rule['enabled'] ?? false) && filled($rule['pattern'] ?? null))
            ->values();

        if ($rules->isEmpty()) {
            return;
        }

        // Queued on its own (outside the sync pipeline): the Rust worker runs the rules and its
        // PlaylistRulesRun sends the summary and resumes this job's chain
        $rustWorker = app(RustWorker::class);
        $rustWorker->runChannelEnableRules($this->playlist, ['sync_run_id' => null, 'chain' => $rustWorker->takeChain($this)]);
    }

    /**
     * Report the rules' result to the user, and sync Plex DVR lineups when channels changed.
     *
     * @param  list<string>  $invalidRules
     */
    public static function notifyCompleted(Playlist $playlist, int $enabledCount, int $disabledCount, float $completedIn, array $invalidRules): void
    {
        $user = $playlist->user;

        $body = "Enabled {$enabledCount} and disabled {$disabledCount} channels for \"{$playlist->name}\" in {$completedIn}s.";
        if (! empty($invalidRules)) {
            $body .= ' Skipped invalid rules: '.implode(', ', $invalidRules).'.';
        }

        Notification::make()
            ->success()
            ->title('Channel enable/disable rules completed')
            ->body($body)
            ->broadcast($user)
            ->sendToDatabase($user);
    }
}
