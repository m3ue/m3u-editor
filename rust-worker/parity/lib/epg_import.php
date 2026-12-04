<?php

/**
 * The epg-import suite: ProcessEpgImport's XMLTV channel import (the reader, its chunk jobs and
 * ProcessEpgImportComplete), case after case on one EPG, in PHP or by the Rust worker
 * (`epg:import`, finished as App\Jobs\RustWorker\EpgChannelsImported and
 * EpgChannelsImportFailed finish it).
 *
 * Usage: DB_DATABASE=<copy> php epg_import.php setup
 *        DB_DATABASE=<copy> php epg_import.php cases
 *        DB_DATABASE=<copy> php epg_import.php write <case> <file>
 *        DB_DATABASE=<copy> php epg_import.php prepare <case>
 *        DB_DATABASE=<copy> php epg_import.php php <file>
 *        DB_DATABASE=<copy> php epg_import.php rust-finish <worker_output>
 *
 * The feeds carry what the reader must handle: duplicate channel ids (kept with a :dup:N
 * source id), the channel id "0", an empty id, ids and names with surrounding whitespace,
 * several display-names, a display name past 500 characters, missing lang and icon, entities
 * and non-ASCII text, then a changed feed, an HTML error page, a truncated file, an empty
 * guide, a cut off file for an EPG without channels, and a feed past the 50,000 channel limit.
 */

use App\Jobs\ProcessEpgImport;
use App\Jobs\ProcessEpgImportChunk;
use App\Jobs\ProcessEpgImportComplete;
use App\Models\Epg;
use App\Services\SchedulesDirectService;
use Carbon\Carbon;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;

require __DIR__.'/bootstrap.php';

$mode = $argv[1];

$cases = [
    'base' => null,
    // The same feed: rows and source ids stay
    'again' => null,
    // Channels dropped, renamed, re-iconed and added
    'changed' => null,
    // An HTML error page in place of the guide: fails, the channels stay
    'html' => null,
    // Cut off partway through the programmes: fails, the channels stay
    'truncated' => null,
    // A guide without channels: fails, the channels stay
    'empty' => null,
    // The same cut off file for an EPG with no channels yet: imports what parsed
    'fresh-cut' => 'clear',
    // Past the channel limit: the first 50,000 import and the feed counts as complete
    'limit' => null,
];

if ($mode === 'cases') {
    echo implode(' ', array_keys($cases)), "\n";

    return;
}

$epg = fn (): Epg => Epg::query()->where('name', 'Parity EPG')->firstOrFail();

if ($mode === 'setup') {
    $user = DB::table('users')->orderBy('id')->value('id');
    $created = Epg::withoutEvents(fn () => Epg::factory()->create([
        'name' => 'Parity EPG', 'user_id' => $user, 'url' => '/nonexistent/parity.xml', 'uploads' => null,
        'auto_resync_on_failure' => false, 'auto_sync' => true,
    ]));
    echo "  setup: epg {$created->id}\n";

    return;
}

if ($mode === 'write') {
    $case = $argv[2];
    $lines = ['<?xml version="1.0" encoding="UTF-8"?>', '<tv generator-info-name="parity">'];
    $count = match ($case) {
        'changed' => 150,
        'limit' => 50010,
        default => 130,
    };
    foreach (range(1, $count) as $i) {
        if ($case === 'changed' && $i % 9 === 0) {
            continue;
        }
        $id = match (true) {
            $i % 40 === 0 => 'dup.test',
            $i === 7 => '0',
            $i === 11 => '',
            $i === 13 => '  spaced.test  ',
            default => "ch{$i}.test",
        };
        $name = $case === 'changed' && $i % 5 === 0 ? "Renamed {$i}" : "Channel {$i}";
        if ($i === 17) {
            $name = str_repeat('Long name ', 60).'end';
        } elseif ($i === 19) {
            $name = "  Caf\u{e9} &amp; T\u{e9}l\u{e9} {$i}  ";
        }
        $lang = $i % 6 === 0 ? '' : ' lang="'.($i % 4 === 0 ? 'fr' : 'en').'"';
        $channel = "<channel id=\"{$id}\"><display-name{$lang}>{$name}</display-name>";
        if ($i % 3 === 0) {
            $channel .= "<display-name>Alt {$i}</display-name><display-name lang=\"de\">Zweit {$i}</display-name>";
        }
        if ($i % 4 !== 1) {
            $icon = $case === 'changed' && $i % 8 === 0 ? "http://icons.test/new/{$i}.png" : "http://icons.test/{$i}.png";
            $channel .= "<icon src=\" {$icon} \"/>";
        }
        $lines[] = $channel.'</channel>';
    }
    $programmes = $case === 'truncated' || $case === 'fresh-cut' ? 300 : 25;
    foreach (range(1, $programmes) as $i) {
        $lines[] = '<programme start="20260101000000 +0000" stop="20260101010000 +0000" channel="ch'.($i % 30 + 1).".test\"><title>Show {$i}</title></programme>";
    }
    $lines[] = $case === 'truncated' || $case === 'fresh-cut'
        ? '<programme start="20260101010000 +0000" stop="20260101020000 +0000" channel="ch1.test"><title>Sh'
        : '</tv>';

    $body = match ($case) {
        'html' => "<!DOCTYPE html>\n<html><head><title>502 Bad Gateway</title></head><body><h1>502 Bad Gateway</h1></body></html>\n",
        'empty' => "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<tv generator-info-name=\"parity\"></tv>\n",
        default => implode("\n", $lines),
    };
    file_put_contents($argv[3], $body);

    return;
}

if ($mode === 'prepare') {
    if ($cases[$argv[2]] === 'clear') {
        DB::table('epg_channels')->where('epg_id', $epg()->id)->delete();
        $epg()->updateQuietly(['channel_count' => 0, 'programme_count' => 0]);
    }

    return;
}

Bus::fake();

if ($mode === 'php') {
    // The import reads the EPG's url as a local file, then its chunk/complete chain runs in order
    $record = $epg();
    $record->updateQuietly(['url' => $argv[2]]);
    (new ProcessEpgImport($record->fresh(), force: true))->handle(app(SchedulesDirectService::class));
    $first = Bus::dispatched(ProcessEpgImportChunk::class)->first() ?? Bus::dispatched(ProcessEpgImportComplete::class)->first();
    foreach ($first ? [$first, ...array_map('unserialize', $first->chained)] : [] as $job) {
        $job->handle();
    }
    echo '  PHP '.($epg()->errors ?? 'imported')."\n";

    return;
}

if ($mode === 'rust-finish') {
    // What EpgChannelsImported (completion) or EpgChannelsImportFailed (failImport) run
    $record = $epg();
    $output = trim((string) file_get_contents($argv[2]));
    if (str_contains($output, 'Imported ')) {
        $batch = DB::table('epg_channels')->where('epg_id', $record->id)->orderByDesc('id')->value('import_batch_no') ?? 'none';
        (new ProcessEpgImportComplete($record->user_id, $record->id, $batch, Carbon::now()))->handle();
    } else {
        (new ProcessEpgImport($record))->failImport(preg_replace('/^.*?(No channels|The EPG file)/s', '$1', $output));
    }
    echo '  Rust '.($epg()->errors ?? 'imported')."\n";
}
