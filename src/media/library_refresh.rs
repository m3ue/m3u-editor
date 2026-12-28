//! A media server's library scan (`MediaServerService::refreshLibrary()`): Emby and Jellyfin
//! scan every library at once, Plex each movie and show section.

use laravel::http::client::{self, Error, Response};
use laravel::time::ToSpan;
use serde_json::Value;

use crate::proxy::media_server::Integration;
use crate::support::json;
use laravel::lang;

/// What a scan request came to: whether it started, and what to tell the owner.
#[derive(Debug, PartialEq)]
pub struct Outcome {
    pub success: bool,
    pub message: String,
}

impl Outcome {
    fn new(success: bool, message: impl Into<String>) -> Self {
        Self {
            success,
            message: message.into(),
        }
    }
}

/// `refreshLibrary()` for the integration's server type.
pub async fn refresh(integration: &Integration) -> Outcome {
    let refreshed = match integration.kind.as_str() {
        "emby" | "jellyfin" => refresh_emby(integration).await,
        _ => refresh_plex(integration).await,
    };
    refreshed.unwrap_or_else(|error| {
        tracing::error!(
            integration_id = integration.id,
            error = %error,
            "media server library refresh failed"
        );
        Outcome::new(false, format!("Failed to trigger refresh: {error}"))
    })
}

/// `client()` (`retry(2, 1000, throw: false)`): two attempts a second apart, the last
/// response kept whatever its status; only a failed connection is an error.
async fn send(integration: &Integration, method: &str, path: &str) -> Result<Response, Error> {
    let url = format!("{}{path}", integration.base_url());
    let request = match method {
        "POST" => client::post(url),
        _ => client::get(url),
    };
    match integration.client(request).await.retry(2, 1.seconds()).send().await {
        Err(Error::Status(response)) => Ok(*response),
        other => other,
    }
}

/// `EmbyJellyfinService::refreshLibrary()`: `/Library/Refresh` is admin-only, so a server
/// user's sign-in can't start it.
async fn refresh_emby(integration: &Integration) -> Result<Outcome, Error> {
    if integration.uses_user_login() {
        return Ok(Outcome::new(
            false,
            lang::get!(
                "Library refresh requires an administrator API key. This integration signs in as a server user."
            ),
        ));
    }
    let response = send(integration, "POST", "/Library/Refresh").await?;
    if response.successful() {
        tracing::info!(
            integration_id = integration.id,
            "media server library refresh triggered"
        );
        return Ok(Outcome::new(true, "Library refresh triggered successfully"));
    }
    let status = response.status().as_u16();
    tracing::warn!(
        integration_id = integration.id,
        status,
        "media server library refresh refused"
    );
    Ok(Outcome::new(false, format!("Server returned status: {status}")))
}

/// `PlexService::refreshLibrary()`: each movie and show section, the ones that failed named.
async fn refresh_plex(integration: &Integration) -> Result<Outcome, Error> {
    let response = send(integration, "GET", "/library/sections").await?;
    if !response.successful() {
        return Ok(Outcome::new(
            false,
            format!("Failed to fetch library sections: {}", response.status().as_u16()),
        ));
    }
    let body: Value = serde_json::from_slice(response.bytes()).unwrap_or(Value::Null);
    let sections: Vec<Value> = match body.pointer("/MediaContainer/Directory") {
        Some(Value::Array(sections)) => sections.clone(),
        Some(Value::Object(sections)) => sections.values().cloned().collect(),
        _ => Vec::new(),
    };
    let libraries: Vec<&Value> = sections
        .iter()
        .filter(|library| {
            matches!(
                library.get("type").map(json::to_string).as_deref(),
                Some("movie" | "show")
            )
        })
        .collect();
    if libraries.is_empty() {
        return Ok(Outcome::new(true, "No movie or TV libraries found to refresh"));
    }

    let mut refreshed = 0;
    let mut errors = Vec::new();
    for library in libraries {
        let Some(key) = library.get("key").filter(|key| json::truthy(key)).map(json::to_string) else {
            continue;
        };
        let response = send(integration, "GET", &format!("/library/sections/{key}/refresh")).await?;
        if response.successful() {
            refreshed += 1;
            tracing::info!(
                integration_id = integration.id,
                section_key = key,
                "Plex library section refresh triggered"
            );
        } else {
            tracing::warn!(
                integration_id = integration.id,
                section_key = key,
                status = response.status().as_u16(),
                "Plex library section refresh failed"
            );
            errors.push(library.get("title").map_or(key, json::to_string));
        }
    }

    if refreshed > 0 {
        let mut message = format!("Library refresh triggered for {refreshed} section(s)");
        if !errors.is_empty() {
            message.push_str(&format!(". Failed: {}", errors.join(", ")));
        }
        return Ok(Outcome::new(true, message));
    }
    Ok(Outcome::new(
        false,
        format!("Failed to refresh any libraries: {}", errors.join(", ")),
    ))
}
