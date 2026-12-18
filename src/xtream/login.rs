//! Xtream logins (`XtreamLoginAuthenticator`, `PlaylistService::authenticate()` and
//! `PlaylistCredentialResolver::resolveDefaultLogin()`): which playlist a username and
//! password unlock, and how.

use hmac::{Hmac, KeyInit, Mac};
use laravel::db::{self, col};
use laravel::time::Timestamp;
use serde_json::Value;
use sha2::Sha256;

use crate::models::{OutputCustomPlaylist, OutputMergedPlaylist, OutputPlaylist, OutputPlaylistAlias, PlaylistAuth};
use crate::playlist::output::{self, Kind, Playlist, has_expired};
use crate::support::json;

/// How a login matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    /// A Playlist Auth assigned to the playlist.
    PlaylistAuth,
    /// An alias's own username and password.
    AliasAuth,
    /// The owner's default login (owner name and UUID or custom password, or the internal
    /// token).
    OwnerAuth,
}

impl AuthMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PlaylistAuth => "playlist_auth",
            Self::AliasAuth => "alias_auth",
            Self::OwnerAuth => "owner_auth",
        }
    }
}

/// An authenticated Xtream request: the playlist it answers for and the login used.
#[derive(Debug, Clone)]
pub struct Login {
    pub playlist: Playlist,
    pub method: AuthMethod,
    pub username: String,
    pub password: String,
    /// The enabled, unexpired Playlist Auth behind a `playlist_auth` login.
    pub playlist_auth: Option<PlaylistAuth>,
}

impl Login {
    pub fn is_guest(&self) -> bool {
        self.method == AuthMethod::PlaylistAuth
    }
}

/// `XtreamLoginAuthenticator::authenticate()` then `activePlaylistAuth()`: the login, or
/// `None` when the credentials unlock nothing (or the playlist's Xtream output is off).
pub async fn authenticate(
    username: Option<&Value>,
    password: Option<&Value>,
    now: Timestamp,
) -> laravel::Result<Option<Login>> {
    let (Some(Value::String(username)), Some(Value::String(password))) = (username, password) else {
        return Ok(None);
    };
    Ok(credentials(username, password, now)
        .await?
        .filter(|login| login.playlist.xapi_enabled))
}

/// `PlaylistService::authenticate()` then `activePlaylistAuth()`, whether or not the
/// playlist's Xtream output is on.
pub async fn credentials(username: &str, password: &str, now: Timestamp) -> laravel::Result<Option<Login>> {
    let Some((playlist, method)) = resolve(username, password, now).await? else {
        return Ok(None);
    };
    let playlist_auth = match method {
        AuthMethod::PlaylistAuth => active_playlist_auth(username, password, now).await?,
        _ => None,
    };
    Ok(Some(Login {
        playlist,
        method,
        username: username.to_owned(),
        password: password.to_owned(),
        playlist_auth,
    }))
}

/// `PlaylistService::authenticate()`: a Playlist Auth's assigned playlist, else an
/// unexpired alias's own login, else the owner's default login.
async fn resolve(username: &str, password: &str, now: Timestamp) -> laravel::Result<Option<(Playlist, AuthMethod)>> {
    if !json::filled(&Value::String(username.into())) || !json::filled(&Value::String(password.into())) {
        return Ok(None);
    }

    if let Some(auth) = matching_playlist_auth(username, password).await?
        && !has_expired(auth.expires_at, now)
        && let Some(playlist) = assigned_playlist(auth.id).await?
    {
        return Ok(Some((playlist, AuthMethod::PlaylistAuth)));
    }

    if let Some(alias) = OutputPlaylistAlias::query()
        .filter(OutputPlaylistAlias::username.eq(username) & OutputPlaylistAlias::password.eq(password))
        .first()
        .await?
        && !has_expired(alias.expires_at, now)
        && let Some(playlist) = output::find(Kind::Alias, alias.id).await?
    {
        return Ok(Some((playlist, AuthMethod::AliasAuth)));
    }

    Ok(default_login(username, password)
        .await?
        .map(|playlist| (playlist, AuthMethod::OwnerAuth)))
}

/// `PlaylistCredentialResolver::resolve()`: an active Playlist Auth's assigned playlist, else
/// the owner's default login (no alias logins).
pub async fn resolve_credentials(username: &str, password: &str, now: Timestamp) -> laravel::Result<Option<Playlist>> {
    if let Some(auth) = matching_playlist_auth(username, password).await?
        && !has_expired(auth.expires_at, now)
        && let Some(playlist) = assigned_playlist(auth.id).await?
    {
        return Ok(Some(playlist));
    }
    default_login(username, password).await
}

/// The first enabled Playlist Auth with these credentials (expired or not).
async fn matching_playlist_auth(username: &str, password: &str) -> laravel::Result<Option<PlaylistAuth>> {
    PlaylistAuth::query()
        .filter(
            PlaylistAuth::username.eq(username) & PlaylistAuth::password.eq(password) & PlaylistAuth::enabled.eq(true),
        )
        .first()
        .await
}

