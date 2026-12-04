<?php

/**
 * A channel id of the literal string "0" is a valid, nonempty XMLTV identifier (the DTD only
 * requires a nonempty CDATA value), but several `if ($channelId)` / `! $channelId` guards treat
 * it as empty under PHP truthiness. This drives the EpgCacheService single-pass cache writer to
 * confirm programme id "0" survives it (the channel import is covered by the epg-import parity
 * suite).
 */

use App\Models\Channel;
use App\Models\Epg;
use App\Models\EpgChannel;
use App\Models\Playlist;
use App\Models\User;
use App\Services\EpgCacheService;
use Illuminate\Support\Facades\Storage;
use Tests\Support\PhpEpgCacheBuilder;

it('caches a programme whose xmltv channel id is the literal string "0"', function () {
    Storage::fake('local');

    $user = User::factory()->create();
    $playlist = Playlist::factory()->for($user)->create(['dummy_epg' => false]);
    $epg = Epg::factory()->for($user)->create(['url' => 'https://example.com/zero.xml']);

    $epgChannel = EpgChannel::factory()->for($user)->for($epg)->create([
        'channel_id' => '0',
        'display_name' => 'Numeric channel',
    ]);
    Channel::factory()->for($user)->for($playlist)->create([
        'enabled' => true,
        'is_vod' => false,
        'epg_channel_id' => $epgChannel->id,
    ]);

    $xml = <<<'XML'
<?xml version="1.0" encoding="UTF-8"?>
<tv>
  <channel id="0"><display-name>Numeric channel</display-name></channel>
  <programme channel="0" start="20261022120000 +0000" stop="20261022130000 +0000"><title>Numeric programme</title></programme>
</tv>
XML;
    Storage::disk('local')->put($epg->file_path, gzencode($xml));

    expect(app(PhpEpgCacheBuilder::class)->cacheEpgData($epg))->toBeTrue();

    $programmes = app(EpgCacheService::class)->getCachedProgrammes($epg, '2026-10-22', ['0']);

    expect($programmes['0'] ?? [])->toHaveCount(1)
        ->and($programmes['0'][0]['title'])->toBe('Numeric programme');
});
