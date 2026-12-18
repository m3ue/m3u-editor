//! PHP's `2026_11_04_074946_add_file_missing_since_to_dvr_recordings_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"ALTER TABLE public.dvr_recordings ADD COLUMN IF NOT EXISTS file_missing_since timestamp(0) without time zone"#,
        r#"CREATE INDEX dvr_recordings_setting_file_path_idx ON public.dvr_recordings USING btree (dvr_setting_id, file_path);"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
