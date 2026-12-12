//! The M3U TV app's notifications (`App\Notifications\Notification::tvBroadcast()`): a
//! `tv_notifications` row for the app's inbox, a `tv.notification` broadcast on the TV channels
//! that may read it (`TvNotificationEvent`), and, while the push relay is on, a push to the
//! registered devices (`SendPushNotificationRelay`).

use laravel::broadcast;
use laravel::db::{self, Selection, Values, col};
use laravel::http::client;
use laravel::queue::{Queueable, job};
use laravel::time::ToSpan;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use crate::playlist::output::Kind;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json};

/// The playlist a TV notification belongs to (its `notifiable`).
#[derive(Clone, Debug)]
pub struct Recipient {
    pub kind: Kind,
    pub id: i64,
    pub uuid: String,
}

impl Recipient {
    /// The playlist a morph alias and id name, when it still exists.
    pub async fn find(morph: &str, id: i64) -> laravel::Result<Option<Self>> {
        let Some(kind) = Kind::from_morph(morph) else {
            return Ok(None);
        };
        let uuid = db::table(kind.table())
            .select(["uuid"])
            .filter(col("id").eq(id))
            .first::<(Option<String>,)>()
            .await?;
        Ok(uuid.and_then(|(uuid,)| uuid).map(|uuid| Self { kind, id, uuid }))
    }

    /// `PlaylistAuth::getAssignedModel()`: the playlist the auth's one `authenticatables` row
    /// names.
    pub async fn assigned_to(playlist_auth_id: i64) -> laravel::Result<Option<Self>> {
        let row = db::table("authenticatables")
            .select(["authenticatable_type", "authenticatable_id"])
            .filter(col("playlist_auth_id").eq(playlist_auth_id))
            .first::<(String, i64)>()
            .await?;
        match row {
            Some((morph, id)) => Self::find(&morph, id).await,
            None => Ok(None),
        }
    }
}

/// A Playlist Auth entitled to a recipient's notifications, with the login its channel is
/// built from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntitledAuth {
    pub id: i64,
    /// The channel `tv.{morph}.{uuid}.{id}`, from the model the auth is assigned to (the
    /// recipient, or an alias of it).
    pub channel: Option<String>,
}

#[derive(db::FromRow)]
struct AssignedAuth {
    id: i64,
    authenticatable_type: String,
    playlist_uuid: Option<String>,
    custom_uuid: Option<String>,
    merged_uuid: Option<String>,
    alias_uuid: Option<String>,
}

/// `PlaylistAuth::entitledToNotificationRecipient()` (enabled, not expired, assigned to the
/// recipient or one of its aliases), DVR-enabled ones only when asked.
pub async fn entitled_auths(
    recipient: &Recipient,
    require_dvr_enabled: bool,
    timezone: &TimeZone,
) -> laravel::Result<Vec<EntitledAuth>> {
    let morph = recipient.kind.morph();
    // `expires_at` is a wall-clock `timestamp`
    let now = app_time::wall_clock(laravel::now().timestamp(), timezone);
    let expires_after = app_time::to_second(now).to_zoned_datetime(TimeZone::UTC).datetime();
    let owned_by = |kind: &str, alias: &str| {
        col("a.authenticatable_type").eq(kind.to_owned())
            & col(format!("{alias}.id").as_str()).eq(col("a.authenticatable_id"))
    };
    let mut assigned = col("a.authenticatable_type").eq(morph) & col("a.authenticatable_id").eq(recipient.id);
    let alias_column = match recipient.kind {
        Kind::Standard => Some("playlist_id"),
        Kind::Custom => Some("custom_playlist_id"),
        _ => None,
    };
    if let Some(column) = alias_column {
        let aliases = db::table("playlist_aliases")
            .select(["id"])
            .filter(col(column).eq(recipient.id));
        assigned |= col("a.authenticatable_type").eq("alias") & col("a.authenticatable_id").is_in(aliases);
    }
    let mut filter = col("pa.enabled").eq(true)
        & (col("pa.expires_at").is_null() | col("pa.expires_at").gt(expires_after))
        & assigned;
    if require_dvr_enabled {
        filter &= col("pa.dvr_enabled").eq(true);
    }
    let auths = db::table("playlist_auths as pa")
        .join("authenticatables as a", col("a.playlist_auth_id").eq(col("pa.id")))
        .left_join("playlists as p", owned_by("playlist", "p"))
        .left_join("custom_playlists as cp", owned_by("custom_playlist", "cp"))
        .left_join("merged_playlists as mp", owned_by("merged_playlist", "mp"))
        .left_join("playlist_aliases as al", owned_by("alias", "al"))
        .select([
            col("pa.id").into(),
            col("a.authenticatable_type").into(),
            col("p.uuid").alias("playlist_uuid"),
            col("cp.uuid").alias("custom_uuid"),
            col("mp.uuid").alias("merged_uuid"),
            col("al.uuid").alias("alias_uuid"),
        ] as [Selection; 6])
        .filter(filter)
        .order_by(col("pa.id").asc())
        .get::<AssignedAuth>()
        .await?;
    Ok(auths
        .into_iter()
        .map(|auth| {
            let uuid = auth
                .playlist_uuid
                .or(auth.custom_uuid)
                .or(auth.merged_uuid)
                .or(auth.alias_uuid);
            EntitledAuth {
                id: auth.id,
                channel: uuid.map(|uuid| format!("tv.{}.{uuid}.{}", auth.authenticatable_type, auth.id)),
            }
        })
        .collect())
}

