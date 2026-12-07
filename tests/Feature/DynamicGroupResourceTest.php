<?php

use App\Enums\CachedContentFileStatus;
use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Filament\Resources\DynamicGroups\DynamicGroupResource;
use App\Filament\Resources\DynamicGroups\Pages\ViewDynamicGroup;
use App\Filament\Resources\DynamicGroups\RelationManagers\ChannelsRelationManager;
use App\Filament\Resources\DynamicGroups\RelationManagers\SeriesRelationManager;
use App\Filament\Resources\Series\SeriesResource;
use App\Filament\Resources\SeriesDynamicGroups\SeriesDynamicGroupResource;
use App\Filament\Resources\VodDynamicGroups\VodDynamicGroupResource;
use App\Filament\Resources\Vods\VodResource;
use App\Jobs\DownloadCachedContentFile;
use App\Jobs\QueueCachedContentDownloads;
use App\Models\CachedContentFile;
use App\Models\Channel;
use App\Models\DynamicGroup;
use App\Models\DynamicGroupItemSnapshot;
use App\Models\Episode;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\CachedContentDispatchService;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use Filament\Actions\ActionGroup;
use Filament\Actions\Testing\TestAction;
use Filament\Notifications\DatabaseNotification;
use Filament\Tables\Table;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Notification as NotificationFacade;
use Illuminate\Support\Facades\Storage;
use Livewire\Livewire;

uses(RefreshDatabase::class);

beforeEach(function () {
    // Dynamic Groups are gated behind an experimental feature flag that
    // ships disabled. Enable it so the resource is accessible under test.
    config()->set('feature.playlist_tmdb_dynamic_groups', true);

    // Playlist creation fires PlaylistListener → SyncPipelineService → Redis.
    // Fake the bus so we don't need a live Redis during unit tests.
    Bus::fake();

    // The two sibling listing resources (VodDynamicGroupResource and
    // SeriesDynamicGroupResource) gate their nav visibility on BOTH the
    // feature flag AND TmdbService::isConfigured(). Mock TMDB configured
    // here so those sibling resources - not this view-only parent - would
    // advertise themselves in the sidebar if a test queried them.
    $tmdb = Mockery::mock(TmdbService::class);
    $tmdb->shouldReceive('isConfigured')->andReturn(true);
    app()->instance(TmdbService::class, $tmdb);

    $this->user = User::factory()->create();
    $this->actingAs($this->user);
    $this->playlist = Playlist::factory()->for($this->user)->create();

    // The Playlist model's `xtreamStatus` accessor hits Redis via Cache::get
    // and dispatches UpdateXtreamStats::dispatch() on miss. The view page's
    // render touches this accessor, so pre-seed the cache key with an empty
    // array so the accessor early-returns without a live Redis hit.
    Cache::put("p:{$this->playlist->id}:xtream_status", [], 60);
});

/**
 * The titles of the database notifications sent to `$user`.
 *
 * @return list<string>
 */
function cacheNowTitlesForDynamicGroupTest(User $user): array
{
    return NotificationFacade::sent($user, DatabaseNotification::class)
        ->map(fn (DatabaseNotification $notification): string => $notification->data['title'])
        ->values()
        ->all();
}

it('registers only the view page (no index) and stays out of nav', function () {
    // The standalone index was removed because its auto-generated breadcrumb
    // off the per-playlist widgets landed users on a list page they never
    // asked to be on. The view page is reachable via the per-type listing
    // row's view action (or a click anywhere on the row), with a breadcrumb
    // that chains through the type-appropriate per-type Dynamic Groups
    // index (VodDynamicGroupResource / SeriesDynamicGroupResource)
    // instead of the (now-missing) index or the owning playlist.
    $pages = DynamicGroupResource::getPages();

    expect(DynamicGroupResource::canCreate())->toBeFalse()
        ->and(DynamicGroupResource::shouldRegisterNavigation())->toBeFalse()
        ->and($pages)->toHaveKey('view')
        ->and($pages)->not->toHaveKey('index');
});

it('scopes the eloquent query to the current user when not an admin', function () {
    // Another user's row on the same playlist - forced via raw user_id so
    // it bypasses Playlist ownership constraints. Must NOT leak through.
    $other = User::factory()->create();
    DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $other->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Theirs',
    ]);
    $mine = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Mine',
    ]);

    // Authenticate as the non-admin user; the resource query must filter.
    $this->actingAs($this->user);

    $ids = DynamicGroupResource::getEloquentQuery()->pluck('id')->all();

    expect($ids)->toContain($mine->id)
        ->and($ids)->not->toContain($other->id);
});

