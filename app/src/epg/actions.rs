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
use crate::models::{Epg, EpgMap};
use crate::playlist::sync_reset;
use crate::post_process::{self, Attributes, Kind, Target};

/// `Epg::creating()` and `updating()`'s default sync interval.
pub const DEFAULT_SYNC_INTERVAL: &str = "0 */6 * * *";

/// The columns an action changes, as Eloquent's dirty check sees them.
#[derive(Default)]
struct Changes {
    values: Values,
    columns: Vec<&'static str>,
}

impl Changes {
    fn set_if(mut self, changed: bool, column: &'static str, value: impl db::IntoExpr) -> Self {
        if changed {
            self.values = self.values.set(column, value);
            self.columns.push(column);
        }
        self
    }

    /// A column set to `after`'s value when it differs from `before`'s.
    fn diff<T: PartialEq + Clone + db::IntoExpr>(self, column: &'static str, before: &T, after: &T) -> Self {
        self.set_if(before != after, column, after.clone())
    }

    /// A progress column back to 0 (uncast, so only 0 compares equal).
    fn zero(self, column: &'static str, current: f64) -> Self {
        self.set_if(current != 0.0, column, 0.0)
    }

    async fn save(self, epg: &Epg, now: Timestamp) -> laravel::Result<()> {
        if self.columns.is_empty() {
            return Ok(());
        }
        let mut values = self.values.set("updated_at", now);
        if !self.columns.contains(&"sync_interval") && epg.sync_interval.as_deref().is_none_or(str::is_empty) {
            values = values.set("sync_interval", DEFAULT_SYNC_INTERVAL);
        }
        Epg::query().filter(Epg::id.eq(epg.id)).update_values(values).await?;
        post_process_event(epg.id, "updated").await
    }
}

/// `EpgListener::handleEpgCreated()` and `handleEpgUpdated()`'s post processes.
async fn post_process_event(id: i64, event: &str) -> laravel::Result<()> {
    post_process::dispatch(
        Target {
            kind: Kind::Epg,
            id,
            attributes: None,
        },
        event,
        None,
    )
    .await
}

/// `Epg::creating()`: the owner, the default sync interval and the (ordered) UUID, then the row.
/// The database fills what the form didn't (its status, progress and counts).
pub async fn create(epg: &Epg, now: Timestamp) -> laravel::Result<i64> {
    let sync_interval = epg
        .sync_interval
        .clone()
        .filter(|interval| !interval.is_empty())
        .unwrap_or_else(|| DEFAULT_SYNC_INTERVAL.to_owned());
    let values = form_values(Values::new(), epg)
        .set("user_id", epg.user_id)
        .set("uuid", epg.uuid)
        .set("sync_interval", sync_interval)
        .set("created_at", now)
        .set("updated_at", now);
    db::table("epgs").insert_get_id(values, "id").await
}

/// The columns the form fills.
fn form_values(values: Values, epg: &Epg) -> Values {
    values
        .set("name", epg.name.as_str())
        .set("is_merged", epg.is_merged)
        .set("source_type", epg.source_type.clone())
        .set("sd_username", epg.sd_username.clone())
        .set("sd_password", epg.sd_password.clone())
        .set("sd_country", epg.sd_country.clone())
        .set("sd_postal_code", epg.sd_postal_code.clone())
        .set("sd_lineup_ids", epg.sd_lineup_ids.clone())
        .set("sd_days_to_import", epg.sd_days_to_import)
        .set("sd_metadata", epg.sd_metadata.clone())
        .set("sd_debug", epg.sd_debug)
        .set("url", epg.url.clone())
        .set("uploads", epg.uploads.clone())
        .set("user_agent", epg.user_agent.clone())
        .set("disable_ssl_verification", epg.disable_ssl_verification)
        .set("playlist_id", epg.playlist_id)
        .set("auto_sync", epg.auto_sync)
        .set("auto_resync_on_failure", epg.auto_resync_on_failure)
        .set("auto_resync_retries", epg.auto_resync_retries)
        .set("preferred_local", epg.preferred_local.clone())
}

/// `Epg::created`, then `EpgListener::handleEpgCreated()`: the first import, then the
/// `created` post processes.
pub async fn created(id: i64) -> laravel::Result<()> {
    ProcessEpgImport::new(id, false).dispatch().await?;
    post_process_event(id, "created").await
}

