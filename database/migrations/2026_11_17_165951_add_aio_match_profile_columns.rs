//! PHP's `2026_11_17_165951_add_aio_match_profile_columns` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"ALTER TABLE public.media_server_integrations ADD COLUMN IF NOT EXISTS aiostreams_movie_profile_id bigint, ADD COLUMN IF NOT EXISTS aiostreams_series_profile_id bigint"#,
        r#"ALTER TABLE ONLY public.media_server_integrations
            ADD CONSTRAINT media_server_integrations_aiostreams_movie_profile_id_foreign FOREIGN KEY (aiostreams_movie_profile_id) REFERENCES public.aio_streams_match_profiles(id) ON DELETE SET NULL;"#,
        r#"ALTER TABLE ONLY public.media_server_integrations
            ADD CONSTRAINT media_server_integrations_aiostreams_series_profile_id_foreign FOREIGN KEY (aiostreams_series_profile_id) REFERENCES public.aio_streams_match_profiles(id) ON DELETE SET NULL;"#,
        r#"ALTER TABLE public.channels ADD COLUMN IF NOT EXISTS aio_match_profile_id bigint"#,
        r#"ALTER TABLE public.series ADD COLUMN IF NOT EXISTS aio_match_profile_id bigint"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