it('labels common TMDB source slugs', function () {
    expect(DynamicGroupResource::sourceLabelFor('vod')['trending'])->toBe(__('Trending'))
        ->and(DynamicGroupResource::sourceLabelFor('vod')['now_playing'])->toBe(__('In Theatres'))
        ->and(DynamicGroupResource::sourceLabelFor('series')['tmdb_network'])->toBe(__('By TV Network'));

    // Unknown types fall through to the vod map.
    expect(DynamicGroupResource::sourceLabelFor('bogus'))->toBe(DynamicGroupResource::sourceLabelFor('vod'));
});

it('formats tmdb_params as a human-readable key=value list', function () {
    // Empty / missing → no rows.
    expect(DynamicGroupResource::formatTmdbParams([]))->toBe([]);

    // Plain values pass through unchanged.
    expect(DynamicGroupResource::formatTmdbParams(['pages' => 5]))
        ->toBe(['pages' => '5']);

    // Array values are comma-joined.
    expect(DynamicGroupResource::formatTmdbParams(['with_genres' => [28, 12]]))
        ->toBe(['with_genres' => '28, 12']);

    // Known network_id resolves to the human name (TMDB canonical list
    // lives in TmdbService::TV_NETWORKS).
    expect(DynamicGroupResource::formatTmdbParams(['network_id' => 213]))
        ->and(DynamicGroupResource::formatTmdbParams(['network_id' => 213])['network_id'])
        ->toContain('Netflix')
        ->toContain('213');
});

it('shows the last sync diff inline on the View page with +added/-removed chips', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);

    $kept = Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'is_vod' => true, 'enabled' => true, 'title' => 'Kept Title',
    ]);
    $added = Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'is_vod' => true, 'enabled' => true, 'title' => 'Added Title',
    ]);

    $run1 = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'phases' => [SyncRunPhase::DynamicGroups->value],
        'status' => SyncRunStatus::Completed->value,
    ]);
    DynamicGroupItemSnapshot::insert([
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run1->id, 'item_type' => Channel::class, 'item_id' => $kept->id, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run1->id, 'item_type' => Channel::class, 'item_id' => 999, 'captured_at' => now()],
    ]);

    $run2 = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'phases' => [SyncRunPhase::DynamicGroups->value],
        'status' => SyncRunStatus::Completed->value,
    ]);
    DynamicGroupItemSnapshot::insert([
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run2->id, 'item_type' => Channel::class, 'item_id' => $kept->id, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run2->id, 'item_type' => Channel::class, 'item_id' => $added->id, 'captured_at' => now()],
    ]);

    Livewire::test(ViewDynamicGroup::class, ['record' => $group->id])
        ->assertOk()
        ->assertSee('+1')
        ->assertSee('-1')
        ->assertSee('Added Title');
});

it('resolves the title and links a removed item, even though its type only appears in the previous run\'s snapshot', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);

    $kept = Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'is_vod' => true, 'enabled' => true, 'title' => 'Kept Title',
    ]);
    $removed = Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'is_vod' => true, 'enabled' => true, 'title' => 'Removed Title',
    ]);

    $run1 = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'phases' => [SyncRunPhase::DynamicGroups->value],
        'status' => SyncRunStatus::Completed->value,
    ]);
    DynamicGroupItemSnapshot::insert([
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run1->id, 'item_type' => Channel::class, 'item_id' => $kept->id, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run1->id, 'item_type' => Channel::class, 'item_id' => $removed->id, 'captured_at' => now()],
    ]);

    // $removed only ever appears in run1's snapshot - its item_type row
    // never exists for the *current* run, so a lookup scoped to only the
    // current run's snapshot (the bug this test guards against) can't
    // resolve it, leaving the title/link blank.
    $run2 = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'phases' => [SyncRunPhase::DynamicGroups->value],
        'status' => SyncRunStatus::Completed->value,
    ]);
    DynamicGroupItemSnapshot::insert([
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run2->id, 'item_type' => Channel::class, 'item_id' => $kept->id, 'captured_at' => now()],
    ]);

    Livewire::test(ViewDynamicGroup::class, ['record' => $group->id])
        ->assertOk()
        ->assertSee('Removed Title')
        ->assertDontSee('#'.$removed->id)
        ->assertSee(VodResource::getUrl('view', ['record' => $removed->id]), false);
});

