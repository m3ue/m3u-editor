<?php

namespace App\Panel;

use App\Models\User;

/**
 * A panel action that queues work: its input is validated and the records it names are
 * checked here (or by the Rust app, which mirrors `validated()`), then `queue()` dispatches
 * the job. The Rust app runs `queue()` through App\Jobs\RustWorker\PanelJobRequested, with
 * the input it accepted, until the queued jobs themselves move to it.
 */
abstract class QueuedPanelAction extends PanelAction
{
    /**
     * The input, once valid and naming only records the user may act on.
     *
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    abstract protected function validated(User $user, array $input): array;

    /**
     * Queue the work for input `validated()` accepted.
     *
     * @param  array<string, mixed>  $input
     */
    abstract public function queue(User $user, array $input): void;

    /**
     * @param  array<string, mixed>  $input
     * @return array{queued: true}
     */
    public function handle(User $user, array $input): array
    {
        $this->queue($user, $this->validated($user, $input));

        return ['queued' => true];
    }
}
