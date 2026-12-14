//! Upgrades from the PHP app start at v0.14.0: the migrations after it are ported here (under
//! their PHP names, so an install runs only those it lacks), the ones before aren't. An older
//! database stops `migrate` here, before anything changes. A new database's squashed schema has
//! every PHP migration, so it never runs this.
use laravel::db::{self, Transaction};

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let baseline = "2026_10_28_081405_add_auto_sort_categories_to_playlists";
    let upgraded = db::query!(tx, "SELECT 1 FROM migrations WHERE migration = {baseline}")
        .select_one()
        .await?;
    if upgraded.is_none() {
        return Err(laravel::Error::msg(
            "This database is from a version of M3U Editor older than v0.14.0. Upgrade it to v0.14.9 (the last PHP release) first, start it once so its migrations run, then upgrade to this version.",
        ));
    }
    Ok(())
}
