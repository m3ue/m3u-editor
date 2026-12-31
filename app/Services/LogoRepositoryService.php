<?php

namespace App\Services;

use App\Models\Channel;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\URL;
use Illuminate\Support\Str;

class LogoRepositoryService
{
    public const LEGACY_CACHE_KEY = 'logo_repository.index.v1';

    public const CACHE_VERSION = 'v3';

    /**
     * The index, its addresses under the one this visitor came by.
     *
     * @return array<int, array<string, mixed>>
     */
    public function getIndex(): array
    {
        /** @var array{root: string, entries: array<int, array<string, mixed>>} $index */
        $index = Cache::remember($this->cacheKey(), now()->addMinutes(30), fn (): array => $this->buildForEveryone());

        $forVisitor = fn (string $url): string => Str::replaceStart($index['root'].'/', url('/').'/', $url);

        return array_map(fn (array $entry): array => [
            ...$entry,
            'logo' => $forVisitor((string) $entry['logo']),
            'repository_url' => $forVisitor((string) $entry['repository_url']),
        ], $index['entries']);
    }

    /**
     * The index under the app's own address, not that of whoever asks for it first: every
     * visitor gets the one that's cached.
     *
     * @return array{root: string, entries: array<int, array<string, mixed>>}
     */
    private function buildForEveryone(): array
    {
        $forced = (fn (): ?string => $this->forcedRoot)->call(app('url'));
        URL::forceRootUrl(PlaylistService::getBaseUrl());

        try {
            return ['root' => url('/'), 'entries' => $this->buildIndex()];
        } finally {
            URL::forceRootUrl($forced);
        }
    }

    public function clearCache(): void
    {
        Cache::forget(self::LEGACY_CACHE_KEY);
        Cache::forget($this->cacheKey());
    }

    /**
     * @return array<string, mixed>|null
     */
    public function findByFilename(string $filename): ?array
    {
        $normalized = $this->normalizeSlug(pathinfo($filename, PATHINFO_FILENAME));
        $index = $this->getIndex();

        // An entry's own canonical filename must always resolve to itself: check every
        // entry's exact filename before considering any entry's aliases, so an earlier
        // entry's alias can never shadow a later entry's canonical file.
        foreach ($index as $entry) {
            $entryBase = $this->normalizeSlug(pathinfo((string) $entry['filename'], PATHINFO_FILENAME));

            if ($entryBase === $normalized) {
                return $entry;
            }
        }

        foreach ($index as $entry) {
            $aliases = $entry['aliases'] ?? [];
            if (in_array($normalized, $aliases, true)) {
                return $entry;
            }
        }

        return null;
    }

    /**
     * @return array<int, array<string, mixed>>
     */
    protected function buildIndex(): array
    {
        $channels = Channel::query()
            ->where('enabled', true)
            ->where('is_vod', false)
            ->with(['epgChannel', 'playlist', 'customPlaylist'])
            ->get();

        $usedFilenames = [];
        $entries = [];
        $placeholder = LogoCacheService::getPlaceholderUrl('logo');

        foreach ($channels as $channel) {
            $logoUrl = (string) LogoService::getChannelLogoUrl($channel);

            if (empty($logoUrl) || $logoUrl === $placeholder) {
                continue;
            }

            if (! filter_var($logoUrl, FILTER_VALIDATE_URL)) {
                if (str_starts_with($logoUrl, '/')) {
                    $logoUrl = url($logoUrl);
                } else {
                    continue;
                }
            }

            // A channel named (or with a stream/epg id of) the literal string "0" is a
            // valid slug candidate - the default filter() callback treats "0" as falsy
            // and would drop it both before and after normalization.
            $slugCandidates = collect([
                $channel->name_custom,
                $channel->name,
                $channel->title,
                (string) ($channel->stream_id ?? ''),
                (string) ($channel->epg_id ?? ''),
            ])->filter(fn ($value): bool => $value !== null && $value !== '')
                ->map(fn (string $value): string => $this->normalizeSlug($value))
                ->filter(fn (string $value): bool => $value !== '')
                ->unique()->values()->all();

            if (empty($slugCandidates)) {
                continue;
            }

            $primarySlug = $slugCandidates[0];
            $filename = $primarySlug.'.png';
            $counter = 2;

            while (in_array($filename, $usedFilenames, true)) {
                $filename = $primarySlug.'-'.$counter.'.png';
                $counter++;
            }

            $usedFilenames[] = $filename;

            $entries[] = [
                'filename' => $filename,
                'logo' => $logoUrl,
                'name' => $channel->name_custom ?? $channel->name,
                'channel_id' => $channel->id,
                'aliases' => $slugCandidates,
                'repository_url' => route('logo.repository.file', ['filename' => $filename]),
            ];
        }

        return $entries;
    }

    protected function normalizeSlug(string $value): string
    {
        $value = Str::lower(trim($value));
        $value = str_replace('&', ' and ', $value);
        $value = preg_replace('/[^a-z0-9]+/i', '-', $value) ?? '';

        return trim($value, '-');
    }

    protected function cacheKey(): string
    {
        return 'logo_repository.index.'.self::CACHE_VERSION.'.'.app()->environment();
    }
}
