<?php

/**
 * GHSA-hfj4-3rvv-295f: Networks must not be discoverable through public,
 * unauthenticated routes keyed by enumerable integer ids.
 */

use App\Filament\Resources\MediaServerIntegrations\Pages\EditMediaServerIntegration;
use App\Models\MediaServerIntegration;
use App\Models\Network;
use App\Models\User;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Route;
use Livewire\Livewire;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();

    $this->user = User::factory()->create(['permissions' => ['use_integrations']]);
    $this->integration = MediaServerIntegration::factory()->for($this->user)->create();
    $this->network = Network::factory()->for($this->user)->create([
        'name' => 'Private Network',
        'enabled' => true,
        'media_server_integration_id' => $this->integration->id,
    ]);
});

it('no longer registers the per-user and per-integration networks routes', function (string $routeName) {
    expect(Route::has($routeName))->toBeFalse();
})->with([
    'networks.playlist',
    'networks.epg',
    'media-integration.networks.playlist',
    'media-integration.networks.epg',
]);

it('does not expose networks through the removed per-user and per-integration urls', function (string $path) {
    $path = str_replace(
        ['{user}', '{integration}'],
        [$this->user->id, $this->integration->id],
        $path,
    );

    // The user urls now fall through to the Xtream direct-stream catch-all,
    // which rejects them without exposing anything.
    $this->get($path)
        ->assertClientError()
        ->assertDontSee('Private Network')
        ->assertDontSee($this->network->uuid);
})->with([
    'user playlist' => '/networks/{user}/playlist.m3u',
    'user epg' => '/networks/{user}/epg.xml',
    'integration playlist' => '/media-integration/{integration}/networks/playlist.m3u',
    'integration epg' => '/media-integration/{integration}/networks/epg.xml',
]);

it('does not resolve single network routes by integer id', function (string $path) {
    $this->get(str_replace('{network}', (string) $this->network->id, $path))->assertNotFound();
})->with([
    'playlist' => '/network/{network}/playlist.m3u',
    'epg' => '/network/{network}/epg.xml',
    'now playing' => '/network/{network}/now-playing',
    'hls playlist' => '/network/{network}/live.m3u8',
    'stream' => '/network/{network}/stream.ts',
]);

it('still resolves single network routes by uuid', function () {
    $response = $this->get("/network/{$this->network->uuid}/playlist.m3u")->assertOk();

    expect($response->streamedContent())->toContain('Private Network');
});

it('renders the media server integration edit form without the removed networks url fields', function () {
    $this->actingAs($this->user);

    Livewire::test(EditMediaServerIntegration::class, ['record' => $this->integration->id])
        ->assertOk()
        ->assertSchemaComponentDoesNotExist('networks_playlist_url')
        ->assertSchemaComponentDoesNotExist('networks_epg_url');
});
