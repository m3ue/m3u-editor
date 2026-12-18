//! PHP's `2026_12_01_082628_add_cache_prefetch_to_playlists_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"ALTER TABLE public.playlists ADD COLUMN IF NOT EXISTS cache_prefetch_episodes smallint DEFAULT '0'::smallint NOT NULL, ADD COLUMN IF NOT EXISTS cache_prefetch_keep_days smallint DEFAULT '3'::smallint NOT NULL"#,
        r#"ALTER TABLE public.cached_content_files ADD COLUMN IF NOT EXISTS last_played_at timestamp(0) without time zone"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
