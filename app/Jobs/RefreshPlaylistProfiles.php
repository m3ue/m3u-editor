<?php

namespace App\Jobs;

use App\Models\Playlist;
use App\Models\PlaylistProfile;
use App\Services\ProfileService;
use App\Services\RustWorker;
use App\Services\SubscriptionExpiryService;
use App\Services\XtreamService;
use Illuminate\Bus\Queueable;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Bus\Dispatchable;
use Illuminate\Queue\InteractsWithQueue;
use Illuminate\Queue\SerializesModels;
use Illuminate\Support\Facades\Log;

class RefreshPlaylistProfiles implements ShouldQueue
{
    use Dispatchable, InteractsWithQueue, Queueable, SerializesModels;

    /**
     * The number of times the job may be attempted.
     */
    public int $tries = 3;

    /**
     * The number of seconds to wait before retrying the job.
     */
    public int $backoff = 30;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public ?int $playlistId = null,
        public ?int $profileId = null
    ) {}

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        // The Rust worker makes the provider calls (and the pauses between them);
        // App\Jobs\RustWorker\PlaylistProfilesRefreshed stores the results
        $rustWorker = app(RustWorker::class);
        if ($rustWorker->canHandOff($this)) {
            [$profiles, $pause] = $this->profilesToRefresh();
            if ($profiles !== []) {
                $rustWorker->refreshPlaylistProfiles(array_map(fn (PlaylistProfile $profile): array => self::rustProfileCall($profile), $profiles), $pause);
            }

            return;
        }

        // Refresh a specific profile
        if ($this->profileId) {
            $profile = PlaylistProfile::find($this->profileId);
            if ($profile && $profile->supportsProviderInfo()) {
                $this->refreshProfile($profile);
            }

            return;
        }

        // Refresh all profiles for a specific playlist
        if ($this->playlistId) {
            $playlist = Playlist::find($this->playlistId);
            if ($playlist && $playlist->profiles_enabled && $playlist->xtream) {
                $this->refreshPlaylistProfiles($playlist);
            }

            return;
        }

        // Refresh all profiles for all playlists with profiles enabled
        $this->refreshAllProfiles();
    }

    /**
     * The profiles handle() refreshes, in order, and whether it pauses after each (when it
     * walks a playlist's profiles).
     *
     * @return array{0: list<PlaylistProfile>, 1: bool}
     */
    protected function profilesToRefresh(): array
    {
        if ($this->profileId) {
            $profile = PlaylistProfile::find($this->profileId);

            return [$profile && $profile->supportsProviderInfo() ? [$profile] : [], false];
        }

        $playlists = $this->playlistId
            ? Playlist::whereKey($this->playlistId)->where('profiles_enabled', true)->where('xtream', true)->get()
            : Playlist::where('profiles_enabled', true)->where('xtream', true)->get();

        $profiles = [];
        foreach ($playlists as $playlist) {
            foreach ($playlist->profiles()->get() as $profile) {
                if ($profile instanceof PlaylistProfile) {
                    $profiles[] = $profile;
                }
            }
        }

        return [$profiles, true];
    }

    /**
     * A profile's account for the Rust worker, as ProfileService::refreshProfile() connects to
     * it. A profile it can't connect to is logged as refreshProfile() logs it and sent without
     * an account (the worker only keeps its pause).
     *
     * @return array{profile_id: int, xtream: array<string, mixed>|null, rate_limited: bool}
     */
    public static function rustProfileCall(PlaylistProfile $profile): array
    {
        $xtream = self::profileXtream($profile);

        return [
            'profile_id' => $profile->id,
            'xtream' => $xtream?->rustConnection(),
            'rate_limited' => $xtream?->isRateLimited() ?? false,
        ];
    }

    /**
     * The service ProfileService::refreshProfile() calls the profile's account with.
     */
    public static function profileXtream(PlaylistProfile $profile): ?XtreamService
    {
        if (! $profile->supportsProviderInfo()) {
            Log::debug("Skipping provider info refresh for profile {$profile->id}: playlist is not Xtream-backed");

            return null;
        }

        $xtreamConfig = $profile->xtream_config;
        if (! $xtreamConfig) {
            Log::warning("Cannot refresh profile {$profile->id}: no xtream config");

            return null;
        }

        // supportsProviderInfo() means the playlist is there, and an Xtream one
        $playlist = $profile->playlist;
        if (! $playlist instanceof Playlist) {
            return null;
        }

        return XtreamService::make(playlist: $playlist, xtream_config: $xtreamConfig);
    }

    /**
     * After a refresh: the success log and expiry checks refreshProfile() runs (also run by
     * App\Jobs\RustWorker\PlaylistProfilesRefreshed).
     */
    public function refreshed(PlaylistProfile $profile, bool $success): void
    {
        if ($success) {
            Log::info("Successfully refreshed profile {$profile->id}", [
                'name' => $profile->name,
                'playlist_id' => $profile->playlist_id,
            ]);

            // Check for expiration warnings
            $this->checkExpirationWarning($profile);
        } else {
            Log::warning("Failed to refresh profile {$profile->id}", [
                'name' => $profile->name,
                'playlist_id' => $profile->playlist_id,
            ]);
        }
    }

    /**
     * Refresh all profiles across all playlists.
     *
     * M3U-backed playlists have no provider API to query and are left out.
     */
    protected function refreshAllProfiles(): void
    {
        $playlists = Playlist::where('profiles_enabled', true)
            ->where('xtream', true)
            ->get();

        if ($playlists->isEmpty()) {
            // If no playlists with profiles enabled, nothing to do
            return;
        }

        Log::info('Starting refresh of all playlist profiles', [
            'playlist_count' => $playlists->count(),
        ]);

        foreach ($playlists as $playlist) {
            $this->refreshPlaylistProfiles($playlist);
        }

        Log::info('Completed refresh of all playlist profiles');
    }

    /**
     * Refresh all profiles for a playlist.
     */
    protected function refreshPlaylistProfiles(Playlist $playlist): void
    {
        $profiles = $playlist->profiles()->get();

        Log::info("Refreshing profiles for playlist {$playlist->id}", [
            'playlist_name' => $playlist->name,
            'profile_count' => $profiles->count(),
        ]);

        foreach ($profiles as $profile) {
            $this->refreshProfile($profile);

            // Add a delay between API calls to avoid overwhelming the provider
            // Random delay between 3-5 seconds to prevent burst patterns
            $delayMicroseconds = rand(3000000, 5000000); // 3-5 seconds
            usleep($delayMicroseconds);
        }
    }

    /**
     * Refresh a single profile.
     */
    protected function refreshProfile(PlaylistProfile $profile): void
    {
        try {
            $this->refreshed($profile, ProfileService::refreshProfile($profile));
        } catch (\Exception $e) {
            Log::error("Error refreshing profile {$profile->id}", [
                'exception' => $e->getMessage(),
            ]);
        }
    }

    /**
     * Check if profile is expiring soon and log a warning.
     */
    protected function checkExpirationWarning(PlaylistProfile $profile): void
    {
        $expiresAt = SubscriptionExpiryService::expiresAt($profile->provider_info);
        $daysUntilExpiry = $expiresAt ? now()->diffInDays($expiresAt, false) : null;
        $isExpired = $daysUntilExpiry !== null && $daysUntilExpiry <= 0;

        // The primary profile has no enable toggle in the UI, so the only way it is
        // disabled is the expiry auto-disable below. Undo that once the provider stops
        // reporting it as expired (renewed, or credentials changed), or it stays off.
        // A missing exp_date alone is not enough: the account must also be reported as
        // working, so a dead account that drops exp_date is not routed to again.
        if ($profile->is_primary && ! $profile->enabled && ! $isExpired && $this->providerReportsActiveAccount($profile)) {
            $profile->update(['enabled' => true]);
            Log::info("Re-enabled primary profile {$profile->id}: subscription no longer reported as expired");
        }

        if (! $expiresAt) {
            return;
        }

        if ($isExpired) {
            Log::warning("Profile {$profile->id} has EXPIRED", [
                'name' => $profile->name,
                'expired_at' => $expiresAt->toDateString(),
            ]);

            // Auto-disable expired profiles
            if ($profile->enabled) {
                $profile->update(['enabled' => false]);
                Log::info("Auto-disabled expired profile {$profile->id}");
            }
        } elseif ($daysUntilExpiry <= 7) {
            Log::warning("Profile {$profile->id} expires in {$daysUntilExpiry} days", [
                'name' => $profile->name,
                'expires_at' => $expiresAt->toDateString(),
            ]);
        }
    }

    /**
     * Whether the provider's user_info positively reports a working account:
     * authenticated (auth = 1) and not in an expired, banned or disabled status.
     */
    protected function providerReportsActiveAccount(PlaylistProfile $profile): bool
    {
        $userInfo = $profile->provider_info['user_info'] ?? [];
        $status = strtolower((string) ($userInfo['status'] ?? 'active'));

        return (int) ($userInfo['auth'] ?? 0) === 1
            && ! in_array($status, ['expired', 'banned', 'disabled'], true);
    }
}
