<?php

namespace App\Jobs;

use App\Models\Playlist;
use App\Services\RustWorker;
use App\Services\XtreamHealthService;
use App\Services\XtreamService;
use Illuminate\Contracts\Queue\ShouldBeUnique;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Cache;

class CheckXtreamDnsHealth implements ShouldBeUnique, ShouldQueue
{
    use Queueable;

    public function __construct(
        public int $playlistId
    ) {}

    public function uniqueId(): string
    {
        return "dns_health_{$this->playlistId}";
    }

    public function retryUntil(): \DateTime
    {
        return now()->addMinutes(2);
    }

    public function handle(): void
    {
        $playlist = Playlist::find($this->playlistId);
        if (! $playlist || ! $playlist->xtream_config) {
            return;
        }

        // The Rust worker checks the URLs; App\Jobs\RustWorker\XtreamDnsHealthChecked caches them
        $rustWorker = app(RustWorker::class);
        if ($rustWorker->canHandOff($this)) {
            $options = self::rustOptions($playlist);
            if ($options !== null) {
                $rustWorker->push('xtream.dns-health', ['playlist_id' => $playlist->id, 'options' => $options]);
            } else {
                self::storeResults($playlist->id, []);
            }

            return;
        }

        self::storeResults($this->playlistId, XtreamHealthService::checkAllUrls($playlist));
    }

    /**
     * Cache the URL checks for the status panel (also run by
     * App\Jobs\RustWorker\XtreamDnsHealthChecked).
     *
     * @param  array<int, array<string, mixed>>  $results
     */
    public static function storeResults(int $playlistId, array $results): void
    {
        Cache::put(
            "xtream_dns_health:{$playlistId}",
            $results,
            now()->addMinutes(5)
        );
    }

    /**
     * XtreamHealthService::checkAllUrls()' input for the Rust worker, or null when it checks
     * nothing (no credentials).
     *
     * @return array{urls: list<string>, primary_url: string, username: string, password: string, user_agent: string, verify_tls: bool}|null
     */
    public static function rustOptions(Playlist $playlist): ?array
    {
        $config = $playlist->xtream_config;
        $username = $config['username'] ?? '';
        $password = $config['password'] ?? '';
        if (! $username || ! $password) {
            return null;
        }

        return [
            'urls' => array_values($playlist->getOrderedXtreamUrls()),
            'primary_url' => rtrim($config['url'] ?? '', '/'),
            'username' => (string) $username,
            'password' => (string) $password,
            'user_agent' => $playlist->user_agent ?: XtreamService::DEFAULT_USER_AGENT,
            'verify_tls' => ! ($playlist->disable_ssl_verification ?? false),
        ];
    }
}
