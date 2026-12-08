<?php

namespace Tests\Support;

use App\Enums\EpgMapCandidateStatus;
use App\Models\Channel;
use App\Models\EpgMap;
use App\Services\SimilaritySearchService;

/**
 * The PHP build of an EPG map's review candidates, kept from BuildEpgMapCandidatesJob when it
 * moved to the Rust worker so the review UI's tests get real candidate rows from
 * SimilaritySearchService. The epg-mapping parity suite held the worker to it.
 */
class PhpEpgMapCandidateBuilder
{
    /**
     * Build the map's candidates and mark its review ready, as the worker does.
     */
    public static function run(EpgMap $map): void
    {
        $map->update(['candidates_building' => true, 'candidates_progress' => 0]);
        self::build($map->load(['epg', 'playlist', 'user']));
        $map->update([
            'candidates_building' => false,
            'candidates_built_at' => now(),
            'candidates_progress' => 100,
        ]);
    }

    private static function build(EpgMap $map): void
    {
        $epg = $map->epg;
        $settings = $map->settings ?? [];

        $channels = Channel::query()
            ->where('user_id', $map->user_id)
            ->where('playlist_id', $map->playlist_id)
            ->eligibleForEpgMapping()
            ->whereNull('epg_channel_id')
            ->when($map->channels, fn ($query) => $query->whereIn('id', $map->channels))
            ->when(! $map->channels && $map->group_ids, fn ($query) => $query->whereIn('group_id', $map->group_ids))
            ->orderBy('name')
            ->get(['id', 'name', 'name_custom', 'title', 'title_custom']);

        if ($channels->isEmpty()) {
            $map->candidates()->delete();

            return;
        }

        $matcher = app(SimilaritySearchService::class);
        $total = $channels->count();

        // Clear any prior run upfront so the UI never shows stale rows during
        // the build, and reset progress so the poll can observe it moving.
        $map->candidates()->delete();

        // Preload matching EPG channels once for the whole batch instead of
        // issuing a LIKE scan per channel
        $unionTerms = $channels->flatMap(
            fn (Channel $channel): array => $matcher->searchTermsFor(
                channel: $channel,
                cleanedTitle: $matcher->cleanNameForMatching($channel->title_custom ?? $channel->title, $settings),
                cleanedName: $matcher->cleanNameForMatching($channel->name_custom ?? $channel->name, $settings),
            ),
        )->unique()->values()->all();
        $options = $matcher->matcherOptionsFromSettings($settings);
        $prefetched = $matcher->loadEpgCandidates($epg, $unionTerms, $options['trigram_matching_enabled']);

        $processed = 0;
        $rows = [];

        foreach ($channels as $channel) {
            $cleanedTitle = $matcher->cleanNameForMatching($channel->title_custom ?? $channel->title, $settings);
            $cleanedName = $matcher->cleanNameForMatching($channel->name_custom ?? $channel->name, $settings);
            $result = $matcher->findEpgChannelCandidates(
                channel: $channel,
                epg: $epg,
                removeQualityIndicators: $options['remove_quality_indicators'],
                similarityThreshold: $options['similarity_threshold'],
                fuzzyMaxDistance: $options['fuzzy_max_distance'],
                exactMatchDistance: $options['exact_match_distance'],
                customQualityIndicators: $options['quality_indicators'],
                cleanedTitle: $cleanedTitle,
                cleanedName: $cleanedName,
                prefetchedCandidates: $prefetched,
                trigramMatchingEnabled: $options['trigram_matching_enabled'],
            );

            $top = $result['candidates'][0] ?? null;
            $alternatives = $top ? array_slice($result['candidates'], 1) : [];

            $rows[] = [
                'epg_map_id' => $map->id,
                'channel_id' => $channel->id,
                'epg_channel_id' => $top['epg_channel_id'] ?? null,
                'original_name' => $result['original_name'],
                'normalized_name' => $result['normalized_name'],
                'top_confidence' => $top['confidence'] ?? 0,
                'top_reason' => $top['reason'] ?? '',
                'top_matched_value' => $top['matched_value'] ?? '',
                'top_normalized_value' => $top['normalized_value'] ?? '',
                'is_exact' => ($top['confidence'] ?? 0) === 100,
                'automatic_match' => (bool) $result['automatic_match'],
                'alternatives' => $alternatives ? json_encode($alternatives, JSON_THROW_ON_ERROR) : null,
                'status' => EpgMapCandidateStatus::Pending->value,
                'applied_at' => null,
                'created_at' => now(),
                'updated_at' => now(),
            ];

            $processed++;

            if (count($rows) >= 200) {
                $map->candidates()->insert($rows);
                $rows = [];
                $map->update(['candidates_progress' => round($processed / $total * 100, 1)]);
            }
        }

        if ($rows !== []) {
            $map->candidates()->insert($rows);
        }
    }
}
