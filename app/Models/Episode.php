<?php

namespace App\Models;

use App\Models\Scopes\ExcludeAioFailoverClonesScope;
use App\Services\PlaylistService;
use App\Settings\GeneralSettings;
use App\Support\GuardedFfprobe;
use App\Support\PrivateNetworkGuard;
use Carbon\Carbon;
use Exception;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Casts\Attribute;
use Illuminate\Database\Eloquent\Factories\HasFactory;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;
use Illuminate\Database\Eloquent\Relations\HasMany;
use Illuminate\Database\Eloquent\Relations\HasManyThrough;
use Illuminate\Database\Eloquent\Relations\HasOne;
use Illuminate\Database\Eloquent\Relations\MorphMany;
use Illuminate\Database\Eloquent\Relations\MorphOne;
use Illuminate\Database\Query\Builder as QueryBuilder;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\URL;
use Illuminate\Support\Str;
use Symfony\Component\Process\Process as SymfonyProcess;

class Episode extends Model
{
    use HasFactory;

    /**
     * The attributes that should be cast to native types.
     *
     * @var array
     */
    protected $casts = [
        'id' => 'integer',
        'new' => 'boolean',
        'enabled' => 'boolean',
        'source_episode_id' => 'integer',
        'user_id' => 'integer',
        'playlist_id' => 'integer',
        'series_id' => 'integer',
        'season_id' => 'integer',
        'episode_num' => 'integer',
        'season' => 'integer',
        'tmdb_id' => 'integer',
        'info' => 'array',
        'stream_stats' => 'array',
        'stream_stats_probed_at' => 'datetime',
        'stream_stats_inferred_from_id' => 'integer',
        'probe_enabled' => 'boolean',
        'is_custom' => 'boolean',
        'aio_last_resolved_at' => 'datetime',
        'aio_air_date' => 'datetime',
        'is_aio_failover_clone' => 'boolean',
    ];

    protected static function boot(): void
    {
        parent::boot();

        static::addGlobalScope(new ExcludeAioFailoverClonesScope);

        static::deleting(function (Episode $episode): void {
            // AIOStreams failover candidates are lightweight sibling Episode rows the
            // global ExcludeAioFailoverClonesScope normally hides — the FK cascade on
            // episode_failovers.episode_id only removes the pivot row when the PRIMARY
            // episode is deleted, not the clone row the pivot points at, so without this
            // they'd become permanently orphaned (invisible, but never cleaned up).
            if ($episode->is_custom && $episode->aio_item_id && ! $episode->is_aio_failover_clone) {
                $failoverEpisodeIds = EpisodeFailover::where('episode_id', $episode->id)->pluck('episode_failover_id');

                Episode::withoutGlobalScope(ExcludeAioFailoverClonesScope::class)
                    ->whereIn('id', $failoverEpisodeIds)
                    ->where('is_aio_failover_clone', true)
                    ->delete();
            }

            if (! $episode->dvr_recording_id) {
                return;
            }

            $recordingId = $episode->dvr_recording_id;

            // Break the bi-directional link in the DB before cascading, so
            // DvrRecording::deleting won't find this episode and re-delete it.
            DB::table('episodes')->where('id', $episode->id)->update(['dvr_recording_id' => null]);

            $recording = DvrRecording::find($recordingId);
            $recording?->delete();
        });
    }

    public function user(): BelongsTo
    {
        return $this->belongsTo(User::class);
    }

    public function playlist(): BelongsTo
    {
        return $this->belongsTo(Playlist::class);
    }

