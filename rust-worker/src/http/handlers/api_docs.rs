//! The API documentation at `/docs/api` (Scramble's, set up in `AppServiceProvider::setupApi()`
//! and `config/scramble.php`): the editor's API routes, bearer-token secured, for admins when
//! Settings turns the docs on.

use laravel::config::Config;
use laravel_openapi::{ApiPath, ApiRoute, OpenApiConfig, OpenApiServiceProvider, SecurityScheme};

use crate::models::User;
use crate::support::settings::GeneralSettings;

/// `config/scramble.php`.
pub fn configure(config: &mut Config) {
    let openapi = config.section_mut::<OpenApiConfig>();
    openapi.api_path = ApiPath::new("");
    openapi.info_description = "<h2>Welcome to the m3u editor API!</h2> You will need to use an API token to access \
        the app endpoints.<br/>You can get your token by logging in to the app and visiting the <strong>API \
        Tokens</strong> page.<br/>Make sure to copy and securely store this token for accessing authenticated \
        routes of the API, it will only be shown once."
        .to_owned();
    openapi.ui_title = Some("m3u editor API".to_owned());
    openapi.elements.logo = "/logo.png".to_owned();
    openapi.elements.try_it_credentials_policy = "omit".to_owned();
}

/// The provider, with `setupApi()`'s route filter, bearer security and `viewApiDocs` gate.
pub fn provider() -> OpenApiServiceProvider {
    OpenApiServiceProvider::new()
        .routes(documented)
        .with_document_transformers(|document| {
            document.secure(SecurityScheme::http("bearer"));
            // `setupApi()`: the editor's version unless `API_VERSION` names one
            if crate::config::api_version().is_none() {
                document.info.version = crate::support::version::version();
            }
        })
        .with_operation_transformers(|operation, route| {
            // The routes are closures, so the tag Scramble took from the controller comes from the path
            if operation.tags.is_empty() || route.handler == "Closure" {
                operation.tags = vec![tag(&route.uri)];
            }
            if operation.operation_id.is_none() {
                operation.operation_id = Some(operation_id(&operation.method, &route.uri));
            }
        })
        .view_api_docs(|user: User| async move {
            user.is_admin
                && GeneralSettings::load()
                    .await
                    .is_ok_and(|settings| settings.bool("show_api_docs", false))
        })
}

/// The paths Scramble documented: these prefixes, less the short URLs (`playlist/v/`). Fortify's
/// `/user/*` routes are the UI's, and the editor's 405 answers for a path's other methods aren't
/// operations.
fn documented(route: &ApiRoute) -> bool {
    let uri = route.uri.trim_start_matches('/');
    const PREFIXES: &[&str] = &[
        "playlist/",
        "custom-playlist/",
        "epg/",
        "user/",
        "channel/",
        "recordings",
        "series-rules",
        "proxy/",
        "group/",
        "player_api.php",
    ];
    PREFIXES.iter().any(|prefix| uri.starts_with(prefix))
        && !uri.starts_with("playlist/v/")
        && !route.handler.starts_with("laravel_fortify")
        && !METHOD_NOT_ALLOWED
            .iter()
            .any(|(method, path)| route.methods.iter().any(|m| m == method) && uri == *path)
}

/// The routes `sanctum_api` registers only to give the editor's 405 (see "The editor's 405").
const METHOD_NOT_ALLOWED: &[(&str, &str)] = &[
    ("GET", "channel/check-availability"),
    ("GET", "channel/{id}/stability-test"),
    ("GET", "channel/{id}/failovers"),
    ("GET", "channel/bulk-set-failovers"),
    ("GET", "channel/trigger-failover"),
    ("GET", "custom-playlist/{uuid}/channels/{id}"),
    ("GET", "custom-playlist/{uuid}/groups/{id}"),
    ("GET", "group/{id}/move-channels"),
    ("GET", "channel/toggle"),
    ("POST", "proxy/status"),
    ("POST", "proxy/streams/active"),
    ("GET", "channel/bulk-update"),
];

/// A path's tag, from its first segment: `custom-playlist/..` is "Custom Playlist".
fn tag(uri: &str) -> String {
    let first = uri.trim_start_matches('/').split('/').next().unwrap_or_default();
    let first = first.trim_end_matches(".php");
    first
        .split(['-', '_'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|letter| letter.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A closure route's `operationId`, from its method and path: `GET /channel/{id}` is
/// `get-channel-id`.
fn operation_id(method: &str, uri: &str) -> String {
    let path = uri
        .trim_start_matches('/')
        .replace(".php", "")
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    format!("{}-{path}", method.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::{operation_id, tag};

    #[test]
    fn tags_name_the_first_segment() {
        assert_eq!(tag("/custom-playlist/{uuid}/channels"), "Custom Playlist");
        assert_eq!(tag("player_api.php"), "Player Api");
        assert_eq!(tag("/recordings/{id}"), "Recordings");
    }

    #[test]
    fn operation_ids_name_the_method_and_path() {
        assert_eq!(operation_id("get", "/channel/{id}"), "get-channel-id");
        assert_eq!(operation_id("POST", "player_api.php"), "post-player-api");
    }
}
