//! PHP's `2026_11_25_090000_add_m3u_url_template_to_playlist_aliases_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [r#"ALTER TABLE public.playlist_aliases ADD COLUMN IF NOT EXISTS m3u_url_template text"#] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