    /**
     * TMDB/TVDB identity of this episode (the parent series' ids plus season
     * and episode number), used to find a cached copy shared by another of
     * the same user's playlists. Episodes without an external id get a
     * per-episode key so they never match anything else.
     */
    public function cacheFingerprint(): string
    {
        $series = $this->series;
        $seriesTmdb = ($series && $series->tmdb_id !== null) ? (string) $series->tmdb_id : null;
        $seriesTvdb = ($series && $series->tvdb_id !== null) ? (string) $series->tvdb_id : null;
        $episodeTmdb = $this->tmdb_id !== null ? (string) $this->tmdb_id : null;

        $effectiveTmdb = $seriesTmdb ?? $episodeTmdb;
        $hasExternalId = ($effectiveTmdb !== null && $effectiveTmdb !== '')
            || ($seriesTvdb !== null && $seriesTvdb !== '');

        return CachedContentFile::fingerprintFor([
            'content_type' => 'episode',
            'tmdb_id' => $effectiveTmdb,
            'tvdb_id' => $seriesTvdb,
            'season_number' => $this->season,
            'episode_number' => $this->episode_num,
            'local_key' => $hasExternalId ? null : 'ep'.$this->id,
        ]);
    }

    /**
     * The cached file downloaded for this episode, if any (any status).
     */
    public function cachedContentFile(): MorphOne
    {
        return $this->morphOne(CachedContentFile::class, 'cacheable');
    }

    /**
     * Provider URL a cache download fetches (honors a custom URL override).
     */
    public function cacheSourceUrl(): string
    {
        return (string) $this->url;
    }

    /**
     * Whether a Completed cached file can serve this episode: its own, or
     * one shared by another of the same user's playlists.
     */
    public function isCached(): bool
    {
        if (! $this->playlist_id) {
            return false;
        }

        return CachedContentFile::query()->servableFor($this)->exists();
    }

    /**
     * The media-server source match when this episode is the provider episode.
     */
    public function mediaSourceMatch(): HasOne
    {
        return $this->hasOne(MediaSourceMatch::class);
    }

    /**
     * Get the effective playlist (currently only the main playlist is used)
     * This method returns the playlist that should be used for configuration
     */
    public function getEffectivePlaylist()
    {
        return $this->playlist;
    }

    public function series(): BelongsTo
    {
        return $this->belongsTo(Series::class);
    }

    public function season(): BelongsTo
    {
        return $this->belongsTo(Season::class);
    }

    public function serie(): BelongsTo
    {
        return $this->belongsTo(Series::class, 'series_id');
    }

    /** The DVR recording this episode was integrated from, if any. */
    public function dvrRecording(): BelongsTo
    {
        return $this->belongsTo(DvrRecording::class);
    }

    /**
     * Get all STRM file mappings for this episode
     */
    public function strmFileMappings(): MorphMany
    {
        return $this->morphMany(StrmFileMapping::class, 'syncable');
    }

    public function failovers(): HasMany
    {
        return $this->hasMany(EpisodeFailover::class);
    }

    /**
     * @return HasManyThrough<Episode, EpisodeFailover, $this>
     */
    public function failoverEpisodes(): HasManyThrough
    {
        return $this->hasManyThrough(
            Episode::class,
            EpisodeFailover::class,
            'episode_id',
            'id',
            'id',
            'episode_failover_id'
        )
            // AIOStreams failover candidates ARE is_aio_failover_clone=true Episode
            // rows — the whole point of this relationship is to reach them.
            ->withoutGlobalScope(ExcludeAioFailoverClonesScope::class)
            ->orderBy('episode_failovers.sort');
    }

    /**
     * The human-readable display title for the episode.
     * For episodes the title is the canonical display title.
     */
    public function getDisplayTitleAttribute(): string
    {
        return $this->title ?? '';
    }

    public function getEpisodeNumberAttribute(): int
    {
        return (int) ($this->episode_num ?? 0);
    }

    public function getFormattedEpisodeNumberAttribute(): string
    {
        return sprintf('S%02dE%02d', (int) ($this->season ?? 0), (int) ($this->episode_num ?? 0));
    }

    public function scopeForSeason(Builder $query, int $seasonId): Builder
    {
        return $query->where('season_id', $seasonId);
    }

