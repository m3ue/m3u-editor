//! The editor's `AioStreamsLibraryService`: the library rows for AIOStreams titles, a custom
//! VOD channel per movie, a custom series per show and season and episode rows on demand.
//! The panel's single "Add to Library" buttons still use the PHP service; the bulk add
//! (`AddAioStreamsItemsToLibrary`) runs here.

use laravel::db::{self, Values, col};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::jobs::{ResolveAioStreamsChannel, ResolveAioStreamsEpisode, RunFollowUps};
use crate::media::aiostreams::extract_movie_db_ids;
use crate::media::server_sync::integration_playlist_id;
use crate::models::{AioStreamsMatchProfile, Channel, Episode, Series};
use crate::support::json as php;
use crate::support::numbers;
use crate::support::pcre::Pattern;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, strings};
use crate::xtream::epg::carbon_parse_zoned;
use crate::xtream::features::Integration;

pub struct Library {
    pub integration: Integration,
    settings: GeneralSettings,
    timezone: TimeZone,
}

/// A series found or created (`wasRecentlyCreated`).
pub struct FoundSeries {
    pub series: Series,
    pub created: bool,
}

/// An episode just added: its id and whether it's playable yet.
pub struct AddedEpisode {
    pub id: i64,
    pub enabled: bool,
}

impl Library {
    pub fn new(integration: Integration, settings: GeneralSettings) -> Self {
        let timezone = settings.timezone();
        Self {
            integration,
            settings,
            timezone,
        }
    }

    fn now(&self) -> Timestamp {
        app_time::now(&self.timezone)
    }

    async fn playlist_id(&self) -> laravel::Result<i64> {
        integration_playlist_id(self.integration.id, &self.timezone)
            .await?
            .ok_or_else(|| laravel::Error::msg("the AIOStreams integration is gone"))
    }

    /// `ownedProfileId()`: the profile when it belongs to the integration's owner, else none
    /// (the integration default).
    pub async fn owned_profile_id(&self, profile_id: Option<i64>) -> laravel::Result<Option<i64>> {
        let Some(profile_id) = profile_id.filter(|id| *id != 0) else {
            return Ok(None);
        };
        let Some(user_id) = self.integration.user_id else {
            return Ok(None);
        };
        let owned = AioStreamsMatchProfile::query()
            .filter(AioStreamsMatchProfile::id.eq(profile_id) & AioStreamsMatchProfile::user_id.eq(user_id))
            .exists()
            .await?;
        Ok(owned.then_some(profile_id))
    }

    /// `addMovie()`: a custom VOD channel with its stream resolve queued, or `None` when the
    /// movie is already in the library.
    pub async fn add_movie(
        &self,
        item_id: &str,
        meta: &Map<String, Value>,
        profile_id: Option<i64>,
    ) -> laravel::Result<Option<i64>> {
        let exists = Channel::query()
            .filter(
                Channel::aio_integration_id.eq(self.integration.id)
                    & Channel::aio_item_id.eq(item_id)
                    & Channel::aio_type.eq("movie")
                    & Channel::is_aio_failover_clone.eq(false),
            )
            .exists()
            .await?;
        if exists {
            return Ok(None);
        }

        let playlist_id = self.playlist_id().await?;
        let rating = meta
            .get("imdbRating")
            .filter(|rating| php::is_numeric(rating))
            .map(php::float);
        let (imdb_id, tmdb_id) = extract_movie_db_ids(item_id, meta);
        let year = meta
            .get("releaseInfo")
            .filter(|year| php::is_numeric(year))
            .map(|year| php::int(year).to_string());
        let now = self.now();
        let channel_id: i64 = db::table("channels")
            .insert_get_id(
                Values::new()
                    .set("user_id", self.integration.user_id)
                    .set("playlist_id", playlist_id)
                    .set("name", text(meta.get("name")).unwrap_or_else(|| "Unknown".into()))
                    .set("title", text(meta.get("name")))
                    .set("logo", text(meta.get("poster")))
                    .set("is_custom", true)
                    .set("is_vod", true)
                    .set("enabled", true)
                    // Their failover chain is their own and they can't be probed
                    .set("can_merge", false)
                    .set("probe_enabled", false)
                    .set("year", year)
                    .set("rating", rating.map(numbers::float_to_string))
                    .set(
                        "rating_5based",
                        rating
                            .filter(|rating| *rating != 0.0)
                            .map(|rating| numbers::round(rating / 2.0, 1)),
                    )
                    .set("info", Value::Object(meta_info(meta)))
                    .set("imdb_id", imdb_id)
                    .set("tmdb_id", tmdb_id.map(|id| id.to_string()))
                    .set("aio_integration_id", self.integration.id)
                    .set("aio_item_id", item_id)
                    .set("aio_type", "movie")
                    .set("aio_match_profile_id", self.owned_profile_id(profile_id).await?)
                    .set("aio_resolution_status", "pending")
                    .set("created_at", now)
                    .set("updated_at", now),
                "id",
            )
            .await?;

        ResolveAioStreamsChannel::queue(channel_id).await?;
        self.queue_tmdb_enrichment(Some(channel_id), None).await?;
        Ok(Some(channel_id))
    }

