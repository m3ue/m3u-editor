//! `DvrVodIntegrationService`: a completed recording filed in its playlist's VOD library, a
//! movie as a VOD channel in the "DVR Recordings" group, a TV recording as an episode of a
//! series in the "DVR Recordings" category. Rows it creates have no provider ids, so they
//! never collide with imported content.
//!
//! Art the metadata providers didn't supply is generated from the channel logo and marked as
//! a stand-in (`DvrLibraryFallback`), which a later TMDB match may replace.

use std::sync::LazyLock;

use laravel::db::{Values, col};
use laravel::model::create;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::artwork::{self, Logos};
use super::programmes::normalize;
use super::recording::{Recording, Setting};
use crate::media::logos::channel_logo_candidates;
use crate::media::on_demand;
use crate::media::tmdb::ids::fallback;
use crate::media::tmdb::matching::Tmdb;
use crate::models::{Category, Channel, Episode, Group, Season, Series};
use crate::support::carbon;
use crate::support::pcre::Pattern;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json, php_url, strings, url};
use laravel::lang;

const DVR_CATEGORY_NAME: &str = "DVR Recordings";

/// What one integration reads: settings, logos it checked, and TMDB when configured.
pub struct Integration<'a> {
    timezone: &'a TimeZone,
    logos: Logos<'a>,
    tmdb: Option<Tmdb>,
}

/// The parts of the recording the library rows are built from.
struct Source<'a> {
    recording: &'a Recording,
    setting: &'a Setting,
    channel: Option<Channel>,
    tmdb: Option<Map<String, Value>>,
    tvmaze: Option<Map<String, Value>>,
}

impl<'a> Integration<'a> {
    pub fn new(settings: &'a GeneralSettings, timezone: &'a TimeZone) -> Self {
        Self {
            timezone,
            logos: Logos::new(settings, timezone),
            tmdb: on_demand::tmdb_config(settings).map(|config| Tmdb::new(config, 70)),
        }
    }

    /// `integrateRecording()`
    pub async fn integrate(&mut self, recording: &Recording, setting: Option<&Setting>) -> laravel::Result<()> {
        let Some(setting) = setting else {
            tracing::warn!(
                "DvrVodIntegration: no DvrSetting for recording {} - skipping",
                recording.id
            );
            return Ok(());
        };
        // `$recording->channel` (the model's scope hides AIOStreams failover clones)
        let channel = match recording.channel_id {
            Some(id) => {
                Channel::query()
                    .filter(Channel::id.eq(id) & Channel::is_aio_failover_clone.eq(false))
                    .first()
                    .await?
            }
            None => None,
        };
        // `resolvePlaylistId()`: the setting's playlist, else (a custom or merged playlist's
        // setting) the playlist the recorded channel comes from
        let playlist_id = setting
            .playlist_id
            .or(channel.as_ref().and_then(|channel| channel.playlist_id));
        let Some(playlist_id) = playlist_id else {
            tracing::warn!(
                setting_id = setting.id,
                channel_id = recording.channel_id,
                user_id = recording.user_id,
                "DvrVodIntegration: cannot resolve playlist_id for recording {} - skipping",
                recording.id
            );
            return Ok(());
        };

        let metadata = recording.metadata.as_ref();
        let object = |key: &str| match metadata.and_then(|metadata| metadata.get(key)) {
            Some(Value::Object(map)) => Some(map.clone()),
            _ => None,
        };
        let source = Source {
            recording,
            setting,
            channel,
            tmdb: object("tmdb"),
            tvmaze: object("tvmaze"),
        };
        let result = if recording.is_tv_content().await? {
            self.integrate_as_series(&source, playlist_id).await
        } else {
            self.integrate_as_movie(&source, playlist_id).await
        };
        if let Err(error) = &result {
            tracing::error!("DvrVodIntegration: failed for recording {}: {error}", recording.id);
        }
        result
    }

