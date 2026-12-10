<?php

namespace App\Jobs\RustWorker;

use App\Jobs\ProcessEpgImport;
use App\Models\Epg;
use App\Models\User;
use App\Panel\PanelAction;
use App\Panel\QueuedPanelAction;
use App\Services\RustWorker;
use Exception;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;

/**
 * Pushed onto the `default` queue by the Rust app's panel API when an action it served
 * hands work to the editor's jobs: a playlist import in the sync run the action started,
 * an EPG import, or a queued panel action. Delayed work comes back here too, once the worker
 * has held it for the delay (`editor.request-job`). The worker's jobs use it too: the rest of
 * the PHP job chain a run took over (`resume_chain`), or that chain's catch callbacks when the
 * run failed (`fail_chain`).
 */
class PanelJobRequested
{
    /**
     * @param  array{job: string, data: array<string, mixed>}  $data  `job` is process_epg_import (a SchedulesDirect import, with `queued_at` and `force`), resume_chain, fail_chain (`chain` and `message`) or panel_action
     */
    public function handle(Job $job, array $data): void
    {
        $input = $data['data'];

        match ($data['job']) {
            'process_epg_import' => ($epg = Epg::find($input['epg_id'] ?? null))
                ? Bus::dispatch($this->epgImport($epg, $input['queued_at'] ?? null, (bool) ($input['force'] ?? true)))
                : null,
            'resume_chain' => app(RustWorker::class)->resumeChain($input['chain'] ?? null),
            // A failed run outside the sync pipeline: the catch callbacks of the chain it took over
            'fail_chain' => app(RustWorker::class)->failChain($input['chain'] ?? null, new Exception((string) ($input['message'] ?? ''))),
            'panel_action' => $this->queuePanelAction($input),
            default => null,
        };

        $job->delete();
    }

    /**
     * A SchedulesDirect EPG's import, handed back by the worker's `epg.process-import` (forced
     * unless it says otherwise). It keeps the time it was queued, so a reset since drops it.
     */
    private function epgImport(Epg $epg, float|int|null $queuedAt, bool $force): ProcessEpgImport
    {
        $import = new ProcessEpgImport($epg, force: $force);
        if ($queuedAt !== null) {
            $import->queuedAt = (float) $queuedAt;
        }

        return $import;
    }

    /**
     * Run a queued panel action's `queue()` as its user.
     *
     * @param  array{path: string, user_id: int, input: array<string, mixed>}  $data
     */
    private function queuePanelAction(array $data): void
    {
        $action = PanelAction::all()[$data['path']] ?? null;
        $user = User::find($data['user_id']);
        if ($user && $action && is_subclass_of($action, QueuedPanelAction::class)) {
            app($action)->queue($user, $data['input']);
        }
    }
}
