//! `PlaylistGenerateController::resolveOutputAuth()`: who may read a playlist's M3U and HDHR
//! outputs.

use laravel::db::{self, col};
use laravel::time::Timestamp;

use super::{DefaultAuthMode, Kind, Playlist, has_expired};
use crate::models::PlaylistAuth;

/// The login a request matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

/// Whether the credentials sent may read the outputs, and the login they matched (`None` for
/// the public UUID login).
///
/// Unexpired Playlist Auths (or, with none enabled, an unexpired alias's own login) always
/// work. Otherwise the default login decides: UUID login keeps the outputs public while no
/// auths are assigned (an expired or disabled one still counts), Custom Password needs the
/// owner's name and the password, and Disabled needs an auth.
pub async fn resolve(
    playlist: &Playlist,
    username: Option<&str>,
    password: Option<&str>,
    now: Timestamp,
) -> laravel::Result<(bool, Option<Credentials>)> {
    let auths = assigned_auths(playlist).await?;

    let mut assigned = !auths.is_empty();
    let any_enabled = auths.iter().any(|auth| auth.enabled == Some(true));
    let mut usable: Vec<Credentials> = auths
        .into_iter()
        .filter(|auth| auth.enabled == Some(true) && !has_expired(auth.expires_at, now))
        .map(|auth| Credentials {
            username: auth.username,
            password: auth.password,
        })
        .collect();

    // With no enabled auths, an alias's own login stands in
    if !any_enabled
        && playlist.kind == Kind::Alias
        && let Some(alias) = &playlist.alias
        && let Some((username, password)) = alias.auth_object()
    {
        assigned = true;
        usable = if has_expired(alias.expires_at, now) {
            Vec::new()
        } else {
            vec![Credentials { username, password }]
        };
    }

    if let Some(matched) = usable
        .into_iter()
        .find(|auth| username == Some(auth.username.as_str()) && password == Some(auth.password.as_str()))
    {
        return Ok((true, Some(matched)));
    }

    if playlist.default_auth_mode == DefaultAuthMode::Uuid {
        return Ok((!assigned, None));
    }

    if let Some(default) = default_credentials(playlist)
        && username == Some(default.username.as_str())
        && password == Some(default.password.as_str())
    {
        return Ok((true, Some(default)));
    }
    Ok((false, None))
}

/// The enabled Playlist Auths assigned to the playlist (`playlistAuths()->where('enabled', true)`).
async fn enabled_auths(playlist: &Playlist) -> laravel::Result<Vec<PlaylistAuth>> {
    Ok(assigned_auths(playlist)
        .await?
        .into_iter()
        .filter(|assigned| assigned.enabled == Some(true))
        .collect())
}

/// Every Playlist Auth assigned to the playlist (`playlistAuths`), in id order.
pub async fn assigned_auths(playlist: &Playlist) -> laravel::Result<Vec<PlaylistAuth>> {
    let ids: Vec<i64> = db::table("authenticatables")
        .filter(col("authenticatable_id").eq(playlist.id) & col("authenticatable_type").eq(playlist.kind.morph()))
        .pluck("playlist_auth_id")
        .await?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    PlaylistAuth::query()
        .filter(PlaylistAuth::id.is_in(ids))
        .order_by(PlaylistAuth::id.asc())
        .get()
        .await
}

/// `PlaylistService::getOutputCredentials()`: the login the playlist's URLs carry. The first
/// enabled, unexpired Playlist Auth, else an unexpired alias's own login, else the owner's
/// Custom Password login. UUID login needs none, and a disabled default login has none.
pub async fn output_credentials(playlist: &Playlist, now: Timestamp) -> laravel::Result<Option<Credentials>> {
    if let Some(auth) = enabled_auths(playlist)
        .await?
        .into_iter()
        .find(|auth| !has_expired(auth.expires_at, now))
    {
        return Ok(Some(Credentials {
            username: auth.username,
            password: auth.password,
        }));
    }
    if playlist.kind == Kind::Alias
        && let Some(alias) = &playlist.alias
        && let Some((username, password)) = alias.auth_object()
        && !has_expired(alias.expires_at, now)
    {
        return Ok(Some(Credentials { username, password }));
    }
    Ok(match playlist.default_auth_mode {
        DefaultAuthMode::Custom => default_credentials(playlist),
        _ => None,
    })
}

/// `getDefaultAuthCredentials()`: the owner's name and default password, unless the default
/// login is unavailable.
pub fn default_credentials(playlist: &Playlist) -> Option<Credentials> {
    let password = match playlist.default_auth_mode {
        DefaultAuthMode::Uuid => Some(playlist.uuid.clone()),
        DefaultAuthMode::Custom => playlist
            .default_auth_password
            .clone()
            .filter(|password| !password.trim().is_empty()),
        DefaultAuthMode::Disabled => None,
    }?;
    Some(Credentials {
        username: playlist.owner.as_ref()?.name.clone(),
        password,
    })
}
