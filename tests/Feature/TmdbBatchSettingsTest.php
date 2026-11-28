<?php

use App\Filament\Clusters\Settings\Pages\ManageIntegrationSettings;
use App\Models\User;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Livewire\Livewire;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->actingAs(User::factory()->admin()->create());
});

it('preserves the original default series batch size in stored settings and the form', function () {
    $payload = DB::table('settings')
        ->where('group', 'general')
        ->where('name', 'tmdb_series_batch_size')
        ->value('payload');

    expect($payload)->not->toBeNull()
        ->and(json_decode($payload, true, 512, JSON_THROW_ON_ERROR))->toBe(100);

    Livewire::test(ManageIntegrationSettings::class)
        ->assertFormSet(['tmdb_series_batch_size' => 100]);
});

it('saves the selected series batch size', function (int $size) {
    Livewire::test(ManageIntegrationSettings::class)
        ->fillForm(['tmdb_series_batch_size' => $size])
        ->call('save')
        ->assertHasNoFormErrors();

    expect(app(GeneralSettings::class)->refresh()->tmdb_series_batch_size)->toBe($size);
})->with([1, 25, 100]);

it('rejects invalid series batch sizes', function (mixed $size) {
    Livewire::test(ManageIntegrationSettings::class)
        ->fillForm(['tmdb_series_batch_size' => $size])
        ->call('save')
        ->assertHasFormErrors(['tmdb_series_batch_size']);

    expect(app(GeneralSettings::class)->refresh()->tmdb_series_batch_size)->toBe(100);
})->with([
    'zero' => [0],
    'above maximum' => [101],
    'fraction' => [1.5],
    'missing' => [null],
    'not a number' => ['invalid'],
]);
