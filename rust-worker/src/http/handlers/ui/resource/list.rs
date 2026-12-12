//! What the list pages share: the selected rows a bulk action posts, where a delete goes after,
//! and the status, time and timestamp formats their columns and actions use.

use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;

use crate::support::settings::GeneralSettings;
use crate::support::{app_time, carbon};

/// The rows a bulk action applies to, by key.
#[laravel::input]
#[validate(anyone)]
pub struct Selected {
    #[validate(required)]
    pub(crate) keys: Vec<String>,
}

/// Where a delete goes after: back, or (from the record's own page) to the list.
#[laravel::query]
pub struct AfterDelete {
    pub(crate) to: Option<String>,
}

/// Which page an action was run from: a record's view page (`?from=view`) words its toast for
/// the page it stays on.
#[laravel::query]
pub struct ActionFrom {
    pub(crate) from: Option<String>,
}

impl ActionFrom {
    pub(crate) fn view(&self) -> bool {
        self.from.as_deref() == Some("view")
    }
}

/// `Status::getLabel()`.
pub(crate) fn status_label(status: &str) -> String {
    match status {
        "pending" => "Pending",
        "processing" => "Processing",
        "completed" => "Completed",
        "failed" => "Failed",
        "cancelled" => "Cancelled",
        other => other,
    }
    .to_owned()
}

/// `gmdate('H:i:s', (int) $state)`.
pub(crate) fn sync_time(seconds: f64) -> String {
    let seconds = (seconds as i64).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", seconds / 3600, seconds % 3600 / 60, seconds % 60)
}

/// Now, as the editor writes it (Eloquent's `freshTimestamp()`).
pub(crate) async fn fresh_timestamp() -> laravel::Result<Timestamp> {
    let timezone = GeneralSettings::load().await?.timezone();
    Ok(app_time::to_second(app_time::now(&timezone)))
}

/// `->since()`: how long ago, as Carbon's `diffForHumans()` says it.
pub(crate) fn since(at: Timestamp, now: Timestamp, timezone: &TimeZone) -> String {
    // The column holds the editor's wall clock, which reads back as UTC
    let at = app_time::from_wall_clock(at, timezone);
    format!("{} ago", carbon::diff_for_humans(at, now))
}

/// `ReordersVisiblePage::reorderTable()`'s splice: the dragged page's keys put back into the
/// places they held in the whole list (every page, in its current order), in their new order.
pub(crate) fn splice_order(all: &mut [i64], dragged: &[i64]) {
    let moved: std::collections::HashSet<i64> = dragged.iter().copied().collect();
    let mut next = dragged.iter();
    for key in all.iter_mut() {
        if moved.contains(key)
            && let Some(replacement) = next.next()
        {
            *key = *replacement;
        }
    }
}

/// A drag reorder (`reorderable()` with `paginatedWhileReordering()`, the Easy Editor's
/// `ReordersVisiblePage`): the dragged page spliced into the whole list's order, then `1..N`
/// written over every row, so rows that shared a sort value get a sequence of their own.
/// One `unnest() with ordinality` update, which the query builder can't express.
pub(crate) async fn reorder(table: &str, column: &str, mut all: Vec<i64>, dragged: &[i64]) -> laravel::Result<()> {
    if all.is_empty() || dragged.is_empty() {
        return Ok(());
    }
    splice_order(&mut all, dragged);
    crate::playlist::import::sql::connection()?
        .query(laravel::db::AssertSqlSafe(format!(
            "update \"{table}\" set \"{column}\" = \"ordered\".\"ord\" \
             from unnest($1::bigint[]) with ordinality as \"ordered\"(\"id\", \"ord\") \
             where \"{table}\".\"id\" = \"ordered\".\"id\""
        )))
        .bind(crate::playlist::import::sql::int_array(&all))
        .update()
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::splice_order;

    #[test]
    fn a_dragged_page_keeps_its_slots() {
        // Page two (30, 40, 50) dragged to 50, 30, 40
        let mut all = vec![10, 20, 30, 40, 50, 60];
        splice_order(&mut all, &[50, 30, 40]);
        assert_eq!(all, vec![10, 20, 50, 30, 40, 60]);
    }
}
