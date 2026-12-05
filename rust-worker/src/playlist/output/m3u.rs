//! The M3U playlist (`PlaylistGenerateController::__invoke()`), and the URL rules the outputs
//! share: a channel's stream URL, its proxy context, logo proxy URLs and MediaFlow.

use std::collections::HashMap;

use futures_util::StreamExt;
use serde_json::Value;

use super::channels::{self, OutputChannel, Vod};
use super::numbering::{self, Number, Sequence};
use super::series::{OutputEpisode, Pages};
use super::{IdChannelBy, Playlist};
use crate::models::OutputPlaylist;
use crate::support::json;
use crate::support::pcre::Pattern;
use crate::support::php_url;
use crate::support::settings::GeneralSettings;
use crate::support::url::urlencode;

/// What the outputs read outside the playlist: the request's URLs, settings and config.
#[derive(Debug, Clone)]
pub struct Environment {
    /// `url('')`.
    pub root_url: String,
    /// `ProxyFacade::getBaseUrl()`: the URL override, else `url('')`.
    pub base_url: String,
    pub settings: GeneralSettings,
}

impl Environment {
    pub fn new(root_url: String, settings: GeneralSettings) -> Self {
        let base_url = proxy_base_url(&root_url, &settings);
        Self {
            root_url,
            base_url,
            settings,
        }
    }

    /// The URL override: `PROXY_URL_OVERRIDE`, else the `url_override` setting.
    fn url_override(&self) -> Option<String> {
        url_override(&self.settings)
    }

    /// `PlaylistFacade::mediaFlowProxyEnabled()` and the rewrite setting.
    pub fn media_flow_rewrite(&self) -> bool {
        self.settings.value("mediaflow_proxy_url").is_some()
            && self.settings.bool("mediaflow_proxy_rewrite_stream_urls", false)
    }

    /// `buildMediaFlowStreamUrl()`.
    pub fn media_flow_url(&self, stream_url: &str) -> String {
        let mut proxy = self
            .settings
            .string("mediaflow_proxy_url")
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_owned();
        if let Some(port) = self
            .settings
            .string("mediaflow_proxy_port")
            .filter(|port| php_truthy(port))
        {
            proxy.push(':');
            proxy.push_str(&port);
        }
        let endpoint = if php_url::path(stream_url).unwrap_or("").ends_with(".m3u8") {
            "/proxy/hls/manifest.m3u8"
        } else {
            "/proxy/stream"
        };
        format!(
            "{proxy}{endpoint}?d={}&api_password={}",
            urlencode(stream_url),
            self.settings.string("mediaflow_proxy_password").unwrap_or_default()
        )
    }

    /// `LogoProxyController::generateProxyUrl($url)`.
    pub fn logo_proxy_url(&self, original: &str) -> String {
        self.logo_proxy_url_for(original, None)
    }

    /// `generateProxyUrl($url, profile: $profile)`: the proxy URL with the image profile
    /// (`?p=poster`) it's resized to.
    pub fn logo_proxy_url_for(&self, original: &str, profile: Option<&str>) -> String {
        if original.is_empty() || !php_url::is_valid(original) {
            return self.placeholder_url();
        }
        let url = self.logo_proxy_target(original);
        match profile {
            Some(profile) => format!("{url}?p={profile}"),
            None => url,
        }
    }

    /// `XtreamApiController::proxyImageUrl()`: an absolute URL off this server proxied with
    /// the profile, anything else as it is.
    pub fn proxy_image_url(&self, url: Option<&str>, profile: &str) -> Option<String> {
        let url = url?;
        if url.is_empty() || !php_url::is_valid(url) || url.starts_with(&self.root_url) {
            return Some(url.to_owned());
        }
        Some(self.logo_proxy_url_for(url, Some(profile)))
    }

