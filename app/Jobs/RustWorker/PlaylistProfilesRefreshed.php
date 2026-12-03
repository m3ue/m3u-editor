<?php

namespace App\Jobs\RustWorker;

use App\Jobs\RefreshPlaylistProfiles;
use App\Models\Playlist;
use App\Models\PlaylistProfile;
use App\Services\ProfileService;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;
use Throwable;

/**
 * Pushed onto the `default` queue by the Rust worker once it called each profile's account
 * for RefreshPlaylistProfiles (`xtream.refresh-profiles`): stores each profile's provider info
 * and checks its expiry, as the PHP job does after each call, and records what the calls
 * started (a promoted fallback URL, a rate-limit cooldown).
 */
class PlaylistProfilesRefreshed
{
    /**
     * @param  array{result: array{profiles: list<array{profile_id: int, outcome: array{info: mixed, error: ?string, cooldown_started: bool, promoted_url: ?string}}>}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $refresh = new RefreshPlaylistProfiles;

        foreach ($data['result']['profiles'] as $entry) {
            $profile = PlaylistProfile::find($entry['profile_id']);
            if ($profile === null) {
                continue;
            }
            $outcome = $entry['outcome'];

            try {
                $playlist = $profile->playlist;
                if ($playlist instanceof Playlist && filled($outcome['promoted_url'] ?? null)) {
                    $playlist->promoteXtreamUrl((string) $outcome['promoted_url']);
                }
                if ($outcome['cooldown_started']) {
                    RefreshPlaylistProfiles::profileXtream($profile)?->startRateLimitCooldown();
                }

                if ($outcome['error'] !== null) {
                    // A profile the editor couldn't connect to was logged at hand-off
                    if ($outcome['error'] !== 'failed to create XtreamService') {
                        Log::error("Error refreshing profile {$profile->id}", ['exception' => $outcome['error']]);
                    }
                    $refresh->refreshed($profile, false);

                    continue;
                }

                $info = $outcome['info'];
                $refresh->refreshed($profile, ProfileService::storeProviderInfo($profile, is_array($info) ? $info : []));
            } catch (Throwable $e) {
                Log::error("Error refreshing profile {$profile->id}", ['exception' => $e->getMessage()]);
            }
        }

        $job->delete();
    }
}
