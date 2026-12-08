<?php

namespace App\Jobs;

use App\Models\Playlist;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

class RunPlaylistFindReplaceRules implements ShouldQueue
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
     */
    public function handle(): void
    {
        $rules = collect($this->playlist->find_replace_rules ?? [])
            ->filter(fn (array $rule): bool => $rule['enabled'] ?? false);

        if ($rules->isEmpty()) {
            return;
        }

        // Queued on its own (outside the sync pipeline): the Rust worker runs the rules, sends
        // the summary and resumes this job's chain
        $rustWorker = app(RustWorker::class);
        $rustWorker->runFindReplaceRules($this->playlist, ['sync_run_id' => null, 'chain' => $rustWorker->takeChain($this)], true, false);
    }
}
