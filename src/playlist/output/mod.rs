//! A playlist's public outputs (`PlaylistGenerateController`): the playlist a uuid names, of
//! any of the four kinds, with the settings its outputs read, its logins, and the channels
//! and episodes it lists, in output order.

pub mod alias;
pub mod auth;
pub mod channels;
pub mod epg;
pub mod m3u;
pub mod mediaflow;
pub mod numbering;
pub mod series;
pub mod urls;
mod xmltv_file;

use laravel::time::Timestamp;
use serde_json::Value;

use crate::models::{
    Bouquet, OutputCustomPlaylist, OutputMergedPlaylist, OutputPlaylist, OutputPlaylistAlias, OutputUser,
};
use crate::support::json;

pub use alias::Alias;

/// What a uuid names, in the order `PlaylistService::resolvePlaylistByUuid()` looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Standard,
    Merged,
    Custom,
    Alias,
}

impl Kind {
    /// The kind a morph alias names.
    pub fn from_morph(morph: &str) -> Option<Self> {
        Some(match morph {
            "playlist" => Self::Standard,
            "merged_playlist" => Self::Merged,
            "custom_playlist" => Self::Custom,
            "alias" => Self::Alias,
            _ => return None,
        })
    }

    /// The kind's table.
    pub fn table(self) -> &'static str {
        match self {
            Self::Standard => "playlists",
            Self::Merged => "merged_playlists",
            Self::Custom => "custom_playlists",
            Self::Alias => "playlist_aliases",
        }
    }

    /// The morph alias of the kind (`AppServiceProvider`'s `Relation::morphMap()`).
    pub fn morph(self) -> &'static str {
        match self {
            Self::Standard => "playlist",
            Self::Merged => "merged_playlist",
            Self::Custom => "custom_playlist",
            Self::Alias => "alias",
        }
    }
}

/// `PlaylistChannelId`: what a playlist's channels are identified by (tvg-id).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdChannelBy {
    TvgId,
    /// The provider's own id before its TVG ID, as the default was before 0.14.10 (#1980).
    SourceId,
    ChannelId,
    Name,
    Number,
    Title,
}

impl IdChannelBy {
    fn parse(value: Option<&str>) -> Self {
        match value {
            Some("source_id") => Self::SourceId,
            Some("channel_id") => Self::ChannelId,
            Some("name") => Self::Name,
            Some("number") => Self::Number,
            Some("title") => Self::Title,
            _ => Self::TvgId,
        }
    }
}

/// `DefaultAuthMode`: the owner's own login (`HasDefaultAuth`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultAuthMode {
    Disabled,
    Uuid,
    Custom,
}

impl DefaultAuthMode {
    fn parse(value: Option<&str>) -> Self {
        match value {
            Some("disabled") => Self::Disabled,
            Some("custom") => Self::Custom,
            _ => Self::Uuid,
        }
    }
}

/// The settings that number and fill a playlist's outputs. An alias takes them from the
/// playlist it targets (`PlaylistAlias::get*Attribute()`).
#[derive(Debug, Clone)]
pub struct Numbering {
    pub include_vod_in_m3u: bool,
    pub include_series_in_m3u: bool,
    pub id_channel_by: IdChannelBy,
    pub auto_channel_increment: bool,
    pub channel_start: i64,
    pub force_channel_numbering: bool,
    pub sort_by_channel_number: bool,
}

/// The playlist's owner.
#[derive(Debug, Clone)]
pub struct Owner {
    pub id: i64,
    pub name: String,
    pub can_use_proxy: bool,
    pub is_admin: bool,
    pub permissions: Vec<String>,
    pub created_at: Option<Timestamp>,
}

impl Owner {
    /// `User::hasPermission()`: admins hold every permission.
    pub fn has_permission(&self, permission: &str) -> bool {
        self.is_admin || self.permissions.iter().any(|held| held == permission)
    }
}

