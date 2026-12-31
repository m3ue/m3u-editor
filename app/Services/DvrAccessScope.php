<?php

namespace App\Services;

use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\DvrRecording;
use App\Models\DvrRecordingRule;
use App\Models\DvrSetting;
use App\Models\MergedPlaylist;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\PlaylistAuth;
use App\Models\User;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Support\Facades\DB;

/**
 * DVR access scoping shared by the DVR API surfaces.
 *
 * An instance is the set of DVR settings, recordings and rules a Sanctum-authenticated
 * account owner may see and manage (every DVR setting they own). The static helpers
 * resolve the same things for a playlist credential and back the Xtream DVR actions,
 * so both surfaces agree on scoping, capability gating and which DvrSetting a write
 * lands on.
 */
class DvrAccessScope
{
    /**
     * @param  array<int, int>  $dvrSettingIds
     */
    public function __construct(
        public readonly int $userId,
        public readonly array $dvrSettingIds,
    ) {}

    /**
     * Scope an account owner to every DVR setting they own.
     */
    public static function forUser(User $user): self
    {
        return new self(
            userId: $user->id,
            dvrSettingIds: DvrSetting::where('user_id', $user->id)->pluck('id')->all(),
        );
    }

    /**
     * Whether DVR is usable at all for this caller - see DvrCapabilityGate.
     */
    public function granted(): bool
    {
        return self::grantedForSettingIds($this->dvrSettingIds, null, false);
    }

    /**
     * @return Builder<DvrRecording>
     */
    public function recordings(): Builder
    {
        return DvrRecording::whereIn('dvr_setting_id', $this->dvrSettingIds);
    }

    /**
     * @return Builder<DvrRecordingRule>
     */
    public function rules(): Builder
    {
        return DvrRecordingRule::whereIn('dvr_setting_id', $this->dvrSettingIds);
    }

    /**
     * Find a channel the caller is allowed to record from.
     */
    public function findChannel(int $channelId): ?Channel
    {
        return Channel::where('user_id', $this->userId)->whereKey($channelId)->first();
    }

    /**
     * IDs of the channels in scope whose EPG channel id (tvg_id) matches, lowest channel number first.
     *
     * @return array<int, int>
     */
    public function channelIdsForTvgId(string $tvgId): array
    {
        return Channel::where('user_id', $this->userId)
            ->whereHas('epgChannel', fn (Builder $epgQuery) => $epgQuery->where('channel_id', $tvgId))
            ->orderBy('channels.channel')
            ->pluck('channels.id')
            ->all();
    }

    /**
     * Resolve the DvrSetting a new recording/rule should be written against.
     *
     * With a channel, only an enabled setting that actually covers that channel
     * qualifies: its own playlist's setting first, then a custom/merged playlist
     * setting whose channels include it. Returns null otherwise, so turning DVR off
     * for a playlist stops the API from recording its channels, and a recording is
     * never filed under an unrelated playlist's storage, capacity and proxy rules.
     * Without a channel (an "any channel" series rule), the first enabled setting.
     */
    public function settingForWrite(?int $channelId = null): ?DvrSetting
    {
        $enabledSettings = DvrSetting::whereIn('id', $this->dvrSettingIds)
            ->where('enabled', true)
            ->orderBy('id')
            ->get();

        if ($channelId === null) {
            return $enabledSettings->first();
        }

        $channel = $this->findChannel($channelId);

        if (! $channel) {
            return null;
        }

        return $enabledSettings->first(fn (DvrSetting $setting) => $channel->playlist_id !== null && $setting->playlist_id === $channel->playlist_id)
            ?? $enabledSettings->first(fn (DvrSetting $setting) => $setting->playlist_id === null
                && (bool) $setting->ownerChannels()?->where('channels.id', $channel->id)->exists());
    }

    /**
     * Single source of truth for whether DVR is usable at all: global config,
     * the DvrSettings in scope, and (for guest credentials) the PlaylistAuth's
     * own dvr_enabled flag. Granted if ANY setting in scope passes the gate, so a
     * CustomPlaylist/MergedPlaylist wrapper whose channels come from a DVR-enabled
     * source isn't gated out before its recordings are even looked up.
     *
     * @param  array<int, int>  $dvrSettingIds
     */
    public static function grantedForSettingIds(array $dvrSettingIds, ?PlaylistAuth $playlistAuth, bool $isGuestCredential): bool
    {
        if ($dvrSettingIds === []) {
            return false;
        }

        return DvrSetting::whereIn('id', $dvrSettingIds)->get()->contains(
            fn (DvrSetting $setting) => DvrCapabilityGate::granted($setting, $playlistAuth, $isGuestCredential)
        );
    }

    /**
     * The playlist a login came through, when it serves only some of the channels recorded
     * by the DVR settings behind it: a custom playlist (or an alias of one), or an alias that
     * limits its live groups. Its recordings are limited to those channels too, though
     * they're filed under the source playlist.
     */
    public static function limitedPlaylist(?Model $playlist): PlaylistAlias|CustomPlaylist|null
    {
        if ($playlist instanceof PlaylistAlias) {
            return $playlist->custom_playlist_id || $playlist->hasLiveGroupFilter() ? $playlist : null;
        }

        return $playlist instanceof CustomPlaylist ? $playlist : null;
    }

