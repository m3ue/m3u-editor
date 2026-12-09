<?php

/**
 * Issue #1737: `dvr:enrich --all` promises to re-enrich completed recordings even when
 * already enriched, but previously sent any recording with nonempty metadata straight
 * to VOD integration regardless of --all, skipping the enrichment pipeline entirely.
 */

use App\Enums\DvrRecordingStatus;
use App\Models\DvrRecording;
use App\Models\DvrSetting;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Foundation\Testing\RefreshDatabase;

uses(RefreshDatabase::class);

beforeEach(function () {
    $this->user = User::factory()->create();
    $this->setting = DvrSetting::factory()->enabled()->for($this->user)->create([
        'enable_metadata_enrichment' => true,
    ]);
});

/**
 * The recordings handed to the Rust worker as this job (`dvr.enrich` or `dvr.integrate`).
 *
 * @return list<int>
 */
function enrichDvrRecordingsCommandPushed(string $job): array
{
    return collect(app(RustWorker::class)->pushed)->where('job', $job)->pluck('data.recording_id')->values()->all();
}

function makeEnrichedRecording(): DvrRecording
{
    return DvrRecording::factory()
        ->for(test()->setting, 'dvrSetting')
        ->for(test()->user)
        ->create([
            'status' => DvrRecordingStatus::Completed,
            'file_path' => 'recordings/already-enriched.mp4',
            'metadata' => ['title' => 'Existing Metadata'],
        ]);
}

it('re-enriches an already-enriched recording with --all', function () {
    $recording = makeEnrichedRecording();

    $this->artisan('dvr:enrich', ['--all' => true])->assertSuccessful();

    expect(enrichDvrRecordingsCommandPushed('dvr.enrich'))->toBe([$recording->id]);
    expect(enrichDvrRecordingsCommandPushed('dvr.integrate'))->toBe([]);
});

it('skips enrichment for an already-enriched recording targeted by --id', function () {
    $recording = makeEnrichedRecording();

    $this->artisan('dvr:enrich', ['--id' => $recording->id])->assertSuccessful();

    expect(enrichDvrRecordingsCommandPushed('dvr.enrich'))->toBe([]);
    expect(enrichDvrRecordingsCommandPushed('dvr.integrate'))->toBe([$recording->id]);
});

it('still goes straight to integration with --integrate-only even when --all is also passed', function () {
    $recording = makeEnrichedRecording();

    $this->artisan('dvr:enrich', ['--all' => true, '--integrate-only' => true])->assertSuccessful();

    expect(enrichDvrRecordingsCommandPushed('dvr.enrich'))->toBe([]);
    expect(enrichDvrRecordingsCommandPushed('dvr.integrate'))->toBe([$recording->id]);
});

it('re-enriches a recording missing metadata by default without --all', function () {
    $recording = DvrRecording::factory()
        ->for($this->setting, 'dvrSetting')
        ->for($this->user)
        ->create([
            'status' => DvrRecordingStatus::Completed,
            'file_path' => 'recordings/missing-metadata.mp4',
            'metadata' => null,
        ]);

    $this->artisan('dvr:enrich')->assertSuccessful();

    expect(enrichDvrRecordingsCommandPushed('dvr.enrich'))->toBe([$recording->id]);
});
