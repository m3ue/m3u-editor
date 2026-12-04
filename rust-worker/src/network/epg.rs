//! A network's XMLTV guide (`NetworkEpgService`): its channel, then its whole schedule with
//! descriptions, credits, artwork and episode numbers from the content each programme plays.

use std::collections::HashMap;

use futures_util::TryStreamExt;
use laravel::db::sqlx::Row;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde_json::Value;

use crate::models::{Channel, Episode, NetworkProgramme, Series};
use crate::playlist::output::channels::{self, Sql};
use crate::playlist::output::epg::local;
use crate::playlist::output::m3u::php_truthy;
use crate::support::{json, numbers, xml};

const EPISODE: &str = "App\\Models\\Episode";

/// The network columns the guide reads.
#[derive(Debug, Clone)]
pub struct GuideNetwork {
    pub id: i64,
    pub name: String,
    pub channel_number: Option<i32>,
    pub logo: Option<String>,
    pub enabled: bool,
}

/// Networks by a statement selecting the guide's columns (`uuid` isn't one).
pub async fn networks(where_clause: impl FnOnce(&mut Sql)) -> laravel::Result<Vec<GuideNetwork>> {
    let mut sql = Sql::default();
    sql.push("select \"id\", \"name\", \"channel_number\", \"logo\", \"enabled\" from \"networks\" where ");
    where_clause(&mut sql);
    let rows = channels::rows(sql, |row| {
        Ok(GuideNetwork {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            channel_number: row.try_get("channel_number")?,
            logo: row.try_get("logo")?,
            enabled: row.try_get::<Option<bool>, _>("enabled")?.unwrap_or(false),
        })
    })
    .await?;
    rows.try_collect().await
}

/// What the guide needs from the request.
pub struct Guide {
    /// `url('')`, for the generator URL.
    pub root_url: String,
    /// `getSchemeAndHttpHost()`, for artwork stored with a localhost URL.
    pub scheme_and_host: String,
    pub timezone: TimeZone,
}

