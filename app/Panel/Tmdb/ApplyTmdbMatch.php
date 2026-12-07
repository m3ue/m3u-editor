<?php

namespace App\Panel\Tmdb;

use App\Models\Category;
use App\Models\Channel;
use App\Models\Group;
use App\Models\Series;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\TmdbService;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Validator;
use Illuminate\Validation\Rule;

/**
 * Manual TMDB search: links a VOD channel ('vod') or series ('series') to the TMDB title the
 * user picked and applies its full metadata. `applied` is false when TMDB couldn't be read.
 */
class ApplyTmdbMatch extends PanelAction
{
    public const PATH = 'tmdb/apply';

    /**
     * @param  array<string, mixed>  $input
     * @return array{applied: bool, name?: string|null, title?: string|null, tmdb_id?: int}
     */
    public function handle(User $user, array $input): array
    {
        $validated = Validator::make($input, [
            'type' => ['required', Rule::in(['vod', 'series'])],
            'id' => ['required', 'integer'],
            'tmdb_id' => ['required', 'integer'],
        ])->validate();
        $tmdbId = (int) $validated['tmdb_id'];
        $tmdbService = app(TmdbService::class);

        if ($validated['type'] === 'vod') {
            return $this->applyVodMetadata($tmdbService, $this->authorizedOne($user, $validated['id'], Channel::class), $tmdbId);
        }

        return $this->applySeriesMetadata($tmdbService, $this->authorizedOne($user, $validated['id'], Series::class), $tmdbId);
    }

