//! `LogoService`: the logo URL a channel, series or episode shows, proxied through the logo
//! proxy when its playlist asks for that.

use std::collections::{HashMap, HashSet};

use laravel::db::{self, col};

use crate::models::{Channel, Episode, Series};
use crate::playlist::output::m3u::Environment;
use crate::playlist::output::{self, Kind};
use crate::support::{json as php, php_url};

/// The URLs' context: the request's root URL and the settings.
pub struct Logos<'a> {
    pub environment: &'a Environment,
}

impl Logos<'_> {
    /// `LogoService::getChannelLogoUrl()`.
    pub async fn channel_logo_url(&self, channel: &Channel) -> laravel::Result<String> {
        let mut urls = self.channel_logo_urls(std::slice::from_ref(channel)).await?;
        Ok(urls.pop().unwrap_or_default())
    }

    /// [`Logos::channel_logo_url`] of each channel of a list, what they read (their EPG channels
    /// and playlists) loaded at once.
    pub async fn channel_logo_urls(&self, channels: &[Channel]) -> laravel::Result<Vec<String>> {
        let icons = epg_icons(channels).await?;
        let playlists = logo_proxies("playlists", channels.iter().filter_map(|channel| channel.playlist_id)).await?;
        let customs = logo_proxies(
            "custom_playlists",
            channels.iter().filter_map(|channel| channel.custom_playlist_id),
        )
        .await?;
        Ok(channels
            .iter()
            .map(|channel| {
                let logo = preferred_logo(channel, icons_of(channel, &icons));
                if logo.is_empty() {
                    let kind = if channel.is_vod.unwrap_or(false) {
                        "poster"
                    } else {
                        "logo"
                    };
                    return self.environment.placeholder(kind);
                }
                if self.is_local(&logo) {
                    return logo;
                }
                let proxied = channel
                    .playlist_id
                    .and_then(|id| playlists.get(&id))
                    .or_else(|| channel.custom_playlist_id.and_then(|id| customs.get(&id)));
                self.proxied(logo, proxied.copied().unwrap_or(false))
            })
            .collect())
    }

    /// `LogoService::getSeriesLogoUrl()`.
    pub async fn series_logo_url(&self, series: &Series) -> laravel::Result<String> {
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
    pub async fn episode_logo_url(&self, episode: &Episode) -> laravel::Result<String> {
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

/// An EPG channel's `icon_custom` and `icon`.
type Icons = (Option<String>, Option<String>);

/// `LogoService::preferredChannelLogo()`: the logo override, then the logo the logo type
/// prefers, then any other.
fn preferred_logo(channel: &Channel, (icon_custom, icon): Icons) -> String {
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
    logo.filter(|logo| php_truthy_str(logo))
        .or_else(|| channel.logo.clone())
        .or_else(|| channel.logo_internal.clone())
        .or(icon_custom)
        .or(icon)
        .unwrap_or_default()
}

/// `LogoService::channelLogoCandidates()`: the channel's logos in the order the app prefers
/// them (the preferred one, the override, the provider's, the EPG's), blanks and repeats left out.
pub async fn channel_logo_candidates(channel: &Channel) -> laravel::Result<Vec<String>> {
    let icons = epg_icons(std::slice::from_ref(channel)).await?;
    let (icon_custom, icon) = icons_of(channel, &icons);
    let mut candidates: Vec<String> = Vec::new();
    let logos = [
        Some(preferred_logo(channel, (icon_custom.clone(), icon.clone()))),
        channel.logo.clone(),
        channel.logo_internal.clone(),
        icon_custom,
        icon,
    ];
    for logo in logos.into_iter().flatten() {
        if !logo.trim().is_empty() && !candidates.contains(&logo) {
            candidates.push(logo);
        }
    }
    Ok(candidates)
}

/// The icons of the channels' EPG channels, by its id.
async fn epg_icons(channels: &[Channel]) -> laravel::Result<HashMap<i64, Icons>> {
    let ids: HashSet<i64> = channels.iter().filter_map(|channel| channel.epg_channel_id).collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(db::table("epg_channels")
        .filter(col("id").is_in(ids))
        .select(["id", "icon_custom", "icon"])
        .get::<(i64, Option<String>, Option<String>)>()
        .await?
        .into_iter()
        .map(|(id, icon_custom, icon)| (id, (icon_custom, icon)))
        .collect())
}

fn icons_of(channel: &Channel, icons: &HashMap<i64, Icons>) -> Icons {
    channel
        .epg_channel_id
        .and_then(|id| icons.get(&id))
        .cloned()
        .unwrap_or_default()
}

/// The `enable_logo_proxy` of the table's playlists with these ids.
async fn logo_proxies(table: &str, ids: impl Iterator<Item = i64>) -> laravel::Result<HashMap<i64, bool>> {
    let ids: HashSet<i64> = ids.collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(db::table(table)
        .filter(col("id").is_in(ids))
        .select(["id", "enable_logo_proxy"])
        .get::<(i64, bool)>()
        .await?
        .into_iter()
        .collect())
}

/// A playlist's `enable_logo_proxy`, or `None` when it's gone.
async fn logo_proxy_enabled(kind: Kind, id: i64) -> laravel::Result<Option<bool>> {
    Ok(output::find(kind, id).await?.map(|playlist| playlist.enable_logo_proxy))
}

fn php_truthy_str(value: &str) -> bool {
    !value.is_empty() && value != "0"
}
