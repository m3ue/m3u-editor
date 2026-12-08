<?php

/**
 * SyncListener hands a finished sync to the Rust worker's `sync.completed`, which runs what
 * follows it (rust-worker/src/playlist/sync_listener.rs, checked against the PHP listener by
 * the sync-listener parity suite).
 */

use App\Enums\Status;
use App\Events\SyncCompleted;
use App\Listeners\SyncListener;
use App\Models\CustomPlaylist;
use App\Models\Epg;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;

beforeEach(function () {
    Bus::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly(['status' => Status::Completed]);
});

it('hands a finished playlist, custom playlist or EPG sync to the Rust worker', function () {
    $custom = CustomPlaylist::factory()->for($this->user)->createQuietly();
    $epg = Epg::factory()->for($this->user)->createQuietly();
    $run = SyncRun::factory()->create(['playlist_id' => $this->playlist->id]);

    (new SyncListener)->handle(new SyncCompleted($this->playlist, 'playlist', $run->id));
    (new SyncListener)->handle(new SyncCompleted($custom));
    (new SyncListener)->handle(new SyncCompleted($epg));
    (new SyncListener)->handle(new SyncCompleted($this->user));

    $pushed = collect(app(RustWorker::class)->pushed)->where('job', 'sync.completed')->pluck('data')->values()->all();
    expect($pushed)->toBe([
        ['model' => 'playlist', 'id' => $this->playlist->id, 'sync_run_id' => $run->id],
        ['model' => 'custom_playlist', 'id' => $custom->id, 'sync_run_id' => null],
        ['model' => 'epg', 'id' => $epg->id, 'sync_run_id' => null],
    ]);
    Bus::assertNothingDispatched();
});
