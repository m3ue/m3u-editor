//! A recording's page (`ViewDvrRecording` and `DvrRecordingResource::infolist()`): its
//! artwork, show information, timing and file details, with its actions.

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel_rust_wayfinder::Page;
use laravel_rust_wayfinder::typescript;
use serde::Serialize;

use super::{Recording, actions, duration, find, names, owner_names, status_colors, status_label};
use crate::http::handlers::ui::resource::{Action, Icon, Tone};
use crate::models::User;
use crate::support::numbers::number_format;
use crate::support::php_date_format;
use crate::support::settings::GeneralSettings;

/// The recording's page.
#[derive(Page)]
#[page("dvr-recordings/Show")]
pub struct Show {
    recording: RecordingDetails,
    actions: Vec<Action>,
}

/// The infolist's entries, formatted.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct RecordingDetails {
    title: String,
    subtitle: Option<String>,
    status: String,
    status_tone: Tone,
    post_processing_step: Option<String>,
    channel: Option<String>,
    playlist: Option<String>,
    season: Option<i16>,
    episode: Option<i16>,
    description: Option<String>,
    scheduled_start: String,
    scheduled_end: String,
    actual_start: Option<String>,
    actual_end: Option<String>,
    duration: String,
    file_size: String,
    file_path: String,
    error_message: Option<String>,
    series_poster: Option<String>,
    episode_cover: Option<String>,
    programme_icon: Option<String>,
    channel_icon: Option<String>,
}

/// `getEpisodeCoverAttribute()` and the series cover `getSeriesPosterAttribute()` prefers:
/// the library episode's cover and its series' cover.
async fn library_covers(recording_id: i64) -> laravel::Result<(Option<String>, Option<String>)> {
    let covers: Option<(Option<String>, Option<String>)> = db::table("episodes as e")
        .left_join("series as s", col("s.id").eq(col("e.series_id")))
        .select([col("e.cover").into(), col("s.cover").alias("series_cover")] as [db::Selection; 2])
        .filter(col("e.dvr_recording_id").eq(recording_id))
        .first()
        .await?;
    let present = |value: Option<String>| value.filter(|value| !value.is_empty());
    Ok(covers.map_or((None, None), |(episode, series)| (present(episode), present(series))))
}

/// `getChannelIconAttribute()`: the channel's EPG channel's custom icon, else its icon, else
/// the channel's logo.
async fn channel_icon(channel_id: Option<i64>) -> laravel::Result<Option<String>> {
    let Some(channel_id) = channel_id else {
        return Ok(None);
    };
    let icons: Option<(Option<String>, Option<String>, Option<String>)> = db::table("channels as c")
        .left_join("epg_channels as e", col("e.id").eq(col("c.epg_channel_id")))
        .select([col("e.icon_custom").into(), col("e.icon").into(), col("c.logo").into()] as [db::Selection; 3])
        .filter(col("c.id").eq(channel_id))
        .first()
        .await?;
    Ok(icons.and_then(|(custom, icon, logo)| {
        [custom, icon, logo]
            .into_iter()
            .flatten()
            .find(|value| !value.is_empty())
    }))
}

pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::inertia::Page> {
    let recording: Recording = find(&user, id).await?;
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());
    let date = |at: Timestamp| php_date_format::format(&at.to_zoned_datetime(timezone.clone()), &date_format);
    let channel = match recording.channel_id {
        Some(channel_id) => names("channels", "title", vec![channel_id]).await?.remove(&channel_id),
        None => None,
    };
    let playlist = owner_names(vec![recording.dvr_setting_id])
        .await?
        .remove(&recording.dvr_setting_id);
    let (episode_cover, series_poster) = library_covers(recording.id).await?;
    let programme_icon = recording
        .epg_programme_data
        .as_ref()
        .and_then(|data| data.get("icon"))
        .and_then(|icon| icon.as_str())
        .filter(|icon| !icon.is_empty())
        .map(str::to_owned);
    let status = status_label(&recording.status);
    let status_tone = status_colors()
        .into_iter()
        .find(|(label, _)| *label == status)
        .map_or(Tone::Gray, |(_, tone)| tone);
    let mut header = vec![Action::visit("back", "Back to Recordings", "/dvr-recordings").icon(Icon::ArrowLeft)];
    let key = recording.id.to_string();
    header.extend(
        actions(&recording.offered())
            .into_iter()
            .filter(|action| action.name != "view")
            .map(|mut action| {
                action.url = action.url.replace("{key}", &key);
                match action.name.as_str() {
                    "cancel" => action.label = "Cancel Recording".to_owned(),
                    "delete" => action.url.push_str("?to=index"),
                    _ => {}
                }
                action
            }),
    );
    let details = RecordingDetails {
        title: recording.title.clone(),
        subtitle: recording.subtitle.clone(),
        status,
        status_tone,
        post_processing_step: recording.post_processing_step.clone().filter(|step| !step.is_empty()),
        channel,
        playlist,
        season: recording.season,
        episode: recording.episode,
        description: recording.description.clone().filter(|text| !text.is_empty()),
        scheduled_start: date(recording.scheduled_start),
        scheduled_end: date(recording.scheduled_end),
        actual_start: recording.actual_start.map(date),
        actual_end: recording.actual_end.map(date),
        duration: duration(recording.duration_seconds),
        file_size: match recording.file_size_bytes.filter(|bytes| *bytes > 0) {
            Some(bytes) => format!("{} MB", number_format(bytes as f64 / 1024.0 / 1024.0, 1)),
            None => "-".to_owned(),
        },
        file_path: recording
            .file_path
            .clone()
            .filter(|path| !path.is_empty())
            .unwrap_or_else(|| "-".to_owned()),
        error_message: recording.error_message.clone().filter(|error| !error.is_empty()),
        series_poster,
        episode_cover,
        programme_icon,
        channel_icon: channel_icon(recording.channel_id).await?,
    };
    Ok(Show {
        recording: details,
        actions: header,
    }
    .render())
}
