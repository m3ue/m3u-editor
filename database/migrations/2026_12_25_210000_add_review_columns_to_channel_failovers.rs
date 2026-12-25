//! What a source's failover review needs to know of a link: whether a regex pattern matched its
//! channels, whose stream ids then say nothing, and when its owner was last told it needs a look.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(
        r#"ALTER TABLE public.channel_failovers
            ADD COLUMN IF NOT EXISTS regex_matched boolean NOT NULL DEFAULT false,
            ADD COLUMN IF NOT EXISTS review_notified_at timestamp(0) without time zone"#,
    )
    .statement()
    .await?;
    Ok(())
}
