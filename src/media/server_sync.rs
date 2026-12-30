//! `SyncMediaServer`, from its movie sync to the stale cleanup: every movie as a VOD channel,
//! every series with its seasons and episodes, then the rows the server no longer lists
//! removed. Emby and Jellyfin are read here, Plex in `plex`, mounted folders in `local` and
//! WebDAV servers in `webdav`; each hands the sync Emby-shaped items. `preflight` first tests
//! the connection and checks the selected libraries (an AIOStreams sync ends there, with its
//! manifest read). The editor sets the playlist up before handing off, and finishes the sync
//! (statuses, notifications, the follow-up jobs) from the result.
//!
//! The Emby/Jellyfin requests are `EmbyJellyfinService`'s (paged `/Items`, `/Users/{id}/Items/{id}`,
//! `/Shows/{id}/Seasons` and `/Shows/{id}/Episodes`, each tried twice a second apart), and
//! the rows are written as the job's Eloquent saves write them.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use laravel::db::col;
use laravel::model::{row, update};
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::Sha256;

mod client;
mod library;
mod lifecycle;
pub(crate) use lifecycle::{integration_playlist_id, proxy_base_url};
mod local;
mod plex;
mod preflight;
pub mod torrent;
mod webdav;

pub use client::{
    ConnectionTest, FormConnection, Login, authenticate_by_name, fetch_form_libraries, fetch_libraries, fetch_manifest,
    test_connection, test_form_connection,
};
pub use library::LibraryOptions;
pub use lifecycle::{finish, job_failed, start};
pub use plex::PlexLibraries;
pub use preflight::AioStreamsOptions;

use crate::media::tmdb::enrichment;
use crate::models::{Category, Episode, Group, MediaServerChannel, MediaServerSyncProgress, Season, Series};
use crate::support::{app_time, hash, json, numbers, strings};

/// `EmbyJellyfinService::LIBRARY_PAGE_SIZE`.
const LIBRARY_PAGE_SIZE: usize = 200;

const MOVIE_FIELDS: &str = "Genres,Path,MediaSources,Overview,CommunityRating,OfficialRating,ProductionYear,RunTimeTicks,People,OriginalTitle,PremiereDate,ProductionLocations,Studios,ProviderIds,DateCreated";
const SERIES_FIELDS: &str = "Genres,Overview,CommunityRating,OfficialRating,ProductionYear";
const SERIES_DETAIL_FIELDS: &str =
    "Genres,Overview,CommunityRating,OfficialRating,ProductionYear,People,ProviderIds,ExternalUrls,Studios";

/// The `info` / `metadata` key holding the genres the server last sent, which tell its own genre
/// from one TMDB or the user set since.
const SERVER_GENRE_KEY: &str = "media_server_genre";

/// What the editor queued: the integration's settings the sync reads, resolved by PHP.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub integration_id: i64,
    /// The integration's type: `emby`, `jellyfin`, `plex`, `local` or `webdav`.
    pub kind: String,
    pub playlist_id: i64,
    pub playlist_user_id: i64,
    /// The integration's owner (notified of missing libraries and AIOStreams connections).
    #[serde(default)]
    pub user_id: Option<i64>,
    /// Whether the owner's servers may be on private addresses.
    #[serde(default)]
    pub reach_private: bool,
    #[serde(default)]
    pub name: String,
    /// `usesUserLogin()`: the libraries are the user's views.
    #[serde(default)]
    pub uses_user_login: bool,
    /// `selected_library_ids ?? []`, checked against the server's libraries.
    #[serde(default)]
    pub selected_library_ids: Vec<Value>,
    /// `available_libraries ?? []`, which names the missing ones.
    #[serde(default)]
    pub available_libraries: Vec<Value>,
    /// AIOStreams: the manifest to connect to (there is no library to sync).
    #[serde(default)]
    pub aiostreams: Option<AioStreamsOptions>,
    /// The server's base URL (Emby, Jellyfin and Plex).
    #[serde(default)]
    pub base_url: String,
    /// `authHeaders()` (Plex: its token), as `[name, value]` pairs.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// `config('dev.media_server_request_timeout')`.
    #[serde(default)]
    pub request_timeout: i64,
    /// The signed-in user's id for a user-login integration (`userScopedParams()`).
    #[serde(default)]
    pub scoped_user_id: Option<String>,
    /// `server_user_id`, which `getUserId()` uses before looking for an admin.
    #[serde(default)]
    pub server_user_id: Option<String>,
    #[serde(default)]
    pub genre_handling: Option<String>,
    pub import_movies: bool,
    pub import_series: bool,
    /// `getImportLibraryIdsForType('movies')` (null: the whole server).
    #[serde(default)]
    pub movie_library_ids: Option<Vec<String>>,
    #[serde(default)]
    pub series_library_ids: Option<Vec<String>>,
    pub uses_local_path_config: bool,
    /// Plex: the selected sections, when the integration has a library selection.
    #[serde(default)]
    pub plex_libraries: Option<PlexLibraries>,
    /// Local and WebDAV: the library paths and how to scan them.
    #[serde(default)]
    pub library: Option<LibraryOptions>,
    pub batch_no: String,
    /// `ProxyFacade::getBaseUrl()` and `proxy.media_server_url_version`, for the signed
    /// proxy URLs (`MediaServerProxyController::generate*ProxyUrl()`).
    pub proxy_base_url: String,
    pub url_version: i64,
    /// The job's stats so far.
    #[serde(default)]
    pub stats: Stats,
    /// The moment to sync at (RFC 3339), standing in for `now()`. The app
    /// never sends it; the console command's options may.
    #[serde(default)]
    pub now: Option<String>,
}

/// `$this->stats`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Stats {
    pub movies_synced: i64,
    pub series_synced: i64,
    pub episodes_synced: i64,
    pub groups_created: i64,
    pub categories_created: i64,
    pub movies_removed: i64,
    pub series_removed: i64,
    pub episodes_removed: i64,
    pub seasons_removed: i64,
    pub groups_removed: i64,
    pub categories_removed: i64,
    pub errors: Vec<String>,
}

/// What the editor finishes the sync from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Outcome {
    pub stats: Stats,
    /// The integration or its playlist was deleted mid-sync.
    pub target_deleted: bool,
    /// The sync's fatal error (a library listing failed), as the job's catch block sees it.
    pub error: Option<String>,
    /// An existing channel was re-enabled (`ChannelObserver::updated()` queues the Plex DVR sync).
    pub enabled_changed: bool,
    /// An AIOStreams sync, finished once it connected (the editor has nothing left to do).
    pub connected: bool,
    /// The folders that couldn't be read, whose items the sync kept.
    #[serde(default)]
    pub unlisted: Vec<String>,
}

/// A folder a scan couldn't read.
struct UnlistedFolder {
    path: String,
    reason: String,
    /// It matters only while the library has files from it.
    only_if_held: bool,
}

/// Folders of local media or a WebDAV server a scan couldn't read. What they hold may still be
/// there, so the cleanup mustn't take it for gone.
#[derive(Default)]
struct Unlisted(Mutex<Vec<UnlistedFolder>>);

impl Unlisted {
    fn note(&self, path: &str, reason: impl Into<String>) {
        self.push(path, reason.into(), false);
    }

    /// Notes a folder that only counts while the library has files from it: a drive's own
    /// unreadable `lost+found`, or a library folder nothing was put in yet, doesn't.
    fn note_if_held(&self, path: &str, reason: impl Into<String>) {
        self.push(path, reason.into(), true);
    }

    fn push(&self, path: &str, reason: String, only_if_held: bool) {
        let mut noted = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // A TV folder is listed again for each of its shows
        if !noted.iter().any(|known| known.path == path) {
            noted.push(UnlistedFolder {
                path: path.to_owned(),
                reason,
                only_if_held,
            });
        }
    }

    fn take(&self) -> Vec<UnlistedFolder> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

struct Sync<'a> {
    options: &'a Options,
    timezone: &'a TimeZone,
    fixed_now: Option<Timestamp>,
    app_key: String,
    stats: Stats,
    failed_movies: i64,
    failed_series: i64,
    target_deleted: bool,
    enabled_changed: bool,
    connected: bool,
    user_id: Option<String>,
    /// The progress columns as last written (Eloquent only writes changed ones).
    progress: HashMap<&'static str, i32>,
    /// WebDAV's torrent-grouped series, from the series listing (`$torrentSeriesCache`).
    torrent_series: HashMap<String, webdav::TorrentSeries>,
    /// The folders that couldn't be read since `take_unlisted()`.
    unlisted: Unlisted,
    /// Every one of them that held back a cleanup, for the outcome.
    kept_folders: Vec<String>,
}

impl<'a> Sync<'a> {
    /// A run that only talks to the server (the UI's connection test and library listing).
    fn client(options: &'a Options, timezone: &'a TimeZone) -> Self {
        Sync {
            options,
            timezone,
            fixed_now: None,
            app_key: laravel::config().app.key.clone().unwrap_or_default(),
            stats: Stats::default(),
            failed_movies: 0,
            failed_series: 0,
            target_deleted: false,
            enabled_changed: false,
            connected: false,
            user_id: None,
            progress: HashMap::new(),
            torrent_series: HashMap::new(),
            unlisted: Unlisted::default(),
            kept_folders: Vec::new(),
        }
    }
}

