use laravel::db::Transaction;

/// A plugin's keyed entries per user (`ctx.store`, expiring at a Unix time) and the names its
/// runs hold (`ctx.locks`).
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query(
        "CREATE TABLE extension_plugin_entries (
            extension_plugin_id bigint NOT NULL REFERENCES extension_plugins(id) ON DELETE CASCADE,
            user_id bigint NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            key varchar(255) NOT NULL,
            value jsonb NOT NULL,
            expires_at bigint,
            PRIMARY KEY (extension_plugin_id, user_id, key)
        )",
    )
    .statement()
    .await?;
    tx.query("CREATE INDEX extension_plugin_entries_expires_at_index ON extension_plugin_entries (expires_at)")
        .statement()
        .await?;
    tx.query(
        "CREATE TABLE extension_plugin_locks (
            extension_plugin_id bigint NOT NULL REFERENCES extension_plugins(id) ON DELETE CASCADE,
            name varchar(255) NOT NULL,
            extension_plugin_run_id bigint NOT NULL REFERENCES extension_plugin_runs(id) ON DELETE CASCADE,
            PRIMARY KEY (extension_plugin_id, name)
        )",
    )
    .statement()
    .await?;
    Ok(())
}