/// The dummy EPG settings (an alias reads its target playlist's).
#[derive(Debug, Clone)]
pub struct DummyEpg {
    pub enabled: bool,
    /// Minutes per programme (`(int) ($playlist->dummy_epg_length ?? 120)`).
    pub length: i64,
    pub days: i64,
    pub category: bool,
    /// The fallback order's truthy `method`s.
    pub fallback_order: Vec<Value>,
}

impl DummyEpg {
    fn new(
        enabled: bool,
        length: Option<&str>,
        days: Option<i16>,
        category: bool,
        fallback_order: Option<&Value>,
    ) -> Self {
        Self {
            enabled,
            length: crate::support::numbers::int(length.unwrap_or("120")),
            days: days.map_or(5, i64::from),
            category,
            fallback_order: items(fallback_order)
                .iter()
                .filter_map(|entry| entry.get("method").cloned())
                .filter(crate::support::json::truthy)
                .collect(),
        }
    }

    /// An alias without a target playlist.
    fn orphan_alias() -> Self {
        Self {
            enabled: false,
            length: 120,
            days: 5,
            category: false,
            fallback_order: Vec::new(),
        }
    }
}

/// A playlist as its outputs see it.
#[derive(Debug, Clone)]
pub struct Playlist {
    pub kind: Kind,
    pub id: i64,
    pub user_id: i64,
    pub uuid: String,
    pub name: String,
    pub owner: Option<Owner>,
    pub m3u_enabled: bool,
    pub hdhr_enabled: bool,
    pub xmltv_enabled: bool,
    pub dummy_epg: DummyEpg,
    /// The `enable_proxy` accessor: the column, and only while the owner may use the proxy.
    pub enable_proxy: bool,
    pub enable_logo_proxy: bool,
    /// Columns an alias doesn't have (they read as null there).
    pub output_tvg_type: bool,
    pub disable_m3u_xtream_format: bool,
    pub disable_catchup: bool,
    pub is_network_playlist: bool,
    pub streams: Option<i32>,
    pub numbering: Numbering,
    pub default_auth_mode: DefaultAuthMode,
    pub default_auth_password: Option<String>,
    /// The playlist's own `xtream_config` (standard playlists).
    pub xtream_config: Option<Value>,
    pub alias: Option<Alias>,
    /// Whether the Xtream API answers for the playlist (`xapi_enabled`).
    pub xapi_enabled: bool,
    pub internal_auth_secret: Option<String>,
    /// The provider's last account status (standard playlists and aliases).
    pub xtream_status: Option<Value>,
    pub aiostreams_integration_id: Option<i64>,
}

/// A uuid's playlist (`PlaylistService::resolvePlaylistByUuid()`), or `None`.
pub async fn resolve(uuid: &str) -> laravel::Result<Option<Playlist>> {
    if let Some(row) = OutputPlaylist::query()
        .filter(OutputPlaylist::uuid.eq(uuid))
        .first()
        .await?
    {
        return Ok(Some(standard(row).await?));
    }
    if let Some(row) = OutputMergedPlaylist::query()
        .filter(OutputMergedPlaylist::uuid.eq(uuid))
        .first()
        .await?
    {
        return Ok(Some(merged(row).await?));
    }
    if let Some(row) = OutputCustomPlaylist::query()
        .filter(OutputCustomPlaylist::uuid.eq(uuid))
        .first()
        .await?
    {
        return Ok(Some(custom(row).await?));
    }
    if let Some(row) = OutputPlaylistAlias::query()
        .filter(OutputPlaylistAlias::uuid.eq(uuid))
        .first()
        .await?
    {
        return Ok(Some(alias_playlist(row).await?));
    }
    Ok(None)
}