/// `activePlaylistAuth()`: the enabled Playlist Auth with these credentials, while unexpired.
pub async fn active_playlist_auth(
    username: &str,
    password: &str,
    now: Timestamp,
) -> laravel::Result<Option<PlaylistAuth>> {
    Ok(matching_playlist_auth(username, password)
        .await?
        .filter(|auth| auth.expires_at.is_none_or(|expires_at| expires_at > now)))
}

/// `PlaylistAuth::getAssignedModel()`: the playlist its one `authenticatables` row names.
pub(crate) async fn assigned_playlist(playlist_auth_id: i64) -> laravel::Result<Option<Playlist>> {
    let row = db::table("authenticatables")
        .select(["authenticatable_type", "authenticatable_id"])
        .filter(col("playlist_auth_id").eq(playlist_auth_id))
        .first::<(String, i64)>()
        .await?;
    match row.and_then(|(morph, id)| Kind::from_morph(&morph).map(|kind| (kind, id))) {
        Some((kind, id)) => output::find(kind, id).await,
        None => Ok(None),
    }
}

/// `resolveDefaultLogin()`: across the four playlist kinds, the first whose owner is the
/// username and whose default password (or internal token) is the password.
pub async fn default_login(username: &str, password: &str) -> laravel::Result<Option<Playlist>> {
    default_login_among(
        username,
        password,
        &[Kind::Standard, Kind::Merged, Kind::Custom, Kind::Alias],
    )
    .await
}

/// `resolveDefaultLogin($username, $password, $types)`: limited to these kinds.
pub async fn default_login_among(username: &str, password: &str, kinds: &[Kind]) -> laravel::Result<Option<Playlist>> {
    if username.is_empty() || password.is_empty() {
        return Ok(None);
    }
    let token_uuid = uuid_from_internal_token(password);

    for kind in kinds.iter().copied() {
        for id in candidates(kind, password, token_uuid.as_deref()).await? {
            let Some(playlist) = output::find(kind, id).await? else {
                continue;
            };
            let owner_matches = playlist.owner.as_ref().is_some_and(|owner| owner.name == username);
            let password_matches = output::auth::default_credentials(&playlist)
                .is_some_and(|credentials| credentials.password == password)
                || (token_uuid.is_some()
                    && internal_token(&playlist.uuid, playlist.internal_auth_secret.as_deref()) == password);
            if owner_matches && password_matches {
                return Ok(Some(playlist));
            }
        }
    }
    Ok(None)
}

/// The rows the default login's SQL narrows to, in the order the database returns them.
async fn candidates(kind: Kind, password: &str, token_uuid: Option<&str>) -> laravel::Result<Vec<i64>> {
    macro_rules! ids {
        ($model:ident) => {{
            let mut filter = ($model::default_auth_mode.eq("uuid") & $model::uuid.eq(password))
                | ($model::default_auth_mode.eq("custom") & $model::default_auth_password.eq(password));
            if let Some(token_uuid) = token_uuid {
                filter |= $model::uuid.eq(token_uuid);
            }
            $model::query()
                .filter(filter)
                .get()
                .await?
                .into_iter()
                .map(|row| row.id)
                .collect()
        }};
    }
    Ok(match kind {
        Kind::Standard => ids!(OutputPlaylist),
        Kind::Merged => ids!(OutputMergedPlaylist),
        Kind::Custom => ids!(OutputCustomPlaylist),
        Kind::Alias => ids!(OutputPlaylistAlias),
    })
}

/// `HasDefaultAuth::getInternalAuthPassword()`: the UUID under UUID login (the default
/// mode), else the internal token.
pub fn internal_auth_password(uuid: &str, default_auth_mode: Option<&str>, secret: Option<&str>) -> String {
    if matches!(default_auth_mode, Some("disabled" | "custom")) {
        internal_token(uuid, secret)
    } else {
        uuid.to_owned()
    }
}

/// `PlaylistCredentialResolver::internalToken()`: `{uuid}_{signature}`, the signature an
/// `APP_KEY` HMAC of the UUID and the playlist's secret.
pub fn internal_token(uuid: &str, secret: Option<&str>) -> String {
    let key = laravel::config().app.key.clone().unwrap_or_default();
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key.as_bytes()).expect("HMAC takes any key length");
    mac.update(format!("default-auth:{uuid}:{}", secret.unwrap_or("")).as_bytes());
    let signature = hex::encode(mac.finalize().into_bytes());
    format!("{uuid}_{}", &signature[..32])
}

/// The UUID an internal-token password carries (`/^(.+)_[0-9a-f]{32}$/`).
fn uuid_from_internal_token(password: &str) -> Option<String> {
    let (uuid, signature) = password.rsplit_once('_')?;
    let valid = !uuid.is_empty()
        && signature.len() == 32
        && signature
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    valid.then(|| uuid.to_owned())
}
