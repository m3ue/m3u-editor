<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Schema;

return new class extends Migration
{
    /**
     * Playback prefetch: when an episode is played, queue the next
     * `cache_prefetch_episodes` episodes (0 = off). Prefetched files are
     * removed once they go `cache_prefetch_keep_days` without playback.
     * `cached_content_files.last_played_at` records the last cache hit.
     */
    public function up(): void
    {
        Schema::table('playlists', function (Blueprint $table): void {
            $table->unsignedSmallInteger('cache_prefetch_episodes')->default(0)->after('cache_retention_mode');
            $table->unsignedSmallInteger('cache_prefetch_keep_days')->default(3)->after('cache_prefetch_episodes');
        });

        Schema::table('cached_content_files', function (Blueprint $table): void {
            $table->timestamp('last_played_at')->nullable()->after('last_progress_at');
        });
    }

    public function down(): void
    {
        Schema::table('cached_content_files', function (Blueprint $table): void {
            $table->dropColumn('last_played_at');
        });

        Schema::table('playlists', function (Blueprint $table): void {
            $table->dropColumn(['cache_prefetch_episodes', 'cache_prefetch_keep_days']);
        });
    }
};