    /// `integrateAsMovie()`: the recording's VOD channel, created or refreshed.
    async fn integrate_as_movie(&mut self, source: &Source<'_>, playlist_id: i64) -> laravel::Result<()> {
        let recording = source.recording;
        let (tmdb, tvmaze) = (source.tmdb.as_ref(), source.tvmaze.as_ref());
        let stream_url = stream_url(recording, source.setting);
        let container = container_extension(source.setting);
        let clean_title = strip_unicode_decorations(&recording.title);

        // Without metadata the title gets the recording date, so repeats can be told apart
        let name = string(tmdb, "name")
            .or_else(|| string(tvmaze, "name"))
            .unwrap_or_else(|| format!("{clean_title} ({})", self.recording_date(recording)));

        let source_logo = self.source_channel_logo(source.channel.as_ref()).await?;
        // A match without a poster (common for obscure titles) still gets generated art
        let has_provider_poster = is_set(tmdb, "poster_url") || is_filled(tvmaze, "poster_url");
        let generated = if has_provider_poster {
            None
        } else {
            self.generated_artwork(source_logo.as_deref()).await
        };
        let generated_backdrop = generated.is_some() && !is_set(tmdb, "backdrop_url");
        let poster = string(tmdb, "poster_url")
            .or_else(|| string(tvmaze, "poster_url"))
            .or_else(|| generated.as_ref().map(|art| art.poster.clone()))
            .or_else(|| source_logo.clone());

        let existing = Channel::query()
            .filter(Channel::dvr_recording_id.eq(recording.id) & Channel::is_aio_failover_clone.eq(false))
            .first()
            .await?;
        let is_new = existing.is_none();
        let existing_info = object_of(existing.as_ref().and_then(|channel| channel.info.as_ref()));

        let release_date = string(tmdb, "release_date")
            .or_else(|| string(tvmaze, "premiered"))
            .or_else(|| recording.programme_start.map(|at| self.date_string(at)));

        // The match's title logo, looked up once when the movie is added; a re-integration keeps
        // the one it has
        let existing_logo = if is_new || fallback::is_fallback(&existing_info, "clearlogo") {
            None
        } else {
            existing_info
                .get("clearlogo")
                .filter(|logo| !logo.is_null())
                .map(json::to_string)
        };
        let title_logo = match tmdb.and_then(|tmdb| tmdb.get("id")).filter(|id| json::truthy(id)) {
            Some(id) => match existing_logo {
                Some(logo) => Some(logo),
                None if is_new => {
                    let kind = if string(tmdb, "type").as_deref() == Some("tv") {
                        "tv"
                    } else {
                        "movie"
                    };
                    self.tmdb_title_logo(json::int(id), kind).await
                }
                None => None,
            },
            None => None,
        };

        let mut info = Map::new();
        info.insert(
            "plot".into(),
            string(tmdb, "overview")
                .or_else(|| recording.description.clone())
                .or_else(|| string(tvmaze, "overview"))
                .or_else(|| self.recorded_note(recording, source.channel.as_ref()))
                .map_or(Value::Null, Value::String),
        );
        // cover_big is the poster (as for provider VOD), not the backdrop
        info.insert("cover_big".into(), json!(poster));
        info.insert("movie_image".into(), json!(poster));
        info.insert("release_date".into(), json!(release_date));
        info.insert("tmdb_id".into(), field(tmdb, "id"));
        info.extend(duration_info(recording));
        let backdrop = match string(tmdb, "backdrop_url") {
            Some(backdrop) => Some(json!([backdrop])),
            None if generated_backdrop => generated.as_ref().map(|art| json!([art.backdrop])),
            None => None,
        };
        let clearlogo = title_logo
            .clone()
            .or_else(|| generated.as_ref().and_then(|art| art.clearlogo.clone()));
        let genre = if tmdb.is_some_and(|tmdb| !tmdb.is_empty()) {
            None
        } else {
            recording
                .epg_programme_data
                .as_ref()
                .and_then(|data| data.get("category"))
                .filter(|category| !category.is_null())
                .cloned()
        };
        // `array_filter()`: only the truthy ones
        for (key, value) in [
            ("backdrop_path", backdrop),
            ("clearlogo", clearlogo.map(Value::String)),
            ("genre", genre),
        ] {
            if let Some(value) = value.filter(json::truthy) {
                info.insert(key.into(), value);
            }
        }

        let has_tmdb = tmdb.is_some_and(|tmdb| !tmdb.is_empty());
        let mut logo = existing.as_ref().and_then(|channel| channel.logo.clone());
        let mut tmdb_id = existing.as_ref().and_then(|channel| channel.tmdb_id.clone());
        if has_tmdb {
            logo = string(tmdb, "poster_url")
                .or_else(|| generated.as_ref().map(|art| art.poster.clone()))
                .or_else(|| source_logo.clone());
            if let Some(id) = tmdb.and_then(|tmdb| tmdb.get("id")).filter(|id| json::truthy(id)) {
                tmdb_id = Some(json::to_string(id));
            }
        } else if is_filled(tvmaze, "poster_url") {
            logo = string(tvmaze, "poster_url");
        } else if generated.is_some() || source_logo.is_some() {
            logo = generated
                .as_ref()
                .map(|art| art.poster.clone())
                .or_else(|| source_logo.clone());
        }

        // Everything not from TMDB/TVMaze is a stand-in a later TMDB match may replace
        let stand_ins: Vec<&str> = [
            (
                "plot",
                !is_set(tmdb, "overview") && (recording.description.is_some() || !is_filled(tvmaze, "overview")),
            ),
            ("cover_big", !has_provider_poster),
            ("movie_image", !has_provider_poster),
            ("backdrop_path", generated_backdrop),
            ("clearlogo", title_logo.is_none() && generated.is_some()),
            ("genre", !has_tmdb),
            ("logo", !has_provider_poster),
        ]
        .into_iter()
        .filter_map(|(field, marked)| marked.then_some(field))
        .collect();
        let mut values = Map::new();
        values.insert("logo".into(), json!(logo));
        let info = fallback::mark(info, &stand_ins, &values);

        let year = release_date
            .as_deref()
            .filter(|date| !strings::falsy(date))
            .map(|date| date.chars().take(4).collect::<String>());
        if !has_tmdb && tmdb_id.as_deref().is_none_or(strings::falsy) {
            tmdb_id = None;
        }

        let now = app_time::now(self.timezone);
        let channel_id = match existing {
            Some(channel) => {
                Channel::query()
                    .filter(Channel::id.eq(channel.id))
                    .update_values(
                        Values::new()
                            .set("name", name.clone())
                            .set("title", name.clone())
                            .set("url", stream_url)
                            .set("logo", logo)
                            .set("tmdb_id", tmdb_id)
                            .set("info", Value::Object(info))
                            .set("year", year)
                            .set("updated_at", now),
                    )
                    .await?;
                channel.id
            }
            None => {
                // New DVR VOD channels go in the "DVR Recordings" group
                let group = find_or_create_dvr_vod_group(playlist_id, recording.user_id, self.timezone).await?;
                if group.is_merged {
                    // `ChannelObserver::saving()`
                    return Err(laravel::Error::msg(
                        "Channels cannot be assigned to a merged group; assign them to one of its child groups instead.",
                    ));
                }
                let channel = create!(Channel {
                    user_id: Some(recording.user_id),
                    playlist_id: Some(playlist_id),
                    is_vod: Some(true),
                    is_custom: Some(true),
                    enabled: Some(true),
                    container_extension: Some(container),
                    dvr_recording_id: Some(recording.id),
                    // The columns' defaults, which PHP's insert leaves to the database
                    epg_map_enabled: true,
                    probe_enabled: true,
                    is_aio_failover_clone: false,
                    source_id: None::<String>,
                    group: group.name.clone(),
                    group_id: Some(group.id),
                    // `ChannelObserver::creating()`: the group's default stream profile
                    stream_profile_id: group.stream_profile_id,
                    name: Some(name.clone()),
                    title: Some(name.clone()),
                    url: Some(stream_url),
                    logo: logo,
                    tmdb_id: tmdb_id,
                    info: Some(Value::Object(info)),
                    year: year,
                    created_at: Some(now),
                    updated_at: Some(now),
                    ..
                })
                .await?;
                channel.id
            }
        };
        tracing::info!(
            title = name,
            playlist_id,
            "DvrVodIntegration: {} VOD channel {channel_id} for recording {}",
            if is_new { "created" } else { "updated" },
            recording.id
        );
        Ok(())
    }

