<?php

use App\Livewire\AioStreamsBrowse;
use App\Livewire\AioStreamsCatalogRow;
use App\Livewire\ArrDiscover;
use App\Livewire\ArrSearch;
use App\Models\ArrIntegration;
use App\Models\MediaServerIntegration;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Livewire\Features\SupportLockedProperties\CannotUpdateLockedPropertyException;
use Livewire\Livewire;

uses(RefreshDatabase::class);

/*
 * Public Livewire properties can be changed from the browser. The ones that decide
 * whose integration is used, and whether a request needs approval, must not be.
 */
beforeEach(function () {
    Bus::fake();
    Http::fake(['*' => Http::response([], 200)]);

    $this->user = User::factory()->create(['permissions' => ['use_integrations']]);
    $this->own = ArrIntegration::factory()->radarr()->create(['user_id' => $this->user->id, 'enabled' => true]);
    $this->foreign = ArrIntegration::factory()->radarr()->create([
        'user_id' => User::factory()->create()->id, 'enabled' => true, 'quality_profile_id' => 1, 'root_folder_path' => '/movies',
    ]);
});

it('locks the fields that decide what the request tool may do', function (string $component, string $field, mixed $value) {
    Livewire::withoutLazyLoading();

    $params = ['guestMode' => true, 'guestIntegrationIds' => [$this->own->id]];

    expect(fn () => Livewire::test($component, $params)->set($field, $value))
        ->toThrow(CannotUpdateLockedPropertyException::class);
})->with([
    'guest mode' => [ArrSearch::class, 'guestMode', false],
    'integrations' => [ArrSearch::class, 'guestIntegrationIds', [1, 2]],
    'approval' => [ArrSearch::class, 'autoApproveRequests', true],
    'login' => [ArrSearch::class, 'playlistAuthId', null],
    'search results' => [ArrSearch::class, 'results', [['title' => 'Another title']]],
    'detail' => [ArrSearch::class, 'detailResult', ['title' => 'Another title']],
    'detail candidates' => [ArrSearch::class, 'detailCandidates', [['title' => 'Another title']]],
    'detail integration' => [ArrSearch::class, 'detailIntegrationId', 2],
    'discover, guest mode' => [ArrDiscover::class, 'guestMode', false],
    'discover, integrations' => [ArrDiscover::class, 'guestIntegrationIds', [1, 2]],
]);

it('locks the add-on of the AIOStreams browser', function (string $field, mixed $value) {
    $addon = MediaServerIntegration::create(['name' => 'a', 'type' => 'aiostreams', 'user_id' => $this->user->id, 'manifest_url' => 'http://addon.test/manifest.json']);

    expect(fn () => Livewire::test(AioStreamsBrowse::class, ['integrationId' => $addon->id, 'guestMode' => true])->set($field, $value))
        ->toThrow(CannotUpdateLockedPropertyException::class);
})->with([['integrationId', 2], ['guestMode', false], ['playlistAuthId', 2]]);

it('locks the add-on of a catalog row', function () {
    expect(fn () => Livewire::test(AioStreamsCatalogRow::class, ['integrationId' => 1, 'catalogId' => 'c', 'catalogType' => 'movie', 'catalogName' => 'C'])->set('integrationId', 2))
        ->toThrow(CannotUpdateLockedPropertyException::class);
});

it('refuses another user\'s integration in a search result', function () {
    $this->actingAs($this->user);

    Livewire::test(ArrSearch::class, ['results' => [['title' => 'Film', 'tmdbId' => 1, 'integrationId' => $this->foreign->id]]])
        ->call('request', 0);

    Http::assertNothingSent();
});

it('refuses another user\'s integration in the detail panel', function () {
    $this->actingAs($this->user);

    Livewire::test(ArrSearch::class, [
        'detailResult' => ['title' => 'Film', 'tmdbId' => 1, 'libraryId' => 77],
        'detailIntegrationId' => $this->foreign->id,
    ])
        ->call('loadDetailReleases')
        ->call('downloadDetailRelease', 'guid', 1);

    Http::assertNothingSent();
});
