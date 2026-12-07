<?php

/**
 * Tests for the VOD pipeline completion ordering.
 *
 * Covers:
 * - ProcessVodChannelsComplete on UI-triggered refreshes (no SyncCompleted event fired)
 */

use App\Enums\Status;
use App\Events\SyncCompleted;
use App\Jobs\ProcessVodChannelsComplete;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Playlist;
use App\Models\User;
use App\Settings\GeneralSettings;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Event;

uses(RefreshDatabase::class);

function mockVodCompleteSettings(bool $tmdbAutoLookup): GeneralSettings
{
    $mock = Mockery::mock(GeneralSettings::class);
    $mock->tmdb_auto_lookup_on_import = $tmdbAutoLookup;
    app()->instance(GeneralSettings::class, $mock);

    return $mock;
}

beforeEach(function () {
    Bus::fake();
    Event::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly([
        'status' => Status::Completed,
        'auto_sync_vod_stream_files' => false,
        'find_replace_rules' => null,
    ]);
});

// ──────────────────────────────────────────────────────────────────────────────
// ProcessVodChannelsComplete - UI-triggered refreshes
// ──────────────────────────────────────────────────────────────────────────────

it('fires no completion job when no post-jobs are needed', function () {
    mockVodCompleteSettings(tmdbAutoLookup: false);

    (new ProcessVodChannelsComplete(playlist: $this->playlist))->handle(app(GeneralSettings::class));

    Event::assertNotDispatched(SyncCompleted::class);
    Bus::assertNotDispatched(SyncVodStrmFiles::class);
});

it('dispatches only SyncVodStrmFiles (no completion) on a UI-triggered refresh', function () {
    mockVodCompleteSettings(tmdbAutoLookup: false);
    $this->playlist->update(['auto_sync_vod_stream_files' => true]);

    (new ProcessVodChannelsComplete(playlist: $this->playlist))->handle(app(GeneralSettings::class));

    Event::assertNotDispatched(SyncCompleted::class);
    Bus::assertChained([SyncVodStrmFiles::class]);
});