    /// `integrateAsSeries()`: the recording's episode (and its series and season), created or
    /// refreshed.
    async fn integrate_as_series(&mut self, source: &Source<'_>, playlist_id: i64) -> laravel::Result<()> {
        let recording = source.recording;
        let (tmdb, tvmaze) = (source.tmdb.as_ref(), source.tvmaze.as_ref());
        let user_id = recording.user_id;
        let series_name = string(tmdb, "name")
            .or_else(|| string(tvmaze, "name"))
            .unwrap_or_else(|| strip_unicode_decorations(&recording.title));
        let season_number = recording.season.map_or(1, i64::from);
        // Without an EPG episode number, the air date (MMDD) keeps daily shows from colliding
        let episode_number = match recording.episode {
            Some(episode) => i64::from(episode),
            None => self.resolve_episode_number(recording),
        };
        let stream_url = stream_url(recording, source.setting);
        let container = container_extension(source.setting);
        let source_logo = self.source_channel_logo(source.channel.as_ref()).await?;

        let metadata = recording.metadata.as_ref();
        let episode_object = |key: &str| match metadata.and_then(|metadata| metadata.get(key)) {
            Some(Value::Object(map)) => Some(map.clone()),
            _ => None,
        };
        let tmdb_episode = episode_object("tmdb_episode");
        let tvmaze_episode = episode_object("tvmaze_episode");
        let (tmdb_episode, tvmaze_episode) = (tmdb_episode.as_ref(), tvmaze_episode.as_ref());

        let category = find_or_create_dvr_category(playlist_id, user_id, self.timezone).await?;
        let series = self
            .find_or_create_series(
                &series_name,
                playlist_id,
                user_id,
                category.id,
                tmdb,
                tvmaze,
                source_logo.as_deref(),
            )
            .await?;
        // Episode rows fall back to generated art unless the show has a poster
        let generated = if is_set(tmdb, "poster_url") || is_filled(tvmaze, "poster_url") {
            None
        } else {
            self.generated_artwork(source_logo.as_deref()).await
        };
        let season = self
            .find_or_create_season(&series, season_number, playlist_id, user_id, category.id)
            .await?;

        let existing = Episode::query()
            .filter(Episode::dvr_recording_id.eq(recording.id) & Episode::is_aio_failover_clone.eq(false))
            .first()
            .await?;
        let is_new = existing.is_none();

        let mut info = Map::new();
        info.insert(
            "plot".into(),
            string(tmdb_episode, "overview")
                .or_else(|| string(tvmaze_episode, "summary"))
                .or_else(|| recording.description.clone())
                .or_else(|| string(tmdb, "overview"))
                .or_else(|| self.recorded_note(recording, source.channel.as_ref()))
                .map_or(Value::Null, Value::String),
        );
        info.insert(
            "release_date".into(),
            json!(
                string(tmdb_episode, "air_date")
                    .or_else(|| string(tvmaze_episode, "airdate"))
                    .or_else(|| recording.programme_start.map(|at| self.date_string(at)))
            ),
        );
        info.insert("duration_secs".into(), json!(recording.duration_seconds));
        if let Some(duration) = duration_info(recording).remove("duration") {
            info.insert("duration".into(), duration);
        }
        // A generated backdrop is 16:9 like an episode still, so it fits episode rows better
        info.insert(
            "movie_image".into(),
            json!(
                string(tmdb_episode, "still_url")
                    .or_else(|| string(tvmaze_episode, "image"))
                    .or_else(|| string(tmdb, "poster_url"))
                    .or_else(|| generated.as_ref().map(|art| art.backdrop.clone()))
                    .or_else(|| source_logo.clone())
            ),
        );
        // The episode's own id only: its show's would name another title (#2000)
        info.insert("tmdb_id".into(), field(tmdb_episode, "id"));
        info.insert("season".into(), json!(season_number));
        let has_provider_episode = tmdb_episode.is_some() || tvmaze_episode.is_some();
        let stand_ins: Vec<&str> = [
            (
                "plot",
                !has_provider_episode && (recording.description.is_some() || !is_set(tmdb, "overview")),
            ),
            (
                "movie_image",
                !is_set(tmdb_episode, "still_url") && !is_set(tvmaze_episode, "image") && !is_set(tmdb, "poster_url"),
            ),
        ]
        .into_iter()
        .filter_map(|(field, marked)| marked.then_some(field))
        .collect();
        let info = fallback::mark(info, &stand_ins, &Map::new());
        // get_series_info reads the episode's own plot column over info['plot']
        let plot = info.get("plot").filter(|plot| !plot.is_null()).map(json::to_string);
        let title = self.episode_title(recording);

        let now = app_time::now(self.timezone);
        let episode_id = match existing {
            Some(episode) => {
                Episode::query()
                    .filter(Episode::id.eq(episode.id))
                    .update_values(
                        Values::new()
                            .set("title", title)
                            .set("url", stream_url)
                            .set("info", Value::Object(info))
                            .set("plot", plot)
                            .set("updated_at", now),
                    )
                    .await?;
                episode.id
            }
            None => {
                let episode = create!(Episode {
                    user_id: Some(user_id),
                    playlist_id: playlist_id,
                    series_id: Some(series.id),
                    season_id: season.id,
                    season: Some(season_number as i32),
                    episode_num: Some(episode_number as i32),
                    container_extension: Some(container),
                    enabled: true,
                    source_episode_id: None::<i64>,
                    import_batch_no: "dvr",
                    dvr_recording_id: Some(recording.id),
                    title: Some(title),
                    url: Some(stream_url),
                    info: Some(Value::Object(info)),
                    plot: plot,
                    created_at: Some(now),
                    updated_at: Some(now),
                    ..
                })
                .await?;
                episode.id
            }
        };

        // A new episode moves the series up "Recently Updated" rows
        if is_new {
            Series::query()
                .filter(Series::id.eq(series.id))
                .update_values(Values::new().set("last_modified", now).set("updated_at", now))
                .await?;
        }

        // Keep episode_count accurate so players show the season correctly
        let count = Episode::query()
            .filter(Episode::season_id.eq(season.id) & Episode::is_aio_failover_clone.eq(false))
            .count()
            .await?;
        if season.episode_count != Some(count as i32) {
            Season::query()
                .filter(Season::id.eq(season.id))
                .update_values(Values::new().set("episode_count", count as i32).set("updated_at", now))
                .await?;
        }

        tracing::info!(
            series = series_name,
            season = season_number,
            episode = episode_number,
            playlist_id,
            "DvrVodIntegration: {} episode {episode_id} for recording {}",
            if is_new { "created" } else { "updated" },
            recording.id
        );
        Ok(())
    }

