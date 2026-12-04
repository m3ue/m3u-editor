<?php

namespace App\Jobs\RustWorker;

use App\Jobs\FetchTmdbIds;
use App\Jobs\ProcessVodChannelsComplete;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\User;
use App\Services\XtreamService;
use App\Settings\GeneralSettings;
use DateTime;
use Exception;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker once it fetched a playlist's VOD metadata
 * (`playlist.fetch-vod-metadata`): sets the years Channel::fetchMetadata() parses from release
 * dates, records a promoted fallback URL or a rate-limit cooldown, warns about the chunk a
 * rate limit stopped, then runs ProcessVodChannelsComplete as the batch's finally() does.
 *
 * A run of named channels (the fetch actions) instead notifies who asked and looks the fetched
 * channels' TMDB ids up, as Channel::fetchMetadata() does after a single channel's fetch.
 */
class VodMetadataFetched
{
    /**
     * @param  array{playlist_id: int, stage: string, result: array<string, mixed>, context: array{sync_run_id: int|null, items?: bool, notify_user_id?: int|null, channel_ids?: array<int>}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $playlist = Playlist::find($data['playlist_id']);
        $result = $data['result'];

        if ($playlist === null) {
            $job->delete();

            return;
        }

        if ($data['stage'] === 'failed') {
            Log::error('VOD metadata: Rust worker run failed', ['playlist_id' => $playlist->id, 'error' => $result['message'] ?? null]);
        } else {
            $this->setReleaseYears($playlist, $result['release_dates'] ?? []);
            $this->recordProviderOutcome($playlist, $result);
            if ($data['context']['items'] ?? false) {
                $this->finishItems($data['context'], $result);
                $job->delete();

                return;
            }
            $this->warnAboutFailedChunks($playlist, (int) ($result['failed_chunks'] ?? 0), (int) ($result['total_chunks'] ?? 0));
        }

        if ($data['context']['items'] ?? false) {
            $job->delete();

            return;
        }

        dispatch(new ProcessVodChannelsComplete(
            playlist: $playlist,
            completionJob: null,
            syncRunId: $data['context']['sync_run_id'] ?? null,
            metadataAttempted: (int) ($result['attempted'] ?? 0),
            metadataFailed: (int) ($result['failed'] ?? 0),
        ));

        $job->delete();
    }

    /**
     * Channel::fetchMetadata(): a channel without a year takes its release date's.
     *
     * @param  array<string, string>  $releaseDates
     */
    private function setReleaseYears(Playlist $playlist, array $releaseDates): void
    {
        foreach ($releaseDates as $channelId => $releaseDate) {
            try {
                $year = (int) (new DateTime($releaseDate))->format('Y');
            } catch (Exception) {
                Log::warning("Unable to parse release date \"{$releaseDate}\" for VOD {$channelId}");

                continue;
            }

            DB::table('channels')
                ->where('id', (int) $channelId)
                ->where('playlist_id', $playlist->id)
                ->update(['year' => (string) $year]);
        }
    }

    /**
     * @param  array<string, mixed>  $result
     */
    private function recordProviderOutcome(Playlist $playlist, array $result): void
    {
        if (filled($result['promoted_url'] ?? null)) {
            $playlist->promoteXtreamUrl((string) $result['promoted_url']);
        }

        if ($result['cooldown_started'] ?? false) {
            $xtream = app(XtreamService::class)->init(playlist: $playlist, retryLimit: 5);
            if ($xtream) {
                $xtream->startRateLimitCooldown();
            }
        }
    }

    /**
     * The fetch actions: the single-channel job's toast (a summary for several channels), and
     * a TMDB lookup of the enabled channels fetchMetadata() succeeded for.
     *
     * @param  array<string, mixed>  $context
     * @param  array<string, mixed>  $result
     */
    private function finishItems(array $context, array $result): void
    {
        $succeeded = array_map('intval', $result['succeeded_ids'] ?? []);
        if ($succeeded !== [] && app(GeneralSettings::class)->tmdb_auto_lookup_on_import) {
            $enabled = Channel::query()->whereIn('id', $succeeded)->where('enabled', true)->orderBy('id')->pluck('id')->all();
            if ($enabled !== []) {
                dispatch(new FetchTmdbIds(vodChannelIds: $enabled, sendCompletionNotification: false));
            }
        }

        $user = User::find($context['notify_user_id'] ?? null);
        if ($user === null) {
            return;
        }

        $channelIds = array_map('intval', $context['channel_ids'] ?? []);
        $single = count($channelIds) === 1 ? Channel::find($channelIds[0]) : null;
        $rateLimited = (int) ($result['failed_chunks'] ?? 0) > 0;

        $notification = match (true) {
            $rateLimited && $single !== null => Notification::make()->danger()
                ->title('VOD Processing Error')
                ->body('Failed to process VOD data for channel: '.$single->name.'. Error: Xtream account rate limited.'),
            $rateLimited => Notification::make()->danger()
                ->title(__('VOD Processing Error'))
                ->body(__('The Xtream account is rate limited: VOD data was processed for :done of :total channels.', ['done' => count($succeeded), 'total' => count($channelIds)])),
            $single !== null => Notification::make()->success()
                ->title('VOD Channel Processed')
                ->body('Successfully processed VOD data for channel: '.$single->name),
            default => Notification::make()->success()
                ->title(__('VOD Channels Processed'))
                ->body(__('Processed VOD data for :count channels.', ['count' => count($channelIds)])),
        };
        $notification->broadcast($user)->sendToDatabase($user);
    }

    private function warnAboutFailedChunks(Playlist $playlist, int $failed, int $total): void
    {
        if ($failed === 0) {
            return;
        }

        $error = __(':failed of :total VOD chunk(s) failed while processing ":playlist". Successfully processed channels were kept; failed ones will be retried on the next sync.', ['failed' => $failed, 'total' => $total, 'playlist' => $playlist->name]);
        Log::warning($error);

        $user = User::find($playlist->user_id);
        if ($user !== null) {
            Notification::make()
                ->warning()
                ->title(__('VOD sync completed with errors on ":playlist"', ['playlist' => $playlist->name]))
                ->body($error)
                ->broadcast($user)
                ->sendToDatabase($user);
        }
    }
}
