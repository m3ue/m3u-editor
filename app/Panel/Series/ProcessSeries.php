<?php

namespace App\Panel\Series;

use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Models\Series;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Fetch Provider Metadata (series): the selected series (`ids`), one playlist's
 * (`playlist_id`), or all the user's (`all_playlists`), in the background. `sync_stream_files`
 * (default on) syncs their .strm files after.
 */
class ProcessSeries extends QueuedPanelAction
{
    public const PATH = 'series/process';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'overwrite_existing' => ['sometimes', 'boolean'],
            'sync_stream_files' => ['sometimes', 'boolean'],
        ])->validate();

        return [...$options, ...$this->scope($user, $input, Series::class)];
    }

    public function queue(User $user, array $input): void
    {
        $overwrite = (bool) ($input['overwrite_existing'] ?? false);
        if (array_key_exists('ids', $input)) {
            Bus::dispatch(new ProcessM3uImportSeriesEpisodes(
                overwrite_existing: $overwrite,
                sync_stream_files: (bool) ($input['sync_stream_files'] ?? true),
                seriesIds: array_map(intval(...), $input['ids']),
            ));

            return;
        }

        Bus::dispatch(new ProcessM3uImportSeriesEpisodes(
            all_playlists: (bool) ($input['all_playlists'] ?? false),
            playlist_id: isset($input['playlist_id']) ? (int) $input['playlist_id'] : null,
            overwrite_existing: $overwrite,
            user_id: $user->id,
        ));
    }
}
