//! The EPGs resource's actions (`App\Panel\Epgs\...`).

use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use serde_json::json;

use super::{Call, request_job};
use crate::http::response::php_json;
use crate::models::{Epg, EpgPolicy};
use crate::playlist::sync_reset;

/// `LoadsEpgs`: `ids`, `['required', 'array', 'min:1']` of `['required', 'integer', 'distinct']`.
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// `RetrySchedulesDirectLogin`: the EPG (`['required', 'integer']`).
#[laravel::input]
#[validate(anyone)]
struct Single {
    #[validate(required)]
    id: i64,
}

/// The EPGs `ids` names, in its order, each one the user may update.
async fn epgs(call: &Call<'_>, ids: &[i64]) -> laravel::Result<Vec<Epg>> {
    call.authorized(Epg::query(), ids, EpgPolicy::update, "Epg not found.")
        .await
}

/// `$epg->update([...])`: only the columns whose value changes are written, and
/// `updated_at` is touched only when one does (Eloquent's dirty check). An uncast float
/// column compares as PHP's float text, so only 0 is unchanged.
#[derive(Default)]
struct Changes {
    values: Values,
    dirty: bool,
}

impl Changes {
    fn status(self, epg: &Epg, status: &str) -> Self {
        self.set_if(epg.status != status, "status", status.to_owned())
    }

    fn zero(self, column: &'static str, current: f64) -> Self {
        self.set_if(current != 0.0, column, 0.0)
    }

    fn set_if(mut self, changed: bool, column: &str, value: impl db::IntoExpr) -> Self {
        if changed {
            self.values = self.values.set(column, value);
            self.dirty = true;
        }
        self
    }

    async fn save(self, call: &Call<'_>, epg_id: i64) -> laravel::Result<()> {
        if self.dirty {
            Epg::query()
                .filter(Epg::id.eq(epg_id))
                .update_values(self.values.set("updated_at", call.fresh_timestamp()))
                .await?;
        }
        Ok(())
    }
}

/// The process actions' update and job: status processing, its progress columns and
/// `resync_attempt` back to 0, then a forced `ProcessEpgImport`.
async fn start_import(call: &Call<'_>, epg: &Epg) -> laravel::Result<()> {
    Changes::default()
        .status(epg, "processing")
        .zero("progress", epg.progress)
        .zero("sd_progress", epg.sd_progress)
        .zero("cache_progress", epg.cache_progress)
        .set_if(epg.resync_attempt != 0, "resync_attempt", 0)
        .save(call, epg.id)
        .await?;
    request_job("process_epg_import", json!({ "epg_id": epg.id })).await
}

/// `POST /internal/panel/epgs/process` (`ProcessEpgs`): a SchedulesDirect EPG is skipped
/// while SchedulesDirect is turned off.
pub(super) async fn process(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let mut processing = Vec::with_capacity(ids.len());
    for epg in epgs(call, &ids).await? {
        if epg.is_schedules_direct_disabled() {
            continue;
        }
        start_import(call, &epg).await?;
        processing.push(epg.id);
    }
    Ok(php_json(200, &json!({ "processing": processing })))
}

/// `POST /internal/panel/epgs/cache` (`GenerateEpgCaches`).
pub(super) async fn cache(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let mut caching = Vec::with_capacity(ids.len());
    for epg in epgs(call, &ids).await? {
        Changes::default()
            .status(&epg, "processing")
            .zero("cache_progress", epg.cache_progress)
            .save(call, epg.id)
            .await?;
        request_job("generate_epg_cache", json!({ "uuid": epg.uuid.to_string() })).await?;
        caching.push(epg.id);
    }
    Ok(php_json(200, &json!({ "caching": caching })))
}

/// `POST /internal/panel/epgs/reset` (`ResetEpgs`): the sync still in flight is stopped,
/// then the status, progress and errors go back to pending.
pub(super) async fn reset(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let mut reset = Vec::with_capacity(ids.len());
    for epg in epgs(call, &ids).await? {
        sync_reset::record_reset("Epg", epg.id).await?;
        Changes::default()
            .status(&epg, "pending")
            .set_if(epg.processing, "processing", false)
            .zero("progress", epg.progress)
            .zero("sd_progress", epg.sd_progress)
            .zero("cache_progress", epg.cache_progress)
            .set_if(epg.synced.is_some(), "synced", None::<Timestamp>)
            .set_if(epg.errors.is_some(), "errors", None::<String>)
            .set_if(epg.resync_attempt != 0, "resync_attempt", 0)
            .save(call, epg.id)
            .await?;
        reset.push(epg.id);
    }
    Ok(php_json(200, &json!({ "reset": reset })))
}

/// `POST /internal/panel/epgs/retry-sd-login` (`RetrySchedulesDirectLogin`): clears the
/// login block on every EPG of the provider account, then processes this one.
pub(super) async fn retry_sd_login(call: &Call<'_>) -> laravel::Result<Response> {
    let Single { id } = call.input().await?;
    let Some(epg) = epgs(call, &[id]).await?.pop() else {
        return Err(laravel::Error::msg("Epg not found."));
    };

    // `SchedulesDirectService::clearAuthBlock()`, over `scopeSchedulesDirectAccount()`: the
    // builder has no `LOWER(TRIM())`, so the username match is a raw expression
    let username = epg.sd_username.clone().unwrap_or_default();
    let username = username
        .trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
        .to_lowercase();
    Epg::query()
        .filter(
            col("source_type").eq("schedules_direct")
                & db::expr(db::raw!("LOWER(TRIM(sd_username))")).eq(username)
                & col("user_id").eq(epg.user_id)
                & col("sd_auth_blocked_code").is_not_null(),
        )
        .update_values(
            Values::new()
                .set("sd_auth_blocked_code", None::<i16>)
                .set("sd_auth_blocked_message", None::<String>)
                .set("updated_at", call.fresh_timestamp()),
        )
        .await?;

    start_import(call, &epg).await?;
    Ok(php_json(200, &json!({ "processing": vec![epg.id] })))
}