impl Playlist {
    /// `getInternalAuthPassword()`: the password the owner's own stream URLs carry.
    pub fn internal_password(&self) -> String {
        crate::xtream::login::internal_auth_password(
            &self.uuid,
            match self.default_auth_mode {
                DefaultAuthMode::Disabled => Some("disabled"),
                DefaultAuthMode::Custom => Some("custom"),
                DefaultAuthMode::Uuid => None,
            },
            self.internal_auth_secret.as_deref(),
        )
    }
}

/// A playlist by its kind and id (a Playlist Auth's assignment), or `None`.
pub async fn find(kind: Kind, id: i64) -> laravel::Result<Option<Playlist>> {
    Ok(match kind {
        Kind::Standard => match OutputPlaylist::query().find(id).await? {
            Some(row) => Some(standard(row).await?),
            None => None,
        },
        Kind::Custom => match OutputCustomPlaylist::query().find(id).await? {
            Some(row) => Some(custom(row).await?),
            None => None,
        },
        Kind::Merged => match OutputMergedPlaylist::query().find(id).await? {
            Some(row) => Some(merged(row).await?),
            None => None,
        },
        Kind::Alias => match OutputPlaylistAlias::query().find(id).await? {
            Some(row) => Some(alias_playlist(row).await?),
            None => None,
        },
    })
}

async fn merged(row: OutputMergedPlaylist) -> laravel::Result<Playlist> {
    let numbering = Numbering::direct(
        row.include_vod_in_m3u,
        row.include_series_in_m3u,
        row.id_channel_by.as_deref(),
        row.auto_channel_increment,
        row.channel_start,
        row.force_channel_numbering,
        row.sort_by_channel_number,
    );
    let owner = owner(row.user_id).await?;
    Ok(Playlist {
        kind: Kind::Merged,
        id: row.id,
        user_id: row.user_id,
        uuid: row.uuid,
        name: row.name,
        enable_proxy: row.enable_proxy && owner.as_ref().is_some_and(|owner| owner.can_use_proxy),
        owner,
        m3u_enabled: row.m3u_enabled,
        hdhr_enabled: row.hdhr_enabled,
        xmltv_enabled: row.xmltv_enabled,
        dummy_epg: DummyEpg::new(
            row.dummy_epg,
            row.dummy_epg_length.as_deref(),
            row.dummy_epg_days,
            false,
            row.dummy_epg_fallback_order.as_ref(),
        ),
        enable_logo_proxy: row.enable_logo_proxy,
        output_tvg_type: row.output_tvg_type,
        disable_m3u_xtream_format: row.disable_m3u_xtream_format,
        disable_catchup: false,
        is_network_playlist: false,
        streams: row.streams,
        numbering,
        default_auth_mode: DefaultAuthMode::parse(row.default_auth_mode.as_deref()),
        default_auth_password: row.default_auth_password,
        xtream_config: None,
        alias: None,
        xapi_enabled: row.xapi_enabled.unwrap_or(false),
        internal_auth_secret: row.internal_auth_secret,
        xtream_status: None,
        aiostreams_integration_id: row.aiostreams_integration_id,
    })
}

