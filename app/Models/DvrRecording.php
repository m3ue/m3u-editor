<?php

namespace App\Models;

use App\Casts\UtcDateTime;
use App\Enums\DvrRecordingStatus;
use App\Enums\DvrRuleType;
use App\Events\DvrRecordingStatusEvent;
use App\Notifications\Notification as AppNotification;
use App\Services\PlaylistUrlService;
use App\Services\ShowMetadataService;
use App\Support\EpisodeNumberParser;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Factories\HasFactory;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;
use Illuminate\Database\Eloquent\Relations\HasOne;
use Illuminate\Support\Carbon;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\Str;
use Symfony\Component\HttpFoundation\StreamedResponse;

class DvrRecording extends Model
{
    use HasFactory;

    /**
     * Bare film genres that EPG providers use as the whole category for movies.
     * A subtitle alongside one of these is not evidence of an episode. Matched
     * against the entire category, so "Crime drama" or "Kids animation" don't count.
     *
     * @var list<string>
     */
    private const FILM_GENRE_CATEGORIES = [
        'drama', 'action', 'thriller', 'comedy', 'horror', 'romance', 'western',
        'sci-fi', 'science fiction', 'fantasy', 'adventure', 'crime', 'mystery', 'suspense',
    ];

    /**
     * @return array<string, string>
     */
    protected function casts(): array
    {
        return [
            'status' => DvrRecordingStatus::class,
            'user_cancelled' => 'boolean',
            'attempt_count' => 'integer',
            'season' => 'integer',
            'episode' => 'integer',
            'scheduled_start' => UtcDateTime::class,
            'scheduled_end' => UtcDateTime::class,
            'actual_start' => UtcDateTime::class,
            'actual_end' => UtcDateTime::class,
            'duration_seconds' => 'integer',
            'file_size_bytes' => 'integer',
            'file_missing_since' => UtcDateTime::class,
            'metadata' => 'array',
            'programme_start' => UtcDateTime::class,
            'programme_end' => UtcDateTime::class,
            'epg_programme_data' => 'array',
            'pid' => 'integer',
        ];
    }

    protected static function boot(): void
    {
        parent::boot();

        static::creating(function (DvrRecording $recording): void {
            if (empty($recording->uuid)) {
                $recording->uuid = (string) Str::uuid();
            }
        });

        static::created(function (DvrRecording $recording): void {
            $recording->broadcastStatus();
        });

        static::updated(function (DvrRecording $recording): void {
            if ($recording->wasChanged('status')) {
                $recording->broadcastStatus();

                // Once/Manual rules are one-shot — they will never match another
                // programme, so there's no reason to wait for the recording row
                // itself to be deleted before cleaning up the spent rule (unlike
                // Series rules, which stay alive for future episodes and are only
                // cleaned up on deletion, see the `deleting` hook below). Without
                // this, choosing "Keep recording" on an in-progress recording (or
                // simply letting one finish normally) left the rule enabled and
                // orphaned in the editor's Rules list forever.
                if (in_array($recording->status, [
                    DvrRecordingStatus::Completed,
                    DvrRecordingStatus::Failed,
                    DvrRecordingStatus::Cancelled,
                ], true)) {
                    self::deleteSpentOneShotRule($recording);
                }
            }
        });

        static::deleting(function (DvrRecording $recording): void {
            // Broadcast first, before any cascade/file cleanup below can fail —
            // the TV app needs to hear about a deletion regardless of whether
            // the on-disk cleanup succeeds.
            try {
                $recording->broadcastDeleted();
            } catch (\Throwable $e) {
                Log::warning("DvrRecording deleting hook: could not broadcast deletion: {$e->getMessage()}", [
                    'recording_id' => $recording->id,
                ]);
            }

            $recording->deleteRecordedFiles();
            self::deleteLibraryItems($recording->vodChannel, $recording->vodEpisode, $recording->id);

            // Cascade to the recording rule that produced this recording.
            // - Once / Manual rules: always remove (one-shot).
            // - Series rules: remove only when this was the last sibling recording
            //   so an in-progress season keeps its rule alive.
            $rule = $recording->recordingRule;
            if ($rule) {
                $isOneShot = in_array($rule->type, [DvrRuleType::Once, DvrRuleType::Manual], true);
                $hasSiblings = DvrRecording::where('dvr_recording_rule_id', $rule->id)
                    ->where('id', '!=', $recording->id)
                    ->exists();

                if ($isOneShot || ! $hasSiblings) {
                    self::deleteRuleQuietly($rule, $recording, 'deleting hook');
                }
            }

            $recording->pruneRecordedDirs();
        });
    }

