//! PHP's `2026_11_26_120000_add_missing_foreign_key_indexes` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
//!
//! It runs outside a transaction, so its indexes build without locking their tables, and each
//! step is safe to repeat.
use laravel::db::{self, AssertSqlSafe, Connection};

pub async fn migrate(db: &Connection) -> laravel::Result<()> {
    for (name, create) in [
        (
            "channel_failovers_channel_id_index",
            r#"CREATE INDEX CONCURRENTLY IF NOT EXISTS channel_failovers_channel_id_index ON public.channel_failovers USING btree (channel_id);"#,
        ),
        (
            "channel_failovers_channel_failover_id_index",
            r#"CREATE INDEX CONCURRENTLY IF NOT EXISTS channel_failovers_channel_failover_id_index ON public.channel_failovers USING btree (channel_failover_id);"#,
        ),
        (
            "channel_scrubber_log_channels_channel_id_index",
            r#"CREATE INDEX CONCURRENTLY IF NOT EXISTS channel_scrubber_log_channels_channel_id_index ON public.channel_scrubber_log_channels USING btree (channel_id);"#,
        ),
        (
            "channel_scrubber_log_channels_channel_scrubber_log_id_index",
            r#"CREATE INDEX CONCURRENTLY IF NOT EXISTS channel_scrubber_log_channels_channel_scrubber_log_id_index ON public.channel_scrubber_log_channels USING btree (channel_scrubber_log_id);"#,
        ),
        (
            "channel_custom_playlist_custom_playlist_id_channel_id_index",
            r#"CREATE INDEX CONCURRENTLY IF NOT EXISTS channel_custom_playlist_custom_playlist_id_channel_id_index ON public.channel_custom_playlist USING btree (custom_playlist_id, channel_id);"#,
        ),
        (
            "series_custom_playlist_custom_playlist_id_series_id_index",
            r#"CREATE INDEX CONCURRENTLY IF NOT EXISTS series_custom_playlist_custom_playlist_id_series_id_index ON public.series_custom_playlist USING btree (custom_playlist_id, series_id);"#,
        ),
    ] {
        // A failed concurrent build leaves an invalid index behind (`dropInvalidIndex()`)
        let invalid = db::query!(db, "SELECT 1 FROM pg_index JOIN pg_class ON pg_class.oid = pg_index.indexrelid WHERE pg_class.relname = {name} AND NOT pg_index.indisvalid")
            .select_one()
            .await?;
        if invalid.is_some() {
            db.query(AssertSqlSafe(format!(
                "DROP INDEX CONCURRENTLY IF EXISTS public.\"{name}\""
            )))
            .statement()
            .await?;
        }
        db.query(create).statement().await?;
    }
    Ok(())
}
