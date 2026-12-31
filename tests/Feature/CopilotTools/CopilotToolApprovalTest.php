<?php

use App\Filament\CopilotTools\DvrOverviewTool;
use App\Filament\CopilotTools\DvrScheduleTool;
use App\Filament\CopilotTools\EpgMappingApplyTool;
use App\Filament\CopilotTools\ExecuteDatabaseQueryTool;
use App\Filament\CopilotTools\NetworkContentBulkAddTool;
use App\Filament\CopilotTools\NetworkContentPinTool;
use App\Models\User;
use EslamRedaDiv\FilamentCopilot\Agent\CopilotAgent;
use EslamRedaDiv\FilamentCopilot\FilamentCopilotPlugin;
use Filament\Facades\Filament;
use Laravel\Ai\Approvals\Approval;
use Laravel\Ai\Contracts\Approvable;
use Laravel\Ai\Responses\Data\ToolCall;
use Laravel\Ai\Tools\Request;

it('lets database select queries run without approval', function (string $action): void {
    $approval = (new ExecuteDatabaseQueryTool)->shouldRequestApproval(new Request(['table' => 'channels', 'action' => $action]));

    expect($approval)->toBeNull();
})->with(['select', 'SELECT']);

it('asks for approval before a database query changes records', function (string $action): void {
    $approval = (new ExecuteDatabaseQueryTool)->shouldRequestApproval(new Request(['table' => 'channels', 'action' => $action]));

    expect($approval)->toBeInstanceOf(Approval::class)
        ->and($approval->reason)->toBe(__('This query changes records in your database.'));
})->with(['update', 'delete', 'truncate']);

it('asks for approval before a write tool runs', function (string $toolClass, string $reason): void {
    $approval = app($toolClass)->shouldRequestApproval(new Request([]));

    expect($approval)->toBeInstanceOf(Approval::class)
        ->and($approval->reason)->toBe(__($reason));
})->with([
    [EpgMappingApplyTool::class, 'This applies EPG mappings to your channels.'],
    [NetworkContentBulkAddTool::class, 'This adds content to a network playlist.'],
    [NetworkContentPinTool::class, 'This changes when content airs in a network schedule.'],
]);

it('leaves read-only tools ungated', function (): void {
    expect(app(DvrOverviewTool::class))->not->toBeInstanceOf(Approvable::class);
});

it('lets questions about the guide and the DVR settings run without approval', function (array $arguments): void {
    expect(app(DvrScheduleTool::class)->shouldRequestApproval(new Request($arguments)))->toBeNull();
})->with([
    [['action' => 'now_playing', 'channel' => 'News']],
    [['action' => 'search', 'query' => 'News', 'dvr_setting_id' => 1]],
    [['action' => 'around', 'query' => 'News']],
    [['action' => 'channel_schedule', 'channel' => 'News']],
    [['action' => 'schedule_once', 'programme_id' => 1]],
    [['action' => 'schedule_series', 'title' => 'News']],
    [[]],
]);

it('asks for approval before the DVR records or stops recording', function (array $arguments, string $reason): void {
    $approval = app(DvrScheduleTool::class)->shouldRequestApproval(new Request($arguments));

    expect($approval)->toBeInstanceOf(Approval::class)
        ->and($approval->reason)->toBe(__($reason));
})->with([
    [['action' => 'schedule_once', 'programme_id' => 1, 'dvr_setting_id' => 1], 'This schedules a DVR recording.'],
    [['action' => ' Remind ', 'programme_id' => 1, 'dvr_setting_id' => '1'], 'This schedules a DVR recording.'],
    [['action' => 'schedule_series', 'title' => 'News', 'dvr_setting_id' => 1], 'This records a series whenever it airs.'],
    [['action' => 'delete_rule', 'rule_id' => 1], 'This deletes a DVR recording rule.'],
]);

it('pauses the copilot agent for approval instead of applying EPG mappings', function (): void {
    // AdminPanelProvider skips the Copilot plugin under test, but the agent's
    // context builder reads the panel's plugin.
    Filament::getPanel('admin')->plugin(FilamentCopilotPlugin::make()->provider('openai'));

    CopilotAgent::fake([
        new ToolCall('call_apply', 'EpgMappingApplyTool', ['epg_id' => 1, 'mappings' => '[]']),
    ]);

    $response = app(CopilotAgent::class)
        ->forPanel('admin')
        ->forUser(User::factory()->create())
        ->withTools([app(EpgMappingApplyTool::class)])
        ->prompt('Apply the exact matches.');

    expect($response->hasPendingApprovals())->toBeTrue()
        ->and($response->pendingApprovals->first()->tool)->toBe('EpgMappingApplyTool')
        ->and($response->pendingApprovals->first()->reason)->toBe(__('This applies EPG mappings to your channels.'))
        ->and($response->toolResults)->toBeEmpty();
});
