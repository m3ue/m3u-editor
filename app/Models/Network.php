<?php

namespace App\Models;

use App\Enums\TranscodeMode;
use Illuminate\Database\Eloquent\Factories\HasFactory;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;
use Illuminate\Database\Eloquent\Relations\HasMany;

class Network extends Model
{
    use HasFactory;

    /**
     * The attributes that should be cast to native types.
     *
     * @var array
     */
    protected $casts = [
        'id' => 'integer',
        'channel_number' => 'integer',
        'enabled' => 'boolean',
        'loop_content' => 'boolean',
        'user_id' => 'integer',
        'media_server_integration_id' => 'integer',
        'schedule_generated_at' => 'datetime',
        'schedule_window_days' => 'integer',
        'auto_regenerate_schedule' => 'boolean',
        // Broadcast settings
        'broadcast_enabled' => 'boolean',
        'broadcast_requested' => 'boolean',
        'segment_duration' => 'integer',
        'hls_list_size' => 'integer',
        'transcode_mode' => TranscodeMode::class,
        'video_bitrate' => 'integer',
        'audio_bitrate' => 'integer',
        'broadcast_started_at' => 'datetime',
        'broadcast_pid' => 'integer',
        'broadcast_programme_id' => 'integer',
        'broadcast_initial_offset_seconds' => 'integer',
        'broadcast_scheduled_start' => 'datetime',
        'broadcast_schedule_enabled' => 'boolean',
        'broadcast_on_demand' => 'boolean',
        'broadcast_last_connection_at' => 'datetime',
        // HLS continuity tracking
        'broadcast_segment_sequence' => 'integer',
        'broadcast_discontinuity_sequence' => 'integer',
        // Retry tracking
        'broadcast_fail_count' => 'integer',
        'broadcast_last_failed_at' => 'datetime',
        'broadcast_last_exit_code' => 'integer',
        'broadcast_restart_locked' => 'boolean',
        'broadcast_boot_recovery_until' => 'datetime',
        // Manual schedule
        'manual_schedule_recurrence' => 'string',
        'schedule_gap_seconds' => 'integer',
    ];

    /**
     * If a broadcast reference exists (programme + initial offset), compute the
     * effective seek position for 'now' taking into account time elapsed since
     * the broadcast was originally started. Returns null if no persisted
     * reference exists.
     */
    public function getPersistedBroadcastSeekForNow(): ?int
    {
        if (! $this->broadcast_programme_id || ! $this->broadcast_started_at || $this->broadcast_initial_offset_seconds === null) {
            return null;
        }

        $programme = $this->programmes()->where('id', $this->broadcast_programme_id)->first();

        // If the original programme still exists and is currently airing, continue from persisted offset + elapsed
        if ($programme && now()->between($programme->start_time, $programme->end_time)) {
            $elapsed = $this->broadcast_started_at->diffInSeconds(now());

            return (int) max(0, $this->broadcast_initial_offset_seconds + $elapsed);
        }

        // Otherwise, fall back to current programme's seek position
        return $this->getCurrentSeekPosition();
    }

    /**
     * Resolve route binding - use UUID for public routes, ID for admin.
     */
    public function resolveRouteBinding($value, $field = null)
    {
        // If it looks like a UUID, find by uuid
        if (preg_match('/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i', $value)) {
            return $this->where('uuid', $value)->firstOrFail();
        }

        // Otherwise use default (id)
        return parent::resolveRouteBinding($value, $field);
    }

    /**
     * Get the user that owns this network.
     */
    public function user(): BelongsTo
    {
        return $this->belongsTo(User::class);
    }

    /**
     * Get the media server integration this network is associated with.
     *
     * @return BelongsTo<MediaServerIntegration, $this>
     */
    public function mediaServerIntegration(): BelongsTo
    {
        return $this->belongsTo(MediaServerIntegration::class);
    }

