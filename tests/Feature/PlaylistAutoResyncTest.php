<?php

/**
 * Auto resync for failed playlist syncs.
 *
 * A failed sync is retried every "Failed sync retry cooldown" minutes (Settings > Sync Options,
 * overridable with FAILED_RETRY_COOLDOWN_MINUTES) up to the playlist's max retry attempts,
 * then waits for the next scheduled sync, which starts a fresh set of attempts. Invalidated
 * syncs skip the retry loop entirely and wait for the next scheduled sync.
 */

use App\Enums\Status;
use App\Filament\Clusters\Settings\Pages\ManageSyncSettings;
use App\Filament\Resources\Playlists\Pages\EditPlaylist;
use App\Filament\Resources\Playlists\Pages\ListPlaylists;
use App\Models\Epg;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use App\Settings\GeneralSettings;
use Carbon\Carbon;
use Filament\Actions\Testing\TestAction;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Queue;
use Livewire\Livewire;

beforeEach(function () {
    config([
        'dev.disable_sync_logs' => true,
        'dev.failed_retry_cooldown_minutes' => null,
    ]);

    Carbon::setTestNow(Carbon::parse('2026-09-30 10:00:00'));

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'status' => Status::Failed,
        'sync_interval' => '0 0 * * *',
        'synced' => now()->subMinutes(20),
        'auto_sync' => true,
        'is_network_playlist' => false,
        'auto_resync_on_failure' => true,
        'auto_resync_retries' => 3,
        'resync_attempt' => 0,
    ]));
});

afterEach(function () {
    Carbon::setTestNow();
});

/**
 * Backdate updated_at, which the failed-retry cooldown is measured from.
 */
function backdateAutoResyncRecord(Model $record, int $minutes): void
{
    DB::table($record->getTable())->where('id', $record->id)->update(['updated_at' => now()->subMinutes($minutes)]);
}

/**
 * The playlist imports queued for the Rust worker so far.
 *
 * @return list<array<string, mixed>>
 */
function autoResyncImports(): array
{
    return app(RustWorker::class)->pushedData('playlist.import');
}

describe('Failed sync retry cooldown', function () {
    it('defaults to 15 minutes', function () {
        expect(app(GeneralSettings::class)->failedRetryCooldownMinutes())->toBe(15);
    });

    it('uses the Sync Options setting', function () {
        $settings = app(GeneralSettings::class);
        $settings->failed_retry_cooldown_minutes = 30;
        $settings->save();

        expect(app(GeneralSettings::class)->failedRetryCooldownMinutes())->toBe(30);
    });

    it('lets the environment variable override the setting', function () {
        $settings = app(GeneralSettings::class);
        $settings->failed_retry_cooldown_minutes = 30;
        $settings->save();
        config(['dev.failed_retry_cooldown_minutes' => '5']);

        expect(app(GeneralSettings::class)->failedRetryCooldownMinutes())->toBe(5);
    });

    it('saves from the Sync Options page', function () {
        $this->actingAs(User::factory()->admin()->create());

        Livewire::test(ManageSyncSettings::class)
            ->fillForm(['failed_retry_cooldown_minutes' => 45])
            ->call('save')
            ->assertHasNoFormErrors();

        expect(app(GeneralSettings::class)->failed_retry_cooldown_minutes)->toBe(45);
    });

    it('also gates failed EPG retries', function () {
        Queue::fake();
        $settings = app(GeneralSettings::class);
        $settings->failed_retry_cooldown_minutes = 30;
        $settings->save();

        $epg = Epg::withoutEvents(fn () => Epg::factory()->for($this->user)->create([
            'status' => Status::Failed,
            'auto_sync' => true,
            'sync_interval' => '0 0 * * *',
        ]));
        backdateAutoResyncRecord($epg, 20);

        $this->artisan('app:refresh-epg')->assertSuccessful();
        expect(app(RustWorker::class)->pushedData('epg.process-import'))->toBeEmpty();

        backdateAutoResyncRecord($epg, 40);

        $this->artisan('app:refresh-epg')->assertSuccessful();
        expect(app(RustWorker::class)->pushedData('epg.process-import'))->toHaveCount(1);
    });
});

