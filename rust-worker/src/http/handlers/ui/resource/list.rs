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
