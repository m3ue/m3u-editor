//! `app:refresh-media-server-integrations` without an integration, every minute from the
//! scheduler: queue the sync of each enabled, auto-synced integration with a playlist whose
//! interval has passed since it last synced.

use laravel::db::{self, col};
use laravel::time::{Timestamp, ToSpan};

use crate::jobs::StartMediaServerSync;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// Returns how many integrations it queued.
pub async fn refresh_due_integrations() -> laravel::Result<usize> {
    let timezone = GeneralSettings::load().await?.timezone();
    let mut query = db::table("media_server_integrations")
        .select(["id", "sync_interval", "last_synced_at"])
        .filter(col("enabled").eq(true) & col("auto_sync").eq(true) & col("playlist_id").is_not_null());
    if !crate::config::aiostreams_enabled() {
        query = query.filter(col("type").ne("aiostreams"));
    }
    let integrations: Vec<(i64, Option<String>, Option<Timestamp>)> = query.order_by(col("id").asc()).get().await?;

    let mut count = 0;
    for (id, interval, last_synced_at) in integrations {
        let interval = interval.unwrap_or_default();
        let last_run = last_synced_at.map_or_else(
            || app_time::instant() - (365 * 24).hours(),
            |synced| app_time::from_wall_clock(synced, &timezone),
        );
        let Some(next_due) = crate::support::cron::next_sync_after(&interval, &timezone, last_run) else {
            // `new CronExpression()` throws for an invalid interval, ending PHP's whole run;
            // only this integration is skipped here
            tracing::warn!(
                integration = id,
                interval,
                "skipping an integration whose sync interval isn't valid"
            );
            continue;
        };
        if app_time::instant() >= next_due.timestamp() {
            StartMediaServerSync { integration_id: id }.dispatch().await?;
            count += 1;
        }
    }
    Ok(count)
}