/// The sync from the movies on.
pub async fn sync(options: &Options, timezone: &TimeZone) -> laravel::Result<Outcome> {
    let fixed_now = match &options.now {
        Some(now) => Some(
            now.parse::<Timestamp>()
                .map_err(|error| laravel::Error::msg(error.to_string()))?,
        ),
        None => None,
    };
    let mut run = Sync {
        options,
        timezone,
        fixed_now,
        app_key: laravel::config().app.key.clone().unwrap_or_default(),
        stats: options.stats.clone(),
        failed_movies: 0,
        failed_series: 0,
        target_deleted: false,
        enabled_changed: false,
        connected: false,
        user_id: None,
        progress: HashMap::new(),
        torrent_series: HashMap::new(),
        unlisted: Unlisted::default(),
        kept_folders: Vec::new(),
    };

    let error = match run.run().await {
        Ok(()) => None,
        Err(error) => {
            // The job's catch block: a deleted target ends quietly
            if run.target_was_deleted().await? {
                None
            } else {
                let message = error.to_string();
                run.stats.errors.push(message.clone());
                Some(message)
            }
        }
    };

    Ok(Outcome {
        stats: run.stats,
        target_deleted: run.target_deleted,
        error,
        enabled_changed: run.enabled_changed,
        connected: run.connected,
        unlisted: run.kept_folders,
    })
}

