<?php

use App\Events\PlaylistCreated;
use App\Events\PlaylistDeleted;
use App\Events\PlaylistUpdated;
use App\Models\Episode;
use App\Models\EpisodeFailover;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Event;
use Illuminate\Support\Facades\Notification;

uses(RefreshDatabase::class);

beforeEach(function () {
    Event::fake([
        PlaylistCreated::class,
        PlaylistUpdated::class,
        PlaylistDeleted::class,
    ]);
    Notification::fake();
});

it('exposes ordered failover episodes on the episode model', function () {
    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->createQuietly();
    $series = Series::factory()->for($user)->createQuietly([
        'playlist_id' => $playlist->id,
        'tmdb_id' => 555,
    ]);

    $master = Episode::factory()->create([
        'user_id' => $user->id,
        'playlist_id' => $playlist->id,
        'series_id' => $series->id,
    ]);
    $late = Episode::factory()->create([
        'user_id' => $user->id,
        'playlist_id' => $playlist->id,
        'series_id' => $series->id,
    ]);
    $early = Episode::factory()->create([
        'user_id' => $user->id,
        'playlist_id' => $playlist->id,
        'series_id' => $series->id,
    ]);

    EpisodeFailover::create([
        'user_id' => $user->id,
        'episode_id' => $master->id,
        'episode_failover_id' => $late->id,
        'sort' => 2,
    ]);
    EpisodeFailover::create([
        'user_id' => $user->id,
        'episode_id' => $master->id,
        'episode_failover_id' => $early->id,
        'sort' => 1,
    ]);

    $this->assertSame([$early->id, $late->id], $master->failoverEpisodes()->pluck('episodes.id')->all());
});
