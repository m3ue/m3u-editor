<?php

namespace App\Jobs;

use App\Models\Episode;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Bus\Queueable;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Bus\Dispatchable;
use Illuminate\Queue\InteractsWithQueue;
use Illuminate\Queue\SerializesModels;
use Illuminate\Support\Collection;

/**
 * Links the same series across playlists, then links their episodes as failovers.
 *
 * Series are matched by TMDB ID, or by TVDB ID when the TMDB ID is missing. Within a
 * matched group, episodes are paired by episode TMDB ID when both sides have one,
 * otherwise by season and episode number. Episodes of series that did not match at
 * the series level can still pair by episode TMDB ID.
 */
class MergeEpisodes implements ShouldQueue
{
    use Dispatchable, InteractsWithQueue, Queueable, SerializesModels;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public User $user,
        public Collection $playlists,
        public int $playlistId,
        public bool $deactivateFailoverEpisodes = false,
        public bool $forceCompleteRemerge = false,
    ) {}

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        // The Rust worker merges (a manual merge, or the post-sync chain); its PlaylistRulesRun
        // notifies and resumes this job's chain
        $playlist = Playlist::find($this->playlistId);
        if ($playlist === null) {
            return;
        }

        $rustWorker = app(RustWorker::class);
        $rustWorker->mergeSeries($playlist, $this, [
            'sync_run_id' => null,
            'user_id' => $this->user->id,
            'chain' => $rustWorker->takeChain($this),
        ]);
    }

    /**
     * The merge's playlist IDs in priority order: the preferred playlist, then the others.
     *
     * @return array<int>
     */
    protected function resolveMergePlaylistIds(): array
    {
        $playlistIds = $this->playlists->map(function ($item) {
            return is_array($item) ? $item['playlist_failover_id'] : $item;
        })->values();

        if ($this->playlistId) {
            $playlistIds->prepend($this->playlistId);
        }

        return $playlistIds->filter()->map(fn (mixed $id): int => (int) $id)->unique()->values()->all();
    }

    /**
     * The merge for the Rust worker's `playlist.series-merge` (see App\Services\RustWorker).
     *
     * @return array{user_id: int, playlist_ids: array<int>, deactivate_failover_episodes: bool, force_complete_remerge: bool}
     */
    public function rustOptions(): array
    {
        return [
            'user_id' => $this->user->id,
            'playlist_ids' => $this->resolveMergePlaylistIds(),
            'deactivate_failover_episodes' => $this->deactivateFailoverEpisodes,
            'force_complete_remerge' => $this->forceCompleteRemerge,
        ];
    }

    /**
     * The merge's completion notification (also sent for the Rust worker's runs).
     */
    public static function notifyCompleted(User $user, int $linkedSeries, int $processedEpisodes, int $deactivatedEpisodes): void
    {
        $body = __(':series series linked, :episodes episode failover relationship(s) created or updated.', [
            'series' => $linkedSeries,
            'episodes' => $processedEpisodes,
        ]);

        if ($deactivatedEpisodes > 0) {
            $body .= ' '.__(':count failover episode(s) deactivated.', ['count' => $deactivatedEpisodes]);
        }

        Notification::make()
            ->success()
            ->title(__('Series merge completed'))
            ->body($body)
            ->broadcast($user)
            ->sendToDatabase($user);
    }
}
