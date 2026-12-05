<?php

namespace App\Jobs\RustWorker;

use App\Jobs\RefreshSportsAedProfile;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust app when an EPG it built found part of a sports
 * AED profile's games or team lists not cached yet: queues the profile's background refresh,
 * as the editor's own sports resolver does (the refresh job is unique per profile).
 */
class SportsAedRefreshNeeded
{
    /**
     * @param  array{profile_id: int}  $data
     */
    public function handle(Job $job, array $data): void
    {
        RefreshSportsAedProfile::dispatch((int) $data['profile_id']);

        $job->delete();
    }
}
