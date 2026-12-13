//! The playlist viewer's Request Content (`GuestRequestContent`, with `ArrSearch` in guest
//! mode and `GuestQueueStatus`): the main UI's search, browse rows and requests over the
//! owner's guest-enabled Sonarr and Radarr servers, and a Playlist Auth's own requests with
//! their download progress. A Playlist Auth's request waits for the owner's approval unless
//! it's auto-approved.

use std::collections::BTreeMap;

use laravel::prelude::*;
use laravel::session::Session;
use laravel_rust_wayfinder::Page;
use serde::Serialize;
use serde_json::Value;

use super::{Guest, GuestShell, can_request_content};
use crate::http::handlers::ui::media::request_content::{
    self as admin, DiscoverRow, RequestInput, RequestOutcome, ResolveQuery, SearchQuery, SearchResult,
};
use crate::media::arr::Arr;
use crate::media::arr_queue::{format_bytes, resolve_status};
use crate::models::{ArrIntegration, MediaRequest};
use crate::playlist::output::{self, Kind, Playlist};
use crate::support::{app_time, json as php};
use crate::xtream::login::Login;

pub(super) fn routes(route: &mut Router) {
    route.get("/playlist/v/{uuid}/request-content", show);
    route.get("/playlist/v/{uuid}/request-content/search", search);
    route.post("/playlist/v/{uuid}/request-content/request", request);
    route.get("/playlist/v/{uuid}/request-content/discover", discover);
    route.get("/playlist/v/{uuid}/request-content/resolve", resolve);
    route.get("/playlist/v/{uuid}/request-content/my-requests", my_requests);
    route.delete("/playlist/v/{uuid}/request-content/my-requests/{record}", dismiss);
}

/// `resolvePlaylistOwnerId()`: the playlist's (an alias's standard playlist's) owner.
async fn owner_id(playlist: &Playlist) -> laravel::Result<Option<i64>> {
    Ok(match (&playlist.kind, &playlist.alias) {
        (Kind::Alias, Some(alias)) => match alias.playlist_id {
            Some(id) => output::find(Kind::Standard, id).await?.map(|standard| standard.user_id),
            None => None,
        },
        (Kind::Alias, None) => None,
        _ => Some(playlist.user_id),
    })
}

/// `getIntegrationsProperty()`: the owner's enabled, guest-enabled servers, by name.
async fn servers(playlist: &Playlist) -> laravel::Result<Vec<ArrIntegration>> {
    let Some(owner) = owner_id(playlist).await? else {
        return Ok(Vec::new());
    };
    ArrIntegration::query()
        .filter(
            ArrIntegration::user_id.eq(owner)
                & ArrIntegration::enabled.eq(true)
                & ArrIntegration::guest_enabled.eq(true),
        )
        .order_by(ArrIntegration::name.asc())
        .get()
        .await
}

/// The page's guest, signed in and allowed to request; else where to go.
async fn request_guest(session: &Session, uuid: &str) -> laravel::Result<Result<(Guest, Login), Response>> {
    let guest = Guest::load(session, uuid).await?;
    let Some(login) = guest.login.clone() else {
        return Ok(Err(Redirect::to(guest.path("live")).into_response()));
    };
    if !can_request_content(&guest.playlist, &login).await? {
        return Err(laravel::abort_with(403, "Forbidden"));
    }
    Ok(Ok((guest, login)))
}

macro_rules! request_guest {
    ($session:expr, $uuid:expr) => {
        match request_guest(&$session, &$uuid).await? {
            Ok(found) => found,
            Err(response) => return Ok(response),
        }
    };
}

#[derive(Page)]
#[page("guest/RequestContent")]
pub struct GuestRequestContent {
    shell: GuestShell,
    /// The playlist the requests add to, for the section's description.
    playlist: String,
    /// How many servers the search covers.
    servers: usize,
    /// Whether TMDB is set up, so the page browses its titles before a search.
    tmdb: bool,
    /// Whether the login is a Playlist Auth's, which lists its own requests.
    tracks_requests: bool,
}

async fn show(Params(uuid): Params<String>, session: Session) -> laravel::Result<Response> {
    let (guest, login) = request_guest!(session, uuid);
    Ok(GuestRequestContent {
        playlist: guest.playlist.name.clone(),
        servers: servers(&guest.playlist).await?.len(),
        tmdb: admin::tmdb().await?.is_some(),
        tracks_requests: login.playlist_auth.is_some(),
        shell: guest.shell().await?,
    }
    .render()
    .into_response())
}

async fn search(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<SearchQuery>,
) -> laravel::Result<Response> {
    let (guest, _) = request_guest!(session, uuid);
    Ok(Json(admin::search_in(&servers(&guest.playlist).await?, &query).await).into_response())
}

async fn discover(Params(uuid): Params<String>, session: Session) -> laravel::Result<Response> {
    let (guest, _) = request_guest!(session, uuid);
    let rows: Vec<DiscoverRow> = admin::discover_for(&servers(&guest.playlist).await?).await?;
    Ok(Json(rows).into_response())
}

async fn resolve(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<ResolveQuery>,
) -> laravel::Result<Response> {
    let (guest, _) = request_guest!(session, uuid);
    let found: Vec<SearchResult> = admin::resolve_in(&servers(&guest.playlist).await?, &query).await?;
    Ok(Json(found).into_response())
}

