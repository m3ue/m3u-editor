<?php

namespace App\Panel\Playlists;

use App\Jobs\CopyAttributesToPlaylist;
use App\Models\Playlist;
use App\Models\ProviderMigrationPlanRow;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Apply a provider migration preview (the Migrate Provider page): its included, matched
 * rows move the lineup onto the target playlist in the background, and the preview's rows
 * are cleared. A preview whose playlists changed since it was built is refused by the job,
 * which notifies.
 */
class MigratePlaylistProvider extends PanelAction
{
    public const PATH = 'playlists/migrate-provider';

    /**
     * @param  array<string, mixed>  $input
     * @return array{migrating: int, target: int}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'target_playlist_id' => ['required', 'integer'],
            'session_key' => ['required', 'uuid'],
            'plan_fingerprint' => ['nullable', 'string'],
            'fields' => ['sometimes', 'array'],
            'fields.*' => ['string'],
            'overwrite' => ['sometimes', 'boolean'],
            'preserve_epg' => ['sometimes', 'boolean'],
            'disable_target_only' => ['sometimes', 'boolean'],
            'migrate_custom_playlists' => ['sometimes', 'boolean'],
        ])->validate();

        $source = $this->authorized($user, $input, Playlist::class)->firstOrFail();
        $target = $this->authorized($user, ['ids' => [(int) $options['target_playlist_id']]], Playlist::class)->firstOrFail();

        $preserveEpg = (bool) ($options['preserve_epg'] ?? false);
        $resolvedMap = $this->resolvedMap($options['session_key'], $preserveEpg);
        if ($resolvedMap === []) {
            return ['migrating' => 0, 'target' => $target->id];
        }

        Bus::dispatch(new CopyAttributesToPlaylist(
            source: $source,
            targetId: $target->id,
            channelAttributes: array_values($options['fields'] ?? []),
            channelMatchAttributes: [],
            overwrite: (bool) ($options['overwrite'] ?? true),
            migrationMode: true,
            preserveEpg: $preserveEpg,
            disableTargetOnly: (bool) ($options['disable_target_only'] ?? false),
            migrateCustomPlaylists: (bool) ($options['migrate_custom_playlists'] ?? true),
            resolvedMap: $resolvedMap,
            planFingerprint: $options['plan_fingerprint'] ?? null,
        ));

        ProviderMigrationPlanRow::query()->where('session_key', $options['session_key'])->delete();

        return ['migrating' => count($resolvedMap), 'target' => $target->id];
    }

    /**
     * The preview's included rows that have a replacement channel, as source/target pairs.
     *
     * @return list<array{source_id: int, target_id: int, epg_channel_id: int|null, epg_confirmed: bool}>
     */
    private function resolvedMap(string $sessionKey, bool $preserveEpg): array
    {
        $map = [];

        ProviderMigrationPlanRow::query()
            ->where('session_key', $sessionKey)
            ->where('include', true)
            ->whereNotNull('matched_target_channel_id')
            ->select(['source_channel_id', 'matched_target_channel_id', 'epg_channel_id', 'epg_confirmed'])
            ->cursor()
            ->each(function (ProviderMigrationPlanRow $row) use (&$map, $preserveEpg): void {
                $map[] = [
                    'source_id' => (int) $row->source_channel_id,
                    'target_id' => (int) $row->matched_target_channel_id,
                    'epg_channel_id' => $preserveEpg && $row->epg_channel_id ? (int) $row->epg_channel_id : null,
                    'epg_confirmed' => (bool) $row->epg_confirmed,
                ];
            });

        return $map;
    }
}
