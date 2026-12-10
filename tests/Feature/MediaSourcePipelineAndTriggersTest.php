<?php

use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Http;

uses(RefreshDatabase::class);

beforeEach(function () {
    // NOTE: no Event::fake() here: a full event fake swallows Eloquent model
    // events, and the toggle test asserts on the Playlist::updated listener.
    config()->set('cache.default', 'array');
    Cache::flush();
    Bus::fake();
    Http::preventStrayRequests();

    $this->user = User::factory()->create();
});

it('rebuilds the matches when the playlist toggle changes', function () {
    $playlist = Playlist::factory()->for($this->user)->create(['prefer_media_server_sources' => false]);

    $playlist->update(['prefer_media_server_sources' => true]);
    $playlist->update(['name' => 'unrelated change']);

    expect(app(RustWorker::class)->followUps())->toBe([['step' => 'match_sources', 'playlist_id' => $playlist->id]]);
});
