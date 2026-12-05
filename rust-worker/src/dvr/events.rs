//! `DvrRecordingStatusEvent`: a recording's status (or its deletion) pushed to the TV app
//! channels of the DVR setting's playlist, its admin channel, and the channels of every
//! Playlist Auth entitled to that playlist's DVR (`BroadcastsToEntitledTvChannels`).

use laravel::broadcast;
use laravel::db::sqlx::Row as _;
use laravel::db::sqlx::types::time::OffsetDateTime;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::json;

use crate::playlist::output::Kind;
use crate::playlist::output::channels::Sql;
use crate::support::app_time;

/// The recording as the event reads it, with the owner of its DVR setting.
struct Recorded {
    owner_kind: Kind,
    owner_id: i64,
    owner_uuid: String,
    uuid: String,
    status: String,
    channel_id: Option<i64>,
    channel_name: Option<String>,
    title: String,
    scheduled_start: Option<String>,
    scheduled_end: Option<String>,
}

/// Loads what the event needs; none when the setting has no owner (PHP sends nothing).
pub async fn recorded(id: i64, timezone: &TimeZone) -> laravel::Result<Option<RecordedEvent>> {
    let mut sql = Sql::default();
    sql.push(
        "select r.uuid::text as uuid, r.status, r.channel_id, r.title, r.scheduled_start, r.scheduled_end, \
        c.title_custom, c.title as channel_title, \
        p.id as playlist_id, p.uuid::text as playlist_uuid, cp.id as custom_id, cp.uuid::text as custom_uuid, \
        mp.id as merged_id, mp.uuid::text as merged_uuid \
        from dvr_recordings r \
        left join dvr_settings s on s.id = r.dvr_setting_id \
        left join playlists p on p.id = s.playlist_id \
        left join custom_playlists cp on cp.id = s.custom_playlist_id \
        left join merged_playlists mp on mp.id = s.merged_playlist_id \
        left join channels c on c.id = r.channel_id and c.is_aio_failover_clone = false \
        where r.id = ",
    )
    .int(id);
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let owner = [
        (Kind::Standard, "playlist_id", "playlist_uuid"),
        (Kind::Custom, "custom_id", "custom_uuid"),
        (Kind::Merged, "merged_id", "merged_uuid"),
    ]
    .into_iter()
    .find_map(|(kind, id, uuid)| {
        let id: Option<i64> = row.try_get(id).ok().flatten();
        let uuid: Option<String> = row.try_get(uuid).ok().flatten();
        id.zip(uuid).map(|(id, uuid)| (kind, id, uuid))
    });
    let Some((owner_kind, owner_id, owner_uuid)) = owner else {
        return Ok(None);
    };
    let iso = |column: &str| -> laravel::Result<Option<String>> {
        let at: Option<OffsetDateTime> = row.try_get(column)?;
        Ok(at
            .and_then(|at| Timestamp::from_nanosecond(at.unix_timestamp_nanos()).ok())
            .map(|at| {
                at.to_zoned_datetime(timezone.clone())
                    .strftime("%Y-%m-%dT%H:%M:%S%:z")
                    .to_string()
            }))
    };
    Ok(Some(RecordedEvent(Recorded {
        owner_kind,
        owner_id,
        owner_uuid,
        uuid: row.try_get::<Option<String>, _>("uuid")?.unwrap_or_default(),
        status: row.try_get("status")?,
        channel_id: row.try_get("channel_id")?,
        channel_name: row
            .try_get::<Option<String>, _>("title_custom")?
            .or(row.try_get("channel_title")?),
        title: row.try_get::<Option<String>, _>("title")?.unwrap_or_default(),
        scheduled_start: iso("scheduled_start")?,
        scheduled_end: iso("scheduled_end")?,
    })))
}

/// A recording's event, loaded before anything (such as a delete) removes the row.
pub struct RecordedEvent(Recorded);

