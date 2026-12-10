<?php

use App\Enums\EpgSourceType;
use App\Models\Epg;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Storage;

uses(RefreshDatabase::class);

/**
 * The SchedulesDirect source-data cache the Rust worker's sync keeps in the EPG's folder
 * (rust-worker/tests/schedules_direct_sync.rs covers the sync and its change detection).
 */
it('is deleted with its EPG', function () {
    Storage::fake('local');
    $epg = Epg::factory()->create([
        'user_id' => User::factory()->create()->id,
        'source_type' => EpgSourceType::SCHEDULES_DIRECT,
    ]);
    Storage::disk('local')->put("{$epg->folder_path}/schedules-direct.sqlite", 'cache');
    $path = Storage::disk('local')->path("{$epg->folder_path}/schedules-direct.sqlite");

    $epg->delete();

    expect($path)->not->toBeFile();
});
