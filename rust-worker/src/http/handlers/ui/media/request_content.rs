//! Request Content (`RequestContent`, in the Media Servers cluster at
//! `/media-server-integrations/request-content`): the `ArrSearch` component's search across the
//! user's enabled Sonarr and Radarr servers and its requests (a movie, or a series' picked
//! seasons), as JSON routes the page calls. The servers' requests are `crate::media::arr::Arr`'s.

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::media::arr::Arr;
use crate::models::{ArrIntegration, User};
use crate::support::lang;

const PATH: &str = "/media-server-integrations/request-content";

pub(super) fn routes(route: &mut Router) {
    route.get(PATH, show);
    route.get(&format!("{PATH}/search"), search);
    route.post(&format!("{PATH}/request"), request);
}

/// `canAccess()`.
fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.has_permission("use_integrations"), 403)
}

/// `getIntegrationsForSearchProperty()`: the user's enabled servers, by name.
async fn integrations(user: &User) -> laravel::Result<Vec<ArrIntegration>> {
    ArrIntegration::query()
        .filter(ArrIntegration::user_id.eq(user.id) & ArrIntegration::enabled.eq(true))
        .order_by(ArrIntegration::name.asc())
        .get()
        .await
}

#[derive(Page)]
#[page("request-content/Index")]
pub struct Index {
    title: String,
    /// How many enabled servers the search covers.
    servers: usize,
    /// The Sonarr & Radarr page, to add one when there are none.
    servers_url: String,
}

pub async fn show(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    Ok(Index {
        title: lang::get("Search & Request Movies / TV Shows"),
        servers: integrations(&user).await?.len(),
        servers_url: "/media-server-integrations/arr".to_owned(),
    }
    .render())
}

#[laravel::query]
#[derive(Debug, Default)]
pub struct SearchQuery {
    #[serde(default)]
    q: String,
}

/// A result: the lookup's title (`parseSearchResponse()`) and the server that found it.
#[derive(Serialize)]
pub struct SearchResult {
    #[serde(flatten)]
    item: Value,
    #[serde(rename = "integrationId")]
    integration_id: i64,
    #[serde(rename = "integrationName")]
    integration_name: String,
    #[serde(rename = "integrationType")]
    integration_type: String,
}

/// `search()`: every enabled server's lookup at once; a server that fails is skipped.
pub async fn search(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<SearchQuery>,
) -> laravel::Result<Json<Vec<SearchResult>>> {
    access(&user)?;
    let term = query.q.trim().to_owned();
    if term.chars().count() < 2 {
        return Ok(Json(Vec::new()));
    }
    let servers = integrations(&user).await?;
    let found = futures_util::future::join_all(servers.iter().map(|integration| {
        let term = term.clone();
        async move {
            let items = match Arr::make(integration) {
                Ok(arr) => arr.search(&term).await,
                Err(error) => Err(error),
            };
            match items {
                Ok(items) => items,
                Err(error) => {
                    tracing::warn!(
                        integration_id = integration.id,
                        "ArrSearch: integration search failed: {error}"
                    );
                    Vec::new()
                }
            }
        }
    }))
    .await;
    Ok(Json(
        servers
            .iter()
            .zip(found)
            .flat_map(|(integration, items)| {
                items.into_iter().map(|item| SearchResult {
                    item,
                    integration_id: integration.id,
                    integration_name: integration.name.clone().unwrap_or_default(),
                    integration_type: integration.r#type.clone().unwrap_or_default(),
                })
            })
            .collect(),
    ))
}

#[laravel::input]
#[validate(anyone)]
pub struct RequestInput {
    #[validate(required)]
    integration_id: i64,
    /// The result as the search answered it.
    item: Map<String, Value>,
    /// A series' seasons to monitor; every other season is added unmonitored.
    #[serde(default)]
    seasons: Option<Vec<i64>>,
}

#[derive(Serialize)]
pub struct RequestOutcome {
    success: bool,
    message: String,
}

/// `request()` for a movie, `requestDetail()` for a series' picked seasons.
pub async fn request(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<RequestInput>,
) -> laravel::Result<Json<RequestOutcome>> {
    access(&user)?;
    let Some(integration) = integrations(&user)
        .await?
        .into_iter()
        .find(|integration| integration.id == input.integration_id)
    else {
        return Err(laravel::abort(404));
    };
    let server = integration.name.clone().unwrap_or_default();
    let sonarr = integration.r#type.as_deref() == Some("sonarr");
    let item = &input.item;
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Content")
        .to_owned();
    let field = |key: &str| item.get(key).cloned().unwrap_or(Value::Null);
    let mut payload = Map::new();
    payload.insert("title".into(), field("title"));
    payload.insert("titleSlug".into(), field("titleSlug"));
    payload.insert("images".into(), item.get("images").cloned().unwrap_or(json!([])));
    payload.insert("searchForMissingEpisodes".into(), json!(true));
    payload.insert("searchForMovie".into(), json!(true));
    let mut picked = 0;
    if sonarr {
        payload.insert("tvdbId".into(), field("tvdbId"));
        if let Some(chosen) = &input.seasons {
            let seasons: Vec<Value> = item
                .get("seasons")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|season| {
                    let number = crate::support::json::int(season.get("seasonNumber").unwrap_or(&Value::Null));
                    json!({ "seasonNumber": number, "monitored": chosen.contains(&number) })
                })
                .collect();
            picked = seasons
                .iter()
                .filter(|season| season["monitored"] == json!(true))
                .count();
            if picked == 0 {
                return Ok(Json(RequestOutcome {
                    success: false,
                    message: lang::get("Please select at least one season to request."),
                }));
            }
            payload.insert("seasons".into(), Value::Array(seasons));
        }
    } else {
        payload.insert("tmdbId".into(), field("tmdbId"));
    }
    let added = Arr::make(&integration)?.add(&payload).await;
    Ok(Json(match added {
        Some(_) if sonarr && input.seasons.is_some() => RequestOutcome {
            success: true,
            message: lang::trans(
                ":title has been added to :server and will begin searching for :count selected season(s).",
                &[("title", &title), ("server", &server), ("count", &picked)],
            ),
        },
        Some(_) => RequestOutcome {
            success: true,
            message: lang::trans(
                ":title has been added to :server and will search for releases.",
                &[("title", &title), ("server", &server)],
            ),
        },
        None => RequestOutcome {
            success: false,
            message: lang::get("Request Failed"),
        },
    }))
}
