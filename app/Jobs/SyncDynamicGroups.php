<?php

namespace App\Jobs;

use App\Models\DynamicGroup;
use App\Models\Playlist;
use App\Services\RustWorker;
use App\Services\TmdbService;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Log;
use Throwable;

/**
 * A playlist's TMDB-derived DynamicGroup rows, updated from its rules when a form saves them
 * (EditPlaylist, DynamicGroupRuleActions) without calling TMDB, so a new group starts empty
 * and an edited one keeps its members until the next refresh.
 *
 * The Rust worker refreshes the membership (`media::dynamic_groups`): in the sync pipeline's
 * Dynamic Groups phase, from the daily `app:refresh-dynamic-groups`, and after a form save
 * (queueRefresh()).
 */
class SyncDynamicGroups
{
    /**
     * Seconds a refresh queued by a form save waits before running, so a
     * burst of edits collapses into one TMDB refresh (see queueRefresh()).
     */
    public const REFRESH_DELAY_SECONDS = 30;

    public function __construct(
        public int $playlistId,
    ) {}

    /**
     * Queue a TMDB membership refresh after a form save has already updated
     * the rows without one (DynamicGroupRuleActions, EditPlaylist), so users
     * don't wait for the next playlist sync or daily refresh. At most one
     * waiting refresh per playlist: one queued while another is still waiting
     * is dropped, since the waiting one reads the latest rules when it starts.
     */
    public static function queueRefresh(int $playlistId): void
    {
        if (Cache::add("dynamic-groups:refresh:{$playlistId}", true, self::REFRESH_DELAY_SECONDS)) {
            app(RustWorker::class)->refreshDynamicGroups($playlistId, self::REFRESH_DELAY_SECONDS);
        }
    }

    /**
     * Update the playlist's rows from its rules, then drop the rows of rules
     * since removed. Errors are logged, not thrown, so a form save still
     * completes.
     */
    public function handle(): void
    {
        try {
            $this->runSync();
        } catch (Throwable $e) {
            Log::error('SyncDynamicGroups: unhandled error', [
                'playlist_id' => $this->playlistId,
                'error' => $e->getMessage(),
            ]);
        }
    }

    /**
     * The row updates and the cleanup pass.
     */
    private function runSync(): void
    {
        $playlist = Playlist::find($this->playlistId);
        if (! $playlist) {
            Log::warning("SyncDynamicGroups: playlist {$this->playlistId} not found");

            return;
        }

        $rules = collect($playlist->dynamic_groups_config ?? [])->values();

        $tmdb = app(TmdbService::class);

        // Collect (type, source, name) triples for whatever rules we
        // successfully process this run. Used by the cleanup pass below to
        // remove stale rows whose rule no longer exists.
        $validKeys = [];

        if ($tmdb->isConfigured() && $rules->isNotEmpty()) {
            foreach ($rules as $index => $rule) {
                ['type' => $type, 'source' => $source, 'name' => $name] = DynamicGroup::ruleIdentity($rule);
                $params = (array) ($rule['tmdb_params'] ?? []);

                if (! in_array($type, ['vod', 'series'], true) || $source === '' || $name === '') {
                    continue;
                }

                $triple = $type.':'.$source.':'.$name;
                $group = $this->materializeRule($playlist, $type, $source, $name, $params, $index, (bool) ($rule['enabled'] ?? false));

                if ($group !== null) {
                    $validKeys[] = $triple;
                }
            }
        }

        // Always run the cleanup pass - even when there are no rules
        // this is the path that drops stale rows for removed/renamed rules.
        // Diff is done in PHP (per-playlist row count is tiny) rather than
        // via a dialect-specific string concat — the previous `||` form
        // worked on Postgres/SQLite but not MySQL, and a name containing `:`,
        // however unlikely, would have made the lookup ambiguous.
        $existing = DynamicGroup::where('playlist_id', $playlist->id)
            ->get(['id', 'type', 'source', 'name']);

        $staleIds = $existing
            ->filter(fn (DynamicGroup $dg): bool => ! in_array(
                $dg->type.':'.$dg->source.':'.$dg->name,
                $validKeys,
                true,
            ))
            ->map(fn (DynamicGroup $dg): int => (int) $dg->id)
            ->all();

        // Must stay a query-builder delete: DynamicGroup's `deleted` model
        // hook strips the matching rule from dynamic_groups_config, which is
        // only correct for user-initiated deletes. Firing it here would wipe
        // every rule when TMDB is unconfigured.
        if ($staleIds !== []) {
            DynamicGroup::whereIn('id', $staleIds)->delete();
        }
    }

    /**
     * Update one Dynamic Group rule's DynamicGroup row from the rule, without
     * calling TMDB. Public so the create/edit actions on the VOD / Series
     * Dynamic Groups listing pages (DynamicGroupRuleActions) can call it
     * synchronously after writing a rule to a playlist's
     * `dynamic_groups_config`.
     *
     * Returns null when the rule is invalid (no usable type/source/name), and
     * the row otherwise: a new group starts empty and an edited one keeps its
     * members until the refresh the save queues (queueRefresh()) rewrites
     * them.
     *
     * A disabled rule keeps its row (so it stays listed and editable, and its
     * Xtream category id survives being re-enabled) but has its membership
     * cleared. Xtream output, the Emby picker and auto-cache already ignore
     * disabled groups.
     */
    public function materializeRule(
        Playlist $playlist,
        string $type,
        string $source,
        string $name,
        array $params,
        int $sortOrder,
        bool $enabled = true,
    ): ?DynamicGroup {
        if (! in_array($type, ['vod', 'series'], true) || $source === '' || $name === '') {
            return null;
        }

        $group = DynamicGroup::updateOrCreate([
            'playlist_id' => $playlist->id,
            'type' => $type,
            'source' => $source,
            'name' => $name,
        ], [
            'user_id' => $playlist->user_id,
            'tmdb_params' => $params,
            'sort_order' => $sortOrder,
            'enabled' => $enabled,
        ]);

        if (! $enabled) {
            DB::table('dynamic_group_items')->where('dynamic_group_id', $group->id)->delete();
        }

        return $group;
    }
}
