//! PHP's `2026_11_26_090000_add_profiles_redirect_columns_to_playlists_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"ALTER TABLE public.playlists ADD COLUMN IF NOT EXISTS profiles_redirect boolean DEFAULT false NOT NULL, ADD COLUMN IF NOT EXISTS profiles_redirect_poll_provider boolean DEFAULT true NOT NULL, ADD COLUMN IF NOT EXISTS profiles_redirect_cache_seconds integer DEFAULT 10 NOT NULL, ADD COLUMN IF NOT EXISTS profiles_redirect_hold_seconds integer DEFAULT 3600 NOT NULL"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