impl Guide {
    /// `getXmlHeader()`.
    pub fn header(&self) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE tv SYSTEM \"xmltv.dtd\">\n<tv generator-info-name=\"M3U Editor Networks\" generator-info-url=\"{}\">\n",
            self.root_url
        )
    }

    /// `getXmlFooter()`.
    pub fn footer() -> &'static str {
        "</tv>\n"
    }

    /// `generateChannelXml()`.
    pub fn channel(&self, network: &GuideNetwork) -> String {
        let mut xml = format!(
            "  <channel id=\"network-{}\">\n    <display-name>{}</display-name>\n",
            network.id,
            xml::escape_text(&network.name)
        );
        if let Some(number) = network.channel_number.filter(|number| *number != 0) {
            xml.push_str(&format!("    <display-name>{number}</display-name>\n"));
        }
        if let Some(logo) = self.resolve_url(network.logo.as_deref()) {
            xml.push_str(&format!("    <icon src=\"{}\"/>\n", xml::escape_text(&logo)));
        }
        xml.push_str("  </channel>\n");
        xml
    }

    /// The network's schedule in pages of 100 (`streamXmltvForNetwork()`: `chunk(100)` ordered
    /// by start time), each page with its content loaded.
    pub async fn programmes<F, Fut>(&self, network: &GuideNetwork, mut send: F) -> laravel::Result<()>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = laravel::Result<()>>,
    {
        let mut pages = NetworkProgramme::query()
            .filter(NetworkProgramme::network_id.eq(network.id))
            .order_by(NetworkProgramme::start_time.asc())
            .chunk(100);
        // Series id to its cover, `None` when the series is gone
        let mut series_covers: HashMap<i64, Option<Option<String>>> = HashMap::new();
        while let Some(page) = pages.try_next().await? {
            send(self.page(network, &page, &mut series_covers).await?).await?;
        }
        Ok(())
    }

    /// The programmes still on after `since` (`generateProgrammesXml()`), in one read.
    pub async fn recent_programmes(&self, network: &GuideNetwork, since: DateTime) -> laravel::Result<String> {
        let programmes = NetworkProgramme::query()
            .filter(NetworkProgramme::network_id.eq(network.id) & NetworkProgramme::end_time.gt(since))
            .order_by(NetworkProgramme::start_time.asc())
            .get()
            .await?;
        self.page(network, &programmes, &mut HashMap::new()).await
    }

    async fn page(
        &self,
        network: &GuideNetwork,
        programmes: &[NetworkProgramme],
        series_covers: &mut HashMap<i64, Option<Option<String>>>,
    ) -> laravel::Result<String> {
        let content = Content::load(programmes).await?;
        let mut xml = String::new();
        for programme in programmes {
            xml.push_str(&self.programme(network, programme, &content, series_covers).await?);
        }
        Ok(xml)
    }

    /// `formatProgrammeXml()`.
    async fn programme(
        &self,
        network: &GuideNetwork,
        programme: &NetworkProgramme,
        content: &Content,
        series_covers: &mut HashMap<i64, Option<Option<String>>>,
    ) -> laravel::Result<String> {
        let is_episode = programme.contentable_type == EPISODE;
        let found = content.get(&programme.contentable_type, programme.contentable_id);
        let info = found.and_then(Found::info).filter(|info| json::truthy(info));

        let mut xml = format!(
            "  <programme channel=\"network-{}\" start=\"{}\" stop=\"{}\">\n    <title>{}</title>\n",
            network.id,
            local(programme.start_time, &self.timezone),
            local(programme.end_time, &self.timezone),
            xml::escape_text(&programme.title)
        );

        // The programme's description, else the content's plot or description
        let mut description = programme.description.clone().map(Value::String);
        if found.is_some()
            && !description.as_ref().is_some_and(json::truthy)
            && let Some(info) = info
        {
            description = field(info, "plot").or_else(|| field(info, "description")).cloned();
        }
        if let Some(description) = description.filter(json::truthy) {
            xml.push_str(&format!(
                "    <desc>{}</desc>\n",
                xml::escape_text(&json::to_string(&description))
            ));
        }

        if let Some(info) = info {
            let filled = |key: &str| field(info, key).is_some_and(json::truthy);
            if filled("director") || filled("cast") || filled("actors") {
                xml.push_str("    <credits>\n");
                if let Some(directors) = field(info, "director").filter(|value| json::truthy(value)) {
                    for director in json::to_string(directors).split(',') {
                        let director = director.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B']);
                        if php_truthy(director) {
                            xml.push_str(&format!("      <director>{}</director>\n", xml::escape_text(director)));
                        }
                    }
                }
                if let Some(actors) = field(info, "cast")
                    .or_else(|| field(info, "actors"))
                    .filter(|value| json::truthy(value))
                {
                    for actor in json::to_string(actors).split(',').take(10) {
                        let actor = actor.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B']);
                        if php_truthy(actor) {
                            xml.push_str(&format!("      <actor>{}</actor>\n", xml::escape_text(actor)));
                        }
                    }
                }
                xml.push_str("    </credits>\n");
            }
            if let Some(release) = field(info, "release_date").filter(|value| json::truthy(value)) {
                let year: String = json::to_string(release).chars().take(4).collect();
                if php_truthy(&year) && numbers::numeric(&year).is_some() {
                    xml.push_str(&format!("    <date>{year}</date>\n"));
                }
            }
        }

        // The programme's image, else the content's artwork, else (for an episode) its series'
        let mut image = programme.image.clone();
        if !image.as_deref().is_some_and(php_truthy)
            && let Some(found) = found
        {
            image = found
                .cover()
                .or_else(|| found.logo())
                .or_else(|| info.and_then(|info| string(info, "movie_image")))
                .or_else(|| info.and_then(|info| string(info, "cover_big")))
                .or_else(|| info.and_then(|info| string(info, "stream_icon")));
            if !image.as_deref().is_some_and(php_truthy)
                && let Found::Episode(episode) = found
                && let Some(series_id) = episode.series_id
            {
                let cover = match series_covers.get(&series_id) {
                    Some(cover) => cover.clone(),
                    None => {
                        let series = Series::query().find(series_id).await?;
                        let cover = series.map(|series| series.cover);
                        series_covers.insert(series_id, cover.clone());
                        cover
                    }
                };
                if let Some(cover) = cover {
                    image = cover;
                }
            }
        }
        if let Some(image) = self.resolve_url(image.as_deref()) {
            xml.push_str(&format!("    <icon src=\"{}\"/>\n", xml::escape_text(&image)));
        }

        if is_episode && let Some(Found::Episode(episode)) = found {
            let season = i64::from(episode.season.unwrap_or(1)) - 1;
            let number = i64::from(episode.episode_num.unwrap_or(1)) - 1;
            xml.push_str(&format!(
                "    <episode-num system=\"xmltv_ns\">{season}.{number}.</episode-num>\n"
            ));
        }

        let genre = match info
            .and_then(|info| field(info, "genre"))
            .filter(|value| json::truthy(value))
        {
            Some(genre) => json::to_string(genre),
            None if is_episode => "Series".to_owned(),
            None => "Movie".to_owned(),
        };
        xml.push_str(&format!("    <category>{}</category>\n", xml::escape_text(&genre)));
        if let Some(country) = info
            .and_then(|info| field(info, "country"))
            .filter(|value| json::truthy(value))
        {
            xml.push_str(&format!(
                "    <country>{}</country>\n",
                xml::escape_text(&json::to_string(country))
            ));
        }
        xml.push_str("  </programme>\n");
        Ok(xml)
    }

    /// `resolveUrl()`: an empty URL is none, and one on localhost or 127.0.0.1 moves to the
    /// request's own scheme and host.
    fn resolve_url(&self, url: Option<&str>) -> Option<String> {
        let url = url.filter(|url| php_truthy(url))?;
        let lower = url.to_ascii_lowercase();
        for scheme in ["http://", "https://"] {
            let Some(rest) = lower.strip_prefix(scheme) else {
                continue;
            };
            for host in ["localhost", "127.0.0.1"] {
                let Some(after) = rest.strip_prefix(host) else { continue };
                let port = after
                    .strip_prefix(':')
                    .map_or(0, |port| port.bytes().take_while(u8::is_ascii_digit).count());
                if after.starts_with(':') && port == 0 {
                    continue;
                }
                let authority_end = scheme.len() + host.len() + if port > 0 { port + 1 } else { 0 };
                if url[authority_end..].starts_with('/') {
                    return Some(format!("{}{}", self.scheme_and_host, &url[authority_end..]));
                }
            }
        }
        Some(url.to_owned())
    }
}

