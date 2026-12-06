<?php

/*
|--------------------------------------------------------------------------
| Resource Language Lines
|--------------------------------------------------------------------------
| Model labels, plural model labels, column headers, action labels,
| form field labels and placeholders used across Filament resources.
| Run `php artisan app:extract-translations` to populate from source.
*/

return [

    'scrubber' => [
        'enable_live_hint' => 'Channels found healthy can be made visible again. Disabled backups remain hidden when failover protection is enabled.',
        'enable_live_help' => 'Re-enable working channels checked by this scan. Keep this off when auto-merge manages which primary is visible.',
        'reset_recovery' => 'Reset recovery retries',
        'reset_recovery_help' => 'Stop retrying channels retained from failed checks. Enabled channels and linked failovers will still be checked. Use this after intentionally retiring streams.',
        'scan_in_use' => 'Scan enabled channels and failovers',
        'scan_in_use_help' => 'Check enabled channels and native failovers in this playlist, including disabled backups. Failed streams stay in this scrubber’s recovery retry list until enabled again or the list is reset. Unrelated disabled channels are skipped.',
    ],

    'models' => [
        'channel' => 'Channel',
        'media_server' => 'Media Server',
        'network' => 'Network',
        'stream_file_setting' => 'Stream File Setting',
    ],

    'plural_models' => [
        'live_channels' => 'Live Channels',
        'media_servers' => 'Media Servers',
        'networks' => 'Networks',
        'stream_file_settings' => 'Stream File Settings',
        'vod_channels' => 'VOD Channels',
    ],

];
