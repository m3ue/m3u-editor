//! PHP's `2026_12_07_203032_widen_post_process_logs_message` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in
        [r#"ALTER TABLE public.post_process_logs ALTER COLUMN message TYPE text, ALTER COLUMN message DROP NOT NULL"#]
    {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
