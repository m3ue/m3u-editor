//! What library items integrated from a DVR recording show about it: when and from which
//! channel it was recorded, and its commercial-skip EDL (`dvrRecordedFields()`, `dvrEdlUrl()`,
//! `dvrRecordingVisibleToCaller()`).

use laravel::db::{self, Selection, col};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use super::{Context, Login};

/// A recording as these fields read it.
pub struct Recording {
    pub uuid: Option<String>,
    pub status: Option<String>,
    pub playlist_auth_id: Option<i64>,
    pub channel_id: Option<i64>,
    /// `recordedAt()`: the programme's start, else the actual start, else the scheduled one.
    pub recorded_at: Option<Timestamp>,
    /// `sourceChannelName()`.
    pub channel_name: Option<String>,
    /// `shouldRunComskip()`: the rule's setting, else the DVR setting's.
    pub runs_comskip: bool,
}

/// The recording's columns these fields read, with its channel's, rule's and DVR setting's.
#[derive(db::FromRow)]
struct RecordingRow {
    uuid: Option<laravel::str::Uuid>,
    status: Option<String>,
    playlist_auth_id: Option<i64>,
    channel_id: Option<i64>,
    programme_start: Option<Timestamp>,
    actual_start: Option<Timestamp>,
    scheduled_start: Option<Timestamp>,
    channel_title: Option<String>,
    channel_name: Option<String>,
    rule_comskip: Option<bool>,
    setting_comskip: Option<bool>,
}

/// The recording, with its channel, rule and DVR setting.
pub async fn recording(id: i64) -> laravel::Result<Option<Recording>> {
    let row = db::table("dvr_recordings as r")
        .left_join("channels as c", col("c.id").eq(col("r.channel_id")))
        .left_join(
            "dvr_recording_rules as rule",
            col("rule.id").eq(col("r.dvr_recording_rule_id")),
        )
        .left_join("dvr_settings as setting", col("setting.id").eq(col("r.dvr_setting_id")))
        .select([
            col("r.uuid").into(),
            col("r.status").into(),
            col("r.playlist_auth_id").into(),
            col("r.channel_id").into(),
            col("r.programme_start").into(),
            col("r.actual_start").into(),
            col("r.scheduled_start").into(),
            col("c.title").alias("channel_title"),
            col("c.name").alias("channel_name"),
            col("rule.enable_comskip").alias("rule_comskip"),
            col("setting.enable_comskip").alias("setting_comskip"),
        ] as [Selection; 11])
        .filter(col("r.id").eq(id))
        .first::<RecordingRow>()
        .await?;
    Ok(row.map(|row| Recording {
        uuid: row.uuid.map(|uuid| uuid.to_string()),
        status: row.status,
        playlist_auth_id: row.playlist_auth_id,
        channel_id: row.channel_id,
        recorded_at: row.programme_start.or(row.actual_start).or(row.scheduled_start),
        channel_name: row.channel_title.or(row.channel_name),
        runs_comskip: row.rule_comskip.unwrap_or_else(|| row.setting_comskip.unwrap_or(false)),
    }))
}

/// `dvrRecordingVisibleToCaller()`: a Playlist Auth only sees its own recordings, and any other
/// login on an alias that limits its groups those of the channels it serves.
pub async fn visible_to(recording: &Recording, login: &Login) -> laravel::Result<bool> {
    if login.is_guest() {
        return Ok(recording.playlist_auth_id == login.playlist_auth.as_ref().map(|auth| auth.id));
    }
    match (super::features::filtered_alias(&login.playlist), recording.channel_id) {
        (None, _) => Ok(true),
        (Some(_), None) => Ok(false),
        (Some(alias), Some(channel_id)) => {
            crate::playlist::output::channels::related(alias)
                .await?
                .filter(col("channels.id").eq(channel_id))
                .exists()
                .await
        }
    }
}

/// `dvrRecordedFields()`: the non-blank recording fields.
pub fn recorded_fields(recording: &Recording, timezone: &TimeZone) -> Vec<(&'static str, Value)> {
    let recorded_at = recording.recorded_at.map(|at| {
        at.to_zoned_datetime(timezone.clone())
            .strftime("%Y-%m-%dT%H:%M:%S%:z")
            .to_string()
    });
    [
        ("dvr_uuid", recording.uuid.clone()),
        ("dvr_recorded_at", recorded_at),
        ("dvr_channel_name", recording.channel_name.clone()),
    ]
    .into_iter()
    .filter_map(|(key, value)| value.filter(|value| !value.is_empty()).map(|value| (key, json!(value))))
    .collect()
}

/// `dvrEdlUrl()`: the EDL of a completed recording comskip ran on.
pub async fn edl_url(recording: &Recording, context: &Context) -> laravel::Result<Option<String>> {
    if recording.status.as_deref() != Some("completed") || !recording.runs_comskip {
        return Ok(None);
    }
    Ok(Some(recording_url(
        context,
        recording.uuid.as_deref().unwrap_or_default(),
        "/edl",
    )))
}

/// `dvrRecordingUrl()`: a recording's URL under `/dvr/{username}/{password}/{uuid}`, the
/// credentials encoded as path segments.
pub fn recording_url(context: &Context, uuid: &str, suffix: &str) -> String {
    use crate::support::url::rawurlencode;
    format!(
        "{}/dvr/{}/{}/{uuid}{suffix}",
        context.base_url,
        rawurlencode(&context.login.username),
        rawurlencode(&context.login.password),
    )
}
