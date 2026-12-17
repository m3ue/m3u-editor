//! PHP's `2026_11_08_073909_backfill_auto_sort_groups_for_m3u_playlists` migration,
//! for databases upgraded from the PHP app (a new database's squashed schema already has it). Its
//! SQL is the squashed schema's, so an upgraded database matches a new one.
use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for statement in [r#"UPDATE public.playlists SET auto_sort_groups = auto_sort WHERE xtream = false"#] {
        tx.query(statement).statement().await?;
    }
    Ok(())
}
