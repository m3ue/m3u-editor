//! What a stream is opened for: the channel or episode, and its upstream URL for a playlist
//! or provider profile (`PlaylistUrlService::getChannelUrl()` / `getEpisodeUrl()`, and
//! `PlaylistProfile::transformChannelUrl()` / `transformEpisodeUrl()`).

use std::sync::LazyLock;

use laravel::db::sqlx::Row as _;
use regex::Regex;
use serde_json::Value;

use super::playlist::{Pool, Streaming};
use super::profiles::PlaylistProfile;
use crate::models::Episode;
use crate::playlist::output::channels::{OutputChannel, Sql};
use crate::playlist::output::m3u::{self, Sources};
use crate::playlist::output::series::OutputEpisode;
use crate::playlist::output::{Kind, Playlist};
use crate::support::json as php;

/// A channel row, with the columns the proxy path reads beyond the outputs'.
#[derive(Debug, Clone)]
pub struct StreamChannel {
    pub row: OutputChannel,
    /// The nullable `is_vod` column as stored.
    pub is_vod: Option<bool>,
    pub enabled: bool,
    pub proxy_options: Option<Value>,
    pub catchup_channel_id: Option<i64>,
    pub aio_integration_id: Option<i64>,
    pub is_aio_failover_clone: bool,
    pub stream_profile_id: Option<i64>,
}

impl StreamChannel {
    pub fn id(&self) -> i64 {
        self.row.id
    }

    pub fn is_vod(&self) -> bool {
        self.is_vod.unwrap_or(false)
    }

    fn from_row(row: &laravel::db::sqlx::postgres::PgRow) -> laravel::Result<Self> {
        Ok(Self {
            row: OutputChannel::from_plain_row(row)?,
            is_vod: row.try_get("is_vod")?,
            enabled: row.try_get::<Option<bool>, _>("enabled")?.unwrap_or(false),
            proxy_options: row.try_get("proxy_options")?,
            catchup_channel_id: row.try_get("catchup_channel_id")?,
            aio_integration_id: row.try_get("aio_integration_id")?,
            is_aio_failover_clone: row
                .try_get::<Option<bool>, _>("is_aio_failover_clone")?
                .unwrap_or(false),
            stream_profile_id: row.try_get("stream_profile_id")?,
        })
    }

    /// `Channel::find($id)` (failover clones excluded), or with them (`withoutGlobalScope`).
    pub async fn find(id: i64, with_clones: bool) -> laravel::Result<Option<Self>> {
        let mut sql = Sql::default();
        sql.push("select * from channels where id = ").int(id);
        if !with_clones {
            sql.push(" and is_aio_failover_clone = ").bool(false);
        }
        sql.push(" limit 1");
        let rows = sql.fetch_all().await?;
        rows.first().map(Self::from_row).transpose()
    }

    /// `$channel->failoverChannels()` (clones included), by their sort.
    pub async fn failovers(channel_id: i64) -> laravel::Result<Vec<Self>> {
        let mut sql = Sql::default();
        sql.push(
            "select channels.* from channels inner join channel_failovers on channel_failovers.channel_failover_id = channels.id \
             where channel_failovers.channel_id = ",
        )
        .int(channel_id)
        .push(" order by channel_failovers.sort asc");
        sql.fetch_all().await?.iter().map(Self::from_row).collect()
    }

    /// A failover as the proxy path selects it (`id`, `url`, `url_custom`, `playlist_id`,
    /// `custom_playlist_id`, `is_vod`): no custom-channel or internal-profile lookups apply.
    pub fn as_selected_failover(&self) -> Self {
        let mut failover = self.clone();
        failover.row.is_custom = false;
        failover.row.source_id = None;
        failover.row.name = None;
        failover.row.group = None;
        failover
    }

    /// `getEffectivePlaylist()`: the source playlist, else the custom playlist.
    pub async fn effective_playlist(&self) -> laravel::Result<Option<Streaming>> {
        if let Some(id) = self.row.playlist_id
            && let Some(playlist) = Streaming::find(Kind::Standard, id).await?
        {
            return Ok(Some(playlist));
        }
        match self.row.custom_playlist_id {
            Some(id) => Streaming::find(Kind::Custom, id).await,
            None => Ok(None),
        }
    }
}

