//! The playlist viewer (the old guest panel at `/playlist/v/{uuid}`): a playlist's own viewers
//! sign in with its Xtream username and password (`session`), then browse its Live TV guide.
//! Its pages draw in the guest layout (`resources/js/layouts/guest-layout.tsx`), with the
//! navigation the login reaches (`GuestShell`).

mod content;
pub(crate) mod session;

use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::session::Session;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;

use crate::models::{ArrIntegration, MediaServerIntegration};
use crate::playlist::output::{self, Kind, Playlist, channels};
use crate::xtream::features;
use crate::xtream::login::{AuthMethod, Login};

pub(super) fn routes(route: &mut Router) {
    route.get("/playlist/v/{uuid}", home);
    route.get("/playlist/v/{uuid}/live", live);
    route.post("/playlist/v/{uuid}/login", login);
    route.post("/playlist/v/{uuid}/logout", logout);
    content::routes(route);
}

/// The guest layout's header: the playlist and the pages the login reaches.
#[typescript]
#[derive(Serialize)]
pub struct GuestShell {
    uuid: String,
    name: String,
    signed_in: bool,
    nav: Vec<GuestNav>,
}

/// A navigation entry (the panel's top navigation), with its count badge.
#[typescript]
#[derive(Serialize)]
pub struct GuestNav {
    /// `live`, `vod`, `series`, `dvr`, `dvr-rules`, `browse-shows`, `request-content` or
    /// `aiostreams`: the page's slug, which picks its icon.
    key: &'static str,
    label: String,
    href: String,
    badge: Option<String>,
}

/// What the guide viewer reads: the playlist's guide, playable with the session's login.
#[typescript]
#[derive(Serialize)]
pub struct GuestViewer {
    api_url: String,
    groups_api_url: Option<String>,
    channel_url: Option<String>,
}

/// Live TV (`GuestDashboard`): the sign-in form, else the playlist's guide.
#[derive(Page)]
#[page("guest/Live")]
pub struct Live {
    shell: GuestShell,
    /// The guide, once signed in.
    viewer: Option<GuestViewer>,
    /// The username the session last signed in with, to fill the form.
    username: String,
}

/// A guest page's playlist and the session's login to it.
pub(crate) struct Guest {
    pub playlist: Playlist,
    pub login: Option<Login>,
}

impl Guest {
    pub(crate) async fn load(session: &Session, uuid: &str) -> laravel::Result<Self> {
        let playlist = session::playlist(uuid).await?;
        let login = session::current(session, &playlist).await?;
        Ok(Self { playlist, login })
    }

    /// `GuestPlaylistAuth`: a page other than Live TV sends a guest back there to sign in.
    pub(crate) fn path(&self, page: &str) -> String {
        format!("/playlist/v/{}/{page}", self.playlist.uuid)
    }

    /// The header, with each page the login reaches and its count.
    pub(crate) async fn shell(&self) -> laravel::Result<GuestShell> {
        let mut nav = vec![GuestNav {
            key: "live",
            label: crate::support::lang::get("Live TV"),
            href: self.path("live"),
            badge: None,
        }];
        if let Some(login) = &self.login {
            let live = channels::related(&self.playlist)
                .await?
                .filter(col("channels.enabled").eq(true) & col("channels.is_vod").eq(false))
                .count()
                .await?;
            nav[0].badge = Some(live.to_string());
            let vod = channels::related(&self.playlist)
                .await?
                .filter(col("channels.enabled").eq(true) & col("channels.is_vod").eq(true))
                .count()
                .await?;
            nav.push(GuestNav {
                key: "vod",
                label: crate::support::lang::get("VOD"),
                href: self.path("vod"),
                badge: Some(vod.to_string()),
            });
            let series = output::series::scope(&self.playlist).await?.count().await?;
            nav.push(GuestNav {
                key: "series",
                label: crate::support::lang::get("Series"),
                href: self.path("series"),
                badge: Some(series.to_string()),
            });
            if can_use_dvr(&self.playlist, login).await? {
                for (key, label) in [
                    ("dvr", "DVR"),
                    ("dvr-rules", "Recording Rules"),
                    ("browse-shows", "Browse Shows"),
                ] {
                    nav.push(GuestNav {
                        key,
                        label: crate::support::lang::get(label),
                        href: self.path(key),
                        badge: None,
                    });
                }
            }
            if can_request_content(&self.playlist, login).await? {
                nav.push(GuestNav {
                    key: "request-content",
                    label: crate::support::lang::get("Request Content"),
                    href: self.path("request-content"),
                    badge: None,
                });
            }
            if can_use_aiostreams(&self.playlist, login).await? {
                nav.push(GuestNav {
                    key: "aiostreams",
                    label: crate::support::lang::get("AIOStreams"),
                    href: self.path("aiostreams"),
                    badge: None,
                });
            }
        }
        Ok(GuestShell {
            uuid: self.playlist.uuid.clone(),
            name: self.playlist.name.clone(),
            signed_in: self.login.is_some(),
            nav,
        })
    }
}

fn home_path(uuid: &str) -> String {
    format!("/playlist/v/{uuid}/live")
}

