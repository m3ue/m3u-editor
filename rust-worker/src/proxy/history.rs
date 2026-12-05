//! `StreamHistoryRecorder`: Proxy > Watch History, a `StreamWatchSession` per player connection
//! to a live channel, movie or episode, opened and closed from the proxy's webhooks.

use laravel::db::{self, sqlx::Row as _, values};

use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value};

use crate::models::{Channel, EpgChannel, Episode, PlaylistAuth, PlaylistViewer, Series, StreamWatchSession};
use crate::playlist::output::channels::Sql;
use crate::playlist::output::m3u::Environment;
use crate::playlist::output::{self, Kind, Playlist};
use crate::support::json as php;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_url, storage};

/// What a webhook's recording needs from the request.
pub struct Recorder {
    pub environment: Environment,
    pub timezone: TimeZone,
}

impl Recorder {
    pub fn new(root_url: String, settings: GeneralSettings) -> Self {
        let timezone = settings.timezone();
        Self {
            environment: Environment::new(root_url, settings),
            timezone,
        }
    }

    /// `isEnabled()`.
    fn is_enabled(&self) -> bool {
        crate::xtream::features::proxy_integration_enabled()
            && self.environment.settings.bool("proxy_track_watch_history", false)
    }

    /// `now()` as the editor writes it (to the second).
    fn now(&self) -> Timestamp {
        app_time::to_second(app_time::now(&self.timezone))
    }

    /// `handleWebhook()`: never fails, since the proxy's connection accounting rides on the
    /// same webhook.
    pub async fn handle_webhook(&self, event_type: Option<&str>, stream_id: Option<&str>, data: &Map<String, Value>) {
        let Some(stream_id) = stream_id.filter(|id| !matches!(*id, "" | "0")) else {
            return;
        };
        if !self.is_enabled() {
            return;
        }
        let client_id = data.get("client_id").map(php::to_string).unwrap_or_default();
        let outcome = match event_type {
            Some("client_connected") => {
                let metadata = php_array(data.get("metadata"));
                self.open(stream_id, &client_id, data, &metadata).await.map(|_| ())
            }
            Some("client_disconnected") => {
                let bytes = data.get("bytes_served").filter(|value| !value.is_null()).map(php::int);
                self.close_client(stream_id, &client_id, bytes, "disconnected").await
            }
            Some("stream_stopped") => self.close_stream(stream_id, "stream_stopped").await,
            _ => Ok(()),
        };
        if let Err(error) = outcome {
            tracing::warn!(
                event_type,
                stream_id,
                error = %error,
                "Watch history: failed to record proxy webhook"
            );
        }
    }

