<?php

/**
 * Golden-file test shared with the Rust worker (rust-worker/tests/torrent_title_parity.rs): both
 * parsers must turn every name in tests/Fixtures/torrent-title-parity/names.json into exactly
 * what expected.json records. The parser bounds years by date('Y'), so the file records the
 * year it was generated in; regenerate it after a change to TorrentTitleParser (or in a new
 * year) with `PARITY_REGENERATE=1 php artisan test --filter=TorrentTitleParity`.
 */

use App\Services\TorrentTitleParser;

it('parses the parity names exactly as the golden file describes', function () {
    $fixtures = base_path('tests/Fixtures/torrent-title-parity');
    $parser = new TorrentTitleParser;
    $actual = ['year' => (int) date('Y'), 'parsed' => []];
    foreach (json_decode(file_get_contents("{$fixtures}/names.json"), true) as $name) {
        $actual['parsed'][] = ['name' => $name] + $parser->parse($name);
    }

    if (env('PARITY_REGENERATE')) {
        file_put_contents("{$fixtures}/expected.json", json_encode($actual, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE)."\n");
    }

    $expected = json_decode(file_get_contents("{$fixtures}/expected.json"), true);
    if ($expected['year'] !== $actual['year']) {
        $this->markTestSkipped("The golden file was generated in {$expected['year']}; regenerate it with PARITY_REGENERATE=1.");
    }

    expect($actual)->toBe($expected);
});
