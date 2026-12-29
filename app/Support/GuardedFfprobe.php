<?php

namespace App\Support;

use InvalidArgumentException;

use function Illuminate\Support\php_binary;

/**
 * ffprobe, held to public addresses when the owner of the stream it opens must be.
 *
 * ffprobe follows redirects and playlists on its own, so checking its URL isn't
 * enough. A restricted one is started by run(), in a PHP process of its own that is
 * also its HTTP proxy, on loopback: each host ffprobe asks for is resolved once,
 * refused when it's private, and connected to at the very address that was checked.
 * The m3u-proxy does the same for FFmpeg.
 */
class GuardedFfprobe
{
    /** What a restricted ffprobe may open: HTTP, which the proxy sees, and what it's built on. */
    private const PROTOCOLS = 'http,https,httpproxy,tcp,tls,crypto,data';

    private const HEAD_LIMIT = 65536;

    private const CONNECT_TIMEOUT = 15;

    /**
     * The command that runs ffprobe with these arguments, for Symfony's Process.
     *
     * @param  array<int, string>  $arguments
     * @return array<int, string>
     */
    public static function command(array $arguments, bool $allowPrivate): array
    {
        if ($allowPrivate) {
            return ['ffprobe', ...$arguments];
        }

        $code = sprintf(
            'require %s; exit(%s::run(array_slice($argv, 1)));',
            var_export(base_path('vendor/autoload.php'), true),
            self::class,
        );

        return [php_binary(), '-r', $code, '--', ...$arguments];
    }

    /**
     * Run ffprobe behind the guard, on this process's own output. Returns its exit code.
     *
     * @param  array<int, string>  $arguments
     */
    public static function run(array $arguments): int
    {
        $server = stream_socket_server('tcp://127.0.0.1:0');
        if ($server === false) {
            return 1;
        }

        $environment = getenv();
        unset($environment['no_proxy']);
        $environment['http_proxy'] = 'http://'.stream_socket_get_name($server, false);

        $process = proc_open(
            ['ffprobe', '-protocol_whitelist', self::PROTOCOLS, ...$arguments],
            [['file', '/dev/null', 'r'], STDOUT, STDERR],
            $pipes,
            null,
            $environment,
        );
        if ($process === false) {
            return 127;
        }

        /** @var array<int, resource> $peers  Each connected socket's other end, by its id */
        $peers = [];
        /** @var array<int, resource> $sockets */
        $sockets = [];

        while (($status = proc_get_status($process))['running']) {
            $readable = [$server, ...array_values($sockets)];
            $writable = $except = null;
            if (! @stream_select($readable, $writable, $except, 0, 50000)) {
                continue;
            }

            foreach ($readable as $socket) {
                if ($socket === $server) {
                    $client = @stream_socket_accept($server, 0);
                    $remote = $client === false ? null : self::open($client);
                    if ($client !== false && $remote !== null) {
                        $sockets += [(int) $client => $client, (int) $remote => $remote];
                        $peers += [(int) $client => $remote, (int) $remote => $client];
                    }

                    continue;
                }

                // Closed with its peer earlier in this round
                if (! isset($sockets[(int) $socket])) {
                    continue;
                }

                $peer = $peers[(int) $socket];
                $chunk = @fread($socket, 65536);
                if ($chunk === false || $chunk === '' || ! self::write($peer, $chunk)) {
                    foreach ([$socket, $peer] as $closed) {
                        unset($sockets[(int) $closed], $peers[(int) $closed]);
                        fclose($closed);
                    }
                }
            }
        }

        return max($status['exitcode'], 0) ?: ($status['signaled'] ? 1 : 0);
    }