    /**
     * Fetch full metadata from TMDB and apply it to a VOD channel.
     *
     * @return array{applied: bool, name?: string|null, title?: string|null, tmdb_id?: int}
     */
    private function applyVodMetadata(TmdbService $tmdbService, Channel $vod, int $tmdbId): array
    {
        $metadata = $tmdbService->applyMovieSelection($tmdbId);
        if (! $metadata) {
            return ['applied' => false];
        }

        $info = $vod->info ?? [];
        $updateData = [
            'tmdb_id' => $metadata['tmdb_id'],
        ];

        if (! empty($metadata['imdb_id'])) {
            $updateData['imdb_id'] = $metadata['imdb_id'];
        }

        $info['tmdb_id'] = $metadata['tmdb_id'];
        if (! empty($metadata['imdb_id'])) {
            $info['imdb_id'] = $metadata['imdb_id'];
        }

        // Fetch full movie details to populate metadata
        $details = $tmdbService->getMovieDetails($tmdbId);
        if ($details) {
            if (! empty($details['imdb_id']) && empty($updateData['imdb_id'])) {
                $updateData['imdb_id'] = $details['imdb_id'];
                $info['imdb_id'] = $details['imdb_id'];
            }

            if (! empty($details['poster_url'])) {
                $info['cover_big'] = $details['poster_url'];
            }

            if (! empty($details['overview'])) {
                $info['plot'] = $details['overview'];
            }

            if (! empty($details['genres']) && (empty($info['genre']) || $info['genre'] === 'Uncategorized')) {
                $info['genre'] = $details['genres'];

                $primaryGenre = is_string($details['genres'])
                    ? explode(', ', $details['genres'])[0]
                    : (is_array($details['genres']) ? $details['genres'][0] : null);

                if ($primaryGenre && ($vod->group === 'Uncategorized' || $vod->group_internal === 'Uncategorized')) {
                    $group = Group::firstOrCreate(
                        [
                            'playlist_id' => $vod->playlist_id,
                            'name' => $primaryGenre,
                        ],
                        [
                            'name_internal' => $primaryGenre,
                            'user_id' => $vod->user_id,
                            'type' => 'vod',
                        ]
                    );
                    $updateData['group'] = $primaryGenre;
                    $updateData['group_internal'] = $primaryGenre;
                    $updateData['group_id'] = $group->id;
                }
            }

            if (! empty($details['release_date'])) {
                $info['release_date'] = $details['release_date'];
            }

            if (! empty($details['release_date']) && empty($vod->year)) {
                $updateData['year'] = substr($details['release_date'], 0, 4);
            }

            if (! empty($details['vote_average'])) {
                $info['rating'] = $details['vote_average'];
                $info['vote_count'] = $details['vote_count'] ?? null;
            }

            if (! empty($details['backdrop_url'])) {
                $info['backdrop_path'] = [$details['backdrop_url']];
            }

            if (! empty($details['logo_url'])) {
                $info['clearlogo'] = $details['logo_url'];
            }

            if (! empty($details['cast'])) {
                $info['cast'] = is_array($details['cast']) ? implode(', ', $details['cast']) : $details['cast'];
            }

            if (! empty($details['cast_list'])) {
                $info['cast_list'] = $details['cast_list'];
            }

            // Always set, even to an empty array: it doubles as the "TMDB has been
            // checked" sentinel FetchTmdbIds' on-demand backfill gate relies on.
            $info['related_tmdb'] = $details['recommendations'] ?? [];

            if (! empty($details['director'])) {
                $info['director'] = is_array($details['director']) ? implode(', ', $details['director']) : $details['director'];
            }

            if (! empty($details['youtube_trailer'])) {
                $info['youtube_trailer'] = $details['youtube_trailer'];
            }

            if (! empty($details['certification'])) {
                $info['mpaa_rating'] = $details['certification'];
            }

            // Always set, even to null: the on-demand backfill sentinel.
            $info['tmdb_certification'] = $details['certification'] ?? null;
            $info['studios'] = ($details['studios'] ?? []) ?: ($info['studios'] ?? []);

            if (! empty($details['runtime']) && empty($info['duration_secs'])) {
                $runtimeMinutes = (int) $details['runtime'];
                $runtimeSeconds = $runtimeMinutes * 60;
                $info['duration_secs'] = $runtimeSeconds;
                $info['duration'] = gmdate('H:i:s', $runtimeSeconds);
                $info['episode_run_time'] = $runtimeMinutes;
            }
        }

        $updateData['info'] = $info;

        // Update logo from TMDB poster if empty
        if (! empty($info['cover_big']) && empty($vod->logo)) {
            $updateData['logo'] = $info['cover_big'];
        }
        if (! empty($info['cover_big']) && empty($vod->logo_internal)) {
            $updateData['logo_internal'] = $info['cover_big'];
        }

        // Set display title to TMDB title (manual match = user intent to correct the title)
        $tmdbTitle = $details['title'] ?? $metadata['title'] ?? null;
        if ($tmdbTitle) {
            $updateData['title_custom'] = $tmdbTitle;
        }

        $updateData['last_metadata_fetch'] = now();

        $vod->update($updateData);

        $vodName = $vod->title_custom ?: $vod->title ?: $vod->name;

        Log::info('Manual TMDB search: Applied full metadata to VOD', [
            'vod_id' => $vod->id,
            'vod_name' => $vodName,
            'tmdb_id' => $metadata['tmdb_id'],
            'imdb_id' => $metadata['imdb_id'] ?? null,
            'has_details' => $details !== null,
        ]);

        return ['applied' => true, 'name' => $vodName, 'title' => $tmdbTitle, 'tmdb_id' => $metadata['tmdb_id']];
    }