/// `BroadcastsToEntitledTvChannels::entitledTvChannels()`: the recipient's own and admin
/// channels, then each entitled auth's.
pub async fn entitled_channels(
    recipient: &Recipient,
    require_dvr_enabled: bool,
    timezone: &TimeZone,
) -> laravel::Result<Vec<String>> {
    let morph = recipient.kind.morph();
    let mut channels = vec![
        format!("tv.{morph}.{}", recipient.uuid),
        format!("tv.{morph}-admin.{}", recipient.uuid),
    ];
    channels.extend(
        entitled_auths(recipient, require_dvr_enabled, timezone)
            .await?
            .into_iter()
            .filter_map(|auth| auth.channel),
    );
    Ok(channels)
}

/// Who a TV notification is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audience {
    /// Every session under the playlist (`tvBroadcast($playlist)`).
    Everyone,
    /// Only the owner's admin session (`adminOnly: true`).
    AdminOnly,
    /// One Playlist Auth's sessions (`playlistAuth: $auth`).
    PlaylistAuth(i64),
}

impl Audience {
    fn admin_only(self) -> bool {
        self == Self::AdminOnly
    }

    fn playlist_auth_id(self) -> Option<i64> {
        match self {
            Self::PlaylistAuth(id) => Some(id),
            _ => None,
        }
    }
}

/// A TV notification as `AppNotification::make()->title()->body()->status()` builds it.
#[derive(Clone, Debug)]
pub struct TvNotification {
    pub title: String,
    pub body: Option<String>,
    pub status: String,
}

impl TvNotification {
    /// `->tvBroadcast($playlist, $channel, ...)`: the row, the broadcast (whose failure is only
    /// logged, as PHP's queued one never fails the caller) and the queued push.
    pub async fn broadcast(
        &self,
        recipient: &Recipient,
        channel: &str,
        audience: Audience,
        metadata: Option<Value>,
        timezone: &TimeZone,
    ) -> laravel::Result<()> {
        let morph = recipient.kind.morph();
        // `Str::orderedUuid()`: time-ordered, as uuid7 is
        let uuid = laravel::str::uuid7();
        let id = uuid.to_string();
        let now = app_time::to_second(app_time::now(timezone));
        let metadata_column = match &metadata {
            Some(metadata) => {
                // The `array` cast's `json_encode()` text, in a plain json column
                let encoded = json::json_encode_ascii(metadata);
                db::raw!("{encoded}::json")
            }
            None => db::raw!("null"),
        };
        db::table("tv_notifications")
            .insert(
                Values::new()
                    .set("id", uuid)
                    .set("notifiable_type", morph)
                    .set("notifiable_id", recipient.id)
                    .set("channel", channel)
                    .set("admin_only", audience.admin_only())
                    .set("playlist_auth_id", audience.playlist_auth_id())
                    .set("title", self.title.clone())
                    .set("body", self.body.clone().unwrap_or_default())
                    .set("status", self.status.clone())
                    .set("metadata", metadata_column)
                    .set("created_at", now)
                    .set("updated_at", now),
            )
            .await?;

        let payload = json!({
            "id": id,
            "notifiable_type": morph,
            "notifiable_id": recipient.id,
            "channel": channel,
            "admin_only": audience.admin_only(),
            "title": self.title,
            "body": self.body.clone().unwrap_or_default(),
            "status": self.status,
            "playlist_auth_id": audience.playlist_auth_id(),
            "metadata": metadata,
        });
        if let Err(error) = send_event(recipient, audience, &payload, timezone).await {
            tracing::warn!("Failed to broadcast a TV notification: {error}");
        }

        if relay_enabled(&GeneralSettings::load().await?) {
            SendPushNotificationRelay {
                notifiable_type: morph.to_string(),
                notifiable_id: recipient.id,
                title: self.title.clone(),
                body: self.body.clone(),
                playlist_auth_id: audience.playlist_auth_id(),
                notification_uuid: Some(id),
                data: metadata,
                admin_only: audience.admin_only(),
            }
            .dispatch()
            .await?;
        }
        Ok(())
    }
}

