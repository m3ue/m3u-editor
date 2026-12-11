//! The EPGs resource's actions (`App\Panel\Epgs\...`).

use laravel::prelude::*;
use serde_json::json;

use super::Call;
use crate::epg::actions;
use crate::http::response::php_json;
use crate::models::{Epg, EpgPolicy};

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

/// `POST /internal/panel/epgs/process` (`ProcessEpgs`): a SchedulesDirect EPG is skipped
/// while SchedulesDirect is turned off.
pub(super) async fn process(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let mut processing = Vec::with_capacity(ids.len());
    for epg in epgs(call, &ids).await? {
        if epg.is_schedules_direct_disabled() {
            continue;
        }
        actions::process(&epg, call.fresh_timestamp()).await?;
        processing.push(epg.id);
    }
    Ok(php_json(200, &json!({ "processing": processing })))
}

/// `POST /internal/panel/epgs/cache` (`GenerateEpgCaches`).
pub(super) async fn cache(call: &Call<'_>) -> laravel::Result<Response> {
    let Selection { ids } = call.input().await?;
    let mut caching = Vec::with_capacity(ids.len());
    for epg in epgs(call, &ids).await? {
        actions::cache(&epg, call.fresh_timestamp()).await?;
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
        actions::reset(&epg, call.fresh_timestamp()).await?;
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

    actions::retry_sd_login(&epg, call.fresh_timestamp()).await?;
    Ok(php_json(200, &json!({ "processing": vec![epg.id] })))
}