    /**
     * Read one of ffprobe's requests and make it for it. Null when it's refused or
     * fails, which ffprobe is told.
     *
     * @param  resource  $client
     * @return resource|null
     */
    private static function open($client)
    {
        stream_set_timeout($client, self::CONNECT_TIMEOUT);
        $received = '';
        while (! str_contains($received, "\r\n\r\n")) {
            $chunk = strlen($received) > self::HEAD_LIMIT ? false : fread($client, 8192);
            if ($chunk === false || $chunk === '') {
                fclose($client);

                return null;
            }
            $received .= $chunk;
        }

        [$head, $body] = explode("\r\n\r\n", $received, 2);
        $headers = explode("\r\n", $head);
        $request = array_shift($headers);
        [$method, $target, $version] = explode(' ', $request) + ['', '', ''];
        $tunnel = $method === 'CONNECT';
        $url = $tunnel ? "https://{$target}" : $target;

        try {
            if (! $tunnel && stripos($target, 'http://') !== 0) {
                throw new InvalidArgumentException('Not an http(s) request.');
            }
            $ip = self::checkedAddress($url);
        } catch (InvalidArgumentException $e) {
            fwrite(STDERR, $e->getMessage().PHP_EOL);
            self::write($client, "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            fclose($client);

            return null;
        }

        $proxy = self::upstreamProxy((string) parse_url($url, PHP_URL_HOST));
        if ($proxy !== null) {
            // The request is already one for a proxy
            $address = $proxy['host'].':'.($proxy['port'] ?? 80);
            if (isset($proxy['user'])) {
                $login = rawurldecode($proxy['user']).':'.rawurldecode($proxy['pass'] ?? '');
                $headers[] = 'Proxy-Authorization: Basic '.base64_encode($login);
            }
        } else {
            $port = parse_url($url, PHP_URL_PORT) ?: ($tunnel ? 443 : 80);
            $address = (str_contains($ip, ':') ? "[{$ip}]" : $ip).":{$port}";
            // What follows the host, as ffprobe wrote it
            $request = "{$method} /".(explode('/', $target, 4)[3] ?? '')." {$version}";
            $headers = array_filter($headers, fn (string $header): bool => stripos($header, 'connection:') !== 0);
            $headers[] = 'Connection: close';
        }
        $opening = $tunnel && $proxy === null
            ? $body
            : implode("\r\n", [$request, ...$headers])."\r\n\r\n".$body;

        $remote = @stream_socket_client("tcp://{$address}", $code, $message, self::CONNECT_TIMEOUT);
        if ($remote === false || ! self::write($remote, $opening)) {
            self::write($client, "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            fclose($client);

            return null;
        }
        if ($tunnel && $proxy === null) {
            self::write($client, "HTTP/1.1 200 Connection established\r\n\r\n");
        }

        return $remote;
    }

    /**
     * The address to connect to for a URL's host.
     *
     * @throws InvalidArgumentException When it's private, or the host doesn't resolve.
     */
    private static function checkedAddress(string $url): string
    {
        try {
            return PrivateNetworkGuard::assertUrlSafe($url);
        } catch (InvalidArgumentException $e) {
            // gethostbyname() knows IPv4 alone
            $host = $e->getCode() === PrivateNetworkGuard::UNRESOLVABLE_HOST ? parse_url($url, PHP_URL_HOST) : null;
            $ip = $host ? ((@dns_get_record($host, DNS_AAAA) ?: [])[0]['ipv6'] ?? null) : null;
            if ($ip === null || PrivateNetworkGuard::ipIsPrivate($ip)) {
                throw $e;
            }

            return $ip;
        }
    }

    /**
     * The server's own HTTP proxy, which ffprobe would have used: `http_proxy`, less `no_proxy`.
     *
     * @return array{host: string, port?: int, user?: string, pass?: string}|null
     */
    private static function upstreamProxy(string $host): ?array
    {
        $proxy = parse_url((string) getenv('http_proxy'));
        if (! is_array($proxy) || ($proxy['scheme'] ?? '') !== 'http' || empty($proxy['host'])) {
            return null;
        }

        foreach (preg_split('/[,\s]+/', (string) getenv('no_proxy')) ?: [] as $entry) {
            $entry = ltrim(strtolower($entry), '*.');
            if ($entry !== '' && str_ends_with('.'.strtolower($host), ".{$entry}")) {
                return null;
            }
        }

        return $proxy;
    }

    /**
     * @param  resource  $socket
     */
    private static function write($socket, string $data): bool
    {
        while ($data !== '') {
            $written = @fwrite($socket, $data);
            if (! $written) {
                return false;
            }
            $data = substr($data, $written);
        }

        return true;
    }
}