    /// `open()`: a session for this client on this stream, or the open one refreshed. A live
    /// channel's programme is looked up after the response.
    async fn open(
        &self,
        stream_id: &str,
        client_id: &str,
        client: &Map<String, Value>,
        metadata: &Value,
    ) -> laravel::Result<Option<i64>> {
        if client_id.is_empty() {
            return Ok(None);
        }
        let bytes_served = client
            .get("bytes_served")
            .filter(|value| !value.is_null())
            .map(php::int);
        let now = self.now();
        let existing = StreamWatchSession::query()
            .filter(
                StreamWatchSession::ended_at.is_null()
                    & StreamWatchSession::proxy_client_id.eq(client_id)
                    & StreamWatchSession::proxy_stream_id.eq(stream_id),
            )
            .first()
            .await?;
        if let Some(existing) = existing {
            let query = StreamWatchSession::query().filter(StreamWatchSession::id.eq(existing.id));
            match bytes_served {
                Some(bytes) => {
                    query
                        .update_values(values! { last_seen_at: now, bytes_served: bytes, updated_at: now })
                        .await?
                }
                None => {
                    query
                        .update_values(values! { last_seen_at: now, updated_at: now })
                        .await?
                }
            };
            return Ok(Some(existing.id));
        }

        let Some(content) = self.resolve_content(metadata).await? else {
            return Ok(None);
        };
        let playlist = match metadata.get("playlist_uuid").filter(|uuid| php::filled(uuid)) {
            Some(uuid) => output::resolve(&php::to_string(uuid)).await?,
            None => None,
        };
        let user_id = playlist.as_ref().map_or(content.user_id, |playlist| playlist.user_id);
        let username = client
            .get("username")
            .filter(|name| php::filled(name))
            .map(php::to_string);
        let auth = resolve_playlist_auth(user_id, username.as_deref(), metadata.get("playlist_auth_id")).await?;
        let viewer_id = match &auth {
            Some(auth) => resolve_viewer_id(auth.id, playlist.as_ref()).await?,
            None => None,
        };

        let numeric = |key: &str| metadata.get(key).filter(|value| php::is_numeric(value)).map(php::int);
        let media_info = content.media_info.filter(|info| !info.is_empty()).map(Value::Object);
        let stored_metadata = php::truthy(metadata).then(|| metadata.clone());
        let id = db::table("stream_watch_sessions")
            .insert_get_id(
                values! {
                    content_type: content.content_type,
                    channel_id: content.channel_id,
                    episode_id: content.episode_id,
                    series_id: content.series_id,
                    title: content.title,
                    episode_title: content.episode_title,
                    season_number: content.season_number,
                    episode_number: content.episode_number,
                    year: content.year,
                    tmdb_id: content.tmdb_id,
                    imdb_id: content.imdb_id,
                    thumbnail_url: content.thumbnail_url,
                    user_id: user_id,
                    playlist_auth_id: auth.as_ref().map(|auth| auth.id),
                    playlist_viewer_id: viewer_id,
                    playlist_type: playlist.as_ref().map(|playlist| playlist.kind.morph()),
                    playlist_id: playlist.as_ref().map(|playlist| playlist.id),
                    proxy_stream_id: stream_id,
                    proxy_client_id: client_id,
                    username: username,
                    ip_address: client.get("ip_address").filter(|value| !value.is_null()).map(php::to_string),
                    user_agent: client.get("user_agent").filter(|value| !value.is_null()).map(php::to_string),
                    is_transcoded: filter_bool(metadata.get("transcoding")),
                    is_timeshift: filter_bool(metadata.get("timeshift")),
                    stream_profile_id: numeric("profile_id"),
                    provider_profile_id: numeric("provider_profile_id"),
                    media_info: json_text(media_info.as_ref()),
                    metadata: json_text(stored_metadata.as_ref()),
                    started_at: now,
                    last_seen_at: now,
                    bytes_served: bytes_served,
                    updated_at: now,
                    created_at: now,
                },
                "id",
            )
            .await?;

        if content.content_type == "live" {
            // Reading the guide touches disk; keep it off the webhook's response
            let timezone = self.timezone.clone();
            laravel::task::spawn(async move {
                if let Err(error) = record_programme(id, &timezone).await {
                    tracing::warn!(session_id = id, error = %error, "Watch history: programme lookup failed");
                }
            });
        }
        Ok(Some(id))
    }

    /// `closeClient()`: the client's open session on this stream, else its latest open one
    /// (a normalized live stream reports its clients under a related stream id).
    async fn close_client(
        &self,
        stream_id: &str,
        client_id: &str,
        bytes_served: Option<i64>,
        reason: &str,
    ) -> laravel::Result<()> {
        if client_id.is_empty() {
            return Ok(());
        }
        let open = || {
            StreamWatchSession::query()
                .filter(StreamWatchSession::ended_at.is_null() & StreamWatchSession::proxy_client_id.eq(client_id))
        };
        let session = match open()
            .filter(StreamWatchSession::proxy_stream_id.eq(stream_id))
            .first()
            .await?
        {
            Some(session) => Some(session),
            None => open().order_by(StreamWatchSession::started_at.desc()).first().await?,
        };
        if let Some(session) = session {
            self.close(&session, reason, bytes_served).await?;
        }
        Ok(())
    }

    /// `closeStream()`.
    async fn close_stream(&self, stream_id: &str, reason: &str) -> laravel::Result<()> {
        let sessions = StreamWatchSession::query()
            .filter(StreamWatchSession::ended_at.is_null() & StreamWatchSession::proxy_stream_id.eq(stream_id))
            .get()
            .await?;
        for session in &sessions {
            self.close(session, reason, None).await?;
        }
        Ok(())
    }

    /// `StreamWatchSession::close()`: ended now (never before it started), with its length.
    async fn close(
        &self,
        session: &StreamWatchSession,
        reason: &str,
        bytes_served: Option<i64>,
    ) -> laravel::Result<()> {
        let started = app_time::from_wall_clock(session.started_at, &self.timezone);
        let instant = app_time::instant().max(started);
        let ended_at = app_time::to_second(app_time::wall_clock(instant, &self.timezone));
        let duration = (instant.as_second() - started.as_second()) as i32;
        let now = self.now();
        StreamWatchSession::query()
            .filter(StreamWatchSession::id.eq(session.id))
            .update_values(values! {
                ended_at: ended_at,
                duration_seconds: duration,
                bytes_served: bytes_served.or(session.bytes_served),
                end_reason: reason,
                updated_at: now,
            })
            .await?;
        Ok(())
    }

