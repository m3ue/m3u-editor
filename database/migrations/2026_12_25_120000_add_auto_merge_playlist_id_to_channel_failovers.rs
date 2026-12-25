//! The playlist whose auto-merge made a failover link, so its next full merge can remove the
//! ones it no longer makes. Null for every link made before this, by hand or through the API,
//! which no merge cleans up. A nullable column with no default, so the table isn't rewritten.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(
        r#"ALTER TABLE public.channel_failovers ADD COLUMN IF NOT EXISTS auto_merge_playlist_id bigint REFERENCES public.playlists(id) ON DELETE SET NULL"#,
    )
    .statement()
    .await?;
    Ok(())
}
