<?php

/**
 * The opt-in hand-off of the sync pipeline's VOD STRM phases to the Rust worker. The Rust
 * side's files, mappings and finish are checked against the PHP jobs by the recorded parity runs.
 */

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->run = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::VodStrm->value, SyncRunPhase::VodStrmPostProbe->value, SyncRunPhase::SeriesStrm->value, SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => [],
        'context' => ['playlist_id' => $this->playlist->id],
        'finished_at' => null,
    ]);
});

it('sends the settings and proxy URL prefix the Rust worker needs', function () {
    $options = (new SyncVodStrmFiles(playlist: $this->playlist))->rustOptions(app(GeneralSettings::class));

    expect($options['playlist_id'])->toBe($this->playlist->id)
        ->and($options['user_id'])->toBe($this->user->id)
        ->and($options['proxy_url_prefix'])->toEndWith("/movie/{$this->user->name}/{$this->playlist->getInternalAuthPassword()}/")
        ->and($options['legacy_settings'])->toHaveKeys(['enabled', 'path_structure', 'generate_nfo'])
        ->and($options['legacy_settings'])->not->toHaveKey('sync_location');
});
