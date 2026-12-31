<?php

namespace App\Services;

use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Episode;
use App\Models\MergedPlaylist;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\ViewerWatchProgress;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Support\Collection;

/**
 * Re-points a vod/episode ViewerWatchProgress row's stream_id at its current
 * Channel/Episode row when the original target no longer exists - e.g. a
 * media-server library flush deletes and recreates every row with new ids.
 * Matches on tmdb_id, which - unlike the internal id - is stable across a
 * resync, and is only available for rows recorded after tmdb_id started
 * being captured on write (see WatchProgressController::resolveTmdbId()).
 * Episodes without one fall back to series + season + episode number, since
 * the series row survives a metadata refresh that recreates its episodes.
 *
 * Shared between the live "get_recently_watched" API response (relink on
 * read, so the fix is visible immediately) and the offline prune command /
 * Playlist Viewers admin action (relink or, failing that, delete the row).
 *
 * Rows added by hand from the Playlist Viewer "Add Progress" action for a
 * title that isn't in the library yet are stored unlinked (stream_id NULL,
 * tmdb_id set). Those are kept, rather than pruned as unrecoverable, until
 * the content shows up and they can be relinked.
 *
 * A PlaylistViewer's `viewerable` can be any of these four playlist types
 * (see AppServiceProvider's morph map), so every method here accepts all four.
 */
class WatchProgressLinker
{
    /**
     * Load the channel or episode each row points at, as far as $playlist serves
     * it. A row can name any id, so an item outside the playlist is treated like
     * a deleted one: ensureLinked() relinks the row or it's dropped.
     *
     * @param  Collection<int, ViewerWatchProgress>  $rows
     */
    public function loadServedItems(Collection $rows, Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias $playlist): void
    {
        [$episodeRows, $otherRows] = $rows->partition(fn (ViewerWatchProgress $row): bool => $row->content_type === 'episode');
        $channelRows = $otherRows->whereIn('content_type', ['live', 'vod']);

        $channels = $channelRows->isEmpty() ? collect() : $this->channels($playlist)
            ->whereIn('id', $channelRows->pluck('stream_id')->filter())
            ->get()
            ->keyBy('id');
        $episodes = $episodeRows->isEmpty() ? collect() : $this->episodes($playlist)
            ->with('series')
            ->whereIn('id', $episodeRows->pluck('stream_id')->filter())
            ->get()
            ->keyBy('id');

        $channelRows->each(fn (ViewerWatchProgress $row) => $row->setRelation('channel', $channels->get($row->stream_id)));
        $episodeRows->each(fn (ViewerWatchProgress $row) => $row->setRelation('episode', $episodes->get($row->stream_id)));
    }

    /**
     * Attempt to relink $progress in place if its content is orphaned.
     * Mutates and persists $progress->stream_id, and updates the loaded
     * relation, on success. Returns true if the row now resolves (either it
     * already did, or relinking fixed it), false if it's still orphaned.
     * It relinks to what $playlist serves, or with $ownerWide (the sweeps) to
     * anything in its owner's library.
     */
    public function ensureLinked(ViewerWatchProgress $progress, Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias $playlist, bool $ownerWide = false): bool
    {
        if ($progress->content_type === 'vod') {
            if ($progress->channel) {
                return true;
            }

            $replacement = $this->findChannel($progress, $playlist, $ownerWide);
            if (! $replacement || $this->conflictsWithExistingRow($progress, $replacement->id)) {
                return false;
            }

            $progress->forceFill(['stream_id' => $replacement->id])->save();
            $progress->setRelation('channel', $replacement);

            return true;
        }

        if ($progress->content_type === 'episode') {
            if ($progress->episode) {
                $this->repairSeriesId($progress);

                return true;
            }

            $replacement = $this->findEpisode($progress, $playlist, $ownerWide);
            if (! $replacement || $this->conflictsWithExistingRow($progress, $replacement->id)) {
                return false;
            }

            // series_id always follows the episode: a library flush recreates the
            // series too, so the row's old value points at a deleted series and
            // clients can't resolve (or play) the entry. Unlinked manual rows
            // carry no season/episode yet - fill them from the episode so
            // get_series_progress can see the row.
            $progress->forceFill([
                'stream_id' => $replacement->id,
                'series_id' => $replacement->series_id,
                'season_number' => $progress->season_number ?? $replacement->season,
                'episode_number' => $progress->episode_number ?? $replacement->episode_num,
            ])->save();
            $progress->setRelation('episode', $replacement->loadMissing('series'));

            return true;
        }

        // Other content types (live, dvr_recording, aiostreams) aren't relinked -
        // live/dvr progress isn't shown in Continue Watching, and aiostreams
        // progress carries its own denormalised metadata with no id to go stale.
        return true;
    }

