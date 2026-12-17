//! `app:refresh-epg` without an EPG, every minute from the scheduler: reset the EPGs whose
//! import went quiet, then queue the import of each auto-synced EPG that's due (its sync
//! interval passed since it last synced) or failed and past its cooldown. Also
//! `app:epg-cache-health-check`, every 15 minutes.

use laravel::db::{self, Values, col};
use laravel::time::{Timestamp, ToSpan};

use crate::jobs::ProcessEpgImport;
use crate::post_process;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// `RefreshEpg::SCHEDULES_DIRECT_MIN_SYNC_MINUTES`: Schedules Direct's minimum gap between
/// syncs, whatever the cron says.
const SCHEDULES_DIRECT_MIN_SYNC_MINUTES: i64 = 60;

/// An EPG as the refresh reads it. Its timestamps hold the editor's wall clock.
#[derive(Debug, db::FromRow)]
struct Candidate {
    id: i64,
    status: String,
    source_type: Option<String>,
    synced: Option<Timestamp>,
    sync_interval: Option<String>,
    sd_login_cooldown_until: Option<Timestamp>,
    sd_auth_blocked_code: Option<i16>,
    updated_at: Option<Timestamp>,
}

/// Returns how many EPGs it queued.
pub async fn refresh_due_epgs() -> laravel::Result<usize> {
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let now = app_time::to_second(app_time::now(&timezone));

    reset_stuck(now).await?;

    let epgs: Vec<Candidate> = db::table("epgs")
        .select([
            "id",
            "status",
            "source_type",
            "synced",
            "sync_interval",
            "sd_login_cooldown_until",
            "sd_auth_blocked_code",
            "updated_at",
        ])
        .filter(col("status").ne("processing") & col("auto_sync").eq(true))
        .order_by(col("id").asc())
        .get()
        .await?;
    let cooldown = settings.failed_retry_cooldown_minutes();
    let mut count = 0;
    for epg in epgs {
        let schedules_direct = epg.source_type.as_deref() == Some("schedules_direct");
        // Not while Schedules Direct is off, in a login cooldown or backoff (another /token
        // request would keep the account rate limited), or its login was rejected for good
        if schedules_direct
            && (!crate::config::schedules_direct_enabled()
                || epg.sd_login_cooldown_until.is_some_and(|until| until > now)
                || epg.sd_auth_blocked_code.is_some())
        {
            continue;
        }
        let failed = epg.status == "failed";
        // Failed syncs stamp `synced` too, so only a successful one starts Schedules
        // Direct's wait; retries keep the failed-retry cooldown and its backoff
        if !failed
            && schedules_direct
            && epg
                .synced
                .is_some_and(|synced| synced > now - SCHEDULES_DIRECT_MIN_SYNC_MINUTES.minutes())
        {
            continue;
        }
        // Failed retries wait out a cooldown, so a broken source can't run away with the CPU
        let since_update = epg
            .updated_at
            .map_or(i64::MAX, |updated| (now.as_second() - updated.as_second()) / 60);
        if failed && since_update < cooldown {
            continue;
        }
        let interval = epg.sync_interval.as_deref().unwrap_or_default();
        // A failed sync retries now; otherwise the interval counts from its last sync
        let last_run = match epg.synced {
            Some(synced) if !failed => app_time::from_wall_clock(synced, &timezone),
            _ => app_time::instant() - (365 * 24).hours(),
        };
        let Some(next_due) = crate::support::cron::next_sync_after(interval, &timezone, last_run) else {
            // `new CronExpression()` throws for an invalid interval, ending PHP's whole run;
            // only this EPG is skipped here
            tracing::warn!(
                epg = epg.id,
                interval,
                "skipping an EPG whose sync interval isn't valid"
            );
            continue;
        };
        if app_time::instant() >= next_due.timestamp() {
            ProcessEpgImport {
                epg_id: epg.id,
                force: failed,
                queued_at: app_time::instant().as_microsecond() as f64 / 1_000_000.0,
                schedules_direct_queue: false,
            }
            .dispatch()
            .await?;
            count += 1;
        }
    }
    Ok(count)
}

/// EPGs processing for `STUCK_PROCESSING_MINUTES` (from when the import started, else their
/// last update, as imports touch `updated_at` while they run) go back to pending.
async fn reset_stuck(now: Timestamp) -> laravel::Result<()> {
    let threshold = now - crate::config::editor().stuck_processing_minutes().minutes();
    let stuck: Vec<(i64, Option<String>)> = db::table("epgs")
        .select(["id", "sync_interval"])
        .filter(
            col("status").eq("processing")
                & (col("processing_started_at").lt(threshold)
                    | (col("processing_started_at").is_null() & col("updated_at").lt(threshold))),
        )
        .order_by(col("id").asc())
        .get()
        .await?;
    for (id, interval) in stuck {
        let mut values = Values::new()
            .set("status", "pending")
            .set("synced", None::<Timestamp>)
            .set("processing", false)
            .set("processing_started_at", None::<Timestamp>)
            .set("updated_at", now);
        // The model's `updating` hook: an empty interval becomes every six hours
        if interval.as_deref().is_none_or(str::is_empty) {
            values = values.set("sync_interval", "0 */6 * * *");
        }
        db::table("epgs").filter(col("id").eq(id)).update(values).await?;
        // `EpgListener::handleEpgUpdated()`
        post_process::dispatch(
            post_process::Target {
                kind: post_process::Kind::Epg,
                id,
                attributes: None,
            },
            "updated",
            None,
        )
        .await?;
    }
    Ok(())
}

/// `app:epg-cache-health-check`: a completed EPG marked cached whose cache isn't valid is
/// marked uncached and its cache rebuilt (without a notification), and an EPG marked
/// uncached whose cache is valid is marked cached. Returns how many caches it queued.
pub async fn check_cache_health() -> laravel::Result<usize> {
    let disk = crate::support::storage::local_disk();
    let timezone = GeneralSettings::load().await?.timezone();
    let epgs: Vec<(i64, laravel::str::Uuid, bool, String, Option<String>)> = db::table("epgs")
        .select(["id", "uuid", "is_cached", "status", "processing_phase"])
        .filter(col("is_cached").is_not_null())
        .order_by(col("id").asc())
        .get()
        .await?;
    let mut rebuilt = 0;
    for (id, uuid, is_cached, status, processing_phase) in epgs {
        // Skip EPGs that are not completed (e.g., still processing)
        if is_cached && status != "completed" {
            continue;
        }
        let valid = crate::epg::store::is_valid(
            &disk,
            &crate::epg::store::CachedEpg {
                uuid: Some(uuid.to_string()),
                processing_phase,
                status: Some(status),
            },
        );
        if valid == is_cached {
            continue;
        }
        db::table("epgs")
            .filter(col("id").eq(id))
            .update(
                Values::new()
                    .set("is_cached", valid)
                    .set("updated_at", app_time::to_second(app_time::now(&timezone))),
            )
            .await?;
        // `EpgListener::handleEpgUpdated()`
        post_process::dispatch(
            post_process::Target {
                kind: post_process::Kind::Epg,
                id,
                attributes: None,
            },
            "updated",
            None,
        )
        .await?;
        if !valid {
            tracing::warn!(epg = id, "the EPG's cache is invalid, regenerating");
            crate::jobs::StartEpgCache {
                uuid: uuid.to_string(),
                notify: false,
            }
            .dispatch()
            .await?;
            rebuilt += 1;
        }
    }
    Ok(rebuilt)
}