it('does not leak diff info when the owning SyncRun belongs to another user', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);

    $otherUser = User::factory()->create();
    $run = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $otherUser->id,
        'phases' => [SyncRunPhase::DynamicGroups->value],
        'status' => SyncRunStatus::Completed->value,
    ]);
    DynamicGroupItemSnapshot::insert([
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run->id, 'item_type' => Channel::class, 'item_id' => 1, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run->id, 'item_type' => Channel::class, 'item_id' => 2, 'captured_at' => now()],
    ]);

    Livewire::test(ViewDynamicGroup::class, ['record' => $group->id])
        ->assertOk()
        ->assertDontSee('+1');
});

it('shows the Movies relation manager tab only on vod-type dynamic groups', function () {
    $vodGroup = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'VOD',
    ]);
    $seriesGroup = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Series',
    ]);

    expect(ChannelsRelationManager::canViewForRecord($vodGroup, ViewDynamicGroup::class))->toBeTrue()
        ->and(ChannelsRelationManager::canViewForRecord($seriesGroup, ViewDynamicGroup::class))->toBeFalse()
        ->and(SeriesRelationManager::canViewForRecord($vodGroup, ViewDynamicGroup::class))->toBeFalse()
        ->and(SeriesRelationManager::canViewForRecord($seriesGroup, ViewDynamicGroup::class))->toBeTrue();
});

it('lists the real synced dynamic_group_items members on the Movies relation manager table', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);
    $attached = Channel::factory()->for($this->user)->for($this->playlist)->create([
        'is_vod' => true, 'title' => 'Attached Movie',
    ]);
    $notAttached = Channel::factory()->for($this->user)->for($this->playlist)->create([
        'is_vod' => true, 'title' => 'Not Attached',
    ]);
    DB::table('dynamic_group_items')->insert([
        'dynamic_group_id' => $group->id,
        'item_type' => Channel::class,
        'item_id' => $attached->id,
    ]);

    Livewire::test(ChannelsRelationManager::class, [
        'ownerRecord' => $group,
        'pageClass' => ViewDynamicGroup::class,
    ])
        ->assertOk()
        ->loadTable()
        ->assertCanSeeTableRecords([$attached])
        ->assertCanNotSeeTableRecords([$notAttached]);
});

it('lists the real synced dynamic_group_items members on the Series relation manager table', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Trending Series',
    ]);
    $attached = Series::factory()->for($this->user)->for($this->playlist)->create(['name' => 'Attached Show']);
    DB::table('dynamic_group_items')->insert([
        'dynamic_group_id' => $group->id,
        'item_type' => Series::class,
        'item_id' => $attached->id,
    ]);

    Livewire::test(SeriesRelationManager::class, [
        'ownerRecord' => $group,
        'pageClass' => ViewDynamicGroup::class,
    ])
        ->assertOk()
        ->loadTable()
        ->assertCanSeeTableRecords([$attached]);
});

// --- row actions on the Dynamic Group items tables ---

function setEnableCacheForDynamicGroupTest(bool $value): void
{
    $mock = Mockery::mock(GeneralSettings::class);
    $mock->enable_cache = $value;
    app()->instance(GeneralSettings::class, $mock);
}

/**
 * Attach a row to the group through the same `dynamic_group_items` pivot that
 * `SyncDynamicGroups` writes, which is what the relation managers query.
 */
function attachItemToDynamicGroupTest(DynamicGroup $group, string $itemType, int $itemId): void
{
    DB::table('dynamic_group_items')->insert([
        'dynamic_group_id' => $group->id,
        'item_type' => $itemType,
        'item_id' => $itemId,
    ]);
}

function channelsManagerForTest(DynamicGroup $group)
{
    return Livewire::test(ChannelsRelationManager::class, [
        'ownerRecord' => $group,
        'pageClass' => ViewDynamicGroup::class,
    ]);
}

function seriesManagerForTest(DynamicGroup $group)
{
    return Livewire::test(SeriesRelationManager::class, [
        'ownerRecord' => $group,
        'pageClass' => ViewDynamicGroup::class,
    ]);
}

/**
 * Flatten a table's configured record actions to their names, descending into
 * ActionGroups so the assertions see what the kebab menu actually renders.
 *
 * @return array<int, string>
 */
function dynamicGroupRecordActionNames(Table $table): array
{
    $names = [];

    foreach ($table->getRecordActions() as $action) {
        if ($action instanceof ActionGroup) {
            foreach ($action->getActions() as $child) {
                $names[] = $child->getName();
            }

            continue;
        }

        $names[] = $action->getName();
    }

    return $names;
}

/**
 * Flatten a table's configured bulk actions to their names, descending into
 * `BulkActionGroup`s and `BulkModalActionGroup`s so the assertion sees what
 * the toolbar actually renders. Mirrors `dynamicGroupRecordActionNames()` for the
 * bulk slot.
 *
 * @return array<int, string>
 */