    /**
     * The DVR setting of a limited playlist's own, whose recordings are all its channels': a
     * custom playlist's. An alias that limits its live groups has none.
     */
    public static function ownSettingId(PlaylistAlias|CustomPlaylist $limited): ?int
    {
        if ($limited instanceof PlaylistAlias) {
            return $limited->hasLiveGroupFilter() ? null : $limited->getEffectivePlaylist()?->dvrSetting?->getKey();
        }

        return $limited->dvrSetting?->getKey();
    }

    /**
     * Limit recordings or rules to what a playlist credential may reach: a guest's own, or
     * (for any other login on a limited playlist) those of the channels it serves.
     *
     * @param  Builder<DvrRecording>|Builder<DvrRecordingRule>  $query
     */
    public static function scopeToLogin(Builder $query, ?PlaylistAuth $playlistAuth, PlaylistAlias|CustomPlaylist|null $limited): void
    {
        if ($playlistAuth) {
            $query->where('playlist_auth_id', $playlistAuth->id);
        } elseif ($limited) {
            $query->whereIn('channel_id', $limited->channels()->select('channels.id'));

            if ($ownSettingId = self::ownSettingId($limited)) {
                $query->orWhere('dvr_setting_id', $ownSettingId);
            }
        }
    }

    /**
     * The recordings a playlist credential may reach: those on a DVR setting its playlist
     * uses, limited to the login (see scopeToLogin()).
     *
     * @return Builder<DvrRecording>
     */
    public static function reachableRecordings(?Model $playlist, ?PlaylistAuth $playlistAuth): Builder
    {
        $effective = $playlist instanceof PlaylistAlias ? $playlist->getEffectivePlaylist() : $playlist;

        return DvrRecording::query()
            ->whereIn('dvr_setting_id', $effective ? self::settingIdsForPlaylist($effective) : [])
            ->where(fn (Builder $query) => self::scopeToLogin($query, $playlistAuth, self::limitedPlaylist($playlist)));
    }

    /**
     * Whether a login must choose a channel for a series rule on this setting. The scheduler
     * limits a guest's any-channel rule to the channels they're served; any other login on a
     * limited playlist leaves nothing on the rule to limit it by, so the setting mustn't
     * record other channels.
     */
    public static function needsChannel(?PlaylistAuth $playlistAuth, PlaylistAlias|CustomPlaylist|null $limited, int $settingId): bool
    {
        return ! $playlistAuth && $limited && self::ownSettingId($limited) !== $settingId;
    }

    /**
     * Resolve every DVR setting id a playlist's recordings could be filed under: its own
     * dvrSetting (if configured directly on it), plus the dvrSettings of the source
     * Playlists behind it when it's a CustomPlaylist or MergedPlaylist wrapper, so a
     * recording remains visible and manageable no matter which of those it was scheduled
     * against.
     *
     * @return array<int, int>
     */
    public static function settingIdsForPlaylist(Playlist|CustomPlaylist|MergedPlaylist $playlist): array
    {
        if ($playlist instanceof Playlist) {
            return $playlist->dvrSetting ? [$playlist->dvrSetting->id] : [];
        }

        $sourcePlaylistIds = $playlist instanceof MergedPlaylist
            ? DB::table('merged_playlist_playlist')
                ->where('merged_playlist_id', $playlist->id)
                // Skip sources whose live channels aren't merged: what they record isn't
                // reachable through this wrapper either.
                ->where('include_live', true)
                ->pluck('playlist_id')
            : $playlist->channels()
                ->whereNotNull('channels.playlist_id')
                ->groupBy('channels.playlist_id')
                ->distinct()
                ->pluck('channels.playlist_id');

        $settingIds = DvrSetting::whereIn('playlist_id', $sourcePlaylistIds)
            ->pluck('id')
            ->toArray();

        // Include the wrapper's own setting too, in case a recording was ever
        // scheduled against it directly.
        if ($playlist->dvrSetting) {
            $settingIds[] = $playlist->dvrSetting->id;
        }

        return array_values(array_unique($settingIds));
    }

    /**
     * Resolve the single DvrSetting a new recording/rule should be written against,
     * when accessed through a CustomPlaylist/MergedPlaylist wrapper. Mirrors
     * settingIdsForPlaylist()'s read-side resolution, but a write needs exactly one
     * target: prefers the given channel's own source Playlist's DvrSetting (so
     * scheduling a specific channel through a wrapper always lands on the right
     * source, even when the wrapper spans multiple DVR-enabled sources), then falls
     * back to the wrapper's own DvrSetting, then the first DVR-enabled source
     * (covers the "any channel" series-rule case).
     */
    public static function settingForWriteOnPlaylist(Playlist|CustomPlaylist|MergedPlaylist $playlist, ?int $channelId = null): ?DvrSetting
    {
        if ($channelId) {
            $channel = $playlist->channels()->where('channels.id', $channelId)->first();
            if ($channel?->playlist_id) {
                $setting = DvrSetting::where('playlist_id', $channel->playlist_id)->first();
                if ($setting?->enabled) {
                    return $setting;
                }
            }
        }

        if ($playlist->dvrSetting) {
            return $playlist->dvrSetting;
        }

        $settingIds = self::settingIdsForPlaylist($playlist);

        if ($settingIds === []) {
            return null;
        }

        // settingIdsForPlaylist() returns every source's setting regardless of its
        // own enabled flag (that filtering is the read-side's job); the any-channel
        // write fallback this docblock promises must pick an actually enabled one,
        // not just the first id regardless of order.
        return DvrSetting::whereIn('id', $settingIds)->where('enabled', true)->first();
    }
}