    /**
     * Get the playlist this network outputs to (for M3U generation).
     */
    public function networkPlaylist(): BelongsTo
    {
        return $this->belongsTo(Playlist::class, 'network_playlist_id');
    }

    /**
     * Get the content items assigned to this network.
     */
    public function networkContent(): HasMany
    {
        return $this->hasMany(NetworkContent::class)->orderBy('sort_order');
    }

    /**
     * Get the generated programme schedule.
     */
    public function programmes(): HasMany
    {
        return $this->hasMany(NetworkProgramme::class)->orderBy('start_time');
    }

    /**
     * Check if the schedule needs to be regenerated.
     * Returns false if auto_regenerate_schedule is disabled.
     */
    public function needsScheduleRegeneration(): bool
    {
        // If auto-regeneration is disabled, never auto-regenerate
        if ($this->auto_regenerate_schedule === false) {
            return false;
        }

        // Manual schedules are never auto-regenerated
        if ($this->schedule_type === 'manual') {
            return false;
        }

        if (! $this->schedule_generated_at) {
            return true;
        }

        // Regenerate if last programme ends within 24 hours. reorder() is required here:
        // the programmes() relation already carries its own orderBy('start_time'), and
        // chaining latest('end_time') onto it only appends a second order-by rather than
        // replacing it - silently selecting the earliest-starting programme instead of
        // the actual last-ending one.
        $lastProgramme = $this->programmes()->reorder('end_time', 'desc')->first();
        if (! $lastProgramme) {
            return true;
        }

        // A past end_time means coverage has already run out - always regenerate.
        // For a future end_time, diffInHours() must be computed from "now" to "end_time"
        // (not the other way around) to get a reliable sign: calling it the other way
        // has returned a negative hour count for this exact comparison, which is always
        // < 24 and would wrongly treat a healthy multi-day-future schedule as expiring.
        if ($lastProgramme->end_time->isPast()) {
            return true;
        }

        return now()->diffInHours($lastProgramme->end_time) < 24;
    }

    /**
     * Get the EPG URL for this network.
     */
    public function getEpgUrlAttribute(): string
    {
        return route('network.epg', ['network' => $this->uuid]);
    }

    /**
     * Get the stream URL for this network.
     * Returns HLS playlist URL if broadcasting, otherwise legacy stream endpoint.
     */
    public function getStreamUrlAttribute(): string
    {
        if ($this->broadcast_enabled && ($this->isBroadcasting() || $this->broadcast_requested)) {
            return route('network.hls.playlist', ['network' => $this->uuid]);
        }

        return route('network.stream', ['network' => $this->uuid, 'container' => 'ts']);
    }

    /**
     * Get the HLS playlist URL for this network.
     */
    public function getHlsUrlAttribute(): string
    {
        return route('network.hls.playlist', ['network' => $this->uuid]);
    }

    /**
     * Check if this network is currently broadcasting.
     */
    public function isBroadcasting(): bool
    {
        return $this->broadcast_started_at !== null && $this->broadcast_pid !== null;
    }

    /**
     * Check if this network is waiting for its scheduled start time.
     */
    public function isWaitingForScheduledStart(): bool
    {
        return $this->broadcast_enabled
            && $this->broadcast_schedule_enabled
            && $this->broadcast_scheduled_start !== null
            && now()->lt($this->broadcast_scheduled_start);
    }

    /**
     * Check if this network is configured for on-demand broadcast startup.
     */
    public function isOnDemandBroadcast(): bool
    {
        return $this->broadcast_enabled && (bool) $this->broadcast_on_demand;
    }

    /**
     * Check if there has been a recent connection to this network's broadcast.
     */
    public function hasRecentBroadcastConnection(int $windowSeconds = 30): bool
    {
        if (! $this->broadcast_last_connection_at) {
            return false;
        }

        return $this->broadcast_last_connection_at->gte(now()->subSeconds($windowSeconds));
    }

