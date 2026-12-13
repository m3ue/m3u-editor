//! The playlist viewer's AIOStreams (`GuestAioStreams`, `AioStreamsBrowse` in guest mode): the
//! playlist's AIOStreams server's catalogs, search and title details, as the main UI's Browse
//! Catalog page draws them, without "Add to Library". Watching (and Continue Watching) waits
//! for the in-app player, as the main UI's does.

use laravel::prelude::*;
use laravel::session::Session;
use laravel_rust_wayfinder::Page;

use super::{Guest, GuestShell, can_use_aiostreams};
use crate::http::handlers::ui::media::servers::browse::{
    self, BrowseCatalog, RowQuery, SearchQuery, TitleQuery, detail_of, enabled_catalogs, row_of, search_in,
};
use crate::jobs::{AIOSTREAMS_ADD_MAX_ITEMS, AIOSTREAMS_ADD_MAX_SERIES_WITH_LATEST_SEASON};
use crate::xtream::features::{self, Integration};

pub(super) fn routes(route: &mut Router) {
    route.get("/playlist/v/{uuid}/aiostreams", show);
    route.get("/playlist/v/{uuid}/aiostreams/catalog", row);
    route.get("/playlist/v/{uuid}/aiostreams/search", search);
    route.get("/playlist/v/{uuid}/aiostreams/detail", detail);
}

/// The page's guest, signed in and allowed AIOStreams, with the server; else where to go.
async fn aio_guest(session: &Session, uuid: &str) -> laravel::Result<Result<(Guest, Integration), Response>> {
    let guest = Guest::load(session, uuid).await?;
    let Some(login) = guest.login.clone() else {
        return Ok(Err(Redirect::to(guest.path("live")).into_response()));
    };
    if !can_use_aiostreams(&guest.playlist, &login).await? {
        return Err(laravel::abort_with(403, "Forbidden"));
    }
    // `getIntegrationProperty()`: the playlist's (an alias's standard playlist's) server
    let effective = features::effective_playlist(&guest.playlist).await?;
    let integration = features::aiostreams_integration(effective.as_ref())
        .await?
        .or_abort(404)?;
    Ok(Ok((guest, integration)))
}

macro_rules! aio_guest {
    ($session:expr, $uuid:expr) => {
        match aio_guest(&$session, &$uuid).await? {
            Ok(found) => found,
            Err(response) => return Ok(response),
        }
    };
}

#[derive(Page)]
#[page("guest/AioStreams")]
pub struct GuestAioStreams {
    shell: GuestShell,
    catalogs: Vec<BrowseCatalog>,
    max_items: i64,
    max_series_with_latest_season: i64,
}

async fn show(Params(uuid): Params<String>, session: Session) -> laravel::Result<Response> {
    let (guest, integration) = aio_guest!(session, uuid);
    Ok(GuestAioStreams {
        shell: guest.shell().await?,
        catalogs: enabled_catalogs(&integration, None),
        max_items: AIOSTREAMS_ADD_MAX_ITEMS as i64,
        max_series_with_latest_season: AIOSTREAMS_ADD_MAX_SERIES_WITH_LATEST_SEASON as i64,
    }
    .render()
    .into_response())
}

async fn row(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<RowQuery>,
) -> laravel::Result<Response> {
    let (_, integration) = aio_guest!(session, uuid);
    let page: browse::CatalogPage = row_of(&integration, &query).await?;
    Ok(Json(page).into_response())
}

async fn search(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<SearchQuery>,
) -> laravel::Result<Response> {
    let (_, integration) = aio_guest!(session, uuid);
    Ok(Json(search_in(&integration, &query).await?).into_response())
}

async fn detail(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<TitleQuery>,
) -> laravel::Result<Response> {
    let (_, integration) = aio_guest!(session, uuid);
    Ok(Json(detail_of(integration, &query).await?).into_response())
}
