<?php

namespace App\Pivots;

use App\Jobs\MatchMediaServerSources;
use App\Models\Channel;
use App\Models\Group;
use App\Models\MediaSourceMatch;
use App\Models\MergedPlaylist;
use App\Models\Playlist;
use App\Services\MediaSourceMatchService;
use Illuminate\Database\Eloquent\Relations\BelongsTo;
use Illuminate\Database\Eloquent\Relations\HasManyThrough;
use Illuminate\Database\Eloquent\Relations\Pivot;

class MergedPlaylistPivot extends Pivot
{
    protected $table = 'merged_playlist_playlist';

    /**
     * The attributes that should be cast to native types.
     *
     * @var array
     */
    protected $casts = [
        'include_live' => 'boolean',
        'include_vod' => 'boolean',
        'include_series' => 'boolean',
        'only_unmatched' => 'boolean',
    ];

    protected static function booted(): void
    {
        $rebuild = function (MergedPlaylistPivot $source): void {
            $playlistIds = self::query()->where('merged_playlist_id', $source->merged_playlist_id)
                ->pluck('playlist_id')->push($source->playlist_id)->unique();

            $consumers = Playlist::query()->whereIn('id', $playlistIds)
                ->where(fn ($query) => $query
                    ->whereIn('id', MediaSourceMatchService::matchingPlaylists()->select('playlists.id'))
                    ->orWhereIn('id', MediaSourceMatch::query()->select('playlist_id')))
                ->pluck('id');

            foreach ($consumers as $playlistId) {
                MatchMediaServerSources::dispatch((int) $playlistId)->afterCommit();
            }
        };

        static::saved($rebuild);
        static::deleted($rebuild);
    }

    public function playlist(): BelongsTo
    {
        return $this->belongsTo(Playlist::class);
    }

    public function mergedPlaylist(): BelongsTo
    {
        return $this->belongsTo(MergedPlaylist::class);
    }

    public function channels(): HasManyThrough
    {
        return $this->hasManyThrough(
            Channel::class,
            Playlist::class
        );
    }

    public function groups(): HasManyThrough
    {
        return $this->hasManyThrough(
            Group::class,
            Playlist::class
        );
    }

    public function enabledChannels(): HasManyThrough
    {
        return $this->channels()->where('enabled', true);
    }
}
