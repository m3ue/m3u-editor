<?php

namespace App\Panel\EpgMaps;

use App\Enums\EpgMapCandidateStatus;
use App\Models\EpgChannel;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Change: maps the candidate's channel to one of its alternatives, or to any of the user's
 * EPG channels (`manual`), and records the choice on the candidate.
 */
class ChangeEpgMapCandidate extends PanelAction
{
    use ReviewsEpgMap;

    public const PATH = 'epg-maps/candidates/change';

    /**
     * @param  array<string, mixed>  $input
     * @return array{status: 'applied'|'invalid_selection'|'invalid_candidate'}
     */
    public function handle(User $user, array $input): array
    {
        $map = $this->reviewable($user, $input);
        $options = Validator::make($input, [
            'candidate' => ['required', 'integer'],
            'epg_channel_id' => ['required', 'integer', 'min:1'],
            'manual' => ['sometimes', 'boolean'],
        ])->validate();
        $candidate = $this->candidates($map, ['ids' => [$options['candidate']]])->first();
        $epgChannelId = (int) $options['epg_channel_id'];

        if ($options['manual'] ?? false) {
            $epgChannel = EpgChannel::query()->where('user_id', $map->user_id)->find($epgChannelId);
            if (! $epgChannel) {
                return ['status' => 'invalid_selection'];
            }

            $selected = [
                'display_name' => $epgChannel->display_name ?: $epgChannel->name,
                'confidence' => 100,
                'reason' => 'Manual selection',
                'normalized_value' => $epgChannel->name,
            ];
        } else {
            $offered = collect([
                [
                    'epg_channel_id' => $candidate->epg_channel_id,
                    'display_name' => $candidate->top_matched_value,
                    'confidence' => $candidate->top_confidence,
                    'reason' => $candidate->top_reason,
                    'normalized_value' => $candidate->top_normalized_value,
                ],
                ...($candidate->alternatives ?? []),
            ]);
            $selected = $offered->firstWhere('epg_channel_id', $epgChannelId);
            if ($selected === null) {
                return ['status' => 'invalid_candidate'];
            }
        }

        static::applyChoices($map, [$candidate->channel_id => $epgChannelId]);

        $candidate->update([
            'epg_channel_id' => $epgChannelId,
            'top_confidence' => $selected['confidence'] ?? $candidate->top_confidence,
            'top_reason' => $selected['reason'] ?? $candidate->top_reason,
            'top_matched_value' => $selected['display_name'] ?? $candidate->top_matched_value,
            'top_normalized_value' => $selected['normalized_value'] ?? $candidate->top_normalized_value,
            'status' => EpgMapCandidateStatus::Applied,
            'applied_at' => now(),
        ]);

        return ['status' => 'applied'];
    }
}
