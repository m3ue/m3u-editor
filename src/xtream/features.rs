//! What a login may use beyond the Xtream basics (`resolveM3uEditorFeatures()` and the gates
//! behind it): DVR, content requests, AIOStreams, the proxy and its profiles, and library
//! publishing.

use laravel::db::{self, Condition, col};
use laravel::model::model;
use serde_json::{Value, json};

use super::Login;
use crate::models::ArrIntegration;
use crate::playlist::output::alias::ContentType;
use crate::playlist::output::{self, Kind, Playlist};
use crate::support::json;

#[model(table = "dvr_settings")]
pub struct DvrSetting {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub custom_playlist_id: Option<i64>,
    pub merged_playlist_id: Option<i64>,
    pub user_id: Option<i64>,
    pub enabled: Option<bool>,
}

#[model(table = "playlist_request_settings")]
pub struct RequestSetting {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub custom_playlist_id: Option<i64>,
    pub merged_playlist_id: Option<i64>,
    pub enabled: Option<bool>,
}

#[model(table = "media_server_integrations")]
pub struct Integration {
    pub id: i64,
    pub name: Option<String>,
    pub r#type: Option<String>,
    pub user_id: Option<i64>,
    pub enabled: Option<bool>,
    pub manifest_url: Option<String>,
    pub aiostreams_catalogs: Option<Value>,
    pub aiostreams_logo: Option<String>,
    pub aiostreams_enable_all_catalogs: Option<bool>,
    pub aiostreams_selected_catalog_ids: Option<Value>,
    pub aiostreams_tmdb_enrich: Option<bool>,
    /// The id prefixes the manifest's `meta` resource serves (`null` before a sync).
    pub aiostreams_meta_id_prefixes: Option<Value>,
    /// The default match profile for movies, and for series.
    pub aiostreams_movie_profile_id: Option<i64>,
    pub aiostreams_series_profile_id: Option<i64>,
}

impl Integration {
    /// `manifest_base_url`: the manifest URL without `/manifest.json` and trailing slashes.
    pub fn manifest_base_url(&self) -> Option<String> {
        let url = self.manifest_url.as_deref().filter(|url| !url.is_empty())?;
        let lower = url.to_ascii_lowercase();
        let base = if lower.ends_with("/manifest.json") {
            &url[..url.len() - "/manifest.json".len()]
        } else {
            url
        };
        Some(base.trim_end_matches('/').to_owned())
    }
}

#[model(table = "stream_profiles")]
pub struct StreamProfile {
    pub id: i64,
    pub user_id: Option<i64>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub format: Option<String>,
}

/// `resolveEffectivePlaylist()`: an alias's target (playlist, else custom, else merged), or
/// the playlist itself.
pub async fn effective_playlist(playlist: &Playlist) -> laravel::Result<Option<Playlist>> {
    let Some(alias) = playlist.alias.as_ref().filter(|_| playlist.kind == Kind::Alias) else {
        return Ok(Some(playlist.clone()));
    };
    for (kind, id) in [
        (Kind::Standard, alias.playlist_id),
        (Kind::Custom, alias.custom_playlist_id),
        (Kind::Merged, alias.merged_playlist_id),
    ] {
        if let Some(id) = id
            && let Some(target) = output::find(kind, id).await?
        {
            return Ok(Some(target));
        }
    }
    Ok(None)
}

/// The playlist's own setting row (`dvrSetting`, `requestSetting`): its column by kind.
macro_rules! own_setting {
    ($model:ident, $playlist:expr) => {{
        let playlist: &Playlist = $playlist;
        let filter = match playlist.kind {
            Kind::Standard => $model::playlist_id.eq(playlist.id),
            Kind::Custom => $model::custom_playlist_id.eq(playlist.id),
            Kind::Merged => $model::merged_playlist_id.eq(playlist.id),
            Kind::Alias => return Ok(None),
        };
        $model::query().filter(filter).first().await
    }};
}

pub async fn dvr_setting(playlist: &Playlist) -> laravel::Result<Option<DvrSetting>> {
    own_setting!(DvrSetting, playlist)
}

pub async fn request_setting(playlist: &Playlist) -> laravel::Result<Option<RequestSetting>> {
    own_setting!(RequestSetting, playlist)
}