/// `TvNotificationEvent::broadcastOn()`: the admin channel, the auth's channel, or every
/// entitled channel.
async fn send_event(
    recipient: &Recipient,
    audience: Audience,
    payload: &Value,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let morph = recipient.kind.morph();
    let channels = match audience {
        Audience::AdminOnly => vec![format!("tv.{morph}-admin.{}", recipient.uuid)],
        Audience::PlaylistAuth(id) => vec![format!("tv.{morph}.{}.{id}", recipient.uuid)],
        Audience::Everyone => entitled_channels(recipient, false, timezone).await?,
    };
    for channel in channels {
        broadcast::private(channel)
            .send_now("tv.notification", payload.clone())
            .await?;
    }
    Ok(())
}

/// `config('services.push_relay.url')`: `PUSH_RELAY_URL`, the public relay by default.
fn relay_url() -> String {
    crate::config::editor()
        .push_relay_url
        .unwrap_or_else(|| "https://push-relay.sparkison.dev".into())
}

/// `PushRelayService::isEnabled()`: the setting on (it is by default) and a relay URL set.
pub fn relay_enabled(settings: &GeneralSettings) -> bool {
    settings.bool("push_relay_enabled", true) && !relay_url().is_empty()
}

/// `PushRelayService::send()`: one push through the relay, failing when the relay refuses it.
pub async fn send_push(token: &str, platform: &str, title: &str, body: Option<&str>) -> laravel::Result<()> {
    let url = format!("{}/push", relay_url().trim_end_matches('/'));
    let mut payload = json!({"token": token, "platform": platform, "title": title});
    if let Some(body) = body {
        payload["body"] = json!(body);
    }
    let response = client::post(url).timeout(10.seconds()).json(&payload).await?;
    if !response.successful() {
        return Err(laravel::Error::msg(format!(
            "HTTP request returned status code {}",
            response.status().as_u16()
        )));
    }
    Ok(())
}

#[derive(db::FromRow)]
struct DeviceToken {
    id: i64,
    token: String,
    platform: String,
}

/// `SendPushNotificationRelay`: the notification pushed through the relay to each device
/// registered for it. Best-effort: a failed device is logged (and its token pruned when the
/// relay reports it dead), never retried.
#[derive(Queueable)]
pub struct SendPushNotificationRelay {
    pub notifiable_type: String,
    pub notifiable_id: i64,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub playlist_auth_id: Option<i64>,
    #[serde(default)]
    pub notification_uuid: Option<String>,
    #[serde(default)]
    pub data: Option<Value>,
    #[serde(default)]
    pub admin_only: bool,
}

