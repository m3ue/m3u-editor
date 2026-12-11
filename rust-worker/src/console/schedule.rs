//! The editor's schedule (`routes/console.php`), as its tasks move from PHP's `schedule:run`.
//! The container runs it with `schedule:work`. Overlap locks are kept in Redis, which every
//! process shares.

use laravel::schedule::{self, Schedule};
use laravel::time::ToSpan;

#[schedule::tasks]
fn schedule(schedule: &mut Schedule) {
    schedule.use_cache("redis");

    // `app:refresh-playlist`: sync the playlists that are due
    schedule
        .call(refresh_playlists)
        .name("app:refresh-playlist")
        .every_minute()
        .without_overlapping_for(15.minutes());
}

async fn refresh_playlists() -> laravel::Result<()> {
    let queued = crate::playlist::scheduled_refresh::refresh_due_playlists().await?;
    tracing::debug!(queued, "dispatched playlists for refresh");
    Ok(())
}