/// `$info[$key]`, missing for null.
fn field<'a>(info: &'a Value, key: &str) -> Option<&'a Value> {
    info.get(key).filter(|value| !value.is_null())
}

/// `$info[$key] ?? null` as a string.
fn string(info: &Value, key: &str) -> Option<String> {
    field(info, key).map(json::to_string)
}

/// A programme's content (`contentable`).
#[derive(Clone, Copy)]
enum Found<'a> {
    Episode(&'a Episode),
    Channel(&'a Channel),
}

impl<'a> Found<'a> {
    /// The `info` cast: the decoded JSON object (anything else reads as missing).
    fn info(self) -> Option<&'a Value> {
        let info = match self {
            Self::Episode(episode) => episode.info.as_ref(),
            Self::Channel(channel) => channel.info.as_ref(),
        };
        info.filter(|info| info.is_object() || info.is_array())
    }

    /// `$content->cover` (channels have none).
    fn cover(self) -> Option<String> {
        match self {
            Self::Episode(episode) => episode.cover.clone(),
            Self::Channel(_) => None,
        }
    }

    /// `$content->logo` (episodes have none).
    fn logo(self) -> Option<String> {
        match self {
            Self::Episode(_) => None,
            Self::Channel(channel) => channel.logo.clone(),
        }
    }
}

/// A page's contents, loaded as `with('contentable')` loads them (one query per type).
struct Content {
    episodes: HashMap<i64, Episode>,
    channels: HashMap<i64, Channel>,
}

impl Content {
    async fn load(page: &[NetworkProgramme]) -> laravel::Result<Self> {
        let ids = |kind: &str| -> Vec<i64> {
            let mut ids: Vec<i64> = page
                .iter()
                .filter(|programme| programme.contentable_type == kind)
                .map(|programme| programme.contentable_id)
                .collect();
            ids.sort_unstable();
            ids.dedup();
            ids
        };
        let episode_ids = ids(EPISODE);
        let channel_ids = ids("App\\Models\\Channel");
        let episodes = if episode_ids.is_empty() {
            Vec::new()
        } else {
            Episode::query().filter(Episode::id.is_in(episode_ids)).get().await?
        };
        let channels = if channel_ids.is_empty() {
            Vec::new()
        } else {
            Channel::query().filter(Channel::id.is_in(channel_ids)).get().await?
        };
        Ok(Self {
            episodes: episodes.into_iter().map(|episode| (episode.id, episode)).collect(),
            channels: channels.into_iter().map(|channel| (channel.id, channel)).collect(),
        })
    }

    fn get(&self, kind: &str, id: i64) -> Option<Found<'_>> {
        match kind {
            EPISODE => self.episodes.get(&id).map(Found::Episode),
            "App\\Models\\Channel" => self.channels.get(&id).map(Found::Channel),
            _ => None,
        }
    }
}