    /// `resolveEpisodeNumber()`: the stored `episode_num`'s episode, else the air date's MMDD.
    fn resolve_episode_number(&self, recording: &Recording) -> i64 {
        let raw = recording
            .epg_programme_data
            .as_ref()
            .and_then(|data| data.get("episode_num"))
            .filter(|raw| json::truthy(raw))
            .map(json::to_string);
        if let Some(episode) = raw.and_then(|raw| normalize::from_raw(&raw).1) {
            return episode;
        }
        // `deriveDateEpisodeNumber()`: Apr 21 is 421, Dec 3 is 1203
        let date = recording
            .programme_start
            .unwrap_or(recording.scheduled_start)
            .to_zoned_datetime(self.timezone.clone());
        i64::from(date.month()) * 100 + i64::from(date.day())
    }

    /// `buildEpisodeTitle()`: "S01E03 - Subtitle" with both numbers, "E03 - Subtitle" with the
    /// episode alone, else the subtitle (or title) with the recording date when no provider
    /// matched.
    fn episode_title(&self, recording: &Recording) -> String {
        let label = strip_unicode_decorations(recording.subtitle.as_deref().unwrap_or(&recording.title));
        match (recording.season, recording.episode) {
            (Some(season), Some(episode)) => format!("S{season:02}E{episode:02} - {label}"),
            (None, Some(episode)) => format!("E{episode:02} - {label}"),
            _ => {
                let has_metadata = matches!(&recording.metadata, Some(Value::Object(metadata))
                    if ["tmdb", "tvmaze"].iter().any(|key| metadata.get(*key).is_some_and(json::truthy)));
                if has_metadata {
                    label
                } else {
                    format!("{label} ({})", self.recording_date(recording))
                }
            }
        }
    }

    /// `formatRecordingDate()`: "Apr 21, 2026", from the programme's start (else the scheduled one).
    fn recording_date(&self, recording: &Recording) -> String {
        recording
            .programme_start
            .unwrap_or(recording.scheduled_start)
            .to_zoned_datetime(self.timezone.clone())
            .strftime("%b %-d, %Y")
            .to_string()
    }

    /// `->toDateString()` in the app timezone.
    fn date_string(&self, at: laravel::time::Timestamp) -> String {
        at.to_zoned_datetime(self.timezone.clone())
            .strftime("%Y-%m-%d")
            .to_string()
    }

    /// `DvrRecording::recordedNote()`: "Recorded Thu, Nov 12, 2026 7:00 PM on ESPN+ 58." in the
    /// app timezone and locale, as the synopsis when nothing better exists.
    fn recorded_note(&self, recording: &Recording, channel: Option<&Channel>) -> Option<String> {
        let recorded_at = recording
            .programme_start
            .or(recording.actual_start)
            .unwrap_or(recording.scheduled_start);
        let date = carbon::iso_llll(
            &recorded_at.to_zoned_datetime(self.timezone.clone()),
            &laravel::config().app.locale,
        );
        let channel_name = channel.and_then(|channel| channel.title.clone().or_else(|| channel.name.clone()));
        Some(match channel_name {
            Some(channel_name) => lang::get!("Recorded :date on :channel.", date = date, channel = channel_name),
            None => lang::get!("Recorded :date.", date = date),
        })
    }

    /// `generatedArtwork()`: the generated poster and backdrop for a logo URL, with the logo as
    /// the title logo when it can be fetched. `None` without a valid logo URL.
    async fn generated_artwork(&mut self, source_logo: Option<&str>) -> Option<Generated> {
        let logo = source_logo.filter(|logo| !strings::falsy(logo) && php_url::is_valid(logo))?;
        Some(Generated {
            poster: artwork::url(artwork::POSTER, logo),
            backdrop: artwork::url(artwork::BACKDROP, logo),
            // A logo that can't be fetched would only show as a broken image
            clearlogo: self.logos.has_usable_logo(logo).await.then(|| logo.to_string()),
        })
    }

    /// `seriesArtworkAttributes()`: generated cover and backdrop (or the logo as the cover)
    /// and the title logo, all marked as stand-ins in the series metadata.
    async fn series_artwork(&mut self, source_logo: &str, metadata: Option<Map<String, Value>>) -> SeriesArtwork {
        let generated = self.generated_artwork(Some(source_logo)).await;
        let mut attributes = Map::new();
        match &generated {
            Some(art) => {
                attributes.insert("cover".into(), json!(art.poster));
                attributes.insert("backdrop_path".into(), json!([art.backdrop]));
            }
            None => {
                attributes.insert("cover".into(), json!(source_logo));
            }
        }
        let mut metadata = metadata.unwrap_or_default();
        if let Some(clearlogo) = generated.as_ref().and_then(|art| art.clearlogo.clone()) {
            metadata.insert("clearlogo".into(), json!(clearlogo));
        }
        SeriesArtwork {
            cover: attributes.get("cover").map(json::to_string),
            backdrop_path: attributes.get("backdrop_path").cloned(),
            metadata: fallback::mark(metadata, &["cover", "backdrop_path", "clearlogo"], &attributes),
        }
    }

