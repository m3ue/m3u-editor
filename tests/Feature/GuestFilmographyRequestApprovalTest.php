<?php

use App\Filament\GuestPanel\Pages\GuestActorFilmography;
use App\Livewire\ArrSearch;
use App\Models\ArrIntegration;
use App\Models\MediaRequest;
use App\Models\Playlist;
use App\Models\PlaylistAuth;
use App\Models\PlaylistRequestSetting;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Request;
use Livewire\Livewire;

uses(RefreshDatabase::class);

/*
 * The filmography page of the guest panel embeds the same request tool as the
 * Request Content page, so it has to follow the same rules.
 */
beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    Http::fake([
        '*/api/v3/movie/lookup*' => Http::response([['tmdbId' => 4242, 'title' => 'Film']], 200),
        '*/api/v3/movie' => Http::response(['id' => 1], 201),
        '*' => Http::response([], 200),
    ]);

    $owner = User::factory()->create();
    $this->playlist = Playlist::factory()->create(['user_id' => $owner->id]);
    PlaylistRequestSetting::create(['playlist_id' => $this->playlist->id, 'user_id' => $owner->id, 'enabled' => true]);
    $this->radarr = ArrIntegration::factory()->radarr()->create([
        'user_id' => $owner->id, 'enabled' => true, 'guest_enabled' => true, 'quality_profile_id' => 1, 'root_folder_path' => '/movies',
    ]);

    $this->open = function (array $auth): GuestActorFilmography {
        $guest = PlaylistAuth::create(['name' => 'guest', 'username' => 'guest', 'password' => 'secret', 'enabled' => true, 'user_id' => $this->playlist->user_id, ...$auth]);
        $guest->assignTo($this->playlist);

        $request = Request::create('/', 'GET', ['personId' => 1]);
        $request->attributes->set('playlist_uuid', $this->playlist->uuid);
        app()->instance('request', $request);
        $prefix = base64_encode($this->playlist->uuid).'_';
        session(["{$prefix}guest_auth_username" => 'guest', "{$prefix}guest_auth_password" => 'secret']);

        $page = new GuestActorFilmography;
        $page->mount();

        return $page;
    };
});

it('offers no request tool to a login that may not request content', function () {
    expect(($this->open)(['request_enabled' => false])->guestIntegrationIds)->toBe([]);
});

it('holds requests from the filmography page for approval', function () {
    $page = ($this->open)(['request_enabled' => true, 'auto_approve_requests' => false]);
    expect($page->guestIntegrationIds)->toBe([$this->radarr->id]);

    Livewire::test(ArrSearch::class, [
        'guestIntegrationIds' => $page->guestIntegrationIds,
        'guestMode' => true,
        'detailOnly' => true,
        'playlistAuthId' => $page->playlistAuthId ?? null,
    ])->call('requestFromDiscover', 4242, 'movie', 'Film')->call('request', 0);

    expect(MediaRequest::where('status', 'pending')->count())->toBe(1)
        ->and(collect(Http::recorded())->filter(fn ($pair) => $pair[0]->method() === 'POST'))->toBeEmpty();
});

it('still approves requests automatically where that is turned on', function () {
    $page = ($this->open)(['request_enabled' => true, 'auto_approve_requests' => true]);

    Livewire::test(ArrSearch::class, [
        'guestIntegrationIds' => $page->guestIntegrationIds,
        'guestMode' => true,
        'detailOnly' => true,
        'playlistAuthId' => $page->playlistAuthId ?? null,
    ])->assertSet('autoApproveRequests', true);
});

it('hands the login over to the request tool', function () {
    $view = file_get_contents(resource_path('views/filament/guest-panel/pages/actor-filmography.blade.php'));

    expect($view)->toContain(':playlist-auth-id="$playlistAuthId"');
});