    /// `resolveContent()`: the channel the viewer asked for (not a failover standing in for
    /// it) or the episode, with the details history shows. Network broadcasts, recordings and
    /// other streams aren't history.
    async fn resolve_content(&self, metadata: &Value) -> laravel::Result<Option<Content>> {
        match metadata.get("type").and_then(Value::as_str) {
            Some("channel") => {
                let id = ["requested_channel_id", "original_channel_id", "channel_id", "id"]
                    .iter()
                    .find_map(|key| metadata.get(*key).filter(|value| !value.is_null()));
                let Some(id) = id.filter(|id| php::is_numeric(id)).map(php::int) else {
                    return Ok(None);
                };
                let Some(channel) = Channel::query()
                    .filter(Channel::id.eq(id) & Channel::is_aio_failover_clone.eq(false))
                    .first()
                    .await?
                else {
                    return Ok(None);
                };
                Ok(Some(self.channel_content(channel).await?))
            }
            Some("episode") => {
                let id = ["episode_id", "id"]
                    .iter()
                    .find_map(|key| metadata.get(*key).filter(|value| !value.is_null()));
                let Some(id) = id.filter(|id| php::is_numeric(id)).map(php::int) else {
                    return Ok(None);
                };
                let Some(episode) = Episode::query()
                    .filter(Episode::id.eq(id) & Episode::is_aio_failover_clone.eq(false))
                    .first()
                    .await?
                else {
                    return Ok(None);
                };
                Ok(Some(self.episode_content(episode).await?))
            }
            _ => Ok(None),
        }
    }

    async fn channel_content(&self, channel: Channel) -> laravel::Result<Content> {
        let is_vod = channel.is_vod.unwrap_or(false);
        let title = if is_vod {
            first_truthy([&channel.title_custom, &channel.title, &channel.name])
        } else {
            first_truthy([&channel.name_custom, &channel.name, &channel.title])
        };
        let stats = crate::xtream::streams::emby_stream_stats(channel.stream_stats.as_ref());
        let stat = |key: &str| {
            stats
                .as_ref()
                .and_then(|stats| stats.get(key))
                .filter(|value| !value.is_null() && value.as_str() != Some(""))
                .cloned()
        };
        let mut media_info = Map::new();
        for key in ["resolution", "video_codec", "audio_codec", "audio_channels"] {
            if let Some(value) = stat(key) {
                media_info.insert(key.to_owned(), value);
            }
        }
        let tmdb_id = is_vod.then(|| channel_tmdb_id(&channel)).flatten();
        let imdb_id = if is_vod {
            imdb_id(channel_imdb_id(&channel).as_ref())
        } else {
            None
        };
        let year = channel
            .year
            .as_deref()
            .filter(|year| is_vod && php_truthy_str(year))
            .map(crate::support::numbers::int);
        let thumbnail_url = self.channel_logo_url(&channel).await?;
        Ok(Content {
            user_id: channel.user_id.unwrap_or(0),
            content_type: if is_vod { "vod" } else { "live" },
            channel_id: Some(channel.id),
            episode_id: None,
            series_id: None,
            title: Some(mb_substr(&title, 512)),
            episode_title: None,
            season_number: None,
            episode_number: None,
            year,
            tmdb_id,
            imdb_id,
            thumbnail_url: Some(thumbnail_url),
            media_info: Some(media_info),
        })
    }