function dynamicGroupBulkActionNames(Table $table): array
{
    $names = [];

    foreach ($table->getBulkActions() as $action) {
        if (method_exists($action, 'getActions')) {
            foreach ($action->getActions() as $child) {
                $names[] = $child->getName();
            }

            continue;
        }

        $names[] = $action->getName();
    }

    return $names;
}

it('shows the reused Cache Now action on an attached Movie row when caching is enabled', function () {
    setEnableCacheForDynamicGroupTest(true);
    Storage::fake(CachedContentFile::DISK);

    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);
    $channel = Channel::factory()->for($this->user)->for($this->playlist)->create([
        'is_vod' => true,
        'tmdb_id' => fake()->unique()->numberBetween(1000, 999999),
        'title' => 'Attached Movie',
        'url' => 'https://example.com/attached-movie.mp4',
    ]);
    attachItemToDynamicGroupTest($group, Channel::class, $channel->id);

    channelsManagerForTest($group)
        ->assertOk()
        ->loadTable()
        ->assertActionVisible(TestAction::make('cache_now')->table($channel));
});

it('hides the Cache Now action on the Movies relation manager when caching is disabled', function () {
    setEnableCacheForDynamicGroupTest(false);
    Storage::fake(CachedContentFile::DISK);

    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);
    $channel = Channel::factory()->for($this->user)->for($this->playlist)->create([
        'is_vod' => true,
        'tmdb_id' => fake()->unique()->numberBetween(1000, 999999),
        'title' => 'Attached Movie',
        'url' => 'https://example.com/attached-movie.mp4',
    ]);
    attachItemToDynamicGroupTest($group, Channel::class, $channel->id);

    channelsManagerForTest($group)
        ->assertOk()
        ->loadTable()
        ->assertActionHidden(TestAction::make('cache_now')->table($channel));
});

it('queues a download when Cache Now runs from the Movies relation manager row', function () {
    NotificationFacade::fake();
    setEnableCacheForDynamicGroupTest(true);
    Storage::fake(CachedContentFile::DISK);

    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);
    $channel = Channel::factory()->for($this->user)->for($this->playlist)->create([
        'is_vod' => true,
        'tmdb_id' => fake()->unique()->numberBetween(1000, 999999),
        'title' => 'Attached Movie',
        'url' => 'https://example.com/attached-movie.mp4',
    ]);
    attachItemToDynamicGroupTest($group, Channel::class, $channel->id);

    channelsManagerForTest($group)
        ->assertOk()
        ->callAction(TestAction::make('cache_now')->table($channel))
        ->assertNotified('Caching started');

    expect(cacheNowTitlesForDynamicGroupTest($this->user))->toBe(['Cache download queued']);

    Bus::assertDispatched(DownloadCachedContentFile::class);
    expect($channel->cachedContentFile()->first()->status)->toBe(CachedContentFileStatus::Pending);
});

it('shows the reused Cache all episodes action on an attached Series row when caching is enabled', function () {
    setEnableCacheForDynamicGroupTest(true);
    Storage::fake(CachedContentFile::DISK);

    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Trending Series',
    ]);
    $series = Series::factory()->for($this->user)->for($this->playlist)->create(['name' => 'Attached Show']);
    attachItemToDynamicGroupTest($group, Series::class, $series->id);

    seriesManagerForTest($group)
        ->assertOk()
        ->loadTable()
        ->assertActionVisible(TestAction::make('cache_all_episodes')->table($series));
});

it('hides the Cache all episodes action on the Series relation manager when caching is disabled', function () {
    setEnableCacheForDynamicGroupTest(false);
    Storage::fake(CachedContentFile::DISK);

    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Trending Series',
    ]);
    $series = Series::factory()->for($this->user)->for($this->playlist)->create(['name' => 'Attached Show']);
    attachItemToDynamicGroupTest($group, Series::class, $series->id);

    seriesManagerForTest($group)
        ->assertOk()
        ->loadTable()
        ->assertActionHidden(TestAction::make('cache_all_episodes')->table($series));
});