#[job(name = "tv.push-relay", tries = 1, timeout = 5.minutes())]
impl SendPushNotificationRelay {
    async fn handle(self) -> laravel::Result<()> {
        if !relay_enabled(&GeneralSettings::load().await?) {
            return Ok(());
        }
        let own_devices =
            col("notifiable_type").eq(self.notifiable_type.clone()) & col("notifiable_id").eq(self.notifiable_id);
        let filter = if let Some(auth_id) = self.playlist_auth_id {
            own_devices & col("playlist_auth_id").eq(auth_id)
        } else if self.admin_only {
            own_devices & col("playlist_auth_id").is_null()
        } else {
            // Entitled auths may be assigned to an alias wrapping this playlist, whose devices
            // are stored under the alias, so their devices are found by auth id
            let timezone = GeneralSettings::load().await?.timezone();
            let entitled: Vec<i64> = match Recipient::find(&self.notifiable_type, self.notifiable_id).await? {
                Some(recipient) => entitled_auths(&recipient, false, &timezone)
                    .await?
                    .into_iter()
                    .map(|auth| auth.id)
                    .collect(),
                None => Vec::new(),
            };
            let mut filter = own_devices & col("playlist_auth_id").is_null();
            if !entitled.is_empty() {
                filter |= col("playlist_auth_id").is_in(entitled);
            }
            filter
        };
        let devices = db::table("push_device_tokens")
            .select(["id", "token", "platform"])
            .filter(filter)
            .get::<DeviceToken>()
            .await?;

        let url = format!("{}/push", relay_url().trim_end_matches('/'));
        let data = self.push_data();
        for device in devices {
            let mut payload = json!({
                "token": device.token,
                "platform": device.platform,
                "title": self.title,
            });
            if let Some(body) = &self.body {
                payload["body"] = json!(body);
            }
            if let Some(data) = &data {
                payload["data"] = data.clone();
            }
            let failure = match client::post(&url).timeout(10.seconds()).json(&payload).await {
                Ok(_) => continue,
                Err(client::Error::Status(response)) => {
                    let body = response.text().trim().to_string();
                    let detail = serde_json::from_slice::<Value>(response.bytes())
                        .ok()
                        .and_then(|json| json.get("detail").cloned())
                        .map(|detail| match detail {
                            Value::String(detail) => detail,
                            other => other.to_string(),
                        })
                        .unwrap_or_else(|| response.text().into_owned());
                    (invalid_token(response.status().as_u16(), &detail), body)
                }
                Err(error) => (false, error.to_string()),
            };
            let (pruned, body) = failure;
            if pruned {
                db::table("push_device_tokens")
                    .filter(col("id").eq(device.id))
                    .delete()
                    .await?;
            }
            let action = if pruned { "pruned" } else { "kept" };
            tracing::warn!(
                "Push relay delivery failed for device token {} ({action}): {body}",
                device.id
            );
        }
        Ok(())
    }
}

impl SendPushNotificationRelay {
    /// `pushData()`: the metadata with the notification's id, none when empty.
    fn push_data(&self) -> Option<Value> {
        let mut data = match &self.data {
            Some(Value::Object(data)) => data.clone(),
            _ => serde_json::Map::new(),
        };
        if let Some(uuid) = &self.notification_uuid {
            data.insert("notification_id".into(), json!(uuid));
        }
        (!data.is_empty()).then_some(Value::Object(data))
    }
}

