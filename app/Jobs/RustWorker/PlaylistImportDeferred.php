<?php

namespace App\Jobs\RustWorker;

use App\Models\Bouquet;
use App\Models\Playlist;
use App\Models\PlaylistAlias;

/**
 * The editor-side steps of an Xtream import the Rust worker ran: the playlist updates that
 * fire model events, and the provider renames carried into bouquets and alias filters.
 * Applied in the order ProcessM3uImport runs them.
 */
class PlaylistImportDeferred
{
    /**
     * @param  array{user_info?: mixed, import_prefs?: array<string, list<mixed>>, renames?: list<array{0: string, 1: list<array{0: string, 1: mixed}>}>, new_group_names?: list<array{0: string, 1: list<mixed>}>}  $deferred
     */
    public static function apply(Playlist $playlist, array $deferred): void
    {
        if (array_key_exists('user_info', $deferred) && $deferred['user_info'] !== null) {
            $userInfo = $deferred['user_info'];
            $update = ['xtream_status' => $userInfo];
            if (! $playlist->server_timezone) {
                $update['server_timezone'] = $userInfo['server_info']['timezone'] ?? null;
            }
            $playlist->update($update);
        }

        foreach ($deferred['import_prefs'] ?? [] as $key => $selected) {
            $importPrefs = $playlist->import_prefs ?? [];
            // Series selections are only rewritten when the playlist stored some
            if ($key === 'selected_categories' && ! isset($importPrefs['selected_categories'])) {
                continue;
            }
            $playlist->update(['import_prefs' => array_merge($importPrefs, [$key => $selected])]);
            $playlist->refresh();
        }

        foreach ($deferred['renames'] ?? [] as [$type, $pairs]) {
            $renames = [];
            foreach ($pairs as [$old, $new]) {
                $renames[$old] = $new;
            }
            Bouquet::applyProviderRenames($playlist->id, $type, $renames);
            PlaylistAlias::applyProviderGroupRenames($playlist->id, $type, $renames);
        }

        foreach ($deferred['new_group_names'] ?? [] as [$type, $names]) {
            Bouquet::appendNewGroupNames($playlist->id, $type, $names);
        }
    }
}
