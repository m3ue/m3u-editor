//! Only a newly created automatic link has an owner. Existing links may have
//! been entered by hand, so never infer ownership from their sort or metadata.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(
        "ALTER TABLE channel_failovers ADD COLUMN auto_merge_playlist_id bigint
         REFERENCES playlists(id) ON DELETE SET NULL",
    )
    .statement()
    .await?;
    Ok(())
}
