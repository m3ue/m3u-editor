//! A recorded episode's `info.tmdb_id` was its show's (#2000): the episode's own instead, from its
//! TMDB match or its recording's, or none.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // Only the DVR's episodes, so few rows are locked however large the library is. The recording
    // can be gone, and its show's id then comes from the series. PostgreSQL can't read a key of
    // `json` holding a NUL or half a surrogate pair, so such a recording's metadata is left out.
    tx.query(
        r#"UPDATE public.episodes AS episode
            SET info = jsonb_set(
                episode.info,
                '{tmdb_id}',
                COALESCE(to_jsonb(NULLIF(episode.tmdb_id, 0)), recorded.episode_id, 'null'::jsonb)
            )
            FROM (
                SELECT episodes.id,
                    (recording.metadata #> '{tmdb_episode,id}')::jsonb AS episode_id,
                    recording.metadata #>> '{tmdb,id}' AS recorded_show_id,
                    series.tmdb_id AS series_show_id
                FROM public.episodes
                LEFT JOIN public.series ON series.id = episodes.series_id
                LEFT JOIN (
                    SELECT id,
                        CASE WHEN regexp_replace(
                            metadata::text,
                            '\\ud[89ab][0-9a-f]{2}\\ud[c-f][0-9a-f]{2}',
                            '',
                            'gi'
                        ) !~* '\\u(0000|d[89a-f])' THEN metadata END AS metadata
                    FROM public.dvr_recordings
                ) AS recording ON recording.id = episodes.dvr_recording_id
                WHERE episodes.import_batch_no = 'dvr'
            ) AS recorded
            WHERE episode.id = recorded.id
                AND episode.info ->> 'tmdb_id' IN (recorded.recorded_show_id, recorded.series_show_id)"#,
    )
    .statement()
    .await?;
    Ok(())
}
