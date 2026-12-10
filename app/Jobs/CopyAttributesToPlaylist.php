<?php

namespace App\Jobs;

use App\Models\Playlist;
use App\Services\ProviderMigrationPlanner;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Log;

class CopyAttributesToPlaylist
{
    use Queueable;

    /**
     * Create a new job instance.
     *
     * @param  array<int, string>  $channelAttributes
     * @param  array<int, string>  $channelMatchAttributes
     * @param  array<int, array{source_id: int, target_id: int, epg_channel_id?: int|null, epg_confirmed?: bool}>|null  $resolvedMap
     *                                                                                                                                Explicit source->target mapping from the interactive
     *                                                                                                                                migration UI. Only used when $migrationMode is true;
     *                                                                                                                                when null the planner computes the mapping.
     */
    public function __construct(
        public Playlist $source,
        public int $targetId,
        public array $channelAttributes,
        public array $channelMatchAttributes,
        public bool $createIfMissing = false,
        public bool $allAttributes = false,
        public bool $overwrite = false,
        public bool $migrationMode = false,
        public bool $preserveEpg = false,
        public bool $disableTargetOnly = false,
        public bool $migrateCustomPlaylists = true,
        public ?array $resolvedMap = null,
        public ?string $planFingerprint = null,
    ) {
        //
    }

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        $sourcePlaylist = $this->source;
        $playlist = Playlist::find($this->targetId);

        // Make sure we still have both playlists
        if (! ($sourcePlaylist && $playlist)) {
            return;
        }

        // Provider migration mode revalidates the preview against current data before writing.
        if ($this->migrationMode && $this->planFingerprint !== null) {
            $currentFingerprint = app(ProviderMigrationPlanner::class)->fingerprint($sourcePlaylist, $playlist);
            if (! hash_equals($this->planFingerprint, $currentFingerprint)) {
                Notification::make()
                    ->danger()
                    ->title('Migration preview is out of date')
                    ->body("The channels on \"{$sourcePlaylist->name}\" or \"{$playlist->name}\" changed since the preview was generated. Please re-open the migration preview and try again.")
                    ->broadcast($sourcePlaylist->user)
                    ->sendToDatabase($sourcePlaylist->user);

                return;
            }
        }

