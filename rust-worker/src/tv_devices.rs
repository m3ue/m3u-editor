//! The TV Devices registry's actions (`App\Panel\TvDevices\...`): signing a device's M3U TV app
//! out, revoking and restoring its access. The panel API and the Devices pages share them.

use laravel::broadcast;
use laravel::db::{self, col};
use laravel::time::Timestamp;
use serde_json::json;

use crate::models::{PushDeviceToken, TvDevice};
use crate::playlist::output::Kind;

/// `LogOutTvDevices`: each device signed out; a revoked device, or one too old for the remote
/// sign out, is skipped. The ids signed out and skipped.
pub async fn log_out_all(devices: &[TvDevice]) -> laravel::Result<(Vec<i64>, Vec<i64>)> {
    let (mut signed_out, mut skipped) = (Vec::new(), Vec::new());
    for device in devices {
        if device.is_revoked() || !device.supports_remote_deregister() {
            skipped.push(device.id);
            continue;
        }
        log_out(device).await?;
        signed_out.push(device.id);
    }
    Ok((signed_out, skipped))
}

/// `RevokeTvDevices`: signed out, then blocked from pairing again; one already revoked, or too
/// old for the remote sign out, is skipped. The ids revoked and skipped.
pub async fn revoke_all(devices: &[TvDevice], now: Timestamp) -> laravel::Result<(Vec<i64>, Vec<i64>)> {
    let (mut revoked, mut skipped) = (Vec::new(), Vec::new());
    for device in devices {
        if device.is_revoked() || !device.supports_remote_deregister() {
            skipped.push(device.id);
            continue;
        }
        log_out(device).await?;
        TvDevice::query()
            .filter(TvDevice::id.eq(device.id))
            .update_values(db::Values::new().set("revoked_at", now).set("updated_at", now))
            .await?;
        revoked.push(device.id);
    }
    Ok((revoked, skipped))
}

/// `RestoreTvDevices`: one not revoked is skipped. The ids restored and skipped.
pub async fn restore_all(devices: &[TvDevice], now: Timestamp) -> laravel::Result<(Vec<i64>, Vec<i64>)> {
    let (mut restored, mut skipped) = (Vec::new(), Vec::new());
    for device in devices {
        if !device.is_revoked() {
            skipped.push(device.id);
            continue;
        }
        TvDevice::query()
            .filter(TvDevice::id.eq(device.id))
            .update_values(
                db::Values::new()
                    .set("revoked_at", None::<Timestamp>)
                    .set("updated_at", now),
            )
            .await?;
        restored.push(device.id);
    }
    Ok((restored, skipped))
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
