<?php

/**
 * The epg-cache suite: GenerateEpgCache's cache build (EpgCacheService::cacheEpgData(): the
 * XMLTV parse into channels.json and programmes.sqlite) and the DVR epg_programmes rows read
 * back from it (writeDvrProgrammes()), in PHP or by the Rust worker (`epg:cache`, then
 * `epg:populate-dvr`), case after case on one EPG.
 *
 * Usage: DB_DATABASE=<copy> php epg_cache.php setup
 *        DB_DATABASE=<copy> php epg_cache.php cases
 *        DB_DATABASE=<copy> php epg_cache.php now
 *        DB_DATABASE=<copy> php epg_cache.php write <case> <file>
 *        DB_DATABASE=<copy> php epg_cache.php php <file> <storage_root>
 *
 * The cases are the golden fixtures the Rust tests read (tests/Fixtures/epg-cache-parity and
 * epg-dvr-parity) and a generated guide around a pinned day (PARITY_EPG_NOW, the "now" of the
 * DVR window on both sides, so most of the guide falls in it) with
 * the XMLTV signals the PHP unit tests checked: episode-num systems (xmltv_ns, onscreen,
 * provider ids, blank and malformed values, zero), URLs (safe, javascript:, bare strings),
 * previously-shown, premiere, new, production years, minute-precision and negative-offset
 * times, poster/backdrop/still icons with geometry, credits, ratings, several categories,
 * duplicate programmes, the channel id "0" and non-ASCII text.
 */

use App\Models\Epg;
use App\Services\EpgCacheService;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];
// The generated guide and the DVR window sit around a pinned day, so goldens hold on any day
const PARITY_EPG_NOW = '2026-06-15T10:30:00+00:00';
$fixtures = dirname(__DIR__, 3).'/tests/Fixtures';

$cases = [
    'guide' => "{$fixtures}/epg-cache-parity/guide.xml",
    'batches' => "{$fixtures}/epg-cache-parity/batches.xml.gz",
    'dvr-fixture' => "{$fixtures}/epg-dvr-parity/guide.xml",
    'signals' => null,
];

if ($mode === 'now') {
    echo PARITY_EPG_NOW, "\n";

    return;
}

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

$epg = fn (): Epg => Epg::query()->where('name', 'Parity Cache EPG')->firstOrFail();

if ($mode === 'setup') {
    $user = DB::table('users')->orderBy('id')->value('id');
    $created = Epg::withoutEvents(fn () => Epg::factory()->create([
        'name' => 'Parity Cache EPG', 'user_id' => $user, 'url' => '/nonexistent/parity.xml', 'uploads' => null,
        'channel_count' => 0, 'programme_count' => 0,
    ]));
    echo "  setup: epg {$created->id}\n";

    return;
}