    /// `LogoCacheService::getPlaceholderUrl($type)` (`logo`, `poster` or `episode`).
    pub fn placeholder(&self, kind: &str) -> String {
        let (default_path, setting) = match kind {
            "episode" => ("/episode-placeholder.png", "episode_placeholder_url"),
            "poster" => (
                "/vod-series-poster-placeholder.png",
                "vod_series_poster_placeholder_url",
            ),
            _ => ("/placeholder.png", "logo_placeholder_url"),
        };
        match self.settings.string(setting).filter(|url| php_truthy(url)) {
            None => format!("{}{default_path}", self.root_url),
            Some(url) if php_url::is_valid(&url) => url,
            Some(url) if url.starts_with('/') => format!("{}{url}", self.root_url),
            Some(url) => format!("{}/storage/{}", self.root_url, url.trim_start_matches('/')),
        }
    }

    /// `generateProxyUrl($url, internal: true)`: on this server's URL, never the override.
    pub fn internal_logo_proxy_url(&self, original: &str) -> String {
        if original.is_empty() || !php_url::is_valid(original) {
            return self.placeholder_url();
        }
        format!("{}/logo-proxy/{}", self.root_url, logo_proxy_path(original))
    }

    fn logo_proxy_target(&self, original: &str) -> String {
        let path = logo_proxy_path(original);
        let include_logos = match env_value(crate::config::editor().proxy_url_override_include_logos) {
            Some(value) => value,
            None => self.settings.bool("url_override_include_logos", true),
        };
        match self.url_override().filter(|_| include_logos) {
            Some(base) => format!("{}/logo-proxy/{path}", base.trim_end_matches('/')),
            None => format!("{}/logo-proxy/{path}", self.root_url),
        }
    }

    /// `LogoCacheService::getPlaceholderUrl('logo')`.
    fn placeholder_url(&self) -> String {
        match self
            .settings
            .string("logo_placeholder_url")
            .filter(|url| php_truthy(url))
        {
            None => format!("{}/placeholder.png", self.root_url),
            Some(url) if php_url::is_valid(&url) => url,
            Some(url) if url.starts_with('/') => format!("{}{url}", self.root_url),
            Some(url) => format!("{}/storage/{}", self.root_url, url.trim_start_matches('/')),
        }
    }
}

/// `PROXY_URL_OVERRIDE`, else the `url_override` setting (when either is filled).
pub(crate) fn url_override(settings: &GeneralSettings) -> Option<String> {
    crate::config::editor()
        .proxy_url_override
        .filter(|value| php_truthy(value))
        .or_else(|| settings.string("url_override"))
        .filter(|value| php_truthy(value))
}

/// `ProxyService`'s base URL: a valid override without its trailing slash, else `url('')`.
fn proxy_base_url(root_url: &str, settings: &GeneralSettings) -> String {
    match url_override(settings) {
        Some(url) if php_url::is_valid(&url) => url.trim_end_matches('/').to_owned(),
        _ => root_url.to_owned(),
    }
}

/// An `env()` boolean (`true`/`false` literals), or `None` when unset.
fn env_value(value: Option<String>) -> Option<bool> {
    let value = value?;
    Some(match value.trim().to_lowercase().as_str() {
        "true" | "(true)" => true,
        "false" | "(false)" | "" | "(empty)" | "0" => false,
        "null" | "(null)" => return None,
        _ => true,
    })
}

/// `config('app.disable_m3u_xtream_format')` (`DISABLE_M3U_XTREAM_FORMAT`).
pub fn xtream_format_disabled_globally() -> bool {
    env_value(crate::config::editor().disable_m3u_xtream_format).unwrap_or(false)
}

/// The logo proxy's `{encoded}/{filename}` for a URL.
fn logo_proxy_path(original: &str) -> String {
    let encoded = crate::support::hash::base64_encode(original.as_bytes())
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_owned();
    format!("{encoded}/{}", proxy_filename(original))
}

/// `LogoCacheService::buildProxyFilename($url)`.
fn proxy_filename(url: &str) -> String {
    let path = php_url::path(url).unwrap_or("logo");
    let base = php_url::basename(path);
    let name = php_url::filename(base);
    let name = if php_truthy(name) { name } else { "logo" };
    let name: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
                character
            } else {
                '-'
            }
        })
        .collect();
    let name = if php_truthy(&name) { name } else { "logo".into() };
    let mut extension = php_url::extension(base).to_owned();
    if !php_truthy(&extension) {
        extension = extension_from_url(url);
    }
    format!("{name}.{}", extension.to_lowercase())
}

