<?php

namespace App\Jobs;

use Illuminate\Support\Facades\Http;
use Spatie\DiscordAlerts\Jobs\SendToDiscordChannelJob;

/**
 * Sends a Discord alert and fails when the webhook doesn't accept it. The
 * package's own job never checks the response, so a rejected alert counted as
 * sent. Only text is sent: the editor's alerts have no embeds or attachments.
 */
class SendDiscordAlert extends SendToDiscordChannelJob
{
    public function handle(): void
    {
        Http::post($this->webhookUrl, [
            'content' => $this->text,
            'tts' => $this->tts,
        ])->throw();
    }
}
