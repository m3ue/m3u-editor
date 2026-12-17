//! PHP's `2026_11_04_000000_add_sports_tsdb_settings` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"INSERT INTO public.settings ("group", name, locked, payload, created_at, updated_at) VALUES ('general', 'sports_tsdb_enabled', false, 'false'::json, now(), now()) ON CONFLICT DO NOTHING"#,
        r#"INSERT INTO public.settings ("group", name, locked, payload, created_at, updated_at) VALUES ('general', 'sports_tsdb_api_key', false, 'null'::json, now(), now()) ON CONFLICT DO NOTHING"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
