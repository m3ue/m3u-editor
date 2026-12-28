//! Whether users who aren't admins may use private addresses, for servers and channels and for
//! playlist and EPG sources: off until an admin turns them on.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(
        r#"INSERT INTO public.settings ("group", name, locked, payload, created_at, updated_at) VALUES ('general', 'allow_private_addresses', false, 'false'::json, now(), now()), ('general', 'allow_private_sources', false, 'false'::json, now(), now()) ON CONFLICT DO NOTHING"#,
    )
    .statement()
    .await?;
    Ok(())
}