describe('RefreshPlaylist auto resync', function () {
    beforeEach(function () {
        Queue::fake();
    });

    it('holds a failed playlist until the cooldown passes', function () {
        backdateAutoResyncRecord($this->playlist, 5);

        $this->artisan('app:refresh-playlist')->assertSuccessful();

        expect(autoResyncImports())->toBe([]);
        expect($this->playlist->fresh()->resync_attempt)->toBe(0);
    });

    it('retries a failed playlist once the cooldown passes and counts the attempt', function () {
        backdateAutoResyncRecord($this->playlist, 20);

        $this->artisan('app:refresh-playlist')->assertSuccessful();

        expect(array_column(autoResyncImports(), 'force'))->toBe([true]);
        expect($this->playlist->fresh()->resync_attempt)->toBe(1);
    });

    it('waits for the next scheduled sync once retries are used up, then starts over', function () {
        $this->playlist->update(['resync_attempt' => 3]);
        backdateAutoResyncRecord($this->playlist, 20);

        $this->artisan('app:refresh-playlist')->assertSuccessful();
        expect(autoResyncImports())->toBe([]);

        Carbon::setTestNow(Carbon::parse('2026-10-01 00:00:00'));

        $this->artisan('app:refresh-playlist')->assertSuccessful();

        expect(array_column(autoResyncImports(), 'force'))->toBe([true]);
        expect($this->playlist->fresh()->resync_attempt)->toBe(0);
    });

    it('waits for the next scheduled sync when auto resync is disabled', function () {
        $this->playlist->update(['auto_resync_on_failure' => false]);
        backdateAutoResyncRecord($this->playlist, 20);

        $this->artisan('app:refresh-playlist')->assertSuccessful();

        expect(autoResyncImports())->toBe([]);
    });

    it('follows the regular schedule for playlists that did not fail', function () {
        $this->playlist->update(['status' => Status::Completed]);

        $this->artisan('app:refresh-playlist')->assertSuccessful();
        expect(autoResyncImports())->toBe([]);

        Carbon::setTestNow(Carbon::parse('2026-10-01 00:00:00'));

        $this->artisan('app:refresh-playlist')->assertSuccessful();
        expect(array_column(autoResyncImports(), 'force'))->toBe([false]);
    });
});

describe('Manual sync', function () {
    beforeEach(function () {
        Queue::fake();
        $this->playlist->update(['resync_attempt' => 3]);
        $this->actingAs($this->user);
    });

    it('resets the attempt counter from the playlist page action', function () {
        Livewire::test(EditPlaylist::class, ['record' => $this->playlist->id])
            ->callAction('process');

        expect($this->playlist->fresh()->resync_attempt)->toBe(0);
        expect(autoResyncImports())->toHaveCount(1);
    });

    it('resets the attempt counter from the bulk action', function () {
        Livewire::test(ListPlaylists::class)
            ->selectTableRecords([$this->playlist])
            ->callAction(TestAction::make('process')->table()->bulk());

        expect($this->playlist->fresh()->resync_attempt)->toBe(0);
        expect(autoResyncImports())->toHaveCount(1);
    });
});

describe('Playlist::nextSyncForInterval', function () {
    it('treats the legacy 24hr interval as midnight', function () {
        expect(Playlist::nextSyncForInterval('24hr')->toDateTimeString())->toBe('2026-10-01 00:00:00');
    });

    it('returns null for a missing or invalid interval', function () {
        expect(Playlist::nextSyncForInterval(null))->toBeNull()
            ->and(Playlist::nextSyncForInterval('not a cron'))->toBeNull();
    });
});
