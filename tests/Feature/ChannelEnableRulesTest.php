<?php

/**
 * Tests for the per-playlist auto enable/disable rules (issue #1199).
 *
 * Rules are re-evaluated against every non-custom channel on each sync:
 * rules run in order, the last matching rule wins, and channels matching
 * no rule keep their current enabled state.
 */

use App\Enums\SyncRunPhase;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\User;
use App\Services\SyncPipelineService;
use App\Settings\GeneralSettings;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Event;
use Illuminate\Support\Facades\Notification;

uses(RefreshDatabase::class);

beforeEach(function () {
    Notification::fake();

    $this->user = User::factory()->create();
});

function makeEnableRulesPlaylist(User $user, array $rules): Playlist
{
    return Playlist::factory()->for($user)->createQuietly([
        'channel_enable_rules' => $rules,
    ]);
}

function makeEnableRulesChannel(Playlist $playlist, string $title, bool $enabled, array $attrs = []): Channel
{
    return Channel::factory()->create([
        'playlist_id' => $playlist->id,
        'user_id' => $playlist->user_id,
        'group_id' => null,
        'title' => $title,
        'enabled' => $enabled,
        'is_vod' => false,
        'is_custom' => false,
        ...$attrs,
    ]);
}

// ── Pipeline integration ─────────────────────────────────────────────────────

it('includes the ChannelEnableRules phase after FindReplace when rules are enabled', function () {
    Bus::fake();
    Event::fake();

    $mock = Mockery::mock(GeneralSettings::class);
    $mock->tmdb_auto_lookup_on_import = false;
    $mock->tmdb_auto_lookup_all_new = 'enabled';
    app()->instance(GeneralSettings::class, $mock);

    $playlist = Playlist::factory()->for($this->user)->createQuietly([
        'find_replace_rules' => [['enabled' => true, 'find_replace' => 'HD', 'replace_with' => '']],
        'channel_enable_rules' => [
            ['enabled' => true, 'name' => 'No event', 'target' => 'channels', 'column' => 'title', 'action' => 'disable', 'pattern' => 'NO EVENT'],
        ],
    ]);

    $run = app(SyncPipelineService::class)->buildPipeline($playlist, app(GeneralSettings::class));

    $findReplacePos = array_search(SyncRunPhase::FindReplace->value, $run->phases);
    $enableRulesPos = array_search(SyncRunPhase::ChannelEnableRules->value, $run->phases);

    expect($findReplacePos)->not->toBeFalse()
        ->and($enableRulesPos)->not->toBeFalse()
        ->and($findReplacePos)->toBeLessThan($enableRulesPos);
});

it('omits the ChannelEnableRules phase when no rules are enabled', function () {
    Bus::fake();
    Event::fake();

    $mock = Mockery::mock(GeneralSettings::class);
    $mock->tmdb_auto_lookup_on_import = false;
    $mock->tmdb_auto_lookup_all_new = 'enabled';
    app()->instance(GeneralSettings::class, $mock);

    $playlist = Playlist::factory()->for($this->user)->createQuietly([
        'channel_enable_rules' => [
            ['enabled' => false, 'name' => 'Off', 'target' => 'channels', 'column' => 'title', 'action' => 'disable', 'pattern' => 'NO EVENT'],
        ],
    ]);

    $run = app(SyncPipelineService::class)->buildPipeline($playlist, app(GeneralSettings::class));

    expect($run->phases)->not->toContain(SyncRunPhase::ChannelEnableRules->value);
});