    /**
     * The deleting hook's file cleanup: the recording's file and its comskip sidecars on
     * the setting's disk, unless another recording still points at the file. Also run by
     * the Rust app's DvrRecordingDeleted callback for recordings it deleted.
     */
    public function deleteRecordedFiles(): void
    {
        // Delete the physical file from disk using the storage facade (file_path is relative).
        // Recordings post-processed before output paths were made unique can share one
        // file with another row (same title, same day); never delete a file another
        // recording still points at.
        if ($this->file_path && $this->fileIsSharedWithOtherRecordings()) {
            Log::info("DvrRecording deleting hook: keeping {$this->file_path}, another recording still uses it", [
                'recording_id' => $this->id,
            ]);
        } elseif ($this->file_path) {
            $disk = $this->dvrSetting?->storage_disk ?: config('dvr.storage_disk', 'local');

            try {
                if (Storage::disk($disk)->exists($this->file_path)) {
                    Storage::disk($disk)->delete($this->file_path);
                }

                // Delete comskip sidecar files: .edl, .txt, and .logo.txt
                $basePath = preg_replace('/\.[^.]+$/', '', $this->file_path);
                foreach (['.edl', '.txt', '.logo.txt'] as $ext) {
                    $sidecarPath = $basePath.$ext;
                    if (Storage::disk($disk)->exists($sidecarPath)) {
                        Storage::disk($disk)->delete($sidecarPath);
                    }
                }
            } catch (\Throwable $e) {
                Log::warning("DvrRecording deleting hook: could not delete file {$this->file_path}: {$e->getMessage()}", [
                    'recording_id' => $this->id,
                ]);
            }
        }
    }

    /**
     * The deleting hook's library cascade: the VOD channel and episode made from the
     * recording, then the episode's series (or season) once it has no episodes left.
     */
    public static function deleteLibraryItems(?Channel $vodChannel, ?Episode $vodEpisode, ?int $recordingId): void
    {
        // Cascade to VOD channel and episode inside a transaction so both nulls + deletes
        // are atomic. The dvr_recording_id is nulled first so the Channel/Episode deleting
        // hooks don't attempt to re-delete this recording (re-entrance guard).
        try {
            DB::transaction(function () use ($vodChannel, $vodEpisode): void {
                if ($vodChannel) {
                    $vodChannel->dvr_recording_id = null;
                    $vodChannel->save();
                    $vodChannel->delete();
                }

                if ($vodEpisode) {
                    // Capture the parent IDs BEFORE the delete so we can prune
                    // an empty parent if this episode was the last in its Series
                    // (issue #1372: the TV app was listing series with no
                    // remaining episodes). FK cascade on
                    // seasons.series_id / episodes.series_id takes care of any
                    // lingering Season/Episode rows when the Series itself is
                    // removed, so we never hand-roll that teardown.
                    $seriesId = $vodEpisode->series_id;
                    $seasonId = $vodEpisode->season_id;

                    $vodEpisode->dvr_recording_id = null;
                    $vodEpisode->save();
                    $vodEpisode->delete();

                    if (Episode::where('series_id', $seriesId)->doesntExist()) {
                        // Series has zero remaining episodes - drop it. The
                        // shared "DVR Recordings" Category is intentionally
                        // NOT touched here: findOrCreateDvrCategory() reuses
                        // one Category per playlist across every DVR series.
                        Series::find($seriesId)?->delete();
                    } elseif (Episode::where('season_id', $seasonId)->doesntExist()) {
                        // Series survives but this episode's Season is now
                        // empty - prune the empty Season row. Seasons
                        // accumulate per series via Season::firstOrCreate,
                        // so empty rows would otherwise linger.
                        Season::find($seasonId)?->delete();
                    }
                }
            });
        } catch (\Throwable $e) {
            Log::warning("DvrRecording deleting hook: could not cascade-delete VOD channel/episode: {$e->getMessage()}", [
                'recording_id' => $recordingId,
            ]);
        }
    }

