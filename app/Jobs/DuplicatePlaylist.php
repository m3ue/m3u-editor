<?php

namespace App\Jobs;

use App\Models\Bouquet;
use App\Models\Playlist;
use App\Services\RustWorker;
use Exception;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\Str;

class DuplicatePlaylist implements ShouldQueue
{
    use Queueable;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public Playlist $playlist,
        public ?string $name = null,
    ) {
        //
    }

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        // The Rust worker makes the copy; App\Jobs\RustWorker\PlaylistDuplicated notifies
        $rustWorker = app(RustWorker::class);
        if ($rustWorker->canHandOff($this)) {
            $rustWorker->push('playlist.duplicate', [
                'options' => ['playlist_id' => $this->playlist->id, 'name' => $this->name ?? $this->playlist->name.' (Copy)'],
                'timezone' => date_default_timezone_get(),
                'context' => ['playlist_id' => $this->playlist->id],
            ]);

            return;
        }

        DB::beginTransaction();
        try {
            // Get the base playlist
            $playlist = $this->playlist;

            // Current timestamp
            $now = now();

            // Create a new playlist
            $newPlaylist = $playlist->replicate(except: [
                'id',
                'name',
                'uuid',
                'short_urls_enabled',
                'short_urls',
            ]);
            $newPlaylist->name = $this->name ?? $playlist->name.' (Copy)';
            $newPlaylist->uuid = Str::orderedUuid()->toString();
            $newPlaylist->created_at = $now;
            $newPlaylist->updated_at = $now;
            $newPlaylist->saveQuietly(); // Don't fire model events to prevent auto sync

            // Copy the "source" groups
            foreach ($playlist->sourceGroups()->orderBy('id')->get() as $source) {
                $newSource = $source->replicate(except: [
                    'id',
                    'playlist_id',
                ]);
                $newSource->playlist_id = $newPlaylist->id;
                $newSource->created_at = $now;
                $newSource->updated_at = $now;
                $newSource->save();
            }

            // Copy the "source" categories - the resolver rows a bouquet/alias category
            // filter matches series against (see PlaylistAlias::series(), which looks up
            // SourceCategory by playlist_id + name to resolve the raw provider category id
            // it then filters series.source_category_id by). Without these, a copied
            // bouquet's selected categories resolve to no ids on the new playlist, and an
            // alias built on the copy with that bouquet lists no series even though the
            // copied series themselves are present and enabled.
            foreach ($playlist->sourceCategories()->orderBy('id')->get() as $sourceCategory) {
                $newSourceCategory = $sourceCategory->replicate(except: [
                    'id',
                    'playlist_id',
                ]);
                $newSourceCategory->playlist_id = $newPlaylist->id;
                $newSourceCategory->created_at = $now;
                $newSourceCategory->updated_at = $now;
                $newSourceCategory->save();
            }

            // Every copy goes in source id order, so the copies' ids follow the source's

            // Copy the groups. parent_id is restored once every copy exists, a merged
            // child must point at the copied parent rather than the source playlist's.
            $newGroups = [];
            foreach ($playlist->groups()->orderBy('id')->get() as $group) {
                $newGroup = $group->replicate(except: [
                    'id',
                    'playlist_id',
                    'parent_id',
                ]);
                $newGroup->playlist_id = $newPlaylist->id;
                $newGroup->created_at = $now;
                $newGroup->updated_at = $now;
                $newGroup->save();
                $newGroups[$group->id] = ['copy' => $newGroup, 'parent_id' => $group->parent_id];

                // Copy the group channels
                foreach ($group->channels()->with(['failovers' => fn ($query) => $query->orderBy('id')])->orderBy('id')->get() as $channel) {
                    $newChannel = $channel->replicate(except: [
                        'id',
                        'uuid',
                        'group_id',
                        'playlist_id',
                    ]);
                    $newChannel->group_id = $newGroup->id;
                    $newChannel->uuid = Str::orderedUuid()->toString();
                    $newChannel->playlist_id = $newPlaylist->id;
                    $newChannel->created_at = $now;
                    $newChannel->updated_at = $now;
                    $newChannel->save();

                    // Copy the channel failovers
                    foreach ($channel->failovers as $failover) {
                        $newFailover = $failover->replicate(except: [
                            'id',
                            'channel_id',
                        ]);
                        $newFailover->channel_id = $newChannel->id; // Link to the new channel
                        $newFailover->created_at = $now;
                        $newFailover->updated_at = $now;
                        $newFailover->save();
                    }
                }
            }

            foreach ($newGroups as ['copy' => $newGroup, 'parent_id' => $parentId]) {
                if ($parentId !== null) {
                    $newGroup->parent_id = $newGroups[$parentId]['copy']->id;
                    $newGroup->save();
                }
            }

            // Copy the playlist's bouquets (groups replicate with identical names,
            // so the name-based selections stay valid). No alias attachments.
            Bouquet::where('playlist_id', $playlist->id)
                ->orderBy('id')
                ->cursor()
                ->each(function (Bouquet $bouquet) use ($newPlaylist): void {
                    $copy = $bouquet->replicate(except: ['id']);
                    $copy->playlist_id = $newPlaylist->id;
                    // saveQuietly() bypasses the Bouquet::saving ownership guard by design - the
                    // copy keeps the source bouquet's user_id, and $newPlaylist replicated the
                    // same user_id, so the invariant already holds.
                    $copy->saveQuietly();
                });

            // Copy the categories. parent_id is restored once every copy exists, same as groups.
            $newCategories = [];
            foreach ($playlist->categories()->orderBy('id')->get() as $category) {
                $newCategory = $category->replicate(except: [
                    'id',
                    'playlist_id',
                    'parent_id',
                ]);
                $newCategory->playlist_id = $newPlaylist->id;
                $newCategory->created_at = $now;
                $newCategory->updated_at = $now;
                $newCategory->save();
                $newCategories[$category->id] = ['copy' => $newCategory, 'parent_id' => $category->parent_id];

                // Copy the category series
                foreach ($category->series()->orderBy('id')->get() as $series) {
                    $newSeries = $series->replicate(except: [
                        'id',
                        'category_id',
                        'playlist_id',
                    ]);
                    $newSeries->category_id = $newCategory->id;
                    $newSeries->playlist_id = $newPlaylist->id;
                    $newSeries->created_at = $now;
                    $newSeries->updated_at = $now;
                    $newSeries->save();

                    // Copy the series seasons
                    foreach ($series->seasons()->orderBy('id')->get() as $season) {
                        $newSeason = $season->replicate(except: [
                            'id',
                            'series_id',
                            'category_id',
                            'playlist_id',
                        ]);
                        $newSeason->series_id = $newSeries->id;
                        $newSeason->category_id = $newCategory->id;
                        $newSeason->playlist_id = $newPlaylist->id;
                        $newSeason->created_at = $now;
                        $newSeason->updated_at = $now;
                        $newSeason->save();

                        // Copy the season episodes
                        foreach ($season->episodes()->orderBy('id')->get() as $episode) {
                            $newEpisode = $episode->replicate(except: [
                                'id',
                                'season_id',
                                'series_id',
                                'playlist_id',
                            ]);
                            $newEpisode->season_id = $newSeason->id;
                            $newEpisode->series_id = $newSeries->id;
                            $newEpisode->playlist_id = $newPlaylist->id;
                            $newEpisode->created_at = $now;
                            $newEpisode->updated_at = $now;
                            $newEpisode->save();
                        }
                    }
                }
            }

            foreach ($newCategories as ['copy' => $newCategory, 'parent_id' => $parentId]) {
                if ($parentId !== null) {
                    $newCategory->parent_id = $newCategories[$parentId]['copy']->id;
                    $newCategory->save();
                }
            }

            // Note: Since PlaylistAuth can now only be assigned to one model at a time,
            // we skip copying auth assignments when duplicating playlists.
            // Users will need to manually assign auth to the duplicated playlist if needed.
            // This prevents conflicts with the unique constraint.

            // @TODO: Copy the uploaded file
            // // Copy uploaded file
            // if ($playlist->uploads && Storage::disk('local')->exists($playlist->uploads)) {
            //     // Copy the file to the new playlist
            //     Storage::disk('local')->copy($playlist->uploads, $newPlaylist->filePath);
            //     $newPlaylist->uploads = $newPlaylist->filePath;
            // }

            // Commit DB changes
            DB::commit();

            // Send notification
            self::notifyDuplicated($playlist, $newPlaylist->name);
        } catch (Exception $e) {
            DB::rollBack();

            self::notifyFailed($this->playlist, $e->getMessage());
        }
    }

    /**
     * The success notifications (also sent by App\Jobs\RustWorker\PlaylistDuplicated).
     */
    public static function notifyDuplicated(Playlist $playlist, string $newName): void
    {
        Notification::make()
            ->success()
            ->title('Playlist Duplicated')
            ->body("\"{$playlist->name}\" has been duplicated successfully.")
            ->broadcast($playlist->user);
        Notification::make()
            ->success()
            ->title('Playlist Duplicated')
            ->body("\"{$playlist->name}\" has been duplicated successfully, new playlist: \"{$newName}\"")
            ->sendToDatabase($playlist->user);
    }

    /**
     * The failure log and notifications (also sent by App\Jobs\RustWorker\PlaylistDuplicated).
     */
    public static function notifyFailed(Playlist $playlist, string $message): void
    {
        // Log the exception
        logger()->error("Error duplicating \"{$playlist->name}\": {$message}");

        // Send notification
        Notification::make()
            ->danger()
            ->title("Error duplicating \"{$playlist->name}\"")
            ->body('Please view your notifications for details.')
            ->broadcast($playlist->user);
        Notification::make()
            ->danger()
            ->title("Error duplicating \"{$playlist->name}\"")
            ->body($message)
            ->sendToDatabase($playlist->user);
    }
}