async fn standard(row: OutputPlaylist) -> laravel::Result<Playlist> {
    let owner = owner(row.user_id).await?;
    Ok(Playlist {
        kind: Kind::Standard,
        id: row.id,
        user_id: row.user_id,
        uuid: row.uuid,
        name: row.name,
        enable_proxy: row.enable_proxy && owner.as_ref().is_some_and(|owner| owner.can_use_proxy),
        owner,
        m3u_enabled: row.m3u_enabled,
        hdhr_enabled: row.hdhr_enabled,
        xmltv_enabled: row.xmltv_enabled,
        dummy_epg: DummyEpg::new(
            row.dummy_epg,
            row.dummy_epg_length.as_deref(),
            row.dummy_epg_days,
            row.dummy_epg_category,
            row.dummy_epg_fallback_order.as_ref(),
        ),
        enable_logo_proxy: row.enable_logo_proxy,
        output_tvg_type: row.output_tvg_type,
        disable_m3u_xtream_format: row.disable_m3u_xtream_format,
        disable_catchup: row.disable_catchup,
        is_network_playlist: row.is_network_playlist,
        streams: row.streams,
        numbering: Numbering::direct(
            row.include_vod_in_m3u,
            row.include_series_in_m3u,
            row.id_channel_by.as_deref(),
            row.auto_channel_increment,
            row.channel_start,
            row.force_channel_numbering,
            row.sort_by_channel_number,
        ),
        default_auth_mode: DefaultAuthMode::parse(row.default_auth_mode.as_deref()),
        default_auth_password: row.default_auth_password,
        xtream_config: row.xtream_config.filter(|config| !config.is_null()),
        alias: None,
        xapi_enabled: row.xapi_enabled.unwrap_or(false),
        internal_auth_secret: row.internal_auth_secret,
        xtream_status: row.xtream_status.filter(|status| !status.is_null()),
        aiostreams_integration_id: row.aiostreams_integration_id,
    })
}

async fn custom(row: OutputCustomPlaylist) -> laravel::Result<Playlist> {
    let owner = owner(row.user_id).await?;
    Ok(Playlist {
        kind: Kind::Custom,
        id: row.id,
        user_id: row.user_id,
        uuid: row.uuid,
        name: row.name,
        enable_proxy: row.enable_proxy && owner.as_ref().is_some_and(|owner| owner.can_use_proxy),
        owner,
        m3u_enabled: row.m3u_enabled,
        hdhr_enabled: row.hdhr_enabled,
        xmltv_enabled: row.xmltv_enabled,
        dummy_epg: DummyEpg::new(
            row.dummy_epg,
            row.dummy_epg_length.as_deref(),
            row.dummy_epg_days,
            false,
            row.dummy_epg_fallback_order.as_ref(),
        ),
        enable_logo_proxy: row.enable_logo_proxy,
        output_tvg_type: row.output_tvg_type,
        disable_m3u_xtream_format: row.disable_m3u_xtream_format,
        disable_catchup: false,
        is_network_playlist: false,
        streams: row.streams,
        numbering: Numbering::direct(
            row.include_vod_in_m3u,
            row.include_series_in_m3u,
            row.id_channel_by.as_deref(),
            row.auto_channel_increment,
            row.channel_start,
            row.force_channel_numbering,
            row.sort_by_channel_number,
        ),
        default_auth_mode: DefaultAuthMode::parse(row.default_auth_mode.as_deref()),
        default_auth_password: row.default_auth_password,
        xtream_config: None,
        alias: None,
        xapi_enabled: row.xapi_enabled.unwrap_or(false),
        internal_auth_secret: row.internal_auth_secret,
        xtream_status: None,
        aiostreams_integration_id: row.aiostreams_integration_id,
    })
}