/// `normalizeExtensionFromContentType(null, $url)`.
fn extension_from_url(url: &str) -> String {
    let extension = php_url::extension(php_url::path(url).unwrap_or("")).to_lowercase();
    match extension.as_str() {
        "jpeg" => "jpg".into(),
        "jpg" | "png" | "gif" | "webp" | "svg" | "bmp" | "avif" => extension,
        _ => "png".into(),
    }
}

/// PHP truthiness of a string.
pub fn php_truthy(value: &str) -> bool {
    !value.is_empty() && value != "0"
}

/// A channel's source playlist, as `resolveChannelProxyContext()` reads it.
#[derive(Debug, Clone)]
pub struct SourcePlaylist {
    pub xtream: bool,
    pub xtream_config: Option<Value>,
    pub profiles_enabled: bool,
    pub profiles_redirect: bool,
}

impl SourcePlaylist {
    pub fn uses_profile_redirect(&self) -> bool {
        self.profiles_enabled && self.profiles_redirect
    }

    fn pools_profiles_through_proxy(&self) -> bool {
        self.profiles_enabled && !self.profiles_redirect
    }

    fn output(&self) -> Option<&Value> {
        self.xtream_config
            .as_ref()
            .and_then(|config| config.get("output"))
            .filter(|output| !output.is_null())
    }
}

/// Source playlists by id, looked up once each.
#[derive(Default)]
pub struct Sources(HashMap<i64, Option<SourcePlaylist>>);

impl Sources {
    pub async fn get(&mut self, id: Option<i64>) -> laravel::Result<Option<SourcePlaylist>> {
        let Some(id) = id else { return Ok(None) };
        if let Some(found) = self.0.get(&id) {
            return Ok(found.clone());
        }
        let found = OutputPlaylist::query().find(id).await?.map(|row| SourcePlaylist {
            xtream: row.xtream,
            xtream_config: row.xtream_config.filter(|config| !config.is_null()),
            profiles_enabled: row.profiles_enabled,
            profiles_redirect: row.profiles_redirect,
        });
        self.0.insert(id, found.clone());
        Ok(found)
    }
}

/// `resolveChannelProxyContext()`: whether the proxy applies to a channel (its own override,
/// the playlist's, or its source pooling profiles), and whether MediaFlow's rewrite does.
pub fn channel_proxy(
    channel: &OutputChannel,
    source: Option<&SourcePlaylist>,
    proxy_enabled: bool,
    can_use_proxy: bool,
    media_flow_rewrite: bool,
) -> (bool, bool) {
    let proxied = can_use_proxy
        && (channel.enable_proxy || proxy_enabled || source.is_some_and(SourcePlaylist::pools_profiles_through_proxy));
    (proxied, !proxied && media_flow_rewrite)
}

/// `resolveProxyOutputFormat()`: the source's configured proxy output, else the playlist's
/// (an alias's target's), else `ts`; HLS as `m3u8`.
pub fn proxy_output_format(source: Option<&SourcePlaylist>, playlist: &Playlist) -> String {
    let output = source.and_then(SourcePlaylist::output).cloned().or_else(|| {
        let context = match &playlist.alias {
            Some(alias) => alias.target_xtream_config.as_ref(),
            None => playlist.xtream_config.as_ref(),
        };
        context
            .and_then(|config| config.get("output"))
            .filter(|output| !output.is_null())
            .cloned()
    });
    let output = output
        .map(|output| json::to_string(&output))
        .unwrap_or_else(|| "ts".into());
    if output == "hls" { "m3u8".into() } else { output }
}

