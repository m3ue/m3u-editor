<?php

namespace App\Panel\Channels;

use App\Models\Channel;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\LogoCacheService;
use Illuminate\Support\Facades\Validator;

/**
 * Refresh logo cache (live and VOD): removes the cached logos of the selected channels and
 * of their EPG channels (and a VOD's poster images), so they're fetched again.
 */
class RefreshChannelLogos extends PanelAction
{
    public const PATH = 'channels/refresh-logo-cache';

    /**
     * @param  array<string, mixed>  $input
     * @return array{cleared: int}
     */
    public function handle(User $user, array $input): array
    {
        $vod = (bool) (Validator::make($input, ['vod' => ['sometimes', 'boolean']])->validate()['vod'] ?? false);
        $urls = [];
        foreach (array_chunk($this->owned($user, $input, Channel::class), 500) as $ids) {
            $channels = Channel::whereKey($ids)
                ->with(['epgChannel' => fn ($query) => $query->select('id', 'icon', 'icon_custom')])
                ->get(['id', 'logo', 'logo_internal', 'epg_channel_id', 'info']);

            foreach ($channels as $record) {
                $urls[] = $record->logo;
                $urls[] = $record->logo_internal;
                $urls[] = $record->epgChannel?->icon_custom;
                $urls[] = $record->epgChannel?->icon;
                if ($vod) {
                    $urls[] = $record->info['movie_image'] ?? null;
                    $urls[] = $record->info['cover_big'] ?? null;
                }
            }
        }

        return ['cleared' => LogoCacheService::clearByUrls($urls)];
    }
}
