//! Marks the failover links made before the auto-merge recorded its own, which it may take over
//! when it would make the same link. Added as true, which PostgreSQL gives the rows already there
//! without rewriting the table, then false for every link made from here on.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(r#"ALTER TABLE public.channel_failovers ADD COLUMN IF NOT EXISTS origin_unknown boolean NOT NULL DEFAULT true"#)
        .statement()
        .await?;
    tx.query(r#"ALTER TABLE public.channel_failovers ALTER COLUMN origin_unknown SET DEFAULT false"#)
        .statement()
        .await?;
    Ok(())
}
