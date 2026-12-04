<?php

use App\Enums\EpgMapCandidateStatus;
use App\Filament\Resources\EpgMaps\Pages\ViewEpgMap;
use App\Filament\Resources\EpgMaps\RelationManagers\CandidatesRelationManager;
use App\Jobs\BuildEpgMapCandidatesJob;
use App\Models\Channel;
use App\Models\Epg;
use App\Models\EpgChannel;
use App\Models\EpgMap;
use App\Models\EpgMapCandidate;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Actions\Testing\TestAction;
use Livewire\Livewire;
use Tests\Support\PhpEpgMapCandidateBuilder;

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->epg = Epg::withoutEvents(fn () => Epg::factory()->for($this->user)->create(['name' => 'Community XMLTV']));
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->group = Group::factory()->for($this->playlist)->for($this->user)->create();
});

function candidatesChannel(string $name): Channel
{
    return Channel::factory()
        ->for(test()->playlist)
        ->for(test()->user)
        ->for(test()->group)
        ->create([
            'name' => $name,
            'title' => $name,
            'stream_id' => str($name)->slug(),
            'epg_map_enabled' => true,
            'is_vod' => false,
        ]);
}

function candidatesEpgChannel(array $attributes): EpgChannel
{
    return EpgChannel::factory()
        ->for(test()->epg)
        ->for(test()->user)
        ->create($attributes);
}

function candidatesMap(array $settings = []): EpgMap
{
    return EpgMap::factory()->create([
        'user_id' => test()->user->id,
        'epg_id' => test()->epg->id,
        'playlist_id' => test()->playlist->id,
        'status' => 'completed',
        'settings' => $settings,
    ]);
}

it('clears candidates_building on the early-return path when the map is no longer reviewable', function () {
    $map = candidatesMap(['remove_quality_indicators' => true]);
    $map->update(['candidates_building' => true]);

    // Force handle() to hit the early return by deleting the playlist
    // association, which makes $map->playlist_id null. The flag is reset
    // before the guard clause returns.
    $map->update(['playlist_id' => null]);

    (new BuildEpgMapCandidatesJob($map->id))->handle();

    expect($map->refresh()->candidates_building)->toBeFalse()
        ->and(app(RustWorker::class)->pushed)->toBe([]);
});

it('exposes status tabs ordered starting with pending plus all at the end', function () {
    $this->actingAs($this->user);
    candidatesEpgChannel([
        'name' => 'ESPN News',
        'display_name' => 'ESPN News',
        'channel_id' => 'espnews.us',
    ]);
    $channel = candidatesChannel('ESPN News HD');
    $map = candidatesMap(['remove_quality_indicators' => true]);
    PhpEpgMapCandidateBuilder::run($map);

    $component = Livewire::test(CandidatesRelationManager::class, [
        'ownerRecord' => $map,
        'pageClass' => ViewEpgMap::class,
    ]);

    $tabs = $component->instance()->getTabs();
    $keys = array_keys($tabs);

    expect($keys)->toHaveCount(5)
        ->and($keys[0])->toBe('pending')
        ->and($keys)->toContain('applied', 'skipped', 'stale', 'all')
        ->and(array_slice($keys, -1)[0])->toBe('all');
});