    /// `findOrCreateSeries()`: the show's library series, created when missing. The profile
    /// only applies to a new series; an existing one keeps its own.
    pub async fn find_or_create_series(
        &self,
        item_id: &str,
        meta: &Map<String, Value>,
        profile_id: Option<i64>,
    ) -> laravel::Result<FoundSeries> {
        let lookup = || {
            Series::query().filter(
                Series::aio_integration_id.eq(self.integration.id)
                    & Series::aio_item_id.eq(item_id)
                    & Series::aio_type.eq("series"),
            )
        };
        if let Some(series) = lookup().first().await? {
            return Ok(FoundSeries { series, created: false });
        }

        let playlist_id = self.playlist_id().await?;
        let (imdb_id, tmdb_id) = extract_movie_db_ids(item_id, meta);
        let rating = meta.get("imdbRating").filter(|rating| !rating.is_null());
        let cast = cast_names(meta);
        let now = self.now();
        // `array_filter()`: nulls and empty strings left to their column defaults
        let attributes: [(&str, Option<Value>); 15] = [
            (
                "name",
                Some(meta.get("name").cloned().unwrap_or_else(|| json!("Unknown"))),
            ),
            ("plot", meta.get("description").cloned()),
            ("cover", meta.get("poster").cloned()),
            ("genre", joined(meta.get("genres")).map(Value::from)),
            ("director", joined(meta.get("director")).map(Value::from)),
            ("cast", (!cast.is_empty()).then(|| Value::from(cast))),
            ("rating", rating.map(|rating| Value::from(php::to_string(rating)))),
            (
                "rating_5based",
                rating
                    .filter(|rating| php::is_numeric(rating))
                    .map(|rating| json!(numbers::round(php::float(rating) / 2.0, 1))),
            ),
            (
                "release_date",
                meta.get("releaseInfo").map(|date| Value::from(php::to_string(date))),
            ),
            (
                "backdrop_path",
                (!php_empty(meta.get("background"))).then(|| json!([meta["background"]])),
            ),
            ("imdb_id", imdb_id.map(Value::from)),
            ("tmdb_id", tmdb_id.map(|id| Value::from(id.to_string()))),
            (
                "aio_match_profile_id",
                self.owned_profile_id(profile_id).await?.map(Value::from),
            ),
            ("user_id", self.integration.user_id.map(Value::from)),
            ("playlist_id", Some(Value::from(playlist_id))),
        ];
        let mut values = Values::new()
            .set("aio_integration_id", self.integration.id)
            .set("aio_item_id", item_id)
            .set("aio_type", "series")
            .set("import_batch_no", strings::ordered_uuid(app_time::instant()))
            .set("is_custom", true)
            .set("enabled", true)
            .set("aio_resolution_status", "resolved")
            .set("created_at", now)
            .set("updated_at", now);
        for (column, value) in attributes {
            match value {
                None | Some(Value::Null) => {}
                Some(Value::String(text)) if text.is_empty() => {}
                Some(Value::String(text)) => values = values.set(column, text),
                Some(Value::Number(number)) if column.ends_with("_id") => {
                    values = values.set(column, number.as_i64());
                }
                Some(Value::Number(number)) => values = values.set(column, number.as_f64()),
                Some(Value::Bool(flag)) => values = values.set(column, flag),
                Some(other) if column == "backdrop_path" => values = values.set(column, other),
                Some(other) => values = values.set(column, php::to_string(&other)),
            }
        }
        db::table("series").insert(values).await?;
        let series = lookup()
            .first()
            .await?
            .ok_or_else(|| laravel::Error::msg("the AIOStreams series was not created"))?;
        Ok(FoundSeries { series, created: true })
    }