/// `isInvalidTokenFailure()`: a 410 Gone, or an older relay's 502 naming a dead FCM token.
fn invalid_token(status: u16, detail: &str) -> bool {
    if status == 410 {
        return true;
    }
    let detail = detail.to_lowercase();
    if status != 502 || !detail.starts_with("fcm rejected push") {
        return false;
    }
    [
        "baddevicetoken",
        "requested entity was not found",
        "registration-token-not-registered",
        "invalid registration",
        "unregistered",
    ]
    .iter()
    .any(|needle| detail.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prunes_only_tokens_the_relay_reports_dead() {
        assert!(invalid_token(410, ""));
        assert!(invalid_token(502, "FCM rejected push: UNREGISTERED"));
        assert!(invalid_token(502, "fcm rejected push: BadDeviceToken"));
        assert!(!invalid_token(502, "upstream timeout: unregistered"));
        assert!(!invalid_token(404, "fcm rejected push: unregistered"));
        assert!(!invalid_token(500, ""));
    }

    #[test]
    fn push_data_adds_the_notification_id() {
        let job = |data: Option<Value>, uuid: Option<&str>| SendPushNotificationRelay {
            notifiable_type: "playlist".into(),
            notifiable_id: 1,
            title: "T".into(),
            body: None,
            playlist_auth_id: None,
            notification_uuid: uuid.map(str::to_string),
            data,
            admin_only: false,
        };
        assert_eq!(job(None, None).push_data(), None);
        assert_eq!(job(None, Some("u")).push_data(), Some(json!({"notification_id": "u"})));
        assert_eq!(
            job(Some(json!({"request_id": 3})), Some("u")).push_data(),
            Some(json!({"request_id": 3, "notification_id": "u"}))
        );
    }
}

/// `TvClientConfigService::notifyPlaylistAuthChanged()`: tells the devices signed in with the
/// auth to refetch their client config (`TvClientConfigUpdatedEvent`, on each device's
/// `tv.{type}.{uuid}.{auth}` channel). A failed broadcast is only logged.
pub async fn notify_playlist_auth_changed(playlist_auth_id: i64) -> laravel::Result<()> {
    broadcast_config_updated(col("playlist_auth_id").eq(playlist_auth_id)).await
}

#[derive(db::FromRow)]
struct ConfigDevice {
    notifiable_type: Option<String>,
    notifiable_id: Option<i64>,
    playlist_auth_id: Option<i64>,
}

/// `TvClientConfigService::notifyProfileChanged()`: tells the devices signed in with the
/// profile's Playlist Auths to refetch their client config, and, for the owner's default
/// profile (`was_or_is_default`), the devices on the owner's playlists signed in without an
/// auth or with an auth that has no profile of its own (`scopeDefaultProfileDevices()`).
pub async fn notify_profile_changed(profile_id: i64, owner_id: i64, was_or_is_default: bool) -> laravel::Result<()> {
    let auth_ids: Vec<i64> = db::table("playlist_auths")
        .filter(col("tv_client_profile_id").eq(profile_id))
        .pluck("id")
        .await?;
    let mut scope = Vec::new();
    if !auth_ids.is_empty() {
        scope.push(col("playlist_auth_id").is_in(auth_ids));
    }
    if was_or_is_default {
        let unprofiled: Vec<i64> = db::table("playlist_auths")
            .filter(col("tv_client_profile_id").is_null())
            .pluck("id")
            .await?;
        let without_profile = if unprofiled.is_empty() {
            col("playlist_auth_id").is_null()
        } else {
            col("playlist_auth_id").is_null() | col("playlist_auth_id").is_in(unprofiled)
        };
        let mut owned = Vec::new();
        for kind in [Kind::Standard, Kind::Custom, Kind::Merged, Kind::Alias] {
            let ids: Vec<i64> = db::table(kind.table())
                .filter(col("user_id").eq(owner_id))
                .pluck("id")
                .await?;
            if !ids.is_empty() {
                owned.push(col("notifiable_type").eq(kind.morph()) & col("notifiable_id").is_in(ids));
            }
        }
        if !owned.is_empty() {
            scope.push(db::any(owned) & without_profile);
        }
    }
    if scope.is_empty() {
        return Ok(());
    }
    broadcast_config_updated(db::any(scope)).await
}

/// `TvClientConfigService::notifyPlaylists()`: tells the devices signed in to these playlists
/// to refetch their client config (a Home screen saved or deleted).
pub async fn notify_playlists(playlists: &[(Kind, i64)]) -> laravel::Result<()> {
    if playlists.is_empty() {
        return Ok(());
    }
    let scope: Vec<db::Condition> = playlists
        .iter()
        .map(|(kind, id)| col("notifiable_type").eq(kind.morph()) & col("notifiable_id").eq(*id))
        .collect();
    broadcast_config_updated(db::any(scope)).await
}

/// `broadcastTo()`: `client_config.updated` on each unrevoked matching device's channel.
async fn broadcast_config_updated(scope: db::Condition) -> laravel::Result<()> {
    let devices: Vec<ConfigDevice> = db::table("tv_devices")
        .select(["notifiable_type", "notifiable_id", "playlist_auth_id"])
        .filter(col("revoked_at").is_null() & scope)
        .get()
        .await?;
    let mut channels: Vec<String> = Vec::new();
    for device in devices {
        let (Some(morph), Some(id)) = (device.notifiable_type, device.notifiable_id) else {
            continue;
        };
        let Some(recipient) = Recipient::find(&morph, id).await? else {
            continue;
        };
        let (morph, uuid) = (recipient.kind.morph(), recipient.uuid);
        let wanted = match device.playlist_auth_id {
            Some(auth) => vec![format!("tv.{morph}.{uuid}.{auth}")],
            None => vec![format!("tv.{morph}.{uuid}"), format!("tv.{morph}-admin.{uuid}")],
        };
        for channel in wanted {
            if !channels.contains(&channel) {
                channels.push(channel);
            }
        }
    }
    for channel in channels {
        if let Err(error) = broadcast::private(channel)
            .send_now("client_config.updated", json!({}))
            .await
        {
            tracing::warn!("Failed to broadcast a TV client config update: {error}");
        }
    }
    Ok(())
}