impl Sync<'_> {
    async fn run(&mut self) -> laravel::Result<()> {
        if let preflight::Checked::Connected = self.preflight().await? {
            self.connected = true;
            return Ok(());
        }
        if self.options.import_movies {
            self.sync_movies().await?;
            if self.target_deleted {
                return Ok(());
            }
            self.set_progress("progress", 50).await?;
        }
        if self.options.import_series {
            self.sync_series().await?;
            if self.target_deleted {
                return Ok(());
            }
        }
        self.cleanup_stale_records().await
    }

    /// `now()`, as the editor writes it into a `timestamp(0)` column.
    fn stamp(&self) -> Timestamp {
        let now = self.fixed_now.unwrap_or_else(app_time::instant);
        app_time::to_second(app_time::wall_clock(now, self.timezone))
    }

    /// `date('Y')` in the editor's timezone (the torrent name parser's year bound).
    fn current_year(&self) -> i64 {
        let now = self.fixed_now.unwrap_or_else(app_time::instant);
        i64::from(now.to_zoned_datetime(self.timezone.clone()).year())
    }

    /// `syncTargetWasDeleted()`.
    async fn target_was_deleted(&mut self) -> laravel::Result<bool> {
        if !self.target_deleted {
            let playlist: Option<i64> = laravel::db::table("playlists")
                .filter(col("id").eq(self.options.playlist_id))
                .value("id")
                .await?;
            let integration = MediaServerSyncProgress::query()
                .filter(MediaServerSyncProgress::id.eq(self.options.integration_id))
                .first()
                .await?;
            self.target_deleted = playlist.is_none() || integration.is_none();
        }
        Ok(self.target_deleted)
    }

    /// `$integration->update([...])` for the progress columns: only changed values are written.
    async fn set_progress(&mut self, column: &'static str, value: i32) -> laravel::Result<()> {
        self.set_progresses(&[(column, value)]).await
    }

    async fn set_progresses(&mut self, values: &[(&'static str, i32)]) -> laravel::Result<()> {
        let stamp = self.stamp();
        for (column, value) in values {
            if self.progress.get(column) == Some(value) {
                continue;
            }
            self.progress.insert(column, *value);
            let row =
                MediaServerSyncProgress::query().filter(MediaServerSyncProgress::id.eq(self.options.integration_id));
            let value = Some(*value);
            match *column {
                "progress" => {
                    update!(row {
                        progress: value,
                        updated_at: Some(stamp)
                    })
                    .await?
                }
                "movie_progress" => {
                    update!(row {
                        movie_progress: value,
                        updated_at: Some(stamp)
                    })
                    .await?
                }
                "series_progress" => {
                    update!(row {
                        series_progress: value,
                        updated_at: Some(stamp)
                    })
                    .await?
                }
                "total_movies" => {
                    update!(row {
                        total_movies: value,
                        updated_at: Some(stamp)
                    })
                    .await?
                }
                _ => {
                    update!(row {
                        total_series: value,
                        updated_at: Some(stamp)
                    })
                    .await?
                }
            };
        }
        Ok(())
    }

    // Movies

    /// `syncMovies()`.
    async fn sync_movies(&mut self) -> laravel::Result<()> {
        self.set_progress("movie_progress", 5).await?;

        let movies = match self.options.kind.as_str() {
            "plex" => self.plex_items("movie", "movies").await?,
            "local" => local::movies(self.library(), &self.unlisted),
            "webdav" => self.webdav_movies().await?,
            _ => {
                self.fetch_library_items(
                    &[
                        ("IncludeItemTypes", "Movie"),
                        ("Recursive", "true"),
                        ("Fields", MOVIE_FIELDS),
                        ("EnableImages", "true"),
                        ("ImageTypeLimit", "1"),
                    ],
                    self.options.movie_library_ids.clone(),
                    "movies",
                )
                .await?
            }
        };

        // What a folder that couldn't be read holds may still be there: no cleanup
        self.failed_movies += self.take_unlisted("channels").await?;

        let total = movies.len();
        tracing::info!(
            integration_id = self.options.integration_id,
            count = total,
            "SyncMediaServer: Fetched movies"
        );
        self.set_progresses(&[("total_movies", total as i32), ("movie_progress", 40)])
            .await?;

        for (index, movie) in movies.iter().enumerate() {
            if self.target_was_deleted().await? {
                return Ok(());
            }
            match self.sync_movie(movie).await {
                Ok(()) => {
                    self.stats.movies_synced += 1;
                    let fraction = if total > 0 {
                        (index + 1) as f64 / total as f64
                    } else {
                        1.0
                    };
                    self.set_progress("movie_progress", 40 + (fraction * 60.0) as i32)
                        .await?;
                }
                Err(error) => {
                    self.failed_movies += 1;
                    let name = json::to_string(movie.get("Name").unwrap_or(&Value::Null));
                    self.stats.errors.push(format!("Movie '{name}': {error}"));
                    tracing::warn!(movie = %name, %error, "SyncMediaServer: Failed to sync movie");
                }
            }
        }
        Ok(())
    }

    /// `syncMovie()`: the movie as a VOD channel, merged over an existing one.
    async fn sync_movie(&mut self, movie: &Value) -> laravel::Result<()> {
        let options = self.options;
        let item_id = json::to_string(movie.get("Id").unwrap_or(&Value::Null));
        let genres = self.extract_genres(movie);
        let container = self.container_extension(movie);

        let group = self.ensure_group(&genres[0]).await?;
        let has_genres = !list(movie.get("Genres")).is_empty();

        let stream_url = self.stream_url(&item_id, &container);
        let image_url = self.image_url(&item_id, "Primary");
        let backdrop_url = self.image_url(&item_id, "Backdrop");

        let runtime_seconds = ticks_to_seconds(movie.get("RunTimeTicks")).unwrap_or(0);
        let runtime_minutes = (runtime_seconds > 0).then_some(runtime_seconds / 60);
        let duration = (runtime_seconds > 0).then(|| gmdate_time(runtime_seconds));

        let provider_ids = movie.get("ProviderIds");
        let provider = |key: &str| {
            provider_ids
                .and_then(|ids| ids.get(key))
                .filter(|value| !value.is_null() && **value != json!(""))
        };
        let tmdb_id = provider("Tmdb").map(json::int).filter(|id| *id != 0);
        let tvdb_id = provider("Tvdb").map(json::int).filter(|id| *id != 0);
        let imdb_id = provider("Imdb").map(json::to_string).filter(|id| !strings::falsy(id));

        let people = list(movie.get("People"));
        let directors = names_of(&people, "Director");
        let actors: Vec<String> = names_of(&people, "Actor").into_iter().take(10).collect();
        let cast_list = self.cast_list(&people);
        let clear_logo = self.clear_logo(movie, &item_id);
        let studios = studio_list(movie.get("Studios"));

        let country = match movie.get("ProductionLocations") {
            Some(Value::Array(locations)) => locations.iter().map(json::to_string).collect::<Vec<_>>().join(", "),
            Some(other) => json::to_string(other),
            None => String::new(),
        };

        let name = movie.get("Name").cloned().unwrap_or(Value::Null);
        let mut sync_info = Map::new();
        sync_info.insert("media_server_id".into(), json!(item_id));
        sync_info.insert("media_server_type".into(), json!(options.kind));
        sync_info.insert("name".into(), name.clone());
        sync_info.insert("o_name".into(), coalesce(movie.get("OriginalTitle"), &name));
        sync_info.insert("cover_big".into(), json!(image_url));
        sync_info.insert("movie_image".into(), json!(image_url));
        sync_info.insert("release_date".into(), release_date(movie.get("PremiereDate")));
        sync_info.insert("plot".into(), coalesce(movie.get("Overview"), &json!("")));
        sync_info.insert("description".into(), coalesce(movie.get("Overview"), &json!("")));
        sync_info.insert("director".into(), json!(directors.join(", ")));
        sync_info.insert("actors".into(), json!(actors.join(", ")));
        sync_info.insert("cast".into(), json!(actors.join(", ")));
        sync_info.insert("genre".into(), json!(genres.join(", ")));
        sync_info.insert(
            "duration_secs".into(),
            if runtime_seconds > 0 {
                json!(runtime_seconds)
            } else {
                Value::Null
            },
        );
        sync_info.insert("duration".into(), json!(duration));
        sync_info.insert("episode_run_time".into(), json!(runtime_minutes));
        // `$backdropUrl ? [$backdropUrl] : []` (local media has no images)
        sync_info.insert(
            "backdrop_path".into(),
            if strings::falsy(&backdrop_url) {
                json!([])
            } else {
                json!([backdrop_url])
            },
        );
        sync_info.insert("youtube_trailer".into(), Value::Null);
        sync_info.insert("country".into(), json!(country));
        sync_info.insert(
            "mpaa_rating".into(),
            coalesce(movie.get("OfficialRating"), &Value::Null),
        );
        if !cast_list.is_empty() {
            sync_info.insert("cast_list".into(), Value::Array(cast_list));
        }
        if let Some(clear_logo) = clear_logo {
            sync_info.insert("clearlogo".into(), json!(clear_logo));
        }
        if !studios.is_empty() {
            sync_info.insert("studios".into(), Value::Array(studios));
        }

        let source_id = format!("media-server-{}-{item_id}", options.integration_id);
        let existing = MediaServerChannel::query()
            .filter(
                MediaServerChannel::playlist_id.eq(options.playlist_id)
                    & MediaServerChannel::source_id.eq(source_id.as_str())
                    & MediaServerChannel::is_aio_failover_clone.eq(false),
            )
            .first()
            .await?;

        // A TMDB-enriched movie, or one the user moved, keeps its genre and group
        let keeps_genre = match &existing {
            None => false,
            Some(channel) if options.uses_local_path_config => channel.last_metadata_fetch.is_some(),
            Some(channel) => {
                let info = as_object(channel.info.as_ref());
                let genre = info.get("genre").map(json::to_string);
                // Nor does the server's change move one into a merged group, which takes no channels
                !(has_genres && follows_server_genre(&info, genre.as_deref(), channel.group.as_deref()))
                    || (channel.group_id != Some(group.id) && self.group_is_merged(group.id).await?)
            }
        };
        if has_genres && !options.uses_local_path_config {
            sync_info.insert(SERVER_GENRE_KEY.into(), json!(genres.join(", ")));
        }

        let info = match &existing {
            None => sync_info,
            Some(channel) => {
                let existing_info = as_object(channel.info.as_ref());
                let mut info = existing_info.clone();
                for (key, value) in &sync_info {
                    if key == "genre"
                        && keeps_genre
                        && existing_info
                            .get(key)
                            .is_some_and(|existing| !existing.is_null() && existing != value)
                    {
                        continue;
                    }
                    // A filled value overwrites; an empty one only fills a key not set yet
                    let filled = !(value.is_null() || *value == json!("") || *value == json!([]));
                    if filled || info.get(key).is_none_or(Value::is_null) {
                        info.insert(key.clone(), value.clone());
                    }
                }
                let preferred: &[&str] = if existing_info.contains_key("related_tmdb") {
                    &enrichment::MEDIA_SERVER_PREFERRED_VOD_INFO_KEYS
                } else {
                    &[]
                };
                enrichment::preserve_on_provider_refresh(&existing_info, Some(info), preferred).unwrap_or_default()
            }
        };

        let keeps_group = existing.as_ref().is_some_and(|channel| {
            keeps_genre
                && channel
                    .group
                    .as_deref()
                    .is_some_and(|name| !name.is_empty() && name != "0")
                && channel.group.as_deref() != group.name.as_deref()
        });
        let (group_name, group_internal, group_id) = match (&existing, keeps_group) {
            (Some(channel), true) => (channel.group.clone(), channel.group_internal.clone(), channel.group_id),
            _ => (group.name.clone(), group.name.clone(), Some(group.id)),
        };

        // ChannelObserver::saving(): never into a merged group
        let group_changed = existing.as_ref().is_none_or(|channel| channel.group_id != group_id);
        if let Some(target) = group_id
            && group_changed
            && self.group_is_merged(target).await?
        {
            return Err(laravel::Error::msg(
                "Channels cannot be assigned to a merged group; assign them to one of its child groups instead.",
            ));
        }

        let year = movie
            .get("ProductionYear")
            .filter(|value| !value.is_null())
            .map(json::to_string);
        let rating = movie
            .get("CommunityRating")
            .filter(|value| !value.is_null())
            .map(json::to_string);
        let source_added_at = self.date_created(movie.get("DateCreated"));
        let stamp = self.stamp();

        match existing {
            None => {
                // ChannelObserver::creating(): the group's stream profile; AppServiceProvider's
                // Channel::creating(): an ordered uuid
                let stream_profile_id = self.group_stream_profile(group_id).await?;
                let last_metadata_fetch = (!options.uses_local_path_config).then_some(stamp);
                MediaServerChannel::insert(vec![row!(MediaServerChannel {
                    playlist_id: Some(options.playlist_id),
                    source_id: Some(source_id),
                    uuid: Some(laravel::str::uuid7().to_string()),
                    name: name.as_str().map(str::to_string),
                    title: name.as_str().map(str::to_string),
                    url: Some(stream_url),
                    logo: Some(image_url.clone()),
                    logo_internal: Some(image_url),
                    group: group_name,
                    group_internal: group_internal,
                    group_id: group_id,
                    stream_profile_id: stream_profile_id,
                    user_id: Some(options.playlist_user_id),
                    enabled: Some(true),
                    is_vod: Some(true),
                    container_extension: Some(container),
                    import_batch_no: Some(options.batch_no.clone()),
                    year: year,
                    rating: rating,
                    tmdb_id: tmdb_id.map(|id| id.to_string()),
                    tvdb_id: tvdb_id.map(|id| id.to_string()),
                    imdb_id: imdb_id,
                    source_added_at: source_added_at,
                    last_metadata_fetch: last_metadata_fetch,
                    info: Some(Value::Object(info)),
                    created_at: Some(stamp),
                    updated_at: Some(stamp),
                })])
                .await?;
            }
            Some(channel) => {
                if channel.enabled != Some(true) {
                    self.enabled_changed = true;
                }
                let last_metadata_fetch = if options.uses_local_path_config {
                    channel.last_metadata_fetch
                } else {
                    Some(stamp)
                };
                // An empty image URL (local media) keeps the stored logo
                let (logo, logo_internal) = if strings::falsy(&image_url) {
                    (channel.logo.clone(), channel.logo_internal.clone())
                } else {
                    (Some(image_url.clone()), Some(image_url))
                };
                update!(MediaServerChannel::query().filter(MediaServerChannel::id.eq(channel.id)) {
                    name: name.as_str().map(str::to_string),
                    title: name.as_str().map(str::to_string),
                    url: Some(stream_url),
                    logo: logo,
                    logo_internal: logo_internal,
                    group: group_name,
                    group_internal: group_internal,
                    group_id: group_id,
                    user_id: Some(options.playlist_user_id),
                    enabled: Some(true),
                    is_vod: Some(true),
                    container_extension: Some(container),
                    import_batch_no: Some(options.batch_no.clone()),
                    year: year,
                    rating: rating,
                    tmdb_id: tmdb_id.map(|id| id.to_string()).or(channel.tmdb_id),
                    tvdb_id: tvdb_id.map(|id| id.to_string()).or(channel.tvdb_id),
                    imdb_id: imdb_id.or(channel.imdb_id),
                    source_added_at: source_added_at.or(channel.source_added_at),
                    last_metadata_fetch: last_metadata_fetch,
                    info: Some(Value::Object(info)),
                    updated_at: Some(stamp),
                })
                .await?;
            }
        }
        Ok(())
    }

    /// `ensureGroup()`: the genre's group (a trashed one restored).
    async fn ensure_group(&mut self, name: &str) -> laravel::Result<Group> {
        let found = Group::query()
            .filter(Group::playlist_id.eq(self.options.playlist_id) & Group::name.eq(name))
            .first()
            .await?;
        let stamp = self.stamp();
        match found {
            Some(group) => {
                update!(Group::query().filter(Group::id.eq(group.id)) {
                    deleted_at: None,
                    import_batch_no: Some(self.options.batch_no.clone()),
                    updated_at: Some(stamp),
                })
                .await?;
                Ok(group)
            }
            None => {
                let group = laravel::model::create!(Group {
                    name: Some(name.to_string()),
                    name_internal: Some(name.to_string()),
                    user_id: Some(self.options.playlist_user_id),
                    playlist_id: Some(self.options.playlist_id),
                    kind: Some("vod".to_string()),
                    import_batch_no: Some(self.options.batch_no.clone()),
                    created_at: Some(stamp),
                    updated_at: Some(stamp),
                })
                .await?;
                self.stats.groups_created += 1;
                Ok(group)
            }
        }
    }

    async fn group_is_merged(&self, group_id: i64) -> laravel::Result<bool> {
        let merged: Option<bool> = laravel::db::table("groups")
            .filter(col("id").eq(group_id) & col("deleted_at").is_null())
            .value("is_merged")
            .await?;
        Ok(merged.unwrap_or(false))
    }

    async fn group_stream_profile(&self, group_id: Option<i64>) -> laravel::Result<Option<i64>> {
        let Some(group_id) = group_id else {
            return Ok(None);
        };
        let profile: Option<Option<i64>> = laravel::db::table("groups")
            .filter(col("id").eq(group_id) & col("deleted_at").is_null())
            .value("stream_profile_id")
            .await?;
        Ok(profile.flatten())
    }

    // Series

    /// `syncSeries()`.
    async fn sync_series(&mut self) -> laravel::Result<()> {
        self.set_progress("series_progress", 5).await?;

        let list = match self.options.kind.as_str() {
            "plex" => self.plex_items("show", "series").await?,
            "local" => local::series(self.library(), &self.unlisted),
            "webdav" => self.webdav_series().await?,
            _ => {
                self.fetch_library_items(
                    &[
                        ("IncludeItemTypes", "Series"),
                        ("Recursive", "true"),
                        ("Fields", SERIES_FIELDS),
                        ("EnableImages", "true"),
                        ("ImageTypeLimit", "1"),
                    ],
                    self.options.series_library_ids.clone(),
                    "series",
                )
                .await?
            }
        };

        let total = list.len();
        tracing::info!(
            integration_id = self.options.integration_id,
            count = total,
            "SyncMediaServer: Fetched series"
        );
        self.set_progresses(&[("total_series", total as i32), ("series_progress", 40)])
            .await?;

        for (index, series) in list.iter().enumerate() {
            if self.target_was_deleted().await? {
                return Ok(());
            }
            let fraction = if total > 0 { index as f64 / total as f64 } else { 0.0 };
            self.set_progress("series_progress", 40 + (fraction * 60.0) as i32)
                .await?;

            match self.sync_one_series(series.clone()).await {
                Ok(()) => self.stats.series_synced += 1,
                Err(error) => {
                    self.failed_series += 1;
                    let name = json::to_string(series.get("Name").unwrap_or(&Value::Null));
                    self.stats.errors.push(format!("Series '{name}': {error}"));
                    tracing::warn!(series = %name, %error, "SyncMediaServer: Failed to sync series");
                }
            }
        }

        // The seasons and episodes were listed along the way
        self.failed_series += self.take_unlisted("episodes").await?;

        self.set_progress("series_progress", 100).await
    }

    /// `syncOneSeries()`.
    async fn sync_one_series(&mut self, mut data: Value) -> laravel::Result<()> {
        let options = self.options;
        let series_id = json::to_string(data.get("Id").unwrap_or(&Value::Null));

        if let Some(Value::Object(details)) = self.fetch_series_details(&series_id).await
            && let Value::Object(fields) = &mut data
        {
            for (key, value) in details {
                fields.insert(key, value);
            }
        }

        let genres = self.extract_genres(&data);
        let category = self.ensure_category(&genres[0]).await?;
        let has_genres = !list(data.get("Genres")).is_empty();

        let people = list(data.get("People"));
        let actors: Vec<String> = names_of(&people, "Actor").into_iter().take(10).collect();
        let directors: Vec<String> = match data.get("Directors") {
            Some(value) if !value.is_null() => list(Some(value)).iter().map(json::to_string).collect(),
            _ => names_of(&people, "Director"),
        };
        let cast_list = self.cast_list(&people);
        let clear_logo = self.clear_logo(&data, &series_id);

        let provider_ids = data.get("ProviderIds").cloned().unwrap_or(Value::Null);
        let provider = |key: &str| {
            provider_ids
                .get(key)
                .filter(|value| !value.is_null())
                .map(json::to_string)
                .filter(|id| !strings::falsy(id))
        };

        let backdrops = match data.get("BackdropImageTags") {
            Some(Value::Array(tags)) if !tags.is_empty() => Some(
                tags.iter()
                    .map(|_| json!(self.image_url(&series_id, "Backdrop")))
                    .collect::<Vec<_>>(),
            ),
            Some(other) if !other.is_null() && !blank_value(other) => {
                Some(vec![json!(self.image_url(&series_id, "Backdrop"))])
            }
            _ => None,
        };

        let community_rating = data.get("CommunityRating").filter(|value| !value.is_null()).cloned();
        let rating_5based = community_rating
            .as_ref()
            .filter(|rating| json::truthy(rating))
            .map(|rating| numbers::round(json::float(rating) / 2.0, 1));

        let source_series_id = i64::from(hash::crc32(
            format!("media-server-{}-{series_id}", options.integration_id).as_bytes(),
        ));
        let existing = Series::query()
            .filter(Series::playlist_id.eq(options.playlist_id) & Series::source_series_id.eq(source_series_id))
            .first()
            .await?;

        let sync_plot = data
            .get("Overview")
            .filter(|value| !value.is_null())
            .map(json::to_string);
        let sync_cover = self.image_url(&series_id, "Primary");
        let sync_cast = (!actors.is_empty()).then(|| actors.join(", "));
        let sync_director = (!directors.is_empty()).then(|| directors.join(", "));

        let mut metadata = Map::new();
        metadata.insert("media_server_id".into(), json!(series_id));
        metadata.insert("media_server_type".into(), json!(options.kind));
        metadata.insert(
            "official_rating".into(),
            coalesce(data.get("OfficialRating"), &Value::Null),
        );
        metadata.insert(
            "original_title".into(),
            coalesce(data.get("OriginalTitle"), &Value::Null),
        );
        if !cast_list.is_empty() {
            metadata.insert("cast_list".into(), Value::Array(cast_list));
        }
        if let Some(clear_logo) = clear_logo {
            metadata.insert("clearlogo".into(), json!(clear_logo));
        }
        let networks = studio_list(data.get("Studios"));
        if !networks.is_empty() {
            metadata.insert("networks".into(), Value::Array(networks));
        }

        let existing_metadata = as_object(existing.as_ref().and_then(|series| series.metadata.as_ref()));
        if !options.uses_local_path_config {
            if has_genres {
                metadata.insert(SERVER_GENRE_KEY.into(), json!(genres.join(", ")));
            } else if let Some(sent) = existing_metadata.get(SERVER_GENRE_KEY) {
                metadata.insert(SERVER_GENRE_KEY.into(), sent.clone());
            }
        }
        let tmdb_checked = existing_metadata.contains_key("related_tmdb");
        let preferred: &[&str] = if tmdb_checked {
            &enrichment::MEDIA_SERVER_PREFERRED_SERIES_METADATA_KEYS
        } else {
            &enrichment::PREFERRED_SERIES_METADATA_KEYS
        };
        let metadata =
            enrichment::preserve_on_provider_refresh(&existing_metadata, Some(metadata), preferred).unwrap_or_default();

        let genre = genres.join(", ");
        // A TMDB-enriched series, or one the user moved, keeps its genre and category
        let keeps_genre = match &existing {
            Some(series) if series.genre.as_deref().is_some_and(|genre| !strings::falsy(genre)) => {
                if options.uses_local_path_config {
                    series.last_metadata_fetch.is_some() && series.genre.as_deref() != Some(genre.as_str())
                } else {
                    let current = Category::query()
                        .filter(Category::id.eq(series.category_id.unwrap_or_default()))
                        .first()
                        .await?;
                    // One whose category is gone needs the server's
                    current.is_some_and(|current| {
                        !(has_genres
                            && follows_server_genre(
                                &existing_metadata,
                                series.genre.as_deref(),
                                current.name.as_deref(),
                            ))
                    })
                }
            }
            _ => false,
        };
        let (category_id, source_category_id, genre) = match (&existing, keeps_genre) {
            (Some(series), true) => (
                series.category_id,
                series.source_category_id.or(series.category_id.map(|id| id as i32)),
                series.genre.clone(),
            ),
            _ => (
                Some(category.id),
                category.source_category_id.or(Some(category.id as i32)),
                Some(genre),
            ),
        };

        let release = release_date(data.get("PremiereDate"));
        let release = if release.is_null() {
            data.get("ProductionYear").cloned().unwrap_or(Value::Null)
        } else {
            release
        };
        let release = (!release.is_null()).then(|| json::to_string(&release));

        let is_new = existing.is_none();
        let keep = |value: Option<String>, current: Option<String>| {
            if is_new || value.as_deref().is_some_and(|value| !value.is_empty() && value != "0") {
                value
            } else {
                current
            }
        };
        let cover = keep(
            Some(sync_cover),
            existing.as_ref().and_then(|series| series.cover.clone()),
        );
        let plot = keep(sync_plot, existing.as_ref().and_then(|series| series.plot.clone()));
        let cast = keep(sync_cast, existing.as_ref().and_then(|series| series.cast.clone()));
        let director = keep(
            sync_director,
            existing.as_ref().and_then(|series| series.director.clone()),
        );
        let rating = community_rating.as_ref().map(json::to_string);
        let backdrop_path = match backdrops {
            Some(urls) => Some(Value::Array(urls)),
            None => existing.as_ref().and_then(|series| series.backdrop_path.clone()),
        };
        let tmdb_id = provider("Tmdb").or(existing.as_ref().and_then(|series| series.tmdb_id.clone()));
        let tvdb_id = provider("Tvdb").or(existing.as_ref().and_then(|series| series.tvdb_id.clone()));
        let imdb_id = provider("Imdb").or(existing.as_ref().and_then(|series| series.imdb_id.clone()));
        let name = data.get("Name").filter(|value| !value.is_null()).map(json::to_string);
        let stamp = self.stamp();

        let series_row_id = match existing {
            None => {
                let last_metadata_fetch = (!options.uses_local_path_config).then_some(stamp);
                let created = laravel::model::create!(Series {
                    playlist_id: Some(options.playlist_id),
                    source_series_id: Some(source_series_id),
                    name: name,
                    user_id: Some(options.playlist_user_id),
                    category_id: category_id,
                    source_category_id: source_category_id,
                    import_batch_no: Some(options.batch_no.clone()),
                    enabled: Some(true),
                    cover: cover,
                    plot: plot,
                    genre: genre,
                    release_date: release,
                    cast: cast,
                    director: director,
                    rating: rating,
                    rating_5based: rating_5based,
                    backdrop_path: backdrop_path,
                    tmdb_id: tmdb_id,
                    tvdb_id: tvdb_id,
                    imdb_id: imdb_id,
                    metadata: Some(Value::Object(metadata)),
                    last_metadata_fetch: last_metadata_fetch,
                    created_at: Some(stamp),
                    updated_at: Some(stamp),
                })
                .await?;
                created.id
            }
            Some(series) => {
                // A TMDB-checked series keeps the TMDB-owned columns it has
                let kept = |column: Option<String>, value: Option<String>| {
                    if tmdb_checked && column.as_deref().is_some_and(|value| !value.trim().is_empty()) {
                        column
                    } else {
                        value
                    }
                };
                let backdrop_path = if tmdb_checked && !json::blank(series.backdrop_path.as_ref()) {
                    series.backdrop_path.clone()
                } else {
                    backdrop_path
                };
                let rating_5based = if tmdb_checked && series.rating_5based.is_some() {
                    series.rating_5based
                } else {
                    rating_5based
                };
                let last_metadata_fetch = if options.uses_local_path_config {
                    series.last_metadata_fetch
                } else {
                    Some(stamp)
                };
                update!(Series::query().filter(Series::id.eq(series.id)) {
                    name: name,
                    user_id: Some(options.playlist_user_id),
                    category_id: category_id,
                    source_category_id: source_category_id,
                    import_batch_no: Some(options.batch_no.clone()),
                    enabled: Some(true),
                    cover: kept(series.cover.clone(), cover),
                    plot: kept(series.plot.clone(), plot),
                    genre: genre,
                    release_date: release,
                    cast: kept(series.cast.clone(), cast),
                    director: kept(series.director.clone(), director),
                    rating: kept(series.rating.clone(), rating),
                    rating_5based: rating_5based,
                    backdrop_path: backdrop_path,
                    tmdb_id: tmdb_id,
                    tvdb_id: tvdb_id,
                    imdb_id: imdb_id,
                    metadata: Some(Value::Object(metadata)),
                    last_metadata_fetch: last_metadata_fetch,
                    updated_at: Some(stamp),
                })
                .await?;
                series.id
            }
        };

        let seasons = self.fetch_seasons(&series_id).await?;
        for season in &seasons {
            self.sync_season(series_row_id, &series_id, season).await?;
        }
        Ok(())
    }

    /// `ensureCategory()`.
    async fn ensure_category(&mut self, name: &str) -> laravel::Result<Category> {
        let found = Category::query()
            .filter(Category::playlist_id.eq(self.options.playlist_id) & Category::name.eq(name))
            .first()
            .await?;
        let stamp = self.stamp();
        match found {
            Some(category) => {
                update!(Category::query().filter(Category::id.eq(category.id)) {
                    import_batch_no: Some(self.options.batch_no.clone()),
                    updated_at: Some(stamp),
                })
                .await?;
                Ok(category)
            }
            None => {
                let category = laravel::model::create!(Category {
                    name: Some(name.to_string()),
                    name_internal: Some(name.to_string()),
                    user_id: Some(self.options.playlist_user_id),
                    playlist_id: Some(self.options.playlist_id),
                    import_batch_no: Some(self.options.batch_no.clone()),
                    created_at: Some(stamp),
                    updated_at: Some(stamp),
                })
                .await?;
                self.stats.categories_created += 1;
                Ok(category)
            }
        }
    }

    /// `syncSeason()`: `Season::updateOrCreate()` by series and number, then its episodes.
    async fn sync_season(&mut self, series_row_id: i64, series_id: &str, data: &Value) -> laravel::Result<()> {
        let options = self.options;
        let season_id = json::to_string(data.get("Id").unwrap_or(&Value::Null));
        let number = data
            .get("IndexNumber")
            .filter(|value| !value.is_null())
            .map_or(1, json::int) as i32;
        let name = data
            .get("Name")
            .filter(|value| !value.is_null())
            .map_or_else(|| format!("Season {number}"), json::to_string);
        let cover = self.image_url(&season_id, "Primary");
        let metadata = json!({
            "media_server_id": season_id,
            "media_server_type": options.kind,
            "overview": coalesce(data.get("Overview"), &Value::Null),
        });
        let stamp = self.stamp();

        let existing = Season::query()
            .filter(Season::series_id.eq(series_row_id) & Season::season_number.eq(number))
            .first()
            .await?;
        let season_row_id = match existing {
            Some(season) => {
                update!(Season::query().filter(Season::id.eq(season.id)) {
                    name: name,
                    user_id: Some(options.playlist_user_id),
                    playlist_id: options.playlist_id,
                    cover: Some(cover),
                    import_batch_no: options.batch_no.clone(),
                    metadata: Some(metadata),
                    updated_at: Some(stamp),
                })
                .await?;
                season.id
            }
            None => {
                let created = laravel::model::create!(Season {
                    series_id: Some(series_row_id),
                    season_number: Some(number),
                    name: name,
                    user_id: Some(options.playlist_user_id),
                    playlist_id: options.playlist_id,
                    cover: Some(cover),
                    import_batch_no: options.batch_no.clone(),
                    metadata: Some(metadata),
                    created_at: Some(stamp),
                    updated_at: Some(stamp),
                })
                .await?;
                created.id
            }
        };

        // fetchEpisodes($series->metadata['media_server_id'], $seasonId)
        let episodes = self.fetch_episodes(series_id, &season_id).await?;
        for episode in &episodes {
            self.sync_episode(series_row_id, season_row_id, number, episode).await?;
            self.stats.episodes_synced += 1;
        }
        Ok(())
    }

    /// `syncEpisode()`.
    async fn sync_episode(
        &mut self,
        series_row_id: i64,
        season_row_id: i64,
        season_number: i32,
        data: &Value,
    ) -> laravel::Result<()> {
        let options = self.options;
        let episode_id = json::to_string(data.get("Id").unwrap_or(&Value::Null));
        let container = self.container_extension(data);
        let stream_url = self.stream_url(&episode_id, &container);
        let image_url = self.image_url(&episode_id, "Primary");
        let runtime_seconds = ticks_to_seconds(data.get("RunTimeTicks").or(Some(&json!(0))));

        let mut bitrate = data
            .get("Bitrate")
            .cloned()
            .filter(|value| !value.is_null())
            .unwrap_or(Value::Null);
        if !json::truthy(&bitrate)
            && let Some(source) = data
                .get("MediaSources")
                .and_then(|sources| sources.get(0))
                .and_then(|source| source.get("Bitrate"))
            && !blank_value(source)
            && json::truthy(source)
        {
            bitrate = json!(json::int(source));
        }

        let provider_ids = data.get("ProviderIds").cloned().unwrap_or(Value::Null);
        let tmdb_id = provider_ids
            .get("Tmdb")
            .filter(|value| !value.is_null())
            .map_or(0, json::int);
        let tmdb_id = (tmdb_id != 0).then_some(tmdb_id);
        let tvdb_id = coalesce(provider_ids.get("Tvdb"), &Value::Null);
        let imdb_id = coalesce(provider_ids.get("Imdb"), &Value::Null);
        let added_at = self.date_created(data.get("DateCreated"));
        let added = added_at.map(|at| self.unix_of_wall_clock(at).to_string());

        let source_episode_id = i64::from(hash::crc32(
            format!("media-server-{}-{episode_id}", options.integration_id).as_bytes(),
        ));
        let existing = Episode::query()
            .filter(
                Episode::playlist_id.eq(options.playlist_id)
                    & Episode::series_id.eq(series_row_id)
                    & Episode::source_episode_id.eq(source_episode_id)
                    & Episode::is_aio_failover_clone.eq(false),
            )
            .first()
            .await?;

        let title = match data.get("Name").filter(|value| !value.is_null()) {
            Some(name) => json::to_string(name),
            None => format!(
                "Episode {}",
                data.get("IndexNumber")
                    .filter(|value| !value.is_null())
                    .map_or_else(|| "?".to_string(), json::to_string)
            ),
        };
        let episode_num = data
            .get("IndexNumber")
            .filter(|value| !value.is_null())
            .map(|value| json::int(value) as i32);
        let duration = runtime_seconds.filter(|seconds| *seconds > 0).map(gmdate_time);
        let existing_tmdb = existing.as_ref().and_then(|episode| episode.tmdb_id);
        let mut info = Map::new();
        info.insert("media_server_id".into(), json!(episode_id));
        info.insert("media_server_type".into(), json!(options.kind));
        info.insert(
            "duration_secs".into(),
            runtime_seconds
                .filter(|seconds| *seconds != 0)
                .map_or(Value::Null, |seconds| json!(seconds)),
        );
        info.insert("duration".into(), json!(duration));
        info.insert("movie_image".into(), json!(image_url));
        info.insert("cover_big".into(), json!(image_url));
        info.insert("release_date".into(), release_date(data.get("PremiereDate")));
        info.insert("rating".into(), coalesce(data.get("CommunityRating"), &Value::Null));
        info.insert("bitrate".into(), bitrate);
        info.insert("season".into(), json!(season_number));
        info.insert(
            "tmdb_id".into(),
            existing_tmdb.map_or_else(|| json!(tmdb_id), |id| json!(id)),
        );
        info.insert("tvdb_id".into(), tvdb_id);
        info.insert("imdb_id".into(), imdb_id);
        info.insert(
            "official_rating".into(),
            coalesce(data.get("OfficialRating"), &Value::Null),
        );

        let mut plot = data
            .get("Overview")
            .filter(|value| !value.is_null())
            .map(json::to_string);
        let mut cover = Some(image_url);

        // TmdbEnrichment::preserveEpisodeOnMediaServerSync(): a TMDB-matched episode keeps its
        // TMDB stills and rating, and blanks are filled from what is stored
        if let Some(episode) = existing.as_ref().filter(|episode| episode.tmdb_id.is_some()) {
            let existing_info = as_object(episode.info.as_ref());
            for (key, value) in &existing_info {
                if !json::blank(Some(value)) && json::blank(info.get(key)) {
                    info.insert(key.clone(), value.clone());
                }
            }
            if existing_info.contains_key("vote_count") && !json::blank(existing_info.get("rating")) {
                info.insert("rating".into(), existing_info["rating"].clone());
            }
            if existing_info.get("movie_image").is_some_and(is_tmdb_image) {
                info.insert("movie_image".into(), existing_info["movie_image"].clone());
            }
            if json::blank(plot.as_ref().map(|plot| json!(plot)).as_ref()) {
                plot = episode.plot.clone();
            }
            if json::blank(cover.as_ref().map(|cover| json!(cover)).as_ref())
                || episode.cover.as_ref().is_some_and(|cover| is_tmdb_image(&json!(cover)))
            {
                cover = episode.cover.clone();
            }
        }

        let stamp = self.stamp();
        match existing {
            None => {
                Episode::insert(vec![row!(Episode {
                    playlist_id: options.playlist_id,
                    series_id: Some(series_row_id),
                    source_episode_id: Some(source_episode_id),
                    title: Some(title),
                    user_id: Some(options.playlist_user_id),
                    season_id: season_row_id,
                    episode_num: episode_num,
                    season: Some(season_number),
                    url: Some(stream_url),
                    container_extension: Some(container),
                    import_batch_no: options.batch_no.clone(),
                    enabled: true,
                    plot: plot,
                    cover: cover,
                    added: added,
                    info: Some(Value::Object(info)),
                    created_at: Some(stamp),
                    updated_at: Some(stamp),
                })])
                .await?;
            }
            Some(episode) => {
                update!(Episode::query().filter(Episode::id.eq(episode.id)) {
                    title: Some(title),
                    user_id: Some(options.playlist_user_id),
                    series_id: Some(series_row_id),
                    season_id: season_row_id,
                    episode_num: episode_num,
                    season: Some(season_number),
                    url: Some(stream_url),
                    container_extension: Some(container),
                    import_batch_no: options.batch_no.clone(),
                    enabled: true,
                    plot: plot,
                    cover: cover,
                    added: added.or(episode.added),
                    info: Some(Value::Object(info)),
                    updated_at: Some(stamp),
                })
                .await?;
            }
        }
        Ok(())
    }

    // Cleanup

    /// How many folders since the last call hold back the cleanup of `table`'s rows, each added
    /// to the stats' errors.
    async fn take_unlisted(&mut self, table: &'static str) -> laravel::Result<i64> {
        let mut held = 0;
        for folder in self.unlisted.take() {
            let UnlistedFolder {
                path,
                reason,
                only_if_held,
            } = folder;
            if only_if_held && !self.has_files_from(table, &path).await? {
                tracing::warn!(
                    path,
                    reason,
                    "SyncMediaServer: Folder without synced files couldn't be read"
                );
                continue;
            }
            held += 1;
            let message = format!("Folder '{path}' couldn't be listed: {reason}");
            self.stats.errors.push(message.clone());
            // A folder of both types is scanned for each
            if !self.kept_folders.contains(&message) {
                self.kept_folders.push(message);
            }
        }
        Ok(held)
    }

    /// Whether a synced movie (`channels`) or episode (`episodes`) is a file under `folder`: a
    /// file's id is its path in base64, so the folder's own is what its files' ids start with.
    async fn has_files_from(&self, table: &'static str, folder: &str) -> laravel::Result<bool> {
        let mut prefix = format!("{}/", folder.trim_end_matches('/')).into_bytes();
        // Whole base64 groups only: the last one also encodes what follows
        prefix.truncate(prefix.len() / 3 * 3);
        let id = hash::base64_encode(&prefix);
        let rows = laravel::db::table(table)
            .filter(col("playlist_id").eq(self.options.playlist_id) & col("is_custom").eq(false));
        if table == "channels" {
            let source_id = format!("media-server-{}-{id}%", self.options.integration_id);
            rows.filter(col("source_id").like_case_sensitive(source_id))
                .exists()
                .await
        } else {
            rows.filter(col("info->media_server_id").like_case_sensitive(format!("{id}%")))
                .exists()
                .await
        }
    }

    /// `cleanupStaleRecords()`: what this sync didn't touch, for the content types that
    /// synced without failures.
    async fn cleanup_stale_records(&mut self) -> laravel::Result<()> {
        let options = self.options;
        if self.failed_movies > 0 || self.failed_series > 0 {
            tracing::warn!(
                integration_id = options.integration_id,
                failed_movies = self.failed_movies,
                failed_series = self.failed_series,
                "SyncMediaServer: Skipping stale cleanup for content that failed to sync"
            );
        }
        let batch = options.batch_no.as_str();
        let stamp = self.stamp();

        if options.import_series && self.failed_series == 0 {
            let episodes = Episode::query().filter(
                Episode::playlist_id.eq(options.playlist_id)
                    & col("is_custom").eq(false)
                    & Episode::import_batch_no.ne(batch)
                    & Episode::is_aio_failover_clone.eq(false),
            );
            self.stats.episodes_removed = episodes.count().await? as i64;
            episodes.delete().await?;

            let seasons = Season::query().filter(
                Season::playlist_id.eq(options.playlist_id)
                    & col("is_custom").eq(false)
                    & Season::import_batch_no.ne(batch),
            );
            self.stats.seasons_removed = seasons.count().await? as i64;
            seasons.delete().await?;

            let series = Series::query().filter(
                Series::playlist_id.eq(options.playlist_id)
                    & Series::is_custom.eq(false)
                    & Series::import_batch_no.ne(batch),
            );
            self.stats.series_removed = series.count().await? as i64;
            series.delete().await?;

            // whereDoesntHave('series')
            let categories = Category::query().filter(
                Category::playlist_id.eq(options.playlist_id)
                    & Category::import_batch_no.ne(batch)
                    & !laravel::db::exists(Series::query().filter(col("categories.id").eq(col("series.category_id")))),
            );
            self.stats.categories_removed = categories.count().await? as i64;
            categories.delete().await?;
        }

        if options.import_movies && self.failed_movies == 0 {
            let channels = MediaServerChannel::query().filter(
                MediaServerChannel::playlist_id.eq(options.playlist_id)
                    & MediaServerChannel::is_custom.eq(false)
                    & MediaServerChannel::import_batch_no.ne(batch)
                    & MediaServerChannel::is_aio_failover_clone.eq(false),
            );
            self.stats.movies_removed = channels.count().await? as i64;
            channels.delete().await?;

            // whereDoesntHave('channels') (their scope included), soft-deleted
            let groups = Group::query().filter(
                Group::playlist_id.eq(options.playlist_id)
                    & Group::custom.eq(false)
                    & Group::import_batch_no.ne(batch)
                    & Group::deleted_at.is_null()
                    & !laravel::db::exists(MediaServerChannel::query().filter(
                        col("groups.id").eq(col("channels.group_id"))
                            & MediaServerChannel::is_aio_failover_clone.eq(false),
                    )),
            );
            self.stats.groups_removed = groups.count().await? as i64;
            update!(groups {
                deleted_at: Some(stamp),
                updated_at: Some(stamp),
            })
            .await?;
        }

        let removed = self.stats.movies_removed
            + self.stats.series_removed
            + self.stats.episodes_removed
            + self.stats.seasons_removed
            + self.stats.groups_removed
            + self.stats.categories_removed;
        if removed > 0 {
            tracing::info!(integration_id = options.integration_id, ?self.stats, "SyncMediaServer: Cleaned up stale records");
        }
        Ok(())
    }

    // The server

    /// `fetchLibraryItems()`: every page of each library (or the whole server). A failure
    /// fails the sync rather than return a partial list.
    async fn fetch_library_items(
        &self,
        params: &[(&str, &str)],
        libraries: Option<Vec<String>>,
        label: &str,
    ) -> laravel::Result<Vec<Value>> {
        let mut items = Vec::new();
        let libraries: Vec<Option<String>> = match libraries {
            Some(ids) => ids.into_iter().map(Some).collect(),
            None => vec![None],
        };
        for library in libraries {
            let mut start = 0usize;
            loop {
                let mut query: Vec<(String, String)> = params
                    .iter()
                    .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                    .collect();
                if let Some(library) = &library {
                    query.push(("ParentId".into(), library.clone()));
                }
                query.push(("StartIndex".into(), start.to_string()));
                query.push(("Limit".into(), LIBRARY_PAGE_SIZE.to_string()));
                let query = self.user_scoped(query);
                let data = self.get("/Items", &query).await.map_err(|error| {
                    tracing::error!(integration_id = self.options.integration_id, library_id = ?library, start_index = start, %error, "EmbyJellyfinService: Failed to fetch {label}");
                    laravel::Error::msg(format!("Failed to fetch {label} from the media server: {error}"))
                })?;
                let page = list(data.get("Items"));
                let count = page.len();
                items.extend(page);
                start += count;
                let total = data.get("TotalRecordCount").map_or(0, json::int);
                if !(count == LIBRARY_PAGE_SIZE && (start as i64) < total) {
                    break;
                }
            }
        }
        Ok(items)
    }

    /// `fetchSeriesDetails()`: Plex's details, nothing for local media, else Emby's.
    async fn fetch_series_details(&mut self, series_id: &str) -> Option<Value> {
        match self.options.kind.as_str() {
            "plex" => self.plex_series_details(series_id).await,
            "local" | "webdav" => None,
            _ => self.emby_series_details(series_id).await,
        }
    }

    /// `fetchSeasons()`.
    async fn fetch_seasons(&self, series_id: &str) -> laravel::Result<Vec<Value>> {
        match self.options.kind.as_str() {
            "plex" => self.plex_children(series_id, "seasons").await,
            "local" => Ok(local::seasons(self.library(), series_id, &self.unlisted)),
            "webdav" => Ok(self.webdav_seasons(series_id).await),
            _ => self.emby_seasons(series_id).await,
        }
    }

    /// `fetchEpisodes($seriesId, $seasonId)`.
    async fn fetch_episodes(&self, series_id: &str, season_id: &str) -> laravel::Result<Vec<Value>> {
        match self.options.kind.as_str() {
            "plex" if strings::falsy(season_id) => self.plex_leaves(series_id).await,
            "plex" => self.plex_children(season_id, "episodes").await,
            "local" => Ok(local::episodes(self.library(), series_id, season_id, &self.unlisted)),
            "webdav" => Ok(self.webdav_episodes(series_id, season_id).await),
            _ => self.emby_episodes(series_id, season_id).await,
        }
    }

    fn library(&self) -> &LibraryOptions {
        self.options
            .library
            .as_ref()
            .expect("a local or WebDAV sync has its library options")
    }

    /// `fetchSeriesDetails()` (Emby/Jellyfin): null when the request fails.
    async fn emby_series_details(&mut self, series_id: &str) -> Option<Value> {
        let user = self.user_id().await;
        match self
            .get(
                &format!("/Users/{user}/Items/{series_id}"),
                &[("Fields".into(), SERIES_DETAIL_FIELDS.into())],
            )
            .await
        {
            Ok(data) => Some(data),
            Err(error) => {
                tracing::error!(integration_id = self.options.integration_id, series_id, %error, "MediaServerService: Error fetching series details");
                None
            }
        }
    }

    /// `getUserId()`: the signed-in user, else the first administrator (else the first user).
    async fn user_id(&mut self) -> String {
        if let Some(id) = self.options.server_user_id.as_ref().filter(|id| !id.is_empty()) {
            return id.clone();
        }
        if let Some(id) = &self.user_id {
            return id.clone();
        }
        let id = match self.get("/Users", &[]).await {
            Ok(Value::Array(users)) => users
                .iter()
                .find(|user| user.pointer("/Policy/IsAdministrator").is_some_and(json::truthy))
                .or(users.first())
                .and_then(|user| user.get("Id"))
                .map(json::to_string)
                .unwrap_or_default(),
            Ok(_) => String::new(),
            Err(error) => {
                tracing::warn!(%error, "MediaServerService: Could not fetch users");
                String::new()
            }
        };
        self.user_id = Some(id.clone());
        id
    }

    /// `fetchSeasons()` (Emby/Jellyfin).
    async fn emby_seasons(&self, series_id: &str) -> laravel::Result<Vec<Value>> {
        let query = self.user_scoped(vec![("Fields".into(), "Overview".into())]);
        match self.get(&format!("/Shows/{series_id}/Seasons"), &query).await {
            Ok(data) => Ok(list(data.get("Items"))),
            Err(error) => {
                tracing::error!(integration_id = self.options.integration_id, series_id, %error, "MediaServerService: Error fetching seasons");
                Err(laravel::Error::msg(format!(
                    "Failed to fetch seasons from the media server: {error}"
                )))
            }
        }
    }

    /// `fetchEpisodes()` (Emby/Jellyfin).
    async fn emby_episodes(&self, series_id: &str, season_id: &str) -> laravel::Result<Vec<Value>> {
        let mut query = vec![(
            "Fields".to_string(),
            "Path,MediaSources,Overview,RunTimeTicks,DateCreated,ProviderIds".to_string(),
        )];
        if !strings::falsy(season_id) {
            query.push(("SeasonId".into(), season_id.into()));
        }
        let query = self.user_scoped(query);
        match self.get(&format!("/Shows/{series_id}/Episodes"), &query).await {
            Ok(data) => Ok(list(data.get("Items"))),
            Err(error) => {
                tracing::error!(integration_id = self.options.integration_id, series_id, season_id, %error, "MediaServerService: Error fetching episodes");
                Err(laravel::Error::msg(format!(
                    "Failed to fetch episodes from the media server: {error}"
                )))
            }
        }
    }

    /// A request to the server, held to its owner's network limits (the options already checked
    /// its address).
    fn guarded(&self, request: laravel::http::client::PendingRequest) -> laravel::http::client::PendingRequest {
        if self.options.reach_private {
            request
        } else {
            crate::support::network_guard::public_only(request)
        }
    }

    /// `userScopedParams()`.
    fn user_scoped(&self, mut query: Vec<(String, String)>) -> Vec<(String, String)> {
        if let Some(user) = self.options.scoped_user_id.as_ref().filter(|user| !user.is_empty()) {
            query.push(("UserId".into(), user.clone()));
        }
        query
    }

    /// `client()->get()` (`retry(2, 1000)`): the decoded body, or the failure as PHP's
    /// exception words it. A body that isn't JSON (a reverse proxy's own page) is a failure too:
    /// read as an empty listing, it would have the cleanup remove the library.
    async fn get(&self, path: &str, query: &[(String, String)]) -> Result<Value, String> {
        let url = format!(
            "{}/{}",
            self.options.base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        );
        let mut attempt = 1;
        loop {
            let mut request = self
                .guarded(laravel::http::client::get(url.clone()))
                .timeout(self.options.request_timeout.seconds())
                .query(query);
            for (name, value) in &self.options.headers {
                request = request.header(name, value);
            }
            request = request.header("Accept", "application/json");
            let outcome = match request.send().await {
                Ok(response) if response.successful() => match serde_json::from_slice(response.bytes()) {
                    Ok(data) => return Ok(data),
                    Err(error) => format!("The server's answer isn't JSON: {error}"),
                },
                Ok(response) => request_exception(response.status().as_u16(), response.bytes()),
                Err(laravel::http::client::Error::Status(response)) => {
                    request_exception(response.status().as_u16(), response.bytes())
                }
                Err(error) => error.to_string(),
            };
            if attempt >= 2 {
                return Err(outcome);
            }
            attempt += 1;
            laravel::task::sleep(Duration::from_millis(1000)).await;
        }
    }

    // Helpers on the integration

    /// `extractGenres()`.
    fn extract_genres(&self, item: &Value) -> Vec<String> {
        let genres: Vec<String> = list(item.get("Genres")).iter().map(json::to_string).collect();
        if genres.is_empty() {
            return vec!["Uncategorized".into()];
        }
        if self.options.genre_handling.as_deref() == Some("primary") {
            return vec![genres[0].clone()];
        }
        genres
    }

    /// `buildCastList()`.
    fn cast_list(&self, people: &[Value]) -> Vec<Value> {
        people
            .iter()
            .filter(|person| person.get("Type").is_some_and(|kind| kind == "Actor"))
            .filter(|person| {
                person
                    .get("Name")
                    .is_some_and(|name| !blank_value(name) && json::truthy(name))
            })
            .take(15)
            .map(|person| {
                let filled = |key: &str| person.get(key).filter(|value| json::truthy(value));
                let photo = if let Some(url) = filled("PrimaryImageUrl") {
                    url.clone()
                } else if let (Some(id), Some(_)) = (filled("Id"), filled("PrimaryImageTag")) {
                    json!(self.image_url(&json::to_string(id), "Primary"))
                } else {
                    Value::Null
                };
                json!({
                    "id": null,
                    "name": person["Name"],
                    "character": coalesce(person.get("Role"), &json!("")),
                    "photo": photo,
                })
            })
            .collect()
    }

    /// `resolveClearLogo()`.
    fn clear_logo(&self, item: &Value, item_id: &str) -> Option<String> {
        item.pointer("/ImageTags/Logo")
            .filter(|logo| json::truthy(logo))
            .map(|_| self.image_url(item_id, "Logo"))
    }

    /// `parseDateCreated()`: the server's date in the editor's wall-clock time (to the
    /// second), ignoring the .NET `0001-01-01` placeholder.
    fn date_created(&self, value: Option<&Value>) -> Option<Timestamp> {
        let Some(Value::String(text)) = value else {
            return None;
        };
        let at = text.parse::<Timestamp>().ok()?;
        (at.to_zoned_datetime(TimeZone::UTC).year() > 1970)
            .then(|| app_time::to_second(app_time::wall_clock(at, self.timezone)))
    }

    /// `$carbon->timestamp` of a wall-clock stamp made by `date_created()`.
    fn unix_of_wall_clock(&self, wall: Timestamp) -> i64 {
        wall.to_zoned_datetime(TimeZone::UTC)
            .datetime()
            .to_zoned_datetime(self.timezone.clone())
            .map_or(wall.as_second(), |zoned| zoned.timestamp().as_second())
    }

    /// `getStreamUrl()`: `generateLocalMediaStreamUrl()`, `generateWebDavStreamUrl()`, else
    /// `generateStreamProxyUrl()`.
    fn stream_url(&self, item_id: &str, container: &str) -> String {
        let integration = self.options.integration_id;
        match self.options.kind.as_str() {
            "local" => self.signed(&format!("/local-media/{integration}/stream/{}", route_encode(item_id))),
            "webdav" => self.signed(&format!("/webdav-media/{integration}/stream/{}", route_encode(item_id))),
            _ => self.signed(&format!(
                "/media-server/{integration}/stream/{}.{}",
                route_encode(item_id),
                route_encode(container)
            )),
        }
    }

    /// `getContainerExtension()`: the first media source's container (`ts` when missing), or a
    /// file's own (`mp4` when missing).
    fn container_extension(&self, item: &Value) -> String {
        match self.options.kind.as_str() {
            "local" | "webdav" => item
                .get("Container")
                .filter(|container| !container.is_null())
                .or_else(|| item.get("container").filter(|container| !container.is_null()))
                .map_or_else(|| "mp4".into(), json::to_string),
            _ => container_extension(item),
        }
    }

    /// `getImageUrl()`: `generateImageProxyUrl()`; local media has no images.
    fn image_url(&self, item_id: &str, image_type: &str) -> String {
        if matches!(self.options.kind.as_str(), "local" | "webdav") {
            return String::new();
        }
        self.signed(&format!(
            "/media-server/{}/image/{}/{}",
            self.options.integration_id,
            route_encode(item_id),
            route_encode(image_type)
        ))
    }

    /// `URL::signedRoute(..., absolute: false)` behind the proxy's base URL: the relative
    /// URL with its `v`, signed with the app key.
    fn signed(&self, path: &str) -> String {
        let unsigned = format!("{path}?v={}", self.options.url_version);
        let mut mac =
            <Hmac<Sha256> as KeyInit>::new_from_slice(self.app_key.as_bytes()).expect("HMAC takes any key length");
        mac.update(unsigned.as_bytes());
        let signature = hex::encode(mac.finalize().into_bytes());
        format!("{}{unsigned}&signature={signature}", self.options.proxy_base_url)
    }
}

/// The message of Laravel's `RequestException` for a failed response: the status, then up
/// to 120 bytes of a printable body.
fn request_exception(status: u16, body: &[u8]) -> String {
    let message = format!("HTTP request returned status code {status}");
    if body.is_empty() {
        return message;
    }
    let mut summary = String::from_utf8_lossy(&body[..body.len().min(120)]).into_owned();
    if body.len() > 120 {
        summary.push_str(" (truncated...)");
    }
    let printable = summary
        .chars()
        .all(|character| !character.is_control() || matches!(character, '\n' | '\r' | '\t'));
    if !printable {
        return message;
    }
    format!("{message}:\n{summary}\n")
}

/// The route parameter encoding of Laravel's URL generator: `rawurlencode()`, with the
/// characters it leaves readable put back.
pub(crate) fn route_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => encoded.push(byte as char),
            b'/' | b'@' | b':' | b';' | b',' | b'=' | b'+' | b'!' | b'*' | b'|' | b'?' | b'&' | b'#' | b'%' => {
                encoded.push(byte as char)
            }
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

/// `getContainerExtension()`.
fn container_extension(item: &Value) -> String {
    item.get("MediaSources")
        .and_then(|sources| sources.get(0))
        .and_then(|source| source.get("Container"))
        .filter(|container| json::truthy(container))
        .map_or_else(|| "ts".into(), |container| json::to_string(container).to_lowercase())
}

/// `ticksToSeconds()`: `(int) ($ticks / 10000000)`.
fn ticks_to_seconds(ticks: Option<&Value>) -> Option<i64> {
    let ticks = ticks.filter(|ticks| !ticks.is_null())?;
    Some((json::float(ticks) / 10_000_000.0) as i64)
}

/// `gmdate('H:i:s', $seconds)`.
fn gmdate_time(seconds: i64) -> String {
    let seconds = seconds.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", seconds / 3600, seconds % 3600 / 60, seconds % 60)
}

/// `ReleaseDate::normalize()`.
fn release_date(value: Option<&Value>) -> Value {
    let Some(value) = value else {
        return Value::Null;
    };
    let Value::String(text) = value else {
        return value.clone();
    };
    let bytes = text.as_bytes();
    let is_digits =
        |range: std::ops::Range<usize>| bytes.get(range).is_some_and(|part| part.iter().all(u8::is_ascii_digit));
    let matches = bytes.len() >= 14
        && is_digits(0..4)
        && bytes[4] == b'-'
        && is_digits(5..7)
        && bytes[7] == b'-'
        && is_digits(8..10)
        && bytes[10] == b'T'
        && is_digits(11..13)
        && bytes[13] == b':';
    if !matches {
        return value.clone();
    }
    let date = &text[..10];
    if date == "0001-01-01" { Value::Null } else { json!(date) }
}

/// `buildStudioList()`.
fn studio_list(studios: Option<&Value>) -> Vec<Value> {
    list(studios)
        .iter()
        .filter(|studio| studio.get("Name").is_some_and(json::truthy))
        .map(|studio| json!({"id": null, "name": studio["Name"], "logo": null}))
        .collect()
}

/// `array_column(array_filter($people, Type === $kind), 'Name')` (rows without a name left out).
fn names_of(people: &[Value], kind: &str) -> Vec<String> {
    people
        .iter()
        .filter(|person| person.get("Type").is_some_and(|value| value == kind))
        .filter_map(|person| person.get("Name").filter(|name| !name.is_null()).map(json::to_string))
        .collect()
}

fn list(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(fields)) => fields.values().cloned().collect(),
        _ => Vec::new(),
    }
}

