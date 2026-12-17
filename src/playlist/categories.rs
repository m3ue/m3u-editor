//! The series categories' actions (`App\Panel\Categories\...`, the category side of
//! `App\Panel\Merged\SyncMergedChildren`, and `MoveSeries`/`UpdateSeries` as the Categories
//! table runs them).

use laravel::db::Values;
use laravel::time::Timestamp;

use crate::models::{Category, Series};

/// `UpdateCategories` with `enabled`: set where it differs, 100 ids at a time. How many changed.
pub async fn set_enabled(ids: &[i64], enabled: bool, now: Timestamp) -> laravel::Result<u64> {
    let mut updated = 0;
    for chunk in ids.chunks(100) {
        updated += Category::query()
            .filter(Category::id.is_in(chunk.iter().copied()))
            .filter(Category::enabled.ne(enabled) | Category::enabled.is_null())
            .update_values(Values::new().set("enabled", enabled).set("updated_at", now))
            .await?;
    }
    Ok(updated)
}

/// `MoveSeries`: the series among `ids` on the category's playlist join it, 100 ids at a time,
/// only those not already in it changing. How many moved, and the names of those skipped (of
/// another playlist).
pub async fn move_series(ids: &[i64], category: &Category, now: Timestamp) -> laravel::Result<(u64, Vec<String>)> {
    let mut moved = 0;
    let mut skipped: Vec<String> = Vec::new();
    for chunk in ids.chunks(100) {
        let selected = || Series::query().filter(Series::id.is_in(chunk.iter().copied()));
        skipped.extend(
            selected()
                .filter(Series::playlist_id.is_distinct_from(category.playlist_id))
                .order_by(Series::id)
                .pluck(Series::name)
                .await?
                .into_iter()
                .map(Option::unwrap_or_default),
        );
        moved += selected()
            .filter(Series::playlist_id.eq(category.playlist_id) & Series::category_id.is_distinct_from(category.id))
            .update_values(Values::new().set("category_id", category.id).set("updated_at", now))
            .await?;
    }
    Ok((moved, skipped))
}

/// `CategoryResource::moveSeries()`: every series of the categories on the target's playlist
/// moves into it. The categories of another playlist are skipped, and returned for the warning.
pub async fn move_category_series(
    sources: &[Category],
    target: &Category,
    now: Timestamp,
) -> laravel::Result<Vec<Category>> {
    let (same, other): (Vec<&Category>, Vec<&Category>) = sources
        .iter()
        .partition(|category| category.playlist_id == target.playlist_id);
    let ids: Vec<i64> = Series::query()
        .filter(Series::category_id.is_in(same.iter().map(|category| category.id)))
        .pluck(Series::id)
        .await?;
    if !ids.is_empty() {
        move_series(&ids, target, now).await?;
    }
    Ok(other.into_iter().cloned().collect())
}

/// `CategoryResource::setSeriesEnabled()` (`UpdateSeries` with `enabled`): every series of the
/// categories, 100 ids at a time.
pub async fn set_series_enabled(categories: &[i64], enabled: bool, now: Timestamp) -> laravel::Result<u64> {
    let ids: Vec<i64> = Series::query()
        .filter(Series::category_id.is_in(categories.iter().copied()))
        .pluck(Series::id)
        .await?;
    let mut updated = 0;
    for chunk in ids.chunks(100) {
        updated += Series::query()
            .filter(Series::id.is_in(chunk.iter().copied()))
            .update_values(Values::new().set("enabled", enabled).set("updated_at", now))
            .await?;
    }
    Ok(updated)
}

/// `CategoryResource::enabledSeriesIds()`: the categories' enabled series, by id.
pub async fn enabled_series(categories: &[i64]) -> laravel::Result<Vec<i64>> {
    if categories.is_empty() {
        return Ok(Vec::new());
    }
    Series::query()
        .filter(Series::category_id.is_in(categories.iter().copied()))
        .filter(Series::enabled.eq(true))
        .order_by(Series::id.asc())
        .pluck(Series::id)
        .await
}

/// `SyncMergedChildren` for a merged category: its eligible children (non-merged, of its user
/// and playlist) merged in, releasing the rest with `detach_missing`. How many it merges.
pub async fn merge_children(
    merged: &Category,
    children: &[i64],
    detach_missing: bool,
    now: Timestamp,
) -> laravel::Result<i64> {
    if !merged.is_merged {
        return Ok(0);
    }

    // PHP's `where(column, null)` matches nothing, so a record without an owner or playlist
    // has no eligible children
    let eligible: Vec<i64> = match (merged.user_id, merged.playlist_id) {
        (Some(user_id), Some(playlist_id)) => {
            Category::query()
                .filter(Category::is_merged.eq(false))
                .filter(Category::user_id.eq(user_id) & Category::playlist_id.eq(playlist_id))
                .filter(Category::id.is_in(children.iter().copied()))
                .pluck(Category::id)
                .await?
        }
        _ => Vec::new(),
    };

    if detach_missing {
        let mut current = Category::query().filter(Category::parent_id.eq(merged.id));
        if !eligible.is_empty() {
            current = current.filter(Category::id.is_not_in(eligible.iter().copied()));
        }
        current
            .update_values(Values::new().set("parent_id", None::<i64>).set("updated_at", now))
            .await?;
    }
    if !eligible.is_empty() {
        Category::query()
            .filter(Category::id.is_in(eligible.iter().copied()))
            .update_values(Values::new().set("parent_id", merged.id).set("updated_at", now))
            .await?;
    }

    Ok(Category::query()
        .filter(Category::parent_id.eq(merged.id))
        .count()
        .await? as i64)
}
