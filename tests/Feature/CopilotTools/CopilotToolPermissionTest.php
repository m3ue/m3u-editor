<?php

/**
 * The Copilot's tools do no more for a user than the pages their permissions open.
 */

use App\Filament\CopilotTools\DvrOverviewTool;
use App\Filament\CopilotTools\DvrScheduleTool;
use App\Filament\CopilotTools\ExecuteDatabaseQueryTool;
use App\Filament\CopilotTools\NetworkContentBulkAddTool;
use App\Filament\CopilotTools\NetworkContentPinTool;
use App\Models\DvrRecordingRule;
use App\Models\DvrSetting;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Queue;
use Laravel\Ai\Tools\Request;

uses(RefreshDatabase::class);

beforeEach(function () {
    Queue::fake();
    $this->user = User::factory()->create(['permissions' => ['use_ai_copilot']]);
    $this->setting = DvrSetting::factory()->enabled()->for($this->user)
        ->for(Playlist::factory()->for($this->user))->create();
    $this->actingAs($this->user);
});

function copilotAnswer(string $tool, array $arguments): string
{
    return (string) app($tool)->handle(new Request($arguments));
}

it('refuses what the pages would', function (string $tool, array $arguments) {
    expect(copilotAnswer($tool, $arguments))->toContain('permission');
})->with([
    'recording once' => [DvrScheduleTool::class, ['action' => 'schedule_once', 'programme_id' => 1]],
    'a reminder' => [DvrScheduleTool::class, ['action' => 'remind', 'programme_id' => 1]],
    'a series' => [DvrScheduleTool::class, ['action' => 'schedule_series', 'title' => 'New']],
    'deleting a rule' => [DvrScheduleTool::class, ['action' => 'delete_rule', 'rule_id' => 1]],
    'the overview' => [DvrOverviewTool::class, ['view' => 'status']],
    'adding to a network' => [NetworkContentBulkAddTool::class, ['network_id' => 1, 'channel_ids' => [1]]],
    'pinning in a network' => [NetworkContentPinTool::class, ['network_content_id' => 1]],
    'recordings' => [ExecuteDatabaseQueryTool::class, ['table' => 'dvr_recordings', 'action' => 'select']],
    'integrations' => [ExecuteDatabaseQueryTool::class, ['table' => 'arr_integrations', 'action' => 'select']],
    'watch history' => [ExecuteDatabaseQueryTool::class, ['table' => 'stream_watch_sessions', 'action' => 'select']],
]);

it('answers about the guide without the DVR permission', function () {
    expect(copilotAnswer(DvrScheduleTool::class, ['action' => 'search', 'query' => 'News']))
        ->not->toContain('permission');
});

it('records for a user who may use the DVR', function () {
    $this->user->update(['permissions' => ['use_ai_copilot', 'use_dvr']]);

    copilotAnswer(DvrScheduleTool::class, [
        'action' => 'schedule_series', 'title' => 'New', 'dvr_setting_id' => $this->setting->id,
    ]);

    expect(DvrRecordingRule::where('series_title', 'New')->exists())->toBeTrue();
});
