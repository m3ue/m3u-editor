<?php

namespace App\Jobs;

use App\Enums\EpgSourceType;
use App\Enums\Status;
use App\Enums\SyncRunPhase;
use App\Models\EpgMap;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\AlertService;
use App\Services\EpgCacheService;
use App\Services\SyncPipelineService;
use App\Settings\GeneralSettings;
use Carbon\Carbon;
use Filament\Notifications\Notification;
use Illuminate\Support\Str;
use Throwable;

/**
 * The completion of a playlist import: what the run imported and the steps around it. The Rust
 * worker's `playlist.import-complete` does the database half (counts, invalidation, the sync log
 * and removals; RustWorker::completeImport() sends it these settings), then
 * App\Jobs\RustWorker\PlaylistImportCompleted runs the rest here: the provider EPG, the
 * playlist's status and notifications, an invalidated sync's cancellation and the SyncPipeline
 * hand-off.
 */
class ProcessM3uImportComplete
{
    public bool $runningSeriesImport = false;

    // Whether to invalidate the import if the number of new channels is less than the current count
    public $invalidateImport = false;

    public $invalidateImportThreshold = 100;

    public $invalidateImportSeriesThreshold = 100;

    public $invalidateImportGroupThreshold = 50;

    public function __construct(
        public int $userId,
        public int $playlistId,
        public string $batchNo,
        public Carbon $start,
        public bool $maxHit = false,
        public bool $isNew = false,
        public bool $runningLiveImport = true, // Default to true for live imports
        public bool $runningVodImport = true, // Default to true for VOD imports
        public ?int $syncRunId = null,
        bool $runningSeriesImport = false,
        // The previous series sync's batch number (see ProcessM3uImport), null when unknown
        public ?string $previousSeriesBatchNo = null,
    ) {
        $this->runningSeriesImport = $runningSeriesImport;

        // Set the invalidate import settings from config
        $this->invalidateImport = config('dev.invalidate_import', null);
        $this->invalidateImportThreshold = config('dev.invalidate_import_threshold', 100);
        $this->invalidateImportGroupThreshold = config('dev.invalidate_import_group_threshold', 50);
        $this->invalidateImportSeriesThreshold = config('dev.invalidate_import_series_threshold', 100);
    }

    /**
     * Resolve the sync invalidation settings: the `dev` config when set, else the General
     * Settings.
     *
     * @return array{enabled: bool, threshold: int, group_threshold: int, series_threshold: int}
     */
    public function resolveInvalidation(GeneralSettings $settings): array
    {
        if ($this->invalidateImport === null) {
            // If not set via config, check the settings
            $this->invalidateImport = $settings->invalidate_import ?? false;
            $this->invalidateImportThreshold = $settings->invalidate_import_threshold ?? 100;
            $this->invalidateImportGroupThreshold = $settings->invalidate_import_group_threshold ?? 50;
            $this->invalidateImportSeriesThreshold = $settings->invalidate_import_series_threshold ?? 100;
        }

        return [
            'enabled' => (bool) $this->invalidateImport,
            'threshold' => (int) $this->invalidateImportThreshold,
            'group_threshold' => (int) $this->invalidateImportGroupThreshold,
            'series_threshold' => (int) $this->invalidateImportSeriesThreshold,
        ];
    }

    /**
     * Whether this playlist's syncs skip the sync status log.
     */
    public static function syncLogsDisabled(Playlist $playlist): bool
    {
        return config('dev.disable_sync_logs', false) || ! $playlist->sync_logs_enabled;
    }

