<?php

/**
 * The scrubber suite: a Channel Scrubber run over the parity provider's live streams (which
 * answer by index: playing, 404, 500, redirected, redirect loop, too slow), as the worker's
 * channel-scrubber:run (its start, checks and finish). PHP's side is the goldens recorded
 * before ProcessChannelScrubber and its completion moved to the worker.
 *
 * Usage: DB_DATABASE=<copy> php scrubber.php setup <playlist_id> <variant>   (prints the scrubber id)
 *
 * Variants: http (parallel checks, one chunk at a time), http-throttled (one check at a time
 * under the provider throttle, chunks in parallel), ffprobe, http-loose (live channels not
 * re-enabled, failovers unprotected, a title longer than the log's column) and empty (no
 * channels to scan, in parallel).
 */

use App\Models\ChannelScrubber;
use App\Models\Playlist;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];

if ($mode === 'setup') {
    $playlist = Playlist::findOrFail((int) $argv[2]);
    $variant = $argv[3];
    $id = $playlist->id;

    // The scan covers the live channels left: the first 600 by id (120 for ffprobe), a quarter
    // of them disabled, a few without a URL, some failover-protected
    $keep = match ($variant) {
        'ffprobe' => 120,
        'empty' => 0,
        default => 600,
    };
    DB::statement("delete from channels where playlist_id = {$id} and not is_vod and id not in (select id from channels where playlist_id = {$id} and not is_vod order by id limit {$keep})");
    DB::statement("update channels set enabled = id % 4 <> 0, last_scrubber_live = null, last_scrubbed_at = null where playlist_id = {$id}");
    DB::statement("update channels set url_custom = '', url = '' where playlist_id = {$id} and id % 97 = 0");
    if ($variant === 'http-loose') {
        DB::statement("update channels set title = repeat('Long title ', 40) || id where playlist_id = {$id} and id % 50 = 3");
    }
    DB::table('channel_failovers')->delete();
    $ids = DB::table('channels')->where('playlist_id', $id)->where('is_vod', false)->orderBy('id')->pluck('id');
    foreach ($ids->filter(fn (int $channelId): bool => $channelId % 7 === 0)->values() as $index => $failoverId) {
        DB::table('channel_failovers')->insert(['user_id' => $playlist->user_id, 'channel_id' => $ids[$index], 'channel_failover_id' => $failoverId, 'sort' => 1]);
    }

    // The provider throttle (written to the settings table: the parity base's settings lack
    // properties a GeneralSettings::save() would require)
    foreach (['enable_provider_request_delay' => $variant === 'http-throttled', 'provider_request_delay_ms' => 0, 'provider_max_concurrent_requests' => 3] as $name => $value) {
        DB::table('settings')->updateOrInsert(['group' => 'general', 'name' => $name], ['payload' => json_encode($value), 'locked' => false]);
    }

    $scrubber = ChannelScrubber::withoutEvents(fn () => ChannelScrubber::create([
        'name' => "Parity {$variant}",
        'user_id' => $playlist->user_id,
        'playlist_id' => $id,
        'check_method' => $variant === 'ffprobe' ? 'ffprobe' : 'http',
        'probe_timeout' => 1,
        'scan_all' => true,
        'use_batching' => in_array($variant, ['http-throttled', 'empty'], true),
        'disable_dead' => $variant !== 'ffprobe',
        'enable_live' => $variant !== 'http-loose',
        'protect_failover_channels' => $variant !== 'http-loose',
    ]));

    echo $scrubber->id, "\n";
}