    async fn episode_content(&self, episode: Episode) -> laravel::Result<Content> {
        let series = match episode.series_id {
            Some(id) => Series::query().find(id).await?,
            None => None,
        };
        let title = series
            .as_ref()
            .and_then(|series| series.name.clone())
            .or_else(|| episode.title.clone())
            .unwrap_or_default();
        let series_imdb = series.as_ref().and_then(series_imdb_id);
        let thumbnail_url = match series
            .as_ref()
            .filter(|series| series.cover.as_deref().is_some_and(php_truthy_str))
        {
            Some(series) => self.series_logo_url(series).await?,
            None => self.episode_logo_url(&episode).await?,
        };
        Ok(Content {
            user_id: episode.user_id.unwrap_or(0),
            content_type: "episode",
            channel_id: None,
            episode_id: Some(episode.id),
            series_id: episode.series_id,
            title: Some(mb_substr(&title, 512)),
            episode_title: episode
                .title
                .as_deref()
                .filter(|title| php_truthy_str(title))
                .map(|title| mb_substr(title, 512)),
            season_number: episode.season.map(i64::from),
            episode_number: episode.episode_num.map(i64::from),
            year: None,
            tmdb_id: episode.tmdb_id.map(i64::from),
            imdb_id: imdb_id(series_imdb.as_ref()),
            thumbnail_url: Some(thumbnail_url),
            media_info: None,
        })
    }

    /// `LogoService::getChannelLogoUrl()`.
    async fn channel_logo_url(&self, channel: &Channel) -> laravel::Result<String> {
        let logo = preferred_channel_logo(channel).await?;
        if logo.is_empty() {
            let kind = if channel.is_vod.unwrap_or(false) {
                "poster"
            } else {
                "logo"
            };
            return Ok(self.environment.placeholder(kind));
        }
        if self.is_local(&logo) {
            return Ok(logo);
        }
        let proxied = match channel.playlist_id {
            Some(id) => logo_proxy_enabled(Kind::Standard, id).await?,
            None => None,
        };
        let proxied = match (proxied, channel.custom_playlist_id) {
            (Some(enabled), _) => enabled,
            (None, Some(id)) => logo_proxy_enabled(Kind::Custom, id).await?.unwrap_or(false),
            (None, None) => false,
        };
        Ok(self.proxied(logo, proxied))
    }

    /// `LogoService::getSeriesLogoUrl()`.
    async fn series_logo_url(&self, series: &Series) -> laravel::Result<String> {
        let logo = series.cover.clone().unwrap_or_default();
        if self.is_local(&logo) {
            return Ok(logo);
        }
        let proxied = match series.playlist_id {
            Some(id) => logo_proxy_enabled(Kind::Standard, id).await?.unwrap_or(false),
            None => false,
        };
        Ok(self.proxied(logo, proxied))
    }

    /// `LogoService::getEpisodeLogoUrl()`.
    async fn episode_logo_url(&self, episode: &Episode) -> laravel::Result<String> {
        let Some(info) = episode.info.as_ref().filter(|info| php::truthy(info)) else {
            return Ok(self.environment.placeholder("episode"));
        };
        let logo = info
            .get("movie_image")
            .filter(|value| !value.is_null())
            .or_else(|| info.get("cover_big").filter(|value| !value.is_null()))
            .map(php::to_string)
            .unwrap_or_default();
        if self.is_local(&logo) {
            return Ok(logo);
        }
        let proxied = logo_proxy_enabled(Kind::Standard, episode.playlist_id)
            .await?
            .unwrap_or(false);
        Ok(self.proxied(logo, proxied))
    }

    /// Not an absolute URL, or one on this server.
    fn is_local(&self, logo: &str) -> bool {
        !php_url::is_valid(logo) || logo.starts_with(&self.environment.root_url)
    }

    fn proxied(&self, logo: String, enabled: bool) -> String {
        if enabled {
            self.environment.internal_logo_proxy_url(&logo)
        } else {
            logo
        }
    }
}

/// A session's content columns (`resolveContent()`).
struct Content {
    user_id: i64,
    content_type: &'static str,
    channel_id: Option<i64>,
    episode_id: Option<i64>,
    series_id: Option<i64>,
    title: Option<String>,
    episode_title: Option<String>,
    season_number: Option<i64>,
    episode_number: Option<i64>,
    year: Option<i64>,
    tmdb_id: Option<i64>,
    imdb_id: Option<String>,
    thumbnail_url: Option<String>,
    media_info: Option<Map<String, Value>>,
}

