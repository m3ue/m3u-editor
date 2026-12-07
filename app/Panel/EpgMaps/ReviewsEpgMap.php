<?php

namespace App\Panel\EpgMaps;

use App\Enums\EpgMapCandidateStatus;
use App\Models\Channel;
use App\Models\EpgChannel;
use App\Models\EpgMap;
use App\Models\EpgMapCandidate;
use App\Models\User;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Support\Facades\Validator;

/**
 * The candidate review's checks: only the owner of both the map and its EPG reviews a map,
 * and only one with a playlist.
 */
trait ReviewsEpgMap
{
    /**
     * The map `$input['map']` names, once the user may review it: a 404 when it's missing,
     * a 403 when it isn't theirs to review.
     *
     * @param  array<string, mixed>  $input
     */
    protected function reviewable(User $user, array $input): EpgMap
    {
        $id = Validator::make($input, ['map' => ['required', 'integer']])->validate()['map'];
        $map = EpgMap::with('epg')->find($id) ?? abort(404, 'EpgMap not found.');
        if ($map->user_id !== $user->id || $map->epg?->user_id !== $user->id || $map->playlist_id === null) {
            abort(403, 'This action is unauthorized.');
        }

        return $map;
    }

    /**
     * The map's candidates `$input['ids']` names, in that order: a 404 when one isn't the map's.
     *
     * @param  array<string, mixed>  $input
     * @return Collection<int, EpgMapCandidate>
     */
    protected function candidates(EpgMap $map, array $input): Collection
    {
        $ids = Validator::make($input, [
            'ids' => ['required', 'array', 'min:1'],
            'ids.*' => ['required', 'integer', 'distinct'],
        ])->validate()['ids'];
        $found = EpgMapCandidate::query()->where('epg_map_id', $map->id)->whereKey($ids)->get()->keyBy('id');

        return new Collection(array_map(fn ($id) => $found->get($id) ?? abort(404, 'EpgMapCandidate not found.'), $ids));
    }

    /**
     * Mark the candidates applied or skipped.
     *
     * @param  list<int>  $ids
     */
    protected static function resolve(array $ids, EpgMapCandidateStatus $status): void
    {
        EpgMapCandidate::query()->whereIn('id', $ids)->update([
            'status' => $status,
            'applied_at' => now(),
        ]);
    }

    /**
     * Persist channel.epg_channel_id for the supplied choices, scoped to channels that are
     * still unmapped and owned by the same user as the map.
     *
     * @param  array<int, int>  $choices  channel_id => epg_channel_id
     */
    protected static function applyChoices(EpgMap $map, array $choices): void
    {
        $candidateIds = array_values(array_unique(array_map('intval', $choices)));
        $validCandidateIds = EpgChannel::query()
            ->where('user_id', $map->user_id)
            // A Merged EPG map matches against its source EPGs' channel rows (see
            // Epg::matchableEpgIds()), so a legitimately offered candidate's epg_id is one of
            // those sources, not the merged EPG's own id.
            ->whereIn('epg_id', $map->epg->matchableEpgIds())
            ->whereIn('id', $candidateIds)
            ->pluck('id')
            ->flip();

        foreach ($choices as $channelId => $epgChannelId) {
            if (! $epgChannelId || ! $validCandidateIds->has((int) $epgChannelId)) {
                continue;
            }

            Channel::query()
                ->whereKey((int) $channelId)
                ->where('user_id', $map->user_id)
                ->where('playlist_id', $map->playlist_id)
                ->eligibleForEpgMapping()
                ->whereNull('epg_channel_id')
                ->update(['epg_channel_id' => (int) $epgChannelId]);
        }
    }
}
