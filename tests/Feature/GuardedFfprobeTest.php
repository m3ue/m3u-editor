<?php

use App\Support\GuardedFfprobe;
use Symfony\Component\Process\ExecutableFinder;
use Symfony\Component\Process\Process;

use function Illuminate\Support\php_binary;

/**
 * ffprobe follows redirects and playlists on its own, so a restricted one runs behind
 * a loopback proxy that refuses private addresses. The second local server stands for
 * the server's own HTTP proxy, which lets a test play a public host.
 */
beforeEach(function () {
    if ((new ExecutableFinder)->find('ffprobe') === null || (new ExecutableFinder)->find('ffmpeg') === null) {
        $this->markTestSkipped('FFmpeg isn\'t installed.');
    }

    $this->directory = sys_get_temp_dir().'/guarded-ffprobe-'.uniqid();
    mkdir($this->directory);
    (new Process(['ffmpeg', '-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=160x90:rate=10', '-t', '1', '-c:v', 'mpeg2video', '-f', 'mpegts', $this->directory.'/a.ts']))->mustRun();

    // Answers any request, a proxy's included, by the path it asks for, and logs its URL
    file_put_contents($this->directory.'/server.php', <<<'PHP'
        <?php
        $server = stream_socket_server('tcp://127.0.0.1:0');
        file_put_contents(__DIR__.'/address', stream_socket_get_name($server, false));
        while (true) {
            if (! $client = @stream_socket_accept($server, 60)) {
                exit;
            }
            $request = '';
            while (! str_contains($request, "\r\n\r\n") && ($line = fgets($client)) !== false) {
                $request .= $line;
            }
            $target = explode(' ', $request)[1] ?? '';
            file_put_contents(__DIR__.'/log', $target."\n", FILE_APPEND);
            $location = file_get_contents(__DIR__.'/location');
            $body = match (basename($target)) {
                'a.ts' => file_get_contents(__DIR__.'/a.ts'),
                'list.m3u8' => "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n{$location}\n#EXT-X-ENDLIST\n",
                default => '',
            };
            $status = basename($target) === 'redirect.ts' ? "302 Found\r\nLocation: {$location}" : '200 OK';
            @fwrite($client, "HTTP/1.1 {$status}\r\nConnection: close\r\nContent-Length: ".strlen($body)."\r\n\r\n".$body);
            fclose($client);
        }
        PHP);
    file_put_contents($this->directory.'/location', '');
    $this->server = new Process([php_binary(), $this->directory.'/server.php']);
    $this->server->start();
    for ($i = 0; $i < 100 && ! file_exists($this->directory.'/address'); $i++) {
        usleep(20000);
    }
    $this->address = file_get_contents($this->directory.'/address');
});

afterEach(function () {
    if (isset($this->server)) {
        $this->server->stop(0);
        array_map(unlink(...), glob($this->directory.'/*'));
        rmdir($this->directory);
    }
});

function guardedProbe(string $url, bool $allowPrivate = false, array $environment = []): Process
{
    $process = new Process(GuardedFfprobe::command(['-v', 'error', '-show_entries', 'stream=codec_name', '-of', 'csv=p=0', $url], $allowPrivate), env: $environment);
    $process->setTimeout(20);
    $process->run();

    return $process;
}

function guardedProbeLog(string $directory): array
{
    return is_file("{$directory}/log") ? file("{$directory}/log", FILE_IGNORE_NEW_LINES) : [];
}

it('only lets an unrestricted probe open a private address', function () {
    $url = "http://{$this->address}/a.ts";

    expect(guardedProbe($url)->getExitCode())->not->toBe(0)
        ->and(guardedProbeLog($this->directory))->toBe([])
        ->and(guardedProbe($url, allowPrivate: true)->getOutput())->toContain('mpeg2video');
});

it('refuses a redirect and a playlist that lead to a private address', function (string $path, string $scheme) {
    file_put_contents($this->directory.'/location', "{$scheme}://{$this->address}/a.ts");

    // Through the server's own proxy, 93.184.216.34 is the local server too
    $process = guardedProbe("http://93.184.216.34/{$path}", environment: ['http_proxy' => "http://{$this->address}", 'no_proxy' => '']);

    expect($process->getOutput())->not->toContain('mpeg2video')
        ->and(array_unique(guardedProbeLog($this->directory)))->toBe(["http://93.184.216.34:80/{$path}"]);
})->with(['redirect.ts', 'list.m3u8'])->with(['http', 'https', 'tcp']);

it('probes a public stream, its redirects and its playlists', function (string $path) {
    file_put_contents($this->directory.'/location', 'http://93.184.216.35/a.ts');

    $process = guardedProbe("http://93.184.216.34/{$path}", environment: ['http_proxy' => "http://{$this->address}", 'no_proxy' => 'other.example']);

    expect($process->getOutput())->toContain('mpeg2video')
        ->and($process->getExitCode())->toBe(0);
})->with(['a.ts', 'redirect.ts', 'list.m3u8']);
