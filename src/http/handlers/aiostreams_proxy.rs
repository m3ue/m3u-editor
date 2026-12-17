//! `AIOStreamsProxyController`: a login's AIOStreams catalog pages, title meta and stream
//! candidates as Stremio JSON, the candidates swapped for signed live proxy URLs.

use laravel::prelude::*;
use serde_json::Value;

use super::xtream::reply_response;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};
use crate::xtream::aiostreams::{self, Playback};
use crate::xtream::{Context, Reply, login};

pub(super) fn routes(router: &mut Router) {
    router.get(
        "/{username}/{password}/aiostreams/{integration}/{action}/{kind}/{file}",
        |Params((username, password, integration, action, kind, file)): Params<(
            String,
            String,
            String,
            String,
            String,
            String,
        )>,
         request: Request| handle(request, username, password, integration, action, kind, file),
    );
}

#[allow(clippy::too_many_arguments)]
async fn handle(
    request: Request,
    username: String,
    password: String,
    integration: String,
    action: String,
    kind: String,
    file: String,
) -> laravel::Result<Response> {
    // `{integration}` is `[0-9]+` and the last segment `{id}.json`
    let (Some(id), Some(integration_id)) = (
        file.strip_suffix(".json").filter(|id| !id.is_empty()),
        integration
            .chars()
            .all(|character| character.is_ascii_digit())
            .then(|| integration.parse::<i64>().ok())
            .flatten(),
    ) else {
        return Ok(crate::http::exceptions::route_not_found(&request));
    };
    if !matches!(action.as_str(), "catalog" | "meta" | "stream") {
        return Ok(crate::http::exceptions::route_not_found(&request));
    }

    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let now = app_time::instant();
    // `authorizedIntegrationForCredentials()`: the playlist's login (its Xtream output on or
    // not), a Playlist Auth's only while active
    let login = login::credentials(&username, &password, app_time::wall_clock(now, &timezone))
        .await?
        .filter(|login| !login.is_guest() || login.playlist_auth.is_some());
    let integration = match &login {
        Some(login) => aiostreams::authorized_integration(login, integration_id).await?,
        None => None,
    };
    let (Some(login), Some(integration)) = (login, integration) else {
        return Ok(reply_response(Reply::error(401, "Unauthorized")));
    };

    let input = super::xtream::input(&request);
    let root_url = crate::http::root_url(&request);
    let environment = crate::playlist::output::m3u::Environment::new(root_url.clone(), settings.clone());
    let context = Context {
        login,
        input,
        settings,
        timezone,
        now,
        root_url,
        base_url: environment.base_url,
    };
    let filled = |key: &str| {
        context
            .input
            .filled(key)
            .then(|| context.input.get(key).map(php::to_string).unwrap_or_default())
    };
    let reply = match action.as_str() {
        "catalog" => {
            let skip = context
                .input
                .get("skip")
                .filter(|value| !value.is_null())
                .map_or(0, |value| match value {
                    Value::Array(_) | Value::Object(_) => 1,
                    value => php::int(value),
                });
            aiostreams::catalog(&integration, &kind, id, skip, filled("search"), filled("genre")).await
        }
        "meta" => aiostreams::meta(&context, &integration, &kind, id).await,
        _ => aiostreams::streams(&context, &integration, &kind, id, Playback::Live).await,
    };
    Ok(reply_response(reply))
}
