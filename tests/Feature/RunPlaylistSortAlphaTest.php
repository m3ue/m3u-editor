<?php

use App\Jobs\RunPlaylistSortAlpha;
use App\Models\Channel;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create([
        'sort_alpha_config' => null,
    ]);
});

it('does nothing when sort_alpha_config is empty', function () {
    $group = Group::factory()->for($this->playlist)->for($this->user)->create(['type' => 'live']);
    Channel::factory()->for($this->user)->for($this->playlist)->for($group)->create(['title' => 'Zebra', 'sort' => 1]);
    Channel::factory()->for($this->user)->for($this->playlist)->for($group)->create(['title' => 'Alpha', 'sort' => 2]);

    (new RunPlaylistSortAlpha($this->playlist))->handle();

    // sort values unchanged
    expect($group->channels()->orderBy('sort')->pluck('title')->toArray())
        ->toBe(['Zebra', 'Alpha']);
});

it('skips disabled rules', function () {
    $this->playlist->update([
        'sort_alpha_config' => [
            ['enabled' => false, 'target' => 'live_groups', 'group' => ['all'], 'column' => 'title', 'sort' => 'ASC'],
        ],
    ]);

    $group = Group::factory()->for($this->playlist)->for($this->user)->create(['type' => 'live']);
    Channel::factory()->for($this->user)->for($this->playlist)->for($group)->create(['title' => 'Zebra', 'sort' => 1]);
    Channel::factory()->for($this->user)->for($this->playlist)->for($group)->create(['title' => 'Alpha', 'sort' => 2]);

    (new RunPlaylistSortAlpha($this->playlist))->handle();

    expect($group->channels()->orderBy('sort')->pluck('title')->toArray())
        ->toBe(['Zebra', 'Alpha']);
});
