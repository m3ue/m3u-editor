//! What the list pages share: the selected rows a bulk action posts, where a delete goes after,
//! and the status, time and timestamp formats their columns and actions use.

use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::Value;

use crate::support::settings::GeneralSettings;
use crate::support::{app_time, carbon};

/// The rows a bulk action applies to, by key, or with Select all, every row of the table's
/// query (`selection`).
#[laravel::input]
#[validate(anyone)]
pub struct Selected {
    #[validate(required)]
    pub(crate) keys: Vec<String>,
    pub(crate) selection: Option<Selection>,
}

/// Select all (Filament's select all across pages, `Table::select_all`): a bulk action's rows
/// are every row the table's query matches when it runs, less the rows unticked since. Its
/// handler rebuilds that query from the table's `scope` and query values, so the keys never
/// leave the server.
#[laravel::input]
#[validate(anyone)]
pub struct Selection {
    /// The table's `select_all` scope: which rows it lists (a group's, a playlist's).
    pub(crate) scope: Value,
    /// The table's tab, search and filters, by their query names.
    #[serde(default)]
    pub(crate) query: serde_json::Map<String, Value>,
    /// The rows unticked after Select all.
    #[serde(default)]
    pub(crate) except: Vec<String>,
}

impl Selection {
    /// The scope, read as the table wrote it; anything else is a 422.
    pub(crate) fn scope<T: serde::de::DeserializeOwned>(&self) -> laravel::Result<T> {
        match serde_json::from_value(self.scope.clone()) {
            Ok(scope) => Ok(scope),
            Err(_) => {
                laravel::validation::invalid!(selection => crate::support::lang::get("The selection is invalid."))
            }
        }
    }

    /// The table's query values as the page's own query type reads them (its first page).
    pub(crate) fn query<T: serde::de::DeserializeOwned>(&self) -> laravel::Result<T> {
        let mut query = self.query.clone();
        query.retain(|_, value| !value.is_null());
        query.insert("page".to_owned(), Value::from(1));
        match serde_json::from_value(Value::Object(query)) {
            Ok(query) => Ok(query),
            Err(_) => {
                laravel::validation::invalid!(selection => crate::support::lang::get("The selection is invalid."))
            }
        }
    }

    /// The unticked rows' ids.
    pub(crate) fn except(&self) -> Vec<i64> {
        self.except.iter().filter_map(|key| key.parse().ok()).collect()
    }
}

/// What a drag reorder posts: the page's keys, in their new order.
#[laravel::input]
#[validate(anyone)]
pub struct Reorder {
    #[serde(default)]
    order: Vec<Value>,
}

impl Reorder {
    pub(crate) fn keys(&self) -> Vec<i64> {
        self.order
            .iter()
            .filter_map(|key| match key {
                Value::Number(number) => number.as_i64(),
                Value::String(text) => text.parse().ok(),
                _ => None,
            })
            .collect()
    }
}

/// The header a form drawn in a record sheet (`Action::slide_over()`) sends: its save goes back
/// to the page under the sheet rather than on to the record's own page.
pub(crate) const SLIDE_OVER_HEADER: &str = "x-slide-over";

