<?php

/**
 * Carrying provider group renames and new groups into bouquets, alias filters and import
 * selections: the editor-side steps of an Xtream import (PlaylistImportDeferred), applied to
 * the renames and new group names the Rust worker's import found.
 */

use App\Jobs\RustWorker\PlaylistImportDeferred;
use App\Models\Bouquet;
use App\Models\CustomPlaylist;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\User;

/**
 * @param  array<string, string>  $renames  old name => new name
 * @param  list<string>  $newNames
 * @param  array<string, list<string>>  $importPrefs
 */
function applyDeferredGroups(Playlist $playlist, string $type = 'live', array $renames = [], array $newNames = [], array $importPrefs = []): void
{
    PlaylistImportDeferred::apply($playlist, [
        'import_prefs' => $importPrefs,
        'renames' => $renames === [] ? [] : [[$type, array_map(fn (string $old): array => [$old, $renames[$old]], array_keys($renames))]],
        'new_group_names' => $newNames === [] ? [] : [[$type, $newNames]],
    ]);
}

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'import_prefs' => [],
    ]));
});

describe('provider rename propagation', function () {
    it('rewrites bouquet selections when a tracked group is renamed', function () {
        $bouquet = Bouquet::factory()->create([
            'user_id' => $this->user->id,
            'playlist_id' => $this->playlist->id,
            'group_selections' => ['selected_groups' => ['Sports', 'News'], 'selected_vod_groups' => ['Sports']],
        ]);

        applyDeferredGroups($this->playlist, renames: ['Sports' => 'Sports HD']);

        $bouquet->refresh();
        expect($bouquet->getSelectedLiveGroupNames())->toBe(['Sports HD', 'News'])
            // VOD selections are untouched by a live-type rename pass.
            ->and($bouquet->getSelectedVodGroupNames())->toBe(['Sports']);
    });

    it('rewrites alias manual group_filter and live_group_order (companion fix)', function () {
        $alias = PlaylistAlias::create([
            'name' => 'A', 'uuid' => fake()->uuid(), 'user_id' => $this->user->id,
            'playlist_id' => $this->playlist->id, 'xtream_config' => null,
            'group_filter' => [
                'selected_groups' => ['Sports'],
                'sort_live_groups_custom' => true,
                'live_group_order' => ['Sports'],
            ],
        ]);

        applyDeferredGroups($this->playlist, renames: ['Sports' => 'Sports HD']);

        $alias->refresh();
        expect($alias->group_filter['selected_groups'])->toBe(['Sports HD'])
            ->and($alias->group_filter['live_group_order'])->toBe(['Sports HD']);
    });

    it('does not touch bouquets of other playlists or custom-target bouquets', function () {
        $otherPlaylist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create(['import_prefs' => []]));
        $otherBouquet = Bouquet::factory()->create([
            'user_id' => $this->user->id,
            'playlist_id' => $otherPlaylist->id,
            'group_selections' => ['selected_groups' => ['Sports']],
        ]);
        $custom = CustomPlaylist::create(['name' => 'CP', 'user_id' => $this->user->id, 'id_channel_by' => 'stream_id']);
        $customBouquet = Bouquet::factory()->create([
            'user_id' => $this->user->id,
            'playlist_id' => null,
            'custom_playlist_id' => $custom->id,
            'group_selections' => ['selected_groups' => ['Sports']],
        ]);

        applyDeferredGroups($this->playlist, renames: ['Sports' => 'Sports HD']);

        expect($otherBouquet->refresh()->getSelectedLiveGroupNames())->toBe(['Sports'])
            ->and($customBouquet->refresh()->getSelectedLiveGroupNames())->toBe(['Sports']);
    });

    it('still propagates renames into import_prefs (existing behavior pinned)', function () {
        applyDeferredGroups($this->playlist, renames: ['Sports' => 'Sports HD'], importPrefs: ['selected_groups' => ['Sports HD']]);

        expect($this->playlist->refresh()->import_prefs['selected_groups'])->toBe(['Sports HD']);
    });
});

describe('auto-include new groups', function () {
    it('appends genuinely new group names to flagged bouquets only', function () {
        $flagged = Bouquet::factory()->create([
            'user_id' => $this->user->id,
            'playlist_id' => $this->playlist->id,
            'auto_include_new_live' => true,
            'group_selections' => ['selected_groups' => ['Existing']],
        ]);
        $unflagged = Bouquet::factory()->create([
            'user_id' => $this->user->id,
            'playlist_id' => $this->playlist->id,
            'group_selections' => ['selected_groups' => ['Existing']],
        ]);

        applyDeferredGroups($this->playlist, newNames: ['Brand New']);

        expect($flagged->refresh()->getSelectedLiveGroupNames())->toBe(['Existing', 'Brand New'])
            ->and($unflagged->refresh()->getSelectedLiveGroupNames())->toBe(['Existing']);
    });

    it('respects the vod flag independently', function () {
        $bouquet = Bouquet::factory()->create([
            'user_id' => $this->user->id,
            'playlist_id' => $this->playlist->id,
            'auto_include_new_live' => false,
            'auto_include_new_vod' => true,
        ]);

        applyDeferredGroups($this->playlist, 'vod', newNames: ['Fresh VOD']);

        expect($bouquet->refresh()->getSelectedVodGroupNames())->toBe(['Fresh VOD'])
            ->and($bouquet->getSelectedLiveGroupNames())->toBe([]);
    });

    it('only appends new groups matching the bouquet auto-include patterns', function () {
        $france = Bouquet::factory()->create([
            'user_id' => $this->user->id,
            'playlist_id' => $this->playlist->id,
            'auto_include_new_live' => true,
            'auto_include_live_patterns' => ['^FR\\|'],
        ]);
        $latino = Bouquet::factory()->create([
            'user_id' => $this->user->id,
            'playlist_id' => $this->playlist->id,
            'auto_include_new_live' => true,
            'auto_include_live_patterns' => ['^LAT\\|', '^(AR|MX)\\|'],
        ]);
        $everything = Bouquet::factory()->create([
            'user_id' => $this->user->id,
            'playlist_id' => $this->playlist->id,
            'auto_include_new_live' => true,
        ]);

        applyDeferredGroups($this->playlist, newNames: ['FR| CANAL+ LIVE', 'LAT| CHILE', 'MX| TELEVISA', 'ES| DAZN BALONCESTO']);

        expect($france->refresh()->getSelectedLiveGroupNames())->toBe(['FR| CANAL+ LIVE'])
            ->and($latino->refresh()->getSelectedLiveGroupNames())->toBe(['LAT| CHILE', 'MX| TELEVISA'])
            ->and($everything->refresh()->getSelectedLiveGroupNames())->toHaveCount(4);
    });

});
