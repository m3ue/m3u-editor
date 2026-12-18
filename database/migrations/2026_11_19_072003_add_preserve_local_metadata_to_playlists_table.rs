//! PHP's `2026_11_19_072003_add_preserve_local_metadata_to_playlists_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"ALTER TABLE public.playlists ADD COLUMN IF NOT EXISTS preserve_series_metadata boolean DEFAULT false NOT NULL, ADD COLUMN IF NOT EXISTS preserve_vod_metadata boolean DEFAULT false NOT NULL"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