    /**
     * Enabled episodes in their series' latest enabled season.
     */
    public function scopeInLatestSeason(Builder $query): Builder
    {
        return $query->where('episodes.enabled', true)
            ->where('episodes.season', '=', function (QueryBuilder $latest): void {
                $latest->selectRaw('MAX(latest.season)')
                    ->from('episodes as latest')
                    ->whereColumn('latest.series_id', 'episodes.series_id')
                    ->where('latest.enabled', true);
            });
    }

    /**
     * The next enabled episode in the same series: the next episode in this
     * season, or - failing that - the first episode of the next season.
     *
     * Uses the ordering the rest of the app treats as canonical for series
     * playback (`season`, `episode_num`, `id`). Returns null when this is the
     * last available episode.
     */
    public function nextInSeries(): ?Episode
    {
        return $this->upcomingInSeries()?->with('series')->first();
    }

    /**
     * Enabled episodes after this one in the same series, in playback order
     * (see nextInSeries()). Null when the episode has no series.
     */
    public function upcomingInSeries(): ?Builder
    {
        if ($this->series_id === null) {
            return null;
        }

        return static::query()
            ->where('series_id', $this->series_id)
            ->where('enabled', true)
            ->where(function (Builder $query): void {
                if ($this->season === null) {
                    $query->where('season', '>', 0);

                    return;
                }

                $query->where(fn (Builder $sameSeason) => $sameSeason
                    ->where('season', $this->season)
                    ->where('episode_num', '>', $this->episode_num))
                    ->orWhere('season', '>', $this->season);
            })
            ->orderBy('season')
            ->orderBy('episode_num')
            ->orderBy('id');
    }

    /**
     * AIOStreams-added episodes can't be probed.
     */
    public function scopeNotAioManaged(Builder $query): Builder
    {
        return $query->whereNull('aio_item_id');
    }

    /**
     * Episodes that should actually be probed right now: not AIOStreams-managed, and probing
     * hasn't been opted out of.
     */
    public function scopeEligibleForProbe(Builder $query): Builder
    {
        return $query->notAioManaged()->where('probe_enabled', true);
    }

    /**
     * Episodes that incremental probing should pick up: never probed, or a failed probe
     * (probed_at set, no stream_stats) whose last attempt is at least $retryFailedAfterDays old.
     * A retry window of 0 retries failures on every run.
     */
    public function scopeDueForProbe(Builder $query, int $retryFailedAfterDays): Builder
    {
        return $query->where(fn (Builder $q) => $q
            ->whereNull('stream_stats_probed_at')
            ->orWhere(fn (Builder $q) => $q
                ->whereNull('stream_stats')
                ->where('stream_stats_probed_at', '<=', now()->subDays($retryFailedAfterDays))));
    }

    /**
     * Copy this episode's measured stream stats onto sibling episodes that have no measurement
     * of their own (unprobed, failed, or previously inferred), marking each copy as inferred
     * from this episode. Used by sampled series probing, see SeriesProbeScope.
     *
     * @param  array<int>  $siblingIds
     */
    public function shareStreamStatsWith(array $siblingIds): int
    {
        if (empty($siblingIds) || empty($this->stream_stats) || $this->stream_stats_inferred_from_id) {
            return 0;
        }

        $updated = 0;
        foreach (array_chunk($siblingIds, 500) as $chunk) {
            $updated += static::query()
                ->whereKey($chunk)
                ->whereKeyNot($this->id)
                ->where(fn (Builder $q) => $q
                    ->whereNull('stream_stats')
                    ->orWhereNotNull('stream_stats_inferred_from_id'))
                ->update([
                    'stream_stats' => json_encode($this->stream_stats),
                    'stream_stats_probed_at' => now(),
                    'stream_stats_inferred_from_id' => $this->id,
                ]);
        }

        return $updated;
    }

