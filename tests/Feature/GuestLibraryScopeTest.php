<?php

use App\Filament\GuestPanel\Resources\Series\SeriesResource;
use App\Filament\GuestPanel\Resources\Vods\VodResource;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;

uses(RefreshDatabase::class);

/*
 * On a Livewire update the guest panel reads the playlist from the Referer, which the
 * browser may drop or change.
 */
beforeEach(function () {
    Bus::fake();
    foreach (['mine', 'other'] as $name) {
        $user = User::factory()->create();
        $this->{$name} = Playlist::factory()->for($user)->create();
        Channel::factory()->for($this->{$name})->for($user)->create(['is_vod' => true, 'enabled' => true]);
        Series::factory()->for($this->{$name})->for($user)->create(['enabled' => true]);
    }

    $prefix = base64_encode($this->mine->uuid).'_';
    session()->put(["{$prefix}guest_auth_username" => 'guest', "{$prefix}guest_auth_password" => 'secret']);
});

it('lists only the playlist the guest is signed in to', function (string $resource) {
    request()->headers->set('referer', url("/playlist/v/{$this->mine->uuid}/vods"));
    request()->attributes->set('playlist_uuid', $this->mine->uuid);

    expect($resource::getEloquentQuery()->pluck('playlist_id')->all())->toBe([$this->mine->id]);
})->with([VodResource::class, SeriesResource::class]);

it('lists nothing for a playlist the guest is not signed in to', function (string $resource) {
    request()->attributes->set('playlist_uuid', $this->other->uuid);

    expect($resource::getEloquentQuery()->count())->toBe(0);
})->with([VodResource::class, SeriesResource::class]);

it('lists nothing when no playlist can be told', function (string $resource) {
    request()->headers->remove('referer');

    expect($resource::getEloquentQuery()->count())->toBe(0);
})->with([VodResource::class, SeriesResource::class]);