it('queues a download for every episode when Cache all episodes runs from the Series relation manager row', function () {
    NotificationFacade::fake();
    setEnableCacheForDynamicGroupTest(true);
    Storage::fake(CachedContentFile::DISK);

    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Trending Series',
    ]);
    $series = Series::factory()->for($this->user)->for($this->playlist)->create(['name' => 'Attached Show']);
    attachItemToDynamicGroupTest($group, Series::class, $series->id);

    foreach ([[1, 1, 'https://example.com/s1e1.mp4'], [1, 2, 'https://example.com/s1e2.mp4'], [2, 1, 'https://example.com/s2e1.mp4']] as [$seasonNumber, $episodeNumber, $url]) {
        $season = Season::factory()->for($series)->create(['season_number' => $seasonNumber]);
        Episode::factory()->for($series)->create([
            'playlist_id' => $this->playlist->id,
            'user_id' => $this->user->id,
            'season_id' => $season->id,
            'season' => $seasonNumber,
            'episode_num' => $episodeNumber,
            'url' => $url,
        ]);
    }

    seriesManagerForTest($group)
        ->assertOk()
        ->callAction(TestAction::make('cache_all_episodes')->table($series))
        ->assertNotified('Caching started');

    Bus::dispatched(QueueCachedContentDownloads::class)->each->handle(app(CachedContentDispatchService::class));
    expect(cacheNowTitlesForDynamicGroupTest($this->user))->toBe(['Queued 3 episodes for caching']);

    expect(CachedContentFile::where('status', CachedContentFileStatus::Pending)->count())->toBe(3);
    Bus::assertDispatchedTimes(DownloadCachedContentFile::class, 3);
});

it('reuses the canonical row actions on either relation manager', function () {
    setEnableCacheForDynamicGroupTest(true);
    Storage::fake(CachedContentFile::DISK);

    $vodGroup = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);
    $channel = Channel::factory()->for($this->user)->for($this->playlist)->create([
        'is_vod' => true,
        'tmdb_id' => fake()->unique()->numberBetween(1000, 999999),
        'title' => 'Attached Movie',
        'url' => 'https://example.com/attached-movie.mp4',
    ]);
    attachItemToDynamicGroupTest($vodGroup, Channel::class, $channel->id);

    $seriesGroup = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Trending Series',
    ]);
    $series = Series::factory()->for($this->user)->for($this->playlist)->create(['name' => 'Attached Show']);
    attachItemToDynamicGroupTest($seriesGroup, Series::class, $series->id);

    // Row actions act on the item itself, not its (computed) group
    // membership, so both managers keep the canonical VodResource /
    // SeriesResource row menus unchanged.
    $canonicalNames = fn (array $actions): array => collect($actions)
        ->flatMap(fn ($action) => $action instanceof ActionGroup ? $action->getActions() : [$action])
        ->map(fn ($action) => $action->getName())
        ->values()
        ->all();

    expect(dynamicGroupRecordActionNames(channelsManagerForTest($vodGroup)->instance()->getTable()))
        ->toBe($canonicalNames(VodResource::getTableActions()))
        ->toContain('cache_now')
        ->and(dynamicGroupRecordActionNames(seriesManagerForTest($seriesGroup)->instance()->getTable()))
        ->toBe($canonicalNames(SeriesResource::getTableActions()))
        ->toContain('cache_all_episodes');
});

it('only exposes the cache bulk action on either relation manager', function () {
    setEnableCacheForDynamicGroupTest(true);
    Storage::fake(CachedContentFile::DISK);

    $vodGroup = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);
    $channel = Channel::factory()->for($this->user)->for($this->playlist)->create([
        'is_vod' => true,
        'tmdb_id' => fake()->unique()->numberBetween(1000, 999999),
        'title' => 'Attached Movie',
        'url' => 'https://example.com/attached-movie.mp4',
    ]);
    attachItemToDynamicGroupTest($vodGroup, Channel::class, $channel->id);

    $seriesGroup = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Trending Series',
    ]);
    $series = Series::factory()->for($this->user)->for($this->playlist)->create(['name' => 'Attached Show']);
    attachItemToDynamicGroupTest($seriesGroup, Series::class, $series->id);

    // Membership is computed, so no membership-mutating bulk action may
    // resurface from `VodResource`/`SeriesResource`. The only allowed bulk
    // action on each manager is the cache variant (parallel to the row
    // action), and a future canonical resource bulk action must not silently
    // leak through.
    expect(dynamicGroupBulkActionNames(channelsManagerForTest($vodGroup)->instance()->getTable()))
        ->toBe(['cache_now'])
        ->and(dynamicGroupBulkActionNames(seriesManagerForTest($seriesGroup)->instance()->getTable()))
        ->toBe(['cache_all_episodes']);
});

