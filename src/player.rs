//! The in-app player's streams: what `getFloatingPlayerAttributes()` gives a channel, an
//! episode or a DVR recording (its URL and format through the Xtream stream routes, with the
//! owner's credentials and the in-app stream profile), and the shapes the UI opens them as.

use laravel::db::{self, col};
use laravel_rust_wayfinder::typescript;
use serde::Serialize;
use serde_json::{Value, json};

use crate::dvr::recording::{Recording, Setting};
use crate::models::{Channel, Episode};
use crate::playlist::output::{self, Kind};
use crate::proxy::stream_profile::{self, StreamProfile};
use crate::support::settings::GeneralSettings;
use crate::support::{json as php, php_url, url};

/// A stream the player opens: the floating player's attributes.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct PlayerItem {
    /// What tells two items apart (a channel's id, `episode-{id}`, `dvr-recording-{id}`).
    pub id: String,
    /// The channel, episode or recording the progress and the proxy's stop are for.
    pub stream_id: Option<i64>,
    /// `live`, `vod`, `episode` or `dvr_recording`.
    pub content_type: String,
    pub playlist_id: Option<i64>,
    pub series_id: Option<i64>,
    pub season_number: Option<i64>,
    pub title: String,
    pub display_title: String,
    pub logo: Option<String>,
    pub url: String,
    pub format: String,
    /// What the proxy's stop takes: `channel` or `episode`.
    #[serde(rename = "type")]
    pub kind: String,
    /// A recording's commercial breaks (`[{start, end}]`).
    pub edl_url: Option<String>,
    /// An AIOStreams title's watch details, which its progress is saved with (`null` for
    /// anything else).
    pub aiostreams: Option<AioWatch>,
}

/// What an AIOStreams title's progress is saved with (`AioStreamsBrowse::buildWatchContext()`):
/// it has no row of the library's, so the title and artwork travel with it.
#[typescript]
#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct AioWatch {
    pub aio_item_id: String,
    pub aio_integration_id: i64,
    pub title: Option<String>,
    pub episode_title: Option<String>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    pub thumbnail_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub rating: Option<String>,
    pub year: Option<String>,
    pub plot: Option<String>,
}

/// What `Channel::getProxyUrl()` reads from a channel.
pub struct ChannelStream<'a> {
    pub id: i64,
    pub is_vod: bool,
    pub url: Option<&'a str>,
    pub container_extension: Option<&'a str>,
    /// The channel's Xtream playlist output (`xtream_config['output'] ?? 'ts'`), `None` for
    /// other playlists.
    pub xtream_output: Option<String>,
}

/// `Channel::getProxyUrl(withFormat: true, internal: true)`: the relative Xtream stream URL the
/// in-app player opens, and its format (the profile's, else the one the source implies).
pub fn channel_url(
    stream: &ChannelStream<'_>,
    profile_format: Option<String>,
    username: &str,
    password: &str,
) -> (String, String) {
    let path = stream.url.and_then(php_url::path).unwrap_or_default();
    let detected = if path.ends_with(".m3u8") {
        "m3u8".to_owned()
    } else if path.ends_with(".mpd") {
        "mpd".to_owned()
    } else if path.ends_with(".ts") {
        "ts".to_owned()
    } else if stream.is_vod {
        stream.container_extension.unwrap_or("mkv").to_owned()
    } else if let Some(output) = &stream.xtream_output {
        output.clone()
    } else {
        stream.container_extension.unwrap_or("ts").to_owned()
    };
    let format = profile_format
        .filter(|format| php::truthy(&json!(format)))
        .unwrap_or(detected);
    let kind = if stream.is_vod { "movie" } else { "live" };
    let path = format!(
        "/{kind}/{}/{}/{}.{format}",
        url::rawurlencode(username),
        url::rawurlencode(password),
        stream.id
    );
    (format!("{}?proxy=true&player=true", path.trim_end_matches('.')), format)
}

/// The format a channel plays in: its own profile's, else the in-app default's (unwrapped
/// against its probe data), else a movie's container (the proxy then passes the file through).
pub async fn channel_profile_format(
    channel_profile_id: Option<i64>,
    is_vod: bool,
    container_extension: Option<&str>,
    stream_stats: Option<&Value>,
    settings: &GeneralSettings,
) -> laravel::Result<Option<String>> {
    let default = settings
        .value(if is_vod {
            "default_vod_stream_profile_id"
        } else {
            "default_stream_profile_id"
        })
        .filter(|id| php::truthy(id))
        .map(php::int);
    let profile = stream_profile::unwrap(
        StreamProfile::find_some(channel_profile_id.or(default)).await?,
        stream_stats,
    )
    .await?;
    Ok(match profile {
        Some(profile) => profile.format,
        None if is_vod => Some(container_extension.unwrap_or("mkv").to_owned()),
        None => None,
    })
}

