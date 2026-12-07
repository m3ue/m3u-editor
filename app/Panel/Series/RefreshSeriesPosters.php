<?php

namespace App\Panel\Series;

use App\Models\Series;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\LogoCacheService;

/**
 * Refresh poster cache: the cached posters of the selected series removed, so they are fetched
 * again on the next request.
 */
class RefreshSeriesPosters extends PanelAction
{
    public const PATH = 'series/refresh-logo-cache';

    /**
     * @param  array<string, mixed>  $input
     * @return array{cleared: int}
     */
    public function handle(User $user, array $input): array
    {
        $urls = [];
        foreach (array_chunk($this->owned($user, $input, Series::class), 500) as $chunk) {
            array_push($urls, ...Series::query()->whereKey($chunk)->pluck('cover')->filter()->values()->all());
        }

        return ['cleared' => LogoCacheService::clearByUrls($urls)];
    }
}
