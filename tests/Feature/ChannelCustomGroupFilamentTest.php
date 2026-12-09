<?php

use App\Filament\Resources\CustomPlaylists\RelationManagers\ChannelsRelationManager;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Epg;
use App\Models\EpgChannel;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Livewire\Livewire;
use Spatie\Tags\Tag;

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->customPlaylist = CustomPlaylist::factory()->create(['user_id' => $this->user->id]);
    $this->actingAs($this->user);
});

it('can display channels grouped by custom tags in filament table', function () {
    // Create channels with different custom groups
    $sportsChannel = Channel::factory()->create([
        'user_id' => $this->user->id,
        'title' => 'ESPN',
        'is_vod' => false,
    ]);

    $newsChannel = Channel::factory()->create([
        'user_id' => $this->user->id,
        'title' => 'CNN',
        'is_vod' => false,
    ]);

    $uncategorizedChannel = Channel::factory()->create([
        'user_id' => $this->user->id,
        'title' => 'Random Channel',
        'is_vod' => false,
    ]);

    // Create tags for different groups
    $sportsTag = Tag::create([
        'name' => ['en' => 'Sports'],
        'type' => $this->customPlaylist->uuid,
    ]);

    $newsTag = Tag::create([
        'name' => ['en' => 'News'],
        'type' => $this->customPlaylist->uuid,
    ]);

    // Attach tags to channels
    $sportsChannel->attachTag($sportsTag);
    $newsChannel->attachTag($newsTag);
    // Leave uncategorizedChannel without tags

    // Attach channels to the custom playlist
    $this->customPlaylist->channels()->attach([$sportsChannel->id, $newsChannel->id, $uncategorizedChannel->id]);

    // Test the relation manager
    $relationManager = Livewire::test(ChannelsRelationManager::class, [
        'ownerRecord' => $this->customPlaylist,
        'pageClass' => 'App\\Filament\\Resources\\CustomPlaylistResource\\Pages\\EditCustomPlaylist',
    ]);

    // Check that the table contains all channels
    $relationManager
        ->assertCanSeeTableRecords([$sportsChannel, $newsChannel, $uncategorizedChannel]);

    // Test that grouping works by verifying the group names are computed correctly
    expect($sportsChannel->getCustomGroupName($this->customPlaylist->uuid))->toBe('Sports');
    expect($newsChannel->getCustomGroupName($this->customPlaylist->uuid))->toBe('News');
    expect($uncategorizedChannel->getCustomGroupName($this->customPlaylist->uuid))->toBe('Uncategorized');
});

it('shows the source epg for selected epg channels in custom playlists', function () {
    $epg = Epg::factory()->for($this->user)->create([
        'name' => 'Jessmann XML',
    ]);

    $epgChannel = EpgChannel::factory()->for($this->user)->for($epg)->create([
        'name' => 'BBC One EPG',
    ]);

    $channel = Channel::factory()->create([
        'user_id' => $this->user->id,
        'title' => 'BBC One',
        'is_vod' => false,
        'epg_channel_id' => $epgChannel->id,
    ]);

    $this->customPlaylist->channels()->attach($channel->id);

    Livewire::test(ChannelsRelationManager::class, [
        'ownerRecord' => $this->customPlaylist,
        'pageClass' => 'App\\Filament\\Resources\\CustomPlaylistResource\\Pages\\EditCustomPlaylist',
    ])
        ->loadTable()
        ->assertTableColumnExists('epgChannel.epg.name')
        ->assertSee('Jessmann XML');
});

it('hands the selected record IDs to the worker\'s detach when the detach bulk action is called', function () {
    $channelA = Channel::factory()->create(['user_id' => $this->user->id, 'is_vod' => false]);
    $channelB = Channel::factory()->create(['user_id' => $this->user->id, 'is_vod' => false]);
    $this->customPlaylist->channels()->attach([$channelA->id, $channelB->id]);

    Livewire::test(ChannelsRelationManager::class, [
        'ownerRecord' => $this->customPlaylist,
        'pageClass' => 'App\\Filament\\Resources\\CustomPlaylistResource\\Pages\\EditCustomPlaylist',
    ])->callTableBulkAction('detach', [$channelA, $channelB]);

    $edits = app(RustWorker::class)->customPlaylistEdits();
    expect($edits)->toHaveCount(1)
        ->and($edits[0]['operation'])->toBe('detach-items')
        ->and($edits[0]['request']['custom_playlist_id'])->toBe($this->customPlaylist->id)
        ->and($edits[0]['request']['type'])->toBe('channel')
        ->and(collect($edits[0]['request']['ids'])->sort()->values()->all())->toBe(collect([$channelA->id, $channelB->id])->sort()->values()->all());
});

it('hands the selected record IDs to the worker\'s add when the add_to_group bulk action is called', function () {
    $tag = Tag::create(['name' => ['en' => 'Sports'], 'type' => $this->customPlaylist->uuid]);
    $this->customPlaylist->attachTag($tag);

    $channel = Channel::factory()->create(['user_id' => $this->user->id, 'is_vod' => false]);
    $this->customPlaylist->channels()->attach($channel->id);

    Livewire::test(ChannelsRelationManager::class, [
        'ownerRecord' => $this->customPlaylist,
        'pageClass' => 'App\\Filament\\Resources\\CustomPlaylistResource\\Pages\\EditCustomPlaylist',
    ])->callTableBulkAction('add_to_group', [$channel], ['group' => 'Sports']);

    $edits = app(RustWorker::class)->customPlaylistEdits();
    expect($edits)->toHaveCount(1)
        ->and($edits[0]['operation'])->toBe('add-items')
        ->and($edits[0]['request']['custom_playlist_id'])->toBe($this->customPlaylist->id)
        ->and($edits[0]['request']['ids'])->toBe([$channel->id])
        ->and($edits[0]['request']['data']['category'])->toBe('Sports');
});

it('detaches exactly the selected channels when the table is sorted by custom group', function () {
    // The selection query is real; the detach lands on the recording Rust worker
    // Fixture only: created quietly so the source playlist does not kick off a real M3U import
    $playlist = Playlist::factory()->createQuietly(['user_id' => $this->user->id]);
    [$multiTagged, $selected, $kept] = Channel::factory()->count(3)->create([
        'user_id' => $this->user->id,
        'playlist_id' => $playlist->id,
        'group_id' => null,
        'is_vod' => false,
    ]);
    $this->customPlaylist->channels()->attach([$multiTagged->id, $selected->id, $kept->id]);

    // Two playlist-type tags on one selected channel: the custom group sort joins
    // taggables/tags, so this channel appears twice in the sorted selection query
    foreach (['Sports', 'News'] as $name) {
        $tag = Tag::create(['name' => ['en' => $name], 'type' => $this->customPlaylist->uuid]);
        $this->customPlaylist->attachTag($tag);
        $multiTagged->attachTag($tag);
    }

    Livewire::test(ChannelsRelationManager::class, [
        'ownerRecord' => $this->customPlaylist,
        'pageClass' => 'App\Filament\Resources\CustomPlaylistResource\Pages\EditCustomPlaylist',
    ])
        ->sortTable('tags', 'asc')
        ->callTableBulkAction('detach', [$multiTagged, $selected]);

    // Each selected channel once, though the sorted query joined one of them twice
    $edits = app(RustWorker::class)->customPlaylistEdits();
    expect($edits)->toHaveCount(1)
        ->and($edits[0]['operation'])->toBe('detach-items')
        ->and(collect($edits[0]['request']['ids'])->sort()->values()->all())->toBe(collect([$multiTagged->id, $selected->id])->sort()->values()->all());
});
