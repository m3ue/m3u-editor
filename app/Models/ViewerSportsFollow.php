<?php

namespace App\Models;

use Illuminate\Database\Eloquent\Factories\HasFactory;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;

/**
 * A team a viewer follows on the M3U TV Sports screen ("My Teams"), synced
 * across that viewer's devices.
 */
class ViewerSportsFollow extends Model
{
    use HasFactory;

    protected $fillable = [
        'playlist_viewer_id',
        'team_key',
        'league_id',
        'team_id',
        'name',
        'followed_at',
    ];

    protected $casts = [
        'followed_at' => 'datetime',
    ];

    protected static function booted(): void
    {
        // Stamped in the app's timezone like created_at: the column's CURRENT_TIMESTAMP
        // default is the database session's clock, read back offset by the difference
        static::creating(function (self $follow): void {
            $follow->followed_at ??= $follow->freshTimestamp();
        });
    }

    public function viewer(): BelongsTo
    {
        return $this->belongsTo(PlaylistViewer::class, 'playlist_viewer_id');
    }
}