    /// `createEpisode()`: the episode (and its season, on demand), with its stream resolve
    /// queued once it has aired. `None` when it's already in the library.
    pub async fn create_episode(
        &self,
        series: &Series,
        season: i64,
        episode: i64,
        video: Option<&Map<String, Value>>,
    ) -> laravel::Result<Option<AddedEpisode>> {
        let aio_item_id = format!(
            "{}:{season}:{episode}",
            series.aio_item_id.as_deref().unwrap_or_default()
        );
        let exists = Episode::query()
            .filter(
                Episode::series_id.eq(series.id)
                    & Episode::aio_item_id.eq(aio_item_id.as_str())
                    & Episode::is_aio_failover_clone.eq(false),
            )
            .exists()
            .await?;
        if exists {
            return Ok(None);
        }

        let now = self.now();
        let season_id = self.season_id(series, season, now).await?;
        let field = |key: &str| video.and_then(|video| video.get(key)).filter(|value| !value.is_null());
        let released = field("released").or_else(|| field("firstAired"));
        let air_date = self.air_date(video);
        let has_aired = air_date.as_ref().is_none_or(|at| at.timestamp() < app_time::instant());
        let plot = field("overview").or_else(|| field("description"));
        let thumbnail = field("thumbnail").or_else(|| field("poster"));
        let mut info = Map::new();
        for (key, value) in [
            ("plot", plot),
            ("movie_image", thumbnail),
            ("cover_big", thumbnail),
            ("release_date", released),
        ] {
            if let Some(value) = value.filter(|value| value.as_str() != Some("")) {
                info.insert(key.to_owned(), value.clone());
            }
        }

        let episode_id: i64 = db::table("episodes")
            .insert_get_id(
                Values::new()
                    .set(
                        "title",
                        text(field("title").or_else(|| field("name"))).unwrap_or_else(|| format!("Episode {episode}")),
                    )
                    .set("user_id", series.user_id)
                    .set("playlist_id", series.playlist_id)
                    .set("series_id", series.id)
                    .set("season_id", season_id)
                    .set("episode_num", episode)
                    .set("season", season)
                    .set("import_batch_no", strings::ordered_uuid(app_time::instant()))
                    .set("is_custom", true)
                    .set("aio_item_id", aio_item_id)
                    .set("aio_air_date", air_date.map(|at| at.datetime()))
                    // Unaired episodes have no stream yet, so they stay hidden until they air
                    .set("enabled", has_aired)
                    .set("probe_enabled", false)
                    .set("plot", text(plot))
                    .set("cover", text(thumbnail))
                    .set("info", Value::Object(info))
                    // An unaired episode would only burn its empty-result retries: the
                    // upcoming-episodes command resolves it once it airs
                    .set("aio_resolution_status", if has_aired { "pending" } else { "scheduled" })
                    .set("created_at", now)
                    .set("updated_at", now),
                "id",
            )
            .await?;

        if has_aired {
            ResolveAioStreamsEpisode::queue(episode_id).await?;
        }
        Ok(Some(AddedEpisode {
            id: episode_id,
            enabled: has_aired,
        }))
    }

    /// `$series->seasons()->firstOrCreate()`: Stremio meta has no season posters, so a new
    /// season takes the series' own.
    async fn season_id(&self, series: &Series, season: i64, now: Timestamp) -> laravel::Result<i64> {
        let existing: Option<i64> = db::table("seasons")
            .filter(col("series_id").eq(series.id) & col("season_number").eq(season))
            .value("id")
            .await?;
        if let Some(id) = existing {
            return Ok(id);
        }
        db::table("seasons")
            .insert_get_id(
                Values::new()
                    .set("series_id", series.id)
                    .set("season_number", season)
                    .set("name", format!("Season {season:02}"))
                    .set("user_id", series.user_id)
                    .set("playlist_id", series.playlist_id)
                    .set("import_batch_no", strings::ordered_uuid(app_time::instant()))
                    .set("is_custom", true)
                    .set("cover", series.cover.as_deref())
                    .set("cover_big", series.cover.as_deref())
                    .set("created_at", now)
                    .set("updated_at", now),
                "id",
            )
            .await
    }

    /// `addLatestSeason()`: every episode of the latest season that has started airing
    /// (specials skipped); its unaired episodes are added as scheduled.
    pub async fn add_latest_season(&self, series: &Series, videos: &[Value]) -> laravel::Result<Vec<AddedEpisode>> {
        let latest = videos
            .iter()
            .filter_map(Value::as_object)
            .filter(|video| video_number(video, "season") > 0 && self.has_aired(video))
            .map(|video| video_number(video, "season"))
            .max();
        let Some(latest) = latest else {
            return Ok(Vec::new());
        };
        let mut created = Vec::new();
        for video in videos.iter().filter_map(Value::as_object) {
            if video_number(video, "season") != latest || video_number(video, "episode") <= 0 {
                continue;
            }
            if let Some(episode) = self
                .create_episode(series, latest, video_number(video, "episode"), Some(video))
                .await?
            {
                created.push(episode);
            }
        }
        Ok(created)
    }

    /// `hasEpisodeAired()`: no known release date counts as aired.
    fn has_aired(&self, video: &Map<String, Value>) -> bool {
        self.air_date(Some(video))
            .is_none_or(|at| at.timestamp() < app_time::instant())
    }