/// `HasGuestDvr::guestCanAccessDvr()`: the DVR gate for a Playlist Auth's login or the owner's
/// own (an alias's login reaches no recordings).
pub(crate) async fn can_use_dvr(playlist: &Playlist, login: &Login) -> laravel::Result<bool> {
    if !matches!(login.method, AuthMethod::PlaylistAuth | AuthMethod::OwnerAuth) {
        return Ok(false);
    }
    let effective = features::effective_playlist(playlist).await?;
    features::dvr_granted(effective.as_ref(), login).await
}

/// `GuestRequestContent::canAccess()`: the request settings of the playlist (an alias's
/// standard playlist), a Playlist Auth's own switch, and a guest-enabled Arr server of the
/// owner's.
pub(crate) async fn can_request_content(playlist: &Playlist, login: &Login) -> laravel::Result<bool> {
    // `$playlist->id` for any kind, as the panel read it
    let playlist_id = match (&playlist.kind, &playlist.alias) {
        (Kind::Alias, Some(alias)) => alias.playlist_id,
        (Kind::Alias, None) => None,
        _ => Some(playlist.id),
    };
    let Some(playlist_id) = playlist_id else {
        return Ok(false);
    };
    let enabled: Option<Option<bool>> = db::table("playlist_request_settings")
        .select(["enabled"])
        .filter(col("playlist_id").eq(playlist_id))
        .first()
        .await?;
    if !enabled.flatten().unwrap_or(false) {
        return Ok(false);
    }
    let owner = match playlist.kind {
        Kind::Alias => match output::find(Kind::Standard, playlist_id).await? {
            Some(standard) => standard.user_id,
            None => return Ok(false),
        },
        _ => playlist.user_id,
    };
    if login.method == AuthMethod::PlaylistAuth
        && !login
            .playlist_auth
            .as_ref()
            .is_some_and(|auth| auth.request_enabled.unwrap_or(false))
    {
        return Ok(false);
    }
    ArrIntegration::query()
        .filter(
            ArrIntegration::user_id.eq(owner)
                & ArrIntegration::enabled.eq(true)
                & ArrIntegration::guest_enabled.eq(true),
        )
        .exists()
        .await
}

/// `GuestAioStreams::canAccess()`: AIOStreams on, the playlist's (an alias's standard
/// playlist's) enabled AIOStreams server, and a Playlist Auth's own switch.
pub(crate) async fn can_use_aiostreams(playlist: &Playlist, login: &Login) -> laravel::Result<bool> {
    if !features::aiostreams_config_enabled() {
        return Ok(false);
    }
    let actual = match (&playlist.kind, &playlist.alias) {
        (Kind::Alias, Some(alias)) => match alias.playlist_id {
            Some(id) => output::find(Kind::Standard, id).await?,
            None => None,
        },
        (Kind::Alias, None) => None,
        _ => Some(playlist.clone()),
    };
    let Some(integration_id) = actual.and_then(|actual| actual.aiostreams_integration_id) else {
        return Ok(false);
    };
    let enabled = MediaServerIntegration::query()
        .filter(
            MediaServerIntegration::id.eq(integration_id)
                & MediaServerIntegration::kind.eq("aiostreams")
                & MediaServerIntegration::enabled.eq(true),
        )
        .exists()
        .await?;
    Ok(enabled
        && (login.method != AuthMethod::PlaylistAuth
            || login
                .playlist_auth
                .as_ref()
                .is_some_and(|auth| auth.aiostreams_enabled.unwrap_or(false))))
}

/// The panel's home: Live TV.
async fn home(Params(uuid): Params<String>) -> laravel::Result<Redirect> {
    session::playlist(&uuid).await?;
    Ok(Redirect::to(home_path(&uuid)))
}

async fn live(Params(uuid): Params<String>, session: Session) -> laravel::Result<laravel::inertia::Page> {
    let guest = Guest::load(&session, &uuid).await?;
    let viewer = guest.login.as_ref().map(|_| GuestViewer {
        api_url: format!("/api/epg/playlist/{}/data", guest.playlist.uuid),
        groups_api_url: Some(format!("/api/epg/playlist/{}/groups", guest.playlist.uuid)),
        channel_url: None,
    });
    let username = session::credentials(&session, &guest.playlist.uuid)
        .map(|(username, _)| username)
        .unwrap_or_default();
    Ok(Live {
        shell: guest.shell().await?,
        viewer,
        username,
    }
    .render())
}

#[laravel::input]
#[validate(anyone)]
pub struct Credentials {
    #[validate(required, label = "Username")]
    username: String,
    #[validate(required, label = "Password")]
    password: String,
}

/// `login()`: signs in, else "Invalid credentials." under the form.
async fn login(
    Params(uuid): Params<String>,
    session: Session,
    Valid(input): Valid<Credentials>,
) -> laravel::Result<Redirect> {
    let playlist = session::playlist(&uuid).await?;
    if !session::sign_in(&session, &playlist, &input.username, &input.password).await? {
        let mut errors = laravel::validation::InvalidInput::new();
        errors.add("username", crate::support::lang::get("Invalid credentials."));
        return Err(errors.into());
    }
    Ok(Redirect::to(home_path(&uuid)))
}

/// `logout()`.
async fn logout(Params(uuid): Params<String>, session: Session) -> laravel::Result<Redirect> {
    session::sign_out(&session, &uuid);
    Ok(Redirect::to(home_path(&uuid)))
}
