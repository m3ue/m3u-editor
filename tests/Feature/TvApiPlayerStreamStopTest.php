<?php

use App\Models\Category;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\Series;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Str;

uses(RefreshDatabase::class);

beforeEach(function () {
    Http::fake();
});

it('lets the owner stop a live channel belonging to their playlist', function () {
    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $channel = Channel::factory()->create([
        'playlist_id' => $playlist->id,
        'user_id' => $user->id,
    ]);

    $response = $this->postJson(
        "/api/tv/{$user->name}/{$playlist->uuid}/player-stream/stop",
        ['type' => 'live', 'stream_id' => $channel->id, 'client_id' => 'client-1']
    );

    // Matches the requested channel even when the proxy fell back to a failover channel
    $response->assertNoContent();
    Http::assertSentCount(1);
    Http::assertSent(function ($request) use ($channel) {
        parse_str((string) parse_url($request->url(), PHP_URL_QUERY), $query);

        return $request->method() === 'DELETE'
            && $query['field'] === 'requested_channel_id'
            && $query['value'] === (string) $channel->id
            && $query['force'] === 'false'
            && $query['client_id'] === 'client-1';
    });
});

it('prevents the owner from stopping a channel belonging to another playlist', function () {
    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();

    $otherUser = User::factory()->create();
    $otherPlaylist = Playlist::factory()->for($otherUser)->create();
    $foreignChannel = Channel::factory()->create([
        'playlist_id' => $otherPlaylist->id,
        'user_id' => $otherUser->id,
    ]);

    $response = $this->postJson(
        "/api/tv/{$user->name}/{$playlist->uuid}/player-stream/stop",
        ['type' => 'live', 'stream_id' => $foreignChannel->id, 'client_id' => 'client-1']
    );

    // Same 204 whether denied or actually stopped, but the proxy is never called.
    $response->assertNoContent();
    Http::assertNothingSent();
});

it('uses the episode id and checks playlist ownership for series type', function () {
    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $episode = Episode::factory()->create([
        'playlist_id' => $playlist->id,
        'user_id' => $user->id,
        'series_id' => Series::factory()->for($user)->for($playlist),
    ]);

    $response = $this->postJson(
        "/api/tv/{$user->name}/{$playlist->uuid}/player-stream/stop",
        ['type' => 'series', 'episode_id' => $episode->id, 'client_id' => 'client-1']
    );

    $response->assertNoContent();
    Http::assertSentCount(1);
    Http::assertSent(function ($request) use ($episode) {
        parse_str((string) parse_url($request->url(), PHP_URL_QUERY), $query);

        return $query['field'] === 'requested_episode_id'
            && $query['value'] === (string) $episode->id;
    });
});

it('stops only the episodes an alias or a custom playlist serves', function (string $kind) {
    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    [$served, $hidden] = collect(['Kids', 'Horror'])->map(function (string $name) use ($user, $playlist): Episode {
        $category = Category::factory()->for($user)->for($playlist)->create(['name' => $name, 'name_internal' => $name]);
        $series = Series::factory()->for($user)->for($playlist)->create(['category_id' => $category->id]);

        return Episode::factory()->create([
            'playlist_id' => $playlist->id,
            'user_id' => $user->id,
            'series_id' => $series->id,
        ]);
    })->all();

    if ($kind === 'alias') {
        $target = PlaylistAlias::create([
            'name' => 'Alias',
            'uuid' => (string) Str::uuid(),
            'user_id' => $user->id,
            'playlist_id' => $playlist->id,
            'group_filter' => ['selected_categories' => ['Kids']],
        ]);
    } else {
        $target = CustomPlaylist::factory()->for($user)->create();
        $target->series()->attach($served->series_id);
    }

    $stop = fn (Episode $episode) => $this->postJson(
        "/api/tv/{$user->name}/{$target->uuid}/player-stream/stop",
        ['type' => 'series', 'episode_id' => $episode->id, 'client_id' => 'client-1']
    )->assertNoContent();

    $stop($hidden);
    Http::assertNothingSent();

    $stop($served);
    Http::assertSentCount(1);
    Http::assertSent(fn ($request) => str_contains($request->url(), "field=requested_episode_id&value={$served->id}"));
})->with(['alias', 'custom playlist']);

it('rejects invalid credentials', function () {
    $user = User::factory()->create();
    Playlist::factory()->for($user)->create();

    $response = $this->postJson(
        "/api/tv/{$user->name}/not-a-real-password/player-stream/stop",
        ['type' => 'live', 'stream_id' => 1, 'client_id' => 'client-1']
    );

    $response->assertStatus(401);
    Http::assertNothingSent();
});

it('rejects an invalid client id via validation', function () {
    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $channel = Channel::factory()->create([
        'playlist_id' => $playlist->id,
        'user_id' => $user->id,
    ]);

    $response = $this->postJson(
        "/api/tv/{$user->name}/{$playlist->uuid}/player-stream/stop",
        ['type' => 'live', 'stream_id' => $channel->id, 'client_id' => 'has spaces/slash']
    );

    $response->assertStatus(422);
    Http::assertNothingSent();
});