    /**
     * Fetch full metadata from TMDB and apply it to a series.
     *
     * @return array{applied: bool, name?: string|null, title?: string|null, tmdb_id?: int}
     */
    private function applySeriesMetadata(TmdbService $tmdbService, Series $series, int $tmdbId): array
    {
        $metadata = $tmdbService->applyTvSeriesSelection($tmdbId);
        if (! $metadata) {
            return ['applied' => false];
        }

        $updateData = [
            'tmdb_id' => $metadata['tmdb_id'],
            'last_metadata_fetch' => now(),
        ];

        if (! empty($metadata['tvdb_id'])) {
            $updateData['tvdb_id'] = $metadata['tvdb_id'];
        }
        if (! empty($metadata['imdb_id'])) {
            $updateData['imdb_id'] = $metadata['imdb_id'];
        }

        $seriesMetadata = $series->metadata ?? [];
        $seriesMetadata['tmdb_id'] = $metadata['tmdb_id'];
        if (! empty($metadata['tvdb_id'])) {
            $seriesMetadata['tvdb_id'] = $metadata['tvdb_id'];
        }
        if (! empty($metadata['imdb_id'])) {
            $seriesMetadata['imdb_id'] = $metadata['imdb_id'];
        }

        // Fetch full series details to populate metadata
        $details = $tmdbService->getTvSeriesDetails($tmdbId);
        if ($details) {
            if (! empty($details['tvdb_id']) && empty($updateData['tvdb_id'])) {
                $updateData['tvdb_id'] = $details['tvdb_id'];
                $seriesMetadata['tvdb_id'] = $details['tvdb_id'];
            }
            if (! empty($details['imdb_id']) && empty($updateData['imdb_id'])) {
                $updateData['imdb_id'] = $details['imdb_id'];
                $seriesMetadata['imdb_id'] = $details['imdb_id'];
            }

            if (! empty($details['poster_url'])) {
                $updateData['cover'] = $details['poster_url'];
            }

            if (! empty($details['overview'])) {
                $updateData['plot'] = $details['overview'];
            }

            if (! empty($details['genres']) && (empty($series->genre) || ($series->genre ?? '') === 'Uncategorized')) {
                $updateData['genre'] = $details['genres'];

                $primaryGenre = is_string($details['genres'])
                    ? explode(', ', $details['genres'])[0]
                    : (is_array($details['genres']) ? $details['genres'][0] : null);

                if ($primaryGenre) {
                    $currentCategory = $series->category_id ? Category::find($series->category_id) : null;
                    if (! $currentCategory || $currentCategory->name === 'Uncategorized') {
                        $category = Category::firstOrCreate(
                            [
                                'playlist_id' => $series->playlist_id,
                                'name' => $primaryGenre,
                            ],
                            [
                                'name_internal' => $primaryGenre,
                                'user_id' => $series->user_id,
                            ]
                        );
                        $updateData['category_id'] = $category->id;
                        $updateData['source_category_id'] = $category->id;
                    }
                }
            }

            if (! empty($details['first_air_date']) && empty($series->release_date)) {
                $updateData['release_date'] = $details['first_air_date'];
            }

            if (! empty($details['vote_average']) && empty($series->rating)) {
                $updateData['rating'] = $details['vote_average'];
                $seriesMetadata['vote_count'] = $details['vote_count'] ?? null;
            }

            // The column is cast to an array: a list, not JSON text (which it stored as a
            // string).
            if (! empty($details['backdrop_url'])) {
                $updateData['backdrop_path'] = [$details['backdrop_url']];
            }

            if (! empty($details['logo_url'])) {
                $seriesMetadata['clearlogo'] = $details['logo_url'];
            }

            if (! empty($details['cast'])) {
                $updateData['cast'] = is_array($details['cast']) ? implode(', ', $details['cast']) : $details['cast'];
            }

            if (! empty($details['cast_list'])) {
                $seriesMetadata['cast_list'] = $details['cast_list'];
            }

            // Always set, even to null/[]: together they're the on-demand backfill sentinel.
            $seriesMetadata['content_rating'] = $details['certification'] ?? null;
            $seriesMetadata['networks'] = ($details['networks'] ?? []) ?: ($seriesMetadata['networks'] ?? []);

            // Always set, even to an empty array: it doubles as the "TMDB has been
            // checked" sentinel FetchTmdbIds' on-demand backfill gate relies on.
            $seriesMetadata['related_tmdb'] = $details['recommendations'] ?? [];

            if (! empty($details['director'])) {
                $updateData['director'] = is_array($details['director']) ? implode(', ', $details['director']) : $details['director'];
            }

            if (! empty($details['youtube_trailer'])) {
                $updateData['youtube_trailer'] = $details['youtube_trailer'];
            }
        }

        $updateData['metadata'] = $seriesMetadata;

        // Set series name to TMDB name (manual match = user intent to correct the name)
        $tmdbName = $details['name'] ?? $metadata['name'] ?? null;
        if ($tmdbName) {
            $updateData['name'] = $tmdbName;
        }

        $series->update($updateData);

        Log::info('Manual TMDB search: Applied full metadata to series', [
            'series_id' => $series->id,
            'series_name' => $series->name,
            'tmdb_id' => $metadata['tmdb_id'],
            'tvdb_id' => $metadata['tvdb_id'] ?? null,
            'imdb_id' => $metadata['imdb_id'] ?? null,
            'has_details' => $details !== null,
        ]);

        return ['applied' => true, 'name' => $series->name, 'title' => $tmdbName, 'tmdb_id' => $metadata['tmdb_id']];
    }
}
