//! PHP's `2026_11_27_103201_add_stream_type_to_channels_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [r#"ALTER TABLE public.channels ADD COLUMN IF NOT EXISTS stream_type character varying(255)"#] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