/// `DvrAccessScope::settingIdsForPlaylist()`: the playlist's own DVR setting, and for a custom
/// or merged playlist the settings of the playlists behind it.
pub async fn dvr_setting_ids(playlist: &Playlist) -> laravel::Result<Vec<i64>> {
    let own = dvr_setting(playlist).await?.map(|setting| setting.id);
    if playlist.kind == Kind::Standard {
        return Ok(own.into_iter().collect());
    }
    let source_ids: Vec<i64> = match playlist.kind {
        Kind::Merged => {
            db::table("merged_playlist_playlist")
                .filter(
                    col("merged_playlist_id").eq(playlist.id)
                        & (col("include_live").eq(true) | col("include_vod").eq(true) | col("include_series").eq(true)),
                )
                .pluck("playlist_id")
                .await?
        }
        _ => {
            db::table("channels")
                .join(
                    "channel_custom_playlist",
                    col("channels.id").eq(col("channel_custom_playlist.channel_id")),
                )
                .filter(
                    col("channel_custom_playlist.custom_playlist_id").eq(playlist.id)
                        & col("channels.playlist_id").is_not_null(),
                )
                .distinct()
                .pluck("channels.playlist_id")
                .await?
        }
    };
    let mut ids: Vec<i64> = if source_ids.is_empty() {
        Vec::new()
    } else {
        DvrSetting::query()
            .filter(DvrSetting::playlist_id.is_in(source_ids))
            .get()
            .await?
            .into_iter()
            .map(|setting| setting.id)
            .collect()
    };
    ids.extend(own);
    let mut unique = Vec::new();
    for id in ids {
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    Ok(unique)
}

/// The playlist, when it serves only some of the channels recorded by the DVR settings behind it:
/// a custom playlist (or an alias of one), or an alias that limits its live groups. Its
/// recordings are limited to those channels too, though they're filed under the source playlist.
pub fn limited_playlist(playlist: &Playlist) -> Option<&Playlist> {
    let limited = match &playlist.alias {
        Some(alias) if playlist.kind == Kind::Alias => {
            alias.custom_playlist_id.is_some() || alias.is_content_filtered(ContentType::Live)
        }
        _ => playlist.kind == Kind::Custom,
    };
    limited.then_some(playlist)
}

/// The DVR setting of a limited playlist's own, whose recordings are all its channels': a custom
/// playlist's. An alias that limits its live groups has none.
pub async fn own_dvr_setting_id(limited: &Playlist) -> laravel::Result<Option<i64>> {
    let filtered = limited
        .alias
        .as_ref()
        .is_some_and(|alias| alias.is_content_filtered(ContentType::Live));
    if filtered {
        return Ok(None);
    }
    match effective_playlist(limited).await? {
        Some(playlist) => Ok(dvr_setting(&playlist).await?.map(|setting| setting.id)),
        None => Ok(None),
    }
}

/// `DvrAccessScope::scopeToLogin()`: which recordings or rules a login may reach, on the columns
/// of `table` (an alias with its dot, or empty): a guest's own, or (for any other login on a
/// limited playlist) those of the channels it serves. `None` when it reaches them all.
pub async fn recording_scope(
    playlist: &Playlist,
    playlist_auth_id: Option<i64>,
    table: &str,
) -> laravel::Result<Option<Condition>> {
    let column = |name: &str| col(format!("{table}{name}").as_str());
    if let Some(auth_id) = playlist_auth_id {
        return Ok(Some(column("playlist_auth_id").eq(auth_id)));
    }
    let Some(limited) = limited_playlist(playlist) else {
        return Ok(None);
    };
    let served = output::channels::related(limited).await?.select(["channels.id"]);
    let mut scope = column("channel_id").is_in(served);
    if let Some(own) = own_dvr_setting_id(limited).await? {
        scope |= column("dvr_setting_id").eq(own);
    }
    Ok(Some(scope))
}

/// The recordings a login may reach, on the columns of `table`: those on a DVR setting its
/// playlist uses that are in its `recording_scope()`. `None` when the playlist uses none.
pub async fn reachable_recordings(
    playlist: &Playlist,
    playlist_auth_id: Option<i64>,
    table: &str,
) -> laravel::Result<Option<Condition>> {
    let Some(effective) = effective_playlist(playlist).await? else {
        return Ok(None);
    };
    let setting_ids = dvr_setting_ids(&effective).await?;
    if setting_ids.is_empty() {
        return Ok(None);
    }
    let on_settings = col(format!("{table}dvr_setting_id").as_str()).is_in(setting_ids);
    let scope = recording_scope(playlist, playlist_auth_id, table).await?;
    Ok(Some(scope.into_iter().fold(on_settings, |all, scope| all & scope)))
}

/// `DvrCapabilityGate::granted()` over the settings (`DvrAccessScope::grantedForSettingIds()`).
pub async fn dvr_granted(effective: Option<&Playlist>, login: &Login) -> laravel::Result<bool> {
    let Some(effective) = effective else {
        return Ok(false);
    };
    let ids = dvr_setting_ids(effective).await?;
    if ids.is_empty() || !dvr_enabled() || !proxy_integration_enabled() {
        return Ok(false);
    }
    let any_enabled = DvrSetting::query()
        .filter(DvrSetting::id.is_in(ids))
        .get()
        .await?
        .iter()
        .any(|setting| setting.enabled.unwrap_or(false));
    if !any_enabled {
        return Ok(false);
    }
    Ok(!login.is_guest()
        || login
            .playlist_auth
            .as_ref()
            .is_some_and(|auth| auth.dvr_enabled.unwrap_or(false)))
}

/// `requestsFeatureEnabled()`.
pub async fn requests_enabled(effective: Option<&Playlist>, login: &Login) -> laravel::Result<bool> {
    if !login.is_guest()
        || !login
            .playlist_auth
            .as_ref()
            .is_some_and(|auth| auth.request_enabled.unwrap_or(false))
    {
        return Ok(false);
    }
    let Some(effective) = effective else {
        return Ok(false);
    };
    if !request_setting(effective)
        .await?
        .is_some_and(|setting| setting.enabled.unwrap_or(false))
    {
        return Ok(false);
    }
    Ok(!guest_arr_integrations(effective.user_id).await?.is_empty())
}

/// `ContentRequestService::integrations()`: the owner's enabled, guest-enabled Arr apps by name.
pub async fn guest_arr_integrations(user_id: i64) -> laravel::Result<Vec<ArrIntegration>> {
    ArrIntegration::query()
        .filter(
            ArrIntegration::user_id.eq(user_id)
                & ArrIntegration::enabled.eq(true)
                & ArrIntegration::guest_enabled.eq(true),
        )
        .order_by(ArrIntegration::name)
        .get()
        .await
}

/// `ContentRequestService::contentTypes()`.
pub async fn request_content_types(effective: &Playlist) -> laravel::Result<Vec<&'static str>> {
    let types: Vec<String> = guest_arr_integrations(effective.user_id)
        .await?
        .into_iter()
        .filter_map(|integration| integration.r#type)
        .collect();
    Ok([("movie", "radarr"), ("series", "sonarr")]
        .into_iter()
        .filter(|(_, integration)| types.iter().any(|kind| kind == integration))
        .map(|(content, _)| content)
        .collect())
}

/// `AIOStreamsAuthorizationService::isEnabled()`.
pub async fn aiostreams_enabled(effective: Option<&Playlist>, login: &Login) -> laravel::Result<bool> {
    let Some(integration) = aiostreams_integration(effective).await? else {
        return Ok(false);
    };
    if !integration.enabled.unwrap_or(false) {
        return Ok(false);
    }
    Ok(!login.is_guest()
        || login
            .playlist_auth
            .as_ref()
            .is_some_and(|auth| auth.aiostreams_enabled.unwrap_or(false)))
}

/// The effective playlist's AIOStreams integration.
pub async fn aiostreams_integration(effective: Option<&Playlist>) -> laravel::Result<Option<Integration>> {
    match effective.and_then(|playlist| playlist.aiostreams_integration_id) {
        Some(id) => Integration::query().find(id).await,
        None => Ok(None),
    }
}

/// `resolveAIOStreamsData()`.
pub async fn aiostreams_data(effective: Option<&Playlist>, features: &[&str]) -> laravel::Result<Vec<Value>> {
    if !aiostreams_config_enabled() || !features.contains(&"aiostreams") {
        return Ok(Vec::new());
    }
    let Some(integration) = aiostreams_integration(effective)
        .await?
        .filter(|integration| integration.enabled.unwrap_or(false))
    else {
        return Ok(Vec::new());
    };
    Ok(vec![json!({
        "id": integration.id,
        "name": integration.name,
        "logo": integration.aiostreams_logo,
        "catalogs": filter_catalogs(&integration),
        "actions": {
            "catalog": "get_aiostreams_catalog",
            "meta": "get_aiostreams_meta",
            "streams": "get_aiostreams_streams",
        },
    })])
}

/// `filterAIOStreamsCatalogs()`.
pub fn filter_catalogs(integration: &Integration) -> Value {
    let all = integration
        .aiostreams_catalogs
        .clone()
        .filter(|value| !value.is_null())
        .unwrap_or(json!([]));
    if integration.aiostreams_enable_all_catalogs.unwrap_or(false) {
        return all;
    }
    let selected: Vec<String> = output::items(integration.aiostreams_selected_catalog_ids.as_ref())
        .iter()
        .map(json::to_string)
        .collect();
    let filtered: Vec<Value> = output::items(Some(&all))
        .into_iter()
        .filter(|catalog| {
            let key = format!(
                "{}_{}",
                catalog.get("id").map(json::to_string).unwrap_or_default(),
                catalog.get("type").map(json::to_string).unwrap_or_default()
            );
            selected.contains(&key)
        })
        .collect();
    json!(filtered)
}

/// `canAdvertiseProxyFeature()`.
pub fn proxy_feature(login: &Login) -> bool {
    if !login.playlist.owner.as_ref().is_some_and(|owner| owner.can_use_proxy) {
        return false;
    }
    !login.is_guest()
        || login
            .playlist_auth
            .as_ref()
            .is_some_and(|auth| auth.proxy_enabled.unwrap_or(false))
}

/// `resolveProxyData()`.
pub async fn proxy_data(login: &Login, features: &[&str]) -> laravel::Result<Option<Value>> {
    if !features.contains(&"proxy") {
        return Ok(None);
    }
    let forced = login.playlist.enable_proxy;
    let mut filter = StreamProfile::user_id.eq(login.playlist.user_id);
    if login.is_guest() {
        let auth = login.playlist_auth.as_ref();
        let access = auth
            .and_then(|auth| auth.proxy_profile_access.clone())
            .unwrap_or_else(|| "all".into());
        if access == "none" {
            return Ok(Some(json!({ "forced": forced, "profiles": [] })));
        }
        if access == "selected" {
            let allowed: Vec<i64> = output::items(auth.and_then(|auth| auth.proxy_stream_profile_ids.as_ref()))
                .iter()
                .map(json::int)
                .collect();
            if allowed.is_empty() {
                return Ok(Some(json!({ "forced": forced, "profiles": [] })));
            }
            filter &= StreamProfile::id.is_in(allowed);
        }
    }
    let profiles: Vec<Value> = StreamProfile::query()
        .filter(filter)
        .order_by(StreamProfile::name)
        .get()
        .await?
        .into_iter()
        .map(|profile| {
            json!({
                "id": profile.id,
                "name": profile.name,
                "description": profile.description,
                "format": profile.format,
            })
        })
        .collect();
    Ok(Some(json!({ "forced": forced, "profiles": profiles })))
}

/// `canAdvertiseLibraryPublishing()` / `libraryPublishingAuthorized()`.
pub async fn library_publishing(effective: Option<&Playlist>, login: &Login) -> laravel::Result<bool> {
    let Some(effective) = effective else {
        return Ok(false);
    };
    if !effective
        .owner
        .as_ref()
        .is_some_and(|owner| owner.has_permission("use_integrations"))
    {
        return Ok(false);
    }
    if !matches!(
        login.method,
        super::AuthMethod::OwnerAuth | super::AuthMethod::PlaylistAuth
    ) {
        return Ok(false);
    }
    if login.is_guest()
        && !login
            .playlist_auth
            .as_ref()
            .is_some_and(|auth| auth.library_publishing_enabled.unwrap_or(false))
    {
        return Ok(false);
    }
    Ok(Integration::query()
        .filter(
            Integration::user_id.eq(effective.user_id) & Integration::r#type.eq("emby") & Integration::enabled.eq(true),
        )
        .first()
        .await?
        .is_some())
}

/// `config('dvr.dvr_enabled')` (`DVR_ENABLED`, default on).
pub fn dvr_enabled() -> bool {
    crate::config::editor()
        .dvr_enabled
        .as_deref()
        .is_none_or(php_env_truthy)
}

/// `config('proxy.proxy_integration_enabled')`.
pub fn proxy_integration_enabled() -> bool {
    crate::config::editor()
        .proxy_integration_enabled
        .as_deref()
        .is_none_or(php_env_truthy)
}

/// `config('services.aiostreams.enabled')`: `env('AIOSTREAMS_ENABLED', true) !== false`.
pub fn aiostreams_config_enabled() -> bool {
    crate::config::editor()
        .aiostreams_enabled
        .as_deref()
        .is_none_or(|value| !matches!(value.trim().to_lowercase().as_str(), "false" | "(false)"))
}

/// An `env()` value's PHP truthiness.
pub fn php_env_truthy(value: &str) -> bool {
    !matches!(
        value.trim().to_lowercase().as_str(),
        "false" | "(false)" | "" | "(empty)" | "null" | "(null)" | "0"
    )
}
