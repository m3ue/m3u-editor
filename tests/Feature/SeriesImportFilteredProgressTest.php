<?php

/**
 * The series progress of an import whose series ran. The Rust worker's import computes the
 * progress from the filtered categories as it goes (the import-options parity suite);
 * ProcessM3uImportComplete::markCompleted() then marks it complete.
 */

use App\Jobs\ProcessM3uImportComplete;
use App\Models\Playlist;
use App\Models\User;
use Carbon\Carbon;
use Illuminate\Support\Facades\Bus;

it('marks series progress complete when the series import finishes', function () {
    Bus::fake();
    $user = User::factory()->create();
    $playlist = Playlist::withoutEvents(fn (): Playlist => Playlist::factory()->for($user)->create([
        'series_progress' => 59,
    ]));

    (new ProcessM3uImportComplete(
        userId: $user->id,
        playlistId: $playlist->id,
        batchNo: 'series-progress-batch',
        start: Carbon::now()->subMinute(),
        runningLiveImport: false,
        runningVodImport: false,
        runningSeriesImport: true,
    ))->markCompleted($playlist->fresh(), 1.0);

    expect($playlist->fresh()->series_progress)->toEqual(100);
});