/// An episode row.
#[derive(Debug, Clone)]
pub struct StreamEpisode {
    pub row: Episode,
}

impl StreamEpisode {
    pub fn id(&self) -> i64 {
        self.row.id
    }

    /// `Episode::find($id)` (failover clones excluded).
    pub async fn find(id: i64) -> laravel::Result<Option<Self>> {
        Ok(Episode::query()
            .filter(Episode::id.eq(id) & Episode::is_aio_failover_clone.eq(false))
            .first()
            .await?
            .map(|row| Self { row }))
    }

    /// `$episode->failoverEpisodes()`, in their order.
    pub async fn failovers(episode_id: i64) -> laravel::Result<Vec<Self>> {
        let mut sql = Sql::default();
        sql.push(
            "select episodes.id from episodes inner join episode_failovers on episode_failovers.episode_failover_id = episodes.id \
             where episode_failovers.episode_id = ",
        )
        .int(episode_id)
        .push(" order by episode_failovers.sort asc");
        let mut episodes = Vec::new();
        for row in sql.fetch_all().await? {
            if let Some(episode) = Episode::query().find(row.try_get::<i64, _>("id")?).await? {
                episodes.push(Self { row: episode });
            }
        }
        Ok(episodes)
    }

    fn output(&self) -> OutputEpisode {
        OutputEpisode {
            id: self.row.id,
            series_id: self.row.series_id.unwrap_or(0),
            playlist_id: self.row.playlist_id,
            title: self.row.title.clone(),
            url: self.row.url.clone(),
            container_extension: self.row.container_extension.clone(),
            info: self.row.info.clone(),
            season: self.row.season,
            episode_num: self.row.episode_num,
            tmdb_id: self.row.tmdb_id,
        }
    }

    /// `$episode->playlist` (its source playlist) as a streaming playlist.
    pub async fn playlist(&self) -> laravel::Result<Option<Streaming>> {
        Streaming::find(Kind::Standard, self.row.playlist_id).await
    }
}

/// `PlaylistUrlService::getChannelUrl($channel, $playlist)`.
pub async fn channel_url(channel: &StreamChannel, playlist: &Playlist) -> laravel::Result<String> {
    m3u::channel_url(&channel.row, playlist, &mut Sources::default()).await
}

/// `PlaylistUrlService::getEpisodeUrl($episode, $playlist)`.
pub async fn episode_url(episode: &StreamEpisode, playlist: &Playlist) -> laravel::Result<String> {
    m3u::episode_url(&episode.output(), playlist, &mut Sources::default()).await
}

/// `PlaylistUrlService::getChannelUrl($channel, $profile)`: a custom channel without a URL
/// plays its first failover, then the profile rewrites it.
pub async fn profile_channel_url(
    channel: &StreamChannel,
    profile: &PlaylistProfile,
    pool: &Pool,
    root_url: &str,
) -> laravel::Result<String> {
    let mut source = channel.clone();
    if channel.row.is_custom
        && channel.row.url.as_deref().is_none_or(|url| !m3u::php_truthy(url))
        && let Some(first) = StreamChannel::failovers(channel.id()).await?.into_iter().next()
    {
        source = first;
    }
    if let Some(resolved) = internal_url(profile, Target::Channel(&source), root_url).await? {
        return Ok(resolved);
    }
    let original = source
        .row
        .url_custom
        .clone()
        .or(source.row.url.clone())
        .unwrap_or_default();
    transform_url(profile, pool, &original).await
}

/// `PlaylistUrlService::getEpisodeUrl($episode, $profile)`.
pub async fn profile_episode_url(
    episode: &StreamEpisode,
    profile: &PlaylistProfile,
    pool: &Pool,
    root_url: &str,
) -> laravel::Result<String> {
    if let Some(resolved) = internal_url(profile, Target::Episode(episode), root_url).await? {
        return Ok(resolved);
    }
    transform_url(profile, pool, episode.row.url.as_deref().unwrap_or("")).await
}