fn as_object(value: Option<&Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(fields)) => fields.clone(),
        Some(Value::String(text)) => match serde_json::from_str(text) {
            Ok(Value::Object(fields)) => fields,
            _ => Map::new(),
        },
        _ => Map::new(),
    }
}

/// Whether an item's `genre` and its `group` (a series' category) are still those the server
/// gave it, so a change on the server moves it. One TMDB, the user or the genre reclassify
/// changed stays where they put it.
fn follows_server_genre(metadata: &Map<String, Value>, genre: Option<&str>, group: Option<&str>) -> bool {
    let sent = match metadata.get(SERVER_GENRE_KEY).and_then(Value::as_str) {
        Some(sent) => Some(sent),
        // Synced before the server's genres were kept: its own, unless TMDB may have set it
        None if metadata.contains_key("related_tmdb") || metadata.contains_key("tmdb_genre_checked") => None,
        None => genre,
    };
    let (Some(sent), Some(genre), Some(group)) = (sent, genre, group) else {
        return false;
    };
    // The group is the first genre's
    genre == sent
        && sent
            .strip_prefix(group)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(", "))
}

/// `$value ?? $fallback`.
fn coalesce(value: Option<&Value>, fallback: &Value) -> Value {
    value.filter(|value| !value.is_null()).unwrap_or(fallback).clone()
}

