<?php

/**
 * DVR Comskip (commercial detection): shouldRunComskip()'s tri-state resolution (the
 * rule's choice, else the setting's). Running comskip is the Rust app's
 * (`tests/dvr_comskip.rs` and `tests/dvr_post_process.rs` there).
 */

use App\Models\DvrRecording;
use App\Models\DvrRecordingRule;
use App\Models\DvrSetting;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Event;
use Illuminate\Support\Facades\Storage;

uses(RefreshDatabase::class);

function makeComskipRecording(
    array $recordingOverrides = [],
    array $settingOverrides = [],
    ?array $ruleOverrides = null,
): DvrRecording {
    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create();
    $setting = DvrSetting::factory()->enabled()->for($user)->for($playlist)->create(array_merge([
        'storage_disk' => 'dvr-test',
        'use_proxy' => false,
        'enable_comskip' => true,
    ], $settingOverrides));

    $rule = null;
    if ($ruleOverrides !== null) {
        $rule = DvrRecordingRule::factory()
            ->for($user)
            ->for($setting)
            ->create($ruleOverrides);
    }

    return DvrRecording::factory()
        ->for($user)
        ->for($setting)
        ->state(['dvr_recording_rule_id' => $rule?->id])
        ->completed()
        ->create($recordingOverrides);
}

beforeEach(function () {
    Storage::fake('dvr-test');
    Event::fake();
});

// ── shouldRunComskip() tri-state resolution ─────────────────────────────────

it('returns true when DvrSetting enable_comskip is true and rule has null', function () {
    $recording = makeComskipRecording(
        ['file_path' => 'library/2025/Show/Show - S01E01.ts'],
    );

    expect($recording->shouldRunComskip())->toBeTrue();
});

it('returns false when DvrSetting enable_comskip is false', function () {
    $recording = makeComskipRecording(
        ['file_path' => 'library/2025/Show/Show - S01E01.ts'],
        ['enable_comskip' => false],
    );

    expect($recording->shouldRunComskip())->toBeFalse();
});

it('rule enable_comskip=true overrides DvrSetting enable_comskip=false', function () {
    $recording = makeComskipRecording(
        ['file_path' => 'library/2025/Show/Show - S01E01.ts'],
        ['enable_comskip' => false],
        ['enable_comskip' => 1],
    );

    expect($recording->shouldRunComskip())->toBeTrue();
});

it('rule enable_comskip=false overrides DvrSetting enable_comskip=true', function () {
    $recording = makeComskipRecording(
        ['file_path' => 'library/2025/Show/Show - S01E01.ts'],
        ['enable_comskip' => true],
        ['enable_comskip' => 0],
    );

    expect($recording->shouldRunComskip())->toBeFalse();
});
