<?php

/**
 * GHSA-22w2-rjf8-2px6 / GHSA-rjwv-mwrx-jwv6: any user could save an EPG whose
 * url was a server path such as .env, and the unauthenticated epg.file route
 * streamed it back verbatim. Local paths are now an admin-only source.
 */

use App\Enums\EpgSourceType;
use App\Filament\Resources\Epgs\Pages\ListEpgs;
use App\Filament\Resources\Playlists\Pages\EditPlaylist;
use App\Models\Epg;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Livewire\Livewire;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();

    $this->localFile = tempnam(sys_get_temp_dir(), 'epg-local-');
    file_put_contents($this->localFile, '<?xml version="1.0"?><tv></tv>');
});

afterEach(function () {
    if (is_file($this->localFile)) {
        unlink($this->localFile);
    }
});

it('does not serve a local file from a non-admin EPG', function () {
    $epg = Epg::factory()->for(User::factory()->create(['is_admin' => false]))->createQuietly([
        'url' => $this->localFile,
        'uploads' => null,
    ]);

    expect($epg->readableLocalPath())->toBeNull();

    $this->get(route('epg.file', ['uuid' => $epg->uuid]))->assertNotFound();
});

it('still serves a local file from an admin EPG', function () {
    $epg = Epg::factory()->for(User::factory()->create(['is_admin' => true]))->createQuietly([
        'url' => $this->localFile,
        'uploads' => null,
    ]);

    $this->get(route('epg.file', ['uuid' => $epg->uuid]))
        ->assertOk()
        ->assertStreamedContent('<?xml version="1.0"?><tv></tv>');
});

it('rejects a local EPG path from a non-admin', function () {
    $this->actingAs(User::factory()->create(['is_admin' => false]));

    Livewire::test(ListEpgs::class)
        ->callAction('create', data: [
            'name' => 'Local guide',
            'source_type' => EpgSourceType::URL->value,
            'url' => $this->localFile,
        ])
        ->assertHasActionErrors(['url']);

    expect(Epg::query()->where('name', 'Local guide')->exists())->toBeFalse();
});

it('accepts a local EPG path from an admin', function () {
    $this->actingAs(User::factory()->create(['is_admin' => true]));

    Livewire::test(ListEpgs::class)
        ->callAction('create', data: [
            'name' => 'Local guide',
            'source_type' => EpgSourceType::URL->value,
            'url' => $this->localFile,
        ])
        ->assertHasNoActionErrors(['url']);
});

it('rejects a local playlist path from a non-admin', function () {
    $user = User::factory()->create(['is_admin' => false]);
    $this->actingAs($user);
    $playlist = Playlist::factory()->for($user)->createQuietly(['xtream' => false]);

    Livewire::test(EditPlaylist::class, ['record' => $playlist->id])
        ->fillForm(['url' => $this->localFile])
        ->call('save')
        ->assertHasFormErrors(['url']);

    expect($playlist->refresh()->url)->not->toBe($this->localFile);
});
