<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Support\Facades\DB;

return new class extends Migration
{
    /**
     * A recorded episode's info.tmdb_id was its show's (#2000): the episode's own
     * instead, from its TMDB match or its recording's, or none. The recording can
     * be gone, and its show's ID then comes from the series.
     */
    public function up(): void
    {
        DB::table('episodes')
            ->leftJoin('series', 'series.id', '=', 'episodes.series_id')
            ->leftJoin('dvr_recordings', 'dvr_recordings.id', '=', 'episodes.dvr_recording_id')
            ->where('episodes.import_batch_no', 'dvr')
            ->select([
                'episodes.id',
                'episodes.info',
                'episodes.tmdb_id',
                'series.tmdb_id as series_show_id',
                'dvr_recordings.metadata as recording_metadata',
            ])
            ->chunkById(500, function ($episodes): void {
                foreach ($episodes as $episode) {
                    $info = json_decode($episode->info ?? '', true);
                    $recording = json_decode($episode->recording_metadata ?? '', true);
                    $stored = is_array($info) ? ($info['tmdb_id'] ?? null) : null;
                    $showIds = array_filter([$recording['tmdb']['id'] ?? null, $episode->series_show_id]);

                    if (! is_scalar($stored) || ! in_array((string) $stored, array_map(strval(...), $showIds), true)) {
                        continue;
                    }

                    $info['tmdb_id'] = $episode->tmdb_id ?: ($recording['tmdb_episode']['id'] ?? null);
                    DB::table('episodes')->where('id', $episode->id)->update(['info' => json_encode($info)]);
                }
            }, 'episodes.id', 'id');
    }

    /**
     * Irreversible: the show's ID stays on the series.
     */
    public function down(): void
    {
        //
    }
};
