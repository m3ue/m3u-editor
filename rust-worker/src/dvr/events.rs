//! `DvrRecordingStatusEvent`: a recording's status (or its deletion) pushed to the TV app
//! channels of the DVR setting's playlist, its admin channel, and the channels of every
//! Playlist Auth entitled to that playlist's DVR (`BroadcastsToEntitledTvChannels`).

use laravel::broadcast;
use laravel::db::{self, Selection, col};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::json;

use crate::playlist::output::Kind;
use crate::tv_notifications::{self, Recipient};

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

/// What the event reads: the recording, its channel's names and its DVR setting's owners.
#[derive(db::FromRow)]
struct RecordingRow {
    uuid: Option<laravel::str::Uuid>,
    status: String,
    channel_id: Option<i64>,
    title: Option<String>,
    scheduled_start: Option<Timestamp>,
    scheduled_end: Option<Timestamp>,
    title_custom: Option<String>,
    channel_title: Option<String>,
    playlist_id: Option<i64>,
    playlist_uuid: Option<String>,
    custom_id: Option<i64>,
    custom_uuid: Option<String>,
    merged_id: Option<i64>,
    merged_uuid: Option<String>,
}

/// Loads what the event needs; none when the setting has no owner (PHP sends nothing).
pub async fn recorded(id: i64, timezone: &TimeZone) -> laravel::Result<Option<RecordedEvent>> {
    let row = db::table("dvr_recordings as r")
        .left_join("dvr_settings as s", col("s.id").eq(col("r.dvr_setting_id")))
        .left_join("playlists as p", col("p.id").eq(col("s.playlist_id")))
        .left_join("custom_playlists as cp", col("cp.id").eq(col("s.custom_playlist_id")))
        .left_join("merged_playlists as mp", col("mp.id").eq(col("s.merged_playlist_id")))
        .left_join(
            "channels as c",
            col("c.id").eq(col("r.channel_id")) & col("c.is_aio_failover_clone").eq(false),
        )
        .select([
            col("r.uuid").into(),
            col("r.status").into(),
            col("r.channel_id").into(),
            col("r.title").into(),
            col("r.scheduled_start").into(),
            col("r.scheduled_end").into(),
            col("c.title_custom").into(),
            col("c.title").alias("channel_title"),
            col("p.id").alias("playlist_id"),
            col("p.uuid").alias("playlist_uuid"),
            col("cp.id").alias("custom_id"),
            col("cp.uuid").alias("custom_uuid"),
            col("mp.id").alias("merged_id"),
            col("mp.uuid").alias("merged_uuid"),
        ] as [Selection; 14])
        .filter(col("r.id").eq(id))
        .first::<RecordingRow>()
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let owner = [
        (Kind::Standard, row.playlist_id, row.playlist_uuid),
        (Kind::Custom, row.custom_id, row.custom_uuid),
        (Kind::Merged, row.merged_id, row.merged_uuid),
    ]
    .into_iter()
    .find_map(|(kind, id, uuid)| id.zip(uuid).map(|(id, uuid)| (kind, id, uuid)));
    let Some((owner_kind, owner_id, owner_uuid)) = owner else {
        return Ok(None);
    };
    let iso = |at: Option<Timestamp>| {
        at.map(|at| {
            at.to_zoned_datetime(timezone.clone())
                .strftime("%Y-%m-%dT%H:%M:%S%:z")
                .to_string()
        })
    };
    Ok(Some(RecordedEvent(Recorded {
        owner_kind,
        owner_id,
        owner_uuid,
        uuid: row.uuid.map(|uuid| uuid.to_string()).unwrap_or_default(),
        status: row.status,
        channel_id: row.channel_id,
        channel_name: row.title_custom.or(row.channel_title),
        title: row.title.unwrap_or_default(),
        scheduled_start: iso(row.scheduled_start),
        scheduled_end: iso(row.scheduled_end),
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
        let recipient = Recipient {
            kind: recorded.owner_kind,
            id: recorded.owner_id,
            uuid: recorded.owner_uuid.clone(),
        };
        // Playlist Auths assigned to the playlist (or to its aliases), with DVR on
        let channels = tv_notifications::entitled_channels(&recipient, true, timezone).await?;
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