    /**
     * Create the provider's EPG (and its mapping) for an Xtream playlist that imports it.
     */
    public function createProviderEpg(User $user, Playlist $playlist): void
    {
        // Check if creating EPG
        $createEpg = $playlist->xtream
            ? ($playlist->xtream_config['import_epg'] ?? false)
            : null;
        if ($createEpg) {
            // Configure the EPG url
            try {
                $baseUrl = str($playlist->xtream_config['url'])->replace(' ', '%20')->toString();
                $username = urlencode($playlist->xtream_config['username']);
                $password = urlencode($playlist->xtream_config['password']);
                $epgUrl = "$baseUrl/xmltv.php?username=$username&password=$password";

                // Make sure EPG doesn't already exist. Prefer the provider tie:
                // a URL EPG already linked to this playlist is the one we would
                // have created, regardless of what host DNS failover left its URL
                // pointing at. Fall back to a URL match so an EPG the user
                // deliberately unlinked is not recreated on the next sync.
                $epg = $user->epgs()
                    ->where('playlist_id', $playlist->id)
                    ->where('source_type', EpgSourceType::URL)
                    ->first()
                    ?? $user->epgs()->where('url', $epgUrl)->first();
                if (! $epg) {
                    // Create EPG to trigger sync
                    $epg = $user->epgs()->create([
                        'name' => $playlist->name.' EPG',
                        'url' => $epgUrl,
                        'user_id' => $user->id,
                        'playlist_id' => $playlist->id,
                        'user_agent' => $playlist->user_agent,
                        'disable_ssl_verification' => $playlist->disable_ssl_verification,
                    ]);

                    // Create a mapping too so that once sync is complete, the EPG will be mapped to the playlist channels
                    $epg->epgMaps()->create([
                        'name' => EpgMap::buildName($epg->name, $playlist->name),
                        'playlist_id' => $playlist->id,
                        'user_id' => $user->id,
                        'uuid' => Str::orderedUuid()->toString(),
                        'status' => Status::Completed, // Mark as completed so that the EPG sync can run and map to the playlist channels once EPG sync completes
                        'progress' => 100,
                        'processing' => false,
                        'override' => false,
                        'recurring' => true, // Flag as recurring so that the EPG will be mapped to the playlist channels on every EPG sync
                        'mapped_at' => now(),
                    ]);

                    $msg = "\"{$playlist->name}\" EPG was created and will sync and map shortly.";
                    Notification::make()
                        ->success()
                        ->title('EPG created for Playlist')
                        ->body($msg)
                        ->broadcast($playlist->user)
                        ->sendToDatabase($playlist->user);
                }
            } catch (Throwable $e) {
                // EPG creation is a best-effort post-import step: surface it
                // to the user via the Filament notification center and let
                // the import complete. We intentionally do not rethrow.
                Notification::make()
                    ->danger()
                    ->title('EPG Creation Failed')
                    ->body("Failed to create EPG for \"{$playlist->name}\". Error: {$e->getMessage()}")
                    ->broadcast($playlist->user)
                    ->sendToDatabase($playlist->user);
            }
        }
    }

    /**
     * Mark the playlist synced and notify the user.
     */
    public function markCompleted(Playlist $playlist, float $completedIn): void
    {
        $completedInRounded = round($completedIn, 2);

        // Update the playlist
        $update = [
            'status' => Status::Completed,
            'channels' => 0,
            'synced' => now(),
            'errors' => null,
            'sync_time' => $completedIn,
            'auto_retry_503_count' => 0,
            'auto_retry_503_last_at' => null,
            'resync_attempt' => 0,
            'processing' => [
                ...$playlist->processing ?? [],
                'live_processing' => false,
                'vod_processing' => false,
                'series_processing' => false,
            ],
        ];
        if ($this->runningLiveImport) {
            $update['progress'] = 100; // Only set if Live import was run
        }
        if ($this->runningVodImport) {
            $update['vod_progress'] = 100; // Only set if VOD import was run
        }
        if ($this->runningSeriesImport) {
            $update['series_progress'] = 100; // Only set if Series import was run
        }
        $playlist->update($update);

        // Send notification
        if ($this->maxHit) {
            $limit = config('dev.max_channels');
            Notification::make()
                ->warning()
                ->title('Playlist Synced with Limit Reached')
                ->body("\"{$playlist->name}\" has been synced successfully, but the maximum import limit of {$limit} channels was reached.")
                ->broadcast($playlist->user);
            Notification::make()
                ->warning()
                ->title('Playlist Synced with Limit Reached')
                ->body("\"{$playlist->name}\" has been synced successfully, but the maximum import limit of {$limit} channels was reached. Some channels may not have been imported. Import completed in {$completedInRounded} seconds.")
                ->sendToDatabase($playlist->user);
        } else {
            Notification::make()
                ->success()
                ->title('Playlist Synced')
                ->body("\"{$playlist->name}\" has been synced successfully.")
                ->broadcast($playlist->user);
            Notification::make()
                ->success()
                ->title('Playlist Synced')
                ->body("\"{$playlist->name}\" has been synced successfully. Import completed in {$completedInRounded} seconds.")
                ->sendToDatabase($playlist->user);
        }

        // Cleanup cached EPG files
        EpgCacheService::clearPlaylistEpgCacheFile($playlist);
    }