    public function getFloatingPlayerAttributes(?string $username = null, ?string $password = null): array
    {
        $settings = app(GeneralSettings::class);

        // For episodes, prefer the VOD default profile first
        $profileId = $settings->default_vod_stream_profile_id ?? null;
        $profile = $profileId ? StreamProfile::find($profileId) : null;

        // When no transcoding profile is set, the proxy delivers raw bytes (direct proxy),
        // not an HLS manifest. Use the actual container extension for both the URL path
        // and player format so the browser's <video> element can handle the content correctly.
        // The Xtream route accepts any format via {format?}, so this is safe for routing.
        $internalFormat = null;
        if (! $profile) {
            $internalFormat = $this->container_extension ?? 'mkv';
        }

        // Use the Xtream URL structure to preserve auth (username/password in URL).
        // Append ?player=true so XtreamStreamController routes this to the player
        // endpoint that applies the in-app transcoding profile.
        [$url, $episodeFormat] = $this->getProxyUrl(
            withFormat: true,
            profileFormat: $profile->format ?? $internalFormat,
            username: $username,
            password: $password,
            internal: true
        );

        return [
            'id' => 'episode-'.$this->id,
            'stream_id' => $this->id,
            'content_type' => 'episode',
            'playlist_id' => $this->playlist_id,
            'series_id' => $this->series_id,
            'season_number' => $this->season,
            'title' => $this->title,
            'display_title' => $this->display_title,
            'url' => $url,
            'format' => $episodeFormat,
            'type' => 'episode',
        ];
    }

    /**
     * The attributes that are mass assignable.
     *
     * @var string|array
     */
    public function getProxyUrl(?bool $withFormat = false, ?string $profileFormat = null, ?string $username = null, ?string $password = null, bool $internal = false)
    {
        // Load the effective playlist to determine proxy settings and get UUID for authentication
        $playlist = Playlist::find($this->playlist_id);
        $user = $this->user;
        $originalUrl = $this->url;

        // Extract the filename from the URL to determine the format (extension)
        $filename = parse_url($originalUrl, PHP_URL_PATH);

        // Determine the channel format based on URL or container extension
        if (Str::endsWith($filename, '.m3u8')) {
            $episodeFormat = 'm3u8';
        } elseif (Str::endsWith($filename, '.ts')) {
            $episodeFormat = 'ts';
        } else {
            if ($playlist->xtream ?? false) {
                $episodeFormat = $playlist->xtream_config['output'] ?? 'mkv'; // Default to 'mkv' if not set
            } else {
                $episodeFormat = $this->container_extension ?? 'mkv';
            }
        }

        // If a specific format is provided (e.g. from a StreamProfile), use that instead of the detected format
        if ($profileFormat) {
            $episodeFormat = $profileFormat;
        }

        // Determine the username and password to use for proxy authentication
        if ($username && $password) {
            $username = urlencode($username);
            $password = urlencode($password);
        } else {
            $username = urlencode($user->name ?? 'admin');
            $password = urlencode($playlist->getInternalAuthPassword());
        }

        // Build the proxy URL path
        $path = "/series/{$username}/{$password}/".$this->id.'.'.$episodeFormat;

        // Use relative URL for internal (in-app) players to prevent CORS and mixed-content issues
        if ($internal) {
            $url = rtrim($path, '.');
        } else {
            $url = rtrim(PlaylistService::getBaseUrl($path), '.');
        }

        // Append query parameter so our Xtream Stream controller knows to proxy the stream regardless of playlist settings
        $queryArgs = [
            'proxy' => 'true',
        ];
        if ($internal) {
            $queryArgs['player'] = 'true';
        }
        $url .= '?'.http_build_query($queryArgs);

        return $withFormat ? [$url, $episodeFormat] : $url;
    }

