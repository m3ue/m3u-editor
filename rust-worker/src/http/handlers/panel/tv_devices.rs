//! The TV devices resource's actions (`App\Panel\TvDevices\...`), admin only, over
//! `crate::tv_devices`.

use laravel::prelude::*;
use serde_json::json;

use super::Call;
use crate::http::response::php_json;
use crate::models::TvDevice;

/// `PanelAction::administered()`: `ids`, `['required', 'array', 'min:1']` of
/// `['required', 'integer', 'distinct']`.
#[laravel::input]
#[validate(anyone)]
struct Selection {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// The devices `ids` names, in its order.
async fn devices(call: &Call<'_>) -> laravel::Result<Vec<TvDevice>> {
    let Selection { ids } = call.input().await?;
    call.administered(TvDevice::query(), &ids, "TvDevice not found.").await
}

/// `POST /internal/panel/tv-devices/logout` (`LogOutTvDevices`).
pub(super) async fn logout(call: &Call<'_>) -> laravel::Result<Response> {
    let (signed_out, skipped) = crate::tv_devices::log_out_all(&devices(call).await?).await?;
    Ok(php_json(200, &json!({ "signed_out": signed_out, "skipped": skipped })))
}

/// `POST /internal/panel/tv-devices/revoke` (`RevokeTvDevices`).
pub(super) async fn revoke(call: &Call<'_>) -> laravel::Result<Response> {
    let (revoked, skipped) = crate::tv_devices::revoke_all(&devices(call).await?, call.fresh_timestamp()).await?;
    Ok(php_json(200, &json!({ "revoked": revoked, "skipped": skipped })))
}

/// `POST /internal/panel/tv-devices/restore` (`RestoreTvDevices`).
pub(super) async fn restore(call: &Call<'_>) -> laravel::Result<Response> {
    let (restored, skipped) = crate::tv_devices::restore_all(&devices(call).await?, call.fresh_timestamp()).await?;
    Ok(php_json(200, &json!({ "restored": restored, "skipped": skipped })))
}
