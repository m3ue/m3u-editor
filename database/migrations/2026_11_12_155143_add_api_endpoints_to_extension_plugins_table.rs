//! PHP's `2026_11_12_155143_add_api_endpoints_to_extension_plugins_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [r#"ALTER TABLE public.extension_plugins ADD COLUMN IF NOT EXISTS api_endpoints json"#] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