if ($mode === 'write') {
    $case = $argv[2];
    if ($cases[$case] !== null) {
        copy($cases[$case], $argv[3]);

        return;
    }

    $today = Carbon\Carbon::parse(PARITY_EPG_NOW)->setTimezone(config('app.timezone'))->startOfDay();
    $at = fn (int $days, int $hours, int $minutes = 0, string $offset = '+0000', bool $seconds = true): string => $today->copy()->addDays($days)->addHours($hours)->addMinutes($minutes)->format($seconds ? 'YmdHis' : 'YmdHi').' '.$offset;
    $lines = ['<?xml version="1.0" encoding="UTF-8"?>', '<tv generator-info-name="parity">'];
    foreach (['demo.channel' => 'Demo', '0' => 'Numeric', 'caf.test' => "Caf\u{e9} T\u{e9}l\u{e9}", 'art.test' => 'Artwork'] as $id => $name) {
        $lines[] = "<channel id=\"{$id}\"><display-name lang=\"en\">{$name}</display-name><display-name>{$name} Alt</display-name><icon src=\"http://icons.test/{$id}.png\"/></channel>";
    }
    $signals = [
        '<sub-title lang="de">Auf Streife</sub-title><desc>Test episode</desc><category>Movie</category><episode-num system="xmltv_ns">0.4.0/1</episode-num><episode-num system="onscreen">S01E05</episode-num><previously-shown /><premiere /><url system="imdb">https://www.imdb.com/title/tt0090390/</url><url system="tvdb">https://thetvdb.com/series/alf</url><date>2024</date>',
        '<episode-num system="xmltv_ns">1 . 4/10 .</episode-num><episode-num system="dd_progid">EP012345670089</episode-num><episode-num system="onscreen">S02E05</episode-num><episode-num system="provider.example/id">series-0</episode-num><episode-num>Unclassified 7</episode-num><episode-num system=" xmltv_ns ">0</episode-num><episode-num system="xmltv_ns">0</episode-num><episode-num system="xmltv_ns">1..2..3</episode-num><episode-num system="xmltv_ns">..</episode-num><episode-num system="onscreen">   </episode-num>',
        '<episode-num system="provider-counter">0</episode-num><episode-num system="xmltv_ns">0</episode-num>',
        '<url system="safe">https://www.imdb.com/title/tt0090390/</url><url system="bad-scheme">javascript:alert(1)</url><url system="not-a-url">not-a-url-at-all</url>',
        '',
        '<episode-num system="xmltv_ns">1.2.</episode-num><new />',
        '<episode-num system="onscreen">S02E05</episode-num><category lang="en">Drama</category><category lang="fr">Drame</category>',
        '<episode-num system="xmltv_ns">0.4.</episode-num><episode-num system="onscreen">S02E10</episode-num>',
        '<episode-num>2.7.</episode-num><rating system="MPAA"><value>PG-13</value></rating><star-rating><value>7/10</value></star-rating>',
        '<episode-num>S03E12</episode-num><credits><director>Dir A</director><actor role="Lead">Actor A</actor><actor>Actor B</actor></credits>',
        '<episode-num system="xmltv_ns">.5.</episode-num><desc lang="en">English</desc><desc lang="de">Deutsch</desc>',
        '<icon src="https://example.com/poster.jpg" type="poster" orient="P" width="500" height="750" size="3"/><icon src="https://example.com/backdrop.jpg" type="backdrop" width="1280" height="720"/><icon src="https://example.com/still.jpg" type="still" width="1920" height="1080"/>',
        '<image type="poster" size="2" orient="P" system="tmdb">https://example.com/img-poster.jpg</image><image type="backdrop">https://example.com/img-backdrop.jpg</image><icon src="javascript:alert(1)"/>',
    ];
    foreach (range(-3, 35) as $day) {
        foreach (['demo.channel', '0', 'caf.test', 'art.test'] as $index => $channel) {
            foreach ([0, 6, 23] as $hour) {
                $signal = $signals[($day + 3 + $index * 3 + $hour) % count($signals)];
                $lines[] = "<programme start=\"{$at($day, $hour)}\" stop=\"{$at($day, $hour + 1)}\" channel=\"{$channel}\"><title lang=\"de\">Show {$day}/{$hour} &amp; Caf\u{e9}</title>{$signal}</programme>";
            }
        }
        // Minute precision, a negative offset across midnight, a duplicate and an unknown channel
        $lines[] = "<programme start=\"{$at($day, 9, 0, '+0000', false)}\" stop=\"{$at($day, 9, 30, '+0000', false)}\" channel=\"demo.channel\"><title>Minute {$day}</title></programme>";
        $lines[] = "<programme start=\"{$at($day, 22, 30, '-0700')}\" stop=\"{$at($day, 23, 30, '-0700')}\" channel=\"caf.test\"><title>Late {$day}</title></programme>";
        $lines[] = "<programme start=\"{$at($day, 6)}\" stop=\"{$at($day, 7)}\" channel=\"demo.channel\"><title>Duplicate {$day}</title></programme>";
        $lines[] = "<programme start=\"{$at($day, 12)}\" stop=\"{$at($day, 13)}\" channel=\"unknown.test\"><title>Unknown {$day}</title></programme>";
    }
    $lines[] = '<programme start="garbage" stop="garbage" channel="demo.channel"><title>Bad time</title></programme>';
    $lines[] = "<programme start=\"{$at(1, 3)}\" channel=\"demo.channel\"><title>No stop</title></programme>";
    $lines[] = "<programme start=\"{$at(1, 4)}\" stop=\"{$at(1, 5)}\" channel=\"demo.channel\"></programme>";
    $lines[] = '</tv>';
    file_put_contents($argv[3], gzencode(implode("\n", $lines)));

    return;
}

if ($mode === 'php') {
    // The cache lands under the side's own storage root, then the DVR rows are read back from it
    Carbon\Carbon::setTestNow(PARITY_EPG_NOW);
    config(['filesystems.disks.local.root' => $argv[3]]);
    app('filesystem')->forgetDisk('local');
    $record = $epg();
    $record->updateQuietly(['url' => $argv[2]]);
    $service = app(EpgCacheService::class);
    $built = $service->cacheEpgData($record->fresh());
    (fn (Epg $epg) => $this->writeDvrProgrammes($epg))->call($service, $record->fresh());
    echo '  PHP cache '.($built ? 'built' : 'failed')."\n";
}
