<?php

namespace App\Panel\Playlists;

use App\Jobs\CopyAttributesToPlaylist;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Copy a playlist's channel changes onto another playlist's matching channels, in the
 * background (the Rust worker makes the writes and App\Jobs\RustWorker\PlaylistAttributesCopied
 * notifies). Both playlists must be ones the user may update.
 */
class CopyPlaylistChanges extends PanelAction
{
    public const PATH = 'playlists/copy-changes';

    /**
     * @param  array<string, mixed>  $input
     * @return array{copying: int, target: int}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'target_playlist_id' => ['required', 'integer'],
            'channel_attributes' => ['sometimes', 'array'],
            'channel_attributes.*' => ['string'],
            'channel_match_attributes' => ['sometimes', 'array'],
            'channel_match_attributes.*' => ['string'],
            'create_missing_channels' => ['sometimes', 'boolean'],
            'all_attributes' => ['sometimes', 'boolean'],
            'overwrite' => ['sometimes', 'boolean'],
        ])->validate();

        $source = $this->authorized($user, $input, Playlist::class)->firstOrFail();
        $target = $this->authorized($user, ['ids' => [(int) $options['target_playlist_id']]], Playlist::class)->firstOrFail();

        Bus::dispatch(new CopyAttributesToPlaylist(
            source: $source,
            targetId: $target->id,
            channelAttributes: array_values($options['channel_attributes'] ?? []),
            channelMatchAttributes: array_values($options['channel_match_attributes'] ?? ['url']),
            createIfMissing: (bool) ($options['create_missing_channels'] ?? false),
            allAttributes: (bool) ($options['all_attributes'] ?? false),
            overwrite: (bool) ($options['overwrite'] ?? false),
        ));

        return ['copying' => $source->id, 'target' => $target->id];
    }
}
