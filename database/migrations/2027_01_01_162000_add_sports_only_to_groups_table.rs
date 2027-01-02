//! Marks live groups whose enabled channels stay out of playlist outputs and channel lists
//! while remaining visible to Sports matching and playable when opened from Sports.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(r#"ALTER TABLE public.groups ADD COLUMN IF NOT EXISTS sports_only boolean NOT NULL DEFAULT false"#)
        .statement()
        .await?;
    Ok(())
}
