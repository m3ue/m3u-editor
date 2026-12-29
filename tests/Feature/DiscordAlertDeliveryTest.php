<?php

/**
 * A Discord alert counts as sent only when the webhook accepts it (#2003).
 */

use App\Filament\Clusters\Settings\Pages\ManageAlertSettings;
use App\Jobs\SendDiscordAlert;
use App\Models\User;
use App\Services\AlertService;
use App\Settings\GeneralSettings;
use Filament\Actions\Testing\TestAction;
use Illuminate\Http\Client\RequestException;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Queue;
use Livewire\Livewire;

beforeEach(function () {
    Http::preventStrayRequests();
    $this->actingAs(User::factory()->admin()->create());
});

it('reports what the webhook answered to the test alert', function (int $status, string $title) {
    Http::fake(['discord.test/*' => Http::response(['ok' => false], $status)]);

    Livewire::test(ManageAlertSettings::class)
        ->fillForm([
            'discord_alerts_enabled' => true,
            'discord_webhook_url' => 'https://discord.test/webhook',
        ])
        ->callAction(TestAction::make('test_discord_alert')->schemaComponent())
        ->assertNotified(__($title));

    Http::assertSentCount(1);
})->with([
    'accepted' => [204, 'Test Alert Sent'],
    'rejected' => [503, 'Failed to Send Alert'],
]);

it('sends alerts with the job that fails on a rejected request', function () {
    Queue::fake();
    $settings = app(GeneralSettings::class);
    $settings->discord_alerts_enabled = true;
    $settings->discord_webhook_url = 'https://discord.test/webhook';
    $settings->save();

    app(AlertService::class)->send('Playlist sync failed');

    Queue::assertPushed(SendDiscordAlert::class, fn (SendDiscordAlert $job): bool => $job->text === 'Playlist sync failed'
        && $job->webhookUrl === 'https://discord.test/webhook');

    Http::fake(['discord.test/*' => Http::response(status: 503)]);
    expect(fn () => (new SendDiscordAlert('Playlist sync failed', 'https://discord.test/webhook'))->handle())
        ->toThrow(RequestException::class);
});