/// The form's save (`$epg->update($data)`): only the changed columns, with `Epg::updating()`
/// (new SchedulesDirect credentials lift a recorded login rejection, and a different username's
/// login cooldown no longer applies) and `Epg::updated` (generated map names follow a rename).
pub async fn update(before: &Epg, after: &Epg, now: Timestamp) -> laravel::Result<()> {
    let mut after = after.clone();
    if after.sync_interval.as_deref().is_none_or(str::is_empty) {
        after.sync_interval = Some(DEFAULT_SYNC_INTERVAL.to_owned());
    }
    let credentials_changed = before.sd_username != after.sd_username || before.sd_password != after.sd_password;
    let username_changed = before.sd_username != after.sd_username;
    let renamed = before.name != after.name;
    let mut changes = Changes::default()
        .diff("name", &before.name, &after.name)
        .diff("source_type", &before.source_type, &after.source_type)
        .diff("sd_username", &before.sd_username, &after.sd_username)
        .diff("sd_password", &before.sd_password, &after.sd_password)
        .diff("sd_country", &before.sd_country, &after.sd_country)
        .diff("sd_postal_code", &before.sd_postal_code, &after.sd_postal_code)
        .diff("sd_lineup_ids", &before.sd_lineup_ids, &after.sd_lineup_ids)
        .diff("sd_days_to_import", &before.sd_days_to_import, &after.sd_days_to_import)
        .diff("sd_metadata", &before.sd_metadata, &after.sd_metadata)
        .diff("sd_debug", &before.sd_debug, &after.sd_debug)
        .diff("url", &before.url, &after.url)
        .diff("uploads", &before.uploads, &after.uploads)
        .diff("user_agent", &before.user_agent, &after.user_agent)
        .diff(
            "disable_ssl_verification",
            &before.disable_ssl_verification,
            &after.disable_ssl_verification,
        )
        .diff("playlist_id", &before.playlist_id, &after.playlist_id)
        .diff("auto_sync", &before.auto_sync, &after.auto_sync)
        .diff("sync_interval", &before.sync_interval, &after.sync_interval)
        .diff(
            "auto_resync_on_failure",
            &before.auto_resync_on_failure,
            &after.auto_resync_on_failure,
        )
        .diff(
            "auto_resync_retries",
            &before.auto_resync_retries,
            &after.auto_resync_retries,
        )
        .diff("preferred_local", &before.preferred_local, &after.preferred_local);
    if credentials_changed {
        changes = changes.set_if(true, "sd_auth_blocked_code", None::<i16>).set_if(
            true,
            "sd_auth_blocked_message",
            None::<String>,
        );
    }
    if username_changed {
        changes = changes
            .set_if(true, "sd_login_cooldown_until", None::<laravel::time::civil::DateTime>)
            .set_if(true, "sd_cooldown_reason", None::<String>)
            .set_if(true, "sd_backoff_attempts", 0);
    }
    if renamed {
        rename_maps(before, &after.name, now).await?;
    }
    changes.save(before, now).await
}

/// `EpgMap::syncGeneratedName()` for each of the EPG's maps: only a name it generated itself
/// (or none) follows the rename.
async fn rename_maps(before: &Epg, name: &str, now: Timestamp) -> laravel::Result<()> {
    let maps = EpgMap::query().filter(EpgMap::epg_id.eq(before.id)).get().await?;
    for map in maps {
        let playlist = match map.playlist_id {
            Some(id) => {
                db::table("playlists")
                    .filter(col("id").eq(id))
                    .value::<String>("name")
                    .await?
            }
            None => None,
        };
        let generated = |epg: &str| match &playlist {
            Some(playlist) => format!("{epg} -> {playlist} mapping"),
            None => format!("{epg} custom channel mapping"),
        };
        let renamed = generated(name);
        if (map.name.is_empty() || map.name == generated(&before.name)) && map.name != renamed {
            db::table("epg_maps")
                .filter(col("id").eq(map.id))
                .update(Values::new().set("name", renamed).set("updated_at", now))
                .await?;
        }
    }
    Ok(())
}

/// "Process" (`ProcessEpgs::startImport()`): status processing, its progress and resync
/// attempts back to 0, then a forced import. The caller skips a SchedulesDirect EPG while
/// SchedulesDirect is off.
pub async fn process(epg: &Epg, now: Timestamp) -> laravel::Result<()> {
    process_as(epg, true, now).await
}

/// [`process`], with the import's `force` (the API's sync).
pub async fn process_as(epg: &Epg, force: bool, now: Timestamp) -> laravel::Result<()> {
    Changes::default()
        .set_if(epg.status != "processing", "status", "processing")
        .zero("progress", epg.progress)
        .zero("sd_progress", epg.sd_progress)
        .zero("cache_progress", epg.cache_progress)
        .set_if(epg.resync_attempt != 0, "resync_attempt", 0)
        .save(epg, now)
        .await?;
    ProcessEpgImport::new(epg.id, force).dispatch().await?;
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
