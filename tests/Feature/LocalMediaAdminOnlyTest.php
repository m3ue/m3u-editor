<?php

use App\Filament\Resources\MediaServerIntegrations\Pages\CreateMediaServerIntegration;
use App\Http\Controllers\MediaServerProxyController;
use App\Models\MediaServerIntegration;
use App\Models\User;
use App\Services\LocalMediaService;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\File;
use Livewire\Livewire;

uses(RefreshDatabase::class);

/*
 * Local Media reads any folder and any file extension on the server, so only
 * admin-owned integrations may use it, like local EPG and playlist paths.
 */
beforeEach(function () {
    Bus::fake();
    $this->dir = sys_get_temp_dir().'/local-media-admin-only-'.uniqid();
    File::ensureDirectoryExists($this->dir);
    file_put_contents($this->dir.'/config.php', "<?php return ['key' => 'secret'];");

    $this->integrationFor = fn (User $user, string $type = 'local'): MediaServerIntegration => MediaServerIntegration::create([
        'name' => 'Movies',
        'type' => $type,
        'user_id' => $user->id,
        'local_media_paths' => [['path' => $this->dir, 'type' => 'movies', 'name' => 'x']],
        'video_extensions' => ['php'],
    ]);
});

afterEach(function () {
    File::deleteDirectory($this->dir);
});

it('finds and streams nothing for an owner who is not an admin', function () {
    $integration = ($this->integrationFor)(User::factory()->create(['permissions' => ['use_integrations']]));
    $service = LocalMediaService::make($integration);

    expect($service->testConnection()['success'])->toBeFalse()
        ->and($service->fetchLibraries())->toBeEmpty()
        ->and($service->fetchMovies())->toBeEmpty()
        ->and($service->fetchSeries())->toBeEmpty();

    $this->get(MediaServerProxyController::generateLocalMediaStreamUrl($integration->id, base64_encode($this->dir.'/config.php')))
        ->assertForbidden();
});

it('still works for an admin', function () {
    $integration = ($this->integrationFor)(User::factory()->admin()->create());
    $service = LocalMediaService::make($integration);

    expect($service->testConnection()['success'])->toBeTrue()
        ->and($service->fetchMovies())->toHaveCount(1);

    $this->get(MediaServerProxyController::generateLocalMediaStreamUrl($integration->id, base64_encode($this->dir.'/config.php')))
        ->assertOk();
});

it('stops when the owner is no longer an admin', function () {
    $user = User::factory()->admin()->create();
    $integration = ($this->integrationFor)($user);
    $user->forceFill(['is_admin' => false])->save();

    expect($integration->fresh()->getLocalMediaPathsForType())->toBeEmpty();
});

it('keeps the paths of a WebDAV integration for everyone', function () {
    $integration = ($this->integrationFor)(User::factory()->create(), 'webdav');

    expect($integration->getLocalMediaPathsForType('movies'))->toHaveCount(1);
});

it('offers and accepts the type only for admins', function (bool $admin) {
    $user = User::factory()->create(['is_admin' => $admin, 'permissions' => ['use_integrations']]);
    $this->actingAs($user);

    $page = Livewire::test(CreateMediaServerIntegration::class)
        ->fillForm(['name' => 'Movies', 'type' => 'local', 'enabled' => true, 'import_movies' => true, 'import_series' => false])
        ->set('data.local_media_paths', ['a' => ['name' => 'x', 'path' => $this->dir, 'type' => 'movies']])
        ->set('data.video_extensions', ['php'])
        ->call('create');

    $admin ? $page->assertHasNoFormErrors() : $page->assertHasFormErrors(['type']);
    expect(MediaServerIntegration::where('user_id', $user->id)->count())->toBe($admin ? 1 : 0);
})->with(['admin' => true, 'not an admin' => false]);
