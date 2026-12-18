//! `networks:regenerate-schedules` without options, hourly from the scheduler: each enabled
//! network whose schedule is running out (`Network::needsScheduleRegeneration()`) has its
//! regeneration queued as a requested one.

use laravel::db::{self, col};
use laravel::time::civil::DateTime;

use crate::jobs::GenerateNetworkSchedule;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// Returns how many networks it queued.
pub async fn regenerate_due_schedules() -> laravel::Result<usize> {
    let timezone = GeneralSettings::load().await?.timezone();
    let now = app_time::column(app_time::instant(), &timezone);
    let networks: Vec<(i64, Option<bool>, String, Option<DateTime>)> = db::table("networks")
        .select([
            "id",
            "auto_regenerate_schedule",
            "schedule_type",
            "schedule_generated_at",
        ])
        .filter(col("enabled").eq(true))
        .order_by(col("id").asc())
        .get()
        .await?;
    let mut count = 0;
    for (id, auto_regenerate, schedule_type, generated_at) in networks {
        if !needs_regeneration(id, auto_regenerate, &schedule_type, generated_at, now).await? {
            continue;
        }
        // `RegenerateNetworkSchedule::dispatch($id, requested: true)`: no reset, notification
        // or broadcast restart
        GenerateNetworkSchedule::requested_quietly(id).dispatch().await?;
        count += 1;
    }
    Ok(count)
}

/// `needsScheduleRegeneration()`: never with auto-regeneration off or a manual schedule;
/// always without a schedule or programmes; else when the last programme ends within a day.
async fn needs_regeneration(
    id: i64,
    auto_regenerate: Option<bool>,
    schedule_type: &str,
    generated_at: Option<DateTime>,
    now: DateTime,
) -> laravel::Result<bool> {
    if auto_regenerate == Some(false) || schedule_type == "manual" {
        return Ok(false);
    }
    if generated_at.is_none() {
        return Ok(true);
    }
    let last_end: Option<DateTime> = db::table("network_programmes")
        .filter(col("network_id").eq(id))
        .order_by(col("end_time").desc())
        .value("end_time")
        .await?;
    let Some(last_end) = last_end else {
        return Ok(true);
    };
    if last_end < now {
        return Ok(true);
    }
    // `diffInHours()` < 24
    let seconds = last_end.duration_since(now).as_secs();
    Ok(seconds < 24 * 3600)
}