    /**
     * The deleting hook's last step: now-empty library directories above the file pruned.
     */
    public function pruneRecordedDirs(): void
    {
        // Best-effort: prune now-empty parent directories up to (but not including)
        // the library root, so the storage tree doesn't accumulate empty Year/Title dirs.
        if ($this->file_path) {
            $disk = $this->dvrSetting?->storage_disk ?: config('dvr.storage_disk', 'local');
            self::pruneEmptyParentDirs($disk, $this->file_path, 'library');
        }
    }

    /**
     * Deletes a spent Once/Manual rule once its one and only recording reaches
     * a terminal status. Unlike the deletion cascade below, this never touches
     * Series rules — a completed episode doesn't mean the season is over, and
     * future sibling recordings for the same rule may not exist yet (they're
     * matched closer to their air time), so the "no siblings left" heuristic
     * that's safe on deletion would be wrong here.
     */
    private static function deleteSpentOneShotRule(self $recording): void
    {
        $rule = $recording->recordingRule;
        if (! $rule || ! in_array($rule->type, [DvrRuleType::Once, DvrRuleType::Manual], true)) {
            return;
        }

        self::deleteRuleQuietly($rule, $recording, 'updated hook');
    }

    private static function deleteRuleQuietly(DvrRecordingRule $rule, self $recording, string $context): void
    {
        try {
            $rule->delete();
        } catch (\Throwable $e) {
            Log::warning("DvrRecording {$context}: could not delete rule {$rule->id}: {$e->getMessage()}", [
                'recording_id' => $recording->id,
            ]);
        }
    }

    /**
     * Resolve the EPG programme icon URL from the stored programme data.
     */
    public function getEpgProgrammeIconAttribute(): ?string
    {
        $data = $this->epg_programme_data;

        if (! empty($data['icon'])) {
            return $data['icon'];
        }

        return null;
    }

    /**
     * Resolve the series poster URL.
     * Prefers the VOD episode's series cover, falls back to ShowMetadataService.
     */
    public function getSeriesPosterAttribute(): ?string
    {
        $episode = $this->vodEpisode;
        if ($episode && $episode->series && ! empty($episode->series->cover)) {
            return $episode->series->cover;
        }

        if (! empty($this->title)) {
            $posters = app(ShowMetadataService::class)->resolvePosters([$this->title]);

            return $posters[$this->title] ?? null;
        }

        return null;
    }

    /**
     * Resolve the episode cover URL from the VOD episode, if present.
     */
    public function getEpisodeCoverAttribute(): ?string
    {
        $episode = $this->vodEpisode;

        return $episode && ! empty($episode->cover) ? $episode->cover : null;
    }

    /**
     * Poster of the library item this recording became: the series cover for
     * an episode, the movie's poster otherwise. Null until the recording is
     * in the library. May be a relative path (generated DVR art).
     */
    public function libraryPoster(): ?string
    {
        $cover = $this->vodEpisode?->series?->cover;
        if (! empty($cover)) {
            return $cover;
        }

        $logo = $this->vodChannel?->logo;

        return ! empty($logo) ? $logo : null;
    }

    /**
     * Resolve the channel icon URL.
     * Prefers custom EPG icon, then standard EPG icon, then channel logo.
     */
    public function getChannelIconAttribute(): ?string
    {
        $channel = $this->channel;
        if (! $channel) {
            return null;
        }

        $epgChannel = $channel->epgChannel;
        if ($epgChannel) {
            if (! empty($epgChannel->icon_custom)) {
                return $epgChannel->icon_custom;
            }

            if (! empty($epgChannel->icon)) {
                return $epgChannel->icon;
            }
        }

        return $channel->logo ?: null;
    }

