<?php

/**
 * The custom playlist panel actions (App\Panel\CustomPlaylists\...), run in-process as the
 * SQLite tests do: the Rust app serves the same contract
 * (rust-worker/src/http/handlers/panel/custom_playlists.rs), held to it by the http parity suite.
 */

use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\CustomPlaylists\DetachFromCustomPlaylist;
use App\Panel\CustomPlaylists\DetachSelectedFromCustomPlaylist;
use App\Panel\CustomPlaylists\DuplicateCustomPlaylist;
use App\Panel\CustomPlaylists\RecountCustomPlaylist;
use App\Panel\CustomPlaylists\SortCustomPlaylist;
use App\Services\RustWorker;
use Illuminate\Auth\Access\AuthorizationException;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Illuminate\Validation\ValidationException;
use Spatie\Tags\Tag;
use Symfony\Component\HttpKernel\Exception\HttpException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->custom = CustomPlaylist::factory()->for($this->user)->createQuietly();
    $playlist = Playlist::factory()->for($this->user)->createQuietly();
    $this->channels = collect(['Charlie', 'alpha', 'Bravo'])->map(fn (string $title, int $index) => Channel::factory()
        ->for($this->user)->for($playlist)
        ->createQuietly(['title' => $title, 'title_custom' => null, 'channel' => 10 + $index, 'sort' => $index]));
    $this->ids = $this->channels->pluck('id')->all();
    $this->custom->channels()->attach($this->ids);
    $this->pivot = fn (string $column): array => DB::table('channel_custom_playlist')->where('custom_playlist_id', $this->custom->id)
        ->orderBy('channel_id')->pluck($column, 'channel_id')->all();
});

it('renumbers and sorts the selected channels inside the custom playlist only', function () {
    expect(RecountCustomPlaylist::run(['playlist' => $this->custom->id, 'ids' => $this->ids, 'start' => 100], $this->user))->toBe(['recounted' => 3])
        ->and(array_values(($this->pivot)('channel_number')))->toBe([100, 101, 102])
        ->and(Channel::query()->whereKey($this->ids)->orderBy('id')->pluck('channel')->all())->toBe([10, 11, 12])
        ->and(SortCustomPlaylist::run(['playlist' => $this->custom->id, 'ids' => $this->ids, 'column' => 'title', 'sort' => 'ASC'], $this->user))->toBe(['sorted' => 3])
        ->and(array_values(($this->pivot)('sort')))->toEqual([3, 1, 2])
        ->and(fn () => SortCustomPlaylist::run(['playlist' => $this->custom->id, 'ids' => $this->ids, 'column' => 'url', 'sort' => 'ASC'], $this->user))
        ->toThrow(ValidationException::class)
        ->and(fn () => RecountCustomPlaylist::run(['playlist' => CustomPlaylist::factory()->createQuietly()->id, 'ids' => $this->ids, 'start' => 1], $this->user))
        ->toThrow(AuthorizationException::class);
});

it('detaches an item and its playlist group tags now, or queues a bulk detach', function () {
    $tag = Tag::findOrCreate('Sports', $this->custom->uuid);
    $this->custom->attachTag($tag);
    $this->channels[0]->attachTag($tag);

    expect(DetachFromCustomPlaylist::run(['type' => 'channel', 'playlist' => $this->custom->id, 'ids' => [$this->ids[0]]], $this->user))->toBe(['detached' => 1])
        ->and(array_keys(($this->pivot)('channel_id')))->toBe([$this->ids[1], $this->ids[2]])
        ->and($this->channels[0]->fresh()->tags)->toHaveCount(0)
        ->and(fn () => DetachFromCustomPlaylist::run(['type' => 'channel', 'playlist' => $this->custom->id, 'ids' => [Channel::factory()->createQuietly()->id]], $this->user))
        ->toThrow(HttpException::class, 'This action is unauthorized.');

    DetachSelectedFromCustomPlaylist::run(['type' => 'vod', 'playlist' => $this->custom->id, 'ids' => [$this->ids[1]]], $this->user);

    expect(app(RustWorker::class)->customPlaylistEdits())->toBe([['operation' => 'detach-items', 'request' => [
        'user_id' => $this->user->id, 'custom_playlist_id' => $this->custom->id, 'ids' => [$this->ids[1]], 'data' => [], 'type' => 'vod',
    ]]]);
});

it('queues a copy of the user\'s custom playlist under a new name', function () {
    DuplicateCustomPlaylist::run(['playlist' => $this->custom->id, 'name' => 'Copy'], $this->user);

    expect(app(RustWorker::class)->pushed)->toBe([[
        'job' => 'custom-playlist.duplicate',
        'data' => ['options' => ['custom_playlist_id' => $this->custom->id, 'name' => 'Copy']],
        'queue_suffix' => '',
        'delay_seconds' => 0,
    ]]);

    expect(fn () => DuplicateCustomPlaylist::run(['playlist' => $this->custom->id], $this->user))->toThrow(ValidationException::class);
});