async fn alias_playlist(row: OutputPlaylistAlias) -> laravel::Result<Playlist> {
    let owner = owner(row.user_id).await?;

    // `getEffectivePlaylist()`: the playlist, else the custom playlist, else the merged one
    let mut target_xtream_config = None;
    let mut custom_playlist_uuid = None;
    let mut numbering = None;
    let mut dummy_epg = None;
    if let Some(id) = row.playlist_id
        && let Some(target) = OutputPlaylist::query().find(id).await?
    {
        dummy_epg = Some(DummyEpg::new(
            target.dummy_epg,
            target.dummy_epg_length.as_deref(),
            target.dummy_epg_days,
            target.dummy_epg_category,
            target.dummy_epg_fallback_order.as_ref(),
        ));
        target_xtream_config = target.xtream_config.clone().filter(|config| !config.is_null());
        numbering = Some(Numbering::through_alias(
            target.include_vod_in_m3u,
            target.include_series_in_m3u,
            target.id_channel_by.as_deref(),
            target.auto_channel_increment,
            target.channel_start,
            target.force_channel_numbering,
            target.sort_by_channel_number,
        ));
    }
    if let Some(id) = row.custom_playlist_id
        && let Some(target) = OutputCustomPlaylist::query().find(id).await?
    {
        custom_playlist_uuid = Some(target.uuid.clone());
        dummy_epg = dummy_epg.or_else(|| {
            Some(DummyEpg::new(
                target.dummy_epg,
                target.dummy_epg_length.as_deref(),
                target.dummy_epg_days,
                false,
                target.dummy_epg_fallback_order.as_ref(),
            ))
        });
        numbering = numbering.or(Some(Numbering::through_alias(
            target.include_vod_in_m3u,
            target.include_series_in_m3u,
            target.id_channel_by.as_deref(),
            target.auto_channel_increment,
            target.channel_start,
            target.force_channel_numbering,
            target.sort_by_channel_number,
        )));
    }
    if numbering.is_none()
        && let Some(id) = row.merged_playlist_id
        && let Some(target) = OutputMergedPlaylist::query().find(id).await?
    {
        dummy_epg = Some(DummyEpg::new(
            target.dummy_epg,
            target.dummy_epg_length.as_deref(),
            target.dummy_epg_days,
            false,
            target.dummy_epg_fallback_order.as_ref(),
        ));
        numbering = Some(Numbering::through_alias(
            target.include_vod_in_m3u,
            target.include_series_in_m3u,
            target.id_channel_by.as_deref(),
            target.auto_channel_increment,
            target.channel_start,
            target.force_channel_numbering,
            target.sort_by_channel_number,
        ));
    }

    let bouquets = if row.playlist_id.is_some() || row.custom_playlist_id.is_some() || row.merged_playlist_id.is_some()
    {
        let ids: Vec<i64> = laravel::db::table("bouquet_playlist_alias")
            .filter(laravel::db::col("playlist_alias_id").eq(row.id))
            .pluck("bouquet_id")
            .await?;
        if ids.is_empty() {
            Vec::new()
        } else {
            Bouquet::query().filter(Bouquet::id.is_in(ids)).get().await?
        }
    } else {
        Vec::new()
    };

    let alias = Alias::new(
        &row,
        bouquets,
        custom_playlist_uuid,
        target_xtream_config,
        owner.as_ref().map(|owner| owner.can_use_proxy).unwrap_or(false),
    );
    Ok(Playlist {
        kind: Kind::Alias,
        id: row.id,
        user_id: row.user_id,
        uuid: row.uuid,
        name: row.name,
        enable_proxy: row.enable_proxy && owner.as_ref().is_some_and(|owner| owner.can_use_proxy),
        owner,
        m3u_enabled: row.m3u_enabled,
        hdhr_enabled: row.hdhr_enabled,
        xmltv_enabled: row.xmltv_enabled,
        dummy_epg: dummy_epg.unwrap_or_else(DummyEpg::orphan_alias),
        enable_logo_proxy: row.enable_logo_proxy,
        output_tvg_type: false,
        disable_m3u_xtream_format: false,
        disable_catchup: false,
        is_network_playlist: false,
        streams: row.streams,
        numbering: numbering.unwrap_or_else(Numbering::orphan_alias),
        default_auth_mode: DefaultAuthMode::parse(row.default_auth_mode.as_deref()),
        default_auth_password: row.default_auth_password.clone(),
        xtream_config: None,
        alias: Some(alias),
        xapi_enabled: row.xapi_enabled.unwrap_or(false),
        internal_auth_secret: row.internal_auth_secret.clone(),
        xtream_status: row.xtream_status.clone().filter(|status| !status.is_null()),
        aiostreams_integration_id: None,
    })
}