    /**
     * Backfill tmdb_id on a progress row whose content still resolves via its
     * current stream_id but was recorded before tmdb_id started being captured
     * (see WatchProgressController::resolveTmdbId()). Without this, a row that
     * looks healthy today is just as unrecoverable as the rows ensureLinked()
     * already can't fix, the next time its stream_id goes stale. Returns true
     * if a value was found and persisted.
     */
    public function backfillTmdbId(ViewerWatchProgress $progress): bool
    {
        if ($progress->tmdb_id) {
            return false;
        }

        $tmdbId = match ($progress->content_type) {
            'vod' => $progress->channel?->getTmdbId(),
            'episode' => $progress->episode?->tmdb_id,
            default => null,
        };

        if (! $tmdbId) {
            return false;
        }

        $progress->forceFill(['tmdb_id' => $tmdbId])->save();

        return true;
    }

    /**
     * Read-only preview of what pruneOrphaned() would do, scoped the same
     * way, without persisting anything. Shared by the `progress:prune-orphaned
     * --dry-run` command output and the Playlist Viewers "Preview" admin
     * action, so both report identical rows for identical scope.
     *
     * @return array{checked: int, items: list<array{id: int, content_type: string, stream_id: ?int, tmdb_id: ?int, action: string}>}
     */
    public function preview(Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias|null $scopeToPlaylist = null): array
    {
        $checked = 0;
        $items = [];

        foreach ($this->candidateQuery($scopeToPlaylist)->cursor() as $progress) {
            $checked++;
            $playlist = $progress->viewer?->getRelationValue('viewerable');
            if (! $playlist) {
                continue;
            }

            if ($this->hasOwnedTarget($progress, $playlist)) {
                if (! $progress->tmdb_id) {
                    $items[] = $this->describe($progress, 'backfill');
                }

                continue;
            }

            $action = $this->resolveOrphanAction($progress, $playlist);
            if ($action !== 'keep') {
                $items[] = $this->describe($progress, $action);
            }
        }

        return ['checked' => $checked, 'items' => $items];
    }

    /**
     * Sweep every vod/episode progress row (optionally scoped to one
     * playlist): backfill tmdb_id where it's still missing but the row
     * resolves, relink rows whose stream_id has already gone stale, and
     * delete the ones with no tmdb_id to relink from. Shared by the
     * `progress:prune-orphaned` command and the Playlist Viewers admin
     * action, so both surfaces report identical counts for identical work.
     *
     * @return array{checked: int, backfilled: int, relinked: int, deleted: int}
     */
    public function pruneOrphaned(Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias|null $scopeToPlaylist = null): array
    {
        $stats = ['checked' => 0, 'backfilled' => 0, 'relinked' => 0, 'deleted' => 0];

        foreach ($this->candidateQuery($scopeToPlaylist)->cursor() as $progress) {
            $stats['checked']++;
            $playlist = $progress->viewer?->getRelationValue('viewerable');
            if (! $playlist) {
                continue;
            }

            if ($this->hasOwnedTarget($progress, $playlist)) {
                if (! $progress->tmdb_id && $this->backfillTmdbId($progress)) {
                    $stats['backfilled']++;
                }

                continue;
            }

            if ($this->ensureLinked($progress, $playlist, ownerWide: true)) {
                $stats['relinked']++;
            } elseif ($this->resolveOrphanAction($progress, $playlist) !== 'keep') {
                $progress->delete();
                $stats['deleted']++;
            }
        }

        return $stats;
    }

    /**
     * Find the library content a TMDB id points at - a VOD Channel for 'vod',
     * an Episode (by its own per-episode TMDB id) for 'episode'. Scoped to the
     * playlist owner, the same way stale rows are relinked.
     */
    public function findContentByTmdbId(string $contentType, int $tmdbId, Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias $playlist): Channel|Episode|null
    {
        return $this->findByTmdbId($contentType, $tmdbId, $playlist, ownerWide: true);
    }

    private function findByTmdbId(string $contentType, int $tmdbId, Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias $playlist, bool $ownerWide): Channel|Episode|null
    {
        return match ($contentType) {
            'vod' => $this->channels($playlist, $ownerWide)
                ->where('is_vod', true)
                ->where('tmdb_id', $tmdbId)
                ->first(),
            'episode' => $this->episodes($playlist, $ownerWide)
                ->where('tmdb_id', $tmdbId)
                ->first(),
            default => null,
        };
    }

    /**
     * The channels and movies $playlist serves, or its owner's whole library.
     *
     * @return Builder<Channel>
     */
    private function channels(Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias $playlist, bool $ownerWide = false): Builder
    {
        return $ownerWide
            ? Channel::where('user_id', $playlist->user_id)
            : Channel::whereIn('id', $playlist->channels()->select('channels.id'));
    }