/// The request came from a form in a record sheet.
pub(crate) fn from_slide_over(request: &laravel::http::Request) -> bool {
    request.header(SLIDE_OVER_HEADER).is_some()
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

/// `PreservesSortSlotsOnReorder`: the dragged page spliced into the whole list as `reorder`
/// does, but each row then takes one of the values the list already held, in order, so the
/// rows around the list (other groups' channels, the groups a sync renumbers) keep their places
/// among them. A missing value goes after the last, and a value that doesn't rise above the one
/// before it (rows that shared a value) becomes one more than it, so every row gets a place of
/// its own. `all` is the list's keys and values in its current order; only changed rows come back.
pub(crate) fn slots(all: &[(i64, Option<f64>)], dragged: &[i64]) -> Vec<(i64, f64)> {
    let mut keys: Vec<i64> = all.iter().map(|(key, _)| *key).collect();
    // Keys outside the list (a locked row, someone else's) aren't moved
    let dragged: Vec<i64> = dragged.iter().copied().filter(|key| keys.contains(key)).collect();
    splice_order(&mut keys, &dragged);
    let mut values: Vec<f64> = all.iter().filter_map(|(_, value)| *value).collect();
    values.sort_by(f64::total_cmp);
    let mut next = values.last().map_or(1.0, |last| last + 1.0);
    while values.len() < keys.len() {
        values.push(next);
        next += 1.0;
    }
    for index in 1..values.len() {
        if values[index] <= values[index - 1] {
            values[index] = values[index - 1] + 1.0;
        }
    }
    let held: std::collections::HashMap<i64, Option<f64>> = all.iter().copied().collect();
    keys.into_iter()
        .zip(values)
        .filter(|(key, value)| held.get(key).copied().flatten() != Some(*value))
        .collect()
}

/// A slot reorder (`slots`) of `table`'s rows by `id`.
pub(crate) async fn reorder_slots(
    table: &str,
    column: &str,
    all: &[(i64, Option<f64>)],
    dragged: &[i64],
) -> laravel::Result<()> {
    write_values(table, column, "id", None, &slots(all, dragged)).await
}

/// `values` written into `column`, matched on `key` (and, for a pivot, its owner column's
/// value). One `unnest()` update, which the query builder can't express.
pub(crate) async fn write_values(
    table: &str,
    column: &str,
    key: &str,
    scope: Option<(&str, i64)>,
    values: &[(i64, f64)],
) -> laravel::Result<()> {
    if values.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = values.iter().map(|(id, _)| *id).collect();
    let numbers: Vec<String> = values.iter().map(|(_, value)| value.to_string()).collect();
    let scoped = scope.map_or(String::new(), |(owner, _)| format!(" and \"{table}\".\"{owner}\" = $3"));
    let query = crate::playlist::import::sql::connection()?
        .query(laravel::db::AssertSqlSafe(format!(
            "update \"{table}\" set \"{column}\" = \"ordered\".\"value\" \
             from unnest($1::bigint[], $2::numeric[]) as \"ordered\"(\"id\", \"value\") \
             where \"{table}\".\"{key}\" = \"ordered\".\"id\"{scoped}"
        )))
        .bind(crate::playlist::import::sql::int_array(&ids))
        .bind(format!("{{{}}}", numbers.join(",")));
    match scope {
        Some((_, owner)) => query.bind(owner).update().await?,
        None => query.update().await?,
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{slots, splice_order};

    #[test]
    fn a_dragged_page_keeps_its_slots() {
        // Page two (30, 40, 50) dragged to 50, 30, 40
        let mut all = vec![10, 20, 30, 40, 50, 60];
        splice_order(&mut all, &[50, 30, 40]);
        assert_eq!(all, vec![10, 20, 50, 30, 40, 60]);
    }

    #[test]
    fn a_slot_reorder_swaps_the_values_held() {
        // Values with gaps between them (another group's rows) keep the gaps
        let all = [(1, Some(10.0)), (2, Some(20.0)), (3, Some(30.0))];
        assert_eq!(slots(&all, &[3, 1, 2]), vec![(3, 10.0), (1, 20.0), (2, 30.0)]);
        // Undragged rows that keep their values aren't written
        assert_eq!(slots(&all, &[2, 1]), vec![(2, 10.0), (1, 20.0)]);
    }

    #[test]
    fn a_slot_reorder_spreads_shared_and_missing_values() {
        let all = [(1, Some(9999.0)), (2, Some(9999.0)), (3, None)];
        // Two keeps the 9999 it held
        assert_eq!(slots(&all, &[2, 1, 3]), vec![(1, 10000.0), (3, 10001.0)]);
        let none = [(1, None), (2, None)];
        assert_eq!(slots(&none, &[2, 1]), vec![(2, 1.0), (1, 2.0)]);
    }

    #[test]
    fn a_slot_reorder_skips_keys_outside_the_list() {
        let all = [(1, Some(1.0)), (2, Some(2.0))];
        assert_eq!(slots(&all, &[2, 99, 1]), vec![(2, 1.0), (1, 2.0)]);
    }
}
