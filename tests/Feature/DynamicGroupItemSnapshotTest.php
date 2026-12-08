<?php

use App\Enums\Status;
use App\Models\Channel;
use App\Models\DynamicGroup;
use App\Models\DynamicGroupItemSnapshot;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\RateLimiter;

uses(RefreshDatabase::class);

beforeEach(function () {
    Bus::fake();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly([
        'status' => Status::Completed,
        'dynamic_groups_config' => null,
    ]);

    $settings = new GeneralSettings;
    $settings->tmdb_api_key = 'fake-api-key';
    $settings->tmdb_language = 'en-US';
    $settings->tmdb_rate_limit = 40;
    $settings->tmdb_confidence_threshold = 80;
    app()->instance(GeneralSettings::class, $settings);
    app()->instance(TmdbService::class, new TmdbService($settings));

    RateLimiter::shouldReceive('tooManyAttempts')->andReturnFalse();
    RateLimiter::shouldReceive('hit')->andReturn(1);
});

// ──────────────────────────────────────────────────────────────────────────────
// diffForRun — added/removed set computation.
// ──────────────────────────────────────────────────────────────────────────────

it('diffForRun reports added and removed items between two consecutive runs', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod',
        'source' => 'trending',
        'name' => 'Diff Test',
    ]);

    // Run 1: items {1,2,3,4,5}
    $run1 = SyncRun::factory()->create(['playlist_id' => $this->playlist->id, 'user_id' => $this->user->id]);
    DynamicGroupItemSnapshot::insert([
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run1->id, 'item_type' => Channel::class, 'item_id' => 1, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run1->id, 'item_type' => Channel::class, 'item_id' => 2, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run1->id, 'item_type' => Channel::class, 'item_id' => 3, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run1->id, 'item_type' => Channel::class, 'item_id' => 4, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run1->id, 'item_type' => Channel::class, 'item_id' => 5, 'captured_at' => now()],
    ]);

    // Run 2: items {1,2,3,6,7} -- removed 4,5; added 6,7
    $run2 = SyncRun::factory()->create(['playlist_id' => $this->playlist->id, 'user_id' => $this->user->id]);
    DynamicGroupItemSnapshot::insert([
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run2->id, 'item_type' => Channel::class, 'item_id' => 1, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run2->id, 'item_type' => Channel::class, 'item_id' => 2, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run2->id, 'item_type' => Channel::class, 'item_id' => 3, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run2->id, 'item_type' => Channel::class, 'item_id' => 6, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run2->id, 'item_type' => Channel::class, 'item_id' => 7, 'captured_at' => now()],
    ]);

    $diff = DynamicGroupItemSnapshot::diffForRun($group->id, $run2->id);

    expect($diff['has_previous'])->toBeTrue()
        ->and($diff['added']->sort()->values()->all())->toBe([6, 7])
        ->and($diff['removed']->sort()->values()->all())->toBe([4, 5]);
});

it('diffForRun treats the first captured run as a baseline (everything added, nothing removed)', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod',
        'source' => 'trending',
        'name' => 'Baseline Test',
    ]);

    $run = SyncRun::factory()->create(['playlist_id' => $this->playlist->id, 'user_id' => $this->user->id]);
    DynamicGroupItemSnapshot::insert([
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run->id, 'item_type' => Channel::class, 'item_id' => 10, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run->id, 'item_type' => Channel::class, 'item_id' => 20, 'captured_at' => now()],
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run->id, 'item_type' => Channel::class, 'item_id' => 30, 'captured_at' => now()],
    ]);

    $diff = DynamicGroupItemSnapshot::diffForRun($group->id, $run->id);

    expect($diff['has_previous'])->toBeFalse()
        ->and($diff['added']->sort()->values()->all())->toBe([10, 20, 30])
        ->and($diff['removed']->all())->toBe([]);
});

it('diffForRun returns empty sets when called with null current run id', function () {
    $diff = DynamicGroupItemSnapshot::diffForRun(123, null);

    expect($diff['added']->all())->toBe([])
        ->and($diff['removed']->all())->toBe([])
        ->and($diff['has_previous'])->toBeFalse();
});

// ──────────────────────────────────────────────────────────────────────────────
// Pruning — same 30-day policy as SyncRun and PlaylistSyncStatus.
// ──────────────────────────────────────────────────────────────────────────────

it('prunable() only targets rows older than 30 days', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod',
        'source' => 'trending',
        'name' => 'Prune Test',
    ]);

    $fresh = DynamicGroupItemSnapshot::factory()->create([
        'dynamic_group_id' => $group->id,
        'captured_at' => now()->subDays(5),
    ]);
    $stale = DynamicGroupItemSnapshot::factory()->create([
        'dynamic_group_id' => $group->id,
        'captured_at' => now()->subDays(31),
    ]);

    $prunableIds = (new DynamicGroupItemSnapshot)->prunable()->pluck('id')->all();

    expect($prunableIds)->toContain($stale->id)
        ->and($prunableIds)->not->toContain($fresh->id);
});

// ──────────────────────────────────────────────────────────────────────────────
// Issue #1691 - a successful pipeline run with zero local matches must still
// get a snapshot marker row, so it's discoverable as the latest run and the
// next nonempty run diffs against it (not against an older nonempty run).
// ──────────────────────────────────────────────────────────────────────────────

it('diffForRun does not leak the empty-run marker into added/removed and compares the next run against the empty run', function () {
    $group = DynamicGroup::create([
        'playlist_id' => $this->playlist->id,
        'user_id' => $this->user->id,
        'type' => 'vod',
        'source' => 'trending',
        'name' => 'Marker Diff Test',
    ]);

    // R1: {A}
    $run1 = SyncRun::factory()->create(['playlist_id' => $this->playlist->id, 'user_id' => $this->user->id]);
    DynamicGroupItemSnapshot::insert([
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run1->id, 'item_type' => Channel::class, 'item_id' => 1, 'captured_at' => now()],
    ]);

    // R2: zero local matches - marker row only (item_id 0).
    $run2 = SyncRun::factory()->create(['playlist_id' => $this->playlist->id, 'user_id' => $this->user->id]);
    DynamicGroupItemSnapshot::insert([
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run2->id, 'item_type' => Channel::class, 'item_id' => 0, 'captured_at' => now()],
    ]);

    // R2 must show A as removed, not an empty baseline, and the marker
    // itself must never appear as an "added" item.
    $diffR2 = DynamicGroupItemSnapshot::diffForRun($group->id, $run2->id);
    expect($diffR2['has_previous'])->toBeTrue()
        ->and($diffR2['added']->all())->toBe([])
        ->and($diffR2['removed']->sort()->values()->all())->toBe([1]);

    // R3: {A} again - must diff against R2 (empty), not R1, so A is "added".
    $run3 = SyncRun::factory()->create(['playlist_id' => $this->playlist->id, 'user_id' => $this->user->id]);
    DynamicGroupItemSnapshot::insert([
        ['dynamic_group_id' => $group->id, 'sync_run_id' => $run3->id, 'item_type' => Channel::class, 'item_id' => 1, 'captured_at' => now()],
    ]);

    $diffR3 = DynamicGroupItemSnapshot::diffForRun($group->id, $run3->id);
    expect($diffR3['has_previous'])->toBeTrue()
        ->and($diffR3['added']->sort()->values()->all())->toBe([1])
        ->and($diffR3['removed']->all())->toBe([]);
});