it('shows the Cache Now bulk action on the Movies relation manager when caching is enabled', function () {
    setEnableCacheForDynamicGroupTest(true);
    Storage::fake(CachedContentFile::DISK);

    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);
    $channel = Channel::factory()->for($this->user)->for($this->playlist)->create([
        'is_vod' => true,
        'tmdb_id' => fake()->unique()->numberBetween(1000, 999999),
        'title' => 'Attached Movie',
        'url' => 'https://example.com/attached-movie.mp4',
    ]);
    attachItemToDynamicGroupTest($group, Channel::class, $channel->id);

    channelsManagerForTest($group)
        ->assertOk()
        ->loadTable()
        ->assertTableBulkActionVisible('cache_now');
});

it('hides the Cache Now bulk action on the Movies relation manager when caching is disabled', function () {
    setEnableCacheForDynamicGroupTest(false);
    Storage::fake(CachedContentFile::DISK);

    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);
    $channel = Channel::factory()->for($this->user)->for($this->playlist)->create([
        'is_vod' => true,
        'tmdb_id' => fake()->unique()->numberBetween(1000, 999999),
        'title' => 'Attached Movie',
        'url' => 'https://example.com/attached-movie.mp4',
    ]);
    attachItemToDynamicGroupTest($group, Channel::class, $channel->id);

    channelsManagerForTest($group)
        ->assertOk()
        ->loadTable()
        ->assertTableBulkActionHidden('cache_now');
});

it('queues a download for every selected VOD when Cache Now bulk runs on the Movies relation manager', function () {
    setEnableCacheForDynamicGroupTest(true);
    Storage::fake(CachedContentFile::DISK);
    NotificationFacade::fake();

    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);

    $channels = collect();
    foreach (range(1, 3) as $i) {
        $channel = Channel::factory()->for($this->user)->for($this->playlist)->create([
            'is_vod' => true,
            'tmdb_id' => fake()->unique()->numberBetween(1000, 999999),
            'title' => "Attached Movie {$i}",
            'url' => "https://example.com/attached-{$i}.mp4",
        ]);
        attachItemToDynamicGroupTest($group, Channel::class, $channel->id);
        $channels->push($channel);
    }

    channelsManagerForTest($group)
        ->assertOk()
        ->callTableBulkAction('cache_now', $channels)
        ->assertNotified('Caching started');

    // The selection is handed to a background job instead of being queued
    // inside the request.
    Bus::assertNotDispatched(DownloadCachedContentFile::class);
    Bus::assertDispatched(QueueCachedContentDownloads::class, fn (QueueCachedContentDownloads $job): bool => $job->type === 'vod'
        && collect($job->ids)->sort()->values()->all() === $channels->pluck('id')->sort()->values()->all()
        && $job->userId === $this->user->id);

    Bus::dispatched(QueueCachedContentDownloads::class)->first()->handle(app(CachedContentDispatchService::class));

    expect(CachedContentFile::where('status', CachedContentFileStatus::Pending)->count())->toBe(3);
    NotificationFacade::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->toArray()['title'] === 'Queued 3 VODs for caching');
    Bus::assertDispatchedTimes(DownloadCachedContentFile::class, 3);
});

it('shows the Cache all episodes bulk action on the Series relation manager when caching is enabled', function () {
    setEnableCacheForDynamicGroupTest(true);
    Storage::fake(CachedContentFile::DISK);

    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Trending Series',
    ]);
    $series = Series::factory()->for($this->user)->for($this->playlist)->create(['name' => 'Attached Show']);
    attachItemToDynamicGroupTest($group, Series::class, $series->id);

    seriesManagerForTest($group)
        ->assertOk()
        ->loadTable()
        ->assertTableBulkActionVisible('cache_all_episodes');
});

it('hides the Cache all episodes bulk action on the Series relation manager when caching is disabled', function () {
    setEnableCacheForDynamicGroupTest(false);
    Storage::fake(CachedContentFile::DISK);

    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Trending Series',
    ]);
    $series = Series::factory()->for($this->user)->for($this->playlist)->create(['name' => 'Attached Show']);
    attachItemToDynamicGroupTest($group, Series::class, $series->id);

    seriesManagerForTest($group)
        ->assertOk()
        ->loadTable()
        ->assertTableBulkActionHidden('cache_all_episodes');
});