    /**
     * The episodes $playlist serves, or its owner's whole library.
     *
     * @return Builder<Episode>
     */
    private function episodes(Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias $playlist, bool $ownerWide = false): Builder
    {
        return $ownerWide
            ? Episode::where('user_id', $playlist->user_id)
            : Episode::whereIn('series_id', $playlist->series()->select('series.id'));
    }

    /**
     * Whether a row's item exists in the playlist owner's library. One of another
     * user's is dropped from the row, so the sweeps treat it as deleted.
     */
    private function hasOwnedTarget(ViewerWatchProgress $progress, Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias $playlist): bool
    {
        $relation = $progress->content_type === 'vod' ? 'channel' : 'episode';
        if ($progress->{$relation}?->getAttribute('user_id') === $playlist->user_id) {
            return true;
        }

        $progress->setRelation($relation, null);

        return false;
    }

    /**
     * What a sweep should do with a row ensureLinked() couldn't fix: 'relink'
     * (preview only - a match exists), 'keep' for a manually added row whose
     * content isn't in the library yet, or 'delete' (content gone, or already
     * tracked by another row for the same viewer).
     */
    private function resolveOrphanAction(ViewerWatchProgress $progress, Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias $playlist): string
    {
        $replacement = $progress->content_type === 'episode'
            ? $this->findEpisode($progress, $playlist, ownerWide: true)
            : $this->findChannel($progress, $playlist, ownerWide: true);

        if ($replacement) {
            return $this->conflictsWithExistingRow($progress, $replacement->id) ? 'delete' : 'relink';
        }

        return $progress->stream_id === null ? 'keep' : 'delete';
    }

    /**
     * Point an episode row's series_id back at its episode's series. Rows
     * relinked before series_id followed the episode (see ensureLinked()) kept
     * the deleted pre-flush series id, so they resolve server side but clients
     * looking the series up by that id treat the entry as gone.
     */
    private function repairSeriesId(ViewerWatchProgress $progress): void
    {
        $seriesId = (int) $progress->episode->series_id;
        if ($seriesId && $progress->series_id !== $seriesId) {
            $progress->forceFill(['series_id' => $seriesId])->save();
        }
    }

    /**
     * Whether the viewer already has a progress row for $streamId - relinking
     * onto it would violate the (viewer, content_type, stream_id) unique index.
     */
    private function conflictsWithExistingRow(ViewerWatchProgress $progress, int $streamId): bool
    {
        return ViewerWatchProgress::where('playlist_viewer_id', $progress->playlist_viewer_id)
            ->where('content_type', $progress->content_type)
            ->where('stream_id', $streamId)
            ->whereKeyNot($progress->getKey())
            ->exists();
    }

    /**
     * @return array{id: int, content_type: string, stream_id: ?int, tmdb_id: ?int, action: string}
     */
    private function describe(ViewerWatchProgress $progress, string $action): array
    {
        return [
            'id' => $progress->id,
            'content_type' => $progress->content_type,
            'stream_id' => $progress->stream_id,
            'tmdb_id' => $progress->tmdb_id,
            'action' => $action,
        ];
    }

    /**
     * @return Builder<ViewerWatchProgress>
     */
    private function candidateQuery(Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias|null $scopeToPlaylist): Builder
    {
        return ViewerWatchProgress::query()
            ->whereIn('content_type', ['vod', 'episode'])
            ->with(['channel', 'episode', 'viewer.viewerable'])
            ->when(
                $scopeToPlaylist,
                fn (Builder $query) => $query->whereHas(
                    'viewer',
                    fn ($viewerQuery) => $viewerQuery
                        ->where('viewerable_type', $scopeToPlaylist->getMorphClass())
                        ->where('viewerable_id', $scopeToPlaylist->id)
                )
            );
    }

    private function findChannel(ViewerWatchProgress $progress, Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias $playlist, bool $ownerWide): ?Channel
    {
        return $progress->tmdb_id ? $this->findByTmdbId('vod', $progress->tmdb_id, $playlist, $ownerWide) : null;
    }

    private function findEpisode(ViewerWatchProgress $progress, Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias $playlist, bool $ownerWide): ?Episode
    {
        $episode = $progress->tmdb_id ? $this->findByTmdbId('episode', $progress->tmdb_id, $playlist, $ownerWide) : null;
        if ($episode || ! $progress->series_id || $progress->season_number === null || $progress->episode_number === null) {
            return $episode;
        }

        return $this->episodes($playlist, $ownerWide)
            ->where('series_id', $progress->series_id)
            ->where('season', $progress->season_number)
            ->where('episode_num', $progress->episode_number)
            ->first();
    }
}