    /**
     * Pushes this recording's current status to the owning playlist's TV app
     * channel over Reverb, so clients can mark channels as recording live
     * instead of polling get_dvr_recordings. Silently no-ops when the
     * dvr setting's owning playlist can't be resolved (e.g. orphaned rows).
     */
    public function broadcastStatus(): void
    {
        $event = DvrRecordingStatusEvent::fromRecording($this);

        if ($event) {
            broadcast($event);
        }
    }

    /**
     * Pushes a `deleted` status so the TV app removes this recording from its
     * local list — the server is the source of truth, and a recording
     * deleted here (Filament, retention, delete_dvr_recording) has no other
     * signal that would otherwise tell the client it's gone.
     */
    public function broadcastDeleted(): void
    {
        $event = DvrRecordingStatusEvent::forDeletion($this);

        if ($event) {
            broadcast($event);
        }
    }

    /**
     * Sends a persisted TV notification (Notifications screen, unread badge,
     * channel-subscription filtering) for a user-facing status change. Only
     * called for transitions worth surfacing to the user — started, completed,
     * failed, cancelled — not every status change broadcastStatus() covers
     * (e.g. post_processing has no user-facing notification).
     */
    public function notifyTv(string $title, string $status): void
    {
        $playlist = $this->dvrSetting?->owner();

        if (! $playlist) {
            return;
        }

        $playlistAuth = $this->playlistAuth;

        // A guest whose credential has since been disabled, has expired, or
        // had DVR access turned off shouldn't keep receiving notifications
        // about recordings tied to their account.
        if ($playlistAuth && ! $playlistAuth->isEligibleForDvrNotifications()) {
            return;
        }

        AppNotification::make()
            ->title($title)
            ->body($this->title)
            ->status($status)
            // Owner-created recordings (null playlistAuth) notify only the
            // admin/owner channel; guest recordings notify only the guest who
            // created them — never every other guest sharing the playlist.
            ->tvBroadcast(
                $playlist,
                'dvr',
                adminOnly: $playlistAuth === null,
                playlistAuth: $playlistAuth,
            );
    }

    public function user(): BelongsTo
    {
        return $this->belongsTo(User::class);
    }

    public function playlistAuth(): BelongsTo
    {
        return $this->belongsTo(PlaylistAuth::class);
    }

    public function dvrSetting(): BelongsTo
    {
        return $this->belongsTo(DvrSetting::class);
    }

    public function recordingRule(): BelongsTo
    {
        return $this->belongsTo(DvrRecordingRule::class, 'dvr_recording_rule_id');
    }

    public function channel(): BelongsTo
    {
        return $this->belongsTo(Channel::class);
    }

    /**
     * The VOD Channel created from this recording (movie integration).
     *
     * @return HasOne<Channel, $this>
     */
    public function vodChannel(): HasOne
    {
        return $this->hasOne(Channel::class, 'dvr_recording_id');
    }

    /**
     * The VOD Episode created from this recording (TV series integration).
     *
     * @return HasOne<Episode, $this>
     */
    public function vodEpisode(): HasOne
    {
        return $this->hasOne(Episode::class, 'dvr_recording_id');
    }

    public function scopeScheduled(Builder $query): Builder
    {
        return $query->where('status', DvrRecordingStatus::Scheduled);
    }

    public function scopeRecording(Builder $query): Builder
    {
        return $query->where('status', DvrRecordingStatus::Recording);
    }

    public function scopeCompleted(Builder $query): Builder
    {
        return $query->where('status', DvrRecordingStatus::Completed);
    }

    /**
     * Recordings whose growing HLS window the proxy still serves: recording, or
     * post-processing until DvrPostProcessorService step 4 deletes the broadcast
     * and clears proxy_network_id.
     */
    public function scopeServingLivePlaylist(Builder $query): Builder
    {
        return $query
            ->whereIn('status', [DvrRecordingStatus::Recording, DvrRecordingStatus::PostProcessing])
            ->whereNotNull('proxy_network_id');
    }

