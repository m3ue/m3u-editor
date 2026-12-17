//! PHP's `2026_11_20_082601_add_catchup_channel_id_to_channels_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
//!
//! It runs outside a transaction, so its index builds without locking `channels`, and each
//! step is safe to repeat.
use laravel::db::{self, AssertSqlSafe, Connection};

pub async fn migrate(db: &Connection) -> laravel::Result<()> {
    for statement in [
        r#"ALTER TABLE public.channels ADD COLUMN IF NOT EXISTS catchup_channel_id bigint"#,
        r#"DO $$
        BEGIN
            ALTER TABLE ONLY public.channels
                ADD CONSTRAINT channels_catchup_channel_id_foreign FOREIGN KEY (catchup_channel_id) REFERENCES public.channels(id) ON DELETE SET NULL NOT VALID;
        EXCEPTION WHEN duplicate_object THEN NULL;
        END $$"#,
    ] {
        db.query(statement).statement().await?;
    }
    for (name, create) in [(
        "channels_catchup_channel_id_index",
        r#"CREATE INDEX CONCURRENTLY IF NOT EXISTS channels_catchup_channel_id_index ON public.channels USING btree (catchup_channel_id);"#,
    )] {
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
