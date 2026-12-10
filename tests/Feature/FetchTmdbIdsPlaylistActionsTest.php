<?php

use App\Filament\Resources\Playlists\Pages\EditPlaylist;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Bus;
use Livewire\Livewire;

beforeEach(function () {
    Bus::fake();

    $this->user = User::factory()->create();
    $this->actingAs($this->user);
    $this->playlist = Playlist::factory()->for($this->user)->create();

    $settings = Mockery::mock(GeneralSettings::class)->makePartial();
    $settings->tmdb_api_key = 'fake-api-key';
    app()->instance(GeneralSettings::class, $settings);
});

it('looks a playlist\'s TMDB ids up from the EditPlaylist header actions', function () {
    $this->playlist->update(['xtream' => true]);

    Livewire::test(EditPlaylist::class, ['record' => $this->playlist->id])
        ->callAction('fetch_tmdb_vod', ['overwrite_existing' => true])
        ->assertHasNoActionErrors()
        ->assertNotified('TMDB metadata fetch started')
        ->callAction('fetch_tmdb_series', ['overwrite_existing' => false])
        ->assertHasNoActionErrors();

    expect(app(RustWorker::class)->followUps())->toBe([
        ['step' => 'tmdb_lookup', 'vod_playlist_id' => $this->playlist->id, 'series_playlist_id' => null, 'overwrite_existing' => true, 'user_id' => $this->user->id],
        ['step' => 'tmdb_lookup', 'vod_playlist_id' => null, 'series_playlist_id' => $this->playlist->id, 'overwrite_existing' => false, 'user_id' => $this->user->id],
    ]);
});

it('hides the playlist TMDB actions for non-Xtream playlists', function () {
    $this->playlist->update(['xtream' => false]);

    Livewire::test(EditPlaylist::class, ['record' => $this->playlist->id])
        ->assertActionHidden('fetch_tmdb_vod')
        ->assertActionHidden('fetch_tmdb_series');
});

it('passes the overwrite toggle through the playlist provider metadata actions', function (bool $overwrite) {
    $this->playlist->update(['xtream' => true]);

    Livewire::test(EditPlaylist::class, ['record' => $this->playlist->id])
        ->callAction('process_vod', ['overwrite_existing' => $overwrite])
        ->assertHasNoActionErrors();

    Livewire::test(EditPlaylist::class, ['record' => $this->playlist->id])
        ->callAction('process_series', ['overwrite_existing' => $overwrite])
        ->assertHasNoActionErrors();

    expect(app(RustWorker::class)->pushedData('vod.process'))->toBe([['channel_ids' => null, 'playlist_id' => $this->playlist->id, 'force' => $overwrite]])
        ->and(app(RustWorker::class)->pushedData('series.process'))->toBe([['playlist_id' => $this->playlist->id, 'user_id' => $this->user->id, 'overwrite_existing' => $overwrite, 'import' => true]]);
})->with([true, false]);