/// The owner's name and the playlist's internal password, which the owner's in-app streams use.
async fn owner_credentials(user_id: Option<i64>, playlist: &output::Playlist) -> laravel::Result<(String, String)> {
    let name: Option<String> = match user_id {
        Some(id) => db::table("users").filter(col("id").eq(id)).value("name").await?,
        None => None,
    };
    Ok((name.unwrap_or_else(|| "admin".to_owned()), playlist.internal_password()))
}

/// `$playlist->xtream_config['output'] ?? 'ts'` for a standard Xtream playlist.
fn xtream_output(playlist: &output::Playlist, xtream: bool) -> Option<String> {
    xtream.then(|| {
        playlist
            .xtream_config
            .as_ref()
            .and_then(|config| config.get("output"))
            .filter(|output| !output.is_null())
            .map_or_else(|| "ts".to_owned(), php::to_string)
    })
}

/// `Channel::getFloatingPlayerAttributes()`, for the channel's owner.
pub async fn channel(id: i64, user_id: i64, settings: &GeneralSettings) -> laravel::Result<Option<PlayerItem>> {
    let Some(channel) = Channel::query()
        .filter(Channel::id.eq(id) & Channel::user_id.eq(user_id))
        .first()
        .await?
    else {
        return Ok(None);
    };
    // `$this->playlist ?? $this->customPlaylist`
    let (playlist, xtream) = match channel.playlist_id {
        Some(id) => match output::find(Kind::Standard, id).await? {
            Some(playlist) => {
                let xtream: Option<bool> = db::table("playlists").filter(col("id").eq(id)).value("xtream").await?;
                (Some(playlist), xtream.unwrap_or(false))
            }
            None => (None, false),
        },
        None => (None, false),
    };
    let playlist = match (playlist, channel.custom_playlist_id) {
        (Some(playlist), _) => playlist,
        (None, Some(id)) => match output::find(Kind::Custom, id).await? {
            Some(playlist) => playlist,
            None => return Ok(None),
        },
        (None, None) => return Ok(None),
    };
    let is_vod = channel.is_vod.unwrap_or(false);
    let profile_format = channel_profile_format(
        channel.stream_profile_id,
        is_vod,
        channel.container_extension.as_deref(),
        channel.stream_stats.as_ref(),
        settings,
    )
    .await?;
    let (username, password) = owner_credentials(channel.user_id, &playlist).await?;
    let original = channel.url_custom.as_deref().or(channel.url.as_deref());
    let (url, format) = channel_url(
        &ChannelStream {
            id: channel.id,
            is_vod,
            url: original,
            container_extension: channel.container_extension.as_deref(),
            xtream_output: xtream_output(&playlist, xtream),
        },
        profile_format,
        &username,
        &password,
    );
    let title = channel
        .name_custom
        .clone()
        .or_else(|| channel.name.clone())
        .unwrap_or_default();
    let display_title = channel
        .title_custom
        .clone()
        .or_else(|| channel.title.clone())
        .or_else(|| channel.name_custom.clone())
        .or_else(|| channel.name.clone())
        .unwrap_or_default();
    Ok(Some(PlayerItem {
        id: channel.id.to_string(),
        stream_id: Some(channel.id),
        content_type: if is_vod { "vod" } else { "live" }.to_owned(),
        playlist_id: channel.playlist_id,
        series_id: None,
        season_number: None,
        title,
        display_title,
        logo: channel
            .logo_internal
            .clone()
            .or_else(|| channel.logo.clone())
            .filter(|logo| !logo.is_empty()),
        url,
        format,
        kind: "channel".to_owned(),
        edl_url: None,
        aiostreams: None,
    }))
}