/// `recordProgramme()`: what was on a live channel when the session started, from the
/// channel's cached guide.
async fn record_programme(session_id: i64, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(session) = StreamWatchSession::query().find(session_id).await? else {
        return Ok(());
    };
    let channel = match session.channel_id {
        Some(id) => {
            Channel::query()
                .filter(Channel::id.eq(id) & Channel::is_aio_failover_clone.eq(false))
                .first()
                .await?
        }
        None => None,
    };
    let epg_channel = match channel.and_then(|channel| channel.epg_channel_id) {
        Some(id) => EpgChannel::query().find(id).await?,
        None => None,
    };
    let Some(epg_channel) = epg_channel else {
        return Ok(());
    };
    // `uuid` is a Postgres uuid, read as text
    let mut sql = Sql::default();
    sql.push("select \"uuid\"::text as \"uuid\" from \"epgs\" where \"id\" = ")
        .int(epg_channel.epg_id);
    let Some(uuid) = sql
        .fetch_all()
        .await?
        .first()
        .map(|row| row.try_get::<Option<String>, _>("uuid"))
        .transpose()?
        .flatten()
    else {
        return Ok(());
    };
    let Some(channel_id) = epg_channel.channel_id.filter(|id| php_truthy_str(id)) else {
        return Ok(());
    };

    let started = app_time::from_wall_clock(session.started_at, timezone);
    let date = session.started_at.to_zoned_datetime(TimeZone::UTC).date();
    let cache = crate::epg::store::ProgrammeCache::open(&storage::local_disk(), &uuid);
    let wanted = [channel_id.clone()];
    let programmes = cache.programmes_range(date, date, &wanted);
    let Some((_, programmes)) = programmes.into_iter().find(|(id, _)| *id == channel_id) else {
        return Ok(());
    };
    for programme in programmes {
        let (Some(start), Some(stop), Some(title)) = (
            programme.get("start").filter(|value| !value.is_null()),
            programme.get("stop").filter(|value| !value.is_null()),
            programme.get("title").filter(|value| !value.is_null()),
        ) else {
            continue;
        };
        let parse = |value: &Value| crate::xtream::epg::carbon_parse(&php::to_string(value), started, timezone);
        let (Some(start), Some(stop)) = (parse(start), parse(stop)) else {
            // `Carbon::parse()` throws, which ends the lookup
            return Ok(());
        };
        if started >= start && started < stop {
            let now = app_time::to_second(app_time::now(timezone));
            StreamWatchSession::query()
                .filter(StreamWatchSession::id.eq(session_id))
                .update_values(values! {
                    programme_title: mb_substr(&php::to_string(title), 512),
                    updated_at: now,
                })
                .await?;
            return Ok(());
        }
    }
    Ok(())
}

/// `resolvePlaylistAuth()`: the client's own Xtream username wins over the stream's
/// `playlist_auth_id` (whoever started a pooled stream).
async fn resolve_playlist_auth(
    user_id: i64,
    username: Option<&str>,
    metadata_auth_id: Option<&Value>,
) -> laravel::Result<Option<PlaylistAuth>> {
    if let Some(username) = username {
        return PlaylistAuth::query()
            .filter(PlaylistAuth::user_id.eq(user_id) & PlaylistAuth::username.eq(username))
            .first()
            .await;
    }
    match metadata_auth_id.filter(|id| php::is_numeric(id)).map(php::int) {
        Some(id) => {
            PlaylistAuth::query()
                .filter(PlaylistAuth::user_id.eq(user_id) & PlaylistAuth::id.eq(id))
                .first()
                .await
        }
        None => Ok(None),
    }
}

/// `resolveViewerId()`: the auth's viewer for this playlist, else its only viewer.
async fn resolve_viewer_id(auth_id: i64, playlist: Option<&Playlist>) -> laravel::Result<Option<i64>> {
    let viewers = PlaylistViewer::query()
        .filter(PlaylistViewer::playlist_auth_id.eq(auth_id))
        .get()
        .await?;
    let matched = playlist.and_then(|playlist| {
        viewers
            .iter()
            .find(|viewer| viewer.viewerable_type == playlist.kind.morph() && viewer.viewerable_id == playlist.id)
    });
    Ok(matched
        .map(|viewer| viewer.id)
        .or_else(|| (viewers.len() == 1).then(|| viewers[0].id)))
}

/// `LogoService::preferredChannelLogo()`: the logo override, then the logo the logo type
/// prefers, then any other.
async fn preferred_channel_logo(channel: &Channel) -> laravel::Result<String> {
    let epg = match channel.epg_channel_id {
        Some(id) => epg_icons(id).await?,
        None => (None, None),
    };
    let (icon_custom, icon) = epg;
    let logo = if channel.logo.as_deref().is_some_and(php_truthy_str) {
        channel.logo.clone()
    } else if channel.logo_type.as_deref() == Some("channel") {
        channel.logo_internal.clone()
    } else {
        icon_custom
            .clone()
            .or_else(|| icon.clone())
            .or_else(|| channel.logo.clone())
            .or_else(|| channel.logo_internal.clone())
    };
    if logo.as_deref().is_some_and(|logo| !logo.is_empty() && logo != "0") {
        return Ok(logo.unwrap_or_default());
    }
    Ok(channel
        .logo
        .clone()
        .or_else(|| channel.logo_internal.clone())
        .or(icon_custom)
        .or(icon)
        .unwrap_or_default())
}