    /**
     * Hand off to the SyncPipeline.
     */
    public function handOffToPipeline(Playlist $playlist, GeneralSettings $settings): void
    {
        // Hand off to the SyncPipeline.
        //
        // Two paths:
        //   1. Modern (syncRunId set): a SyncRun was created at sync kickoff with
        //      phases = [Import]. We now resolve the real post-import phases (using
        //      the populated DB) and replace the phases array, then mark Import
        //      complete so the next phase dispatches.
        //   2. Legacy (syncRunId null): one-off partial actions that dispatched
        //      ProcessM3uImport directly without going through startImport(). We
        //      build and start a pipeline from scratch here.
        //
        // By the time this job runs, both VOD channels and Series rows are populated
        // (series-discovery chunks run earlier in the chain), so FindReplace can safely
        // target series titles before STRM filenames are generated.
        $pipeline = app(SyncPipelineService::class);

        if ($this->syncRunId !== null) {
            $run = SyncRun::find($this->syncRunId);
            if ($run) {
                $pipeline->expandPipelineAfterImport($run, $playlist, $settings);
                $pipeline->completePhase($this->syncRunId, SyncRunPhase::Import);

                return;
            }

            // SyncRun vanished (shouldn't normally happen) — fall through to legacy path.
        }

        $run = $pipeline->buildPipeline($playlist, $settings);
        $pipeline->startRun($run);
    }

    /**
     * The editor-side steps of a canceled (invalidated) sync, once the worker removed its new
     * content: fail its SyncRun and the playlist, then notify and alert.
     */
    public function markCanceled(User $user, Playlist $playlist, string $message, string $reason): void
    {
        // Terminate the correlated SyncRun so its status/timeline agree with the playlist and
        // log, which are already marked failed/canceled above. Without this the run is left
        // "running" with no finished_at and its elapsed duration keeps climbing indefinitely.
        if ($this->syncRunId !== null) {
            $run = SyncRun::find($this->syncRunId);
            if ($run) {
                app(SyncPipelineService::class)->fail($run, $message);
            }
        }

        // Invalidated syncs skip the auto resync loop: an immediate retry would most likely be
        // invalidated too, so use up the attempts and wait for the next scheduled sync instead.
        $playlist->update([
            'status' => Status::Failed,
            'errors' => $message,
            'resync_attempt' => $playlist->auto_resync_retries,
            'processing' => [
                ...$playlist->processing ?? [],
                'live_processing' => false,
                'vod_processing' => false,
            ],
        ]);

        Notification::make()
            ->danger()
            ->title('Playlist Sync Invalidated')
            ->body($message)
            ->broadcast($user)
            ->sendToDatabase($user);

        $this->sendInvalidatedAlert($playlist, $reason);
    }

    /**
     * Forward an invalidated sync to the enabled alert channels (Discord, Slack and/or Telegram).
     */
    private function sendInvalidatedAlert(Playlist $playlist, string $reason): void
    {
        try {
            if (! app(GeneralSettings::class)->alerts_on_sync_invalidated) {
                return;
            }

            $alertService = app(AlertService::class);

            if (! $alertService->isEnabled()) {
                return;
            }

            $context = ['playlist' => $playlist->name, 'playlist_id' => $playlist->id];
            $encoded = json_encode($context, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE);

            $alertService->send("[SYNC INVALIDATED] Playlist \"{$playlist->name}\" sync was canceled: {$reason}\n```\n{$encoded}\n```");
        } catch (Throwable) {
            // Silently ignore.
        }
    }
}