    /// `resolveSourceChannelLogo()`: the recorded channel's logo the app would show, else the
    /// next one that can be fetched; local and own-server logos are taken as they are.
    async fn source_channel_logo(&mut self, channel: Option<&Channel>) -> laravel::Result<Option<String>> {
        let Some(channel) = channel else {
            return Ok(None);
        };
        let candidates = channel_logo_candidates(channel).await?;
        let root = url::console_root();
        for logo in &candidates {
            let is_remote = php_url::is_valid(logo) && !logo.starts_with(&root);
            if !is_remote || self.logos.has_usable_logo(logo).await {
                return Ok(Some(logo.clone()));
            }
        }
        Ok(candidates.into_iter().next())
    }

    /// `tmdbTitleLogo()`: the match's title logo from its details, when TMDB is configured.
    async fn tmdb_title_logo(&self, tmdb_id: i64, kind: &str) -> Option<String> {
        let tmdb = self.tmdb.as_ref()?;
        let details = if kind == "tv" {
            tmdb.tv_details(tmdb_id).await
        } else {
            tmdb.movie_details(tmdb_id).await
        }?;
        details
            .get("logo_url")
            .filter(|logo| json::filled(logo))
            .map(json::to_string)
    }

    /// `applySeriesTitleLogo()`: the TMDB title logo on a series that just got its match,
    /// unless it already has a real one.
    async fn apply_series_title_logo(&self, series: &Series, tmdb_id: i64) -> laravel::Result<()> {
        let metadata = object_of(series.metadata.as_ref());
        if !fallback::replaceable(&metadata, "clearlogo") {
            return Ok(());
        }
        let Some(logo) = self.tmdb_title_logo(tmdb_id, "tv").await else {
            return Ok(());
        };
        let mut metadata = metadata;
        metadata.insert("clearlogo".into(), json!(logo));
        let metadata = fallback::release(metadata, &["clearlogo"]);
        Series::query()
            .filter(Series::id.eq(series.id))
            .update_values(
                Values::new()
                    .set("metadata", Value::Object(metadata))
                    .set("updated_at", app_time::now(self.timezone)),
            )
            .await?;
        Ok(())
    }

