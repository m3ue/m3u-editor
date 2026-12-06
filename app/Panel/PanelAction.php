<?php

namespace App\Panel;

use App\Models\User;

/**
 * One action of the panel API: what a Filament action does, as the Rust app serves it at
 * `/internal/panel/{PATH}` (rust-worker/src/http/panel.rs). This class is the PHP side of
 * the same contract, which the SQLite tests run in-process and the Rust app hands back to.
 * It returns data, never UI: the Filament action builds its own notification from it.
 *
 * Implementations declare `public const PATH`, their path under `/internal/panel/`.
 */
interface PanelAction
{
    /**
     * @param  array<string, mixed>  $input
     * @return array<string, mixed>
     */
    public function handle(User $user, array $input): array;
}