/// `PlaylistUrlService::getChannelUrl($channel, $playlist)`: a custom channel without a URL
/// plays its first failover; an alias rewrites the URL for its provider entry.
pub async fn channel_url(
    channel: &OutputChannel,
    playlist: &Playlist,
    sources: &mut Sources,
) -> laravel::Result<String> {
    let mut source = channel.clone();
    if channel.is_custom
        && channel.url.as_deref().is_none_or(|url| !php_truthy(url))
        && let Some(failover) = first_failover(channel.id).await?
    {
        source = failover;
    }
    if let Some(alias) = &playlist.alias {
        let original = source
            .url_custom
            .clone()
            .filter(|url| php_truthy(url))
            .or_else(|| source.url.clone())
            .unwrap_or_default();
        let config = sources
            .get(source.playlist_id)
            .await?
            .and_then(|source| source.xtream_config);
        return Ok(alias.transform_stream_url(&original, config.as_ref()));
    }
    Ok(source.url_custom.or(source.url).unwrap_or_default())
}

/// `$channel->failoverChannels()->first()`.
async fn first_failover(channel_id: i64) -> laravel::Result<Option<OutputChannel>> {
    let mut sql = channels::Sql::default();
    sql.push("select \"channels\".*, \"channel_failovers\".\"channel_id\" as \"laravel_through_key\" from \"channels\" inner join \"channel_failovers\" on \"channel_failovers\".\"channel_failover_id\" = \"channels\".\"id\" where \"channel_failovers\".\"channel_id\" = ")
        .int(channel_id)
        .push(" order by \"channel_failovers\".\"sort\" asc limit 1");
    let mut found = channels::rows(sql, |row| {
        use laravel::db::sqlx::Row;
        Ok(OutputChannel {
            id: row.try_get("id")?,
            user_id: row.try_get("user_id")?,
            playlist_id: row.try_get("playlist_id")?,
            custom_playlist_id: row.try_get("custom_playlist_id")?,
            url: row.try_get("url")?,
            url_custom: row.try_get("url_custom")?,
            is_custom: row.try_get::<Option<bool>, _>("is_custom")?.unwrap_or(false),
            ..OutputChannel::blank()
        })
    })
    .await?;
    found.next().await.transpose()
}

/// `$episode`'s URL for the playlist (`PlaylistUrlService::getEpisodeUrl()`).
pub async fn episode_url(
    episode: &OutputEpisode,
    playlist: &Playlist,
    sources: &mut Sources,
) -> laravel::Result<String> {
    let url = episode.url.clone().unwrap_or_default();
    match &playlist.alias {
        Some(alias) => {
            let config = sources
                .get(Some(episode.playlist_id))
                .await?
                .and_then(|source| source.xtream_config);
            Ok(alias.transform_stream_url(&url, config.as_ref()))
        }
        None => Ok(url),
    }
}

/// The extension a stream URL's path ends in, else (Xtream sources) the configured output.
pub fn url_extension(url: &str, source: Option<&SourcePlaylist>) -> String {
    let extension = php_url::extension(php_url::path(url).unwrap_or(""));
    if php_truthy(extension) {
        return extension.to_owned();
    }
    match source.filter(|source| source.xtream) {
        Some(source) => source.output().map(json::to_string).unwrap_or_else(|| "ts".into()),
        None => extension.to_owned(),
    }
}

/// `Channel::resolveTvgId()` and its fallbacks: the source id, else the channel id.
pub fn tvg_id(channel: &OutputChannel, by: IdChannelBy, number: Option<&Number>) -> String {
    let id = match by {
        IdChannelBy::ChannelId => Some(channel.id.to_string()),
        IdChannelBy::Number => number.map(ToString::to_string),
        IdChannelBy::Name => channel.name_custom.clone().or_else(|| channel.name.clone()),
        IdChannelBy::Title => channel.title_custom.clone().or_else(|| channel.title.clone()),
        IdChannelBy::TvgId => channel
            .stream_id_custom
            .clone()
            .or_else(|| channel.stream_id.clone())
            .or_else(|| channel.source_id.clone()),
    };
    match id.filter(|id| php_truthy(id)) {
        Some(id) => id,
        None => channel.source_id.clone().unwrap_or_else(|| channel.id.to_string()),
    }
}

/// The channel's output number from its own (or its pivot's) number.
pub fn own_number(channel: &OutputChannel, custom: bool) -> Option<Number> {
    numbering::resolve(
        channel.channel.map(i64::from),
        channel.channel_minor.map(i64::from),
        custom.then_some(channel.pivot_channel_number).flatten().map(i64::from),
        custom.then_some(channel.pivot_channel_minor).flatten().map(i64::from),
    )
}

