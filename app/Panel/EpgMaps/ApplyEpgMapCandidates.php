<?php

namespace App\Panel\EpgMaps;

use App\Enums\EpgMapCandidateStatus;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Apply (top candidate): each selected pending candidate's top EPG channel is mapped to its
 * channel. Existing mappings are never overwritten.
 */
class ApplyEpgMapCandidates extends PanelAction
{
    use ReviewsEpgMap;

    public const PATH = 'epg-maps/candidates/apply';

    /**
     * @param  array<string, mixed>  $input
     * @return array{applied: int}
     */
    public function handle(User $user, array $input): array
    {
        $map = $this->reviewable($user, $input);
        $choices = [];
        $candidateIds = [];
        foreach ($this->candidates($map, $input) as $candidate) {
            if ($candidate->status !== EpgMapCandidateStatus::Pending || $candidate->epg_channel_id === null) {
                continue;
            }
            $choices[$candidate->channel_id] = $candidate->epg_channel_id;
            $candidateIds[] = $candidate->id;
        }

        if ($choices !== []) {
            static::applyChoices($map, $choices);
            static::resolve($candidateIds, EpgMapCandidateStatus::Applied);
        }

        return ['applied' => count($choices)];
    }
}