    /// `parseAirDate()`: `Carbon::parse()` of its release date, `None` when missing or
    /// unparseable.
    fn air_date(&self, video: Option<&Map<String, Value>>) -> Option<laravel::time::ZonedDateTime> {
        let video = video?;
        let released = video
            .get("released")
            .filter(|value| !value.is_null())
            .or_else(|| video.get("firstAired"))
            .filter(|value| php::truthy(value))?;
        carbon_parse_zoned(&php::to_string(released), app_time::instant(), &self.timezone)
    }

    /// `queueTmdbEnrichment()`: the library's usual TMDB lookup for an item just added, with
    /// the Stremio plot and poster not counting as enriched.
    pub async fn queue_tmdb_enrichment(&self, channel_id: Option<i64>, series_id: Option<i64>) -> laravel::Result<()> {
        let tmdb_configured = self.settings.string("tmdb_api_key").is_some_and(|key| !key.is_empty());
        if !self.integration.aiostreams_tmdb_enrich.unwrap_or(true) || !tmdb_configured {
            return Ok(());
        }
        let step = json!({
            "step": "tmdb_lookup",
            "vod_channel_ids": channel_id.map(|id| vec![id]),
            "series_ids": series_id.map(|id| vec![id]),
            "user_id": self.integration.user_id,
            "send_completion_notification": false,
            "backfill_enrichment": true,
        });
        RunFollowUps {
            steps: vec![serde_json::from_value(step)?],
        }
        .dispatch()
        .await?;
        Ok(())
    }
}

/// `(int) ($video[$key] ?? 0)`.
fn video_number(video: &Map<String, Value>, key: &str) -> i64 {
    video.get(key).map_or(0, php::int)
}

/// A scalar meta field as PHP would store it.
fn text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(php::to_string(other)),
    }
}

/// PHP's `empty()`.
fn php_empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Bool(flag)) => !flag,
        Some(Value::Number(number)) => number.as_f64() == Some(0.0),
        Some(Value::String(text)) => text.is_empty() || text == "0",
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(map)) => map.is_empty(),
    }
}

/// `! empty($value) ? implode(', ', (array) $value) : null`.
fn joined(value: Option<&Value>) -> Option<String> {
    if php_empty(value) {
        return None;
    }
    let parts: Vec<String> = match value? {
        Value::Array(items) => items.iter().map(php::to_string).collect(),
        Value::Object(map) => map.values().map(php::to_string).collect(),
        scalar => vec![php::to_string(scalar)],
    };
    Some(parts.join(", "))
}

/// `castNames()`: Stremio cast entries are plain names or `{name, ...}` objects.
fn cast_names(meta: &Map<String, Value>) -> String {
    let members: Vec<Value> = match meta.get("cast") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.values().cloned().collect(),
        Some(scalar) => vec![scalar.clone()],
    };
    members
        .iter()
        .filter_map(|member| match member {
            Value::Object(member) => member.get("name").cloned(),
            other => Some(other.clone()),
        })
        .filter(php::truthy)
        .map(|name| php::to_string(&name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `buildMetaInfo()`: the Stremio meta in the Xtream `info` shape the VOD pages read.
fn meta_info(meta: &Map<String, Value>) -> Map<String, Value> {
    let cast = cast_names(meta);
    let runtime = meta
        .get("runtime")
        .filter(|runtime| !php_empty(Some(runtime)))
        .and_then(|runtime| Pattern::compile("/(\\d+)/").ok()?.first_group(&php::to_string(runtime)))
        .map(|minutes| numbers::int(&minutes));
    let fields: [(&str, Option<Value>); 12] = [
        ("name", meta.get("name").cloned()),
        ("plot", meta.get("description").cloned()),
        ("description", meta.get("description").cloned()),
        ("genre", joined(meta.get("genres")).map(Value::from)),
        ("director", joined(meta.get("director")).map(Value::from)),
        ("actors", (!cast.is_empty()).then(|| Value::from(cast.clone()))),
        ("cast", (!cast.is_empty()).then(|| Value::from(cast.clone()))),
        ("episode_run_time", runtime.map(Value::from)),
        ("release_date", meta.get("releaseInfo").cloned()),
        ("movie_image", meta.get("poster").cloned()),
        ("cover_big", meta.get("poster").cloned()),
        (
            "backdrop_path",
            (!php_empty(meta.get("background"))).then(|| json!([meta["background"]])),
        ),
    ];
    fields
        .into_iter()
        .filter_map(|(key, value)| match value {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) if text.is_empty() => None,
            Some(value) => Some((key.to_owned(), value)),
        })
        .collect()
}