        // The Rust worker makes the writes and finishes the job (group tags, EPG cache file,
        // notification)
        try {
            app(RustWorker::class)->push('playlist.copy-attributes', [
                'options' => $this->rustOptions($sourcePlaylist, $playlist),
                'timezone' => date_default_timezone_get(),
                'context' => ['source_id' => $sourcePlaylist->id, 'target_id' => $playlist->id, 'migration_mode' => $this->migrationMode],
            ]);
        } catch (\Exception $e) {
            $this->notifyFailed($sourcePlaylist, $playlist, $e);
        }
    }

    /**
     * The writes for the Rust worker's `playlist.copy-attributes`: the attribute mapping, the
     * match attributes and, for a migration, its resolved pairs.
     *
     * @return array<string, mixed>
     */
    private function rustOptions(Playlist $sourcePlaylist, Playlist $playlist): array
    {
        $mapping = [];
        foreach ($this->getAttributeMapping() as $source => $targets) {
            $mapping[] = ['source' => $source, 'targets' => (array) $targets, 'fallback' => is_array($targets)];
        }

        return [
            'source_id' => $sourcePlaylist->id,
            'target_id' => $playlist->id,
            'target_user_id' => $playlist->user_id,
            'mapping' => $mapping,
            'match_attributes' => array_values($this->channelMatchAttributes),
            'create_if_missing' => $this->createIfMissing,
            'overwrite' => $this->overwrite,
            'migration' => $this->migrationMode ? [
                'pairs' => $this->resolveMigrationPairs($sourcePlaylist, $playlist),
                'preserve_epg' => $this->preserveEpg,
                'disable_target_only' => $this->disableTargetOnly,
                'migrate_custom_playlists' => $this->migrateCustomPlaylists,
            ] : null,
        ];
    }

    /**
     * The failure log and notification.
     */
    public function notifyFailed(Playlist $sourcePlaylist, Playlist $playlist, \Throwable $e): void
    {
        // Log the error
        Log::error('Error copying attributes to playlist: '.$e->getMessage());

        // Notify the user of the failure
        Notification::make()
            ->danger()
            ->title('Error copying playlist settings')
            ->body("There was an error copying the \"{$sourcePlaylist->name}\" settings to \"{$playlist->name}\". Please try again.")
            ->broadcast($sourcePlaylist->user)
            ->sendToDatabase($sourcePlaylist->user);
    }

    /**
     * Normalize the source->target mapping for migration mode. When the interactive UI supplies
     * an explicit $resolvedMap it is authoritative; otherwise the planner computes it.
     *
     * @return array<int, array{source_id: int, target_id: int, epg_channel_id: int|null, epg_confirmed: bool}>
     */
    private function resolveMigrationPairs(Playlist $sourcePlaylist, Playlist $targetPlaylist): array
    {
        if (is_array($this->resolvedMap)) {
            $pairs = [];
            foreach ($this->resolvedMap as $entry) {
                if (empty($entry['source_id']) || empty($entry['target_id'])) {
                    continue;
                }
                $pairs[] = [
                    'source_id' => (int) $entry['source_id'],
                    'target_id' => (int) $entry['target_id'],
                    'epg_channel_id' => isset($entry['epg_channel_id']) && $entry['epg_channel_id'] !== null
                        ? (int) $entry['epg_channel_id']
                        : null,
                    'epg_confirmed' => (bool) ($entry['epg_confirmed'] ?? false),
                ];
            }

            return $pairs;
        }

        $plan = app(ProviderMigrationPlanner::class)->plan($sourcePlaylist, $targetPlaylist->id, [
            'preserve_epg' => $this->preserveEpg,
        ]);

        $pairs = [];
        foreach ($plan['matched'] as $row) {
            $epg = $row['epg'] ?? null;
            $pairs[] = [
                'source_id' => (int) $row['source']['id'],
                'target_id' => (int) $row['target']['id'],
                'epg_channel_id' => $epg && in_array($epg['status'], ['ok', 'conflict'], true)
                    ? ($epg['proposed_epg_channel_id'] ?? null)
                    : null,
                // Auto (non-interactive) migrations never silently replace an existing mapping.
                'epg_confirmed' => false,
            ];
        }

        return $pairs;
    }

    /**
     * Get the mapping of source fields to target custom fields
     */
    private function getAttributeMapping(): array
    {
        $mapping = [];

        // If copying all attributes, include all supported attributes
        if ($this->allAttributes) {
            return [
                'logo_internal' => 'logo',  // Special case: logo_internal (source) -> logo (custom override)
                'name' => ['name_custom', 'name'], // Prefer custom, fallback to base
                'title' => ['title_custom', 'title'], // Prefer custom, fallback to base
                'stream_id' => ['stream_id_custom', 'stream_id'], // Prefer custom, fallback to base
                'station_id' => 'station_id',
                'enabled' => 'enabled',
                'group' => 'group',
                'shift' => 'shift',
                'channel' => 'channel',
                'sort' => 'sort',
            ];
        }

        // Map selected attributes to their custom field equivalents
        foreach ($this->channelAttributes as $attribute) {
            switch ($attribute) {
                // Handle special cases first. Accept both the UI option key ('logo_internal')
                // and the shorthand ('logo'); both mean "copy the source imported logo into the
                // target custom logo override".
                case 'logo':
                case 'logo_internal':
                    $mapping['logo_internal'] = 'logo';
                    break;

                    // Then custom field mappings
                case 'name':
                    $mapping['name'] = ['name_custom', 'name']; // Prefer custom, fallback to base
                    break;
                case 'title':
                    $mapping['title'] = ['title_custom', 'title']; // Prefer custom, fallback to base
                    break;
                case 'stream_id':
                    $mapping['stream_id'] = ['stream_id_custom', 'stream_id']; // Prefer custom, fallback to base
                    break;

                    // And finally, direct mappings without custom fields
                case 'enabled':
                case 'station_id':
                case 'group':
                case 'shift':
                case 'channel':
                case 'sort':
                    $mapping[$attribute] = $attribute;
                    break;
            }
        }

        return $mapping;
    }
}
