//! PHP's `2026_12_11_090000_add_two_factor_columns_to_users_table` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
//!
//! Filament's app authentication secrets become Fortify's two factor secrets, confirmed, so
//! users who had set it up keep it (a secret that no longer decrypts is skipped).
use laravel::db::{self, Transaction};

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [
        r#"ALTER TABLE public.users ADD COLUMN IF NOT EXISTS two_factor_secret text, ADD COLUMN IF NOT EXISTS two_factor_recovery_codes text, ADD COLUMN IF NOT EXISTS two_factor_confirmed_at timestamp(0) without time zone"#,
    ] {
        tx.query(statement).statement().await?;
    }
    let users = db::query!(
        tx,
        "SELECT id, app_authentication_secret FROM users WHERE app_authentication_secret IS NOT NULL ORDER BY id"
    )
    .select()
    .await?;
    for user in users {
        let id: i64 = user.try_get("id")?;
        let stored: String = user.try_get("app_authentication_secret")?;
        let Ok(secret) = laravel::crypt::decrypt_string(&stored) else {
            continue;
        };
        let encrypted = laravel_fortify::Fortify::encrypt(&secret).await?;
        db::query!(
            tx,
            "UPDATE users SET two_factor_secret = {encrypted}, two_factor_confirmed_at = now() WHERE id = {id}"
        )
        .update()
        .await?;
    }
    Ok(())
}