/// `request()` and `requestDetail()` in guest mode: held for approval unless the Playlist Auth
/// is auto-approved (the owner's own login requests directly).
async fn request(
    Params(uuid): Params<String>,
    session: Session,
    Valid(input): Valid<RequestInput>,
) -> laravel::Result<Response> {
    let (guest, login) = request_guest!(session, uuid);
    let pending_for = login
        .playlist_auth
        .as_ref()
        .filter(|auth| !auth.auto_approve_requests.unwrap_or(false))
        .map(|auth| auth.id);
    let outcome: RequestOutcome = admin::request_on(&servers(&guest.playlist).await?, &input, pending_for).await?;
    Ok(Json(outcome).into_response())
}

/// A request as `GuestQueueStatus` lists it, with its download's progress once approved.
#[derive(Serialize)]
pub struct GuestRequest {
    id: i64,
    title: String,
    status: String,
    integration_name: Option<String>,
    /// How long ago it was requested.
    requested: String,
    episode: Option<String>,
    progress: i64,
    quality: Option<String>,
    protocol: Option<String>,
    size: i64,
    time_left: Option<String>,
    formatted_size: String,
    can_dismiss: bool,
}

/// `GuestQueueStatus::loadQueue()`: the Playlist Auth's 50 latest requests, an approved one
/// matched by title to its server's live queue.
async fn my_requests(Params(uuid): Params<String>, session: Session) -> laravel::Result<Response> {
    let (guest, login) = request_guest!(session, uuid);
    let Some(auth) = login.playlist_auth else {
        return Ok(Json(Vec::<GuestRequest>::new()).into_response());
    };
    let requests = MediaRequest::query()
        .filter(MediaRequest::playlist_auth_id.eq(auth.id))
        .order_by(MediaRequest::requested_at.desc())
        .limit(50)
        .get()
        .await?;
    if requests.is_empty() {
        return Ok(Json(Vec::<GuestRequest>::new()).into_response());
    }
    let ids: Vec<i64> = requests.iter().map(|request| request.arr_integration_id).collect();
    let names: BTreeMap<i64, Option<String>> = ArrIntegration::query()
        .filter(ArrIntegration::id.is_in(ids))
        .get()
        .await?
        .into_iter()
        .map(|integration| (integration.id, integration.name))
        .collect();

    // Only the guest-enabled servers of approved requests are polled
    let allowed = servers(&guest.playlist).await?;
    let mut live: BTreeMap<String, Value> = BTreeMap::new();
    for integration in allowed.iter().filter(|integration| {
        requests
            .iter()
            .any(|request| request.status == "approved" && request.arr_integration_id == integration.id)
    }) {
        let Ok(arr) = Arr::make(integration) else { continue };
        if let Ok(Some(items)) = arr.live_queue().await {
            for item in items {
                let key = php::to_string(&item["title"]).trim().to_lowercase();
                live.insert(key, item);
            }
        }
    }

    let timezone = crate::support::settings::GeneralSettings::load().await?.timezone();
    let now = app_time::instant();
    let text = |item: &Value, key: &str| item.get(key).filter(|value| !value.is_null()).map(php::to_string);
    let items: Vec<GuestRequest> = requests
        .into_iter()
        .map(|request| {
            let found = live.get(&request.title.trim().to_lowercase());
            let status = match (request.status.as_str(), found) {
                ("pending", _) => "pending_approval".to_owned(),
                ("approved", Some(item)) => resolve_status(
                    &php::to_string(&item["status"]),
                    text(item, "trackedDownloadState").as_deref(),
                ),
                (status, _) => status.to_owned(),
            };
            let episode = match found {
                Some(item) => text(item, "episode"),
                None => (request.request_type == "episode").then(|| {
                    format!(
                        "S{:02}E{:02}",
                        request.season_number.unwrap_or(0),
                        request.episode_number.unwrap_or(0)
                    )
                }),
            };
            let size = found.map_or(0, |item| php::int(&item["size"]));
            GuestRequest {
                id: request.id,
                title: request.title.clone(),
                integration_name: names.get(&request.arr_integration_id).cloned().flatten(),
                requested: crate::http::handlers::ui::resource::list::since(request.requested_at, now, &timezone),
                episode,
                progress: found.map_or(0, |item| php::int(&item["progress"])),
                quality: found.and_then(|item| text(item, "quality")),
                protocol: found.and_then(|item| text(item, "protocol")),
                size,
                time_left: found.and_then(|item| text(item, "timeLeft")),
                formatted_size: format_bytes(size),
                can_dismiss: status != "pending_approval",
                status,
            }
        })
        .collect();
    Ok(Json(items).into_response())
}

/// `dismissRequest()`: a decided request of the Playlist Auth's own leaves its list.
async fn dismiss(Params((uuid, id)): Params<(String, i64)>, session: Session) -> laravel::Result<Response> {
    let (_, login) = request_guest!(session, uuid);
    if let Some(auth) = login.playlist_auth {
        MediaRequest::query()
            .filter(
                MediaRequest::id.eq(id)
                    & MediaRequest::playlist_auth_id.eq(auth.id)
                    & MediaRequest::status.is_in(vec!["approved", "rejected"]),
            )
            .delete()
            .await?;
    }
    Ok(Json(serde_json::json!({ "dismissed": true })).into_response())
}