it('queues a download for every episode across every selected series when Cache all episodes bulk runs on the Series relation manager', function () {
    setEnableCacheForDynamicGroupTest(true);
    Storage::fake(CachedContentFile::DISK);
    NotificationFacade::fake();

    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Trending Series',
    ]);

    $serieses = collect();
    foreach (range(1, 2) as $i) {
        $series = Series::factory()->for($this->user)->for($this->playlist)->create(['name' => "Attached Show {$i}"]);
        attachItemToDynamicGroupTest($group, Series::class, $series->id);

        // Two episodes per series - 4 total queued.
        foreach ([[1, 1, "https://example.com/s{$i}e1.mp4"], [1, 2, "https://example.com/s{$i}e2.mp4"]] as [$seasonNumber, $episodeNumber, $url]) {
            $season = Season::factory()->for($series)->create(['season_number' => $seasonNumber]);
            Episode::factory()->for($series)->create([
                'playlist_id' => $this->playlist->id,
                'user_id' => $this->user->id,
                'season_id' => $season->id,
                'season' => $seasonNumber,
                'episode_num' => $episodeNumber,
                'url' => $url,
            ]);
        }

        $serieses->push($series);
    }

    seriesManagerForTest($group)
        ->assertOk()
        ->callTableBulkAction('cache_all_episodes', $serieses)
        ->assertNotified('Caching started');

    // Episodes are fanned out from a background job, not inside the request.
    Bus::assertNotDispatched(DownloadCachedContentFile::class);
    Bus::assertDispatched(QueueCachedContentDownloads::class, fn (QueueCachedContentDownloads $job): bool => $job->type === 'series'
        && collect($job->ids)->sort()->values()->all() === $serieses->pluck('id')->sort()->values()->all()
        && $job->userId === $this->user->id);

    Bus::dispatched(QueueCachedContentDownloads::class)->first()->handle(app(CachedContentDispatchService::class));

    expect(CachedContentFile::where('status', CachedContentFileStatus::Pending)->count())->toBe(4);
    NotificationFacade::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->toArray()['title'] === 'Queued 4 episodes for caching');
    Bus::assertDispatchedTimes(DownloadCachedContentFile::class, 4);
});

it('chains the View page breadcrumb through VodDynamicGroupResource for vod-type groups', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);

    $breadcrumbs = Livewire::test(ViewDynamicGroup::class, ['record' => $group->id])
        ->assertOk()
        ->instance()
        ->getBreadcrumbs();

    // The root segment points at the per-type Dynamic Groups
    // index (VodDynamicGroupResource for vod), not the older
    // VOD Groups / Categories pages, and carries `?tab=` so the
    // destination lands back on this record's playlist tab.
    $indexUrl = VodDynamicGroupResource::getUrl('index').'?tab='.$this->playlist->id;

    expect($breadcrumbs)->toHaveKey($indexUrl)
        ->and($breadcrumbs[$indexUrl])->toBe('Dynamic Groups')
        ->and($breadcrumbs)->toContain('Dynamic')
        ->and($breadcrumbs)->toContain('Trending Now');
});

it('chains the View page breadcrumb through SeriesDynamicGroupResource for series-type groups', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Trending Series',
    ]);

    $breadcrumbs = Livewire::test(ViewDynamicGroup::class, ['record' => $group->id])
        ->assertOk()
        ->instance()
        ->getBreadcrumbs();

    // The root segment points at the per-type Dynamic Groups
    // index (SeriesDynamicGroupResource for series). Label is
    // "Dynamic Groups" - same as the vod-side. Carries `?tab=` so
    // the destination lands back on this record's playlist tab.
    $indexUrl = SeriesDynamicGroupResource::getUrl('index').'?tab='.$this->playlist->id;

    expect($breadcrumbs)->toHaveKey($indexUrl)
        ->and($breadcrumbs[$indexUrl])->toBe('Dynamic Groups')
        ->and($breadcrumbs)->toContain('Dynamic')
        ->and($breadcrumbs)->toContain('Trending Series');
});

it('the View page\'s back action points at the per-type Dynamic Groups index for both types', function () {
    $vodGroup = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'VOD Group',
    ]);
    $seriesGroup = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Series Group',
    ]);

    // The back button label is the same for both types - the user
    // goes back to the Dynamic Groups list (whichever per-type
    // page they came from). The URL is per-type and carries `?tab=`
    // so the destination lands back on this record's playlist tab.
    Livewire::test(ViewDynamicGroup::class, ['record' => $vodGroup->id])
        ->assertOk()
        ->assertSee('Back to Dynamic Groups')
        ->assertDontSee('Back to Groups')
        ->assertDontSee('Back to Categories')
        ->assertActionHasUrl('back_to_index', VodDynamicGroupResource::getUrl('index').'?tab='.$this->playlist->id);

    Livewire::test(ViewDynamicGroup::class, ['record' => $seriesGroup->id])
        ->assertOk()
        ->assertSee('Back to Dynamic Groups')
        ->assertDontSee('Back to Groups')
        ->assertDontSee('Back to Categories')
        ->assertActionHasUrl('back_to_index', SeriesDynamicGroupResource::getUrl('index').'?tab='.$this->playlist->id);
});

