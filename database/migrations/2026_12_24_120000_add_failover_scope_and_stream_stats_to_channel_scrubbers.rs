//! A scrubber may check the channels in use (enabled ones, both sides of every failover and the
//! ones found dead since `recovery_reset_at`) rather than only enabled or all, and save the
//! stream stats its FFprobe checks read.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(
        r#"ALTER TABLE public.channel_scrubbers ADD COLUMN IF NOT EXISTS scan_failovers boolean DEFAULT false NOT NULL, ADD COLUMN IF NOT EXISTS recovery_reset_at timestamp(0) without time zone, ADD COLUMN IF NOT EXISTS save_stream_stats boolean DEFAULT false NOT NULL"#,
    )
    .statement()
    .await?;
    Ok(())
}