    /// `findOrCreateSeries()`: the playlist's DVR series by TMDB id, then TVMaze id, then name
    /// (case aside), upgraded when metadata arrived since; else a new one.
    #[allow(clippy::too_many_arguments)]
    async fn find_or_create_series(
        &mut self,
        name: &str,
        playlist_id: i64,
        user_id: i64,
        category_id: i64,
        tmdb: Option<&Map<String, Value>>,
        tvmaze: Option<&Map<String, Value>>,
        source_logo: Option<&str>,
    ) -> laravel::Result<Series> {
        let has_tmdb = tmdb.is_some_and(|tmdb| !tmdb.is_empty());
        let has_tvmaze = tvmaze.is_some_and(|tvmaze| !tvmaze.is_empty());
        // A match without a poster still gets generated art, marked as stand-ins
        let provider_poster = if has_tmdb {
            string(tmdb, "poster_url")
        } else {
            string(tvmaze, "poster_url")
        };
        let stand_ins = match source_logo {
            Some(logo) if (has_tmdb || has_tvmaze) && provider_poster.as_deref().is_none_or(strings::falsy) => {
                Some(self.series_artwork(logo, None).await)
            }
            _ => None,
        };

        let mut attributes = SeriesAttributes::default();
        if has_tmdb {
            attributes.cover = string(tmdb, "poster_url")
                .or_else(|| stand_ins.as_ref().and_then(|art| art.cover.clone()))
                .or_else(|| source_logo.map(str::to_string));
            // Clients show the backdrop on the home screen, so it is stored right away
            attributes.backdrop_path = match string(tmdb, "backdrop_url").filter(|url| !strings::falsy(url)) {
                Some(backdrop) => Some(json!([backdrop])),
                None => stand_ins.as_ref().and_then(|art| art.backdrop_path.clone()),
            };
            attributes.plot = string(tmdb, "overview");
            attributes.release_date = string(tmdb, "first_air_date").or_else(|| string(tmdb, "release_date"));
            let mut metadata = tmdb.cloned().unwrap_or_default();
            metadata.extend(stand_ins.as_ref().map(|art| art.metadata.clone()).unwrap_or_default());
            let released: &[&str] = if is_filled(tmdb, "backdrop_url") {
                &["backdrop_path"]
            } else {
                &[]
            };
            attributes.metadata = Some(fallback::release(metadata, released));
            attributes.tmdb_id = tmdb
                .and_then(|tmdb| tmdb.get("id"))
                .filter(|id| json::truthy(id))
                .map(json::to_string);
        } else if has_tvmaze {
            attributes.cover = string(tvmaze, "poster_url")
                .or_else(|| stand_ins.as_ref().and_then(|art| art.cover.clone()))
                .or_else(|| source_logo.map(str::to_string));
            attributes.backdrop_path = stand_ins.as_ref().and_then(|art| art.backdrop_path.clone());
            attributes.plot = string(tvmaze, "overview");
            attributes.release_date = string(tvmaze, "premiered");
            // Kept under its own key, so a later TMDB match merges in beside it
            let mut metadata = Map::new();
            metadata.insert("tvmaze".into(), Value::Object(tvmaze.cloned().unwrap_or_default()));
            metadata.extend(stand_ins.as_ref().map(|art| art.metadata.clone()).unwrap_or_default());
            attributes.metadata = Some(metadata);
        } else if let Some(logo) = source_logo {
            let art = self.series_artwork(logo, None).await;
            attributes.cover = art.cover;
            attributes.backdrop_path = art.backdrop_path;
            attributes.metadata = Some(art.metadata);
        }

        // The TMDB id is stable across renames, then the TVMaze id, then the name
        let tmdb_id = tmdb
            .and_then(|tmdb| tmdb.get("id"))
            .filter(|id| json::truthy(id))
            .map(json::to_string);
        let tvmaze_id = tvmaze
            .and_then(|tvmaze| tvmaze.get("id"))
            .filter(|id| json::truthy(id))
            .map(json::int);
        let dvr_series =
            || Series::query().filter(Series::playlist_id.eq(playlist_id) & Series::source_series_id.is_null());
        let mut series = None;
        if let Some(tmdb_id) = &tmdb_id {
            series = dvr_series().filter(Series::tmdb_id.eq(tmdb_id.clone())).first().await?;
        }
        if series.is_none()
            && let Some(tvmaze_id) = tvmaze_id
        {
            series = dvr_series()
                .filter(col("metadata->tvmaze->id").eq(tvmaze_id))
                .first()
                .await?;
        }
        if series.is_none() {
            // Raw: the builder has no column functions, and PHP matches on `LOWER(TRIM(name))`
            series = dvr_series()
                .filter(
                    laravel::db::expr(laravel::db::raw!("LOWER(TRIM(name))")).eq(strings::trim(name).to_lowercase()),
                )
                .first()
                .await?;
        }

        let now = app_time::now(self.timezone);
        let Some(series) = series else {
            let series = create!(Series {
                playlist_id: Some(playlist_id),
                source_series_id: None::<i64>,
                name: Some(name.to_string()),
                user_id: Some(user_id),
                category_id: Some(category_id),
                enabled: Some(true),
                import_batch_no: Some("dvr".to_string()),
                cover: attributes.cover,
                backdrop_path: attributes.backdrop_path,
                plot: attributes.plot,
                release_date: attributes.release_date,
                metadata: attributes.metadata.map(Value::Object),
                tmdb_id: attributes.tmdb_id,
                created_at: Some(now),
                updated_at: Some(now),
                ..
            })
            .await?;
            if let Some(tmdb_id) = &tmdb_id {
                self.apply_series_title_logo(&series, json::int(&json!(tmdb_id)))
                    .await?;
            }
            return refreshed(series.id).await;
        };

        let has_series_tmdb = series.tmdb_id.as_deref().is_some_and(|id| !strings::falsy(id));
        let metadata = object_of(series.metadata.as_ref());
        if has_tmdb && !has_series_tmdb {
            // TMDB data arrived for a series that had none
            let backdrop_value = series.backdrop_path.clone();
            let replaces_backdrop = is_filled(tmdb, "backdrop_url")
                && fallback::replaceable_value(&metadata, "backdrop_path", backdrop_value.as_ref());
            let tmdb_map = tmdb.cloned().unwrap_or_default();
            let mut values = Values::new()
                .set("cover", string(tmdb, "poster_url").or(series.cover.clone()))
                .set("plot", string(tmdb, "overview").or(series.plot.clone()))
                .set(
                    "release_date",
                    string(tmdb, "first_air_date")
                        .or_else(|| string(tmdb, "release_date"))
                        .or(series.release_date.clone()),
                )
                .set(
                    "metadata",
                    Value::Object(upgraded_series_metadata(&metadata, &tmdb_map, replaces_backdrop)),
                )
                // The canonical TMDB name
                .set("name", name.to_string())
                .set("updated_at", now);
            if replaces_backdrop {
                values = values.set("backdrop_path", json!([string(tmdb, "backdrop_url")]));
            }
            if let Some(tmdb_id) = &tmdb_id {
                values = values.set("tmdb_id", tmdb_id.clone());
            }
            Series::query()
                .filter(Series::id.eq(series.id))
                .update_values(values)
                .await?;
            if let Some(tmdb_id) = &tmdb_id {
                let series = refreshed(series.id).await?;
                self.apply_series_title_logo(&series, json::int(&json!(tmdb_id)))
                    .await?;
            }
        } else if has_tvmaze && !has_series_tmdb {
            // TVMaze data for a series without a TMDB identity: its name and blob, so re-runs
            // match on its id
            let tvmaze_map = tvmaze.cloned().unwrap_or_default();
            let mut metadata = metadata;
            let mut values = Values::new();
            let mut changed = false;
            let existing_tvmaze_id = metadata.get("tvmaze").and_then(|blob| blob.get("id")).cloned();
            if existing_tvmaze_id.as_ref() != tvmaze_map.get("id") {
                metadata.insert("tvmaze".into(), Value::Object(tvmaze_map.clone()));
                changed = true;
            }
            let mut name_value = series.name.clone();
            if let Some(tvmaze_name) = string(tvmaze, "name").filter(|name| !strings::falsy(name))
                && series.name.as_deref() != Some(tvmaze_name.as_str())
            {
                name_value = Some(tvmaze_name);
                changed = true;
            }
            let mut cover = series.cover.clone();
            if fallback::replaceable_value(
                &metadata,
                "cover",
                series.cover.as_ref().map(|cover| json!(cover)).as_ref(),
            ) {
                cover = string(tvmaze, "poster_url")
                    .or(series.cover.clone())
                    .or_else(|| source_logo.map(str::to_string));
                if is_filled(tvmaze, "poster_url") {
                    metadata = fallback::release(metadata, &["cover"]);
                }
                changed = true;
            }
            let mut plot = series.plot.clone();
            if plot.as_deref().is_none_or(strings::falsy) {
                plot = string(tvmaze, "overview").or(plot);
                changed = true;
            }
            let mut release_date = series.release_date.clone();
            if release_date.as_deref().is_none_or(strings::falsy) {
                release_date = string(tvmaze, "premiered").or(release_date);
                changed = true;
            }
            if changed {
                values = values
                    .set("metadata", Value::Object(metadata))
                    .set("name", name_value)
                    .set("cover", cover)
                    .set("plot", plot)
                    .set("release_date", release_date)
                    .set("updated_at", now);
                Series::query()
                    .filter(Series::id.eq(series.id))
                    .update_values(values)
                    .await?;
            }
        } else if let Some(logo) = source_logo
            && series
                .cover
                .as_deref()
                .is_none_or(|cover| strings::falsy(cover) || cover == logo)
        {
            // Backfill artwork when the series has no cover, or only the bare channel logo
            let art = self.series_artwork(logo, Some(metadata)).await;
            let mut values = Values::new()
                .set("cover", art.cover)
                .set("metadata", Value::Object(art.metadata))
                .set("updated_at", now);
            if let Some(backdrop) = art.backdrop_path {
                values = values.set("backdrop_path", backdrop);
            }
            Series::query()
                .filter(Series::id.eq(series.id))
                .update_values(values)
                .await?;
        }
        refreshed(series.id).await
    }