    /**
     * Get the added attribute with safe parsing
     */
    public function getAddedAttribute($value)
    {
        if (! $value) {
            return null;
        }

        try {
            // If it's a timestamp string, parse it
            if (is_numeric($value)) {
                return Carbon::createFromTimestamp($value);
            }

            // Try to parse as a regular date/time string
            return Carbon::parse($value);
        } catch (Exception $e) {
            // If parsing fails, return null
            return null;
        }
    }

    /**
     * Return stream_stats, probing via ffprobe and persisting if not yet populated.
     *
     * @return array<int, array{stream: array<string, mixed>}>
     */
    public function ensureStreamStats(): array
    {
        $stats = $this->stream_stats;

        if (! empty($stats)) {
            return $stats;
        }

        $stats = $this->probeStreamStats();

        if (! empty($stats)) {
            $this->updateQuietly([
                'stream_stats' => $stats,
                'stream_stats_probed_at' => now(),
            ]);
        }

        return $stats;
    }

    /**
     * Run ffprobe against this episode's URL and return parsed stats.
     *
     * @return array<int, array{stream: array<string, mixed>}>
     */
    public function probeStreamStats(int $timeout = 15): array
    {
        try {
            $url = $this->url;
            if (empty($url)) {
                return [];
            }

            $allowPrivate = PrivateNetworkGuard::allowsPrivateStreamChecks($this->user_id);
            $refusal = PrivateNetworkGuard::streamCheckRefusal($url, $allowPrivate);
            if ($refusal !== null) {
                Log::warning("Skipped ffprobe for episode \"{$this->title}\": {$refusal}");

                return [];
            }

            $process = new SymfonyProcess(GuardedFfprobe::command(['-v', 'quiet', '-print_format', 'json', '-show_streams', $url], $allowPrivate));
            $process->setTimeout($timeout);
            $process->run();

            if ($process->getExitCode() !== 0) {
                Log::warning("Error running ffprobe for episode \"{$this->title}\": {$process->getErrorOutput()}");

                return [];
            }

            $json = json_decode($process->getOutput(), true);
            if (isset($json['streams']) && is_array($json['streams'])) {
                $streamStats = [];
                foreach ($json['streams'] as $stream) {
                    if (isset($stream['codec_name'])) {
                        $streamStats[]['stream'] = [
                            'codec_type' => $stream['codec_type'],
                            'codec_name' => $stream['codec_name'],
                            'codec_long_name' => $stream['codec_long_name'] ?? null,
                            'profile' => $stream['profile'] ?? null,
                            'level' => $stream['level'] ?? null,
                            'width' => $stream['width'] ?? null,
                            'height' => $stream['height'] ?? null,
                            'bit_rate' => $stream['bit_rate'] ?? null,
                            'avg_frame_rate' => $stream['avg_frame_rate'] ?? null,
                            'display_aspect_ratio' => $stream['display_aspect_ratio'] ?? null,
                            'sample_rate' => $stream['sample_rate'] ?? null,
                            'channels' => $stream['channels'] ?? null,
                            'channel_layout' => $stream['channel_layout'] ?? null,
                            'bits_per_raw_sample' => $stream['bits_per_raw_sample'] ?? null,
                            'refs' => $stream['refs'] ?? null,
                            'pix_fmt' => $stream['pix_fmt'] ?? null,
                            'color_transfer' => $stream['color_transfer'] ?? null,
                            'color_space' => $stream['color_space'] ?? null,
                            'color_primaries' => $stream['color_primaries'] ?? null,
                            'color_range' => $stream['color_range'] ?? null,
                            'codec_tag_string' => $stream['codec_tag_string'] ?? null,
                            'side_data_list' => $stream['side_data_list'] ?? null,
                            'tags' => $stream['tags'] ?? [],
                        ];
                    }
                }

                return $streamStats;
            }
        } catch (Exception $e) {
            Log::warning("Error running ffprobe for episode \"{$this->title}\": {$e->getMessage()}");
        }

        return [];
    }
}
