use laravel::model::{create, model};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde_json::{Map, Value, json};

use crate::support::app_time;

/// The editor's `playlist_viewers` table: a profile watching a playlist (the owner's admin
/// viewer, profiles they add, or a Playlist Auth's own). Its timestamps are wall-clock times
/// in the app timezone, as `app_time` writes them.
#[model]
pub struct PlaylistViewer {
    pub id: i64,
    pub ulid: String,
    pub name: String,
    #[default]
    pub is_admin: bool,
    pub viewerable_type: String,
    pub viewerable_id: i64,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub playlist_auth_id: Option<i64>,
}

impl PlaylistViewer {
    /// `$autoCreateAdminViewer` (`AppServiceProvider`): a new playlist's admin viewer, named
    /// for the first admin, when there is one.
    pub async fn create_admin(viewerable_type: &str, viewerable_id: i64, now: Timestamp) -> laravel::Result<()> {
        let Some(admin) = super::User::query()
            .filter(super::User::is_admin.eq(true))
            .order_by(super::User::id.asc())
            .first()
            .await?
        else {
            return Ok(());
        };
        create!(PlaylistViewer {
            ulid: laravel::str::ulid().to_string(),
            name: admin.name,
            is_admin: true,
            viewerable_type: viewerable_type.to_owned(),
            viewerable_id,
            created_at: Some(now),
            updated_at: Some(now),
        })
        .await?;
        Ok(())
    }

    /// `$viewer->only(['id', 'ulid', 'name', 'is_admin'])`.
    pub fn summary(&self) -> Value {
        json!({ "id": self.id, "ulid": self.ulid, "name": self.name, "is_admin": self.is_admin })
    }
}

/// The editor's `viewer_watch_progress` table: where a viewer is in a movie, episode,
/// recording or AIOStreams item, and how often they watched a live channel.
#[model(table = "viewer_watch_progress")]
pub struct ViewerWatchProgress {
    pub id: i64,
    pub playlist_viewer_id: i64,
    pub content_type: String,
    pub stream_id: Option<i64>,
    pub series_id: Option<i64>,
    pub season_number: Option<i16>,
    #[default]
    pub position_seconds: i32,
    pub duration_seconds: Option<i32>,
    #[default]
    pub completed: bool,
    #[default]
    pub watch_count: i32,
    #[default]
    pub last_watched_at: Timestamp,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub episode_number: Option<i16>,
    pub aio_item_id: Option<String>,
    pub aio_integration_id: Option<i32>,
    pub title: Option<String>,
    pub thumbnail_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub rating: Option<String>,
    pub year: Option<String>,
    pub plot: Option<String>,
    pub episode_title: Option<String>,
    pub tmdb_id: Option<i64>,
}

impl ViewerWatchProgress {
    /// `toArray()` of a row read from the table: every column in order, with its casts.
    pub fn to_array(&self, timezone: &TimeZone) -> Map<String, Value> {
        let date = |at: Option<Timestamp>| serialize_date(at, timezone);
        let mut map = Map::new();
        map.insert("id".into(), json!(self.id));
        map.insert("playlist_viewer_id".into(), json!(self.playlist_viewer_id));
        map.insert("content_type".into(), json!(self.content_type));
        map.insert("stream_id".into(), json!(self.stream_id));
        map.insert("series_id".into(), json!(self.series_id));
        map.insert("season_number".into(), json!(self.season_number));
        map.insert("position_seconds".into(), json!(self.position_seconds));
        map.insert("duration_seconds".into(), json!(self.duration_seconds));
        map.insert("completed".into(), json!(self.completed));
        map.insert("watch_count".into(), json!(self.watch_count));
        map.insert("last_watched_at".into(), date(Some(self.last_watched_at)));
        map.insert("created_at".into(), date(self.created_at));
        map.insert("updated_at".into(), date(self.updated_at));
        map.insert("episode_number".into(), json!(self.episode_number));
        map.insert("aio_item_id".into(), json!(self.aio_item_id));
        map.insert("aio_integration_id".into(), json!(self.aio_integration_id));
        map.insert("title".into(), json!(self.title));
        map.insert("thumbnail_url".into(), json!(self.thumbnail_url));
        map.insert("backdrop_url".into(), json!(self.backdrop_url));
        map.insert("rating".into(), json!(self.rating));
        map.insert("year".into(), json!(self.year));
        map.insert("plot".into(), json!(self.plot));
        map.insert("episode_title".into(), json!(self.episode_title));
        map.insert("tmdb_id".into(), json!(self.tmdb_id));
        map
    }
}

/// The editor's `viewer_favorites` table.
#[model]
pub struct ViewerFavorite {
    pub id: i64,
    pub playlist_viewer_id: i64,
    pub content_type: String,
    pub stream_id: Option<i64>,
    pub aio_item_id: Option<String>,
    #[default]
    pub favorited_at: Timestamp,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<String>,
    pub aio_integration_id: Option<i32>,
    pub title: Option<String>,
    pub thumbnail_url: Option<String>,
    pub item_type: Option<String>,
}

impl ViewerFavorite {
    /// `get(FAVORITE_COLUMNS)`, as the Xtream API lists favorites.
    pub fn listed(&self, timezone: &TimeZone) -> Value {
        json!({
            "content_type": self.content_type,
            "stream_id": self.stream_id,
            "aio_item_id": self.aio_item_id,
            "imdb_id": self.imdb_id,
            "tmdb_id": self.tmdb_id,
            "aio_integration_id": self.aio_integration_id,
            "title": self.title,
            "thumbnail_url": self.thumbnail_url,
            "item_type": self.item_type,
            "favorited_at": serialize_date(Some(self.favorited_at), timezone),
        })
    }
}

/// `Model::serializeDate()` of a wall-clock column: the instant in UTC, ISO 8601 with
/// microseconds.
pub fn serialize_date(at: Option<Timestamp>, timezone: &TimeZone) -> Value {
    at.map_or(Value::Null, |at| {
        json!(
            app_time::from_wall_clock(at, timezone)
                .strftime("%Y-%m-%dT%H:%M:%S.%6fZ")
                .to_string()
        )
    })
}

/// The editor's `viewer_sports_follows` table: a team a viewer follows on the TV's Sports screen.
#[model]
pub struct ViewerSportsFollow {
    pub id: i64,
    pub playlist_viewer_id: i64,
    pub team_key: String,
    pub league_id: String,
    pub team_id: String,
    pub name: String,
    /// When the follow was made (the app's wall clock, like the other timestamps).
    #[default]
    pub followed_at: Timestamp,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The playlist kinds a viewer belongs to and an auth may be assigned to: the morph alias (and
/// the class name older rows saved), the table and the label (`assigned_playlist`'s).
pub const PLAYLIST_KINDS: [(&str, &str, &str, &str); 4] = [
    ("playlist", "App\\Models\\Playlist", "playlists", "Playlist"),
    (
        "custom_playlist",
        "App\\Models\\CustomPlaylist",
        "custom_playlists",
        "Custom Playlist",
    ),
    (
        "merged_playlist",
        "App\\Models\\MergedPlaylist",
        "merged_playlists",
        "Merged Playlist",
    ),
    (
        "alias",
        "App\\Models\\PlaylistAlias",
        "playlist_aliases",
        "Playlist Alias",
    ),
];
