//! An EPG's actions (`App\Panel\Epgs\...` and the EPGs list's switches and delete), on an EPG
//! the caller has already authorized. `now` is the request's `freshTimestamp()`, as a
//! `timestamp(0)` column stores it.
//!
//! Each saves only what changed, as `$epg->update([...])` does, with the model's `updating`
//! hook (an empty sync interval becomes every six hours) and, once saved, its `updated`
//! post processes (`EpgListener::handleEpgUpdated()`).

use laravel::db::{self, Values, col};
use laravel::time::Timestamp;

use crate::jobs::{ProcessEpgImport, StartEpgCache};
use crate::models::Epg;
use crate::playlist::sync_reset;
use crate::post_process::{self, Attributes, Kind, Target};

/// `Epg::creating()` and `updating()`'s default sync interval.
pub const DEFAULT_SYNC_INTERVAL: &str = "0 */6 * * *";

/// The columns an action changes, as Eloquent's dirty check sees them.
#[derive(Default)]
struct Changes {
    values: Values,
    dirty: bool,
}

impl Changes {
    fn set_if(mut self, changed: bool, column: &'static str, value: impl db::IntoExpr) -> Self {
        if changed {
            self.values = self.values.set(column, value);
            self.dirty = true;
        }
        self
    }

    /// A progress column back to 0 (uncast, so only 0 compares equal).
    fn zero(self, column: &'static str, current: f64) -> Self {
        self.set_if(current != 0.0, column, 0.0)
    }

    async fn save(self, epg: &Epg, now: Timestamp) -> laravel::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let mut values = self.values.set("updated_at", now);
        if epg.sync_interval.as_deref().is_none_or(str::is_empty) {
            values = values.set("sync_interval", DEFAULT_SYNC_INTERVAL);
        }
        Epg::query().filter(Epg::id.eq(epg.id)).update_values(values).await?;
        updated(epg.id).await
    }
}

/// `EpgListener::handleEpgUpdated()`.
async fn updated(id: i64) -> laravel::Result<()> {
    post_process::dispatch(
        Target {
            kind: Kind::Epg,
            id,
            attributes: None,
        },
        "updated",
        None,
    )
    .await
}

/// "Process" (`ProcessEpgs::startImport()`): status processing, its progress and resync
/// attempts back to 0, then a forced import. The caller skips a SchedulesDirect EPG while
/// SchedulesDirect is off.
pub async fn process(epg: &Epg, now: Timestamp) -> laravel::Result<()> {
    Changes::default()
        .set_if(epg.status != "processing", "status", "processing")
        .zero("progress", epg.progress)
        .zero("sd_progress", epg.sd_progress)
        .zero("cache_progress", epg.cache_progress)
        .set_if(epg.resync_attempt != 0, "resync_attempt", 0)
        .save(epg, now)
        .await?;
    ProcessEpgImport::new(epg.id, true).dispatch().await?;
    Ok(())
}

/// "Generate Cache" (`GenerateEpgCaches`): the cache rebuilt in the background, notifying on
/// completion.
pub async fn cache(epg: &Epg, now: Timestamp) -> laravel::Result<()> {
    Changes::default()
        .set_if(epg.status != "processing", "status", "processing")
        .zero("cache_progress", epg.cache_progress)
        .save(epg, now)
        .await?;
    StartEpgCache {
        uuid: epg.uuid.to_string(),
        notify: true,
    }
    .dispatch()
    .await?;
    Ok(())
}

/// "Reset status" (`ResetEpgs`): the sync still in flight is stopped, then the status,
/// progress and errors go back to pending.
pub async fn reset(epg: &Epg, now: Timestamp) -> laravel::Result<()> {
    sync_reset::record_reset("Epg", epg.id).await?;
    Changes::default()
        .set_if(epg.status != "pending", "status", "pending")
        .set_if(epg.processing, "processing", false)
        .zero("progress", epg.progress)
        .zero("sd_progress", epg.sd_progress)
        .zero("cache_progress", epg.cache_progress)
        .set_if(epg.synced.is_some(), "synced", None::<Timestamp>)
        .set_if(epg.errors.is_some(), "errors", None::<String>)
        .set_if(epg.resync_attempt != 0, "resync_attempt", 0)
        .save(epg, now)
        .await
}

/// "Retry SchedulesDirect Login" (`RetrySchedulesDirectLogin`): the login block lifted on
/// every EPG of the provider account (`SchedulesDirectService::clearAuthBlock()`), then this
/// one processed.
pub async fn retry_sd_login(epg: &Epg, now: Timestamp) -> laravel::Result<()> {
    Epg::query()
        .filter(
            Epg::schedules_direct_account(epg.sd_username.as_deref().unwrap_or_default(), epg.user_id)
                & col("sd_auth_blocked_code").is_not_null(),
        )
        .update_values(
            Values::new()
                .set("sd_auth_blocked_code", None::<i16>)
                .set("sd_auth_blocked_message", None::<String>)
                .set("updated_at", now),
        )
        .await?;
    process(epg, now).await
}

/// The Auto Sync switch (`ToggleColumn`).
pub async fn set_auto_sync(epg: &Epg, value: bool, now: Timestamp) -> laravel::Result<()> {
    Changes::default()
        .set_if(epg.auto_sync != value, "auto_sync", value)
        .save(epg, now)
        .await
}

/// `$epg->delete()`: its folder and upload (`Epg::deleting()`), its `deleted` post processes,
/// their assignments and its maps (`EpgListener::handleEpgDeleted()`), then the row (whose
/// channels and programmes cascade).
pub async fn delete(epg: &Epg) -> laravel::Result<()> {
    let disk = laravel::storage::disk("local")?;
    // Storage returns false rather than failing, as the hook expects
    let _ = disk.delete_directory(&epg.folder_path()).await;
    if let Some(upload) = epg.upload_path()
        && disk.exists(&upload).await.unwrap_or(false)
    {
        let _ = disk.delete(&upload).await;
    }

    post_process::dispatch(
        Target {
            kind: Kind::Epg,
            id: epg.id,
            attributes: Some(Attributes {
                id: epg.id,
                uuid: epg.uuid.to_string(),
                name: epg.name.clone(),
                url: epg.url.clone(),
                status: epg.status.clone(),
                sync_time: epg.sync_time,
                user_id: Some(epg.user_id),
            }),
        },
        "deleted",
        None,
    )
    .await?;
    // `Epg` has no morph alias, so its assignments carry the class name
    db::table("processables")
        .filter(col("processable_type").eq("App\\Models\\Epg") & col("processable_id").eq(epg.id))
        .delete()
        .await?;
    db::table("epg_maps").filter(col("epg_id").eq(epg.id)).delete().await?;

    Epg::query().filter(Epg::id.eq(epg.id)).delete().await?;
    Ok(())
}