    /**
     * Resolve the on-demand connection freshness window from configuration.
     */
    public function getBroadcastConnectionWindowSeconds(): int
    {
        $disconnectSeconds = (int) config('proxy.broadcast_on_demand_disconnect_seconds', 120);
        $overlapSeconds = (int) config('proxy.broadcast_on_demand_overlap_seconds', 30);

        return max(1, $disconnectSeconds + $overlapSeconds);
    }

    /**
     * Check if the network should remain in waiting-for-connection state.
     */
    public function isWaitingForConnection(?int $windowSeconds = null): bool
    {
        if (! $this->isOnDemandBroadcast()) {
            return false;
        }

        if (! $this->broadcast_requested) {
            return false;
        }

        if ($this->isBroadcasting()) {
            return false;
        }

        $effectiveWindowSeconds = $windowSeconds && $windowSeconds > 0
            ? $windowSeconds
            : $this->getBroadcastConnectionWindowSeconds();

        return ! $this->hasRecentBroadcastConnection($effectiveWindowSeconds);
    }

    /**
     * Get the current programme that should be playing now.
     */
    public function getCurrentProgramme(): ?NetworkProgramme
    {
        return $this->programmes()
            ->where('start_time', '<=', now())
            ->where('end_time', '>', now())
            ->first();
    }

    /**
     * Get the next programme after the current one.
     */
    public function getNextProgramme(): ?NetworkProgramme
    {
        return $this->programmes()
            ->where('start_time', '>', now())
            ->orderBy('start_time')
            ->first();
    }

    /**
     * Calculate the seek position into the current programme.
     */
    public function getCurrentSeekPosition(): int
    {
        $current = $this->getCurrentProgramme();
        if (! $current) {
            return 0;
        }

        return (int) $current->start_time->diffInSeconds(now(), false);
    }

    /**
     * Get the effective group name for this network.
     * Uses the configured group_name, falling back to "Networks".
     */
    public function getEffectiveGroupNameAttribute(): string
    {
        return $this->group_name ?: 'Networks';
    }

    /**
     * The media server's id for a programme's content: the id in its info, else an episode's
     * source id, else a VOD's movie data id (the Rust worker's `media_server_item_id()`).
     */
    public static function mediaServerItemIdFor(mixed $content): ?string
    {
        if (isset($content->info['media_server_id'])) {
            return (string) $content->info['media_server_id'];
        }

        if (isset($content->source_episode_id) && $content->source_episode_id) {
            return (string) $content->source_episode_id;
        }

        if (isset($content->source_channel_id) && $content->source_channel_id) {
            return (string) $content->source_channel_id;
        }

        if (isset($content->movie_data['movie_data']['id'])) {
            return (string) $content->movie_data['movie_data']['id'];
        }

        return null;
    }

    /**
     * Whether the programme airing now exposes subtitles: a subtitle track preference (the
     * content's override on this network, else the network's default) outside Server mode,
     * whose transcode strips subtitles. The Rust worker's `subtitles_enabled_for_proxy()`.
     */
    public function subtitlesEnabledForCurrentBroadcast(): bool
    {
        $content = $this->getCurrentProgramme()?->contentable;

        $preference = null;
        if ($content instanceof Model) {
            $override = NetworkContent::findForNetwork($this, $content)?->preferred_subtitle_track;
            if ($override !== null && $override !== '') {
                $preference = $override;
            }
        }
        $preference ??= $this->preferred_subtitle_track;

        if ($preference !== null && $preference !== '' && str_contains($preference, ':')) {
            [$position, $nativeId] = explode(':', $preference, 2);
            $preference = $this->transcode_mode === TranscodeMode::Server ? $nativeId : $position;
        }

        return $preference !== null && $preference !== ''
            && $this->transcode_mode !== TranscodeMode::Server;
    }

    /**
     * Get the remaining duration of the current programme in seconds.
     */
    public function getCurrentRemainingDuration(): int
    {
        $current = $this->getCurrentProgramme();
        if (! $current) {
            return 0;
        }

        return (int) now()->diffInSeconds($current->end_time, false);
    }
}
