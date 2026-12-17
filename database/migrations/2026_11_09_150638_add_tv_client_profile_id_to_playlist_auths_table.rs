//! PHP's `2026_11_09_150638_add_tv_client_profile_id_to_playlist_auths_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"ALTER TABLE public.playlist_auths ADD COLUMN IF NOT EXISTS tv_client_profile_id bigint"#,
        r#"ALTER TABLE ONLY public.playlist_auths
            ADD CONSTRAINT playlist_auths_tv_client_profile_id_foreign FOREIGN KEY (tv_client_profile_id) REFERENCES public.tv_client_profiles(id) ON DELETE SET NULL;"#,
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
