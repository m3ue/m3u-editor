//! PHP's `2026_11_08_112417_add_playlist_auth_ids_to_device_authorizations_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [r#"ALTER TABLE public.device_authorizations ADD COLUMN IF NOT EXISTS playlist_auth_ids json"#] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