/// `Episode::getFloatingPlayerAttributes()`, for the episode's owner: the in-app VOD profile's
/// format, else the episode's container.
pub async fn episode(id: i64, user_id: i64, settings: &GeneralSettings) -> laravel::Result<Option<PlayerItem>> {
    let Some(episode) = Episode::query()
        .filter(Episode::id.eq(id) & Episode::user_id.eq(user_id))
        .first()
        .await?
    else {
        return Ok(None);
    };
    let Some(playlist) = output::find(Kind::Standard, episode.playlist_id).await? else {
        return Ok(None);
    };
    let xtream: Option<bool> = db::table("playlists")
        .filter(col("id").eq(episode.playlist_id))
        .value("xtream")
        .await?;
    let default = settings
        .value("default_vod_stream_profile_id")
        .filter(|id| php::truthy(id))
        .map(php::int);
    let profile_format = match StreamProfile::find_some(default).await? {
        Some(profile) => profile.format,
        None => Some(episode.container_extension.clone().unwrap_or_else(|| "mkv".into())),
    };
    let path = episode.url.as_deref().and_then(php_url::path).unwrap_or_default();
    let detected = if path.ends_with(".m3u8") {
        "m3u8".to_owned()
    } else if path.ends_with(".ts") {
        "ts".to_owned()
    } else if xtream.unwrap_or(false) {
        // `$playlist->xtream_config['output'] ?? 'mkv'`
        playlist
            .xtream_config
            .as_ref()
            .and_then(|config| config.get("output"))
            .filter(|output| !output.is_null())
            .map_or_else(|| "mkv".to_owned(), php::to_string)
    } else {
        episode.container_extension.clone().unwrap_or_else(|| "mkv".into())
    };
    let format = profile_format
        .filter(|format| php::truthy(&json!(format)))
        .unwrap_or(detected);
    let (username, password) = owner_credentials(episode.user_id, &playlist).await?;
    let path = format!(
        "/series/{}/{}/{}.{format}",
        url::rawurlencode(&username),
        url::rawurlencode(&password),
        episode.id
    );
    let title = episode.title.clone().unwrap_or_default();
    Ok(Some(PlayerItem {
        id: format!("episode-{}", episode.id),
        stream_id: Some(episode.id),
        content_type: "episode".to_owned(),
        playlist_id: Some(episode.playlist_id),
        series_id: episode.series_id,
        season_number: episode.season.map(i64::from),
        display_title: title.clone(),
        title,
        logo: episode.cover.clone().filter(|cover| !cover.is_empty()),
        url: format!("{}?proxy=true&player=true", path.trim_end_matches('.')),
        format,
        kind: "episode".to_owned(),
        edl_url: None,
        aiostreams: None,
    }))
}

/// `DvrRecording::getFloatingPlayerAttributes()`, for the recording's owner: a finished
/// recording's file in the setting's output format, else its live HLS, and its commercials.
pub async fn dvr_recording(id: i64, user_id: i64) -> laravel::Result<Option<PlayerItem>> {
    let Some(recording) = Recording::query()
        .filter(Recording::id.eq(id) & Recording::user_id.eq(user_id))
        .first()
        .await?
    else {
        return Ok(None);
    };
    let setting = Setting::query().find(recording.dvr_setting_id).await?;
    let mut owner = None;
    if let Some(setting) = &setting {
        for (kind, id) in [
            (Kind::Standard, setting.playlist_id),
            (Kind::Custom, setting.custom_playlist_id),
            (Kind::Merged, setting.merged_playlist_id),
        ] {
            if let Some(id) = id
                && let Some(playlist) = output::find(kind, id).await?
            {
                owner = Some(playlist);
                break;
            }
        }
    }
    let format = if recording.status == "completed" {
        let configured = setting.as_ref().map_or("mp4", Setting::output_format);
        Setting::file_format(recording.file_path.as_deref(), configured).to_owned()
    } else {
        "m3u8".to_owned()
    };
    let username: Option<String> = db::table("users")
        .filter(col("id").eq(recording.user_id))
        .value("name")
        .await?;
    let password = owner
        .as_ref()
        .map(output::Playlist::internal_password)
        .unwrap_or_default();
    let base = format!(
        "/dvr/{}/{}/{}",
        url::rawurlencode(&username.unwrap_or_default()),
        url::rawurlencode(&password),
        recording.uuid
    );
    let title = recording.display_title();
    Ok(Some(PlayerItem {
        id: format!("dvr-recording-{}", recording.id),
        stream_id: Some(recording.id),
        content_type: "dvr_recording".to_owned(),
        playlist_id: owner.as_ref().map(|playlist| playlist.id),
        series_id: None,
        season_number: None,
        display_title: title.clone(),
        title,
        logo: None,
        url: format!("{base}.{format}"),
        format,
        kind: "channel".to_owned(),
        edl_url: Some(format!("{base}/edl")),
        aiostreams: None,
    }))
}