/// `config('dev.tvgid.regex')` (`TVGID_REGEX`).
pub fn tvg_id_pattern() -> Option<Pattern> {
    let pattern = crate::config::editor()
        .tvgid_regex
        .unwrap_or_else(|| "/[^a-zA-Z0-9_\\-\\.]/".into());
    Pattern::compile(&pattern).ok()
}

/// What an M3U request asked for.
pub struct Request {
    pub playlist: Playlist,
    pub environment: Environment,
    /// The `?proxy` flag, or the playlist's own setting, and only while the owner may use it.
    pub proxy_enabled: bool,
    /// The credentials in stream URLs, URL-encoded.
    pub username: String,
    pub password: String,
}

/// Sends the M3U body in chunks: the header, a chunk per channel, then the series.
pub async fn write<F, Fut>(request: Request, mut send: F) -> laravel::Result<()>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = laravel::Result<()>>,
{
    let Request {
        playlist,
        environment,
        proxy_enabled,
        username,
        password,
    } = request;
    let can_use_proxy = playlist.owner.as_ref().is_some_and(|owner| owner.can_use_proxy);
    let media_flow_rewrite = environment.media_flow_rewrite();
    let base_url = environment.base_url.clone();
    let root_url = environment.root_url.clone();
    let tvg_pattern = tvg_id_pattern();
    let custom = channels::is_custom_context(&playlist);
    let use_internal_format = !(xtream_format_disabled_globally() || playlist.disable_m3u_xtream_format);
    let format_url = |url: &str| match &playlist.alias {
        Some(alias) => alias.format_m3u_url(url),
        None => url.to_owned(),
    };

    send(format!("#EXTM3U x-tvg-url=\"{root_url}/{}/epg.xml\" \n", playlist.uuid)).await?;

    let mut sequence = Sequence::new(&playlist.numbering);
    let mut sources = Sources::default();
    let mut rows = channels::stream(&playlist, Vod::PerPlaylist).await?;
    while let Some(channel) = rows.next().await {
        let channel = channel?;
        let source = sources.get(channel.playlist_id).await?;
        let (channel_proxy, media_flow) = channel_proxy(
            &channel,
            source.as_ref(),
            proxy_enabled,
            can_use_proxy,
            media_flow_rewrite,
        );

        let title = channel
            .title_custom
            .clone()
            .or_else(|| channel.title.clone())
            .unwrap_or_default();
        let name = channel
            .name_custom
            .clone()
            .or_else(|| channel.name.clone())
            .unwrap_or_default();
        let mut url = channel_url(&channel, &playlist, &mut sources).await?;

        // catchupShiftHours() / hasLinkedCatchup() from the selected linked catch-up
        let linked = channel.linked_catchup.as_deref().is_some_and(php_truthy);
        let linked_shift = if linked {
            i64::from(channel.linked_catchup_shift.unwrap_or(0))
        } else {
            0
        };
        let timeshift = if linked_shift != 0 {
            linked_shift
        } else {
            i64::from(channel.shift.unwrap_or(0))
        };

        let station_id = channel.station_id.clone().unwrap_or_default();
        let epg_shift = channel.tvg_shift.clone().unwrap_or_default();
        let mut group = channel.group.clone().unwrap_or_default();
        if !custom && let Some(merged) = channel.merged_group_name.as_deref().filter(|name| !name.is_empty()) {
            group = merged.to_owned();
        }
        let number = sequence.next(own_number(&channel, custom));
        if custom && let Some(tag) = channel.custom_group_name.as_ref().filter(|tag| !tag.is_null()) {
            group = custom_group_name(tag);
        }
        let mut tvg_id = tvg_id(&channel, playlist.numbering.id_channel_by, number.as_ref());

        // The logo: its override, the EPG's (custom first), or the channel's
        let logo = channel.logo.clone().filter(|logo| php_truthy(logo));
        let mut icon = match (&logo, channel.logo_type.as_deref()) {
            (Some(logo), _) => logo.clone(),
            (None, Some("epg"))
                if channel.epg_icon_custom.as_deref().is_some_and(php_truthy)
                    || channel.epg_icon.as_deref().is_some_and(php_truthy) =>
            {
                channel
                    .epg_icon_custom
                    .clone()
                    .or_else(|| channel.epg_icon.clone())
                    .unwrap_or_default()
            }
            (None, Some("channel")) => channel
                .logo
                .clone()
                .or_else(|| channel.logo_internal.clone())
                .unwrap_or_default(),
            _ => String::new(),
        };
        if !php_truthy(&icon) {
            icon = format!("{base_url}/placeholder.png");
        }

        let mut extension = url_extension(&url, source.as_ref());

        if playlist.enable_logo_proxy && php_url::is_valid(&icon) && !icon.starts_with(&root_url) {
            icon = environment.logo_proxy_url(&icon);
        }

        if use_internal_format || source.as_ref().is_some_and(SourcePlaylist::uses_profile_redirect) {
            let mut path = "live";
            if channel.is_vod {
                path = "movie";
                extension = channel.container_extension.clone().unwrap_or_else(|| "mkv".into());
            } else if channel_proxy {
                extension = proxy_output_format(source.as_ref(), &playlist);
            }
            url = format!("{base_url}/{path}/{username}/{password}/{}.{extension}", channel.id);
        } else if media_flow {
            url = environment.media_flow_url(&url);
        }
        let url = url.trim_end_matches('.').to_owned();

        let catchup_extension = if channel_proxy && !channel.is_vod {
            proxy_output_format(source.as_ref(), &playlist)
        } else {
            extension.clone()
        };

        if let Some(pattern) = &tvg_pattern
            && let Some(cleaned) = pattern.replace_all(&tvg_id, "")
        {
            tvg_id = cleaned;
        }

        let mut ext_inf = String::from("#EXTINF:-1");
        if !playlist.disable_catchup {
            let catchup = channel.catchup.clone().filter(|catchup| php_truthy(catchup));
            if linked || ((channel_proxy || use_internal_format) && catchup.is_some()) {
                let catchup_ext = if php_truthy(&catchup_extension) {
                    catchup_extension.as_str()
                } else {
                    "ts"
                };
                ext_inf.push_str(&format!(
                    " catchup=\"default\" catchup-source=\"{base_url}/live/{username}/{password}/{}.{catchup_ext}?utc={{utc}}&lutc={{lutc}}\"",
                    channel.id
                ));
            } else {
                if let Some(catchup) = &catchup {
                    ext_inf.push_str(&format!(" catchup=\"{catchup}\""));
                }
                if let Some(source) = channel.catchup_source.as_deref().filter(|source| php_truthy(source)) {
                    ext_inf.push_str(&format!(" catchup-source=\"{source}\""));
                }
            }
            if timeshift != 0 {
                let days = (timeshift as f64 / 24.0).ceil() as i64;
                ext_inf.push_str(&format!(" catchup-days=\"{days}\" timeshift=\"{days}\""));
            }
        }
        if php_truthy(&station_id) {
            ext_inf.push_str(&format!(" tvc-guide-stationid=\"{station_id}\""));
        }
        if php_truthy(&epg_shift) {
            ext_inf.push_str(&format!(" tvg-shift=\"{epg_shift}\""));
        }
        if playlist.output_tvg_type {
            ext_inf.push_str(&format!(" tvg-type=\"{}\"", m3u_tvg_type(&channel)));
        }
        if let Some(tmdb_id) = channel_tmdb_id(&channel) {
            ext_inf.push_str(&format!(" tmdb-id=\"{tmdb_id}\""));
        }
        let number = number.map(|number| number.to_string()).unwrap_or_default();
        ext_inf.push_str(&format!(
            " tvg-chno=\"{number}\" tvg-id=\"{tvg_id}\" tvg-name=\"{name}\" tvg-logo=\"{icon}\" group-title=\"{group}\""
        ));

        let mut chunk = format!("{ext_inf},{title}\n");
        for (option, prefix) in [(&channel.extvlcopt, "#EXTVLCOPT:"), (&channel.kodidrop, "#KODIPROP:")] {
            if let Some(options) = option.as_ref().filter(|options| json::truthy(options)) {
                for item in super::items(Some(options)) {
                    let key = item.get("key").map(json::to_string).unwrap_or_default();
                    let value = item.get("value").map(json::to_string).unwrap_or_default();
                    chunk.push_str(&format!("{prefix}{key}={value}\n"));
                }
            }
        }
        chunk.push_str(&format_url(&url));
        chunk.push('\n');
        send(chunk).await?;
    }

    if playlist.numbering.include_series_in_m3u {
        let mut pages = Pages::new(&playlist);
        while let Some(page) = pages.next().await? {
            let mut chunk = String::new();
            for entry in page {
                let series_tmdb_id = entry.series.movie_db_id();
                for episode in &entry.episodes {
                    let number = sequence.advance();
                    let group = entry
                        .custom_category
                        .clone()
                        .or_else(|| entry.category_name.clone())
                        .unwrap_or_else(|| "Seasons".into());
                    let name = entry.series.name.clone().unwrap_or_default();
                    let mut url = episode_url(episode, &playlist, &mut sources).await?;
                    let title = episode.title.clone().unwrap_or_default();
                    let info = episode.info.as_ref();
                    let runtime = info
                        .and_then(|info| info.get("duration_secs"))
                        .filter(|value| !value.is_null())
                        .map(json::to_string)
                        .unwrap_or_else(|| "-1".into());
                    let mut icon = info
                        .and_then(|info| info.get("movie_image"))
                        .filter(|value| !value.is_null())
                        .map(json::to_string)
                        .or_else(|| entry.series.cover.clone())
                        .unwrap_or_default();
                    if !php_truthy(&icon) {
                        icon = format!("{root_url}/placeholder.png");
                    }
                    if playlist.enable_logo_proxy {
                        icon = environment.logo_proxy_url(&icon);
                    }
                    if use_internal_format || proxy_enabled {
                        let container = episode.container_extension.clone().unwrap_or_else(|| "mp4".into());
                        url = format!("{base_url}/series/{username}/{password}/{}.{container}", episode.id);
                    } else if !proxy_enabled && media_flow_rewrite {
                        url = environment.media_flow_url(&url);
                    }
                    let url = url.trim_end_matches('.').to_owned();

                    let tvg_id = match playlist.numbering.id_channel_by {
                        IdChannelBy::Number => number.to_string(),
                        IdChannelBy::Name | IdChannelBy::Title => name.clone(),
                        IdChannelBy::ChannelId | IdChannelBy::TvgId => episode.id.to_string(),
                    };

                    let mut ext_inf = format!("#EXTINF:{runtime}");
                    let episode_tmdb = episode
                        .tmdb_id
                        .filter(|id| *id != 0)
                        .map(|id| id.to_string())
                        .or_else(|| {
                            info.and_then(|info| info.get("tmdb_id"))
                                .filter(|value| json::truthy(value))
                                .map(json::to_string)
                        })
                        .or_else(|| series_tmdb_id.clone().filter(|id| php_truthy(id)));
                    if let Some(tmdb_id) = episode_tmdb {
                        ext_inf.push_str(&format!(" tmdb-id=\"{tmdb_id}\""));
                    }
                    if playlist.output_tvg_type {
                        ext_inf.push_str(" tvg-type=\"tvshows\"");
                    }
                    if let Some(season) = episode.season {
                        ext_inf.push_str(&format!(" tvg-season=\"{season}\""));
                    }
                    if let Some(episode_num) = episode.episode_num {
                        ext_inf.push_str(&format!(" tvg-episode=\"{episode_num}\""));
                    }
                    ext_inf.push_str(&format!(
                        " tvg-chno=\"{number}\" tvg-id=\"{tvg_id}\" tvg-name=\"{name}\" tvg-logo=\"{icon}\" group-title=\"{group}\""
                    ));
                    chunk.push_str(&format!("{ext_inf},{title}\n{}\n", format_url(&url)));
                }
            }
            if !chunk.is_empty() {
                send(chunk).await?;
            }
        }
    }
    Ok(())
}

