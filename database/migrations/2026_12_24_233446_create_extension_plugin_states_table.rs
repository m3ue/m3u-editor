use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(
        "CREATE TABLE extension_plugin_states (
            extension_plugin_id bigint NOT NULL REFERENCES extension_plugins(id) ON DELETE CASCADE,
            user_id bigint NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            revision bigint NOT NULL,
            data jsonb NOT NULL,
            PRIMARY KEY (extension_plugin_id, user_id)
        )",
    )
    .statement()
    .await?;
    Ok(())
}
