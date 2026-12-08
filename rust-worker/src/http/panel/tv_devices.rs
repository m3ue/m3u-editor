//! The TV devices resource's actions (`App\Panel\TvDevices\...`), admin only.

use laravel::broadcast;
use laravel::db::{self, col};
use laravel::prelude::*;
use serde_json::json;

use super::Call;
use crate::http::response::php_json;
use crate::models::{PushDeviceToken, TvDevice};
use crate::playlist::output::Kind;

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

/// `POST /internal/panel/tv-devices/logout` (`LogOutTvDevices`): a revoked device, or one
/// too old for the remote sign out, is skipped.
pub(super) async fn logout(call: &Call<'_>) -> laravel::Result<Response> {
    let (mut signed_out, mut skipped) = (Vec::new(), Vec::new());
    for device in devices(call).await? {
        if device.is_revoked() || !device.supports_remote_deregister() {
            skipped.push(device.id);
            continue;
        }
        log_out(&device).await?;
        signed_out.push(device.id);
    }
    Ok(php_json(200, &json!({ "signed_out": signed_out, "skipped": skipped })))
}

/// `POST /internal/panel/tv-devices/revoke` (`RevokeTvDevices`): signed out, then blocked
/// from pairing again; one already revoked, or too old for the remote sign out, is skipped.
pub(super) async fn revoke(call: &Call<'_>) -> laravel::Result<Response> {
    let (mut revoked, mut skipped) = (Vec::new(), Vec::new());
    for device in devices(call).await? {
        if device.is_revoked() || !device.supports_remote_deregister() {
            skipped.push(device.id);
            continue;
        }
        log_out(&device).await?;
        let now = call.fresh_timestamp();
        TvDevice::query()
            .filter(TvDevice::id.eq(device.id))
            .update_values(db::Values::new().set("revoked_at", now).set("updated_at", now))
            .await?;
        revoked.push(device.id);
    }
    Ok(php_json(200, &json!({ "revoked": revoked, "skipped": skipped })))
}

/// `POST /internal/panel/tv-devices/restore` (`RestoreTvDevices`): one not revoked is
/// skipped.
pub(super) async fn restore(call: &Call<'_>) -> laravel::Result<Response> {
    let (mut restored, mut skipped) = (Vec::new(), Vec::new());
    for device in devices(call).await? {
        if !device.is_revoked() {
            skipped.push(device.id);
            continue;
        }
        TvDevice::query()
            .filter(TvDevice::id.eq(device.id))
            .update_values(
                db::Values::new()
                    .set("revoked_at", None::<laravel::time::Timestamp>)
                    .set("updated_at", call.fresh_timestamp()),
            )
            .await?;
        restored.push(device.id);
    }
    Ok(php_json(200, &json!({ "restored": restored, "skipped": skipped })))
}

/// `TvDevice::logOut()`: the app is told to sign out (`DeviceDeregisteredEvent`, when the
/// device's playlist still exists), then its push registrations are dropped.
async fn log_out(device: &TvDevice) -> laravel::Result<()> {
    if let Some((kind, uuid)) = notifiable(device).await? {
        let morph = kind.morph();
        let mut channels = vec![format!("tv.{morph}.{uuid}"), format!("tv.{morph}-admin.{uuid}")];
        if let Some(auth) = device.playlist_auth_id {
            channels.push(format!("tv.{morph}.{uuid}.{auth}"));
        }
        for channel in channels {
            broadcast::private(channel)
                .send_now("device.deregister", json!({ "device_id": device.device_id }))
                .await?;
        }
    }
    forget_push_registrations(device).await
}

/// The device's `notifiable` playlist: its kind and uuid.
async fn notifiable(device: &TvDevice) -> laravel::Result<Option<(Kind, String)>> {
    let (Some(kind), Some(id)) = (
        device.notifiable_type.as_deref().and_then(Kind::from_morph),
        device.notifiable_id,
    ) else {
        return Ok(None);
    };
    let uuid = db::table(kind.table())
        .filter(col("id").eq(id))
        .value::<String>("uuid")
        .await?;
    Ok(uuid.map(|uuid| (kind, uuid)))
}

/// `forgetPushRegistrations()`: the tokens registered with this `device_id`, and the legacy
/// ones without a `device_id` from the same playlist, platform and Playlist Auth.
async fn forget_push_registrations(device: &TvDevice) -> laravel::Result<()> {
    let legacy = PushDeviceToken::device_id.is_null()
        & col("notifiable_type").eq(device.notifiable_type.clone())
        & col("notifiable_id").eq(device.notifiable_id)
        & col("platform").eq(device.platform.clone())
        & col("playlist_auth_id").eq(device.playlist_auth_id);
    PushDeviceToken::query()
        .filter(PushDeviceToken::device_id.eq(device.device_id.clone()) | legacy)
        .delete()
        .await?;
    Ok(())
}