/// The custom group tag's name (`custom_group_name`): its `en` translation, else its first.
fn custom_group_name(tag: &Value) -> String {
    let tag = match tag {
        Value::String(text) => serde_json::from_str(text).unwrap_or(Value::Null),
        other => other.clone(),
    };
    match &tag {
        Value::Object(map) => map
            .get("en")
            .filter(|value| !value.is_null())
            .or_else(|| map.values().next().filter(|value| !value.is_null()))
            .map(json::to_string)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// `Channel::resolveM3uTvgType()`.
fn m3u_tvg_type(channel: &OutputChannel) -> String {
    let stored = [&channel.tvg_type, &channel.stream_type]
        .into_iter()
        .filter_map(|value| value.as_deref())
        .map(|value| crate::support::strings::trim(value).to_lowercase())
        .find(|value| !value.is_empty());
    match stored.as_deref() {
        None => if channel.is_vod { "movies" } else { "live" }.into(),
        Some("created_live") => "live".into(),
        Some("movie") => "movies".into(),
        Some("series") => "tvshows".into(),
        Some(other) => other.to_owned(),
    }
}

/// `$channel->tmdb_id ?: ($channel->info['tmdb_id'] ?? $channel->movie_data['tmdb_id'] ?? null)`
/// (the column cast to an integer).
fn channel_tmdb_id(channel: &OutputChannel) -> Option<String> {
    let column = channel
        .tmdb_id
        .as_deref()
        .map(crate::support::numbers::int)
        .filter(|id| *id != 0);
    if let Some(id) = column {
        return Some(id.to_string());
    }
    let from = |value: &Option<Value>| {
        value
            .as_ref()
            .and_then(|value| value.get("tmdb_id"))
            .filter(|value| !value.is_null())
            .cloned()
    };
    from(&channel.info)
        .or_else(|| from(&channel.movie_data))
        .filter(json::truthy)
        .map(|value| json::to_string(&value))
}

/// The credentials stream URLs carry: the login used, else the owner's name and the uuid.
pub fn stream_credentials(playlist: &Playlist, used: Option<&super::auth::Credentials>) -> (String, String) {
    match used {
        Some(credentials) => (urlencode(&credentials.username), urlencode(&credentials.password)),
        None => (
            urlencode(
                &playlist
                    .owner
                    .as_ref()
                    .map(|owner| owner.name.clone())
                    .unwrap_or_default(),
            ),
            urlencode(&playlist.uuid),
        ),
    }
}

impl OutputChannel {
    /// A channel with nothing but its id set (for partial reads).
    pub fn blank() -> Self {
        Self {
            id: 0,
            user_id: 0,
            playlist_id: None,
            custom_playlist_id: None,
            title: None,
            title_custom: None,
            name: None,
            name_custom: None,
            url: None,
            url_custom: None,
            is_custom: false,
            is_vod: false,
            enable_proxy: false,
            logo: None,
            logo_internal: None,
            logo_type: None,
            channel: None,
            channel_minor: None,
            shift: None,
            catchup: None,
            catchup_source: None,
            station_id: None,
            tvg_shift: None,
            tmdb_id: None,
            info: None,
            movie_data: None,
            extvlcopt: None,
            kodidrop: None,
            container_extension: None,
            source_id: None,
            stream_id: None,
            stream_id_custom: None,
            tvg_type: None,
            stream_type: None,
            group: None,
            merged_group_name: None,
            linked_catchup: None,
            linked_catchup_shift: None,
            epg_icon: None,
            epg_icon_custom: None,
            epg_id: None,
            epg_channel_key: None,
            epg_lang: None,
            epg_channel_id: None,
            network_id: None,
            group_internal: None,
            aed_profile_id: None,
            group_aed_profile_id: None,
            custom_group_name: None,
            pivot_channel_number: None,
            pivot_channel_minor: None,
            created_at: None,
            group_id: None,
            merged_group_id: None,
            stream_stats: None,
            rating: None,
            rating_5based: None,
            source_added_at: None,
            year: None,
            custom_group_id: None,
            ccp_channel_number: None,
            ccp_channel_minor: None,
        }
    }
}