    /// `findOrCreateSeason()`, its poster backfilled from TMDB when it has none.
    async fn find_or_create_season(
        &self,
        series: &Series,
        season_number: i64,
        playlist_id: i64,
        user_id: i64,
        category_id: i64,
    ) -> laravel::Result<Season> {
        let now = app_time::now(self.timezone);
        let season = Season::first_or_create(
            Season::series_id.eq(series.id) & Season::season_number.eq(season_number as i32),
            create!(Season {
                series_id: Some(series.id),
                season_number: Some(season_number as i32),
                playlist_id: playlist_id,
                user_id: Some(user_id),
                category_id: Some(category_id),
                name: format!("Season {season_number:02}"),
                source_season_id: None::<i64>,
                import_batch_no: "dvr",
                created_at: Some(now),
                updated_at: Some(now),
                ..
            }),
        )
        .await?;

        let series_tmdb_id = series
            .tmdb_id
            .as_deref()
            .filter(|id| !strings::falsy(id))
            .map(crate::support::numbers::int);
        if season.cover.as_deref().is_none_or(strings::falsy)
            && let (Some(tmdb_id), Some(tmdb)) = (series_tmdb_id, self.tmdb.as_ref())
            && let Some(details) = tmdb.season_details(tmdb_id, season_number).await
            && details.get("poster_url").is_some_and(json::truthy)
        {
            let cover_big = details
                .get("poster_path")
                .filter(|path| json::truthy(path))
                .map(|path| format!("https://image.tmdb.org/t/p/original{}", json::to_string(path)));
            Season::query()
                .filter(Season::id.eq(season.id))
                .update_values(
                    Values::new()
                        .set("cover", details.get("poster_url").map(json::to_string))
                        .set("cover_big", cover_big)
                        .set("updated_at", now),
                )
                .await?;
            return Season::query()
                .find(season.id)
                .await?
                .ok_or_else(|| laravel::Error::msg("season vanished"));
        }
        Ok(season)
    }
}

/// Generated art for a logo.
struct Generated {
    poster: String,
    backdrop: String,
    clearlogo: Option<String>,
}

/// `seriesArtworkAttributes()`'s result.
struct SeriesArtwork {
    cover: Option<String>,
    backdrop_path: Option<Value>,
    metadata: Map<String, Value>,
}

/// A new series' columns from its metadata.
#[derive(Default)]
struct SeriesAttributes {
    cover: Option<String>,
    backdrop_path: Option<Value>,
    plot: Option<String>,
    release_date: Option<String>,
    metadata: Option<Map<String, Value>>,
    tmdb_id: Option<String>,
}

async fn refreshed(id: i64) -> laravel::Result<Series> {
    Series::query()
        .find(id)
        .await?
        .ok_or_else(|| laravel::Error::msg(format!("No query results for model [App\\Models\\Series] {id}")))
}