    /**
     * Instance form of scopeServingLivePlaylist().
     */
    public function servesLivePlaylist(): bool
    {
        return $this->proxy_network_id !== null
            && in_array($this->status, [DvrRecordingStatus::Recording, DvrRecordingStatus::PostProcessing], true);
    }

    /**
     * The rows that represent finished library storage: completed recordings with a
     * file, each file counted once.
     *
     * Recordings post-processed before output paths were unique can share one file
     * (same title, same day). One row stands for each file: the one that recorded the
     * largest size (a newer row may have a null or smaller figure; the file can't be
     * smaller than its largest recording). Purged, failed and scheduled rows never
     * count, nor do files retention found missing from disk. Reads recorded sizes only,
     * so it does no storage I/O; the quota measures the same files on disk
     * (the Rust worker's DVR retention).
     */
    public function scopeCountedForStorage(Builder $query): Builder
    {
        $table = $query->getModel()->getTable();

        return $query
            ->where("{$table}.status", DvrRecordingStatus::Completed->value)
            ->whereNotNull("{$table}.file_path")
            ->whereNull("{$table}.file_missing_since")
            ->where("{$table}.id", fn ($largest) => $largest
                ->from("{$table} as largest")
                ->select('largest.id')
                ->whereColumn('largest.file_path', "{$table}.file_path")
                ->whereColumn('largest.dvr_setting_id', "{$table}.dvr_setting_id")
                ->where('largest.status', DvrRecordingStatus::Completed->value)
                ->orderByRaw('coalesce(largest.file_size_bytes, -1) desc')
                ->orderByDesc('largest.id')
                ->limit(1));
    }

    public function scopeFailed(Builder $query): Builder
    {
        return $query->where('status', DvrRecordingStatus::Failed);
    }

    public function scopeUpcoming(Builder $query): Builder
    {
        return $query->whereIn('status', [
            DvrRecordingStatus::Scheduled,
            DvrRecordingStatus::Recording,
        ])->orderBy('scheduled_start');
    }

    /**
     * When this was recorded: the programme's own start, else when recording
     * actually began, else when it was scheduled to.
     */
    public function recordedAt(): ?Carbon
    {
        return $this->programme_start ?? $this->actual_start ?? $this->scheduled_start;
    }

    /**
     * Display name of the channel this was recorded from.
     */
    public function sourceChannelName(): ?string
    {
        return $this->channel?->title ?? $this->channel?->name;
    }

    /**
     * "Recorded Thu, Nov 12, 2026 7:00 PM on ESPN+ 58." - when (in the app's
     * timezone) and from which channel this was recorded. Used as the library
     * synopsis when nothing better exists, and on DVR badges in the panel.
     */
    public function recordedNote(): ?string
    {
        $recordedAt = $this->recordedAt();
        if (! $recordedAt) {
            return null;
        }

        $date = $recordedAt->copy()->setTimezone(config('app.timezone'))->locale(app()->getLocale())->isoFormat('llll');
        $channel = $this->sourceChannelName();

        return $channel
            ? __('Recorded :date on :channel.', ['date' => $date, 'channel' => $channel])
            : __('Recorded :date.', ['date' => $date]);
    }

