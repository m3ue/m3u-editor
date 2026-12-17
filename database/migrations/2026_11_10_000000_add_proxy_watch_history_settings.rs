//! PHP's `2026_11_10_000000_add_proxy_watch_history_settings` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"INSERT INTO public.settings ("group", name, locked, payload, created_at, updated_at) VALUES ('general', 'proxy_track_watch_history', false, 'false'::json, now(), now()) ON CONFLICT DO NOTHING"#,
        r#"INSERT INTO public.settings ("group", name, locked, payload, created_at, updated_at) VALUES ('general', 'proxy_watch_history_retention_days', false, '30'::json, now(), now()) ON CONFLICT DO NOTHING"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