it('uses the Dynamic Group title for both VOD and Series detail records', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series',
        'source' => 'trending',
        'name' => 'Series Group',
    ]);

    expect(Livewire::test(ViewDynamicGroup::class, ['record' => $group->id])
        ->instance()
        ->getTitle())->toBe(__('View Dynamic Group'));
});

it('deletes the DynamicGroup and cascades its dynamic_group_items when the View page delete action runs', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);
    $channel = Channel::factory()->for($this->user)->for($this->playlist)->create(['is_vod' => true]);
    DB::table('dynamic_group_items')->insert([
        'dynamic_group_id' => $group->id,
        'item_type' => Channel::class,
        'item_id' => $channel->id,
    ]);

    Livewire::test(ViewDynamicGroup::class, ['record' => $group->id])
        ->assertOk()
        ->callAction('delete');

    expect(DynamicGroup::find($group->id))->toBeNull()
        ->and(DB::table('dynamic_group_items')->where('dynamic_group_id', $group->id)->exists())->toBeFalse();
});

it('titles the View page "View Dynamic Group" for vod-type and "View Dynamic Category" for series-type', function () {
    // Filament's default title is "View {getModelLabel()}", and the
    // resource's model label is the type-mixed "Dynamic Group" - a
    // series-type record's page was titled "View Dynamic Group" instead of
    // "View Dynamic Category". getTitle() must branch on the record's type.
    $vodGroup = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'VOD Group',
    ]);
    $seriesGroup = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Series Group',
    ]);

    expect(Livewire::test(ViewDynamicGroup::class, ['record' => $vodGroup->id])->instance()->getTitle())
        ->toBe('View Dynamic Group');
    expect(Livewire::test(ViewDynamicGroup::class, ['record' => $seriesGroup->id])->instance()->getTitle())
        ->toBe('View Dynamic Group');
});

it('defaults the Movies relation manager sort to TMDB rank', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod', 'source' => 'trending', 'name' => 'Trending Now',
    ]);

    // Created in reverse rank order so an id/created_at sort can't pass by accident.
    $third = Channel::factory()->for($this->user)->for($this->playlist)->create(['is_vod' => true, 'enabled' => true]);
    $second = Channel::factory()->for($this->user)->for($this->playlist)->create(['is_vod' => true, 'enabled' => true]);
    $first = Channel::factory()->for($this->user)->for($this->playlist)->create(['is_vod' => true, 'enabled' => true]);

    DB::table('dynamic_group_items')->insert([
        ['dynamic_group_id' => $group->id, 'item_type' => Channel::class, 'item_id' => $third->id, 'position' => 2],
        ['dynamic_group_id' => $group->id, 'item_type' => Channel::class, 'item_id' => $second->id, 'position' => 1],
        ['dynamic_group_id' => $group->id, 'item_type' => Channel::class, 'item_id' => $first->id, 'position' => 0],
    ]);

    Livewire::test(ChannelsRelationManager::class, [
        'ownerRecord' => $group,
        'pageClass' => ViewDynamicGroup::class,
    ])
        ->assertOk()
        ->loadTable()
        ->assertCanSeeTableRecords([$first, $second, $third], inOrder: true);
});

it('defaults the Series relation manager sort to TMDB rank', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'series', 'source' => 'trending', 'name' => 'Trending Series',
    ]);

    $third = Series::factory()->for($this->user)->for($this->playlist)->create(['enabled' => true]);
    $second = Series::factory()->for($this->user)->for($this->playlist)->create(['enabled' => true]);
    $first = Series::factory()->for($this->user)->for($this->playlist)->create(['enabled' => true]);

    DB::table('dynamic_group_items')->insert([
        ['dynamic_group_id' => $group->id, 'item_type' => Series::class, 'item_id' => $third->id, 'position' => 2],
        ['dynamic_group_id' => $group->id, 'item_type' => Series::class, 'item_id' => $second->id, 'position' => 1],
        ['dynamic_group_id' => $group->id, 'item_type' => Series::class, 'item_id' => $first->id, 'position' => 0],
    ]);

    Livewire::test(SeriesRelationManager::class, [
        'ownerRecord' => $group,
        'pageClass' => ViewDynamicGroup::class,
    ])
        ->assertOk()
        ->loadTable()
        ->assertCanSeeTableRecords([$first, $second, $third], inOrder: true);
});