impl Numbering {
    /// A standard, custom or merged playlist's own columns, as their casts read them.
    #[allow(clippy::too_many_arguments)]
    fn direct(
        include_vod: Option<bool>,
        include_series: Option<bool>,
        id_channel_by: Option<&str>,
        auto_channel_increment: bool,
        channel_start: Option<i32>,
        force_channel_numbering: bool,
        sort_by_channel_number: bool,
    ) -> Self {
        Self {
            include_vod_in_m3u: include_vod.unwrap_or(false),
            include_series_in_m3u: include_series.unwrap_or(false),
            id_channel_by: IdChannelBy::parse(id_channel_by),
            auto_channel_increment,
            channel_start: i64::from(channel_start.unwrap_or(0)),
            force_channel_numbering,
            sort_by_channel_number,
        }
    }

    /// The target's columns as an alias's accessors read them (`channel_start ?? 1`).
    #[allow(clippy::too_many_arguments)]
    fn through_alias(
        include_vod: Option<bool>,
        include_series: Option<bool>,
        id_channel_by: Option<&str>,
        auto_channel_increment: bool,
        channel_start: Option<i32>,
        force_channel_numbering: bool,
        sort_by_channel_number: bool,
    ) -> Self {
        Self {
            channel_start: i64::from(channel_start.unwrap_or(1)),
            ..Self::direct(
                include_vod,
                include_series,
                id_channel_by,
                auto_channel_increment,
                channel_start,
                force_channel_numbering,
                sort_by_channel_number,
            )
        }
    }

    /// An alias without a target: its accessors' defaults.
    fn orphan_alias() -> Self {
        Self {
            include_vod_in_m3u: false,
            include_series_in_m3u: false,
            id_channel_by: IdChannelBy::ChannelId,
            auto_channel_increment: false,
            channel_start: 1,
            force_channel_numbering: false,
            sort_by_channel_number: false,
        }
    }
}

async fn owner(user_id: i64) -> laravel::Result<Option<Owner>> {
    Ok(OutputUser::query().find(user_id).await?.map(|user| Owner {
        can_use_proxy: can_use_proxy(&user),
        is_admin: user.is_admin.unwrap_or(false),
        permissions: user
            .permissions
            .as_ref()
            .and_then(Value::as_array)
            .map(|permissions| {
                permissions
                    .iter()
                    .filter_map(|permission| permission.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        created_at: user.created_at,
        id: user.id,
        name: user.name,
    }))
}

/// `User::canUseProxy()`: the proxy integration is on (`M3U_PROXY_INTEGRATION_ENABLED`), and
/// the user is an admin or holds the `use_proxy` permission.
pub(crate) fn can_use_proxy(user: &OutputUser) -> bool {
    if !proxy_integration_enabled() {
        return false;
    }
    user.is_admin.unwrap_or(false)
        || user
            .permissions
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|permissions| permissions.iter().any(|permission| permission == "use_proxy"))
}

/// `config('proxy.proxy_integration_enabled', true)` from `env('M3U_PROXY_INTEGRATION_ENABLED',
/// true)`, by PHP truthiness.
pub(crate) fn proxy_integration_enabled() -> bool {
    match crate::config::editor().proxy_integration_enabled {
        None => true,
        Some(value) => match value.trim().to_lowercase().as_str() {
            "true" | "(true)" => true,
            "false" | "(false)" | "" | "(empty)" | "null" | "(null)" | "0" => false,
            _ => true,
        },
    }
}

/// `now()->greaterThanOrEqualTo($expiresAt)` for a `datetime` cast column (stored in the
/// editor's timezone).
pub fn has_expired(expires_at: Option<Timestamp>, now: Timestamp) -> bool {
    expires_at.is_some_and(|expires_at| now >= expires_at)
}

/// A JSON array's items (`(array) $value` for the list shapes the outputs read).
pub(crate) fn items(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.values().cloned().collect(),
        _ => Vec::new(),
    }
}

/// `filled()` on a JSON value.
pub(crate) fn filled(value: Option<&Value>) -> bool {
    value.is_some_and(json::filled)
}
