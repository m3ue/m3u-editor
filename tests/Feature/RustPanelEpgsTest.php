<?php

/**
 * The EPG panel actions (App\Panel\Epgs\...), run in-process as the SQLite tests do: the Rust
 * app serves the same contract (rust-worker/src/http/handlers/panel/epgs.rs), held to it by the http
 * parity suite.
 */

use App\Enums\EpgSourceType;
use App\Enums\Status;
use App\Models\Epg;
use App\Models\User;
use App\Panel\Epgs\GenerateEpgCaches;
use App\Panel\Epgs\ProcessEpgs;
use App\Panel\Epgs\ResetEpgs;
use App\Panel\Epgs\RetrySchedulesDirectLogin;
use App\Services\RustWorker;
use Illuminate\Auth\Access\AuthorizationException;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Validation\ValidationException;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    $this->user = User::factory()->create();
    $this->epg = Epg::factory()->for($this->user)->createQuietly([
        'status' => Status::Failed, 'processing' => true, 'progress' => 42, 'sd_progress' => 10,
        'cache_progress' => 100, 'resync_attempt' => 2, 'synced' => now(), 'errors' => 'Boom',
    ]);
});

it('processes EPGs, skipping SchedulesDirect ones while SchedulesDirect is off', function () {
    config(['services.schedules_direct.enabled' => false]);
    $schedulesDirect = Epg::factory()->for($this->user)->createQuietly(['source_type' => EpgSourceType::SCHEDULES_DIRECT]);

    expect(ProcessEpgs::run(['ids' => [$this->epg->id, $schedulesDirect->id]], $this->user))->toBe(['processing' => [$this->epg->id]])
        ->and($this->epg->refresh()->only(['status', 'progress', 'sd_progress', 'cache_progress', 'resync_attempt']))
        ->toEqual(['status' => Status::Processing, 'progress' => 0, 'sd_progress' => 0, 'cache_progress' => 0, 'resync_attempt' => 0])
        ->and(fn () => ProcessEpgs::run(['ids' => [Epg::factory()->createQuietly()->id]], $this->user))->toThrow(AuthorizationException::class)
        ->and(fn () => ProcessEpgs::run(['ids' => []], $this->user))->toThrow(ValidationException::class);
    expect(app(RustWorker::class)->pushedData('epg.process-import'))->toHaveCount(1);
});

it('generates caches and resets sync status', function () {
    expect(GenerateEpgCaches::run(['ids' => [$this->epg->id]], $this->user))->toBe(['caching' => [$this->epg->id]])
        ->and($this->epg->refresh()->only(['status', 'cache_progress']))->toEqual(['status' => Status::Processing, 'cache_progress' => 0]);
    expect(app(RustWorker::class)->pushedData('epg.start-cache'))->toBe([['uuid' => $this->epg->uuid, 'notify' => true]]);

    expect(ResetEpgs::run(['ids' => [$this->epg->id]], $this->user))->toBe(['reset' => [$this->epg->id]])
        ->and($this->epg->refresh()->only(['status', 'processing', 'progress', 'synced', 'errors', 'resync_attempt']))
        ->toEqual(['status' => Status::Pending, 'processing' => false, 'progress' => 0, 'synced' => null, 'errors' => null, 'resync_attempt' => 0]);
});

it('clears the login block across the SchedulesDirect account, then processes the EPG', function () {
    $blocked = ['source_type' => EpgSourceType::SCHEDULES_DIRECT, 'sd_auth_blocked_code' => 4003, 'sd_auth_blocked_message' => 'Invalid'];
    $epg = Epg::factory()->for($this->user)->createQuietly([...$blocked, 'sd_username' => 'Panel.User']);
    $twin = Epg::factory()->for($this->user)->createQuietly([...$blocked, 'sd_username' => ' panel.user ']);
    $other = Epg::factory()->for($this->user)->createQuietly([...$blocked, 'sd_username' => 'someone.else']);

    expect(RetrySchedulesDirectLogin::run(['id' => $epg->id], $this->user))->toBe(['processing' => [$epg->id]])
        ->and($epg->refresh()->sd_auth_blocked_code)->toBeNull()
        ->and($epg->status)->toBe(Status::Processing)
        ->and($twin->refresh()->sd_auth_blocked_code)->toBeNull()
        ->and($other->refresh()->sd_auth_blocked_code)->toBe(4003);
    $pushed = app(RustWorker::class)->pushedData('epg.process-import');
    expect($pushed)->toHaveCount(1)
        ->and($pushed[0]['epg_id'])->toBe($epg->id)
        ->and($pushed[0]['force'])->toBeTrue();
});