/// The channel's EPG channel's `icon_custom` and `icon`.
async fn epg_icons(epg_channel_id: i64) -> laravel::Result<(Option<String>, Option<String>)> {
    let Some(row) = crate::models::EpgChannelCustom::query().find(epg_channel_id).await? else {
        return Ok((None, None));
    };
    Ok((row.icon_custom, row.icon))
}

/// A playlist's `enable_logo_proxy`, or `None` when it's gone.
async fn logo_proxy_enabled(kind: Kind, id: i64) -> laravel::Result<Option<bool>> {
    Ok(output::find(kind, id).await?.map(|playlist| playlist.enable_logo_proxy))
}

/// `Channel::getTmdbId()`.
fn channel_tmdb_id(channel: &Channel) -> Option<i64> {
    channel
        .tmdb_id
        .clone()
        .map(Value::String)
        .or_else(|| lookup(&channel.info, "tmdb_id"))
        .or_else(|| lookup(&channel.info, "tmdb"))
        .or_else(|| lookup(&channel.movie_data, "tmdb_id"))
        .or_else(|| lookup(&channel.movie_data, "tmdb"))
        .map(|id| php::int(&id))
}

/// `Channel::getImdbId()`.
fn channel_imdb_id(channel: &Channel) -> Option<Value> {
    channel
        .imdb_id
        .clone()
        .map(Value::String)
        .or_else(|| lookup(&channel.info, "imdb_id"))
        .or_else(|| lookup(&channel.info, "imdb"))
        .or_else(|| lookup(&channel.movie_data, "imdb_id"))
        .or_else(|| lookup(&channel.movie_data, "imdb"))
}

/// `Series::getMovieDbIds()['imdb']`.
fn series_imdb_id(series: &Series) -> Option<Value> {
    series
        .imdb_id
        .clone()
        .map(Value::String)
        .or_else(|| lookup(&series.metadata, "imdb_id"))
        .or_else(|| lookup(&series.metadata, "imdb"))
}

fn lookup(bag: &Option<Value>, key: &str) -> Option<Value> {
    bag.as_ref()?.get(key).filter(|value| !value.is_null()).cloned()
}

/// `imdbId()`: an IMDb id (`tt...`, at most 20 bytes).
fn imdb_id(value: Option<&Value>) -> Option<String> {
    let value = value.map(php::to_string).unwrap_or_default();
    (value.starts_with("tt") && value.len() <= 20).then_some(value)
}

/// `$a ?: $b ?: $c` on string columns.
fn first_truthy(values: [&Option<String>; 3]) -> String {
    values
        .into_iter()
        .flatten()
        .find(|value| php_truthy_str(value))
        .cloned()
        .unwrap_or_default()
}

fn php_truthy_str(value: &str) -> bool {
    !value.is_empty() && value != "0"
}

/// `mb_substr($text, 0, $length)`.
fn mb_substr(text: &str, length: usize) -> String {
    text.chars().take(length).collect()
}

/// `filter_var($value, FILTER_VALIDATE_BOOLEAN)`.
fn filter_bool(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(number)) => number.as_i64() == Some(1),
        Some(Value::String(text)) => matches!(text.trim().to_lowercase().as_str(), "1" | "true" | "on" | "yes"),
        _ => false,
    }
}

/// `(array) ($value ?? [])`: a map or list as it is, a scalar as a one-item list.
fn php_array(value: Option<&Value>) -> Value {
    match value {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(value @ (Value::Object(_) | Value::Array(_))) => value.clone(),
        Some(scalar) => Value::Array(vec![scalar.clone()]),
    }
}

/// A `json` column's value: PHP's `json_encode()` text, cast.
fn json_text(value: Option<&Value>) -> db::Raw {
    match value {
        Some(value) => {
            let encoded = php::json_encode_ascii(value);
            db::raw!("{encoded}::json")
        }
        None => db::raw!("null"),
    }
}
