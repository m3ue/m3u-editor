//! What library items integrated from a DVR recording show about it: when and from which
//! channel it was recorded, and its commercial-skip EDL (`dvrRecordedFields()`, `dvrEdlUrl()`,
//! `dvrRecordingVisibleToCaller()`).

use laravel::db::sqlx::Row;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use super::{Context, Login};
use crate::playlist::output::channels::Sql;

/// A recording as these fields read it.
pub struct Recording {
    pub uuid: Option<String>,
    pub status: Option<String>,
    pub playlist_auth_id: Option<i64>,
    /// `recordedAt()`: the programme's start, else the actual start, else the scheduled one.
    pub recorded_at: Option<Timestamp>,
    /// `sourceChannelName()`.
    pub channel_name: Option<String>,
    /// `shouldRunComskip()`: the rule's setting, else the DVR setting's.
    pub runs_comskip: bool,
}

/// The recording, with its channel, rule and DVR setting.
pub async fn recording(id: i64) -> laravel::Result<Option<Recording>> {
    let mut sql = Sql::default();
    sql.push("select r.uuid::text as uuid, r.status, r.playlist_auth_id, coalesce(r.programme_start, r.actual_start, r.scheduled_start) as recorded_at, coalesce(c.title, c.name) as channel_name, rule.enable_comskip as rule_comskip, setting.enable_comskip as setting_comskip from dvr_recordings r left join channels c on c.id = r.channel_id left join dvr_recording_rules rule on rule.id = r.dvr_recording_rule_id left join dvr_settings setting on setting.id = r.dvr_setting_id where r.id = ")
        .int(id);
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let recorded_at: Option<laravel::db::sqlx::types::time::OffsetDateTime> = row.try_get("recorded_at")?;
    let rule: Option<bool> = row.try_get("rule_comskip")?;
    let setting: Option<bool> = row.try_get("setting_comskip")?;
    Ok(Some(Recording {
        uuid: row.try_get("uuid")?,
        status: row.try_get("status")?,
        playlist_auth_id: row.try_get("playlist_auth_id")?,
        recorded_at: recorded_at.and_then(|at| Timestamp::from_nanosecond(at.unix_timestamp_nanos()).ok()),
        channel_name: row.try_get("channel_name")?,
        runs_comskip: rule.unwrap_or_else(|| setting.unwrap_or(false)),
    }))
}

/// `dvrRecordingVisibleToCaller()`: a Playlist Auth only sees its own recordings.
pub fn visible_to(recording: &Recording, login: &Login) -> bool {
    if !login.is_guest() {
        return true;
    }
    recording.playlist_auth_id == login.playlist_auth.as_ref().map(|auth| auth.id)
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