it('filters table rows by the active status tab', function () {
    $this->actingAs($this->user);
    $match = candidatesEpgChannel([
        'name' => 'ESPN News',
        'display_name' => 'ESPN News',
        'channel_id' => 'espnews.us',
    ]);
    $otherMatch = candidatesEpgChannel([
        'name' => 'Fox Soccer Channel Premier',
        'display_name' => 'Fox Soccer Channel Premier',
        'channel_id' => 'fox-soccer-prem',
    ]);
    $channelA = candidatesChannel('ESPN News HD');
    $channelB = candidatesChannel('Fox Soccer Channel Premier HD');
    $map = candidatesMap(['remove_quality_indicators' => true]);
    PhpEpgMapCandidateBuilder::run($map);

    $rows = $map->candidates()->orderBy('id')->get();
    $rows->first()->update(['status' => EpgMapCandidateStatus::Applied, 'applied_at' => now()]);

    // Pending tab is the default opening tab — only the still-pending row
    // should be visible.
    Livewire::test(CandidatesRelationManager::class, [
        'ownerRecord' => $map,
        'pageClass' => ViewEpgMap::class,
    ])
        ->loadTable()
        ->assertCanSeeTableRecords([$rows->last()])
        ->assertCanNotSeeTableRecords([$rows->first()]);

    // Switching to the applied tab should expose the row we just resolved.
    Livewire::test(CandidatesRelationManager::class, [
        'ownerRecord' => $map,
        'pageClass' => ViewEpgMap::class,
        'activeTab' => 'applied',
    ])
        ->loadTable()
        ->assertCanSeeTableRecords([$rows->first()])
        ->assertCanNotSeeTableRecords([$rows->last()]);

    // And the "all" tab shows both.
    Livewire::test(CandidatesRelationManager::class, [
        'ownerRecord' => $map,
        'pageClass' => ViewEpgMap::class,
        'activeTab' => 'all',
    ])
        ->loadTable()
        ->assertCanSeeTableRecords($rows->all());
});

it('prunes applied and skipped rows older than 30 days and any rows older than 90 days', function () {
    $map = candidatesMap([]);

    $recent = EpgMapCandidate::factory()->for($map)->create([
        'status' => EpgMapCandidateStatus::Applied,
        'applied_at' => now(),
        'updated_at' => now(),
    ]);
    $oldApplied = EpgMapCandidate::factory()->for($map)->create([
        'status' => EpgMapCandidateStatus::Applied,
        'applied_at' => now()->subDays(45),
        'updated_at' => now()->subDays(45),
    ]);
    $oldSkipped = EpgMapCandidate::factory()->for($map)->create([
        'status' => EpgMapCandidateStatus::Skipped,
        'updated_at' => now()->subDays(45),
    ]);
    $veryOld = EpgMapCandidate::factory()->for($map)->create([
        'status' => EpgMapCandidateStatus::Pending,
        'updated_at' => now()->subDays(120),
    ]);

    $prunable = (new EpgMapCandidate)->prunable()->pluck('id');

    expect($prunable)->toContain($oldApplied->id)
        ->and($prunable)->toContain($oldSkipped->id)
        ->and($prunable)->toContain($veryOld->id)
        ->and($prunable)->not->toContain($recent->id);
});

it('renders the candidates relation manager with a paginated list', function () {
    $this->actingAs($this->user);
    $match = candidatesEpgChannel([
        'name' => 'ESPN News',
        'display_name' => 'ESPN News',
        'channel_id' => 'espnews.us',
    ]);
    $channel = candidatesChannel('ESPN News HD');
    $map = candidatesMap(['remove_quality_indicators' => true]);
    PhpEpgMapCandidateBuilder::run($map);

    Livewire::test(CandidatesRelationManager::class, [
        'ownerRecord' => $map,
        'pageClass' => ViewEpgMap::class,
    ])
        ->loadTable()
        ->assertCanSeeTableRecords([$map->candidates()->first()])
        ->searchTable('ESPN')
        ->assertCanSeeTableRecords([$map->candidates()->first()])
        ->searchTable('Does Not Exist')
        ->assertCanNotSeeTableRecords([$map->candidates()->first()]);
});

it('applies the top candidate for a row via the apply action', function () {
    $this->actingAs($this->user);
    $match = candidatesEpgChannel([
        'name' => 'ESPN News',
        'display_name' => 'ESPN News',
        'channel_id' => 'espnews.us',
    ]);
    $otherMatch = candidatesEpgChannel([
        'name' => 'Fox Soccer Channel Premier',
        'display_name' => 'Fox Soccer Channel Premier',
        'channel_id' => 'fox-soccer-prem',
    ]);
    $channelA = candidatesChannel('ESPN News HD');
    $channelB = candidatesChannel('Fox Soccer Channel Premier HD');
    $map = candidatesMap(['remove_quality_indicators' => true]);
    PhpEpgMapCandidateBuilder::run($map);

    $rows = $map->candidates()->orderBy('id')->get();

    Livewire::test(CandidatesRelationManager::class, [
        'ownerRecord' => $map,
        'pageClass' => ViewEpgMap::class,
    ])
        ->callAction(TestAction::make('apply')->table($rows->first()))
        ->assertNotified();

    expect($channelA->refresh()->epg_channel_id)->not->toBeNull()
        ->and($rows->first()->refresh()->status)->toBe(EpgMapCandidateStatus::Applied)
        ->and($channelB->refresh()->epg_channel_id)->toBeNull()
        ->and($rows->last()->refresh()->status)->toBe(EpgMapCandidateStatus::Pending);
});

