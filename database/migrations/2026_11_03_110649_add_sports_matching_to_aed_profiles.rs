//! PHP's `2026_11_03_110649_add_sports_matching_to_aed_profiles` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"ALTER TABLE public.aed_profiles ADD COLUMN IF NOT EXISTS sports_matching boolean DEFAULT false NOT NULL, ADD COLUMN IF NOT EXISTS sports_league_ids json, ADD COLUMN IF NOT EXISTS sports_title_format character varying(255), ADD COLUMN IF NOT EXISTS sports_event_duration_minutes smallint"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