impl RecordedEvent {
    /// Sends the event with this status (the recording's own, or `deleted`); failures are
    /// logged, as a broadcast must never fail the request.
    pub async fn send(&self, status: Option<&str>, timezone: &TimeZone) {
        if let Err(error) = self.try_send(status, timezone).await {
            tracing::warn!("Failed to broadcast a DVR recording status: {error}");
        }
    }

    async fn try_send(&self, status: Option<&str>, timezone: &TimeZone) -> laravel::Result<()> {
        let recorded = &self.0;
        let morph = recorded.owner_kind.morph();
        let mut channels = vec![
            format!("tv.{morph}.{}", recorded.owner_uuid),
            format!("tv.{morph}-admin.{}", recorded.owner_uuid),
        ];
        // Playlist Auths assigned to the playlist (or to its aliases), with DVR on
        let now = app_time::wall_clock(laravel::now().timestamp(), timezone);
        let mut sql = Sql::default();
        sql.push("select pa.id, a.authenticatable_type, coalesce(p.uuid::text, cp.uuid::text, mp.uuid::text, al.uuid::text) as uuid \
            from playlist_auths pa join authenticatables a on a.playlist_auth_id = pa.id \
            left join playlists p on a.authenticatable_type = 'playlist' and p.id = a.authenticatable_id \
            left join custom_playlists cp on a.authenticatable_type = 'custom_playlist' and cp.id = a.authenticatable_id \
            left join merged_playlists mp on a.authenticatable_type = 'merged_playlist' and mp.id = a.authenticatable_id \
            left join playlist_aliases al on a.authenticatable_type = 'alias' and al.id = a.authenticatable_id \
            where pa.enabled = true and pa.dvr_enabled = true and (pa.expires_at is null or pa.expires_at > ")
            .text(now.to_zoned_datetime(TimeZone::UTC).strftime("%Y-%m-%d %H:%M:%S").to_string())
            .push("::timestamp) and ((a.authenticatable_type = ")
            .text(morph.to_owned())
            .push(" and a.authenticatable_id = ")
            .int(recorded.owner_id)
            .push(")");
        let alias_column = match recorded.owner_kind {
            Kind::Standard => Some("playlist_id"),
            Kind::Custom => Some("custom_playlist_id"),
            _ => None,
        };
        if let Some(column) = alias_column {
            sql.push(" or (a.authenticatable_type = 'alias' and a.authenticatable_id in (select id from playlist_aliases where ")
                .push(column)
                .push(" = ")
                .int(recorded.owner_id)
                .push("))");
        }
        sql.push(") order by pa.id");
        for row in sql.fetch_all().await? {
            let auth_id: i64 = row.try_get("id")?;
            let kind: String = row.try_get("authenticatable_type")?;
            let Some(uuid) = row.try_get::<Option<String>, _>("uuid")? else {
                continue;
            };
            channels.push(format!("tv.{kind}.{uuid}.{auth_id}"));
        }
        let payload = json!({
            "notifiableType": morph,
            "notifiableUuid": recorded.owner_uuid,
            "uuid": recorded.uuid,
            "status": status.unwrap_or(&recorded.status),
            "channel_id": recorded.channel_id,
            "channel_name": recorded.channel_name,
            "title": recorded.title,
            "scheduled_start": recorded.scheduled_start,
            "scheduled_end": recorded.scheduled_end,
        });
        for channel in channels {
            broadcast::private(channel)
                .send_now("dvr.status", payload.clone())
                .await?;
        }
        Ok(())
    }
}

/// `broadcastStatus()` (or, with a status, `broadcastDeleted()`'s shape) for a recording row.
pub async fn broadcast_status(id: i64, status: Option<&str>, timezone: &TimeZone) {
    match recorded(id, timezone).await {
        Ok(Some(event)) => event.send(status, timezone).await,
        Ok(None) => {}
        Err(error) => tracing::warn!("Failed to read a DVR recording to broadcast: {error}"),
    }
}
