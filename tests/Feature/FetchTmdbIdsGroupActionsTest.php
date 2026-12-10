<?php

use App\Filament\Resources\Categories\Pages\EditCategory;
use App\Filament\Resources\Categories\Pages\ListCategories;
use App\Filament\Resources\VodGroups\Pages\EditVodGroup;
use App\Filament\Resources\VodGroups\Pages\ListVodGroups;
use App\Models\Category;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use App\Settings\GeneralSettings;
use Filament\Actions\Testing\TestAction;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Livewire\Livewire;

uses(RefreshDatabase::class);

beforeEach(function () {
    Bus::fake();

    $this->user = User::factory()->create();
    $this->actingAs($this->user);
    $this->playlist = Playlist::factory()->for($this->user)->create();

    mockTmdbApiKeyForActions();
});

function mockTmdbApiKeyForActions(?string $apiKey = 'fake-api-key'): void
{
    $mock = Mockery::mock(GeneralSettings::class);
    $mock->shouldReceive('getAttribute')->with('tmdb_api_key')->andReturn($apiKey);
    $mock->tmdb_api_key = $apiKey;
    app()->instance(GeneralSettings::class, $mock);
}

function vodGroup(User $user, Playlist $playlist, array $attributes = []): Group
{
    return Group::factory()->for($user)->for($playlist)->create(array_merge(['type' => 'vod'], $attributes));
}

function seriesCategory(User $user, Playlist $playlist, array $attributes = []): Category
{
    return Category::factory()->for($user)->for($playlist)->create($attributes);
}

it('looks TMDB ids up from the VOD group record action', function () {
    $group = vodGroup($this->user, $this->playlist, ['name' => 'Movies', 'name_internal' => 'Movies']);

    Livewire::test(ListVodGroups::class)
        ->loadTable()
        ->callAction(TestAction::make('fetch_tmdb_ids')->table($group), ['overwrite_existing' => true])
        ->assertHasNoActionErrors()
        ->assertNotified('TMDB metadata fetch started');

    expect(app(RustWorker::class)->followUps())->toBe([['step' => 'tmdb_lookup', 'vod_group_ids' => [$group->id], 'series_category_ids' => null, 'overwrite_existing' => true, 'user_id' => $this->user->id]]);
});

it('looks TMDB ids up from the VOD group bulk action with overwrite off', function () {
    $g1 = vodGroup($this->user, $this->playlist, ['name' => 'A']);
    $g2 = vodGroup($this->user, $this->playlist, ['name' => 'B']);

    Livewire::test(ListVodGroups::class)
        ->loadTable()
        ->callTableBulkAction('fetch_tmdb_ids', [$g1, $g2], ['overwrite_existing' => false])
        ->assertHasNoTableBulkActionErrors()
        ->assertNotified('TMDB metadata fetch started');

    expect(app(RustWorker::class)->followUps())->toHaveCount(1)
        ->and(collect(app(RustWorker::class)->followUps()[0]['vod_group_ids'])->sort()->values()->all())->toBe(collect([$g1->id, $g2->id])->sort()->values()->all())
        ->and(app(RustWorker::class)->followUps()[0])->toMatchArray(['series_category_ids' => null, 'overwrite_existing' => false]);
});

it('looks TMDB ids up from the EditVodGroup header action', function () {
    $group = vodGroup($this->user, $this->playlist, ['name' => 'Movies', 'name_internal' => 'Movies']);

    Livewire::test(EditVodGroup::class, ['record' => $group->id])
        ->callAction('fetch_tmdb_ids', ['overwrite_existing' => false])
        ->assertHasNoActionErrors()
        ->assertNotified('TMDB metadata fetch started');

    expect(app(RustWorker::class)->followUps())->toBe([['step' => 'tmdb_lookup', 'vod_group_ids' => [$group->id], 'series_category_ids' => null, 'overwrite_existing' => false, 'user_id' => $this->user->id]]);
});

it('looks TMDB ids up from the series category record action', function () {
    $category = seriesCategory($this->user, $this->playlist, ['name' => 'Shows', 'name_internal' => 'Shows']);

    Livewire::test(ListCategories::class)
        ->loadTable()
        ->callAction(TestAction::make('fetch_tmdb_ids')->table($category), ['overwrite_existing' => true])
        ->assertHasNoActionErrors()
        ->assertNotified('TMDB metadata fetch started');

    expect(app(RustWorker::class)->followUps())->toBe([['step' => 'tmdb_lookup', 'vod_group_ids' => null, 'series_category_ids' => [$category->id], 'overwrite_existing' => true, 'user_id' => $this->user->id]]);
});

it('looks TMDB ids up from the series category bulk action', function () {
    $c1 = seriesCategory($this->user, $this->playlist, ['name' => 'A']);
    $c2 = seriesCategory($this->user, $this->playlist, ['name' => 'B']);

    Livewire::test(ListCategories::class)
        ->loadTable()
        ->callTableBulkAction('fetch_tmdb_ids', [$c1, $c2], ['overwrite_existing' => false])
        ->assertHasNoTableBulkActionErrors()
        ->assertNotified('TMDB metadata fetch started');

    expect(app(RustWorker::class)->followUps())->toHaveCount(1)
        ->and(collect(app(RustWorker::class)->followUps()[0]['series_category_ids'])->sort()->values()->all())->toBe(collect([$c1->id, $c2->id])->sort()->values()->all())
        ->and(app(RustWorker::class)->followUps()[0])->toMatchArray(['vod_group_ids' => null, 'overwrite_existing' => false]);
});

it('looks TMDB ids up from the EditCategory header action', function () {
    $category = seriesCategory($this->user, $this->playlist, ['name' => 'Shows', 'name_internal' => 'Shows']);

    Livewire::test(EditCategory::class, ['record' => $category->id])
        ->callAction('fetch_tmdb_ids', ['overwrite_existing' => false])
        ->assertHasNoActionErrors()
        ->assertNotified('TMDB metadata fetch started');

    expect(app(RustWorker::class)->followUps())->toBe([['step' => 'tmdb_lookup', 'vod_group_ids' => null, 'series_category_ids' => [$category->id], 'overwrite_existing' => false, 'user_id' => $this->user->id]]);
});

it('does not look TMDB ids up when the TMDB API key is missing', function () {
    mockTmdbApiKeyForActions(null);

    $group = vodGroup($this->user, $this->playlist, ['name' => 'Movies', 'name_internal' => 'Movies']);

    Livewire::test(ListVodGroups::class)
        ->loadTable()
        ->callAction(TestAction::make('fetch_tmdb_ids')->table($group), ['overwrite_existing' => false])
        ->assertNotified('TMDB API Key Required');

    expect(app(RustWorker::class)->followUps())->toBe([]);
});

it('does not show the "lookup started" notification when the TMDB API key is missing', function () {
    mockTmdbApiKeyForActions(null);

    $group = vodGroup($this->user, $this->playlist, ['name' => 'Movies', 'name_internal' => 'Movies']);

    // The guard must halt the action, otherwise Filament still fires the
    // configured success notification for a lookup that never started.
    // Filament's assertion helpers pull (and clear) session notifications on
    // read, so this negative assertion stands alone rather than chained after
    // assertNotified(), which would consume the bag first and no-op this check.
    Livewire::test(ListVodGroups::class)
        ->loadTable()
        ->callAction(TestAction::make('fetch_tmdb_ids')->table($group), ['overwrite_existing' => false])
        ->assertNotNotified('TMDB metadata fetch started');

    expect(app(RustWorker::class)->followUps())->toBe([]);
});