fn blank_value(value: &Value) -> bool {
    json::blank(Some(value))
}

fn is_tmdb_image(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|url| url.starts_with("https://image.tmdb.org/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Options {
        serde_json::from_value(json!({
            "integration_id": 7, "kind": "emby", "playlist_id": 1, "playlist_user_id": 1,
            "base_url": "http://emby", "headers": [], "request_timeout": 30, "import_movies": true,
            "import_series": true, "uses_local_path_config": false, "batch_no": "b",
            "proxy_base_url": "http://m3ueditor.test:80", "url_version": 1, "stats": Stats::default(),
        }))
        .unwrap()
    }

    #[test]
    fn signs_proxy_urls_as_laravel() {
        let options = options();
        let timezone = TimeZone::UTC;
        let sync = Sync {
            options: &options,
            timezone: &timezone,
            fixed_now: None,
            app_key: "base64:dGVzdGtleXRlc3RrZXl0ZXN0a2V5dGVzdGtleTEyMzQ=".into(),
            stats: Stats::default(),
            failed_movies: 0,
            failed_series: 0,
            target_deleted: false,
            enabled_changed: false,
            connected: false,
            user_id: None,
            progress: HashMap::new(),
            torrent_series: HashMap::new(),
            unlisted: Unlisted::default(),
            kept_folders: Vec::new(),
        };
        assert_eq!(
            sync.stream_url("a1b2c3d4e5", "mkv"),
            "http://m3ueditor.test:80/media-server/7/stream/a1b2c3d4e5.mkv?v=1&signature=d690e3e52555e76767ec7cc6ba70a46cf37b58f03e00563d52e95992ea636a54"
        );
        assert_eq!(
            sync.image_url("a1b2c3d4e5", "Primary"),
            "http://m3ueditor.test:80/media-server/7/image/a1b2c3d4e5/Primary?v=1&signature=b98fc465dcfc49571f556fc9291421b374b301b48899c0a6668308641067877f"
        );
        assert_eq!(
            sync.image_url("x y/z+é", "Logo"),
            "http://m3ueditor.test:80/media-server/7/image/x%20y/z+%C3%A9/Logo?v=1&signature=fe90b1b6034df6f0c5ad157c4f0954d86d607103e468b4b4613954a82ad8b37f"
        );
    }

    #[test]
    fn normalizes_release_dates_and_durations() {
        assert_eq!(
            release_date(Some(&json!("2018-12-06T00:00:00.0000000Z"))),
            json!("2018-12-06")
        );
        assert_eq!(release_date(Some(&json!("0001-01-01T00:00:00.0000000Z"))), Value::Null);
        assert_eq!(release_date(Some(&json!("2018"))), json!("2018"));
        assert_eq!(gmdate_time(5_430), "01:30:30");
        assert_eq!(gmdate_time(90_000), "01:00:00");
        assert_eq!(ticks_to_seconds(Some(&json!(54_309_999_999i64))), Some(5430));
    }

    #[test]
    fn words_failed_responses_as_laravel() {
        assert_eq!(
            request_exception(500, b"{}"),
            "HTTP request returned status code 500:\n{}\n"
        );
        assert_eq!(request_exception(404, b""), "HTTP request returned status code 404");
    }
}