    /**
     * Decide whether this recording is TV content (series/episode) rather than a movie.
     *
     * Priority order (first match wins):
     *
     *   1. TMDB metadata type (definitive when present)
     *   2. season/episode columns
     *   3. epg_programme_data.episode_num, when it parses as a real season/episode
     *   4. Gracenote/Schedules Direct programme ID in episode_num (dd_progid):
     *      "MV..." → movie, "EP..."/"SH..."/"SP..." → TV
     *   5. EPG category containing movie/film → movie
     *   6. Recorded by a Series rule
     *   7. EPG category with TV-ish keywords → TV
     *   8. Non-movie category with a subtitle → TV. Bare film genres ("Drama", "Action")
     *      are skipped here, since movies often carry a subtitle (tagline, edition, original title).
     *
     * series_key is deliberately not a signal: every recording gets one, including movies.
     * Neither is a TVMaze match: its singlesearch is fuzzy and returns a show for most movie titles.
     */
    public function isTvContent(): bool
    {
        $tmdbType = $this->metadata['tmdb']['type'] ?? null;

        if ($tmdbType !== null) {
            return $tmdbType === 'tv';
        }

        if ($this->season !== null || $this->episode !== null) {
            return true;
        }

        // Covers recordings made before season/episode were parsed at schedule time.
        $episodeNum = $this->epg_programme_data['episode_num'] ?? null;
        [$season, $episode] = EpisodeNumberParser::fromRaw($episodeNum);

        if ($season !== null || $episode !== null) {
            return true;
        }

        if ($episodeNum !== null && preg_match('/^(MV|EP|SH|SP)\d{6}/i', trim($episodeNum), $programmeId)) {
            return strtoupper($programmeId[1]) !== 'MV';
        }

        $category = mb_strtolower(trim((string) ($this->epg_programme_data['category'] ?? '')));

        if (Str::contains($category, ['movie', 'film'])) {
            return false;
        }

        if ($this->recordingRule?->type === DvrRuleType::Series) {
            return true;
        }

        if ($category === '') {
            return false;
        }

        if (Str::contains($category, ['series', 'episode', 'tv', 'show', 'news', 'documentary', 'talk'])) {
            return true;
        }

        if (in_array($category, self::FILM_GENRE_CATEGORIES, true)) {
            return false;
        }

        return trim((string) $this->subtitle) !== '';
    }

    /**
     * Whether this recording has a completed file on disk.
     */
    public function hasFilePath(): bool
    {
        return $this->status === DvrRecordingStatus::Completed && ! empty($this->file_path);
    }

    /**
     * Whether another recording row points at the same file as this one.
     *
     * Only possible for recordings post-processed before output paths were made
     * unique (same title + same date wrote one file for both). Deleting either row
     * must not delete the file the other still uses. Failed and cancelled rows don't
     * use a file, and the same relative path on another disk is a different file.
     *
     * @param  list<int>  $exceptIds  Other rows being removed along with this one.
     */
    public function fileIsSharedWithOtherRecordings(array $exceptIds = []): bool
    {
        if (empty($this->file_path)) {
            return false;
        }

        return static::query()
            ->with('dvrSetting:id,storage_disk')
            ->where('file_path', $this->file_path)
            ->whereKeyNot([$this->getKey(), ...$exceptIds])
            ->whereNotIn('status', [DvrRecordingStatus::Failed->value, DvrRecordingStatus::Cancelled->value])
            ->get(['id', 'dvr_setting_id'])
            ->contains(fn (self $other): bool => $other->resolveStorageDisk() === $this->resolveStorageDisk());
    }

    /**
     * Resolve the storage disk this recording's file lives on.
     */
    public function resolveStorageDisk(): string
    {
        return $this->dvrSetting?->storage_disk ?: config('dvr.storage_disk');
    }

    /**
     * Resolve the MIME type from the recording file's extension.
     */
    public function resolveMimeType(): string
    {
        return match (strtolower(pathinfo($this->file_path, PATHINFO_EXTENSION))) {
            'mp4' => 'video/mp4',
            'mkv' => 'video/x-matroska',
            default => 'video/mp2t',
        };
    }

    /**
     * Build a download response for this recording's file, or null if the
     * file is missing from disk. Delegates the actual streaming to the
     * storage disk's driver rather than hand-rolling fopen/fread, so
     * missing/unreadable files are handled by Flysystem instead of risking
     * a TypeError from feof()/fread() on a failed fopen().
     */
    public function downloadResponse(): ?StreamedResponse
    {
        $disk = $this->resolveStorageDisk();

        if (! Storage::disk($disk)->exists($this->file_path)) {
            return null;
        }

        return Storage::disk($disk)->download($this->file_path, basename($this->file_path), [
            'Content-Type' => $this->resolveMimeType(),
        ]);
    }

