<?php

use App\Jobs\SendDiscordAlert;

return [
    /*
     * The job that sends the message to Discord. The other options keep the
     * package's defaults.
     */
    'job' => SendDiscordAlert::class,
];