enum Target<'a> {
    Channel(&'a StreamChannel),
    Episode(&'a StreamEpisode),
}

/// `resolveInternalUrl()`: a profile pointing at another playlist this editor hosts plays
/// that playlist's matching channel or episode directly.
async fn internal_url(
    profile: &PlaylistProfile,
    target: Target<'_>,
    root_url: &str,
) -> laravel::Result<Option<String>> {
    let Some(url) = profile.url.as_deref().filter(|url| !url.is_empty()) else {
        return Ok(None);
    };
    if !url.trim_end_matches('/').starts_with(root_url.trim_end_matches('/')) {
        return Ok(None);
    }
    let source_id = match &target {
        Target::Episode(episode) => episode.row.source_episode_id.map(|id| id.to_string()),
        Target::Channel(channel) => channel.row.source_id.clone(),
    };
    let Some(source_id) = source_id.filter(|id| m3u::php_truthy(id)) else {
        return Ok(None);
    };
    let username = profile.username.clone().unwrap_or_default();
    let password = profile.password.clone().unwrap_or_default();
    let by_uuid = crate::models::OutputPlaylist::query()
        .filter(
            crate::models::OutputPlaylist::uuid.eq(password.as_str())
                & crate::models::OutputPlaylist::default_auth_mode.eq("uuid"),
        )
        .first()
        .await?;
    let target_playlist = match by_uuid {
        Some(row) => crate::playlist::output::find(Kind::Standard, row.id).await?,
        None => crate::xtream::login::default_login_among(&username, &password, &[Kind::Standard]).await?,
    };
    let Some(target_playlist) = target_playlist.filter(|playlist| playlist.id != profile.playlist_id) else {
        return Ok(None);
    };
    match target {
        Target::Episode(_) => {
            let found = Episode::query()
                .filter(
                    Episode::playlist_id.eq(target_playlist.id)
                        & Episode::source_episode_id.eq(crate::support::numbers::int(&source_id))
                        & Episode::enabled.eq(true),
                )
                .first()
                .await?;
            match found {
                Some(row) => Ok(Some(episode_url(&StreamEpisode { row }, &target_playlist).await?)),
                None => Ok(None),
            }
        }
        Target::Channel(channel) => {
            let vod = channel.is_vod();
            let mut sql = Sql::default();
            sql.push("select * from channels where playlist_id = ")
                .int(target_playlist.id)
                .push(" and source_id = ")
                .text(source_id.clone())
                .push(" and is_vod = ")
                .bool(vod)
                .push(" and enabled = ")
                .bool(true)
                .push(" and is_aio_failover_clone = ")
                .bool(false)
                .push(" limit 1");
            let mut found = sql
                .fetch_all()
                .await?
                .first()
                .map(StreamChannel::from_row)
                .transpose()?;
            if found.is_none()
                && let Some(name) = channel.row.name.clone()
                && m3u::php_truthy(&name)
            {
                let mut sql = Sql::default();
                sql.push("select * from channels where playlist_id = ")
                    .int(target_playlist.id)
                    .push(" and enabled = ")
                    .bool(true)
                    .push(" and is_vod = ")
                    .bool(vod)
                    .push(" and name = ")
                    .text(name)
                    .push(" and is_aio_failover_clone = ")
                    .bool(false);
                let candidates: Vec<StreamChannel> = sql
                    .fetch_all()
                    .await?
                    .iter()
                    .map(StreamChannel::from_row)
                    .collect::<laravel::Result<_>>()?;
                if candidates.len() == 1 {
                    found = candidates.into_iter().next();
                } else if candidates.len() > 1
                    && let Some(group) = channel.row.group.as_deref().filter(|group| m3u::php_truthy(group))
                {
                    found = candidates
                        .into_iter()
                        .find(|candidate| candidate.row.group.as_deref() == Some(group));
                }
            }
            match found {
                Some(found) => Ok(Some(channel_url(&found, &target_playlist).await?)),
                None => {
                    tracing::warn!(
                        profile_id = profile.id,
                        "Could not resolve internal profile URL to target playlist"
                    );
                    Ok(None)
                }
            }
        }
    }
}

/// `transformUrl()`: the pool's credentials swapped for the profile's.
async fn transform_url(profile: &PlaylistProfile, pool: &Pool, original: &str) -> laravel::Result<String> {
    if !pool.xtream {
        return transform_m3u_url(profile, original).await;
    }
    let Some(config) = pool.xtream_config.as_ref().filter(|config| php::truthy(config)) else {
        return Ok(original.to_owned());
    };
    let field = |name: &str| config.get(name).filter(|value| !value.is_null()).map(php::to_string);
    let source_base = field("server").or_else(|| field("url")).unwrap_or_default();
    let source_base = source_base.trim_end_matches('/');
    let source_username = field("username").unwrap_or_default();
    let source_password = field("password").unwrap_or_default();
    let profile_url = profile
        .url
        .as_deref()
        .filter(|url| m3u::php_truthy(url))
        .map(|url| url.trim_end_matches('/').to_owned())
        .unwrap_or_else(|| source_base.to_owned());
    let username = profile.username.clone().unwrap_or_default();
    let password = profile.password.clone().unwrap_or_default();
    if [
        source_base,
        &source_username,
        &source_password,
        &username,
        &password,
        &profile_url,
    ]
    .iter()
    .any(|value| value.is_empty())
    {
        return Ok(original.to_owned());
    }
    let pattern = format!(
        "^{}/(live|series|movie)/{}/{}/(.+)$",
        regex::escape(source_base),
        regex::escape(&source_username),
        regex::escape(&source_password)
    );
    let Ok(pattern) = Regex::new(&pattern) else {
        return Ok(original.to_owned());
    };
    match pattern.captures(original) {
        Some(m) => Ok(format!("{profile_url}/{}/{username}/{password}/{}", &m[1], &m[2])),
        None => {
            tracing::warn!(profile_id = profile.id, "Profile URL transformation did NOT match");
            Ok(original.to_owned())
        }
    }
}

/// `transformM3uUrl()`.
async fn transform_m3u_url(profile: &PlaylistProfile, original: &str) -> laravel::Result<String> {
    let username = profile.username.clone().unwrap_or_default();
    let password = profile.password.clone().unwrap_or_default();
    if profile.is_primary || original.is_empty() || username.trim().is_empty() || password.trim().is_empty() {
        return Ok(original.to_owned());
    }
    let primary = PlaylistProfile::primary_for(profile.playlist_id).await?;
    let known = primary.as_ref().and_then(|primary| {
        let user = primary.username.clone().filter(|user| !user.trim().is_empty())?;
        let pass = primary.password.clone().filter(|pass| !pass.trim().is_empty())?;
        Some((user, pass))
    });
    let source = match known {
        Some(known) => Some(known),
        None => parse_stream_credentials(original).map(|(_, user, pass)| (user, pass)),
    };
    let primary_base = base_url_of(
        primary
            .as_ref()
            .and_then(|primary| primary.url.as_deref())
            .unwrap_or(""),
    );
    let target_base = match primary_base {
        None => profile.url.clone(),
        Some(primary_base)
            if base_url_of(original)
                .unwrap_or_default()
                .eq_ignore_ascii_case(&primary_base) =>
        {
            profile.url.clone()
        }
        Some(_) => None,
    };
    let swapped = source.and_then(|(user, pass)| {
        swap_stream_credentials(original, &user, &pass, &username, &password, target_base.as_deref())
    });
    Ok(swapped.unwrap_or_else(|| {
        tracing::warn!(profile_id = profile.id, "M3U profile URL transformation did NOT match");
        original.to_owned()
    }))
}

/// `baseUrlOf()`.
fn base_url_of(url: &str) -> Option<String> {
    static BASE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^https?://[^/?#]+").unwrap());
    BASE.find(url.trim()).map(|found| found.as_str().to_owned())
}

/// `parseStreamCredentials()`: the base URL, username and password a stream URL carries.
pub fn parse_stream_credentials(url: &str) -> Option<(String, String, String)> {
    static PREFIXED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(https?://[^/?#]+)/(?:live|series|movie)/([^/?#]+)/([^/?#]+)/[^?#]+").unwrap());
    static BARE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(https?://[^/?#]+)/([^/?#]+)/([^/?#]+)/\d+(?:\.\w+)?(?:[?#].*)?$").unwrap());
    static QUERY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(https?://[^/?#]+)[^?#]*\?([^#]*)").unwrap());
    if let Some(m) = PREFIXED.captures(url) {
        return Some((m[1].to_owned(), m[2].to_owned(), m[3].to_owned()));
    }
    // `(?!(?:live|series|movie)/)`: the username is never a stream type
    if let Some(m) = BARE.captures(url)
        && !matches!(&m[2], "live" | "series" | "movie")
    {
        return Some((m[1].to_owned(), m[2].to_owned(), m[3].to_owned()));
    }
    if let Some(m) = QUERY.captures(url) {
        let query = crate::http::input::parse_str(&m[2]);
        let user = query
            .get("username")
            .map(php::to_string)
            .filter(|user| !user.trim().is_empty())?;
        let pass = query
            .get("password")
            .map(php::to_string)
            .filter(|pass| !pass.trim().is_empty())?;
        return Some((m[1].to_owned(), user, pass));
    }
    None
}

/// `swapStreamCredentials()`.
pub fn swap_stream_credentials(
    url: &str,
    source_username: &str,
    source_password: &str,
    target_username: &str,
    target_password: &str,
    target_base: Option<&str>,
) -> Option<String> {
    if [source_username, source_password, target_username, target_password].contains(&"") {
        return None;
    }
    let target_base = target_base
        .filter(|base| !base.trim().is_empty())
        .map(|base| base.trim_end_matches('/').to_owned());
    let (user, pass) = (regex::escape(source_username), regex::escape(source_password));

    let prefixed = Regex::new(&format!(r"^(https?://[^/?#]+)/(live|series|movie)/{user}/{pass}/(.+)$")).ok()?;
    if let Some(m) = prefixed.captures(url) {
        let base = target_base.unwrap_or_else(|| m[1].to_owned());
        return Some(format!(
            "{base}/{}/{target_username}/{target_password}/{}",
            &m[2], &m[3]
        ));
    }
    let bare = Regex::new(&format!(r"^(https?://[^/?#]+)/{user}/{pass}/(.+)$")).ok()?;
    if let Some(m) = bare.captures(url) {
        let base = target_base.unwrap_or_else(|| m[1].to_owned());
        return Some(format!("{base}/{target_username}/{target_password}/{}", &m[2]));
    }
    static QUERY_FORM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(https?://[^/?#]+)([^?#]*)\?([^#]*)(#.*)?$").unwrap());
    let m = QUERY_FORM.captures(url)?;
    let encode = crate::support::url::rawurlencode;
    let user_pattern = Regex::new(&format!(
        r"(^|&)username=(?:{user}|{})(&|$)",
        regex::escape(&encode(source_username))
    ))
    .ok()?;
    let pass_pattern = Regex::new(&format!(
        r"(^|&)password=(?:{pass}|{})(&|$)",
        regex::escape(&encode(source_password))
    ))
    .ok()?;
    let query = &m[3];
    if !user_pattern.is_match(query) || !pass_pattern.is_match(query) {
        return None;
    }
    let query = user_pattern.replacen(query, 1, |c: &regex::Captures| {
        format!("{}username={}{}", &c[1], encode(target_username), &c[2])
    });
    let query = pass_pattern.replacen(&query, 1, |c: &regex::Captures| {
        format!("{}password={}{}", &c[1], encode(target_password), &c[2])
    });
    let base = target_base.unwrap_or_else(|| m[1].to_owned());
    Some(format!(
        "{base}{}?{query}{}",
        &m[2],
        m.get(4).map_or("", |hash| hash.as_str())
    ))
}
