<?php

namespace App\Jobs;

use App\Models\Playlist;
use App\Models\PlaylistProfile;
use App\Services\ProfileService;
use App\Services\RustWorker;
use App\Services\XtreamService;
use Illuminate\Bus\Queueable;
use Illuminate\Foundation\Bus\Dispatchable;
use Illuminate\Queue\InteractsWithQueue;
use Illuminate\Queue\SerializesModels;
use Illuminate\Support\Facades\Log;

class RefreshPlaylistProfiles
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
        // it stores the results and checks each profile's expiry
        $rustWorker = app(RustWorker::class);
        [$profiles, $pause] = $this->profilesToRefresh();
        if ($profiles !== []) {
            $rustWorker->refreshPlaylistProfiles(array_map(fn (PlaylistProfile $profile): array => self::rustProfileCall($profile), $profiles), $pause);
        }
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
}