    /**
     * Get a human-readable display title (with S/E info if available).
     */
    public function getDisplayTitleAttribute(): string
    {
        $title = $this->title;

        if ($this->season !== null && $this->episode !== null) {
            $title .= sprintf(' S%02dE%02d', $this->season, $this->episode);
        }

        if (! empty($this->subtitle)) {
            $title .= ' - '.$this->subtitle;
        }

        return $title;
    }

    /**
     * Build the attribute array used to open this recording in the floating player.
     * Mirrors Episode::getFloatingPlayerAttributes() for consistent dispatch shape:
     * the given credentials (e.g. a guest's) when set, otherwise the owner's.
     */
    public function getFloatingPlayerAttributes(?string $username = null, ?string $password = null): array
    {
        $playlist = $this->dvrSetting?->owner();
        $format = $this->status === DvrRecordingStatus::Completed
            ? ($this->dvrSetting?->dvr_output_format ?? 'mp4')
            : 'm3u8';

        $routeParams = $username && $password
            ? ['username' => $username, 'password' => $password]
            : ['username' => $this->user->name, 'password' => $playlist?->getInternalAuthPassword()];
        $routeParams['uuid'] = $this->uuid;

        return [
            'id' => 'dvr-recording-'.$this->id,
            'stream_id' => $this->id,
            'content_type' => 'dvr_recording',
            'playlist_id' => $playlist?->id,
            'title' => $this->display_title,
            'display_title' => $this->display_title,
            'url' => PlaylistUrlService::credentialRoute('dvr.recording.stream', array_merge($routeParams, ['format' => $format])),
            'format' => $format,
            'type' => 'channel',
            'edl_url' => PlaylistUrlService::credentialRoute('dvr.recording.edl', $routeParams),
        ];
    }

    /**
     * Whether comskip (commercial detection) should run for this recording.
     *
     * Per-rule setting takes precedence when explicitly set;
     * otherwise falls back to the DvrSetting default.
     */
    public function shouldRunComskip(): bool
    {
        $rule = $this->recordingRule;
        if ($rule && $rule->enable_comskip !== null) {
            return (bool) $rule->enable_comskip;
        }

        return $this->dvrSetting?->enable_comskip ?? false;
    }

    /**
     * Resolve the comskip .ini file path for this recording.
     *
     * If the DvrSetting specifies a custom ini path that exists on the storage
     * disk, it is used. Otherwise the bundled default is returned.
     */
    public function resolveComskipIniPath(): string
    {
        $setting = $this->dvrSetting;
        $diskName = $setting?->storage_disk ?: config('dvr.storage_disk', 'dvr');

        if ($setting && $setting->comskip_ini_path) {
            try {
                if (Storage::disk($diskName)->exists($setting->comskip_ini_path)) {
                    return Storage::disk($diskName)->path($setting->comskip_ini_path);
                }
            } catch (\Exception) {
                // Fall through to default
            }
        }

        return config('dvr.comskip_default_ini');
    }

    /**
     * Walk up from $relativePath's directory and delete each directory that is
     * empty after the file has been removed. Stops at $stopAt (exclusive) or
     * at the disk root, whichever comes first.
     *
     * The file at $relativePath is assumed to already be deleted by the caller.
     */
    private static function pruneEmptyParentDirs(string $disk, string $relativePath, string $stopAt): void
    {
        try {
            $storage = Storage::disk($disk);
            $stopAt = trim($stopAt, '/');
            $dir = trim((string) dirname($relativePath), '/');

            // Walk up: library/2024/Show -> library/2024 -> library (stop)
            while ($dir !== '' && $dir !== '.' && $dir !== $stopAt) {
                if (! $storage->exists($dir)) {
                    break;
                }

                $files = $storage->files($dir);
                $subdirs = $storage->directories($dir);

                if (! empty($files) || ! empty($subdirs)) {
                    break;
                }

                $storage->deleteDirectory($dir);

                $parent = trim((string) dirname($dir), '/');
                if ($parent === $dir) {
                    break;
                }
                $dir = $parent;
            }
        } catch (\Throwable $e) {
            Log::warning("DvrRecording: pruneEmptyParentDirs failed for {$relativePath}: {$e->getMessage()}");
        }
    }
}
