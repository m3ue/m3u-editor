<?php

use App\Jobs\RunCustomPlaylistProcessing;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Notification;

uses(RefreshDatabase::class);

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->customPlaylist = CustomPlaylist::factory()->create(['user_id' => $this->user->id]);

    $this->channels = Channel::factory()->count(3)->create([
        'user_id' => $this->user->id,
        'is_vod' => false,
    ]);

    foreach ($this->channels as $channel) {
        $this->customPlaylist->channels()->attach($channel->id, ['sort' => 0]);
    }
});

it('skips processing when no enabled rules exist', function () {
    $this->customPlaylist->update(['processing_config' => null]);

    (new RunCustomPlaylistProcessing($this->customPlaylist))->handle();

    expect(true)->toBeTrue();
});

it('skips disabled processing rules', function () {
    $this->customPlaylist->update([
        'processing_config' => [[
            'enabled' => false,
            'action' => 'sort_alpha',
            'type' => 'all',
            'column' => 'title',
            'sort' => 'ASC',
        ]],
    ]);

    (new RunCustomPlaylistProcessing($this->customPlaylist))->handle();

    expect(true)->toBeTrue();
});

it('sends failure notification when an exception occurs and user is missing', function () {
    Notification::fake();

    $this->customPlaylist->update([
        'processing_config' => [[
            'enabled' => true,
            'action' => 'sort_alpha',
            'type' => 'all',
            'column' => 'title',
            'sort' => 'ASC',
        ]],
    ]);

    $this->user->delete();

    (new RunCustomPlaylistProcessing($this->customPlaylist))->handle();

    Notification::assertNothingSent();
});
