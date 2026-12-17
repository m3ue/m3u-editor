//! `LogoService`: the logo URL a channel, series or episode shows, proxied through the logo
//! proxy when its playlist asks for that.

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

/// `LogoService::preferredChannelLogo()`: the logo override, then the logo the logo type
/// prefers, then any other.
pub async fn preferred_channel_logo(channel: &Channel) -> laravel::Result<String> {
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

/// `LogoService::channelLogoCandidates()`: the channel's logos in the order the app prefers
/// them (the preferred one, the override, the provider's, the EPG's), blanks and repeats left out.
pub async fn channel_logo_candidates(channel: &Channel) -> laravel::Result<Vec<String>> {
    let (icon_custom, icon) = match channel.epg_channel_id {
        Some(id) => epg_icons(id).await?,
        None => (None, None),
    };
    let mut candidates: Vec<String> = Vec::new();
    let logos = [
        Some(preferred_channel_logo(channel).await?),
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

fn php_truthy_str(value: &str) -> bool {
    !value.is_empty() && value != "0"
}
