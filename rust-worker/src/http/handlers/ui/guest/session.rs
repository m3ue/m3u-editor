//! The guest panel's sign-in (`HasGuestAuth` and `GuestPlaylistAuth`): a playlist's Xtream
//! username and password, kept in the session under keys of the playlist's own, so one browser
//! may be signed in to several playlists.

use laravel::session::Session;

use crate::playlist::output::{self, Playlist};
use crate::support::{app_time, hash, settings::GeneralSettings};
use crate::xtream::login::{self, Login};

/// `base64_encode($uuid).'_'`: the prefix of the playlist's session keys.
fn prefix(uuid: &str) -> String {
    format!("{}_", hash::base64_encode(uuid.as_bytes()))
}

/// The username and password the session signed in to the playlist with.
pub(crate) fn credentials(session: &Session, uuid: &str) -> Option<(String, String)> {
    let prefix = prefix(uuid);
    let username: String = session.get(&format!("{prefix}guest_auth_username"))?;
    let password: String = session.get(&format!("{prefix}guest_auth_password"))?;
    (!username.is_empty() && !password.is_empty()).then_some((username, password))
}

/// `PlaylistFacade::authenticate()` for the credentials, when they log in to this very playlist.
pub(crate) async fn login_to(playlist: &Playlist, username: &str, password: &str) -> laravel::Result<Option<Login>> {
    let timezone = GeneralSettings::load().await?.timezone();
    let now = app_time::wall_clock(app_time::instant(), &timezone);
    Ok(login::credentials(username, password, now)
        .await?
        .filter(|login| login.playlist.uuid == playlist.uuid))
}

/// The session's login to the playlist (`isAuthenticated()`), checked again on every request so
/// a disabled or expired login stops working.
pub(crate) async fn current(session: &Session, playlist: &Playlist) -> laravel::Result<Option<Login>> {
    let Some((username, password)) = credentials(session, &playlist.uuid) else {
        return Ok(None);
    };
    login_to(playlist, &username, &password).await
}

/// `tryAuthenticate()`: keeps the credentials when they log in to the playlist.
pub(crate) async fn sign_in(
    session: &Session,
    playlist: &Playlist,
    username: &str,
    password: &str,
) -> laravel::Result<bool> {
    if login_to(playlist, username, password).await?.is_none() {
        return Ok(false);
    }
    let prefix = prefix(&playlist.uuid);
    session.put(&format!("{prefix}guest_auth_username"), username);
    session.put(&format!("{prefix}guest_auth_password"), password);
    Ok(true)
}

/// `logoutGuest()`.
pub(crate) fn sign_out(session: &Session, uuid: &str) {
    let prefix = prefix(uuid);
    session.forget(&format!("{prefix}guest_auth_username"));
    session.forget(&format!("{prefix}guest_auth_password"));
}

/// The uuid's playlist, or `abort(404, 'Playlist not found')`.
pub(crate) async fn playlist(uuid: &str) -> laravel::Result<Playlist> {
    output::resolve(uuid)
        .await?
        .ok_or_else(|| laravel::abort_with(404, "Playlist not found"))
}
