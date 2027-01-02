use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(
        "CREATE TABLE extension_plugin_channel_holds (
            channel_id bigint PRIMARY KEY REFERENCES channels(id) ON DELETE CASCADE,
            extension_plugin_id bigint NOT NULL REFERENCES extension_plugins(id) ON DELETE RESTRICT,
            user_id bigint NOT NULL REFERENCES users(id) ON DELETE CASCADE
        )",
    )
    .statement()
    .await?;
    Ok(())
}
