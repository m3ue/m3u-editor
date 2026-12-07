<?php

namespace App\Panel\EpgMaps;

use App\Enums\EpgMapCandidateStatus;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Skip: the selected pending candidates are marked skipped.
 */
class SkipEpgMapCandidates extends PanelAction
{
    use ReviewsEpgMap;

    public const PATH = 'epg-maps/candidates/skip';

    /**
     * @param  array<string, mixed>  $input
     * @return array{skipped: int}
     */
    public function handle(User $user, array $input): array
    {
        $map = $this->reviewable($user, $input);
        $ids = $this->candidates($map, $input)
            ->filter(fn ($candidate) => $candidate->status === EpgMapCandidateStatus::Pending)
            ->values()
            ->modelKeys();
        if ($ids !== []) {
            static::resolve($ids, EpgMapCandidateStatus::Skipped);
        }

        return ['skipped' => count($ids)];
    }
}
