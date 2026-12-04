<?php

/**
 * Regression tests for "Channel prefixes to remove before matching is broken"
 * (issue #1265).
 *
 * The EPG mapping stripped the configured prefixes/patterns for its
 * exact-match steps, but passed the raw Channel model to
 * SimilaritySearchService, so the fuzzy stage searched on the original
 * prefixed name. The cleaned title/name are now passed through to the
 * similarity search. The mapping itself runs on the Rust worker, which the
 * epg-mapping parity suite checks (its tuned and merged variants strip
 * prefixes).
 */

use App\Models\Channel;
use App\Models\Epg;
use App\Models\EpgChannel;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;
use App\Services\SimilaritySearchService;

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->epg = Epg::factory()->for($this->user)->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->group = Group::factory()->for($this->playlist)->for($this->user)->create();
});

describe('SimilaritySearchService cleaned name overrides', function () {
    it('matches via cleaned title and name when the raw channel name carries a provider prefix', function () {
        $epgChannel = EpgChannel::factory()->for($this->epg)->for($this->user)->create([
            'name' => 'CBS Sports Network',
            'display_name' => 'CBS Sports Network',
            'channel_id' => 'cbssn.us',
        ]);

        $channel = Channel::factory()->for($this->playlist)->for($this->user)->for($this->group)->create([
            'title' => 'SPRT| CBS Sports Network',
            'name' => 'SPRT| CBS Sports Network',
        ]);

        $match = (new SimilaritySearchService)->findEpgChannelCandidates(
            $channel,
            $this->epg,
            cleanedTitle: 'CBS Sports Network',
            cleanedName: 'CBS Sports Network',
        )['automatic_match'];

        expect($match?->id)->toBe($epgChannel->id);
    });

    it('does not match on the raw prefixed name without cleaned overrides', function () {
        EpgChannel::factory()->for($this->epg)->for($this->user)->create([
            'name' => 'CBS Sports Network',
            'display_name' => 'CBS Sports Network',
            'channel_id' => 'cbssn.us',
        ]);

        $channel = Channel::factory()->for($this->playlist)->for($this->user)->for($this->group)->create([
            'title' => 'SPRT| CBS Sports Network',
            'name' => 'SPRT| CBS Sports Network',
        ]);

        $match = (new SimilaritySearchService)->findEpgChannelCandidates($channel, $this->epg)['automatic_match'];

        expect($match)->toBeNull();
    });
});
