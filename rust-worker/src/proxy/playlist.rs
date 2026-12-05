//! What the proxy path reads of a playlist: the one a stream is requested through (any of
//! the four kinds, with its capacity, headers and stream profiles), and the standard
//! playlist that pools provider profiles (`Pool`).

use laravel::db::sqlx::Row as _;
use laravel::model::model;
use serde_json::Value;

use crate::playlist::output::channels::Sql;
use crate::playlist::output::{self, Kind, Playlist};

/// The editor's `playlists` table, as provider profile selection and Redirect mode read it.
#[model(table = "playlists")]
pub struct Pool {
    pub id: i64,
    pub uuid: String,
    pub user_id: i64,
    pub xtream: bool,
    pub xtream_config: Option<Value>,
    pub xtream_status: Option<Value>,
    pub server_timezone: Option<String>,
    pub user_agent: Option<String>,
    pub profiles_enabled: bool,
    pub profiles_redirect: bool,
    pub profiles_redirect_poll_provider: bool,
    pub profiles_redirect_cache_seconds: i32,
    pub profiles_redirect_hold_seconds: i32,
    pub bypass_provider_limits: bool,
    pub enable_provider_affinity: bool,
    pub prefer_media_server_sources: bool,
}

impl Pool {
    /// `usesProfileRedirect()`.
    pub fn uses_profile_redirect(&self) -> bool {
        self.profiles_enabled && self.profiles_redirect
    }

    /// `poolsProfilesThroughProxy()`.
    pub fn pools_profiles_through_proxy(&self) -> bool {
        self.profiles_enabled && !self.profiles_redirect
    }

    /// `pollsProviderForProfileRedirect()`.
    pub fn polls_provider(&self) -> bool {
        self.uses_profile_redirect() && self.xtream && self.profiles_redirect_poll_provider
    }

    pub async fn find_some(id: Option<i64>) -> laravel::Result<Option<Self>> {
        match id {
            Some(id) => Self::query().find(id).await,
            None => Ok(None),
        }
    }
}

/// A playlist a stream is requested through, with the columns the proxy path reads.
#[derive(Debug, Clone)]
pub struct Streaming {
    pub playlist: Playlist,
    pub available_streams: i64,
    pub user_agent: Option<String>,
    pub custom_headers: Option<Value>,
    pub strict_live_ts: bool,
    pub use_sticky_session: bool,
    pub stream_profile_id: Option<i64>,
    pub vod_stream_profile_id: Option<i64>,
    pub proxy_options: Option<Value>,
    /// A standard playlist's own pool settings.
    pub pool: Option<Pool>,
}

impl Streaming {
    pub fn uuid(&self) -> &str {
        &self.playlist.uuid
    }

    /// `$playlist instanceof Playlist && $playlist->profiles_enabled`: the playlist pools
    /// provider profiles itself.
    pub fn own_pool(&self) -> Option<&Pool> {
        self.pool.as_ref().filter(|pool| pool.profiles_enabled)
    }

    pub async fn find(kind: Kind, id: i64) -> laravel::Result<Option<Self>> {
        match output::find(kind, id).await? {
            Some(playlist) => Self::load(playlist).await.map(Some),
            None => Ok(None),
        }
    }

    pub async fn resolve(uuid: &str) -> laravel::Result<Option<Self>> {
        match output::resolve(uuid).await? {
            Some(playlist) => Self::load(playlist).await.map(Some),
            None => Ok(None),
        }
    }

    /// Reads the proxy columns of the playlist's own row (the four tables share them).
    pub async fn load(playlist: Playlist) -> laravel::Result<Self> {
        let table = match playlist.kind {
            Kind::Standard => "playlists",
            Kind::Custom => "custom_playlists",
            Kind::Merged => "merged_playlists",
            Kind::Alias => "playlist_aliases",
        };
        let mut sql = Sql::default();
        sql.push(
            "select available_streams, user_agent, custom_headers, strict_live_ts, use_sticky_session, \
             stream_profile_id, vod_stream_profile_id, proxy_options from ",
        )
        .push(table)
        .push(" where id = ")
        .int(playlist.id);
        let rows = sql.fetch_all().await?;
        let row = rows
            .first()
            .ok_or_else(|| laravel::Error::msg("The playlist no longer exists"))?;
        let pool = match playlist.kind {
            Kind::Standard => Pool::find_some(Some(playlist.id)).await?,
            _ => None,
        };
        Ok(Self {
            available_streams: i64::from(row.try_get::<i32, _>("available_streams")?),
            user_agent: row.try_get("user_agent")?,
            custom_headers: row.try_get("custom_headers")?,
            strict_live_ts: row.try_get::<Option<bool>, _>("strict_live_ts")?.unwrap_or(false),
            use_sticky_session: row.try_get::<Option<bool>, _>("use_sticky_session")?.unwrap_or(false),
            stream_profile_id: row.try_get("stream_profile_id")?,
            vod_stream_profile_id: row.try_get("vod_stream_profile_id")?,
            proxy_options: row.try_get("proxy_options")?,
            pool,
            playlist,
        })
    }

    /// `$playlist->dvrSetting` (an alias inherits its effective playlist's): its id.
    pub async fn dvr_setting_id(&self) -> laravel::Result<Option<i64>> {
        let (column, id) = match (&self.playlist.kind, &self.playlist.alias) {
            (Kind::Standard, _) => ("playlist_id", Some(self.playlist.id)),
            (Kind::Custom, _) => ("custom_playlist_id", Some(self.playlist.id)),
            (Kind::Merged, _) => ("merged_playlist_id", Some(self.playlist.id)),
            (Kind::Alias, Some(alias)) => match (alias.playlist_id, alias.custom_playlist_id, alias.merged_playlist_id)
            {
                (Some(id), _, _) => ("playlist_id", Some(id)),
                (None, Some(id), _) => ("custom_playlist_id", Some(id)),
                (None, None, Some(id)) => ("merged_playlist_id", Some(id)),
                _ => return Ok(None),
            },
            (Kind::Alias, None) => return Ok(None),
        };
        let Some(id) = id else { return Ok(None) };
        let mut sql = Sql::default();
        sql.push("select id from dvr_settings where ")
            .push(column)
            .push(" = ")
            .int(id)
            .push(" limit 1");
        let rows = sql.fetch_all().await?;
        Ok(rows.first().map(|row| row.try_get::<i64, _>("id")).transpose()?)
    }
}