it('applies a candidate offered from a merged epg source by saving its channel mapping', function () {
    $this->actingAs($this->user);

    $sourceEpg = Epg::withoutEvents(fn () => Epg::factory()->for($this->user)->create(['is_merged' => false]));
    $mergedEpg = Epg::withoutEvents(fn () => Epg::factory()->for($this->user)->create(['is_merged' => true]));
    $mergedEpg->sourceEpgs()->attach($sourceEpg->id, ['sort_order' => 0]);

    $match = EpgChannel::factory()->for($sourceEpg)->for($this->user)->create([
        'name' => 'ESPN News',
        'display_name' => 'ESPN News',
        'channel_id' => 'espnews.us',
    ]);

    $channel = Channel::factory()
        ->for($this->playlist)
        ->for($this->user)
        ->for($this->group)
        ->create([
            'name' => 'ESPN News HD',
            'title' => 'ESPN News HD',
            'stream_id' => 'espn-news-hd',
            'epg_map_enabled' => true,
            'is_vod' => false,
        ]);

    $map = EpgMap::factory()->create([
        'user_id' => $this->user->id,
        'epg_id' => $mergedEpg->id,
        'playlist_id' => $this->playlist->id,
        'status' => 'completed',
        'settings' => ['remove_quality_indicators' => true],
    ]);

    PhpEpgMapCandidateBuilder::run($map);

    $row = $map->candidates()->orderBy('id')->first();
    expect($row->epg_channel_id)->toBe($match->id);

    Livewire::test(CandidatesRelationManager::class, [
        'ownerRecord' => $map,
        'pageClass' => ViewEpgMap::class,
    ])
        ->callAction(TestAction::make('apply')->table($row))
        ->assertNotified();

    expect($channel->refresh()->epg_channel_id)->toBe($match->id)
        ->and($row->refresh()->status)->toBe(EpgMapCandidateStatus::Applied);
});

it('mounts the candidates relation manager for a different-user map without throwing', function () {
    $this->actingAs($this->user);
    $otherUser = User::factory()->create();
    $otherEpg = Epg::withoutEvents(fn () => Epg::factory()->for($otherUser)->create());
    $map = EpgMap::factory()->create([
        'user_id' => $this->user->id,
        'epg_id' => $otherEpg->id,
        'playlist_id' => $this->playlist->id,
        'status' => 'completed',
        'settings' => [],
    ]);

    Livewire::test(CandidatesRelationManager::class, [
        'ownerRecord' => $map,
        'pageClass' => ViewEpgMap::class,
    ])->assertStatus(200);
});

it('exposes a Build Candidates action on the View page header', function () {
    $this->actingAs($this->user);
    $map = candidatesMap(['remove_quality_indicators' => true]);

    Livewire::test(ViewEpgMap::class, ['record' => $map->id])
        ->assertActionVisible('buildCandidates');
});

it('hides Build Candidates action when the map epg is owned by another user', function () {
    $this->actingAs($this->user);
    $otherUser = User::factory()->create();
    $otherEpg = Epg::withoutEvents(fn () => Epg::factory()->for($otherUser)->create());
    $map = EpgMap::factory()->create([
        'user_id' => $this->user->id,
        'epg_id' => $otherEpg->id,
        'playlist_id' => $this->playlist->id,
        'status' => 'completed',
        'settings' => [],
    ]);

    Livewire::test(ViewEpgMap::class, ['record' => $map->id])->assertActionHidden('buildCandidates');
});