/// `upgradedSeriesMetadata()`: the TMDB blob, keeping the stand-in bookkeeping for art the
/// match didn't replace; a matched poster drops the channel-logo title logo too.
fn upgraded_series_metadata(
    metadata: &Map<String, Value>,
    tmdb: &Map<String, Value>,
    replaced_backdrop: bool,
) -> Map<String, Value> {
    let mut kept: Map<String, Value> = metadata
        .iter()
        .filter(|(key, _)| matches!(key.as_str(), "clearlogo" | "dvr_fallback"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let has_poster = tmdb.get("poster_url").is_some_and(json::truthy);
    if has_poster && fallback::is_fallback(&kept, "clearlogo") {
        kept.shift_remove("clearlogo");
    }
    let mut merged = tmdb.clone();
    merged.extend(kept);
    let released: Vec<&str> = [
        ("cover", has_poster),
        ("backdrop_path", replaced_backdrop),
        ("clearlogo", has_poster),
    ]
    .into_iter()
    .filter_map(|(field, released)| released.then_some(field))
    .collect();
    fallback::release(merged, &released)
}

/// `buildStreamUrl()`: `/dvr/signed/{uuid}.{ext}?signature=...`, signed for this recording
/// rather than carrying the owner's credentials, on `DVR_STREAM_BASE_URL` (a proxy reaching
/// the editor by its Docker hostname) or the app URL.
pub fn stream_url(recording: &Recording, setting: &Setting) -> String {
    signed_stream_url(recording, &container_extension(setting))
}

/// [`stream_url`] for a container format.
fn signed_stream_url(recording: &Recording, format: &str) -> String {
    let path = url::signed_relative(&format!("/dvr/signed/{}.{format}", recording.uuid));
    match crate::config::editor()
        .dvr_stream_base_url
        .filter(|base| !strings::falsy(base))
    {
        Some(base) => format!("{}{path}", base.trim_end_matches('/')),
        None => format!("{}{path}", url::console_root()),
    }
}

/// `refreshStreamUrls()`: the playlist's DVR VOD channels and episodes pointed at their
/// recordings' signed URLs again, after its default login changed. `now` is the editor's
/// `freshTimestamp()`.
pub async fn refresh_stream_urls(playlist_id: i64, now: laravel::time::Timestamp) -> laravel::Result<()> {
    let channels: Vec<Channel> = Channel::query()
        .filter(Channel::playlist_id.eq(playlist_id) & Channel::dvr_recording_id.is_not_null())
        .get()
        .await?;
    for channel in channels {
        if let Some(url) = recording_stream_url(channel.dvr_recording_id).await? {
            Channel::query()
                .filter(Channel::id.eq(channel.id))
                .update_values(Values::new().set("url", url).set("updated_at", now))
                .await?;
        }
    }
    let episodes: Vec<Episode> = Episode::query()
        .filter(Episode::playlist_id.eq(playlist_id) & Episode::dvr_recording_id.is_not_null())
        .get()
        .await?;
    for episode in episodes {
        if let Some(url) = recording_stream_url(episode.dvr_recording_id).await? {
            Episode::query()
                .filter(Episode::id.eq(episode.id))
                .update_values(Values::new().set("url", url).set("updated_at", now))
                .await?;
        }
    }
    Ok(())
}

/// A recording's [`stream_url`], when the recording is still there (its setting may not be,
/// which streams as TS).
async fn recording_stream_url(recording_id: Option<i64>) -> laravel::Result<Option<String>> {
    let Some(recording_id) = recording_id else {
        return Ok(None);
    };
    let Some(recording) = Recording::query().find(recording_id).await? else {
        return Ok(None);
    };
    let setting = Setting::query().find(recording.dvr_setting_id).await?;
    let format = setting
        .and_then(|setting| setting.dvr_output_format)
        .unwrap_or_else(|| "ts".into());
    Ok(Some(signed_stream_url(&recording, &format)))
}

/// `$setting->dvr_output_format ?? 'ts'`
fn container_extension(setting: &Setting) -> String {
    setting.dvr_output_format.clone().unwrap_or_else(|| "ts".into())
}

/// `durationInfo()`: `duration_secs` and an `HH:MM:SS` `duration`, when the length is known.
fn duration_info(recording: &Recording) -> Map<String, Value> {
    let seconds = i64::from(recording.duration_seconds.unwrap_or_default());
    let mut info = Map::new();
    if seconds > 0 {
        info.insert("duration_secs".into(), json!(seconds));
        info.insert(
            "duration".into(),
            json!(format!(
                "{:02}:{:02}:{:02}",
                seconds / 3600,
                seconds % 3600 / 60,
                seconds % 60
            )),
        );
    }
    info
}

/// `stripUnicodeDecorations()`: characters outside Latin (superscripts, emoji) removed and
/// whitespace collapsed.
fn strip_unicode_decorations(title: &str) -> String {
    static DECORATIONS: LazyLock<Pattern> =
        LazyLock::new(|| Pattern::compile(r"/[^\x{0000}-\x{024F}\s]/u").expect("valid pattern"));
    static SPACES: LazyLock<Pattern> = LazyLock::new(|| Pattern::compile(r"/\s{2,}/").expect("valid pattern"));
    let stripped = DECORATIONS.replace_all(title, "").unwrap_or_else(|| title.to_string());
    strings::trim(&SPACES.replace_all(&stripped, " ").unwrap_or_default()).to_string()
}

/// A JSON column as an array (`?? []`).
fn object_of(value: Option<&Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    }
}

/// `$bag[$key]` (null when the bag or key is missing).
fn field(bag: Option<&Map<String, Value>>, key: &str) -> Value {
    bag.and_then(|bag| bag.get(key)).cloned().unwrap_or(Value::Null)
}

/// `$bag[$key] ?? null` as text.
fn string(bag: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    bag.and_then(|bag| bag.get(key))
        .filter(|value| !value.is_null())
        .map(json::to_string)
}

/// `isset($bag[$key])`
fn is_set(bag: Option<&Map<String, Value>>, key: &str) -> bool {
    bag.and_then(|bag| bag.get(key)).is_some_and(|value| !value.is_null())
}

/// `! empty($bag[$key])`
fn is_filled(bag: Option<&Map<String, Value>>, key: &str) -> bool {
    bag.and_then(|bag| bag.get(key)).is_some_and(json::truthy)
}

/// `findOrCreateDvrVodGroup()`: the playlist's "DVR Recordings" VOD group.
async fn find_or_create_dvr_vod_group(playlist_id: i64, user_id: i64, timezone: &TimeZone) -> laravel::Result<Group> {
    let now = app_time::now(timezone);
    Group::first_or_create(
        Group::playlist_id.eq(playlist_id)
            & Group::name_internal.eq(DVR_CATEGORY_NAME)
            & Group::kind.eq("vod")
            & Group::deleted_at.is_null(),
        create!(Group {
            playlist_id: Some(playlist_id),
            name_internal: Some(DVR_CATEGORY_NAME.to_string()),
            kind: Some("vod".to_string()),
            name: Some(DVR_CATEGORY_NAME.to_string()),
            user_id: Some(user_id),
            enabled: Some(true),
            custom: true,
            import_batch_no: Some("dvr".to_string()),
            created_at: Some(now),
            updated_at: Some(now),
            ..
        }),
    )
    .await
}

/// `findOrCreateDvrCategory()`: the playlist's "DVR Recordings" category.
async fn find_or_create_dvr_category(playlist_id: i64, user_id: i64, timezone: &TimeZone) -> laravel::Result<Category> {
    let now = app_time::now(timezone);
    Category::first_or_create(
        Category::playlist_id.eq(playlist_id) & Category::name_internal.eq(DVR_CATEGORY_NAME),
        create!(Category {
            playlist_id: Some(playlist_id),
            name_internal: Some(DVR_CATEGORY_NAME.to_string()),
            name: Some(DVR_CATEGORY_NAME.to_string()),
            user_id: Some(user_id),
            enabled: Some(true),
            created_at: Some(now),
            updated_at: Some(now),
            ..
        }),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_decorations() {
        assert_eq!(strip_unicode_decorations("News ᴸᶦᵛᵉ  Tonight"), "News Tonight");
    }

    #[test]
    fn keeps_stand_in_bookkeeping_on_upgrade() {
        let metadata = json!({"clearlogo": "logo.png", "dvr_fallback": ["cover", "clearlogo"], "tvmaze": {"id": 1}});
        let tmdb = json!({"id": 5, "poster_url": "p.jpg"});
        let upgraded = upgraded_series_metadata(metadata.as_object().unwrap(), tmdb.as_object().unwrap(), false);
        assert_eq!(Value::Object(upgraded), json!({"id": 5, "poster_url": "p.jpg"}));
    }
}
