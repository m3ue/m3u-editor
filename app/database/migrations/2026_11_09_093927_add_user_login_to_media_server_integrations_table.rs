//! PHP's `2026_11_09_093927_add_user_login_to_media_server_integrations_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"ALTER TABLE public.media_server_integrations ADD COLUMN IF NOT EXISTS auth_method character varying(255) DEFAULT 'api_key'::character varying NOT NULL, ADD COLUMN IF NOT EXISTS server_username character varying(255), ADD COLUMN IF NOT EXISTS server_user_id character varying(255)"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
