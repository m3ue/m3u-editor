<?php

/**
 * The one-time cleanup for #2000 (2026_12_29_180000_clear_show_tmdb_ids_from_dvr_episodes): a
 * recorded episode loses its show's TMDB ID, and nothing else changes.
 */

use App\Models\DvrRecording;
use App\Models\DvrSetting;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Models\User;

it('replaces a show id with the episode\'s own', function (?array $recording, array $episode, mixed $expected) {
    $user = User::factory()->create();
    $playlist = Playlist::withoutEvents(fn (): Playlist => Playlist::factory()->for($user)->create());
    $series = Series::factory()->create(['playlist_id' => $playlist->id, 'user_id' => $user->id, 'tmdb_id' => 1396]);
    $recordingId = $recording === null ? null : DvrRecording::factory()
        ->for($user)
        ->for(DvrSetting::factory()->for($user)->for($playlist))
        ->create(['metadata' => $recording])->id;
    $episode = Episode::factory()->for($playlist)->for($user)->create([
        'series_id' => $series->id,
        'season_id' => Season::factory()->create(['series_id' => $series->id, 'playlist_id' => $playlist->id])->id,
        'dvr_recording_id' => $recordingId,
        'import_batch_no' => 'dvr',
        'tmdb_id' => null,
        ...$episode,
    ]);

    (require database_path('migrations/2026_12_29_180000_clear_show_tmdb_ids_from_dvr_episodes.php'))->up();

    expect($episode->fresh()->info)->toBe(['plot' => 'Kept', 'tmdb_id' => $expected]);
})->with([
    'none known' => [['tmdb' => ['id' => 1396]], ['info' => ['plot' => 'Kept', 'tmdb_id' => 1396]], null],
    'its recording\'s' => [
        ['tmdb' => ['id' => 1396], 'tmdb_episode' => ['id' => 62085]],
        ['info' => ['plot' => 'Kept', 'tmdb_id' => 1396]],
        62085,
    ],
    'its TMDB match' => [['tmdb' => ['id' => 1396]], ['tmdb_id' => 555, 'info' => ['plot' => 'Kept', 'tmdb_id' => 1396]], 555],
    'recording gone' => [null, ['info' => ['plot' => 'Kept', 'tmdb_id' => 1396]], null],
    'already its own' => [['tmdb' => ['id' => 1396]], ['info' => ['plot' => 'Kept', 'tmdb_id' => 62085]], 62085],
    'not a recording' => [null, ['import_batch_no' => 'batch', 'info' => ['plot' => 'Kept', 'tmdb_id' => 1396]], 1396],
]);
