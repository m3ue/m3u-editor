<?php

use App\Filament\Resources\Epgs\Pages\EditEpg;
use App\Filament\Resources\Playlists\Pages\EditPlaylist;
use App\Models\Epg;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Http\UploadedFile;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Storage;
use Livewire\Livewire;

uses(RefreshDatabase::class);

/*
 * An upload field's state comes back from the browser, and the "local" disk also holds
 * other users' files and the backups.
 */
beforeEach(function () {
    Bus::fake();
    Storage::fake('local');
    Storage::disk('local')->put('epg/other/epg.xml', '<tv>OTHER</tv>');
    Storage::disk('local')->put('epg/mine/epg.xml', '<tv>MINE</tv>');

    $this->user = User::factory()->create();
    $this->actingAs($this->user);
    $this->epg = Epg::factory()->create([
        'user_id' => $this->user->id,
        'url' => null,
        'uploads' => 'epg/mine/epg.xml',
        'user_agent' => 'test',
    ]);
});

it('refuses an EPG upload that names another file on the disk', function () {
    Livewire::test(EditEpg::class, ['record' => $this->epg->getRouteKey()])
        ->set('data.uploads', ['x' => 'epg/other/epg.xml'])
        ->call('save');

    expect($this->epg->fresh()->uploads)->not->toBe('epg/other/epg.xml');
    Storage::disk('local')->assertExists('epg/other/epg.xml');
});

it('refuses a playlist upload that names another file on the disk', function () {
    $playlist = Playlist::factory()->for($this->user)->create(['uploads' => null]);

    Livewire::test(EditPlaylist::class, ['record' => $playlist->getRouteKey()])
        ->set('data.uploads', ['x' => 'epg/other/epg.xml'])
        ->call('save');

    expect($playlist->fresh()->uploads)->not->toBe('epg/other/epg.xml');
});

it('keeps the EPG\'s own file when it is saved', function () {
    Livewire::test(EditEpg::class, ['record' => $this->epg->getRouteKey()])
        ->call('save')
        ->assertHasNoFormErrors();

    expect($this->epg->fresh()->uploads)->toBe('epg/mine/epg.xml');
});

it('still takes a new EPG file', function () {
    Livewire::test(EditEpg::class, ['record' => $this->epg->getRouteKey()])
        ->set('data.uploads', [])
        ->set('data.uploads', [UploadedFile::fake()->createWithContent('new.xml', '<tv></tv>')])
        ->call('save')
        ->assertHasNoFormErrors();

    expect($this->epg->fresh()->uploads)->toStartWith('epg/')->not->toBe('epg/mine/epg.xml');
});
