//! "Provider Source ID" as a playlist's Preferred TVG ID output (#1980).
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // Each table holds a user's handful of playlists, so checking its rows takes no time
    for statement in [
        "ALTER TABLE public.playlists
            DROP CONSTRAINT IF EXISTS playlists_id_channel_by_check,
            ADD CONSTRAINT playlists_id_channel_by_check
                CHECK (id_channel_by IN ('stream_id', 'source_id', 'channel_id', 'name', 'title', 'number'))",
        "ALTER TABLE public.custom_playlists
            DROP CONSTRAINT IF EXISTS custom_playlists_id_channel_by_check,
            ADD CONSTRAINT custom_playlists_id_channel_by_check
                CHECK (id_channel_by IN ('stream_id', 'source_id', 'channel_id', 'name', 'title', 'number'))",
        "ALTER TABLE public.merged_playlists
            DROP CONSTRAINT IF EXISTS merged_playlists_id_channel_by_check,
            ADD CONSTRAINT merged_playlists_id_channel_by_check
                CHECK (id_channel_by IN ('stream_id', 'source_id', 'channel_id', 'name', 'title', 'number'))",
    ] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
